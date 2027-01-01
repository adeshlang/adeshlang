# Adesh documentation

For Adesh v0.4.0. The Adesh programs in these pages
[run as tests](../tests/docs_examples_test.rs), so they work as shown.

## Start here

| | |
|---|---|
| [Getting started](getting-started.md) | Install Adesh and run a program |
| [Tour](tour.md) | The language in ten minutes |
| [Why Adesh](why-adesh.md) | What it is for, compared with other languages |
| [FAQ](faq.md) | Short answers |
| [Status](status.md) | What works where, and what does not yet |

## The language

- [Language reference](language/language-reference.md)
- [Types](language/type-system-guide.md)
- [Classes and interfaces](language/oop-guide.md)
- [Memory safety](language/memory-safety-guide.md)
- [Async and parallel code](language/async-concurrency-guide.md)
- [`defer`](language/defer-guide.md)
- [Decorators](language/decorators-guide.md)
- [Bitwise operations](language/bitwise-operations.md)
- [Error codes](language/error-codes.md)

## Libraries

- [All libraries](stdlib-and-networking/stdlib-guide.md)
- [Networking](stdlib-and-networking/networking-guide.md)
- [HTTP](stdlib-and-networking/http-guide.md)

## Tools

- [Command line](toolchain/cli-guide.md)
- [Testing](toolchain/testing-guide.md)
- [Packages](toolchain/ADL_PACKAGE_AND_LOCK_GUIDE.md)
- [Adesh Studio](../adesh-studio/README.md), the desktop IDE
- [Terminal editor](toolchain/EDITOR.md)
- [Adesh Intelligence](toolchain/ADI.md), the optional assistant

## Running and shipping

- [Engines](compiler-and-runtime/backends-guide.md)
- [Performance](compiler-and-runtime/performance-guide.md)
- [Working with C](compiler-and-runtime/ffi-guide.md)
- [GPU](compiler-and-runtime/gpu/gpu-guide.md), an experiment

## For people who work on Adesh

Start with [contributing](../CONTRIBUTING.md) and the
[native quality guide](compiler-and-runtime/NATIVE_QUALITY_GUIDE.md). Design records
say how something was built at the time; for today, see [status](status.md).

### Architecture

- [Toolchain Architecture](architecture/ARCHITECTURE.md) — self-contained native toolchain overview
- [Architecture Diagram](architecture/ARCHITECTURE_DIAGRAM.txt) — ASCII system diagram
- [ABI Specification](architecture/ABI.md) — binary ABI specification
- [Runtime ABI (`ADESH_RUNTIME_ABI_V1`)](architecture/RUNTIME_ABI.md) — runtime ABI specification
- [Runtime ABI v2](architecture/runtime-abi-v2/) — ABI v2 specification, compatibility, and ownership
- [Object Format (`ADOB`)](architecture/OBJECT_FORMAT.md) — Adesh Native Object Binary specification
- [ADOB Architecture & Spec](architecture/adob/) — ADOB format internals
- [Toolchain Platform Architecture](architecture/TOOLCHAIN_PLATFORM_ARCHITECTURE.md) — platform architecture
- [DSP56000 Architecture](architecture/DSP56000_ARCHITECTURE.md) — 24-bit fixed-point DSP feasibility study
- [Async Runtime Architecture](architecture/async/) — executor, coroutine lowering, concurrency, I/O, security
- [Resources & Ownership Architecture](architecture/resources/) — allocator, handle lifecycle, ownership, destructor policy, Phase 29 architecture
- [Memory Engineering](architecture/memory-engineering/) — arena lifecycle, cycle management, profiler, diagnostics
- [Memory Management Research](architecture/memory/) — memory management design notes
- [Observatory](architecture/observatory/) — runtime observatory architecture and user guide

### Compiler and runtime

- [Compiler diagnostics](language/compiler-diagnostics.md)
- [Native Quality Guide](compiler-and-runtime/NATIVE_QUALITY_GUIDE.md) — verification checks, correctness & speed limits
- [CodeGen & Machine IR](compiler-and-runtime/CODEGEN.md) — universal target code generation
- [CodeGen Targets](compiler-and-runtime/codegen/) — x86-64, AArch64, RISC-V, GPU, embedded, accelerators
- [Native Linker (`adeshlink`)](compiler-and-runtime/LINKER.md) — linker specification and [integration](compiler-and-runtime/linker/integration.md)
- [Target Triples](compiler-and-runtime/targets/target-triples.md) — supported target triple conventions
- [WASM Standalone Pipeline](compiler-and-runtime/WASM_STANDALONE.md) & [WASM Architecture](compiler-and-runtime/wasm/) — WASI, browser runtime, async model, WIT ABI
- [Three-Backend Performance Tests](compiler-and-runtime/three-backend-performance.md)

### Toolchain and releases

- [Adesh Native Toolchain](toolchain/ADESH_TOOLCHAIN.md) — multi-domain toolchain overview
- [Linker Toolchain (`adeshlink`)](toolchain/ADESH_LINKER_TOOLCHAIN.md) — binary tools (`inspect`, `objdump`, `size`, etc.)
- [Docker Guide](toolchain/DOCKER_GUIDE.md) — containers and Docker usage
- [AI Model Guide](toolchain/AI_MODEL_GUIDE.md) — offline bundled model and training pipeline
- [Release Engineering Guide](toolchain/RELEASE.md) — per-OS release packaging

### Protocols

- [ATP Implementation (v1.0)](stdlib-and-networking/ATP.md) — Adesh Transport Protocol implementation doc
- [ATP Specification (v0.1)](stdlib-and-networking/ATP-Specification.md) — architecture specification
- [ATP Specification PDF](stdlib-and-networking/Adesh%20Transport%20Protocol%20Specification.pdf)
- [Networking Architecture (Phase 21)](stdlib-and-networking/phase-21/) — architecture, security, TLS, embedded networking

The engineering log is in [`doc_status`](../doc_status/README.md), and
[older documentation](HISTORY.md) in the history of the repository.
