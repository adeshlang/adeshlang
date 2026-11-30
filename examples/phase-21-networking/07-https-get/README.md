# 07 — Verified HTTPS GET Request

Demonstrates an end-to-end verified HTTPS (HTTP/1.1 over TLS 1.2/1.3) GET request using a local TLS server and an explicit custom CA trust anchor (certificate and hostname verification remain strictly enabled).

## Prerequisites

Generate local localhost test certificates once from the repository root:

```bash
./examples/phase-21-networking/generate_dev_certs.sh
```

## Build and Run

```bash
adesh build examples/phase-21-networking/07-https-get/main.adesh -o /tmp/ex07_https_get
/tmp/ex07_https_get

adesh run --njit examples/phase-21-networking/07-https-get/main.adesh
adesh run --interpreter examples/phase-21-networking/07-https-get/main.adesh
```

## Expected Output

```text
https_status=200
https_body=https-ok
```

## Configuration & Platform Notes

- Run from the repository root so `examples/phase-21-networking/.certs/localhost.{crt,key}` resolves cleanly.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
