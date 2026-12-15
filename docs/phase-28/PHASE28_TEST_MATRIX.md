# Phase 28 Test Matrix

Updated: 2026-12-15

Observed coverage only. Passing helper unit tests ≠ language-level certification.
Debug builds unless noted. Cranelift NJIT is **deprecated/removed** — not a
primary column.

## Execution-engine matrix

| Area | Interpreter | Adesh Native JIT | Native AOT |
|---|---|---|---|
| Share/Weak + defer LIFO | Differential pass | Differential pass (x86_64) | Differential when debug archive present (Linux x86_64) |
| Call-exception Shared drop | Differential pass | Differential pass | Differential when archive present |
| Break/continue defer | Differential pass | Differential pass | Differential when archive present |
| File abandon close | Differential + builtins | Differential via `--adesh-jit` | Runtime/object-owner unit tests (`fileOpen` still JIT-dispatched; not in freestanding AOT archive) |
| Process wait/release | Interp + runtime tests | Runtime ABI | Runtime + capability tests |
| Socket abandon | Tcp `__owner` unit | Runtime ABI | `socketOwned` unit |
| Shared cycle detect/break | Runtime ABI tests | Shared ABI | Shared ABI |
| PE Shared SEH strong-count | N/A | N/A | Structural always; exec `cfg(windows,x86_64)` |
| DropPlanner / MIR DropField | Lib unit tests | Via LIR/native | Via LIR/AOT |
| Exactly-once defer unwind | CLI exception + parity | Parity / Darwin fix | Parity |

## Checks for this continuation (re-run locally)

| Check | Expected |
|---|---|
| `cargo test --test phase28_certification` | pass |
| `cargo test --test phase28_deep_continuation` | pass |
| `cargo test --test phase28_ownership_differential` | pass (AOT may SKIP if archive missing) |
| `cargo test --test phase28_resource_lifecycle` | pass |
| `cargo test --test cli_exception_cfg_regression_test` | pass |
| `cargo test -p adeshlang --lib drop_insertion` | pass |
| `cargo test --test native_phase19_win64_seh_test phase28_pe_shared` | structural pass; Windows exec cfg-gated |
| `cargo test --test backend_parity_test parity_defer` | pass |

## Still missing for certification claims

- Windows/macOS/AArch64 full execution matrices for every differential row.
- Language async cancel DropPlan for task-owned locals across engines.
- Sanitizer/fuzz jobs with recorded configs.
