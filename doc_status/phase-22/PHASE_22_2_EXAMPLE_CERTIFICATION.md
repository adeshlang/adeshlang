# Phase 22.2 — Example Certification Report

**Date:** 2026-12-04  
**Runner:** `node examples/phase-21x-wasm/host/certify_examples.mjs` (also executed via `cargo test --test phase21x_wasm_host_test -- examples_certification_passes`)  
**Compiler:** `target/debug/adesh.exe`  
**Runtime:** Node.js `v24.14.1` (`WebAssembly.validate` + `adesh_net_abi.mjs`)  
**Summary:** **17 passed, 0 failed**

| Example | Source | Target | Compile | Validate | Execute | Expected | Actual | Status |
|---|---|---|---|---|---|---|---|---|
| `host_http_get_status` | `examples/phase-21x-wasm/adesh/host_http_get_status.adesh` | `wasm32-unknown-unknown` | COMPILED | VALIDATED | EXECUTED | `status=200` | `status=200` | **BEHAVIOR_VERIFIED** |
| `host_http_get_text` | `examples/phase-21x-wasm/adesh/host_http_get_text.adesh` | `wasm32-unknown-unknown` | COMPILED | VALIDATED | EXECUTED | `body=hello-adesh` | `body=hello-adesh` | **BEHAVIOR_VERIFIED** |
| `host_http_await_poll` | `examples/phase-21x-wasm/adesh/host_http_await_poll.adesh` | `wasm32-unknown-unknown` | COMPILED | VALIDATED | EXECUTED | `status=200` | `status=200 body=await-ok` | **BEHAVIOR_VERIFIED** |
| `host_http_stream` | `examples/phase-21x-wasm/adesh/host_http_stream.adesh` | `wasm32-unknown-unknown` | COMPILED | VALIDATED | EXECUTED | `n=19` | `n=19` | **BEHAVIOR_VERIFIED** |
| `host_http_cancel` | `examples/phase-21x-wasm/adesh/host_http_cancel.adesh` | `wasm32-unknown-unknown` | COMPILED | VALIDATED | EXECUTED | `cancelled=1` | `cancelled=1` | **BEHAVIOR_VERIFIED** |
| `std_http_get` | `examples/phase-21x-wasm/adesh/std_http_get.adesh` | `wasm32-unknown-unknown` | COMPILED | VALIDATED | EXECUTED | `status=200` | `status=200 body=std-http-ok` | **BEHAVIOR_VERIFIED** |
| `async_fn_two_awaits` | `examples/phase-21x-wasm/adesh/async_fn_two_awaits.adesh` | `wasm32-unknown-unknown` | COMPILED | VALIDATED | EXECUTED | `live=21s1=200s2=200` | `live=21 s1=200 s2=200` | **BEHAVIOR_VERIFIED** |
| `http_custom_headers_json` | `examples/phase-21x-wasm/adesh/http_custom_headers_json.adesh` | `wasm32-unknown-unknown` | COMPILED | VALIDATED | EXECUTED | `status=200` | `status=200` | **BEHAVIOR_VERIFIED** |
| `http_concurrent_requests` | `examples/phase-21x-wasm/adesh/http_concurrent_requests.adesh` | `wasm32-unknown-unknown` | COMPILED | VALIDATED | EXECUTED | `s1=200s2=200` | `s1=200 s2=200` | **BEHAVIOR_VERIFIED** |
| `async_loop_await` | `examples/phase-21x-wasm/adesh/async_loop_await.adesh` | `wasm32-unknown-unknown` | COMPILED | VALIDATED | EXECUTED | `count=3` | `count=3` | **BEHAVIOR_VERIFIED** |
| `nested_async_calls` | `examples/phase-21x-wasm/adesh/nested_async_calls.adesh` | `wasm32-unknown-unknown` | COMPILED | VALIDATED | EXECUTED | `total=400` | `total=400` | **BEHAVIOR_VERIFIED** |
| `wasi_hello_p1` | `examples/phase-21x-wasi/hello-p1/main.adesh` | `wasm32-unknown-wasi` | COMPILED | VALIDATED | EXECUTED | `hello-wasi-p1 sum=42` | `hello-wasi-p1 sum=42` | **BEHAVIOR_VERIFIED** |
| `wasi_host_http_get` | `examples/phase-21x-wasi/host-http-get/main.adesh` | `wasm32-unknown-wasi` | COMPILED | VALIDATED | EXECUTED | `status=200` | `status=200 body=hello-adesh` | **BEHAVIOR_VERIFIED** |
| `wasi_host_http_p2` | `examples/phase-21x-wasi/host-http-p2/main.adesh` | `wasm32-wasi-preview2` | COMPILED | VALIDATED | EXECUTED | `status=200` | `status=200 body=hello-adesh` | **BEHAVIOR_VERIFIED** |
| `wasi_p2_component_run` | `examples/phase-21x-wasi/p2-component-run/main.adesh` | `wasm32-wasi-preview2` | COMPILED | VALIDATED | EXECUTED | `p2-status=200` | `p2-status=200` | **BEHAVIOR_VERIFIED** |
| `wasi_unsupported_tcp` | `examples/phase-21x-wasi/unsupported-tcp/main.adesh` | `wasm32-unknown-wasi` | DIAG_EXPECTED | N/A | N/A | `WASI-NET-E001` | `WASI-NET-E001` | **BEHAVIOR_VERIFIED** |
| `wasi_unsupported_http_net` | `examples/phase-21x-wasi/unsupported-http/main.adesh` | `wasm32-unknown-wasi` | DIAG_EXPECTED | N/A | N/A | `WASI-NET-E001` | `WASI-NET-E001` | **BEHAVIOR_VERIFIED** |
