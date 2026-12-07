# Initial WASM Audit — Phases 24 / 25 / 26

**Date:** 2026-12-07  
**Baseline commit:** `774d330` (Phase 23 on `main`)  
**Branch:** `cursor/wasm-phases-24-25-26-b4ec`

## 1. Architectural ownership

AdeshLang retains a custom WASM compilation and linking pipeline. Responsibilities are already separated correctly:

| Responsibility | Owner | Path |
| --- | --- | --- |
| AST → core WASM emission | AdeshLang | `src/backends/wasm/compiler.rs` (~9.2k LOC) |
| WASI Preview 1 adapters / allocator | AdeshLang | `src/backends/wasm/wasi.rs` |
| Component Model wrap | AdeshLang + `wasm-encoder` | `src/backends/wasm/component.rs` |
| Canonical WIT ABI | AdeshLang + `wit-parser` | `src/backends/wasm/wit_abi.rs` |
| Hand-rolled section encoding | AdeshLang | `src/backends/wasm/encoder.rs` |
| Relocatable standalone path | AdeshLang | `src/backends/wasm/standalone.rs` + `crates/adesh-codegen/src/targets/wasm/` |
| Multi-object WASM linking | AdeshLang (`adeshlink`) | `linker/src/wasm/` |
| ADOB object format | AdeshLang | `crates/adesh-object/` |
| Browser interpreter host (not the emitter) | AdeshLang | `crates/adesh-wasm/` |
| Execution of generated modules | External | Wasmtime (tests/CI), Node/V8, Playwright browsers |

**Rule confirmed:** Cranelift/Wasmtime are execution infrastructure only. They must not replace AdeshLang instruction selection.

## 2. Completed prior phases (do not redo)

### Phase 22.2
- Canonical WIT ABI, WASI P1 clocks/random/exit, free-list allocator
- WASM `async fn` state machines, browser JSPI + Node host bridge
- Differential parity suites `tests/phase22_*`

### Phase 23
- Dynamic string ABI (`concat2`, string literal pointers)
- WASI CLI args/env/stdin + capability-safe filesystem
- Standard WASI 0.2.0 WIT packages + two-component interop under Wasmtime
- Cross-browser Playwright (Chromium / Firefox / WebKit)
- Host HTTP ABI performance notes in `docs/phase-23/PHASE_23_PERFORMANCE_REPORT.md`

## 3. Optimization status at audit time

| Area | Status |
| --- | --- |
| AST constant folding / algebraic simplify / dead-branch DCE | Present (`src/parsing/ast_optimizer.rs`), always applied on WASM path |
| CLI `-O0`…`-O3`/`-Os`/`-Oz` | Parsed globally; **ignored** for default AST→WASM emit |
| Native MIR OptimizationPipeline (CF/SCCP/CSE/DCE/LICM/TCO/…) | Present in `crates/adesh-codegen/src/opt/`; **not wired** to WASM |
| WASM opcode peephole / local CSE / strength reduction | **Absent** |
| Dead function / import elimination on WASM modules | **Absent** (imports already usage-gated for WASI syscalls) |
| Binary size / name stripping pipeline | **Absent** |
| Startup / async frame size measurements for generated WASM | Host ABI only; no codegen microbench suite |

## 4. Advanced codegen status at audit time

| Feature | Capability metadata | Emission |
| --- | --- | --- |
| SIMD128 | `supports_simd: true` for Wasm32; feature list empty | No `0xFD` opcodes |
| Bulk memory | Linker preserves `data_count` for foreign objects | Compiler does not emit `memory.copy` / `memory.fill` |
| Atomics / shared memory | `supports_atomics: false` | `atomic let` refused; no shared memory |
| Tail calls | Native MIR TCO only | No `return_call` / `return_call_indirect` |
| `--features=` | Accepted and discarded | No WASM feature gating |
| `adesh target features wasm32-*` | Works | Reports empty ISA feature list for Wasm |

## 5. Dependency audit

| Dependency | Use | Keep? |
| --- | --- | --- |
| `wasmtime` | Test/execution host | Yes (external runtime) |
| `wasm-encoder` | Component packaging | Yes |
| `wit-parser` | WIT resolve | Yes |
| Cranelift | Native/JIT only | Yes — must not become WASM emitter |
| Binaryen / `wasm-opt` | Not present | **Do not make mandatory**; optional post-process only if measured |
| `wasmparser` / `wasm-tools` | Not a crate dep | Use as **external** validation tools for Phase 26 |

No duplicate async runtime, allocator crate, or second WASM compiler pipeline should be introduced.

## 6. CI baseline (pre-phase)

Observed on `main` at audit time:

- Latest Phase 23 push: Light/Workspace gates reported failures / cancellation noise around `adesh-runtime` HMAC/`digest` trait bounds (unrelated to WASM emit).
- WASM-relevant suites already in CI: `phase21x_*`, `phase22_*`, `phase23_*`, linker WASM suites, Playwright cross-browser, `certify_examples.mjs`.
- Certification for Phases 24–26 must distinguish **pre-existing** failures from regressions introduced by this programme.

## 7. Gaps this programme must close

1. **Phase 24:** Real WASM opt-level pipelines, measured baselines, memory/size/startup/async improvements on AdeshLang-owned codegen.
2. **Phase 25:** Capability-gated SIMD128, bulk-memory, atomics, tail-calls; conservative auto-vectorization; target-feature inspection; scalar fallbacks without silent unsafe emulation.
3. **Phase 26:** Independent validation (`wasm-tools` / Wasmtime / browsers), differential parity, security/fuzz regressions, reproducible builds, release tiers.

## 8. Implementation strategy chosen

1. Keep the default AST→WASM compiler authoritative; add an in-backend WASM opcode optimization pipeline driven by `-O*`.
2. Optionally wire standalone MIR through existing `adesh-codegen` opts where that path is used — without replacing the default compiler.
3. Extend `TargetCapabilities` / CLI feature flags for WASM proposals; refuse unsupported features with structured diagnostics.
4. Emit SIMD / bulk / atomic / tail-call opcodes only when explicitly enabled and validate with binary inspection + engine execution.
5. Keep Binaryen optional and non-authoritative.

## 9. Audit conclusion

The Phase 22–23 platform is a solid production substrate for WASI, Component Model, and browser host bridges. Performance and advanced instruction selection are the primary missing pieces. Phases 24–26 proceed from this baseline without duplicating completed platform work and without surrendering ownership of AdeshLang’s WASM compiler or linker.
