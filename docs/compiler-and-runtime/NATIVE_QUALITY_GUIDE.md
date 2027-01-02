# Native quality guide

Part 1 reports what was found and fixed in the native work (PR #104) and what is
still open. Part 2 is the standard operating procedure (SOP) for every person
and every AI agent that changes the compiler, the runtime or the linker.
`CURRENT_STATE.md` remains the record of current behaviour and known gaps.

**If you only read one thing:** run the checks in [2.3](#23-which-checks-to-run),
meet the limits in [2.4](#24-limits), and report as in [2.7](#27-report).

---

# Part 1: Audit report (2026-12-27)

Scope: the commits after `8f0cc1d` on the branch of PR #104.

Words used here:

- **Tested**: a program or test ran and its result was checked.
- **CI**: it ran on the runners of GitHub, not on the machine of the author.
- **Pending**: nobody has shown it yet.

## 1.1 Problems that were found and fixed

| Area | What was wrong | What it is now |
|---|---|---|
| Constant propagation | Treated unknown conditions as false and kept old constants, so it could delete a bounds check | Conditional constant propagation over the whole function; every condition is evaluated or left alone |
| Other optimizer passes | Several used values or flags after an instruction had changed them | One shared description of what each instruction reads, writes and does to flags; the IR is verified after every pass in debug builds |
| Integer overflow | Native code wrapped silently | An error on the interpreter, both JITs and executables |
| Array bounds | A bad read returned a handle that could be used as a number; a bad write was ignored or appended | An error that can be caught, on every engine |
| Runtime errors | Depended on unwinding, which `panic = "abort"` removes | A pending error that compiled code checks |
| Arrays | Each read or write copied the array, so filling one took quadratic time | Contiguous memory, read and written without a call |
| Structs, classes, enums | Maps from names to boxed values behind a lock | Local structs are variables; others have fixed field positions in reusable slots |
| Ownership | Values leaked, or lived in copies | Owners are counted; each value is released once, also after an error |
| Engines | The same program gave different results | Many differences removed; the rest are listed in `CURRENT_STATE.md` |
| Code generators | Wrong or unsupported encodings on several targets | Random Machine IR runs on x86-64, i686, AArch64 and RISC-V 64 and is compared with an evaluator |
| Linker | Damaged files caused panics; exception tables were dropped; output changed between builds | Errors with a reason, tables kept, the same bytes each time |

## 1.2 Speed

Method: section 2.5. Linux x86-64, `-O2`, median of 25 runs, runtime from the
dev profile, 2026-12-27. Adesh checks every addition for overflow and
`rustc -O` does not.

| Program | Adesh | `rustc -O` | Ratio |
|---|---|---|---|
| struct_update | 4.30 ms | 4.16 ms | 1.03 |
| bubble_sort | 4.65 ms | 4.42 ms | 1.05 |
| matmul | 3.14 ms | 2.91 ms | 1.08 |
| string_scan | 1.72 ms | 1.56 ms | 1.10 |
| calls | 11.76 ms | 10.17 ms | 1.16 |
| binary_trees | 6.73 ms | 5.47 ms | 1.23 |
| nbody | 3.37 ms | 2.41 ms | 1.40 |
| array_fill_sum | 9.28 ms | 6.50 ms | 1.43 |

The compiler from before this work, run once on the same sizes: struct_update
3.8 s, binary_trees 6.7 s, calls 58 ms. string_scan printed a wrong result and
the other four did not link.

These programs are small and typed. They say nothing about large programs, and
code without types is much slower: `split` into four words takes about 4,000
instructions, a `throw` with its `catch` about 1,700.

## 1.3 Evidence for each platform

| Platform | Evidence |
|---|---|
| Linux x86-64 | Tested on all engines, with random programs, and in CI |
| Windows x64 | CI |
| macOS, Apple Silicon and Intel | CI |
| Linux AArch64, RISC-V 64, i686 | Random Machine IR and float operations under QEMU, and CI; AArch64 and RV64 also execute floating-point source programs and debug runtime unit tests under Linux QEMU |
| i8086, AVR, DSP56000 | Encoding tests and CI |
| Release profile | Linux x86-64 only, see 1.4 |

## 1.4 Release build

One release build was made and tested on 2026-12-27, on Linux x86-64 only, at
the request of the owner. It is not a certification of other platforms.

| Step | Result |
|---|---|
| `cargo build --release -p adesh-runtime` | Built in 2 min 12 s (4 cores) |
| `cargo build --release --bin adesh` | Built in 16 min 54 s; the compiler is 49.5 MB |
| 13 test suites against it, first run | **107 of 372 tests failed** |
| The same after the fix below | 372 passed, 0 failed |
| Gate (2.4) | Passed |
| Programs of `native_core` on all four engines | Same results |

**The failure.** In executables, a thrown exception ended the process with
"panic in a function that cannot unwind", even inside `try`. The functions that
start an exception were Rust functions, and exceptions passed through them. With
`panic = "abort"`, which only the release profile sets, Rust ends the process
there. Debug builds worked, so no earlier test showed it. On Linux x86-64 these
functions are now a few lines of assembly, and no Rust function is on the stack
when an exception starts. `scripts/check-panic-abort.sh` finds this kind of
mistake without a release build: the old code fails it and the new code passes.

The 13 suites were compiled in the debug profile and ran the release compiler,
which linked the release runtime. The unit tests of the crates did not run in
the release profile. Windows starts exceptions in a different way, from Rust
functions too, and **its release build has not been tested**; neither has that
of macOS.

Times with the release compiler and runtime, `-O2`, median of 25 runs:

| Program | Adesh | `rustc -O` | Ratio |
|---|---|---|---|
| bubble_sort | 3.76 ms | 3.85 ms | 0.98 |
| matmul | 2.35 ms | 2.30 ms | 1.02 |
| nbody | 2.33 ms | 2.16 ms | 1.08 |
| calls | 10.27 ms | 9.51 ms | 1.08 |
| string_scan | 1.81 ms | 1.65 ms | 1.10 |
| struct_update | 4.09 ms | 3.68 ms | 1.11 |
| binary_trees | 5.94 ms | 4.59 ms | 1.29 |
| array_fill_sum | 7.75 ms | 5.09 ms | 1.52 |

The machine is shared, and ratios moved by up to 0.2 between runs. The number of
instructions is the same as with the debug runtime, except for binary_trees
(40.38 instead of 41.31 million).

The loop benchmarks (medians of 9 runs, 3 for the interpreter; time to run,
without compiling, except that executables include starting the process):

| Benchmark | Interpreter | `--njit` | `--adesh-njit` | Executable `-O2` |
|---|---|---|---|---|
| raw_80m | not run | 63.0 ms | 27.3 ms | 25.6 ms |
| raw_loops | 67.9 ms | 6.6 ms | 2.9 ms | 3.8 ms |
| native_optimization | 24.8 ms | 1.7 ms | 2.0 ms | 3.1 ms |

The JITs compiled these in 2 to 5 ms. The numbers come from a Python port of
`run_benchmarks.ps1`, because PowerShell was not available.

## 1.5 Open work, most useful first

1. Test a release build on Windows and macOS (1.4).
2. Overloads: several functions or methods of one name are a compile error in
   compiled code; the interpreter chooses between methods by their arguments.
3. The differences between engines in `CURRENT_STATE.md`: destructors
   that do not run in some cases.
4. Instances that refer to each other in a circle are never freed unless one
   link is a weak reference (`weak instance`). Test mixed ARC and instance
   observers with overlapping local names. Endless
   recursion can be caught, but in executables only on Linux x86-64: elsewhere
   it still ends the process.
5. Fast arrays and slots are off while other threads run, and for good once the
   async runtime starts. A change here must show that no data race is possible.
6. Cross-shard text operations reuse up to 4 KiB per thread. ARC field stores
   move the incoming value. Array and tuple reads handle negative indices in
   the fast path. Independently owned long strings can still require a copy.
   Short split fields go straight into immediate words when representable.
   Keep the compiler's sequence method list restricted to read-only names
   and check stored callables before falling back to built-ins. Profile
   per-row array allocations and source snapshots in the access report.
   The empty delimiter regression covers both boundary parts and Unicode scalars.
7. AArch64 encodes integer remainders and constant bit operations. RV64
   expands distant conditional edges to an inverted branch over JAL. The
   JAL displacement must still fit. Run `bash scripts/test-foreign-runtime.sh`
   with both GNU cross compilers, Rust target libraries, jq and QEMU user mode.
   The Phase 14 and 15 source suites check normal and fast builds against
   expected output and compare the corpus with x86-64. Stage both GNU runtime
   archives first with `scripts/build-runtime-archives.sh --profile debug`
   and the desired `--targets`. Check for skips and set `ADESH_REQUIRE_FOREIGN_EXEC=1`.
8. `--njit` does not check the range of numbers stored in struct fields with a
   narrow type, and compiled code stores values that are no numbers in narrow
   class fields where the interpreter sometimes raises an error.
9. Linker workers validate batches in input order and place independent output
   sections. Static x86-64 ELF sections with at least 1,024 ordered disjoint
   PC32 relocations can patch fields concurrently. TLS, overlapping writes,
   paired relocations and loader metadata retain their required order.
   Ordinary links read large archive members on demand. Incremental links
   still snapshot every byte to validate the cache. Measure symbol lookup
   and peak memory for the access report before changing resolution.
10. Dictionaries with text keys take about 3.7 times as long as in Rust, and a
   loop such as Collatz 1.7 times, for want of conditional moves. Plain numeric
   arrays can use the compact runtime on Linux x86-64. Keep array view and growth
   names in sync with the header and range passes. Programs using text
   processing and exception handling still need more runtime code.
11. Not planned until a measurement asks for it: SSA form, splitting of live
   ranges, unrolling of short loops, a section for cold code.

---

# Part 2: SOP for changes

## 2.1 Order of priorities

**Correct results, then memory safety, then all platforms, then speed.** Never
trade an earlier one for a later one. In particular, never

- remove or weaken a bounds, overflow or type check to gain speed. A check may
  go only where the compiler proves that it cannot fail, with a test in which it
  would fail and must stay;
- delete, ignore, skip or loosen a test, or raise a limit in 2.4, to get a pass;
- recognise a benchmark in the compiler, or shrink one;
- fall back silently. What is not supported is a compile error that names it;
- report something as working that did not run.

## 2.2 Steps for one change

1. `git status`. Leave work that is not yours alone.
2. Reproduce the problem with the smallest program, on **every engine**. Where
   they differ, `docs/language-reference.md` decides. Ask if it does not say.
3. Write the test and see it fail.
4. Fix the cause, not the symptom. Look for the same mistake in similar code.
5. Run the checks for what you changed (2.3), then the gate (2.4).
6. Try the inputs in 2.6.
7. Update `CURRENT_STATE.md` if a statement in it became false.
8. One commit for each logical change. Report as in 2.7.

Every `unsafe` block has a `// SAFETY:` comment. Never call user code, a
destructor or the allocator of handles while a shard of the handle table is
locked, and never lock two shards.

## 2.3 Which checks to run

Use debug builds (`AGENTS.md`). Run one cargo command at a time, and do not
change sources while tests run.

```bash
cargo build -p adesh-runtime && cargo build --bin adesh   # before anything that runs programs
```

| You changed | Run at least |
|---|---|
| Anything | `cargo fmt --all -- --check`; `cargo clippy -p <crate> --all-targets -- -D warnings` |
| Throwing, catching, unwinding or callbacks | `scripts/check-panic-abort.sh` as well |
| `crates/adesh-codegen` | `cargo test -p adesh-codegen`; differential tests; gate |
| `crates/adesh-runtime` | `cargo test -p adesh-runtime -- --test-threads=1`; `native_ownership_test`; `native_untyped_values_test`; gate |
| `src/backends/native` | `native_correctness_test`; `native_ownership_test`; `native_untyped_values_test`; `backend_parity_test`; gate |
| `src/backends/jit`, `src/backends/common`, interpreter | `native_correctness_test`; `native_integer_semantics_test`; `backend_parity_test` |
| `linker` | `cargo test -p adesh-linker`; `backend_parity_test` |
| Documents only | Nothing; check commands that you mention |

Run an integration test with `cargo test --test <name>`. Before a merge, also:

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --lib
cargo test --test native_phase7_conformance_corpus_test -- --test-threads=1
cargo test --test phase29_ownership_execution --test phase29_ownership_stress --test phase29_class_async_safety -- --test-threads=1
cargo test --test native_phase19_memory_lifetime_test --test native_phase19_runtime_bounds_test
```

The job `native-quality` in `.github/workflows/ci.yml` runs
`native_correctness_test`, `native_ownership_test`, `native_untyped_values_test`,
`backend_parity_test`, `native_integer_semantics_test` and the gate on every pull
request and on pushes to `main`. Run one of them locally to chase a failure of
that job.

Random programs, with seeds nobody used before. Add every seed that finds a
difference to `REGRESSION_SEEDS`:

```bash
ADESH_DIFF_SEEDS=1000..1030 ADESH_LOOP_SEEDS=1000..1012 cargo test --test native_differential_test
ADESH_EXEC_SEEDS=50000..50400 cargo test -p adesh-codegen --test target_execution_test
```

### Release builds

Only when the user asks for one. Then build the runtime first, run the suites
above against `target/release/adesh`, run the gate with it, and add the result
to 1.4 with the date, the platform and every failure. Debug builds cannot
replace this: the first release build failed 107 tests that passed in debug.

## 2.4 Limits

```bash
python3 examples/perf/native_core/run.py --adesh target/debug/adesh --gate
```

The gate builds each program, compares its output with Rust's, counts instructions
and measures time, and exits with 1 if a limit is exceeded. It needs `rustc` and
`valgrind`. The limits are in `GATE` in that file; these are for Linux x86-64:

| Program | Size | Instructions (million) | Most times `rustc -O` |
|---|---|---|---|
| array_fill_sum | 1,000,000 | 24.25 | 1.8 |
| bubble_sort | 2,000 | 18.40 | 1.4 |
| matmul | 100 | 9.40 | 1.4 |
| nbody | 20,000 | 15.28 | 1.8 |
| string_scan | 20,000 | 1.14 | 1.5 |
| struct_update | 2,000,000 | 16.26 | 1.4 |
| calls | 32 | 71.67 | 1.5 |
| binary_trees | 14 | 38.71 | 1.7 |

For a separate C and Rust comparison, run
`python3 examples/perf/native_core/compare.py --adesh target/debug/adesh --levels 0 1 2 3`.
The default is O2. Each language gets the requested numeric level. The
script checks numeric outputs and reports file sizes in bytes and
interleaved median times including startup. C uses the system compiler
with FP contraction disabled. C and Rust strip symbols at O1 and above.
Libraries linked dynamically are outside the file-size count. The
comparison has no effect on the gate.

The count of `calls` went up from 74.62 to 78.26 on 2026-12-27, on purpose: a
function that can call itself compares the stack pointer with a limit (two
instructions for each call that is left), so that endless recursion is an error
and not a crash. `rustc` has no such check. Its time went from about 1.08 to
1.15 times `rustc -O`. Later changes brought the count down to 71.67 with this
check in place.

| Metric | Good | Look into it | Failure |
|---|---|---|---|
| Wrong outputs, crashes, differences between engines | 0 | – | 1 or more, unless listed in `CURRENT_STATE.md` |
| Failed tests, Clippy warnings, formatting | 0 | – | 1 or more |
| Instructions, against the table | up to +1% | +1% to +3% | above +3% |
| Time, against `rustc -O` | up to the ratio in 1.2 | between that and the limit | above the limit |
| Runtime calls in a hot loop over typed arrays or structs | 0 | – | 1 or more (`hot_loops_call_no_runtime_function`) |
| Live values after a test | same as before it | – | any growth |
| Errors from Valgrind | 0 | – | 1 or more |
| Time for an array of 100,000 against 1,000, per element | about the same | 1.5 times | 2 times |

The instruction count is the main number: it hardly changes between runs. Time
has wide limits because machines are shared. If a change is meant to make
something faster and neither number improves, drop it. If the count falls, lower
it in `GATE` and here. Raise a limit only for a needed correctness fix, in a
commit that says why.

## 2.5 How to measure

- Time the **executable**, never the compiler, for at least 10 runs, and give
  the median. The profile of the compiler does not change the code it makes;
  that of the runtime does, so name it.
- Compare builds **next to each other** on the same machine. Do not compare with
  times from another day.
- Compare only with a build whose commit you know. Write that commit down.
- Do nothing else on the machine meanwhile. Repeat a surprising result.
- `ADESH_JIT_CACHE=0` keeps the JITs from using an earlier result.
- `ADESH_OPT_BISECT_LIMIT=N` stops the optimizer after N passes. Halve N to find
  the pass that breaks a program.
- `adesh build --emit-boxing-report` lists where values leave registers.
- JIT and loop benchmarks: `examples/perf/loop_bench/run_benchmarks.ps1`.

## 2.6 Inputs to try

- Indexes -1, 0, the last one, the length, one more, the largest `i64`.
- Integers at the limits of their type, `MIN / -1`, values around 2^53 and 2^62.
- Floats: whole ones (`3.0`), -0.0, NaN, infinity.
- Texts: empty, 1 to 8 bytes, longer, `é`, `日本語`.
- Containers: empty, one element, nested, shared by two variables, changed
  during a loop, `a[i] = a[j]`.
- Errors thrown in a constructor, an argument, a loop, a `defer`, a destructor.
- With and without declared types, before and after a thread was started.
- Every engine: `--backend=interpreter`, `--njit`, `--adesh-njit`, and
  executables at `-O0`, `-O2` and `-O3`. `--njit` (Cranelift) and `--adesh-njit`
  are different compilers: a fix in one is not a fix in the other.

## 2.7 Report

Say what you **ran** and what you only expect. Include:

1. what changed and why, with the main files;
2. the commands and their results, also those that failed or were not run;
3. the output of the gate, before and after;
4. which platforms ran it, and where: here, CI, or not at all;
5. what is still open.

A run that was cancelled or skipped is not a pass. For a red CI job, read the
log and name the cause. "Flaky" is not a cause.

A change is **done** when its test failed before and passes now, the checks in
2.3 pass, the gate passes, all engines agree or the difference is documented,
and the report is written.

### Native optimization profiles

Use `adesh build program.adesh -o app -O2` or
`adesh compile-aot program.adesh app -O2`. Both commands accept
`-O0` through `-O3`, the lowercase aliases `-o0` through `-o3`, and
`--opt O2`. A separate `-o` selects an output file for `build`.
Without a level, `build` defaults to O3 and `compile-aot` to O2.

| Level | Intended use |
| --- | --- |
| O0 | Debugging. Keep user code and symbols while discarding unreachable runtime archive sections. |
| O1 | Basic optimization and section garbage collection. |
| O2 | General optimized builds with safe identical code folding in the native linker. |
| O3 | Speed, including more aggressive optimization and folding. |
| Os, Oz | Prioritize code size. |

Sizes need not decrease with the level. Inlining can increase them. Use
`-g` to retain debug symbols. Explicit stripping takes precedence. The
native linker omits discarded definitions from its resolved symbols and
skips ordinary symbol tables in stripped ELF executables. Dynamic imports
and relocations still use the loader tables. Shared libraries retain exports.

The default Adesh backend emits ADOB for the built-in linker. For external
LLVM linking use `adesh build program.adesh --codegen=cranelift --external-linker -O2 -o app`.
The external toolchain and runtime must support the requested target.

## Release binary compaction

For native Adesh executables, optimized builds compact ELF and Mach-O
symbols unless debug information is requested. Shared libraries keep their
exports. PE images can use loader zero fill for trailing zeros in .data.

After validation, a program consisting solely of one or more single ASCII
literal print or println calls can use a runtime-free executable on Linux
x86-64, AArch64 and RV64 and Windows x64. The payload limit is 4000 bytes
(2047 on RV64). Debug builds requested with `-g`, custom libraries and
programs with other operations use the ordinary pipeline. The small path
writes directly to stdout and returns failure on an output error. Windows
also treats a short write as failure. Linux retries interrupted and partial
writes. Run `cargo test --test compact_output` to check size and execution.
The 5000-byte test applies only to the small fixture on these targets.

### Full runtime measurements

ELF and Mach-O executable links with section GC give each imported function
its own stub. The linker removes unused imports before assigning GOT slots.
An indirect reference through a live GOT relocation keeps its import.
Shared libraries retain their existing export and import policy.

Linux x86-64, debug compiler and runtime, native AOT at O2, compared with
3c12b703. Sizes are bytes. Stdout matched at arguments 10, 12 and 15.

| Program | Before | After |
| --- | ---: | ---: |
| array_fill_sum | 1139120 | 1115656 |
| calls | 962992 | 943888 |
| binary_trees | 1032624 | 1009608 |
| string_scan | 1053104 | 1029640 |

On Linux x86-64, an optimized program that only computes and prints whole
numbers, truth values and literal text, and that neither catches nor cleans up
anything, has no runtime in it. An overflow, a division by zero or too many nested calls end
it with the message and the code 101 that the runtime gives, written by a few lines of C
(`src/backends/native/uncaught.rs`, `native_output.c`). At O2 with the debug
compiler, against e5b4d3a on 2027-01-02, build times as medians of 3:

| Program | Size before | Size after | Build before | Build after |
| --- | ---: | ---: | ---: | ---: |
| a sum of whole numbers | 768696 | 13768 | 963 ms | 120 ms |
| recursion | 625504 | 18392 | | |
| dictionary of texts | 830136 | 829336 | 1002 ms | 828 ms |

The linker also leaves out thread-local variables and personality routines of
archive members that nothing refers to. `integer_programs_leave_out_the_runtime`
checks sizes, messages and codes, and programs that must keep the runtime.

Recheck with `cargo test -p adesh-linker --test link_pipeline_test` and
the native dynamic ELF, unwind and foreign execution suites. These numbers
do not establish Mach-O sizes or verify macOS execution.

## Adjacent array accesses on x86-64

After register allocation, an LEA can produce an index that differs from a
live register by a constant. The encoder can use the original register and
a signed byte displacement for a subsequent load or store. The LEA remains
available to other users. Control-flow joins, landing pads, unknown effects,
overwritten registers and unrepresentable displacements stop reuse. No
bounds check, arithmetic check or conditional store is removed.

On Linux x86-64, the native core bubble sort at size 2,000 produced checksum
19509. With a debug compiler and runtime and AOT at O2, 101 timed runs per
executable in shuffled order after four warmups gave medians of 3.02 ms at
791820f8 and 1.75 ms after the addressing change. The Rust reference took
2.19 ms. Callgrind reported 18.42 million instructions before and after.
This is a timing improvement on one host. Keep the existing gate limits.
The regression is
`adjacent_indexes_use_displacements_only_while_the_source_is_live`.
