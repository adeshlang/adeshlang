# 09 — HTTP Request Builder with Custom Headers and Query Parameters

Demonstrates composing an HTTP request with custom headers (`request_header`), query parameters (`request_query`), and body bytes (`request_body`).

## Build and Run

```bash
adesh build examples/phase-21-networking/09-http-custom-headers/main.adesh -o /tmp/ex09_headers
/tmp/ex09_headers

adesh run --njit examples/phase-21-networking/09-http-custom-headers/main.adesh
adesh run --interpreter examples/phase-21-networking/09-http-custom-headers/main.adesh
```

## Expected Output

```text
hdr_status=200
hdr_body=POST /inspect [X-Custom=adesh-v21] payload-data
```

## Configuration & Platform Notes

- Self-contained local loopback server on `127.0.0.1:0`.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
