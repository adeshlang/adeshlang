# Phase 22.2 — WASM Async Futures & Execution Model

**Date:** 2026-12-04  
**Primary Sources:** `src/backends/wasm/async_sm.rs`, `src/backends/wasm/compiler.rs`, `examples/phase-21x-wasm/host/adesh_net_abi.mjs`

## 1. Execution Model Distinction

- **Native Targets (Interpreter / NJIT / AOT)**: Use `crates/adesh-runtime/src/async_rt/` (epoll/kqueue/IOCP reactor, OS worker threads).
- **Browser / WASI WASM**: `std:async`, `std:sync`, `std:channel`, and OS `spawn` are explicitly refused at compile time with `WASM-ASYNC-E001`. Pure `async fn` / `await` compiles to coroutine state machines driven by host async I/O handles (`adesh_http_request_start`, `adesh_http_poll`, `adesh_http_cancel`).

## 2. Future State Machine (`async_sm.rs`)

- **Frame Header (16 bytes)**: `FRAME_OFF_STATE` (0), `FRAME_OFF_HANDLE` (4), `FRAME_OFF_RESULT` (8), `FRAME_OFF_FLAGS` (12: `FRAME_FLAG_CANCELLED`, `FRAME_FLAG_ERROR`).
- **States (`FutureState`)**: `Pending` (`0`), `Ready` (`1`), `Error(i32)` (`<0`), `Cancelled` (`-2`). Terminal-state transition guard rejects double-completion or post-cancellation transitions (`WASM-ASYNC-E002`).
- **Nested & Control-Flow Awaits**:
  - Top-level `await` statements in `async fn` compile to segmented state-machine resume states with local spill/restore.
  - Awaits inside `while` loops, `if`/`else` branches, and nested `await async_fn(...)` calls are verified via `async_loop_await.adesh`, `nested_async_calls.adesh`, and `async_fn_two_awaits.adesh`.
  - Coroutine await polling reads `frame_local + FRAME_OFF_HANDLE` directly rather than a shared global slot, preventing handle clobbering across nested async calls.

## 3. Cancellation & Cleanup

- `adesh_http_cancel(handle)` aborts in-flight Worker/Fetch work, poisons/retires the worker slot, removes the handle from `httpHandles`, and marks it freed.
- Subsequent `adesh_http_poll(handle)` returns `-1` (freed) or `-2` (aborted), guaranteeing poll loops exit cleanly without spinning.
