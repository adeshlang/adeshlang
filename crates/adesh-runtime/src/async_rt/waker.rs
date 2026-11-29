//! Generation-safe, race-free Waker and wakeup infrastructure.
//!
//! Guarantees:
//! - Wakers hold an `Arc<dyn WakeTarget>` reference so they can NEVER dereference freed task memory.
//! - Generation identifiers reject stale wakeups after task completion, cancellation, or drop.
//! - Concurrent wakeups coalesce cleanly through atomic state transitions (no double-scheduling,
//!   no lost wakeups when waking during an active poll).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::task::{RawWaker, RawWakerVTable, Waker};

/// Trait implemented by scheduled tasks or parking waiters that can be woken safely across threads.
pub trait WakeTarget: Send + Sync + 'static {
    /// Wake the target associated with `generation`. Stale generations are ignored.
    fn wake_with_generation(&self, generation: u64);

    /// Current valid generation for stale-waker detection.
    fn current_generation(&self) -> u64;
}

/// Reference-counted, generation-tagged waker payload backing `std::task::Waker`.
struct WakerPayload {
    target: Arc<dyn WakeTarget>,
    generation: u64,
}

/// High-level Adesh waker handle with explicit generation validation and wake-by-ref support.
#[derive(Clone)]
pub struct TaskWaker {
    payload: Arc<WakerPayload>,
}

impl TaskWaker {
    /// Create a new generation-tagged waker bound to `target`.
    pub fn new(target: Arc<dyn WakeTarget>, generation: u64) -> Self {
        Self {
            payload: Arc::new(WakerPayload { target, generation }),
        }
    }

    /// Wake the target by consuming this handle.
    pub fn wake(self) {
        self.wake_by_ref();
    }

    /// Wake the target without consuming this handle.
    pub fn wake_by_ref(&self) {
        self.payload
            .target
            .wake_with_generation(self.payload.generation);
    }

    /// Returns true if the target's generation still matches this waker.
    pub fn is_live(&self) -> bool {
        self.payload.target.current_generation() == self.payload.generation
    }

    /// Generation captured when this waker was constructed.
    pub fn generation(&self) -> u64 {
        self.payload.generation
    }

    /// Convert into a standard `std::task::Waker`.
    pub fn into_std_waker(self) -> Waker {
        let raw_ptr = Arc::into_raw(self.payload) as *const ();
        // SAFETY: `WAKER_VTABLE` strictly maintains `Arc<WakerPayload>` reference counts:
        // `clone` increments via `Arc::increment_strong_count`, `wake` consumes via `Arc::from_raw`,
        // `wake_by_ref` borrows without decrementing, and `drop` decrements via `Arc::from_raw`.
        unsafe { Waker::from_raw(RawWaker::new(raw_ptr, &WAKER_VTABLE)) }
    }
}

unsafe fn waker_clone(data: *const ()) -> RawWaker {
    // SAFETY: `data` was created by `Arc::into_raw::<WakerPayload>` and remains valid while live.
    unsafe {
        Arc::increment_strong_count(data as *const WakerPayload);
    }
    RawWaker::new(data, &WAKER_VTABLE)
}

unsafe fn waker_wake(data: *const ()) {
    // SAFETY: `wake` takes ownership of one `Arc<WakerPayload>` refcount created by `into_raw`/`clone`.
    let payload = unsafe { Arc::from_raw(data as *const WakerPayload) };
    payload.target.wake_with_generation(payload.generation);
}

unsafe fn waker_wake_by_ref(data: *const ()) {
    // SAFETY: `data` points to a live `WakerPayload` with refcount >= 1 for the duration of this call.
    let payload = unsafe { &*(data as *const WakerPayload) };
    payload.target.wake_with_generation(payload.generation);
}

unsafe fn waker_drop(data: *const ()) {
    // SAFETY: `drop` releases the owned `Arc<WakerPayload>` refcount.
    let _ = unsafe { Arc::from_raw(data as *const WakerPayload) };
}

static WAKER_VTABLE: RawWakerVTable =
    RawWakerVTable::new(waker_clone, waker_wake, waker_wake_by_ref, waker_drop);

/// Monotonic generator for non-zero task/waker generation counters.
/// Uses checked wrapping avoidance (64-bit counter cannot wrap in practical lifetime;
/// saturates safely away from 0 if ever tested at u64::MAX).
pub struct GenerationCounter {
    next: AtomicU64,
}

impl GenerationCounter {
    pub const fn new() -> Self {
        Self {
            next: AtomicU64::new(1),
        }
    }

    #[inline]
    pub fn next(&self) -> u64 {
        loop {
            let cur = self.next.load(Ordering::Relaxed);
            let next = if cur >= u64::MAX - 1 { 1 } else { cur + 1 };
            if self
                .next
                .compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
            {
                return cur;
            }
        }
    }
}

impl Default for GenerationCounter {
    fn default() -> Self {
        Self::new()
    }
}

/// Condvar-backed thread parker implementing `WakeTarget` for `block_on` with zero busy-waiting.
pub struct ThreadParker {
    state: std::sync::Mutex<bool>,
    cv: std::sync::Condvar,
    generation: AtomicU64,
}

impl ThreadParker {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            state: std::sync::Mutex::new(false),
            cv: std::sync::Condvar::new(),
            generation: AtomicU64::new(1),
        })
    }

    pub fn waker(self: &Arc<Self>) -> Waker {
        let generation = self.generation.load(Ordering::Acquire);
        TaskWaker::new(self.clone(), generation).into_std_waker()
    }

    /// Park the current thread until woken (no busy-spin).
    pub fn park(&self) {
        let mut notified = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !*notified {
            notified = self.cv.wait(notified).unwrap_or_else(|e| e.into_inner());
        }
        *notified = false;
    }

    /// Park up to `timeout`, returning true if woken before expiration.
    pub fn park_timeout(&self, timeout: std::time::Duration) -> bool {
        let mut notified = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if *notified {
            *notified = false;
            return true;
        }
        let (mut guard, _) = self
            .cv
            .wait_timeout(notified, timeout)
            .unwrap_or_else(|e| e.into_inner());
        if *guard {
            *guard = false;
            true
        } else {
            false
        }
    }

    /// Invalidate all existing wakers after `block_on` exits.
    pub fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::Release);
    }
}

impl WakeTarget for ThreadParker {
    fn wake_with_generation(&self, generation: u64) {
        if self.generation.load(Ordering::Acquire) != generation {
            return;
        }
        let mut notified = self.state.lock().unwrap_or_else(|e| e.into_inner());
        *notified = true;
        self.cv.notify_one();
    }

    fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}
