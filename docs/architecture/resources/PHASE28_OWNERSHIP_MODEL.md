# Phase 28 Ownership Model

> Design record from the time this was built. For what works today, see [status](../../status.md).

## Scope and status

AdeshLang has no garbage collector. Its intended model is compiler-checked ownership, borrowing, moves and deterministic destruction, with explicit shared ownership where needed. Runtime tracking is defensive support for dynamic/interpreter/FFI paths; it is not a substitute for static borrow checking.

This document records the audited model and a focused runtime tracker correction. It does not claim the compiler enforces every invariant in every engine. See the [audit](../../../doc_status/phase-28/PHASE28_AUDIT.md) for engine coverage and remaining work.

## Runtime tracker

`src/utils/memory.rs::OwnershipTracker` stores state in one atomic word. The underlying owner state is retained independently of active immutable and mutable borrow indicators. Public `kind()` reports an active borrow when the owner remains valid, and reports `Moved` or `Poisoned` ahead of borrow state if the value was invalidated while a borrow was active.

The tracker now preserves `Shared` after an immutable borrow ends. Releasing a borrow no longer changes a moved or poisoned value back to `Unique`. Immutable borrow acquisition refuses count overflow instead of wrapping the packed counter.

The runtime tracker can report whether a value is borrowed, valid or movable. Compiler ownership/lifetime analysis must still prevent moves or destruction while a live borrow exists. Runtime call sites need a follow-up audit to ensure failed transitions are surfaced as diagnostics/errors rather than silently ignored.

## Ownership forms

- **Owned/unique:** one location is responsible for the value. A move transfers responsibility and invalidates the source binding.
- **Borrowed shared:** temporary read-only access; multiple shared borrows can coexist.
- **Borrowed mutable:** temporary exclusive access; conflicts with every other active borrow.
- **Shared:** explicit reference-counted ownership through `Shared<T>`. It does not replace ordinary ownership and can leak if strong references form a cycle.
- **Weak:** non-owning observer associated with shared ownership. Upgrade succeeds only while a strong owner remains.
- **Arena/region:** bulk lifetime allocation. Reset/release invalidates every contained allocation, so escape must be prevented by a static or explicit API contract.

## Validation status

Added regressions cover preservation of shared state, no resurrection after move/poison, and borrow-count saturation. The integration cases in `tests/ownership.rs` pass (6/6). The internal saturation test is present in `src/utils/memory.rs` but could not be run through the library unit-test target because it compiles unrelated test-only references to removed/deprecated JIT modules. `cargo check --lib` passes.

The focused slab tests and native lifetime tests also passed earlier in this turn. Full workspace tests remain unverified because test-only CLI/backend references still name removed/deprecated JIT variants and modules.

## Concurrent shared ownership

`Shared<T>` is `Arc`-backed; clones and weak upgrades are atomic. Focused concurrent clone/upgrade tests pass (`tests/phase28_resource_lifecycle.rs`). Weak upgrades never resurrect a destroyed value.

## Strong reference cycles (intended strategy)

AdeshLang has **no GC**. Strong `Shared` cycles are intentional RC leaks unless broken:

1. **Prefer Weak back-edges** at design time (`share` → `weak` for parent/child graphs).
2. **Diagnostic:** `adesh_rt_arc_detect_cycle(handle)` DFS-walks Object/Array payloads for nested Shared-handle edges and returns 1 if `handle` can reach itself.
3. **Explicit break:** `adesh_rt_arc_break_cycle(handle)` nulls nested Shared-handle fields that participate in a cycle involving `handle`. This is an opt-in edge scrub, not collection.
4. After break, dropping the remaining strong refs destroys payloads normally.

Language programs should use Weak for cycles; the ABI helpers exist for tools, tests, and recovery. Automatic cycle collection is **out of scope** for Phase 28.

## Remaining requirements

- Audit every move/borrow/release call site for balanced transitions on errors, panic and early return.
- Give invalid transitions observable results and map them to existing diagnostic codes without duplicating registry entries.
- Verify mutable borrow guard lifetime and error paths through RAII in interpreter/runtime APIs.
- Integrate ownership checks consistently into interpreter, Adesh Native JIT and AOT (Cranelift NJIT is deprecated/removed).
- Complete drop elaboration for partial initialization, composites, moves and all control-flow exits.
- Document FFI ownership transfer for each exported resource API.
- Test the same ownership program and observed destruction trace on all primary engines.
