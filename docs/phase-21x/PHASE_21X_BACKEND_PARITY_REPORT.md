# Phase 21.x Backend Parity Report

| Program / suite | Interpreter | Native JIT/AOT | Browser WASM Env | WASI P1 |
|-----------------|-------------|----------------|------------------|---------|
| Stdlib Adesh packs (`tests/adesh/stdlib`) | PASS | PENDING matrix | PENDING | PENDING |
| Host Fetch (`adesh_browser_net`) | N/A | N/A | PASS (Node/Playwright) | N/A |
| `__host_http_get_status` | N/A | N/A | PASS (compiled WASM) | N/A (Env-only) |
| `std:http` import | PASS native | PASS native | Allowed (Env); full OOP PENDING | FAIL `WASI-NET-E003` |
| `std:net` TCP | PASS | PASS | FAIL `WASM-NET-E001` | FAIL `WASI-NET-E001` |
| WebSocket host | PASS native | PASS native | PASS host | Unsupported |

**Verdict:** Parity is **not** complete. Certified paths are native networking (Phase 21) and Browser host Fetch/WS + AdeshLang status GET. Do not claim cross-backend networking parity for WASM/WASI beyond the rows marked PASS.
