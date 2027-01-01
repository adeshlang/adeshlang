# Memory Stress Testing

> Design record from the time this was built. For what works today, see [status](../../status.md).

## Suite location

- `tests/memory/{allocation,ownership,stress,failure,resources}.rs`
- Integration binary: `cargo test --test memory`
- Cross-engine: `cargo test --test memory_engineering_differential`
- Phase 28: `phase28_alloc_stress`, `phase28_resource_lifecycle`, `phase28_bump_allocator`

## Iteration knobs

`ADESH_MEM_ITERS` overrides default loop counts in stress tests (default 50k–100k).

## Distinguishes

| Observation | Interpretation |
|-------------|----------------|
| Live bytes → 0 after reset | Correct release |
| Reserved capacity retained | Allocator caching (not a leak) |
| active_shared > 0 after workload | Likely ownership leak |
| Pool available == capacity | Free-list healthy |

## Leak tooling

- Instrumented `MemoryReport` / `ProcessHeapProfile` (opt-in)
- Pool/system unit invariants
- Platform ASan/LSan/Valgrind: optional; not mandatory for every host
