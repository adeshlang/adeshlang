# Fragmentation Analysis

> Design record from the time this was built. For what works today, see [status](../../status.md).

## Implemented

### Bump (`MemoryReport`)

- `bump_live_bytes`, `bump_reserved_bytes`
- `bump_fragmentation_bp = unused * 10000 / reserved` (0 if reserved==0)
- Internal fragmentation estimate only (unused capacity in chunks)

### Pool (`PoolFragmentation`)

- Reserved / live / free bytes and slot counts
- `external_fragmentation_bp` is **always 0** for fixed-size pools (free slots are interchangeable for the only size class)
- Internal waste: stride padding to 16-byte alignment
- The general-heap indicator `1 - largest_free/total_free` is **not** applied to pools (it would falsely treat N equal free slots as fragmented)

## Not claimed

- Exact external fragmentation for system/mimalloc heaps (layout unavailable)
- Process-wide fragmentation percentage

## Workloads

See `tests/memory/allocation.rs` and `benches/allocator_bench.rs`.
