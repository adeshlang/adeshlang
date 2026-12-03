# Phase 21.x Completion Audit (post-PR #54)

**Date:** 2026-12-03  
**Base PR:** #54 (`cursor/phase-21x-wasm-wasi-certification-366f`) on Phase 21 #53  
**Working branch:** `cursor/phase-21x-async-host-abi-366f`

## PR state inspected

| PR | Branch | Gate status | Notes |
|----|--------|-------------|-------|
| #53 | `cursor/phase-21-production-networking-366f` → `main` | Open | Native Phase 21 stack |
| #54 | `cursor/phase-21x-wasm-wasi-certification-366f` → #53 | Open; PR gates PASS on `3fb9049` | Progress cert; sync Fetch prototype |

## Gap inventory (verified against code)

| Gap | Status before this branch | Approach |
|-----|---------------------------|----------|
| Sync-only `__host_http_get_status/text` | Prototype | Replace with handle ABI: request/status/body_len/read/free |
| Fixed `HTTP_TEXT_SCRATCH` 4 KiB | Prototype assumption | Remove; use `alloc` + host `read_body` into caller buffer |
| Methods / headers / POST body | Missing on WASM Env path | Encode in `adesh_http_request` |
| Promise/`await` suspension | `await` unwrap-only in WASM backend | **No JSPI/Asyncify** in toolchain; use Worker+SAB for sync-looking ops + document; optional poll handles for concurrent starts |
| `std:http` OOP on WASM | Import allowlist only | Lower thin `__host_http_*` helpers; native OOP remains interpreter/native |
| Browser WebSocket from AdeshLang | JS-only | Add `__host_ws_*` Env imports |
| WASI Preview 2 HTTP/sockets | Enum-only `NetTarget::WasiPreview2` | Keep diagnostics; document blocked until Component Model |
| Fixed scratch / growth | Bug risk | Grow memory + alloc-backed reads |

## Async architecture decision

| Option | Fit for this backend | Decision |
|--------|----------------------|----------|
| JSPI | Zero existing support; uneven browsers | Not now |
| Asyncify | Binary rewrite; custom encoder | Reject |
| Host handle + Worker/SAB | Matches plan + existing Worker path | **Adopt** |
| True `await` state machines in WASM compiler | Large Phase 22 item | Defer; document in Phase 22 readiness |

## WASI decision

- Preview 1: `fd_write` only — **keep** `WASI-NET-E001`/`E003` diagnostics.
- Preview 2 / Component Model / `wasi:http`: **not implemented**; do not claim from enum.
- Phase 22 readiness will describe the Component Model path without starting the rewrite.
