---
name: adesh-async-concurrency
description: AdeshLang async/await, Promises, timers, spawn, channels, async sync primitives (Phase 20), and Rayon-backed Parallel module.
---

# AdeshLang Async & Concurrency

**Authoritative sources:** `src/runtime/scheduler/`, `src/parsing/async_analysis.rs`, `docs/language/async-concurrency-guide.md`, `doc_status/phase20/`, `examples/async/`, `examples/timers/`, `examples/parallel/`, `examples/Libraries/concurrency/`.

## 1. `async` / `await` & `Promise`

```adesh
async fn compute(x: i64): i64 {
    return x * 2;
}

async fn run() {
    let p = Promise(fn(resolve, reject) {
        resolve(21);
    });
    let val = await p;
    let res = await compute(val);
    print(res);
}
```

- `await` outside an `async` function fails at compile time (`AD0003`).
- Promise combinators: `Promise.all([...])`, `Promise.race([...])`, `Promise.any([...])`, `Promise.allSettled([...])`, `.then(...)`, `.catch(...)`.
- Timers: `setTimeout`, `setInterval`, `clearTimeout`, `clearInterval` (`examples/timers/timers_combined.adesh`).

## 2. Phase 20 Native Async (`std:async`, `std:sync`, `std:channel`)

- **`std:async`:** cooperative coroutine/executor runtime (`epoll` on Linux; IOCP on Windows).
- **`std:sync`:** `AsyncMutex`, `AsyncRwLock`, `AsyncSemaphore`, `AsyncNotify`, `AsyncBarrier`, `AsyncOnceCell`.
- **`std:channel`:** `bounded`, `unbounded`, `oneshot`, `broadcast`.
- **NJIT auto-routing:** When `ADESH_JIT_BACKEND` is unset, Native JIT automatically routes `async fn` and networking imports to the **Adesh Native JIT** engine (`doc_status/three-engine-audit/NATIVE_JIT_ARCHITECTURE.md`).

## 3. Data Parallelism (`Parallel`)

```adesh
import Parallel;
let items = [1, 2, 3, 4, 5];
let total = Parallel.sum(items);
Parallel.forEach(items, fn(x) { print(x); });
```

Backed by Rayon (`map`, `filter`, `reduce`, `forEach`, `sort`, `sum`, `dot`, `scope`/`join`).

## 4. Backend Gaps & Caveats

- **WASM (`wasm32-unknown-wasi` / `wasm32-unknown-unknown`):** Pure `async`/`await` state machines work, **but** OS networking, `spawn`, and `try`/`catch` fail with `WASM-ASYNC-E001` / `WASM-NET-E001`.
- **Interpreter:** Supports promises, microtasks, and timers; structured cancellation is still tracked as pending in Phase 29 (`doc_status/phase-29/PHASE29_CERTIFICATION.md`).
- **Send/Sync:** Internal `TraitId::{Send, Sync}` live in `src/typesystem/traits/mod.rs` (no `trait` keyword in surface syntax).
