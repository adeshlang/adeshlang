# WASM Security Audit (Phase 26)

## Scope

Compiler emit path, feature gates, linker inputs (pre-existing), WASI adapters, and CLI feature parsing.

## Findings

| ID | Severity | Finding | Status |
| --- | --- | --- | --- |
| WASM-SEC-01 | High (pre-existing CI) | `adesh-runtime` net policy missing `BTreeMap` import blocked builds | **Fixed** |
| WASM-SEC-02 | Medium | Missing `--features` previously discarded silently | **Fixed** — unknown features → `WASM-FEATURE-E001` |
| WASM-SEC-03 | High (design) | SIMD/atomics must not silently degrade | **Mitigated** — hard errors `WASM-SIMD-E001` / `WASM-ATOMIC-E001` |
| WASM-SEC-04 | Medium | Atomics must not be non-atomic emulated | **Mitigated** — refuse without feature; no scalar substitute |
| WASM-SEC-05 | Low | Tail-call detection false positives in inspect | **Mitigated** — code-section-only scan |
| WASM-SEC-06 | Info | WASI FS traversal already returns `ENOTCAPABLE` (-76) | Retained from Phase 23 |

## Tests added

- Malformed feature list rejection (`phase26_security_malformed_feature_rejected`)  
- Explicit SIMD/atomics refuse-without-feature tests  

## Residual risks

- Shared-memory browser deployment still requires correct COOP/COEP; compiler cannot invent isolation.  
- Host ABI (`env.adesh_http_*`) trust boundary remains the host implementation (audited in Phase 22.2/23).  
- Fuzz targets for object/reloc parsing exist in native Phase 9 suites; WASM-specific fuzz expansion is a follow-on (property tests for peephole decode fail-closed today).
