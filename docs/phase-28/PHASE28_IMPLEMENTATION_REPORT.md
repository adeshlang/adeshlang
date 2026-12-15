# Phase 28 Implementation Report

Updated: 2026-12-15

This report records verified Phase 28 progress. Features are marked complete only when execution evidence exists. Structural APIs alone are not treated as completion.

## Stages completed in this continuation

| Stage | Status | Evidence |
|---|---|---|
| A Audit | Complete | [PHASE28_AUDIT.md](PHASE28_AUDIT.md) plus source re-check of process/FD/handle/allocator paths |
| B Ownership design | Complete (spec) | [PHASE28_OWNERSHIP_MODEL.md](PHASE28_OWNERSHIP_MODEL.md); runtime tracker Shared/Moved/Poisoned preservation |
| C Move-aware destruction | Improved | DropPlanner Break/Continue/Throw + ForIn/LetTuple; LIR Shared→`ArcDrop`, owned→`aot_release_handle`; call-exception live drops |
| D Shared/weak + handles | Improved | Concurrent Shared/Weak tests; Win64 SEH Shared strong-count leak fixed via callee-owned Shared params |
| E Resource cleanup | Improved | process/FD/socket/channel + task/lock tracing; ProcessOwnerGuard + FileOwnerGuard + AOT `ObjectResourceOwner` + channel endpoint `__owner` |
| F Allocator/profiling | Improved | MemoryReport `active_*` + bump fragmentation; process-wide `ProfilingAllocator` heap counters |
| G Cross-engine tests | Improved | share/weak, break/continue, early-return/throw defers, nested share scopes |
| H Documentation | Updated | This report, resource/handle/diagnostics/test-matrix updates |

## Feature matrix (verified vs pending)

| Feature | Interpreter | Adesh Native JIT | Native AOT | Notes |
|---|---|---|---|---|
| Ownership trackers | Partial | Partial | Partial | Runtime tracker + compile-time passes; not universal end-to-end certification |
| Shared / Weak | Verified helpers | Shared host ARC | Shared host ARC | Concurrent clone/upgrade tests pass; strong counts match across engines in differential |
| Unique move helpers | Verified helpers | N/A wrapper | N/A wrapper | Host `Unique<T>` move-only; language-wide move elaboration incomplete |
| Process abandon cleanup | Verified | Uses runtime ABI when linked | Verified | `processRelease` + `__owner` RAII + stdlib `ChildProcess.release` |
| FD overflow policy | N/A (different path) | Runtime ABI | Verified | Checked FD allocator refuses wrap |
| Handle slab non-revival | N/A | Verified earlier | Verified earlier | Generation exhaustion retires slots |
| Drop order (bump/arena) | Verified helpers | Shared helpers | Shared helpers | Reverse allocation order; panic continuation |
| Drop order (language all exits) | Partial | Partial | Partial | Defer + break/continue LIR drops verified; full matrix open |
| `--memory-report` | Verified | Verified flag | Verified flag | Instrumented arena/bump + active smart pointers |
| `--trace-resources` | Verified | Verified API | Verified API | Process/FD/socket/channel lifecycle ring |
| Channel endpoint Drop | Verified | Shared async Drop | Shared async Drop | Last sender/receiver closes + traces; interpreter `__owner` |
| File RAII close | Verified | Runtime ABI | Verified | `FileOwnerGuard` / `fileOpen` / `fileRelease` + `__owner` |
| Cross-engine destruction parity | Improved | Improved | Improved | share/weak counts + defer LIFO match; not full destructor matrix |

## Destruction order (documented)

1. **Bump/arena typed allocations:** reverse allocation order on reset/drop. A destructor panic is caught so remaining destructors still run; the first panic is resumed after cleanup when the thread is not already unwinding.
2. **Interpreter scopes:** defers run on normal exit, return, break/continue and error paths before scope teardown.
3. **Managed processes:** explicit `wait` reaps and retires the handle (AOT removes immediately; interpreter may retain exited metadata until `processRelease`). Dropping the last `__owner` token or calling `processRelease`/`close` removes the table entry and best-effort kills/reaps a still-running child.
4. **File descriptors:** `sys_close` / `fileRelease` remove the owning table entry; `FileOwnerGuard` and interpreter `fileOpen` `__owner` close on last drop. In-flight operations may retain an `Arc` lease until completion.
4b. **Channels:** open/close resource-trace events; last async or interpreter endpoint drop closes the channel exactly once.
5. **Sockets:** TCP stream Drop and TCP/UDP/listener `close` emit resource-trace close events; opens are traced at connect/listen/bind/accept.
6. **Shared/Weak:** last strong drop destroys the value; weak upgrades fail afterward and never resurrect the object.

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

## Test evidence (this continuation, debug builds only)

```text
cargo test --test phase28_resource_lifecycle
  → 7 passed

cargo test --test phase28_alloc_stress
  → 2 passed

cargo test --test phase28_memory_report
  → 5 passed (includes active_* + bump fragmentation)

cargo test --test phase28_ownership_differential
  → 2 passed (interpreter / NJIT / AOT share+defer + break/continue)

cargo test --lib process_release
  → 3 passed (release idempotent, overflow, owner-token drop)

cargo test --lib break_emits_arc_drop
  → 1 passed

cargo test --lib owned_object_drop
  → 1 passed

cargo test -p adesh-runtime --lib process_handle
  → 7 passed

cargo test -p adesh-runtime --lib resource_trace
  → 1 passed
```

## Performance samples

`phase28_alloc_stress` repeatedly allocates/resets bump and arena helpers (200×64 bump rounds; 500 arena+bump cycles with reporting enabled). Current bytes return to 0 after reset; the stress run completes well under the 30s safety bound in debug. These are correctness-oriented samples, not Criterion regressions.

## Known limitations

- Language-level automatic destructor invocation for every composite type across all engines is not fully elaborated; process wrappers rely on retained `__owner` or explicit `close()`/`release()`/`wait()`.
- Try-scoped defer-before-catch can still diverge on some Native JIT EH paths (interpreter path certified).
- `--trace-resources` covers process/FD/socket/task/lock events wired into interpreter concurrency builtins; not every OS resource type.
- Process-wide heap profiling requires the `adesh` binary `ProfilingAllocator` (non-`mimalloc` builds); lib tests exercise the counter API only.
- Strong reference cycles still leak by reference-counting semantics.
- Async task cancellation ownership and full lock/channel RAII across engines remain open.

## Suggested next phase

1. Finish language drop elaboration for composites, partial init, and all control-flow exits with three-engine differential traces.
2. Expand automatic File/socket destruction glue where ownership is unique across NJIT/AOT.
3. Expand `--trace-resources` to tasks/locks with per-type counters in the memory report.
4. Add Criterion benches for bump/arena/handle slabs with instrumentation on/off.
5. Isolate or fix the hanging phase-22 capability diagnostic before claiming broader parity.
