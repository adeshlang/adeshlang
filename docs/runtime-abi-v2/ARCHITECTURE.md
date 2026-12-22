# Architecture

The v2 module in crates/adesh-runtime/src/abi_v2.rs defines a C-compatible value envelope, negotiation and a synchronized handle table. Engine-owned Rust values are converted at the boundary. References carry a runtime identity and a slot generation. The legacy v1 and native calling conventions remain available.

The JIT resolver registers v2 exports. The linker already routes the adesh_ prefix to runtime symbols. Native lowering and interpreter evaluation still use their existing representations. Full migration requires coordinated lowering, ownership analysis and adapters for engine-specific values.
