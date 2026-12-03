# Phase 21 Backend & Platform Compatibility Matrix

**Date:** 2026-11-30  
**Branch:** `cursor/phase-21-production-networking-366f`

Status legend (strictly evidence-based):
- **Fully supported (Verified):** Implemented and proven by passing automated integration tests on the target.
- **Implemented (CI-pending):** Implemented and wired into CI (`windows-pe-gate` / `macho-dyld-gate`); awaiting remote runner execution because this host is Linux x86-64.
- **Host-dependent:** Supported through host-provided APIs (e.g., browser `fetch`/`WebSocket` in `adesh-wasm`).
- **Unsupported (Structured error):** Explicitly rejected at compile time with a stable diagnostic (`WASM-NET-E001` / `WASM-ASYNC-E001`).

---

## 1. Backend Compatibility Matrix

| Networking Capability / Module | Interpreter | Native JIT (NJIT) | Standalone Native AOT (`adeshlink`) | WASM (`wasm32-*`) |
|---|---|---|---|---|
| **TCP client & server (`std:net`)** | Fully supported (Verified) | Fully supported (Verified) | Fully supported (Verified) | Unsupported (`WASM-NET-E001`) |
| **UDP datagrams (`std:net`)** | Fully supported (Verified) | Fully supported (Verified) | Fully supported (Verified) | Unsupported (`WASM-NET-E001`) |
| **Socket options & timeouts (`std:net`)** | Fully supported (Verified) | Fully supported (Verified) | Fully supported (Verified) | Unsupported (`WASM-NET-E001`) |
| **Async DNS & TTL cache (`std:net:dns`)** | Fully supported (Verified) | Fully supported (Verified) | Fully supported (Verified) | Unsupported (`WASM-NET-E001`) |
| **TLS 1.2/1.3 client & server (`std:crypto:tls`)** | Fully supported (Verified) | Fully supported (Verified) | Fully supported (Verified) | Unsupported (`WASM-NET-E001`); browser-managed TLS via `fetch`/`wss://` |
| **HTTP/1.1 client & streaming (`std:http`)** | Fully supported (Verified) | Fully supported (Verified) | Fully supported (Verified) | Host-dependent (`adesh-wasm` browser `fetch` bridge; raw `std:http` AOT refused with `WASM-NET-E001`) |
| **HTTP/1.1 server & routing (`std:http`)** | Fully supported (Verified) | Fully supported (Verified) | Fully supported (Verified) | Unsupported (`WASM-NET-E001`) |
| **HTTP/2 client & server (`std:http`)** | Fully supported (Verified) | Fully supported (Verified) | Fully supported (Verified) | Unsupported (`WASM-NET-E001`; browser `fetch` negotiates H2 transparently) |
| **WebSocket client (`std:websocket`)** | Fully supported (Verified) | Fully supported (Verified) | Fully supported (Verified) | Host-dependent (`adesh-wasm` browser `WebSocket` bridge; raw `std:websocket` AOT refused with `WASM-NET-E001`) |
| **WebSocket server (`std:websocket`)** | Fully supported (Verified) | Fully supported (Verified) | Fully supported (Verified) | Unsupported (`WASM-NET-E001`) |
| **Connection pooling (`std:http`)** | Fully supported (Verified) | Fully supported (Verified) | Fully supported (Verified) | Host-dependent (browser-managed) |
| **Cancellation & timeouts (`std:async` + `std:net`)** | Fully supported (Verified) | Fully supported (Verified) | Fully supported (Verified) | Host-dependent (`AbortController` in `adesh-wasm`) |
| **Network diagnostics (`std:net:diagnostics`)** | Fully supported (Verified) | Fully supported (Verified) | Fully supported (Verified) | Host-bridged (Phase 21.x; compile OK on Env/WASI) |

**Backend parity test evidence:** `tests/phase21_backend_parity_test.rs` (9/9 passing across Interpreter, NJIT, Standalone AOT, and WASM/WASI structured rejection) and `tests/phase21_examples_test.rs` (26/26 examples verified across Interpreter/NJIT/AOT + WASM rejection).

---

## 2. Operating System & Target Platform Matrix

| Platform | Async Reactor | TLS Root Store | Linker Path | Verification Status | CI Workflow Job |
|---|---|---|---|---|---|
| **Linux x86-64** (`x86_64-unknown-linux-gnu`) | `epoll` (`IoReactor`) | System roots (`rustls-native-certs`) + `webpki-roots` fallback | `adeshlink` ELF64 dynamic (`libc`, `libadesh_runtime.a`) | **Fully supported (Verified on host)** — runtime unit/integration/security/benchmark tests + 9/9 parity + 25/25 standalone AOT examples | `light-gate`, `workspace-gate` |
| **Windows x86-64** (`x86_64-pc-windows-msvc`) | `IOCP` (`IoReactor`) | Windows CryptoAPI (`crypt32.dll`) + `webpki-roots` fallback | `adeshlink` PE32+ (`ws2_32.dll`, `bcrypt.dll`, `crypt32.dll`) | **Implemented (CI-pending)** — Winsock2/IOCP + `crypt32.dll` routing implemented and wired; awaiting GitHub Actions `windows-latest` run | `windows-pe-gate` |
| **macOS x86-64 / AArch64** (`{x86_64,aarch64}-apple-darwin`) | `kqueue` (`IoReactor`) | macOS Keychain (`Security.framework`, `CoreFoundation`) + `webpki-roots` fallback | `adeshlink` Mach-O (`libSystem.B.dylib`, `CoreFoundation`, `Security`) | **Implemented (CI-pending)** — `kqueue` + framework routing implemented and wired; awaiting GitHub Actions `macos-latest`/`macos-15-intel` run | `macho-dyld-gate` |
| **WASM — Browser** (`wasm32-unknown-unknown`) | Browser event loop | Browser-managed TLS | Env ABI JS loader + Phase 21.x host bridge (`examples/phase-21x-wasm/host/`) | **Host Fetch/WS verified (Phase 21.x)** — real `fetch`/`WebSocket` in `adesh_browser_net.js`; AdeshLang `__host_http_get_status` e2e; Playwright harnesses. Do **not** claim `adesh_wasm_fetch` symbols (they do not exist). Full `std:http` OOP on WASM still partial. | Light Phase 21.x + `Web Editor WASM Build` |
| **WASM — WASI** (`wasm32-wasip1`) | Pure async state-machine polling | N/A (WASI preview1 lacks raw TLS/socket listener parity) | AdeshLang WASM backend | **Unsupported with structured error (Verified)** — `WASM-NET-E001` / `WASM-ASYNC-E001` verified via `tests/phase21_backend_parity_test.rs` & `tests/phase20_backend_parity_test.rs` | `workspace-gate` |

---

## 3. Platform-Specific Behavioral Notes

1. **Socket Options:** `SO_REUSEADDR` behaves differently on Windows (where it permits port hijacking unless paired carefully) vs POSIX; `TCP_NODELAY`, `SO_KEEPALIVE`, and `SO_RCVBUF`/`SO_SNDBUF` map through platform-standard socket APIs (`socket2`/OS calls) behind `crates/adesh-runtime/src/net/tcp_udp.rs`.
2. **IPv6 Dual-Stack:** Loopback tests bind `127.0.0.1` and `::1` explicitly to avoid OS-specific `IPV6_V6ONLY` defaults.
3. **Zero External OpenSSL Dependency:** Because `rustls 0.23` + `ring` is statically archived in `libadesh_runtime.a`, native AOT executables do not break across Linux OpenSSL 1.1 vs 3.x ABI changes and need no OpenSSL installation on Windows or macOS.
