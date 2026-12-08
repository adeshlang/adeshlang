# Three-Engine Execution Architecture Audit

**Status:** Source-verified initial audit  
**Scope:** Interpreter, Cranelift Native JIT, Adesh Native JIT  
**Method:** Direct inspection of Rust sources under `/agent/repos/adeshlang`. Claims below mark **Verified** (seen in code paths) vs **Inferred** (reasonable from comments/structure but not exhaustively traced).

---

## 1. Executive summary

AdeshLang does **not** have three equal, peer-selected “engines” at the CLI enum level. There is one `ExecutionBackend` enum; **Native JIT** (`NativeJit` / `njit`) is a single backend that **internally forks** into Cranelift vs Adesh based on environment/heuristics. The third engine users care about—**Interpreter**—is the default `ExecutionBackend::Interpreter`. A separate **`--backend=jit`** path is a **LIR interpreter** (directory name `cranelift/` notwithstanding) and must not be confused with Cranelift Native JIT.

| Engine (user-facing) | CLI selectors | Actual driver | Machine code? |
|---|---|---|---|
| Interpreter | default; `--interpreter` / `--interp`; `--backend=interpreter` | `execution/runtime_core` `Interpreter` | No |
| Cranelift Native JIT | `--njit` / `--native-jit` / `--jit-native` / `--backend=njit` **without** Adesh selection | `backends/jit/native` → `NativeJitCompiler` (cranelift-jit) | Yes (host ISA via Cranelift) |
| Adesh Native JIT | `--njit` + `--jit-backend=adesh` (or auto) | `backends/jit/native` → `native::lower` → `adesh_codegen::jit::JitLoader` | Yes (in-house encode + W^X) |

**Critical fallback finding (Verified, then hardened in this campaign):** There is **no** failure fallback from Adesh Native JIT → Cranelift, and **no** failure fallback from Native JIT → Interpreter.

**Historical issue (fixed):** `has_native_async` used to force Adesh even when `--jit-backend=cranelift` was set. Selection now treats an explicit `ADESH_JIT_BACKEND` / `--jit-backend=` value as authoritative: `cranelift` stays on Cranelift, `adesh` stays on Adesh, unknown values error. Async/import auto-routing applies **only** when no engine was pinned. CLI also exposes `--adesh-njit` / `ExecutionBackend::AdeshNativeJit` so the in-house engine is independently selectable in `adesh test --runtimes=…`. Unknown `--runtimes=` tokens now fail the CLI instead of being ignored.

---

## 2. CLI / config selectors (Verified)

### 2.1 `ExecutionBackend` (`src/toolchain/config/mod.rs`)

```rust
pub enum ExecutionBackend {
    Interpreter,   // #[default]
    Jit,           // LIR JIT (NOT Cranelift Native JIT)
    NativeJit,     // Cranelift *or* Adesh, decided later
    Mixed,         // LIR JIT then Interpreter on error
    Safe,          // Interpreter path
    AdaptiveJit,
    TieredJit,
    Aot,
    Wasm,
    #[cfg(debug_assertions)] Gpu,
}
```

`from_str` mappings (Verified):

| Tokens | Variant |
|---|---|
| `interpreter`, `interp` | `Interpreter` |
| `jit` | `Jit` |
| `native-jit`, `jit-native`, `njit` | `NativeJit` |
| `mixed`, `hybrid` | `Mixed` |
| `safe` | `Safe` |
| `adaptive`, `adaptive-jit`, `ajit` | `AdaptiveJit` |
| `tiered`, `tiered-jit`, `tjit` | `TieredJit` |
| `aot`, `native` | `Aot` |
| `wasm` | `Wasm` |
| `gpu`, `mlir-gpu` (debug) | `Gpu` |

Default `RuntimeConfig.backend` is **`Interpreter`**.

### 2.2 Flag wiring (`src/toolchain/cli/args.rs`, `src/cli/backends.rs`, `src/main.rs`)

| Intent | Flags |
|---|---|
| Interpreter | `--interpreter` / `--interp`; or no backend flag |
| LIR JIT | `--jit`; `--backend=jit` |
| Native JIT (umbrella) | `--njit` / `--native-jit` / `--jit-native`; `--backend=njit` / `native-jit` / `jit-native` |
| Select Adesh vs Cranelift **inside** Native JIT | `--jit-backend=adesh` or `--jit-backend=cranelift` (stores `config.native_jit_engine`) |
| Mixed | `--mixed` / `--hybrid` |
| AOT run | `--aot` / `--aot-native` / `--compile`; `--backend=aot` / `native` |
| AOT build codegen | `adesh build` defaults `codegen_backend = "adesh"`; `--codegen=cranelift` optional |

**How `--jit-backend` reaches the driver (Verified):**

1. Args parser sets `RuntimeConfig.native_jit_engine: Option<String>` (no enum validation of the string value at parse time beyond help text).
2. `run_with_native_jit` (`src/cli/backends.rs`) does `std::env::set_var("ADESH_JIT_BACKEND", engine)` when that option is `Some`.
3. `native_jit_run_with_stats_with_opt_level` (`src/backends/jit/native/mod.rs`) reads `ADESH_JIT_BACKEND`.

**Exact Adesh selection predicate (Verified after hardening):**

```text
match ADESH_JIT_BACKEND (normalized):
  "adesh" | "1" | "adesh-jit" | "adesh-njit"     → Adesh
  "cranelift" | "0" | "cranelift-jit" | ...      → Cranelift
  other set value                                → hard error
  unset                                          → Adesh iff async/stdlib-import heuristic,
                                                   else Cranelift
```

The async/import heuristic (`has_native_async`) fires only when no engine was pinned: any HIR `async fn`, or imports matching `std:async` / `std:sync` / `std:channel` / `std:net` / `std:crypto` / `std:http` / `std:websocket` / `std:url` / `std:atp` (and bare `net`/`dns`/`tls`/`http`/`websocket`/`url`/`atp`).

---

## 3. Engine 1 — Interpreter

### 3.1 Actual architecture (Verified)

- **CLI entry:** `src/main.rs` → `cli_impl::run_with_interpreter` (`src/cli/backends.rs`).
- **Core runtime:** `src/execution/runtime_core/interpreter_core.rs` — `Interpreter`, `run_module` / `run_module_ast`.
- **Supporting:** `ModuleLoader`, program args via `execution::runtime::set_program_args`, type/ownership gates via `ensure_type_check` / `cli::parsing`.
- **`src/backends/interpreter_backend/`** is a **different** component: `InterpreterEngine` executes VIR `InterpreterOp`s. It is **not** the CLI `--interpreter` path. (Verified by `engine.rs` + CLI dispatch.)

### 3.2 Pipeline

```text
Source
  → Lexer / Parser (AST)
  → type + ownership/memory-safety gates
  → Interpreter::run_module_ast (or run_module)
  → recursive AST evaluation + ModuleLoader imports
  → optional event loop until idle
```

### 3.3 Runtime dependencies

- In-process Rust runtime value model (`parsing::ast::Value` / runtime Value).
- Stdlib / module resolution through interpreter `ModuleLoader`.
- No `adesh-codegen`, `adesh-object`, or linker involvement.

### 3.4 Tests / `--runtimes`

Interpreter is in `all_execution_backends()` and is the default single-backend test path when `--runtimes` / `--backend-check` are absent.

---

## 4. Engine 2 — Cranelift Native JIT (`--backend=njit` default codegen)

### 4.1 Actual architecture (Verified)

Driver: `src/backends/jit/native/mod.rs` → Cranelift branch after `use_adesh_jit == false`.

Pipeline:

```text
Source
  → Lexer / Parser → decorator compile-time phases
  → AST → HIR (ast_to_hir)
  → compile-time memory safety
  → static_imports::link_ast → HIR again
  → [optional] HIR → MIR → VIR → LIR   if ADESH_USE_VIR=1/true
  → [default]  HIR → LIR               via backends::lir_lower::hir_to_lir
  → NativeJitCompiler::compile_module  (src/backends/jit/native/compiler.rs, cranelift-jit)
  → NativeJitContext                   (context.rs, wraps JITModule FuncIds)
  → execute_native_jit_with_timing     (runtime.rs) — call main / wrappers as extern "C"
  → pending CURRENT_EXCEPTION check
```

### 4.2 Key files

| Role | Path |
|---|---|
| Driver / fork | `src/backends/jit/native/mod.rs` |
| Cranelift lowering | `src/backends/jit/native/compiler.rs` (~5.9k lines) |
| JIT module context | `src/backends/jit/native/context.rs` |
| Entry invoke | `src/backends/jit/native/runtime.rs` |
| Host bridges (also used by Cranelift path) | `src/backends/jit/native/runtime_bridge.rs` |
| Shared LIR | `src/backends/common/lir/` |
| Shared AOT Cranelift helpers reused | `src/backends/aot/cranelift_impl/` |

### 4.3 Runtime dependencies

- Crates: `cranelift`, `cranelift-jit`, `cranelift-module`, `cranelift-native`, `cranelift-codegen`, `cranelift-frontend`.
- Host ISA selected via `cranelift_native::builder()` (Verified in `compiler.rs`).
- Runtime builtins / heap / exception TLS shared with other backends under `backends/common`.

### 4.4 Important distinction: LIR JIT vs Cranelift Native JIT (Verified)

| | `--backend=jit` (`ExecutionBackend::Jit`) | `--backend=njit` Cranelift path |
|---|---|---|
| Entry | `run_with_jit` → `jit_run_with_stats_and_config` | `run_with_native_jit` → `native_jit_run_*` |
| Code | `src/backends/jit/cranelift/` | `src/backends/jit/native/compiler.rs` |
| Mechanism | `JitContext` stores `LirFunction` and **`execute_function` interprets LIR** | Compiles LIR to native via **cranelift-jit** and calls function pointers |
| Despite directory name | Folder is named `cranelift/` but is an **interpreter-style LIR JIT** (comment at ~1884 in `mod.rs`) | True Cranelift machine-code JIT |

Module docs on `native/mod.rs` explicitly contrast with “the existing JIT backend which interprets LIR.”

---

## 5. Engine 3 — Adesh Native JIT (`--backend=njit --jit-backend=adesh`)

### 5.1 Actual architecture (Verified)

Driver: same `native_jit_run_*`, then `execute_with_adesh_native_jit` / `execute_hir_with_adesh_native_jit_result`.

Pipeline:

```text
HIR (already built by shared front of native_jit_run_*)
  → TargetDescriptor::from_triple( hard-coded x86_64 OS triple )
  → backends::native::lower::lower_hir_module_for_jit(hir, target)
       → NativeModule (Machine IR, enable_native_unwind = false)
  → MachineIRVerifier::verify per function
  → StandardHostSymbolResolver (src/backends/jit/native/resolver.rs)
  → JitLoader::new(target, resolver)[.with_opt_level(...)]
       (re-export of adesh_codegen::jit::JitLoader)
  → load_module:
       create_backend → lower_module (opt + register alloc)
       → generate_function_with_relocations
       → RW map → relocate → seal RX (W^X)
  → LoadedJitModule::get_function("main" | "entry") as extern "C" fn() -> i64
  → call
```

### 5.2 Key crates / dirs

| Stage | Location |
|---|---|
| HIR → Machine IR | `src/backends/native/lower.rs` (`lower_hir_module_for_jit`) |
| VIR→MIR optional path for native | `src/backends/native/vir_lower.rs` (AOT/other; JIT path uses HIR lower) |
| Machine IR types | `crates/adesh-codegen/src/machine_ir/` |
| Opt pipeline | `crates/adesh-codegen/src/opt/` |
| Register allocation | `crates/adesh-codegen/src/register_alloc/` |
| Target encode (x86_64, …) | `crates/adesh-codegen/src/targets/` |
| In-memory JIT loader | `crates/adesh-codegen/src/jit.rs` |
| Thin re-export | `src/backends/jit/native/loader.rs` |
| Host symbols | `src/backends/jit/native/resolver.rs` (implements both local trait and `adesh_codegen::jit::HostSymbolResolver`) |
| Target / ADOB types | `crates/adesh-object/` |
| Runtime C ABI helpers | `crates/adesh-runtime/`, AOT bridges under `src/backends/aot/runtime_bridge` |

### 5.3 AOT relationship (Verified)

- `adesh run --backend=aot` / `run_with_aot` sets `build_config.codegen_backend = "adesh"` and calls `cli::build::execute_build`, then runs the produced binary.
- AOT adesh path: HIR → `lower_hir_module_with_base` (**unwind enabled**) → `CodegenBackend::emit_object` / ADOB → **adeshlink** (`linker/`).
- AOT can also use `--codegen=cranelift` (external/object + optional `--external-linker`).
- **NJIT Adesh and AOT Adesh share** Machine IR lowering family and `adesh-codegen` backends, but JIT uses `JitLoader` (in-process W^X) while AOT uses object emission + linker. JIT lower deliberately disables native DWARF unwind (`enable_native_unwind: false`).

### 5.4 Hard-coded host triple (Verified weakness)

`execute_hir_with_adesh_native_jit_result` picks one of:

- `x86_64-pc-windows-msvc`
- `x86_64-apple-darwin`
- `x86_64-unknown-linux-gnu`

via `cfg!(target_os=...)`, **not** `TargetDescriptor::host()` and **not** the process architecture. On aarch64 hosts this is a real correctness risk (Verified hardcoding; host-arch behavior not exercised in this audit run).

---

## 6. Execution-path map (file references)

```text
adesh run FILE
  src/main.rs  (match ExecutionBackend)
    │
    ├─ Interpreter / Safe
    │    src/cli/backends.rs::run_with_interpreter
    │    src/execution/runtime_core/interpreter_core.rs::Interpreter
    │
    ├─ Jit  (LIR interpreter — NOT njit)
    │    src/cli/backends.rs::run_with_jit
    │    src/backends/jit/cranelift/cranelift_impl/api.rs::jit_run_with_stats_and_config
    │    src/backends/jit/cranelift/mod.rs::JitContext::execute_function
    │
    ├─ NativeJit
    │    src/cli/backends.rs::run_with_native_jit
    │         sets ADESH_JIT_BACKEND from --jit-backend
    │         maps -O* → adesh_codegen::opt::OptLevel (Adesh path only)
    │    src/backends/jit/native/mod.rs::native_jit_run_with_stats_with_opt_level
    │         │
    │         ├─ [Adesh] execute_hir_with_adesh_native_jit_result
    │         │     src/backends/native/lower.rs::lower_hir_module_for_jit
    │         │     crates/adesh-codegen/src/jit.rs::JitLoader::load_module
    │         │
    │         └─ [Cranelift] NativeJitCompiler::compile_module
    │               src/backends/jit/native/compiler.rs
    │               src/backends/jit/native/runtime.rs::execute_native_jit_with_timing
    │
    ├─ Mixed
    │    try run_with_jit; on Err → run_with_interpreter
    │    (verbose eprintln only if --verbose)
    │
    ├─ Aot
    │    run_with_aot → execute_build(codegen_backend="adesh") → spawn binary
    │
    └─ Wasm / Adaptive / Tiered / Gpu …
```

---

## 7. Shared vs backend-specific components

### Shared (front-end / gates)

- Lexer, Parser, AST, decorator compile-time phases.
- HIR lowering (`parsing::hir_lower`), type check, ownership / compile-time memory safety.
- CLI `ensure_type_check`, program args.
- Many builtins / heap helpers under `src/backends/common/`.

### Shared between Cranelift NJIT and LIR JIT

- LIR IR and `hir_to_lir` (when VIR not forced).
- Some runtime value / exception conventions (`CURRENT_EXCEPTION`).

### Shared between Adesh NJIT and Adesh AOT

- `src/backends/native/lower.rs` (JIT vs AOT differ by `enable_native_unwind` and import base-dir handling).
- `adesh-codegen` Machine IR, opt, register alloc, target encoders.
- `adesh-object` target descriptors / relocations / ADOB (AOT emits objects; JIT relocates in memory).
- Large host symbol / AOT runtime bridge surface (`resolver.rs`, `aot::runtime_bridge`, `adesh-runtime`).

### Cranelift-NJIT-specific

- `NativeJitCompiler`, `NativeJitContext`, cranelift-jit module lifecycle.
- LIR→Cranelift IR lowering (~compiler.rs).

### Adesh-NJIT-specific

- `JitLoader` / `JitMemoryBlock` W^X path.
- `lower_hir_module_for_jit`.
- Direct HIR→Machine IR (skips LIR).

### Interpreter-specific

- `Interpreter` AST walker, `ModuleLoader`, event loop.
- Test harness multi-backend dispatch still often goes through interpreter-shaped executors.

### Linker (`linker/`)

- Used by **AOT / build**, not by in-process NJIT (Verified: NJIT never invokes adeshlink).

---

## 8. Fallback behavior (critical)

| Scenario | Behavior | Silent? | Verified |
|---|---|---|---|
| Adesh NJIT compile/load/exec failure | Error returned to CLI (`Native JIT error: …`) | N/A — no fallback | Yes |
| Cranelift NJIT failure | Error returned | N/A — no fallback to Interpreter/Adesh | Yes |
| Explicit `--jit-backend=cranelift` + async/stdlib imports | Stays **Cranelift** (heuristic disabled when pinned) | Loud if unsupported | Yes (hardened) |
| No `--jit-backend` + async/stdlib imports under `--njit` | Auto-route to **Adesh** (compatibility only) | Silent auto-route | Yes |
| `ADESH_JIT_BACKEND=1` / `adesh` | Force Adesh | Documented alias | Yes |
| Unknown `--jit-backend` | Hard CLI error | Loud | Yes (hardened) |
| `--mixed` | LIR JIT → Interpreter on error | Quiet unless `--verbose` | Yes |
| GPU pipeline failure | Interpreter fallback (`run_interpreter_fallback`) | Printed when not quiet | Yes (out of three-engine scope) |
| Adesh → Cranelift on error | **Does not exist** | — | Yes |
| Cranelift → Adesh on error | **Does not exist** | — | Yes |
| `--runtimes` unknown name | Hard CLI error (refuses to continue) | Loud | Yes (hardened) |
| AOT unknown `--codegen` | Hard error (no silent Cranelift fallthrough) | Loud | Yes (`build.rs`) |

**Import note (Verified):** `load_import_exports` in `cli/backends.rs` uses the **Interpreter** to evaluate imported modules for some native runtimes. The NJIT driver itself uses `static_imports::link_ast` for the main module path; residual interpreter coupling for other native helpers still exists in the CLI layer.

---

## 9. Testing: `--runtimes` and gaps

### 9.1 How `--runtimes` works (Verified; hardened)

- Parsed in `src/toolchain/cli/args.rs`.
- Tokens passed through `ExecutionBackend::from_str`.
- Unknown → **hard error** (refuses to continue; no silent ignore).
- Populates `config.test_backends`; enables `run_tests`.
- `run_with_interpreter` test path prefers `test_backends` over `--backend-check` over single selected backend.
- `all_execution_backends()` = Interpreter, Jit, NativeJit, **AdeshNativeJit**, Aot, Wasm.
- `three_engine_backends()` = Interpreter, NativeJit (Cranelift), AdeshNativeJit.

### 9.2 Selecting Cranelift vs Adesh in tests (Verified; hardened)

- `--runtimes=njit` / `cranelift-njit` → `ExecutionBackend::NativeJit`; executor sets `ADESH_JIT_BACKEND=cranelift`.
- `--runtimes=adesh-njit` / `adesh-jit` → `ExecutionBackend::AdeshNativeJit`; executor sets `ADESH_JIT_BACKEND=adesh`.
- CLI also accepts `--adesh-njit` and `--cranelift-njit`.
- Regression coverage: `tests/three_engine_backend_selection_test.rs`.
- Differential runner: `scripts/three_engine_diff.py`.

### 9.3 Existing Adesh-NJIT coverage (spot-checked)

- `tests/njit_native_e2e_suite.rs` — CLI with `--jit-backend=adesh`.
- `tests/phase20_async_e2e_test.rs` — direct `execute_hir_with_adesh_native_jit_result`.
- Many older `native_jit_run(...)` unit tests still omit the env var → **Cranelift** unless callers set it.
- Prefer `--adesh-njit` / `ADESH_JIT_BACKEND=adesh` for new Adesh-NJIT coverage.

### 9.4 Remaining coverage gaps

- Full STANDALONE examples corpus not yet differentially certified (inventory has ~404 STANDALONE entries).
- Adesh NJIT host triple still hardcoded to x86_64 in the in-process driver.
- LIR JIT (`--backend=jit`) naming still confusable with Cranelift NJIT.
- Mixed-mode fallback is LIR-JIT→Interpreter only.
- **`--runtimes=aot` still executes Cranelift AOT** while `adesh run --aot` defaults to adesh codegen (see §10.9).

---

## 10. Limitations and architectural weaknesses

1. ~~Single enum variant, two codegens~~ → mitigated: `AdeshNativeJit` is a first-class variant; `NativeJit` remains the Cranelift path.
2. ~~Silent Cranelift→Adesh override when `--jit-backend=cranelift`~~ → fixed; auto-route only when unset.
3. **No failure fallbacks** among the three engines (intentional for honest certification).
4. **Misleading module names:** `backends/jit/cranelift` is largely an LIR interpreter; true Cranelift machine JIT lives under `backends/jit/native`.
5. **Adesh NJIT x86_64 hardcoding** vs Cranelift’s `cranelift_native::builder()` host detection.
6. **Divergent IR stacks:** Interpreter (AST); LIR JIT (LIR interpret); Cranelift NJIT (HIR→LIR→Cranelift); Adesh NJIT (HIR→Machine IR).
7. **Giant lowering surfaces:** `native/lower.rs`, Cranelift `compiler.rs`, `resolver.rs` — high change cost.
8. **Opt-level asymmetry:** CLI `-O*` threaded into Adesh JIT; Cranelift keeps its own config.
9. **AOT test executor still uses Cranelift AOT** (`testing/executor.rs::run_test_aot`) while `adesh run --aot` defaults to **adesh** codegen — remaining mismatch.
10. **Docs vs source:** Older `docs/NJIT_*` narratives may be stale; this audit + hardening notes are authoritative for selection rules.

---

## 11. Exact CLI cheat-sheet for the three engines

```bash
# 1) Interpreter (default)
adesh run file.adesh
adesh run --interpreter file.adesh
adesh run --backend=interpreter file.adesh

# 2) Cranelift Native JIT
adesh run --njit file.adesh
adesh run --cranelift-njit file.adesh
adesh run --backend=njit --jit-backend=cranelift file.adesh

# 3) Adesh Native JIT
adesh run --adesh-njit file.adesh
adesh run --njit --jit-backend=adesh file.adesh
# equivalent env: ADESH_JIT_BACKEND=adesh

# Differential harness
python3 scripts/three_engine_diff.py file.adesh
adesh test --runtimes=interpreter,njit,adesh-njit tests/main.adesh

# NOT the same as Cranelift Native JIT:
adesh run --jit file.adesh          # LIR interpreter
adesh run --backend=jit file.adesh

# AOT (separate from NJIT; default codegen adesh)
adesh run --aot file.adesh
adesh build file.adesh              # codegen_backend defaults to "adesh"
```

---

## 12. Verification legend / honesty notes

| Claim | Basis |
|---|---|
| Enum mappings, CLI flags, env var handoff | Read `config/mod.rs`, `args.rs`, `backends.rs`, `main.rs` |
| Adesh vs Cranelift fork + `has_native_async` | Read `jit/native/mod.rs` end-to-end |
| Adesh pipeline stages | Read `execute_hir_with_adesh_native_jit_result`, `lower_hir_module_for_jit`, `adesh_codegen::jit::JitLoader::load_module`, x86_64 `lower_module` |
| LIR JIT interprets LIR | Read `JitContext::load_module` / `run_main` / `execute_function`; no cranelift-jit types in that context |
| Cranelift NJIT uses cranelift-jit | Read `compiler.rs` imports and `JITModule` usage |
| No Adesh→Cranelift fallback | No alternate branch after `execute_with_adesh_native_jit`; errors propagate |
| `--runtimes` unknown ignored | Read `args.rs` warning branch |
| AOT run defaults adesh; test AOT uses Cranelift helper | Read `run_with_aot` vs `testing/executor.rs::run_test_aot` |
| Full semantic parity across engines | **Not verified** (would require corpus execution) |
| Every Machine IR opcode / every resolver symbol | **Not exhaustively verified** |

---

## 13. Related follow-on doc

See [`NATIVE_JIT_ARCHITECTURE.md`](./NATIVE_JIT_ARCHITECTURE.md) for a stage-by-stage focus on the **Adesh Native JIT** pipeline (and how the Cranelift sibling forks at the same driver).
