# Phase 21 Benchmarks & Stress Results

**Date:** 2026-11-30  
**Branch:** `cursor/phase-21-production-networking-366f`  
**Host Environment:** Linux 6.12.113+ x86-64, Rust `1.100.1` (`--release` profile, LTO default)  
**Benchmark Harness:** `crates/adesh-runtime/tests/phase21_benchmarks_test.rs`

---

## 1. Methodology

All measurements were executed locally over loopback (`127.0.0.1`) against real in-process servers running on AdeshLang's Phase 20 `AsyncRuntime` (epoll reactor + multi-threaded work-stealing executor + `BlockingPool`) — zero external internet dependencies and zero mock transports:

- **Command:**
  ```bash
  cargo test --release -p adesh-runtime --test phase21_benchmarks_test -- --nocapture --test-threads=1
  ```
- **TLS Cipher & PKI:** Ephemeral ECDSA P-256 CA + leaf certificate for `localhost` generated at test startup via `rcgen 0.13`, verified by `rustls 0.23` (`ring` crypto provider, TLS 1.3 negotiated).
- **Warmup & Iteration Policy:** Each benchmark performs a warm connection/lookup before timing (except cold DNS), then averages over the iteration count listed below.
- **No Unsubstantiated Comparisons:** Results below represent AdeshLang's native networking stack on this VM hardware and should not be used to make unverified cross-language speed claims.

---

## 2. Measured Subsystem Latency & Throughput

| Subsystem | Workload | Iterations | Measured Result | Notes |
|---|---|---:|---|---|
| **TCP** | Loopback `connect` + 64 B write/read echo | 50 | **107.7 µs / op** | Non-blocking epoll `TcpConnection` |
| **DNS (cold)** | UDP RFC 1035 query to local DNS server (`bench.local`) | 1 | **460.2 µs** | Full wire query + response parse + cache insert |
| **DNS (warm cache)** | Repeated `AsyncDnsResolver::lookup` hitting TTL cache | 200 | **0.20 µs / lookup** | **~2,301× speedup** over cold query; zero socket I/O |
| **TLS 1.3** | Full TCP connect + `rustls` TLS 1.3 handshake + graceful `close_notify` | 25 | **355.6 µs / handshake** | Real X.509 chain & hostname verification enabled |
| **HTTP/1.1 (unpooled)** | `GET /ping` with `keep_alive = false` (new TCP per request) | 50 | **80.6 µs / req** | Full TCP connect + HTTP/1.1 parse + close |
| **HTTP/1.1 (pooled)** | `GET /ping` with `ConnectionPool` keep-alive reuse | 50 | **34.3 µs / req** | **50/50 reuse hits** (**2.35× speedup**) |
| **HTTP/2 (TLS + ALPN `h2`)** | 32 concurrent multiplexed `GET` streams on 1 TLS connection | 32 streams | **0.64 ms total** (**20.0 µs / stream**, **50,072 req/s**) | Real HPACK encoding + RFC 7540/9113 framing + flow control |
| **WebSocket (RFC 6455)** | 200 masked client→server + unmasked server→client text echo frames | 200 frames | **5.73 ms total** (**28.6 µs / msg**, **34,905 msg/s**) | Real client masking, framing, UTF-8 validation |

---

## 3. Concurrency Stress & Leak Verification

**Test:** `stress_100_concurrent_tcp_and_http_and_cancellation_cleanup` (`crates/adesh-runtime/tests/phase21_benchmarks_test.rs`)

- **Workload:**
  - 100 concurrent async TCP client tasks performing connect + echo + graceful close.
  - 100 concurrent async HTTP/1.1 client requests against an `HttpServer` with `max_open_connections = 256` and active connection pooling.
  - 20 requests cancelled via `AsyncCancellationToken` mid-flight / pre-flight to verify leak-free abort cleanup.
- **Observed Results:**
  - Total elapsed time (release mode): **0.14 s**
  - Active TCP connections before stress test: **0**
  - Active TCP connections after stress test & pool shutdown: **0** (**zero leaked sockets**)
  - `total_http_requests` diagnostics delta: **120** (100 completed + 20 cancelled attempts tracked accurately)
- **Additional Protocol Stress:** `test_phase21_stress_100_concurrent_requests_and_diagnostics` in `crates/adesh-runtime/tests/phase21_web_protocols_tests.rs` passes in **0.40 s** (debug mode) alongside 9 other HTTP/1.1, HTTP/2, HTTPS, and WebSocket integration suites.

---

## 4. Resource Overhead Characteristics

- **Connection Pooling:** Bounded per-host (`default: 16`) and global (`default: 128`) idle limits with `60 s` idle TTL and `300 s` max lifetime prevent unbounded FD growth.
- **DNS Cache:** Bounded `max_entries = 1024`, min/max TTL clamping (`1 s`–`3600 s`), negative caching (`30 s`), and single-flight request deduplication prevent thundering-herd allocation spikes.
- **Diagnostics Overhead:** `NetworkDiagnostics` uses lock-free `AtomicU64` / `AtomicI64` counters; structured event tracing is disabled by default (`set_tracing_enabled(false)`) and bounded by a fixed ring buffer (`256` events) when enabled.
- **Buffer & Parser Caps:** Default limits bound HTTP headers (`64 KiB`), request/response bodies (`16 MiB`), WebSocket frames (`4 MiB`), and UDP datagrams (`65,507 B`).

---

## 5. Reproducibility

```bash
# Release benchmark + stress suite
cargo test --release -p adesh-runtime --test phase21_benchmarks_test -- --nocapture --test-threads=1

# Debug protocol & concurrency integration suites
cargo test -p adesh-runtime --test phase21_foundation_tests --test phase21_web_protocols_tests -- --test-threads=1
```
