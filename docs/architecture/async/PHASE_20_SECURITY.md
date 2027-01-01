# Phase 20 — Security & Resource Hardening Audit

> Design record from the time this was built. For what works today, see [status](../../status.md).

## 1. Threat Model & Mitigations

| Attack / Failure Vector | Mitigation Implemented | Verification |
|---|---|---|
| **Unbounded task / queue exhaustion** | `RuntimeConfig { max_tasks, max_queue_depth, max_blocking_queue }` enforced by `try_spawn` returning `SpawnError::QueueFull` | `security_bounded_queue_limit_enforced` |
| **Oversize / integer-overflow coroutine frame** | `alloc_coro_frame` checks `CORO_HEADER_SIZE <= size <= MAX_CORO_FRAME_BYTES` (16 MiB) using checked layout arithmetic; rejects invalid sizes with null | `security_c_abi_invalid_handles_frame_bounds_and_task_local_isolation` |
| **Timer exhaustion / deadline overflow** | `MAX_ACTIVE_TIMERS = 1_000_000`, `MAX_TIMER_DURATION = 100y`, saturating `Instant` arithmetic | `crates/adesh-runtime` timer unit tests |
| **Unbounded channel memory growth** | `bounded(cap)` enforces strict backpressure; `unbounded()` enforces explicit cap `MAX_UNBOUNDED_CHANNEL_LEN = 1_048_576` | `stress_mpmc_bounded_channel_backpressure_and_closure` |
| **Buffer overflow / oversized I/O allocation** | `MAX_IO_BUFFER_LEN = 16 MiB`, `MAX_ASYNC_FILE_CHUNK = 4 MiB`, checked slice indexing | `crates/adesh-runtime` I/O + net unit tests |
| **Waker UAF / stale wakeup / generation overflow** | `Arc<TaskHeader>` lifetime ownership + 64-bit monotonic `GenerationCounter`; terminal states make wakeups no-ops | `stress_waker_concurrent_wake_cancel_and_completion_races` |
| **Invalid / forged / double-dropped C-ABI handles** | Handle tables validate keys via `HashMap<i64, _>`; missing/negative handles fail safely (`POLL_CANCELLED` / `-1` / fail-closed `1` for cancel token); double-drop is an idempotent no-op | `security_c_abi_invalid_handles_frame_bounds_and_task_local_isolation` |
| **Double-free / double-drop of coroutine frames** | `CORO_FLAG_DROPPED` guard in `__coro_drop_<fn>` and `NativeCoroFuture::drop`; future removed from table before drop | `tests/phase20_async_e2e_test.rs`, `tests/phase20_stress_security_test.rs` |
| **Task panic poisoning worker pool / FFI unwind** | Every task poll wrapped in `std::panic::catch_unwind`; C-ABI entrypoints never unwind across FFI; worker thread stays healthy | `security_panic_containment_and_worker_pool_isolation` |
| **FD leaks & stale fd reuse** | Socket `Drop` deregisters `IoToken` from `epoll`/`kqueue`/`IOCP` before closing OS descriptor | Loopback TCP/UDP E2E + stress tests |
| **Cross-task context leakage** | `TaskContextGuard` RAII drop guarantees thread-local current-task pointer is restored even on panic unwind | `security_c_abi_invalid_handles_frame_bounds_and_task_local_isolation` |
| **Silent WASM stubbing of OS APIs** | WASM compiler emits hard `WASM-ASYNC-E001` error on `std:async`, `std:sync`, `std:channel`, `std:net`, `spawn`, or standalone async fn | `wasm_rejects_os_async_modules_and_spawn_with_structured_error` |

---

## 2. Unsafe Code Inventory & Safety Invariants

Every `unsafe` block introduced in Phase 20 carries an inline `// SAFETY:` comment documenting its invariant:
1. **`crates/adesh-runtime/src/async_rt/future.rs`**: `alloc_coro_frame` / `free_coro_frame` (checked layout alignment 16, exact header `frame_size` round-trip, `CORO_FLAG_DROPPED` single-free invariant) and indirect function pointer invocation of compiler-emitted `__coro_poll` / `__coro_drop`.
2. **`crates/adesh-runtime/src/async_rt/io.rs`**: Direct OS syscalls (`epoll_create1`/`epoll_ctl`/`epoll_wait`/`eventfd` on Linux, `kqueue`/`kevent` on macOS, `CreateIoCompletionPort`/`GetQueuedCompletionStatusEx`/`PostQueuedCompletionStatus` on Windows) operating exclusively on valid owned descriptors closed only after reactor deregistration.
3. **`crates/adesh-runtime/src/async_rt/c_abi.rs`** & **`src/runtime/stdlib_src/phase20_async.rs`**: Byte-slice copy boundaries (`ptr`, `len`) checked for null/zero-length and capped at `MAX_IO_BUFFER_LEN` before copying into owned `Vec<u8>`.
4. **`src/backends/jit/native/mod.rs`**: Calling JIT-compiled `main()` entry pointer only after `MachineIRVerifier` succeeds and pages are transitioned to `RX`.
