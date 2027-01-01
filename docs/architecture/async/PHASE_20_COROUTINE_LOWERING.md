# Phase 20 — Coroutine & State-Machine Compiler Lowering

> Design record from the time this was built. For what works today, see [status](../../status.md).

## 1. Pipeline Overview

Implemented in `src/backends/native/coroutine.rs` and `src/backends/native/lower.rs`:

```text
HIR Async Function
  │
  ├─► 1. ANF Hoisting (hoist nested `await` subexpressions into temps)
  ├─► 2. Loop Desugaring (`for-in` containing `await` -> explicit `while`)
  ├─► 3. Suspension Point Indexing (state 0 = entry, 1..N = resume points)
  ├─► 4. Back-Edge-Aware Liveness Analysis
  │      - Computes variables live across at least one suspension point
  │      - Dead locals remain purely in registers/stack (excluded from frame)
  ├─► 5. Coroutine Frame Layout Calculation
  │      - 64-byte CoroFrameHeader + 8-byte aligned slots for live locals & active child handle
  │      - Total frame size rounded up to 16-byte alignment with checked arithmetic
  └─► 6. Machine IR Code Generation (verified by MachineIRVerifier)
         - `<name>(params...) -> i64`              (frame constructor + handle registration)
         - `__coro_poll_<name>(frame, waker) -> i64` (state-machine poll function)
         - `__coro_drop_<name>(frame) -> void`      (idempotent cleanup & child cancellation)
         - `main() -> i64`                         (only for `async fn main`, invokes `adesh_async_block_on`)
```

---

## 2. Coroutine Frame ABI Layout (`CoroFrameHeader`)

All native targets (x86_64, AArch64, RISC-V 64) share a 64-byte, 16-byte-aligned header (`crates/adesh-runtime/src/async_rt/future.rs`):

| Offset | Size | Field | Description |
|---|---|---|---|
| `0` | 8 | `state: u64` | `0` = INIT, `1..N` = resume points, `u64::MAX-2` = COMPLETED, `u64::MAX-1` = CANCELLED, `u64::MAX` = PANICKED |
| `8` | 8 | `poll_fn: usize` | Function pointer to `__coro_poll_<name>` |
| `16` | 8 | `drop_fn: usize` | Function pointer to `__coro_drop_<name>` |
| `24` | 8 | `result: i64` | Resolved return value (valid when `CORO_FLAG_RESULT_VALID` set) |
| `32` | 8 | `error: i64` | Error / panic payload handle |
| `40` | 8 | `flags: u64` | Bitmask: `CANCELLED` (1), `DROPPED` (2), `RESULT_VALID` (4) |
| `48` | 8 | `frame_size: usize` | Checked allocation size (64..=`MAX_CORO_FRAME_BYTES` = 16 MiB) |
| `56` | 8 | `await_slot: i64` | Currently awaited child future handle (0 if none) |
| `64..` | 8 * K | `live_locals[0..K]` | Only parameters and locals proven live across at least one `await` |

---

## 3. State Transitions & Cleanup Safety

1. **Initial Poll (`state == 0`)**: Loads captured parameters from `live_locals`, executes straight-line code until the first `await` or `return`.
2. **At Suspension (`await child`)**:
   - Evaluates `child` to a native future handle and stores it in `frame.await_slot` (offset 56).
   - Spills all locals live across this point into `live_locals[...]`.
   - Sets `frame.state = resume_id` and immediately polls `child` via `adesh_async_future_poll(child, waker)`.
   - If `POLL_PENDING` (`0`): returns `POLL_PENDING`.
   - If `POLL_READY` (`1`): extracts result via `adesh_async_future_result(child)`, clears `await_slot = 0`, and continues inline without extra scheduler round-trips.
   - If `POLL_CANCELLED` (`2`) or `POLL_PANICKED` (`3`): runs deferred cleanup blocks, sets terminal state, and propagates status.
3. **Cancellation & Drop (`__coro_drop_<name>`)**:
   - Checks `CORO_FLAG_DROPPED`; if already dropped, returns immediately (prevents double-free / double-drop).
   - If `await_slot != 0`, calls `adesh_async_future_cancel(await_slot)` and `adesh_async_future_drop(await_slot)`.
   - Marks `CORO_FLAG_DROPPED` before `free_coro_frame` releases heap memory.
4. **Verification**: Every synthesized `MachineFunction` passes `MachineIRVerifier` before NJIT compilation or AOT emission.
