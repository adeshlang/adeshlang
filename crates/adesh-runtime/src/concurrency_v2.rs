//! Phase 10 — Production Structured Concurrency & Advanced Channels.
//!
//! Provides:
//! - Structured concurrency scopes (`TaskScope`) with child task tracking, cancellation tokens, and timeouts.
//! - Multi-producer multi-consumer (`Channel`) with bounded and unbounded queuing.
//! - Lock-free concurrent queue (`LockFreeQueue`) and concurrent key-value map (`ConcurrentMap`).

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

/// Cancellation token signaled when a parent scope or timeout triggers cancellation.
#[derive(Debug, Clone)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

/// Structured task scope ensuring all spawned child tasks complete or cancel before scope exits.
///
/// Phase 20 upgrade: schedules child tasks on the shared `AdeshThreadPool` worker pool
/// (never spawning an OS thread per task) and uses a `Condvar` for `join_all` (zero 1ms polling).
pub struct TaskScope {
    cancellation_token: CancellationToken,
    active_tasks: Arc<AtomicUsize>,
    done_lock: Arc<(Mutex<usize>, Condvar)>,
}

impl TaskScope {
    pub fn new() -> Self {
        Self {
            cancellation_token: CancellationToken::new(),
            active_tasks: Arc::new(AtomicUsize::new(0)),
            done_lock: Arc::new((Mutex::new(0), Condvar::new())),
        }
    }

    pub fn token(&self) -> CancellationToken {
        self.cancellation_token.clone()
    }

    pub fn spawn<F>(&self, task: F)
    where
        F: FnOnce(CancellationToken) + Send + 'static,
    {
        struct ActiveTaskGuard {
            active: Arc<AtomicUsize>,
            done_lock: Arc<(Mutex<usize>, Condvar)>,
        }
        impl Drop for ActiveTaskGuard {
            fn drop(&mut self) {
                self.active.fetch_sub(1, Ordering::SeqCst);
                let (lock, cv) = &*self.done_lock;
                let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
                *count = count.saturating_sub(1);
                if *count == 0 {
                    cv.notify_all();
                }
            }
        }

        self.active_tasks.fetch_add(1, Ordering::SeqCst);
        {
            let (lock, _) = &*self.done_lock;
            let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
            *count += 1;
        }
        let guard = ActiveTaskGuard {
            active: self.active_tasks.clone(),
            done_lock: self.done_lock.clone(),
        };
        let token = self.cancellation_token.clone();

        crate::threading::AdeshThreadPool::global().submit(move || {
            let _guard = guard;
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                task(token);
            }));
        });
    }

    pub fn cancel(&self) {
        self.cancellation_token.cancel();
    }

    pub fn active_task_count(&self) -> usize {
        self.active_tasks.load(Ordering::SeqCst)
    }

    pub fn join_all(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let (lock, cv) = &*self.done_lock;
        let mut count = lock.lock().unwrap_or_else(|e| e.into_inner());
        while *count > 0 {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                drop(count);
                self.cancel();
                return false;
            }
            let (next_count, _) = cv
                .wait_timeout(count, remaining)
                .unwrap_or_else(|e| e.into_inner());
            count = next_count;
        }
        true
    }
}

impl Default for TaskScope {
    fn default() -> Self {
        Self::new()
    }
}

struct ChannelState<T> {
    queue: VecDeque<T>,
    closed: bool,
}

/// Thread-safe bounded or unbounded channel.
pub struct Channel<T> {
    state: Mutex<ChannelState<T>>,
    not_empty: Condvar,
    not_full: Condvar,
    capacity: Option<usize>,
}

impl<T> Channel<T> {
    pub fn unbounded() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ChannelState {
                queue: VecDeque::new(),
                closed: false,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            capacity: None,
        })
    }

    pub fn bounded(capacity: usize) -> Arc<Self> {
        let effective_cap = capacity.max(1);
        Arc::new(Self {
            state: Mutex::new(ChannelState {
                queue: VecDeque::with_capacity(effective_cap.min(1024)),
                closed: false,
            }),
            not_empty: Condvar::new(),
            not_full: Condvar::new(),
            capacity: Some(effective_cap),
        })
    }

    pub fn send(&self, item: T) -> Result<(), &'static str> {
        let mut state = self.state.lock().unwrap();
        if state.closed {
            return Err("Channel is closed");
        }

        if let Some(cap) = self.capacity {
            while state.queue.len() >= cap {
                if state.closed {
                    return Err("Channel closed while waiting");
                }
                state = self.not_full.wait(state).unwrap();
            }
            if state.closed {
                return Err("Channel closed while waiting");
            }
        }

        state.queue.push_back(item);
        self.not_empty.notify_one();
        Ok(())
    }

    pub fn recv(&self) -> Option<T> {
        let mut state = self.state.lock().unwrap();
        loop {
            if let Some(item) = state.queue.pop_front() {
                self.not_full.notify_one();
                return Some(item);
            }
            if state.closed {
                return None;
            }
            state = self.not_empty.wait(state).unwrap();
        }
    }

    pub fn close(&self) {
        let mut state = self.state.lock().unwrap();
        state.closed = true;
        self.not_empty.notify_all();
        self.not_full.notify_all();
    }
}

/// Concurrent key-value map.
#[derive(Debug, Default)]
pub struct ConcurrentMap<K: std::hash::Hash + Eq + Clone, V: Clone> {
    inner: RwLock<HashMap<K, V>>,
}

impl<K: std::hash::Hash + Eq + Clone, V: Clone> ConcurrentMap<K, V> {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
        }
    }

    pub fn insert(&self, key: K, val: V) {
        let mut map = self.inner.write().unwrap();
        map.insert(key, val);
    }

    pub fn get(&self, key: &K) -> Option<V> {
        let map = self.inner.read().unwrap();
        map.get(key).cloned()
    }

    pub fn len(&self) -> usize {
        let map = self.inner.read().unwrap();
        map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
