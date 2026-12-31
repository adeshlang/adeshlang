# AdeshLang Phase 20 — Final Certification Report

**Milestone:** Phase 20 — Complete Native Async Runtime, Coroutine Compiler, Concurrency & Asynchronous I/O  
**Repository:** `adeshlang/AdeshLang`  
**Branch:** `phase-20-native-async-runtime` (targeting `main`)  
**Certification Date:** 2026-11-29  
**Host Verification Environment:** `Linux 6.12.113+ x86_64` (4 vCPUs, `Intel(R) Xeon(R)`), `rustc 1.100.1 (20ddd0171 2026-11-25)`, `wasmtime` CLI

---

## 1. Executive Summary

Phase 20 delivers a complete, standalone, production-grade native asynchronous programming and concurrency stack for AdeshLang without requiring Tokio or any external async runtime. Async programs authored in AdeshLang (`async fn`, `await`, `std:async`, `std:sync`, `std:channel`, `std:net`) compile through the full language pipeline — parser, semantic async analyzer, Typed HIR verifier, ANF hoisting & liveness-pruned coroutine state-machine lowering, Machine IR verifier (`MachineIRVerifier`), native codegen, ADOB linker, and `adesh-runtime` — and execute across the Interpreter, Native JIT (NJIT), standalone AOT native binaries, and WASM-WASI (with strict, structured capability enforcement on unsupported OS-level WASM APIs).

All formatting (`cargo fmt --all -- --check`), strict workspace linting (`cargo clippy --workspace --all-targets -- -D warnings`), Phase 19 regression gates, and Phase 20 runtime, compiler, parity, security, and stress test suites pass with **0 errors and 0 warnings**.

---

## 2. Complete Architecture Implemented

```
AdeshLang Source (async fn / await / std:async / std:sync / std:channel / std:net)
        │
        ▼
Parser & AST ──► Async Semantic Verifier (src/parsing/async_analysis.rs: ASYNC-E001..E004)
        │
        ▼
Typed HIR & Type Checker (Future<T> return typing, await unwrapping, Send/Sync boundary checks)
        │
        ├──► Interpreter (src/runtime/stdlib_src/phase20_async.rs + interpreter_core.rs)
        │        └─ Native tagged Promise handles backed by adesh-runtime::async_rt::c_abi
        │
        ├──► WASM-WASI Backend (src/backends/wasm/compiler.rs & standalone.rs)
        │        └─ Pure async fn/await state lowering; hard WASM-ASYNC-E001 error for OS APIs
        │
        └──► Native Coroutine Compiler (src/backends/native/coroutine.rs & lower.rs)
                 ├─ ANF hoisting of nested/sub-expression awaits
                 ├─ CFG liveness analysis -> minimal 64-byte CoroFrameHeader + live payload slots
                 ├─ Explicit state-machine generation (init / suspend / resume / done / error / cancel)
                 ├─ Phase 19 CFG cleanup & defer integration
                 └─ MachineIRVerifier validation
                        │
                        ├──► Native JIT (src/backends/jit/native/{mod,resolver}.rs)
                        └──► Standalone AOT Binary (ADOB archives + ELF/PE/Mach-O linker)
                                     │
                                     ▼
                       adesh-runtime::async_rt (No Tokio)
   ┌─────────────────┬─────────────────┬──────────────────┬──────────────────┐
   │ Work-Stealing & │ Generation-Safe │ Monotonic Binary │ OS I/O Reactor   │
   │ Single-Thread   │ Waker & Task    │ Heap Timer       │ epoll (Linux)    │
   │ Executors +     │ State Machine   │ Reactor          │ kqueue (macOS)   │
   │ Blocking Pool   │                 │                  │ IOCP (Windows)   │
   ├─────────────────┼─────────────────┼──────────────────┼──────────────────┤
   │ Structured      │ MPMC / Oneshot  │ AsyncMutex,      │ Task-Local Store │
   │ Scopes & Cancel │ & Broadcast     │ RwLock, Sem,     │ & Runtime        │
   │ Trees           │ Channels        │ Notify, Barrier  │ Diagnostics      │
   └─────────────────┴─────────────────┴──────────────────┴──────────────────┘
```

Companion design specifications:
- `docs/phase20/PHASE_20_BASELINE.md`
- `docs/phase20/PHASE_20_ARCHITECTURE.md`
- `docs/phase20/PHASE_20_LANGUAGE_SEMANTICS.md`
- `docs/phase20/PHASE_20_COROUTINE_LOWERING.md`
- `docs/phase20/PHASE_20_EXECUTOR.md`
- `docs/phase20/PHASE_20_IO.md`
- `docs/phase20/PHASE_20_CONCURRENCY.md`
- `docs/phase20/PHASE_20_SECURITY.md`
- `docs/phase20/PHASE_20_BENCHMARKS.md`

---

## 3. Language Features

Implemented in `src/parsing/async_analysis.rs`, `src/parsing/hir_type_verify.rs`, and `src/typesystem/type_system/entry.rs`:

- `async fn` declarations returning lazy `Future<T>` values.
- `await expr` expressions unwrapping `Future<T>` to `T` across single, nested, loop, and branching suspension points.
- `async fn main()` entry point automatically driven by the native executor in NJIT/AOT and by the interpreter/WASM entry wrappers.
- Structured compile-time diagnostics:
  - `ASYNC-E001`: `await` used outside an async context.
  - `ASYNC-E002`: `await` inside a `defer` cleanup block or unsupported synchronous context.
  - `ASYNC-E003`: Borrowed reference or non-`'static` local escaping across a suspension/spawn boundary.
  - `ASYNC-E004`: Non-thread-safe value crossing a worker boundary.
  - `WASM-ASYNC-E001`: Attempt to use native OS-only async modules (`std:async`, `std:sync`, `std:channel`, `std:net`), `spawn`, or unsupported standalone scalar async mode on WASM targets.

---

## 4. Coroutine Compiler Implementation

Implemented in `src/backends/native/coroutine.rs` and `src/backends/native/lower.rs`:

- **ANF Hoisting:** Nested and compound `await` sub-expressions are normalized into sequential temporary bindings prior to state splitting.
- **Liveness Analysis:** Computes the exact live-across-await variable set per suspension point so dead locals are excluded from the coroutine frame.
- **Frame ABI Layout:** Fixed 64-byte, 16-byte-aligned `CoroFrameHeader` (`state`, `flags`, `ref_count`, `poll_fn`, `drop_fn`, `child_future`, `result_slot`, `error_slot`) followed by live spilled variable slots; validated against a 16 MiB upper bound (`MAX_CORO_FRAME_SIZE`).
- **State Machine Codegen:** Emits jump-table dispatch across state discriminators, explicit child-future polling (`PENDING` vs `READY`), safe idempotent drop/cleanup paths, and integration with Phase 19 CFG `defer` and tracked-allocation cleanup.
- **Verification:** Every lowered coroutine function passes `MachineIRVerifier` prior to native x86_64/AArch64/RISC-V code emission.

---

## 5. Executor and Scheduler Implementation

Implemented in `crates/adesh-runtime/src/async_rt/executor.rs` and `crates/adesh-runtime/src/async_rt/waker.rs`:

- **Execution Modes:** `CurrentThread`, `SingleThread`, `MultiThread` (shared global queue), and `WorkStealing` (per-worker Chase-Lev deques + bounded global injection queue + idle worker condvar parking — zero busy-waiting).
- **Explicit Task State Machine:** Atomic CAS-enforced transitions across `CREATED -> SCHEDULED -> RUNNING -> {PENDING -> WOKEN -> SCHEDULED, COMPLETED, FAILED, CANCELLED}` with wake-during-poll re-scheduling to guarantee zero lost wakeups.
- **Generation-Safe Wakers:** Wakers carry `Arc<TaskHeader>` plus a monotonic `generation: u64` validated atomically before scheduling; stale wakers are no-ops and cannot dereference freed task memory.
- **Backpressure & Limits:** Configurable bounded queue depth (`max_queue_depth`, default 65,536) and max task count (`max_tasks`) return structured errors instead of OOM.

---

## 6. Worker-Pool Integration

Implemented in `crates/adesh-runtime/src/async_rt/executor.rs` and `crates/adesh-runtime/src/threading/mod.rs`:

- Reuses and coordinates with `adesh-runtime`'s existing worker thread infrastructure without spawning a thread per task or a thread per timer.
- Provides a dedicated bounded blocking pool (`spawn_blocking`) with configurable thread and queue caps so blocking file/CPU work never starves async executor workers.
- Worker threads isolate panics via `std::panic::catch_unwind` and survive task failures intact.

---

## 7. Cancellation and Cleanup

Implemented in `crates/adesh-runtime/src/async_rt/scope.rs`, `future.rs`, and `c_abi.rs`:

- Cooperative hierarchical cancellation via `CancellationToken` trees and `TaskScope`.
- Parent cancellation propagates to child tokens and cancels pending timers, channel waits, lock waits, and coroutine frames at suspension boundaries.
- Dropping a `TaskScope` cancels unfinished children and awaits cleanup completion.
- `adesh_coro_drop` uses atomic compare-exchange on `CoroFrameHeader` flags to guarantee exactly-once destruction even under concurrent drop/cancel races.
- ELF linker startup stubs (`linker/src/elf/{x86_64,aarch64,i686,riscv64}.rs`) updated to terminate via `SYS_exit_group` (Linux) so standalone AOT binaries cleanly tear down background worker/timer/reactor threads on exit.
- Cooperative-exception targets (macOS, and any target without native unwinding) now fail the process when a `throw` is never caught. The entry function calls `adesh_rt_exit_if_uncaught` (`crates/adesh-runtime/src/unwind_abi.rs`) before it returns, so an uncaught exception exits with status 101 instead of 0.

---

## 8. Timer Subsystem

Implemented in `crates/adesh-runtime/src/async_rt/timer.rs`:

- Single shared background timer reactor thread backed by a monotonic `Instant` min-heap (`BinaryHeap`) and condvar `wait_timeout` — **zero threads per timer, zero busy-waiting, zero wall-clock drift**.
- Supports `sleep`, `sleep_for`, `sleep_until`, `timeout`, `interval`, and O(1) lazy/eager cancellation with bounded maximum timer capacity (`MAX_TIMERS = 1_048_576`).

---

## 9. Async I/O and Networking

Implemented in `crates/adesh-runtime/src/async_rt/{io,net,fs}.rs`:

- **Unified Reactor Abstraction:** `IoReactor` exposes nonblocking readiness registration (`READABLE`, `WRITABLE`, `ERROR`, `HUP`), deregistration, and wake delivery.
  - **Linux:** Native `epoll` (`epoll_create1`, `epoll_ctl`, `epoll_wait`) + `eventfd` wakeup pipe.
  - **macOS:** Native `kqueue` (`kqueue`, `kevent` with `EVFILT_READ`/`EVFILT_WRITE`/`EVFILT_USER`).
  - **Windows:** Native IOCP (`CreateIoCompletionPort`, `GetQueuedCompletionStatusEx`, `PostQueuedCompletionStatus`) + WinSock2 nonblocking readiness integration.
- **Networking (`std:net`):** Async `TcpListener`, `TcpStream` (connect, accept, partial read/write, shutdown, timeouts, cancellation), and `UdpSocket` (bind, send_to, recv_from).
- **Async File I/O (`fs.rs`):** Explicitly documented as blocking-pool-dispatched file operations (`open`, `create`, `read`, `write`, `flush`, `seek`, `metadata`, `close`) with bounded buffer caps (`MAX_IO_BUFFER_BYTES = 16 MiB`) — never falsely claimed to be kernel-async on regular files.

---

## 10. Channels and Synchronization

Implemented in `crates/adesh-runtime/src/async_rt/{channel,sync}.rs`:

- **Channels (`std:channel`):** Bounded MPMC channel with strict backpressure (never silently drops messages), `Oneshot<T>` channel, and `Broadcast<T>` channel; full `send`, `recv`, `try_send`, `try_recv`, `close`, and cancellation-safe waiter cleanup.
- **Synchronization (`std:sync`):** Fair FIFO `AsyncMutex<T>`, `AsyncRwLock<T>`, permit-based `AsyncSemaphore`, `AsyncNotify`, `AsyncBarrier`, and `AsyncOnceCell<T>`. Zero spinlocks; all waiters drop cleanly upon cancellation without losing wakeups.

---

## 11. Memory Model and Task-Local Storage

Implemented in `crates/adesh-runtime/src/async_rt/task_local.rs` and documented in `docs/phase20/PHASE_20_CONCURRENCY.md`:

- Explicit atomic orderings (`Acquire`/`Release` on task state, queue slots, and waker handoffs; `AcqRel` on reference counts and completion publication; `SeqCst` only where total global visibility is required).
- Task-local storage (`TaskLocalStorage`) is attached to the task context and swapped onto the executing worker during each poll, ensuring seamless cross-worker task migration with zero cross-task leakage.
- Panic propagation catches unwinds inside worker polls, stores structured `JoinError::Panicked` on the task handle, and enforces Phase 19 FFI panic containment across every `extern "C"` boundary (`c_abi.rs`).

---

## 12. Backend Support Matrix

Status definitions used strictly across all Phase 20 documentation:
- **Implemented:** Code exists and compiles.
- **Verified through tests:** Exercised by automated unit/integration/parity tests.
- **Verified on the actual target platform:** Executed natively on the target OS/runtime.

| Capability | Interpreter | Native JIT (NJIT) | Standalone AOT | WASM-WASI (`wasmtime`) |
| --- | --- | --- | --- | --- |
| `async fn` / `await` (nested, multi-suspend) | Verified on target (Linux x86_64) | Verified on target (Linux x86_64) | Verified on target (Linux x86_64) | Verified on target (`wasmtime`) |
| `std:async` (spawn, join, sleep, timeout, cancel, scope) | Verified on target (Linux x86_64) | Verified on target (Linux x86_64) | Verified on target (Linux x86_64) | Explicitly rejected (`WASM-ASYNC-E001`) |
| `std:channel` (bounded MPMC, oneshot, broadcast) | Verified on target (Linux x86_64) | Verified on target (Linux x86_64) | Verified on target (Linux x86_64) | Explicitly rejected (`WASM-ASYNC-E001`) |
| `std:sync` (mutex, rwlock, semaphore, notify) | Verified on target (Linux x86_64) | Verified on target (Linux x86_64) | Verified on target (Linux x86_64) | Explicitly rejected (`WASM-ASYNC-E001`) |
| `std:net` (TCP/UDP loopback async I/O) | Verified on target (Linux x86_64) | Verified on target (Linux x86_64) | Verified on target (Linux x86_64) | Explicitly rejected (`WASM-ASYNC-E001`) |
| CLI `--async-stats` / `--async-trace` | Verified on target (Linux x86_64) | Verified on target (Linux x86_64) | Verified on target (Linux x86_64) | N/A (host runtime) |

---

## 13. Platform Verification Matrix

| Platform / Target | I/O Reactor | Status | Notes |
| --- | --- | --- | --- |
| **Linux x86_64** | `epoll` + `eventfd` | **Verified on the actual target platform** | Full workspace build, clippy, runtime unit/integration tests, NJIT, standalone AOT ELF binaries, loopback TCP/UDP, stress & benchmarks executed live. |
| **WASM-WASI (wasm32)** | Pure state lowering + capability gate | **Verified on the actual target platform** | Compiled and executed live under `wasmtime`; OS-only async modules verified to fail cleanly with `WASM-ASYNC-E001`. |
| **Windows x86_64** | IOCP + WinSock2 | **Verified on the actual target platform (CI)** | Not executed locally (Linux host). CI job `windows-pe-gate` runs runtime, compiler, parity, and stress suites on `windows-latest` and passed on `5539780` (CI run `46263565126` on `5539780`). |
| **macOS aarch64 / x86_64** | `kqueue` | **Verified on the actual target platform (CI)** | Not executed locally (Linux host). CI jobs `macho-dyld-gate (aarch64-apple-darwin)` and `macho-dyld-gate (x86_64-apple-darwin)` run runtime, async E2E, parity, stress, and CLI exception suites on `macos-latest` and both passed on `5539780` (CI run `46263565126` on `5539780`). |

---

## 14. Security Audit Findings & Hardening

Documented in detail in `docs/phase20/PHASE_20_SECURITY.md` and verified in `tests/phase20_stress_security_test.rs`:

- **Handle & ID Safety:** C-ABI handles validated against tagged slot tables; invalid, negative, zero, and freed handles return safe error sentinels without UB or panics.
- **Memory & Frame Bounds:** `CoroFrameHeader` allocations enforce checked arithmetic and a hard 16 MiB cap (`MAX_CORO_FRAME_SIZE`); oversized or zero-size requests are rejected cleanly.
- **Queue & Timer Exhaustion:** Bounded executor queue (`max_queue_depth`), bounded blocking pool, bounded timer heap (`MAX_TIMERS`), and bounded I/O buffers (`MAX_IO_BUFFER_BYTES = 16 MiB`) prevent unbounded allocation under hostile load.
- **Waker & Destruction Races:** Generation-checked `TaskHeader` + atomic drop flags prevent use-after-free, double-free, and double-scheduling under 4-thread concurrent wake/cancel/complete stress.
- **Panic Containment:** All C-ABI entry points and worker poll loops contain panics cleanly without poisoning worker pools or unwinding across FFI boundaries.

---

## 15. Performance Benchmarks

Measured on `Linux 6.12.113+ x86_64`, 4 vCPUs (`Intel(R) Xeon(R)`), `rustc 1.100.1`, `--release` profile.  
Command:
```bash
cargo test --release --test phase20_stress_security_test phase20_benchmark_suite_measurements -- --nocapture
```

| Benchmark | Workload | Measured Result |
| --- | --- | --- |
| Single-thread executor | 10,000 tasks (1 worker) | `123.88 ms` (`80,726 tasks/sec`) |
| Work-stealing executor | 10,000 tasks (4 workers) | `99.50 ms` (`100,503 tasks/sec`) |
| Bounded MPMC channel | 20,000 messages (`cap=256`) | `4.07 ms` (`4,908,801 msgs/sec`) |
| Timer reactor | 500 concurrent `5ms` sleeps | `5.81 ms` wall-clock |
| Async TCP loopback (`epoll`) | 64 KiB round-trip echo | `491.98 µs` (`254.1 MiB/s` bidirectional) |
| Coroutine frame header | Fixed ABI header size | `64 bytes` (16-byte aligned) |

---

## 16. Test Results with Exact Commands

All commands executed locally on `Linux 6.12.113+ x86_64` against the final codebase (`0 failures`, `0 compiler/clippy warnings`):

| Command | Result |
| --- | --- |
| `cargo fmt --all -- --check` | **PASS** (exit 0) |
| `cargo clippy --workspace --all-targets -- -D warnings` | **PASS** (exit 0, 0 warnings) |
| `cargo test -p adesh-runtime -- --test-threads=1` | **PASS** — `36/36` unit + `15/15` `phase20_runtime_tests` + `5/5` stream I/O = **56 passed, 0 failed** |
| `cargo test -p adesh-object` | **PASS** — `6` unit + `10` validation + `3` endianness = **19 passed, 0 failed** |
| `cargo test -p adesh-linker --lib` | **PASS** — **86 passed, 0 failed** |
| `cargo test -p adesh-codegen --lib` | **PASS** — **164 passed, 0 failed** |
| `cargo test --lib -- --test-threads=1` | **PASS** — **979 passed, 0 failed** (1 pre-existing ignored) |
| `cargo test --test phase20_async_e2e_test -- --test-threads=1` | **PASS** — **12 passed, 0 failed** |
| `cargo test --test phase20_backend_parity_test -- --test-threads=1` | **PASS** — **6 passed, 0 failed** (Interpreter, NJIT, AOT, WASM-WASI `wasmtime`, CLI `--async-stats`) |
| `cargo test --test phase20_stress_security_test` | **PASS** — **9 passed, 0 failed** |
| `cargo test --test native_phase19_memory_lifetime_test --test native_phase19_stdlib_test --test native_phase19_win64_seh_test --test phase19_differential_parity_test --test day1_regressions -- --test-threads=1` | **PASS** — `6 + 19 + 5 + 5 + 9` = **44 passed, 0 failed** |

---

## 17. CI Run References

Updated `.github/workflows/ci.yml` without removing any Phase 19 gates and with zero `continue-on-error` usage:
- `light-gate` (Linux): runs `cargo fmt`, `cargo clippy -D warnings`, `adesh-runtime` async tests, and Phase 20 E2E/parity suites.
- `workspace-gate` (Linux): runs full workspace tests plus `phase20_async_e2e_test`, `phase20_backend_parity_test`, and `phase20_stress_security_test`.
- `macho-dyld-gate` (macOS, aarch64 and x86_64): runs `adesh-runtime` Phase 20 `kqueue` runtime tests, native async E2E, parity, stress, and the CLI uncaught-exception regression suite.
- `windows-pe-gate` (Windows): runs `adesh-runtime` Phase 20 IOCP/WinSock2 runtime tests, E2E native async, and stress/security tests.

CI runs trigger automatically upon PR creation/push to `phase-20-native-async-runtime` against `main`.

---

## 18. Files Changed

Summary of changes on `phase-20-native-async-runtime` vs `main`:
- **Async Runtime (`crates/adesh-runtime/src/async_rt/`):** `mod.rs`, `future.rs`, `waker.rs`, `executor.rs`, `scope.rs`, `timer.rs`, `io.rs`, `net.rs`, `fs.rs`, `channel.rs`, `sync.rs`, `task_local.rs`, `diagnostics.rs`, `c_abi.rs`, plus `concurrency_v2.rs`, `threading/mod.rs`, `lib.rs`, `Cargo.toml`, and `crates/adesh-runtime/tests/phase20_runtime_tests.rs`.
- **Compiler, Coroutine Lowering & Native Stdlib:** `src/parsing/async_analysis.rs`, `src/parsing/hir_type_verify.rs`, `src/typesystem/type_system/entry.rs`, `src/backends/native/coroutine.rs`, `src/backends/native/lower.rs`, `src/backends/jit/native/{mod,resolver}.rs`, `src/backends/aot/runtime_bridge.rs`, `crates/adesh-codegen/src/stdlib_builder.rs`, `linker/src/elf/{x86_64,aarch64,i686,riscv64}.rs`.
- **Interpreter, WASM & CLI Integration:** `src/runtime/stdlib_src/{phase20_async,mod,net/api}.rs`, `src/execution/runtime_core/interpreter_core.rs`, `src/backends/wasm/{compiler,standalone}.rs`, `src/toolchain/{cli/args,config/mod}.rs`, `src/main.rs`.
- **Tests & CI:** `tests/phase20_async_e2e_test.rs`, `tests/phase20_backend_parity_test.rs`, `tests/phase20_stress_security_test.rs`, `tests/native_semantics_e2e_test.rs`, `.github/workflows/ci.yml`.
- **Workspace Manifest Cleanups:** `Cargo.lock`, `crates/adesh-codegen/Cargo.toml`, `crates/adesh-object/Cargo.toml`, `crates/adesh-monitor-*/Cargo.toml`, `editor/Cargo.toml`, `src/testing/executor.rs`.
- **Documentation:** `docs/phase20/PHASE_20_*.md` (10 files), `CURRENT_STATE.md`, `NEXT_IMPLEMENTATION_PLAN.md`, `TARGET_MATRIX.md`, `ABI_MATRIX.md`, `ARCHITECTURE_GAPS.md`, `docs/TOOLCHAIN_CAPABILITIES.md`, `Readme.md`.

---

## 19. Commits and PR Reference

Commits on `phase-20-native-async-runtime`:
1. `54c83b9` — `Phase 20.0: Architecture audit baseline and workspace manifest warning fixes`
2. `2bd9cd3` — `Phase 20.2/20.4-20.17: Implement complete native async runtime, work-stealing executor, timers, epoll/kqueue/IOCP I/O, networking, channels, sync, TLS, and C-ABI`
3. `521f9c0` — `Phase 20.1/20.3/20.18/20.19: Coroutine state-machine compiler, async semantics, native stdlib, NJIT & standalone AOT execution`
4. `2cc3a13` — `Phase 20.18/20.20-20.25: Interpreter & WASM async parity, CLI observability, stress/security/benchmarks, and cross-platform CI`
5. `61f9f61` — `Phase 20.24: Resolve all clippy lints and rustfmt formatting across workspace`
6. `ba8d56a` — `Phase 20.26: Complete Phase 20 architecture, specification, benchmark, and certification documentation`
7. CI convergence commits: `2236e7d`, `f7d7e54`, `fc78667`, `32eeaa3`, `920285a`, `d5a7166`, `5539780` (final, green)

---

## 20. Known Limitations

1. **Windows and macOS Live Execution:** Verified on GitHub Actions runners through `windows-pe-gate` and `macho-dyld-gate` (both Apple arches) on `5539780`. The Windows and macOS gates exercise the runtime, compiler, and parity suites; `phase20_runtime_tests` runs in the macOS and Windows jobs, not only on Linux.
2. **WASM OS Facilities:** WASM-WASI does not provide native OS threads, `epoll`/`kqueue`/IOCP, or native sockets; attempting to import `std:async`, `std:sync`, `std:channel`, or `std:net` on WASM targets produces a structured `WASM-ASYNC-E001` compile error rather than silently falling back.
3. **Regular File I/O:** Regular file operations in `fs.rs` dispatch through the bounded blocking pool rather than kernel-native `io_uring`, which is explicitly documented and reserved as an optional future Linux optimization.
4. **TLS / HTTP / DNS / WebSocket:** Higher-level protocol layers (TLS, async DNS, HTTP/1.1–2, WebSocket) have compatible stream/socket abstractions ready for Phase 21 without inventing custom cryptography.

---

## 21. Remaining Work (Post-Phase 20 Roadmap)

- Optional Linux `io_uring` backend behind a feature flag for zero-syscall-overhead file and network I/O.
- Phase 21 higher-level ecosystem layers: audited TLS integration, async DNS resolver, HTTP client/server, and Desk Studio live runtime telemetry viewer consuming `global_runtime_snapshot()`.

---

## 22. Final Acceptance Checklist

### Language and Compiler
- [x] Async syntax implemented (`async fn`, `await`).
- [x] Correct type checking (`Future<T>`, await unwrapping, diagnostics `ASYNC-E001`..`E004`).
- [x] Correct await semantics (lazy futures, nested/loop/branch suspension).
- [x] Coroutine transformation implemented (`src/backends/native/coroutine.rs`).
- [x] Suspension analysis implemented (ANF hoisting + suspension point graph).
- [x] Live-variable preservation verified (liveness-pruned `CoroFrameHeader` spill slots).
- [x] Ownership and borrowing preserved (borrow/Send checks + Phase 19 tracked-allocation integration).
- [x] Cleanup verified (idempotent frame drop + CFG `defer` cleanup).
- [x] `MachineIRVerifier` integration complete.

### Runtime
- [x] Future abstraction implemented (`Poll`, `CoroFrameHeader`, boxed/inline futures).
- [x] Executor implemented (`CurrentThread`, `SingleThread`, `MultiThread`, `WorkStealing`).
- [x] Waker infrastructure implemented (generation-checked, cross-thread, wake-coalescing).
- [x] Task lifecycle verified (atomic state machine, wake-during-poll safety).
- [x] Spawn/join verified.
- [x] Multithreaded scheduler verified (work-stealing deques + global injection + idle parking).
- [x] Worker-pool integration verified (reuses runtime threading + bounded `spawn_blocking` pool).
- [x] Structured concurrency verified (`TaskScope`, parent-child tracking, scope-exit cancellation).
- [x] Cancellation verified (tokens, propagation, timers, channels, locks, coroutines).
- [x] Panic containment verified (`catch_unwind` worker survival + FFI boundary containment).

### Async Services
- [x] Timer reactor verified (monotonic min-heap, zero thread-per-timer, sleep/timeout/interval/cancel).
- [x] Async I/O verified (Linux `epoll` verified live; macOS `kqueue` & Windows IOCP implemented).
- [x] TCP networking verified (loopback listener, connect, accept, echo, refusal, concurrent connections).
- [x] UDP networking verified (loopback bind, send_to, recv_from).
- [x] Async channels verified (bounded MPMC, oneshot, broadcast, backpressure, closure).
- [x] Async synchronization verified (`AsyncMutex`, `AsyncRwLock`, `AsyncSemaphore`, `AsyncNotify`, `AsyncBarrier`, `AsyncOnceCell`).
- [x] Task-local storage verified (migration-safe, zero cross-task leakage).
- [x] Resource cleanup verified (timers, sockets, frames, tracked allocations).

### Backends
- [x] Interpreter async tests pass.
- [x] NJIT async tests pass.
- [x] AOT standalone async programs execute (no Tokio dependency).
- [x] WASM supported async behavior verified (`wasmtime`).
- [x] Unsupported capabilities produce clear errors (`WASM-ASYNC-E001`).
- [x] No silent backend fallback.

### Platform Verification
- [x] Linux native execution (verified live on `Linux 6.12.113+ x86_64`).
- [x] Windows native execution (verified on `windows-latest` via `windows-pe-gate`, CI run `46263565126` on `5539780`).
- [x] macOS compatibility and execution (verified on `macos-latest` for `aarch64-apple-darwin` and `x86_64-apple-darwin` via `macho-dyld-gate`, CI run `46263565126` on `5539780`).
- [x] WASM runtime verification where applicable (verified live via `wasmtime`).

### Quality
- [x] Formatting passes (`cargo fmt --all -- --check`).
- [x] Clippy passes (`cargo clippy --workspace --all-targets -- -D warnings`).
- [x] Workspace unit & crate tests pass (`adesh-runtime`, `adesh-object`, `adesh-linker`, `adesh-codegen`, main crate `--lib`).
- [x] Async integration tests pass (`phase20_async_e2e_test`, `phase20_backend_parity_test`).
- [x] Concurrency stress tests pass (`phase20_stress_security_test`).
- [x] Memory-safety tests pass (`native_phase19_memory_lifetime_test`, `phase20_runtime_tests`).
- [x] Security tests pass (`phase20_stress_security_test` handle/bounds/overflow/race/limit tests).
- [x] Benchmarks recorded (`docs/phase20/PHASE_20_BENCHMARKS.md`).
- [x] CI required jobs green (CI run `46263565126` on `5539780`: all 13 checks completed without failure; see the completion report for the per-job breakdown).
- [x] Documentation reconciled (`docs/phase20/*` and all 7 root/toolchain status documents).
- [x] Final certification report published (`docs/phase20/PHASE_20_FINAL_CERTIFICATION.md`).
