# Async

Authoritative sources: `src/parsing/async_analysis.rs`, `docs/async-concurrency-guide.md`.

- `async fn` is parsed as an asynchronous function.
- `await` is valid inside an `async fn` or on a `spawn` join handle.
- Promise helpers, microtasks, and timers are documented in the async guide; backend coverage is not identical.

Verify any async change with `adesh check` and, when relevant, `adesh run`.
