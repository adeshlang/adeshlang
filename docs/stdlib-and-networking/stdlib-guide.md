# Libraries

Everything here comes with Adesh. Import a library by its name:

```adesh
import Math;
import "std:http" as http;

print(Math.sqrt(16), Math.max(2, 5), Math.floor(2.7));
```

```text output
4.0 5 2.0
```

- [Examples](#examples)
- [Data and files](#data-and-files)
- [System and parallel work](#system-and-parallel-work)
- [Network](#network)
- [Methods of arrays](#methods-of-arrays)
- [Methods of strings](#methods-of-strings)

## On which engines?

The interpreter has all libraries. The JITs have most functions. Executables have
`Math`, `fs`, `Path`, `URL`, parts of `Collections`, the HTTP router and the `std:`
libraries. `adesh build` names a function that it does not have:

```text
in `main`: unknown function `parse` on native standard library module `JSON`
```

## Examples

Files, on every engine:

```adesh
import fs;

fs.write("note.txt", "one\ntwo");
for (line in fs.read("note.txt").split("\n")) { print(line); }
fs.delete("note.txt");
print(fs.exists("note.txt"));
```

```text output
one
two
false
```

JSON, hashes, encodings, compression and other programs, in the interpreter and the
JITs:

```adesh jit
import JSON;
import Crypto;
import Encoding;
import Compression;
import Random;

let user = JSON.parse("{\"name\": \"Ada\", \"langs\": [\"Adesh\"]}");
print(user.name, user.langs[0]);
print(JSON.stringify({ ok: true, count: 3 }));
print(Crypto.sha256("adesh").slice(0, 16), Encoding.base64Encode("hi"));

let packed = Compression.gzip("hello");
print(Compression.gunzip(packed).length);

Random.seed(7);
let roll = Random.int(1, 6);
print(roll >= 1 and roll <= 6);
```

```text output
Ada Adesh
{"ok":true,"count":3}
5f8d8942e4cbb647 aGk=
5
true
```

Durations, in the interpreter:

```adesh interpreter
import Time;

print(Time.durationSeconds(90n).toString());
```

```text output
1m 30s
```

Network: see [HTTP](http-guide.md) and [networking](networking-guide.md).

## Data and files

### Math

Numbers.

<details><summary>86 names</summary>

`abs` `acos` `acosh` `asin` `asinh` `atan` `atan2` `atanh` `cbrt` `ceil` `clamp` `comb` `copysign` `cos` `cosh` `degrees` `degToRad` `dist` `e` `E` `erf` `erfc` `exp` `exp2` `expm1` `fabs` `factorial` `floor` `fma` `fmod` `formatDecimal` `frexp` `fsum` `gamma` `gcd` `hypot` `inf` `isclose` `isFinite` `isfinite` `isInf` `isinf` `isNaN` `isnan` `isqrt` `lcm` `ldexp` `lerp` `lgamma` `LN10` `LN2` `log` `log10` `log1p` `log2` `max` `min` `modf` `nan` `nextafter` `perm` `PI` `pi` `pow` `prod` `radians` `radToDeg` `random` `randomInt` `randomRange` `remainder` `round` `seed` `sign` `sin` `sinh` `sqrt` `SQRT1_2` `SQRT2` `sumprod` `tan` `tanh` `tau` `TAU` `trunc` `ulp`

</details>

### JSON

JSON text.

<details><summary>17 names</summary>

`array` `decode` `encode` `from` `isValid` `minify` `object` `parse` `parseBytes` `parseFile` `pretty` `stringify` `stringifyBytes` `stringifyCompact` `stringifyFile` `stringifyPretty` `tryParse`

</details>

### fs

Files and folders.

<details><summary>39 names</summary>

`async` `async.read` `async.write` `batch` `copy` `crc32` `delete` `exists` `fsql` `isDir` `isFile` `lock` `mkdir` `mmapRead` `move` `path` `path.basename` `path.dirname` `path.extname` `path.join` `path.normalize` `read` `readDir` `readLink` `readText` `sha256` `snapshot` `symlinkDir` `symlinkFile` `tempDir` `tempFile` `tx` `unlock` `unwatch` `vfs` `watch` `write` `writeAtomic` `writeText`

</details>

### Path

Paths.

<details><summary>23 names</summary>

`AbsolutePath` `basename` `current` `dirname` `empty` `executable` `extname` `fromString` `home` `isAbsolute` `join` `new` `normalize` `Path` `PathBuilder` `PathComponent` `PathError` `PathIterator` `Prefix` `RelativePath` `resolve` `Root` `temp`

</details>

### IO

Readers, writers and buffers.

<details><summary>39 names</summary>

`_readLineFn` `BinaryReader` `BinaryWriter` `BufferedReader` `BufferedWriter` `ByteBuffer` `chain` `concat` `copy` `copyN` `CountingReader` `CountingWriter` `discard` `IO` `IOError` `IOResult` `limit` `LimitedReader` `MemoryReader` `MemoryWriter` `NullReader` `NullWriter` `Pipe` `pipe` `Reader` `ReadWriter` `repeat` `SeekableStream` `slurpReader` `StderrWriter` `StdinReader` `StdoutWriter` `StringBuffer` `tee` `TeeReader` `TeeWriter` `TextReader` `TextWriter` `Writer`

</details>

### Time

Dates, times and durations.

<details><summary>94 names</summary>

`Date` `dateCreate` `dateParse` `DateTime` `dateTime` `dateTimeCreate` `dateTimeNow` `dateTimeParse` `dateToday` `dateTodayUtc` `dateYmd` `Duration` `durationDays` `durationHours` `durationMicroseconds` `durationMilliseconds` `durationMillisecondsF64` `durationMinutes` `durationNanoseconds` `durationSeconds` `durationSecondsF64` `durationWeeks` `durationZero` `epochMillis` `Instant` `InstantNow` `instantNow` `Interval` `isoString` `Measurement` `Month` `monthFromInt` `now` `now_ms` `OffsetDateTime` `offsetDateTimeFromUtc` `offsetDateTimeNow` `offsetDateTimeParse` `ParseTimeError` `Period` `period` `periodBetween` `periodCreate` `periodDays` `periodMonths` `periodYears` `sleep` `sleepMs` `Stopwatch` `stopwatch` `stopwatchCreate` `stopwatchStartNew` `SystemTime` `systemTimeEpoch` `systemTimeFromUnixMicroseconds` `systemTimeFromUnixMilliseconds` `systemTimeFromUnixNanoseconds` `systemTimeFromUnixSeconds` `systemTimeNow` `TimeError` `timeInterval` `timeMeasure` `timeNow` `timeNowUtc` `timeOfDay` `TimeOfDay` `timeOfDayCreate` `timeOfDayParse` `Timer` `timerAfter` `timerAt` `timeSleep` `TimeZone` `timeZone` `timeZoneLocal` `timeZoneOf` `timeZoneUtc` `UtcDateTime` `utcDateTimeFromNanos` `utcDateTimeFromUnixSeconds` `utcDateTimeNow` `utcDateTimeParse` `utcNow` `UtcOffset` `utcOffsetHours` `utcOffsetHoursMinutes` `utcOffsetParse` `utcOffsetZero` `Weekday` `weekdayFromDate` `weekdayFromInt` `ZonedDateTime` `zonedDateTimeFromUtc` `zonedDateTimeNow`

</details>

### time

Clock and sleeping.

<details><summary>15 names</summary>

`epoch` `epochNanos` `format` `isoString` `localOffsetSecs` `monotonicNow` `now` `nowMs` `nowSecs` `nowUs` `parse` `parseRfc3339` `sleepNanos` `systemNow` `timezoneOffsetSecs`

</details>

### Random

Random numbers.

<details><summary>59 names</summary>

`alphanumeric` `ascii` `base64Token` `bernoulli` `binomial` `bool` `byte` `bytes` `char` `charFrom` `choice` `exponential` `Exponential` `f32` `f64` `fillBytes` `fillFloats` `fillInts` `float` `floatInclusive` `floatRange` `gamma` `geometric` `hex` `hexToken` `i128` `i16` `i32` `i64` `i8` `int` `intExclusive` `intInclusive` `logNormal` `normal` `Normal` `poisson` `reservoirSample` `Rng` `sample` `sampleWithReplacement` `secureBytes` `seed` `shuffle` `shuffled` `string` `stringFrom` `token` `u128` `u16` `u32` `u64` `u8` `Uniform` `uniform` `uuid` `uuid4` `uuidString` `weightedChoice`

</details>

### Regex

Regular expressions.

<details><summary>11 names</summary>

`compile` `DotAll` `escape` `EXTENDED` `Extended` `IgnoreCase` `MULTILINE` `Multiline` `new` `Unicode` `UNICODE`

</details>

### Collections

Stacks, queues, maps and sets.

<details><summary>15 names</summary>

`BinaryHeap` `BitSet` `BTreeMap` `BTreeSet` `HashMap` `HashSet` `OrderedMap` `OrderedSet` `PriorityQueue` `Queue` `RingBuffer` `Slice` `Stack` `Vec` `VecDeque`

</details>

### Encoding

Base64, hex, UTF and bytes.

<details><summary>86 names</summary>

`addBom` `asciiDecode` `asciiEncode` `base64Decode` `base64Encode` `base64UrlDecode` `base64UrlEncode` `bytesToF32BE` `bytesToF32LE` `bytesToF64BE` `bytesToF64LE` `bytesToI16BE` `bytesToI16LE` `bytesToI32BE` `bytesToI32LE` `bytesToI64BE` `bytesToI64LE` `bytesToU16BE` `bytesToU16LE` `bytesToU32BE` `bytesToU32LE` `bytesToU64BE` `bytesToU64LE` `createBinaryReader` `createBinaryWriter` `detectBom` `f32ToBytesBE` `f32ToBytesLE` `f64ToBytesBE` `f64ToBytesLE` `formDecode` `formEncode` `hexDecode` `hexEncode` `hexEncodeUpper` `i16ToBytesBE` `i16ToBytesLE` `i32ToBytesBE` `i32ToBytesLE` `i64ToBytesBE` `i64ToBytesLE` `isAscii` `isValidUtf8` `percentDecode` `percentEncode` `readU16BE` `readU16LE` `readU32BE` `readU32LE` `readU64BE` `readU64LE` `removeBom` `signedVarIntDecode` `signedVarIntEncode` `sleb128Decode` `sleb128Encode` `u16ToBytesBE` `u16ToBytesLE` `u32ToBytesBE` `u32ToBytesLE` `u64ToBytesBE` `u64ToBytesLE` `uleb128Decode` `uleb128Encode` `urlDecodeComponent` `urlEncodeComponent` `utf16BEDecode` `utf16BEEncode` `utf16Decode` `utf16Encode` `utf16LEDecode` `utf16LEEncode` `utf32BEDecode` `utf32BEEncode` `utf32Decode` `utf32Encode` `utf32LEDecode` `utf32LEEncode` `utf8Decode` `utf8DecodeLossy` `utf8Encode` `validateUtf8` `varIntDecode` `varIntEncode` `zigzagDecode` `zigzagEncode`

</details>

### Compression

gzip, zstd, brotli, zip, tar and checksums.

<details><summary>40 names</summary>

`adler32` `auto` `brotli` `compress` `compressAdaptive` `compressBound` `compressFile` `compressFileAtomic` `compressGzip` `crc32` `crc32c` `createSeekable` `createTar` `createZip` `createZipFile` `decompress` `decompressAuto` `decompressFile` `deflate` `detect` `entropyEstimate` `extractTar` `extractZip` `extractZipFile` `gunzip` `gzip` `inflate` `lz4` `parallelCompress` `parallelDecompress` `readSeekableChunk` `unbrotli` `unlz4` `unxz` `unzlib` `unzstd` `xxhash64` `xz` `zlib` `zstd`

</details>

### Crypto

Hashes, signatures and encryption.

<details><summary>37 names</summary>

`blake3` `constantTimeEquals` `contentId` `decodeBase64` `decodeHex` `decryptAead` `decryptFile` `ed25519Generate` `ed25519Sign` `ed25519Verify` `encodeBase64` `encodeHex` `encryptAead` `encryptFile` `generateSelfSignedCert` `hash` `hashFile` `hkdfDerive` `hmac` `hmacVerify` `jwkThumbprint` `parseCert` `passwordHash` `passwordVerify` `randomBytes` `randomInt` `randomUuid` `seal` `secureRandomBytes` `sha1` `sha256` `sha512` `signJwt` `uuid` `verifyJwt` `x25519Exchange` `x25519Generate`

</details>

### cmath

Complex numbers.

<details><summary>33 names</summary>

`acos` `acosh` `asin` `asinh` `atan` `atanh` `cos` `cosh` `e` `exp` `inf` `infj` `isclose` `isfinite` `isFinite` `isinf` `isInf` `isnan` `isNaN` `log` `log10` `nan` `nanj` `phase` `pi` `polar` `rect` `sin` `sinh` `sqrt` `tan` `tanh` `tau`

</details>

## System and parallel work

### Process

Starting programs.

<details><summary>19 names</summary>

`ChildProcess` `CommandResult` `exec` `ExitStatus` `pid` `Process` `ProcessBuilder` `ProcessError` `ProcessGraph` `ProcessGroup` `ProcessHandle` `processId` `ProcessInfo` `ProcessPipe` `ProcessPool` `ProcessStream` `run` `Signal` `Stdio`

</details>

### Env

Environment variables.

<details><summary>3 names</summary>

`Env` `get` `has`

</details>

### Parallel

Work on all cores.

<details><summary>26 names</summary>

`all` `any` `batch` `chunk` `dot` `filter` `find` `findIndex` `flat_map` `for` `for_each` `join` `map` `max` `mean` `min` `num_workers` `product` `reduce` `scope` `setWorkers` `sort` `sortBy` `sum` `workers` `zipWith`

</details>

### Simd

Arithmetic on arrays of numbers.

<details><summary>16 names</summary>

`abs` `add` `concat` `div` `dot` `fusedMulAdd` `fusedSqrtMulAdd` `max` `mean` `min` `mul` `sqrt` `sub` `sum` `vector` `workers`

</details>

### thread

Threads and locks.

<details><summary>45 names</summary>

`Atomic` `Barrier` `builder` `CancellationSource` `channel` `Channel` `ConcurrentQueue` `Condvar` `CountDownLatch` `cpu_count` `current` `disarm_watchdog` `Event` `get_affinity` `get_priority` `hardware_concurrency` `id` `Latch` `Lazy` `list` `Mutex` `name` `Once` `OnceCell` `parallel_each` `parallel_for` `parallel_map` `parallel_reduce` `park` `RwLock` `scope` `Semaphore` `set_affinity` `set_priority` `sleep` `sleep_until` `spawn` `spawn_named` `ThreadBuilder` `ThreadLocal` `ThreadPool` `unpark` `WaitGroup` `watchdog` `yield`

</details>

### std:async

Scopes, cancellation and timers.

<details><summary>25 names</summary>

`block_on` `cancel_token_cancel` `cancel_token_child` `cancel_token_drop` `cancel_token_is_cancelled` `cancel_token_new` `ready` `scope_cancel` `scope_drop` `scope_join_all` `scope_new` `scope_spawn` `sleep` `sleep_ms` `spawn` `stats_completed` `stats_polls` `stats_print` `stats_spawned` `task_id` `task_local_get` `task_local_set` `timeout` `timeout_ms` `yield_now`

</details>

### std:sync

Locks and semaphores.

<details><summary>13 names</summary>

`mutex_drop` `mutex_lock` `mutex_new` `mutex_unlock` `notify_all` `notify_drop` `notify_new` `notify_one` `notify_wait` `semaphore_acquire` `semaphore_drop` `semaphore_new` `semaphore_release`

</details>

### std:channel

Channels.

<details><summary>11 names</summary>

`bounded` `close` `drop` `oneshot` `oneshot_drop` `oneshot_recv` `oneshot_send` `recv` `send` `try_recv` `try_send`

</details>

## Network

### HTTP

HTTP clients and routers.

<details><summary>33 names</summary>

`AsyncClient` `AsyncClientBuilder` `capabilities` `CircuitBreaker` `Client` `ClientBuilder` `ClientProfile` `CookieJar` `delete` `fetch` `get` `h3_alpn` `h3_request` `head` `HttpVersion` `HttpVersionPolicy` `LoadBalancer` `Method` `MockClient` `patch` `post` `put` `RateLimiter` `request` `Request` `Response` `ResponseCache` `Router` `serve` `Server` `ServerConfig` `Status` `TestClient`

</details>

### std:http

HTTP 1.1, 2 and 3.

<details><summary>55 names</summary>

`client_close` `client_configured` `client_new` `client_pool_active` `client_pool_cleanup` `client_pool_idle` `client_with_ca_file` `client_with_ca_pem` `get` `h2_close` `h2_connect_h2c` `h2_connect_tls_file` `h2_ping` `h2_request` `h2_request_cancel` `h2_server_port` `h2_server_shutdown` `h2_server_start_h2c` `h2_server_start_tls_files` `h3_alpn` `h3_qpack_static_only` `h3_request` `h3_server_port` `h3_server_shutdown` `h3_server_start_tls_files` `h3_server_start_tls_pem` `post` `post_json` `request_body` `request_header` `request_json` `request_new` `request_query` `request_send` `request_send_chunked` `request_send_streaming` `request_timeout` `response_body` `response_close` `response_duration_ms` `response_final_url` `response_header` `response_status` `server_new` `server_port` `server_route_delay` `server_route_echo` `server_route_json` `server_route_text` `server_shutdown` `server_start` `server_start_tls_files` `stream_close` `stream_read_chunk` `stream_status`

</details>

### Net

TCP, UDP and addresses.

<details><summary>10 names</summary>

`CIDR` `CidrBlock` `interfaces` `IPAddress` `NetworkPolicy` `parseIP` `SocketAddress` `TcpListener` `TcpStream` `UdpSocket`

</details>

### std:net

TCP and UDP.

<details><summary>31 names</summary>

`clear_error` `last_error` `tcp_accept` `tcp_accept_timeout` `tcp_close` `tcp_connect` `tcp_connect_addr` `tcp_listen` `tcp_listen_addr` `tcp_local_addr` `tcp_local_port` `tcp_peer_addr` `tcp_read` `tcp_read_timeout` `tcp_server_port` `tcp_server_shutdown` `tcp_set_nodelay` `tcp_shutdown` `tcp_write` `tcp_write_timeout` `udp_bind` `udp_bind_addr` `udp_close` `udp_ep_close` `udp_ep_port` `udp_local_port` `udp_recv_from` `udp_recv_len` `udp_send` `udp_send_to` `udp_set_broadcast`

</details>

### DNS

Looking up names.

<details><summary>7 names</summary>

`happyEyeballs` `lookup` `query` `resolve` `reverseLookup` `Type` `verifyDnssec`

</details>

### std:net:dns

Looking up names.

<details><summary>8 names</summary>

`cache_clear` `cache_invalidate` `cache_len` `lookup` `lookup_timeout` `lookup_v4` `lookup_v6` `validate_hostname`

</details>

### TLS

Encrypted connections.

<details><summary>23 names</summary>

`alpn` `bindServer` `Certificate` `close` `connect` `connectWithOptions` `generateSelfSigned` `listen` `listenFiles` `listenPem` `peerCertificates` `read` `readBytes` `readText` `SecurityPolicy` `Server` `trace` `TrustStore` `version` `wrap` `write` `writeBytes` `writeText`

</details>

### std:crypto:tls

Encrypted connections.

<details><summary>18 names</summary>

`accept` `alpn_protocol` `client_config_add_ca_file` `client_config_add_ca_pem` `client_config_drop` `client_config_new` `client_config_set_alpn` `client_config_set_timeout` `close` `connect` `listen_files` `listen_pem` `listener_close` `listener_port` `protocol_version` `read` `shutdown` `write`

</details>

### WebSocket

WebSocket.

<details><summary>26 names</summary>

`broadcastRoom` `broadcastRoomExcept` `ClientConfig` `CloseCode` `computeAcceptKey` `connect` `connectAsync` `connectWithConfig` `DTO` `generateKey` `isError` `joinRoom` `leaveRoom` `listen` `Opcode` `RoomRegistry` `Schema` `server` `Server` `ServerConfig` `State` `WebSocketConnection` `WebSocketError` `WebSocketFrame` `WebSocketMessage` `WebSocketServer`

</details>

### std:websocket

WebSocket.

<details><summary>11 names</summary>

`close` `connect` `connect_tls_file` `recv_text` `send_ping` `send_text` `server_accept` `server_bind` `server_bind_tls_files` `server_port` `server_shutdown`

</details>

### URL

Web addresses.

<details><summary>40 names</summary>

`builder` `DataURL` `decodeComponent` `decodeQuery` `diff` `domainToAscii` `domainToUnicode` `encodeComponent` `encodeQuery` `format` `formDecode` `formEncode` `fromFilePath` `isAbsolute` `isRelative` `isValid` `join` `origin` `parse` `parseData` `parseQuery` `parseRelative` `parseView` `pattern` `percentDecode` `percentEncode` `resolve` `SecurityPolicy` `securityReport` `template` `toDataUrl` `toFilePath` `tryParse` `URL` `URLBuilder` `URLPattern` `URLSearchParams` `URLSecurityPolicy` `URLTemplate` `URLView`

</details>

### ATP

Adesh Transport Protocol.

<details><summary>7 names</summary>

`connect` `defaultConfig` `DeliveryType` `generateIdentityKey` `getPublicKey` `listen` `Priority`

</details>

### std:atp

Adesh Transport Protocol.

<details><summary>13 names</summary>

`accept` `close` `connect` `connect_addr` `connect_host_port` `listen` `listen_addr` `listen_host_port` `local_port` `poll` `receive` `recv` `send`

</details>

### std:net:diagnostics

Counters of the network.

<details><summary>19 names</summary>

`active_connections` `active_ws` `bytes_rx` `bytes_tx` `cancelled` `clear_error` `dns_hits` `dns_misses` `errors` `last_error` `open_tcp` `pool_hits` `pool_misses` `set_tracing` `snapshot_json` `timeouts` `tls_handshakes` `total_requests` `trace_count`

</details>

## Methods of arrays

`append` `capacity` `clear` `concat` `contains` `count` `distinct` `every` `extend` `filter` `find` `findIndex` `first` `flat` `forEach` `includes` `index` `indexOf` `insert` `join` `last` `lastIndexOf` `len` `length` `map` `max` `metadata_size` `min` `pop` `push` `reduce` `remove` `reverse` `set_index` `shift` `slice` `some` `sort` `sum` `toSet` `toString` `toTuple` `unshift`

## Methods of strings

`capitalize` `charAt` `chars` `contains` `endsWith` `includes` `index` `indexOf` `is_alphabetic` `is_alphanumeric` `is_ascii` `is_empty` `is_numeric` `isAlphabetic` `isAlphanumeric` `isAscii` `isEmpty` `isNumeric` `join` `lastIndexOf` `len` `length` `lines` `padEnd` `padStart` `repeat` `replace` `reverse` `slice` `split` `startsWith` `substr` `substring` `toLowerCase` `toString` `toUpperCase` `trim` `trimEnd` `trimStart`

Compiled code does not have all of them yet. The lists on this page come from the
language catalog of the language server, so your editor offers the same names.
