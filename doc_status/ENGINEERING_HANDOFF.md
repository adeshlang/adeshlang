# AdeshLang engineering handoff

## Pending after PR #122

The type and size change is recorded in
[TYPE_SIZE_AND_LIBRARY_PENDING.md](TYPE_SIZE_AND_LIBRARY_PENDING.md).
Local debug suites named there passed on `095caa61`. Library examples were
not run on interpreter, `--njit`, `--adesh-njit`, AOT, and WASM. The review
comments, the native quality gate, and the listed type probes were not
rechecked after that commit. CI on `095caa61` was still unfinished when the
note was written. Release certification remains pending.

## P1 checkpoint on PR #121

The `safety/p0-followup` branch now runs the seeded backend parity test, both
native differential tests, the dynamic ELF and TLS/unwind suites, and all nine
cross-link tests on Linux x86-64. The cross-link fixture now prints a variable
so it exercises the runtime archive even when literal output is freestanding.
Cranelift AOT now selects dynamic system imports for hosted ELF and Mach-O
executables. Its built-in linker executes a throw/catch regression on Linux.

Standalone WASM rejects a function used as a callback with a named diagnostic
and preserves an existing output file. Equal-arity type overloads in compiled
classes reject with the documented duplicate-method error. Both boundaries
have focused tests. Relocations with paired writes, overlap, TLS or loader
metadata remain serial because their ordering affects correctness.

The PR CI now runs the Cranelift AOT regression on Windows x64 and both Mac
architectures. Results on those runners are pending. The local panic-abort
script also remains pending because its separate build tree exceeded the
available disk space. Release certification remains pending by policy.

The following original handoff records implementation checkpoint
[97acc56f](https://github.com/adeshlang/adeshlang/commit/97acc56f).
Its branch sequencing was superseded by PR #121. It originally directed work
on [#115](https://github.com/adeshlang/adeshlang/pull/115)
(`safety/p0-runtime-guarantees`) targeting
[#114](https://github.com/adeshlang/adeshlang/pull/114)
(`integration/next-runtime-stabilization`). The owner controls merging.
Keep shared history and existing tests. Read [AGENTS.md](../AGENTS.md)
and [the native validation procedure](NATIVE_QUALITY_GUIDE.md) before editing.

## What changed

- Earlier work added mutable ARC cells, weak instance observation, async
  cancellation and shutdown synchronization, pointer allocation checks,
  checked field stores, and AArch64/RV64 calling convention and float fixes.
  See [memory safety](MEMORY_SAFETY.md) for capture and WASM limits.
- At 97acc56f, the interpreter no longer counts a moved, uncaptured instance
  slot as a surviving owner. Local replacement publishes the new binding
  before cleanup. Both JITs release displaced owners in the tested fresh
  constructor case. Tests also cover a surviving array alias and a constructor
  that throws before assignment. Start in `interpreter/object_lifecycle.rs`
  under `src/execution/runtime_core`, `interpreter_core.rs`, native
  `ownership.rs` and common LIR `lower/statements.rs`.
- Weak receiver tracking and method return inference distinguish a class
  method returning 42 from instance and ARC observers returning true.
  The runtime fast path handles negative Unicode character indices.
- Earlier literal-output specialization used 244 bytes on x86-64 Linux,
  258 on AArch64/RV64 Linux and 3,072 on Windows x64. Windows was inspected
  structurally. These sizes apply only to the literal fixture.
- The general linker now separates import stubs before section collection
  and prunes unused imports before layout. Preserve indirect GOT references,
  loader-managed data and shared-library exports. Four Linux x86-64 O2
  programs saved 19,104–23,464 bytes each. Outputs matched at arguments
  10, 12 and 15. See [measurements](NATIVE_QUALITY_GUIDE.md#full-runtime-measurements).

## Verification and limits

Local debug runs on Linux x86-64 passed the focused replacement, catch,
weak dispatch, weak closure and Unicode tests below. The linker suite,
dynamic ELF, TLS and unwind tests passed during the linker changes.
The foreign source suites passed 22 of 24 initially. Both Phase 13
literal programs bypassed the loader. Changing the fixtures to print a
variable retained the existing loader assertions and both reruns passed.
Those QEMU runs preceded the final lifetime edits. The earlier full runtime
run passed 252 tests each on Linux AArch64 and RV64 under QEMU.

The last Phase 19/29 safety run lost its result during session transition.
The earlier randomized differential run was interrupted. Repeat both.
The [previous workflow](https://github.com/adeshlang/adeshlang/actions/runs/52974170455)
at 3c12b703 cancelled Windows, both Mac jobs, workspace checks and native
correctness/performance. Check the new SHA separately. No release
certification or complete P0–P2 sign-off is claimed.

## Resume in this order

1. **P0** Run the commands below. Check indexed and nested replacement,
   captured aliases, map/filter results, parameter and loop lifetimes,
   exceptional exits and reentrant destructors. Verify that assignment
   failure preserves the original owner and every successful transfer
   releases exactly once. Check indirect weak receivers, i128/u128 and
   compound field stores, async recursion, cancellation and migration.
   Strong cycles require explicit breaking. Preserve native abort on a
   second exception during unwinding pending an owner decision. Interpreter
   and JIT cleanup currently propagate the newer exception.
2. **P1** Rerun differential seeds, ABI and loader coverage. Check Cranelift
   AOT built-in unwind linking, standalone WASM callback limitations,
   overload selection by type and remaining serial relocation paths.
   Verify Windows and both Mac targets on native runners.
3. **P2** Measure runtime archive contributions, allocation and copy costs,
   long strings, untyped containers and threaded fast storage. Repeat the
   existing performance gate and compare outputs before timing C and Rust
   references. Measure PE and signed Mach-O separately. Avoid extrapolating
   from the literal-output path to general applications.

## Local reruns from the repository root

```sh
cargo build -p adesh-runtime
cargo build --bin adesh
cargo test -p adesh-runtime --lib quick_index_preserves
cargo test --test native_correctness_test -- replacement_releases_previous_instance_after_construction moved_exception_is_released_by_its_last_binding a_thrown_instance_is_destroyed_once a_caught_instance_can_be_kept weak_closure_observes_exactly_one_instance_drop weak_observer_and_class_method_can_share_a_name --test-threads=1
cargo test --no-fail-fast --test phase29_ownership_execution --test phase29_ownership_stress --test phase29_class_async_safety --test native_phase19_memory_lifetime_test --test native_phase19_runtime_bounds_test -- --test-threads=1
cargo test -p adesh-linker
cargo test --test native_phase8_dynamic_elf_test --test native_phase8_tls_ehframe_test
cargo test --test compact_output
cargo test --test native_differential_test
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
```

For foreign tests install QEMU, cross toolchains, sysroots and target runtime
archives as described in the native guide. Run `bash scripts/test-foreign-runtime.sh`
and the Phase 13–15 source suites with `ADESH_REQUIRE_FOREIGN_EXEC=1`.
Check individual job conclusions with `gh pr checks 115` and the Actions
jobs API. After pushing, leave CI running without polling in chat.
