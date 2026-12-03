# Phase 21.x Backend Parity

| Capability | Interpreter | Native JIT/AOT | Browser WASM | WASI P1/P2 |
|------------|-------------|----------------|--------------|------------|
| HTTP client GET/POST | PASS | PASS | PASS (host) | PASS (host) |
| HTTP await | PASS | PASS | PASS (poll/JSPI) | PASS (poll) |
| std:http client OOP | PASS | PASS | PASS (lowered) | PASS |
| std:http server | PASS | PASS | E004 | E003/E004 |
| WebSocket client | PASS | PASS | PASS | PASS (host) |
| Streaming body chunks | PASS | PASS | PASS | PASS |
| Raw TCP/UDP | PASS | PASS | E001/E002 | E001 |
