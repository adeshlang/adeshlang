//! Core Future, Poll, and C-ABI Coroutine Frame abstractions.
//!
//! Defines the ABI-stable `CoroFrameHeader` shared between the AdeshLang native
//! coroutine compiler (`src/backends/native/coroutine.rs`) and `adesh-runtime`,
//! as well as the `Future` bridge (`NativeCoroFuture`) and generation-validated
//! `FutureTable` used by compiled AOT/NJIT code to poll any heterogeneous future
//! (compiled coroutines, join handles, timers, channels, locks, network/file I/O).

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};

/// C-ABI poll status codes returned by compiled `__coro_poll_*` functions and
/// `adesh_async_future_poll`.
pub const POLL_PENDING: i64 = 0;
pub const POLL_READY: i64 = 1;
pub const POLL_CANCELLED: i64 = 2;
pub const POLL_PANICKED: i64 = 3;

/// Coroutine frame state discriminator constants.
pub const CORO_STATE_INIT: i64 = 0;
pub const CORO_STATE_COMPLETED: i64 = -1;
pub const CORO_STATE_CANCELLED: i64 = -2;
pub const CORO_STATE_PANICKED: i64 = -3;

/// Bit flags stored in `CoroFrameHeader.flags`.
pub const CORO_FLAG_DROPPED: u64 = 1 << 0;
pub const CORO_FLAG_CANCELLED: u64 = 1 << 1;
pub const CORO_FLAG_RESULT_VALID: u64 = 1 << 2;

/// Fixed byte size of `CoroFrameHeader` (8 fields * 8 bytes = 64 bytes).
pub const CORO_HEADER_SIZE: usize = 64;

/// Maximum permitted single coroutine frame allocation (16 MiB) for security hardening.
pub const MAX_CORO_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Signature of a compiler-generated coroutine poll function.
///
/// Arguments: `(frame_ptr, waker_handle) -> poll_status (POLL_PENDING | POLL_READY | POLL_CANCELLED | POLL_PANICKED)`.
pub type CoroPollFn = unsafe extern "C" fn(frame: *mut u8, waker_handle: i64) -> i64;

/// Signature of a compiler-generated coroutine destructor function.
pub type CoroDropFn = unsafe extern "C" fn(frame: *mut u8);

/// ABI-stable 64-byte header at offset 0 of every compiled native coroutine frame.
///
/// Field byte offsets (ABI-invariant across 32-bit and 64-bit targets):
/// - `0x00` (0):  `state: i64`
/// - `0x08` (8):  `poll_fn: u64`
/// - `0x10` (16): `drop_fn: u64`
/// - `0x18` (24): `result: i64`
/// - `0x20` (32): `child_future: i64`
/// - `0x28` (40): `error_code: i64`
/// - `0x30` (48): `flags: AtomicU64`
/// - `0x38` (56): `frame_size: u64`
/// - `0x40` (64): payload slots (`live_slots * 8` bytes)
#[repr(C, align(16))]
pub struct CoroFrameHeader {
    pub state: i64,
    pub poll_fn: u64,
    pub drop_fn: u64,
    pub result: i64,
    pub child_future: i64,
    pub error_code: i64,
    pub flags: AtomicU64,
    pub frame_size: u64,
}

const _: () = assert!(std::mem::size_of::<CoroFrameHeader>() == CORO_HEADER_SIZE);
const _: () = assert!(std::mem::align_of::<CoroFrameHeader>() == 16);

/// Allocate a zero-initialized, 16-byte-aligned coroutine frame with checked bounds.
///
/// Returns a null pointer if `total_size < CORO_HEADER_SIZE`, `total_size > MAX_CORO_FRAME_BYTES`,
/// or allocation fails.
pub fn alloc_coro_frame(total_size: usize, poll_fn: usize, drop_fn: usize) -> *mut u8 {
    if !(CORO_HEADER_SIZE..=MAX_CORO_FRAME_BYTES).contains(&total_size) {
        return std::ptr::null_mut();
    }
    let aligned_size = match total_size.checked_add(15) {
        Some(v) => v & !15usize,
        None => return std::ptr::null_mut(),
    };
    if aligned_size > MAX_CORO_FRAME_BYTES {
        return std::ptr::null_mut();
    }
    let layout = match Layout::from_size_align(aligned_size, 16) {
        Ok(l) => l,
        Err(_) => return std::ptr::null_mut(),
    };
    // SAFETY: `layout` has non-zero size (>= 64) and valid alignment 16.
    let ptr = unsafe { alloc_zeroed(layout) };
    if ptr.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `ptr` is freshly allocated with at least `CORO_HEADER_SIZE` bytes and 16-byte alignment.
    unsafe {
        let hdr = &mut *(ptr as *mut CoroFrameHeader);
        hdr.state = CORO_STATE_INIT;
        hdr.poll_fn = poll_fn as u64;
        hdr.drop_fn = drop_fn as u64;
        hdr.result = 0;
        hdr.child_future = 0;
        hdr.error_code = 0;
        hdr.flags = AtomicU64::new(0);
        hdr.frame_size = aligned_size as u64;
    }
    ptr
}

/// Safely drop and deallocate a coroutine frame exactly once.
///
/// Invokes `drop_fn` (if registered), drops any active `child_future`, and frees
/// the frame allocation. Calling this more than once on the same frame is a no-op
/// guarded by `CORO_FLAG_DROPPED` (until deallocation).
///
/// # Safety
/// `frame` must be either null or a valid pointer previously returned by `alloc_coro_frame`
/// that has not yet been freed.
pub unsafe fn free_coro_frame(frame: *mut u8) {
    if frame.is_null() {
        return;
    }
    // SAFETY: Caller guarantees `frame` is a live pointer from `alloc_coro_frame`.
    let (drop_fn_addr, child_future, frame_size) = unsafe {
        let hdr = &mut *(frame as *mut CoroFrameHeader);
        let prev = hdr.flags.fetch_or(CORO_FLAG_DROPPED, Ordering::AcqRel);
        if (prev & CORO_FLAG_DROPPED) != 0 {
            return;
        }
        let child = hdr.child_future;
        hdr.child_future = 0;
        (hdr.drop_fn, child, hdr.frame_size as usize)
    };

    if child_future != 0 {
        drop_future_handle(child_future);
    }

    if drop_fn_addr != 0 {
        // SAFETY: `drop_fn_addr` was registered by the AdeshLang coroutine compiler with `CoroDropFn` ABI.
        let drop_fn: CoroDropFn =
            unsafe { std::mem::transmute::<usize, CoroDropFn>(drop_fn_addr as usize) };
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            drop_fn(frame);
        }));
    }

    if let Ok(layout) = Layout::from_size_align(frame_size, 16) {
        // SAFETY: `frame` was allocated with `alloc_zeroed(layout)` and `CORO_FLAG_DROPPED` guarantees single free.
        unsafe { dealloc(frame, layout) };
    }
}

/// Outcome of polling an ABI-erased runtime future producing an `i64` Adesh value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbiPoll {
    Pending,
    Ready(i64),
    Cancelled,
    Panicked(i64),
}

/// Rust `Future` wrapper around a compiler-generated C-ABI coroutine frame.
pub struct NativeCoroFuture {
    frame: *mut u8,
    completed: bool,
}

// SAFETY: Compiled coroutine frames are owned exclusively by one task/future handle at a time
// and only polled through `&mut Pin<Box<...>>` or under the handle mutex.
unsafe impl Send for NativeCoroFuture {}

impl NativeCoroFuture {
    /// Construct a `NativeCoroFuture` taking exclusive ownership of `frame`.
    ///
    /// # Safety
    /// `frame` must be a valid pointer returned by `alloc_coro_frame`.
    pub unsafe fn from_raw(frame: *mut u8) -> Self {
        Self {
            frame,
            completed: false,
        }
    }

    /// Poll the coroutine frame using a registered runtime waker handle.
    pub fn poll_abi(&mut self, waker_handle: i64) -> AbiPoll {
        if self.frame.is_null() {
            return AbiPoll::Cancelled;
        }
        // SAFETY: `self.frame` is uniquely owned by `self` and valid until `Drop`.
        let (state, poll_fn_addr, flags) = unsafe {
            let hdr = &*(self.frame as *const CoroFrameHeader);
            (hdr.state, hdr.poll_fn, hdr.flags.load(Ordering::Acquire))
        };

        if (flags & CORO_FLAG_CANCELLED) != 0 || state == CORO_STATE_CANCELLED {
            self.completed = true;
            return AbiPoll::Cancelled;
        }
        if state == CORO_STATE_COMPLETED || self.completed {
            // SAFETY: `self.frame` is valid and `result` was stored prior to `CORO_STATE_COMPLETED`.
            let res = unsafe { (*(self.frame as *const CoroFrameHeader)).result };
            self.completed = true;
            return AbiPoll::Ready(res);
        }
        if state == CORO_STATE_PANICKED {
            let err = unsafe { (*(self.frame as *const CoroFrameHeader)).error_code };
            self.completed = true;
            return AbiPoll::Panicked(err);
        }
        if poll_fn_addr == 0 {
            self.completed = true;
            return AbiPoll::Panicked(-1);
        }

        // SAFETY: `poll_fn_addr` is a compiler-emitted `CoroPollFn`.
        let poll_fn: CoroPollFn =
            unsafe { std::mem::transmute::<usize, CoroPollFn>(poll_fn_addr as usize) };
        let frame_ptr = self.frame;
        let poll_res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            poll_fn(frame_ptr, waker_handle)
        }));

        match poll_res {
            Ok(POLL_PENDING) => AbiPoll::Pending,
            Ok(POLL_READY) => {
                self.completed = true;
                // SAFETY: `self.frame` is valid; poll function wrote `result` before returning `POLL_READY`.
                let val = unsafe {
                    let hdr = &mut *(self.frame as *mut CoroFrameHeader);
                    hdr.state = CORO_STATE_COMPLETED;
                    hdr.flags
                        .fetch_or(CORO_FLAG_RESULT_VALID, Ordering::Release);
                    hdr.result
                };
                AbiPoll::Ready(val)
            }
            Ok(POLL_CANCELLED) => {
                self.completed = true;
                unsafe {
                    let hdr = &mut *(self.frame as *mut CoroFrameHeader);
                    hdr.state = CORO_STATE_CANCELLED;
                    hdr.flags.fetch_or(CORO_FLAG_CANCELLED, Ordering::Release);
                }
                AbiPoll::Cancelled
            }
            Ok(POLL_PANICKED) | Err(_) => {
                self.completed = true;
                let err = unsafe {
                    let hdr = &mut *(self.frame as *mut CoroFrameHeader);
                    hdr.state = CORO_STATE_PANICKED;
                    if hdr.error_code == 0 {
                        hdr.error_code = -1;
                    }
                    hdr.error_code
                };
                AbiPoll::Panicked(err)
            }
            Ok(_) => {
                self.completed = true;
                AbiPoll::Panicked(-2)
            }
        }
    }

    /// Mark the coroutine cancelled so the next poll observes `POLL_CANCELLED`.
    pub fn cancel(&mut self) {
        if !self.frame.is_null() {
            // SAFETY: `self.frame` is uniquely owned by `self`.
            unsafe {
                let hdr = &mut *(self.frame as *mut CoroFrameHeader);
                hdr.flags.fetch_or(CORO_FLAG_CANCELLED, Ordering::Release);
                if hdr.child_future != 0 {
                    cancel_future_handle(hdr.child_future);
                }
            }
        }
    }
}

impl Future for NativeCoroFuture {
    type Output = Result<i64, AbiPoll>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let waker_handle = register_temp_waker(cx.waker().clone());
        let outcome = self.poll_abi(waker_handle);
        unregister_temp_waker(waker_handle);
        match outcome {
            AbiPoll::Pending => Poll::Pending,
            AbiPoll::Ready(v) => Poll::Ready(Ok(v)),
            other => Poll::Ready(Err(other)),
        }
    }
}

impl Drop for NativeCoroFuture {
    fn drop(&mut self) {
        if !self.frame.is_null() {
            let ptr = self.frame;
            self.frame = std::ptr::null_mut();
            // SAFETY: `ptr` was uniquely owned by `self` and came from `alloc_coro_frame`.
            unsafe { free_coro_frame(ptr) };
        }
    }
}

/// Immediately ready future for trivial values (zero coroutine frame allocation).
pub struct ReadyFuture<T> {
    value: Option<T>,
}

impl<T> ReadyFuture<T> {
    pub fn new(value: T) -> Self {
        Self { value: Some(value) }
    }
}

impl<T: Unpin> Future for ReadyFuture<T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<T> {
        Poll::Ready(
            self.value
                .take()
                .expect("ReadyFuture polled after completion"),
        )
    }
}

/// Cooperative yield-once future that schedules the current task at the back of the queue.
pub struct YieldNowFuture {
    yielded: bool,
}

impl YieldNowFuture {
    pub fn new() -> Self {
        Self { yielded: false }
    }
}

impl Default for YieldNowFuture {
    fn default() -> Self {
        Self::new()
    }
}

impl Future for YieldNowFuture {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.yielded {
            Poll::Ready(())
        } else {
            self.yielded = true;
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    }
}

/// Trait implemented by every C-ABI-pollable future stored in the global `FutureTable`.
pub trait DynAbiFuture: Send + 'static {
    fn poll_abi(&mut self, waker_handle: i64, waker: &Waker) -> AbiPoll;
    fn cancel(&mut self) {}
}

impl DynAbiFuture for NativeCoroFuture {
    fn poll_abi(&mut self, waker_handle: i64, _waker: &Waker) -> AbiPoll {
        NativeCoroFuture::poll_abi(self, waker_handle)
    }

    fn cancel(&mut self) {
        NativeCoroFuture::cancel(self);
    }
}

/// Adapter turning any standard Rust `Future<Output = i64> + Send + 'static` into a `DynAbiFuture`.
pub struct RustFutureAdapter<F> {
    inner: Pin<Box<F>>,
    cancelled: bool,
    completed: Option<i64>,
}

impl<F: Future<Output = i64> + Send + 'static> RustFutureAdapter<F> {
    pub fn new(fut: F) -> Self {
        Self {
            inner: Box::pin(fut),
            cancelled: false,
            completed: None,
        }
    }
}

impl<F: Future<Output = i64> + Send + 'static> DynAbiFuture for RustFutureAdapter<F> {
    fn poll_abi(&mut self, _waker_handle: i64, waker: &Waker) -> AbiPoll {
        if self.cancelled {
            return AbiPoll::Cancelled;
        }
        if let Some(v) = self.completed {
            return AbiPoll::Ready(v);
        }
        let mut cx = Context::from_waker(waker);
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.inner.as_mut().poll(&mut cx)
        })) {
            Ok(Poll::Pending) => AbiPoll::Pending,
            Ok(Poll::Ready(v)) => {
                self.completed = Some(v);
                AbiPoll::Ready(v)
            }
            Err(_) => AbiPoll::Panicked(-1),
        }
    }

    fn cancel(&mut self) {
        self.cancelled = true;
    }
}

// Pending with no frame means a poller owns it. Poll, cancel, wake and
// frame destructors can re-enter this table, so run them outside both locks.
struct FutureState {
    future: Option<Box<dyn DynAbiFuture>>,
    result: i64,
    status: i64,
    waiter: Option<Waker>,
    competing: Vec<Waker>,
}
type FutureEntry = Mutex<FutureState>;

/// Generation-tagged handle table for ABI futures.
/// Handle layout: positive non-zero `i64` monotonically incremented (never reused).
struct FutureTable {
    next_id: AtomicI64,
    entries: Mutex<HashMap<i64, Arc<FutureEntry>>>,
}

impl FutureTable {
    fn new() -> Self {
        Self {
            next_id: AtomicI64::new(1),
            entries: Mutex::new(HashMap::new()),
        }
    }

    fn insert(&self, fut: Box<dyn DynAbiFuture>) -> i64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let entry = Arc::new(Mutex::new(FutureState {
            future: Some(fut),
            status: POLL_PENDING,
            result: 0,
            waiter: None,
            competing: Vec::new(),
        }));
        if let Ok(mut map) = self.entries.lock() {
            map.insert(id, entry);
        }
        id
    }

    fn get(&self, id: i64) -> Option<Arc<FutureEntry>> {
        self.entries.lock().ok()?.get(&id).cloned()
    }

    fn remove(&self, id: i64) -> Option<Arc<FutureEntry>> {
        self.entries.lock().ok()?.remove(&id)
    }
}

fn future_table() -> &'static FutureTable {
    static TABLE: OnceLock<FutureTable> = OnceLock::new();
    TABLE.get_or_init(FutureTable::new)
}

/// Register any `DynAbiFuture` and receive a unique positive handle.
pub fn register_abi_future(fut: Box<dyn DynAbiFuture>) -> i64 {
    future_table().insert(fut)
}

/// Register a Rust `Future<Output = i64> + Send + 'static` as a C-ABI future handle.
pub fn register_rust_future<F: Future<Output = i64> + Send + 'static>(fut: F) -> i64 {
    register_abi_future(Box::new(RustFutureAdapter::new(fut)))
}

/// Poll an ABI future handle once. Returns `POLL_PENDING`, `POLL_READY`, `POLL_CANCELLED`, or `POLL_PANICKED`.
pub fn poll_future_handle(handle: i64, waker_handle: i64) -> i64 {
    let Some(entry) = future_table().get(handle) else {
        return POLL_CANCELLED;
    };
    let waker = lookup_waker_or_noop(waker_handle);
    let mut frame = {
        let mut state = entry.lock().unwrap_or_else(|e| e.into_inner());
        if state.status != POLL_PENDING {
            return state.status;
        }
        let Some(frame) = state.future.take() else {
            if !state.competing.iter().any(|w| w.will_wake(&waker)) {
                state.competing.push(waker);
            }
            return POLL_PENDING;
        };
        frame
    };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        frame.poll_abi(waker_handle, &waker)
    }))
    .unwrap_or(AbiPoll::Panicked(-1));

    let mut state = entry.lock().unwrap_or_else(|e| e.into_inner());
    let cancelled = state.status == POLL_CANCELLED;
    let previous = state.waiter.take();
    let competing = std::mem::take(&mut state.competing);
    if !cancelled {
        match outcome {
            AbiPoll::Pending => {
                state.future = Some(frame);
                state.waiter = Some(waker);
                drop(state);
                drop(previous);
                for waiter in competing {
                    waiter.wake();
                }
                return POLL_PENDING;
            }
            AbiPoll::Ready(value) => {
                state.result = value;
                state.status = POLL_READY;
            }
            AbiPoll::Cancelled => state.status = POLL_CANCELLED,
            AbiPoll::Panicked(error) => {
                state.result = error;
                state.status = POLL_PANICKED;
            }
        }
    }
    let status = state.status;
    drop(state);
    finish_frame(frame, cancelled && matches!(outcome, AbiPoll::Pending));
    if let Some(waiter) = previous
        && !waiter.will_wake(&waker)
    {
        waiter.wake();
    }
    for waiter in competing {
        waiter.wake();
    }
    status
}

/// A premature take must not remove the only reference to a pending frame.
pub fn take_future_handle_result(handle: i64) -> i64 {
    let Some(entry) = future_table().get(handle) else {
        return 0;
    };
    let state = entry.lock().unwrap_or_else(|e| e.into_inner());
    if state.status == POLL_PENDING {
        return 0;
    }
    let result = state.result;
    drop(state);
    if future_table().remove(handle).is_some() {
        result
    } else {
        0
    }
}

// The terminal result is already published. Keep unwinding Rust hooks
// from bypassing cleanup, unwinding across the C ABI or stranding waiters.
fn finish_frame(mut frame: Box<dyn DynAbiFuture>, cancel: bool) {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    if cancel {
        let _ = catch_unwind(AssertUnwindSafe(|| frame.cancel()));
    }
    let _ = catch_unwind(AssertUnwindSafe(|| drop(frame)));
}

fn cancel_entry(entry: Arc<FutureEntry>) {
    let mut state = entry.lock().unwrap_or_else(|e| e.into_inner());
    if state.status != POLL_PENDING {
        return;
    }
    state.status = POLL_CANCELLED;
    let frame = state.future.take();
    let waiter = state.waiter.take();
    let competing = std::mem::take(&mut state.competing);
    drop(state);
    if let Some(frame) = frame {
        finish_frame(frame, true);
    }
    if let Some(waiter) = waiter {
        waiter.wake();
    }
    for waiter in competing {
        waiter.wake();
    }
}

/// Cancel once. An in-flight poll owns cleanup until it returns.
pub fn cancel_future_handle(handle: i64) {
    if let Some(entry) = future_table().get(handle) {
        cancel_entry(entry);
    }
}

/// Drop an ABI future handle and free its underlying coroutine frame.
pub fn drop_future_handle(handle: i64) {
    if let Some(entry) = future_table().remove(handle) {
        cancel_entry(entry);
    }
}

/// Convert an ABI future handle into an owned Rust `Future<Output = Result<i64, i64>>`.
pub struct HandleFuture {
    handle: i64,
    taken: bool,
}

impl HandleFuture {
    pub fn new(handle: i64) -> Self {
        Self {
            handle,
            taken: false,
        }
    }
}

impl Future for HandleFuture {
    type Output = Result<i64, i64>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let waker_handle = register_temp_waker(cx.waker().clone());
        let status = poll_future_handle(self.handle, waker_handle);
        unregister_temp_waker(waker_handle);
        match status {
            POLL_PENDING => Poll::Pending,
            POLL_READY => {
                self.taken = true;
                Poll::Ready(Ok(take_future_handle_result(self.handle)))
            }
            POLL_CANCELLED => {
                self.taken = true;
                drop_future_handle(self.handle);
                Poll::Ready(Err(POLL_CANCELLED))
            }
            _ => {
                self.taken = true;
                let err = take_future_handle_result(self.handle);
                Poll::Ready(Err(if err == 0 { POLL_PANICKED } else { err }))
            }
        }
    }
}

impl Drop for HandleFuture {
    fn drop(&mut self) {
        if !self.taken && self.handle != 0 {
            drop_future_handle(self.handle);
        }
    }
}

// ---------------------------------------------------------------------------
// Active Waker Registry (bridges Rust Waker <-> i64 C-ABI waker handle)
// ---------------------------------------------------------------------------

struct WakerRegistry {
    next_id: AtomicI64,
    wakers: Mutex<HashMap<i64, Waker>>,
}

fn waker_registry() -> &'static WakerRegistry {
    static REG: OnceLock<WakerRegistry> = OnceLock::new();
    REG.get_or_init(|| WakerRegistry {
        next_id: AtomicI64::new(1),
        wakers: Mutex::new(HashMap::new()),
    })
}

pub fn register_temp_waker(waker: Waker) -> i64 {
    let reg = waker_registry();
    let id = reg.next_id.fetch_add(1, Ordering::Relaxed);
    if let Ok(mut map) = reg.wakers.lock() {
        map.insert(id, waker);
    }
    id
}

pub fn unregister_temp_waker(handle: i64) {
    if handle != 0
        && let Ok(mut map) = waker_registry().wakers.lock()
    {
        map.remove(&handle);
    }
}

pub fn wake_by_handle(handle: i64) {
    if handle == 0 {
        return;
    }
    let waker = waker_registry()
        .wakers
        .lock()
        .ok()
        .and_then(|m| m.get(&handle).cloned());
    if let Some(w) = waker {
        w.wake();
    }
}

pub fn lookup_waker_or_noop(handle: i64) -> Waker {
    if handle != 0
        && let Ok(map) = waker_registry().wakers.lock()
        && let Some(w) = map.get(&handle)
    {
        return w.clone();
    }
    noop_waker()
}

pub fn noop_waker() -> Waker {
    use std::task::{RawWaker, RawWakerVTable};
    static VTABLE: RawWakerVTable = RawWakerVTable::new(
        |_| RawWaker::new(std::ptr::null(), &VTABLE),
        |_| {},
        |_| {},
        |_| {},
    );
    // SAFETY: No-op vtable never dereferences the null data pointer.
    unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) }
}
