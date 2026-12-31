# Phase 22.2 — Browser & Host Bridge Runtime

**Date:** 2026-12-04  
**Primary Sources:** `examples/phase-21x-wasm/host/adesh_browser_net.js`, `examples/phase-21x-wasm/host/adesh_net_abi.mjs`, `examples/phase-21x-wasm/host/sync_http_worker.mjs`, `examples/phase-21x-wasm/host/sync_ws_worker.mjs`

## 1. Browser Fetch Bridge (`adesh_browser_net.js`)

- **Methods & Payloads**: Supports `GET`, `POST`, `PUT`, `PATCH`, `DELETE`, `HEAD`, `OPTIONS`, custom headers, JSON/text/binary bodies, `credentials`, `redirect`, `cache`, and `AbortSignal`.
- **Streaming (`httpRequestStream`)**: Uses `response.body.getReader()` with incremental chunk callbacks, `MAX_HTTP_BODY_BYTES` (8 MiB) enforcement, and `reader.cancel()` on abort/overflow.
- **Security & Diagnostics**:
  - URL scheme validation (`http:`, `https:`, `data:`, `blob:`, relative `/`) — invalid schemes fail with `WASM-NET-E004`.
  - Opaque responses (`response.type === 'opaque'`) and CORS/mixed-content/CSP `TypeError`s map to `WASM-NET-E003` (never misreported as transport errors).
  - `AbortError` maps to `WASM-NET-E004` (`aborted: true`).

## 2. WebSocket Bridge (`AdeshWebSocket`, `sync_ws_worker.mjs`, `compiler.rs`)

- Supports `ws.connect`, `ws.send_text`/`ws.send`, `ws.send_binary` (`flags=1`), `ws.recv_text`/`ws.recv`, `ws.recv_binary` (`flags=1`), and `ws.close`.
- Server methods (`server_bind`, `server_accept`), `connect_tls_file`, and low-level `send_ping`/`send_pong` are explicitly refused with `WASM-NET-E004`.
- **Backpressure & Bounded Queues**: Receive queue capped at `MAX_WS_QUEUE = 1024`; send checks `bufferedAmount <= MAX_WS_BUFFERED_BYTES` (4 MiB).

## 3. Node Worker Pool Fix

- `sync_http_worker.mjs` passes `--noproxy 127.0.0.1,localhost,::1` to `curl` so local loopback tests are not misrouted through environment `http_proxy` variables.
