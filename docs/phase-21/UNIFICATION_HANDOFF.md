# Networking & URL Unification — Handoff Status

**Branch:** `cursor/phase-21-production-networking-366f`  
**Date:** 2026-12-02  

---

## Completed

### 1. AOT Linker `sendfile` / platform symbol routing
- Linux `sendfile` / `sendfile64` route via `POSIX_EXACT` → `libc.so.6` (unblocks `adesh build` + Phase 19/21 AOT tests).
- Mach-O: `Authorization*` → Security.framework; `getifaddrs` / `freeifaddrs` / `if_nametoindex` / `memset_pattern*` → libSystem.
- Windows PE: expanded `crypt32` / `secur32` / `ncrypt` imports; `__GSHandlerCheck` / `__security_cookie` / `__security_check_cookie` as Intrinsic CRT stubs.

### 2. Interpreter stdlib unification
- OOP `Net` / `DNS` / `TLS` / `HTTP` / `WebSocket` / `URL` / `ATP` load from `adesh_runtime::net::obj_bridge` via `src/runtime/stdlib_src/net_bridge.rs`.
- Async `std:net` / `std:http` / `std:websocket` / `std:crypto:tls` / `std:net:dns` / `std:atp` stay on Phase 20/21 C-ABI (`phase20_async` / `phase21_net`) — no longer shadowed by legacy OOP builders.
- AST closure callbacks for Router/middleware/WebSocket preserved through tagged `interp_callbacks` + `Interpreter::call_user_function`.
- Constructor static methods (`Net.IPAddress.parse`, …) keep `__net_callable` as Objects (not flattened NativeFn).

### 3. HTTP/1.1 + HTTP/2 + HTTP/3
- Production engines in `crates/adesh-runtime/src/net/{http1,http2,http3,http_ecosystem}.rs`.
- HTTP/3 C-ABI: `adesh_h3_*` (+ `adesh_std_h3_*`) wired through `phase21_net`, `stdlib_builder`, native lower, NJIT resolver, JIT `net_bridge`.
- HTTP/3 uses quinn-proto sans-IO over Phase 20 UDP (no Tokio on the production path); static-only QPACK with SETTINGS capacity/blocked=0.

### 4. ATP (Adesh Transport Protocol) — all native modes
- Engine moved to `crates/adesh-runtime/src/net/atp/` (shared UDP + async reactor).
- C-ABI: `adesh_atp_*` (+ `adesh_std_atp_*`); `obj_bridge::build_atp_module`.
- Wired across Interpreter, NJIT, Cranelift JIT, Tiered JIT, Adaptive JIT, Native AOT (`adesh build`), with WASM `WASM-NET-E001` refusal.
- Example: `examples/phase-21-networking/26-atp-loopback/` (`main.adesh` OOP + `main_std_atp.adesh` async).
- Spec: `docs/ATP — Adesh Transport Protocol.md`.

### 5. CI hygiene
- `cargo fmt --all`, `clippy -p adesh-runtime --all-targets -- -D warnings`.
- `cargo audit`: RUSTSEC-2026-0620 fixed by bumping `ed25519-dalek`/`x25519-dalek` → 3.0 / `curve25519-dalek` → 5.1.0; yanked `chacha20` 0.10.1 → 0.10.2.

---

## Verification snapshot (Linux x86-64)

| Suite | Result |
|-------|--------|
| `cargo test -p adesh-runtime --lib` | 132 pass |
| `cargo test -p adesh-runtime --test atp_loopback_test` | 1 pass |
| `cargo test --test native_phase19_stdlib_test` | 5/5 |
| `cargo test --test phase21_backend_parity_test` | 9/9 |
| `cargo test --test phase21_examples_test` | 26 examples (incl. ATP) |
| ATP loopback | Interpreter / NJIT / Cranelift / Tiered / Adaptive / AOT |
| `cargo audit` | 0 vulnerabilities (yanked `pin-project-lite` warning only) |

---

## Notes / follow-ups
- Legacy `src/runtime/stdlib_src/{net,dns,tls,http}` source trees remain for tests/helpers but public Interpreter OOP surfaces go through `net_bridge` → `obj_bridge`.
- HTTP/3 Auto policy remains opt-in (`Http3Preferred` / `Http3Only`); static-only QPACK is intentional for the current interop matrix.
- Full `cargo clippy --workspace --all-targets -D warnings` may still surface lints outside `adesh-runtime`; runtime crate is clean.
