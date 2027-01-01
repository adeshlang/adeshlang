---
name: adesh-backends-targets
description: AdeshLang execution backends (Interpreter, Adesh Native JIT, Cranelift NJIT, Native AOT, WASM/WASI, debug-only GPU), ADOB, adeshlink, and cross-compilation target tiers.
---

# AdeshLang Backends, Linker & Cross-Targets

**Authoritative sources:** `src/backends/`, `linker/`, `docs/compiler-and-runtime/backends-guide.md`, `doc_status/TARGETS.md`, `doc_status/TOOLCHAIN_CAPABILITIES.md`, `docs/toolchain/ADESH_LINKER_TOOLCHAIN.md`, `docs/architecture/OBJECT_FORMAT.md`, `docs/compiler-and-runtime/WASM_STANDALONE.md`, `doc_status/three-engine-audit/`.

## 1. Execution Backends

| Backend | Flags | Pipeline | Notes |
|---|---|---|---|
| **Interpreter** (default) | `--interpreter`, `--interp`, `--safe` | AST → HIR/eval (`src/execution/runtime_core/`) | Broadest feature coverage; only runtime with dynamic `$cImport`/`libffi`, full promises/timers, ARC introspection. |
| **Adesh Native JIT** | `--adesh-jit`, `--jit-backend=adesh` | HIR → Machine IR → `crates/adesh-codegen` → `JitLoader` (W^X) | Disk cache `.adesh_cache/jit/<hash>.ajc`; auto-selected for async/networking when `ADESH_JIT_BACKEND` is unset. |
| **Cranelift NJIT** | `--njit`, `--jit-native`, `--jit-backend=cranelift` | HIR → LIR → `cranelift-jit` | Fast native execution; no silent fallback between Adesh NJIT and Cranelift NJIT. |
| **Native AOT** (default `build`) | `adesh build`, `--aot`, `--codegen=adesh` | HIR → Machine IR → `adesh-codegen` → ADOB → `adeshlink` | Self-contained: no LLVM, GCC, or MSVC required. Optional `--codegen=cranelift` (+ explicit `--external-linker` for clang/lld). |
| **WebAssembly** | `--wasm`, `compile-wasm`, `--emit=wasm` | AST/HIR → `src/backends/wasm/` | Supports `Env` (JS loader), `WasiPreview1`, `WasiPreview2`, and experimental `--codegen=wasm-standalone`. |
| **MLIR / GPU** | `--gpu`, `@compile gpu` | VIR → MLIR text | **Debug builds only** (`#[cfg(debug_assertions)]`); falls back to interpreter if external dialect plugins are missing. |

> **Deprecated:** Legacy Bytecode VM (`--bytecode` / `--vm`) is no longer part of the primary execution matrix.

## 2. Native Toolchain: ADOB & `adeshlink`

- **ADOB (`crates/adesh-object`):** target-neutral relocatable object binary (`"ADOB"` magic), sections, symbols, relocations, safety/TLS/accelerator metadata, fat bundles.
- **`adeshlink` (`linker/`):** zero-external-dependency Rust linker emitting PE32+ (`.exe`/`.dll`), ELF64/ELF32, Mach-O 64, WASM, and embedded firmware (`.bin`/`.hex`/`.srec`).
- Inspection commands: `adesh adob inspect|validate|dump-symbols|dump-sections|dump-relocations <file.adob>`, `adesh inspect <file>`, `adesh size|symbols|sections|relocations|map <file>`.
- **No silent fallback:** `link_with_linker_driver` never silently falls back to `clang`/`gcc`/`lld` unless `--external-linker` is explicitly passed.

## 3. Target Maturity Tiers (`adesh target list`, `TARGET_MATRIX.md`)

- **Tier 1 (Execution-verified in CI):** `x86_64-unknown-linux-gnu`, `x86_64-pc-windows-msvc`, `wasm32-wasi`, `wasm32-unknown-unknown`, `i686-unknown-linux-gnu` (subset via QEMU), `i8086` DOS (subset via DOSBox-X).
- **Tier 2 (Emission/structure-tested, not run in CI):** `aarch64-unknown-linux-gnu`, `riscv64gc-unknown-linux-gnu`, `aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-musl`, `dsp56000-unknown-unknown`.
- **Tier 3 / Refused / Scaffolding:** `riscv32imac-unknown-none-elf` (refused), `i686-pc-windows-*` PE32 (refused), `arm-none-eabi` Thumb-2 (PoC), GPU/NPU/TPU (scaffolding).

Always check `CURRENT_STATE.md` and `TARGET_MATRIX.md` before stating support for a target.
