# 15 — HTTP/2 Server (`h2c` and TLS ALPN `h2`)

Demonstrates running both a cleartext prior-knowledge HTTP/2 (`h2c`) server and a TLS ALPN `h2` server with HPACK header compression, request routing, and graceful `GOAWAY` shutdown.

## Prerequisites

```bash
./examples/phase-21-networking/generate_dev_certs.sh
```

## Build and Run

```bash
adesh build examples/phase-21-networking/15-http2-server/main.adesh -o /tmp/ex15_h2_server
/tmp/ex15_h2_server

adesh run --njit examples/phase-21-networking/15-http2-server/main.adesh
adesh run --interpreter examples/phase-21-networking/15-http2-server/main.adesh
```

## Expected Output

```text
h2c=POST /h2c-echo hello-h2c
h2_tls={"protocol":"h2"}
```

## Configuration & Platform Notes

- Run from the repository root so `.certs/localhost.{crt,key}` resolves cleanly.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
