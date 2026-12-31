//! Native AdeshLang Async Executor, Work-Stealing Multithreaded Scheduler,
//! Task Lifecycle State Machine, and Bounded Blocking Pool.
//!
//! Task Lifecycle:
//! ```text
//! CREATED -> SCHEDULED -> RUNNING
//!                           |-> PENDING -> WOKEN -> SCHEDULED
//!                           |-> COMPLETED
//!                           |-> FAILED (panic contained via catch_unwind)
//!                           |-> CANCELLED
//! ```
//!
//! Wakeup Race Guarantees:
//! - Waking while `RUNNING` sets `FLAG_NOTIFIED`; when `poll` returns `Pending`,
//!   the worker immediately re-schedules the task instead of parking it (zero lost wakeups).
//! - Concurrent wakeups while `SCHEDULED` or `WOKEN` coalesce via atomic CAS (zero double-scheduling).
//! - Stale wakers carrying an outdated generation are rejected in O(1) without touching task state.

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::thread::{self, JoinHandle as ThreadJoinHandle};
use std::time::{Duration, Instant};

use crate::async_rt::diagnostics::{RuntimeMetrics, TraceEventKind, global_metrics};
use crate::async_rt::future::{
    AbiPoll, DynAbiFuture, HandleFuture, POLL_CANCELLED, POLL_PANICKED, register_abi_future,
};
use crate::async_rt::task_local::{TaskContext, TaskContextGuard, current_task_context};
use crate::async_rt::waker::{GenerationCounter, TaskWaker, ThreadParker, WakeTarget};

static NEXT_TASK_ID: AtomicU64 = AtomicU64::new(1);
static GEN_COUNTER: GenerationCounter = GenerationCounter::new();

/// Unique identifier for an asynchronous task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TaskId(pub u64);

/// Explicit observable lifecycle state of a runtime task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u64)]
pub enum TaskState {
    Created = 0,
    Scheduled = 1,
    Running = 2,
    Pending = 3,
    Woken = 4,
    Completed = 5,
    Failed = 6,
    Cancelled = 7,
}

impl TaskState {
    fn from_bits(bits: u64) -> Self {
        match bits & STATE_MASK {
            0 => Self::Created,
            1 => Self::Scheduled,
            2 => Self::Running,
            3 => Self::Pending,
            4 => Self::Woken,
            5 => Self::Completed,
            6 => Self::Failed,
            _ => Self::Cancelled,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

const STATE_MASK: u64 = 0x0F;
const FLAG_NOTIFIED: u64 = 1 << 4;
const FLAG_CANCEL_REQUESTED: u64 = 1 << 5;

/// Error returned when awaiting a `JoinHandle<T>` whose task did not complete normally.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinError {
    Cancelled(TaskId),
    Panicked { task_id: TaskId, message: String },
    RuntimeShutdown(TaskId),
}

impl std::fmt::Display for JoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JoinError::Cancelled(id) => write!(f, "task {} was cancelled", id.0),
            JoinError::Panicked { task_id, message } => {
                write!(f, "task {} panicked: {}", task_id.0, message)
            }
            JoinError::RuntimeShutdown(id) => {
                write!(f, "runtime shut down before task {} completed", id.0)
            }
        }
    }
}

impl std::error::Error for JoinError {}

/// Error returned when spawning a task is rejected due to backpressure or shutdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnError {
    RuntimeShutdown,
    CapacityExceeded,
}

impl std::fmt::Display for SpawnError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SpawnError::RuntimeShutdown => write!(f, "async runtime has shut down"),
            SpawnError::CapacityExceeded => write!(f, "async runtime task/queue capacity exceeded"),
        }
    }
}

impl std::error::Error for SpawnError {}

/// Execution mode for `AsyncRuntime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutorMode {
    /// Drives tasks on the calling thread inside `block_on` / `run_until_stalled`.
    CurrentThread,
    /// Single dedicated background worker thread.
    SingleThread,
    /// Multi-threaded work-stealing worker pool.
    MultiThread,
}

/// Configuration and resource limits for `AsyncRuntime`.
#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub mode: ExecutorMode,
    pub worker_threads: usize,
    pub max_tasks: usize,
    pub max_queue_depth: usize,
    pub blocking_threads: usize,
    pub max_blocking_queue: usize,
    pub enable_work_stealing: bool,
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        let cpus = thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(2, 16);
        Self {
            mode: ExecutorMode::MultiThread,
            worker_threads: cpus,
            max_tasks: 65_536,
            max_queue_depth: 65_536,
            blocking_threads: cpus.clamp(2, 8),
            max_blocking_queue: 4_096,
            enable_work_stealing: true,
        }
    }
}

impl RuntimeConfig {
    pub fn current_thread() -> Self {
        Self {
            mode: ExecutorMode::CurrentThread,
            worker_threads: 0,
            ..Self::default()
        }
    }

    pub fn single_thread() -> Self {
        Self {
            mode: ExecutorMode::SingleThread,
            worker_threads: 1,
            enable_work_stealing: false,
            ..Self::default()
        }
    }

    pub fn multi_thread(workers: usize) -> Self {
        Self {
            mode: ExecutorMode::MultiThread,
            worker_threads: workers.max(1),
            ..Self::default()
        }
    }
}

// ---------------------------------------------------------------------------
// Join state shared between ScheduledTask and JoinHandle<T>
// ---------------------------------------------------------------------------

struct JoinSlot<T> {
    outcome: Mutex<Option<Result<T, JoinError>>>,
    waiter: Mutex<Option<Waker>>,
    done_cv: Condvar,
}

impl<T> JoinSlot<T> {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            outcome: Mutex::new(None),
            waiter: Mutex::new(None),
            done_cv: Condvar::new(),
        })
    }

    fn complete(&self, value: Result<T, JoinError>) {
        {
            let mut out = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
            if out.is_some() {
                return;
            }
            *out = Some(value);
        }
        self.done_cv.notify_all();
        if let Ok(mut w) = self.waiter.lock()
            && let Some(waker) = w.take()
        {
            waker.wake();
        }
    }

    fn is_finished(&self) -> bool {
        self.outcome.lock().map(|g| g.is_some()).unwrap_or(true)
    }

    fn poll_join(&self, cx: &mut Context<'_>) -> Poll<Result<T, JoinError>> {
        {
            let mut out = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(res) = out.take() {
                return Poll::Ready(res);
            }
        }
        {
            let mut w = self.waiter.lock().unwrap_or_else(|e| e.into_inner());
            *w = Some(cx.waker().clone());
        }
        // Re-check after registering waker to avoid lost wakeup race.
        let mut out = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(res) = out.take() {
            Poll::Ready(res)
        } else {
            Poll::Pending
        }
    }

    fn join_blocking(&self) -> Result<T, JoinError> {
        let mut out = self.outcome.lock().unwrap_or_else(|e| e.into_inner());
        while out.is_none() {
            out = self.done_cv.wait(out).unwrap_or_else(|e| e.into_inner());
        }
        out.take().expect("outcome verified Some")
    }
}

pub(crate) type TaskAbort = Arc<dyn Fn() + Send + Sync>;

/// Join future for a spawned ABI task. Cancelling or dropping it aborts the
/// task so the coroutine frame is dropped and owned locals are destroyed.
struct SpawnJoinFuture {
    join: JoinHandle<Result<i64, i64>>,
    finished: bool,
}

impl SpawnJoinFuture {
    fn abort_task(&self) {
        self.join.abort();
    }
}

impl Future for SpawnJoinFuture {
    type Output = i64;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match Pin::new(&mut self.join).poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(Ok(val))) => {
                self.finished = true;
                Poll::Ready(val)
            }
            Poll::Ready(Ok(Err(code))) => {
                self.finished = true;
                Poll::Ready(code)
            }
            Poll::Ready(Err(JoinError::Cancelled(_))) => {
                self.finished = true;
                Poll::Ready(POLL_CANCELLED)
            }
            Poll::Ready(Err(JoinError::Panicked { .. } | JoinError::RuntimeShutdown(_))) => {
                self.finished = true;
                Poll::Ready(POLL_PANICKED)
            }
        }
    }
}

impl Drop for SpawnJoinFuture {
    fn drop(&mut self) {
        if !self.finished {
            self.abort_task();
        }
    }
}

impl DynAbiFuture for SpawnJoinFuture {
    fn poll_abi(&mut self, _waker_handle: i64, waker: &Waker) -> AbiPoll {
        let mut cx = Context::from_waker(waker);
        match Pin::new(self).poll(&mut cx) {
            Poll::Pending => AbiPoll::Pending,
            Poll::Ready(POLL_CANCELLED) => AbiPoll::Cancelled,
            Poll::Ready(POLL_PANICKED) => AbiPoll::Panicked(POLL_PANICKED),
            Poll::Ready(value) => AbiPoll::Ready(value),
        }
    }

    fn cancel(&mut self) {
        if !self.finished {
            self.abort_task();
        }
    }
}

/// Handle to a spawned asynchronous task allowing awaiting completion or cooperative cancellation.
pub struct JoinHandle<T> {
    id: TaskId,
    slot: Arc<JoinSlot<T>>,
    cancel_fn: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl<T> JoinHandle<T> {
    pub fn id(&self) -> TaskId {
        self.id
    }

    pub fn is_finished(&self) -> bool {
        self.slot.is_finished()
    }

    /// Request cooperative cancellation of the associated task.
    pub fn abort(&self) {
        if let Some(cancel) = &self.cancel_fn {
            cancel();
        }
    }

    pub(crate) fn abort_handle(&self) -> Option<Arc<dyn Fn() + Send + Sync>> {
        self.cancel_fn.clone()
    }

    /// Block the current OS thread until the task finishes (for sync callers).
    pub fn join_blocking(self) -> Result<T, JoinError> {
        self.slot.join_blocking()
    }
}

impl<T: Unpin> Future for JoinHandle<T> {
    type Output = Result<T, JoinError>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.slot.poll_join(cx)
    }
}

// ---------------------------------------------------------------------------
// Internal ScheduledTask & Work-Stealing Queue Core
// ---------------------------------------------------------------------------

type BoxedTaskFuture = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;
type CancelCallback = Box<dyn FnOnce() + Send>;
type PanicCallback = Box<dyn FnOnce(String) + Send>;

struct ScheduledTask {
    id: TaskId,
    generation: AtomicU64,
    state: AtomicU64,
    enqueued_at_ns: AtomicU64,
    context: Arc<TaskContext>,
    future: Mutex<Option<BoxedTaskFuture>>,
    on_cancel: Mutex<Option<CancelCallback>>,
    on_panic: Mutex<Option<PanicCallback>>,
    scheduler: Arc<SchedulerCore>,
}

impl ScheduledTask {
    fn request_cancel(self: &Arc<Self>) {
        loop {
            let cur = self.state.load(Ordering::Acquire);
            let st = TaskState::from_bits(cur);
            if st.is_terminal() {
                return;
            }
            if st == TaskState::Running {
                // Mark cancel requested; worker will finalize after poll returns.
                if self
                    .state
                    .compare_exchange_weak(
                        cur,
                        cur | FLAG_CANCEL_REQUESTED,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    return;
                }
                continue;
            }
            // Directly transition Created / Scheduled / Pending / Woken -> Cancelled.
            if self
                .state
                .compare_exchange_weak(
                    cur,
                    TaskState::Cancelled as u64 | FLAG_CANCEL_REQUESTED,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                if st == TaskState::Pending {
                    self.scheduler
                        .metrics
                        .pending_tasks
                        .fetch_sub(1, Ordering::Relaxed);
                }
                self.finalize_cancelled();
                return;
            }
        }
    }

    fn finalize_cancelled(&self) {
        self.generation.fetch_add(1, Ordering::Release);
        if let Ok(mut fut) = self.future.lock() {
            *fut = None;
        }
        self.scheduler
            .metrics
            .cancelled_tasks
            .fetch_add(1, Ordering::Relaxed);
        self.scheduler
            .metrics
            .active_tasks
            .fetch_sub(1, Ordering::Relaxed);
        self.scheduler
            .metrics
            .trace(self.id.0, 0, TraceEventKind::TaskCancelled);
        // Join completion can synchronously wake an observer of these counters.
        let callback = self.on_cancel.lock().ok().and_then(|mut cb| cb.take());
        if let Some(f) = callback {
            f();
        }
    }

    fn poll_on_worker(self: &Arc<Self>, worker_id: usize) {
        // Transition SCHEDULED | WOKEN -> RUNNING (clearing FLAG_NOTIFIED).
        loop {
            let cur = self.state.load(Ordering::Acquire);
            let st = TaskState::from_bits(cur);
            if st.is_terminal() {
                return;
            }
            if (cur & FLAG_CANCEL_REQUESTED) != 0 {
                if self
                    .state
                    .compare_exchange_weak(
                        cur,
                        TaskState::Cancelled as u64 | FLAG_CANCEL_REQUESTED,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    )
                    .is_ok()
                {
                    if st == TaskState::Pending {
                        self.scheduler
                            .metrics
                            .pending_tasks
                            .fetch_sub(1, Ordering::Relaxed);
                    }
                    self.finalize_cancelled();
                    return;
                }
                continue;
            }
            if st != TaskState::Scheduled && st != TaskState::Woken {
                // Already running or pending without wakeup.
                return;
            }
            if self
                .state
                .compare_exchange_weak(
                    cur,
                    TaskState::Running as u64,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                )
                .is_ok()
            {
                break;
            }
        }

        let now_ns = self.scheduler.monotonic_ns();
        let enq_ns = self.enqueued_at_ns.load(Ordering::Relaxed);
        if enq_ns > 0 && now_ns >= enq_ns {
            self.scheduler
                .metrics
                .record_schedule_latency_ns(now_ns - enq_ns);
        }

        let generation = self.generation.load(Ordering::Acquire);
        let waker = TaskWaker::new(self.clone(), generation).into_std_waker();
        let mut cx = Context::from_waker(&waker);

        self.scheduler
            .metrics
            .poll_count
            .fetch_add(1, Ordering::Relaxed);
        self.scheduler
            .metrics
            .trace(self.id.0, worker_id, TraceEventKind::TaskPollStart);

        let poll_start = Instant::now();
        let _ctx_guard = TaskContextGuard::enter(self.context.clone());

        let poll_outcome = {
            let mut guard = self.future.lock().unwrap_or_else(|e| e.into_inner());
            match guard.as_mut() {
                Some(fut) => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    fut.as_mut().poll(&mut cx)
                })),
                None => Ok(Poll::Ready(())),
            }
        };

        let poll_elapsed_ns = poll_start.elapsed().as_nanos() as u64;
        self.scheduler
            .metrics
            .total_poll_time_ns
            .fetch_add(poll_elapsed_ns, Ordering::Relaxed);

        match poll_outcome {
            Ok(Poll::Ready(())) => {
                self.generation.fetch_add(1, Ordering::Release);
                self.state
                    .store(TaskState::Completed as u64, Ordering::Release);
                if let Ok(mut guard) = self.future.lock() {
                    *guard = None;
                }
                self.scheduler
                    .metrics
                    .completed_tasks
                    .fetch_add(1, Ordering::Relaxed);
                self.scheduler
                    .metrics
                    .active_tasks
                    .fetch_sub(1, Ordering::Relaxed);
                self.scheduler
                    .metrics
                    .trace(self.id.0, worker_id, TraceEventKind::TaskPollReady);
            }
            Ok(Poll::Pending) => {
                self.scheduler
                    .metrics
                    .trace(self.id.0, worker_id, TraceEventKind::TaskPollPending);
                loop {
                    let cur = self.state.load(Ordering::Acquire);
                    if (cur & FLAG_CANCEL_REQUESTED) != 0 {
                        if self
                            .state
                            .compare_exchange_weak(
                                cur,
                                TaskState::Cancelled as u64 | FLAG_CANCEL_REQUESTED,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_ok()
                        {
                            self.finalize_cancelled();
                            return;
                        }
                        continue;
                    }
                    if (cur & FLAG_NOTIFIED) != 0 {
                        // Woken during poll: immediately reschedule!
                        if self
                            .state
                            .compare_exchange_weak(
                                cur,
                                TaskState::Scheduled as u64,
                                Ordering::AcqRel,
                                Ordering::Acquire,
                            )
                            .is_ok()
                        {
                            self.scheduler.enqueue(self.clone(), Some(worker_id));
                            return;
                        }
                        continue;
                    }
                    if self
                        .state
                        .compare_exchange_weak(
                            cur,
                            TaskState::Pending as u64,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        self.scheduler
                            .metrics
                            .pending_tasks
                            .fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                }
            }
            Err(panic_payload) => {
                let msg = extract_panic_message(panic_payload);
                self.generation.fetch_add(1, Ordering::Release);
                self.state
                    .store(TaskState::Failed as u64, Ordering::Release);
                if let Ok(mut guard) = self.future.lock() {
                    *guard = None;
                }
                self.scheduler
                    .metrics
                    .failed_tasks
                    .fetch_add(1, Ordering::Relaxed);
                self.scheduler
                    .metrics
                    .active_tasks
                    .fetch_sub(1, Ordering::Relaxed);
                self.scheduler
                    .metrics
                    .trace(self.id.0, worker_id, TraceEventKind::TaskPanicked);
                // Join completion can synchronously wake an observer of these counters.
                let callback = self.on_panic.lock().ok().and_then(|mut cb| cb.take());
                if let Some(f) = callback {
                    f(msg);
                }
            }
        }
    }
}

impl WakeTarget for ScheduledTask {
    fn wake_with_generation(&self, generation: u64) {
        if self.generation.load(Ordering::Acquire) != generation {
            return;
        }
        self.scheduler
            .metrics
            .wakeup_count
            .fetch_add(1, Ordering::Relaxed);

        loop {
            let cur = self.state.load(Ordering::Acquire);
            let st = TaskState::from_bits(cur);
            if st.is_terminal() {
                return;
            }
            match st {
                TaskState::Scheduled | TaskState::Woken => {
                    // Already queued; coalesce duplicate wakeup.
                    self.scheduler
                        .metrics
                        .coalesced_wakeups
                        .fetch_add(1, Ordering::Relaxed);
                    return;
                }
                TaskState::Running => {
                    if (cur & FLAG_NOTIFIED) != 0 {
                        self.scheduler
                            .metrics
                            .coalesced_wakeups
                            .fetch_add(1, Ordering::Relaxed);
                        return;
                    }
                    if self
                        .state
                        .compare_exchange_weak(
                            cur,
                            cur | FLAG_NOTIFIED,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        self.scheduler
                            .metrics
                            .trace(self.id.0, 0, TraceEventKind::TaskWoken);
                        return;
                    }
                }
                TaskState::Pending | TaskState::Created => {
                    if self
                        .state
                        .compare_exchange_weak(
                            cur,
                            TaskState::Woken as u64,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_ok()
                    {
                        if st == TaskState::Pending {
                            self.scheduler
                                .metrics
                                .pending_tasks
                                .fetch_sub(1, Ordering::Relaxed);
                        }
                        self.scheduler
                            .metrics
                            .trace(self.id.0, 0, TraceEventKind::TaskWoken);
                        // Look up Arc<ScheduledTask> from registry to enqueue.
                        self.scheduler.reschedule_by_id(self.id);
                        return;
                    }
                }
                TaskState::Completed | TaskState::Failed | TaskState::Cancelled => return,
            }
        }
    }

    fn current_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}

fn extract_panic_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "async task panicked".to_string()
    }
}

struct SchedulerCore {
    config: RuntimeConfig,
    global_queue: Mutex<VecDeque<Arc<ScheduledTask>>>,
    local_queues: Vec<Mutex<VecDeque<Arc<ScheduledTask>>>>,
    task_registry: Mutex<std::collections::HashMap<TaskId, std::sync::Weak<ScheduledTask>>>,
    park_lock: Mutex<usize>, // counts pending wakeups / work signals
    park_cv: Condvar,
    shutdown: AtomicBool,
    origin: Instant,
    metrics: Arc<RuntimeMetrics>,
}

impl SchedulerCore {
    fn new(config: RuntimeConfig, metrics: Arc<RuntimeMetrics>) -> Arc<Self> {
        let local_count = config.worker_threads;
        let mut local_queues = Vec::with_capacity(local_count);
        for _ in 0..local_count {
            local_queues.push(Mutex::new(VecDeque::new()));
        }
        metrics
            .worker_count
            .store(config.worker_threads, Ordering::Relaxed);
        Arc::new(Self {
            config,
            global_queue: Mutex::new(VecDeque::new()),
            local_queues,
            task_registry: Mutex::new(std::collections::HashMap::new()),
            park_lock: Mutex::new(0),
            park_cv: Condvar::new(),
            shutdown: AtomicBool::new(false),
            origin: Instant::now(),
            metrics,
        })
    }

    #[inline]
    fn monotonic_ns(&self) -> u64 {
        self.origin.elapsed().as_nanos() as u64
    }

    fn enqueue(&self, task: Arc<ScheduledTask>, preferred_worker: Option<usize>) {
        if self.shutdown.load(Ordering::Acquire) {
            task.request_cancel();
            return;
        }
        task.enqueued_at_ns
            .store(self.monotonic_ns(), Ordering::Relaxed);
        self.metrics.trace(
            task.id.0,
            preferred_worker.unwrap_or(0),
            TraceEventKind::TaskScheduled,
        );

        if let Some(wid) = preferred_worker
            && wid < self.local_queues.len()
            && let Ok(mut lq) = self.local_queues[wid].lock()
        {
            lq.push_back(task);
            self.metrics.queue_depth.fetch_add(1, Ordering::Relaxed);
            self.notify_worker();
            return;
        }

        if let Ok(mut gq) = self.global_queue.lock() {
            gq.push_back(task);
            self.metrics.queue_depth.fetch_add(1, Ordering::Relaxed);
        }
        self.notify_worker();
    }

    fn reschedule_by_id(&self, id: TaskId) {
        let task = self
            .task_registry
            .lock()
            .ok()
            .and_then(|map| map.get(&id).and_then(|w| w.upgrade()));
        if let Some(t) = task {
            self.enqueue(t, None);
        }
    }

    fn notify_worker(&self) {
        if let Ok(mut count) = self.park_lock.lock() {
            *count = count.saturating_add(1);
            self.park_cv.notify_one();
        }
    }

    fn notify_all(&self) {
        if let Ok(mut count) = self.park_lock.lock() {
            *count = count.saturating_add(1);
            self.park_cv.notify_all();
        }
    }

    /// Pop next task for worker `worker_id` using local queue -> global injection -> work stealing.
    fn next_task_for_worker(&self, worker_id: usize, tick: u64) -> Option<Arc<ScheduledTask>> {
        // Every 61 ticks check the global queue first to ensure fairness and prevent starvation.
        if tick.is_multiple_of(61)
            && let Some(task) = self.pop_global()
        {
            return Some(task);
        }

        // 1. Pop from worker-local queue (FIFO for fairness).
        if worker_id < self.local_queues.len()
            && let Ok(mut lq) = self.local_queues[worker_id].lock()
            && let Some(task) = lq.pop_front()
        {
            self.dec_queue_depth();
            return Some(task);
        }

        // 2. Pop from global queue (pull a small batch into local queue when multi-threaded).
        if let Some(task) = self.pop_global() {
            return Some(task);
        }

        // 3. Work stealing from sibling workers if enabled.
        if self.config.enable_work_stealing && self.local_queues.len() > 1 {
            let n = self.local_queues.len();
            let start = (worker_id + 1 + (tick as usize % (n - 1))) % n;
            for offset in 0..n {
                let victim = (start + offset) % n;
                if victim == worker_id {
                    continue;
                }
                if let Ok(mut vq) = self.local_queues[victim].try_lock()
                    && let Some(stolen) = vq.pop_back()
                {
                    self.dec_queue_depth();
                    self.metrics.steal_count.fetch_add(1, Ordering::Relaxed);
                    return Some(stolen);
                }
            }
        }

        None
    }

    fn pop_global(&self) -> Option<Arc<ScheduledTask>> {
        let mut gq = self.global_queue.lock().ok()?;
        let task = gq.pop_front()?;
        self.dec_queue_depth();
        Some(task)
    }

    #[inline]
    fn dec_queue_depth(&self) {
        let _ = self
            .metrics
            .queue_depth
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                Some(v.saturating_sub(1))
            });
    }

    fn prune_completed_registry(&self) {
        if let Ok(mut reg) = self.task_registry.lock()
            && reg.len() > 1024
        {
            reg.retain(|_, v| v.strong_count() > 0);
        }
    }
}

// ---------------------------------------------------------------------------
// Bounded Blocking Pool (keeps blocking I/O & CPU work off async workers)
// ---------------------------------------------------------------------------

type BlockingJob = Box<dyn FnOnce() + Send + 'static>;

struct BlockingPoolInner {
    queue: Mutex<VecDeque<BlockingJob>>,
    cv: Condvar,
    shutdown: AtomicBool,
    max_queue: usize,
    metrics: Arc<RuntimeMetrics>,
}

/// Dedicated bounded thread pool for blocking operations (file I/O, blocking FFI, CPU jobs).
pub struct BlockingPool {
    inner: Arc<BlockingPoolInner>,
    workers: Mutex<Vec<ThreadJoinHandle<()>>>,
}

impl BlockingPool {
    pub fn new(num_threads: usize, max_queue: usize, metrics: Arc<RuntimeMetrics>) -> Self {
        crate::typed_array::leave_single_thread();
        let inner = Arc::new(BlockingPoolInner {
            queue: Mutex::new(VecDeque::new()),
            cv: Condvar::new(),
            shutdown: AtomicBool::new(false),
            max_queue: max_queue.max(16),
            metrics,
        });

        let mut workers = Vec::with_capacity(num_threads);
        for idx in 0..num_threads {
            let shared = inner.clone();
            let handle = thread::Builder::new()
                .name(format!("adesh-blocking-{}", idx))
                .stack_size(crate::stack::PROGRAM_STACK_SIZE)
                .spawn(move || {
                    loop {
                        let job = {
                            let mut q = shared.queue.lock().unwrap_or_else(|e| e.into_inner());
                            while q.is_empty() && !shared.shutdown.load(Ordering::Acquire) {
                                q = shared.cv.wait(q).unwrap_or_else(|e| e.into_inner());
                            }
                            if let Some(j) = q.pop_front() {
                                j
                            } else if shared.shutdown.load(Ordering::Acquire) {
                                break;
                            } else {
                                continue;
                            }
                        };
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
                    }
                })
                .expect("failed to spawn adesh blocking worker thread");
            workers.push(handle);
        }

        Self {
            inner,
            workers: Mutex::new(workers),
        }
    }

    /// Submit a blocking closure onto the blocking pool, returning an async `JoinHandle<T>`.
    ///
    /// Note: Once dispatched to an OS thread, cancellation is cooperative only — if cancelled
    /// before execution begins the closure is skipped, otherwise it runs to completion.
    pub fn spawn_blocking<F, T>(&self, f: F) -> Result<JoinHandle<T>, SpawnError>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        if self.inner.shutdown.load(Ordering::Acquire) {
            return Err(SpawnError::RuntimeShutdown);
        }

        let id = TaskId(NEXT_TASK_ID.fetch_add(1, Ordering::Relaxed));
        let slot = JoinSlot::new();
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancelled_clone = cancelled.clone();
        let slot_clone = slot.clone();

        let job: BlockingJob = Box::new(move || {
            if cancelled_clone.load(Ordering::Acquire) {
                slot_clone.complete(Err(JoinError::Cancelled(id)));
                return;
            }
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
                Ok(val) => slot_clone.complete(Ok(val)),
                Err(payload) => slot_clone.complete(Err(JoinError::Panicked {
                    task_id: id,
                    message: extract_panic_message(payload),
                })),
            }
        });

        {
            let mut q = self.inner.queue.lock().unwrap_or_else(|e| e.into_inner());
            // Admission and worker exit must agree on the last accepted job.
            if self.inner.shutdown.load(Ordering::Acquire) {
                return Err(SpawnError::RuntimeShutdown);
            }
            if q.len() >= self.inner.max_queue {
                return Err(SpawnError::CapacityExceeded);
            }
            q.push_back(job);
            self.inner
                .metrics
                .blocking_tasks
                .fetch_add(1, Ordering::Relaxed);
        }
        self.inner.cv.notify_one();

        let cancel_flag = cancelled;
        Ok(JoinHandle {
            id,
            slot,
            cancel_fn: Some(Arc::new(move || {
                cancel_flag.store(true, Ordering::Release);
            })),
        })
    }

    pub fn shutdown(&self) {
        // Serialize with the worker's predicate check and Condvar::wait.
        // Otherwise the last notification can precede the worker parking.
        {
            let _queue = self.inner.queue.lock().unwrap_or_else(|e| e.into_inner());
            self.inner.shutdown.store(true, Ordering::Release);
        }
        self.inner.cv.notify_all();
        if let Ok(mut ws) = self.workers.lock() {
            for handle in ws.drain(..) {
                let _ = handle.join();
            }
        }
    }
}

impl Drop for BlockingPool {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ---------------------------------------------------------------------------
// Production AsyncRuntime (SingleThread / CurrentThread / MultiThread)
// ---------------------------------------------------------------------------

/// Native AdeshLang Async Runtime supporting single-thread, current-thread, and
/// multithreaded work-stealing execution, plus a dedicated bounded blocking pool.
pub struct AsyncRuntime {
    core: Arc<SchedulerCore>,
    blocking_pool: Arc<BlockingPool>,
    workers: Mutex<Vec<ThreadJoinHandle<()>>>,
}

impl AsyncRuntime {
    /// Construct a new async runtime with the supplied configuration.
    pub fn new(config: RuntimeConfig) -> Self {
        Self::with_metrics(config, Arc::new(RuntimeMetrics::new()))
    }

    /// Construct a new async runtime attached to a specific `RuntimeMetrics` sink.
    pub fn with_metrics(config: RuntimeConfig, metrics: Arc<RuntimeMetrics>) -> Self {
        let blocking_threads = config.blocking_threads.max(1);
        let max_blocking_queue = config.max_blocking_queue;
        let core = SchedulerCore::new(config.clone(), metrics.clone());
        let blocking_pool = Arc::new(BlockingPool::new(
            blocking_threads,
            max_blocking_queue,
            metrics.clone(),
        ));

        let mut workers = Vec::with_capacity(config.worker_threads);
        if config.mode != ExecutorMode::CurrentThread {
            for worker_id in 0..config.worker_threads {
                let c = core.clone();
                let handle = thread::Builder::new()
                    .name(format!("adesh-async-worker-{}", worker_id))
                    .stack_size(crate::stack::PROGRAM_STACK_SIZE)
                    .spawn(move || worker_loop(c, worker_id))
                    .expect("failed to spawn adesh async worker thread");
                workers.push(handle);
            }
        }
        metrics.trace(0, 0, TraceEventKind::ExecutorStarted);

        Self {
            core,
            blocking_pool,
            workers: Mutex::new(workers),
        }
    }

    /// Access the runtime's lock-free diagnostics metrics.
    pub fn metrics(&self) -> &Arc<RuntimeMetrics> {
        &self.core.metrics
    }

    /// Spawn a typed future onto the runtime with backpressure checking.
    pub fn try_spawn<F, T>(&self, future: F) -> Result<JoinHandle<T>, SpawnError>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        if self.core.shutdown.load(Ordering::Acquire) {
            return Err(SpawnError::RuntimeShutdown);
        }
        let active = self.core.metrics.active_tasks.load(Ordering::Relaxed);
        let qdepth = self.core.metrics.queue_depth.load(Ordering::Relaxed);
        if active >= self.core.config.max_tasks || qdepth >= self.core.config.max_queue_depth {
            return Err(SpawnError::CapacityExceeded);
        }

        let id = TaskId(NEXT_TASK_ID.fetch_add(1, Ordering::Relaxed));
        let slot = JoinSlot::new();
        let slot_done = slot.clone();
        let slot_cancel = slot.clone();
        let slot_panic = slot.clone();

        let wrapped = async move {
            let output = future.await;
            slot_done.complete(Ok(output));
        };

        let ctx = match current_task_context() {
            Some(parent) => parent.derive_child(id.0),
            None => TaskContext::new(id.0, None, id.0),
        };

        let task = Arc::new(ScheduledTask {
            id,
            generation: AtomicU64::new(GEN_COUNTER.next()),
            state: AtomicU64::new(TaskState::Scheduled as u64),
            enqueued_at_ns: AtomicU64::new(0),
            context: ctx,
            future: Mutex::new(Some(Box::pin(wrapped))),
            on_cancel: Mutex::new(Some(Box::new(move || {
                slot_cancel.complete(Err(JoinError::Cancelled(id)));
            }))),
            on_panic: Mutex::new(Some(Box::new(move |msg| {
                slot_panic.complete(Err(JoinError::Panicked {
                    task_id: id,
                    message: msg,
                }));
            }))),
            scheduler: self.core.clone(),
        });

        self.core.prune_completed_registry();
        if let Ok(mut reg) = self.core.task_registry.lock() {
            reg.insert(id, Arc::downgrade(&task));
        }

        self.core
            .metrics
            .spawned_tasks
            .fetch_add(1, Ordering::Relaxed);
        self.core
            .metrics
            .active_tasks
            .fetch_add(1, Ordering::Relaxed);
        self.core
            .metrics
            .trace(id.0, 0, TraceEventKind::TaskSpawned);

        let task_for_cancel = task.clone();
        self.core.enqueue(task, None);

        Ok(JoinHandle {
            id,
            slot,
            cancel_fn: Some(Arc::new(move || {
                task_for_cancel.request_cancel();
            })),
        })
    }

    /// Spawn a future onto the runtime, panicking only if runtime capacity is exceeded or shut down.
    pub fn spawn<F, T>(&self, future: F) -> JoinHandle<T>
    where
        F: Future<Output = T> + Send + 'static,
        T: Send + 'static,
    {
        self.try_spawn(future)
            .expect("failed to spawn async task on runtime")
    }

    /// Spawn a blocking closure onto the dedicated bounded blocking pool.
    pub fn spawn_blocking<F, T>(&self, f: F) -> Result<JoinHandle<T>, SpawnError>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        self.blocking_pool.spawn_blocking(f)
    }

    /// Spawn a C-ABI future handle onto the runtime and return a new C-ABI join-future handle.
    pub fn spawn_abi_handle(&self, future_handle: i64) -> i64 {
        self.spawn_abi_child(future_handle).map_or(0, |(id, _)| id)
    }

    /// Scope cancellation must target the task, leaving its join future
    /// pending until the worker has released the coroutine frame.
    pub(crate) fn spawn_abi_child(&self, future_handle: i64) -> Option<(i64, TaskAbort)> {
        let join = self.try_spawn(HandleFuture::new(future_handle)).ok()?;
        let abort = join
            .abort_handle()
            .expect("scheduled tasks support cancellation");
        let id = register_abi_future(Box::new(SpawnJoinFuture {
            join,
            finished: false,
        }));
        Some((id, abort))
    }

    /// Drive a root future to completion on the calling thread using real Condvar parking
    /// (zero busy-waiting). In `CurrentThread` mode, also drains spawned tasks cooperatively.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        let mut pinned = std::pin::pin!(future);
        let parker = ThreadParker::new();
        let waker = parker.waker();
        let mut cx = Context::from_waker(&waker);

        let root_id = NEXT_TASK_ID.fetch_add(1, Ordering::Relaxed);
        let root_ctx = TaskContext::new(root_id, None, root_id);

        let result = loop {
            let poll_res = {
                let _guard = TaskContextGuard::enter(root_ctx.clone());
                pinned.as_mut().poll(&mut cx)
            };
            if let Poll::Ready(out) = poll_res {
                break out;
            }
            if self.core.config.mode == ExecutorMode::CurrentThread {
                if self.drive_current_thread_once() {
                    continue;
                }
                // Wait briefly or until woken by timer/IO/other thread.
                parker.park_timeout(Duration::from_millis(5));
            } else {
                parker.park();
            }
        };

        parker.invalidate();
        result
    }

    /// In `CurrentThread` mode, poll one queued task if available. Returns true if a task ran.
    pub fn drive_current_thread_once(&self) -> bool {
        if let Some(task) = self.core.pop_global() {
            task.poll_on_worker(0);
            true
        } else {
            false
        }
    }

    /// Drain all currently runnable tasks in `CurrentThread` mode until stalled.
    pub fn run_until_stalled(&self) -> usize {
        let mut ran = 0usize;
        while let Some(task) = self.core.pop_global() {
            task.poll_on_worker(0);
            ran += 1;
        }
        ran
    }

    /// Return the current number of active (non-terminal) tasks.
    pub fn active_tasks(&self) -> usize {
        self.core.metrics.active_tasks.load(Ordering::Relaxed)
    }

    /// Gracefully shut down the runtime: cancels queued tasks, wakes all workers, and joins threads.
    pub fn shutdown(&self) {
        if self.core.shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        self.core
            .metrics
            .trace(0, 0, TraceEventKind::ExecutorShutdown);

        // Drain and cancel any unexecuted queued tasks cleanly.
        if let Ok(mut gq) = self.core.global_queue.lock() {
            while let Some(task) = gq.pop_front() {
                self.core.dec_queue_depth();
                task.request_cancel();
            }
        }
        for lq_lock in &self.core.local_queues {
            if let Ok(mut lq) = lq_lock.lock() {
                while let Some(task) = lq.pop_front() {
                    self.core.dec_queue_depth();
                    task.request_cancel();
                }
            }
        }
        let pending_tasks: Vec<Arc<ScheduledTask>> = {
            if let Ok(mut reg) = self.core.task_registry.lock() {
                reg.drain().filter_map(|(_, w)| w.upgrade()).collect()
            } else {
                Vec::new()
            }
        };
        for task in pending_tasks {
            task.request_cancel();
        }

        self.core.notify_all();
        if let Ok(mut ws) = self.workers.lock() {
            for h in ws.drain(..) {
                let _ = h.join();
            }
        }
        self.blocking_pool.shutdown();
    }
}

impl Drop for AsyncRuntime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker_loop(core: Arc<SchedulerCore>, worker_id: usize) {
    let mut tick: u64 = 0;
    loop {
        if let Some(task) = core.next_task_for_worker(worker_id, tick) {
            tick = tick.wrapping_add(1);
            task.poll_on_worker(worker_id);
            continue;
        }

        if core.shutdown.load(Ordering::Acquire) {
            break;
        }

        // Park on Condvar until work arrives or shutdown is signaled (zero busy-wait).
        let mut guard = core.park_lock.lock().unwrap_or_else(|e| e.into_inner());
        if *guard > 0 {
            *guard -= 1;
            continue;
        }
        if core.shutdown.load(Ordering::Acquire) {
            break;
        }
        // Double-check global queue before sleeping to eliminate missed wakeup window.
        let has_global = core
            .global_queue
            .lock()
            .map(|q| !q.is_empty())
            .unwrap_or(false);
        if has_global {
            continue;
        }
        let _ = core
            .park_cv
            .wait_timeout(guard, Duration::from_millis(25))
            .unwrap_or_else(|e| e.into_inner());
    }
}

/// Process-wide default multithreaded runtime (lazily initialized on first native async use).
pub fn global_runtime() -> &'static AsyncRuntime {
    static GLOBAL: OnceLock<AsyncRuntime> = OnceLock::new();
    GLOBAL.get_or_init(|| {
        let mut cfg = RuntimeConfig::default();
        if let Ok(val) = std::env::var("ADESH_ASYNC_WORKERS")
            && let Ok(n) = val.parse::<usize>()
            && n >= 1
        {
            cfg.worker_threads = n.min(64);
        }
        AsyncRuntime::with_metrics(cfg, Arc::new(RuntimeMetrics::new()))
    })
}

/// Convenience helper returning the global metrics snapshot combined with the global runtime.
pub fn global_runtime_snapshot() -> crate::async_rt::diagnostics::RuntimeMetricsSnapshot {
    let mut snap = global_runtime().metrics().snapshot();
    let g = global_metrics().snapshot();
    snap.active_timers = snap.active_timers.saturating_add(g.active_timers);
    snap.fired_timers = snap.fired_timers.saturating_add(g.fired_timers);
    snap.cancelled_timers = snap.cancelled_timers.saturating_add(g.cancelled_timers);
    snap.io_ops = snap.io_ops.saturating_add(g.io_ops);
    snap
}

// ---------------------------------------------------------------------------
// Backward-Compatible Phase 9 API (`Task`, `AsyncExecutor`)
// Now backed by real wakers and Condvar parking (zero dummy waker / busy-wait).
// ---------------------------------------------------------------------------

/// Backward-compatible wrapper around a cooperative future task.
pub struct Task {
    pub id: TaskId,
    future: Mutex<Pin<Box<dyn Future<Output = ()> + Send + 'static>>>,
}

impl Task {
    pub fn new(future: impl Future<Output = ()> + Send + 'static) -> Arc<Self> {
        Arc::new(Self {
            id: TaskId(NEXT_TASK_ID.fetch_add(1, Ordering::Relaxed)),
            future: Mutex::new(Box::pin(future)),
        })
    }

    pub fn poll(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut f = self.future.lock().unwrap_or_else(|e| e.into_inner());
        f.as_mut().poll(cx)
    }
}

/// Cooperative Current-Thread Async Executor (Phase 9 compatible, Phase 20 upgraded).
pub struct AsyncExecutor {
    ready_queue: Arc<Mutex<VecDeque<Arc<Task>>>>,
    parker: Arc<ThreadParker>,
}

impl AsyncExecutor {
    pub fn new() -> Self {
        Self {
            ready_queue: Arc::new(Mutex::new(VecDeque::new())),
            parker: ThreadParker::new(),
        }
    }

    /// Spawn a future into the cooperative executor.
    pub fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) -> TaskId {
        let task = Task::new(future);
        let id = task.id;
        self.ready_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(task);
        self.parker
            .wake_with_generation(self.parker.current_generation());
        id
    }

    /// Poll queued tasks until all remaining tasks return `Poll::Pending`.
    pub fn run_until_stalled(&self) -> usize {
        let mut executed = 0;
        let waker = self.parker.waker();
        let mut cx = Context::from_waker(&waker);

        loop {
            let batch: Vec<Arc<Task>> = {
                let mut queue = self.ready_queue.lock().unwrap_or_else(|e| e.into_inner());
                if queue.is_empty() {
                    break;
                }
                queue.drain(..).collect()
            };

            let mut any_ready = false;
            let mut still_pending = Vec::new();
            for task in batch {
                executed += 1;
                let poll =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task.poll(&mut cx)));
                match poll {
                    Ok(Poll::Pending) => still_pending.push(task),
                    Ok(Poll::Ready(())) | Err(_) => any_ready = true,
                }
            }

            if !still_pending.is_empty() {
                let mut queue = self.ready_queue.lock().unwrap_or_else(|e| e.into_inner());
                for task in still_pending {
                    queue.push_back(task);
                }
            }

            if !any_ready {
                break;
            }
        }
        executed
    }

    /// Return the number of currently queued tasks.
    pub fn active_tasks(&self) -> usize {
        self.ready_queue
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len()
    }

    /// Block on a single future until completion using real Condvar parking (no busy-spin).
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        let mut pin = std::pin::pin!(future);
        let waker = self.parker.waker();
        let mut cx = Context::from_waker(&waker);

        loop {
            if let Poll::Ready(output) = pin.as_mut().poll(&mut cx) {
                return output;
            }
            if self.run_until_stalled() == 0 {
                self.parker.park_timeout(Duration::from_millis(5));
            }
        }
    }
}

impl Default for AsyncExecutor {
    fn default() -> Self {
        Self::new()
    }
}
