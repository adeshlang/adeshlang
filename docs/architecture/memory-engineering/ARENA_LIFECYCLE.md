# Arena Lifecycle

> Design record from the time this was built. For what works today, see [status](../../status.md).

## Surfaces

1. `utils::memory::Arena` / `BumpAllocator` — language tooling + thread-local helpers
2. `adesh_runtime::allocator::ArenaAllocator` — native runtime arena
3. `allocator_v2` bump — Layout-based concurrent-capable design path

## Guarantees

- `reset` / Drop run destructors in reverse allocation order
- Destructor panic: catch, continue peers, resume first panic if not already unwinding
- Alignment honored via Layout / align parameters
- Generation counter on utils Arena increments on reset

## Safety

- Pointers into arena are invalid after reset (MEM-E003 / MEM-E006)
- No compile-time region lifetime checker for language syntax yet — runtime discipline required
- Nested arenas: independent; child must not outlive parent by convention

## Tests

`tests/memory/allocation.rs`, `tests/phase28_bump_allocator.rs`, `tests/memory` legacy arena test
