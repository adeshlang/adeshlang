# Phase 26 — WASM Production Certification

**Date:** 2026-12-07  
**Baseline commit before programme:** `774d330` (Phase 23)  
**Certification rule:** Independent of the compiler’s self-checks — uses `wasm-tools` (when present), Wasmtime execution, differential interpreter parity, and CLI inspect/validate.

## Support tiers

| Target | Tier | Notes |
| --- | --- | --- |
| `wasm32-unknown-wasi` (Preview 1) | **Tier 1** | Compile + Wasmtime execute + differential vs interpreter |
| `wasm32-unknown-unknown` (env ABI) | **Tier 1** | Node loader + prior Playwright browser suite (Phase 23) |
| `wasm32-wasi-preview2` | **Tier 2** | Component wrap + instantiate verified in Phase 22/23; full native `wasi:http` still host-bridged |
| SIMD128 modules | **Tier 2** | Codegen + Wasmtime validate with simd enabled; browser SIMD coverage inherits engine support |
| Atomics / shared memory | **Tier 3** | Emission gated; requires COOP/COEP or threads WASI — not default |
| Tail-call modules | **Tier 2** | Emission gated; engine must enable proposal |
| Reference types / multi-value | **Unsupported** | Explicitly listed as unsupported |

## Verification executed in this programme

| Check | Result |
| --- | --- |
| `phase24_wasm_opt_test` | PASS |
| `phase25_simd_codegen_test` | PASS |
| `phase26_certification_test` | PASS |
| `backends::wasm` lib tests | PASS (23) |
| Deterministic dual build | PASS (`cmp` identical; sha256 `c1c197c0…899a` on sample) |
| `adesh wasm validate` | PASS (wasm-tools or structural) |
| Pre-existing `adesh-runtime` BTreeMap break | Fixed (was blocking CI baseline) |

## CI

New workflow: `.github/workflows/wasm-certification.yml` with separate jobs for Phase 24 / 25 / 26 and replay of Phase 22/23 WASM suites. Statuses are explicit PASS/FAIL (no silent skip of unsupported features — feature tests assert structured errors).

## Known limitations

- Safari/Firefox/Chromium matrix for **new** SIMD/atomics opcodes relies on Phase 23 Playwright infrastructure plus engine flags; atomics remain Tier 3 until shared-memory CI runners are provisioned.  
- Wasmer execution job is declared for future runners; current certification uses Wasmtime + Node/V8 path from prior phases.  
- Do not treat green compiler unit tests alone as production certification — always run independent validate + execute.
