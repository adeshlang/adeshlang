# Phase 21 Native Toolchain & Linker Integration

> Design record from the time this was built. For what works today, see [status](../../status.md).

**Date:** 2026-11-30  
**Branch:** `cursor/phase-21-production-networking-366f`  
**Target Verified On-Host:** `x86_64-unknown-linux-gnu` (ELF64 dynamic executable via `adeshlink`)

---

## 1. End-to-End Native Compilation Pipeline

Phase 21 networking applications compile and execute natively through AdeshLang's own compiler, code generator, object emitter, and linker — without substituting LLVM, Clang, GCC, or `rustc` to compile AdeshLang source:

```text
AdeshLang Source (.adesh)
        |
        v
Lexer / Parser  (src/parsing/)
        |
        v
AST -> Typed HIR -> Async & Borrow Analysis  (src/parsing/{async_analysis,cfg_borrow,hir_type_verify}.rs)
        |
        v
Coroutine & Native Lowering -> Machine IR (SSA)  (src/backends/native/{lower,coroutine}.rs)
        |
        v
AdeshLang Native Code Generator & Register Allocator  (crates/adesh-codegen/)
        |
        v
ADOB Object Emission (.adob) + Stdlib Archive (libadesh_stdlib.adob)  (crates/adesh-object/, stdlib_builder.rs)
        |
        v
adeshlink Native Linker (ELF64 / PE32+ / Mach-O)  (linker/src/)
        |
        v
Standalone Native Executable (runs independently of `adesh` compiler)
        |
        v
Operating System (Linux epoll / Windows IOCP / macOS kqueue)
```

---

## 2. Standard Library & C-ABI Boundary

AdeshLang preserves a strict separation between the language-facing standard library and the native OS/TLS runtime:

1. **Public AdeshLang Modules** (`std:net`, `std:net:dns`, `std:crypto:tls`, `std:http`, `std:websocket`, `std:net:diagnostics`):
   - Type-checked and resolved in `src/backends/native/lower.rs` and `src/runtime/stdlib_src/phase21_net.rs`.
   - Emitted into the compiled target-aware native stdlib archive (`crates/adesh-codegen/src/stdlib_builder.rs`) as **121 thin `adesh_std_*` ADOB thunks** forwarding cleanly to `adesh_{net,dns,tls,http,h2,ws,net_diag}_*`.
2. **Native Runtime FFI Boundary** (`crates/adesh-runtime/src/net/c_abi.rs`):
   - Exports **121 `#[unsafe(no_mangle)] pub extern "C"` functions** packaged into `libadesh_runtime.a` (`staticlib`).
   - All C-ABI entry points wrap execution in `ffi_guard` (panic containment across FFI boundaries) and delegate directly to the Phase 20 `global_runtime()` (`AsyncRuntime`), so networking shares the exact same epoll/kqueue/IOCP reactor and work-stealing executor.
   - All strings passed across the C-ABI boundary use AdeshLang's tagged runtime string representation (`RuntimeValue` handle / readable C-string probe), with last-error codes and messages queryable per thread (`net_last_error_code`, `net_last_error_message`).
3. **NJIT Symbol Resolution** (`src/backends/jit/native/resolver.rs`):
   - Registers all 121 `adesh_*` Phase 21 runtime symbols alongside their `adesh_std_*` aliases directly in `StandardHostSymbolResolver`, ensuring NJIT executes the identical native runtime implementations.
4. **Interpreter Dispatch** (`src/runtime/stdlib_src/phase21_net.rs`, `src/execution/runtime_core/interpreter_core.rs`):
   - Maps all 121 `std:*` networking functions directly onto the exact same `adesh_runtime::net` implementation — zero duplicated protocol logic and zero mock shims.

---

## 3. Native Toolchain & Linker Fixes Made During Phase 21

Executing real TLS (`rustls` + `ring`) and networking programs through `adeshlink` surfaced and resolved **four real native-toolchain bugs** that are now permanently fixed and regression-tested:

| Component | File | Root Cause | Fix & Verification |
|---|---|---|---|
| **ELF64 `PT_TLS` Alignment (`adeshlink`)** | `linker/src/layout.rs` | Dynamic ELF64 executables linking `libadesh_runtime.a` (which includes `rustls`/`ring` thread-local state) placed `.tdata`/`.tbss` without preserving `PT_TLS` `p_align` congruence (`p_vaddr % p_align == p_offset % p_align`), causing glibc `ld-linux` TLS initialization faults. | Fixed `PT_TLS` section alignment and offset congruence in `linker/src/layout.rs`; verified all 25 dynamically linked ELF64 networking executables execute cleanly. |
| **OS Symbol Routing (`adeshlink`)** | `linker/src/os_router.rs` | (a) Linux `sendfile64` / `sendfile` from `std`/runtime archive needed explicit `libc.so.6` routing; (b) Windows `rustls-platform-verifier` / `rustls-native-certs` require `crypt32.dll` (`CertOpenSystemStore*`, `CertEnumCertificatesInStore`, etc.); (c) macOS requires `CoreFoundation.framework` & `Security.framework`. | Added `sendfile` routing on Linux, `crypt32.dll` certificate-store symbols on Windows PE, and `CoreFoundation` + `Security` framework routing on macOS Mach-O. |
| **Register Allocator Call-Split Copyback (`adesh-codegen`)** | `crates/adesh-codegen/src/register_alloc/mod.rs` | When a call split evicted a live virtual register into a spill slot that was later reused along a CFG edge, copyback clobbered the reused slot — manifesting in complex multi-call networking programs (e.g., HTTP server + client + headers in one function). | Fixed edge copyback ordering/slot tracking in `register_alloc/mod.rs`; verified all 195 `adesh-codegen` tests + all 25 networking examples pass. |
| **Unix C-String ABI Probe (`adesh-runtime`)** | `crates/adesh-runtime/src/lib.rs` | `readable_cstr_prefix_len` called `msync` on only a single 4 KiB page (`4096`), truncating/blanking any `.rodata` string literal straddling a 4 KiB page boundary or exceeding 4 KiB (such as PEM certificates/keys in TLS/HTTPS/HTTP2/WSS AOT binaries). | Probed contiguous readable pages up to `MAX_CSTR_PROBE_BYTES = 64 * 1024`; added regression test `cstr_abi_probe_handles_page_boundary_and_long_strings` in `phase21_foundation_tests.rs`. |

---

## 4. External Libraries Linked Into Native AOT Executables

| Platform | Linked System / Static Libraries | Purpose |
|---|---|---|
| **Linux x86-64** | `libadesh_runtime.a` (statically linked via `adeshlink`), `libc.so.6`, `libm.so.6`, `libpthread.so.0`/`libc`, `libdl.so.2`, `libgcc_s.so.1` | Phase 20/21 async runtime, `rustls 0.23` + `ring` (compiled into `libadesh_runtime.a`, zero external OpenSSL `.so` dependency!), OS sockets/epoll/DNS |
| **Windows x86-64** | `adesh_runtime.lib`, `kernel32.dll`, `ws2_32.dll`, `bcrypt.dll`, `ntdll.dll`, `crypt32.dll`, `advapi32.dll` | Winsock2 + IOCP, `ring` CSPRNG, Windows CryptoAPI system root certificate store (`crypt32.dll`) |
| **macOS (x86-64 / AArch64)** | `libadesh_runtime.a`, `libSystem.B.dylib`, `CoreFoundation.framework`, `Security.framework` | BSD sockets + `kqueue`, macOS Keychain root certificate store (`Security.framework`) |

Notably, because TLS uses `rustls 0.23` + `ring` (statically archived inside `libadesh_runtime.a`), native AdeshLang executables have **no runtime dependency on system `libssl.so` or `libcrypto.so`** across Linux distributions!

---

## 5. Native AOT Certification Matrix (12 Mandatory Applications)

Every application below was compiled through `adesh build <source> -o <bin>` (`Source -> HIR -> Machine IR -> x86-64 -> ADOB -> adeshlink -> ELF64`) and executed as a standalone OS process on Linux `x86_64-unknown-linux-gnu` via `tests/phase21_examples_test.rs` and `scripts/run_phase21_examples.sh`:

| # | Application | Source File | Build Command | Linker & Output | Standalone Execution Result |
|---:|---|---|---|---|---|
| 1 | **TCP Echo Client & Server** | `examples/phase-21-networking/03-tcp-echo/main.adesh` | `adesh build .../03-tcp-echo/main.adesh -o tcp_echo` | `adeshlink` → ELF64 | PASS — verified concurrent echo round-trip (`echo:ping-1`, `echo:ping-2`, `echo:ping-3`) |
| 2 | **UDP Communication** | `examples/phase-21-networking/04-udp-client/main.adesh` & `05-udp-server/main.adesh` | `adesh build .../04-udp-client/main.adesh -o udp_cli` | `adeshlink` → ELF64 | PASS — IPv4 datagram bind, send, receive, peer-port verification |
| 3 | **Async DNS Lookup** | `examples/phase-21-networking/06-dns-lookup/main.adesh` | `adesh build .../06-dns-lookup/main.adesh -o dns_lookup` | `adeshlink` → ELF64 | PASS — resolved `localhost` to IPv4/IPv6 + TTL cache hit verification |
| 4 | **HTTPS GET Request** | `examples/phase-21-networking/07-https-get/main.adesh` | `adesh build .../07-https-get/main.adesh -o https_get` | `adeshlink` → ELF64 | PASS — TLS 1.3 HTTPS GET against local CA-verified TLS server (`status=200`) |
| 5 | **HTTP POST with JSON** | `examples/phase-21-networking/08-http-post-json/main.adesh` | `adesh build .../08-http-post-json/main.adesh -o http_post` | `adeshlink` → ELF64 | PASS — JSON POST with `Content-Type: application/json`, verified `201` + body |
| 6 | **HTTP Server & Routing** | `examples/phase-21-networking/12-http-server/main.adesh` & `13-http-routing/main.adesh` | `adesh build .../12-http-server/main.adesh -o http_srv` | `adeshlink` → ELF64 | PASS — multi-route HTTP/1.1 server, keep-alive, clean shutdown |
| 7 | **HTTP/2 Client & Server** | `examples/phase-21-networking/14-http2-client/main.adesh` & `15-http2-server/main.adesh` | `adesh build .../14-http2-client/main.adesh -o h2_cli` | `adeshlink` → ELF64 | PASS — TLS + ALPN `h2` negotiation, HPACK, multiplexed streams |
| 8 | **WebSocket Client & Server** | `examples/phase-21-networking/16-websocket-client/main.adesh` & `17-websocket-server/main.adesh` | `adesh build .../16-websocket-client/main.adesh -o ws_cli` | `adeshlink` → ELF64 | PASS — RFC 6455 upgrade handshake, text/binary frames, ping/pong, close |
| 9 | **TLS Client & Server** | `examples/phase-21-networking/18-tls-client/main.adesh` & `19-tls-server/main.adesh` | `adesh build .../18-tls-client/main.adesh -o tls_cli` | `adeshlink` → ELF64 | PASS — TLS 1.3 handshake, ALPN, custom CA verification, untrusted cert rejection |
| 10 | **Concurrent Async HTTP Requests** | `examples/phase-21-networking/21-concurrent-http-requests/main.adesh` | `adesh build .../21-concurrent-http-requests/main.adesh -o conc_http` | `adeshlink` → ELF64 | PASS — concurrent `async`/`spawn` fan-out & pooled reuse |
| 11 | **Cancellation & Timeouts** | `examples/phase-21-networking/23-request-cancellation/main.adesh` & `24-request-timeouts/main.adesh` | `adesh build .../23-request-cancellation/main.adesh -o cancel_demo` | `adeshlink` → ELF64 | PASS — deterministic `Cancelled` (`NET-E012`) and `Timeout` (`NET-E005`) errors + clean teardown |
| 12 | **Network Diagnostics** | `examples/phase-21-networking/25-network-diagnostics/main.adesh` | `adesh build .../25-network-diagnostics/main.adesh -o net_diag` | `adeshlink` → ELF64 | PASS — live active/total connection counters, byte counts, pool stats, structured trace events |

All **25/25** examples in `examples/phase-21-networking/` (including streaming upload/download, custom headers, connection pooling, and async networking) pass standalone native AOT execution, NJIT execution, Interpreter execution, and structured WASM rejection. See `docs/phase-21/PHASE_21_EXAMPLE_VERIFICATION.md` for the full 25-row matrix.

---

## 6. Known Platform Limitations

- **Linux x86-64:** Fully verified end-to-end on host (compile → ADOB → `adeshlink` → standalone ELF64 execution).
- **Windows x86-64 & macOS (x86-64 / AArch64):** Linker OS routing (`crypt32.dll`, `CoreFoundation`, `Security.framework`), IOCP/`kqueue` reactors, and CI gates (`windows-pe-gate`, `macho-dyld-gate`) are implemented and wired in `.github/workflows/ci.yml`; target-host execution verification awaits the remote GitHub Actions Windows/macOS runners (cannot execute natively on this Linux x86-64 VM).
- **WASM (`wasm32-unknown-unknown` / `wasm32-wasip1`):** Raw OS sockets/TLS/listeners are explicitly refused at compile time with structured `WASM-NET-E001` / `WASM-ASYNC-E001` diagnostics; browser `fetch`/`WebSocket` host bridges are exposed via `crates/adesh-wasm`.
