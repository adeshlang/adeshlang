# Phase 28 Deep Review and Continuation Report

Updated: 2026-12-15  
Branch / PR: `cursor/phase28-resource-lifecycle-51b0` / #82  
Engines in scope: Interpreter, Adesh Native JIT, Native AOT (Cranelift NJIT not required)

This report audits ownership/destruction paths on PR #82, records what was fixed in this continuation, remaining defects, test evidence, and the next implementation stage. It does **not** claim full Phase 28 certification.

## Audit summary (paths reviewed)

| Area | Verdict before this pass | Notes |
|---|---|---|
| DropPlanner CFG exits | Strong for return/break/continue/throw/scope | Local-name only; ForIn/LetTuple gaps |
| Aggregate / field drops | Weak | `value_drop` was a no-op; LIR now uses `aot_release_handle` |
| Call-exception Shared/Owned drops | Gap | LIR cleaned defers only; no Arc/owned drops |
| FileOwnerGuard / fileRelease | Good (interpreter) | AOT object abandon lacked RAII owner |
| FfiOwnedPtr | Good unit coverage | `into_raw` still intentional C handoff |
| Channel last endpoint | Good MPMC/oneshot | Broadcast sender Drop missing |
| ProcessOwnerGuard | Good interpreter | AOT spawn object lacked abandon cleanup |
| Win64 SEH Shared transfer | Previously fixed | Trust Rtl CONTEXT; Linux differentials only |
| Try-defer-before-catch | Differentials green | Call-exception ARC drops were the remaining NJIT gap |

## What was fixed in this continuation

1. **Call-exception owned/Shared drops (LIR / NJIT / AOT)**  
   - `LowerCtx.drop_scopes` tracks Shared/Weak/Owned locals per defer scope.  
   - `insert_exception_check` emits `emit_live_drops_until_depth` after try-scoped defers.  
   - Move assigns call `untrack_drop_var`.

2. **Owned aggregate release**  
   - LIR Owned drops now call `aot_release_handle` (NJIT special-cased; `value_drop` kept as alias).  
   - Handle removal runs nested `RuntimeValue` Drop and any registered object resource owners.

3. **AOT file/process abandon RAII**  
   - `ObjectResourceOwner` side table keyed by object handle.  
   - `fileOpen` / `processSpawn` register owners; `aot_remove_value` releases them after dropping the shard lock (no deadlock).  
   - Exactly-once via `FileOwnerGuard` / process `AtomicBool` + idempotent `fileRelease`/`processRelease`.

4. **DropPlanner ForIn + LetTuple**  
   - For-in loop bindings and tuple names enter drop sets (break/return covered).

5. **Broadcast sender Drop**  
   - Publisher abandon closes the broadcast once (lifecycle idempotent).

6. **Execution differentials / destruction logs**  
   - `call_exception_drops_try_scoped_share_across_engines` compares expected log `1 / D / 7 / 1 / 0` across Interpreter, NJIT, AOT.  
   - Resource tests for broadcast close-once and object-owner file exactly-once (serialized against global trace counters).

7. **CI remediation after deep-review push (`6b465e3`)**  
   - Cranelift NJIT: register `aot_release_handle` / `aot_free_handle` in `get_runtime_symbols` (fixes `can't resolve symbol aot_release_handle` on Workspace/Windows/Mach-O).  
   - Cranelift AOT: declare + lower `aot_release_handle`/`value_drop` to `aot_free_handle` (was silent no-op via unknown-builtin).  
   - Native cooperative throw/return: emit cleanup with non-destructive `emit_defers_since`; skip Block/If epilogues when terminated; **`discard_defers_down_to`** drops branch-local compile-time defer entries so sibling arms do not inherit them (`if (c) { defer; return }` must not leave the inner defer on the false path).  
   - **`emitting_defers` guard**: while lowering defer bodies, suppress Block post-stmt `emit_try_exception_check` (and the check itself). Otherwise a defer body under an active `try` after `aot_throw_exception` re-enters `emit_defers_since` and double-runs inners (Darwin AOT / Adesh NJIT `NNT2T1CM`).  
   - `cargo fmt --all` for Light checks.

## Test evidence (debug, executed — not skipped)

```text
cargo test --test phase28_ownership_differential
  # 5 passed, including call_exception_drops_try_scoped_share_across_engines

cargo test --test phase28_resource_lifecycle
  # 10 passed, including broadcast_sender_drop_closes_once,
  # object_resource_owner_releases_file_exactly_once_on_handle_drop

cargo test --test cli_exception_cfg_regression_test
  # 7 passed (incl. defer exactly-once + ownership around exceptions)

cargo test --test phase19_differential_parity_test parity_native3_arrays
cargo test --test phase19_differential_parity_test parity_native3_structs

cargo test -p adeshlang --lib for_in_binding_is_planned
cargo test -p adeshlang --lib let_tuple_bindings
cargo test -p adeshlang --lib owned_object_drop
cargo test -p adesh-runtime --lib file_owner_guard
```

Destruction-event comparison for call-exception share fixture:

| Event | Expected | Observed (Interp/NJIT/AOT) |
|---|---|---|
| `inner.strong_count()` before throw | 1 | 1 |
| try defer `D` before catch | D | D |
| catch value | 7 | 7 |
| `outer.strong_count()` after try | 1 | 1 |
| `outer.weak_count()` | 0 | 0 |
| outstanding try-scoped share | 0 | 0 (outer only) |

## Remaining defects (do not treat as certified)

1. **Field-level / partial-move elaboration** — planner still tracks whole locals; field moves and mid-struct init failure are not modeled.  
2. **Nested closure DropPlans** — lambda bodies still plan into a discarded nested plan; capture lifetime is by-reference assumption.  
3. **Strong reference cycles** — Shared cycles still leak; Weak death is covered, cycles are not.  
4. **Interpreter vs AOT process wait retirement** — interpreter may retain exited metadata until `processRelease`; AOT wait removes the handle immediately.  
5. **Language File.adesh wiring** — builtins/`ObjectResourceOwner` exist; no full stdlib File class matrix.  
6. **Async cancellation beyond channel Drop** — task/lock cancel RAII and broader async ownership not certified.  
7. **Win64 SEH execution lock-in** — personality/CONTEXT fix is in tree; PE-hosted differentials are not run in this Linux agent.  
8. **FfiOwnedPtr::into_raw** — reclaim contract is tested; leaked C handoff without return is still a caller footgun.  
9. **Panic/unwind destructor policy** — bump/arena panic continuation exists; language-level destructor panic policy is not uniform across engines.  
10. **Stale-handle capability hardness** — table remove is idempotent; forged handles are not capability-authenticated.

## Next implementation stage

Prioritize without rewriting the ownership model:

1. Field-move / partial-init DropPlanner + MIR alignment, with destruction-log differentials.  
2. Persist nested closure DropPlans / capture release on closure death.  
3. Align process wait handle retirement across interpreter and AOT; stale-handle execution matrix.  
4. Wire stdlib File wrappers to `__owner` / object owners; socket ABI abandon differentials.  
5. Optional PE-hosted SEH strong-count differential when a Windows runner is available.

## Explicit non-claims

- Phase 28 is **not** end-to-end certified.  
- Cranelift was not reintroduced as a required engine.  
- CI configuration was not part of this continuation’s focus.
