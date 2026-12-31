# AdeshLang Agent Skills Index (`SKILLS.md`)

This directory is the official, toolchain-bundled **Agent Skills** knowledge base for **AdeshLang 0.3.0**. It is designed to give any AI coding agent immediate, accurate, compiler-grounded mastery over writing AdeshLang programs, using the standard library and toolchain, and developing inside the AdeshLang compiler, runtime, and linker repository.

> **Source of Truth:** Compiler diagnostics from the real `adesh` toolchain (`adesh check <file>`, `adesh run <file>`, `adesh test`) always take precedence over documentation. Distinguish **implemented**, **experimental**, and **planned** behavior before claiming support.

---

## Skills Catalog

| Skill | File | Use When |
|---|---|---|
| **Language Syntax & Traps** | [adesh-language-syntax/SKILL.md](./adesh-language-syntax/SKILL.md) | Writing or reviewing `.adesh` code, exact keywords, literals, operators, template strings, `type` aliases, syntax differences from Rust/TS/Python. |
| **Types, OOP, `extend` & Generics** | [adesh-types-oop-generics/SKILL.md](./adesh-types-oop-generics/SKILL.md) | Defining `struct`, `enum`, `class`, `interface`, `implements`, `extend ... on ...`, generics, `Option`/`Result`, `match`, and error handling. |
| **Memory Safety & Ownership** | [adesh-memory-safety/SKILL.md](./adesh-memory-safety/SKILL.md) | Reasoning about moves, auto-inferred borrows, NLL, `share`/`strong`/`weak` ARC, `region` arenas, `defer`, `unsafe`, and `--embedded`. |
| **Async & Concurrency** | [adesh-async-concurrency/SKILL.md](./adesh-async-concurrency/SKILL.md) | Writing `async`/`await`, `Promise`, timers, `spawn`, `std:async`, `std:sync`, `std:channel`, and `Parallel`. |
| **Standard Library & Networking** | [adesh-stdlib-networking/SKILL.md](./adesh-stdlib-networking/SKILL.md) | Using the 15 `src/stdlib/*.adesh` modules, prelude (`JSON`, `std.*` bit ops), and Phase 21 `std:net`/`dns`/`tls`/`http`/`websocket`/`atp`. |
| **FFI & Unsafe Systems** | [adesh-ffi-unsafe/SKILL.md](./adesh-ffi-unsafe/SKILL.md) | Calling C/Rust via `extern "C"`, `$cImport`, manual `alloc`/`free`, raw pointers, AOT `.o`/`.h` headers, and Runtime ABI. |
| **Testing & Diagnostics** | [adesh-testing-debugging/SKILL.md](./adesh-testing-debugging/SKILL.md) | Running `adesh test`, writing `test fn` / `test <suite>`, `--backend-check`, `adesh check`, `--explain`, error codes (`E*`/`AD*`/`LNK*`), and `adesh monitor`. |
| **Backends & Cross-Targets** | [adesh-backends-targets/SKILL.md](./adesh-backends-targets/SKILL.md) | Choosing or debugging Interpreter, Adesh Native JIT, Cranelift NJIT, Native AOT (`adesh-codegen`/`adeshlink`/ADOB), WASM/WASI, GPU (debug-only), and target tiers 1–3. |
| **Compiler Internals (`src/`)** | [adesh-compiler-internals/SKILL.md](./adesh-compiler-internals/SKILL.md) | Modifying the AdeshLang repository: lexer, parser, AST/HIR/MIR/VIR/LIR/Machine IR, type checker, borrow checker, runtime bridge, and critical invariants. |
| **ADL & Toolchain CLI** | [adesh-adl-toolchain/SKILL.md](./adesh-adl-toolchain/SKILL.md) | Using `adesh` CLI, `adl` package manager, `adesh.adl` block DSL manifest, `adesh.lock.adl`, formatting, docgen, `adesh toolchain`, and optional `adesh ai`. |

---

## Fast Start Cheat Sheet (Top 10 Facts for Any Agent)

1. **Normal functions use `: ReturnType`; `extern "C"` uses `-> ReturnType`.**
   - `fn add(a: i64, b: i64): i64 { return a + b; }`
   - `extern "C" fn strlen(s: ptr<u8>) -> usize;`
2. **No `mut` keyword and no `&mut` syntax.** `let` is mutable by default; `const` is immutable. Borrowing uses `&x` and exclusive access is auto-inferred by the compiler.
3. **No `trait` keyword in surface syntax.** Use `interface` / `implements` and `extend [Name] on Type` (or `extend Interface for Type`).
4. **Generic parameters are bare identifiers only (`<T, U>`).** Bounds like `<T: Ord>` are rejected by the parser (`src/parsing/parser/functions.rs`).
5. **Inclusive ranges use `...` (three dots), NOT `..=`.** `1..5` is exclusive; `1...5` is inclusive.
6. **Template interpolation requires backticks and `${expr}`.** `` `Hello ${name}, score=${score:.1f}` ``.
7. **`adesh.adl` is a block DSL, NOT TOML/JSON.** `project { name = "app" version = 0.1.0 }`.
8. **Zero-GC deterministic ownership.** Moves, borrows, reverse-order drop, explicit ARC (`share`/`strong`/`weak`), scoped `region` arenas, and `defer`.
9. **Validate with debug builds & real diagnostics.** Always run `adesh check <file>` or `adesh test`. In repo development, follow `AGENTS.md`: **never launch release builds** unless explicitly requested.
10. **Mandatory memory-safety gate** is `src/parsing/compile_time_memory_safety/mod.rs` (`check_memory_safety_compile_time_in`). `src/parsing/unified_safety_pass.rs` is NOT wired into any compile path.

---

## Toolchain & Knowledge Locations

- **Bundled skills:** `<ADESH_HOME>/skills/SKILLS.md` (view path via `adesh skills` or `adesh help skills`)
- **Bundled ADI knowledge tree:** `<ADESH_HOME>/.agents/AGENTS.md`
- **Official CLI help:** `adesh --help`, `adesh help language`, `adesh help skills`, `adesh --explain list`
- **Repository ground truth:** `src/` (implementation), `examples/` (75 category folders), `docs/` (guides & phase reports), `CURRENT_STATE.md`, `TARGET_MATRIX.md`
