# Standard Library Overview (`src/stdlib/`)

- **Layered Rust core:** `adesh_core` (`no_std` primitives), `adesh_alloc` (`Box`/`Arc`/`Weak`/`Vec`/`String`/`HashMap`/`BTree`/`RingBuffer`), `adesh_std` (OS I/O, net, thread, time, process).
- **Prelude globals (no import needed):** `JSON`, `std.*` bit intrinsics (`bit_count`, `rotate_left`, `byte_swap`, ...), `print`/`println`/`eprint`, `assert`/`assert_eq`/`assert_ne`, `args`, `sleep`, `makeChannel`, `Promise`.
- **15 `.adesh` modules in `src/stdlib/`:**
  `Compression`, `Crypto`, `Encoding`, `Env`, `File`, `HTTP`, `IO`, `Path`, `Process`, `Random`, `System`, `TLS`, `Time`, `URL`, `WebSocket`.
- **Phase 21 native `std:*` modules (AOT via `libadesh_std.adob`):**
  `std:io`, `std:string`, `std:collections`, `std:math`, `std:time`, `std:fs`, `std:path`, `std:json`, `std:env`, `std:async`, `std:sync`, `std:channel`, `std:net`, `std:net:dns`, `std:crypto:tls`, `std:http` (HTTP/1.1 & HTTP/2), `std:websocket`, `std:atp`, `std:net:diagnostics`.
- **Import styles:** `import HTTP;`, `import "fs";`, `import "Math" as Math;`, `import "std:http" as http;`.
- See `skills/adesh-stdlib-networking/SKILL.md` for full per-module API summaries.
