# 06 — Async DNS Lookup and Cache

Demonstrates hostname validation, asynchronous IPv4/all-record DNS resolution via `std:net:dns` on the bounded resolver pool, TTL cache inspection, and explicit cache invalidation.

## Build and Run

```bash
adesh build examples/phase-21-networking/06-dns-lookup/main.adesh -o /tmp/ex06_dns_lookup
/tmp/ex06_dns_lookup

adesh run --njit examples/phase-21-networking/06-dns-lookup/main.adesh
adesh run --interpreter examples/phase-21-networking/06-dns-lookup/main.adesh
```

## Expected Output

```text
dns_valid=1
dns_invalid=0
dns_ipv4=127.0.0.1
dns_cache_populated=true
dns_cache_cleared=0
dns_lookup=ok
```

## Configuration & Platform Notes

- Resolves `localhost` deterministically without requiring external internet access.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
