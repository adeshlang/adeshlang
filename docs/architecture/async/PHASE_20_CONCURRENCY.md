# Phase 20 — Concurrency, Channels, Synchronization & Memory Model

> Design record from the time this was built. For what works today, see [status](../../status.md).

## 1. Structured Concurrency & Cancellation (`scope.rs`)

- **`AsyncCancellationToken`**: Hierarchical parent-child cancellation tree (`child_token()`). Cancelling a parent atomically propagates to all descendants and wakes all registered `cancelled()` futures.
- **`AsyncTaskScope`**: Tracks all child tasks spawned within a lexical scope.
  - Supports fail-fast cancellation on child error and error aggregation via `join_all()`.
  - Dropping a scope automatically cancels unfinished child tasks so no orphaned background tasks leak past scope exit.

---

## 2. Channels & Message Passing (`channel.rs` & `std:channel`)

| Primitive | Semantics | Backpressure / Cap |
|---|---|---|
| `bounded(cap)` | MPMC FIFO ring queue | Strict capacity `cap >= 1`; senders suspend when full; never drops messages |
| `unbounded()` | MPMC FIFO with safety ceiling | Explicitly documented safety cap `MAX_UNBOUNDED_CHANNEL_LEN` (1,048,576) |
| `oneshot()` | Single-use SPSC value transfer | Delivers value once or `OneshotRecvError::Closed` if sender drops |
| `broadcast(cap)` | MPMC fan-out ring buffer | Lagging receivers receive `BroadcastRecvError::Lagged(skipped)` |

All channels support async `send`/`recv`, nonblocking `try_send`/`try_recv`, explicit `close()`, wakeup-on-drop, and cancellation-safe waiter removal.

---

## 3. Async Synchronization Primitives (`sync.rs` & `std:sync`)

All primitives are **non-spinning** (zero async spinlocks), **FIFO-fair** (queued `VecDeque` waiters prevent starvation), and **cancellation-safe** (dropping a waiting future cleanly removes its waiter slot and forwards wakeups when a permit/lock was just handed off):

- `AsyncMutex<T>` / `AsyncMutexGuard<'a, T>` (non-poisoning; dropping guard wakes next FIFO waiter)
- `AsyncRwLock<T>` (writer-preferring fairness to prevent writer starvation)
- `AsyncSemaphore` / `SemaphorePermit` (permit-based resource limiter, checked permit arithmetic)
- `AsyncNotify` (`notify_one` with stored permit + `notify_all` generation counter — zero lost wakeups)
- `AsyncBarrier` (multi-task rendezvous point)
- `AsyncOnceCell<T>` (single asynchronous initialization)

---

## 4. Memory Model, Atomics & Task-Local Storage (`task_local.rs`)

- **Memory Ordering**:
  - Task state machine transitions use `AcqRel` CAS on transition and `Acquire` loads before polling or reading results.
  - Channel and mutex publication uses `Release` on write/unlock and `Acquire` on read/lock, establishing strict happens-before edges across worker thread migrations.
  - Diagnostic counters use `Relaxed` atomics to eliminate cache-line contention on hot paths.
- **Task-Local Storage vs. OS TLS**:
  - OS `thread_local!` is bound to a physical OS worker thread and **must not** store task-scoped state across `await` points because a task may migrate between workers on resume.
  - `TaskContext` (`Arc<TaskContext>`) travels with the task and is installed on the executing worker via RAII `TaskContextGuard::enter` for the exact duration of each `poll()` call, then automatically restored on exit or panic unwind — preventing cross-task context leakage.
