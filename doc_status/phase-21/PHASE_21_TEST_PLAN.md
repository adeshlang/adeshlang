# Phase 21 Test Plan

All core tests must be **deterministic and runnable offline against local test fixtures** (ephemeral ports `127.0.0.1:0` / `[::1]:0`, local `rcgen` TLS certificates, local mock UDP DNS server, local HTTP/1.1, HTTP/2, and WebSocket servers). No core test may depend on public internet hosts.

---

## 1. Unit Tests (`crates/adesh-runtime`)

- **Error model**: `NetworkErrorKind` codes (`NET-E001`..`NET-E020`), OS error preservation, thread-local last-error retrieval, secret-free display formatting.
- **Address & URL parsing**: IPv4, IPv6 (`[::1]:8080`), invalid host/port, percent-encoding validation, query parameter encoding.
- **DNS**: Hostname validation (valid/invalid labels, length limits), RFC 1035 wire encode/decode (A, AAAA, CNAME, compression pointers, loop/truncation rejection), TTL positive & negative cache expiration, capacity eviction, cache invalidation.
- **Socket config**: `SocketConfig` validation & defaults.
- **HTTP/1.1 parser & encoder**: Request/response parsing, chunked encoding/decoding, trailers, redirect method semantics (301/302/303/307/308), cross-origin sensitive header stripping (`Authorization`, `Cookie`).
- **HTTP/2 codec**: HPACK static/dynamic/Huffman encode & decode, frame header/flag parsing, flow-control window math, invalid frame/size rejection.
- **WebSocket codec**: RFC 6455 accept key calculation, client masking / unmasking, fragmentation reassembly, UTF-8 validation, close code validation, invalid opcode/reserved-bit/oversized rejection.
- **Diagnostics**: Atomic counters, latency tracking, trace redaction of sensitive headers.

---

## 2. Integration Tests (`crates/adesh-runtime/tests/phase21_networking_tests.rs`)

- **TCP**: Client/server echo (IPv4 & IPv6), partial reads/writes, socket options (`nodelay`, `reuse_addr`, buffers), peer/local addresses, connection refused, unexpected EOF, connect/read/write timeouts, cancellation, server max-connection limit, graceful shutdown with active clients.
- **UDP**: IPv4 & IPv6 send/recv with payload + sender address, oversized datagram rejection, cancellation, timeout.
- **DNS**: Local mock UDP DNS server testing A, AAAA, CNAME resolution, cache hit/miss metrics, TTL expiration, negative caching, invalid hostname error, malformed DNS packet rejection, concurrent single-flight deduplication (10+ simultaneous callers → 1 wire query), DNS timeout.
- **TLS**: Local `rcgen` CA + leaf certificates testing:
  - Valid cert + hostname match (TLS 1.2/1.3)
  - Expired certificate rejection
  - Hostname mismatch rejection
  - Untrusted CA rejection
  - Invalid/corrupted certificate chain rejection
  - Malformed handshake rejection
  - Handshake timeout & cancellation
  - ALPN negotiation (`h2`, `http/1.1`)
  - Graceful `close_notify` shutdown
- **HTTP/1.1**:
  - Client GET/POST/PUT/PATCH/DELETE/HEAD/OPTIONS + JSON + form data + custom headers + query params
  - Chunked transfer encoding & large streaming download/upload (incremental chunks)
  - Redirect chains (301/302/303/307/308), max-redirect limit, cross-origin `Authorization` header stripping
  - Connection pool reuse (keep-alive counter verification), idle timeout eviction, stale connection recovery, per-host limits, pool shutdown
  - HTTP server routing, concurrent clients, keep-alive, request timeout, graceful shutdown
- **HTTP/2**:
  - TLS ALPN `h2` negotiation & automatic fallback to `http/1.1`
  - Cleartext `h2c` & TLS `h2` multiplexed concurrent streams over 1 TCP/TLS connection
  - Large body flow-control (`WINDOW_UPDATE`)
  - Stream cancellation (`RST_STREAM`) without breaking sibling streams
  - Graceful connection shutdown (`GOAWAY`)
  - Invalid frame / protocol error handling
- **WebSocket**:
  - `ws://` and `wss://` (TLS) client/server handshake, text & binary messages, multi-frame fragmentation, Ping/Pong, Close handshake & codes, multi-client broadcast, oversized message rejection, invalid opcode/UTF-8 rejection, cancellation & timeout.

---

## 3. Security Tests

- Request smuggling rejection: `Content-Length` + `Transfer-Encoding` combined, duplicate conflicting `Content-Length`, bare CR/LF header injection, obs-fold, whitespace before colon, oversized headers, oversized bodies, invalid chunk sizes.
- TLS negative suite (expired, untrusted, wrong host, malformed handshake) confirming zero silent bypasses.
- DNS malformed/truncated/pointer-loop response rejection.
- WebSocket unmasked client frame rejection on server, masked server frame rejection on client, oversized frame rejection, invalid UTF-8 rejection.
- Diagnostics secret redaction verification (`Authorization`, `Cookie`, private keys never appear in trace events or error strings).

---

## 4. Stress & Resource-Leak Tests

- 100+ concurrent TCP clients against one async TCP server.
- 100+ concurrent HTTP/1.1 requests through a bounded connection pool.
- 64+ concurrent multiplexed HTTP/2 streams on a single connection.
- Concurrent WebSocket clients exchanging messages.
- Repeated rapid cancellation during connect, read, write, TLS handshake, and HTTP body streaming, verifying active connection & handle counts return to zero.
- Repeated server startup/shutdown cycles.

---

## 5. Multi-Backend & Native Toolchain E2E Tests (`tests/phase21_backend_parity_test.rs` & `tests/phase21_examples_test.rs`)

- **Native AOT**: Full `adesh build` (Source → AST → HIR → Machine IR → Native Codegen → ADOB → `StdlibAdobBuilder` → `adeshlink` + `libadesh_runtime.a` → standalone native executable) executed as an independent OS process for TCP, UDP, DNS, TLS, HTTP/1.1, HTTP/2, WebSocket, cancellation/timeouts, and diagnostics.
- **Native JIT (NJIT)**: `adesh run --njit` executing the same AdeshLang networking programs.
- **Interpreter**: `adesh run --interpreter` executing the same AdeshLang networking programs.
- **WASM**:
  - `src/backends/wasm/compiler.rs`: verifies structured `WASM-NET-E001` diagnostics for OS-only raw sockets/servers and verifies host networking import emission.
  - `crates/adesh-wasm`: verifies `wasm32-unknown-unknown` compilation and browser host networking bridge exports.
- **Automated Example Suite**: Compiles and executes all 25 examples in `examples/phase-21-networking/` with automated local test servers, temporary ports, and temporary TLS certificates.
- **Full Regression Suite**: Runs existing Phase 20, compiler, linker, stdlib, and WASM test suites plus `cargo fmt --check` and `cargo clippy --workspace --all-targets --all-features -- -D warnings`.
