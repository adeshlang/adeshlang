# Phase 28 Implementation Report

Updated: 2026-12-15

Features are marked verified only with execution evidence. Structural APIs alone
are not completion. Cranelift NJIT is not a primary engine.

## Stages

| Stage | Status | Notes |
|---|---|---|
| A Audit | Complete | Source re-check of process/FD/handle/allocator paths |
| B Ownership design | Spec complete | [PHASE28_OWNERSHIP_MODEL.md](PHASE28_OWNERSHIP_MODEL.md) incl. cycle strategy |
| C Move-aware destruction | Improved | DropPlanner + LIR; typed residual fields when layouts known |
| D Shared/weak + handles | Improved | Differentials; cycle detect/break ABI; capability tags |
| E Resource cleanup | Improved | process/FD/socket/channel + File/socket owners |
| F Allocator/profiling | Improved | MemoryReport / ProfilingAllocator (earlier continuation) |
| G Cross-engine tests | Improved | ownership differential + certification + PE structural |
| H Documentation | Updated | Deep review, this report, test matrix reconciled |

## Feature matrix (primary engines)

| Feature | Interpreter | Adesh Native JIT | Native AOT |
|---|---|---|---|
| Shared / Weak counts + defer LIFO | Verified differential | Verified differential | Verified when archive present |
| Call-exception try-scoped Shared drop | Verified | Verified | Verified when archive present |
| Process wait/release parity | Metadata until release | Runtime ABI | Exit metadata until `processRelease` |
| File abandon close | `__owner` / File.open | Runtime ABI | `ObjectResourceOwner::File` |
| Socket abandon close | Tcp `__owner` | Runtime ABI | `socketOwned` / `ObjectResourceOwner::Socket` |
| Shared strong cycles | Leak unless Weak/break | Same ARC ABI | Same ARC ABI |
| PE Shared SEH strong-count | N/A | N/A | Structural all hosts; exec Windows x64 |

## Destruction order

1. Bump/arena: reverse allocation; catch destructor panic; continue; resume first.
2. Interpreter scopes: defers before scope teardown on return/break/continue/throw.
3. Processes: wait reaps child; exit metadata retained until `processRelease` / owner drop (interp + AOT aligned).
4. FDs/sockets: `sys_close` / owners close exactly once (capability-tagged handles).
5. Channels: last endpoint Drop closes once.
6. Shared: last strong destroys; Weak never resurrects; cycles need Weak or `break_cycle`.

## Evidence (debug, this branch)

Recorded in [PHASE28_TEST_MATRIX.md](PHASE28_TEST_MATRIX.md). Re-run after each push.

## Known limitations

- Phase 28 not multi-OS certified.
- MIR `DropField` is moved-out bookkeeping; residual aggregate Drop + LIR typed field paths do frees.
- Async task-local DropPlan on cancel not fully language-certified.
