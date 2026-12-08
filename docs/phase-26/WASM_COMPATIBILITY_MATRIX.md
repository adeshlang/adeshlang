# WASM Compatibility Matrix (Phase 26)

Legend: **PASS** / **FAIL** / **UNSUPPORTED** / **SKIPPED_WITH_REASON** / **BLOCKED_INFRASTRUCTURE** / **TIER**

## Engines

| Feature | Wasmtime | Node/V8 | Chromium | Firefox | WebKit |
| --- | --- | --- | --- | --- | --- |
| Core MVP module | PASS | PASS (Phase 23) | PASS (Phase 23 Playwright) | PASS (Phase 23) | PASS (Phase 23) |
| WASI Preview 1 | PASS | SKIPPED_WITH_REASON (not a WASI host) | SKIPPED_WITH_REASON | SKIPPED_WITH_REASON | SKIPPED_WITH_REASON |
| WASI Preview 2 component | PASS (Phase 22/23) | UNSUPPORTED | UNSUPPORTED | UNSUPPORTED | UNSUPPORTED |
| SIMD128 | PASS (feature on) | PASS when engine SIMD on | Tier 2 / engine-dependent | Tier 2 | Tier 2 |
| Bulk memory | PASS | PASS (MVP+ in modern V8) | PASS | PASS | PASS |
| Atomics / shared memory | Tier 3 / runtime flags | BLOCKED_INFRASTRUCTURE without COOP/COEP | BLOCKED_INFRASTRUCTURE without isolation | same | same |
| Tail call | Tier 2 / `--wasm-tail-call` style flags | engine-dependent | engine-dependent | engine-dependent | engine-dependent |
| Fetch / WebSocket host ABI | N/A | PASS (Phase 21.x/23) | PASS | PASS | PASS |
| JSPI | N/A | N/A | PASS (Phase 22.2 Chromium) | UNSUPPORTED / limited | UNSUPPORTED / limited |

## WASI capabilities

| Capability | P1 | P2 |
| --- | --- | --- |
| fd_write / print | PASS | PASS (via component) |
| args / environ | PASS (Phase 23) | Tier 2 (WIT present; host wiring partial) |
| clocks / random / exit | PASS | Tier 2 |
| filesystem (capability-safe) | PASS (Phase 23) | Tier 2 |
| sockets / native wasi:http | UNSUPPORTED (structured refuse) | UNSUPPORTED (host `env.adesh_*` bridge remains) |
