# Async Execution Model

- `async fn` returns a Promise/future; `await` suspends inside an `async fn` (`AD0003` outside `async`).
- Native Phase 20 executor (`src/runtime/scheduler/`, `std:async`) uses `epoll` on Linux and IOCP on Windows.
- Sync & channels: `std:sync` (`AsyncMutex`, `AsyncRwLock`, `AsyncSemaphore`, `AsyncNotify`, `AsyncBarrier`, `AsyncOnceCell`) and `std:channel` (`bounded`, `unbounded`, `oneshot`, `broadcast`).
- Rayon data parallelism: `import Parallel;`.
- When `ADESH_JIT_BACKEND` is unset, Native JIT auto-routes async/networking imports to Adesh Native JIT.
