<div align="center">

# AdeshLang v0.4.0

**Easy Syntax. Fast Execution. Safe by Design. Type-Safe to the Core.**

[![Version](https://img.shields.io/badge/Version-v0.4.0%20(Releasing%20Soon)-orange.svg)](docs/README.md)
[![Type Safety](https://img.shields.io/badge/Types-Static%20%26%20Type--Safe-brightgreen.svg)](docs/language/type-system-guide.md)
[![Memory Safety](https://img.shields.io/badge/Execution-Zero%20GC%20%2B%20Safe-red.svg)](docs/language/memory-safety-guide.md)
[![License](https://img.shields.io/badge/License-AdeshLang%20v2.0%20(MIT--compatible)-blue.svg)](LICENSE)
[![Status](https://img.shields.io/badge/Native%20Toolchain-Experimental%20%2B%20Execution--tested-yellow.svg)](doc_status/CURRENT_STATE.md)

*Easy Syntax • Fast Execution • Safe Execution • Strong Type Safety • Zero Garbage Collector • Native Async Runtime & Coroutine Compiler • Four Execution Runtimes • Self-Contained Native Toolchain (ADOB + `adeshlink`) • First-Class ARC • Modern Standard Library*

[Documentation](docs/README.md) • [Runtimes](#the-four-execution-runtimes) • [Quick Start](#installation) • [Toolchain Status](doc_status/CURRENT_STATE.md) • [Contributing](CONTRIBUTING.md) • [Security](SECURITY.md) • [License](#license)

</div>

---

## Overview

AdeshLang is a modern, statically-typed programming language built around four core
pillars:

- **Easy Syntax** — clean, readable, expression-oriented syntax that stays out of your way so you can build quickly without boilerplate.
- **Fast Execution** — runs through a JIT compiler, a self-contained native AOT toolchain, and WebAssembly with zero garbage-collection pauses.
- **Safe Execution** — compile-time ownership, borrowing, and lifetime checking, plus first-class ARC for shared ownership without runtime surprises.
- **Type Safety** — strong static typing with inference, generics, sum types (`Option` / `Result`), and structured error handling to catch bugs before code runs.

It ships with **four execution runtimes** that share one front end — Interpreter,
JIT, AOT, and WASM — and a **self-contained native toolchain** for AOT compilation:
its own Machine IR code generator, ADOB object format, `adeshlink` linker, and
native runtime. No LLVM, Clang, GCC, MSVC, or GNU Binutils is required to produce a
native executable.

### The four execution runtimes

Every runtime consumes the same AST → HIR pipeline, so a program that type-checks
has one meaning regardless of how it is run. Select a runtime with
`--backend=<name>` (or `--backend <name>`); the flag rejects any other value with
`Invalid backend`.

| Runtime | Flag | What it does | Executed in CI |
|---|---|---|---|
| **Interpreter** | `--backend=interpreter` (default) | Tree-walking evaluation of HIR. Broadest language-feature coverage; also the only runtime that resolves `extern`/`$cImport` declarations through libffi. | Yes — all three OS jobs |
| **JIT** | `--backend=njit` (aliases `native-jit`, `jit-native`) | Generates native code at run time with Cranelift. The fastest runtime path on compute benchmarks. | Yes — x86-64 (Cranelift PLT support is x86-64-only, so this runtime compiles out on Apple Silicon) |
| **AOT** | `--backend=aot` / `--backend=native`, `adesh build` | Ahead-of-time compilation through the **bundled native codegen** (Machine IR → x86-64) and the **`adeshlink` linker** → ADOB → executable. No external toolchain involved. | Windows PE and Linux ELF: yes. Mach-O: emitted, **not** executed. |
| **WASM** | `--backend=wasm`, `--target wasm32-unknown-wasi` | Emits WebAssembly (Phases 24–26: opt levels, SIMD/bulk/tail/atomics feature gates, `adesh wasm` tooling) with a real **WASI Preview 1** compiler ABI; `adeshlink` links it — including multi-object links and indirect calls through a linker-defined function table. | Yes — on two engines: V8 (Node) and Cranelift (`wasmtime`) |

Feature coverage is not identical across the four; the per-feature matrix lives in
[`docs/compiler-and-runtime/backends-guide.md`](docs/compiler-and-runtime/backends-guide.md) and the per-target matrix in
[`doc_status/RUNTIME_MATRIX.md`](doc_status/RUNTIME_MATRIX.md).

**The honest toolchain status:** the native AOT pipeline (source → HIR → Machine
IR → x86-64 → ADOB → `adeshlink` → executable) is real and execution-verified on
Windows x86-64 and Linux ELF, and the WASM runtime's produced modules are executed
on two engines in CI. Mach-O artifacts are emitted with a full dyld
bind/rebase structure but have **no execution verification yet**. AArch64 and
RISC-V are emission-tested only — no CI runner executes their binaries. The
GPU/NPU/TPU and quantum paths are container packaging: they wrap metadata or
caller-supplied payloads, generate no device machine code from Adesh source, and
call no device driver. See [`doc_status/CURRENT_STATE.md`](doc_status/CURRENT_STATE.md) — the canonical
status document — and [`doc_status/TARGET_MATRIX.md`](doc_status/TARGET_MATRIX.md).

## Features

### Language
- **Static typing with inference**, plus type aliases (including scalar aliases
  and member types via the `type` keyword), structs, enums, classes and interfaces.
- **Generics** over bare type parameters (`<T, U>`). Bounded parameters such as
  `<T: Ord>` are **not** accepted by the parser.
- **Zero-GC memory safety**: ownership, borrowing and lifetime checks at compile
  time, with **first-class ARC** (`share`/`strong`/`weak`) for shared ownership.
- **`Result` / `Option`**, structured error handling, `try`/`catch`, and a
  diagnostics-code explainer via `adesh --explain`.
- **First-class functions and closures**, `defer`, pattern matching, and
  expression-oriented control flow.
- **Async and concurrency**: `async`/`await`, tasks, threads and channels, plus
  `parallel_for` / `parallel_reduce` backed by a work-stealing scheduler
  ([`src/runtime/scheduler/`](src/runtime/scheduler/)).
- **Modules** and a package ecosystem.

### Toolchain
- **Self-contained native toolchain**: Machine IR codegen, the **ADOB** object
  format, the **`adeshlink`** linker and a native runtime — producing executables,
  static archives and shared objects with zero external dependencies.
- **Whole-program optimisation**: `--lto` runs the IR-level `LtoEngine` before the
  linker's section pass; `--pgo` plus `adesh pgo merge` drive profile-guided
  optimisation.
- **Native inspection tools**: `adesh link`, `inspect`, `objdump`, `size`,
  `symbols`, `relocations`, `sections`, `map` over ADOB/object inputs.
- **Cross-target emission** for AArch64 and RISC-V (RV64GC), and container
  packaging for accelerator/quantum payloads.

### Standard library
Standard library modules in [`src/stdlib/`](src/stdlib/): **HTTP**, **TLS**, **WebSocket**,
**Crypto**, **Compression**, **Encoding**, **URL**, **Path**, **Process**, **IO**,
**Env**, **Random**, **System**, and **Time**. Networking unifies OOP libraries and
async `std:*` networking onto [`crates/adesh-runtime/src/net/`](crates/adesh-runtime/src/net/)
with **HTTP/1.1**, **HTTP/2** (HPACK/ALPN), **HTTP/3** (QUIC sans-IO via `quinn-proto`),
WebSocket, TLS, DNS, URL, and **ATP** (Adesh Transport Protocol). See
[`docs/stdlib-and-networking/`](docs/stdlib-and-networking/) and
[`examples/phase-21-networking/`](examples/phase-21-networking/).

### Ecosystem & tooling
- **`adl`** — the ADL package manager (`adl add`, `adl run`, `adl build`, `adl test`).
- **`adesh editor`** — cross-platform TUI editor with syntax highlighting, fuzzy
  command palette, file explorer, split buffers and LSP-backed completion.
- **`als`** — language server with IDE integrations for VS Code, Neovim, Helix,
  Emacs and Sublime ([`als-vscode/`](als-vscode/), [`als-neovim/`](als-neovim/),
  [`als-helix/`](als-helix/), [`als-emacs/`](als-emacs/),
  [`als-sublime/`](als-sublime/)).
- **Built-in AI** — `adesh ai`, optional Adesh Intelligence plus the offline bundled model. Installers ship the official `.agents/` knowledge tree.
- **Web editor** — the engine compiles to `wasm32-unknown-unknown` (`-p adesh-wasm`).
- **Docker** images and Linux/Windows release packaging.

## Documentation

All documentation is organized under **[`docs/`](docs/README.md)**, and all project
status, matrices, plans, audits, and continuation prompts live under
**[`doc_status/`](doc_status/README.md)**:

| Area | Links |
|---|---|
| **Language** | [Language Reference](docs/language/language-reference.md) · [Type System](docs/language/type-system-guide.md) · [Memory Safety](docs/language/memory-safety-guide.md) · [OOP](docs/language/oop-guide.md) · [Async & Concurrency](docs/language/async-concurrency-guide.md) · [Error Codes](docs/language/error-codes.md) |
| **Architecture** | [Toolchain Architecture](docs/architecture/ARCHITECTURE.md) · [ABI](docs/architecture/ABI.md) · [Runtime ABI](docs/architecture/RUNTIME_ABI.md) · [Object Format (ADOB)](docs/architecture/OBJECT_FORMAT.md) · [Async Design](docs/architecture/async/) · [Resources & Ownership](docs/architecture/resources/) |
| **Compiler & Runtime** | [Backends Guide](docs/compiler-and-runtime/backends-guide.md) · [CodeGen](docs/compiler-and-runtime/CODEGEN.md) · [Linker](docs/compiler-and-runtime/LINKER.md) · [FFI](docs/compiler-and-runtime/ffi-guide.md) · [WASM](docs/compiler-and-runtime/WASM_STANDALONE.md) · [Native Quality Guide](docs/compiler-and-runtime/NATIVE_QUALITY_GUIDE.md) |
| **Tooling** | [CLI Guide](docs/toolchain/cli-guide.md) · [Native Toolchain](docs/toolchain/ADESH_TOOLCHAIN.md) · [ADL Ecosystem](docs/toolchain/ECOSYSTEM_AND_ADL.md) · [Editor](docs/toolchain/EDITOR.md) · [Testing](docs/toolchain/testing-guide.md) · [ADI](docs/toolchain/ADI.md) · [AI Model](docs/toolchain/AI_MODEL_GUIDE.md) · [Docker](docs/toolchain/DOCKER_GUIDE.md) |
| **Stdlib & Networking** | [Stdlib Guide](docs/stdlib-and-networking/stdlib-guide.md) · [Networking](docs/stdlib-and-networking/networking-guide.md) · [HTTP](docs/stdlib-and-networking/http-guide.md) · [ATP](docs/stdlib-and-networking/ATP.md) |
| **Status & Planning** | [Current State](doc_status/CURRENT_STATE.md) · [Target Matrix](doc_status/TARGET_MATRIX.md) · [Runtime Matrix](doc_status/RUNTIME_MATRIX.md) · [Prompt / Next Work](doc_status/prompt.md) · [All Status Docs](doc_status/README.md) |

## Installation

The installer bundles the `adesh` compiler CLI, the `adl` package manager, the `als`
language server, the TUI editor, the standard library, and the native linker/runtime —
no external compiler or linker toolchain required.
Installers are currently produced for **Windows** (setup EXE + portable ZIP) and
**Linux** (tarball), plus **Docker** containers.

```text
adesh doctor                                  # verify the installation
adesh gpu-check                               # native toolchain report (zero external deps)
adesh toolchain --external install llvm       # OPTIONAL: external LLVM for --external-linker
adesh ai status                               # ADI and bundled offline AI model
```

Select a runtime explicitly with `--backend`:

```bash
adesh run app.adesh                                  # Interpreter (default)
adesh run --backend=njit app.adesh                   # JIT (Cranelift, native code at runtime)
adesh build app.adesh -o app                         # AOT (bundled codegen + adeshlink)
adesh build --target=wasm32-unknown-wasi app.adesh   # WASM (WASI Preview 1)
```

### Docker Quickstart

```bash
docker build -t adeshlang:latest .
docker run --rm -it adeshlang:latest                 # launch interactive REPL
docker run --rm -v $(pwd):/workspace adeshlang:latest myscript.adesh
```

Building from source:

```bash
git clone https://github.com/adeshlang/adeshlang.git
cd adeshlang
cargo build
```

> **Development note:** repository development and validation use **debug builds**
> (`cargo build`, `cargo test`). Release builds are created only when explicitly
> requested.

## Contributing

We welcome contributions of all kinds — bug reports, features, documentation, and examples.
Please read the **[Contributing Guide](CONTRIBUTING.md)** before submitting a pull request,
and report security issues privately via **[SECURITY.md](SECURITY.md)**.

> **Documentation policy:** every capability claim must reference an execution
> test. A capability is "implemented" only when a produced artifact is
> executed and asserted in CI; emitting bytes is "emission", not "support".
> Status documents live in `doc_status/` and must stay consistent with
> `doc_status/CURRENT_STATE.md`.

## License

AdeshLang is released under the **AdeshLang License v2.0** (MIT-compatible).
See [LICENSE](LICENSE) for full terms and [THIRD_PARTY_LICENSES](THIRD_PARTY_LICENSES) for
third-party notices.
