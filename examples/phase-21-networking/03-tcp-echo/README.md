# 03 — TCP Echo Client and Server

Full-duplex TCP echo client and server round-trip exchanging multiple messages over a persistent connection before graceful shutdown.

## Build and Run

```bash
adesh build examples/phase-21-networking/03-tcp-echo/main.adesh -o /tmp/ex03_tcp_echo
/tmp/ex03_tcp_echo

adesh run --njit examples/phase-21-networking/03-tcp-echo/main.adesh
adesh run --interpreter examples/phase-21-networking/03-tcp-echo/main.adesh
```

## Expected Output

```text
echo1=msg-one
echo2=msg-two
```

## Configuration & Platform Notes

- Uses ephemeral loopback address `127.0.0.1:0`.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-ASYNC-E001`).
