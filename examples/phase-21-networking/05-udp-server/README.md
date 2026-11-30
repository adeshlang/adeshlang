# 05 — Async UDP Server

Demonstrates a bidirectional UDP server receiving a datagram on an ephemeral port and replying back to the client endpoint asynchronously.

## Build and Run

```bash
adesh build examples/phase-21-networking/05-udp-server/main.adesh -o /tmp/ex05_udp_server
/tmp/ex05_udp_server

adesh run --njit examples/phase-21-networking/05-udp-server/main.adesh
adesh run --interpreter examples/phase-21-networking/05-udp-server/main.adesh
```

## Expected Output

```text
udp_server_echo=ok
```

## Configuration & Platform Notes

- Uses ephemeral loopback UDP ports on `127.0.0.1:0`.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-ASYNC-E001`).
