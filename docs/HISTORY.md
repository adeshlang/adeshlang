# Older documentation

In January 2027 the documentation was rewritten for Adesh v0.4.0. Until then, 26 files
held reports from earlier stages of the project, pasted together. They described
limits that are long gone and plans that changed, so they were removed.

They remain readable
[in the repository as it was](https://github.com/adeshlang/adeshlang/tree/35b5a28/docs),
but do not describe the language of today:

| Then | Now |
|---|---|
| `language/FEATURES.md` | [Language reference](language/language-reference.md), [status](status.md) |
| `language/OOP_AND_TYPE_SYSTEM.md` | [Types](language/type-system-guide.md), [classes](language/oop-guide.md) |
| `language/MEMORY_SAFETY.md` | [Memory safety](language/memory-safety-guide.md) |
| `compiler-and-runtime/NATIVE_JIT_AND_INTERPRETER.md`, `AOT_COMPILATION.md` | [Engines](compiler-and-runtime/backends-guide.md) |
| `compiler-and-runtime/PERFORMANCE_AND_OPTIMIZATION.md` | [Performance](compiler-and-runtime/performance-guide.md) |
| `compiler-and-runtime/FFI.md` | [Working with C](compiler-and-runtime/ffi-guide.md) |
| `compiler-and-runtime/gpu/gpu-implementation.md` | [GPU](compiler-and-runtime/gpu/gpu-guide.md) |
| `architecture/ARCHITECTURE_AND_DESIGN.md`, `cfg-design.md` | [Architecture](architecture/ARCHITECTURE.md) |
| `toolchain/TESTING.md` | [Testing](toolchain/testing-guide.md) |
| `toolchain/ECOSYSTEM_AND_ADL.md` | [Packages](toolchain/ADL_PACKAGE_AND_LOCK_GUIDE.md) |

Files with "Phase" in their name are design records from the time of that work.
