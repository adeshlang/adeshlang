# AdeshLang Explicit ARC (`share`, `strong`, `weak`)

Authoritative sources: `src/memory/arc/`, `src/runtime/arc.rs`, `src/execution/runtime_core/arc_bridge.rs`, `examples/arc/`.

```adesh
share data = { name: "Alice", age: 30 };  // strong_count == 1
strong ref1 = data;                       // strong_count == 2
weak handle = data;                       // weak_count == 1
if handle.is_alive() {
    let upgraded = handle.upgrade();      // atomic CAS; never resurrects dropped data
}
```

- Strong cycles leak by design unless broken with `weak` or `adesh_rt_arc_detect_cycle` / `adesh_rt_arc_break_cycle`.
- ARC is forbidden inside `region` blocks and `--embedded` mode (`AD0004`).
- Introspection (`.strong_count()`, `.weak_count()`, `.is_alive()`, `.upgrade()`) is supported on interpreter/JIT paths.
- Exported runtime symbols (`src/lib.rs`): `adesh_rt_arc_{clone,drop,get,new,set,strong_count,weak_count}`, `adesh_rt_weak_{drop,new}`.
