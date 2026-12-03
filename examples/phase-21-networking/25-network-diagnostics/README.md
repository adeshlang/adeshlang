# 25 — Network Observability and Diagnostics

Demonstrates enabling opt-in structured network tracing (`diag.set_tracing`), collecting lock-free atomic counters (`total_requests`, `bytes_rx`, `bytes_tx`, `trace_count`), and exporting a JSON telemetry snapshot (`diag.snapshot_json`).

## Build and Run

```bash
adesh build examples/phase-21-networking/25-network-diagnostics/main.adesh -o /tmp/ex25_diag
/tmp/ex25_diag

adesh run --njit examples/phase-21-networking/25-network-diagnostics/main.adesh
adesh run --interpreter examples/phase-21-networking/25-network-diagnostics/main.adesh
```

## Expected Output

```text
diag_status=200
diag_reqs_ok=true
diag_bytes_ok=true
diag_traces_ok=true
diag_json=ok
```

## Configuration & Platform Notes

- Tracing is disabled by default so zero tracing overhead is incurred unless enabled.
- Sensitive headers (`Authorization`, `Cookie`, etc.) and PEM private keys are redacted automatically.
- Supported on Linux, macOS, and Windows across Native AOT, NJIT, and Interpreter; rejected on WASM (`WASM-NET-E001`).
