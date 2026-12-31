# Phase 29 certification

## Status

Partial implementation with Linux x86-64 debug execution evidence. Phase 29 is not end-to-end certified.

## Observed results

Linux x86-64 debug, after the class, object, and async ownership changes:

- `cargo test --test phase29_class_async_safety -- --test-threads=1`: 21 passed.
- Positive cases agreed on the interpreter, `--njit`, `--adesh-jit`, and Native AOT. Covered destructor order, constructor failure, nested fields, returned instances, channel transfer, unused locals across sleep, spawn completion, async fallthrough, async return across await, and caught async throws.
- Negative cases were rejected on the interpreter, `--njit`, and `--adesh-jit`: use-after-move (`MEM-E001`), borrow across await (`ASYNC-E003`), and spawn of a borrowed receiver or `this` (`ASYNC-E004`).
- Native cancellation destroyed a suspended instance: `--njit`, `--adesh-jit`, and AOT printed `start`, `d`, `joined`.
- The interpreter ran the same cancellation fixture and printed `joined`, `start`, `end`, `d`. Scope cancellation is not implemented for interpreter promises.
- WASM executed class destructor order (`live`, `D`, `B`), nested field drop (`live`, `P`, `C`), repeated construction, returned instances, Shared/Weak, and async fallthrough (`live`, `d`). WASM rejected use-after-move with `MEM-E001`. WASM refused `try`/`catch`, `std:channel`, `std:async`, and `spawn` with structured diagnostics, including `WASM-ASYNC-E001`.
- `phase29_ownership_execution`: 3 passed. `phase29_ownership_stress`: 2 passed.
- Compiler library suite: 947 passed, 1 ignored. One pre-existing scheduler test expected `TaskHandle` drop to join the worker; drop cancels and detaches, so the test now waits for the worker to observe cancellation.
- `adesh-runtime` library: 166 passed.
- Object-lifetime unit tests: 3 passed in the compiler library and 1 passed in `adesh-runtime`.
- Miri, nightly, debug test profile: the same 3 compiler lifetime tests and 1 runtime lifetime test passed.
- Coroutine plan unit test `test_anf_hoisting_and_liveness_pruning` passed and keeps unused locals in the frame.
- Handle-slab unit tests: 6 passed.
- `cargo clippy -p adeshlang --all-targets -- -D warnings` and `cargo clippy --workspace --all-targets --all-features -- -D warnings` finished successfully. `cargo fmt --all -- --check` passed.

## Validation policy

Use debug builds for local and cloud development. Release build, release test, and optimized certification remain pending and were not started.

## Open gates

Interpreter structured cancellation, AddressSanitizer and ThreadSanitizer execution, Miri coverage beyond the lifetime unit tests, macOS and Windows re-execution of the class/async suite, fuzzing, and release certification remain pending. Structural checks and WASM refusals do not certify unsupported WASM surfaces.
