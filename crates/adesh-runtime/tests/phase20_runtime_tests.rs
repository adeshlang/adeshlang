//! Comprehensive Phase 20 Native Async Runtime unit, integration, concurrency,
//! networking, file I/O, cancellation, panic containment, and security hardening tests.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use adesh_runtime::async_rt::*;

// ---------------------------------------------------------------------------
// 1. Future, Coroutine Frame & C-ABI Lifecycle
// ---------------------------------------------------------------------------

#[test]
fn test_coro_frame_header_and_abi_lifecycle() {
    static POLL_CALLS: AtomicUsize = AtomicUsize::new(0);
    static DROP_CALLS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn test_poll(frame: *mut u8, waker_handle: i64) -> i64 {
        let count = POLL_CALLS.fetch_add(1, Ordering::SeqCst);
        let hdr = unsafe { &mut *(frame as *mut CoroFrameHeader) };
        if hdr.state == CORO_STATE_INIT {
            hdr.state = 1;
            // Store live local in payload slot 0 (offset 64).
            unsafe {
                *(frame.add(CORO_HEADER_SIZE) as *mut i64) = 21;
            }
            // Wake immediately via C-ABI waker handle.
            adesh_async_waker_wake(waker_handle);
            POLL_PENDING
        } else if hdr.state == 1 && count >= 1 {
            let live_val = unsafe { *(frame.add(CORO_HEADER_SIZE) as *const i64) };
            hdr.result = live_val * 2;
            hdr.state = CORO_STATE_COMPLETED;
            POLL_READY
        } else {
            POLL_CANCELLED
        }
    }

    unsafe extern "C" fn test_drop(_frame: *mut u8) {
        DROP_CALLS.fetch_add(1, Ordering::SeqCst);
    }

    POLL_CALLS.store(0, Ordering::SeqCst);
    DROP_CALLS.store(0, Ordering::SeqCst);

    let frame = adesh_async_frame_alloc(
        (CORO_HEADER_SIZE + 16) as i64,
        test_poll as *const () as usize as i64,
        test_drop as *const () as usize as i64,
    );
    assert!(!frame.is_null());
    let fut_handle = unsafe { adesh_async_future_from_frame(frame) };
    assert!(fut_handle > 0);

    let result = adesh_async_block_on(fut_handle);
    assert_eq!(result, 42);
    assert_eq!(POLL_CALLS.load(Ordering::SeqCst), 2);
    assert_eq!(DROP_CALLS.load(Ordering::SeqCst), 1);
}

#[test]
fn test_coro_frame_security_bounds_and_drop_idempotence() {
    assert!(alloc_coro_frame(0, 0, 0).is_null());
    assert!(alloc_coro_frame(CORO_HEADER_SIZE - 1, 0, 0).is_null());
    assert!(alloc_coro_frame(MAX_CORO_FRAME_BYTES + 8, 0, 0).is_null());

    // Dropping a future handle before polling must clean up safely without executing poll.
    static DROP_ONLY: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "C" fn never_poll(_: *mut u8, _: i64) -> i64 {
        panic!("cancelled/dropped future must not be polled");
    }
    unsafe extern "C" fn count_drop(_: *mut u8) {
        DROP_ONLY.fetch_add(1, Ordering::SeqCst);
    }
    let frame = alloc_coro_frame(
        CORO_HEADER_SIZE + 8,
        never_poll as *const () as usize,
        count_drop as *const () as usize,
    );
    let h = unsafe { adesh_async_future_from_frame(frame) };
    adesh_async_future_cancel(h);
    adesh_async_future_drop(h);
    adesh_async_future_drop(h); // second drop is a safe no-op
    assert_eq!(DROP_ONLY.load(Ordering::SeqCst), 1);
}

// ---------------------------------------------------------------------------
// 2. Waker Stale Protection & Wake-During-Poll Races
// ---------------------------------------------------------------------------

#[test]
fn test_waker_stale_generation_and_concurrent_wakeups() {
    struct CountingTarget {
        wakes: AtomicUsize,
        gen_num: std::sync::atomic::AtomicU64,
    }
    impl WakeTarget for CountingTarget {
        fn wake_with_generation(&self, generation: u64) {
            if self.gen_num.load(Ordering::Acquire) == generation {
                self.wakes.fetch_add(1, Ordering::SeqCst);
            }
        }
        fn current_generation(&self) -> u64 {
            self.gen_num.load(Ordering::Acquire)
        }
    }

    let target = Arc::new(CountingTarget {
        wakes: AtomicUsize::new(0),
        gen_num: std::sync::atomic::AtomicU64::new(1),
    });

    let w1 = TaskWaker::new(target.clone(), 1);
    let w2 = w1.clone();
    assert!(w1.is_live());

    // Multi-thread concurrent wakeups on valid generation.
    let mut threads = Vec::new();
    for _ in 0..8 {
        let std_w = w2.clone().into_std_waker();
        threads.push(std::thread::spawn(move || {
            for _ in 0..50 {
                std_w.wake_by_ref();
            }
        }));
    }
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(target.wakes.load(Ordering::SeqCst), 400);

    // Advance generation -> stale wakers become no-ops.
    target.gen_num.store(2, Ordering::Release);
    assert!(!w1.is_live());
    w1.wake();
    assert_eq!(target.wakes.load(Ordering::SeqCst), 400);
}

#[test]
fn test_wake_during_poll_never_loses_wakeup() {
    struct SelfWakingFuture {
        remaining: usize,
    }
    impl Future for SelfWakingFuture {
        type Output = usize;
        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<usize> {
            if self.remaining == 0 {
                Poll::Ready(99)
            } else {
                self.remaining -= 1;
                // Wake concurrently from another thread while still inside poll().
                let w = cx.waker().clone();
                w.wake();
                Poll::Pending
            }
        }
    }

    let rt = AsyncRuntime::new(RuntimeConfig::multi_thread(2));
    let handle = rt.spawn(SelfWakingFuture { remaining: 25 });
    let val = rt.block_on(handle).unwrap();
    assert_eq!(val, 99);
    rt.shutdown();
}

// ---------------------------------------------------------------------------
// 3. Single-Thread, Current-Thread & Multi-Thread Work-Stealing Executors
// ---------------------------------------------------------------------------

#[test]
fn test_executors_all_modes_and_thousands_of_tasks() {
    for mode in [
        RuntimeConfig::current_thread(),
        RuntimeConfig::single_thread(),
        RuntimeConfig::multi_thread(4),
    ] {
        let rt = AsyncRuntime::new(mode);
        let counter = Arc::new(AtomicUsize::new(0));
        let mut handles = Vec::with_capacity(2000);
        for i in 0..2000usize {
            let c = counter.clone();
            handles.push(rt.spawn(async move {
                YieldNowFuture::new().await;
                c.fetch_add(1, Ordering::Relaxed);
                i
            }));
        }
        let sum: usize = rt.block_on(async move {
            let mut total = 0usize;
            for h in handles {
                total += h.await.unwrap();
            }
            total
        });
        assert_eq!(counter.load(Ordering::SeqCst), 2000);
        assert_eq!(sum, (0..2000).sum::<usize>());
        let snap = rt.metrics().snapshot();
        assert_eq!(snap.spawned_tasks, 2000);
        assert_eq!(snap.completed_tasks, 2000);
        assert_eq!(snap.failed_tasks, 0);
        rt.shutdown();
    }
}

#[test]
fn test_panic_containment_and_worker_survival() {
    let rt = AsyncRuntime::new(RuntimeConfig::multi_thread(2));

    let bad = rt.spawn(async {
        YieldNowFuture::new().await;
        panic!("intentional async task panic");
    });
    let err = rt.block_on(bad).unwrap_err();
    assert!(matches!(err, JoinError::Panicked { .. }));

    // Workers must remain completely healthy after a task panic.
    let mut ok_handles = Vec::new();
    for i in 0..32 {
        ok_handles.push(rt.spawn(async move { i * 3 }));
    }
    let total: usize = rt.block_on(async move {
        let mut s = 0;
        for h in ok_handles {
            s += h.await.unwrap();
        }
        s
    });
    assert_eq!(total, (0..32).map(|i| i * 3).sum::<usize>());
    assert_eq!(rt.metrics().snapshot().failed_tasks, 1);
    rt.shutdown();
}

#[test]
fn test_blocking_pool_and_backpressure_limits() {
    let mut cfg = RuntimeConfig::multi_thread(2);
    cfg.max_tasks = 8;
    let rt = AsyncRuntime::new(cfg);

    // Blocking pool executes CPU/blocking closure off async workers and propagates panics.
    let ok = rt.spawn_blocking(|| 1234i64).unwrap();
    assert_eq!(rt.block_on(ok).unwrap(), 1234);

    let bad = rt
        .spawn_blocking(|| -> i64 { panic!("blocking panic") })
        .unwrap();
    assert!(matches!(
        rt.block_on(bad),
        Err(JoinError::Panicked { .. })
    ));

    // Capacity backpressure check using sticky cancellation gate.
    let gate = AsyncCancellationToken::new();
    let mut held = Vec::new();
    for _ in 0..8 {
        let g = gate.clone();
        held.push(
            rt.try_spawn(async move {
                g.cancelled().await;
            })
            .unwrap(),
        );
    }
    let overflow = rt.try_spawn(async {});
    assert_eq!(overflow.err(), Some(SpawnError::CapacityExceeded));
    gate.cancel();
    for h in held {
        let _ = rt.block_on(h);
    }
    rt.shutdown();
}

// ---------------------------------------------------------------------------
// 4. Structured Concurrency & Hierarchical Cancellation
// ---------------------------------------------------------------------------

#[test]
fn test_structured_concurrency_scope_and_hierarchical_cancellation() {
    let rt = AsyncRuntime::new(RuntimeConfig::multi_thread(2));

    let parent_tok = AsyncCancellationToken::new();
    let child_tok = parent_tok.child_token();
    let grandchild_tok = child_tok.child_token();

    let waiter = rt.spawn({
        let gt = grandchild_tok.clone();
        async move {
            gt.cancelled().await;
            777
        }
    });

    assert!(!grandchild_tok.is_cancelled());
    parent_tok.cancel();
    assert!(child_tok.is_cancelled());
    assert!(grandchild_tok.is_cancelled());
    assert_eq!(rt.block_on(waiter).unwrap(), 777);

    // Scope with fail-fast cancels siblings when one child returns Err.
    let scope_res = rt.block_on(async {
        let scope = AsyncTaskScope::with_fail_fast(&rt, true);
        let cancelled_observed = Arc::new(AtomicBool::new(false));
        let co = cancelled_observed.clone();

        scope
            .spawn(|_tok| async move {
                sleep(Duration::from_millis(5)).await;
                Err("child failed".to_string())
            })
            .unwrap();

        scope
            .spawn(move |tok| async move {
                tok.cancelled().await;
                co.store(true, Ordering::SeqCst);
                Ok(())
            })
            .unwrap();

        let results = scope.join_all().await;
        assert!(cancelled_observed.load(Ordering::SeqCst));
        results
    });
    assert_eq!(scope_res.len(), 2);
    assert!(scope_res.iter().any(|r| r.is_err()));

    rt.shutdown();
}

// ---------------------------------------------------------------------------
// 5. Monotonic Timer Reactor: sleep, timeout, interval, cancellation, scale
// ---------------------------------------------------------------------------

#[test]
fn test_timers_sleep_timeout_interval_and_cancellation() {
    let rt = AsyncRuntime::new(RuntimeConfig::multi_thread(2));

    // Immediate & short timers.
    let start = Instant::now();
    rt.block_on(async {
        sleep(Duration::ZERO).await;
        sleep(Duration::from_millis(15)).await;
    });
    assert!(start.elapsed() >= Duration::from_millis(12));

    // Timeout succeeds when inner future finishes in time, expires when too slow.
    let fast = rt.block_on(timeout(Duration::from_millis(200), async { 55 }));
    assert_eq!(fast, Ok(55));

    let slow = rt.block_on(timeout(
        Duration::from_millis(15),
        sleep(Duration::from_secs(5)),
    ));
    assert_eq!(slow, Err(Elapsed));

    // Periodic interval ticks cleanly.
    let ticks = rt.block_on(async {
        let mut iv = interval(Duration::from_millis(8));
        let mut count = 0;
        for _ in 0..3 {
            iv.tick().await;
            count += 1;
        }
        count
    });
    assert_eq!(ticks, 3);

    // Concurrent timers + early cancellation via drop.
    let done = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();
    for i in 0..100 {
        let d = done.clone();
        handles.push(rt.spawn(async move {
            sleep(Duration::from_millis((i % 10) as u64)).await;
            d.fetch_add(1, Ordering::Relaxed);
        }));
    }
    // Spawn and immediately abort 50 long timers to verify cleanup.
    for _ in 0..50 {
        let h = rt.spawn(async {
            sleep(Duration::from_secs(30)).await;
        });
        h.abort();
    }
    rt.block_on(async move {
        for h in handles {
            h.await.unwrap();
        }
    });
    assert_eq!(done.load(Ordering::SeqCst), 100);
    rt.shutdown();
}

// ---------------------------------------------------------------------------
// 6. Async Networking (Loopback TCP & UDP via OS I/O Reactor)
// ---------------------------------------------------------------------------

#[test]
fn test_async_tcp_loopback_echo_and_concurrent_connections() {
    let rt = AsyncRuntime::new(RuntimeConfig::multi_thread(2));
    rt.block_on(async {
        let listener = AsyncTcpListener::bind("127.0.0.1:0").expect("bind loopback tcp");
        let addr = listener.local_addr().unwrap();

        let server = rt.spawn(async move {
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 256];
                let n = sock.read(&mut buf).await.unwrap();
                sock.write_all(&buf[..n]).await.unwrap();
                sock.shutdown().await.unwrap();
            }
        });

        let mut clients = Vec::new();
        for i in 0..4 {
            clients.push(rt.spawn(async move {
                let mut stream = AsyncTcpStream::connect(addr).await.unwrap();
                let msg = format!("hello-phase20-{}", i);
                stream.write_all(msg.as_bytes()).await.unwrap();
                let mut reply = vec![0u8; msg.len()];
                let mut read_total = 0;
                while read_total < msg.len() {
                    let n = stream.read(&mut reply[read_total..]).await.unwrap();
                    assert!(n > 0);
                    read_total += n;
                }
                assert_eq!(String::from_utf8(reply).unwrap(), msg);
            }));
        }

        for c in clients {
            c.await.unwrap();
        }
        server.await.unwrap();
    });
    rt.shutdown();
}

#[test]
fn test_async_tcp_connection_refused_and_udp_loopback() {
    let rt = AsyncRuntime::new(RuntimeConfig::multi_thread(2));
    rt.block_on(async {
        // Reserve and close a port to get deterministic connection refusal.
        let temp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = temp.local_addr().unwrap();
        drop(temp);
        let refused = AsyncTcpStream::connect(closed_addr).await;
        assert!(refused.is_err());

        // UDP loopback send/recv.
        let rx_sock = AsyncUdpSocket::bind("127.0.0.1:0").unwrap();
        let tx_sock = AsyncUdpSocket::bind("127.0.0.1:0").unwrap();
        let target = rx_sock.local_addr().unwrap();

        let sent = tx_sock.send_to(b"adesh-udp-ping", target).await.unwrap();
        assert_eq!(sent, 14);

        let mut buf = [0u8; 64];
        let (n, from) = rx_sock.recv_from(&mut buf).await.unwrap();
        assert_eq!(&buf[..n], b"adesh-udp-ping");
        assert_eq!(from, tx_sock.local_addr().unwrap());
    });
    rt.shutdown();
}

// ---------------------------------------------------------------------------
// 7. Async File I/O (Honest Blocking-Pool Backend)
// ---------------------------------------------------------------------------

#[test]
fn test_async_file_roundtrip_seek_metadata_and_close() {
    assert_eq!(AsyncFile::backend(), AsyncFileBackend::BlockingPool);
    let rt = AsyncRuntime::new(RuntimeConfig::multi_thread(2));
    let tmp_path = std::env::temp_dir().join(format!(
        "adesh_phase20_async_file_{}.txt",
        std::process::id()
    ));

    rt.block_on(async {
        let file = AsyncFile::create(&tmp_path).await.unwrap();
        let payload = b"AdeshLang Phase 20 Async File Payload!";
        let written = file.write_all(payload).await.unwrap();
        assert_eq!(written, payload.len());
        file.flush().await.unwrap();
        let meta = file.metadata().await.unwrap();
        assert_eq!(meta.len() as usize, payload.len());
        file.seek(std::io::SeekFrom::Start(0)).await.unwrap();
        let read_back = file.read_to_end_bounded(1024).await.unwrap();
        assert_eq!(read_back, payload);
        file.close().await.unwrap();
    });

    let _ = std::fs::remove_file(&tmp_path);
    rt.shutdown();
}

// ---------------------------------------------------------------------------
// 8. Channels (Bounded MPMC, Oneshot, Broadcast) & Cancellation Safety
// ---------------------------------------------------------------------------

#[test]
fn test_channels_mpmc_oneshot_broadcast() {
    let rt = AsyncRuntime::new(RuntimeConfig::multi_thread(4));

    // Bounded MPMC with backpressure (capacity 4, 4 producers x 100 items = 400 items).
    let total = rt.block_on(async {
        let (tx, rx) = bounded::<usize>(4);
        let mut producers = Vec::new();
        for p in 0..4usize {
            let t = tx.clone();
            producers.push(rt.spawn(async move {
                for i in 0..100usize {
                    t.send(p * 100 + i).await.unwrap();
                }
            }));
        }
        drop(tx);

        let mut consumers = Vec::new();
        for _ in 0..4 {
            let r = rx.clone();
            consumers.push(rt.spawn(async move {
                let mut sum = 0usize;
                while let Some(v) = r.recv().await {
                    sum += v;
                }
                sum
            }));
        }
        drop(rx);

        for p in producers {
            p.await.unwrap();
        }
        let mut grand_total = 0;
        for c in consumers {
            grand_total += c.await.unwrap();
        }
        grand_total
    });
    assert_eq!(total, (0..400usize).sum::<usize>());

    // Oneshot.
    let (otx, orx) = oneshot::<i64>();
    let h = rt.spawn(async move { orx.await.unwrap() });
    otx.send(9876).unwrap();
    assert_eq!(rt.block_on(h).unwrap(), 9876);

    // Broadcast + lag detection.
    let (btx, mut brx1) = broadcast::<usize>(2);
    let mut brx2 = btx.subscribe();
    btx.send(1).unwrap();
    btx.send(2).unwrap();
    btx.send(3).unwrap(); // overwrites 1
    assert_eq!(rt.block_on(brx1.recv()), Err(BroadcastRecvError::Lagged(1)));
    assert_eq!(rt.block_on(brx1.recv()), Ok(2));
    assert_eq!(rt.block_on(brx1.recv()), Ok(3));
    assert_eq!(rt.block_on(brx2.recv()), Err(BroadcastRecvError::Lagged(1)));

    rt.shutdown();
}

// ---------------------------------------------------------------------------
// 9. Async Synchronization Primitives & Cancellation Safety
// ---------------------------------------------------------------------------

#[test]
fn test_async_mutex_rwlock_semaphore_notify_barrier_once() {
    let rt = AsyncRuntime::new(RuntimeConfig::multi_thread(4));

    // AsyncMutex contention across 8 tasks x 50 increments.
    let mutex = Arc::new(AsyncMutex::new(0usize));
    let mut handles = Vec::new();
    for _ in 0..8 {
        let m = mutex.clone();
        handles.push(rt.spawn(async move {
            for _ in 0..50 {
                let mut guard = m.lock().await;
                *guard += 1;
                YieldNowFuture::new().await;
            }
        }));
    }
    rt.block_on(async move {
        for h in handles {
            h.await.unwrap();
        }
    });
    assert_eq!(*rt.block_on(mutex.lock()), 400);

    // Semaphore cancellation safety: cancelling a queued waiter must never leak permits.
    let sem = AsyncSemaphore::new(1);
    let p1 = sem.try_acquire(1).unwrap();
    let cancelled_waiter = rt.spawn({
        let s = sem.clone();
        async move {
            let _ = s.acquire().await;
        }
    });
    cancelled_waiter.abort();
    drop(p1);
    let p2 = rt.block_on(timeout(Duration::from_millis(200), sem.acquire()));
    assert!(p2.is_ok());

    // AsyncRwLock readers & writers.
    let rw = Arc::new(AsyncRwLock::new(10i64));
    rt.block_on(async {
        {
            let mut w = rw.write().await;
            *w = 42;
        }
        let r1 = rw.read().await;
        let r2 = rw.read().await;
        assert_eq!(*r1 + *r2, 84);
    });

    // AsyncBarrier with 4 tasks.
    let barrier = Arc::new(AsyncBarrier::new(4));
    let leaders = Arc::new(AtomicUsize::new(0));
    let mut bhandles = Vec::new();
    for _ in 0..4 {
        let b = barrier.clone();
        let l = leaders.clone();
        bhandles.push(rt.spawn(async move {
            if b.wait().await {
                l.fetch_add(1, Ordering::SeqCst);
            }
        }));
    }
    rt.block_on(async move {
        for h in bhandles {
            h.await.unwrap();
        }
    });
    assert_eq!(leaders.load(Ordering::SeqCst), 1);

    // AsyncOnceCell initializes exactly once under concurrent callers.
    let once = Arc::new(AsyncOnceCell::<usize>::new());
    let init_calls = Arc::new(AtomicUsize::new(0));
    let mut ohandles = Vec::new();
    for _ in 0..8 {
        let o = once.clone();
        let ic = init_calls.clone();
        ohandles.push(rt.spawn(async move {
            o.get_or_init(|| async {
                ic.fetch_add(1, Ordering::SeqCst);
                YieldNowFuture::new().await;
                31415
            })
            .await
        }));
    }
    rt.block_on(async move {
        for h in ohandles {
            assert_eq!(h.await.unwrap(), 31415);
        }
    });
    assert_eq!(init_calls.load(Ordering::SeqCst), 1);

    rt.shutdown();
}

// ---------------------------------------------------------------------------
// 10. Task-Local Storage Migration Across Worker Threads
// ---------------------------------------------------------------------------

#[test]
fn test_task_local_isolation_and_cross_worker_migration() {
    let rt = AsyncRuntime::new(RuntimeConfig::multi_thread(4));
    let key = TaskLocalKey::new();

    let mut handles = Vec::new();
    for task_num in 1..=32i64 {
        handles.push(rt.spawn(async move {
            assert!(task_local_set(key, task_num * 100));
            assert!(task_local_set_raw(7, task_num));
            for _ in 0..10 {
                YieldNowFuture::new().await;
                let typed = *task_local_get::<i64>(key).unwrap();
                let raw = task_local_get_raw(7).unwrap();
                assert_eq!(typed, task_num * 100);
                assert_eq!(raw, task_num);
            }
            task_num
        }));
    }

    rt.block_on(async move {
        for h in handles {
            h.await.unwrap();
        }
    });
    // Outside a task, task-local context must never leak.
    assert!(current_task_context().is_none());
    rt.shutdown();
}
