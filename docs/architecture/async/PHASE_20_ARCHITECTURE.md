# Phase 20 — Native Async Runtime & Coroutine Compiler Architecture

> Design record from the time this was built. For what works today, see [status](../../status.md).

**Status Legend** (applied strictly across all Phase 20 documents):
- **Implemented**: Code is complete and compiles cleanly.
- **Verified through tests**: Exercised by automated unit, integration, parity, stress, or security tests.
- **Verified on actual target platform**: Executed natively on the target OS/architecture.

---

## 1. End-to-End Architecture Overview

AdeshLang Phase 20 delivers a complete, self-contained native asynchronous runtime and state-machine coroutine compiler with **zero Tokio runtime dependency** in compiled AdeshLang binaries (`libadesh_runtime.a` + `StdlibAdobBuilder` + `adesh-linker`).

```text
AdeshLang Source (.adesh)
   │
   ▼
Lexer & Parser (async fn, await, spawn, defer)
   │
   ▼
Type Checker (effective_ret_type -> Future<T>) & HIR Lowering
   │
   ▼
Phase 20.1 HIR Async Verifier (src/parsing/async_analysis.rs)
   │  ASYNC-E001..E004, back-edge-aware loop liveness
   ▼
   ├───► Interpreter (src/execution/runtime_core/interpreter_core.rs)
   │       └─► phase20_async stdlib -> adesh_runtime::async_rt::c_abi
   │
   ├───► WASM / WASI Backend (src/backends/wasm/compiler.rs)
   │       ├─► Pure async/await -> WASI Preview 1 (verified on wasmtime)
   │       └─► OS-only imports/spawn -> structured WASM-ASYNC-E001 error
   │
   └───► Native Coroutine State-Machine Lowering
         (src/backends/native/coroutine.rs + lower.rs)
           ├─► ANF hoisting of nested awaits & ForIn-with-await desugaring
           ├─► Liveness-pruned 16-byte aligned heap coroutine frame (64B header)
           ├─► Emits __coro_poll_<fn>, __coro_drop_<fn>, constructor, main()
           ├─► Passes MachineIRVerifier on every emitted MachineFunction
           ▼
           ├──► Native JIT (src/backends/jit/native/)
           │      └─► Direct symbol binding to adesh_runtime::async_rt::c_abi
           └──► Standalone Native AOT (adesh-linker + StdlibAdobBuilder + libadesh_runtime.a)
                  └─► ELF (Linux, SYS_exit_group), PE (Windows), Mach-O (macOS)
```

---

## 2. Runtime Module Map (`crates/adesh-runtime/src/async_rt/`)

| Module | Responsibility | Status |
|---|---|---|
| `future.rs` | `CoroFrameHeader` (64B), checked frame alloc/free, `POLL_*` ABI, handle registry | Implemented, Verified through tests, Verified on Linux x86_64 |
| `waker.rs` | Generation-checked `TaskWaker`, wake coalescing, `ThreadParker` (Condvar) | Implemented, Verified through tests, Verified on Linux x86_64 |
| `executor.rs` | `AsyncRuntime` (CurrentThread, SingleThread, MultiThread work-stealing), `BlockingPool`, `JoinHandle` | Implemented, Verified through tests, Verified on Linux x86_64 |
| `scope.rs` | `AsyncCancellationToken` hierarchy, `AsyncTaskScope` structured concurrency | Implemented, Verified through tests, Verified on Linux x86_64 |
| `timer.rs` | Monotonic-clock `TimerReactor` (min-heap + Condvar), `sleep`, `timeout`, `interval`, `Deadline` | Implemented, Verified through tests, Verified on Linux x86_64 |
| `io.rs` | Cross-platform `IoReactor`: Linux `epoll`, macOS/BSD `kqueue`, Windows `IOCP` | Implemented, Verified through tests (Linux epoll verified on host; macOS kqueue & Windows IOCP wired in CI) |
| `net.rs` | `AsyncTcpListener`, `AsyncTcpStream`, `AsyncUdpSocket` nonblocking I/O | Implemented, Verified through tests, Verified on Linux x86_64 |
| `fs.rs` | `AsyncFile` bounded chunked file I/O over `BlockingPool` (explicitly marked blocking-pool backed) | Implemented, Verified through tests, Verified on Linux x86_64 |
| `channel.rs` | `bounded`, `unbounded` (capped), `oneshot`, `broadcast` channels | Implemented, Verified through tests, Verified on Linux x86_64 |
| `sync.rs` | `AsyncMutex`, `AsyncRwLock`, `AsyncSemaphore`, `AsyncNotify`, `AsyncBarrier`, `AsyncOnceCell` | Implemented, Verified through tests, Verified on Linux x86_64 |
| `task_local.rs` | Worker-migration-safe `TaskContext`, `TaskContextGuard`, `TaskLocalKey` | Implemented, Verified through tests, Verified on Linux x86_64 |
| `diagnostics.rs` | Atomic `RuntimeMetrics`, ring-buffer `AsyncTraceEvent`, `--async-stats`/`--async-trace` | Implemented, Verified through tests, Verified on Linux x86_64 |
| `c_abi.rs` | Complete `extern "C"` ABI exported into `libadesh_runtime.a` & NJIT symbol resolver | Implemented, Verified through tests, Verified on Linux x86_64 |

---

## 3. Native Standard Library & Linker Integration

- **`crates/adesh-codegen/src/stdlib_builder.rs`**: Compiles real native ADOB archives for `std:async`, `std:sync`, `std:channel`, and `std:net` (zero linkage stubs).
- **`src/runtime/stdlib_src/phase20_async.rs`**: Exposes the exact same API surface to the interpreter, delegating directly to `adesh_runtime::async_rt::c_abi`.
- **`linker/src/elf/{x86_64,aarch64,riscv64,i686}.rs`**: Updated ELF `_start` exit stubs to invoke `SYS_exit_group` (231 on x86_64, 94 on AArch64/RISC-V, 252 on i386) so multithreaded standalone AOT executables tear down background worker/reactor threads cleanly upon `main()` return.
