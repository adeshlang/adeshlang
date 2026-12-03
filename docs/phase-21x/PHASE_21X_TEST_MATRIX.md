# Phase 21.x Test Matrix

**Status key:** `PASS` | `FAIL` | `CANCELLED` | `SKIPPED` | `NOT_APPLICABLE` | `PENDING`

Cancelled and skipped must never be recorded as PASS.

## Infrastructure

| ID | Check | Native Linux | Browser WASM | WASI P1 | Notes |
|----|-------|--------------|--------------|---------|-------|
| INFRA-01 | `adesh test` discovery (`export test fn`) | PASS (existing) | PENDING | PENDING | `src/testing/mod.rs` |
| INFRA-02 | Backend matrix `--backend-check` | PASS (existing) | PENDING | PENDING | |
| INFRA-03 | CI does not treat CANCELLED as PASS | PENDING | PENDING | PENDING | Gate for certification |
| INFRA-04 | Headless Chrome / Playwright available | N/A | PENDING | N/A | Chrome + chromium-headless-shell installed in agent VM |
| INFRA-05 | wasmtime Preview 1 `fd_write` host | N/A | N/A | PASS (existing linker suites) | |

## Capability diagnostics

| ID | Capability | Native | Browser | WASI P1 | Expected |
|----|------------|--------|---------|---------|----------|
| CAP-01 | Raw TCP | PASS | Unsupported `WASM-NET-E001` (PASS assert) | Unsupported `WASI-NET-E001` | Browser assert PASS; WASI HTTP uses E003 |
| CAP-02 | Raw UDP | PASS | `WASM-NET-E001` | `WASI-NET-E001` | PENDING |
| CAP-03 | Custom TLS sockets | PASS | `WASM-NET-E001` (browser-managed TLS) | `WASI-NET-E001` | PENDING |
| CAP-04 | DNS resolver | PASS | `WASM-NET-E004` / browser-managed | `WASI-NET-E001` | PENDING |
| CAP-05 | HTTP client | PASS | Host Fetch (PENDING impl) | `WASI-NET-E001` until P2 | |
| CAP-06 | WebSocket client | PASS | Host WebSocket (PENDING impl) | `WASI-NET-E001` | |
| CAP-07 | HTTP/2 native | PASS | N/A (Fetch opaque) | N/A | |
| CAP-08 | HTTP/3 / QUIC | PASS (native engine) | N/A | N/A | |
| CAP-09 | ATP | PASS | Unsupported | Unsupported | |

## Browser Fetch / WebSocket (executable)

| ID | Scenario | Status |
|----|----------|--------|
| BR-HTTP-01 | GET text | PASS (Node host + Playwright) |
| BR-HTTP-02 | POST JSON | PASS (Node host) |
| BR-HTTP-03 | Custom headers | PENDING |
| BR-HTTP-04 | Binary body | PENDING |
| BR-HTTP-05 | AbortController cancel | PENDING |
| BR-HTTP-06 | Timeout | PENDING |
| BR-HTTP-07 | CORS failure diagnostic | PENDING |
| BR-WS-01 | Connect + text echo | PASS (Node host + Playwright) |
| BR-WS-02 | Binary message | PENDING |
| BR-WS-03 | Close code/reason | PENDING |
| BR-WS-04 | Error / cleanup | PENDING |

## WASI

| ID | Scenario | Status |
|----|----------|--------|
| WASI-HTTP-01 | Compile/import `std:http` → `WASI-NET-E003` | PASS |
| WASI-TCP-01 | Import `std:net` → `WASI-NET-E001` / `WASM-ASYNC-E001` as applicable | PENDING |
| WASI-P1-01 | Print via `fd_write` | PASS (existing) |

## Native Phase 21 regression

| ID | Suite | Status on `7e78d13` |
|----|-------|---------------------|
| NAT-01 | Light checks | PASS |
| NAT-02 | Workspace full suite | **CANCELLED** (must re-run → PASS) |
| NAT-03 | Mach-O / Windows PE / Low-width / audit | PASS |
| NAT-04 | phase21 examples / parity | PASS historically; re-confirm after 21.x |

## AdeshLang-native packs (to add)

| Pack | Path (planned) | Coverage |
|------|----------------|----------|
| stdlib-core | `tests/adesh/stdlib/` | strings, arrays, maps, JSON, time |
| net-native | `tests/adesh/net/` | HTTP/TCP/WS where native |
| net-browser | `tests/adesh/net_browser/` | Fetch/WS via harness |
| net-wasi | `tests/adesh/net_wasi/` | diagnostic assertions |
