# Phase 21 Security Review & Threat Model

> Design record from the time this was built. For what works today, see [status](../../status.md).

**Date:** 2026-11-30  
**Scope:** `crates/adesh-runtime/src/net/*`, `crates/adesh-runtime/src/lib.rs`, `src/runtime/stdlib_src/phase21_net.rs`, `src/backends/native/lower.rs`, `crates/adesh-wasm/src/lib.rs`, `linker/src/{layout,os_router}.rs`

---

## 1. Threat Model & Trust Boundaries

| Trust Boundary | Untrusted Input | Primary Threats |
|---|---|---|
| **Network Wire → TCP/UDP** | Remote peer bytes, connection storms, half-open sockets | FD exhaustion, slowloris/idle hangs, oversized datagrams, unexpected EOF/RST crashes |
| **Network Wire → DNS Parser** | UDP DNS response packets (RFC 1035) | Compression-pointer infinite loops, truncated labels, TXID spoofing, cache poisoning, unbounded cache growth |
| **Network Wire → TLS (`rustls`)** | Server/client certificates, handshake records | MITM via untrusted/expired/wrong-host certs, protocol downgrade (TLS 1.0/1.1), secret/key leakage in logs |
| **Network Wire → HTTP/1.1 Parser** | Request lines, headers, `Content-Length`, chunked bodies, redirects | HTTP request smuggling (CL+TE conflict, duplicate CL, bare CR/LF), CRLF header injection, oversized header/body OOM, cross-origin `Authorization`/`Cookie` leak on redirect |
| **Network Wire → HTTP/2 Engine** | Binary frames, HPACK headers, flow-control windows | Oversized frames, illegal stream IDs, HPACK bomb / table overflow, window underflow/overflow, stream flood |
| **Network Wire → WebSocket Engine** | Upgrade headers, RFC 6455 frames | Unmasked client frames, oversized fragmented messages, invalid UTF-8 in text frames, fragmented/oversized control frames, invalid close codes |
| **AdeshLang Code → Native C-ABI** | Handles, raw pointers, lengths, strings | Invalid/stale handles, null/unmapped string pointers, FFI unwinding/panics across `extern "C"`, page-boundary over-reads |
| **WASM Guest → Browser Host** | URLs, headers, WebSocket URLs | Bypassing browser CORS/Same-Origin policies, smuggling raw TCP sockets |

---

## 2. Subsystem Security Controls & Verification

### 2.1 TLS & Certificate Security (`crates/adesh-runtime/src/net/tls.rs`)
- **Audited Cryptography Only:** Uses `rustls 0.23` + `ring` + `rustls-webpki` + `rustls-native-certs` + `webpki-roots` — zero hand-rolled crypto or TLS state machines.
- **Secure-by-Default Verification:** Certificate chain verification, expiry checking, and SNI/hostname verification are **always enabled by default**. `danger_disable_verify` is a **private field** on `TlsClientConfig` that cannot be set via struct literals and requires calling an explicitly named `danger_disable_certificate_verification()` helper.
- **Modern Protocols Only:** Restricts negotiation to TLS 1.2 and TLS 1.3 (`rustls` defaults); SSLv3, TLS 1.0, and TLS 1.1 are never enabled.
- **Zero Secret Logging:** Private key PEM/DER buffers are never logged or included in `NetworkError` diagnostics or tracing events.
- **Verified By:** `stage21_3_tls_valid_alpn_and_security_rejections` (`phase21_foundation_tests.rs`) and `parity_tls_client_server_and_cert_rejection` (`phase21_backend_parity_test.rs`) proving valid CA acceptance plus explicit rejection of untrusted CAs, expired certificates, hostname mismatches, and malformed handshakes.

### 2.2 HTTP/1.1 Parser Hardening (`crates/adesh-runtime/src/net/http1.rs`)
- **Request Smuggling Resistance (RFC 9112):**
  - Rejects any message containing **both** `Content-Length` and `Transfer-Encoding` (`NET-E010` / `HttpProtocolError`).
  - Rejects duplicate `Content-Length` headers with conflicting values.
  - Rejects non-digit/negative/overflowing `Content-Length` values.
  - Rejects invalid header names/values containing CR/LF (`\r`, `\n`, `\0`) to prevent CRLF injection.
  - Rejects malformed chunk size lines, negative/overflowing chunk sizes, and missing chunk CRLF terminators.
- **Strict Size & Count Limits (`ResourceLimits`):**
  - Default `max_header_bytes = 64 KiB`, `max_header_count = 128`, `max_request_body_bytes = 16 MiB`, `max_response_body_bytes = 16 MiB`.
  - Oversized headers/bodies fail deterministically with `ResourceLimitExceeded` (`NET-E013`) before unbounded allocation.
- **Redirect Safety:**
  - Enforces configurable `max_redirects` (default `10`) and prevents infinite redirect loops.
  - Strips sensitive headers (`Authorization`, `Proxy-Authorization`, `Cookie`) whenever a redirect changes scheme, host, or port (cross-origin redirect protection).
  - Properly converts `303` (and `301`/`302` POST) to `GET` while preserving method/body on `307`/`308`.
- **Verified By:** `test_http1_parser_security_hardening` (`phase21_web_protocols_tests.rs`).

### 2.3 HTTP/2 Security (`crates/adesh-runtime/src/net/http2.rs`)
- Enforces `MAX_FRAME_SIZE` (RFC 9113 bounds `16,384`–`16,777,215`), validates frame header stream-ID parity and frame-type/stream-0 rules, caps HPACK dynamic table size (`4,096 B`), validates pseudo-headers (`:method`, `:scheme`, `:path`, `:status`), and checks flow-control window arithmetic for overflow (`> 2^31 - 1`).
- **Verified By:** `test_http2_hpack_and_frame_validation` and `test_http2_tls_alpn_multiplexing_flow_control_and_cancel`.

### 2.4 WebSocket Security (`crates/adesh-runtime/src/net/websocket.rs`)
- Enforces client-to-server masking bit (`MASK = 1` required from clients; `MASK = 0` required from servers per RFC 6455 §5.1).
- Rejects reserved opcodes, fragmented control frames, control frames `> 125 B`, invalid close status codes, invalid UTF-8 in text/close frames, and messages exceeding `max_message_bytes` (default `4 MiB`).
- Uses `ring` CSPRNG (`SystemRandom`) for client frame masking keys and `Sec-WebSocket-Key` nonces.
- **Verified By:** `test_websocket_rfc6455_unit_checks` and `test_websocket_ws_wss_fragmentation_and_multi_client`.

### 2.5 DNS Security (`crates/adesh-runtime/src/net/dns.rs`)
- Validates hostnames (label length ≤ 63, total length ≤ 253, allowed RFC 1035/1123 characters, rejects control/whitespace characters).
- Guards RFC 1035 name-decompression against compression-pointer loops (strict jump cap + bounds checks).
- Verifies response Transaction ID (`TXID`) matches query ID.
- Bounds cache capacity (`max_entries = 1024`), clamps TTLs, and deduplicates concurrent in-flight lookups.
- Explicitly does **not** claim DNSSEC validation (not implemented in Phase 21).
- **Verified By:** `stage21_2_dns_mock_server_cache_ttl_dedup_and_malformed`.

### 2.6 Server Resource-Exhaustion Protections
- `HttpServer`, `Http2Server`, `WsServer`, and `TcpServer` enforce configurable `max_open_connections`, per-request read/write/idle timeouts, header/body size caps, and graceful shutdown via `AsyncCancellationToken`.
- Diagnostics tracing is off by default and never logs request/response bodies, `Authorization`, `Cookie`, or TLS private keys.

---

## 3. Unsafe Code & Memory-Safety Audit

An explicit grep audit of all Phase 21 networking code confirms:

1. **Zero `unsafe` blocks inside networking protocol/transport modules:**
   - `crates/adesh-runtime/src/net/{error,diagnostics,transport,tcp_udp,dns,tls,pool,http1,http2,websocket,wasm}.rs`: **0 `unsafe` blocks**.
   - `src/runtime/stdlib_src/phase21_net.rs`: **0 `unsafe` blocks**.
2. **C-ABI exports (`crates/adesh-runtime/src/net/c_abi.rs`):**
   - Uses Rust 2024 `#[unsafe(no_mangle)]` solely on the 121 `extern "C"` symbol definitions.
   - All runtime handles live in thread-safe `DashMap`/`RwLock`-protected registries keyed by monotonic non-zero `i64` IDs (`HANDLE_TAG_MASK`-safe) — invalid or double-closed handles safely return `-1` / error instead of dereferencing freed memory.
   - All C-ABI functions execute inside `ffi_guard(...)` so Rust panics can never unwind across the C ABI boundary.
3. **Audited `unsafe` fix in `crates/adesh-runtime/src/lib.rs` (`readable_cstr_prefix_len`):**
   - Fixed the pre-existing single-page `msync` probe so multi-page C-strings (up to `64 KiB`, e.g. PEM chains in `.rodata`) probe each contiguous OS page with `msync(..., MS_ASYNC)` before reading bytes, stopping safely at the first unmapped page or NUL byte.
   - Covered by `cstr_abi_probe_handles_page_boundary_and_long_strings` (`phase21_foundation_tests.rs`) plus all 36 `adesh-runtime` memory-safety audit unit tests (`audit_tests::*`).

---

## 4. WASM Security Boundaries

- Browser WASM (`crates/adesh-wasm`) delegates HTTP to browser `fetch()` and WebSockets to browser `WebSocket`, preserving all browser CORS, CSP, TLS, and credential-policy guarantees without attempting any bypass.
- Attempting to compile raw OS networking (`std:net`, `std:net:dns`, `std:crypto:tls`, or server listeners) to WASM fails deterministically at compile time with structured `WASM-NET-E001` / `WASM-ASYNC-E001` diagnostics.

---

## 5. Remaining Limitations & Follow-Up Hardening

- **DNSSEC & DoH/DoT:** Not implemented in Phase 21 (and explicitly not claimed).
- **Certificate Revocation (OCSP Stapling / CRL):** Relies on system trust roots and `rustls-webpki` validity/chain verification; active online OCSP fetching is out of scope for Phase 21.
- **HTTP/3 (QUIC):** Deferred to a future phase; HTTP/1.1 and HTTP/2 (TLS+ALPN `h2` and `h2c`) are the supported HTTP protocols.
- **Fuzzing:** Unit security tests cover malformed DNS/HTTP1/HTTP2/WebSocket/TLS inputs; continuous `cargo-fuzz` targets against raw parsers are recommended as a Phase 22 hardening follow-up.
