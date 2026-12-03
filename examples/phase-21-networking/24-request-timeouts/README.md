# 24 — Request Timeouts

Demonstrates configuring a per-request deadline (`http.request_timeout`) against a slow endpoint and verifying structured timeout error propagation (`NET-E007` / `NET-E008`).

## Build and Run

```bash
adesh build examples/phase-21-networking/24-request-timeouts/main.adesh -o /tmp/ex24_timeout
/tmp/ex24_timeout

adesh run --njit examples/phase-21-networking/24-request-timeouts/main.adesh
adesh run --interpreter examples/phase-21-networking/24-request-timeouts/main.adesh
```

## Expected Output

```text
timeout_failed=true
timeout_code=ok
```

## Configuration & Platform Notes

- Uses a local delayed endpoint (`127.0.0.1:0`) with a 400 ms server delay and 50 ms client timeout.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter.
  Reads timeout codes via host-bridged `std:net:diagnostics.last_error` (WASM/WASI compile OK).
