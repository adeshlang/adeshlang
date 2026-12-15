# Phase 28 Deep Review and Continuation Report

Updated: 2026-12-15  
Branch / PR: `cursor/phase28-resource-lifecycle-51b0` / #82  
Primary engines: Interpreter, Adesh Native JIT, Native AOT  
Cranelift NJIT: **not** a required primary engine (removed/deprecated path)

## Status (honest)

Phase 28 ownership/resource work is **substantially improved** with multi-engine
debug evidence on Linux x86_64. It is **not** end-to-end certified across all
OS targets. Do not treat any single green suite as Phase 28 complete.

## Verified improvements

| Area | Evidence |
|---|---|
| DropPlanner CFG + ForIn/LetTuple + throw prefix | lib `drop_insertion` tests |
| Typed residual field drops (layouts) | planner + LIR `get_field`; MIR `DropField` = moved-out bookkeeping |
| Try-defer exactly-once | `emitting_defers`; backend_parity + Darwin NJIT fix |
| Call-exception Shared drops | `phase28_ownership_differential` call-exception log |
| Process wait retirement parity | AOT exit metadata until `processRelease` |
| File/socket RAII | `FileOwnerGuard`, `socketOwned`, Tcp `__owner`, File.adesh |
| Shared cycles | Weak preferred; `detect_cycle` / `break_cycle` ABI; see ownership model |
| PE Shared strong-count | structural always; Windows x64 exec cfg-gated |
| Capability tags | process/FD packed generation handles |

## Remaining defects

1. Typed residual drops still need full MIR typedef inventory for index-precise residual frees (LIR/name path exists; MIR mostly bookkeeping + residual aggregate Drop).
2. Multi-OS PE/Mach-O execution certification beyond Linux CI + Windows cfg tests.
3. Language-level async cancel DropPlan for task-locals (runtime `CancelTokenGuard` exists; full task RAII not certified).
4. Forged-handle hardness is generation-tagged, not cryptographic.

## Explicit non-claims

- Phase 28 is **not** fully certified.
- Cranelift was not reintroduced as a required engine.
