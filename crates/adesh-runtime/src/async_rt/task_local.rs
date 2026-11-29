//! Task-local storage and context propagation independent of OS thread-local storage.
//!
//! Because tasks may migrate between worker threads across suspension points,
//! task-local values are owned by the task's `TaskContext` and swapped into the
//! active worker slot only for the duration of a single `poll()` via an RAII guard.
//! On drop or panic unwind, the previous context is restored cleanly, guaranteeing
//! zero cross-task leakage even under panics.

use std::any::Any;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Unique key identifying a typed or C-ABI task-local slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TaskLocalKey(pub u64);

static NEXT_LOCAL_KEY: AtomicU64 = AtomicU64::new(1);

impl TaskLocalKey {
    /// Allocate a globally unique task-local key.
    pub fn new() -> Self {
        Self(NEXT_LOCAL_KEY.fetch_add(1, Ordering::Relaxed))
    }
}

impl Default for TaskLocalKey {
    fn default() -> Self {
        Self::new()
    }
}

/// Metadata and storage migrating with a task across worker threads.
pub struct TaskContext {
    pub task_id: u64,
    pub parent_task_id: Option<u64>,
    pub trace_id: u64,
    values: Mutex<HashMap<u64, Arc<dyn Any + Send + Sync>>>,
    raw_slots: Mutex<HashMap<u64, i64>>,
}

impl TaskContext {
    pub fn new(task_id: u64, parent_task_id: Option<u64>, trace_id: u64) -> Arc<Self> {
        Arc::new(Self {
            task_id,
            parent_task_id,
            trace_id,
            values: Mutex::new(HashMap::new()),
            raw_slots: Mutex::new(HashMap::new()),
        })
    }

    /// Create a child context inheriting parent's `trace_id` and copying raw slots
    /// (for scoped context propagation) while maintaining isolated mutations.
    pub fn derive_child(&self, child_task_id: u64) -> Arc<Self> {
        let cloned_values = self
            .values
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default();
        let cloned_raw = self
            .raw_slots
            .lock()
            .map(|m| m.clone())
            .unwrap_or_default();
        Arc::new(Self {
            task_id: child_task_id,
            parent_task_id: Some(self.task_id),
            trace_id: self.trace_id,
            values: Mutex::new(cloned_values),
            raw_slots: Mutex::new(cloned_raw),
        })
    }

    pub fn set<T: Send + Sync + 'static>(&self, key: TaskLocalKey, value: T) {
        if let Ok(mut map) = self.values.lock() {
            map.insert(key.0, Arc::new(value));
        }
    }

    pub fn get<T: Send + Sync + 'static>(&self, key: TaskLocalKey) -> Option<Arc<T>> {
        let guard = self.values.lock().ok()?;
        let val = guard.get(&key.0)?.clone();
        val.downcast::<T>().ok()
    }

    pub fn remove(&self, key: TaskLocalKey) -> bool {
        self.values
            .lock()
            .ok()
            .and_then(|mut m| m.remove(&key.0))
            .is_some()
    }

    pub fn set_raw(&self, key: u64, value: i64) {
        if let Ok(mut map) = self.raw_slots.lock() {
            map.insert(key, value);
        }
    }

    pub fn get_raw(&self, key: u64) -> Option<i64> {
        self.raw_slots.lock().ok()?.get(&key).copied()
    }

    pub fn remove_raw(&self, key: u64) -> Option<i64> {
        self.raw_slots.lock().ok()?.remove(&key)
    }
}

thread_local! {
    static ACTIVE_TASK_CONTEXT: RefCell<Option<Arc<TaskContext>>> = const { RefCell::new(None) };
}

/// RAII guard installing a `TaskContext` for the duration of one task poll.
/// Automatically restores the prior context on normal exit or panic unwind.
pub struct TaskContextGuard {
    previous: Option<Arc<TaskContext>>,
}

impl TaskContextGuard {
    pub fn enter(ctx: Arc<TaskContext>) -> Self {
        let previous = ACTIVE_TASK_CONTEXT.with(|slot| slot.borrow_mut().replace(ctx));
        Self { previous }
    }
}

impl Drop for TaskContextGuard {
    fn drop(&mut self) {
        let prev = self.previous.take();
        ACTIVE_TASK_CONTEXT.with(|slot| {
            *slot.borrow_mut() = prev;
        });
    }
}

/// Return the currently polling task's `TaskContext`, if running inside an async task.
pub fn current_task_context() -> Option<Arc<TaskContext>> {
    ACTIVE_TASK_CONTEXT.with(|slot| slot.borrow().clone())
}

/// Return the current task's ID, or `0` if called outside an async task.
pub fn current_task_id() -> u64 {
    current_task_context().map(|c| c.task_id).unwrap_or(0)
}

/// Set a typed value in the current task's local storage. Returns `false` if outside a task.
pub fn task_local_set<T: Send + Sync + 'static>(key: TaskLocalKey, value: T) -> bool {
    if let Some(ctx) = current_task_context() {
        ctx.set(key, value);
        true
    } else {
        false
    }
}

/// Read a typed value from the current task's local storage.
pub fn task_local_get<T: Send + Sync + 'static>(key: TaskLocalKey) -> Option<Arc<T>> {
    current_task_context()?.get::<T>(key)
}

/// Set an `i64` slot in the current task's local storage (for C-ABI / Adesh code).
pub fn task_local_set_raw(key: u64, value: i64) -> bool {
    if let Some(ctx) = current_task_context() {
        ctx.set_raw(key, value);
        true
    } else {
        false
    }
}

/// Read an `i64` slot from the current task's local storage (for C-ABI / Adesh code).
pub fn task_local_get_raw(key: u64) -> Option<i64> {
    current_task_context()?.get_raw(key)
}
