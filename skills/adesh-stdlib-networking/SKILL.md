---
name: adesh-stdlib-networking
description: All 15 src/stdlib/*.adesh modules, prelude globals (JSON, std.* bit ops), Phase 21 std:* networking/TLS/HTTP/WebSocket/ATP modules, and import styles.
---

# AdeshLang Standard Library & Networking

**Authoritative sources:** `src/stdlib/`, `src/runtime/stdlib_src/`, `docs/stdlib-and-networking/stdlib-guide.md`, `docs/stdlib-and-networking/networking-guide.md`, `docs/stdlib-and-networking/http-guide.md`, `docs/stdlib-and-networking/phase-21/`, `examples/Libraries/`, `examples/phase-21-networking/`, `examples/ATP/`.

## 1. Import Styles

Three styles exist across the codebase:
- Bare module name: `import HTTP;`, `import Math;`, `import Collections;`, `import Simd;`, `import Parallel;`, `import ATP;`
- Quoted name/alias: `import "fs";`, `import "Math" as Math;`
- `std:` namespace (Phase 21 native networking/stdlib): `import "std:http" as http;`, `import "std:net" as net;`, `import "std:atp" as atp;`

## 2. Prelude Globals (No Import Required)

- `JSON`: `parse`, `parseBytes`, `parseFile`, `stringify`, `stringifyPretty`, `tryParse`, `isValid`, `minify`, `object`, `array`.
- `std.*` bit intrinsics: `bit_count`, `leading_zeros`, `trailing_zeros`, `bit_width`, `reverse_bits`, `byte_swap`, `rotate_left`, `rotate_right`, `bit_test`, `bit_set`, `bit_clear`, `bit_toggle`, `bit_extract`, `bit_insert`, `bit_mask`.
- Core builtins: `print`, `println`, `eprint` (styled options `{ color, bold, pretty, sep, end, file }`), `assert`, `assert_eq`, `assert_ne`, `args`, `sleep`, `makeChannel`, `Promise`.

## 3. All 15 `src/stdlib/*.adesh` Modules

| Module | Key Exports / Classes |
|---|---|
| `Compression.adesh` | `compress`/`decompress`, `gzip`/`gunzip`, `zstd`/`unzstd`, `brotli`/`unbrotli`, `lz4`/`unlz4`, `xz`/`unxz`, `deflate`/`inflate`, `zlib`/`unzlib`, `createZip`/`extractZip`, `createTar`/`extractTar`, `crc32`/`xxhash64`, `detect`/`decompressAuto`, `parallelCompress`. |
| `Crypto.adesh` | `sha256`/`sha512`/`blake3` (+ `*File`), `hmac`/`hmacVerify`/`hkdf`, `hashPassword`/`verifyPassword`, `encryptAead`/`decryptAead`/`seal`, `randomBytes`/`randomToken`/`randomUuid`/`uuid`, Ed25519 & X25519 keygen/sign/verify/exchange, `signJwt`/`verifyJwt`, `parseCertificate`, `encodeHex`/`encodeBase64`, `constantTimeEquals`. |
| `Encoding.adesh` | UTF-8/16/32/ASCII encode/decode/validate, Base64/Base64Url/Hex/Percent/Form, endian binary (`u16/u32/u64/i16/i32/i64/f32/f64` LE/BE), VarInt/ZigZag/LEB128, BOM helpers. |
| `Env.adesh` | `Env` static class: `get`/`set`/`remove`/`contains`/`loadFromFile`, dirs (`home`, `tempDirectory`, `currentDirectory`, `executable`), OS/HW (`os`, `arch`, `cpuCount`, `totalMemory`, `isWindows`/`isLinux`/`isMacOS`/`isWasm`), CLI args (`args`, `argc`, `argv`, `parseArgs`). |
| `File.adesh` | `FileHandle` (`open`, `fd`, `release`, `isOpen`), `File` (`open`, `release`). |
| `HTTP.adesh` | `Status`, `Method`, `HttpVersion`, `HttpError`, `get`/`post`/`put`/`del`/`patch`/`head`/`options` (+ `*Async`), `Client`, `AsyncClient`, `Server`, `Router`, `Middleware`, `CORS`, `Auth`, `RateLimit`, `CircuitBreaker`, `Static`, `WebSocket`, `SSE`, `ReverseProxy`, `Gateway`, `TestClient`, `MockClient`. |
| `IO.adesh` | `IOError`, `IOResult`, `Reader`/`Writer`/`ReadWriter`/`SeekableStream`, `BufferedReader`/`Writer`, `BinaryReader`/`Writer`, `TextReader`/`Writer`, `ByteBuffer`/`StringBuffer`, `Pipe`, `TeeReader`/`Writer`, `copy`/`copyN`/`pipe`/`tee`/`limit`. |
| `Path.adesh` | `PathError`, `RelativePath`, `AbsolutePath`, `PathBuilder`, `Path`, `new`, `join`, `empty`, `current`, `home`, `temp`, `executable`, `fromString`. |
| `Process.adesh` | `Signal`, `Stdio`, `ExitStatus`, `ProcessHandle`, `ChildProcess`, `ProcessBuilder`, `ProcessGraph`, `ProcessGroup`, `ProcessPool`, `ProcessPipe`, `Process` (`run`, `spawn`, `exec`, `shell`, `pipeline`, `pid`, `info`). |
| `Random.adesh` | `int`/`float`/`bool`/`byte`/`bytes`, `string`/`alphanumeric`/`hex`, `choice`/`shuffle`/`sample`/`weightedChoice`, `seed`, distributions (`normal`, `uniform`, `binomial`, `exponential`, `poisson`, `gamma`, `logNormal`), `uuid4`, `token`, `secureBytes`. |
| `System.adesh` | `System`, `os`, `arch`, `env`, `args`, `exit`. |
| `TLS.adesh` | `connect`, `connectWithOptions`, `bindServer`, `Server`, `SecurityPolicy`, `TrustStore`, `wrap`, `read`/`write`, `version`, `alpn`, `peerCertificates`, `close`. |
| `Time.adesh` | `Duration`, `Instant`, `SystemTime`, `Date`, `TimeOfDay`, `DateTime`, `UtcDateTime`, `OffsetDateTime`, `TimeZone`, `ZonedDateTime`, `Period`, `Stopwatch`, `Timer`, `Interval`, `now`, `utcNow`, `epochMillis`, `sleep`/`sleepMs`, `isoString`. |
| `URL.adesh` | `parse`, `parseRelative`, `builder`, `resolve`, `join`, `pattern`, `template`, `SecurityPolicy`, `fromFilePath`/`toFilePath`, `domainToAscii`/`Unicode`, `percentEncode`/`Decode`, `formEncode`/`Decode`, `toDataUrl`. |
| `WebSocket.adesh` | `WebSocketError`, `WebSocketMessage`, `CloseCode`, `ClientConfig`, `ServerConfig`, `WebSocketConnection` (sync + async), `WebSocketServer`, `WebSocket` (`connect`, `connectAsync`, `server`). |

## 4. Phase 21 Native `std:*` Modules (AOT via `libadesh_std.adob`)

- `std:io`, `std:string`, `std:collections`, `std:math`, `std:time`, `std:fs`, `std:path`, `std:json`, `std:env`
- `std:net` (async TCP/UDP), `std:net:dns` (RFC 1035 + TTL cache), `std:crypto:tls` (`rustls 0.23` TLS 1.2/1.3, ALPN)
- `std:http` (async HTTP/1.1 & HTTP/2 HPACK client/server, pooling, streaming)
- `std:websocket` (RFC 6455 `ws://`/`wss://`)
- `std:atp` (Adesh Transport Protocol over RUDP + X25519/ChaCha20-Poly1305)
- `std:net:diagnostics`

> **Status note:** `std:http` in Phase 21 implements HTTP/1.1 and HTTP/2. Full HTTP/3 (QUIC/QPACK) is **not** implemented yet.
