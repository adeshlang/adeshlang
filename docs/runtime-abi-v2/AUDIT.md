# Initial source audit

- crates/adesh-runtime/src/abi.rs exposes repr(C) pointer/usize strings and arrays, explicit allocation and callbacks. Copyable owning descriptors can be freed more than once; readable-range checks do not establish provenance or lifetime.
- abi_v1.rs is a Rust descriptor containing String fields. Its compatibility check does not compare error conventions.
- crates/adesh-runtime/src/lib.rs:791-914 uses sharded process-wide maps and a tagged atomic counter. There is no explicit ownership token or exhaustion policy. Removal runs resource cleanup after unlocking.
- src/backends/aot/runtime_bridge.rs and src/backends/jit/native/runtime_bridge.rs contain separate thread-local generational slabs. They retire exhausted generations but identical indices can occur in different threads. Their domain bits distinguish backend tables, not runtime instances.
- lib.rs:1204-1222 catches unwinds with a fallback; panic=abort cannot be caught. Dropping an arbitrary panic payload may itself panic.
- src/backends/jit/native/resolver.rs maps many names to AOT bridge functions and special JIT adapters. Native lowering in src/backends/native/lower.rs emits legacy scalar and pointer calls. native_abi.rs includes guarded operations and direct exports such as aot_clock and aot_math_f64.
- src/execution/runtime_core uses interpreter Value and Arc management independently. RuntimeValue also exists in the runtime crate and backend builtins. crates/adesh-codegen contains compiler-side arenas and lowering support, not a public value layout.
- docs/RUNTIME_ABI.md and ABI_MATRIX.md describe v1; the former omits fields present in AdeshArray. The requested aot/runtime_bridge directory is a file in this checkout.

This initial review is not an exhaustive proof of all exports. Legacy APIs remain compatibility surfaces requiring separate review.
