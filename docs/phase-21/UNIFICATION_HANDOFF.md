# Networking & URL Unification — Handoff Status (Done & Pending)

**Branch:** `cursor/phase-21-production-networking-366f`  
**Date:** 2026-11-30  

---

## 1. Completed Work (Done)

### A. Unified Production Engine (`crates/adesh-runtime`)
- **83/83 unit/integration tests pass** (`cargo test -p adesh-runtime`) with zero warnings.
- **Pure-Rust WHATWG URL Engine** (`crates/adesh-runtime/src/url/*`):
  - Complete WHATWG parser, IPv4/IPv6 canonicalization, IDNA/punycode, `URL`, `URLBuilder`, `URLPattern`, `URLTemplate`, `URLSecurityPolicy` (SSRF & redirect validation), `DataURL`, `URLView`, `URLSearchParams`, query parsing/formatting.
- **Unified Networking Stack** (`crates/adesh-runtime/src/net/*`):
  - `net/policy.rs`: `IPAddress`, `CidrBlock`, `SocketAddress`, `NetworkPolicy` (SSRF/CIDR/loopback/private-IP enforcement), `list_network_interfaces`.
  - `net/dns.rs` + `net/dnssec.rs`: EDNS0, DNS record types (`A`, `AAAA`, `CNAME`, `MX`, `TXT`, `NS`, `SOA`, `SRV`, `CAA`, `PTR`), DNSSEC validation, caching, Happy Eyeballs (`connect_happy_eyeballs`).
  - `net/tls.rs`: TLS 1.2/1.3, `SecurityPolicy`, `TrustStore`, certificate pinning, STARTTLS, TLS handshake tracing, `rcgen` self-signed cert generation, server/listener ALPN.
  - `net/http1.rs` + `net/http2.rs` + `net/http3.rs` + `net/http_ecosystem.rs`: HTTP/1.1, HTTP/2 ALPN multiplexing, HTTP/3 sans-IO QUIC, multipart, SSE, cookies (`CookieJar`), caching (`ResponseCache`), gzip/deflate compression, proxy validation, `Router`/middleware, `RateLimiter`, `CircuitBreaker`, `LoadBalancer`, `TestClient`, `MockClient`.
  - `net/websocket.rs`: RFC 6455 client/server, binary & fragmented frames, `permessage-deflate`, subprotocols, `RoomRegistry`, heartbeat/ping-pong, origin validation.
  - `net/obj_bridge.rs`: Unified OOP object constructor & method dispatcher (`build_net_module`, `build_dns_module`, `build_tls_module`, `build_http_module`, `build_ws_module`, `build_url_module`, `construct_named_class`, `dispatch_method`, `invoke_named_callable`), supporting both bare class names (`ServerConfig`, `Router`, `URL`) and dotted qualified names (`WebSocket.ServerConfig`, `HTTP.Router`, `URL.URLBuilder`, etc.).
  - `net/c_abi.rs`: C-ABI exports for Phase 21 `std:*` async modules plus `adesh_net_interfaces_json`, `adesh_dns_query_records_json`, `adesh_dns_happy_eyeballs`, `adesh_tls_generate_self_signed_json`, `adesh_http_gzip_compress`, `adesh_std_net_construct`, `adesh_std_net_invoke_callable`.
- **Handle Tagging & Runtime ABI** (`crates/adesh-runtime/src/lib.rs`):
  - Separated `adesh_runtime` handles (`0x5000...`, `HANDLE_COUNTER` starting at `0x1000_0000_0000_0000`) from `runtime_bridge` handles (`0x4000...`).
  - `aot_wrap_ptr` preserves tagged handles; `unpack_aot_arg`, `aot_set_field`, `aot_get_field`, and `aot_call_method_impl` resolve native closures, `adesh_runtime` handles, `EXTERNAL_VALUE_RESOLVER`, CStr strings, and `RuntimeValue::Object` method dispatch.

### B. Compiler, Typechecker, Lowering & All Execution Backends
- **`cargo check -p adeshlang` passes cleanly.**
- **Type System** (`src/typesystem/type_system/entry.rs`): Registered all networking & URL stdlib classes/types (`URL`, `URLBuilder`, `URLPattern`, `URLTemplate`, `URLSecurityPolicy`, `DataURL`, `URLView`, `URLSearchParams`, `TLS`, `SecurityPolicy`, `TrustStore`, `WebSocket`, `WebSocketServer`, `WebSocketConnection`, `ServerConfig`, `ClientConfig`, `CloseCode`, `HTTP`, `Status`, `Method`, `HttpVersion`, `HttpError`, `ClientProfile`, `Net`, `IPAddress`, `SocketAddress`, `CidrBlock`, `NetworkPolicy`, `DNS`, `DnsRecord`, etc.).
- **Parser & HIR Lowering**:
  - `src/parsing/parser/declarations.rs`: Allowed struct literals in typed variable declarations (`let cfg: ServerConfig = ServerConfig { ... };`).
  - `src/parsing/hir_lower.rs`: Preserved dotted qualified constructor names in `ExprKind::New` via `extract_new_class_name`.
- **Native AOT / ADOB / NJIT**:
  - `crates/adesh-codegen/src/stdlib_builder.rs`, `src/backends/aot/runtime_bridge.rs`, `src/backends/jit/native/resolver.rs`, `src/cli/static_imports.rs`, `src/backends/jit/native/mod.rs`: Wired unified `adesh_std_*` symbols, `HirStmt::ImportDefault` async detection, and NJIT symbol resolution.
  - `src/backends/native/lower.rs`: Added `NativeStdlibModule::Url`, separated `std:*` async namespaces (preserving `std:http` `http.get` -> `FutureInt` for `native_phase19_stdlib_test`) from OOP library modules (`Net`, `DNS`, `TLS`, `HTTP`, `WebSocket`, `URL`), and wired `LoadVar`, `MethodCall`, `Call` (`adesh_std_net_invoke_callable`), and `NewInstance` (`adesh_std_net_construct`).
- **Cranelift JIT, Tiered JIT & Adaptive JIT**:
  - Created `src/backends/common/builtins/net_bridge.rs` bridging `backends::common::builtins::RuntimeValue` <-> `adesh_runtime::RuntimeValue` for both sync OOP (`obj_bridge`) and async `std:*` (`PROMISE_RUNTIME` + `adesh_async_block_on`).
  - Wired `net_bridge` into `src/backends/common/builtins/{mod.rs,objects.rs,promises.rs}` and `src/backends/common/lir/lower/expressions.rs` (`__new_net_class`, `runtime_call_indirect`, `runtime_call_method`).
  - Wired `resolve_net_import` + `try_invoke_net_callable` + `run_main` `Promise` unwrapping across `src/backends/jit/cranelift/`, `src/backends/jit/tiered/`, and `src/backends/jit/adaptive/` (including `AdaptiveJitContext::import_aliases` and `LirInst::LoadModule`).
- **Double `main()` Execution Fix**:
  - `src/backends/common/lir/lower/core.rs` and `src/execution/runtime_core/interpreter_core.rs`: Prevented calling `main()` twice when top-level statements already invoke `main()`.
- **WASM Target Diagnostics** (`src/backends/wasm/compiler.rs`):
  - Added `Net`/`net`/`DNS`/`dns`/`TLS`/`tls`/`HTTP`/`Http`/`http`/`WebSocket`/`websocket` to `WASM-NET-E001` capability refusal (`tests/phase21_backend_parity_test.rs::wasm_rejects_phase21_os_networking_modules_with_structured_error` passes).
- **URL Stdlib Consolidation** (`src/runtime/stdlib_src/url/mod.rs`):
  - Removed duplicate legacy URL submodules (`builder.rs`, `idna_punycode.rs`, `ipv4_ipv6.rs`, `parser.rs`, `pattern.rs`, `query.rs`, `security.rs`, `special_urls.rs`, `template.rs`, `url_object.rs`, `view.rs`) in favor of `adesh-runtime/src/url/`.

---

## 2. Pending Work (To Finish Next)

### 1. Fix AOT Linker (`adeshlink` / `linker/`) `undefined reference to 'sendfile'` Blocker (Immediate)
- **Symptom observed:** Running `adesh build` on Linux x86-64 (even for a minimal `std:io` program) currently fails during linking with:
  `Native link error: error[LNK001]: undefined reference to 'sendfile'`
  `note: referenced in socket2-...rcgu.o at offset 0x1f`
- **Root cause clue:** `sendfile` IS listed in `linker/src/os_router.rs:1576` (`POSIX_EXACT`), so `OsApiRouter::classify` should route it to `DllImport { dll: "libc.so.6", ... }`, yet `linker/src/resolver.rs` (Step 4, ~line 570) or `linker/src/layout.rs` still sees it as `Undefined`. Check `linker/src/resolver.rs` lines 420–500 (why `SymbolRoute::DllImport` wasn't entered for `sendfile` — e.g. whether `crate::os_router::OsApiRouter::classify` returns `Undefined` due to `target` or `is_posix` check, or whether `socket2`'s archive member is loaded in a later pass after Step 3).
- **Impact:** Unblocks `tests/native_phase19_stdlib_test.rs` (currently 3/5 pass, 2 fail on `sendfile`), `tests/phase21_backend_parity_test.rs` (currently 1/9 pass, 8 fail on `sendfile`), and all `adesh build` AOT examples.

### 2. Complete Interpreter Unification (`src/runtime/stdlib_src/{net,dns,tls,http}` + `interpreter_core.rs`)
- Re-base or align `src/runtime/stdlib_src/{net,dns,tls,http}` and `src/stdlib/{HTTP,TLS,WebSocket,URL}.adesh` onto `adesh_runtime::{net,url}` so Interpreter and JIT/AOT share identical protocol behavior and edge-case handling (preserving AST closure callback execution via `Interpreter::call_value` for HTTP router/middleware and WebSocket callbacks).
- Ensure `src/execution/runtime_core/interpreter_core.rs` routes all `std:*` and OOP module aliases consistently across `Import`, `ImportDefault`, and `ImportNames` (e.g., `std:net` vs `Net`, `std:http` vs `HTTP`, `std:crypto:tls` vs `TLS`, `std:net:dns` vs `DNS`, `std:websocket` vs `WebSocket`, `std:url` vs `URL`).

### 3. End-to-End Backend Verification & Edge-Case Fixes
- Verify **all** `examples/phase-21-networking/*` and `examples/Libraries/{net,dns,tls,http,websocket,url}/*` across:
  - `--interpreter`
  - `--njit`
  - `--jit` (Cranelift)
  - `--tiered-jit`
  - `--adaptive-jit`
  - `adesh build` (Standalone Native AOT via `adeshlink`)
  - `--target wasm32-unknown-wasi` (WASM `URL` works; OS networking modules emit structured `WASM-NET-E001` / `WASM-ASYNC-E001`).
- Check callback handling (e.g. `HttpRouter` route handlers, `WebSocketServer` callbacks) in Cranelift/Tiered/Adaptive JIT (`net_bridge.rs`) and `Crypto` imports in `TLS` examples (e.g. `cert_inspection.adesh`) on Native/JIT backends.

### 4. Final Checks, Documentation & PR #53 Finalization
- Run full checks:
  - `cargo fmt --all -- --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test -p adesh-runtime`
  - `cargo test --test native_phase19_stdlib_test`
  - `cargo test --test phase21_examples_test`
  - `cargo test --test phase21_backend_parity_test`
- Update `docs/phase-21/*`, `CURRENT_STATE.md`, `TARGET_MATRIX.md`, `Readme.md` with verified results, and update PR #53.
