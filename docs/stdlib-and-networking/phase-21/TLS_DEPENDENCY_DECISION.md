# Phase 21 TLS Dependency Decision

> Design record from the time this was built. For what works today, see [status](../../status.md).

## 1. Objective

Select a mature, audited, cross-platform TLS 1.2 / TLS 1.3 library to integrate into `crates/adesh-runtime` (`libadesh_runtime.a`) for AdeshLang's `std:crypto:tls`, HTTPS (`std:http`), HTTP/2 over ALPN, and `wss://` (`std:websocket`), compatible with:
- Phase 20's zero-Tokio Native Async Runtime (`AsyncRead`/`AsyncWrite`)
- AdeshLang's native AOT linker (`adeshlink`) on Linux, Windows, and macOS
- Reproducible offline builds and permissive licensing

---

## 2. Candidates Evaluated

| Criterion | `rustls 0.23` (`ring`) | `native-tls` (OpenSSL / Schannel / SecureTransport) | `openssl` (C OpenSSL) | `boring` (BoringSSL) |
|---|---|---|---|---|
| **Memory safety** | Pure-Rust TLS state machine; audited `ring` crypto primitives | C/C++ TLS parsers per OS | C TLS parser | C/C++ TLS parser |
| **Sans-I/O async fit** | First-class (`ClientConnection` / `ServerConnection` over any `AsyncRead`/`AsyncWrite`) | Blocking BIO adapters; inconsistent async semantics | Manual BIO wrapping | Manual BIO wrapping |
| **Cross-platform consistency** | Identical TLS 1.2/1.3, ALPN, SNI, error behavior on Linux/macOS/Windows | Divergent ALPN, server API, and cipher behavior across OSes | Requires system `libssl.so` or vendored C build | Requires CMake + Go + Ninja + C++ |
| **Native AOT (`adeshlink`) linking** | Static archive (`libadesh_runtime.a`); zero external `.so`/`.dll` runtime dep on Linux; uses standard OS trust store APIs | Requires dynamic OpenSSL/Schannel/SecureTransport + differing ABIs | Requires system `libssl`/`libcrypto` or complex Perl/C vendoring | Heavy native C++ toolchain dependency |
| **Already pinned in `Cargo.lock`?** | **Yes** (`rustls 0.23`, `ring 0.17.14`, `rustls-pki-types 1.7`, `rustls-pemfile 2.1`, `rustls-native-certs 0.7`, `webpki-roots 0.26`, `rcgen 0.13`) | No | No | No |
| **License** | Apache-2.0 / ISC / MIT | MIT / Apache-2.0 (+ OpenSSL Apache-2.0 on Linux) | Apache-2.0 | ISC / OpenSSL |
| **WASM compatibility** | Gated cleanly via `#[cfg(not(target_arch = "wasm32"))]` (browsers manage TLS natively) | Not applicable | Not applicable | Not applicable |

---

## 3. Decision

**Selected stack:**
- `rustls = { version = "0.23", default-features = false, features = ["ring", "std", "tls12"] }`
- `rustls-pki-types = "1.7"`
- `rustls-pemfile = "2.1"`
- `rustls-native-certs = "0.7"` (system trust store on Linux, Windows `crypt32.dll`, macOS `Security.framework`)
- `webpki-roots = "0.26"` (fallback Mozilla root bundle if OS trust store is empty/unavailable in minimal containers)
- `rcgen = "0.13"` (`dev-dependencies` only, for deterministic local TLS test certificates)

All crates are **already present and pinned in the workspace `Cargo.lock`** (previously used by interpreter-only `src/runtime/stdlib_src/tls/`), introducing **zero** unaudited or overlapping TLS libraries.

### Security Policy Enforced
1. Only TLS 1.2 and TLS 1.3 are enabled (`rustls` does not implement SSLv3, TLS 1.0, or TLS 1.1).
2. Certificate chain validation and hostname/SNI verification (`rustls-webpki`) are unconditionally enabled by default.
3. Custom CA certificates can be added explicitly via PEM files/strings without disabling verification.
4. Any insecure development override requires an explicit, visibly named API (`tls_config_danger_disable_verify`) and is never reachable through defaults.
5. Private keys are loaded into `PrivateKeyDer` memory and never printed, formatted into errors, or emitted in diagnostics/traces.

### Linker Verification Requirements
Because `crates/adesh-runtime` compiles to `libadesh_runtime.a` and is linked by `adeshlink`:
- Linux: `ring` assembly objects are bundled statically inside `libadesh_runtime.a` and rely only on `getrandom` / `libc` symbols already routed by `adeshlink`.
- Windows: `ring` uses `BCryptGenRandom` (`bcrypt.dll`, already routed); `rustls-native-certs` uses `crypt32.dll` (`CertOpenSystemStoreW`, `CertEnumCertificatesInStore`, `CertCloseStore`, `CertFreeCertificateContext`, `CertGetEnhancedKeyUsage`), which will be added to `linker/src/os_router.rs`.
- macOS: `ring` uses `SecRandomCopyBytes` (`Security.framework`, already routed); `rustls-native-certs` uses `CoreFoundation` and `Security.framework` symbols (`CF*`, `kCF*`, `Sec*`, `kSec*`), which will be verified and completed in `linker/src/os_router.rs`.
