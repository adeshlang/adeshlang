# Phase 28 Deep Review and Continuation Report

Updated: 2026-12-15  
Branch / PR: `cursor/phase28-resource-lifecycle-51b0` / #82  
Engines in scope: Interpreter, Adesh Native JIT, Native AOT (Cranelift NJIT not required)

This report audits ownership/destruction paths on PR #82, records what was fixed, remaining defects, test evidence, and the next implementation stage. It does **not** claim full Phase 28 certification.

## Audit summary (paths reviewed)

| Area | Verdict | Notes |
|---|---|---|
| DropPlanner CFG exits | Strong | return/break/continue/throw/scope; ForIn/LetTuple |
| Aggregate / field drops | Improved | Field moves record `MovedOut`; residual base still drops; MIR `DropField` |
| Nested closure DropPlans | Improved | Nested plans persisted; owned captures → `ClosureCapture` |
| Call-exception Shared/Owned drops | Good | LIR `drop_scopes` + live drops |
| FileOwnerGuard / File.open | Good | Interpreter `__owner`; `File.open`/`File.release`; panic-safe Drop |
| Socket `__owner` | Improved | TcpStream/TcpListener RAII owners |
| Channel last endpoint | Good | MPMC/oneshot/broadcast |
| Process wait retirement | Aligned | AOT retains exit metadata until `processRelease` (interp parity) |
| Win64 SEH | Structural lock-in | Personality exported; CONTEXT size compile-time; PE exec on Windows CI |
| Async cancel RAII | Improved | `CancelTokenGuard` cancels+drops on abandon |
| Shared cycles | Documented | Strong cycles still leak; Weak death path covered |
| Try-defer exactly-once | Good | `emitting_defers` + discard terminated-arm defers |

## What was fixed in this continuation

1. Call-exception owned/Shared drops; owned → `aot_release_handle`; AOT `ObjectResourceOwner`
2. DropPlanner ForIn/LetTuple; broadcast Drop; destruction-log differentials
3. CI: `aot_release_handle` registration; Cranelift AOT drop lowering; cooperative defer exactly-once (`emitting_defers`)
4. **Field-level / partial-move DropPlanner** + MIR `DropField` alignment
5. **Persisted nested closure DropPlans** + capture release events
6. **Process wait retirement parity** (exited metadata table) + stale-handle matrix
7. **File.adesh wiring** (`File.open`/`release`) + **socket `__owner`**
8. **CancelTokenGuard** async cancel RAII; panic-safe destructor policy on File/Process/Object/Socket owners
9. **SEH structural** personality export test (PE-hosted Shared differentials remain Windows-gated)

## Test evidence (debug, executed — not skipped)

```text
cargo test -p adeshlang --lib drop_insertion          # field move + nested closure
cargo test -p adeshlang --lib field_move
cargo test -p adesh-runtime --lib process_wait_retains
cargo test -p adesh-runtime --lib logical_process
cargo test --test phase28_deep_continuation           # 7 passed
cargo test --test phase28_ownership_differential      # 5 passed
cargo test --test phase28_resource_lifecycle          # 10 passed
cargo test --test cli_exception_cfg_regression_test   # 7 passed
cargo test -p adeshlang --lib lifecycle_tests         # tcp/udp owners
```

## Remaining defects (do not treat as certified)

1. Full struct-field inventory drops (planner knows moved fields, not the complete residual field set without type info).
2. Strong reference cycles still leak without Weak / explicit break.
3. PE-hosted Shared strong-count differentials require a Windows x64 runner (`native_phase19_win64_seh_test` exec cfg).
4. Language-level destructor panic policy is fail-closed in Rust Drop guards; not yet uniform language semantics docs across all engines.
5. Forged-handle capability authentication (table remove is idempotent; handles are not cryptographically capability-tagged).
6. Multi-OS end-to-end Phase 28 certification (**not claimed**).

## Next implementation stage

1. Typed residual field-set drops when MIR/HIR carry full struct layouts.
2. Optional cycle diagnostics / break API for Shared object graphs.
3. Run PE Shared ownership differential on Windows CI and record strong-count logs.
4. Expand File/socket language matrix across NJIT/AOT with identical fixtures.

## Explicit non-claims

- Phase 28 is **not** end-to-end certified.
- Cranelift was not reintroduced as a required engine.
- CI configuration was not the focus of the deep-continuation feature work.
