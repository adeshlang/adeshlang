# Phase 28 Deep Review and Continuation Report

Updated: 2026-12-15  
Branch / PR: `cursor/phase28-resource-lifecycle-51b0` / #82  
Engines in scope: Interpreter, Adesh Native JIT, Native AOT

This report audits ownership/destruction paths on PR #82. Production-depth
continuation items 1–6 below are implemented; Phase 28 is still **not** a blank
multi-OS certification claim.

## Implemented (production depth)

1. **Typed residual field drops** — `DropPlanner` takes class/struct layouts;
   partial moves emit residual `base.field` events; LIR emits `get_field` +
   typed drop; skips `MovedOut`/`ClosureCapture` bookkeeping events.
2. **Closure capture release** — `jit_drop_closure` frees capture handles;
   `adesh_rt_free_tracked` releases native closure capture slots on free.
3. **Shared cycle API** — `adesh_rt_arc_detect_cycle` / `adesh_rt_arc_break_cycle`
   (edge scrub, not a GC).
4. **PE Shared strong-count** — structural PE fixture on all hosts; Windows x64
   execution differential `phase28_pe_shared_strong_count_differential_exec`.
5. **File/socket abandon** — `File.adesh`, `socketOwned` + `ObjectResourceOwner::Socket`,
   interpreter Tcp `__owner`.
6. **Capability handles + destructor policy** — process/FD generation tags;
   `process_handle_is_authentic`; panic-safe Drop guards;
   `docs/phase-28/DESTRUCTOR_PANIC_POLICY.md`; `tests/phase28_certification.rs`.

## Evidence (debug)

```text
cargo test --test phase28_certification
cargo test --test phase28_ownership_differential
cargo test --test phase28_resource_lifecycle
cargo test --test phase28_deep_continuation
cargo test --test native_phase19_win64_seh_test phase28_pe_shared
cargo test -p adeshlang --lib drop_insertion
```

## Explicit non-claims

- Full multi-OS end-to-end Phase 28 certification still requires Windows/macOS
  runners for PE/Mach-O execution locks beyond Linux CI.
- Cranelift is not a required primary engine.
