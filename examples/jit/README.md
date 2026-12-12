# JIT Compilation Examples

AdeshLang provides two native machine-code JIT engines:

## JIT Modes

| Mode | Flag | Description |
|------|------|-------------|
| **Interpreter** | (default) | Reference AST/runtime interpreter |
| **Native JIT (Cranelift)** | `--njit` / `--native-jit` | Compiles LIR to native machine code via Cranelift |
| **Adesh Native JIT** | `--adesh-jit` / `--adesh-njit` | In-house Machine IR → `adesh-codegen` → W^X native execution |
| **Safe** | `--safe` | Verified interpreter execution mode |

## Running Examples

```bash
# Interpreter (baseline)
adesh run examples/jit/benchmark.adesh

# Native JIT (Cranelift)
adesh run examples/jit/benchmark.adesh --njit

# Adesh Native JIT (in-house compiler/loader)
adesh run examples/jit/benchmark.adesh --adesh-jit
```
