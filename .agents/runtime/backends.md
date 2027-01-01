# Execution Backends & Target Tiers

Authoritative sources: `src/backends/`, `TARGET_MATRIX.md`, `CURRENT_STATE.md`, `doc_status/TARGETS.md`, `doc_status/three-engine-audit/`.

- **Interpreter (default):** `--interpreter`, `--interp`, `--safe` (`src/execution/runtime_core/`). Broadest coverage; only runtime with dynamic `$cImport`/`libffi`, full promises/timers, ARC introspection.
- **Adesh Native JIT:** `--adesh-jit`, `--jit-backend=adesh` (`src/backends/jit/native/`, `src/backends/native/lower.rs`). HIR → Machine IR → W^X `JitLoader`. Disk cache `.adesh_cache/jit/<hash>.ajc`.
- **Cranelift NJIT:** `--njit`, `--jit-native`, `--jit-backend=cranelift`. HIR → LIR → `cranelift-jit`.
- **Native AOT (default `build`):** `--codegen=adesh` → ADOB → `adeshlink`. Zero external LLVM/GCC/MSVC required. Optional `--codegen=cranelift` (+ explicit `--external-linker` for clang/lld).
- **WASM / WASI:** `--wasm`, `compile-wasm`, `--emit=wasm` (`src/backends/wasm/`). `Env`, `WasiPreview1`, `WasiPreview2`, experimental `--codegen=wasm-standalone`.
- **MLIR / GPU:** `--gpu` (**debug builds only**, `#[cfg(debug_assertions)]`).
- **Deprecated:** legacy Bytecode VM (`--bytecode` / `--vm`).

Target tiers (`adesh target list`):
- **Tier 1 (CI execution-verified):** `x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, `wasm32-wasi`, `wasm32-unknown-unknown`, `i686-unknown-linux-gnu` (subset/QEMU), `i8086` DOS (subset/DOSBox-X).
- **Tier 2 (emission/structure-tested):** `aarch64-unknown-linux-gnu`, `riscv64gc-unknown-linux-gnu`, `aarch64`/`x86_64-apple-darwin`, `x86_64-unknown-linux-musl`, `dsp56000-unknown-unknown`.
- **Tier 3 / Refused:** `riscv32imac-unknown-none-elf`, `i686-pc-windows-*` PE32, `arm-none-eabi` PoC, GPU/NPU/TPU scaffolding.
