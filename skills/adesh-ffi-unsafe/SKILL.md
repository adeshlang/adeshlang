---
name: adesh-ffi-unsafe
description: AdeshLang C/Rust FFI via extern "C" and $cImport, unsafe raw pointers, manual alloc/free, AOT header generation, and Runtime ABI contracts.
---

# AdeshLang FFI & Unsafe Systems

**Authoritative sources:** `docs/compiler-and-runtime/ffi-guide.md`, `docs/architecture/ABI.md`, `docs/architecture/RUNTIME_ABI.md`, `src/backends/aot/runtime_bridge.rs`, `src/runtime/abi/`, `src/runtime/c_runtime/adesh_runtime.c`, `examples/ffi/`, `examples/unsafe/`.

## 1. Calling C Functions (`extern "C"` & `$cImport`)

Note that **`extern "C"` uses `->` for return types** (unlike regular AdeshLang functions which use `:`):

```adesh
extern "C" fn strlen(s: ptr<u8>) -> usize;

extern "C" {
    fn add_int(a: i32, b: i32) -> i32;
}

// Header import
$cImport("mymath.h");
```

- **Interpreter:** only runtime that executes arbitrary `extern` / `$cImport` calls dynamically via `libffi`.
- **AOT:** links against native `.lib`/`.a`/`.so`/`.dll` libraries (`-L <dir> -l <lib>`). Can also emit `.h` headers via `src/backends/aot/cranelift_impl/header_gen.rs`.

## 2. `unsafe`, Raw Pointers & Manual Allocation

```adesh
unsafe {
    let buf = alloc<u8>(100);
    free buf;
}
```

- Low-level manual arenas inside `unsafe`: `region_begin("arena1"); ... region_end("arena1");`.
- Always pair `alloc` with `free` (or guard with `defer`).
- `--embedded` forbids heap allocation, `share`, and `weak` (`AD0004`).

## 3. Runtime ABI & Handle Slab Architecture

- **ABI v1 (`AbiVersion::CURRENT = 1.0.0`):** `src/runtime/abi/` provides unified `Value` / `NanValue` arithmetic & comparison ops (`abi_add`, `abi_add_nan`, etc.).
- **ABI v2 (`src/execution/abi_v2.rs`, `docs/architecture/runtime-abi-v2/`):** Opt-in encode/decode adapters for primitives and opaque handles; full migration of objects/enums/structs/closures/ARC is still pending.
- **AOT/JIT Runtime Bridge (`src/backends/aot/runtime_bridge.rs`):** Exports `extern "C"` `aot_*` functions using a generational `AotHandleSlab` with domain tag `AOT_HANDLE_DOMAIN = 0x2000_0000_0000_0000` (distinct from runtime domain `01` and JIT domain `00`).
- **ARC exports (`src/lib.rs`):** `adesh_rt_arc_{clone,drop,get,new,set,strong_count,weak_count}`, `adesh_rt_weak_{drop,new}`, `adesh_rt_assert_heap_allowed`.
- **Exception trap invariant:** Clear `CURRENT_EXCEPTION` (`backends::common::builtins`) before calling runtime bridge entrypoints and check it afterward so failures never go undetected.
