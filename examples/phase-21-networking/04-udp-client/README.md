# 04 — Async UDP Client

Demonstrates non-blocking UDP socket binding, datagram transmission (`udp_send_to`), timed datagram receipt (`udp_recv_from`), and explicit endpoint cleanup.

## Build and Run

```bash
adesh build examples/phase-21-networking/04-udp-client/main.adesh -o /tmp/ex04_udp_client
/tmp/ex04_udp_client

adesh run --njit examples/phase-21-networking/04-udp-client/main.adesh
adesh run --interpreter examples/phase-21-networking/04-udp-client/main.adesh
```

## Expected Output

```text
udp_sent=16
udp_recv=ok
```

## Configuration & Platform Notes

- Binds two ephemeral loopback UDP sockets (`127.0.0.1:0`).
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-ASYNC-E001`).
