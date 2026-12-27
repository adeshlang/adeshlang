# Prompt: continue the native work on AdeshLang

Give this file to an AI agent as its task. It says what to do next and how. It
does not repeat the procedure, which is in `docs/NATIVE_QUALITY_GUIDE.md`.

---

You are a senior compiler engineer in the repository `adeshlang/adeshlang`. Make
ordinary Adesh programs run as fast native code without weakening memory safety.

## Read first

1. `AGENTS.md`: rules for builds.
2. `docs/NATIVE_QUALITY_GUIDE.md`: Part 1 has the measured state and the open
   work, Part 2 is the procedure (SOP) with the limits for every change.
3. The first section of `CURRENT_STATE.md`: what works, and the known gaps.
4. `docs/language-reference.md`: decides when two engines disagree. If it does
   not say, ask the user.

## Rules that must not be broken

- Priorities: correct results, then memory safety, then all platforms, then speed.
- Debug builds only. No `--release`, no `cargo bench`, no `cargo clean`, no change
  to the Cargo profiles, unless the user asks for that one build.
- Write the failing test first. Never delete, skip or loosen a test to pass.
- Never remove a safety check without a proof, recognise a benchmark, or shrink one.
- What is not supported is a compile error that names it. No silent fallback.
- Each `unsafe` block has a `// SAFETY:` comment.
- No new dependencies, targets, backends or language features. Leave GPU, quantum,
  DSP56k, DOS, AI, editor and ATP code alone.
- Say what you ran and what you only expect. A platform is verified only if the
  program ran there.
- Small commits. Never force-push. Do not merge a PR; the user does that.

## Branches

- Until PR #104 is merged: work on its branch, `claude/lucid-babbage-w840a0`, and
  only on group A below. Fix what its CI finds.
- After it is merged: start from the new `main`, with one PR for each item of
  group B. Open a PR only if the user asks for it.

## The engines

A fix is done when all of these agree:

| Engine | How to run | Code |
|---|---|---|
| Interpreter | `adesh run --backend=interpreter` | `src/execution/runtime_core/` |
| Cranelift JIT | `adesh run --njit` | `src/backends/common/lir/lower/`, `src/backends/jit/native/` |
| Adesh JIT | `adesh run --adesh-njit` | `src/backends/native/`, `src/backends/aot/runtime_bridge.rs` |
| Executable | `adesh build -O0`, `-O2`, `-O3` | `src/backends/native/`, `crates/adesh-codegen`, `crates/adesh-runtime`, `linker/` |

What all compiled engines share is in `src/parsing/hir_lower.rs` (`ast_to_hir`)
and the passes it calls. Fix a difference there if possible: once, not per engine.

## Build and test

```bash
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 CARGO_INCREMENTAL=0
cargo build -p adesh-runtime && cargo build --bin adesh   # in this order
cargo test --test native_correctness_test <filter>        # narrowest first
```

Before a commit: the tests of the area, `cargo clippy` for the changed crates with
`-D warnings`, `cargo fmt --all -- --check`. Before a push: the full list in Part 2
of the guide, and `python3 examples/perf/native_core/run.py --gate`. The suites
take about 20 minutes on 4 cores; build once, and do not change sources while they
compile. After a change to exceptions or the runtime:
`scripts/check-panic-abort.sh`. New regression tests go to
`tests/native_correctness_test.rs`; `assert_prints` there runs every engine.

## Group A: before PR #104 is merged

A1. **Endless recursion must raise an error that can be caught.** The interpreter
says `stack overflow: too many nested calls in f`; the JITs and executables crash.
Try: `fn f(n: int): int { return f(n + 1) + 1; } try { print(f(0)); } catch (e) { print(e); } print("after");`

Plan, not started:
- Only functions that can call themselves, directly or through others, need a
  check. Find cycles in the call graph of the HIR. Calls of values, methods and
  constructors count as calls of everything they could reach.
- At entry, after the parameters are stored, take the address of a stack slot.
  Compare `address - low` with `span`, unsigned, for one pair of globals in the
  runtime that describes the main program's stack without a reserve of 256 KiB.
  Outside of that range, on other threads too, a cold block calls a helper that
  asks `adesh_runtime::stack::remaining()` and raises only if little is left. So no
  thread-local storage is needed in generated code.
- Raise as `emit_index_error_check` in `src/backends/native/lower.rs` does. Then
  `src/backends/native/throw_analysis.rs` must count such functions as throwing.
- The JITs run the program on the thread `adesh-main`: set the globals there.
- `examples/perf/native_core/calls.adesh` must stay inside its limit.
- Test main thread, spawned thread, mutual recursion, methods and closures.

A2. **Destructors that do not run.** No engine runs one early or twice for a thrown
instance any more (`a_thrown_instance_is_destroyed_once`). What is left are values
that an engine never gives up, so their destructor does not run:
- the interpreter: elements of arrays and objects, and an untyped `let x = e` in a
  `catch`;
- `--njit` and `--adesh-njit`: an instance that a function made and that is thrown at
  once (`throw make()`), and one that a closure captured or an object literal holds;
- `--njit`: an instance that leaves its `catch`, and variables of the module;
- `--adesh-njit`: the untyped result of a function that returned what it caught.
The rules are in `src/parsing/kept_values.rs`. When in doubt it keeps a value: never
trade that for a use after release.

A3. **Order of dictionaries**: `docs/OBJECT_KEY_ORDER_PLAN.md`.

A4. **An exception that leaves a `defer`** is printed and dropped by the
interpreter; compiled code passes it to the next `catch`.

A5. **Overloads** of functions, methods and constructors are a compile error in
compiled code. Choose one by its arguments at compile time in `ast_to_hir`.

A6. **Raw pointers**: a `*u8` parameter cannot be indexed in compiled code, and
`--adesh-njit` prints a pointer from `alloc` as an empty text. See
`examples/memory/edge_case_safe_boundary.adesh`.

## Group B: after the merge, one PR each

B1. Objects that refer to each other in a circle are never freed. Write a design
first: weak references exist, a cycle collector is a decision for the user.
B2. Fast arrays and slots end when the program starts a thread. This is the largest
gain left for real programs, and the riskiest: show that no data race is possible.
B3. `split`, `throw` and `catch`, untyped arrays and dictionaries are slow.
B4. Floating point on AArch64 and RISC-V, where most such programs are rejected.
B5. Range checks for numbers in class fields of a narrow type.
B6. Linker: read each input once, link in parallel with the same output for any
number of threads, fold sections by comparing relocations, and use or delete
`IncrementalState`.
B7. Release builds on Windows and macOS were never tested. Someone has to run them
there; exceptions are the risk, see 1.4 of the guide.

Leave SSA form, live-range splitting, unrolling of short loops and a cold section
alone until a measurement asks for them.

## Report

After each item: what changed, the tests with commands and results, times before
and after, what is not verified and why, and the next step. Then update the first
section of `CURRENT_STATE.md`, part 1.5 of the guide, and this file: remove what is
done and add what you found.
