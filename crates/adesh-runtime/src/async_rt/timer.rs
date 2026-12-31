//! Monotonic Min-Heap Timer Reactor and Time Management (`sleep`, `sleep_until`,
//! `timeout`, `interval`, `Deadline`).
//!
//! Architecture:
//! - Uses `std::time::Instant` (monotonic clock — never wall clock).
//! - Single dedicated driver thread parked via `Condvar::wait_timeout` until the exact
//!   earliest deadline (ZERO thread-per-timer, ZERO busy-waiting).
//! - O(log N) registration and O(1) lazy cancellation with generation validation.
//! - Hard configurable timer cap (`MAX_ACTIVE_TIMERS`) and checked deadline arithmetic
//!   to prevent integer overflow and timer exhaustion DoS.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::async_rt::diagnostics::{TraceEventKind, global_metrics};

/// Maximum concurrent active timers allowed to prevent unbounded memory exhaustion.
pub const MAX_ACTIVE_TIMERS: usize = 262_144;

/// Maximum permitted single sleep duration (~100 years) to guard against Instant overflow.
pub const MAX_TIMER_DURATION: Duration = Duration::from_secs(100 * 365 * 24 * 3600);

/// Error returned when a `timeout()` expires before its inner future completes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Elapsed;

impl std::fmt::Display for Elapsed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "operation timed out")
    }
}

impl std::error::Error for Elapsed {}

/// Explicit monotonic deadline wrapper.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Deadline {
    instant: Instant,
}

impl Deadline {
    /// Construct a deadline `duration` from now, saturating safely at `MAX_TIMER_DURATION`.
    pub fn after(duration: Duration) -> Self {
        let clamped = duration.min(MAX_TIMER_DURATION);
        let instant = Instant::now()
            .checked_add(clamped)
            .unwrap_or_else(Instant::now);
        Self { instant }
    }

    pub fn at(instant: Instant) -> Self {
        Self { instant }
    }

    pub fn instant(&self) -> Instant {
        self.instant
    }

    pub fn is_expired(&self) -> bool {
        Instant::now() >= self.instant
    }

    pub fn remaining(&self) -> Duration {
        self.instant.saturating_duration_since(Instant::now())
    }
}

struct TimerEntry {
    deadline: Instant,
    id: u64,
}

impl PartialEq for TimerEntry {
    fn eq(&self, other: &Self) -> bool {
        self.deadline == other.deadline && self.id == other.id
    }
}

impl Eq for TimerEntry {}

impl PartialOrd for TimerEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for TimerEntry {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.deadline
            .cmp(&other.deadline)
            .then_with(|| self.id.cmp(&other.id))
    }
}

struct TimerState {
    heap: BinaryHeap<Reverse<TimerEntry>>,
    // Only live registrations own a waker. Stale deadlines carry no task.
    live: HashMap<u64, Waker>,
}

/// Shared monotonic timer reactor driven by a single Condvar-parked thread.
pub struct TimerReactor {
    state: Arc<Mutex<TimerState>>,
    cv: Arc<Condvar>,
    shutdown: Arc<AtomicBool>,
    next_id: AtomicU64,
    max_timers: usize,
    driver: Mutex<Option<JoinHandle<()>>>,
}

impl TimerReactor {
    pub fn new() -> Self {
        Self::with_limit(MAX_ACTIVE_TIMERS)
    }

    pub fn with_limit(max_timers: usize) -> Self {
        let state = Arc::new(Mutex::new(TimerState {
            heap: BinaryHeap::new(),
            live: HashMap::new(),
        }));
        let cv = Arc::new(Condvar::new());
        let shutdown = Arc::new(AtomicBool::new(false));

        let st_clone = state.clone();
        let cv_clone = cv.clone();
        let sd_clone = shutdown.clone();

        let driver = thread::Builder::new()
            .name("adesh-timer-reactor".to_string())
            .spawn(move || timer_driver_loop(st_clone, cv_clone, sd_clone))
            .expect("failed to spawn adesh timer reactor thread");

        Self {
            state,
            cv,
            shutdown,
            next_id: AtomicU64::new(1),
            max_timers: max_timers.max(16),
            driver: Mutex::new(Some(driver)),
        }
    }

    /// Register a waker to fire at `deadline`. Returns `Some(timer_id)` or `None` if limit exceeded.
    pub fn register(&self, deadline: Instant, waker: Waker) -> Option<u64> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.shutdown.load(Ordering::Acquire) {
            drop(st);
            waker.wake();
            return None;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        if st.live.len() >= self.max_timers {
            return None;
        }
        let earlier = st
            .heap
            .peek()
            .map(|Reverse(e)| deadline < e.deadline)
            .unwrap_or(true);
        st.heap.push(Reverse(TimerEntry { deadline, id }));
        st.live.insert(id, waker);
        global_metrics()
            .active_timers
            .fetch_add(1, Ordering::Relaxed);
        global_metrics().trace(id, 0, TraceEventKind::TimerRegistered);
        if earlier {
            self.cv.notify_one();
        }
        Some(id)
    }

    /// Cancel a previously registered timer ID in O(1) amortized time.
    pub fn cancel(&self, id: u64) {
        if id == 0 {
            return;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(waker) = st.live.remove(&id) {
            // Bound stale deadlines even behind a long-lived first timer.
            if st.heap.len() > 2 * st.live.len() + 64 {
                let TimerState { heap, live } = &mut *st;
                heap.retain(|Reverse(entry)| live.contains_key(&entry.id));
            }
            drop(st);
            drop(waker);
            let _ = global_metrics().active_timers.try_update(
                Ordering::Relaxed,
                Ordering::Relaxed,
                |v| Some(v.saturating_sub(1)),
            );
            global_metrics()
                .cancelled_timers
                .fetch_add(1, Ordering::Relaxed);
            global_metrics().trace(id, 0, TraceEventKind::TimerCancelled);
        }
    }

    /// Number of currently live (non-cancelled, non-fired) timers.
    pub fn active_count(&self) -> usize {
        self.state.lock().map(|s| s.live.len()).unwrap_or(0)
    }

    /// Shut down the timer reactor, waking all pending timers so tasks can exit cleanly.
    pub fn shutdown(&self) {
        // Change the wait predicate under the driver's mutex, then release
        // it before joining the driver or invoking arbitrary wake callbacks.
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if self.shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        drop(state);
        self.cv.notify_all();
        if let Ok(mut drv) = self.driver.lock()
            && let Some(handle) = drv.take()
        {
            let _ = handle.join();
        }
        // Drain and wake any remaining timers so no future hangs after shutdown.
        let remaining: Vec<Waker> = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut out = Vec::with_capacity(st.live.len());
            while let Some(Reverse(entry)) = st.heap.pop() {
                if let Some(waker) = st.live.remove(&entry.id) {
                    out.push(waker);
                }
            }
            out
        };
        global_metrics()
            .active_timers
            .fetch_sub(remaining.len(), Ordering::Relaxed);
        for w in remaining {
            w.wake();
        }
    }
}

impl Default for TimerReactor {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for TimerReactor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn timer_driver_loop(state: Arc<Mutex<TimerState>>, cv: Arc<Condvar>, shutdown: Arc<AtomicBool>) {
    loop {
        let mut to_wake: Vec<(u64, Waker)> = Vec::new();
        {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                // Prune cancelled entries at top of heap.
                while let Some(Reverse(top)) = st.heap.peek() {
                    if !st.live.contains_key(&top.id) {
                        st.heap.pop();
                    } else {
                        break;
                    }
                }

                let now = Instant::now();
                while let Some(Reverse(top)) = st.heap.peek() {
                    if top.deadline <= now {
                        let Reverse(entry) = st.heap.pop().expect("peeked Some");
                        if let Some(waker) = st.live.remove(&entry.id) {
                            to_wake.push((entry.id, waker));
                        }
                    } else {
                        break;
                    }
                }

                if !to_wake.is_empty() {
                    break;
                }
                if shutdown.load(Ordering::Acquire) {
                    return;
                }

                if let Some(Reverse(next)) = st.heap.peek() {
                    let wait_dur = next.deadline.saturating_duration_since(Instant::now());
                    if wait_dur.is_zero() {
                        continue;
                    }
                    let (guard, _) = cv
                        .wait_timeout(st, wait_dur)
                        .unwrap_or_else(|e| e.into_inner());
                    st = guard;
                } else {
                    st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            }
        }

        for (id, waker) in to_wake {
            let _ = global_metrics().active_timers.try_update(
                Ordering::Relaxed,
                Ordering::Relaxed,
                |v| Some(v.saturating_sub(1)),
            );
            global_metrics()
                .fired_timers
                .fetch_add(1, Ordering::Relaxed);
            global_metrics().trace(id, 0, TraceEventKind::TimerFired);
            waker.wake();
        }
    }
}

/// Process-wide monotonic timer reactor singleton.
pub fn global_timer_reactor() -> &'static TimerReactor {
    static REACTOR: OnceLock<TimerReactor> = OnceLock::new();
    REACTOR.get_or_init(TimerReactor::new)
}

/// Future resolving after a monotonic `Deadline`.
/// Automatically cancels its reactor registration when dropped early.
pub struct SleepFuture {
    reactor: &'static TimerReactor,
    deadline: Instant,
    timer_id: Option<u64>,
    completed: bool,
}

impl SleepFuture {
    pub fn until(deadline: Instant) -> Self {
        Self {
            reactor: global_timer_reactor(),
            deadline,
            timer_id: None,
            completed: false,
        }
    }

    pub fn for_duration(duration: Duration) -> Self {
        Self::until(Deadline::after(duration).instant())
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }
}

impl Future for SleepFuture {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.completed || Instant::now() >= self.deadline {
            self.completed = true;
            if let Some(id) = self.timer_id.take() {
                self.reactor.cancel(id);
            }
            return Poll::Ready(());
        }
        // Re-register with latest waker (handles task migration / waker replacement).
        if let Some(old_id) = self.timer_id.take() {
            self.reactor.cancel(old_id);
        }
        self.timer_id = self.reactor.register(self.deadline, cx.waker().clone());
        // Re-check deadline after registration.
        if Instant::now() >= self.deadline {
            if let Some(id) = self.timer_id.take() {
                self.reactor.cancel(id);
            }
            self.completed = true;
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

impl Drop for SleepFuture {
    fn drop(&mut self) {
        if let Some(id) = self.timer_id.take() {
            self.reactor.cancel(id);
        }
    }
}

/// Sleep asynchronously for `duration` using the monotonic timer reactor.
pub fn sleep(duration: Duration) -> SleepFuture {
    SleepFuture::for_duration(duration)
}

/// Sleep asynchronously until monotonic `deadline`.
pub fn sleep_until(deadline: Instant) -> SleepFuture {
    SleepFuture::until(deadline)
}

/// Future wrapping an inner future with a monotonic timeout deadline.
pub struct TimeoutFuture<F> {
    future: Pin<Box<F>>,
    sleep: SleepFuture,
}

impl<F: Future> Future for TimeoutFuture<F> {
    type Output = Result<F::Output, Elapsed>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Poll::Ready(val) = self.future.as_mut().poll(cx) {
            return Poll::Ready(Ok(val));
        }
        if Pin::new(&mut self.sleep).poll(cx).is_ready() {
            return Poll::Ready(Err(Elapsed));
        }
        Poll::Pending
    }
}

/// Run `future` with a maximum `duration` deadline.
pub fn timeout<F: Future>(duration: Duration, future: F) -> TimeoutFuture<F> {
    TimeoutFuture {
        future: Box::pin(future),
        sleep: sleep(duration),
    }
}

/// Drift-compensated periodic async interval timer.
pub struct Interval {
    period: Duration,
    next_tick: Instant,
}

impl Interval {
    pub fn new(period: Duration) -> Self {
        let clamped = period
            .max(Duration::from_micros(100))
            .min(MAX_TIMER_DURATION);
        Self {
            period: clamped,
            next_tick: Instant::now() + clamped,
        }
    }

    /// Wait until the next interval tick, advancing monotonically without cumulative drift.
    pub async fn tick(&mut self) -> Instant {
        let target = self.next_tick;
        sleep_until(target).await;
        let now = Instant::now();
        let mut next = target.checked_add(self.period).unwrap_or(now);
        if next <= now {
            next = now.checked_add(self.period).unwrap_or(now);
        }
        self.next_tick = next;
        now
    }
}

/// Create a periodic async interval.
pub fn interval(period: Duration) -> Interval {
    Interval::new(period)
}
