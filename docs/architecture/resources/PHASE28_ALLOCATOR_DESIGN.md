# Phase 28 Allocator Design

> Design record from the time this was built. For what works today, see [status](../../status.md).

## Existing allocator families

The repository currently has more than one allocator surface:

- `crates/adesh-runtime/src/allocator/{system,pool,arena}.rs`: a small pointer-oriented system/pool/arena set.
- `crates/adesh-runtime/src/allocator_v2.rs`: a `Layout`-based unsafe allocator trait, tracked system allocator and concurrent bump allocator.
- `src/utils/memory.rs` and `src/memory/`: compiler/interpreter/runtime allocation helpers and policy/region abstractions.

These are not interchangeable APIs. Phase 28 keeps them intact while correctness is audited; unifying them before call-site and ABI mapping would risk breaking runtime and embedded targets.

## Safety rules

- Allocation layouts must be valid and non-zero before calling Rust's global `alloc`/`realloc`.
- Deallocation must use the exact pointer and layout from a prior successful allocation, exactly once.
- A failed non-zero reallocation leaves the original allocation live.
- Arena reset invalidates all pointers allocated from the region; callers must establish that none remain live.
- Pool frees accept only an in-range, chunk-aligned currently allocated slot; duplicate and foreign frees are ignored.
- Raw pointers returned by allocator APIs are not owned Rust references. Callers must establish initialization, aliasing and lifetime rules before dereferencing them.

## Changes in this stage

The pointer-oriented `allocator::SystemAllocator` now rejects size-zero allocation before calling the global allocator. Its `deallocate` and `reallocate` methods are `unsafe` and document the exact pointer/layout preconditions that the previous safe signatures could not express. Reallocation to size zero explicitly frees a valid old allocation and returns null; failed non-zero reallocations retain the original pointer under Rust allocator semantics. No current repository call sites used these methods.

For safe ownership, `SystemAllocator::allocate_owned` returns a unique `SystemAllocation`. It is zero-initialized, dereferences to a byte slice, is non-Clone, and releases its exact allocation layout on Drop. Raw ownership transfer is available only through `unsafe into_raw`, which documents the caller's deallocation obligation.

The language runtime's `BumpAllocator` now aligns returned addresses against the requested layout, stores the exact layout for every chunk, uses checked arithmetic and fallible raw allocation, and keeps a preferred chunk size without assuming all values fit the first chunk. Values allocated through `alloc<T>` have destructor records; reset and drop run them in reverse allocation order before freeing/reusing chunks. A destructor panic is caught so remaining destructors and chunk cleanup still run, then the first panic is resumed when the thread is not already unwinding. `alloc_raw` remains an uninitialized raw allocation API and requires caller-managed initialization/destruction.

Tests cover zero-size allocation, invalid alignment, byte preservation during resize and zero-size release, safe aligned allocation, actual 128-byte bump alignment, reverse-order destruction, arena reset cleanup and destructor-panic continuation. `cargo test -p adesh-runtime allocator::` passed all nine system/pool/arena tests; `cargo test --test phase28_bump_allocator` passed 4/4. `cargo clippy -p adesh-runtime --lib -- -D warnings` also passed.

## Deferred allocator work

- Add fallible constructors for pools/arenas so metadata-vector allocation failure can be reported rather than aborting.
- Validate pool capacity/stride arithmetic and return an explicit allocation error/status.
- Document/encode arena reset lifetime invalidation and add nested-region/escape tests.
- Add statistics behind an opt-in instrumentation interface; current allocator counters do not provide a common source/category/fragmentation report.
- Benchmark system, pool, arena and bump paths before selecting hot-path changes.
- Audit 32-bit and WASM alignment/size behavior and allocator feature combinations.
- Decide whether to retain separate allocator families or converge them through adapters after mapping every public API and target-specific caller.
