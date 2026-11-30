# Phase 21 Baseline Audit — Production Networking & Secure Web Ecosystem

**Repository:** `adeshlang`  
**Audit Commit:** `f86e5c1` (`main`, after merge of PR #52 `phase-20-native-async-runtime`)  
**Working Branch:** `cursor/phase-21-production-networking-366f`  
**Toolchain Verified:** `rustc 1.100.1`, `cargo 1.100.1` (Rust edition 2024, matching `.github/workflows/ci.yml`)

---

## 1. Existing Async Runtime Capabilities (Phase 20)

Phase 20 introduced a self-contained, zero-Tokio native async runtime inside `crates/adesh-runtime/src/async_rt/` with a stable C-ABI (`crates/adesh-runtime/src/async_rt/c_abi.rs`).

| Component | File | Current Implementation | Status |
|---|---|---|---|
| Work-stealing executor & blocking pool | `crates/adesh-runtime/src/async_rt/executor.rs` | Multithreaded `AsyncRuntime` + bounded `BlockingPool` + `global_runtime()` | Verified |
| OS I/O readiness reactor | `crates/adesh-runtime/src/async_rt/io.rs` | Linux `epoll` + `eventfd`, macOS `kqueue` + `EVFILT_USER`, Windows `IOCP` + WinSock2; `AsyncRead`/`AsyncWrite`, `MAX_IO_BUFFER_LEN = 16 MiB` | Verified |
| Monotonic timer reactor | `crates/adesh-runtime/src/async_rt/timer.rs` | Background `TimerReactor` supporting `sleep`, `sleep_until`, `timeout`, `interval`, `Deadline` | Verified |
| Structured concurrency & cancellation | `crates/adesh-runtime/src/async_rt/scope.rs` | Hierarchical `AsyncCancellationToken` (parent/child propagation) and `AsyncTaskScope` | Verified |
| Async synchronization | `crates/adesh-runtime/src/async_rt/sync.rs` | `AsyncMutex`, `AsyncRwLock`, `AsyncSemaphore`, `AsyncBarrier`, `AsyncNotify`, `AsyncOnceCell` | Verified |
| Async channels | `crates/adesh-runtime/src/async_rt/channel.rs` | `mpsc` (bounded/unbounded), `oneshot`, `broadcast`, `watch` | Verified |
| Task-local & diagnostics | `crates/adesh-runtime/src/async_rt/{task_local,diagnostics}.rs` | Task-local storage, runtime task/reactor diagnostics snapshot | Verified |
| Async filesystem | `crates/adesh-runtime/src/async_rt/fs.rs` | Blocking-pool-isolated async file read/write | Verified |
| Async sockets | `crates/adesh-runtime/src/async_rt/net.rs` | Minimal `AsyncTcpListener`, `AsyncTcpStream`, `AsyncUdpSocket` | Partial |

### Baseline Verification (Executed on Linux x86_64)

- `cargo build -p adesh-runtime` — **PASS**
- `cargo test -p adesh-runtime --test phase20_runtime_tests -- --test-threads=1` — **PASS**
- `cargo test --test phase20_async_e2e_test -- --test-threads=1` — **PASS** (14/14 tests)
- `cargo test --test phase20_backend_parity_test -- --test-threads=1` — **PASS** (6/6 tests)

---

## 2. Existing Networking Capabilities

Networking code is currently split across two disconnected layers:

### 2.1 Native Runtime (`crates/adesh-runtime/src/async_rt/net.rs` & `c_abi.rs`)

- Exposes only 12 C-ABI functions (`adesh_std_net_*` in `crates/adesh-codegen/src/stdlib_builder.rs:934-1018` and `src/backends/native/lower.rs:1087-1147`):
  - `tcp_listen(port)` (hardcoded `127.0.0.1:port`)
  - `tcp_local_port(listener)`
  - `tcp_accept(listener)`
  - `tcp_connect(port)` (hardcoded `127.0.0.1:port` via `spawn_blocking`)
  - `tcp_write(stream, data)`
  - `tcp_read(stream, max_bytes)`
  - `tcp_close(handle)`
  - `udp_bind(port)` (hardcoded `127.0.0.1:port`)
  - `udp_local_port(sock)`
  - `udp_send(sock, port, data)` (hardcoded `127.0.0.1:port`)
  - `udp_recv_len(sock, max_bytes)` (returns length only; discards payload and sender address)
  - `udp_close(handle)`
- **No** general `host:port` TCP/UDP connect or bind, **no** IPv6, **no** socket options, **no** peer/local address queries, **no** timeouts or cancellation wired into socket operations, **no** DNS, **no** TLS, **no** HTTP/1.1, **no** HTTP/2, **no** WebSocket, **no** connection pooling, and **no** network diagnostics.

### 2.2 Interpreter-Only Modules (`src/runtime/stdlib_src/`)

The root `adeshlang` crate contains synchronous, interpreter-only modules (`net/`, `dns/`, `tls/`, `http/`, `http/websocket/`) plus `.adesh` wrappers (`src/stdlib/{HTTP,TLS,WebSocket,URL}.adesh`):

- Execute synchronously on OS threads (`std::net`, `std::thread::spawn`), blocking the caller rather than integrating with the Phase 20 async executor/reactor.
- Not reachable from Standalone Native AOT or Native JIT (NJIT).
- `src/runtime/stdlib_src/dns/` hardcodes upstream resolvers (`1.1.1.1`, `8.8.8.8`) without OS resolver fallback or single-flight deduplication.
- `src/execution/runtime_core/interpreter_core.rs` checks legacy `net::api::build_net_module_object()` before `phase20_async::resolve_phase20_stdlib_module` in some import statement branches (`StmtKind::Import` vs `ImportDefault`/`ImportNames`), creating inconsistent module resolution depending on import form.

---

### 2.3 Audit Against Existing Interpreter Libraries (added in review)

This section was added after review found that the initial baseline did not audit `examples/Libraries/` or assess reuse of the interpreter modules before Phase 21 was built.

- **Existing example programs:** 124 `.adesh` files under `examples/Libraries/{net,dns,tls,http,websocket,url}/`. They import the capitalized modules `Net`, `DNS`, `TLS`, `HTTP`, `WebSocket`, and `URL`, which resolve to `src/runtime/stdlib_src/`. None import `std:http` or `std:websocket`.
- **Existing implementation coverage** (`src/runtime/stdlib_src/`): TCP/UDP (`net/tcp.rs`, `net/udp.rs`); DNS records, DNSSEC, EDNS, and cache (`dns/`); rustls 0.23 TLS client and server with policy (`tls/connection.rs`); HTTP/1 parser, chunked encoding, and smuggling checks (`http/http1/`); HTTP/2 frames and HPACK, plus an ALPN `h2` path in the client (`http/http2/`, `http/client/client.rs`); client pool, cookie jar, redirects, and retries (`http/client/`); server router, middleware, and static files (`http/server/`); WebSocket frames, handshake, and session (`http/websocket/`).
- **Regression check on this branch:** all 124 example programs were run with the `main` (`f86e5c1`) and branch (`151700b`) interpreter binaries, 10-second timeout each. Exit codes are identical for all 124. After normalizing live-network values (DNS answers, ephemeral ports, TTLs, dates, response sizes) and timing text, the captured output is identical.
- **Alias change:** `import "std:http"` and `import "std:websocket"` (lowercase virtual paths) no longer reach the legacy `HTTP` and `WebSocket` module objects. They now reach the Phase 21 namespaces. No checked-in program uses those aliases outside Phase 21 tests.
- **Overlap that is not yet resolved:** Phase 21 `std:http`, `std:websocket`, `std:net:dns`, and `std:crypto:tls` re-implement protocol areas that the existing interpreter modules already cover, on a separate async, native-backed code path. The two surfaces have different APIs (for example, the legacy `HTTP` object exposes `get`/`post`/`Status`/`OpenAPI`, while Phase 21 `std:http` exposes `client_new`/`request_new`/`server_new`). The `connect` name in `std:websocket` exists in both with different signatures. Unifying them is an open design decision.

## 3. Existing Backend Support

| Backend | Compilation / Execution Path | Phase 20 Async | Phase 21 Networking (Baseline) |
|---|---|---|---|
| **Interpreter** | AST interpreter (`src/execution/runtime_core/interpreter_core.rs`) | Supported via `phase20_async.rs` | Sync legacy modules only + loopback-only `std:net` |
| **Native JIT (NJIT)** | HIR → Machine IR → x86_64 W^X JIT (`src/backends/jit/native/`), symbols via `StandardHostSymbolResolver` | Supported (`async fn`, `std:async`, `std:sync`, `std:channel`, `std:net`) | Loopback-only `std:net` (12 functions) |
| **Native AOT** | Source → AST → HIR → Machine IR → Native Codegen → ADOB → `StdlibAdobBuilder` → `adeshlink` + `libadesh_runtime.a` → ELF/PE/Mach-O | Supported | Loopback-only `std:net` (12 functions) |
| **WASM** | `src/backends/wasm/compiler.rs` (WASI / standalone) & `crates/adesh-wasm` (browser C-ABI) | Explicitly rejects `std:async|sync|channel|net` and `spawn` with `WASM-ASYNC-E001` | No host networking bridge; rejects `std:net` |

---

## 4. Existing Platform & Native Linker Support

- **Targets in `adeshlink` (`linker/`)**: Linux (`x86_64`, `aarch64`, `riscv64`, `i686` ELF), Windows (`x86_64` PE), macOS (`x86_64`, `aarch64` Mach-O), WASM (`wasm32-unknown-wasi`, `wasm32-unknown-unknown`).
- **`linker/src/os_router.rs` audit findings**:
  - Linux: routes `libc.so.6` socket/epoll/eventfd/DNS (`getaddrinfo`, `freeaddrinfo`, `setsockopt`, `getsockopt`, `getpeername`, `getsockname`, `getrandom`, `pthread_*`).
  - Windows: routes `ws2_32.dll`, `bcrypt.dll`, `bcryptprimitives.dll`, `kernel32.dll`, `ntdll.dll`, `advapi32.dll`, `userenv.dll`. **Missing:** `crypt32.dll` (`CertOpenSystemStoreW`, `CertEnumCertificatesInStore`, `CertCloseStore`, `CertFreeCertificateContext`, `CertGetEnhancedKeyUsage`, etc.) required by `rustls-native-certs` / `schannel` when linking TLS statically into AOT PE executables.
  - macOS: routes `libSystem.B.dylib`, `CoreFoundation` (`CF*`), `Security.framework` (`Sec*`), `SystemConfiguration` (`SC*`). **Missing:** `kCF*` and `kSec*` symbol constants used by `security-framework` / `core-foundation` for macOS system trust-store loading.

---

## 5. Existing Dependencies (`Cargo.lock`)

Already audited and pinned in the workspace `Cargo.lock`:
- `rustls 0.23` (Apache-2.0 / ISC / MIT), `ring 0.17.14`, `rustls-pki-types 1.7`, `rustls-pemfile 2.1`, `webpki-roots 0.26`, `rustls-native-certs 0.7`, `rustls-webpki`, `rcgen 0.13`, `socket2 0.5`, `sha1 0.10`, `sha2 0.10`, `base64 0.22`, `flate2 1.0`, `x509-parser 0.16`, `pem 3.0`, `wasmtime 36.0.21`.
- Currently **not** linked into `crates/adesh-runtime/Cargo.toml` (which currently only depends on `libc` / `windows-sys` / `serde` / `serde_json` / etc.).

---

## 6. Known Bugs, Weaknesses & Missing Functionality

1. **String handle isolation between NJIT and `adesh_runtime`**:
   - In `src/backends/jit/native/resolver.rs`, NJIT stores string literals in `runtime_bridge`, while `adesh_runtime` stores returned strings in its own handle table (`runtime_string_to_handle`). `jit_aot_print_string` does not currently resolve `adesh_runtime` handles, requiring ad-hoc wrappers (`jit_std_net_tcp_write`). Phase 21 must unify this via bidirectional string-handle hooks so every async networking function works identically in NJIT and AOT without per-function glue.
2. **Blocking TCP connect**: `AsyncTcpStream::connect` uses `spawn_blocking(TcpStream::connect)`, lacking non-blocking socket creation, pre-connect socket options, and responsive cancellation.
3. **No structured networking errors**: Current C-ABI returns `-1` with no error code, category, OS errno, or diagnostic message.
4. **No IPv6, socket configuration, or UDP payload retrieval** in `adesh-runtime`.
5. **No async DNS, TLS, HTTP/1.1, HTTP/2, WebSocket, Connection Pooling, or Network Diagnostics** in `adesh-runtime` / NJIT / AOT.
6. **No WASM host networking abstraction** for browser Fetch/WebSocket or structured `WASM-NET-E001` diagnostics for raw sockets.
7. **Incomplete `adeshlink` OS symbol routing** for Windows `crypt32.dll` and macOS `kCF*`/`kSec*` trust-store symbols.

---

## 7. CI Certification Status (Baseline)

`.github/workflows/ci.yml` runs:
- Format & Clippy (`cargo fmt --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`)
- Linux, Windows, macOS test suites (including Phase 20 runtime, E2E, and parity tests)
- GLIBC compatibility check (`check_glibc_compatibility.py 2.35`)
- WASM build (`crates/adesh-wasm`) and `wasm32-unknown-wasi` tests
- `cargo audit`

Phase 21 must extend CI to test all new networking subsystems, TLS, HTTP/1.1, HTTP/2, WebSocket, WASM networking, and Phase 21 native AOT/NJIT/Interpreter examples without weakening any existing gate.

---

## 8. Implementation Risks & Mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| Linking `ring` / `rustls` into `libadesh_runtime.a` via `adeshlink` across ELF/PE/Mach-O | AOT link failure or missing OS symbols | Test `adesh build` + `adeshlink` immediately in Stage 21.3; update `linker/src/os_router.rs` for `crypt32.dll` and `kCF*`/`kSec*`; verify GLIBC 2.35 symbol ceiling |
| Duplicate async runtime (e.g. pulling in `tokio`/`h2`) | Violates Phase 20 architecture and bloats runtime | Build 100% on Phase 20 `IoReactor`, `TimerReactor`, `AsyncCancellationToken`, and `BlockingPool`; use Sans-I/O `rustls` directly over `AsyncTcpStream` |
| WASM crate compilation breakage (`crates/adesh-wasm`) | Breaks browser playground / WASM builds | Gate native OS networking dependencies strictly behind `#[cfg(not(target_arch = "wasm32"))]` in `crates/adesh-runtime/Cargo.toml` |
| HTTP request smuggling & protocol flaws | Security vulnerability | Strict RFC 9112/9113/6455 parsers rejecting conflicting `Content-Length`/`Transfer-Encoding`, invalid headers/CR/LF, oversized headers/bodies, and malformed frames; dedicated security test suite |
| Resource leaks on cancellation/timeouts | Exhausted FDs or stuck tasks | RAII handle wrappers + reactor deregistration on `Drop` + explicit cancellation/timeout leak tests |
