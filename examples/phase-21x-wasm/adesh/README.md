# AdeshLang WASM Env networking examples (Phase 21.x)

## `host_http_get_status.adesh`

**Target:** Browser WASM Env (Node host with Worker + SharedArrayBuffer)  
**Capability:** `__host_http_get_status(url) -> status` → `fetch()`  
**Test IDs:** BR-HTTP-HOST-01, BR-HTTP-HOST-02

### Compile

```bash
adesh build --target wasm32-unknown-unknown \
  examples/phase-21x-wasm/adesh/host_http_get_status.adesh \
  -o /tmp/host_http_get_status.wasm
```

### Run (recommended harness)

```bash
ADESH=./target/debug/adesh node examples/phase-21x-wasm/host/wasm_http_e2e.mjs
```

### Expected

```
status=
200
```

### Errors

- Missing host import → instantiate failure.
- Fetch failure → `[WASM-NET-E004]`.
- Raw TCP/UDP → compile-time `WASM-NET-E001` / host `WASM-NET-E002`.

## `host_http_get_text.adesh`

**Target:** Browser WASM Env (Node host with Worker + SharedArrayBuffer)  
**Capability:** `__host_http_get_text(url)` → `fetch()` response body (printed via host bridge)  
**Test IDs:** BR-HTTP-HOST-03, BR-HTTP-HOST-04

### Compile

```bash
adesh build --target wasm32-unknown-unknown \
  examples/phase-21x-wasm/adesh/host_http_get_text.adesh \
  -o /tmp/host_http_get_text.wasm
```

### Run

```bash
ADESH=./target/debug/adesh node examples/phase-21x-wasm/host/wasm_http_e2e.mjs
```

### Expected

```
body=hello-adesh
```
