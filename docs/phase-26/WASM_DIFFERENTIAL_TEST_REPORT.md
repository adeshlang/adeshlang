# WASM Differential Test Report (Phase 26)

## Corpus

| Case | Interpreter | WASI P1 (Wasmtime) | Classification |
| --- | --- | --- | --- |
| `square(7)` + arithmetic (`phase26_differential_interpreter_vs_wasi`) | PASS | PASS | Parity |
| Opt-level suite outputs (`phase24_opt_levels_preserve_semantics`) | N/A (WASM-only) | PASS across O0–Oz | Compiler correctness |
| Phase 22 differential suite | PASS (prior) | PASS (prior) | Retained |

## Normalization

Only whitespace collapsing is applied. No numeric fuzzing or error-message rewriting.

## Failures this programme

None in the new Phase 26 differential smoke. Pre-existing HMAC/`digest` CI noise on `main` was separate from WASM emit; build unblocker was the `BTreeMap` import fix.
