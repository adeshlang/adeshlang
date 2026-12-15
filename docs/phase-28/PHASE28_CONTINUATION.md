# Phase 28 Continuation Checkpoint

Updated: 2026-12-14

## Current branch intent

Continue Phase 28 ownership/resource lifecycle work without treating Cranelift NJIT as a required primary engine. Primary engines remain Interpreter, Adesh Native JIT, and Native AOT. Verification for this continuation uses **debug builds only**.

## Implemented in the latest continuation

- `processRelease` + `ProcessOwnerGuard`/`__owner` auto-release for abandoned process wrappers.
- FD overflow fail-closed; `shutdown_managed_io_resources()`; `--trace-resources` for process/FD/socket/**task**/**lock** events.
- MemoryReport `active_*` + bump fragmentation; **process-wide heap profiling** via `ProfilingAllocator` (installed in the `adesh` binary when `mimalloc` is off) gated by `--memory-report` / `--profile-allocations`.
- DropPlanner: break/continue + **throw** (LIFO, partial-init prefix); LIR `ArcDrop` / `value_drop`.
- Native Shared argument ownership transferred to callee so EH/SEH cleanup drops Shared params (fixes Win64 strong-count leak after catch).
- Cross-engine differential suite: share/weak, break/continue, early-return/throw defers, nested share scopes.

## Verification (debug)

See [PHASE28_TEST_MATRIX.md](PHASE28_TEST_MATRIX.md) and [PHASE28_IMPLEMENTATION_REPORT.md](PHASE28_IMPLEMENTATION_REPORT.md).

## Still open

- Multi-OS certification for File/FFI destructor glue beyond the current Linux/debug coverage.
- Phase 28 end-to-end certification (do not claim complete).

## Added in this continuation pass

- Try-scoped defer-before-catch on LIR/NJIT exception checks (differential covers NJIT/AOT).
- Channel open/close `--trace-resources` events; async + interpreter endpoint RAII Drop.
- `FileOwnerGuard` / `fileOpen` / `fileRelease` + interpreter `__owner` token; `FfiOwnedPtr` RAII for FFI transfers.
