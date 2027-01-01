# Compatibility & Status Boundaries

ADI and coding agents target the **current repository implementation**, not historical snapshots.

Canonical status files: `CURRENT_STATE.md`, `TARGET_MATRIX.md`, `doc_status/TOOLCHAIN_CAPABILITIES.md`, and `doc_status/phase-29/`.

- **Implemented & Verified:** Frontend (lexer/parser/HIR/CFG borrow/async), Interpreter, Native AOT + `adeshlink` on Linux x86-64 and Windows x86-64, WASM/WASI Preview 1 & Browser Env ABI, Adesh Native JIT & Cranelift NJIT parity subset, Phase 20/21 native networking (`std:http` HTTP/1.1 & HTTP/2, `std:crypto:tls`, `std:websocket`, `std:atp`).
- **Partial / Experimental:** Phase 28/29 unified 4-engine handle lifecycle & interpreter structured cancellation, Runtime ABI v2 migration, `VIR` (`ADESH_USE_VIR=1`), `--codegen=wasm-standalone`, GPU/MLIR (`--gpu`, debug builds only), Tier 2 targets (macOS, AArch64 Linux, RISC-V 64 Linux, DSP56000).
- **Planned / Refused:** Generic trait bounds (`<T: Ord>`), full HTTP/3 QUIC/QPACK, `riscv32imac-unknown-none-elf`, `i686-pc-windows-*` PE32, release certification from debug-only sessions.

Always state clearly when a feature is experimental or unverified.
