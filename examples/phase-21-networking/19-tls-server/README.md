# 19 — Secure TLS Server

Demonstrates loading PEM server certificate and private key files into an `AsyncTlsListener`, negotiating ALPN `http/1.1`, serving encrypted bidirectional I/O, and shutting down cleanly.

## Prerequisites

```bash
./examples/phase-21-networking/generate_dev_certs.sh
```

## Build and Run

```bash
adesh build examples/phase-21-networking/19-tls-server/main.adesh -o /tmp/ex19_tls_server
/tmp/ex19_tls_server

adesh run --njit examples/phase-21-networking/19-tls-server/main.adesh
adesh run --interpreter examples/phase-21-networking/19-tls-server/main.adesh
```

## Expected Output

```text
tls_srv_alpn=http/1.1
tls_srv_reply=encrypted-ack:hello-tls-server
tls_srv_close=0
```

## Configuration & Platform Notes

- Private keys are never logged or exposed in diagnostics.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
