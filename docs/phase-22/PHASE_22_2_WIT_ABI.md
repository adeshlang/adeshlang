# Phase 22.2 — Canonical WIT ABI & WASI Preview 2 Component Architecture

**Date:** 2026-12-04  
**Primary Sources:** `src/backends/wasm/wit_abi.rs`, `src/backends/wasm/component.rs`, `src/backends/wasm/wasi.rs`, `src/backends/wasm/encoder.rs`

## 1. Canonical ABI Engine (`wit_abi.rs`)

- **Layouts (`type_layout`, `AbiLayout`, `align_to`)**: Computes exact Component Model size and alignment for primitives (`bool`, `u8..u64`, `s8..s64`, `f32`, `f64`, `char`), `string` (`(ptr, len)`, 8 bytes, align 4), `list<T>` (8 bytes, align 4), `record`, `tuple`, `flags` (bitmask 0/1/2/4N bytes), `enum`, `option<T>`, `result<T, E>`, `variant`, `own<T>`/`borrow<T>` (4 bytes, align 4), and `fixed-size-list`.
- **Flattening (`flatten_type`, `canonical_signature`)**: Enforces `MAX_FLAT_PARAMS = 16` and `MAX_FLAT_RESULTS = 1`, spilling excess parameters or results to linear memory (`retptr` for lowered imports, returned `i32` pointer for lifted exports).
- **WIT Package Discovery & Resolution (`WitBundle`, `discover_wit_packages`)**: Discovers `.wit` files, parses with `wit_parser::Resolve`, validates worlds (`WIT-E001`, `WIT-E002`), and checks semantic version compatibility (`check_version_compatible`: `WIT-VER-E001..E003`).
- **Type Mapping (`wit_to_adesh_type`, `adesh_to_wit_type`)**: Bidirectional mapping between WIT types and AdeshLang types.
- **Canonical Memory & Resource Ownership (`CanonicalMemory`, `ResourceTable`)**: Bounds-checked linear-memory string/option/result marshaling and borrow-counted resource handles (`WIT-RES-E001` double-drop/unknown, `WIT-RES-E002` underflow, `WIT-RES-E003` drop-while-borrowed).

## 2. Component Model Encoding (`component.rs` & `wasi.rs`)

- **Core `cabi_realloc` Export (`wasi.rs`)**: Implemented `cabi_realloc(old_ptr, old_size, align, new_size) -> i32` in WASI core modules and exported via `encode_export_section_ex`.
- **Instantiable Component Binary (`wrap_core_as_component`)**:
  1. Validates WIT world via `WitBundle::load`.
  2. Inspects the core module's type, import, and export sections (`inspect_core_module`).
  3. Emits `ComponentTypeSection` + `ComponentImportSection` (normalizing names to kebab-case per Component Model rules).
  4. Emits `ComponentAliasSection` + `CanonicalFunctionSection` (`canon lower` for each imported function).
  5. Emits `InstanceSection` (`export_items` + `instantiate` core module 0).
  6. Aliases core `run`/`main`, lifts via `canon lift`, and exports `run: func()` at the component boundary (plus `main-module` for core-extraction compatibility).
- **Verified**: `wasmtime::component::Component::from_binary` + `wasmtime::component::Linker::instantiate` + `run.call` pass in `tests/phase22_wit_canonical_abi_test.rs` and `tests/phase22_differential_parity_test.rs`.
