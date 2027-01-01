# Reference Cycle Management

> Design record from the time this was built. For what works today, see [status](../../status.md).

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

## Weak references to class instances

`weak instance` gives a reference that does not keep a class instance alive, so a
back-edge stored this way does not leak the cycle. `w.is_alive()` tells whether the
instance still lives, and `w.upgrade()` gives the instance or `null`.
`strong_count()` and `weak_count()` are errors on such a reference.

```adesh
class Node { fn init() { this.next = null; this.back = null; } }
let a = new Node();
let b = new Node();
a.next = b;
b.back = weak a;
print(b.back.upgrade() != null);
```

In a program without `share`, `weak w = instance` does the same. Compiled code keeps
the handle of the instance (`crates/adesh-runtime/src/weak_instance.rs`,
`src/backends/common/builtins/weak_instance.rs`); handles are not used again. The
interpreter keeps weak pointers to the parts of the instance
(`src/memory/arc/shared_object.rs`).
