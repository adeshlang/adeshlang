# Phase 29 implementation report

## Local implementation

- Class and object instances carry lifetime identifiers and field-initialization flags equivalent to MIR `DropFlags`. Destruction consumes only initialized fields, exactly once, in reverse declaration order. Incomplete construction skips the failing class destructor and runs completed base destructors.
- Interpreter, native JIT, AOT, and WASM class paths destroy derived instances before bases and release nested owned fields after the owner.
- Compile-time checks reject use-after-move of instances, including through closures, borrows held across `await` (`ASYNC-E003`), and spawn of a borrowed receiver or `this` (`ASYNC-E004`).
- Native coroutines keep every declared local in the frame so an owned value survives suspension. Completion releases owned locals and forgets a returned instance so frame drop does not destroy it. An uncaught coroutine throw cleans locals and reports panic status. Coroutine throws stay on the cooperative path because poll is `extern "C"`.
- Adesh JIT bridge tables are process-wide so a spawned worker can destroy an instance created on another thread.
- Interpreter async calls release the function environment on every exit, retaining a returned instance.
- Channel payloads use owned ABI words. Dropping a channel releases a queued instance. Received handles are released after use.
- Native scope cancellation aborts spawned tasks so coroutine drop runs. Interpreter `scope_spawn` still receives promise values as handle `0`, and interpreter `await` of a native sleep blocks the interpreter, so interpreter scope cancellation does not stop the worker.
- Earlier Phase 29 work remains: definite initialization, ARC release obligations, Shared/Weak resurrection refusal, and allocator failure handling.

## Validation

Linux x86-64 debug: compiler library 947 passed and 1 ignored, class/async safety 21 passed, ownership execution 3 passed, ownership stress 2 passed, `adesh-runtime` library 166 passed. The scheduler drop test was updated to match `TaskHandle` drop, which cancels and detaches. Interpreter, NJIT, Adesh JIT, and AOT matched on the native class and async cases listed in the test matrix. Native cancellation printed `start`, `d`, `joined`. The interpreter cancellation fixture printed `joined`, `start`, `end`, `d`. WASM matched the class cases it accepts and refused unsupported async, channel, spawn, and `try`/`catch` programs. Miri passed the lifetime unit tests. Clippy with warnings denied and rustfmt check passed.

## Development policy

All local and cloud development validation uses debug builds. Release certification remains pending and was not started.

## Remaining work

Interpreter structured cancellation, sanitizer runs, broader Miri coverage, macOS and Windows class/async execution, and release certification remain open. Strong object cycles still require explicit Weak edges or edge removal. The work is on `cursor/phase29-class-async-memory-4fc1`.
