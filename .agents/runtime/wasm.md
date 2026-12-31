# WebAssembly & WASI Backend

- Implementation: `src/backends/wasm/` and `src/backends/wasm_backend/`.
- Commands: `adesh compile-wasm`, `adesh compile-wasm-js`, `adesh build --emit=wasm`, `adesh wasm inspect|validate|benchmark|report|features`.
- ABIs: `Env` (Node/browser JS loader), `WasiPreview1` (`fd_write`), `WasiPreview2`, plus experimental `--codegen=wasm-standalone` (pure numeric scalar subset).
- Gaps: OS networking, `spawn`, and `try`/`catch` fail on WASM targets with `WASM-ASYNC-E001` / `WASM-NET-E001`.
- Native-only Rust modules in `src/` must stay behind `#[cfg(not(target_arch = "wasm32"))]`.
