# Phase 20 — Async Language Semantics Specification

> Design record from the time this was built. For what works today, see [status](../../status.md).

## 1. Syntax & Grammar

AdeshLang supports native asynchronous programming integrated with its existing type system, ownership checker, and `defer` cleanup semantics:

```adesh no-run
import "std:async" as rt;
import "std:channel" as ch;

async fn worker(c: i64, v: i64): i64 {
    await rt.sleep_ms(1);
    await ch.send(c, v);
    return v * 2;
}

async fn main() {
    let c = ch.bounded(4);
    let h = spawn worker(c, 21);
    let msg = await ch.recv(c);
    let ret = await h;
    ch.drop(c);
    println(msg + ret); // 63
}
```

### Supported Language Constructs
- **`async fn name(params...): RetType`**: Declares an asynchronous function whose effective return type is `Future<RetType>` (`src/typesystem/type_system/entry.rs: effective_ret_type`).
- **`await expr`**: Suspends execution of the enclosing `async fn` until the operand `Future<T>` resolves to `Ready(T)`, returning `T`. Nested `await` expressions (e.g. `await f(await g())`) are hoisted via ANF before state-machine lowering.
- **`spawn expr`**: Registers a future handle onto the native multithreaded work-stealing executor and returns a joinable task handle (`Future<T>`).
- **`async fn main()`**: Supported natively across Interpreter, NJIT, AOT, and WASM-WASI. On native backends, the compiler synthesizes an exported `main()` entry wrapper that constructs the `__adesh_async_main_ctor` coroutine frame and drives it to completion via `adesh_async_block_on`.
- **`defer { ... }` inside `async fn`**: Preserved across suspension points and executed in LIFO order on normal return, error exit, or cooperative cancellation.

---

## 2. Evaluation & Ownership Semantics

1. **Lazy vs. Eager Execution**:
   - Calling an `async fn` allocates and initializes its coroutine frame in `CORO_STATE_INIT` (`0`) and returns an opaque future handle. Execution of the body begins only when polled (lazy futures).
   - Passing a future handle to `spawn` immediately schedules it onto the executor (eager background execution).
2. **Suspension & Resumption**:
   - Each `await` stores the child future handle in the frame's dedicated `await_slot`, advances `state` to the resume state index, and returns `POLL_PENDING` (`0`) whenever the child returns `POLL_PENDING`.
   - When the child resolves to `POLL_READY` (`1`), the parent extracts its result via `adesh_async_future_result`, reloads live locals from the frame, and resumes.
3. **Drop & Cancellation**:
   - Dropping an incomplete future invokes `__coro_drop_<fn>`, which cancels and drops any active child future in `await_slot` and releases owned frame resources exactly once (guarded by `CORO_FLAG_DROPPED`).
   - Cancellation is **cooperative**: checked at every suspension point, timer wait, channel/sync wait, and I/O operation. Synchronous CPU loops without `await` are not forcibly preempted.
4. **Completion Invariants**:
   - Once a coroutine enters `CORO_STATE_COMPLETED`, `CORO_STATE_CANCELLED`, or `CORO_STATE_PANICKED`, subsequent polls never re-enter user code and safely return the terminal poll status.
5. **Thread Safety (`Send` Boundaries)**:
   - Values captured by a `spawn`ed task must be safe to migrate across worker threads. Borrowing non-owned stack references across `await` or `spawn` boundaries is rejected statically by the HIR async verifier.

---

## 3. Compile-Time Diagnostics

Implemented in `src/parsing/async_analysis.rs` (wired into `verify_hir_module_with_options`) and `src/backends/wasm/`:

| Code | Trigger | Action |
|---|---|---|
| `ASYNC-E001` | `await` used outside an `async fn` | Hard compile error |
| `ASYNC-E002` | `await` used inside a `defer` block | Hard compile error |
| `ASYNC-E003` | Borrowed reference (`&T` / `&mut T`) held live across an `await` suspension point | Hard compile error |
| `ASYNC-E004` | Non-`Send` borrowed value captured across `spawn` worker boundary | Hard compile error |
| `WASM-ASYNC-E001` | OS-only async module (`std:async`, `std:sync`, `std:channel`, `std:net`), `spawn`, or standalone-WASM async fn targeted at WASM | Hard compile error |
