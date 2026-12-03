# Phase 21.x Certification Matrix

**Rule:** Never mark Verified without an actual successful test. CANCELLED/SKIPPED ≠ PASS.

| Feature | Native | Browser WASM | WASI P1 | WASI P2 (host-adapted) | Evidence |
|---------|--------|--------------|---------|------------------------|----------|
| HTTP client | Verified | Verified | Verified | Verified | Native suites; `wasm_http_e2e`; `wasi_http_e2e` |
| WebSocket | Verified | Verified | Verified (host) | Verified (host) | BR-WS-HOST-01; stress WS |
| TCP | Verified | Unsupported (`WASM-NET-E001`) | Unsupported (`WASI-NET-E001`) | Unsupported | Compile-fail demos |
| UDP | Verified | Unsupported (`WASM-NET-E002`) | Unsupported | Unsupported | Host diagnostic |
| TLS | Verified | Browser-managed | Unsupported | Unsupported | Native TLS; Fetch TLS |
| DNS | Verified | Browser-managed | Unsupported | Browser-managed (Fetch) | |
| Await/poll HTTP | N/A (native async) | Verified | Verified | Verified | BR-HTTP-AWAIT-01; WASI-HTTP-P2-02 |
| std:http OOP client | Verified | Verified | Verified | Verified | BR-HTTP-STD-01 |
| Streaming chunks | Verified | Verified | Verified | Verified | BR-HTTP-STREAM-01 |
| Benchmarks | — | Measured | — | — | `PHASE_21X_BENCHMARKS.md` |

## Certification status

- Browser host Fetch/WebSocket + await/poll + std:http client OOP + streaming: **certified PASS** (local e2e)
- WASI P1/P2 host-adapted HTTP: **certified PASS** (`wasi_http_e2e.mjs`)
- Component Model binary encoding: **not certified** (honest — host-adapted only)
- CANCELLED ≠ PASS in CI evidence logs
