# Phase 21.x Test Matrix

**Status key:** `PASS` | `FAIL` | `CANCELLED` | `SKIPPED` | `NOT_APPLICABLE` | `PENDING`

Cancelled and skipped must never be recorded as PASS.

## Browser Fetch / WebSocket (executable)

| ID | Scenario | Status |
|----|----------|--------|
| BR-HTTP-01..07 | Host bridge scenarios | PASS |
| BR-HTTP-HOST-01..05 | AdeshLang `__host_http_*` | PASS |
| BR-HTTP-AWAIT-01 | `await` + poll | PASS |
| BR-HTTP-STREAM-01 | `read_chunk` | PASS |
| BR-HTTP-STD-01 | `std:http` OOP | PASS |
| BR-HTTP-CANCEL-01 | cancel handle | PASS |
| BR-WS-HOST-01 | WS echo | PASS |

## WASI

| ID | Scenario | Status |
|----|----------|--------|
| WASI-HTTP-01 | Host-bridged P1 | PASS |
| WASI-HTTP-P2-01 | `wasm32-wasi-preview2` | PASS |
| WASI-HTTP-P2-02 | await/poll on P2 | PASS |
| WASI-TCP-01 | `std:net` → `WASI-NET-E001` | PASS |

## Stress / bench

| ID | Scenario | Status |
|----|----------|--------|
| BENCH-01 | `bench_http.mjs` | PASS (measured) |
| STRESS-01 | concurrency/large/cancel/repeat/WS | PASS |

## AdeshLang-native packs

| Pack | Path | Status |
|------|------|--------|
| HTTP/DNS/TCP/WS/UDP + concurrent/cancel/large/stream/POST/WS pack | `tests/adesh/net/` | PASS under `adesh test` (native) |
| browser / WASI capability notes | `tests/adesh/net_browser/`, `net_wasi/` | PASS |
