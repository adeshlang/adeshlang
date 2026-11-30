# 02 — Async TCP Server

Demonstrates binding a TCP listener with configurable backlog and connection limits, accepting multiple clients, exchanging framed payloads, and shutting the listener down cleanly.

## Build and Run

```bash
adesh build examples/phase-21-networking/02-tcp-server/main.adesh -o /tmp/ex02_tcp_server
/tmp/ex02_tcp_server

adesh run --njit examples/phase-21-networking/02-tcp-server/main.adesh
adesh run --interpreter examples/phase-21-networking/02-tcp-server/main.adesh
```

## Expected Output

```text
tcp_server_r1=served:client-1
tcp_server_r2=served:client-2
tcp_server_shutdown=0
```

## Configuration & Platform Notes

- Uses ephemeral loopback port `127.0.0.1:0` with backlog `128` and max concurrent connections `64`.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-ASYNC-E001`).
