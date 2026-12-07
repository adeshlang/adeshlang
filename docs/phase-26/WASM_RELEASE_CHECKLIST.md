# WASM Release Checklist (Phase 26)

For each Tier 1/2 target before release:

- [ ] `cargo test --test phase24_wasm_opt_test`
- [ ] `cargo test --test phase25_simd_codegen_test`
- [ ] `cargo test --test phase26_certification_test`
- [ ] `cargo test --test phase22_differential_parity_test`
- [ ] `cargo test --test phase23_wasi_platform_test`
- [ ] `adesh target features <triple>` reviewed
- [ ] Sample module: `adesh wasm validate` + Wasmtime/Node execute
- [ ] Deterministic dual-build `cmp` identical
- [ ] Feature-gated suites: SIMD/bulk/tail/atomics assert errors when disabled
- [ ] No silent skip of unsupported browser/WASI features in CI (explicit status)
- [ ] Binaryen not required
- [ ] Cranelift not used as AdeshLang WASM emitter
- [ ] Support tier table updated in `PHASE_26_PRODUCTION_CERTIFICATION.md`
- [ ] Known limitations documented (shared memory, wasi:http native, multi-value)

## Explicit non-goals for this checklist

- Promoting atomics to Tier 1 without shared-memory CI  
- Claiming Safari JSPI parity with Chromium  
- Replacing `adeshlink` / ADOB with an external toolchain
