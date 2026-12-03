# Browser Fetch GET (Phase 21.x)

**Target:** Browser WASM / Node host  
**Capability:** Host Fetch API (`adesh_browser_net.js`)  
**Test IDs:** BR-HTTP-01

## How to run (host bridge)

```bash
node examples/phase-21x-wasm/host/host_selftest.mjs
```

## How to run (HTML harness)

```bash
# Serve the harness (COOP/COEP not required for this demo)
python3 -m http.server 8765 --directory examples/phase-21x-wasm
# Open http://127.0.0.1:8765/browser/fetch-get/index.html
```

## Expected

- GET `/hello` returns body `hello-adesh` and status 200.
- Raw TCP attempts throw `WASM-NET-E001`.
