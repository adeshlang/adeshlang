# 20 — HTTP Connection Pooling and Keep-Alive Reuse

Demonstrates configuring per-host and global HTTP connection pool bounds (`http.client_configured`), sending sequential requests to reuse keep-alive connections, and verifying pool hit counters via `std:net:diagnostics`.

## Build and Run

```bash
adesh build examples/phase-21-networking/20-connection-pooling/main.adesh -o /tmp/ex20_pool
/tmp/ex20_pool

adesh run --njit examples/phase-21-networking/20-connection-pooling/main.adesh
adesh run --interpreter examples/phase-21-networking/20-connection-pooling/main.adesh
```

## Expected Output

```text
pool_statuses=200,200,200
pool_reused=true
pool_idle_valid=true
```

## Configuration & Platform Notes

- Uses an ephemeral loopback server (`127.0.0.1:0`) with keep-alive enabled.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
