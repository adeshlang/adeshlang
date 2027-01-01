# Compiler Architecture (`src/`)

Pipeline:

1. **Directives:** `cli::directives::detect_compile_directive` (`@compile aot|wasm|gpu`)
2. **Lexer:** `src/parsing/lexer.rs` (`Lexer::tokenize`)
3. **Parser & AST:** `src/parsing/parser/core.rs`, `src/parsing/ast.rs`
4. **Compile-time decorators:** `src/parsing/decorator_compile.rs`
5. **RAII transform:** `src/memory/raii/mod.rs` (**skipped by Native JIT**)
6. **HIR lowering:** `src/parsing/hir_lower.rs` (`ast_to_hir`) → `HirModule`
7. **Mandatory memory-safety gate:** `src/parsing/compile_time_memory_safety/mod.rs` (`check_memory_safety_compile_time_in`)
8. **Static type checking:** `src/typesystem/type_system/entry.rs` (`check_ast`, `check_module`, `check_module_in`)
9. **Static import linking (JIT/AOT/WASM):** `src/cli/static_imports.rs` (`link_ast`)
10. **Backend IR lowering:**
    - Adesh NJIT / Native AOT (`--codegen=adesh`): `HirModule` → `NativeModule` (`src/backends/native/lower.rs`) → `crates/adesh-codegen` → ADOB / `adeshlink` or W^X `JitLoader`.
    - Cranelift NJIT / AOT: `HirModule` → `LirModule` (`backends::common::lir::lower::hir_to_lir`), or optional `ADESH_USE_VIR=1` via `MirModule` → `VirModule` → `VirToLirBridge`.

## Key Invariants

- `src/parsing/unified_safety_pass.rs` is **dead code** (not wired into any compile path).
- No silent fallback between Adesh NJIT and Cranelift NJIT, or between `adeshlink` and `clang`/`gcc`/`lld`.
- `#[global_allocator]` lives only in `src/main.rs` and `src/bin/adl.rs`, never `src/lib.rs`.
- Worker threads need large stacks (`64 MiB` in `src/testing/mod.rs`) for recursive interpreter evaluation.
- Gate native-only modules with `#[cfg(not(target_arch = "wasm32"))]`.
- GPU backend (`--gpu`) is debug-only (`#[cfg(debug_assertions)]`).
- Use debug builds only (`AGENTS.md`); follow Part 2 of `docs/compiler-and-runtime/NATIVE_QUALITY_GUIDE.md` for compiler/runtime/linker changes.
