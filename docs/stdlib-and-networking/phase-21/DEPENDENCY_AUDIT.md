# Phase 21 Dependency Audit

> Design record from the time this was built. For what works today, see [status](../../status.md).

## 1. Summary

Phase 21 adds **zero new external crates** to `Cargo.lock`. Every dependency enabled in `crates/adesh-runtime/Cargo.toml` is already vetted, pinned in the workspace `Cargo.lock`, passes `cargo audit`, and is gated behind `[target.'cfg(not(target_arch = "wasm32"))'.dependencies]` so `wasm32-unknown-unknown` and `crates/adesh-wasm` builds remain lean and unaffected.

No second async runtime (`tokio`, `async-std`, `smol`, `hyper`, `reqwest`, `h2`, `tokio-tungstenite`) is added.

---

## 2. Dependency Inventory for `crates/adesh-runtime`

| Crate | Version (Pinned in `Cargo.lock`) | License | Purpose | Platform Support | WASM Impact | Maintenance / Security |
|---|---|---|---|---|---|---|
| `socket2` | `0.5` | MIT OR Apache-2.0 | Low-level socket creation & configuration (`SO_REUSEADDR`, `TCP_NODELAY`, `SO_KEEPALIVE`, `SO_RCVBUF`, `SO_SNDBUF`, `IPV6_V6ONLY`, nonblocking connect, multicast/broadcast) | Linux, macOS, Windows | Excluded (`not(wasm32)`) | Maintained by Rust networking team; thin safe wrapper over OS socket syscalls |
| `rustls` | `0.23` (`ring`, `std`, `tls12`) | Apache-2.0 OR ISC OR MIT | Audited Sans-I/O TLS 1.2 / 1.3 client & server | Linux, macOS, Windows | Excluded (`not(wasm32)`) | Actively maintained; multiple independent security audits |
| `rustls-pki-types` | `1.7` | MIT OR Apache-2.0 | Strongly-typed DER certificates, private keys, and `ServerName` | All | Excluded (`not(wasm32)`) | Official rustls ecosystem crate |
| `rustls-pemfile` | `2.1` | Apache-2.0 OR ISC OR MIT | PEM parsing for certificates and private keys | All | Excluded (`not(wasm32)`) | Official rustls ecosystem crate |
| `rustls-native-certs` | `0.7` | Apache-2.0 OR ISC OR MIT | OS root CA trust store integration (Linux `/etc/ssl`, macOS Security.framework, Windows `crypt32.dll`) | Linux, macOS, Windows | Excluded (`not(wasm32)`) | Official rustls ecosystem crate |
| `webpki-roots` | `0.26` | MPL-2.0 (data) | Mozilla root CA bundle fallback when system trust store is empty | All | Excluded (`not(wasm32)`) | Official rustls ecosystem crate (already in workspace `Cargo.lock`) |
| `sha1` | `0.10` | MIT OR Apache-2.0 | RFC 6455 WebSocket `Sec-WebSocket-Accept` handshake hash (protocol-mandated; not used for security signatures) | All | Excluded (`not(wasm32)`) | RustCrypto; audited |
| `base64` | `0.22` | MIT OR Apache-2.0 | RFC 6455 WebSocket key/accept encoding & Basic auth helpers | All | Excluded (`not(wasm32)`) | Widely used, zero-unsafe |
| `rcgen` *(dev-only)* | `0.13` | MIT OR Apache-2.0 | Deterministic self-signed, CA-signed, expired, and wrong-hostname test certificates | Dev/test only | Dev/test only | Actively maintained; never shipped in runtime |

---

## 3. Rejected Alternatives

- **`tokio` / `hyper` / `reqwest` / `h2` / `tokio-tungstenite`**: Rejected because they mandate the Tokio async runtime, duplicating Phase 20's Native Async Runtime (`AsyncRuntime` / `IoReactor` / `TimerReactor`), inflating `libadesh_runtime.a`, and breaking the single-runtime architecture rule.
- **`openssl` / `native-tls`**: Rejected due to inconsistent cross-platform semantics, external `.so` runtime dependencies on Linux, and complex native linker/distribution overhead for standalone `adeshlink` binaries.
- **`quinn` / HTTP/3 in `adesh-runtime`**: Out of scope for Phase 21 core deliverables; `quinn` also couples to Tokio in its default async layer.

---

## 4. Offline & Reproducible Build Verification

Because all crates above are already locked in `Cargo.lock`, `cargo build --offline` and existing CI lockfile checks (`--locked`) continue to succeed without introducing new registry fetches or license obligations.
