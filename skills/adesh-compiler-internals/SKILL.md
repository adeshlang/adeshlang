---
name: adesh-compiler-internals
description: Complete map of d:\Projects\AdeshLang\src, exact compiler pipeline functions, IR layers (AST/HIR/MIR/VIR/LIR/Machine IR), and critical engineering invariants.
---

# AdeshLang Compiler Internals (`src/`)

**Authoritative sources:** `src/lib.rs`, `src/main.rs`, `docs/architecture/ARCHITECTURE.md`, `docs/compiler-and-runtime/NATIVE_QUALITY_GUIDE.md`.

## 1. Repository `src/` Module Map

| Module | Responsibility | Key Files |
|---|---|---|
| `src/parsing/` | Lexer, recursive-descent parser, AST, HIR, compile-time memory safety, decorators | `lexer.rs`, `parser/core.rs`, `ast.rs`, `hir.rs`, `hir_lower.rs`, `compile_time_memory_safety/mod.rs`, `cfg_borrow/` |
| `src/frontend/` | Façade re-exporting `parsing::{ast, error, lexer, parser}` | `mod.rs` |
| `src/semantics/` | IDE/LSP `SemanticIndex` + re-exports of borrow/safety modules | `engine.rs` |
| `src/typesystem/` (`src/types/` re-export) | Static type checker, narrowing, traits (`Send`/`Sync`), vtables, layouts | `type_system/entry.rs`, `expression_inference.rs`, `statement_checking.rs`, `narrowing.rs`, `traits/mod.rs` |
| `src/ir/` | Middle-end IRs: MIR, VIR (SSA), SIMD IR, parallel loop IR | `mir/`, `vir/`, `simd/`, `parallel/` |
| `src/memory/` | RAII AST transform, runtime ARC/weak, allocators, cycle detection | `raii/mod.rs`, `arc/`, `allocators/mod.rs`, `cycle/mod.rs` |
| `src/execution/` | Interpreter, `ModuleLoader`, `abi_v2`, bytecode, builtins, VFS | `runtime_core/interpreter/`, `runtime_core/exec/`, `abi_v2.rs` |
| `src/backends/` | Native, Cranelift JIT/AOT, WASM, MLIR/GPU, LLVM, common LIR | `native/lower.rs`, `jit/native/`, `aot/cranelift/`, `aot/runtime_bridge.rs`, `wasm/`, `mlir/`, `common/lir/` |
| `src/runtime/` | Runtime ABI v1, `NanValue`, C runtime, scheduler, SIMD, runtime stdlib | `abi/`, `nanvalue.rs`, `arc.rs`, `c_runtime/adesh_runtime.c`, `scheduler/`, `stdlib_src/` |
| `src/stdlib/` | `adesh_core`, `adesh_alloc`, `adesh_std`, and 15 `.adesh` stdlib files | `mod.rs`, `integration.rs`, `*.adesh` |
| `src/diagnostics/` | Rust-style diagnostics, registry, source map, JSON/terminal renderers | `model.rs`, `registry.rs`, `terminal.rs`, `json.rs` |
| `src/testing/` | `adesh test` runner, stdout capture, `--backend-check` | `mod.rs`, `executor.rs`, `stdout_capture.rs` |
| `src/toolchain/` | CLI args/help/doctor/env/pkg/repair/install/formatter/docgen/config | `cli/help.rs`, `cli/args.rs`, `config/mod.rs`, `formatter/mod.rs`, `docgen/` |
| `src/cli/` | High-level CLI drivers (`build`, `backends`, `parsing`, `static_imports`) | `build.rs`, `backends.rs`, `parsing.rs`, `static_imports.rs`, `directives.rs` |
| `src/ecosystem/` | `adl` package manager, manifest, lockfile, resolver, tasks, project scaffolding | `cli.rs`, `manifest.rs`, `lockfile.rs`, `project.rs`, `resolver.rs` |
| `src/update/` | Native-only delta self-updater and rollback | `checker.rs`, `downloader.rs`, `installer.rs`, `rollback.rs`, `verifier.rs` |
| `src/utils/` | Clock, `FastMap`/`FastSet`, interner, `ProfilingAllocator` | `collections.rs`, `interner.rs`, `memory.rs` |

> **Unused / empty directories:** `src/core/` is empty (`pub mod core` commented out). `src/tests/` is not declared as a module in `src/lib.rs`.

## 2. Exact Compilation Pipeline

1. **Directives:** `cli::directives::detect_compile_directive` (`@compile aot|wasm|gpu`).
2. **Lexing:** `parsing::lexer::Lexer::new(...).tokenize()` → `Vec<Token>`.
3. **Parsing:** `parsing::parser::Parser::new(...).parse_program()` → `Vec<Stmt>`.
4. **Embedded check (optional):** `cli::validation::ensure_embedded_no_heap`.
5. **Compile-time decorators:** `parsing::decorator_compile::execute_compile_time_phases`.
6. **RAII transform:** `memory::raii::transform_ast_with_raii` (**skipped by Native JIT**).
7. **HIR lowering:** `parsing::hir_lower::ast_to_hir(&ast, true)` → `HirModule`.
8. **Mandatory memory-safety gate:** `parsing::compile_time_memory_safety::check_memory_safety_compile_time_in(&hir, file)`.
9. **Static type checking:** `typesystem::type_system::entry::{check_ast, check_module, check_module_in}`.
10. **Static import linking (JIT/AOT/WASM):** `cli::static_imports::link_ast`.
11. **Backend lowering:**
    - Adesh NJIT / Native AOT (`--codegen=adesh`): `HirModule` → `NativeModule` (`src/backends/native/lower.rs`) → `crates/adesh-codegen` → ADOB / `adeshlink` or W^X `JitLoader`.
    - Cranelift NJIT / AOT: `HirModule` → `LirModule` (`backends::common::lir::lower::hir_to_lir`), or optional `ADESH_USE_VIR=1` via `MirModule` → `VirModule` → `VirToLirBridge`.

## 3. Critical Engineering Invariants (Read Before Editing `src/`)

1. **`unified_safety_pass.rs` is dead code** — not wired into any compile path. Edit `src/parsing/compile_time_memory_safety/` instead.
2. **RAII transform asymmetry** — AOT/WASM must compile the RAII-transformed AST; **Native JIT deliberately skips it** because its handle slab owns lifecycle.
3. **No silent fallback** — do not silently fall back between Adesh NJIT and Cranelift NJIT, or between `adeshlink` and `clang`/`gcc`/`lld`.
4. **Large worker stacks** — recursive interpreter evaluation requires explicit large stack sizes (`64 MiB` in `src/testing/mod.rs`).
5. **Global allocator placement** — `#[global_allocator]` lives ONLY in binary crates (`src/main.rs`, `src/bin/adl.rs`), never in `src/lib.rs`.
6. **WASM editor guards** — gate native-only modules behind `#[cfg(not(target_arch = "wasm32"))]`.
7. **GPU backend is debug-only** — gated behind `#[cfg(debug_assertions)]`.
8. **Validation rule (`AGENTS.md`)** — use **debug builds only** (`cargo build`, `cargo test`) during development. Never run `--release` unless explicitly asked. Follow Part 2 of `docs/compiler-and-runtime/NATIVE_QUALITY_GUIDE.md` for compiler/runtime/linker changes.
