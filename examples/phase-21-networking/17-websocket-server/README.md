# 17 — WebSocket Server

Demonstrates an async RFC 6455 WebSocket server accepting HTTP Upgrade handshakes from multiple clients, exchanging text frames, closing cleanly, and shutting down.

## Build and Run

```bash
adesh build examples/phase-21-networking/17-websocket-server/main.adesh -o /tmp/ex17_ws_server
/tmp/ex17_ws_server

adesh run --njit examples/phase-21-networking/17-websocket-server/main.adesh
adesh run --interpreter examples/phase-21-networking/17-websocket-server/main.adesh
```

## Expected Output

```text
ws_srv_1=room:alpha
ws_srv_2=room:beta
ws_srv_shutdown=0
```

## Configuration & Platform Notes

- Uses an ephemeral loopback port on `127.0.0.1:0`.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
