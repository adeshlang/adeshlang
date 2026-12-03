# Phase 21.x Implementation Plan

**Branch:** `cursor/phase-21x-wasm-wasi-certification-366f`  
**Base:** `cursor/phase-21-production-networking-366f`

## Goals

1. Real Browser WASM Fetch + WebSocket (not capability JSON stubs).
2. Accurate WASI diagnostics; implement sockets/HTTP only where ABI/runtime allows.
3. Unified `std:http` / `std:websocket` source across native + browser Env WASM.
4. Expand AdeshLang-native tests + examples; certify with honest CI (CANCELLED ≠ PASS).

## Architecture

### Target capability module

`crates/adesh-runtime/src/net/target_caps.rs` (+ WASM `net/wasm/` expansion):

- Enumerate: Native, BrowserWasm, WasiPreview1, WasiPreview2 (reserved).
- Per-capability: Supported / HostBridged / Unsupported(code).
- Codes: `WASM-NET-E001`..`E004`, `WASI-NET-E001`..`E003`.

### Browser host bridge

1. **`examples/phase-21x-wasm/host/adesh_browser_net.js`**  
   Production Fetch (methods, headers, body, JSON/text/binary, abort, timeout, credentials) + WebSocket (open/message/error/close, text/binary, close codes, queue).

2. **`src/backends/wasm/net_host.rs` + loader updates**  
   Env imports: `adesh_http_request`, `adesh_http_poll`, `adesh_http_read_*`, `adesh_ws_*`.  
   Node/Chrome runner uses **Worker + SharedArrayBuffer + Atomics.wait** so WASM can call a blocking-looking host op without JSPI, while the worker performs real `fetch`/`WebSocket` off the WASM thread. Fallback async runner for environments without SAB.

3. **Compiler**  
   On `WasmAbi::Env`: allow `std:http` / `std:websocket`; lower to host imports.  
   On `WasmAbi::WasiPreview1`: emit `WASI-NET-E001` (not WASM-NET) for sockets/HTTP unless a future P2 feature flag is on.

### WASI

- Keep Preview 1 print/alloc path.
- Add explicit `WASI-NET-*` diagnostics for net modules.
- Document Preview 2 / `wasi:http` / `wasi:sockets` as blocked until Component Model support lands; add capability tests that assert the diagnostic.

### AdeshLang tests & examples

- Networking + stdlib packs under `tests/adesh/` and `examples/phase-21x-*/`.
- Playwright + Node runners in CI jobs named Browser WASM / WASI Preview 1.
- Re-run Workspace; treat cancel as fail for certification.

## Stage checklist

| Stage | Deliverable |
|-------|-------------|
| 1 Audit | `PHASE_21X_AUDIT.md`, plan, test matrix |
| 2 Abstraction | `target_caps` + diagnostic codes |
| 3 Browser | Fetch/WS host + compiler allowlist + harness + tests |
| 4 WASI | WASI-NET diagnostics + capability tests |
| 5 Stdlib | Parity for supported WASM modules |
| 6 Native | Re-verify Phase 21; fix regressions |
| 7 Tests | Expand `adesh test` packs |
| 8 Examples | Native refresh + browser + WASI demos (executed) |
| 9 Security | CORS/TLS/handshake regressions |
| 10 CI/Cert | Jobs + final reports |
