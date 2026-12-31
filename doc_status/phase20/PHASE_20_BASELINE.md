# Phase 20 Baseline Audit — Native Async Runtime, Coroutine Compiler & Concurrency Infrastructure

**Repository:** `adeshlang/adeshlang`  
**Base Commit:** `793148d` (`main`, post-Phase 19 certification)  
**Branch:** `phase-20-native-async-runtime`  
**Toolchain:** `rustc 1.100.1`, `cargo 1.100.1`  
**Host Platform:** Linux `x86_64` (`6.12.113+`, 4 vCPUs)  
**Audit Date:** 2026-11-29

---

## 1. Existing Implementation Inventory

### 1.1 Compiler Frontend & IR
| Component | Location | Baseline Status |
|---|---|---|
| Lexer & Parser | `src/parsing/lexer.rs`, `src/parsing/parser/{declarations,functions,expressions_primary,expressions_unary,classes,type_decls}.rs` | Parses `async fn`, `async` methods, `async` lambdas/arrow functions, `await <expr>`, and `spawn <expr>` into AST (`Function.is_async`, `ExprKind::Fn(..., is_async)`, `ExprKind::Await`, `ExprKind::Spawn`). |
| AST & HIR | `src/parsing/ast.rs`, `src/parsing/hir.rs`, `src/parsing/hir_lower.rs` | Represents `HirFunction.is_async`, `HirMethod.is_async`, `HirExpr::Lambda(..., is_async)`, `HirExpr::Await`, `HirExpr::Spawn`, `HirType::Promise(Box<HirType>)`. |
| Typed HIR Verification | `src/parsing/hir_type_verify.rs` | Traverses `HirExpr::Await` and `HirExpr::Spawn` sub-expressions, but does **not** verify async context validity, invalid suspension points (`defer`, non-async helpers), borrow-across-await safety, or non-`Send` captures across `spawn`. |
| CFG & Borrow Analysis | `src/parsing/cfg_borrow/{cfg,dataflow,panic_paths}.rs` | Traverses `Await`/`Spawn` as ordinary expressions; does **not** model suspension-point liveness or cross-suspension borrow invalidation. |
| MIR / VIR | `src/ir/mir/`, `src/ir/vir/` | No coroutine/state-machine transformation pass. |
| Native HIR -> Machine IR Lowering | `src/backends/native/lower.rs` | Explicitly **rejects** `async fn` (line 11567), `async` lambdas (line 8012), and `await` on non-thread handles (line 11261) with `unsupported("... (the native backend has no async runtime)")`. Only `spawn worker(arg)` + `await handle` lowers to `adesh_thread_spawn`/`adesh_thread_join` (1 OS thread per spawn). |
| Machine IR & Verifier | `crates/adesh-codegen/src/machine_ir.rs`, `crates/adesh-codegen/src/opt/verifier.rs` | Full Machine IR + `MachineIRVerifier` enforced across targets; ready to verify coroutine constructor/poll/drop functions. |
| Native Standard Library | `crates/adesh-codegen/src/stdlib_builder.rs`, `src/backends/native/lower.rs` | `StdlibAdobBuilder` emits real Machine IR ADOB/`AdobBundle` for `std:io`, `std:string`, `std:collections`, `std:math`, `std:time` (`clock`, `now_ms`), `std:fs`, `std:path`. No `std:async`, `std:sync`, `std:channel`, `std:net`, or async timer/file APIs. |
| Linker | `linker/src/{linker,os_router,layout,intrinsics/mod}.rs` | Routes `aot_*`, `adesh_*`, `__adesh_*` to `libadesh_runtime.a` / `adesh_runtime.lib` and `libadesh_std.adob`; preserves `.eh_frame` (ELF) and `.pdata`/`.xdata` (PE). |

### 1.2 Runtime & Concurrency Infrastructure
| Component | Location | Baseline Status |
|---|---|---|
| Native Runtime Crate | `crates/adesh-runtime/` | Standalone staticlib/rlib with **zero Tokio dependency**. Contains `RuntimeMutex`, ARC (`adesh_rt_arc_*`, `adesh_rt_weak_*`), scoped tracked allocator (`adesh_rt_scope_*`, `adesh_rt_alloc_tracked`), ELF/Win64 unwinding (`unwind_abi.rs`), bounds-checked I/O (`sys_io.rs`, `stream_io.rs`). |
| Skeletal Async Executor | `crates/adesh-runtime/src/async_rt.rs` | 170-line prototype: single `Mutex<VecDeque<Arc<Task>>>`, no-op `dummy_waker()`, busy-yielding `block_on`, and an `EventMuxKind` enum with no reactor implementation. |
| Worker Thread Pool | `crates/adesh-runtime/src/threading/mod.rs` | Reusable `AdeshThreadPool` with Condvar worker parking and per-task `catch_unwind` panic containment; plus `AdeshMutex`, `AdeshRwLock`, `AdeshCondVar`, `AdeshSemaphore`, `AdeshOnce`, `AdeshSpinLock`, `AdeshAtomicI64`, and raw `adesh_thread_spawn`/`adesh_thread_join` C ABI. |
| Concurrency v2 | `crates/adesh-runtime/src/concurrency_v2.rs` | `CancellationToken` (single `AtomicBool`, no hierarchy or wakers), `TaskScope` (spawns one OS thread per task and polls every 1ms in `join_all`), blocking `Channel<T>`, `ConcurrentMap<K,V>`. |
| Interpreter Async Runtime | `src/execution/runtime_core/interpreter_core.rs`, `src/runtime/stdlib_src/async_runtime/mod.rs` | Promise/microtask queue + `setTimeout`/`setInterval` timer thread; `ExprKind::Await` blocks on Promise; `ExprKind::Spawn` wraps value in Promise. |
| Parallel Scheduler | `src/runtime/scheduler/` | Rayon-backed work-stealing scheduler used by interpreter `Parallel.*` APIs. |

---

## 2. Dependency Inventory (Tokio Audit)

| Location | Tokio Usage | Verdict |
|---|---|---|
| `crates/adesh-runtime/Cargo.toml` | **None** | Native AOT runtime is 100% Tokio-free and must remain Tokio-free. |
| `Cargo.toml` (`adeshlang`) | Used exclusively in `src/runtime/stdlib_src/http/server/server.rs` (interpreter HTTP/3 QUIC server via `quinn`). | Unrelated to native async runtime execution; retain for interpreter HTTP/3 compatibility without touching native execution. |
| `editor/Cargo.toml` | Used in standalone TUI editor (`editor/src/{main,lsp,runner}.rs`). | Tooling-only; unrelated to native async runtime. |
| `ARO/desktop/src-tauri/` | Tauri desktop runtime lockfile. | Unrelated to native async runtime. |

---

## 3. Architectural Gaps

1. **No Async Semantic Analysis / Diagnostics**: Invalid `await` outside async contexts, `await` inside `defer`, borrows held across suspension points, and non-`Send` raw-pointer captures across `spawn` are not diagnosed before codegen.
2. **No Coroutine / State-Machine Compiler**: `async fn`, `async` lambdas, and `await` are rejected by native lowering; there is no suspension-point analysis, liveness-pruned coroutine frame layout, poll state machine, or drop state machine.
3. **No Production Native Async Executor**: `async_rt.rs` uses a no-op waker and busy-looping `block_on`; no task state machine, no wake coalescing, no stale-waker protection, no work-stealing multithreaded scheduler, no dedicated bounded blocking pool, no task-local storage, and no runtime observability.
4. **No Structured Concurrency on Native Tasks**: `TaskScope` spawns an OS thread per task and sleeps in a 1ms loop instead of scheduling tasks on the worker pool with hierarchical cancellation and Condvar/waker notification.
5. **No Timer Reactor**: No monotonic min-heap/wheel timer reactor; no `sleep`, `sleep_until`, `timeout`, `interval`, or O(1) timer cancellation without thread-per-timer.
6. **No OS Async I/O Reactor or Async Networking**: `EventMuxKind` is an empty enum; no `epoll` (Linux), `kqueue` (macOS), or `IOCP` (Windows) readiness/completion driver; no `AsyncTcpListener`, `AsyncTcpStream`, `AsyncUdpSocket`, or blocking-pool `AsyncFile`.
7. **No Async-Aware Channels or Sync Primitives**: Existing `Channel`, `AdeshMutex`, `AdeshRwLock`, `AdeshSemaphore` block OS threads instead of suspending tasks with wakers.
8. **No Cross-Backend Parity for Async**: Only the interpreter executes `async fn`; NJIT, AOT, and WASM either reject async or lack coroutine lowering.
9. **No Native Async Standard Library**: `StdlibAdobBuilder` and native lowering do not expose `std:async`, `std:sync`, `std:channel`, `std:net`, or async `std:time`/`std:fs`.
10. **Pre-existing Cargo 1.100.1 Manifest Warnings**: 8 workspace crates lack `[lints] workspace = true` (`cargo::missing_lints_inheritance`), and `crates/adesh-codegen/Cargo.toml` has 3 unused dependencies (`num-bigint`, `rustc-hash`, `target-lexicon`).

---

## 4. Baseline Backend Capability Matrix

| Backend | `async fn` / `await` | Coroutine State Machine | Executor & Timers | Async I/O & Net | Structured Concurrency & Sync |
|---|---|---|---|---|---|
| **Interpreter** | Promise microtasks (partial) | Interpreted Promise | Background timer thread | Sync/blocking | Partial (`thread.*`) |
| **Native JIT (NJIT)** | Rejected / broken | Not implemented | Not implemented | Not implemented | Not implemented |
| **Native AOT** | Explicitly rejected | Not implemented | Skeletal `AsyncExecutor` (unused) | Not implemented | Thread-per-task `TaskScope` only |
| **WASM** | Rejected (`unsupported expression`) | Not implemented | Not implemented | Host-dependent (not modeled) | Not implemented |

---

## 5. Runtime Risks & Mitigation Plan

- **Lost wakeups / double scheduling / UAF wakers**: Mitigate via atomic 64-bit task state + generation-validated `Arc<TaskHeader>` wakers + `NOTIFIED` re-poll bit during `RUNNING`.
- **Worker starvation from blocking I/O or FFI**: Mitigate via dedicated bounded `BlockingPool` separate from async workers, plus cooperative poll budgets.
- **Unbounded resource exhaustion**: Mitigate via configurable `RuntimeConfig` caps (max tasks, max queue depth, max timers, bounded channels, checked buffer arithmetic).
- **Task panics corrupting worker pool or leaking frames**: Mitigate via `catch_unwind` around every poll, explicit `FAILED` state transition, RAII task-local guard, and coroutine `drop_fn` cleanup.
- **Cancellation races and double-drop**: Mitigate via atomic frame lifecycle flags, idempotent completion/cancellation states, and deterministic LIFO `defer` execution.
- **Freestanding / AOT static linking**: All new runtime code lives in `crates/adesh-runtime` using only `std` + `libc` (Unix) / `windows-sys` (Windows) with zero Tokio dependency; `adesh-linker` already routes `adesh_*` symbols cleanly.

---

## 6. Test Baseline (Pre-Phase 20)

- `cargo check -p adesh-runtime -p adesh-codegen`: passes (with 8 `missing_lints_inheritance` and 3 `unused_dependencies` warnings under Rust 1.100.1 — targeted for immediate cleanup).
- Existing async/concurrency tests:
  - `tests/async.rs` (3 interpreter tests)
  - `tests/native_phase9_runtime_e2e_test.rs` (2 `AsyncExecutor` / `EventMuxKind` tests)
  - `tests/native_phase10_async_e2e_test.rs` (2 `TaskScope` tests)
  - `tests/native_phase10_concurrency_e2e_test.rs` (blocking `Channel` / `ConcurrentMap` tests)
  - `tests/native_semantics_e2e_test.rs::test_native_rejects_async` (to be updated once native async is implemented)

---

## 7. Phased Implementation Plan

1. **Workspace hygiene & Phase 20.0 baseline**: Fix all manifest lint/unused-dep warnings; commit `PHASE_20_BASELINE.md`.
2. **Native Async Runtime Core (`crates/adesh-runtime/src/async_rt/`)**:
   - Future/Poll & C-ABI coroutine frame lifecycle (`future.rs`)
   - Generation-safe atomic Waker (`waker.rs`)
   - Single-thread, current-thread, & multi-thread work-stealing Executor + bounded BlockingPool (`executor.rs`)
   - Structured concurrency `AsyncTaskScope` + hierarchical `CancellationToken` (`scope.rs` + upgrade `concurrency_v2.rs`)
   - Monotonic min-heap Timer Reactor (`timer.rs`)
   - Cross-platform OS I/O Reactor (`epoll` / `kqueue` / `IOCP`) + `AsyncRead`/`AsyncWrite` (`io.rs`)
   - Native Async TCP & UDP networking (`net.rs`)
   - Blocking-pool Async File I/O (`fs.rs`)
   - Async Channels: bounded MPMC, oneshot, broadcast, unbounded (`channel.rs`)
   - Async Sync Primitives: `AsyncMutex`, `AsyncRwLock`, `AsyncSemaphore`, `AsyncNotify`, `AsyncBarrier`, `AsyncOnceCell` (`sync.rs`)
   - Task-local storage & context propagation (`task_local.rs`)
   - Lock-free observability metrics & optional tracing (`diagnostics.rs`)
   - Complete C-ABI exports (`c_abi.rs`)
3. **Language Semantics & Compiler Coroutine Transformation**:
   - Async semantic analysis & borrow-across-suspension diagnostics (`src/parsing/async_analysis.rs`, `hir_type_verify.rs`, `cfg_borrow/`)
   - Coroutine suspension-point analysis, liveness-pruned frame layout, and Machine IR state-machine lowering (`src/backends/native/coroutine.rs`, `src/backends/native/lower.rs`)
   - `MachineIRVerifier` validation of all generated coroutine constructor, poll, and drop functions
4. **Standard Library & 4-Backend Integration**:
   - Native stdlib ADOB modules (`std:async`, `std:sync`, `std:channel`, `std:net`, async `std:time`/`std:fs`) in `StdlibAdobBuilder` and `src/backends/native/lower.rs`
   - NJIT symbol resolution & native async execution (`src/backends/jit/native/`)
   - Interpreter parity for `async fn main()`, `std:async`, `std:sync`, `std:channel`, `std:net`, `std:time`
   - WASM cooperative coroutine lowering for pure-compute `async fn`/`await` + explicit capability diagnostics for OS threads/networking
   - CLI `--async-stats` / `--async-trace` support
5. **Testing, Stress Testing, Security Audit, Benchmarks, CI & Documentation**:
   - Complete Phase 20 integration, stress, security, memory-safety, and 4-way differential parity test suites
   - Criterion / native benchmarks recorded with real hardware metrics
   - Cross-platform CI updates in `.github/workflows/ci.yml`
   - Complete `docs/phase20/` suite, top-level doc reconciliation, and `PHASE_20_FINAL_CERTIFICATION.md`
