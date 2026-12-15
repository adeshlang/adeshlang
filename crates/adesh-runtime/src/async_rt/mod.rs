//! Phase 20 Native Async Runtime, Executor, Waker, Timer Reactor, Cross-Platform Async I/O,
//! Networking, Channels, Synchronization, Task-Local Storage, Diagnostics, and C-ABI Exports.
//!
//! Preserves 100% backward compatibility with Phase 9 `TaskId`, `Task`, `AsyncExecutor`,
//! and `EventMuxKind` while upgrading them to real wakers and Condvar parking.

pub mod c_abi;
pub mod channel;
pub mod diagnostics;
pub mod executor;
pub mod fs;
pub mod future;
pub mod io;
pub mod net;
pub mod scope;
pub mod sync;
pub mod task_local;
pub mod timer;
pub mod waker;

pub use c_abi::*;
pub use channel::{
    AsyncReceiver, AsyncSender, BroadcastReceiver, BroadcastRecvError, BroadcastSender,
    MAX_UNBOUNDED_CHANNEL_LEN, OneshotReceiver, OneshotRecvError, OneshotSender, SendError,
    TryRecvError, TrySendError, bounded, broadcast, oneshot, unbounded,
};
pub use diagnostics::{
    AsyncTraceEvent, MAX_TRACE_RING_EVENTS, RuntimeMetrics, RuntimeMetricsSnapshot, TraceEventKind,
    global_metrics,
};
pub use executor::{
    AsyncExecutor, AsyncRuntime, BlockingPool, ExecutorMode, JoinError, JoinHandle, RuntimeConfig,
    SpawnError, Task, TaskId, TaskState, global_runtime, global_runtime_snapshot,
};
pub use fs::{AsyncFile, AsyncFileBackend, MAX_ASYNC_FILE_CHUNK};
pub use future::{
    AbiPoll, CORO_FLAG_CANCELLED, CORO_FLAG_DROPPED, CORO_FLAG_RESULT_VALID, CORO_HEADER_SIZE,
    CORO_STATE_CANCELLED, CORO_STATE_COMPLETED, CORO_STATE_INIT, CORO_STATE_PANICKED, CoroDropFn,
    CoroFrameHeader, CoroPollFn, DynAbiFuture, HandleFuture, MAX_CORO_FRAME_BYTES,
    NativeCoroFuture, POLL_CANCELLED, POLL_PANICKED, POLL_PENDING, POLL_READY, ReadyFuture,
    RustFutureAdapter, YieldNowFuture, alloc_coro_frame, cancel_future_handle, drop_future_handle,
    free_coro_frame, poll_future_handle, register_abi_future, register_rust_future,
    take_future_handle_result,
};
pub use io::{
    AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, EventMuxKind, Interest, IoReactor, IoToken,
    MAX_IO_BUFFER_LEN, RawIoHandle, global_io_reactor,
};
pub use net::{AsyncTcpListener, AsyncTcpStream, AsyncUdpSocket};
pub use scope::{
    AsyncCancellationToken, AsyncTaskScope, CancelTokenGuard, ScopeError, global_task_scope,
};
pub use sync::{
    AcquireError, AsyncBarrier, AsyncMutex, AsyncMutexGuard, AsyncNotify, AsyncOnceCell,
    AsyncRwLock, AsyncRwLockReadGuard, AsyncRwLockWriteGuard, AsyncSemaphore, SemaphorePermit,
};
pub use task_local::{
    TaskContext, TaskContextGuard, TaskLocalKey, current_task_context, current_task_id,
    task_local_get, task_local_get_raw, task_local_set, task_local_set_raw,
};
pub use timer::{
    Deadline, Elapsed, Interval, MAX_ACTIVE_TIMERS, MAX_TIMER_DURATION, SleepFuture, TimerReactor,
    global_timer_reactor, interval, sleep, sleep_until, timeout,
};
pub use waker::{GenerationCounter, TaskWaker, ThreadParker, WakeTarget};
