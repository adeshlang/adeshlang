# AdeshLang Async & Concurrency

Authoritative sources: `src/runtime/scheduler/`, `src/parsing/async_analysis.rs`, `docs/language/async-concurrency-guide.md`, `doc_status/phase20/`, `examples/async/`, `examples/parallel/`.

- `async fn f(): i64 { return await compute(); }`
- `await` outside an `async` function fails at compile time (`AD0003`).
- `Promise(fn(resolve, reject) { ... })`, `.then(...)`, `.catch(...)`, `Promise.all/race/any/allSettled`.
- Timers: `setTimeout`, `setInterval`, `clearTimeout`, `clearInterval`.
- Phase 20 native modules: `std:async` (`epoll` Linux / IOCP Windows), `std:sync` (`AsyncMutex`, `AsyncRwLock`, `AsyncSemaphore`, `AsyncNotify`, `AsyncBarrier`, `AsyncOnceCell`), `std:channel` (`bounded`, `unbounded`, `oneshot`, `broadcast`).
- Rayon data parallelism: `import Parallel;` (`map`, `filter`, `reduce`, `forEach`, `sort`, `sum`, `dot`).
- NJIT auto-routing: when `ADESH_JIT_BACKEND` is unset, async/networking imports route to **Adesh Native JIT**.
- WASM caveat: pure `async`/`await` works, but OS networking/`spawn`/`try-catch` fail with `WASM-ASYNC-E001` / `WASM-NET-E001`.
