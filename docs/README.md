[← Back to repository README](../Readme.md) · [Status & Planning (`doc_status/`)](../doc_status/README.md)

# AdeshLang Documentation

All permanent language, architecture, compiler/runtime, toolchain, and standard
library documentation lives in this directory. Project status reports, matrices,
audits, plans, roadmaps, and continuation prompts live in
[`doc_status/`](../doc_status/README.md) at the repository root.

---

## Language (`language/`)

- [Language Reference](language/language-reference.md) — grammar, syntax, functions, control flow, error model
- [Type System Guide](language/type-system-guide.md) — generics, inference, sum types, numeric types, aliases
- [OOP & Type System Reference](language/OOP_AND_TYPE_SYSTEM.md) — deep reference for classes, interfaces, and types
- [OOP Guide](language/oop-guide.md) — classes, access modifiers, properties, inheritance
- [Memory Safety Guide](language/memory-safety-guide.md) — ownership, borrowing, lifetimes, ARC, zero-GC
- [Memory Safety Reference](language/MEMORY_SAFETY.md) — detailed compile-time safety reference
- [Async & Concurrency Guide](language/async-concurrency-guide.md) — `async`/`await`, tasks, threads, channels
- [Decorators Guide](language/decorators-guide.md) — decorators and metadata
- [Defer Guide](language/defer-guide.md) — scoped cleanup with `defer`
- [Bitwise Operations](language/bitwise-operations.md) — bitwise operators and integer semantics
- [Compiler Diagnostics](language/compiler-diagnostics.md) — diagnostic architecture and usage
- [Error Codes](language/error-codes.md) — diagnostic error code index
- [Features Reference](language/FEATURES.md) — feature documentation index

## Architecture (`architecture/`)

- [Toolchain Architecture](architecture/ARCHITECTURE.md) — self-contained native toolchain overview
- [Architecture & Design](architecture/ARCHITECTURE_AND_DESIGN.md) — core compiler/runtime architecture collection
- [Architecture Diagram](architecture/ARCHITECTURE_DIAGRAM.txt) — ASCII system diagram
- [ABI Specification](architecture/ABI.md) — binary ABI specification
- [Runtime ABI (`ADESH_RUNTIME_ABI_V1`)](architecture/RUNTIME_ABI.md) — runtime ABI specification
- [Runtime ABI v2](architecture/runtime-abi-v2/) — ABI v2 specification, compatibility, and ownership
- [Object Format (`ADOB`)](architecture/OBJECT_FORMAT.md) — Adesh Native Object Binary specification
- [ADOB Architecture & Spec](architecture/adob/) — ADOB format internals
- [Toolchain Platform Architecture](architecture/TOOLCHAIN_PLATFORM_ARCHITECTURE.md) — platform architecture
- [CFG Design](architecture/cfg-design.md) — control-flow graph design
- [DSP56000 Architecture](architecture/DSP56000_ARCHITECTURE.md) — 24-bit fixed-point DSP feasibility study
- [Async Runtime Architecture](architecture/async/) — executor, coroutine lowering, concurrency, I/O, security
- [Resources & Ownership Architecture](architecture/resources/) — allocator, handle lifecycle, ownership, destructor policy, Phase 29 architecture
- [Memory Engineering](architecture/memory-engineering/) — arena lifecycle, cycle management, profiler, diagnostics
- [Memory Management Research](architecture/memory/) — memory management design notes
- [Observatory](architecture/observatory/) — runtime observatory architecture and user guide

## Compiler & Runtime (`compiler-and-runtime/`)

- [Execution Backends Guide](compiler-and-runtime/backends-guide.md) — Interpreter, JIT, AOT, WASM
- [Native Quality Guide](compiler-and-runtime/NATIVE_QUALITY_GUIDE.md) — verification checks, correctness & speed limits
- [AOT Compilation](compiler-and-runtime/AOT_COMPILATION.md) — ahead-of-time compilation pipeline
- [Native JIT & Interpreter](compiler-and-runtime/NATIVE_JIT_AND_INTERPRETER.md) — interpreter and JIT internals
- [CodeGen & Machine IR](compiler-and-runtime/CODEGEN.md) — universal target code generation
- [CodeGen Targets](compiler-and-runtime/codegen/) — x86-64, AArch64, RISC-V, GPU, embedded, accelerators
- [Native Linker (`adeshlink`)](compiler-and-runtime/LINKER.md) — linker specification and [integration](compiler-and-runtime/linker/integration.md)
- [Target Triples](compiler-and-runtime/targets/target-triples.md) — supported target triple conventions
- [FFI Overview](compiler-and-runtime/FFI.md) & [FFI Guide](compiler-and-runtime/ffi-guide.md) — C/foreign interoperability
- [WASM Standalone Pipeline](compiler-and-runtime/WASM_STANDALONE.md) & [WASM Architecture](compiler-and-runtime/wasm/) — WASI, browser runtime, async model, WIT ABI
- [GPU Guides](compiler-and-runtime/gpu/) — GPU guide and implementation notes
- [Performance Guide](compiler-and-runtime/performance-guide.md) & [Optimization Reference](compiler-and-runtime/PERFORMANCE_AND_OPTIMIZATION.md)
- [Three-Backend Performance Tests](compiler-and-runtime/three-backend-performance.md)

## Toolchain & Ecosystem (`toolchain/`)

- [Adesh Native Toolchain](toolchain/ADESH_TOOLCHAIN.md) — multi-domain toolchain overview
- [Linker Toolchain (`adeshlink`)](toolchain/ADESH_LINKER_TOOLCHAIN.md) — binary tools (`inspect`, `objdump`, `size`, etc.)
- [CLI Guide](toolchain/cli-guide.md) — full `adesh` command reference
- [Ecosystem & ADL](toolchain/ECOSYSTEM_AND_ADL.md) — package manager & ecosystem
- [ADL Package & Lock Guide](toolchain/ADL_PACKAGE_AND_LOCK_GUIDE.md) — `adesh.adl` & `adesh.lock.adl`
- [Editor Guide](toolchain/EDITOR.md) — `adesh editor` TUI IDE
- [Testing Guide](toolchain/testing-guide.md) & [Testing Reference](toolchain/TESTING.md) — `adesh test` runner
- [Docker Guide](toolchain/DOCKER_GUIDE.md) — containers and Docker usage
- [Adesh Intelligence (ADI)](toolchain/ADI.md) — optional AI subsystem and `.agents/` knowledge
- [AI Model Guide](toolchain/AI_MODEL_GUIDE.md) — offline bundled model and training pipeline
- [Release Engineering Guide](toolchain/RELEASE.md) — per-OS release packaging

## Standard Library & Networking (`stdlib-and-networking/`)

- [Standard Library Guide](stdlib-and-networking/stdlib-guide.md) — built-in stdlib modules
- [Networking Guide](stdlib-and-networking/networking-guide.md) — unified networking engine
- [HTTP Guide](stdlib-and-networking/http-guide.md) — HTTP client/server guide
- [ATP Implementation (v1.0)](stdlib-and-networking/ATP.md) — Adesh Transport Protocol implementation doc
- [ATP Specification (v0.1)](stdlib-and-networking/ATP-Specification.md) — architecture specification
- [ATP Specification PDF](stdlib-and-networking/Adesh%20Transport%20Protocol%20Specification.pdf)
- [Networking Architecture (Phase 21)](stdlib-and-networking/phase-21/) — architecture, security, TLS, embedded networking

---

## License

AdeshLang is released under the **AdeshLang License v2.0** (MIT-compatible). See [LICENSE](../LICENSE).
