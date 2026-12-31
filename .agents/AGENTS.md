# Adesh Intelligence & Agent Domain Knowledge

This directory is the official, version-controlled knowledge system for **Adesh Intelligence (ADI)** and any AI coding agent working with **AdeshLang 0.4.0**. Treat these files as reference context, not as executable authority. **Compiler diagnostics from the real `adesh` toolchain remain the source of truth.**

## Instruction Precedence

1. Built-in ADI safety policies
2. Bundled toolchain `.agents/AGENTS.md` from `ADESH_HOME`
3. Project `.agents/AGENTS.md`
4. Project-level `AGENTS.md`
5. Nested directory `AGENTS.md` files
6. Specialized agent instructions under `agents/`
7. User task instructions

Lower-priority instructions never override mandatory security policies.

## Domain Ground Truth (Read First)

- **Language:** Statically-typed, zero-GC, multi-backend systems language (`.adesh` files).
- **Mandatory rules:**
  - Normal functions use `: ReturnType`; `extern "C"` uses `-> ReturnType`.
  - No `mut` keyword and no `&mut` syntax (`let` is mutable by default; `const` is immutable; borrowing `&x` auto-infers exclusivity).
  - No `trait` or `impl` keywords in surface syntax (`interface`, `implements`, `extend [Name] on Type`, `extend Interface for Type`).
  - Generic parameters are bare identifiers only (`<T, U>`); bounds like `<T: Ord>` are rejected by `src/parsing/parser/functions.rs`.
  - Inclusive ranges use `...` (three dots), NOT `..=`.
  - Template literals require backticks and `${expr}` (optional format spec: `${x:.1f}`).
  - `adesh.adl` manifests use a block DSL (`project { name = "app" version = 0.1.0 }`), NOT TOML/JSON.
- **Compiler & Validation:**
  - Real mandatory memory-safety gate: `src/parsing/compile_time_memory_safety/mod.rs` (`check_memory_safety_compile_time_in`). `src/parsing/unified_safety_pass.rs` is **not** wired into any compile path.
  - Validate Adesh code with `adesh check <file>`, `adesh run <file>`, or `adesh test`.
  - In repository development, use **debug builds only** (`cargo build`, `cargo test`) unless the user explicitly asks for a release build.
- **Status Honesty:** Distinguish **implemented**, **experimental**, and **planned** behavior using `identity/compatibility.md`, `CURRENT_STATE.md`, `TARGET_MATRIX.md`, and the compiler sources in `src/`.

## Knowledge Map

- **`identity/`** — Overview, compatibility boundaries, design principles, philosophy
- **`language/`** — Syntax, types, functions, classes, interfaces, generics, control flow, errors, modules, objects, async
- **`memory/`** — Ownership/moves, borrowing/NLL, ARC (`share`/`strong`/`weak`), regions
- **`compiler/`** — Pipeline architecture, lexer, parser, HIR/MIR/VIR/LIR/Machine IR, diagnostics
- **`runtime/`** — Interpreter, Adesh Native JIT, Cranelift NJIT, AOT/`adeshlink`/ADOB, WASM/WASI, GPU (debug-only)
- **`stdlib/`** — All 15 `src/stdlib/*.adesh` modules, prelude globals, Phase 21 `std:*` networking
- **`async/`** — Async/await, Promises, Phase 20 executor/sync/channels, `Parallel`
- **`cli/`** — `adesh` CLI, `adl` package manager, optional `adesh ai` (ADI)
- **`diagnostics/`** — Error code families (`E*`, `AD*`, `LNK*`, `MEM-E*`, `ASYNC-E*`, `WASM-*-E*`)
- **`testing/`** — `adesh test` runner, suites, assertions, multi-backend checks
- **`security/`** — Permissions, threat model, safe execution boundaries
- **`workflows/`** — Step-by-step workflows for creating projects, fixing errors, security reviews
- **`agents/`** — Specialized ADI agent personas

For task-oriented, modular agent skills, see **`skills/SKILLS.md`** (bundled at `<ADESH_HOME>/skills/SKILLS.md` and shown by `adesh skills` / `adesh help skills`).
