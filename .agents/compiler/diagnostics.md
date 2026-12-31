# Compiler Diagnostics (`src/diagnostics/`)

- Rust-style terminal gutters & JSON schema (`--diagnostic-format=json`, `schema_version: "1.0.0"`).
- Files: `model.rs`, `registry.rs` (`DIAGNOSTIC_REGISTRY`, `explain_code`, `list_diagnostics`), `source_map.rs`, `terminal.rs`, `json.rs`.
- CLI: `adesh --explain list` / `adesh --explain <CODE>`.
- Code families: `E0001–E9999` (type/move/borrow), `AD0001–AD0007` (Adesh-specific), `LNK001–LNK017` (linker), `MEM-E001`, `ASYNC-E001..E004`, `WASM-ASYNC-E001`, `WASM-NET-E001`.
