# 01 — Async TCP Client

Demonstrates asynchronous TCP connection establishment, `TCP_NODELAY` configuration, peer/local address inspection, timed writes/reads, and graceful shutdown using `std:net`.

## Build and Run

```bash
# Native AOT (adesh-codegen -> ADOB -> adeshlink -> standalone executable)
adesh build examples/phase-21-networking/01-tcp-client/main.adesh -o /tmp/ex01_tcp_client
/tmp/ex01_tcp_client

# Native JIT
adesh run --njit examples/phase-21-networking/01-tcp-client/main.adesh

# Interpreter
adesh run --interpreter examples/phase-21-networking/01-tcp-client/main.adesh
```

## Expected Output

```text
tcp_client_nodelay=0
tcp_client_sent=16
tcp_client_reply=PONG:PING-FROM-CLIENT
tcp_client_addrs=ok
```

## Configuration & Platform Notes

- Binds an ephemeral loopback listener (`127.0.0.1:0`) so no external server or fixed port is required.
- Supported on Linux (`epoll`), macOS (`kqueue`), and Windows (`IOCP`) across Native AOT, NJIT, and Interpreter.
- Rejected on WASM with structured error `WASM-ASYNC-E001`.
