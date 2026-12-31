# Interpreter Runtime

- Entry: `src/cli/backends.rs` (`run_with_interpreter`), `src/execution/runtime_core/`.
- Supports the full language surface: OOP, ARC (`share`/`strong`/`weak` introspection), `defer`, Promises/microtasks/timers, decorators, and dynamic FFI (`extern`/`$cImport` via `libffi`).
- Uses recursive evaluation, so `src/main.rs` and `src/testing/mod.rs` spawn threads with large explicit stacks (`64 MiB` for tests).
- Flushes stdout (`stdio::flush_stdout`, `fast_print::flush_fast_buffer`) and calls `std::process::exit(0)` in `main.rs` so background worker threads do not hang exit.
