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

Executed against `examples/` via recursive `.adesh` discovery:

| Metric | Count |
|---|---:|
| Discovered `.adesh` files | 1,110 |
| Executed (STANDALONE 355 + INTERACTIVE 25 + MULTI_FILE entries 4) | 384 |
| Not applicable to native standalone (WASM_ONLY 37 + TARGET_SPECIFIC 16 + EMBEDDED 4) | 57 |
| Skipped with justification (MODULE 404 + FIXTURE 146 + EXTERNAL_DEPENDENCY 63 + BENCHMARK 47 + MULTI_FILE helpers 7 + DEPRECATED 2) | 669 |

**Executed Outcomes (384):**
- `PASS` + `PASS_VISIBLE`: **115** (107 + 8)
- `STDOUT_MISMATCH`: **94**
- `EXIT_MISMATCH`: **119**
- `BACKEND_IDENTITY_FAILURE` (front-end compile/type/memory-safety errors before `[engine]` banner): **47**
- `TIMEOUT`: **9**
- Per-engine `exit == 0 & identity_ok`: Interpreter **303 / 384**, Adesh Native JIT **268 / 384**, Cranelift Native JIT **254 / 384**.

---

## 4. Known Remaining Limitations

- **Cranelift Native JIT:**
  - Captured+mutated locals (including block-bodied `match` IIFE arms) are heap-cell boxed via 1-element arrays (`make_array` / `get_index` / `set_index` + `unwrap_i64` for scalars). `parity_match_expressions_and_enum_patterns` now passes on all three engines.
  - `.adesh`-source stdlib modules (`Path`, `Process`, `Env`, `Time`, `System`, `IO`) are not yet inlined into the Cranelift compile unit; `Path.current` / `Process.processId` still raise unsupported-builtin on Cranelift while Interpreter and Adesh NJIT succeed.
  - NativeFn namespaces (`Math`, `JSON`, `Encoding`, `Crypto`, `Random`) now dispatch through shared LIR `CallBuiltin("Encoding.base64Encode")` + `create_stdlib()` / title-cased `dispatch_stdlib_builtin` lookup.
- **Interpreter:**
  - `Process.run("git", ["--version"])` in `examples/Libraries/process/basic.adesh` fails to forward `["--version"]` (Adesh Native JIT succeeds).
  - `JSON.stringify({a: 1})` formats `1` as `1.0` in Interpreter vs `1` in Adesh Native JIT.
- **WASM/WASI:**
  - `phase22_differential_parity_test` (5/5), `phase23_wasi_platform_test` (3/3), `wasm_syntax_regressions` (5/5), `wasm_wasi_compiler_test` (3/3), `wasm_wasmtime_execution_test` (7/7) pass.
  - `wasm_standalone_source_test` previously listed failures are fixed on this branch (P4).
