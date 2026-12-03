# 11 — HTTP Chunked Streaming Upload

Demonstrates incremental `Transfer-Encoding: chunked` request body streaming (`request_send_chunked`) verified against a local HTTP/1.1 server that decodes the chunked stream.

## Build and Run

```bash
adesh build examples/phase-21-networking/11-http-streaming-upload/main.adesh -o /tmp/ex11_stream_ul
/tmp/ex11_stream_ul

adesh run --njit examples/phase-21-networking/11-http-streaming-upload/main.adesh
adesh run --interpreter examples/phase-21-networking/11-http-streaming-upload/main.adesh
```

## Expected Output

```text
upload_status=200
upload_body=POST /upload alpha-beta-gamma-delta
```

## Configuration & Platform Notes

- Uses an ephemeral local HTTP/1.1 server on `127.0.0.1:0`.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
