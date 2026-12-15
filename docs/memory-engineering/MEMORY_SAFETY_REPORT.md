# Memory Safety Report

## Verified (this engineering pass)

- Bump destructor order + panic continuation (phase28_bump + memory/failure)
- Pool double-free / foreign free ignored
- System zero-size reject
- Shared/Weak death; Unique move
- MemoryReport JSON shape
- MEM-E registry explainable
- Cross-engine share/weak/defer differential (interpreter + adesh-jit; AOT when archive links)
- Clippy/CI green on prior Phase 28 head before this pass (re-verify after push)

## Platform notes

- Linux x86_64: primary verification host
- Windows PE Shared exec: cfg-gated elsewhere
- ASan/LSan/Miri: not run in this agent session unless separately executed

## Remaining risks

- Default mimalloc bypasses ProfilingAllocator
- AOT `fileOpen` still JIT-dispatched (`aot_stdlib_builtin_call`)
- MEM-E not yet emitted on all ownership error paths
- Cycle detect is structural best-effort
