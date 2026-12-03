# Phase 21.x Security Audit

| Control | Status |
|---------|--------|
| CORS failures → `WASM-NET-E003` | PASS |
| Raw sockets refuse (no silent stub) | PASS |
| Max HTTP body 8 MiB on host | PASS |
| UTF-8 fatal decode helper for text validation | PASS |
| Cancel aborts Worker fetch (best-effort) | PASS |
| Native TLS verification unchanged | PASS |
| WASI capability denies for raw sockets | PASS |
