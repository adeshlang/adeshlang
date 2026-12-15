# Reference Cycle Management

## Audit

- Runtime ARC: `adesh_rt_arc_*` / weak ABI in `crates/adesh-runtime`
- Language Shared/Weak: `src/utils/memory.rs` (Arc-backed)
- Graph helpers in `src/memory/cycle` are **not** the runtime ARC detector

## Strategy (no GC)

1. Prefer Weak back-edges
2. `adesh_rt_arc_detect_cycle` — DFS on Object/Array nested Shared handles (best-effort structural)
3. `adesh_rt_arc_break_cycle` — null participating nested Shared fields

## Detection quality

**Conservative / best-effort** on handle graphs that store Shared handles in Object/Array payloads. Not a full heap tracer. Concurrent mutation during detect/break can race — treat as stop-the-world tooling/API.

## Tests

`phase28_certification`, `tests/memory/resources.rs`, `phase28_resource_lifecycle`
