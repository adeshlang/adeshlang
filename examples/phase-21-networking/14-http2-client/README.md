# 14 — HTTP/2 Client with ALPN TLS Negotiation and Multiplexed Streams

Demonstrates connecting to an HTTP/2 server over TLS with ALPN `h2` negotiation, sending a `PING` frame, and multiplexing three concurrent HTTP/2 streams over one shared connection.

## Prerequisites

```bash
./examples/phase-21-networking/generate_dev_certs.sh
```

## Build and Run

```bash
adesh build examples/phase-21-networking/14-http2-client/main.adesh -o /tmp/ex14_h2_client
/tmp/ex14_h2_client

adesh run --njit examples/phase-21-networking/14-http2-client/main.adesh
adesh run --interpreter examples/phase-21-networking/14-http2-client/main.adesh
```

## Expected Output

```text
h2_ping=1
h2_s1=h2-item-1
h2_s2=h2-item-2
h2_s3=h2-item-3
```

## Configuration & Platform Notes

- Run from the repository root so `.certs/localhost.{crt,key}` resolves cleanly.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
