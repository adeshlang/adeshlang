# 13 — HTTP Parameterized Routing and 404 Handling

Demonstrates path parameter extraction with both `{param}` and `:param` route templates, prefix wildcard matching (`/*`), and deterministic `404 Not Found` handling for unmatched paths.

## Build and Run

```bash
adesh build examples/phase-21-networking/13-http-routing/main.adesh -o /tmp/ex13_http_routing
/tmp/ex13_http_routing

adesh run --njit examples/phase-21-networking/13-http-routing/main.adesh
adesh run --interpreter examples/phase-21-networking/13-http-routing/main.adesh
```

## Expected Output

```text
route_brace=user=42
route_colon=sku=widget-9
route_wild=static-asset
route_404=404
```

## Configuration & Platform Notes

- Uses an ephemeral loopback server on `127.0.0.1:0`.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
