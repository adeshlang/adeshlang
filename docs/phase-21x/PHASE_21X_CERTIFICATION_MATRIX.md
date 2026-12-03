# Phase 21.x Certification Matrix

**Rule:** Never mark Verified without an actual successful test. CANCELLED/SKIPPED ≠ PASS.

| Feature | Native | Browser WASM | WASI P1 | WASI P2 (Component + host fallback) | Evidence |
|---------|--------|--------------|---------|-------------------------------------|----------|
| HTTP client | Verified | Verified | Verified | Verified | Native suites; `wasm_http_e2e`; `wasi_http_e2e` |
| WebSocket | Verified | Verified | Verified (host) | Verified (host) | BR-WS-HOST-01; stress WS |
| TCP | Verified | Unsupported (`WASM-NET-E001`) | Unsupported (`WASI-NET-E001`) | Unsupported | Compile-fail demos |
| UDP | Verified | Unsupported (`WASM-NET-E002`) | Unsupported | Unsupported | Host diagnostic |
| TLS | Verified | Browser-managed | Unsupported | Unsupported | Native TLS; Fetch TLS |
| DNS | Verified | Browser-managed | Unsupported | Browser-managed (Fetch) | |
| Await/poll HTTP | N/A (native async) | Verified | Verified | Verified | BR-HTTP-AWAIT-01; WASI-HTTP-P2-02 |
| async fn SM (multi-await) | Verified | Verified | Verified | Verified | BR-HTTP-ASYNC-SM-01 |
| std:http OOP client | Verified | Verified | Verified | Verified | BR-HTTP-STD-01 |
| Streaming chunks | Verified | Verified | Verified | Verified | BR-HTTP-STREAM-01 |
| Component binary (`0x0d`) | — | — | — | Verified | `phase21x_component_test`; WASI-HTTP-P2-COMPONENT-01 |
| Long-lived HTTP Worker pool | — | Verified | Verified | Verified | `adesh_net_abi` + benches |
| Benchmarks | — | Measured | — | — | `PHASE_21X_BENCHMARKS.md` |

## Certification status

- Browser host Fetch/WebSocket + await/poll + async SM + std:http client OOP + streaming: **certified PASS** (local e2e)
- WASI P1/P2 Component-encoded Preview2 + host-adapted Env fallback: **certified PASS**
- CANCELLED ≠ PASS in CI evidence logs
