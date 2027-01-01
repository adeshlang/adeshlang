# Future Embedded Networking Compatibility Notes (Post-Phase 21)

> Design record from the time this was built. For what works today, see [status](../../status.md).

> **Scope Boundary:** Phase 21 does **not** implement ESP32, RISC-V RV32, Xtensa, or ARM Cortex-M backends, BSPs, or firmware toolchains. Those belong to a future embedded milestone. This document records how Phase 21's modular networking architecture avoids creating barriers for future embedded targets (`ESP32-C3`, `ESP32-C6`, `ESP32` LX6, `ESP32-S3` LX7, `ARM Cortex-M`, embedded RISC-V).

---

## 1. Reusable Protocol & Trait Abstractions

The following Phase 21 abstractions are OS-independent in design and can be reused or extracted into a `no_std` + `alloc` core crate in a future embedded milestone:

| Abstraction / Protocol | Reusable? | Notes for Future Embedded Targets |
|---|---|---|
| `AsyncStream` / `AsyncRead` / `AsyncWrite` / `AsyncDatagram` traits | **Yes** | Pure Rust `Future`/poll traits; no OS types in trait signatures |
| `NetworkErrorKind` & error codes (`NET-E001`..`NET-E020`) | **Yes** | Zero heap allocation required for error codes; optional OS errno |
| `ConnectionState` & `SocketConfig` | **Yes** | Plain configuration structs |
| RFC 1035 DNS wire packet codec & hostname validator | **Yes** | Pure byte-slice encode/decode without OS resolver dependency |
| RFC 9112 HTTP/1.1 parser/encoder & chunked codec | **Yes** | Pure state-machine byte parser; works over small fixed buffers |
| RFC 6455 WebSocket frame codec & handshake math | **Yes** | Pure byte framing + SHA-1/Base64; low RAM footprint |
| RFC 9113 HTTP/2 framing & HPACK | **Partial** | Spec allows tiny HPACK dynamic table (`SETTINGS_HEADER_TABLE_SIZE = 0`) and small frame sizes (`16 KiB`), though most MCUs prefer HTTP/1.1 |

---

## 2. Components Requiring OS / RTOS / Embedded Replacements

| Subsystem | Phase 21 Desktop/Server Implementation | Future Embedded Target Requirement |
|---|---|---|
| **Async Executor & I/O Reactor** | Multi-threaded work-stealing `AsyncRuntime` + `epoll`/`kqueue`/`IOCP` + `BlockingPool` | Single-core cooperative executor (no OS threads) driven by interrupt/LwIP/FreeRTOS wakeups |
| **TCP / UDP Transport** | POSIX sockets / WinSock2 via `socket2` | LwIP BSD sockets (ESP-IDF / FreeRTOS) or pure-Rust `smoltcp` over Wi-Fi/Ethernet MAC driver |
| **DNS Resolution** | OS `getaddrinfo` in `BlockingPool` + async UDP | LwIP `lwip_getaddrinfo` or lightweight async RFC 1035 UDP client with tiny (8–16 entry) cache |
| **TLS & Crypto** | `rustls 0.23` + `ring` + OS root CA store (`rustls-native-certs` / `webpki-roots`) | `mbedTLS` (native in ESP-IDF with hardware AES/SHA/ECC acceleration on ESP32-C3/C6/S3) or `embedded-tls` with pinned/curated CA certs |
| **Memory & Buffer Limits** | 64 KiB headers, 16 MiB body limits, 1024-entry DNS cache, connection pools up to 1024 sockets | Tight static/bounded buffers (e.g. 2–4 KiB TLS/HTTP buffers, 4–8 max sockets, zero unbounded queues) |

---

## 3. Potential ESP-IDF / RTOS Integration Points

When an embedded milestone is scheduled, the Phase 21 public AdeshLang standard-library surface (`std:net`, `std:net:dns`, `std:crypto:tls`, `std:http`, `std:websocket`) can remain source-compatible by swapping only the platform transport layer underneath `AsyncStream` / `AsyncDatagram`:
1. **Transport backend**: Bind `AsyncTcpStream`/`AsyncUdpSocket` to ESP-IDF LwIP (`lwip_socket`, `lwip_select`/socket callbacks) or `smoltcp`.
2. **TLS backend**: Implement `SecureStream` backed by ESP-IDF `esp-tls` / `mbedTLS` (using ESP32 hardware crypto peripherals and `esp_crt_bundle` for root CAs).
3. **Timer/Cancellation**: Drive `Deadline` and `AsyncCancellationToken` from hardware timer interrupts or FreeRTOS ticks (`esp_timer`).

No embedded compatibility is claimed in Phase 21; this document serves strictly as an architectural boundary guide.
