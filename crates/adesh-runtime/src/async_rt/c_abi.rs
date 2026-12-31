//! C-ABI runtime entry points (`adesh_async_*`) linked into AOT native binaries
//! and resolved dynamically by the Adesh Native JIT (NJIT).
//!
//! All functions follow strict panic containment (`catch_unwind` at FFI boundary)
//! and generation-safe handle management so compiled Adesh code cannot cause
//! use-after-free, double-free, or unwind-across-FFI UB.

use std::collections::HashMap;
use std::ffi::{CStr, CString};
use std::net::SocketAddr;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::async_rt::channel::{AsyncReceiver, AsyncSender, OneshotReceiver, OneshotSender};
use crate::async_rt::diagnostics::global_metrics;
use crate::async_rt::executor::{global_runtime, global_runtime_snapshot};
use crate::async_rt::future::{
    HandleFuture, NativeCoroFuture, POLL_CANCELLED, POLL_PANICKED, ReadyFuture, YieldNowFuture,
    alloc_coro_frame, cancel_future_handle, drop_future_handle, free_coro_frame,
    poll_future_handle, register_abi_future, register_rust_future, take_future_handle_result,
    wake_by_handle,
};
use crate::async_rt::io::{AsyncReadExt, AsyncWriteExt};
use crate::async_rt::net::{AsyncTcpListener, AsyncTcpStream, AsyncUdpSocket};
use crate::async_rt::scope::AsyncCancellationToken;
use crate::async_rt::sync::{AsyncMutex, AsyncNotify, AsyncSemaphore};
use crate::async_rt::task_local::{current_task_id, task_local_get_raw, task_local_set_raw};
use crate::async_rt::timer::{sleep, timeout};

// ---------------------------------------------------------------------------
// Generic Handle Tables for C-ABI Async Primitives
// ---------------------------------------------------------------------------

struct HandleStore<T> {
    next: AtomicI64,
    map: Mutex<HashMap<i64, T>>,
}

impl<T> HandleStore<T> {
    fn new() -> Self {
        Self {
            next: AtomicI64::new(1),
            map: Mutex::new(HashMap::new()),
        }
    }

    fn insert(&self, value: T) -> i64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut m) = self.map.lock() {
            m.insert(id, value);
        }
        id
    }

    fn remove(&self, id: i64) -> Option<T> {
        self.map.lock().ok()?.remove(&id)
    }

    fn with_ref<R>(&self, id: i64, f: impl FnOnce(&T) -> R) -> Option<R> {
        let guard = self.map.lock().ok()?;
        guard.get(&id).map(f)
    }
}

fn channel_store() -> &'static HandleStore<(
    AsyncSender<crate::object_lifetime::OwnedAbiWord>,
    AsyncReceiver<crate::object_lifetime::OwnedAbiWord>,
)> {
    static S: OnceLock<
        HandleStore<(
            AsyncSender<crate::object_lifetime::OwnedAbiWord>,
            AsyncReceiver<crate::object_lifetime::OwnedAbiWord>,
        )>,
    > = OnceLock::new();
    S.get_or_init(HandleStore::new)
}

type OneshotPair = (
    Mutex<Option<OneshotSender<crate::object_lifetime::OwnedAbiWord>>>,
    Mutex<Option<OneshotReceiver<crate::object_lifetime::OwnedAbiWord>>>,
);

fn oneshot_store() -> &'static HandleStore<OneshotPair> {
    static S: OnceLock<HandleStore<OneshotPair>> = OnceLock::new();
    S.get_or_init(HandleStore::new)
}

fn sem_store() -> &'static HandleStore<Arc<AsyncSemaphore>> {
    static S: OnceLock<HandleStore<Arc<AsyncSemaphore>>> = OnceLock::new();
    S.get_or_init(HandleStore::new)
}

fn notify_store() -> &'static HandleStore<Arc<AsyncNotify>> {
    static S: OnceLock<HandleStore<Arc<AsyncNotify>>> = OnceLock::new();
    S.get_or_init(HandleStore::new)
}

fn cancel_store() -> &'static HandleStore<AsyncCancellationToken> {
    static S: OnceLock<HandleStore<AsyncCancellationToken>> = OnceLock::new();
    S.get_or_init(HandleStore::new)
}

/// Look up a Phase 20 cancellation token handle for Phase 21 networking operations.
pub(crate) fn lookup_cancel_token(id: i64) -> Option<AsyncCancellationToken> {
    if id <= 0 {
        return None;
    }
    cancel_store().with_ref(id, Clone::clone)
}

struct ScopeChild {
    // A join operation takes ownership of this handle. Keep the weak
    // cancellation hook usable even while that join is being polled.
    join: Option<HandleFuture>,
    abort: std::sync::Weak<dyn Fn() + Send + Sync>,
}

struct ScopeEntry {
    token: AsyncCancellationToken,
    children: Mutex<Vec<ScopeChild>>,
}

fn scope_store() -> &'static HandleStore<Arc<ScopeEntry>> {
    static S: OnceLock<HandleStore<Arc<ScopeEntry>>> = OnceLock::new();
    S.get_or_init(HandleStore::new)
}

fn tcp_listener_store() -> &'static HandleStore<Arc<AsyncTcpListener>> {
    static S: OnceLock<HandleStore<Arc<AsyncTcpListener>>> = OnceLock::new();
    S.get_or_init(HandleStore::new)
}

fn tcp_stream_store() -> &'static HandleStore<Arc<AsyncMutex<AsyncTcpStream>>> {
    static S: OnceLock<HandleStore<Arc<AsyncMutex<AsyncTcpStream>>>> = OnceLock::new();
    S.get_or_init(HandleStore::new)
}

fn udp_store() -> &'static HandleStore<Arc<AsyncUdpSocket>> {
    static S: OnceLock<HandleStore<Arc<AsyncUdpSocket>>> = OnceLock::new();
    S.get_or_init(HandleStore::new)
}

// ===========================================================================
// 1. Coroutine Frame & Future Handle ABI
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_frame_alloc(total_size: i64, poll_fn: i64, drop_fn: i64) -> *mut u8 {
    if total_size <= 0 {
        return std::ptr::null_mut();
    }
    alloc_coro_frame(total_size as usize, poll_fn as usize, drop_fn as usize)
}

/// # Safety
/// `frame` must be null or a valid pointer previously returned by `adesh_async_frame_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adesh_async_frame_free(frame: *mut u8) {
    // SAFETY: Forwarded from caller precondition.
    unsafe { free_coro_frame(frame) };
}

/// Wrap a newly constructed coroutine frame into a tracked ABI future handle.
///
/// # Safety
/// `frame` must be a valid pointer returned by `adesh_async_frame_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adesh_async_future_from_frame(frame: *mut u8) -> i64 {
    if frame.is_null() {
        return 0;
    }
    // SAFETY: Caller hands exclusive ownership of `frame` to `NativeCoroFuture`.
    let coro = unsafe { NativeCoroFuture::from_raw(frame) };
    register_abi_future(Box::new(coro))
}

/// Create an immediately-ready ABI future holding `value`.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_future_ready(value: i64) -> i64 {
    register_rust_future(ReadyFuture::new(value))
}

/// Poll an ABI future handle once using `waker_handle`.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_future_poll(future_handle: i64, waker_handle: i64) -> i64 {
    poll_future_handle(future_handle, waker_handle)
}

/// Extract the completed `i64` result from a ready future handle and free its table entry.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_future_take_result(future_handle: i64) -> i64 {
    take_future_handle_result(future_handle)
}

/// Cooperatively cancel a pending future handle.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_future_cancel(future_handle: i64) {
    cancel_future_handle(future_handle);
}

/// Drop a future handle and release its underlying coroutine frame.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_future_drop(future_handle: i64) {
    drop_future_handle(future_handle);
}

/// Trigger a registered waker handle from compiled native code.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_waker_wake(waker_handle: i64) {
    wake_by_handle(waker_handle);
}

// ===========================================================================
// 2. Executor, Spawn, Yield & Timers ABI
// ===========================================================================

/// Drive a root ABI future handle to completion on the native multithreaded async runtime.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_block_on(future_handle: i64) -> i64 {
    let rt = global_runtime();
    let res = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rt.block_on(HandleFuture::new(future_handle))
    })) {
        Ok(Ok(val)) => val,
        Ok(Err(code)) => code,
        Err(_) => POLL_PANICKED,
    };

    if std::env::var("ADESH_ASYNC_STATS")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false)
    {
        eprintln!("{}", global_runtime_snapshot().format_summary());
    }
    res
}

/// Spawn an ABI future handle onto the multithreaded work-stealing executor.
/// Returns a new ABI future handle representing its `JoinHandle` (awaitable via `await`).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_spawn(future_handle: i64) -> i64 {
    global_runtime().spawn_abi_handle(future_handle)
}

/// Create a cooperative yield-once future handle resolving to `0`.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_yield_now() -> i64 {
    register_rust_future(async {
        YieldNowFuture::new().await;
        0i64
    })
}

/// Create an async sleep future resolving to `0` after `ms` milliseconds (monotonic timer reactor).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_sleep_ms(ms: i64) -> i64 {
    let dur = Duration::from_millis(ms.max(0) as u64);
    register_rust_future(async move {
        sleep(dur).await;
        0i64
    })
}

/// Wrap an ABI future handle with a monotonic timeout of `ms` milliseconds.
/// Returns the inner value on success, or `-1` on timeout / cancellation.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_timeout_ms(future_handle: i64, ms: i64) -> i64 {
    let dur = Duration::from_millis(ms.max(0) as u64);
    register_rust_future(async move {
        match timeout(dur, HandleFuture::new(future_handle)).await {
            Ok(Ok(v)) => v,
            _ => -1,
        }
    })
}

// ===========================================================================
// 3. Cancellation Tokens & Structured Task Scopes ABI
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_cancel_token_new() -> i64 {
    cancel_store().insert(AsyncCancellationToken::new())
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_cancel_token_child(parent_handle: i64) -> i64 {
    let child = cancel_store()
        .with_ref(parent_handle, |t| t.child_token())
        .unwrap_or_default();
    cancel_store().insert(child)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_cancel_token_cancel(handle: i64) -> i64 {
    if cancel_store().with_ref(handle, |t| t.cancel()).is_some() {
        1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_cancel_token_is_cancelled(handle: i64) -> i64 {
    cancel_store()
        .with_ref(handle, |t| i64::from(t.is_cancelled()))
        .unwrap_or(1)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_cancel_token_drop(handle: i64) {
    let _ = cancel_store().remove(handle);
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_scope_new() -> i64 {
    scope_store().insert(Arc::new(ScopeEntry {
        token: AsyncCancellationToken::new(),
        children: Mutex::new(Vec::new()),
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_scope_spawn(scope_handle: i64, future_handle: i64) -> i64 {
    let Some(scope) = scope_store().with_ref(scope_handle, Arc::clone) else {
        cancel_future_handle(future_handle);
        return 0;
    };
    if scope.token.is_cancelled() {
        cancel_future_handle(future_handle);
        return 0;
    }
    let Some((id, abort)) = global_runtime().spawn_abi_child(future_handle) else {
        return 0;
    };
    let mut children = scope.children.lock().unwrap_or_else(|e| e.into_inner());
    // Cancellation can race registration. Never run user cleanup under
    // the scope lock.
    if scope.token.is_cancelled() {
        drop(children);
        abort();
        drop_future_handle(id);
        return 0;
    }
    children.push(ScopeChild {
        join: Some(HandleFuture::new(id)),
        abort: Arc::downgrade(&abort),
    });
    id
}

fn cancel_scope(scope: &ScopeEntry) {
    scope.token.cancel();
    let callbacks: Vec<_> = scope
        .children
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(|child| child.abort.upgrade())
        .collect();
    for abort in callbacks {
        abort();
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_scope_cancel(scope_handle: i64) -> i64 {
    if let Some(scope) = scope_store().with_ref(scope_handle, Arc::clone) {
        cancel_scope(&scope);
        1
    } else {
        0
    }
}

/// Returns a future resolving to the number of joined child tasks once all children finish.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_scope_join_all(scope_handle: i64) -> i64 {
    let Some(scope) = scope_store().with_ref(scope_handle, Arc::clone) else {
        return register_rust_future(ReadyFuture::new(0i64));
    };
    let children: Vec<_> = {
        let mut list = scope.children.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|c| c.join.is_some() || c.abort.strong_count() != 0);
        list.iter_mut()
            .filter_map(|child| child.join.take())
            .collect()
    };
    register_rust_future(async move {
        let mut count = 0i64;
        for child in children {
            let _ = child.await;
            count += 1;
        }
        count
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_scope_drop(scope_handle: i64) {
    if let Some(scope) = scope_store().remove(scope_handle) {
        cancel_scope(&scope);
        // Drop unclaimed handles outside the lock, including on reentry.
        let children =
            std::mem::take(&mut *scope.children.lock().unwrap_or_else(|e| e.into_inner()));
        drop(children);
    }
}

// ===========================================================================
// 4. Async Channels ABI
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_channel_bounded(capacity: i64) -> i64 {
    let cap = capacity.clamp(1, 1_048_576) as usize;
    let pair = crate::async_rt::channel::bounded::<crate::object_lifetime::OwnedAbiWord>(cap);
    // Open is traced inside `bounded`; surface the handle id in detail via close/drop.
    channel_store().insert(pair)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_channel_send(handle: i64, value: i64) -> i64 {
    let Some(tx) = channel_store().with_ref(handle, |(tx, _)| tx.clone()) else {
        return register_rust_future(ReadyFuture::new(0i64));
    };
    register_rust_future(async move {
        match tx
            .send(crate::object_lifetime::OwnedAbiWord::new(value))
            .await
        {
            Ok(()) => 1,
            Err(err) => {
                let _ = err.0.into_inner();
                0
            }
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_channel_try_send(handle: i64, value: i64) -> i64 {
    channel_store()
        .with_ref(handle, |(tx, _)| {
            match tx.try_send(crate::object_lifetime::OwnedAbiWord::new(value)) {
                Ok(()) => 1,
                Err(
                    crate::async_rt::channel::TrySendError::Full(word)
                    | crate::async_rt::channel::TrySendError::Closed(word),
                ) => {
                    let _ = word.into_inner();
                    0
                }
            }
        })
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_channel_recv(handle: i64) -> i64 {
    let Some(rx) = channel_store().with_ref(handle, |(_, rx)| rx.clone()) else {
        return register_rust_future(ReadyFuture::new(0i64));
    };
    register_rust_future(async move { rx.recv().await.map(|word| word.into_inner()).unwrap_or(0) })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_channel_try_recv(handle: i64) -> i64 {
    channel_store()
        .with_ref(handle, |(_, rx)| {
            rx.try_recv().map(|word| word.into_inner()).unwrap_or(0)
        })
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_channel_close(handle: i64) -> i64 {
    if channel_store()
        .with_ref(handle, |(tx, _)| tx.close())
        .is_some()
    {
        1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_channel_drop(handle: i64) {
    // Removing the pair drops both endpoints; last-endpoint Drop closes + traces.
    let _ = channel_store().remove(handle);
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_oneshot_new() -> i64 {
    let (tx, rx) = crate::async_rt::channel::oneshot::<crate::object_lifetime::OwnedAbiWord>();
    oneshot_store().insert((Mutex::new(Some(tx)), Mutex::new(Some(rx))))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_oneshot_send(handle: i64, value: i64) -> i64 {
    oneshot_store()
        .with_ref(handle, |(tx_slot, _)| {
            if let Ok(mut guard) = tx_slot.lock()
                && let Some(tx) = guard.take()
            {
                return match tx.send(crate::object_lifetime::OwnedAbiWord::new(value)) {
                    Ok(()) => 1,
                    Err(word) => {
                        let _ = word.into_inner();
                        0
                    }
                };
            }
            0
        })
        .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_oneshot_recv(handle: i64) -> i64 {
    let rx_opt = oneshot_store()
        .with_ref(handle, |(_, rx_slot)| {
            rx_slot.lock().ok().and_then(|mut g| g.take())
        })
        .flatten();
    match rx_opt {
        Some(rx) => {
            register_rust_future(async move { rx.await.map(|word| word.into_inner()).unwrap_or(0) })
        }
        None => register_rust_future(ReadyFuture::new(0i64)),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_oneshot_drop(handle: i64) {
    let _ = oneshot_store().remove(handle);
}

// ===========================================================================
// 5. Async Synchronization Primitives ABI
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_mutex_new() -> i64 {
    sem_store().insert(AsyncSemaphore::new(1))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_mutex_lock(handle: i64) -> i64 {
    let Some(sem) = sem_store().with_ref(handle, Arc::clone) else {
        return register_rust_future(ReadyFuture::new(0i64));
    };
    register_rust_future(async move {
        match sem.acquire().await {
            Ok(permit) => {
                permit.forget();
                1
            }
            Err(_) => 0,
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_mutex_unlock(handle: i64) -> i64 {
    if sem_store().with_ref(handle, |s| s.add_permits(1)).is_some() {
        1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_mutex_drop(handle: i64) {
    let _ = sem_store().remove(handle);
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_semaphore_new(permits: i64) -> i64 {
    let n = permits.clamp(0, 1_048_576) as usize;
    sem_store().insert(AsyncSemaphore::new(n))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_semaphore_acquire(handle: i64) -> i64 {
    adesh_async_mutex_lock(handle)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_semaphore_release(handle: i64) -> i64 {
    adesh_async_mutex_unlock(handle)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_semaphore_drop(handle: i64) {
    let _ = sem_store().remove(handle);
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_notify_new() -> i64 {
    notify_store().insert(Arc::new(AsyncNotify::new()))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_notify_one(handle: i64) -> i64 {
    if notify_store()
        .with_ref(handle, |n| n.notify_one())
        .is_some()
    {
        1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_notify_all(handle: i64) -> i64 {
    if notify_store()
        .with_ref(handle, |n| n.notify_waiters())
        .is_some()
    {
        1
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_notify_wait(handle: i64) -> i64 {
    let Some(n) = notify_store().with_ref(handle, Arc::clone) else {
        return register_rust_future(ReadyFuture::new(0i64));
    };
    register_rust_future(async move {
        n.notified().await;
        1
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_notify_drop(handle: i64) {
    let _ = notify_store().remove(handle);
}

// ===========================================================================
// 6. Task-Local Storage ABI
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_task_id() -> i64 {
    current_task_id() as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_task_local_set(key: i64, value: i64) -> i64 {
    i64::from(task_local_set_raw(key as u64, value))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_task_local_get(key: i64) -> i64 {
    task_local_get_raw(key as u64).unwrap_or(0)
}

// ===========================================================================
// 7. Async TCP / UDP Networking ABI
// ===========================================================================

/// Bind a nonblocking TCP listener to `addr_cstr` (e.g. `"127.0.0.1:0"`). Returns handle or `0`.
///
/// # Safety
/// `addr_ptr` must be a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adesh_async_tcp_listen(addr_ptr: *const c_char) -> i64 {
    if addr_ptr.is_null() {
        return 0;
    }
    // SAFETY: Caller passes a NUL-terminated Adesh string pointer.
    let Ok(addr_str) = (unsafe { CStr::from_ptr(addr_ptr) }).to_str() else {
        return 0;
    };
    match AsyncTcpListener::bind(addr_str) {
        Ok(listener) => tcp_listener_store().insert(Arc::new(listener)),
        Err(_) => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_tcp_local_port(listener_handle: i64) -> i64 {
    tcp_listener_store()
        .with_ref(listener_handle, |l| {
            l.local_addr().map(|a| a.port() as i64).unwrap_or(0)
        })
        .unwrap_or(0)
}

/// Returns an async future resolving to a new TCP stream handle (or `0` on error).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_tcp_accept(listener_handle: i64) -> i64 {
    let Some(listener) = tcp_listener_store().with_ref(listener_handle, Arc::clone) else {
        return register_rust_future(ReadyFuture::new(0i64));
    };
    register_rust_future(async move {
        match listener.accept().await {
            Ok((stream, _)) => tcp_stream_store().insert(Arc::new(AsyncMutex::new(stream))),
            Err(_) => 0,
        }
    })
}

/// Asynchronously connect to `127.0.0.1:<port>` (or `"host:port"`). Returns future resolving to stream handle.
///
/// # Safety
/// `addr_ptr` must be a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adesh_async_tcp_connect(addr_ptr: *const c_char) -> i64 {
    if addr_ptr.is_null() {
        return register_rust_future(ReadyFuture::new(0i64));
    }
    // SAFETY: Caller provides a NUL-terminated UTF-8 C string.
    let Ok(s) = (unsafe { CStr::from_ptr(addr_ptr) }).to_str() else {
        return register_rust_future(ReadyFuture::new(0i64));
    };
    let Ok(addr) = s.parse::<SocketAddr>() else {
        return register_rust_future(ReadyFuture::new(0i64));
    };
    register_rust_future(async move {
        match AsyncTcpStream::connect(addr).await {
            Ok(stream) => tcp_stream_store().insert(Arc::new(AsyncMutex::new(stream))),
            Err(_) => 0,
        }
    })
}

/// Asynchronously write a C string to a TCP stream. Returns future resolving to bytes written or `-1`.
///
/// # Safety
/// `data_ptr` must be a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adesh_async_tcp_write_str(
    stream_handle: i64,
    data_ptr: *const c_char,
) -> i64 {
    if data_ptr.is_null() {
        return register_rust_future(ReadyFuture::new(-1i64));
    }
    let Some(stream) = tcp_stream_store().with_ref(stream_handle, Arc::clone) else {
        return register_rust_future(ReadyFuture::new(-1i64));
    };
    // SAFETY: Caller passes a valid NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(data_ptr) }.to_bytes().to_vec();
    register_rust_future(async move {
        let len = bytes.len() as i64;
        let mut guard = stream.lock().await;
        match guard.write_all(&bytes).await {
            Ok(()) => len,
            Err(_) => -1,
        }
    })
}

/// Asynchronously read up to `max_len` bytes from a TCP stream, returning a future resolving to
/// a newly allocated C string pointer (or `0` on EOF/error).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_tcp_read_str(stream_handle: i64, max_len: i64) -> i64 {
    let Some(stream) = tcp_stream_store().with_ref(stream_handle, Arc::clone) else {
        return register_rust_future(ReadyFuture::new(0i64));
    };
    let cap = max_len.clamp(1, 65_536) as usize;
    register_rust_future(async move {
        let mut buf = vec![0u8; cap];
        let mut guard = stream.lock().await;
        match guard.read(&mut buf).await {
            Ok(0) | Err(_) => 0,
            Ok(n) => {
                buf.truncate(n);
                // Replace interior NULs so CString never panics on binary payload.
                for b in &mut buf {
                    if *b == 0 {
                        *b = b'?';
                    }
                }
                match CString::new(buf) {
                    Ok(cs) => cs.into_raw() as i64,
                    Err(_) => 0,
                }
            }
        }
    })
}

/// Bind a nonblocking loopback TCP listener on `127.0.0.1:<port>`. Returns handle or `0`.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_tcp_listen_port(port: i64) -> i64 {
    let p = port.clamp(0, 65535) as u16;
    let addr = format!("127.0.0.1:{p}");
    match AsyncTcpListener::bind(&addr) {
        Ok(l) => tcp_listener_store().insert(Arc::new(l)),
        Err(_) => 0,
    }
}

/// Connect to loopback `127.0.0.1:<port>`, returning a future resolving to a TCP stream handle.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_tcp_connect_loopback(port: i64) -> i64 {
    let p = port.clamp(1, 65535) as u16;
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], p));
    register_rust_future(async move {
        match AsyncTcpStream::connect(addr).await {
            Ok(s) => tcp_stream_store().insert(Arc::new(AsyncMutex::new(s))),
            Err(_) => 0,
        }
    })
}

/// Write an Adesh string handle (or raw C-string) to a TCP stream; returns future resolving to bytes written or `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_tcp_write_handle(stream_handle: i64, str_handle: u64) -> i64 {
    let Some(stream) = tcp_stream_store().with_ref(stream_handle, Arc::clone) else {
        return register_rust_future(ReadyFuture::new(-1i64));
    };
    let data = crate::runtime_handle_to_bytes(str_handle);
    let len = data.len() as i64;
    register_rust_future(async move {
        let mut guard = stream.lock().await;
        match guard.write_all(&data).await {
            Ok(()) => len,
            Err(_) => -1,
        }
    })
}

/// Read up to `max_len` bytes from a TCP stream, returning a future resolving to an Adesh string handle.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_tcp_read_handle(stream_handle: i64, max_len: i64) -> i64 {
    let Some(stream) = tcp_stream_store().with_ref(stream_handle, Arc::clone) else {
        return register_rust_future(ReadyFuture::new(
            crate::runtime_string_to_handle(String::new()) as i64,
        ));
    };
    let cap = max_len.clamp(1, 65_536) as usize;
    register_rust_future(async move {
        let mut buf = vec![0u8; cap];
        let mut guard = stream.lock().await;
        let text = match guard.read(&mut buf).await {
            Ok(0) | Err(_) => String::new(),
            Ok(n) => String::from_utf8_lossy(&buf[..n]).into_owned(),
        };
        crate::runtime_string_to_handle(text) as i64
    })
}

/// Bind a nonblocking loopback UDP socket on `127.0.0.1:<port>`. Returns handle or `0`.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_udp_bind_loopback(port: i64) -> i64 {
    let p = port.clamp(0, 65535) as u16;
    let addr = format!("127.0.0.1:{p}");
    match AsyncUdpSocket::bind(&addr) {
        Ok(sock) => udp_store().insert(Arc::new(sock)),
        Err(_) => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_tcp_close(handle: i64) -> i64 {
    let removed_stream = tcp_stream_store().remove(handle).is_some();
    let removed_listener = tcp_listener_store().remove(handle).is_some();
    i64::from(removed_stream || removed_listener)
}

/// Bind a nonblocking UDP socket to `addr_ptr`. Returns handle or `0`.
///
/// # Safety
/// `addr_ptr` must be a valid NUL-terminated UTF-8 C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adesh_async_udp_bind(addr_ptr: *const c_char) -> i64 {
    if addr_ptr.is_null() {
        return 0;
    }
    let Ok(addr_str) = (unsafe { CStr::from_ptr(addr_ptr) }).to_str() else {
        return 0;
    };
    match AsyncUdpSocket::bind(addr_str) {
        Ok(sock) => udp_store().insert(Arc::new(sock)),
        Err(_) => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_udp_local_port(handle: i64) -> i64 {
    udp_store()
        .with_ref(handle, |s| {
            s.local_addr().map(|a| a.port() as i64).unwrap_or(0)
        })
        .unwrap_or(0)
}

/// Async send a runtime string handle to `127.0.0.1:<port>` over a nonblocking UDP socket.
/// Returns a future resolving to bytes sent (`>= 0`) or `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_udp_send_loopback(
    sock_handle: i64,
    port: i64,
    str_handle: u64,
) -> i64 {
    let sock = udp_store().with_ref(sock_handle, Arc::clone);
    let data = crate::runtime_handle_to_bytes(str_handle);
    let p = port.clamp(0, 65535) as u16;
    let target: std::net::SocketAddr = match format!("127.0.0.1:{p}").parse() {
        Ok(a) => a,
        Err(_) => return register_rust_future(async { -1 }),
    };
    register_rust_future(async move {
        let Some(s) = sock else {
            return -1;
        };
        match s.send_to(&data, target).await {
            Ok(n) => n as i64,
            Err(_) => -1,
        }
    })
}

/// Async receive up to `max_len` bytes from a nonblocking UDP socket.
/// Returns a future resolving to bytes received (`>= 0`) or `-1`.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_udp_recv_len(sock_handle: i64, max_len: i64) -> i64 {
    let sock = udp_store().with_ref(sock_handle, Arc::clone);
    let cap = max_len.clamp(0, 64 * 1024) as usize;
    register_rust_future(async move {
        let Some(s) = sock else {
            return -1;
        };
        let mut buf = vec![0u8; cap];
        match s.recv_from(&mut buf).await {
            Ok((n, _)) => n as i64,
            Err(_) => -1,
        }
    })
}

/// Async write a raw byte slice `(ptr, len)` to a TCP stream.
/// Returns a future resolving to bytes written (`>= 0`) or `-1`.
///
/// # Safety
/// If `len > 0`, `ptr` must be valid to read `len` bytes during this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adesh_async_tcp_write_bytes(
    stream_handle: i64,
    ptr: *const u8,
    len: usize,
) -> i64 {
    let stream = tcp_stream_store().with_ref(stream_handle, Arc::clone);
    let data = if ptr.is_null() || len == 0 {
        Vec::new()
    } else {
        // SAFETY: Caller guarantees `(ptr, len)` is readable for the duration of the call;
        // we copy into an owned `Vec<u8>` before returning the future.
        unsafe { std::slice::from_raw_parts(ptr, len.min(16 * 1024 * 1024)) }.to_vec()
    };
    register_rust_future(async move {
        let Some(s) = stream else {
            return -1;
        };
        let mut guard = s.lock().await;
        match guard.write_all(&data).await {
            Ok(()) => data.len() as i64,
            Err(_) => -1,
        }
    })
}

/// Async send a raw byte slice `(ptr, len)` to `127.0.0.1:<port>` over a nonblocking UDP socket.
///
/// # Safety
/// If `len > 0`, `ptr` must be valid to read `len` bytes during this call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adesh_async_udp_send_bytes(
    sock_handle: i64,
    port: i64,
    ptr: *const u8,
    len: usize,
) -> i64 {
    let sock = udp_store().with_ref(sock_handle, Arc::clone);
    let data = if ptr.is_null() || len == 0 {
        Vec::new()
    } else {
        // SAFETY: Caller guarantees `(ptr, len)` is readable for the duration of the call;
        // we copy into an owned `Vec<u8>` before returning the future.
        unsafe { std::slice::from_raw_parts(ptr, len.min(64 * 1024)) }.to_vec()
    };
    let p = port.clamp(0, 65535) as u16;
    let target: std::net::SocketAddr = match format!("127.0.0.1:{p}").parse() {
        Ok(a) => a,
        Err(_) => return register_rust_future(async { -1 }),
    };
    register_rust_future(async move {
        let Some(s) = sock else {
            return -1;
        };
        match s.send_to(&data, target).await {
            Ok(n) => n as i64,
            Err(_) => -1,
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_udp_close(handle: i64) -> i64 {
    i64::from(udp_store().remove(handle).is_some())
}

// ===========================================================================
// 8. Diagnostics & Observability ABI
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_stats_spawned() -> i64 {
    global_runtime_snapshot().spawned_tasks as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_stats_completed() -> i64 {
    global_runtime_snapshot().completed_tasks as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_stats_failed() -> i64 {
    global_runtime_snapshot().failed_tasks as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_stats_cancelled() -> i64 {
    global_runtime_snapshot().cancelled_tasks as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_stats_polls() -> i64 {
    global_runtime_snapshot().poll_count as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_stats_wakeups() -> i64 {
    global_runtime_snapshot().wakeup_count as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_stats_print() -> i64 {
    eprintln!("{}", global_runtime_snapshot().format_summary());
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_set_trace(enabled: i64) {
    let on = enabled != 0;
    global_metrics().set_tracing_enabled(on);
    global_runtime().metrics().set_tracing_enabled(on);
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_async_poll_cancelled_code() -> i64 {
    POLL_CANCELLED
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    #[test]
    fn joining_cancelled_scope_waits_for_in_flight_poll_cleanup() {
        use std::sync::mpsc::sync_channel;
        let (started, waiting) = sync_channel(1);
        let (release, gate) = sync_channel(1);
        let (dropped, cleanup) = sync_channel(1);
        struct Guard(std::sync::mpsc::SyncSender<()>);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = self.0.send(());
            }
        }
        let child = register_rust_future(async move {
            let _guard = Guard(dropped);
            started.send(()).unwrap();
            let _ = gate.recv_timeout(Duration::from_secs(10));
            std::future::pending::<i64>().await
        });
        let scope = adesh_async_scope_new();
        assert_ne!(adesh_async_scope_spawn(scope, child), 0);
        waiting.recv_timeout(Duration::from_secs(10)).unwrap();
        adesh_async_scope_cancel(scope);
        let join = adesh_async_scope_join_all(scope);
        let status = poll_future_handle(join, 0);
        release.send(()).unwrap();
        assert_eq!(status, crate::async_rt::future::POLL_PENDING);
        assert_eq!(global_runtime().block_on(HandleFuture::new(join)), Ok(1));
        cleanup
            .try_recv()
            .expect("child must drop before join completes");
        adesh_async_scope_drop(scope);
    }
}
