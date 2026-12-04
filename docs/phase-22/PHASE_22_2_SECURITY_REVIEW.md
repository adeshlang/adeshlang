# Phase 22.2 — Security & Resource Lifecycle Review

**Date:** 2026-12-04  
**Verification:** `examples/phase-21x-wasm/host/failure_injection_test.mjs`, `examples/phase-21x-wasm/host/stress_host_abi.mjs`

## 1. Handle Lifecycle & Stale-Handle Protection

- `adesh_net_abi.mjs` tracks `freedHttpHandles`, `freedWsHandles`, and allocation/free counters (`getHandleStats()`).
- Double-free (`adesh_http_free`) and double-close (`adesh_ws_close`) are idempotent.
- Stale or invalid handles (`-1`, `0`, freed IDs, out-of-range IDs) return `-1` without aliasing newly allocated handles.
- `ResourceTable<T>` (`src/backends/wasm/wit_abi.rs`) enforces borrow counting and rejects drop-while-borrowed (`WIT-RES-E003`) and double-drop (`WIT-RES-E001`).

## 2. Input Validation & Resource Bounds

- **HTTP body cap**: `MAX_HTTP_BODY_BYTES = 8 MiB` enforced in both `adesh_net_abi.mjs` and `adesh_browser_net.js` (`httpRequest` + `httpRequestStream`).
- **URL scheme validation**: `validateHttpUrl` restricts browser Fetch to `http:`, `https:`, `data:`, `blob:`, and relative `/` URLs.
- **WebSocket bounds**: `MAX_WS_QUEUE = 1024` (bounded receive queue) and `MAX_WS_BUFFERED_BYTES = 4 MiB` (send backpressure).
- **Browser security policy**: CORS/opaque/mixed-content failures surface as `WASM-NET-E003` rather than generic transport errors.
- **WASI capability boundary**: Raw sockets, OS threads, and arbitrary file writes are refused at compile time.
