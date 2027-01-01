# Phase 21 Architecture — Production Networking & Secure Web Ecosystem

> Design record from the time this was built. For what works today, see [status](../../status.md).

## 1. Design Goals & Principles

1. **Single Async Runtime**: Every asynchronous networking subsystem runs directly on the Phase 20 Native Async Runtime (`crates/adesh-runtime/src/async_rt/` — `AsyncRuntime`, `IoReactor`, `TimerReactor`, `AsyncCancellationToken`, `BlockingPool`). No second async runtime (no `tokio`) is introduced.
2. **True Native Toolchain Integration**: All networking modules compile through AdeshLang's full native pipeline (`Source → Lexer/Parser → AST → HIR → Machine IR → Native Codegen → ADOB → StdlibAdobBuilder → adeshlink + libadesh_runtime.a → Native Executable`), as well as Native JIT (NJIT), Interpreter, and host-capable WASM.
3. **Security by Default**: TLS uses audited `rustls 0.23` (`ring` crypto provider), TLS 1.2/1.3 only, strict certificate chain + hostname verification enabled by default, hardened RFC 9112/9113/6455 protocol parsers, bounded limits on every buffer/cache/pool, and zero secret logging.
4. **Cross-Platform & Modular**: OS specifics stay isolated behind internal platform adapters (`epoll` on Linux, `kqueue` on macOS, `IOCP`/WinSock2 on Windows, host ABI on WASM), keeping public APIs clean and future-ready for embedded targets.

---

## 2. Layered Networking Architecture

```text
AdeshLang Application (.adesh)
        |
        v
AdeshLang Standard Library (src/stdlib/ + native std:* module dispatch)
        +-- std:net              (TCP, UDP, socket options, addresses, errors)
        +-- std:net:dns          (Async DNS resolution, TTL cache, single-flight dedup)
        +-- std:crypto:tls       (TLS client/server, cert verification, ALPN)
        +-- std:http             (HTTP/1.1 client/server, streaming, redirects, pool, HTTP/2)
        +-- std:websocket        (WebSocket ws:// and wss:// client/server)
        +-- std:net:diagnostics  (Metrics snapshots, tracing ring buffer)
        |
        v
Unified C-ABI / Handle Boundary (crates/adesh-runtime/src/net/c_abi.rs)
        +-- Generation-safe opaque handles (i64)
        +-- Thread-local structured last-error (code, category, OS errno, message)
        +-- Bidirectional NJIT/AOT string-handle bridge
        |
        v
Transport Abstraction (crates/adesh-runtime/src/net/transport.rs)
        +-- AsyncStream / AsyncRead / AsyncWrite
        +-- AsyncDatagram
        +-- Connection / Listener / SecureStream
        +-- ConnectionState / SocketConfig / NetworkError
        |
        v
Phase 20 Native Async Runtime (crates/adesh-runtime/src/async_rt/)
        +-- Executor & BlockingPool
        +-- IoReactor (epoll / kqueue / IOCP)
        +-- TimerReactor (deadlines, timeouts)
        +-- AsyncCancellationToken & AsyncTaskScope
        |
        v
Platform & Host Backends
        +-- Linux   (POSIX sockets, epoll, getaddrinfo, /etc/ssl certs)
        +-- Windows (WinSock2, IOCP, getaddrinfo, crypt32.dll trust store)
        +-- macOS   (BSD sockets, kqueue, getaddrinfo, Security.framework trust store)
        +-- WASM    (Browser Fetch & WebSocket host ABI + structured WASM-NET-E001 errors)
```

---

## 3. Core Subsystems

### 3.1 Transport Abstractions & Error Model (`crates/adesh-runtime/src/net/`)

- **`error.rs`**:
  - `NetworkErrorKind` enum with stable public error codes (`NET-E001` through `NET-E020`):
    - `DnsError` (`NET-E001`), `ResolveFailed` (`NET-E002`), `InvalidAddress` (`NET-E003`)
    - `ConnectionRefused` (`NET-E004`), `ConnectionReset` (`NET-E005`), `BrokenPipe` (`NET-E006`)
    - `ConnectionTimeout` (`NET-E007`), `ReadTimeout` (`NET-E008`), `WriteTimeout` (`NET-E009`)
    - `ReadError` (`NET-E010`), `WriteError` (`NET-E011`), `UnexpectedEof` (`NET-E012`)
    - `TlsError` (`NET-E013`), `CertificateError` (`NET-E014`)
    - `HttpError` (`NET-E015`), `HttpProtocolError` (`NET-E016`)
    - `WebSocketError` (`NET-E017`), `Cancelled` (`NET-E018`)
    - `ResourceLimitExceeded` (`NET-E019`), `UnsupportedOperation` (`NET-E020`)
  - Preserves underlying OS `raw_os_error` and diagnostic context (never secrets).
  - Thread-local `last_network_error()` exposed over C-ABI (`net.last_error_code()`, `net.last_error_message()`).
- **`transport.rs`**:
  - Traits: `AsyncStream` (`AsyncRead + AsyncWrite + Send + Unpin`), `AsyncDatagram`, `Connection`, `Listener`, `SecureStream`.
  - Types: `ConnectionState` (`Connecting`, `Connected`, `ShuttingDown`, `Closed`, `Faulted`), `SocketConfig` (`reuse_addr`, `nodelay`, `keepalive_secs`, `recv_buffer_size`, `send_buffer_size`, `ipv6_only`, `backlog`, `connect_timeout_ms`, `read_timeout_ms`, `write_timeout_ms`, `broadcast`, `multicast_ttl`), `NetStream` (unified enum over `Tcp(AsyncTcpStream)` and `Tls(Box<AsyncTlsStream>)` for zero-cost protocol layering).

### 3.2 Async TCP & UDP (`crates/adesh-runtime/src/net/tcp_udp.rs`)

- **TCP Client**: Non-blocking connect (IPv4/IPv6 + hostname via async DNS), pre-connect socket configuration via `socket2`, connect/read/write timeouts via `TimerReactor`, cancellation via `AsyncCancellationToken`, partial read/write loops (`read`, `read_exact`, `write`, `write_all`, `flush`), graceful `shutdown(Read|Write|Both)`, `peer_addr()`, `local_addr()`, `state()`.
- **TCP Server**: Configurable bind (`0.0.0.0`, `127.0.0.1`, `[::1]`, `[::]`), `SO_REUSEADDR`, configurable backlog, `max_connections` enforcement via semaphore/atomic counter, per-connection timeout defaults, cancellable `accept()`, graceful shutdown waking pending accepts.
- **UDP**: IPv4 and IPv6 `bind`, `send_to(addr, data)`, `recv_from(max_bytes)` returning `(bytes, peer_addr)`, `set_broadcast`, `join_multicast_v4`/`leave_multicast_v4`, `join_multicast_v6`/`leave_multicast_v6`, datagram size validation (`<= 65507` bytes), timeouts, cancellation.

### 3.3 Async DNS (`crates/adesh-runtime/src/net/dns.rs`, module `std:net:dns`)

- **Dual-strategy resolver**:
  - Primary system resolution isolated in Phase 20's bounded `BlockingPool` (`ToSocketAddrs` / `getaddrinfo`), bounded by a configurable max-pending semaphore (`max_pending_dns`, default 64) and `TimerReactor` timeout + `AsyncCancellationToken` so the async executor never blocks.
  - Built-in async RFC 1035 wire-format UDP resolver supporting A, AAAA, and CNAME records over `AsyncUdpSocket` — used for custom nameserver queries, deterministic local mock DNS testing, strict response validation (TXID, QR bit, question match, pointer loop detection, truncated/malformed packet rejection), and exact record TTL extraction.
- **Bounded Cache & Single-Flight Deduplication**:
  - Positive cache (respecting min/max TTL bounds) and negative cache (bounded short TTL for NXDOMAIN).
  - Configurable capacity limit (default 1024 entries) with expired-first / LRU eviction.
  - Explicit `cache_invalidate(host)` and `cache_clear()`.
  - Concurrent in-flight lookup deduplication via per-key waiter list so simultaneous lookups for the same hostname share a single upstream query.
- **Validation & Security**: Strict RFC 1035/1123 hostname validation (label length ≤ 63, total ≤ 253, valid characters, rejects embedded whitespace/control chars), optional private-IP rebinding filter. Does **not** falsely claim DNSSEC validation.

### 3.4 Secure TLS Transport (`crates/adesh-runtime/src/net/tls.rs`, module `std:crypto:tls`)

- Powered by `rustls 0.23` (`ring` crypto provider) in Sans-I/O mode driving Phase 20 `AsyncTcpStream` directly — zero blocking I/O and zero second runtime.
- **Client**:
  - Loads system trust store (`rustls-native-certs`) with `webpki-roots` fallback; supports custom CA PEM bundles.
  - Enforces TLS 1.2 and TLS 1.3 only; rejects expired, untrusted, invalid-chain, and hostname-mismatched certificates.
  - SNI (`ServerName`), ALPN negotiation (`h2`, `http/1.1`), handshake timeout & cancellation, graceful `close_notify` shutdown.
  - Insecure verification bypass is strictly disabled by default and requires calling an explicitly named `danger_disable_cert_verification` configuration method.
- **Server**:
  - Loads PEM certificate chains and PKCS#8/RSA/EC private keys (`rustls-pemfile`), negotiates ALPN, handles concurrent async handshakes, graceful shutdown, never logs private keys.

### 3.5 HTTP/1.1 Client, Server, Streaming & Connection Pooling (`crates/adesh-runtime/src/net/http1.rs`, `pool.rs`, module `std:http`)

- **Parser Hardening (RFC 9112)**:
  - Rejects malformed request/status lines, invalid header names/values (bare CR/LF, NUL, obs-fold, whitespace before colon), conflicting `Content-Length` + `Transfer-Encoding` (smuggling vector), duplicate mismatched `Content-Length`, invalid chunk sizes/extensions/trailers, oversized headers (`default 64 KiB`), oversized bodies (`default 16 MiB` buffered / configurable streaming), invalid URL / percent-encoding.
- **Client**:
  - Methods: `GET`, `POST`, `PUT`, `PATCH`, `DELETE`, `HEAD`, `OPTIONS`, and validated custom methods.
  - Request builder: headers, query parameters, text/bytes/JSON/form bodies, per-request timeout, connect timeout, cancellation token, streaming request upload, streaming response download (incremental chunk reader with backpressure).
  - Redirect handling: configurable policy (`None`, `Limited(max)` default 10), handles 301/302/303 (method rewrite to GET per RFC 9110) and 307/308 (method & body preserved), strips `Authorization`, `Proxy-Authorization`, and `Cookie` on cross-origin redirects.
  - Keep-alive & **Connection Pool (`pool.rs`)**: per-host max idle/active limits, global max connection limit, idle timeout, max connection lifetime, health validation before checkout (non-blocking peek for EOF/RST), HTTP/1.1 keep-alive & TLS session reuse, HTTP/2 multiplexed connection sharing, clean pool shutdown.
- **Server**:
  - Async listener accepting concurrent connections on Phase 20 `AsyncRuntime`.
  - Pattern routing (`GET /users/:id`, prefix, exact match), keep-alive, request timeout, max concurrent connections, header/body limits, streaming request/response bodies, graceful shutdown draining active requests.

### 3.6 HTTP/2 Client & Server (`crates/adesh-runtime/src/net/http2.rs`, module `std:http`)

- First-class async RFC 9113 HTTP/2 over `AsyncTlsStream` (ALPN `h2` with automatic fallback to HTTP/1.1 when server negotiates `http/1.1`) and cleartext `h2c` (prior-knowledge) for local testing.
- Complete RFC 7541 HPACK encoder/decoder (static table, dynamic table with bounded size updates, Huffman decoding/encoding).
- Binary frame codec (`DATA`, `HEADERS`, `PRIORITY`, `RST_STREAM`, `SETTINGS`, `PUSH_PROMISE`, `PING`, `GOAWAY`, `WINDOW_UPDATE`, `CONTINUATION`).
- Multiplexed concurrent streams over a single connection with per-stream state machine, connection + stream flow-control windows (`WINDOW_UPDATE`), stream cancellation (`RST_STREAM`), graceful shutdown (`GOAWAY`), invalid frame/header protocol error handling (`PROTOCOL_ERROR`, `FRAME_SIZE_ERROR`, `FLOW_CONTROL_ERROR`).

### 3.7 WebSocket Client & Server (`crates/adesh-runtime/src/net/websocket.rs`, module `std:websocket`)

- RFC 6455 async WebSocket over `ws://` (`AsyncTcpStream`) and `wss://` (`AsyncTlsStream`).
- HTTP/1.1 Upgrade handshake with SHA-1 + Base64 `Sec-WebSocket-Accept` verification.
- Frame codec enforcing client-to-server masking and unmasked server-to-client frames, fragmentation/continuation reassembly, control frames (`Ping`, `Pong`, `Close`), strict UTF-8 validation for Text frames and Close reasons, close code validation, invalid opcode/reserved-bit/oversized-message rejection.
- Client timeouts, cancellation, optional bounded exponential-backoff reconnect helper; multi-client async server with graceful shutdown and configurable limits.

### 3.8 Network Diagnostics (`crates/adesh-runtime/src/net/diagnostics.rs`, module `std:net:diagnostics`)

- Lock-free atomic metrics counters and nanosecond latency accumulators (active connections, open TCP, active HTTP requests, DNS lookups/latency/cache hits/misses, TCP connect latency, TLS handshake latency, HTTP request latency, status code buckets 1xx–5xx, bytes tx/rx, pool hits/misses/idle/active, WebSocket active/total, error/timeout/cancellation counts).
- Configurable structured tracing ring buffer (disabled by default for near-zero overhead; when enabled, redacts `Authorization`, `Cookie`, `Set-Cookie`, `X-Api-Key`, private keys, and omits bodies).

---

## 4. Compiler, Runtime, Linker & Backend Integration

### 4.1 Bidirectional NJIT / AOT String Handle Bridge

In `crates/adesh-runtime/src/lib.rs`, we add two lightweight optional function-pointer hooks (`AtomicPtr`, relaxed load = null in AOT):
- `register_external_string_resolver(fn(u64) -> Option<Vec<u8>>)`
- `register_external_string_allocator(fn(String) -> u64)`

NJIT registers `runtime_bridge` hooks once in `StandardHostSymbolResolver::new()`. Consequently, every C-ABI networking function in `adesh_runtime` reads and returns native string handles seamlessly across **both AOT and NJIT** with zero per-function wrapper boilerplate.

### 4.2 Module Naming & Backward Compatibility

New canonical Phase 21 native stdlib modules (supported across Interpreter, NJIT, AOT, and checked in WASM):
- `std:net` (backward-compatible extension of Phase 20 `std:net`)
- `std:net:dns`
- `std:crypto:tls`
- `std:http`
- `std:websocket`
- `std:net:diagnostics`

Legacy interpreter-only imports (`import Net;`, `import HTTP;`, `import TLS;`, `import WebSocket;`, `import DNS;`) remain untouched for backward compatibility.

### 4.3 `adeshlink` Native Linker Integration

- `StdlibAdobBuilder` (`crates/adesh-codegen/src/stdlib_builder.rs`) emits Machine IR thunks `adesh_std_*` for every Phase 21 module function, linked with `libadesh_runtime.a` by `adeshlink`.
- `linker/src/os_router.rs` is updated to route:
  - Windows `crypt32.dll` certificate store symbols (`CertOpenSystemStoreW`, `CertOpenStore`, `CertEnumCertificatesInStore`, `CertCloseStore`, `CertFreeCertificateContext`, `CertGetEnhancedKeyUsage`, `CertDuplicateCertificateContext`, `CertGetCertificateContextProperty`).
  - macOS `kCF*` → `CoreFoundation` and `kSec*` → `Security.framework`.

### 4.4 WASM Host Networking Architecture

- **Browser WASM (`crates/adesh-wasm`)**: Declares optional host-imported fetch and WebSocket bridge hooks (`adesh_host_http_fetch`, `adesh_host_ws_connect`, `adesh_host_ws_send`, `adesh_host_ws_recv`, `adesh_host_ws_close`) plus a JS/host adapter helper for browser Fetch/WebSocket APIs respecting CORS, credentials, and browser-managed TLS.
- **WASI / Standalone WASM (`src/backends/wasm/compiler.rs`)**:
  - Supports host-bridged `std:http` client & `std:websocket` client when compiled with host networking imports.
  - Emits explicit, stable structured error `WASM-NET-E001` (alongside `WASM-ASYNC-E001`) for raw OS-only operations (`std:net` raw TCP/UDP sockets, TCP/UDP/HTTP/TLS/WebSocket servers, custom TLS root/key management, raw DNS UDP sockets).

---

## 5. Memory, Ownership, Cancellation & Resource Limits

- Every network object lives in a sharded/mutex-protected `HandleTable<T>` indexed by generation-tagged `i64` handles (never raw pointers across FFI).
- Closing or dropping a handle immediately removes it from the table, closes the underlying FD/socket, deregisters it from `IoReactor`, and releases any pool/connection-limit permits.
- Every async networking future races against `AsyncCancellationToken` and `TimerReactor` deadline; dropping an in-flight future cleanly cancels pending reactor waiters without leaking FDs or tasks.
- Default resource limits (all configurable):
  - `max_open_connections`: 1024
  - `max_idle_per_host`: 16, `max_idle_global`: 128
  - `idle_timeout_ms`: 90_000, `max_conn_lifetime_ms`: 600_000
  - `max_header_bytes`: 65_536 (64 KiB)
  - `max_body_bytes`: 16_777_216 (16 MiB)
  - `max_ws_message_bytes`: 16_777_216 (16 MiB)
  - `max_pending_dns`: 64, `dns_cache_capacity`: 1024
  - `max_redirects`: 10
