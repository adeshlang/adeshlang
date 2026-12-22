# Phase 29 test matrix

Observed Linux x86-64 debug evidence. A build or structural emission check is insufficient for runtime certification.

| Suite | Observed result |
|---|---|
| Compiler library | 947 passed, 1 ignored |
| Phase 29 class/async safety | 21 passed; interpreter, NJIT, Adesh JIT, and AOT on native positive paths |
| Phase 29 ownership execution | 3 passed |
| Phase 29 ownership stress | 2 passed |
| adesh-runtime library | 166 passed |
| Compiler object-lifetime unit tests | 3 passed |
| Runtime object-lifetime unit test | 1 passed |
| Handle-slab unit tests | 6 passed |
| Coroutine unused-local frame plan | 1 passed |
| Miri lifetime unit tests | 3 compiler tests and 1 runtime test passed |

## Class and async cases

| Case | Interpreter | NJIT | Adesh JIT | AOT | WASM |
|---|---|---|---|---|---|
| Derived then base destructor | matched | matched | matched | matched | matched |
| Constructor failure destroys initialized fields only | matched | matched | matched | matched | refused: `try`/`catch` unsupported |
| Nested field drops after owner | matched | matched | matched | matched | matched |
| Channel instance transfer and queued drop | matched | matched | matched | matched | refused: `WASM-ASYNC-E001` |
| Unused instance survives sleep and drops | matched | matched | matched | matched | refused: `std:async` unsupported |
| Spawned task destroys owned instance | matched | matched | matched | matched | refused: `spawn` unsupported |
| Async throw destroys locals and is caught | matched | matched | matched | matched | refused: `try`/`catch` unsupported |
| Cancelled scope destroys suspended instance | did not cancel | matched | matched | matched | refused: `std:async` unsupported |
| Use-after-move of instance | `MEM-E001` | `MEM-E001` | `MEM-E001` | not separately recorded | `MEM-E001` |

## Timing sample

Linux debug, 100,000 operations in one correctness-oriented run. These measurements include debug checking and do not establish optimized throughput.

| Workload | Elapsed |
|---|---:|
| System owned allocation and release | 4.86359 ms |
| Pool allocation and release | 1.664175 ms |
| Bump allocation | 8.870477 ms |
| Bump destructor/reset | 2.552557 ms |

## Host CI integration

Linux, macOS x86-64, and Windows host gates invoke the debug ownership execution, stress, and class/async safety fixtures after building the host runtime archive. This change has local Linux debug execution only.

## Pending evidence

- Interpreter scope cancellation and task abort.
- AddressSanitizer, ThreadSanitizer, and broader Miri execution.
- Native executable tests on macOS and Windows for the class/async suite.
- Release certification, deferred under the debug-only development policy.
