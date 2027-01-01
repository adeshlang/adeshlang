---
name: adesh-testing-debugging
description: Running adesh test, writing test fn and test suites, multi-backend checks, adesh check, diagnostic codes (E*/AD*/LNK*), --explain, and adesh monitor (ARO).
---

# AdeshLang Testing, Diagnostics & Debugging

**Authoritative sources:** `src/testing/`, `src/diagnostics/`, `docs/toolchain/testing-guide.md`, `docs/language/compiler-diagnostics.md`, `docs/language/error-codes.md`, `docs/architecture/observatory/`, `examples/testing/`.

## 1. Writing & Running Tests (`adesh test`)

```adesh
test fn adds_correctly() {
    assert(1 + 1 == 2, "math works");
    assert_eq(2 + 3, 5);
    assert_ne(2 + 3, 6);
}

test math {
    test fn multiply() {
        assert_eq(3 * 4, 12);
    }
}
```

- Decorators: `@test`, `@ignore`, `@tag("unit")`; keyword `expect_fail`.
- Common commands:
  ```powershell
  adesh test tests/main.adesh
  adesh test tests/main.adesh filter_substr --exact
  adesh test --list
  adesh test --format json
  adesh test --backend-check tests/main.adesh
  adesh test --runtimes=interpreter,njit,aot,wasm
  ```
- Test workers spawn with `TEST_THREAD_STACK_SIZE = 64 MiB` (`src/testing/mod.rs`) because the interpreter evaluates recursively.

## 2. Static Validation & Diagnostics

- `adesh check <file>` — runs syntax, type checking, and mandatory compile-time memory safety validation without executing.
- `adesh lint <file>` — semantic, type, and safety checks.
- `adesh --explain list` / `adesh --explain <CODE>` — look up any diagnostic code.
- JSON output: `--diagnostic-format=json` (`schema_version: "1.0.0"`).

### Error Code Families

- **Rust-equivalent (`E0001–E9999`):** `E0106`, `E0277`, `E0308` (type mismatch), `E0381`, `E0382` (use after move), `E0384`, `E0416`, `E0425`, `E0428`, `E0499`, `E0502`, `E0505`, `E0506`, `E0515`, `E0597`, `E0631`, `E0733`.
- **Safety / Async / WASM:** `MEM-E001`, `ASYNC-E001..E004`, `WASM-ASYNC-E001`, `WASM-NET-E001`.
- **Adesh-specific (`AD0001–AD0007`):**
  - `AD0001` lexer error · `AD0002` parser error · `AD0003` `await` outside `async` · `AD0004` embedded heap alloc forbidden · `AD0005` corrupt object/ADOB · `AD0006` relocation error · `AD0007` runtime trap.
- **Linker (`LNK001–LNK017`):** symbol, architecture, format, relocation, section, entry, archive, W^X, metadata, and I/O errors.

## 3. IR Dumping & Runtime Observatory (ARO)

```powershell
adesh run --dump-ast program.adesh
adesh run --dump-hir program.adesh
adesh run --dump-mir program.adesh
adesh run --dump-vir program.adesh
adesh run --dump-lir program.adesh
adesh run --dump-cfg program.adesh
adesh run --memory-report program.adesh
adesh monitor list --group
adesh monitor trace <session-id>
```

Use `--debug-backtrace` or `ADESH_BACKTRACE=1` for internal compiler error backtraces.
