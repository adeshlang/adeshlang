# 12 — Async HTTP/1.1 Server

Demonstrates constructing an HTTP/1.1 server with text, JSON, and echo endpoints, serving concurrent keep-alive requests, and shutting the server down gracefully.

## Build and Run

```bash
adesh build examples/phase-21-networking/12-http-server/main.adesh -o /tmp/ex12_http_server
/tmp/ex12_http_server

adesh run --njit examples/phase-21-networking/12-http-server/main.adesh
adesh run --interpreter examples/phase-21-networking/12-http-server/main.adesh
```

## Expected Output

```text
root=Hello from AdeshLang HTTP/1.1
health={"status":"healthy"}
echo=POST /echo ping
```

## Configuration & Platform Notes

- Binds an ephemeral loopback port `127.0.0.1:0`.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
