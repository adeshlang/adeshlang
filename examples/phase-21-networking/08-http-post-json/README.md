# 08 — HTTP POST with JSON Payload

Demonstrates sending an asynchronous HTTP `POST` request with a JSON payload (`http.post_json`) and inspecting the returned status code, `Content-Type` header, and response body.

## Build and Run

```bash
adesh build examples/phase-21-networking/08-http-post-json/main.adesh -o /tmp/ex08_http_post_json
/tmp/ex08_http_post_json

adesh run --njit examples/phase-21-networking/08-http-post-json/main.adesh
adesh run --interpreter examples/phase-21-networking/08-http-post-json/main.adesh
```

## Expected Output

```text
post_status=200
post_ct=application/json
post_body=POST /api/users {"name":"Adesh","phase":21}
```

## Configuration & Platform Notes

- Uses a local ephemeral HTTP/1.1 echo server (`127.0.0.1:0`).
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
