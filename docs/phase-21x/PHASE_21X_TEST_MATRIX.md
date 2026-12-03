# Phase 21.x Test Matrix

**Status key:** `PASS` | `FAIL` | `CANCELLED` | `SKIPPED` | `NOT_APPLICABLE` | `PENDING`

Cancelled and skipped must never be recorded as PASS.

## Infrastructure

| ID | Check | Native Linux | Browser WASM | WASI P1 | Notes |
|----|-------|--------------|--------------|---------|-------|
| INFRA-01 | `adesh test` discovery (`export test fn`) | PASS | PENDING | PENDING | `tests/adesh/stdlib/*` |
| INFRA-02 | Backend matrix `--backend-check` | PASS (existing) | PENDING | PENDING | |
| INFRA-03 | CI does not treat CANCELLED as PASS | PASS (policy enforced in cert docs) | PASS | PASS | Run `47048452759` Workspace = CANCELLED recorded as NOT PASS |
| INFRA-04 | Headless Chrome / Playwright | N/A | PASS | N/A | npm Playwright suites |
| INFRA-05 | wasmtime Preview 1 `fd_write` host | N/A | N/A | PASS (existing) | |

## Capability diagnostics

| ID | Capability | Native | Browser | WASI P1 | Status |
|----|------------|--------|---------|---------|--------|
| CAP-01 | Raw TCP | PASS | `WASM-NET-E001` PASS | `WASI-NET-E001` PASS | Verified |
| CAP-02 | Raw UDP | PASS | `WASM-NET-E002` (host) | `WASI-NET-E001` | Host diagnostic PASS |
| CAP-05 | HTTP client | PASS | Host Fetch PASS | `WASI-NET-E003` PASS | Verified |
| CAP-06 | WebSocket client | PASS | Host WS PASS | Unsupported | Verified (browser/native) |

## Browser Fetch / WebSocket (executable)

| ID | Scenario | Status |
|----|----------|--------|
| BR-HTTP-01 | GET text | PASS (Node + Playwright) |
| BR-HTTP-02 | POST JSON | PASS (Node) |
| BR-HTTP-03 | Custom headers | PASS (Node host) |
| BR-HTTP-04 | Binary body | PASS (Node host) |
| BR-HTTP-05 | AbortController cancel | PASS (Node host) |
| BR-HTTP-06 | Timeout path | PASS (Node host) |
| BR-HTTP-07 | CORS failure diagnostic | PASS (Playwright) |
| BR-HTTP-HOST-01 | AdeshLang `__host_http_get_status` data: URL | PASS |
| BR-HTTP-HOST-02 | AdeshLang → live loopback HTTP | PASS |
| BR-HTTP-HOST-03 | AdeshLang `__host_http_get_text` data: URL body | PASS |
| BR-HTTP-HOST-04 | AdeshLang `__host_http_get_text` loopback body | PASS |
| BR-WS-01 | Connect + text echo | PASS (Node + Playwright) |
| BR-WS-02 | Binary message | PASS (Node host) |
| BR-WS-03 | Close code/reason | PASS (Node host) |

## WASI

| ID | Scenario | Status |
|----|----------|--------|
| WASI-HTTP-01 | Import `std:http` → `WASI-NET-E003` | PASS |
| WASI-TCP-01 | Import `std:net` → `WASI-NET-E001` | PASS |
| WASI-P1-01 | Print via `fd_write` | PASS (existing) |

## AdeshLang-native packs

| Pack | Path | Status |
|------|------|--------|
| arrays/strings/maps/json/encoding/async | `tests/adesh/stdlib/` | PASS (`adesh test`) |
| browser capability notes | `tests/adesh/net_browser/` | PASS |
| WASI capability notes | `tests/adesh/net_wasi/` | PASS |

## Native Phase 21 regression

| ID | Suite | Status |
|----|-------|--------|
| NAT-01 | Light checks / phase21 runtime | PASS on `6a3d9aa` (run 47048452759) |
| NAT-02 | Workspace full suite | CANCELLED on `6a3d9aa` (45m timeout) — not PASS; follow-up raises timeout to 90m |
