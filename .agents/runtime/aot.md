# AOT Compilation, ADOB & `adeshlink`

- Driver: `src/cli/build.rs` (`execute_build`), `src/backends/native/lower.rs` (default `--codegen=adesh`), `src/backends/aot/cranelift/` (`--codegen=cranelift`).
- Object format: **ADOB** (`crates/adesh-object`, `"ADOB"` magic, sections, symbols, relocations, safety/TLS metadata).
- Linker: **`adeshlink`** (`linker/`) — zero-external-dependency Rust linker emitting PE32+ (`.exe`/`.dll`), ELF64/ELF32, Mach-O 64, WASM, and embedded firmware (`.bin`/`.hex`/`.srec`).
- Runtime bridge: `src/backends/aot/runtime_bridge.rs` (`aot_*` functions, generational `AotHandleSlab` with `AOT_HANDLE_DOMAIN = 0x2000_0000_0000_0000`). Always clear `CURRENT_EXCEPTION` before and check after calls.
- Never silently fall back from `adeshlink` to `clang`/`gcc`/`lld` unless `--external-linker` is explicitly passed.
