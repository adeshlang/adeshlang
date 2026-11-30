# 22 — Unified Async Runtime and Networking

Demonstrates Phase 20 `std:async` timers and bounded channels operating seamlessly alongside Phase 21 `std:http` and `std:net` I/O on the single shared native async executor.

## Build and Run

```bash
adesh build examples/phase-21-networking/22-async-networking/main.adesh -o /tmp/ex22_async_net
/tmp/ex22_async_net

adesh run --njit examples/phase-21-networking/22-async-networking/main.adesh
adesh run --interpreter examples/phase-21-networking/22-async-networking/main.adesh
```

## Expected Output

```text
async_ch_status=200
async_http=async-net-pong
async_udp=ok
```

## Configuration & Platform Notes

- Uses ephemeral loopback ports on `127.0.0.1:0`.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-ASYNC-E001` / `WASM-NET-E001`).
