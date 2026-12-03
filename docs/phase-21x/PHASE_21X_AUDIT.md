# Phase 21.x Audit — WASM/WASI Networking, Stdlib Parity & Certification Gaps

**Updated:** 2026-12-03  
**Base branch:** `cursor/phase-21-production-networking-366f` (`7e78d13`)  
**Working branch:** `cursor/phase-21x-wasm-wasi-certification-366f`  
**Method:** Code inspection + executable evidence; docs claims were not trusted blindly.

> Note: Early audit subagents that concluded “Fetch/WebSocket are capability metadata only” and “no AdeshLang-native net tests” are **stale** relative to this branch. Prefer the tables below and `PHASE_21X_CERTIFICATION_MATRIX.md`.

Classification key: **Implemented and verified** | **Implemented but not verified** | **Partially implemented** | **Not implemented** | **Fundamentally unsupported**

---

## 1. PR #53 / Phase 21 native status

| Item | Status | Evidence |
|------|--------|----------|
| Native TCP/UDP/DNS/TLS/HTTP/1.1/HTTP/2/WebSocket | Implemented and verified (Linux CI Light + runtime suites) | `crates/adesh-runtime/src/net/*` |
| HTTP/3 + ATP | Implemented on native backends | `http3.rs`, `net/atp/`, C-ABI, example `26-atp-loopback` |
| Interpreter OOP unification | Implemented and verified | `net_bridge.rs` → `obj_bridge.rs` |
| Workspace full suite | **Not verified** historically (CANCELLED ≠ PASS) | Must re-check on current CI; cancelled jobs are never PASS |
| Docs claiming HTTP/3 “deferred” | **Stale** (must reconcile in final report) | `PHASE_21_FINAL_REPORT.md` vs tree |

---

## 2. Browser WASM networking

| Capability | Classification | Evidence |
|------------|----------------|----------|
| Host `fetch()` via JS bridge | **Implemented and verified** | `examples/phase-21x-wasm/host/adesh_browser_net.js`; Node + Playwright PASS |
| Host WebSocket | **Implemented and verified** | Same bridge + `playwright_websocket_echo.mjs` PASS |
| AbortController / timeout / CORS diagnostics | **Implemented and verified** (host layer) | `WASM-NET-E003` CORS harness; timeout path in host_selftest |
| AdeshLang → host sync HTTP status | **Implemented and verified** | `__host_http_get_status` → `env.adesh_http_get_status`; Worker+SAB; `wasm_http_e2e.mjs` BR-HTTP-HOST-01/02 PASS |
| Full `std:http` surface on Browser WASM | **Partially implemented** | Import allowed on Env ABI; high-level OOP still native-oriented; status bridge is the verified MVP entry |
| Async Promise ↔ AdeshLang await on WASM | **Partially implemented** | WASM `await` still mostly unwraps; sync SAB host path used for Fetch status |
| Raw TCP/UDP/DNS/custom TLS/servers | **Fundamentally unsupported** | Compile-time `WASM-NET-E001` / host `unsupportedTcp`/`Udp` |
| Structured diagnostics E001–E004 | **Implemented and verified** | Compiler + host bridge + Playwright CORS |

---

## 3. WASI networking

| Capability | Classification | Evidence |
|------------|----------------|----------|
| WASI Preview 1 ABI (fd_write adapters) | Partially implemented | `src/backends/wasm/wasi.rs` |
| WASI Preview 2 / `wasi:http` / sockets | **Not implemented** / **Fundamentally unsupported** on current adapter | No Preview 2 component wiring in this toolchain |
| Precise `WASI-NET-E00x` diagnostics | **Implemented and verified** | `unsupported-http` → `WASI-NET-E003`; `unsupported-tcp` → `WASI-NET-E001` |
| WASI HTTP / TCP runtime | **Not implemented** (blocked by ABI) | Documented; must not fake success |

---

## 4. Unified stdlib API across targets

| Area | Classification | Notes |
|------|----------------|-------|
| Native Interpreter / NJIT / AOT / JITs | Implemented and verified | Phase 21 |
| Browser WASM host HTTP entry | Partially implemented | `__host_http_get_status` verified; full `std:http` parity pending |
| WASI same API | Fundamentally unsupported on P1 | Diagnostics only |
| `NetTarget` / `target_caps` | Implemented and verified (unit) | `crates/adesh-runtime/src/net/target_caps.rs` |

---

## 5. AdeshLang-native testing

| Item | Classification | Evidence |
|------|----------------|----------|
| `adesh test` CLI + `export test fn` | Implemented and verified | stdlib packs under `tests/adesh/stdlib/` |
| Networking capability packs | Partially implemented | `tests/adesh/net_browser`, `net_wasi` + host E2E |
| Backend parity for WASM networking | Partially implemented | Host E2E Node; Playwright for JS bridge |

---

## 6. Examples

| Category | Classification | Notes |
|----------|----------------|-------|
| Native Phase 21 examples 01–26 | Implemented and verified (native) | Prior suites |
| Browser Fetch / WebSocket HTML + Playwright | Implemented and verified | `examples/phase-21x-wasm/browser/*` |
| AdeshLang host HTTP example | Implemented and verified | `examples/phase-21x-wasm/adesh/host_http_get_status.adesh` |
| WASI unsupported demos | Implemented and verified (compile-fail diagnostics) | `examples/phase-21x-wasi/*` |

---

## 7. Remaining backlog (honest)

1. Full `std:http` / `std:websocket` OOP on Browser Env (beyond status GET).  
2. True Promise suspension for WASM async (or JSPI when available).  
3. WASI Preview 2 only if/when ABI + runtime are adopted — until then diagnostics remain correct.  
4. Expand AdeshLang-native networking packs for native TCP/HTTP with executable assertions.  
5. Reconcile Phase 21 final docs; never treat CANCELLED/SKIPPED as PASS.  
6. Workspace-gate green verification on current branch.
