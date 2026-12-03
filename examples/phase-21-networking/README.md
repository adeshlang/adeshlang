# AdeshLang Phase 21 — Production Networking Examples

This directory contains 26 self-contained, production-style AdeshLang networking examples covering TCP, UDP, async DNS, TLS 1.2/1.3, HTTP/1.1, HTTPS, HTTP/2, WebSocket (`ws://` and `wss://`), connection pooling, concurrency, cancellation, timeouts, observability diagnostics, and ATP loopback.

Every example compiles and executes through AdeshLang's native toolchain:
- **Native AOT**: `adesh build examples/phase-21-networking/<dir>/main.adesh -o /tmp/example && /tmp/example` (AdeshLang Lexer/Parser → AST/HIR → Machine IR → `adesh-codegen` → ADOB → `adeshlink` → standalone binary)
- **Native JIT (NJIT)**: `adesh run --njit examples/phase-21-networking/<dir>/main.adesh`
- **Interpreter**: `adesh run --interpreter examples/phase-21-networking/<dir>/main.adesh`
- **WASM / WASI**: Raw OS sockets (`std:net`, DNS, TLS, ATP, …) are refused with `WASM-NET-E001` / `WASI-NET-E001`. Browser Env allows host Fetch/WebSocket bridges (Phase 21.x); WASI Preview 1 refuses `std:http`/`std:websocket` with `WASI-NET-E003`. See `examples/phase-21x-wasm/` and `docs/phase-21x/`.

## TLS Local Test Certificates

Examples that use TLS (`07-https-get`, `14-http2-client`, `15-http2-server`, `16-websocket-client`, `18-tls-client`, `19-tls-server`) load local test PEM files from `examples/phase-21-networking/.certs/localhost.crt` and `examples/phase-21-networking/.certs/localhost.key`. No private keys are committed to the repository. Generate fresh localhost test certificates before running TLS examples directly:

```bash
./examples/phase-21-networking/generate_dev_certs.sh
```

## Automated Verification

Run all 26 examples across Native AOT, NJIT, and Interpreter locally:

```bash
./scripts/run_phase21_examples.sh
# or via Cargo's Rust integration test harness:
cargo test --test phase21_examples_test
```

## Example Index

| # | Directory | Topic | Stdlib Modules |
|---|---|---|---|
| 01 | `01-tcp-client` | Async TCP client connect, nodelay, write/read, shutdown | `std:net` |
| 02 | `02-tcp-server` | Async TCP listener, backlog/limits, multi-client accept, shutdown | `std:net` |
| 03 | `03-tcp-echo` | Full TCP echo client/server round-trip | `std:net` |
| 04 | `04-udp-client` | Async UDP datagram transmission and receipt | `std:net` |
| 05 | `05-udp-server` | Async UDP echo server + client messaging | `std:net` |
| 06 | `06-dns-lookup` | Async DNS lookup, validation, cache hit, invalidation | `std:net:dns` |
| 07 | `07-https-get` | Verified HTTPS GET over TLS with custom CA | `std:http` |
| 08 | `08-http-post-json` | HTTP POST with JSON payload and response inspection | `std:http` |
| 09 | `09-http-custom-headers` | Composable request builder with custom headers & query params | `std:http` |
| 10 | `10-http-streaming-download` | Incremental streaming HTTP response download | `std:http` |
| 11 | `11-http-streaming-upload` | Chunked transfer-encoding streaming upload | `std:http` |
| 12 | `12-http-server` | Async HTTP/1.1 server with text, JSON, and echo routes | `std:http` |
| 13 | `13-http-routing` | Parameterized routing (`{id}`, `:sku`), wildcards, and 404s | `std:http` |
| 14 | `14-http2-client` | HTTP/2 client over TLS (ALPN `h2`) with PING + multiplexing | `std:http` |
| 15 | `15-http2-server` | HTTP/2 server (`h2c` + TLS ALPN `h2`) handling concurrent streams | `std:http` |
| 16 | `16-websocket-client` | WebSocket client (`ws://` and `wss://`) with ping & close | `std:websocket` |
| 17 | `17-websocket-server` | WebSocket server accepting clients and echoing frames | `std:websocket` |
| 18 | `18-tls-client` | TLS client with CA verification, ALPN, and untrusted-cert rejection | `std:crypto:tls`, `std:net` |
| 19 | `19-tls-server` | TLS server with PEM cert/key, ALPN negotiation, encrypted I/O | `std:crypto:tls` |
| 20 | `20-connection-pooling` | HTTP/1.1 keep-alive connection pool reuse and pool metrics | `std:http`, `std:net:diagnostics` |
| 21 | `21-concurrent-http-requests` | Concurrent asynchronous HTTP requests fanned out in parallel | `std:http` |
| 22 | `22-async-networking` | Integrated `std:async` timers/channels with `std:net` + `std:http` | `std:async`, `std:net`, `std:http` |
| 23 | `23-request-cancellation` | Cancellation tokens aborting HTTP requests with `NET-E018` | `std:async`, `std:http`, `std:net` |
| 24 | `24-request-timeouts` | Connect, read, and HTTP request timeout handling | `std:http`, `std:net` |
| 25 | `25-network-diagnostics` | Structured metrics snapshot JSON, counters, and opt-in tracing | `std:net:diagnostics`, `std:http` |
| 26 | `26-atp-loopback` | ATP identity/handshake loopback over the native ATP stack | `ATP` / `std:atp` |
