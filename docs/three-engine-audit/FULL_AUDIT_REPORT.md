# Full Example Audit Report

**Branch:** `fix/three-engine-parity-ci`  
**Harness:** `scripts/full_example_audit.py`  
**Binary:** `target/debug/adesh` (ADESH_BIN)

## Summary

| Metric | Count |
|---|---:|
| Discovered `.adesh` files | 1,110 |
| Executed (STANDALONE + INTERACTIVE + MULTI_FILE entries) | 384 |
| Not applicable (WASM_ONLY + TARGET_SPECIFIC + EMBEDDED) | 57 |
| Skipped with justification | 669 |

## Outcomes (384 executed)

| Status | Count |
|---|---:|
| PASS | 109 |
| PASS_VISIBLE | 8 |
| STDOUT_MISMATCH | 72 |
| EXIT_MISMATCH | 144 |
| BACKEND_IDENTITY_FAILURE | 47 |
| TIMEOUT | 4 |

## Per-engine `exit == 0` & identity OK

| Engine | Count / 384 |
|---|---:|
| Interpreter | 303 |
| Adesh Native JIT | 257 |
| Cranelift Native JIT | 236 |

Machine-readable detail:
- `docs/three-engine-audit/full_audit_summary.json`
- `docs/three-engine-audit/full_audit_summary.csv`

## Notes

- `examples/Libraries/{path,env,process,time}/**` are inventory-classified as `MODULE` and are covered by `parity_stdlib_path_env_process_time` + expanded seeded fuzz (`stdlib_native` family), not by standalone example execution.
- Absolute three-engine stdout identity across all standalone examples remains a longer-horizon goal; gate CI is the three-engine comprehensive parity suite (12/12) plus required workspace checks.
