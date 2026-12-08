# Adesh Native JIT Architecture

**Focus:** In-house Native JIT (`--backend=njit --jit-backend=adesh`)  
**Companion:** [`INITIAL_ARCHITECTURE_AUDIT.md`](./INITIAL_ARCHITECTURE_AUDIT.md)  
**Method:** Source-verified stages. Cranelift sibling path summarized only where the shared driver forks.

---

## 1. Placement in the product

Adesh Native JIT is **not** a separate `ExecutionBackend` variant. It is one of two code-generation backends under `ExecutionBackend::NativeJit`, selected inside `src/backends/jit/native/mod.rs`.

**Selectors (Verified):**

| Mechanism | Effect |
|---|---|
| `adesh run --njit --jit-backend=adesh` | CLI stores engine → `ADESH_JIT_BACKEND=adesh` |
| `ADESH_JIT_BACKEND=adesh` or `=1` | Forces Adesh path |
| `has_native_async` heuristic | Forces Adesh path even without the flag (and even if cranelift was requested) |
| Unset + no heuristic | Cranelift `NativeJitCompiler` path instead |

---

## 2. End-to-end pipeline (Adesh)

```text
 Source text
     │
     ▼
 [1] Lex / Parse → AST
     │  Lexer, Parser
     │  decorator_compile::execute_compile_time_phases
     ▼
 [2] AST → HIR (+ gates)
     │  hir_lower::ast_to_hir
     │  compile_time_memory_safety
     │  static_imports::link_ast → re-HIR
     ▼
 [3] Backend fork (this doc = Adesh true branch)
     │  use_adesh_jit?
     ▼
 [4] Target selection
     │  hard-coded x86_64-*-{windows-msvc|apple-darwin|unknown-linux-gnu}
     ▼
 [5] HIR → Machine IR (NativeModule)
     │  backends::native::lower::lower_hir_module_for_jit
     │  enable_native_unwind = false
     ▼
 [6] Verify
     │  adesh_codegen::opt::MachineIRVerifier::verify per function
     ▼
 [7] Host symbol table
     │  backends::jit::native::resolver::StandardHostSymbolResolver
     ▼
 [8] JitLoader::load_module
     │  create_backend(target)
     │  set_opt_level (CLI -O* or ADESH_JIT_OPT_LEVEL or O1 default)
     │  backend.lower_module  → opt + register allocation
     │  encode each function + relocations
     │  allocate RW code/data maps
     │  apply relocs / trampolines
     │  seal RX (W^X) + I-cache flush
     ▼
 [9] Execute
     │  LoadedJitModule::get_function("main"|"entry")
     │  extern "C" fn() -> i64
     ▼
    process continues / result discarded by driver wrapper
```

Primary orchestration: `execute_hir_with_adesh_native_jit_result` in `src/backends/jit/native/mod.rs`.

---

## 3. Stage details

### Stage 1–2 — Shared front end (Verified)

Implemented in `native_jit_run_with_stats_with_opt_level` **before** the Adesh/Cranelift fork:

1. Tokenize / parse.
2. Run decorator compile-time phases (mandatory).
3. Lower to HIR; compile-time memory safety.
4. `static_imports::link_ast` against `root_dir`.
5. Re-lower to HIR.

**Deliberate omission (Verified comment):** RAII transform is **not** applied; native JIT uses a managed handle heap owned by the runtime bridge.

### Stage 3 — Fork predicate (Verified)

```text
has_native_async =
    any HirFunction.is_async
    OR import path in { std:async, std:sync, std:channel, std:net, std:crypto,
                        std:http, std:websocket, std:url, std:atp,
                        net, dns, tls, http, websocket, url, atp }
                        (also std:: forms)

use_adesh_jit = has_native_async
             OR ADESH_JIT_BACKEND ∈ {"adesh"(case-insensitive), "1"}
```

If false → Cranelift sibling (HIR→LIR→`NativeJitCompiler`) — see §7.

### Stage 4 — Target (Verified)

Unlike AOT (`TargetDescriptor::host()` in `cli/build.rs`), the JIT path builds a triple from OS `cfg!` only and always names **x86_64**. Architecture is not taken from the host CPU.

### Stage 5 — HIR → Machine IR (Verified)

Entry: `lower_hir_module_for_jit` → `lower_hir_module_internal(..., enable_native_unwind: false)`.

File: `src/backends/native/lower.rs` (~15.8k lines).

Responsibilities observed in the lowering API/surface:

- Resolve imports into the HIR module being compiled.
- Emit `NativeModule` with `MachineFunction`s / `MachineInstruction`s / virtual registers.
- ABI / calling-convention selection via `adesh_codegen::calling_convention` + `AbiType`.
- String pool / rodata, composite handles, runtime helper calls (`aot_*`, `adesh_rt_*`, etc.).
- Cooperative exception model for JIT (no linked DWARF `.eh_frame` path — contrast `lower_hir_module_with_base` for AOT with `enable_native_unwind: true`).

Output type: `adesh_codegen::machine_ir::NativeModule`.

### Stage 6 — Machine IR verification (Verified)

Every function is passed through `MachineIRVerifier::verify` before load. Failures abort JIT with an error string; there is no soften/skip path.

### Stage 7 — Host symbol resolution (Verified)

`src/backends/jit/native/resolver.rs::StandardHostSymbolResolver`:

- Pre-registers a large table of libc + AOT runtime bridge + `adesh_runtime` symbols.
- Implements `adesh_codegen::jit::HostSymbolResolver::resolve_symbol` by mapping names to function addresses.
- Used by the loader when a relocation target is not an in-module symbol.

`crates/adesh-codegen/src/jit.rs` also defines a **minimal** `StandardHostSymbolResolver` (printf/malloc/free stubs + `dlsym`/`GetProcAddress`). The NJIT driver uses the **compiler** resolver, not the codegen stub (Verified by the `use` path in `execute_hir_with_adesh_native_jit_result`).

### Stage 8 — `JitLoader` (Verified)

Implementation: `crates/adesh-codegen/src/jit.rs`.  
Re-export: `src/backends/jit/native/loader.rs`.

`load_module` steps:

1. `create_backend(self.target)` — selects e.g. `X86_64Backend`.
2. Opt level: explicit `with_opt_level` (from CLI `-O*` via `run_with_native_jit`) else `ADESH_JIT_OPT_LEVEL` else **O1** (JIT-oriented default; comment explains avoiding O2’s costly cycles).
3. `backend.lower_module(module)`:
   - Pre-alloc optimization pipeline (`OptimizationPipeline`).
   - Optional PGO hooks (AOT-oriented; typically unused in JIT CLI).
   - `LinearScanAllocator` + parallel-move expansion + post-alloc peepholes  
     (x86_64 path in `crates/adesh-codegen/src/targets/x86_64/mod.rs`).
4. For each function: `generate_function_with_relocations` → machine bytes + `AdobRelocation`s.
5. Layout:
   - Code in a RW `JitMemoryBlock` (mmap / VirtualAlloc).
   - Rodata (string pool) in the same executable mapping.
   - Mutable globals in a **separate** RW `JitMemoryBlock` (preserves W^X).
6. Apply relocations (`PcRelative32`, `Absolute64`, AArch64/RISC-V kinds, etc.); x86 far calls may synthesize `mov r11,imm64; jmp r11` trampolines.
7. Unresolved external → `JitLoaderError::UnresolvedSymbol` (hard fail).
8. `seal_and_commit`: RX protection + instruction-cache flush.
9. Return `LoadedJitModule` with function offset map.

### Stage 9 — Execution (Verified)

```rust
unsafe {
  loaded.get_function::<extern "C" fn() -> i64>("main")
    .or_else(|_| ... "entry")
}
entry_fn()
```

Driver wrapper `execute_with_adesh_native_jit` discards the `i64` and reports compile/exec timings. Cranelift sibling instead looks for `main` / `__top_level_wrapper` / `__user_main` with `extern "C" fn()`.

---

## 4. Optimization / codegen stack (Adesh)

| Layer | Crate path | Role in JIT |
|---|---|---|
| Machine IR | `adesh-codegen/src/machine_ir` | Virtual-register IR from HIR lower |
| Opt passes | `adesh-codegen/src/opt` | CF, copy-prop, DCE, peephole, … gated by `OptLevel` |
| Register alloc | `adesh-codegen/src/register_alloc` | Linear scan → physical regs / spills |
| Target backend | `adesh-codegen/src/targets/*` | Encode + relocs |
| Asm printer | `adesh-codegen/src/asm.rs` / target asm_printer | Used more by AOT/assembly emit than in-memory JIT |
| Object model | `adesh-object` | `TargetDescriptor`, `AdobRelocation`, ADOB for AOT |
| Linker | `linker/` (adeshlink) | **Not** on the JIT path |

---

## 5. Runtime dependencies

Native-generated code typically calls into:

- `crates/adesh-runtime` (alloc, async C ABI, panic/unwind helpers, …).
- `src/backends/aot/runtime_bridge` symbols registered in the resolver (`aot_print_*`, `aot_make_*`, containers, …).
- Additional adapters in `src/backends/jit/native/runtime_bridge.rs` / resolver-local wrappers.
- libc (`printf`, `malloc`, `free`, `memcpy`, …).

JIT does **not** link an on-disk binary; addresses are patched into the in-memory image at load time.

---

## 6. Relationship to AOT Adesh codegen

| | Adesh NJIT | Adesh AOT (`--backend=aot` / `adesh build`) |
|---|---|---|
| Lower entry | `lower_hir_module_for_jit` | `lower_hir_module_with_base` |
| Unwind | Cooperative / disabled DWARF emit | `enable_native_unwind: true` |
| Backend consume | `JitLoader::load_module` | `emit_object` / assembly → ADOB |
| Link | In-process reloc + W^X | `adeshlink` (`linker/`) |
| Target | Hard-coded x86_64 OS triple | `TargetDescriptor::host()` or `--target` |
| Opt | JIT default O1; CLI `-O*` applied | Build `-O` / config opt_level |

Shared DNA: same Machine IR vocabulary, same target encoders, overlapping runtime ABI.

---

## 7. Cranelift sibling (same driver, different backend)

When `use_adesh_jit` is false:

```text
HIR
  → [optional VIR bridge if ADESH_USE_VIR]
  → hir_to_lir
  → NativeJitCompiler (cranelift-jit)   // compiler.rs
  → NativeJitContext
  → execute_native_jit_with_timing      // runtime.rs
  → CURRENT_EXCEPTION drain
```

This is still **`--backend=njit`**, not `--backend=jit`. The LIR **interpreter** under `backends/jit/cranelift/` is a third, unrelated execution mode.

---

## 8. Failure modes (Verified)

| Failure | Result |
|---|---|
| Lowering / verify / unresolved symbol / protect | `Err(String)` → CLI `Native JIT error: …` |
| Missing `main`/`entry` | `JIT entry point error` |
| Adesh failure mid-run | **No** fallback to Cranelift or Interpreter |
| User asked Cranelift but `has_native_async` | Silent route to Adesh |

Unhandled relocation kinds in the loader currently `eprintln!` a warning and leave the site unpatched (**Verified** `other =>` arm in `jit.rs`) — potential footgun.

---

## 9. Testing hooks for this pipeline

| Test / call site | How Adesh path is forced |
|---|---|
| `tests/njit_native_e2e_suite.rs` | CLI `--jit-backend=adesh` |
| `tests/phase20_async_e2e_test.rs` | Direct `execute_hir_with_adesh_native_jit_result` |
| `tests/cli_exception_cfg_regression_test.rs` | `ADESH_JIT_BACKEND=adesh` env |
| Most `native_jit_run` unit tests | **Do not** force Adesh → Cranelift unless heuristic |

`--runtimes=njit` does not expose an Adesh-vs-Cranelift choice.

---

## 10. Architectural weaknesses specific to Adesh NJIT

1. Hidden behind env/heuristic under a Cranelift-default umbrella flag.
2. x86_64-only triple selection in the JIT driver.
3. Enormous HIR→MIR lowering file as the single source of truth for semantics.
4. Symbol resolver must stay manually aligned with lowering call sites (comment in `resolver.rs` acknowledges past omissions).
5. Entry ABI differs slightly from Cranelift NJIT (`i64` return vs void; `entry` vs wrapper names).
6. Opt-level story is clearer for Adesh than for Cranelift inside the same CLI flag set.
7. Incomplete relocation handling warns instead of failing closed for unknown kinds.

---

## 11. Source index (quick)

| Concern | Path |
|---|---|
| Driver + fork | `src/backends/jit/native/mod.rs` |
| CLI env + opt | `src/cli/backends.rs::run_with_native_jit` |
| Flag parse | `src/toolchain/cli/args.rs` (`--jit-backend`) |
| HIR lower | `src/backends/native/lower.rs` |
| JitLoader | `crates/adesh-codegen/src/jit.rs` |
| Resolver | `src/backends/jit/native/resolver.rs` |
| Cranelift NJIT | `src/backends/jit/native/compiler.rs` |
| AOT shared lower | `lower_hir_module_with_base` in same `lower.rs` |
| Object / target | `crates/adesh-object/` |
| Linker (AOT only) | `linker/` |

---

## 12. Honesty note

Stages 1–9 and the fork predicate were read from the cited functions. Per-opcode lowering fidelity, full register-alloc correctness, and cross-OS execution were **not** re-proven by running the suite in this audit; they are described from control-flow and type signatures in source.
