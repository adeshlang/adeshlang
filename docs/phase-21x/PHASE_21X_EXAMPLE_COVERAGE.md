# Phase 21.x Example Coverage

| Example | Target | Compile | Execute | Notes |
|---------|--------|---------|---------|-------|
| `examples/phase-21x-wasm/browser/fetch-get` | Browser | N/A (HTML) | PASS Playwright | Host Fetch GET |
| `examples/phase-21x-wasm/browser/websocket-echo` | Browser | N/A | PASS Playwright | Host WS |
| `examples/phase-21x-wasm/browser/cors-denied` | Browser | N/A | PASS Playwright | `WASM-NET-E003` |
| `examples/phase-21x-wasm/browser/unsupported-tcp` | Browser WASM | FAIL expected | N/A | `WASM-NET-E001` |
| `examples/phase-21x-wasm/adesh/host_http_get_status.adesh` | WASM Env | PASS | PASS e2e | `__host_http_get_status` |
| `examples/phase-21x-wasm/adesh/host_http_get_text.adesh` | WASM Env | PASS | PASS e2e | `__host_http_get_text` body |
| `examples/phase-21x-wasi/host-http-get` | WASI P1 + host | PASS compile | Host e2e | `__host_http_*` |
| `examples/phase-21x-wasi/unsupported-http` | WASI P1 | FAIL expected | N/A | `std:net` → `WASI-NET-E001` |
| `examples/phase-21x-wasi/unsupported-tcp` | WASI P1 | FAIL expected | N/A | `WASI-NET-E001` |
| Native `examples/phase-21-networking/01–26` | Native | Prior PASS | Prior PASS | Re-confirm on CI |

Runnable count this snapshot: **host/Playwright/e2e suites executed**; WASI networking examples are **compile-fail diagnostics** (correct).
