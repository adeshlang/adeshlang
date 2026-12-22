# Phase 29 implementation report

## Local implementation

- HIR DropPlanner preserves alternative conditional exit state, distinguishes arm cleanup locations, restricts caught-throw cleanup to abandoned scopes, and discovers closures nested in supported expression forms.
- MIR determines definite initialization across CFG edges, tracks whole moves and storage lifetime transitions, and emits ARC releases only where destruction is planned. Field markers remain bookkeeping.
- Common LIR evaluates return expressions before defer, runs fallthrough defers before planned drops, and emits an implicit return for an unterminated fallthrough path.
- Interpreter environment insertion records declaration order and scope reset releases tracked bindings in LIFO order. It continues tracked binding cleanup after a destructor panic.
- Shared copy-on-write dissociates Weak observers when needed. Language Shared payload access now uses synchronized snapshots or replacement, including interpreter formatting, comparison and standard-library consumers. Weak upgrades cannot resurrect a dropped payload, and the implicit weak reference is released even if destruction panics.
- Native ARC rejects stale clones and ID-domain exhaustion, detects root-specific cycles, and scrubs supported array, tuple, object and nested edges under the ARC table lock.
- Arena and pool constructors expose allocation failure with fallible APIs. Pool metadata reservation precedes raw allocation. JIT/AOT handle slab growth and free-list growth now handle allocation failure.
- MEM diagnostics normalize one-based locations, explain unavailable HIR spans, and refine unambiguous move/free sites from source tokens. The existing diagnostic registry test now recognizes MEM-E codes.
- Corrected pre-existing/concurrent BigInt native backend compile errors using the existing machine comparison API, AOT value table and BigInt type/size matches.

## Validation

Windows x86-64 debug library suite: 933 passed, zero failed, one ignored. Windows Interpreter, Adesh Native JIT and Native AOT were actually executed by the Phase 29 ownership fixture. Positive paths, defer order, counts and exit status matched. The negative use-after-move case was rejected with MEM-E001, exit status 1 and matching source locations. Two Phase 29 allocator stress tests passed.

## Development policy

All local and cloud development validation uses debug builds, recorded in the repository AGENTS.md. The initial release build attempt was stopped at the user's request. Release certification remains pending.

## Remaining work

MIR now carries an explicit `DropFlags` state machine for initialized/moved/destroyed aggregate fields, and drop insertion propagates definitely-moved projections across CFG joins. The scheduler now exposes cooperative cancellation and joins explicit task handles without silently reporting success after a panic. These changes make conditional initialization and task abandonment observable, but backend execution of projection-level flags and forced cancellation of non-cooperative foreign work remain open. Concurrent compound Shared updates need explicit synchronization. The optimized Value reference counting surface has also been hardened. Raw-pointer ARC and full compiler ownership coverage require additional audit. The work remains local on the existing branch.
