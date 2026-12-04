# Phase 22.2 — Implementation Report

**Date:** 2026-12-04

## Summary of Changes

### 1. Canonical WIT ABI & WASI Preview 2 Component Model
- **`src/backends/wasm/wit_abi.rs` (new)**: Implemented Canonical ABI `AbiLayout`/`type_layout`, `flatten_type`, `canonical_signature` (`MAX_FLAT_PARAMS=16`, `MAX_FLAT_RESULTS=1`), `WitBundle` discovery/parsing/validation, semver compatibility checks (`check_version_compatible`), bidirectional AdeshLang ↔ WIT type mapping, `CanonicalMemory`, and borrow-checked `ResourceTable`.
- **`src/backends/wasm/component.rs`**: Upgraded `wrap_core_as_component` from a raw `CoreModule` wrapper into a full Component Model encoder emitting `ComponentTypeSection`, `ComponentImportSection` (kebab-case normalized), `ComponentAliasSection`, `CanonicalFunctionSection` (`canon lower` + `canon lift`), `InstanceSection` (instantiating core module 0), and `ComponentExportSection` (`run: func()` + `main-module`).
- **`src/backends/wasm/wasi.rs` & `encoder.rs`**: Added `cabi_realloc(old_ptr, old_size, align, new_size) -> i32` and exported `"cabi_realloc"` via `encode_export_section_ex` for WASI Preview 1/2 modules.

### 2. WASM Async Futures & Compiler Lowering
- **`src/backends/wasm/async_sm.rs`**: Added `FutureState` (`Pending`, `Ready`, `Error`, `Cancelled`), `FRAME_OFF_FLAGS`, `POLL_ERROR`, `POLL_CANCELLED`, and terminal-state transition validation (`WASM-ASYNC-E002`).
- **`src/backends/wasm/compiler.rs`**:
  - Updated `emit_coro_await_stmt` to poll `frame_local + FRAME_OFF_HANDLE` directly instead of global `HOST_HANDLE_SLOT`, preventing handle clobbering across nested async calls.
  - Updated `wasm_arg_str` to resolve `ctx.str_vars` string variables in addition to literals.
  - Enabled `ws.send_binary` / `ws.recv_binary` (`flags = 1`) and `http.cancel` / `http.request_cancel`.

### 3. Browser Fetch, WebSocket & Node Worker Pool
- **`examples/phase-21x-wasm/host/adesh_browser_net.js`**: Added `httpRequestStream` (`ReadableStream` reader), URL scheme validation, opaque response detection (`WASM-NET-E003`), `AbortError` handling, `MAX_HTTP_BODY_BYTES`, bounded WS receive queue (`MAX_WS_QUEUE=1024`), and `bufferedAmount` backpressure (`MAX_WS_BUFFERED_BYTES=4 MiB`).
- **`examples/phase-21x-wasm/host/adesh_net_abi.mjs` & `sync_ws_worker.mjs`**: Added binary WebSocket support (`flags=1`), generational/freed-handle tracking (`freedHttpHandles`, `freedWsHandles`, `getHandleStats()`), and idempotent double-free/double-close protection.
- **`examples/phase-21x-wasm/host/sync_http_worker.mjs`**: Added `--noproxy 127.0.0.1,localhost,::1` to `curl` so local loopback benchmarks and tests are not misrouted through environment proxy variables (fixing `bench_http.mjs` failure).

### 4. Examples, Testing & CI
- Added AdeshLang-native examples: `http_custom_headers_json.adesh`, `http_concurrent_requests.adesh`, `async_loop_await.adesh`, `nested_async_calls.adesh`, `examples/phase-21x-wasi/hello-p1/main.adesh`, `examples/phase-21x-wasi/p2-component-run/main.adesh`.
- Added `examples/phase-21x-wasm/host/failure_injection_test.mjs` and `examples/phase-21x-wasm/host/certify_examples.mjs`.
- Added `tests/phase22_wit_canonical_abi_test.rs` and `tests/phase22_differential_parity_test.rs`.
- Extended `tests/phase21x_wasm_host_test.rs`, `tests/phase21x_component_test.rs`, and `.github/workflows/ci.yml`.
