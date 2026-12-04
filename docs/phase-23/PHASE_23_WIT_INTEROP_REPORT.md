# Phase 23 — WIT & Component Model Interoperability Report

**Date:** 2026-12-04  

## Standard WASI 0.2.0 WIT Coverage (`src/backends/wasm/wit/wasi/world.wit`)

`wit-parser` parses and resolves the full WASI 0.2.0 multi-package definition containing:
- `wasi:io@0.2.0` (`error`, `poll`, `streams`)
- `wasi:clocks@0.2.0` (`wall-clock`, `monotonic-clock`)
- `wasi:random@0.2.0` (`random`)
- `wasi:cli@0.2.0` (`environment`, `exit`, `stdin`, `stdout`, `stderr`, `run`)
- `wasi:filesystem@0.2.0` (`types`, `preopens`)
- `wasi:sockets@0.2.0` (`tcp`, `udp`)
- `wasi:http@0.2.0` (`types`, `outgoing-handler`, `incoming-handler`)
- `adesh:wasi-platform@0.2.0` (`world adesh-wasi-p2`)

## Genuine Two-Component Interoperability (`tests/phase23_component_interop_test.rs`)

- **`official_wasi_0_2_wit_packages_parse_and_resolve`**: Parses and resolves `world.wit` and verifies all 7 WASI 0.2.0 package namespaces.
- **`two_independent_components_interoperate_via_wasmtime_linker`**: Compiles an AdeshLang program (`adesh build --target wasm32-wasi-preview2`) into a Component and links it alongside an independently encoded external `wasm-encoder` Component inside `wasmtime::component::Linker`, exchanging host-bridged calls and verifying `wasi:cli/run`.
- **`lifted_component_export_with_s32_executes_via_linker`**: Exercises `wrap_core_as_component_with_exports` lifting custom typed core exports (`mul(s32, s32) -> s32`) into a valid Component instantiated via `wasmtime::component::Linker`.
- **`canonical_abi_complex_types_and_resources`**: Verifies Canonical ABI layout, alignment, UTF-8 linear-memory roundtrips, and `ResourceTable` allocation/drop lifecycle.
