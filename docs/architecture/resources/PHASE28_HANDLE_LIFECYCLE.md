# Phase 28 Handle Lifecycle

> Design record from the time this was built. For what works today, see [status](../../status.md).

## Status

This document describes the implementation added after the initial repository audit. It covers the native JIT and AOT runtime-value slabs only. It does not certify every runtime handle API, resource type, or backend lifecycle.

## Stable logical representation

Bridge handles remain 64-bit logical values; their meaning does not depend on pointer width or address-space layout.

| Bits | Meaning |
|---|---|
| 63–62 | Runtime handle tag (`01`) |
| 61–60 | Handle domain: native JIT `00`, runtime crate `01`, AOT `10` |
| 59–32 | Non-zero 28-bit slot generation |
| 31–0 | Slot index |

The native JIT and AOT bridge slabs validate their own domain before looking up the slot. The runtime crate owns its existing `01` domain. The domain field prevents an AOT handle from accidentally resolving to a native JIT value at the same index and generation (and vice versa). The ABI word remains `u64`; callers must preserve it as an opaque handle and must not truncate it to `usize` on 32-bit targets.

These bits are an internal runtime ABI convention, not a cryptographic capability. A caller able to forge arbitrary tagged integers can still guess a live slot and generation. Public or adversarial FFI boundaries need validation/authentication appropriate to their threat model, plus resource-type checks at each API.

## State transitions

For each bridge slot:

1. Insert stores one `RuntimeValue` and returns a handle for the slot's current non-zero generation.
2. Lookup requires a valid tag, the expected engine domain, an existing slot, a matching generation, and an occupied value.
3. Remove takes the value from the slot. A second removal sees an empty slot and returns no value.
4. If the generation is below `0x0fff_ffff`, removal increments it and returns the slot to the free list.
5. At generation `0x0fff_ffff`, removal retires the slot permanently. It is not wrapped to 1 or reused, so no prior generation for that slot can be revived.
6. The removed `RuntimeValue` is returned to the caller; its Rust-owned payloads are released when that returned value is dropped. This does not itself define source-language destructor ordering for nested Adesh values.

All slot operations remain thread-local and O(1) in the normal case. No global lock was added. Cross-thread handle transfer remains unsupported without a separate protocol.

## Tests added

Unit tests cover, separately for native JIT and AOT:

- stale lookup after slot reuse;
- double removal;
- wrong engine-domain lookup/removal;
- forced generation exhaustion and permanent slot retirement.

The focused command `cargo test --lib handle_slab_tests` passed all six tests after the handle changes. `cargo test --test native_phase19_memory_lifetime_test` passed all five tests. A broader backend-selection test was attempted, but could not compile because concurrent working-tree changes in drop lowering currently have unrelated visibility/type errors; see the current turn summary and build output.

## Process/FD handles (related)

High-level process handles and FD numbers are separate from the JIT/AOT value slabs. They now fail closed on allocator overflow, support idempotent `processRelease`, and can emit lifecycle events through `--trace-resources`. See [PHASE28_RESOURCE_MANAGEMENT.md](PHASE28_RESOURCE_MANAGEMENT.md).

## Remaining work

- Add explicit handle-kind/resource-type validation where operations can receive a handle of the wrong runtime value type.
- Surface slab stale/double-release attempts in the resource-trace counters (currently process/FD oriented).
- Audit every AOT/JIT conversion path for domain preservation and `u64`-to-pointer/integer truncation, especially on 32-bit and WASM targets.
- Test actual cross-engine misuse through exported bridge APIs, not only slab-level domain checks.
- Decide whether duplicate slab algorithms should share a small internal implementation without increasing hot-path indirection or coupling backend lifetimes.
- Add resource destructor ordering and failure behavior; slab removal alone does not satisfy deterministic language-level destruction.
- Add stress and performance benchmarks before making throughput claims.
