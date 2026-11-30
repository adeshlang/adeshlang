# 21 — Concurrent Asynchronous HTTP Requests

Demonstrates fanning out four concurrent HTTP requests on the shared Phase 20 work-stealing async executor and awaiting all responses without blocking worker threads.

## Build and Run

```bash
adesh build examples/phase-21-networking/21-concurrent-http-requests/main.adesh -o /tmp/ex21_concurrent
/tmp/ex21_concurrent

adesh run --njit examples/phase-21-networking/21-concurrent-http-requests/main.adesh
adesh run --interpreter examples/phase-21-networking/21-concurrent-http-requests/main.adesh
```

## Expected Output

```text
jobs=done-1,done-2,done-3,done-4
```

## Configuration & Platform Notes

- Uses an ephemeral local HTTP/1.1 server on `127.0.0.1:0`.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
