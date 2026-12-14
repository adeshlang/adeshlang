# Phase 28 Continuation Checkpoint

Updated: 2026-12-14

## Current branch intent

Continue Phase 28 ownership/resource lifecycle work without treating Cranelift NJIT as a required primary engine. Primary engines remain Interpreter, Adesh Native JIT, and Native AOT.

## Implemented in the latest continuation

- Added `processRelease` to the native AOT/process ABI and interpreter builtins. Release removes the managed table entry and best-effort kills/reaps a still-running child; stale releases are idempotent.
- Added `ChildProcess`/`ProcessHandle` `close()`/`release()` in `src/stdlib/Process.adesh`.
- Hardened FD allocation against wrap/revival; exhaustion fails closed and can emit `fd.overflow` when tracing.
- Added `shutdown_managed_io_resources()` for orderly test/runtime teardown of remaining managed processes and FDs.
- Added opt-in `--trace-resources` with a bounded event ring and counters in `adesh-runtime::resource_trace`.
- Added concurrent Shared/Weak, nested shared ownership, moved-owner, allocation stress, and process-release execution tests.
- DropPlanner now records LIFO drops for loop locals on `break`/`continue` (aligned with existing LIR emit sites); outer locals are preserved.
- Documented destruction order, overflow policies, feature matrix and remaining gaps in `PHASE28_IMPLEMENTATION_REPORT.md`.

## Verification

- `cargo test -p adesh-runtime --lib process_handle_tests -- --test-threads=1` → 7 passed
- `cargo test -p adesh-runtime --lib resource_trace -- --test-threads=1` → 1 passed
- `cargo test --lib process_release_tests -- --test-threads=1` → 2 passed
- `cargo test --test phase28_resource_lifecycle -- --test-threads=1` → 7 passed
- `cargo test --test phase28_alloc_stress -- --test-threads=1` → 2 passed
- `cargo test --test phase28_memory_report -- --test-threads=1` → 4 passed
- `cargo test --lib drop_insertion -- --test-threads=1` → 7 passed (includes break/continue)

## Still open

- Full language drop elaboration across all exits/engines (Unique/composite/owned beyond Shared/Weak/Borrow lowering).
- Automatic destructor glue for abandoned language wrappers beyond explicit `close`/`release`.
- Process-wide heap profiling and fragmentation estimates.
- Broader resource tracing (sockets/tasks/locks) and three-engine destruction differential suite.
- Phase 28 certification (do not claim complete).

See [PHASE28_IMPLEMENTATION_REPORT.md](PHASE28_IMPLEMENTATION_REPORT.md).
