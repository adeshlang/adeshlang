# Phase 28 Continuation Checkpoint

Updated: 2026-12-14

## Current branch intent

Continue Phase 28 ownership/resource lifecycle work without treating Cranelift NJIT as a required primary engine. Primary engines remain Interpreter, Adesh Native JIT, and Native AOT. Verification for this continuation uses **debug builds only**.

## Implemented in the latest continuation

- Added `processRelease` to the native AOT/process ABI and interpreter builtins. Release removes the managed table entry and best-effort kills/reaps a still-running child; stale releases are idempotent.
- Added `ProcessOwnerGuard` / `__owner` retention so abandoning a `ChildProcess` releases the managed table entry when the last language reference drops.
- Added `ChildProcess`/`ProcessHandle` `close()`/`release()` in `src/stdlib/Process.adesh`.
- Hardened FD allocation against wrap/revival; exhaustion fails closed and can emit `fd.overflow` when tracing.
- Added `shutdown_managed_io_resources()` for orderly test/runtime teardown of remaining managed processes and FDs.
- Added opt-in `--trace-resources` with a bounded event ring and counters in `adesh-runtime::resource_trace`, including TCP/UDP socket open/close.
- MemoryReport tracks `active_shared` / `active_unique` / `active_weak` and a bump fragmentation estimate; CLI prints them.
- LIR drop lowering emits `ArcDrop` for Shared and `value_drop` for owned Object/Instance/collections; DropPlanner covers break/continue loop locals.
- Added concurrent Shared/Weak, nested shared ownership, moved-owner, allocation stress, process-release, and cross-engine ownership/defer differential tests.

## Verification (debug)

- `cargo test -p adesh-runtime --lib process_handle -- --test-threads=1` → 7 passed
- `cargo test -p adesh-runtime --lib resource_trace -- --test-threads=1` → 1 passed
- `cargo test --lib process_release -- --test-threads=1` → 3 passed
- `cargo test --lib break_emits_arc_drop` / `owned_object_drop` → passed
- `cargo test --test phase28_resource_lifecycle` → 7 passed
- `cargo test --test phase28_alloc_stress` → 2 passed
- `cargo test --test phase28_memory_report` → 5 passed
- `cargo test --test phase28_ownership_differential` → 2 passed (interp/NJIT/AOT)

## Still open

- Full language drop elaboration across all exits/engines for every composite/partial-init path.
- Broader resource tracing (tasks/locks) and heap-wide profiling.
- Phase 28 certification (do not claim complete).

See [PHASE28_IMPLEMENTATION_REPORT.md](PHASE28_IMPLEMENTATION_REPORT.md).
