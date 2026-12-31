# Phase 29 memory safety audit

## Source-grounded findings

| Location | Defect and disposition |
|---|---|
| src/parsing/drop_insertion.rs | Return/throw drained the planner's scope state and could remove owners from alternate paths. Exit recording now preserves state. Try/catch has a local throw boundary. Conditional moves still require runtime drop flags. |
| src/ir/mir/drop_insertion.rs | Initialization was block-local, with stale source obligations after whole moves and storage death. Definite initialization now propagates along CFG edges. Maybe-initialized places cannot be safely destroyed without flags. |
| src/ir/mir/arc_insertion.rs | Every ARC local was dropped at every basic-block end, including live/returned values. Cleanup now follows explicit Drop obligations. Copy and move are distinguished. |
| src/ir/vir/lower.rs | DropField is discarded as moved-out bookkeeping. It does not implement index-precise residual destruction. |
| src/backends/common/lir/lower/memory.rs | Field residual cleanup uses a named field getter and inherited drop classification. Nested fields and active variants lack executable typed field state. |
| src/backends/common/lir/lower/statements.rs | Return expression and function fallthrough cleanup ordering were inconsistent. Initialization tracking could precede a failing initializer. Common LIR now tracks after initialization and uses corrected ordering. |
| src/execution/runtime_core/interpreter/env.rs | Hash map clearing did not provide declaration-order destruction. Tracked bindings now release in reverse order. Captured environments and untracked bulk snapshots remain a boundary. |
| src/utils/memory.rs | Shared::make_mut panicked with outstanding weak refs. Arc::make_mut handles dissociation. Standalone RefCount transitions no longer wrap and refuse resurrection. |
| src/memory/arc/shared_object.rs | Weak upgrade borrowed the complete control block during payload destruction. Public pointer fields allowed forging a reference in safe Rust. Payload mutation bypassed synchronization. The reference is now opaque, the atomic count is borrowed independently, payload access is synchronized, and implicit weak release is panic-safe. |
| crates/adesh-runtime/src/lib.rs | Native stale ARC clones returned a nonzero dead handle. Cycle scrubbing failed for immediate non-object edges and could overwrite a concurrently changed payload. Clone fails closed and cycle operations target root-specific edges under the ARC map lock. Integer-encoded edges still do not prove ownership accounting. |
| crates/adesh-runtime/src/allocator/{arena,pool}.rs | Raw allocation could precede metadata allocation, with overflow/metadata failure inconsistently surfaced. Fallible construction and checked reserve are available. Raw pointers remain caller-owned and stale after reset. |
| src/backends/{jit/native,aot}/runtime_bridge.rs | Phase 28 already retired generations at exhaustion. Slot index conversion could truncate and allocation of metadata could abort. Growth now checks representability/reservation, retires a vacant slot if recycling fails. |
| src/parsing/cfg_borrow/dataflow.rs | Missing AST spans produce synthetic statement positions. MEM formatting clamps positions to one-based and refines unambiguous source-token move/free sites. Ambiguous HIR spans remain advisory. |
| src/typesystem/value_optimized.rs | Separate raw-pointer reference counting had public pointers and increment-before-overflow checking. Reference construction is now explicit, raw handles private, increments checked before update, and implicit weak release guarded through panic. |
| src/runtime/arc.rs | Raw ARC headers cannot validate an already-freed pointer without reading invalid memory. Unsafe API callers must obey provenance and ownership. |
| Class/object lifetime | Instances now track initialization flags and a lifetime id shared by clones. Constructor failure destroys initialized fields only. Derived destructors run before base destructors. |
| Native coroutine frames | Unused locals previously stayed on the poll stack and were abandoned on suspension. Every declared local now has a frame slot. Returned instances are removed from the frame so completion does not destroy a value the caller still owns. |
| Native cancellation | Cancelling a scope join previously left the spawned task running. Join cancellation and unfinished drop now abort the task so coroutine cleanup releases owned locals. |
| Interpreter cancellation | `scope_spawn` still converts a non-native promise to handle `0`, and awaiting a native sleep blocks the interpreter. The cancellation fixture finished the worker instead of destroying it at cancel. |
| JIT worker destruction | Bridge handle tables were thread-local, so a spawned worker could not destroy an instance. The tables are process-wide. |
| Channels | Queued instance payloads are released when the channel is dropped. A received instance is released after the receiver finishes with it. |

## Limits of verified safety

Strong cycles persist until strong edges are explicitly removed. Existing arena and pool raw pointers carry no generation, so address-only stale aliases after reuse cannot be distinguished. Debug tests establish selected behavior. Miri covered the lifetime unit tests only. AddressSanitizer and ThreadSanitizer were not run. Interpreter cancellation remains incomplete. WASM refuses OS async modules, `spawn`, and `try`/`catch`.
