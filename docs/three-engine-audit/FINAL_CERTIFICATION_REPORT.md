# AdeshLang Three-Engine Parity, Example Audit & CI Stabilization Report

**Branch:** `fix/three-engine-parity-ci` (branched from `main` at `f1e0dd6`, after PR #79 merge)  
**Target:** Independent parity & stability across Interpreter, Cranelift Native JIT, and Adesh Native JIT

---

## 1. CI Stabilization Fixes

1. **Workspace / Light Clippy & Windows Build Fixes:**
   - Removed unused `infer_array_type_bm` in `src/backends/common/builtins_modules/conversion.rs` (caused `-D warnings` dead-code error in `Light checks` and `Workspace checks`).
   - Gated `use std::collections::BTreeMap;` in `crates/adesh-runtime/src/net/policy.rs` with `#[cfg(unix)]` (unused on Windows).
   - Added `Win32_System_Diagnostics_Debug` and `Win32_System_Threading` features to `windows-sys` in `Cargo.toml` so `tests/njit_native_codegen_poc_test.rs` compiles on Windows.
2. **Low-Width (`i686`, `i8086`, `AVR`, `DSP56000`) Bool Lowering (`src/backends/native/lower.rs`):**
   - Root cause of `f64_print_and_arithmetic_differential_fuzz_on_i686` failure: `emit_truthiness_test` boxed `HirType::Bool` (such as `while i < n`) via `aot_make_bool` + `aot_to_bool`, which require `allocation / dynamic runtime` (unsupported on `i686-linux-gnu` freestanding and 8/16/24-bit targets).
   - Added `is_guaranteed_raw_scalar` in `src/backends/native/lower.rs` and updated `emit_truthiness_test`, `BinOp::Eq`/`Ne`/`StrictEq`/`StrictNe`, and `UnaryOp::Not` to emit direct machine `Compare` / `SetCc` on `!runtime_capabilities.allocation` targets and guaranteed raw scalar/comparison expressions.
   - Added regression test `low_width_bool_conditions_do_not_require_dynamic_allocation` in `tests/low_width_contract_test.rs`.
3. **Windows PE Gate (`tests/native_phase19_win64_seh_test.rs`):**
   - `win64_prolog_with_large_frame_and_fp_matches_text_and_pe` overflowed the default 1 MB Windows test thread stack in debug mode; wrapped `compile_for_win64` in an explicit 8 MB stack thread. Verified 11/11 pass on default stack.

---

## 2. Three-Engine Runtime & Parity Fixes

1. **Win64 XMM Save-Area Stack-Buffer Offset Bug (`crates/adesh-codegen/src/targets/x86_64/mod.rs`):**
   - When `PeCoff` functions save callee-saved XMM registers (`win64_xmm_area > 0`), `rewrite_win64_frame_operands` shifted `[rbp - offset]` memory operands by `-xmm_area` without shifting `Move dst, rbp; Sub dst, imm` stack-buffer address arithmetic.
   - Fixed `rewrite_win64_frame_operands` to track RBP aliases (`rbp_reg_aliases`, `rbp_slot_aliases`) and adjust `Sub`/`Add` immediate offsets by `xmm_area` in lockstep.
2. **Safe Pointer Boxing (`src/backends/aot/runtime_bridge.rs`):**
   - Replaced unsafe `aot_make_string(value as *const c_char)` in `aot_wrap_ptr` with `adesh_runtime::try_cstr_abi_string(value)`, eliminating `STATUS_ACCESS_VIOLATION` on integers `> 0x10000` (e.g. `bitwise_ipv4_packing.adesh`, `json_file.adesh`).
3. **Set Collection Support (`src/parsing/hir_lower.rs`, `src/backends/common/builtins/arrays.rs`, `src/backends/native/lower.rs`, `src/backends/common/lir/lower/statements.rs`):**
   - Added `"set"` to `type_from_annotation`, lowered `let s: set = {}` as an empty `SetLiteral`, and implemented `RuntimeValue::Set` in `runtime_insert` and `runtime_array_includes`.
4. **Cranelift Native JIT Fixes (`src/backends/common/lir/lower/`, `src/backends/jit/native/`):**
   - Removed non-mutating `slice`, `map`, and `filter` from the mutating-receiver `StoreVar` list in `src/backends/common/lir/lower/expressions.rs`.
   - Implemented `reduce` callback dispatch and fixed negative-integer handle misidentification (`>= HANDLE_TAG` -> `get_value` check) in `src/backends/jit/native/runtime_bridge.rs`.
   - Added `jit_is_truthy` for `AotValueType::Handle` conditions in `LirInst::JumpIf` (`src/backends/jit/native/compiler.rs`).
   - Added short-circuit control-flow lowering for `BinOp::And` and `BinOp::Or` in `src/backends/common/lir/lower/expressions.rs`.
   - Skipped `CallBuiltin("int", ...)` in `apply_type_conversion` (`src/backends/common/lir/lower/types.rs`) when the value already has an integer `LirType`.
   - Added `JIT_NATIVE_MODULES` / `store_prebound_value` for prebound `NativeFn` namespaces in `src/backends/jit/native/runtime_bridge.rs`.
5. **Interpreter Scope Recycling Guard (`src/execution/runtime_core/interpreter_impl/statement_helpers.rs`):**
   - Guarded `acquire_scope` against stale `free_envs` indices exceeding `envs.len()`.

---

## 3. Full 1,110-Example Recursive Audit (`scripts/full_example_audit.py`)

Refreshed on this branch against `examples/` via recursive `.adesh` discovery (see also `FULL_AUDIT_REPORT.md`):

| Metric | Count |
|---|---:|
| Discovered `.adesh` files | 1,110 |
| Executed (STANDALONE 355 + INTERACTIVE 25 + MULTI_FILE entries 4) | 384 |
| Not applicable to native standalone (WASM_ONLY 37 + TARGET_SPECIFIC 16 + EMBEDDED 4) | 57 |
| Skipped with justification (MODULE 404 + FIXTURE 146 + EXTERNAL_DEPENDENCY 63 + BENCHMARK 47 + MULTI_FILE helpers 7 + DEPRECATED 2) | 669 |

**Executed Outcomes (384):**
- `PASS` + `PASS_VISIBLE`: **117** (109 + 8)
- `STDOUT_MISMATCH`: **72**
- `EXIT_MISMATCH`: **144**
- `BACKEND_IDENTITY_FAILURE` (front-end compile/type/memory-safety errors before `[engine]` banner): **47**
- `TIMEOUT`: **4**
- Per-engine `exit == 0 & identity_ok`: Interpreter **303 / 384**, Adesh Native JIT **257 / 384**, Cranelift Native JIT **236 / 384**.

---

## 4. Path / Env / Process / Time Three-Engine Parity

`Path`, `Env`, `Process`, and `Time` no longer depend on Cranelift inlining of `.adesh` stdlib sources. Shared NativeFn factories + init-symbol dispatch give identical observable behavior on Interpreter, Cranelift (`--njit`), and Adesh Native JIT (`--adesh-njit`):

- `parity_stdlib_path_env_process_time` — PASS on all three engines
- Seeded fuzz family `stdlib_native` exercises `Math` + `Path` across engines
- Un-embed of Path/Time/Io/Env/Process from Cranelift compile units; AOT continues to use `libadesh_std.adob` Specs where appropriate

## 5. JIT Cache Authenticity (anti cache-jacking)

Adesh Native JIT disk cache (`.adesh_cache/jit/<path_hash>.ajc`) is production-hardened:

- Schema **`AJIT0003`**: trailing **BLAKE3** digest over the full image body; legacy `AJIT0002` refused on load
- Cache key folds compiler exe blake3 stamp, schema id, triple, opt level, ADL manifests, and source blake3
- Symlink cache plants refused on load/read-prev/write; atomic temp+rename writes with `0600` files / `0700` dirs
- Unit test `test_compiled_jit_image_roundtrip_and_corruption_rejection` covers payload/digest tamper and AJIT0002 rejection

## 6. Differential Fuzz Expansion (P5)

`seeded_differential_fuzzing_three_engines` now covers additional families beyond `mixed_legacy`: short-circuit, recursion, enums/match, exceptions+defer, and stdlib NativeFn — all three engines, seeded LCG, **PASS**.

## 7. Process.run argv + JSON.stringify parity

- **Process.run argv:** `extract_string_array` now accepts `Array` / `DynArray` / `RawArray` / `Tuple` (previously only `Array`, which silently dropped argv for typed literals). NativeFn `Process.run` returns a CommandResult-shaped object; zero-arg `success()` / `stdoutText()` resolve as field reads after CallBuiltin bridges.
- **JSON.stringify:** Interpreter whole `Number` values serialize as JSON integers (`{"a":1}`); Cranelift `RawArray`/`DynArray` literals stringify as JSON arrays (no longer `null`).
- Regression tests: `parity_process_run_forwards_argv`, `parity_json_stringify_ints_and_arrays`.

## 8. Known Remaining Limitations

- **Cranelift Native JIT:**
  - Captured+mutated locals (including block-bodied `match` IIFE arms) are heap-cell boxed via 1-element arrays (`make_array` / `get_index` / `set_index` + `unwrap_i64` for scalars). `parity_match_expressions_and_enum_patterns` now passes on all three engines.
  - NativeFn namespaces (`Math`, `JSON`, `Encoding`, `Crypto`, `Random`, `Path`, `Env`, `Process`, `Time`) dispatch through shared NativeFn / LIR builtin paths.
  - Broader standalone-example exit/stdout identity vs Interpreter remains incomplete (see audit counts above); CI gate is the comprehensive parity suite.
- **WASM/WASI:**
  - `phase22_differential_parity_test` (5/5), `phase23_wasi_platform_test` (3/3), `wasm_syntax_regressions` (5/5), `wasm_wasi_compiler_test` (3/3), `wasm_wasmtime_execution_test` (7/7) pass.
  - `wasm_standalone_source_test` previously listed failures are fixed on this branch (P4).
