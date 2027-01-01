# Memory Compaction Research

> Design record from the time this was built. For what works today, see [status](../../status.md).

## Conclusion

**Do not implement a moving/compacting GC or general heap relocator** under current architecture.

## Why

- Raw pointers from bump/arena/system allocators are exposed to JIT/AOT code
- FFI and `aot_alloc` registries assume pointer stability
- Shared/Unique hold direct Arc/Box addresses
- Interpreter `unsafe_heap` and native tracked allocs use absolute addresses
- Relocating would require universal handle indirection + stackmap updates across Interpreter, Adesh JIT, and AOT

## Safer alternatives (recommended)

1. Size-class / pool improvements (measurable via allocator_bench)
2. Free-list / pool reuse (already in PoolAllocator)
3. Arena reset/reuse for scoped lifetimes
4. Optional handle tables for *new* object categories only
5. Non-moving fragmentation reduction (grouping, large-object path)

## Future compaction only if

- Handle indirection for that category is mandatory and universal
- FFI never observes interior pointers
- JIT/AOT emit barriers/stack maps
- Benchmarks show material win

Status: **research only** — no moving implementation shipped.
