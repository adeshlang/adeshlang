# Implementation status

Implemented in the runtime crate are negotiation, tagged null/bool/i64/f64 values, opaque string/array/tuple/object storage, synchronized generational handles, transfer, release, validation, string creation, array creation, append and indexing. Rust adapters encode and decode a subset of RuntimeValue. JIT symbol registration is present.

The interpreter and native JIT/AOT still execute their legacy contracts. Native lowering, full object and tagged-union operations, closures, shared/weak references and resources remain to migrate. AOT executable and cross-engine differential verification for v2 are pending. Legacy export audit is incomplete. Miri and sanitizer runs are pending.

The runtime unit tests cover layout, negotiation, lifecycle, cross-table rejection, generation retirement, concurrent release, panic payload containment and malformed values. Additional operation tests cover string and array calls. This work does not meet the full migration completion criteria.

## Verification performed

On Windows x86_64 MSVC, cargo test -p adesh-runtime abi_v2 --lib --offline passed the v2 unit tests. cargo test -p adeshlang --lib execution::abi_v2 --offline passed the adapter tests. cargo check -p adeshlang --offline passed with existing unused dependency warnings.

A separate C11 executable compiled with GCC and linked to the runtime DLL passed negotiation, string, array, transfer and release checks. Reproduce on this host with the following commands.

```powershell
cargo rustc -p adesh-runtime --lib --crate-type cdylib --offline
gcc -std=c11 -Wall -Wextra -Werror -I crates/adesh-runtime/include crates/adesh-runtime/tests/ffi/abi_v2_smoke.c target/debug/adesh_runtime.dll -o target/debug/abi_v2_smoke.exe
./target/debug/abi_v2_smoke.exe
```

The adapter tests exercise conversions, not generated JIT or AOT programs. Other targets and sanitizers have not been verified. The runtime boundary test uses deterministic generated wire words without dereferencing arbitrary pointers.
