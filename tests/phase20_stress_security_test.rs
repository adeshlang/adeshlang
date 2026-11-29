//! Phase 20.22–20.24 — Concurrency Stress, Cancellation Races, Security Hardening,
//! Panic Containment, and Native Async Runtime Benchmarks.

use adesh_runtime::async_rt::c_abi::*;
use adesh_runtime::async_rt::{
    AsyncCancellationToken, AsyncMutex, AsyncNotify, AsyncReadExt, AsyncRuntime, AsyncRwLock,
    AsyncSemaphore, AsyncTaskScope, AsyncTcpListener, AsyncTcpStream, AsyncUdpSocket,
    AsyncWriteExt, CORO_HEADER_SIZE, ExecutorMode, MAX_CORO_FRAME_BYTES, RuntimeConfig,
    TaskContext, TaskContextGuard, alloc_coro_frame, bounded, free_coro_frame, oneshot, sleep,
    task_local_get_raw, task_local_set_raw,
};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

struct MultiYield {
    remaining: usize,
    val: i64,
}

impl Future for MultiYield {
    type Output = i64;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<i64> {
        if self.remaining == 0 {
            Poll::Ready(self.val)
        } else {
            self.remaining -= 1;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

#[test]
fn stress_5000_concurrent_tasks_multithreaded_work_stealing() {
    let rt = AsyncRuntime::new(RuntimeConfig {
        mode: ExecutorMode::MultiThread,
        worker_threads: 4,
        max_tasks: 16_384,
        ..RuntimeConfig::default()
    });
    let completed = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::with_capacity(5_000);
    for i in 0..5_000i64 {
        let c = Arc::clone(&completed);
        let h = rt.spawn(async move {
            let v = MultiYield {
                remaining: (i % 4) as usize,
                val: i,
            }
            .await;
            c.fetch_add(1, Ordering::Relaxed);
            v * 2
        });
        handles.push((i, h));
    }
    let mut sum: i64 = 0;
    for (i, h) in handles {
        let out = rt.block_on(h).expect("task should complete");
        assert_eq!(out, i * 2);
        sum += out;
    }
    assert_eq!(completed.load(Ordering::SeqCst), 5_000);
    assert_eq!(sum, 4999 * 5000);
    rt.shutdown();
}

#[test]
fn stress_waker_concurrent_wake_cancel_and_completion_races() {
    let rt = AsyncRuntime::new(RuntimeConfig {
        mode: ExecutorMode::MultiThread,
        worker_threads: 4,
        ..RuntimeConfig::default()
    });

    for round in 0..200 {
        let flag = Arc::new(AtomicBool::new(false));
        let stored_waker: Arc<std::sync::Mutex<Option<Waker>>> =
            Arc::new(std::sync::Mutex::new(None));
        struct GateFut {
            flag: Arc<AtomicBool>,
            slot: Arc<std::sync::Mutex<Option<Waker>>>,
        }
        impl Future for GateFut {
            type Output = i64;
            fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<i64> {
                if self.flag.load(Ordering::Acquire) {
                    return Poll::Ready(7);
                }
                *self.slot.lock().unwrap() = Some(cx.waker().clone());
                if self.flag.load(Ordering::Acquire) {
                    Poll::Ready(7)
                } else {
                    Poll::Pending
                }
            }
        }
        let h = rt.spawn(GateFut {
            flag: Arc::clone(&flag),
            slot: Arc::clone(&stored_waker),
        });
        let deadline = Instant::now() + Duration::from_secs(2);
        let waker_opt = loop {
            if let Some(w) = stored_waker.lock().unwrap().clone() {
                break Some(w);
            }
            if Instant::now() >= deadline {
                break None;
            }
            std::thread::yield_now();
        };

        let cancel_round = round % 2 == 0;
        let mut threads = Vec::new();
        if let Some(waker) = waker_opt {
            for _ in 0..4 {
                let w = waker.clone();
                threads.push(std::thread::spawn(move || {
                    for _ in 0..16 {
                        w.wake_by_ref();
                    }
                }));
            }
            if cancel_round {
                h.abort();
            } else {
                flag.store(true, Ordering::Release);
                waker.wake();
            }
        } else if cancel_round {
            h.abort();
        } else {
            flag.store(true, Ordering::Release);
        }
        for t in threads {
            t.join().unwrap();
        }
        let res = rt.block_on(h);
        if cancel_round {
            assert!(res.is_err() || res == Ok(7));
        } else {
            assert_eq!(res, Ok(7));
        }
    }
    rt.shutdown();
}

#[test]
fn stress_cancellation_before_poll_during_timer_and_scope_cascade() {
    let rt = AsyncRuntime::new(RuntimeConfig {
        mode: ExecutorMode::MultiThread,
        worker_threads: 2,
        ..RuntimeConfig::default()
    });
    let dropped = Arc::new(AtomicUsize::new(0));
    struct DropCounter(Arc<AtomicUsize>);
    impl Drop for DropCounter {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    let scope = AsyncTaskScope::new(&rt);
    for _ in 0..64 {
        let g = DropCounter(Arc::clone(&dropped));
        let observer = scope
            .spawn(move |_tok| async move {
                let _guard = g;
                sleep(Duration::from_secs(30)).await;
                Ok(())
            })
            .expect("scope spawn");
        std::mem::drop(observer);
    }
    scope.cancel();
    let results = rt.block_on(scope.join_all());
    assert_eq!(results.len(), 64);
    for r in results {
        assert!(r.is_err(), "cancelled timer task must not succeed");
    }
    drop(scope);
    let wait_until = Instant::now() + Duration::from_secs(2);
    while dropped.load(Ordering::SeqCst) < 64 && Instant::now() < wait_until {
        std::thread::yield_now();
    }
    assert_eq!(dropped.load(Ordering::SeqCst), 64);

    // Cancel token hierarchy propagation
    let root = AsyncCancellationToken::new();
    let child = root.child_token();
    let grandchild = child.child_token();
    assert!(!grandchild.is_cancelled());
    root.cancel();
    assert!(child.is_cancelled());
    assert!(grandchild.is_cancelled());

    rt.shutdown();
}

#[test]
fn stress_mpmc_bounded_channel_backpressure_and_closure() {
    let rt = AsyncRuntime::new(RuntimeConfig {
        mode: ExecutorMode::MultiThread,
        worker_threads: 4,
        ..RuntimeConfig::default()
    });
    let (tx, rx) = bounded::<i64>(8);
    let producers = 4;
    let per_producer = 500i64;
    let mut prod_handles = Vec::new();
    for p in 0..producers {
        let tx_p = tx.clone();
        prod_handles.push(rt.spawn(async move {
            for v in (p * per_producer)..((p + 1) * per_producer) {
                tx_p.send(v).await.expect("send should succeed");
            }
        }));
    }
    drop(tx);

    let sum = Arc::new(AtomicU64::new(0));
    let count = Arc::new(AtomicUsize::new(0));
    let mut cons_handles = Vec::new();
    for _ in 0..4 {
        let rx_c = rx.clone();
        let sum_c = Arc::clone(&sum);
        let count_c = Arc::clone(&count);
        cons_handles.push(rt.spawn(async move {
            while let Some(v) = rx_c.recv().await {
                sum_c.fetch_add(v as u64, Ordering::Relaxed);
                count_c.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }

    for h in prod_handles {
        rt.block_on(h).unwrap();
    }
    for h in cons_handles {
        rt.block_on(h).unwrap();
    }
    let total_items = (producers * per_producer) as usize;
    assert_eq!(count.load(Ordering::SeqCst), total_items);
    let expected_sum: u64 = (0..total_items as u64).sum();
    assert_eq!(sum.load(Ordering::SeqCst), expected_sum);

    // Oneshot drop/cancel semantics
    let (otx, orx) = oneshot::<i64>();
    drop(otx);
    assert!(rt.block_on(orx).is_err());

    rt.shutdown();
}

#[test]
fn stress_sync_primitives_contention_and_cancellation_safety() {
    let rt = AsyncRuntime::new(RuntimeConfig {
        mode: ExecutorMode::MultiThread,
        worker_threads: 4,
        ..RuntimeConfig::default()
    });
    let mutex = Arc::new(AsyncMutex::new(0i64));
    let mut handles = Vec::new();
    for _ in 0..64 {
        let m = Arc::clone(&mutex);
        handles.push(rt.spawn(async move {
            for _ in 0..20 {
                let mut g = m.lock().await;
                *g += 1;
            }
        }));
    }
    for h in handles {
        rt.block_on(h).unwrap();
    }
    let final_val = rt.block_on(async { *mutex.lock().await });
    assert_eq!(final_val, 64 * 20);

    // RwLock concurrent readers + exclusive writer
    let rw = Arc::new(AsyncRwLock::new(10i64));
    rt.block_on(async {
        {
            let mut w = rw.write().await;
            *w = 20;
        }
        let r1 = rw.read().await;
        let r2 = rw.read().await;
        assert_eq!(*r1 + *r2, 40);
    });

    // Semaphore permit cancellation safety
    let sem = Arc::new(AsyncSemaphore::new(1));
    let p1 = rt.block_on(sem.acquire()).expect("first permit");
    let sem_c = Arc::clone(&sem);
    let cancelled_waiter = rt.spawn(async move {
        let _ = sem_c.acquire().await;
    });
    cancelled_waiter.abort();
    let _ = rt.block_on(cancelled_waiter);
    drop(p1);
    let p2 = rt.block_on(sem.acquire()).expect("second permit");
    drop(p2);

    // Notify
    let notify = Arc::new(AsyncNotify::new());
    notify.notify_one();
    rt.block_on(notify.notified());

    rt.shutdown();
}

#[test]
fn security_panic_containment_and_worker_pool_isolation() {
    let rt = AsyncRuntime::new(RuntimeConfig {
        mode: ExecutorMode::MultiThread,
        worker_threads: 2,
        ..RuntimeConfig::default()
    });
    let mut bad = Vec::new();
    for _ in 0..16 {
        bad.push(rt.spawn(async move {
            panic!("intentional async task panic");
            #[allow(unreachable_code)]
            0i64
        }));
    }
    for h in bad {
        let res = rt.block_on(h);
        assert!(res.is_err(), "panicking task must return JoinError");
    }

    let ok = rt.spawn(async { 999i64 });
    assert_eq!(rt.block_on(ok), Ok(999));
    rt.shutdown();
}

#[test]
fn security_c_abi_invalid_handles_frame_bounds_and_task_local_isolation() {
    // Negative / invalid handles return POLL_CANCELLED (2) or -1, never panic or UAF.
    assert_eq!(adesh_async_block_on(-1), 2);
    assert_eq!(adesh_async_block_on(0), 2);
    assert_eq!(adesh_async_block_on(9_999_999), 2);
    assert!(adesh_async_channel_try_send(-5, 1) <= 0);
    assert!(adesh_async_channel_try_recv(-5) <= 0);
    assert!(adesh_async_channel_close(-5) <= 0);
    assert!(adesh_async_mutex_unlock(-5) <= 0);
    assert!(adesh_async_semaphore_release(-5) <= 0);
    // Fail-closed: an invalid or dropped cancellation token reports cancelled (1).
    assert_eq!(adesh_async_cancel_token_is_cancelled(-5), 1);
    assert!(adesh_async_tcp_local_port(-5) <= 0);
    assert!(adesh_async_udp_local_port(-5) <= 0);
    assert!(adesh_async_tcp_close(-5) <= 0);
    assert!(adesh_async_udp_close(-5) <= 0);

    // Coroutine frame bounds: oversize and undersize allocations must be rejected cleanly.
    unsafe extern "C" fn dummy_poll(_: *mut u8, _: *mut u8) -> i64 {
        0
    }
    unsafe extern "C" fn dummy_drop(_: *mut u8) {}
    let poll_ptr = dummy_poll as *const () as usize;
    let drop_ptr = dummy_drop as *const () as usize;
    assert!(alloc_coro_frame(0, poll_ptr, drop_ptr).is_null());
    assert!(alloc_coro_frame(CORO_HEADER_SIZE - 1, poll_ptr, drop_ptr).is_null());
    assert!(alloc_coro_frame(MAX_CORO_FRAME_BYTES + 1, poll_ptr, drop_ptr).is_null());
    let valid = alloc_coro_frame(CORO_HEADER_SIZE + 32, poll_ptr, drop_ptr);
    assert!(!valid.is_null());
    // SAFETY: `valid` was just allocated by `alloc_coro_frame` and has not been freed.
    unsafe { free_coro_frame(valid) };

    // Double drop safety
    let ch = adesh_async_channel_bounded(0);
    assert!(ch > 0);
    adesh_async_channel_drop(ch);
    adesh_async_channel_drop(ch);

    let tok = adesh_async_cancel_token_new();
    adesh_async_cancel_token_drop(tok);
    adesh_async_cancel_token_drop(tok);

    // Task-local isolation across scopes
    let ctx = TaskContext::new(9001, None, 1);
    {
        let _guard = TaskContextGuard::enter(Arc::clone(&ctx));
        assert!(task_local_set_raw(42_000, 1234));
        assert_eq!(task_local_get_raw(42_000), Some(1234));
    }
    assert_eq!(task_local_get_raw(42_000), None);
}

#[test]
fn security_bounded_queue_limit_enforced() {
    let rt = AsyncRuntime::new(RuntimeConfig {
        mode: ExecutorMode::CurrentThread,
        worker_threads: 1,
        max_tasks: 16,
        ..RuntimeConfig::default()
    });
    struct NeverFut;
    impl Future for NeverFut {
        type Output = ();
        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
            Poll::Pending
        }
    }
    let mut handles = Vec::new();
    let mut rejected = 0usize;
    for _ in 0..32 {
        match rt.try_spawn(NeverFut) {
            Ok(h) => handles.push(h),
            Err(_) => rejected += 1,
        }
    }
    assert!(
        rejected > 0,
        "bounded executor must reject tasks beyond max_queued_tasks"
    );
    for h in handles {
        h.abort();
    }
    rt.shutdown();
}

#[test]
fn phase20_benchmark_suite_measurements() {
    // 1. Single-worker vs 4-worker task spawn+poll throughput
    let n_tasks = 10_000usize;
    for (label, mode, workers) in [
        ("single_thread", ExecutorMode::SingleThread, 1usize),
        ("work_stealing_4w", ExecutorMode::MultiThread, 4usize),
    ] {
        let rt = AsyncRuntime::new(RuntimeConfig {
            mode,
            worker_threads: workers,
            max_tasks: 32_768,
            ..RuntimeConfig::default()
        });
        let start = Instant::now();
        let mut hs = Vec::with_capacity(n_tasks);
        for i in 0..n_tasks {
            hs.push(rt.spawn(async move { i as i64 }));
        }
        for h in hs {
            let _ = rt.block_on(h).unwrap();
        }
        let elapsed = start.elapsed();
        let tps = (n_tasks as f64) / elapsed.as_secs_f64();
        eprintln!(
            "[BENCH] executor({label}, workers={workers}): {n_tasks} tasks in {:?} ({:.0} tasks/sec)",
            elapsed, tps
        );
        rt.shutdown();
    }

    // 2. Bounded channel throughput
    let rt = AsyncRuntime::new(RuntimeConfig {
        mode: ExecutorMode::MultiThread,
        worker_threads: 2,
        ..RuntimeConfig::default()
    });
    let n_msgs = 20_000i64;
    let (tx, rx) = bounded::<i64>(256);
    let start = Instant::now();
    let prod = rt.spawn(async move {
        for i in 0..n_msgs {
            tx.send(i).await.unwrap();
        }
    });
    let cons = rt.spawn(async move {
        let mut count = 0usize;
        while let Some(_v) = rx.recv().await {
            count += 1;
        }
        count
    });
    rt.block_on(prod).unwrap();
    let got = rt.block_on(cons).unwrap();
    let ch_elapsed = start.elapsed();
    assert_eq!(got, n_msgs as usize);
    let mps = (n_msgs as f64) / ch_elapsed.as_secs_f64();
    eprintln!(
        "[BENCH] bounded_channel(cap=256): {n_msgs} msgs in {:?} ({:.0} msgs/sec)",
        ch_elapsed, mps
    );

    // 3. Timer accuracy & 500 concurrent timers
    let t_start = Instant::now();
    let mut th = Vec::with_capacity(500);
    for _ in 0..500 {
        th.push(rt.spawn(sleep(Duration::from_millis(5))));
    }
    for h in th {
        rt.block_on(h).unwrap();
    }
    let t_elapsed = t_start.elapsed();
    eprintln!(
        "[BENCH] timers(500 x 5ms concurrent): completed in {:?}",
        t_elapsed
    );

    // 4. Loopback TCP echo throughput (64 KiB payload)
    let listener = AsyncTcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let payload = vec![0x5Au8; 64 * 1024];
    let payload_len = payload.len();
    let tcp_start = Instant::now();
    let srv = rt.spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut total = 0usize;
        let mut buf = vec![0u8; 8192];
        while total < payload_len {
            let n = stream.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            stream.write_all(&buf[..n]).await.unwrap();
            total += n;
        }
    });
    let cli = rt.spawn(async move {
        let mut stream = AsyncTcpStream::connect(addr).await.unwrap();
        stream.write_all(&payload).await.unwrap();
        let mut got = 0usize;
        let mut buf = vec![0u8; 8192];
        while got < payload.len() {
            let n = stream.read(&mut buf).await.unwrap();
            if n == 0 {
                break;
            }
            got += n;
        }
        got
    });
    let echoed = rt.block_on(cli).unwrap();
    rt.block_on(srv).unwrap();
    let tcp_elapsed = tcp_start.elapsed();
    assert_eq!(echoed, payload_len);
    let mb_s = (payload_len as f64 * 2.0 / (1024.0 * 1024.0)) / tcp_elapsed.as_secs_f64();
    eprintln!(
        "[BENCH] tcp_loopback(64KiB echo): {:?} ({:.1} MiB/s bidirectional)",
        tcp_elapsed, mb_s
    );

    // 5. Loopback UDP delivery
    let udp_a = AsyncUdpSocket::bind("127.0.0.1:0").unwrap();
    let udp_b = AsyncUdpSocket::bind("127.0.0.1:0").unwrap();
    let b_addr = udp_b.local_addr().unwrap();
    let sent = rt.block_on(udp_a.send_to(b"bench", b_addr)).unwrap();
    assert_eq!(sent, 5);
    let mut buf = [0u8; 16];
    let (n, _) = rt.block_on(udp_b.recv_from(&mut buf)).unwrap();
    assert_eq!(&buf[..n], b"bench");

    // 6. Coroutine frame header & allocation stats
    eprintln!(
        "[BENCH] coro_frame_header={} bytes, max_coro_frame={} bytes",
        CORO_HEADER_SIZE, MAX_CORO_FRAME_BYTES
    );

    rt.shutdown();
}
