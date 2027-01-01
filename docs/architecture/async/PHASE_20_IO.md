# Phase 20 — Asynchronous I/O, Timers & Networking Architecture

> Design record from the time this was built. For what works today, see [status](../../status.md).

## 1. Platform I/O Reactors (`crates/adesh-runtime/src/async_rt/io.rs`)

Each operating system uses its native nonblocking kernel readiness/completion API — **zero busy-waiting**, **zero thread-per-socket**, **zero Tokio**:

| Platform | Reactor Backend | Wakeup Mechanism | Verification Status |
|---|---|---|---|
| **Linux** | `epoll` (`epoll_create1(EPOLL_CLOEXEC)`, `epoll_ctl`, `epoll_wait`) | `eventfd(EFD_NONBLOCK \| EFD_CLOEXEC)` | Implemented, Verified through tests, **Verified on Linux x86_64** |
| **macOS / BSD** | `kqueue` (`kqueue`, `kevent`, `EVFILT_READ` / `EVFILT_WRITE`) | `EVFILT_USER` (`NOTE_TRIGGER`) | Implemented; verified on GitHub macOS runners (`macho-dyld-gate`, both Apple arches) |
| **Windows** | `IOCP` (`CreateIoCompletionPort`, `GetQueuedCompletionStatusEx`) + WinSock2 readiness | `PostQueuedCompletionStatus` | Implemented; verified on GitHub Windows runners (`windows-pe-gate`) |
| **WASM / WASI** | No OS socket reactor; pure async/await only | Host WASI imports (`fd_write`) | Implemented, Verified through `wasmtime`; OS async modules rejected via `WASM-ASYNC-E001` |

### Buffer & Lifetime Safety
- All socket reads/writes clamp buffer sizes to `MAX_IO_BUFFER_LEN` (16 MiB) with checked arithmetic.
- Partial reads, partial writes, `EINTR`, `EWOULDBLOCK` / `EAGAIN`, and EOF (`0` bytes) are handled cleanly in `AsyncReadExt` / `AsyncWriteExt`.
- Dropping an `AsyncTcpStream`, `AsyncTcpListener`, or `AsyncUdpSocket` deregisters its reactor token before closing the OS descriptor (preventing stale fd reuse bugs).

---

## 2. Asynchronous Networking (`net.rs` & `std:net`)

- **TCP**: `AsyncTcpListener::bind`, `accept`, `AsyncTcpStream::connect`, `read`, `write`, `write_all`, `shutdown`, `local_addr`, `peer_addr`.
- **UDP**: `AsyncUdpSocket::bind`, `send_to`, `recv_from`, `local_addr`.
- **Native AdeshLang Stdlib (`std:net`)**: `tcp_listen`, `tcp_local_port`, `tcp_accept`, `tcp_connect`, `tcp_write`, `tcp_read`, `tcp_close`, `udp_bind`, `udp_local_port`, `udp_send`, `udp_recv_len`, `udp_close` — verified end-to-end across Interpreter, NJIT, and standalone AOT ELF binaries on loopback (`127.0.0.1`).

---

## 3. Asynchronous File I/O (`fs.rs`)

- **Explicit Classification**: Regular filesystem operations on POSIX/Linux (`open`, `create`, `read`, `write`, `flush`, `seek`, `metadata`, `close`) are **blocking OS syscalls dispatched onto `BlockingPool`** (`AsyncFileBackend::BlockingPool`), NOT falsely claimed as kernel-asynchronous `io_uring`.
- Every read/write enforces bounded chunk sizing (`MAX_ASYNC_FILE_CHUNK` = 4 MiB) to prevent unbounded memory growth.

---

## 4. Monotonic Timer Reactor (`timer.rs`)

- Single dedicated background reactor thread (zero thread-per-timer) using `std::time::Instant` (monotonic clock — never wall-clock `SystemTime`).
- Backed by a `BinaryHeap<Reverse<TimerEntry>>` protected by `Mutex + Condvar::wait_timeout`.
- Enforces `MAX_ACTIVE_TIMERS` (1,000,000) and `MAX_TIMER_DURATION` (100 years) with saturating deadline arithmetic to prevent overflow.
- Supports `sleep`, `sleep_until`, `timeout`, `interval`, `Deadline`, and immediate cancellation on `Drop` (tombstone + lazy purge + active count decrement).
