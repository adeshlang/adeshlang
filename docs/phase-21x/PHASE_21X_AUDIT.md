# Phase 21.x Audit — WASM/WASI Networking, Stdlib Parity & Certification Gaps

**Date:** 2026-12-03  
**Base branch:** `cursor/phase-21-production-networking-366f` (`7e78d13`)  
**Working branch:** `cursor/phase-21x-wasm-wasi-certification-366f`  
**Method:** Code inspection + executable evidence; docs claims were not trusted blindly.

---

## 1. PR #53 / Phase 21 native status

| Item | Status | Evidence |
|------|--------|----------|
| Native TCP/UDP/DNS/TLS/HTTP/1.1/HTTP/2/WebSocket | Implemented and verified (Linux CI Light + runtime suites) | `crates/adesh-runtime/src/net/*`, prior CI Light green |
| HTTP/3 + ATP | Implemented on native backends | `http3.rs`, `net/atp/`, C-ABI, example `26-atp-loopback` |
| Interpreter OOP unification | Implemented and verified | `net_bridge.rs` → `obj_bridge.rs`; WS/TLS export tests green |
| Workspace full suite on `7e78d13` | **Not verified** — job **CANCELLED** mid “Full workspace test suite” | GitHub Actions run `46987210871` (Workspace `cancelled`, not PASS) |
| Docs claiming HTTP/3 “deferred” | **Stale / inaccurate** | `PHASE_21_FINAL_REPORT.md` §6 vs actual `http3` + ATP in tree |

**CI reporting issue:** a prior agent notification treated cancelled Workspace as success. Cancelled ≠ PASS. Phase 21.x must not repeat that.

---

## 2. Browser WASM networking

| Capability | Classification | Evidence |
|------------|----------------|----------|
| Capability JSON claiming Fetch/WebSocket bridges | **Partially implemented (metadata only)** | `crates/adesh-wasm/src/lib.rs` `adesh_wasm_net_capabilities` hard-codes `http_fetch_host_bridge: true` with **no** `fetch()`/`WebSocket` host code |
| Real `fetch()` client | **Not implemented** | No JS host import implementing HTTP; no wasm-bindgen/`web_sys` usage |
| Real browser `WebSocket` | **Not implemented** | Same |
| AbortController / timeout / CORS diagnostics | **Not implemented** | — |
| Async Promise ↔ AdeshLang await | **Partially implemented** | WASM `await` currently evaluates the inner expr (no Promise suspension) in `compiler.rs` |
| Raw TCP/UDP/DNS/custom TLS/servers | **Fundamentally unsupported** | Correct intent; compiler emits `WASM-NET-E001` for OS modules |
| Structured diagnostics E002–E004 | **Not implemented** | Only `WASM-NET-E001` / `WASM-ASYNC-E001` exist |
| Browser HTML/JS harness for networking | **Not implemented** | `write_js_loader` only has print/alloc/file helpers |
| Headless browser execution tests | **Not implemented** | Final report admits container had no browser run; this VM now has Chrome + Playwright chromium |

---

## 3. WASI networking

| Capability | Classification | Evidence |
|------------|----------------|----------|
| WASI Preview 1 ABI | **Partially implemented** | `src/backends/wasm/wasi.rs` — `fd_write` + print/alloc adapters only |
| WASI Preview 2 / Component Model | **Not implemented** | No `wasi:http` / `wasi:sockets` wiring |
| TCP/UDP/DNS via WASI sockets | **Not implemented** | Preview 1 path has no socket imports |
| WASI HTTP | **Not implemented** | — |
| Precise `WASI-NET-E00x` diagnostics | **Not implemented** | Networking refusal reuses `WASM-NET-E001` even for WASI |
| Capability / permission denial paths | **Not implemented** | — |
| wasmtime execution for WASI P1 print | **Implemented and verified** (linker/WASI hello paths) | `tests/wasm_wasmtime_execution_test.rs` |

---

## 4. Unified stdlib API across targets

| Area | Classification | Notes |
|------|----------------|-------|
| Native Interpreter / NJIT / AOT / JITs | Implemented and verified | Phase 21 unification |
| Browser WASM same `std:http` / `std:websocket` source | **Not implemented** | Compiler **rejects** `std:http` / `std:websocket` imports for all WASM ABIs |
| WASI same API with runtime-dependent backend | **Not implemented** | Same rejection |
| Target capability matrix in runtime | **Partially implemented** | JSON report only; not used for dispatch |

---

## 5. AdeshLang-native testing

| Item | Classification | Evidence |
|------|----------------|----------|
| `adesh test` CLI | **Implemented** | `src/main.rs` `"run" \| "test"`; `src/testing/mod.rs` harness |
| `export test fn` + `assert_eq` | **Implemented** | Parser `TokenKind::Test`; builtins |
| Filtering, backend-check, JSON report | **Implemented** | `TestRunOptions` |
| Substantial networking tests in `.adesh` | **Not implemented** | Array tests under `examples/arrays/tests/*.test.adesh`; networking coverage is mostly Rust |
| `--target wasm` / `--target wasi` test runners | **Partially implemented** | Backend matrix exists; WASM/WASI networking targets not certified |
| Example execution as tests | **Implemented for native Phase 21** | `tests/phase21_examples_test.rs` (Interpreter/NJIT/AOT) |

---

## 6. Examples

| Category | Classification | Notes |
|----------|----------------|-------|
| Native Phase 21 examples 01–26 | Implemented and verified (native) | Prior suites; Workspace cancel means re-verify under 21.x |
| Browser Fetch / WebSocket examples | **Not implemented** | No `examples/phase-21x-*` browser trees yet |
| WASI HTTP / sockets examples | **Not implemented** | — |
| Unsupported-capability diagnostic demos | **Partially implemented** | WASM compile refusal exists; not a runnable diagnostic demo suite |

---

## 7. Documentation inconsistencies (must reconcile)

1. `PHASE_21_FINAL_REPORT.md` says HTTP/3 deferred — **false** (HTTP/3 + ATP landed).  
2. Claims browser Fetch/WebSocket “bridges” — **false** (capability flags only).  
3. CI “green” must exclude CANCELLED/SKIPPED as PASS.  
4. `UNIFICATION_HANDOFF.md` follow-ups still accurate for legacy helper trees / static QPACK.

---

## 8. Priority backlog (execution order)

1. Honest diagnostics + capability matrix module (Browser vs WASI P1 vs Native).  
2. Real browser host Fetch + WebSocket + JS/HTML harness + Playwright/Node execution.  
3. Allow `std:http` / `std:websocket` on browser Env ABI via host bridge lowering.  
4. WASI-NET diagnostics; sockets/HTTP only where ABI/runtime supports (document P2 gap).  
5. AdeshLang-native stdlib + networking test packs; example trees; CI jobs that cannot misreport cancel as pass.  
6. Certification reports with evidence IDs.
