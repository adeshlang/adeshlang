# Phase 21 — Example Verification Report

**Date**: 2026-11-30
**Host Platform**: Linux x86_64 (`linux 6.12.113+`)
**Toolchain**: `adesh` CLI (`target/debug/adesh`), Native Codegen → ADOB → `adeshlink` → Native ELF64, NJIT, Interpreter, WASM Compiler
**Verification Harness**:
- Automated Rust integration suite: `cargo test --test phase21_examples_test`
- Local shell verification runner: `bash scripts/run_phase21_examples.sh`

Every example under `examples/phase-21-networking/` is self-contained and deterministic (using ephemeral loopback ports `127.0.0.1:0` and locally generated test certificates via `examples/phase-21-networking/generate_dev_certs.sh` — zero external internet dependency).

## Verification Matrix

| Example | Compile | Native AOT | NJIT | Interpreter | WASM | Result |
|---|---|---|---|---|---|---|
| `01-tcp-client` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `02-tcp-server` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `03-tcp-echo` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `04-udp-client` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `05-udp-server` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `06-dns-lookup` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `07-https-get` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `08-http-post-json` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `09-http-custom-headers` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `10-http-streaming-download` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `11-http-streaming-upload` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `12-http-server` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `13-http-routing` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `14-http2-client` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `15-http2-server` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `16-websocket-client` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `17-websocket-server` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `18-tls-client` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `19-tls-server` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `20-connection-pooling` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `21-concurrent-http-requests` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `22-async-networking` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `23-request-cancellation` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `24-request-timeouts` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |
| `25-network-diagnostics` | PASS | PASS (`adesh build` → ADOB → `adeshlink` → ELF) | PASS | PASS | REJECTED (`WASM-ASYNC-E001` / `WASM-NET-E001`) | **PASS** |

## Summary

- **Total examples**: 25 / 25
- **Native AOT (`adesh build` → Native Machine IR → x86-64 codegen → ADOB → `adeshlink` → standalone ELF binary)**: 25 / 25 PASS
- **NJIT (`adesh run --njit`)**: 25 / 25 PASS
- **Interpreter (`adesh run --interpreter`)**: 25 / 25 PASS
- **Exact stdout parity (Interpreter == NJIT == Standalone AOT)**: 25 / 25 PASS
- **WASM compiler structured rejection (`WASM-ASYNC-E001` / `WASM-NET-E001`)**: 25 / 25 PASS (browser WASM host-capability Fetch/WebSocket bindings are separately exported and verified in `crates/adesh-wasm`; native raw socket/server examples are intentionally rejected by the WASM compiler with stable diagnostics rather than miscompiled)

## Defect Found & Fixed During Example Verification

While executing `07-https-get` as a standalone native AOT binary, `adesh_http_request_new` deterministically received an empty URL string (`[NET-E015] empty URL`) because `readable_cstr_prefix_len` in `crates/adesh-runtime/src/lib.rs` probed only a single 4 KiB page via `msync` on Unix and capped the scan to the remainder of that single page. When a heap-allocated concatenated C string straddled a 4 KiB page boundary, `position(|&b| b == 0)` missed the NUL terminator on the next page and returned `""`.

Fix applied:
- Updated `readable_cstr_prefix_len` (`crates/adesh-runtime/src/lib.rs`) on Unix to probe contiguous readable pages across page boundaries up to `MAX_CSTR_PROBE_BYTES` (bumped from 4 KiB to 64 KiB) until a NUL terminator or unmapped page is encountered.
- Added regression test `cstr_abi_probe_handles_page_boundary_and_long_strings` in `crates/adesh-runtime/tests/phase21_foundation_tests.rs`.
- Re-verified all 25 examples via both `cargo test --test phase21_examples_test` (59.48s) and `bash scripts/run_phase21_examples.sh` (`25 passed, 0 failed`).
