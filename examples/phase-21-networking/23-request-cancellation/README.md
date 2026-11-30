# 23 — Request Cancellation

Demonstrates cancelling an HTTP request using a Phase 20 `std:async` cancellation token and verifying deterministic `NET-E018` (`Cancelled`) error reporting and clean resource teardown.

## Build and Run

```bash
adesh build examples/phase-21-networking/23-request-cancellation/main.adesh -o /tmp/ex23_cancel
/tmp/ex23_cancel

adesh run --njit examples/phase-21-networking/23-request-cancellation/main.adesh
adesh run --interpreter examples/phase-21-networking/23-request-cancellation/main.adesh
```

## Expected Output

```text
cancel_failed=true
cancel_code=NET-E018
```

## Configuration & Platform Notes

- Uses a local delayed endpoint (`127.0.0.1:0`).
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-ASYNC-E001` / `WASM-NET-E001`).
