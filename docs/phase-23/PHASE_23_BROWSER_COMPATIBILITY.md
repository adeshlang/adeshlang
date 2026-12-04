# Phase 23 — Cross-Browser Compatibility Report

**Date:** 2026-12-04  
**Harness:** `examples/phase-21x-wasm/browser/playwright_cross_browser.mjs`  

| Browser Engine | JSPI (`WebAssembly.Suspending`) | HTTP GET/POST & 256 KiB Stream | AbortController Cancel | WebSocket Text + Binary | Real CORS Block (`WASM-NET-E003`) | Compiled `.wasm` Execution | Handle Leaks (`activeHttp` / `activeWs`) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **Chromium** (`chromium-1255`) | `true` | `262144` bytes | PASS | PASS | `WASM-NET-E003` | `status=200body=std-http-ok` | `0 / 0` |
| **Firefox** (`firefox-1572`) | `true` | `262144` bytes | PASS | PASS | `WASM-NET-E003` | `status=200body=std-http-ok` | `0 / 0` |
| **WebKit** (`webkit-2388`) | `true` | `262144` bytes | PASS | PASS | `WASM-NET-E003` | `status=200body=std-http-ok` | `0 / 0` |

## Notes

- WebKit surfaces CORS failures as `TypeError: Load failed` (and console `"access control checks"`). `examples/phase-21x-wasm/host/adesh_browser_net.js` now classifies `load failed` and `access control` alongside `failed to fetch` / `networkerror` as `WASM-NET-E003`.
- Playwright launcher clears inherited `http_proxy`/`https_proxy` environment variables and sets `network.proxy.type: 0` for Firefox so loopback `127.0.0.1` test servers are reached directly.
