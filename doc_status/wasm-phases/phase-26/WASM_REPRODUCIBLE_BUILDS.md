# WASM Reproducible Builds (Phase 26)

## Configuration

```bash
adesh build --target=wasm32-unknown-wasi -O2 --deterministic app.adesh -o app.wasm
```

AdeshLang’s WASM emitter does not embed timestamps or random IDs in core sections. `--deterministic` is accepted on the shared build config and threaded into `WasmCompileOptions` for future metadata gates.

## Verification

Two consecutive clean builds of `print(123);` produced **byte-identical** artifacts (`phase26_reproducible_deterministic_build`).

Sample sha256 (local cert run): `c1c197c0657303d871f8a5ed5b4d42f739f5cdd43429da774ca420379c9a899a`

## Sources of nondeterminism outside AdeshLang control

- Component packaging that embeds host path strings (avoid by stable WIT dirs)  
- Optional external `wasm-opt` post-process (not enabled; must not be mandatory)  
- File-system ordering when linking multiple objects via `adeshlink` (native linker already sorts; WASM multi-object link should keep sorted symbol emission)

## Policy

Byte-for-byte reproducibility is required for Tier 1 release artifacts under fixed compiler version + target + opt + features.
