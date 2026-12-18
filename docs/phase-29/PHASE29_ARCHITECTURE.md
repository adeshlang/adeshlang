# Phase 29 architecture

## Ownership contract

AdeshLang preserves exclusive ownership, borrowing, explicit moves, reference counting, and deterministic scope cleanup. Existing arena, bump and pool allocation remain available. There is no tracing collector.

An initialized owned place carries one destruction obligation. A move transfers ownership and clears the source obligation. Control-flow joins require a runtime drop flag when initialization differs between predecessors. An aggregate requires a separate initialized-place state for each owned projection and active enum variant. Constructor cleanup must destroy the initialized prefix. Closures own their transferred captures.

## Implemented pipeline

Phase 19 CFG analysis supplies borrow-state propagation. HIR DropPlanner records statement-keyed cleanup events consumed by common LIR lowering. Conditional arms start from a shared snapshot of the incoming state, with separate normal-exit locations. Caught throws plan cleanup only for the scopes abandoned by the throw. Return expression evaluation and function fallthrough defer order have been corrected in common LIR.

MIR drop insertion now computes definite initialization across reachable CFG predecessors. It clears whole moves and storage death, propagates initialized parameters and call destinations, and emits ARC cleanup through the explicit Drop obligations. ARC copies produce one ArcClone; moves transfer the source. MIR `DropField` still records moved-out bookkeeping. Path-dependent initialization and nested projections require executable drop flags and are an outstanding implementation boundary.

Interpreter environments record binding declaration order and release tracked bindings in reverse order. Existing captured-environment retention, bulk snapshot paths and aggregate field order require further work.

## Shared and Weak

The interpreter language ARC control block serializes payload snapshot and replacement with a mutex. References are opaque to ordinary Rust callers, upgrade observes the atomic strong count, and the implicit weak reference survives through payload destruction and panic. Concurrent compound property updates currently read and replace snapshots, so callers requiring atomic compound mutations need explicit synchronization.

Native runtime handle counts reject cloning a dead or unknown strong handle and never wrap the ARC ID domain. Engine-local handle slabs validate domain, index, occupancy and non-wrapping generation. Metadata allocation failure returns the null handle or retires a vacant slot.

Strong cycles retain their payloads if the edges carry actual owning references. Use Weak back-references or explicitly remove strong edges. Native cycle tools inspect supported nested handle-valued fields, detect whether a root reaches itself and scrub only its outgoing edges that can return to it. The native value representation currently includes integer-encoded handle edges; cycle scrubbing alone does not account for all owning reference transfers. No automatic cycle collection is provided.
