# Memory Architecture

> Design record from the time this was built. For what works today, see [status](../../status.md).

Updated: 2026-12-15

## Map (actual repository)

```
Language allocation / values
        |
        v
Ownership analysis (HIR/MIR DropPlanner, borrow)
        |
        v
MIR / LIR drop + ownership ops
        |
        +---- Interpreter  --> backends/common/heap + utils Shared/Unique
        +---- Adesh Native JIT --> runtime_bridge / adesh_rt_alloc_*
        +---- Native AOT --> aot_alloc / tracked alloc / ARC ABI
        |
        v
Runtime allocation surfaces (parallel, not unified)
        +---- utils/memory: Bump, Arena, SSO, SAO, MemoryReport, ProfilingAllocator
        +---- src/memory: DynamicAllocator, policy, ArcManager, graph cycle helpers
        +---- adesh-runtime allocator/: System, Pool, Arena
        +---- adesh-runtime allocator_v2: Layout Allocator trait + bump
        +---- resource_trace (opt-in process/FD)
        |
        v
Deallocation / Drop / resource release / Weak death
```

## Key files

- `src/utils/memory.rs` — SSO/SAO, BumpAllocator, Arena, Shared/Weak/Unique, MemoryReport, ProfilingAllocator
- `crates/adesh-runtime/src/allocator/{system,pool,arena}.rs`
- `crates/adesh-runtime/src/allocator_v2.rs`
- `crates/adesh-runtime/src/lib.rs` — `adesh_rt_arc_*`, tracked alloc, cycle detect/break
- `src/backends/common/heap/mod.rs` — program heap for interpreter/JIT
- `src/cli/memory_stats.rs` — CLI reporting

## Constraints

- No mandatory GC; strong Shared cycles leak unless Weak/break.
- Arena reset invalidates pointers; destructors run first (panic-safe continuation).
- Multiple allocator families remain intentional; unify only with ABI mapping.
