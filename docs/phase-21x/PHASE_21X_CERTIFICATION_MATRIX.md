# Phase 21.x Certification Matrix

**Rule:** Never mark Verified without an actual successful test. CANCELLED/SKIPPED ≠ PASS.

| Feature | Native | Browser WASM | WASI P1 | Evidence |
|---------|--------|--------------|---------|----------|
| HTTP client | Verified | Verified (host Fetch) | Unsupported (`WASI-NET-E003`) | Native phase21 suites; `host_selftest` BR-HTTP-*; `wasm_http_e2e` BR-HTTP-HOST-*; WASI compile-fail |
| WebSocket | Verified | Verified (host WS) | Unsupported | `host_selftest` BR-WS-*; Playwright WS |
| TCP | Verified | Unsupported (`WASM-NET-E001`) | Unsupported (`WASI-NET-E001`) | Compile-fail demos + host diagnostic |
| UDP | Verified | Unsupported (`WASM-NET-E002`) | Unsupported | Host `unsupportedUdp` |
| TLS | Verified | Browser-managed | Unsupported | Native TLS suites; browser uses Fetch TLS |
| DNS | Verified | Browser-managed | Unsupported | Native DNS suites |
| HTTP/2 | Verified | N/A (Fetch opaque) | N/A | Native H2 suites |
| HTTP/3 / QUIC | Verified (native engine) | N/A | N/A | Native H3/ATP suites — do not claim WASM |
| ATP | Verified | Unsupported | Unsupported | Native ATP example |
| AdeshLang `adesh test` packs | Verified (stdlib subset) | Capability notes | Capability notes | `tests/adesh/stdlib`, `net_*` |
| Sync WASM→Fetch bridge | N/A | Verified (Worker+SAB) | N/A | `__host_http_get_status` + `__host_http_get_text` (BR-HTTP-HOST-01..04) |

## Certification status (interim)

- Browser host Fetch/WebSocket: **certified for host bridge + AdeshLang status GET**
- Full `std:http` OOP on Browser Env: **not certified**
- WASI networking beyond diagnostics: **not certified** (ABI blocked)
- Native Phase 21 stack: prior suites green locally / Light; **Workspace on `6a3d9aa` was CANCELLED** (45m timeout) — **not certified** until a Workspace job concludes **success**
- CI statuses used literally: PASS / FAIL / CANCELLED / SKIPPED / NOT APPLICABLE — never collapse CANCELLED or SKIPPED into PASS

## CI evidence log

| SHA | Light | Workspace | Notes |
|-----|-------|-----------|-------|
| `6a3d9aa` | PASS | CANCELLED | Hit `timeout-minutes: 45` during full workspace suite |
| next (90m timeout) | pending | pending | `.github/workflows/ci.yml` workspace-gate → 90m |
