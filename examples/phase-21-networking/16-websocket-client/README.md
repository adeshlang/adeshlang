# 16 — WebSocket Client (`ws://` and `wss://`)

Demonstrates establishing both cleartext `ws://` and TLS-encrypted `wss://` WebSocket connections, sending masked text and `PING` frames, receiving replies, and performing an RFC 6455 close handshake.

## Prerequisites

```bash
./examples/phase-21-networking/generate_dev_certs.sh
```

## Build and Run

```bash
adesh build examples/phase-21-networking/16-websocket-client/main.adesh -o /tmp/ex16_ws_client
/tmp/ex16_ws_client

adesh run --njit examples/phase-21-networking/16-websocket-client/main.adesh
adesh run --interpreter examples/phase-21-networking/16-websocket-client/main.adesh
```

## Expected Output

```text
ws=ack:hello-ws
wss=sec-ack:hello-wss
```

## Configuration & Platform Notes

- Run from the repository root so `.certs/localhost.{crt,key}` resolves cleanly.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
