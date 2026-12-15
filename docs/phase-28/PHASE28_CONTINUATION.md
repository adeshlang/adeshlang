# Phase 28 Continuation Checkpoint

Updated: 2026-12-15

## Current branch intent

Continue Phase 28 ownership/resource lifecycle work without treating Cranelift NJIT as a required primary engine. Primary engines remain Interpreter, Adesh Native JIT, and Native AOT. Verification for this continuation uses **debug builds only**.

## Implemented in the latest continuation

- `processRelease` + `ProcessOwnerGuard`/`__owner` auto-release for abandoned process wrappers.
- FD overflow fail-closed; `shutdown_managed_io_resources()`; `--trace-resources` for process/FD/socket/**task**/**lock**/**channel** events.
- MemoryReport `active_*` + bump fragmentation; **process-wide heap profiling** via `ProfilingAllocator`.
- DropPlanner: break/continue + **throw** (LIFO, partial-init prefix); ForIn/LetTuple bindings; LIR `ArcDrop` / `aot_release_handle`.
- Native Shared argument ownership transferred to callee so EH/SEH cleanup drops Shared params.
- Try-scoped defer-before-catch on LIR/NJIT; **call-exception Shared/Owned drops** via `drop_scopes`.
- Channel open/close tracing; interpreter endpoint `__owner`; broadcast sender Drop.
- `FileOwnerGuard` / `fileOpen` / `fileRelease`; AOT `ObjectResourceOwner` bound to object handles.
- `FfiOwnedPtr` RAII for FFI transfers.
- Cross-engine differentials including call-exception share destruction log.

## Verification (debug)

See [PHASE28_TEST_MATRIX.md](PHASE28_TEST_MATRIX.md), [PHASE28_IMPLEMENTATION_REPORT.md](PHASE28_IMPLEMENTATION_REPORT.md), and [PHASE28_DEEP_REVIEW.md](PHASE28_DEEP_REVIEW.md).

## Still open

- Field-level / partial-move drop elaboration; nested closure DropPlans; Shared cycles.
- Process wait retirement parity (interpreter vs AOT); File.adesh matrix; PE-hosted SEH differentials.
- Phase 28 end-to-end certification (do not claim complete).
