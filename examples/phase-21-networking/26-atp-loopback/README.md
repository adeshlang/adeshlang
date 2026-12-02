# 26 — ATP Loopback

Minimal Adesh Transport Protocol listen/connect/send/recv smoke examples.

## OOP (`import ATP`) — Interpreter

```bash
cargo run --bin adesh -- run --interpreter examples/phase-21-networking/26-atp-loopback/main.adesh
```

Expect `atp-loopback-ok`.

## C-ABI (`import "std:atp"`) — Interpreter

```bash
cargo run --bin adesh -- run --interpreter examples/phase-21-networking/26-atp-loopback/main_std_atp.adesh
```

Expect `atp-loopback-ok`.

WASM targets refuse `ATP` / `std:atp` with `WASM-NET-E001`.
