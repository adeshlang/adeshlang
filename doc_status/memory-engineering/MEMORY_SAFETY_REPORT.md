# Memory Safety Report

## Verified (this engineering pass)

- Bump destructor order + panic continuation (phase28_bump + memory/failure)
- Pool double-free / foreign free ignored
- System zero-size reject
- Shared/Weak death; Unique move
- MemoryReport JSON shape + allocation_sites
- MEM-E registry + primary ownership emission (MEM-E001–005)
- Cross-engine share/weak/defer differential (interpreter + adesh-jit; AOT when archive links)
- AOT `fileOpen`/`fileRelease` direct C ABI (no `aot_stdlib_builtin_call`)
- Allocation-site profiling opt-in

## Platform notes

- Linux x86_64: primary verification host
- Windows PE Shared exec: cfg-gated elsewhere
- ASan/LSan/Miri: not run in this agent session unless separately executed

## Remaining risks

- Default mimalloc bypasses ProfilingAllocator
- Non-exported AOT stdlib builtins may still need direct ABI exports
- Cycle detect is structural best-effort (not automatic GC)
- Concurrent cycle-break formal proof not claimed
- Language-level arena region lifetime checker still partial
