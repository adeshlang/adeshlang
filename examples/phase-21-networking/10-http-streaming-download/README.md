# 10 — HTTP Streaming Download

Demonstrates incremental streaming HTTP response reads (`request_send_streaming` + `stream_read_chunk`) with bounded chunk sizes and EOF detection.

## Build and Run

```bash
adesh build examples/phase-21-networking/10-http-streaming-download/main.adesh -o /tmp/ex10_stream_dl
/tmp/ex10_stream_dl

adesh run --njit examples/phase-21-networking/10-http-streaming-download/main.adesh
adesh run --interpreter examples/phase-21-networking/10-http-streaming-download/main.adesh
```

## Expected Output

```text
stream_status=200
stream_c1=CHUNK-AAA-
stream_c2=CHUNK-BBB-
stream_c3=CHUNK-CCC
stream_eof_empty=true
```

## Configuration & Platform Notes

- Uses an ephemeral local HTTP/1.1 server on `127.0.0.1:0`.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
