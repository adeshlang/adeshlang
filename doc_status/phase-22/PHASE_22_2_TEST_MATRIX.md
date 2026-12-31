# Phase 22.2 — Test Matrix

**Date:** 2026-12-04

| Suite | Command | Passed | Failed | Environment / Notes |
|---|---|---|---|---|
| `playwright_wasm_e2e.mjs` | `node examples/phase-21x-wasm/browser/playwright_wasm_e2e.mjs` | 4 | 0 | Real compiled `.wasm` binaries in headless Chromium (`jspi=true`), `fetch()`, async loop, concurrent requests, cancel, zero leaked handles |
| `playwright_fetch_get.mjs` | `node examples/phase-21x-wasm/browser/playwright_fetch_get.mjs` | 1 | 0 | Browser Fetch GET + `WASM-NET-E001` in Chromium |
| `playwright_websocket_echo.mjs` | `node examples/phase-21x-wasm/browser/playwright_websocket_echo.mjs` | 1 | 0 | Live local WS echo server + Chromium |
| `playwright_cors_denied.mjs` | `node examples/phase-21x-wasm/browser/playwright_cors_denied.mjs` | 1 | 0 | Browser CORS `WASM-NET-E003` in Chromium |
| `phase21x_component_test` | `cargo test --test phase21x_component_test` | 1 | 0 | `wasmtime 36.0.21` Component Model validation + HTTP execution |
| `phase22_wit_canonical_abi_test` | `cargo test --test phase22_wit_canonical_abi_test` | 5 | 0 | WIT discovery/semver, Canonical ABI layouts & flattening, `CanonicalMemory`, `ResourceTable`, `wasmtime::component::Linker::instantiate` + `run` |
| `phase22_differential_parity_test` | `cargo test --test phase22_differential_parity_test` | 5 | 0 | Interpreter, NJIT (x86_64), WASI P1 (`wasmtime`), WASI P2 Component (`wasmtime::component::Linker`), WASI `clock_time_get` & `random_get`, capability diagnostics |
| `wasm_wasi_compiler_test` | `cargo test --test wasm_wasi_compiler_test` | 3 | 0 | WASI P1 `fd_write` + refusal of `file_write` |
| `wasm_wasmtime_execution_test` | `cargo test --test wasm_wasmtime_execution_test` | 7 | 0 | Linked WASM modules in `wasmtime` |
| `phase21x_wasm_host_test` | `cargo test --test phase21x_wasm_host_test -- --test-threads=1` | 9 | 0 | `host_selftest`, `wasm_http_e2e`, `wasi_http_e2e`, `async_fn_two_awaits`, `bench_http`, `stress_host_abi`, `failure_injection_test`, `certify_examples` (17/17), `WASM-NET-E001` / `WASI-NET-E001` |
