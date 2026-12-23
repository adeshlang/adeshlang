# Execution backends

Active backends: Interpreter (default), Native JIT (`njit`), AOT, and WASM. See `docs/backends-guide.md` and `CURRENT_STATE.md`.

Legacy `--bytecode` / `--vm` flags were removed and fail fast. Feature coverage is not identical across backends.
