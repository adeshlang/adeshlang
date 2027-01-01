# Phase 20 — Native Async Executor, Waker & Scheduler

> Design record from the time this was built. For what works today, see [status](../../status.md).

## 1. Execution Modes (`ExecutorMode`)

`crates/adesh-runtime/src/async_rt/executor.rs` provides a unified `AsyncRuntime` supporting three execution modes without duplicating scheduler logic:

1. **`ExecutorMode::CurrentThread`**: Polls tasks directly on the calling thread inside `block_on`. Ideal for deterministic single-threaded tests and minimal footprints.
2. **`ExecutorMode::SingleThread`**: One dedicated worker thread with Condvar parking (zero busy-wait).
3. **`ExecutorMode::MultiThread`** *(default for global runtime)*:
   - `N` worker threads (`available_parallelism`, capped cleanly) each owning a local work-stealing `VecDeque` (`WorkerQueue`).
   - Shared bounded global injection queue (`max_tasks`, `max_queue_depth`) enforcing backpressure via `SpawnError::QueueFull`.
   - Work-stealing order: local LIFO/FIFO pop -> global queue batch pop -> steal half from busiest peer worker -> park on `ThreadParker` (Condvar) until woken.
   - Fairness tick: every 31 local polls, workers check the global injection queue to prevent starvation.

---

## 2. Explicit Task State Machine

Every task's atomic state transitions are enforced via compare-and-swap (`AtomicU8`):

```text
CREATED ──► SCHEDULED ──► RUNNING ──► COMPLETED
                ▲            │
                │            ├──► PENDING ──► WOKEN ──► SCHEDULED
                │            ├──► FAILED (panic caught via catch_unwind)
                └────────────┴──► CANCELLED
```

- **Wake during `RUNNING`**: Transitions `RUNNING -> WOKEN` (or sets re-poll flag) so when the current poll returns `Pending`, the task is immediately re-queued without losing the wakeup.
- **Duplicate wakeups**: Coalesced atomically — a task already in `SCHEDULED` or `WOKEN` is never enqueued twice (tracked in `RuntimeMetrics.wakeups_coalesced`).
- **Panic isolation**: Every poll executes inside `std::panic::catch_unwind`; panics mark the task `FAILED`, drop its future cleanly, deliver `JoinError::Panicked` to awaiters, and keep the worker thread alive and healthy.

---

## 3. Waker Lifetime & Generation Safety (`waker.rs`)

- Each `TaskWaker` holds an `Arc<TaskHeader>` plus a 64-bit monotonic generation token (`GenerationCounter`).
- Wakers cannot dereference freed task memory: the task header lives until all `Arc` waker references and the `JoinHandle` drop, while the future itself is dropped immediately upon terminal state (`COMPLETED` / `FAILED` / `CANCELLED`).
- Stale wakers targeting completed or cancelled tasks observe the terminal state atomically and become safe no-ops.

---

## 4. Blocking Pool Separation

- `BlockingPool` runs CPU-heavy or blocking OS syscalls (such as regular file I/O in `fs.rs`) on a bounded auxiliary thread pool (`blocking_threads`, `max_blocking_queue`), preventing async executor workers from stalling.
- Tasks exceeding `max_blocking_queue` receive explicit backpressure instead of spawning unbounded OS threads.
