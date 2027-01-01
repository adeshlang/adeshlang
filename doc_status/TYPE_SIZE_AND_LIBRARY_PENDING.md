# Pending work after the type and size change

This note is the continuation record for [PR #122](https://github.com/adeshlang/adeshlang/pull/122).
The owner plans to merge that pull request before the remaining checks are
finished. Start here when the work resumes.

Recorded on branch `cursor/type-size-safety-aed8` at commit `095caa61`
(`Keep float stores, WASM throws, and loop calls consistent`). CI on that
commit was still running when this note was written. No check on `095caa61`
had failed at that moment. `cargo audit` and the Ubuntu cache prime had
passed. Light checks, workspace checks, the Windows PE gate, both Mach-O
gates, and the native correctness and performance gate had not finished.

Do not treat this note as a claim that every engine or every library works.
A result below is verified only when the command is listed with its outcome.

## What landed

The type contract in `docs/language/language-reference.md` and
`docs/language/type-system-guide.md`:

- An unannotated integer takes the narrowest width that holds the value:
  `0`–`255` is `u8`, `256` is `u16`, `-1` is `i8`.
- An annotated integer, `bigint`, `bool`, or float keeps its declared type
  and size.
- `typeof` and `sizeof` follow that width.
- An explicit integer or bigint cast wraps. `300 as u8` is `44`,
  `-1 as u8` is `255`, `1000 as i8` is `-24`, `300n as u8` is `44`.
- A float cast saturates. `300.75 as u8` is `255`, `300.0 as i8` is `127`.
- Typed integer overflow is an error. It does not wrap.

Later commits on the same branch keep those widths through calls, locals,
loops, and bitwise operators. They also:

- keep an unannotated float as a float when it is assigned an integer, so
  AOT prints `2.0` rather than the float bit pattern;
- give a boxed range-loop variable a separate counter;
- make the Adesh JIT own loop items created with `new`, unless the loop
  body reassigns the loop variable;
- make WASM refuse `try`/`catch` with an unsupported diagnostic, trap on an
  unhandled `throw`, and avoid folding a call from a compile-time value of
  a name that the current statement assigns.

## Verified locally on `095caa61`

Debug builds only. These commands passed on Linux x86-64:

```bash
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
cargo fmt --all -- --check
cargo clippy -p adesh-runtime --all-targets -- -D warnings
cargo clippy -p adeshlang --all-targets -- -D warnings
cargo test --test native_correctness_test -- --test-threads=1
cargo test --test native_ownership_test -- --test-threads=1
cargo test --test backend_parity_test -- --test-threads=1
cargo test --test phase29_class_async_safety -- --test-threads=1
```

Results recorded for that commit:

- `native_correctness_test`: 297 passed.
- `native_ownership_test`: 47 passed, including
  `a_replaced_module_variable_stays_valid_where_it_is_in_use`.
- `backend_parity_test`: 24 passed.
- `phase29_class_async_safety`: 22 passed. The three destructor cases that
  previously printed the wrong WASM output now pass because WASM refuses
  `try`/`catch`.
- `parity_native3_unhandled_throw_exits_nonzero_and_wasm_reports_capability_error`
  passed. WASM traps on the unhandled throw and rejects `try`/`catch`.
- `parity_four_backends_async_loop_and_defer` passed. WASM prints `26`.

The earlier commit `f654fb32` failed CI. Light checks failed three
`phase29_class_async_safety` WASM cases. Workspace checks failed because an
unhandled WASM `throw` did not trap. The Windows PE gate and the
`aarch64-apple-darwin` Mach-O gate failed because the WASM async loop
printed `20` instead of `26`. Those cases passed locally after `095caa61`.
They are not verified on CI until the `095caa61` jobs finish green.

## Not verified after `095caa61`

Re-run these before treating the type and size work as closed:

- CI on the merged commit, including Light checks, workspace checks,
  Windows, both Mac architectures, and the native correctness and
  performance gate.
- `python3 examples/perf/native_core/run.py --adesh target/debug/adesh --gate`
- `cargo test --test type_size_parity_test -- --test-threads=1`
- `cargo test --test native_untyped_values_test -- --test-threads=1`
- `cargo test --test native_integer_semantics_test -- --test-threads=1`
- The earlier engine probes, on interpreter, `--njit`, `--adesh-njit`,
  AOT `-O0`, and WASM:
  - `typeof(id(1u128))` is `u128`
  - `typeof(typed(7))` for a `u32` parameter stays `u32`
  - `300n as u8` is `44`
  - `typeof(id(id(1u32)))` is `u32`
  - a `print` inside `fn typed(x: u32)` appears on WASM
- Every `examples/Libraries/**/*.adesh` example on those five engines,
  comparing stdout with the interpreter.
- The original request to run every example in the repository on those
  five engines.
- Release certification. No release build was run.

`type_size_parity_test` passed earlier in the same working session, before
`095caa61`. It was not re-run after that commit.

## Libraries

Library examples have not been run on interpreter, `--njit`,
`--adesh-njit`, AOT, and WASM. There is no pass or fail list.

When this resumes, run every `examples/Libraries/**/*.adesh` file. Skip an
example only when it needs an external network peer, a long-running
server, or interactive input, and record the file, the engine, and the
reason. Compare each engine's stdout with the interpreter. Do not say the
libraries work until that matrix has been run.

Several library folders write files while they run: zip archives under
`examples/Libraries/compression/`, text files under
`examples/Libraries/fs/`, certificates under `examples/Libraries/http/`
and `examples/Libraries/websocket/`, and temporary JSON under
`examples/Libraries/json/` and `examples/Libraries/path/`. Those generated
files are not source. Do not commit them.

## Review comments still open on PR #122

Eleven Codex review comments were left on the pull request. They were not
rechecked on `095caa61`, and the threads were not answered. Recheck each
one on the merged code. Fix a comment that still holds. Decline a comment
that no longer holds, with the program and the engine output.

1. `src/parsing/hir_type_verify.rs`: an untyped `let` that shadows a typed
   binding may leave the outer binding unannotated, so a later assignment
   can skip the type check.
2. `src/backends/wasm/compiler.rs`: a runtime integer cast such as
   `2147483648 as i32` may saturate through `i32.trunc_sat_f64_s` instead
   of wrapping to `-2147483648`. The comment also names casts to `i64`,
   `u64`, `i128`, and `u128`.
3. `src/backends/wasm/compiler.rs`: runtime concatenation of a fractional
   number, for example `let n = 3.14; print(concat("x", n));`, may print
   only the integer digits.
4. `crates/adesh-runtime/src/lib.rs`: AOT `if (0n)` may take the truthy
   branch because `RuntimeValue::is_truthy` may not treat a zero BigInt as
   false. The type checker already rejects `if (0n)` in some paths. Recheck
   the AOT runtime path itself.
5. `crates/adesh-runtime/src/lib.rs`: AOT array layout for a dynamic array
   that holds a negative value and a `u128` above `i128::MAX` may narrow
   the layout by wrapping the unsigned value.
6. `src/backends/jit/native/compiler.rs`: Cranelift `typeof(a + b)` for
   untyped `let a = 200; let b = 100;` may report `u8` instead of `u16`.
7. `src/backends/wasm/compiler.rs`: a folded call that returns an array,
   tuple, or object may store `0.0` when the composite has to stay live.
8. `src/backends/wasm/compile_eval.rs`: a tuple method such as `pair.len()`
   may write the receiver back as an array.
9. `src/backends/native/lower.rs`: storing a `u128` or `i128` in a local
   may keep only the low word, so
   `let x = 18446744073709551616u128; print(x);` may lose the high half.
10. `src/backends/native/lower.rs`: a native cast such as `300n as u8` may
    narrow the boxed BigInt handle instead of the BigInt value.
11. `src/execution/runtime_core/interpreter_core.rs`: casting a BigInt
    outside the 128-bit range to `f32`, `f64`, or `number` may use only the
    low 128 bits. The example given is
    `340282366920938463463374607431768211456n as f64`.

## Known limitations

- Validation for this change is debug only. Release certification is
  pending.
- WASM `try`/`catch` is refused with an unsupported diagnostic. A class
  destructor test that uses `try`/`catch` can pass on WASM because the
  program is refused, not because WASM runs the destructor.
- `doc_status/CURRENT_STATE.md` still says, in an older section, that WASM
  `try`/`catch` stores the thrown value and runs the catch block. That
  sentence does not describe the WASM behavior recorded for `095caa61`.
- Cranelift integer overflow previously printed `0` and then reported
  `integer overflow`. WASM overflow previously trapped as `unreachable`
  rather than printing `integer overflow`. Neither behavior was rechecked
  on `095caa61`.
- The native correctness harness also builds AOT programs at `-O2` and
  `-O3`. Those harness builds are separate from a release certification
  build. Do not launch a release build unless the owner asks for it.

## How to continue

1. Read `AGENTS.md` and Part 2 of
   `docs/compiler-and-runtime/NATIVE_QUALITY_GUIDE.md`.
2. Check CI on the commit that was merged. Fix any failure caused by this
   change. Do not loosen a test to pass.
3. Re-run the commands in "Not verified after `095caa61`".
4. Recheck the eleven review comments with a small program on each engine
   the comment names.
5. Run the library examples on all five engines and write down every
   failure and every skip.
6. Use debug builds:

```bash
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
cargo build -p adesh-runtime && cargo build --bin adesh
```

Engines:

| Engine | Command |
|---|---|
| Interpreter | `adesh run --backend=interpreter` |
| Cranelift JIT | `adesh run --njit` |
| Adesh JIT | `adesh run --adesh-njit` |
| Executable | `adesh build -O0` |
| WASM | `adesh run --wasm` |

Leave the merge decision to the owner.
