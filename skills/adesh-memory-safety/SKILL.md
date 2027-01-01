---
name: adesh-memory-safety
description: AdeshLang zero-GC deterministic ownership, move semantics, auto-inferred borrow checking, NLL, explicit ARC (share/strong/weak), region arenas, defer, unsafe, and embedded mode.
---

# AdeshLang Memory Safety & Ownership

**Authoritative sources:** `src/parsing/compile_time_memory_safety/`, `src/parsing/cfg_borrow/`, `src/memory/`, `docs/language/memory-safety-guide.md`, `doc_status/phase-28/`, `doc_status/phase-29/`, `examples/ownership/`, `examples/borrow/`, `examples/borrowing/`, `examples/arc/`, `examples/region/`, `examples/defer/`, `examples/embedded/`.

## 1. Core Model: Zero GC, Deterministic Drop

AdeshLang has **no tracing garbage collector**. Memory is managed deterministically through:
1. **Ownership & move semantics** (single owner per non-copy value; primitives copy, heap/compound values move).
2. **Borrowing** (`&x` — multiple shared borrows OR one exclusive borrow; exclusivity is auto-inferred).
3. **Deterministic drop** (reverse declaration order at scope exit; `DropFlags` for conditional moves & partial field init).
4. **Explicit ARC** (`share`, `strong`, `weak`) for shared ownership.
5. **Scoped regions / arenas** (`region Name { ... }`) for O(1) bulk cleanup.
6. **LIFO `defer { ... }`** for resource cleanup on normal exit, early return, `break`, `continue`, or unwind.
7. **`unsafe { ... }`** for manual `alloc<T>(n)` / `free ptr` and raw pointers.

Small-value optimizations: SSO (strings ≤ 22 bytes) and SAO (arrays ≤ 7 elements) avoid heap allocation.

## 2. Moves & Borrowing

```adesh
// Move vs copy
let arr1 = [1, 2, 3];
let arr2 = arr1;          // arr1 is moved; using arr1 now triggers E0382 / MEM-E001

// Borrowing (NO `&mut` keyword)
let x = 42;
let r = &x;               // shared borrow (or exclusive if mutated, auto-inferred)
```

> **Runtime caveat (`examples/memory_safety/borrowing/exclusive_borrow.adesh`):** Avoid indexing directly through a borrow when targeting runtimes that disallow indexing on borrows; mutate the owned array directly.

## 3. Explicit ARC (`share`, `strong`, `weak`)

```adesh
share data = { name: "Alice", age: 30 };   // strong_count == 1
strong ref1 = data;                        // strong_count == 2
weak handle = data;                        // weak_count == 1 (non-owning)

if handle.is_alive() {
    let maybe = handle.upgrade();          // atomic CAS; never resurrects dropped data
}
```

- Strong cycles leak by design unless broken with `weak` or cycle helpers (`adesh_rt_arc_detect_cycle` / `adesh_rt_arc_break_cycle`).
- Introspection methods (`.strong_count()`, `.weak_count()`, `.is_alive()`, `.upgrade()`) are supported on interpreter/JIT paths.

## 4. Regions (Arenas) & Embedded Mode

```adesh
region MessageArena {
    let buf = [1, 2, 3, 4];
    // References cannot escape this block.
    // ARC (`share`) is forbidden inside regions.
}
```

- `--embedded`: disables heap allocation, `share`, and `weak` (`AD0004`); only stack + static/arena memory is permitted.

## 5. `defer` Cleanup

```adesh
fn process() {
    let h = open_resource();
    defer { h.close(); }     // runs on normal exit, early return, break, continue, throw
    if !h.ready() { return; }
    h.work();
}
```

Multiple `defer` blocks execute in **LIFO** (last-in, first-out) order.

## 6. Compiler Enforcement & Status Honesty

- The **real mandatory memory-safety gate** is `src/parsing/compile_time_memory_safety/mod.rs` (`check_memory_safety_compile_time_in`).
- `src/parsing/unified_safety_pass.rs` is **NOT wired into any compile path** (do not cite it as active enforcement).
- **RAII transform asymmetry:** `cli::parsing::check_ownership_on_ast_with_warnings` runs `memory::raii::transform_ast_with_raii`, while **Native JIT deliberately skips it** because its runtime bridge owns a managed handle heap.
- **Phase 28/29 status:** Linux x86-64 debug passes class/async ownership checks and Miri passes lifetime unit tests, while unified 4-engine handle-lifecycle parity, interpreter structured cancellation, ASan/TSan, fuzzing, and release certification remain partial/pending (`doc_status/phase-28/PHASE28_AUDIT.md`, `doc_status/phase-29/PHASE29_CERTIFICATION.md`).
