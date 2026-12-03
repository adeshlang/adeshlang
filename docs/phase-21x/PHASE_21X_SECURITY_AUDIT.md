# Phase 21.x Security Audit (Focused)

## Findings addressed / verified

| Topic | Result | Evidence |
|-------|--------|----------|
| Silent stub success for unsupported sockets | Fixed / refused | `WASM-NET-E001/E002`, `WASI-NET-E001/E003` |
| CORS / mixed-content misreported as generic errors | Fixed | `WASM-NET-E003` in host + Playwright |
| Browser TLS bypass | N/A — browser-managed | Fetch/WebSocket use platform TLS |
| WASM sync host lifetime | Care taken | Worker terminated after Atomics.wait; no retained callbacks in status MVP |
| Native cert verification weakened for tests | Not done | Production path unchanged |

## Open / follow-ups

- Full response body bridge must bound sizes and validate UTF-8 like native HTTP.
- WASI capability denials must remain fail-closed when P2 lands.
- Cancellation races for multi-request host bridges need stress tests once async Promise path lands.
