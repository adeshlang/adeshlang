# Networking

| Library | For |
|---|---|
| `std:net`, `Net` | TCP and UDP, addresses |
| `std:net:dns`, `DNS` | Looking up names |
| `std:crypto:tls`, `TLS` | Encrypted connections, with rustls |
| `std:http`, `HTTP` | [HTTP](http-guide.md) 1.1, 2 and 3 |
| `std:websocket`, `WebSocket` | WebSocket |
| `std:atp`, `ATP` | [ATP](ATP.md), a transport protocol of Adesh |

The `std:` libraries are in the runtime and work on every engine except WebAssembly.
The others have a more convenient interface and run in the interpreter and, mostly,
in the JITs.

One working program for each of them, from a TCP client to request cancellation, is in
[`examples/phase-21-networking`](../../examples/phase-21-networking).

## Names

- In `std:` libraries every function has two spellings: `server_start` and
  `serverStart`.
- Calls that wait are awaited in an `async fn`.
- Close what you open, for example with [`defer`](../language/defer-guide.md).

## Security

- TLS checks certificates. For a certificate of your own, pass its file, rather than
  turning the check off.
- Set a timeout for each request.
- Check addresses from users. `URL.SecurityPolicy` and `Net.NetworkPolicy` can refuse
  addresses inside your network.

How it is built is described in [the architecture](phase-21/PHASE_21_ARCHITECTURE.md)
and the [security review](phase-21/PHASE_21_SECURITY_REVIEW.md).
