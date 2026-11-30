# 18 — Secure TLS Client and Certificate Rejection

Demonstrates establishing a verified TLS 1.2/1.3 connection with SNI and ALPN negotiation using a custom CA trust anchor, and confirms that default certificate verification strictly rejects untrusted self-signed certificates with a structured `NET-E014`/`NET-E013` error.

## Prerequisites

```bash
./examples/phase-21-networking/generate_dev_certs.sh
```

## Build and Run

```bash
adesh build examples/phase-21-networking/18-tls-client/main.adesh -o /tmp/ex18_tls_client
/tmp/ex18_tls_client

adesh run --njit examples/phase-21-networking/18-tls-client/main.adesh
adesh run --interpreter examples/phase-21-networking/18-tls-client/main.adesh
```

## Expected Output

```text
tls_alpn=h2
tls_ver=ok
tls_reply=verified:confidential
tls_untrusted_rejected=true
tls_err_code=ok
```

## Configuration & Platform Notes

- Uses `rustls` + `ring` (TLS 1.2 / 1.3 only; insecure protocols disabled by default).
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
