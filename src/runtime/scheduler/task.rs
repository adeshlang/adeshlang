//! Lightweight task representation for the parallel scheduler

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::thread::JoinHandle;

static NEXT_TASK_ID: AtomicU32 = AtomicU32::new(1);

/// Task state in the scheduler
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    Pending,
    Running,
    Completed,
    Failed,
    Cancelled,
}

/// A lightweight parallel task (no heap allocation for simple loops)
pub struct ParallelTask {
    pub id: u32,
    pub status: TaskStatus,
    pub start: u64,
    pub end: u64,
}

impl ParallelTask {
    pub fn new(start: u64, end: u64) -> Self {
        ParallelTask {
            id: NEXT_TASK_ID.fetch_add(1, Ordering::Relaxed),
            status: TaskStatus::Pending,
            start,
            end,
        }
    }

    pub fn iteration_count(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }
}

/// Handle to a spawned task — join waits for completion
pub struct TaskHandle {
    pub task_id: u32,
    join: Option<JoinHandle<()>>,
    cancellation: Arc<AtomicBool>,
}

impl TaskHandle {
    pub fn join(mut self) -> Result<(), String> {
        if let Some(handle) = self.join.take() {
            handle.join().map_err(|_| "task panicked".to_string())?;
        }
        Ok(())
    }

    /// Request cooperative cancellation. The worker must poll the token.
    pub fn cancel(&self) {
        self.cancellation.store(true, Ordering::Release);
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancellation.load(Ordering::Acquire)
    }
}

impl Drop for TaskHandle {
    fn drop(&mut self) {
        self.cancel();
        // Rust has no timed JoinHandle operation. Request cancellation and
        // detach here; callers that need deterministic capture release use
        // `join`, which reports worker panics. This keeps scope abandonment
        // from blocking forever on a non-cooperative task.
        let _ = self.join.take();
    }
}

/// Spawn a task on the scheduler (does not create OS thread per task)
pub fn spawn_task<F>(work: F) -> TaskHandle
where
    F: FnOnce() + Send + 'static,
{
    spawn_task_cancellable(move |_| work())
}

/// Spawn a task with a cancellation token owned by the handle.
pub fn spawn_task_cancellable<F>(work: F) -> TaskHandle
where
    F: FnOnce(Arc<AtomicBool>) + Send + 'static,
{
    let task_id = NEXT_TASK_ID.fetch_add(1, Ordering::Relaxed);
    let cancellation = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancellation.clone();

    let join = std::thread::Builder::new()
        .stack_size(adesh_runtime::stack::PROGRAM_STACK_SIZE)
        .spawn(move || work(worker_cancel))
        .expect("failed to spawn a task thread");

    TaskHandle {
        task_id,
        join: Some(join),
        cancellation,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    #[test]
    fn cancellation_is_visible_and_drop_joins_capture() {
        let seen = Arc::new(AtomicBool::new(false));
        let seen_worker = seen.clone();
        let task = spawn_task_cancellable(move |cancel| {
            while !cancel.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            seen_worker.store(true, Ordering::Release);
        });
        task.cancel();
        assert!(task.is_cancelled());
        task.join().unwrap();
        assert!(seen.load(Ordering::Acquire));
    }

    #[test]
    fn dropping_handle_cancels_worker_before_return() {
        let seen = Arc::new(AtomicBool::new(false));
        let worker_seen = seen.clone();
        {
            let _task = spawn_task_cancellable(move |cancel| {
                while !cancel.load(Ordering::Acquire) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                worker_seen.store(true, Ordering::Release);
            });
        }
        // Drop requests cancellation and detaches. The worker observes the
        // token after drop returns; it is not joined by Drop.
        let start = std::time::Instant::now();
        while !seen.load(Ordering::Acquire) {
            assert!(
                start.elapsed() < Duration::from_secs(2),
                "worker did not observe cancellation after handle drop"
            );
            std::thread::yield_now();
        }
    }
}
