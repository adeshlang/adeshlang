# Continuation prompt: AdeshLang three-engine parity

Paste everything below into a new session.

---

## Context

You are continuing work on **AdeshLang** at `D:\Projects\AdeshLang` (Windows, PowerShell, so use `;` and not `&&`). The branch is `fix/three-engine-parity-ci`, with remote `origin/fix/three-engine-parity-ci`. The repo is `adeshlang/adeshlang`, base `main` at `f1e0dd6`, and the original HEAD was `04a1705`.

**Hard rules**
- Do not reset, force-push, overwrite or discard existing work.
- Do not open a PR prematurely.
- Do not merge to main.
- Never weaken tests.
- Never claim unimplemented features.
- Add no unnecessary dependencies.
- Leave no temp or debug files behind.
- Fix root causes at the shared layer, with no backend-specific workarounds.

**The three engines are distinct. Never conflate them.**
1. **Interpreter.** This is the semantic reference, but verify its semantics independently.
2. **Cranelift Native JIT.** The flags are `--njit --jit-backend=cranelift`. It lowers HIR to shared LIR (`hir_to_lir`) and then to `NativeJitCompiler` in `src/backends/jit/native/compiler.rs`. The runtime is in `src/backends/jit/native/runtime_bridge.rs`.
3. **Adesh Native JIT.** The flag is `--adesh-njit`. It lowers HIR straight to Machine IR in `src/backends/native/lower.rs`. It then goes through `crates/adesh-codegen` and the runtime in `crates/adesh-runtime` plus `src/backends/aot/runtime_bridge.rs`.

**Tooling gotchas**
- `CARGO_TARGET_DIR` is redirected to a sandbox cache. Always run the binary at `$env:CARGO_TARGET_DIR\debug\adesh.exe`. A stale `D:\Projects\AdeshLang\target\debug\adesh.exe` once made fixes look ineffective.
- Run `cargo build` without `-q`. Quiet runs and long runs have timed out or aborted the shell tool.
- Source files may use CRLF line endings, so `StrReplace` can fail on them. Prefer `StrReplace` first, and fall back to .NET string operations.
- PowerShell treats .NET method exceptions as non-terminating. Chain destructive steps carefully.
- The last two shell calls ended with "Command failed to spawn: Aborted". Run `cargo test` in the background, or with a long `block_until_ms`, and poll the output.

---

## Done (uncommitted, in the working tree)

**P1: match lowering (shared LIR plus Adesh NJIT)**
- `src/backends/common/lir/lower/expressions.rs`
  - Added `emit_pattern_value_eq`, which emits `CallBuiltin "eq"` (loose runtime equality). Literal patterns and enum `__enum` and `tag` comparisons now use it. They no longer use `CmpEqI64` on handle-tagged values.
  - `lower_match_expr` tracks `arm_types` and propagates a uniform arm type to the phi.
  - The merge block is moved to the end of `func.blocks`. Cranelift compiles blocks in that order, and this fixed a case where `let r = match ...` printed a raw handle.
- `src/backends/jit/native/compiler.rs` (Phi, about lines 4057–4095)
  - Phi type inference skips const-null sources.
  - Const-null propagation applies only when all sources are null.
- `src/backends/native/lower.rs` (Adesh)
  - New field `match_scrutinee_handle`.
  - Literal patterns use `aot_value_eq` against boxed literal handles.
  - Bool scrutinees are boxed idempotently, and typed scalar scrutinees are wrapped once.
  - The `pattern_has_literal` helper is new.
  - The dense-int `int_switch_plan` path (4 or more int cases) is unchanged and still compares raw ints.
- Probe programs showed identical output on all three engines for:
  - int, string, bool, enum, enum-payload, binding, wildcard and nested value-arm matches;
  - `let r = match ...`;
  - early return after a match.

**P2: Cranelift defer unwinding**
- `LowerCtx.suppress_exception_checks` was added in `core.rs`, `functions.rs`, `memory.rs` and `statements.rs`, with initializers at 6 constructor sites.
- `insert_exception_check` early-returns when the flag is set. A `with_suppressed_exception_checks` wrapper in `memory.rs` applies it while defer bodies are inlined.
- A comprehensive defer program gave byte-identical output on all three engines. It covered:
  - LIFO order;
  - nested scopes;
  - early return from inside a scope;
  - throw, with caught and uncaught cases;
  - a rethrow from a catch;
  - defers inside nested calls;
  - each defer running exactly once.

**Tests**
- `tests/three_engine_comprehensive_parity_test.rs` has been edited:
  - Removed the `assert_interp_and_adesh_njit_with_known_cranelift_bug` helper, which hid the Cranelift divergence.
  - `parity_try_catch_and_defer_lifo` now uses `assert_three_engine_parity`.
  - Added `parity_match_value_arms_all_pattern_categories`.
  - Added `parity_defer_unwinding_scopes_rethrow_and_exactly_once`.
  - Kept `parity_match_expressions_and_enum_patterns` as `#[ignore]` with a precise reason (see P1b).
- The scratch directory `_dbg/` has been deleted. Check that nothing similar remains.

**Investigation results**
- CI run "#33" is `wasm-certification.yml`, a 0-second workflow-file failure, not a code failure. The real run id is 48369443379. `ci.yml` only runs on PRs.
- In the interpreter, `return` inside a match block arm returns only from the arm, not the enclosing function: `f(0)` returned 9, not 5. This is because the parser desugars block arms into IIFE lambdas (`src/parsing/parser/literals.rs`, `match_expr`).
- The docs don't specify this semantics.

---

## Current blocker: verify first

The last `cargo test --test three_engine_comprehensive_parity_test` failed with **19 compile errors**. They were E0277, E0308, E0425 and E0658, in `src/backends/jit/native/runtime_bridge.rs`.
- Example: line 519, `map.get_mut(&arr_handle)` expected `u64`.
- Example: line 4276, `next_handle()` not found.

I did not edit that file in this session. It was not in the original `git status` as touched by me. Earlier `cargo build` calls had succeeded. The user later said "its fixed", and I don't know what was fixed.

**First actions**
1. Run `git status` and `git diff --stat`.
2. Check whether someone changed `runtime_bridge.rs` or `Cargo.toml`.
3. Run `cargo build` (not quiet) and read the real errors.
4. Don't assume a cause. If it is an environment or toolchain problem, such as an E0658 unstable-feature error from a different toolchain, record the evidence.
5. Then run the parity suite.

---

## Pending

**1. Verify and commit what's done**
- Get the build green.
- Run `cargo test --test three_engine_comprehensive_parity_test`. All tests must pass except the one ignored test. If the dense-int test fails on Adesh, the raw `int_switch_plan` compare is the likely cause.
- Run `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --all-features -- -D warnings`.
- Make separate commits:
  - the shared-LIR match fix plus the Cranelift phi fix;
  - the Adesh match fix;
  - the defer unwinding fix;
  - the tests.
- Push without force to `fix/three-engine-parity-ci`.

**2. P1b: block-arm match assignment**
- Root cause: both JITs capture closure variables by value. This also breaks plain closure mutation: a counter `inc()` prints 0 instead of 2.
  - Cranelift captures by value into hidden `__capture_x` params.
  - Adesh copies slot values into a heap closure environment (`collect_lambda_captures` around line 2843, `HirExpr::Lambda` around line 10738 of `native/lower.rs`, `captured_vars` field around line 318).
- A proper fix is heap "cell" boxing of variables that are both captured and mutated, in both backends:
  - Cranelift: a 1-element array handle via `get_index` and `set_index`, with `LowerCtx.boxed_vars` hooking `Let`, `LoadVar`, `Assign`, `StoreVar` and `Update`.
  - Adesh: an equivalent in `native/lower.rs`. Pointers to stack slots are unsafe for escaping closures such as `make_counter`.
- **Decide with the user first** (use `AskQuestion`). Either match-arm blocks stay closure-like, or they become lexical blocks so that `return` exits the enclosing function and assignments work natively.
  - The second option is a language-semantics change that also touches the interpreter.
  - Report that this interpreter behavior looks like a defect.
- Remove `#[ignore]` only after real three-engine parity is demonstrated. If the fix is infeasible, document the exact technical cause with evidence.

**3. P3: Cranelift stdlib bindings**
- Relevant items are `JIT_NATIVE_MODULES`, `store_prebound_value`, `jit_get_field`, `jit_call_method` and `prebound_globals`.
- Cover Random, Encoding, Crypto, Path, Process, Math and JSON on all three engines.
- Keep native function identities.
- Replace silent Null with a proper diagnostic.
- The existing stdlib parity test only compares the interpreter and Adesh. Extend it to Cranelift.

**4. P4: WASM**
- `wasm_standalone_source_test` is at 1 of 5 passing. The errors are "call lacks explicit arguments/results" and an unexpected zero return from linked Wasmtime.
- Trace the pipeline end to end and fix the root causes.
- Run all five tests plus the Phase 22/23 and the existing WASM/WASI suites without regressions.

**5. P5: audit and fuzzing**
- Re-run the full 1,110-example audit using `scripts/full_example_audit.py`.
- Keep the classifications: STANDALONE, INTERACTIVE, MULTI_FILE, MODULE, FIXTURE, EXTERNAL_DEPENDENCY, BENCHMARK, DEPRECATED, WASM_ONLY, TARGET_SPECIFIC, EMBEDDED.
- Track each engine independently (compile, exec, exit code, stdout, stderr, timeout, backend identity, unsupported diagnostics, crashes).
- Normalize only non-semantic differences.
- Produce reproducible JSON, CSV and Markdown reports.
- Extend the seeded differential fuzzing in `seeded_differential_fuzzing_three_engines`. It should cover arithmetic, comparisons, short-circuit, loops, recursion, closures, arrays, tuples and sets, enums and match, exceptions and defer, and stdlib. Use deterministic seeds. Every divergence becomes a permanent regression test.

**6. Final validation and reporting**
- Run fmt and clippy, all targeted suites, the full comprehensive parity suite, WASM standalone, Phase 22/23, the low-width tests and the full audit.
- Distinguish PASS, FAIL, SKIP, CANCELLED and NOT APPLICABLE.
- After pushing, check the GitHub Actions job conclusions and inspect failed job logs with `gh`.
- Update `docs/three-engine-audit/FINAL_CERTIFICATION_REPORT.md` with:
  - the exact SHA and the changed components;
  - root causes and fixes;
  - test commands and results;
  - the compatibility matrix, audit counts and per-engine totals;
  - remaining defects, WASM/WASI verification, CI conclusions and limitations.
- Claim full parity only for features that pass on all three engines.
- The final message must state what is fixed, what remains broken, what was verified locally, what passed remotely, and the exact branch and commit status.

---

## Suggested order

1. Diagnose and fix the build state.
2. Run the parity tests, fmt and clippy.
3. Commit and push.
4. Ask the user about the P1b semantics.
5. Do P3 (smaller and well-scoped), then P4, then P1b implementation.
6. Run the audit and fuzzing.
7. Update the report and verify CI.