//! Async-aware Synchronization Primitives:
//! - `AsyncMutex<T>`: strictly FIFO fair, cancellation-safe, zero spinlocks.
//! - `AsyncRwLock<T>`: writer-preferring fair, cancellation-safe, zero spinlocks.
//! - `AsyncSemaphore` + `SemaphorePermit`: FIFO fair permit limiter, cancellation-safe.
//! - `AsyncNotify`: lost-wakeup-free notification primitive (`notify_one`, `notify_waiters`).
//! - `AsyncBarrier`: reusable generation-based async barrier.
//! - `AsyncOnceCell<T>`: single async initialization with concurrent waiter wakeup.

use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::future::Future;
use std::ops::{Deref, DerefMut};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

static NEXT_SYNC_WAITER: AtomicU64 = AtomicU64::new(1);

// ===========================================================================
// AsyncSemaphore (FIFO Fair, Cancellation-Safe)
// ===========================================================================

struct SemWaiter {
    id: u64,
    permits: usize,
    granted: bool,
    waker: Waker,
}

struct SemState {
    available: usize,
    closed: bool,
    waiters: VecDeque<SemWaiter>,
}

/// Error returned when acquiring from a closed `AsyncSemaphore`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AcquireError;

/// FIFO-fair async counting semaphore.
pub struct AsyncSemaphore {
    state: Arc<Mutex<SemState>>,
}

impl AsyncSemaphore {
    pub fn new(permits: usize) -> Arc<Self> {
        Arc::new(Self {
            state: Arc::new(Mutex::new(SemState {
                available: permits,
                closed: false,
                waiters: VecDeque::new(),
            })),
        })
    }

    pub fn available_permits(&self) -> usize {
        self.state.lock().map(|s| s.available).unwrap_or(0)
    }

    pub fn try_acquire(self: &Arc<Self>, permits: usize) -> Option<SemaphorePermit> {
        let n = permits.max(1);
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.closed || !st.waiters.is_empty() || st.available < n {
            return None;
        }
        st.available -= n;
        Some(SemaphorePermit {
            sem: self.clone(),
            permits: n,
        })
    }

    pub fn acquire(self: &Arc<Self>) -> AcquireFuture {
        self.acquire_many(1)
    }

    pub fn acquire_many(self: &Arc<Self>, permits: usize) -> AcquireFuture {
        AcquireFuture {
            sem: self.clone(),
            permits: permits.max(1),
            waiter_id: None,
            acquired: false,
        }
    }

    /// Release `permits` back to the semaphore and wake eligible FIFO waiters.
    pub fn add_permits(&self, permits: usize) {
        if permits == 0 {
            return;
        }
        let to_wake = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.available = st.available.saturating_add(permits);
            Self::grant_waiters(&mut st)
        };
        for w in to_wake {
            w.wake();
        }
    }

    fn grant_waiters(st: &mut SemState) -> Vec<Waker> {
        let mut to_wake = Vec::new();
        for waiter in st.waiters.iter_mut() {
            if waiter.granted {
                continue;
            }
            if st.available >= waiter.permits {
                st.available -= waiter.permits;
                waiter.granted = true;
                to_wake.push(waiter.waker.clone());
            } else {
                // Strict FIFO fairness: stop at head waiter that cannot yet be satisfied.
                break;
            }
        }
        to_wake
    }

    pub fn close(&self) {
        let to_wake: Vec<Waker> = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.closed = true;
            st.waiters.drain(..).map(|w| w.waker).collect()
        };
        for w in to_wake {
            w.wake();
        }
    }
}

/// RAII permit returning permits to `AsyncSemaphore` on drop (prevents double-release).
pub struct SemaphorePermit {
    sem: Arc<AsyncSemaphore>,
    permits: usize,
}

impl SemaphorePermit {
    pub fn forget(mut self) {
        self.permits = 0;
    }
}

impl Drop for SemaphorePermit {
    fn drop(&mut self) {
        if self.permits > 0 {
            let n = self.permits;
            self.permits = 0;
            self.sem.add_permits(n);
        }
    }
}

/// Cancellation-safe future awaiting permits from `AsyncSemaphore`.
pub struct AcquireFuture {
    sem: Arc<AsyncSemaphore>,
    permits: usize,
    waiter_id: Option<u64>,
    acquired: bool,
}

impl Future for AcquireFuture {
    type Output = Result<SemaphorePermit, AcquireError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut st = this.sem.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = this.waiter_id
            && let Some(pos) = st.waiters.iter().position(|w| w.id == id)
        {
            if st.waiters[pos].granted {
                st.waiters.remove(pos);
                this.waiter_id = None;
                this.acquired = true;
                return Poll::Ready(Ok(SemaphorePermit {
                    sem: this.sem.clone(),
                    permits: this.permits,
                }));
            }
            if st.closed {
                st.waiters.remove(pos);
                this.waiter_id = None;
                return Poll::Ready(Err(AcquireError));
            }
            st.waiters[pos].waker = cx.waker().clone();
            return Poll::Pending;
        }

        if st.closed {
            return Poll::Ready(Err(AcquireError));
        }

        if st.waiters.is_empty() && st.available >= this.permits {
            st.available -= this.permits;
            this.acquired = true;
            return Poll::Ready(Ok(SemaphorePermit {
                sem: this.sem.clone(),
                permits: this.permits,
            }));
        }

        let id = NEXT_SYNC_WAITER.fetch_add(1, Ordering::Relaxed);
        st.waiters.push_back(SemWaiter {
            id,
            permits: this.permits,
            granted: false,
            waker: cx.waker().clone(),
        });
        this.waiter_id = Some(id);
        Poll::Pending
    }
}

impl Drop for AcquireFuture {
    fn drop(&mut self) {
        if !self.acquired
            && let Some(id) = self.waiter_id.take()
        {
            let to_wake = {
                let mut st = self.sem.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(pos) = st.waiters.iter().position(|w| w.id == id) {
                    let removed = st.waiters.remove(pos).expect("valid index");
                    if removed.granted {
                        // Return already-granted permits immediately to prevent permit leaks / deadlocks!
                        st.available = st.available.saturating_add(removed.permits);
                    }
                    AsyncSemaphore::grant_waiters(&mut st)
                } else {
                    Vec::new()
                }
            };
            for w in to_wake {
                w.wake();
            }
        }
    }
}

// ===========================================================================
// AsyncMutex<T> (FIFO Fair, Cancellation-Safe, Non-Spinning)
// ===========================================================================

/// Async-aware FIFO-fair mutual exclusion lock safe to hold across `.await` points.
pub struct AsyncMutex<T> {
    sem: Arc<AsyncSemaphore>,
    data: UnsafeCell<T>,
}

// SAFETY: `AsyncMutex<T>` guarantees exclusive `&mut T` access via its binary semaphore.
unsafe impl<T: Send> Send for AsyncMutex<T> {}
unsafe impl<T: Send> Sync for AsyncMutex<T> {}

impl<T> AsyncMutex<T> {
    pub fn new(value: T) -> Self {
        Self {
            sem: AsyncSemaphore::new(1),
            data: UnsafeCell::new(value),
        }
    }

    pub fn into_inner(self) -> T {
        self.data.into_inner()
    }

    pub fn try_lock(&self) -> Option<AsyncMutexGuard<'_, T>> {
        let permit = self.sem.try_acquire(1)?;
        Some(AsyncMutexGuard {
            mutex: self,
            _permit: permit,
        })
    }

    pub async fn lock(&self) -> AsyncMutexGuard<'_, T> {
        let permit = self
            .sem
            .acquire()
            .await
            .expect("AsyncMutex semaphore is never closed");
        AsyncMutexGuard {
            mutex: self,
            _permit: permit,
        }
    }
}

pub struct AsyncMutexGuard<'a, T> {
    mutex: &'a AsyncMutex<T>,
    _permit: SemaphorePermit,
}

impl<T> Deref for AsyncMutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: Holding `_permit` guarantees exclusive ownership of `self.mutex.data`.
        unsafe { &*self.mutex.data.get() }
    }
}

impl<T> DerefMut for AsyncMutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: Holding `_permit` guarantees exclusive mutable ownership of `self.mutex.data`.
        unsafe { &mut *self.mutex.data.get() }
    }
}

// ===========================================================================
// AsyncRwLock<T> (Writer-Preferring Fair, Cancellation-Safe)
// ===========================================================================

const MAX_RWLOCK_READERS: usize = 65_536;

/// Async-aware reader-writer lock backed by a FIFO semaphore (prevents writer starvation).
pub struct AsyncRwLock<T> {
    sem: Arc<AsyncSemaphore>,
    data: UnsafeCell<T>,
}

// SAFETY: Shared readers acquire 1 permit (allowing concurrent `&T`), while exclusive writers
// acquire all `MAX_RWLOCK_READERS` permits (guaranteeing sole `&mut T` access).
unsafe impl<T: Send + Sync> Send for AsyncRwLock<T> {}
unsafe impl<T: Send + Sync> Sync for AsyncRwLock<T> {}

impl<T> AsyncRwLock<T> {
    pub fn new(value: T) -> Self {
        Self {
            sem: AsyncSemaphore::new(MAX_RWLOCK_READERS),
            data: UnsafeCell::new(value),
        }
    }

    pub fn try_read(&self) -> Option<AsyncRwLockReadGuard<'_, T>> {
        let permit = self.sem.try_acquire(1)?;
        Some(AsyncRwLockReadGuard {
            lock: self,
            _permit: permit,
        })
    }

    pub async fn read(&self) -> AsyncRwLockReadGuard<'_, T> {
        let permit = self
            .sem
            .acquire_many(1)
            .await
            .expect("AsyncRwLock semaphore is never closed");
        AsyncRwLockReadGuard {
            lock: self,
            _permit: permit,
        }
    }

    pub fn try_write(&self) -> Option<AsyncRwLockWriteGuard<'_, T>> {
        let permit = self.sem.try_acquire(MAX_RWLOCK_READERS)?;
        Some(AsyncRwLockWriteGuard {
            lock: self,
            _permit: permit,
        })
    }

    pub async fn write(&self) -> AsyncRwLockWriteGuard<'_, T> {
        let permit = self
            .sem
            .acquire_many(MAX_RWLOCK_READERS)
            .await
            .expect("AsyncRwLock semaphore is never closed");
        AsyncRwLockWriteGuard {
            lock: self,
            _permit: permit,
        }
    }
}

pub struct AsyncRwLockReadGuard<'a, T> {
    lock: &'a AsyncRwLock<T>,
    _permit: SemaphorePermit,
}

impl<T> Deref for AsyncRwLockReadGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: At least 1 reader permit is held, so no writer holds all permits.
        unsafe { &*self.lock.data.get() }
    }
}

pub struct AsyncRwLockWriteGuard<'a, T> {
    lock: &'a AsyncRwLock<T>,
    _permit: SemaphorePermit,
}

impl<T> Deref for AsyncRwLockWriteGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: All `MAX_RWLOCK_READERS` permits are held exclusively.
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for AsyncRwLockWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: All `MAX_RWLOCK_READERS` permits are held exclusively.
        unsafe { &mut *self.lock.data.get() }
    }
}

// ===========================================================================
// AsyncNotify (Zero Lost Wakeups, Cancellation-Safe)
// ===========================================================================

struct NotifyState {
    stored_permit: bool,
    generation: u64,
    waiters: VecDeque<(u64, u64, bool, Waker)>, // (id, registered_gen, notified, waker)
}

/// Async notification primitive supporting single-waiter (`notify_one`) and broadcast (`notify_waiters`).
pub struct AsyncNotify {
    state: Mutex<NotifyState>,
}

impl AsyncNotify {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(NotifyState {
                stored_permit: false,
                generation: 0,
                waiters: VecDeque::new(),
            }),
        }
    }

    /// Wake one waiting task, or store a permit for the next task to call `notified().await`.
    pub fn notify_one(&self) {
        let waker = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut found = None;
            for entry in st.waiters.iter_mut() {
                if !entry.2 {
                    entry.2 = true;
                    found = Some(entry.3.clone());
                    break;
                }
            }
            if found.is_none() {
                st.stored_permit = true;
            }
            found
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    /// Wake all currently registered waiters.
    pub fn notify_waiters(&self) {
        let wakers: Vec<Waker> = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.generation = st.generation.saturating_add(1);
            let mut out = Vec::with_capacity(st.waiters.len());
            for entry in st.waiters.iter_mut() {
                if !entry.2 {
                    entry.2 = true;
                    out.push(entry.3.clone());
                }
            }
            out
        };
        for w in wakers {
            w.wake();
        }
    }

    pub fn notified(&self) -> NotifiedFuture<'_> {
        let initial_gen = self.state.lock().map(|s| s.generation).unwrap_or(0);
        NotifiedFuture {
            notify: self,
            initial_gen,
            waiter_id: None,
            completed: false,
        }
    }
}

impl Default for AsyncNotify {
    fn default() -> Self {
        Self::new()
    }
}

pub struct NotifiedFuture<'a> {
    notify: &'a AsyncNotify,
    initial_gen: u64,
    waiter_id: Option<u64>,
    completed: bool,
}

impl Future for NotifiedFuture<'_> {
    type Output = ();

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let this = self.get_mut();
        let mut st = this.notify.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(id) = this.waiter_id
            && let Some(pos) = st.waiters.iter().position(|w| w.0 == id)
        {
            if st.waiters[pos].2 {
                st.waiters.remove(pos);
                this.waiter_id = None;
                this.completed = true;
                return Poll::Ready(());
            }
            st.waiters[pos].3 = cx.waker().clone();
            return Poll::Pending;
        }

        if st.generation != this.initial_gen {
            this.completed = true;
            return Poll::Ready(());
        }

        if st.stored_permit {
            st.stored_permit = false;
            this.completed = true;
            return Poll::Ready(());
        }

        let id = NEXT_SYNC_WAITER.fetch_add(1, Ordering::Relaxed);
        let generation = st.generation;
        st.waiters
            .push_back((id, generation, false, cx.waker().clone()));
        this.waiter_id = Some(id);
        Poll::Pending
    }
}

impl Drop for NotifiedFuture<'_> {
    fn drop(&mut self) {
        if !self.completed
            && let Some(id) = self.waiter_id.take()
        {
            let forward = {
                let mut st = self.notify.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(pos) = st.waiters.iter().position(|w| w.0 == id) {
                    let removed = st.waiters.remove(pos).expect("valid index");
                    if removed.2 && removed.1 == st.generation {
                        // This waiter was specifically woken by `notify_one`; forward permit so no wakeup is lost.
                        let mut next_w = None;
                        for entry in st.waiters.iter_mut() {
                            if !entry.2 {
                                entry.2 = true;
                                next_w = Some(entry.3.clone());
                                break;
                            }
                        }
                        if next_w.is_none() {
                            st.stored_permit = true;
                        }
                        next_w
                    } else {
                        None
                    }
                } else {
                    None
                }
            };
            if let Some(w) = forward {
                w.wake();
            }
        }
    }
}

// ===========================================================================
// AsyncBarrier (Reusable Generation Barrier)
// ===========================================================================

struct BarrierState {
    count: usize,
    generation: u64,
    waiters: Vec<Waker>,
}

/// Reusable async barrier synchronizing `n` tasks per generation.
pub struct AsyncBarrier {
    parties: usize,
    state: Mutex<BarrierState>,
}

impl AsyncBarrier {
    pub fn new(parties: usize) -> Self {
        Self {
            parties: parties.max(1),
            state: Mutex::new(BarrierState {
                count: 0,
                generation: 0,
                waiters: Vec::new(),
            }),
        }
    }

    pub fn wait(&self) -> BarrierWaitFuture<'_> {
        BarrierWaitFuture {
            barrier: self,
            my_gen: None,
            completed: false,
        }
    }
}

pub struct BarrierWaitFuture<'a> {
    barrier: &'a AsyncBarrier,
    my_gen: Option<u64>,
    completed: bool,
}

impl Future for BarrierWaitFuture<'_> {
    /// Returns `true` for the single leader task that tripped the barrier, `false` for others.
    type Output = bool;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<bool> {
        let this = self.get_mut();
        if this.completed {
            return Poll::Ready(false);
        }
        let to_wake = {
            let mut st = this.barrier.state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(generation) = this.my_gen {
                if st.generation > generation {
                    this.completed = true;
                    return Poll::Ready(false);
                }
                if !st.waiters.iter().any(|w| w.will_wake(cx.waker())) {
                    st.waiters.push(cx.waker().clone());
                }
                return Poll::Pending;
            }
            st.count += 1;
            if st.count >= this.barrier.parties {
                st.count = 0;
                st.generation = st.generation.saturating_add(1);
                this.completed = true;
                std::mem::take(&mut st.waiters)
            } else {
                this.my_gen = Some(st.generation);
                if !st.waiters.iter().any(|w| w.will_wake(cx.waker())) {
                    st.waiters.push(cx.waker().clone());
                }
                return Poll::Pending;
            }
        };
        for w in to_wake {
            w.wake();
        }
        Poll::Ready(true)
    }
}

impl Drop for BarrierWaitFuture<'_> {
    fn drop(&mut self) {
        if !self.completed
            && let Some(generation) = self.my_gen
        {
            let mut st = self.barrier.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.generation == generation {
                st.count = st.count.saturating_sub(1);
            }
        }
    }
}

// ===========================================================================
// AsyncOnceCell<T>
// ===========================================================================

/// Async lazy once-initialization cell.
pub struct AsyncOnceCell<T> {
    init_lock: AsyncMutex<()>,
    value: Mutex<Option<T>>,
}

impl<T: Clone> AsyncOnceCell<T> {
    pub fn new() -> Self {
        Self {
            init_lock: AsyncMutex::new(()),
            value: Mutex::new(None),
        }
    }

    pub fn get(&self) -> Option<T> {
        self.value.lock().ok()?.clone()
    }

    pub async fn get_or_init<F, Fut>(&self, init: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        if let Some(v) = self.get() {
            return v;
        }
        let _guard = self.init_lock.lock().await;
        if let Some(v) = self.get() {
            return v;
        }
        let val = init().await;
        if let Ok(mut slot) = self.value.lock() {
            *slot = Some(val.clone());
        }
        val
    }
}

impl<T: Clone> Default for AsyncOnceCell<T> {
    fn default() -> Self {
        Self::new()
    }
}
