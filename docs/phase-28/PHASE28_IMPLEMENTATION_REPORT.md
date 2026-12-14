# Phase 28 Implementation Report

Updated: 2026-12-14

This report records verified Phase 28 progress. Features are marked complete only when execution evidence exists. Structural APIs alone are not treated as completion.

## Stages completed in this continuation

| Stage | Status | Evidence |
|---|---|---|
| A Audit | Complete | [PHASE28_AUDIT.md](PHASE28_AUDIT.md) plus source re-check of process/FD/handle/allocator paths |
| B Ownership design | Complete (spec) | [PHASE28_OWNERSHIP_MODEL.md](PHASE28_OWNERSHIP_MODEL.md); runtime tracker Shared/Moved/Poisoned preservation |
| C Move-aware destruction | Partial→improved | Bump reverse-order destructors verified; DropPlanner now emits Break/Continue loop-local drops; Unique/composite/all-exit elaboration remains open |
| D Shared/weak + handles | Partial→improved | Concurrent Shared/Weak tests; weak non-resurrection; prior slab retirement retained |
| E Resource cleanup | Improved | `processRelease`, FD overflow fail-closed, shutdown reap, Process.adesh `close`/`release` |
| F Allocator/profiling | Improved | Existing bump/report retained; `--trace-resources` added; allocation stress tests added |
| G Cross-engine tests | Partial | Interpreter + native ABI process release tests; Shared/Weak concurrency; full three-engine destruction parity still open |
| H Documentation | Updated | This report, resource/handle/diagnostics/test-matrix updates |

## Feature matrix (verified vs pending)

| Feature | Interpreter | Adesh Native JIT | Native AOT | Notes |
|---|---|---|---|---|
| Ownership trackers | Partial | Partial | Partial | Runtime tracker + compile-time passes; not universal end-to-end certification |
| Shared / Weak | Verified helpers | Shared host ARC | Shared host ARC | Concurrent clone/upgrade tests pass; strong cycles still leak by design |
| Unique move helpers | Verified helpers | N/A wrapper | N/A wrapper | Host `Unique<T>` move-only; language-wide move elaboration incomplete |
| Process abandon cleanup | Verified | Uses runtime ABI when linked | Verified | `processRelease` + stdlib `ChildProcess.close/release` |
| FD overflow policy | N/A (different path) | Runtime ABI | Verified | Checked FD allocator refuses wrap |
| Handle slab non-revival | N/A | Verified earlier | Verified earlier | Generation exhaustion retires slots |
| Drop order (bump/arena) | Verified helpers | Shared helpers | Shared helpers | Reverse allocation order; panic continuation |
| Drop order (language all exits) | Partial | Partial | Partial | Defer/scope coverage exists; full matrix open |
| `--memory-report` | Verified | Verified flag | Verified flag | Instrumented arena/bump helpers only |
| `--trace-resources` | Verified flag/API | Verified API | Verified API | Process/FD lifecycle ring; not full OS audit |
| Cross-engine destruction parity | Pending | Pending | Pending | Differential ownership/destruction suite incomplete |

## Destruction order (documented)

1. **Bump/arena typed allocations:** reverse allocation order on reset/drop. A destructor panic is caught so remaining destructors still run; the first panic is resumed after cleanup when the thread is not already unwinding.
2. **Interpreter scopes:** defers run on normal exit, return, break/continue and error paths before scope teardown.
3. **Managed processes:** explicit `wait` reaps and retires the handle (AOT removes immediately; interpreter may retain exited metadata until `processRelease`). `processRelease`/`close` removes the table entry and best-effort kills/reaps a still-running child.
4. **File descriptors:** `sys_close` removes the owning table entry; in-flight operations may retain an `Arc` lease until completion.
5. **Shared/Weak:** last strong drop destroys the value; weak upgrades fail afterward and never resurrect the object.

Moved values must not be destroyed twice: bump drop records are drained once; process/FD table removals are idempotent; handle slabs refuse stale generation reuse.

## Overflow / underflow policies

| Resource | Policy |
|---|---|
| Process handles (AOT + interpreter) | Checked monotonic IDs; exhaustion fails closed; spawn tears down the child if a handle cannot be allocated |
| File descriptors (AOT `sys_open`/`sys_socket`) | Checked monotonic IDs starting at 3; exhaustion returns `-1` and records `fd.overflow` when tracing |
| Handle-slab generations | Increment until max; then retire slot permanently (no wrap/revival) |
| Ownership immutable borrow count | Saturation fails closed |
| Memory report counters | Saturating arithmetic |
| Shared strong cycles | Not collected; use Weak back-edges |

## Test evidence (this continuation)

```text
cargo test -p adesh-runtime --lib process_handle_tests -- --test-threads=1
  → 7 passed (release, overflow, shutdown, prior spawn/wait cases)

cargo test -p adesh-runtime --lib resource_trace -- --test-threads=1
  → 1 passed

cargo test --lib process_release_tests -- --test-threads=1
  → 2 passed (interpreter release + overflow)

cargo test --test phase28_resource_lifecycle -- --test-threads=1
  → 7 passed (Shared/Weak concurrency, nested ownership, CLI flag, trace)

cargo test --test phase28_alloc_stress -- --test-threads=1
  → 2 passed

cargo test --test phase28_memory_report -- --test-threads=1
  → 4 passed
```

## Performance samples

`phase28_alloc_stress` repeatedly allocates/resets bump and arena helpers (200×64 bump rounds; 500 arena+bump cycles with reporting enabled). Current bytes return to 0 after reset; the stress run completes well under the 30s safety bound in debug. These are correctness-oriented samples, not Criterion regressions.

## Known limitations

- Language-level automatic destructor invocation for every `ChildProcess` drop path is not fully elaborated across all engines; callers should use `close()`/`release()` or `wait()`.
- `--trace-resources` covers process/FD lifecycle events wired into the native ABI and interpreter process builtins, not every OS resource type.
- Memory reporting remains helper-scoped, not process-wide heap interception.
- Cross-engine differential destruction/order tests remain incomplete; the prior phase-22 capability-diagnostic hang is unrelated and still unresolved.
- Strong reference cycles still leak by reference-counting semantics.
- Async task cancellation ownership and lock/channel RAII across engines remain open.

## Suggested next phase

1. Finish language drop elaboration for composites, partial init, and all control-flow exits with three-engine differential traces.
2. Wire automatic `ChildProcess`/`File` destruction into interpreter/NJIT/AOT drop glue where ownership is unique.
3. Expand `--trace-resources` to sockets/tasks/locks with per-type counters in the memory report.
4. Add Criterion benches for bump/arena/handle slabs with instrumentation on/off.
5. Isolate or fix the hanging phase-22 capability diagnostic before claiming broader parity.
