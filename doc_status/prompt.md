# Prompt: continue the native work on AdeshLang

Current continuation: [pending type, size, and library work](TYPE_SIZE_AND_LIBRARY_PENDING.md).
PR #122 records the type and size change at `095caa61`. Library examples have
not been run on every engine. Eleven review comments, the native quality gate,
and several type probes were not rechecked after that commit. CI on `095caa61`
was still running when the pending note was written. Release certification
remains pending. Start from that note before the older instructions below.

P1 update for PR #121 on `safety/p0-followup` is recorded in
`ENGINEERING_HANDOFF.md`. Linux differential, ABI and loader checks passed.
The new Cranelift AOT regression awaits Windows and both Mac CI runs. The
type-overload and standalone WASM callback limitations retain documented,
tested compile errors. Release certification remains pending.

Read [the current handoff](ENGINEERING_HANDOFF.md) first. Current work is on
`safety/p0-followup` in PR #121. The earlier PR #115 and #114 sequencing
instructions below are historical. Leave merges to the owner.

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
`--codegen=wasm-standalone` (`src/backends/wasm/standalone.rs`) reads the same HIR: after a
change to it, run `cargo test --test wasm_standalone_source_test` too.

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

A1. **Endless recursion** can be caught on every engine, but in executables only on
Linux x86-64. `src/backends/common/stack_checks.rs` puts `__check_stack("name")` into
the HIR of functions that can call themselves, `emit_stack_check` in
`src/backends/native/inline_fields.rs` and `CHECK_STACK` in
`src/backends/jit/native/compiler.rs` compile it, and `crates/adesh-runtime/src/stack.rs`
keeps the limit. Left: executables for Windows and macOS (run them there: the runtime
avoids `thread_local!` on Mach-O), async functions, and `drop` of a very long chain of
instances, which recurses in the runtime itself.

A2. **Destructors that do not run.** No engine runs one early or twice for a thrown
instance any more (`a_thrown_instance_is_destroyed_once`). What is left are values
that an engine never gives up, so their destructor does not run:
- the interpreter: recheck containers passed as parameters, loop variables,
  discarded nested results and indexed replacement (`a[0] = new D(2)`).
  Local replacement and moving a caught instance into a local are covered by
  `replacement_releases_previous_instance_after_construction` and
  `moved_exception_is_released_by_its_last_binding`;
- `--njit` and `--adesh-njit`: what an array of `map` and `filter` holds;
- `--njit` and `--adesh-njit`: an instance thrown from a factory with unknown ownership,
  and one that a closure captured or an object literal holds;
- `--njit`: an instance that leaves its `catch` and variables of the module;
- `--adesh-njit`: the untyped result of a function that returned what it caught.
The array index, unrolled loop, discarded array pop and direct fresh factory
cases are covered by `a_container_destroys_its_instances` and
`a_thrown_instance_is_destroyed_once`.
The rules are in `src/parsing/kept_values.rs`. When in doubt it keeps a value: never
trade that for a use after release.

A4. **A second error during cleanup.** When a `defer` throws while another error is on
its way, the interpreter and the JITs go on with the newer error; executables stop with
"double exception during unwind cleanup". Tests expect that stop
(`phase19_5_elf_unwind_double_exception_in_cleanup_aborts`), so ask the user before
changing it.

A5. **Overloads** of methods and constructors work on every engine if the number of
arguments selects one (`src/parsing/overloads.rs`, tests
`the_number_of_arguments_selects_an_overload`). Left: overloads with as many parameters
but of other types (a compile error in compiled code; in the interpreter, a literal like
`1` counts as `f64` and does not match `int`), and overloaded functions outside of
classes, which no engine has: the last declaration wins in the type checker.

A6. **Raw pointers.** Done on this branch: `*p` reads the first element, `alloc<T>(n)`
reserves `n` elements on every engine, a `*u8` parameter can be indexed, and printing
a pointer shows its address. Tests: `raw_pointers_agree_on_every_engine`.

## Group B: continue on the same branch

B1. `weak instance` observes a class instance without keeping it alive, on every
engine (`src/parsing/weak_instances.rs`, `crates/adesh-runtime/src/weak_instance.rs`,
`src/backends/common/builtins/weak_instance.rs`, test
`weak_references_to_instances_do_not_keep_them`). `is_alive()` and `upgrade()` work;
`strong_count()` and `weak_count()` are errors. Left: cycles without a weak link are
require explicit breaking. The mixed class/weak/ARC `is_alive` case passes
in `weak_observer_and_class_method_can_share_a_name`. Check analogous
`upgrade`, `strong_count` and `weak_count` collisions and indirect receivers.
`--adesh-njit` keeps an instance that an untyped variable got from a function that
returns `w.upgrade()`.
B2. Fast arrays and slots come back once every started thread has been joined and
after `Parallel.forEach` (`enter_threads` and `exit_threads` in
`crates/adesh-runtime/src/typed_array.rs`, test
`arrays_and_fields_work_after_threads_were_joined`, on executables and
`--adesh-njit`; the interpreter has no `join` for a spawned thread). Left: they are off while other
threads run, for good if a thread is never joined or the async runtime starts, and
`Parallel.forEach` is a compile error in executables after `import Parallel`. A
change here must show that no data race is possible.
B3. In executables, splitting at one character, catching a text of at most eight bytes,
`push` and `pop` of an untyped array, and reading a dictionary field copy less
(`crates/adesh-runtime/src/sequence_methods.rs`, `words.rs`, `lib.rs`, test
`split_untyped_containers_and_caught_texts`). At `-O2`, 20,000 rounds took 71.2, 5.66, 68.9 and 21.8 million instructions for
those programs, from 92.3, 35.3, 90.7 and 28.4 million at `7c79f5b0`.
Search and split borrow stored patterns for inline or same-shard receivers. Across shards, long patterns still copy but reuse up to 4 KiB per thread. ARC object writes move the incoming value into its field.
Common untyped array and tuple reads use one lookup, including negative indices.
Longer caught texts and independently owned string values still copy. Empty delimiters preserve boundary parts in both JITs.
B4. Floating point on AArch64 and RISC-V is encoded
(`crates/adesh-codegen/src/targets/`, tests `*_floats_compute_what_the_machine_ir_says`
and `floats_compile_for_aarch64_and_riscv`). AArch64 now encodes remainder and
constant masks. RV64 expands distant conditional branches within JAL range.
Both support stack word copies and independent argument register banks.
QEMU executed generated integer and mixed float functions via an ABI harness.
RV64 now carries comparison results across control-flow edges. The debug runtime unit suite executes on both Linux targets with
`bash scripts/test-foreign-runtime.sh`. The Phase 14 and 15 source suites include
floating-point results across calls and stack arguments.
Explicit float casts now saturate at the destination width. Verify full
runtime execution on non-host targets separately from compilation.
B5. Range checks for numbers in class fields declared `i8`, `i16`, `i32`, `u8`, `u16`
or `u32` work on every engine (`src/parsing/narrow_fields.rs`, test
`narrow_class_fields_check_their_range`). Existing tests include
`narrow_struct_rejects_dynamic_overflow_without_mutating` and
`wide_integer_fields_reject_dynamic_type_changes` for i64/u64. Verify
compound writes, aliases and i128/u128 separately.
B6. Linker: each input is read once, inputs and archive members are parsed in
parallel with the same output for any number of threads (`linker/src/parallel.rs`,
`linker/tests/link_inputs_test.rs`), folding compares relocations and unwind
information (`linker/src/icf.rs`), and `IncrementalState` keys a cache of linked
output for `adeshlink --incremental`. Independent output sections copy data and rebase relocation offsets in parallel for large links. Large batches validate original relocation fields in parallel before assembly. Independent output sections place their inputs in parallel. Large static x86-64 ELF
sections containing sorted disjoint PC32 fields can also patch them in parallel.
Mixed, overlapping, dynamic and relaxation-sensitive streams stay ordered.
B7. Verify compact output on Windows and measure Mach-O on both Mac architectures.
Keep signing, page alignment and dynamic linking intact. Measure runtime archive
contributions for programs beyond literal output before further pruning.
Simple numeric output and plain numeric arrays use compact helpers on
Linux x86-64. The header and range passes recognize both runtime ABIs.
Large non-incremental links now read archive members on demand. The ELF
reader avoids building discarded debug relocations for x86 and AArch64.
Keep validation and the full read for references to debug sections. Profile
symbol lookup and the remaining retained sections in the access report
before further changes. Check that any new compact helpers preserve the
existing array, overflow and error semantics and the native core gate.
Release builds on Windows and macOS were never tested. Someone has to run them
there; exceptions are the risk, see 1.4 of the guide.

Leave SSA form, live-range splitting, unrolling of short loops and a cold section
alone until a measurement asks for them.

## Report

After each item: what changed, the tests with commands and results, times before
and after, what is not verified and why, and the next step. Then update the first
section of `CURRENT_STATE.md`, part 1.5 of the guide, and this file: remove what is
done and add what you found.
