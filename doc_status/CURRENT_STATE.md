## Sequence calls and ELF archive stripping

On Linux x86-64 at b353214, the 500,000-row access report at -O2 shrank
from 1,124,712 to 894,872 bytes versus 1ec2356. Median runtime RSS fell
from 18,284 to 17,884 KiB, but compiler RSS rose from 292,296 to 303,084
KiB over three builds. Times varied by level. A million short split fields
took 106 ms versus 158 ms over seven runs (medians). All eight native
core instruction gates passed with unchanged counts at displayed precision.

For an isolated archive with 500,000 discarded debug relocations, median
peak linker RSS fell from 79,092 to 24,564 KiB. All five pairs produced
identical bytes. This synthetic case isolates the savings from validating
fields without storing discarded records.

## Native array loops and linker memory

On Linux x86-64, the compact array ABI selected before optimization had
stopped the array header and range passes from recognizing array access.
Both passes now recognize the compact and full ABI. Growth stays in the
loop. All eight native core gates passed with unchanged thresholds.
The measured instruction counts for fill and sum, bubble sort, matrix
multiplication and N-body fell from 36.28, 55.08, 25.15 and 42.41 million
to 21.07, 18.22, 9.21 and 15.09 million respectively.

At 448fb5e, large archive members are read on demand in non-incremental
links. Compared with 5e14850, median peak build RSS for the access report
at -O2 fell from 426 to 293 MiB. For calls it fell from 223 to 95 MiB.
Three builds per version and configuration produced identical binaries
before the separate array code generation change. Times varied. Native
Windows and macOS execution and release certification remain open.

## Pending after the type and size change

PR #122 landed the narrow integer widths, `typeof`, `sizeof`, and wrapping
casts. The continuation list is
[TYPE_SIZE_AND_LIBRARY_PENDING.md](TYPE_SIZE_AND_LIBRARY_PENDING.md).
Library examples have not been checked on every engine. WASM `try`/`catch`
is refused on the `095caa61` path recorded there. An older section below
still describes an earlier WASM `try`/`catch` behavior. Release
certification remains pending. No release build was run.

## P1 verification on PR #121

Linux debug checks passed seeded backend and native differential tests, dynamic
ELF and TLS/unwind tests, and all nine cross-link tests. The Cranelift AOT
built-in linker now resolves hosted system imports and executes a throw/catch
fixture on Linux. Standalone WASM callback values and equal-arity type
overloads remain explicit compile errors, covered by regression tests. Windows
and both Mac runner results for the new AOT fixture are pending. No release
build was run.

## Engineering handoff at 97acc56f

Start with [the handoff](docs/ENGINEERING_HANDOFF.md) for test evidence,
remaining P0–P2 work and rerun commands. PR #115 is stacked on #114.
The latest changes cover moved catch bindings, local instance replacement,
weak receiver dispatch, negative Unicode indexing and import pruning for
ordinary native executables. Release certification remains open.

## Loops, conditions and links — 2027-01-02

On Linux x86-64 with debug builds, at O2:

- Local variables of a loop keep their own type. A loop over floats whose
  variables take values from each other ran through boxed values before; an
  escape-time fractal went from 2655 ms to 16 ms, where `rustc -O` takes 15 ms.
- A value without static type that is added to a float was read as a number. Its
  result was wrong; it is now computed by the runtime.
- Sums over arrays of 64-bit integers are added four at a time, in chunks that
  start over one by one if a number is large, so an overflow is raised at the
  same element as before.
- `&&`, `||` and `!` in conditions branch directly. Repeated float operations
  are computed once.
- Programs that only compute and print whole numbers, truth values and literal
  text link without the runtime and are 14 to 18 KB, see the guide. Programs
  with arrays, texts, printed floats or `catch` stay at 600 to 830 KB.

Time against `rustc -O`, medians of 11 runs: fractal 1.1, sum of an array 1.1,
sieve 1.2, greatest common divisor 1.2, Collatz 1.7, dictionary of texts 3.7.
Not run: release builds, and source programs on any other platform. `--njit` ends an
overflowing sum with the largest number where the other engines raise an error,
as before.

## Native executable sizes

With the debug compiler, `fn main() { println("Hello, World!"); }` produced
244 bytes on Linux x86-64, 258 on Linux AArch64 and RV64, and 3072 on
Windows x64. Linux execution matched across default, fast, O0 through O3,
Os, Oz, release and strip. Foreign Linux runs used QEMU. Windows imports
and unwind data were inspected on Linux. See `tests/compact_output.rs`.
This optimization covers constant output. The floating-point fixture still
uses the full runtime (1,184,176 bytes with Os on Linux x86-64).

## Mixed weak declarations and WASM host compatibility

On Linux x86-64, `weak w = instance` and an ARC weak declaration can coexist in one function. Reusing local names across functions does not change the tested result. See `weak_declarations_distinguish_instances_from_shared_values`. This covers the interpreter, both JITs and native executables. Strong cycles and user-defined method name conflicts remain open.

The Node loader passes the exported WebAssembly function directly to the JSPI adapter. The five `wasm_syntax_regressions` cases run on Node 24.22.3.

# Native correctness (arrays, integers, optimizer) — 2026-12-27

Source programs were verified in debug builds on Linux x86-64; the table lists the other targets. Out-of-range array access and integer overflow raise an error on the Interpreter, `--njit`, `--adesh-njit` and Native AOT. Runtime errors no longer depend on `catch_unwind`. Constant propagation, the other scalar passes and register allocation follow every branch and register write. Covered by `tests/native_correctness_test.rs`, `tests/native_differential_test.rs` (random programs, interpreter against AOT at `-O0`/`-O2`/`-O3`) and `crates/adesh-codegen/tests/opt_soundness_test.rs`. In executables, arrays of 64-bit integers and doubles are contiguous memory that compiled code indexes and appends to without calls, until the program starts a thread. A struct of numbers and booleans that never leaves its function is one variable per field. Other arrays, structs and classes are still boxed runtime values; element, field and push operations change them in place, without copying the container, and compiled code on Linux x86-64 and Windows x64 releases each value it makes once. Array fill and sum takes time proportional to its length. `tests/native_ownership_test.rs` covers this. Enum values are such values too, and own what they carry. A value without a static type is checked where a variable, argument, result, element or field is declared as a number (`tests/native_untyped_values_test.rs`), and an integer literal above 2^53 becomes a word there. `tests/native_integer_semantics_test.rs` checks the arithmetic of the eight integer types on the interpreter, `--njit`, `--adesh-njit` and AOT at `-O0` and `-O2`.

| Backend | Evidence for this work (debug builds) |
|---|---|
| Linux x86-64 | Source programs run on every engine; 3,000 random Machine IR functions run per test and compared with an evaluator (`crates/adesh-codegen/tests/target_execution_test.rs`) |
| i686, AArch64, RISC-V 64 | The same random functions, run under QEMU user mode; encoding only if QEMU is not installed. No source programs were run locally |
| i8086 | Encoding tests only |
| Windows x64 | Two exception programs under Wine at `-O0`; see the CI job for native execution |
| macOS | CI only |

In executables, arrays of numbers and booleans are stored side by side with the size of their type, and arrays of such arrays (up to four levels) have the addresses of their rows, so elements are read and written without a call; this stops while other threads run and comes back once all of them have been joined. On x86-64, `-O2` and `-O3` inline small functions with any control flow, callees first; functions with landing pads, stack arguments or direct recursion stay calls. On x86-64, both levels follow the ranges of integers and leave out the bounds and overflow checks these prove unneeded. Where the start and end of a loop decide its checks, also for indexes like `row * width + i`, they are asked once in front of it, and a second copy of the loop with every check runs if an answer is no, so an error is raised at the same access. A sum in a loop whose number of rounds is bounded needs no overflow check if it cannot get too large, and an unrolled loop then adds in several registers at once. `--njit` leaves out the overflow checks and comparisons that the ranges of its integers decide, and the Adesh JIT does so at its default level for functions with loops; both test loops at their end. Loops over a range take bounds up to 64 bits in the interpreter, too. The return type of a function literal is checked and used on every engine, except in the blocks of its `match` arms. Division by a constant is a multiplication, loops test their condition at the end, and the optimizer checks its Machine IR after every pass. Machine IR may use the flags of arithmetic on x86 only. AArch64 and RISC-V reject that, and AArch64 rejects overflow conditions, and parity conditions after an integer comparison, with a code generation error. AArch64 and RISC-V encode float arithmetic, comparisons and conversions, and a condition after a float comparison means what it means on x86-64. A function used as a value, and a closure that captures nothing, takes no memory for each use in executables; a closure that is returned or stored is counted like text and arrays and freed with its last owner, and any other with the scope that made it. Damaged object files and archives give an error from `adeshlink`, and `.bss` takes no space in dynamic ELF files. In executables and both JITs a container shares and owns the instances in it, so their destructors run when the last holder is gone; the interpreter runs no destructors for elements. A thrown instance belongs to its `catch`: on every engine its destructor runs at most once and not before the last use, but the JITs and the interpreter do not run it in some cases, which `prompt.md` lists. Enum values keep the type of their payload on every engine. Operators on values without a static type check them, so text or null in arithmetic or a bit operation raises an error in the Adesh JIT and executables as in the interpreter; bit operations keep the width of their type, a shift count outside it is an error, and `NaN` is false in a condition, on every engine. The interpreter, both JITs and executables print a float as the shortest text that reads back as the same number, with `.0` if it is whole (`3.0`), and an integer without a point (`3`). Variables, fields and array elements declared as floats convert an integer stored in them, a number stored in a class field declared as `i8`, `i16`, `i32`, `u8`, `u16` or `u32` has to fit that type, and instances get the default values of inherited fields, on every engine. `--adesh-jit`, `--adesh-njit` and `--adesh-native-jit` select the same engine. The runtime keeps the fields of an object in insertion order: up to 16 fields in one vector, and a larger object in an index map. A `BTreeMap` still lists its keys sorted by name. `adesh build --emit-boxing-report` lists where values leave registers and why. ELF executables export only the symbols that their libraries need; if they link a library outside the C toolchain or use `export_all`, they export all global symbols. Array, set and string methods follow the interpreter, and an unknown method is an error. On every engine `s.len()` and `s.length` count the characters of a string and `len(s)` its bytes. A missing argument has the default value of its parameter, or `null`, and a class without a constructor runs the inherited one, on every engine; `super` is the parent of the class that declares the method. An integer above 2^53 in a bit operation takes the type of the other operand, and integer division is exact, on every engine. In executables a `throw` to a `catch` of the same function branches there after its cleanup, without the unwinder. A `defer` that runs because of an exception may throw and catch others on every engine; one that would leave the function in cleanup aborts an ELF executable with a message, and on Windows any second exception raised through the system during a cleanup still does. In executables, arithmetic on two integers without a static type, and looking at such a value, needs no runtime call. A range bound and the operand of `as` may lack a static type on every engine, and a field may be called `length`, `len` or `capacity`. Sums, differences and products of untyped integers are exact above 2^53 in the interpreter, too, and one that does not fit in 64 bits is an error there. Known gaps: `as` of something that is not a number leaves it unchanged in the interpreter and is an error in compiled code, `--njit` gives a count instead of `null` for `length` of an object or a number in a program without such a field, the interpreter reports an exception that leaves a `defer` and goes on where compiled code passes it to the next `catch`, the declared result type of a function literal is not used when it is compared with the type of a parameter, arithmetic between an array or a range and a number works element by element only in the interpreter, `--njit` raises an error for an untyped integer of 2^62 or more that is passed to a function without parameter types, the Adesh JIT and executables order untyped booleans where the interpreter raises an error, compiled code does not fill in arguments where it cannot tell which function runs (a function value that is not the variable it was declared as, or a method with the name of a built-in one on an object of unknown class), a caught number is an error value in the interpreter and a number in compiled code, `--njit` rejects mutable borrows, compiled code raises an error where the interpreter returns a value that does not match a declared numeric result, compiled code does not check untyped values stored as `bool` or `string` and takes an untyped negative number as a `u64`, `typeof` gives the narrowest type for integers in compiled code, the interpreter rejects some programs that index or measure a borrowed array, the two JITs compare instances by their fields where executables compare identity, and run the destructor of an instance only at the end of the program or not at all if an untyped variable or a loop variable read it out of a container, the JITs lack some string and array methods (they report an error), WebAssembly output prints a whole float without `.0`, the interpreter lets a variable without a declared type change from a float to an integer where compiled code keeps the float, compiled code gives each round of a loop its own variable for closures made in it where the interpreter shares one, a loop over nothing leaves its existing variable alone where the interpreter sets it to `null`, a loop variable of an outer block that has another type than the items is a compile error in executables and the Adesh JIT, reference cycles between instances are never freed unless one of their links is a weak reference, compiled code mishandles methods named `is_alive`, `upgrade`, `strong_count` or `weak_count` that a class declares, and in such a program also those of a weak instance reference, the Adesh JIT does not free an instance that an untyped variable got from a function returning `w.upgrade()`, assigning to a module variable frees the value it held only while the program has one thread and nothing borrows the variable, a parameter whose argument is a module variable follows a later assignment to that variable only in the interpreter, which also undoes an assignment that a method makes to the variable it was called on, compiled code stores `null`, text or a boolean in a class field with a narrow integer type where the interpreter sometimes raises an error, compiled code does not check the range of a number stored in a class field declared `u64`, `i64`, `u128` or `i128`, `--njit` does not check the range of a number stored in a struct field with a narrow type, an async function called by the module without `await` runs only in the interpreter, `spawn` of a call with several arguments is a compile error in compiled code, compiled code lets a function or method change an array held by a `const` where the interpreter does not, passing an array of integers to a parameter of type `[f64]` is a copy in the interpreter only, a method that `extend` adds to a struct changes its receiver only in compiled code, `super(..)` in a class that extends a built-in class such as `Error` is a compile error in compiled code, the Adesh JIT misreads some integers of 2^62 and above that have no static type, `--njit` continues with a larger number where untyped arithmetic overflows and rejects `++` on an element whose index has an effect, on 32-bit targets a function still changes the struct of its caller, and release builds of this work have not been certified. In single-threaded executables without destructors, class instances and structs with up to 48 fields, and enum values, have a fixed layout in reusable slots; others use the handle table. On x86-64, executables hold `None`, and `Some`, `Ok` and `Err` of a small number, a boolean, a character, a text literal or a text of up to four bytes, in one word without memory, unless the program assigns to a field named `value`, `tag` or `__enum` of anything but `this`; a payload declared as a number (`Option<i64>`) is read as one, and it is an error if it is something else. A class field without a declared type is compiled as a float if its default value and everything the program stores in it are floats. On x86-64 they read and write the integers, floats and instances in such fields, create instances and test them for null without a runtime call, except while other threads run. On every engine `weak instance` gives a reference that does not keep a class instance alive: `is_alive()` tells whether it still lives and `upgrade()` gives the instance or `null`. A function that changes a struct argument works on its own copy, and `++` and `--` work on variables, fields and elements of every number type, on every engine. Building a program again gives the same bytes; for a small program `adeshlink` needs about 40% of the instructions it did. `adeshlink` reads each input once, also when a link has to switch to dynamic linking, and parses inputs and archive members on several threads (`--threads <n>`) with the same output for any number of them. Identical code folding compares what the relocations of two functions refer to and their unwind information; the safe mode keeps functions whose address is taken. `adeshlink --incremental` reuses the output of an earlier link of the same inputs and options. Executables compile a generic function once for each set of argument types. On x86-64 local variables are kept in registers unless their address is taken or code after an exception reads them. Strings and characters are ordered by `<`, `<=`, `>` and `>=` on every engine, values that have no order are an error, and arithmetic on a value without static type that is not a number is an error; Endless recursion is an error that can be caught in the interpreter, both JITs and executables for Linux x86-64, also on threads; executables for other targets still end. There, a loop whose usual path calls nothing checks before it starts, not on each access, that a variable still has the same array; each access still checks its index. On x86-64, loops that do the same floating-point operations to every element of arrays do four elements in each round, with the same results, and a value that is loaded for one instruction is read from memory by it. Sums of floats keep their order. Machine IR is still not in SSA form: constant propagation, value numbering and the range analysis follow every definition of a register instead, and no measurement has asked for more.

Explicit casts of typed floats to signed and unsigned integers through 64 bits truncate toward zero and saturate at the destination bounds. NaN maps to zero. The native compiler uses range checks on x86-64, ARM64 and RV64. Cranelift uses saturating conversions. Integer-to-integer casts keep their existing behavior.

Native text searches and splits copy stored string patterns up to 64 bytes into stack storage before borrowing the receiver. This avoids a heap allocation while keeping the one-shard-at-a-time locking rule.

ARM64 and RV64 use separate scalar float and integer argument registers. On Linux under QEMU, isolated source functions called from a separate ABI harness returned 55 for a ten-integer sum and 22 for mixed integer and double arithmetic at all three Adesh optimization settings. These checks exclude linking and executing the complete runtime. The incremental output cache now includes a digest of the running linker, computed once per process.

Time of the programs in `examples/perf/native_core` (larger sizes, `-O2`, median of 25 runs on one shared Linux x86-64 machine, runtime from the debug profile), as a multiple of `rustc -O`. Adesh checks every addition for overflow, `rustc -O` does not.

| Program | Times `rustc -O` |
|---|---|
| array fill and sum | 1.43 |
| bubble sort | 1.05 |
| matrix product | 1.08 |
| n-body | 1.40 |
| string scan | 1.10 |
| struct update | 1.03 |
| calls | 1.16 |
| binary trees | 1.23 |

At `8f0cc1d`, struct update took 3.8 s, binary trees 6.7 s and calls 58 ms, where they take 4, 7 and 12 ms now. String scan printed a wrong result, and the other four did not link at these sizes.

Errors are instances of the class `Error` or a class that extends it, also of the program, on every engine. `catch` gets the thrown value with its fields and class; before, the interpreter gave a record with the message only. A failed `assert` is an exception in executables, where it ended the process before. Calling a class without `new` is a compile error on every engine. Known differences: if two modules of a program have an enum of the same name, `__enum` shows an internal name in compiled code. Raw pointers: `*p` is the first element, `alloc<T>(n)` reserves `n` elements, and printing a pointer shows its address, on every engine.

A container destroys the instances in it when its variable ends, the last one first. Before, the interpreter never ran these destructors, and executables started with the first one. Some cases still differ, most of them in `--njit`: see A2 in `prompt.md`.

Raw memory from `alloc(n)` is `n` bytes on every engine, and each access is checked against the block. Before, `--adesh-njit` wrote words, past the end of the block, and executables lost a store without an error or failed on a load. A function can return a block; before, compiled code freed it when the function returned.

In executables, splitting a text at one character, catching a text of at most eight bytes, `push` and `pop` of an array that is not an array of one type, and reading a field of a dictionary copy less. At `-O2` on Linux x86-64, 20,000 rounds took 71.2 million instructions for `split` of one character (92.3 before), 5.66 million for catching a short text (35.3), 68.9 million for indexing, `push` and `pop` of an untyped array (90.7), and 21.8 million for writing and reading a dictionary (28.4), all at `7c79f5b0` for the earlier numbers. The times fell from 28.5, 7.1, 24.4 and 6.3 ms to 13.6, 2.8, 20.4 and 4.6 ms. Indexing an array of numbers was unchanged. A stored pattern longer than 64 bytes, a longer caught text, writing a dictionary field and indexing an untyped array still copy. Both JITs now preserve the leading and trailing empty parts of `"ab".split("")` like the interpreter and executables. The empty string yields two empty parts.

**Release build (2026-12-27, Linux x86-64 only):** the compiler and the runtime build in the release profile. In the first test against that build, 107 of 372 tests failed: a thrown exception ended the process of an executable, because it passed through a Rust function, which `panic = "abort"` forbids. This is fixed, all 372 tests in 13 suites pass, and the programs above take 0.98 to 1.52 times as long as with `rustc -O`. `scripts/check-panic-abort.sh` tests for this without a release build. Release builds for Windows and macOS have not been tested. Details, benchmarks, limits and the procedure for changes: `docs/NATIVE_QUALITY_GUIDE.md`.

# Phase 29 — Ownership and memory safety (in progress)

Phase 29 has debug validation on Windows x86-64, including 933 passing library tests and direct Interpreter, Native JIT and Native AOT execution. Implemented improvements include definite initialization, explicit MIR drop flags and projection propagation, cleanup order, cooperative task cancellation, shared ownership synchronization, fallible allocation and MEM diagnostics. Backend projection-level execution, full aggregate/constructor parity and full certification remain open. Local and cloud development uses debug builds only. See [Phase 29 certification](docs/phase-29/PHASE29_CERTIFICATION.md) and [implementation report](docs/phase-29/PHASE29_IMPLEMENTATION_REPORT.md).

## Phase 27 (WASM Production Depth) — 2026-12-07

Production-depth follow-on to Phases 24–26: shared-memory encoding (`0x03` limits) under `--features=atomics`; bulk-memory `memory.copy` in WASI `cabi_realloc`/`concat2`; module DCE (stub dead bodies) + tiny leaf inlining; standalone MIR through `adesh-codegen` `OptimizationPipeline` via `-O*`; fail-closed AST auto-vectorization to SIMD128 with scalar remainder; denser async SM frame packing; native Wasmtime HTTP host (`wasi_http_host`) for `env.adesh_http_*` without Node. See `docs/phase-27/PHASE_27_PRODUCTION_DEPTH.md` and `tests/phase27_production_depth_test.rs`.

## Phases 24–26 (WASM Performance, SIMD, Certification) — 2026-12-07

AdeshLang retains its custom WASM compiler/linker. Phase 24 wires real `-O0`…`-Oz` opcode peephole opts, LIFO allocator reuse, and measured size baselines. Phase 25 adds capability-gated SIMD128, bulk-memory, atomics, and tail-call emission plus target-feature profiles. Phase 26 adds independent `adesh wasm` validate/inspect, differential/repro smokes, security gates, and `.github/workflows/wasm-certification.yml`. Binaryen is optional/non-authoritative; Cranelift is not the WASM emitter. See `docs/phase-24/`, `docs/phase-25/`, `docs/phase-26/`, and `docs/phase-24-26/INITIAL_WASM_AUDIT.md`.

# Adesh Native Production Toolchain — Current State

**Phase 23 WASM / WASI Full Platform Integration & Component Interoperability update — 2026-12-04:** Completed Phase 23 across `wasm32-unknown-unknown`, `wasm32-unknown-wasi`, and `wasm32-wasi-preview2`:
- **Dynamic WASM String ABI & WASI CLI/Environment/Filesystem (`src/backends/wasm/wasi.rs`, `encoder.rs`, `compiler.rs`):** Added `concat2` heap string concatenation, fixed `ExprKind::Literal(Value::Str(_))` pointer passing in `gen_expr_i32`, inferred dynamic string locals across `collect_top_locals`/`collect_fn_locals`/`emit_wasm_print_arg`, and implemented conditional `wasi_snapshot_preview1` imports (`args_sizes_get`, `args_get`, `environ_sizes_get`, `environ_get`, `fd_read`, `path_open`, `fd_close`, `fd_seek`, `fd_filestat_get`, `fd_readdir`, `proc_exit`) with capability-safe path traversal protection (`ENOTCAPABLE` `-76`). Verified under `wasmtime` (`tests/phase23_wasi_platform_test.rs` 3/3) and `certify_examples.mjs` (20/20).
- **Standard WASI 0.2.0 WIT & Genuine Two-Component Interop (`src/backends/wasm/wit/wasi/world.wit`, `component.rs`):** Added full WASI 0.2.0 multi-package WIT definitions (`wasi:io`, `wasi:clocks`, `wasi:random`, `wasi:cli`, `wasi:filesystem`, `wasi:sockets`, `wasi:http`, world `adesh-wasi-p2`) and `wrap_core_as_component_with_exports` (`ComponentValKind`, `ComponentExportFunc`). Verified two independently compiled components interoperating inside `wasmtime::component::Linker` (`tests/phase23_component_interop_test.rs` 4/4).
- **Cross-Browser Playwright Certification (`examples/phase-21x-wasm/browser/playwright_cross_browser.mjs`, `host/adesh_browser_net.js`):** Verified Fetch, 256 KiB ReadableStream, `AbortController`, WebSocket text+binary echo, CORS `WASM-NET-E003` (including WebKit `Load failed`/`access control`), JSPI `true`, and compiled `.wasm` execution across **Chromium**, **Firefox**, and **WebKit** (3/3). See `docs/phase-23/PHASE_23_IMPLEMENTATION_REPORT.md` and `docs/phase-23/PHASE_23_TEST_CERTIFICATION.md`.

**Phase 22.2 WASM / WASI / Canonical WIT ABI / Browser Interop update — 2026-12-04:** Completed Phase 22.2 across `wasm32-unknown-unknown`, `wasm32-unknown-wasi`, and `wasm32-wasi-preview2` (commit `2295b9e`):
- **Canonical WIT ABI & WASI Preview 2 Components (`src/backends/wasm/wit_abi.rs`, `component.rs`, `wasi.rs`, `encoder.rs`):** Implemented Canonical ABI `AbiLayout`/`type_layout`, `flatten_type`, `canonical_signature` (`MAX_FLAT_PARAMS=16`, `MAX_FLAT_RESULTS=1`), `WitBundle` package discovery/validation & semver compatibility (`check_version_compatible`), bidirectional AdeshLang ↔ WIT type mapping, `CanonicalMemory`, borrow-checked `ResourceTable`, core `cabi_realloc` + first-fit free-list `__adesh_alloc`/`__adesh_free`, and instantiable Component Model binary emission (`ComponentTypeSection`, `ComponentImportSection` kebab-case, `canon lower`/`canon lift`, `InstanceSection`, `run: func()`). Verified with `wasmtime 36.0.21` `Component::from_binary` and `Linker::instantiate` (`tests/phase22_wit_canonical_abi_test.rs` 5/5, `tests/phase21x_component_test.rs` 1/1).
- **WASI Preview 1/2 System Capabilities & Async State Machines (`src/backends/wasm/async_sm.rs`, `compiler.rs`):** Added conditional `clock_time_get` (`Date.now()` / `__wasi_clock_now_ms`), `random_get` (`__wasi_random_u32`), and `proc_exit` (`__wasi_exit`) imports; fixed `i32.trunc_sat_f64_s` (`0xFC 0x02`) for large `f64` printing; added `FutureState` (`Pending`/`Ready`/`Error`/`Cancelled`) + `FRAME_OFF_FLAGS`, direct `frame_local` polling, automatic coroutine frame `free()` on WASI, runtime string args (`emit_expr_str_ptr_len`), binary WebSocket (`flags=1`), and `http.cancel`.
- **Browser JSPI, Node Worker Pool & Certification (`examples/phase-21x-wasm/`, `tests/phase22_differential_parity_test.rs`, `.github/workflows/ci.yml`):** Added `createBrowserWasmEnv` + `httpRequestStream` + bounded WS queues/backpressure in `adesh_browser_net.js`; verified real compiled `.wasm` binaries in headless Chromium (`playwright_wasm_e2e.mjs` 4/4 `jspi=true`, `playwright_{fetch_get,websocket_echo,cors_denied}.mjs` 3/3); fixed `--noproxy` in `sync_http_worker.mjs`; verified `phase22_differential_parity_test` 5/5, `phase21x_wasm_host_test` 9/9 (incl. `certify_examples.mjs` 17/17 and `failure_injection_test.mjs` 0 leaked handles), `cargo fmt --all -- --check`, and `cargo clippy --lib --bins --tests -- -D warnings`. See `docs/phase-22/PHASE_22_2_FINAL_REPORT.md`.

**Phase 21 unification + ATP/HTTP3 update — 2026-12-02:** Completed Interpreter OOP consolidation onto `adesh_runtime::net::obj_bridge` (`src/runtime/stdlib_src/net_bridge.rs`), HTTP/3 C-ABI (`adesh_h3_*`), and ATP (`crates/adesh-runtime/src/net/atp/`) across Interpreter / NJIT / Cranelift / Tiered / Adaptive / Native AOT with WASM `WASM-NET-E001` refusal. Fixed AOT linker routing (`sendfile`, Mach-O `Authorization*`/iface, Windows schannel/`__GSHandlerCheck`), bumped `curve25519-dalek` ≥ 5.1.0 for `cargo audit`, and added `examples/phase-21-networking/26-atp-loopback/`. Verified: `adesh-runtime` 132 lib + ATP loopback, `native_phase19_stdlib_test` 5/5, `phase21_backend_parity_test` 9/9, Phase 21 examples including ATP. See `docs/phase-21/UNIFICATION_HANDOFF.md`.

**Phase 21 Production Networking & Secure Web Ecosystem update — 2026-11-30:** Completed Phase 21 (Stages 21.0–21.10) end-to-end production asynchronous networking built directly on the Phase 20 native async runtime (`epoll`/`kqueue`/`IOCP`, zero Tokio dependency in compiled executables):
- **Runtime Networking Stack (`crates/adesh-runtime/src/net/`):** **Implemented & Verified on Linux x86-64** (`phase21_foundation_tests` 6/6, `phase21_web_protocols_tests` 10/10, release `phase21_benchmarks_test` 2/2 with 0 leaked sockets across 100 TCP + 100 HTTP + 20 cancelled requests). Includes transport traits & stable `NET-E001`..`E015` errors, async TCP/UDP + socket options, async DNS (`RFC 1035` + bounded `BlockingPool`, TTL cache, single-flight dedup), TLS 1.2/1.3 client & server via `rustls 0.23` + `ring` (strict default cert/hostname verification, SNI, ALPN, custom CA, system trust stores), HTTP/1.1 client/server/streaming/redirects/smuggling hardening/connection pooling, HTTP/2 client & server (HPACK, multiplexed streams, flow control, ALPN `h2` + `h2c`), WebSocket RFC 6455 client & server (`ws://`/`wss://`), lock-free `NetworkDiagnostics` + opt-in tracing, and 121 `ffi_guard`-protected C-ABI exports (`c_abi.rs`).
- **Compiler, Stdlib, Linker & Backends (`crates/adesh-codegen/`, `linker/`, `src/backends/`, `src/runtime/stdlib_src/phase21_net.rs`, `crates/adesh-wasm/`):** **Verified on Linux x86-64 & WASM rejection.** Emitted 121 `adesh_std_*` native ADOB stdlib thunks for `std:net`, `std:net:dns`, `std:crypto:tls`, `std:http`, `std:websocket`, `std:net:diagnostics`; fixed `adeshlink` ELF64 `PT_TLS` alignment (`linker/src/layout.rs`), OS symbol routing (`sendfile` on Linux, `crypt32.dll` on Windows PE, `CoreFoundation`/`Security.framework` on macOS Mach-O), register allocator call-split edge copyback (`crates/adesh-codegen/src/register_alloc/mod.rs`), and Unix multi-page `msync` C-string ABI probing (`64 KiB` in `crates/adesh-runtime/src/lib.rs`). All 26 examples in `examples/phase-21-networking/` (including `26-atp-loopback`) compile and execute cleanly across Interpreter, NJIT, and Standalone Native AOT (`tests/phase21_examples_test.rs`, 26/26; `tests/phase21_backend_parity_test.rs`, 9/9), with structured `WASM-NET-E001` / `WASI-NET-E00x` refusal for OS networking on WASM/WASI. Real Browser Fetch/WebSocket host bridges live under `examples/phase-21x-wasm/` (Phase 21.x); do not treat `crates/adesh-wasm` capability JSON alone as a callable Fetch API. Windows (`windows-pe-gate`) and macOS (`macho-dyld-gate`) CI steps are wired in `.github/workflows/ci.yml` and pending remote runner verification. See `docs/phase-21/PHASE_21_FINAL_REPORT.md`.

**Phase 20 Native Async Runtime, Coroutine Compiler & Concurrency update — 2026-11-29:** Completed Phase 20 (Phases 20.0–20.27) end-to-end native asynchronous runtime, state-machine coroutine compiler, and concurrency infrastructure (zero Tokio dependency in compiled native executables):
- **Async Language Semantics & Type Checking (`src/parsing/async_analysis.rs`, `src/typesystem/type_system/entry.rs`):** **Implemented & Verified.** `async fn` effective `Future<T>` typing, `await`, `spawn`, `defer`-across-`await`, nested `await` ANF hoisting, `for-in`-with-`await` desugaring, and HIR compile-time verifier (`ASYNC-E001`..`E004`) with back-edge-aware loop liveness.
- **Coroutine State-Machine Compiler (`src/backends/native/coroutine.rs`, `src/backends/native/lower.rs`):** **Implemented & Verified.** Liveness-pruned 16-byte-aligned heap coroutine frames (`CoroFrameHeader`, 64 bytes), emitting `<name>` constructor, `__coro_poll_<name>`, `__coro_drop_<name>`, and `main()` (`adesh_async_block_on`); all emitted `MachineFunction`s pass `MachineIRVerifier`.
- **Native Async Runtime (`crates/adesh-runtime/src/async_rt/`):** **Implemented & Verified on Linux x86-64** (`56/56` runtime unit tests + `9/9` stress/security/benchmark tests; macOS `kqueue` & Windows `IOCP` executed on GitHub Actions runners via `macho-dyld-gate` (aarch64 + x86_64) / `windows-pe-gate`, green on `5539780`). Includes `AsyncRuntime` (CurrentThread, SingleThread, MultiThread work-stealing + `BlockingPool`), generation-checked `TaskWaker` + `ThreadParker`, `AsyncCancellationToken` & `AsyncTaskScope`, monotonic `TimerReactor` (`sleep`/`timeout`/`interval`/`Deadline`), cross-platform `IoReactor` (`epoll`/`kqueue`/`IOCP`), `AsyncTcpListener`/`AsyncTcpStream`/`AsyncUdpSocket`, `AsyncFile` (explicitly blocking-pool backed), `bounded`/`unbounded`(capped)/`oneshot`/`broadcast` channels, FIFO-fair cancellation-safe `AsyncMutex`/`AsyncRwLock`/`AsyncSemaphore`/`AsyncNotify`/`AsyncBarrier`/`AsyncOnceCell`, worker-migration-safe `TaskContext` task-local storage, `RuntimeMetrics` + `--async-stats`/`--async-trace` CLI observability, and complete C-ABI (`c_abi.rs`).
- **Native Stdlib, Linker & Backends (`crates/adesh-codegen/src/stdlib_builder.rs`, `src/runtime/stdlib_src/phase20_async.rs`, `src/backends/jit/native/`, `src/backends/wasm/`, `linker/src/elf/`):** **Verified on Linux x86-64, macOS (aarch64 + x86_64), Windows x86_64 (CI), & WASM (`wasmtime`).** Real native ADOB stdlib archives for `std:async`, `std:sync`, `std:channel`, `std:net`; ELF `_start` updated to `SYS_exit_group` across x86_64/AArch64/RISC-V/i686 for clean multithreaded AOT exit; 4-way differential parity (`Interpreter`, `NJIT`, `AOT`, `WASM-WASI/wasmtime`) passing (`tests/phase20_backend_parity_test.rs`, 6/6; `tests/phase20_async_e2e_test.rs`, 12/12); OS-only async features on WASM emit structured `WASM-ASYNC-E001`. See `docs/phase20/PHASE_20_FINAL_CERTIFICATION.md`.

**Phase 19 Runtime Reliability, Unwinding, Memory Safety & Native Stdlib update — 2026-11-28:** Completed Phases 19.0–19.15 stabilization and verification:
- **CFG & Borrow Checker (`src/parsing/cfg_borrow/`):** **Implemented & Verified.** Structural `validate_cfg`, complete `CfgBuilder` (`Throw`/`Defer`/`Match`/`Jump`), RPO monotone worklist fixpoint with conservative `Conflict` poisoning (no arbitrary iteration-limit bypass), dominators/post-dominators/natural loops, `panic_paths` cleanup-edge validation, NLL liveness release (`is_borrow_used_before_redef`), and branch/loop refinement (`is_var_used_before_redef_at_block_entry`) without suppressing genuine UAF/double-free/aliasing errors.
- **Type Safety & Ownership (`src/parsing/hir_type_verify.rs`, `src/backends/native/lower.rs`, `crates/adesh-codegen/`):** **Implemented & Verified.** Strict Typed HIR verification (`verify_hir_module`/`verify_typed_hir_strict`, allowing `null` for `extern` C pointer params), checked layout/ABI arithmetic, enum tag/payload bounds checks (`adesh_rt_enum_check_tag`), tracked allocations for closures/enums/aggregates, CFG-driven LIFO cleanup across all exits (`return`/`break`/`continue`/`throw`/`defer`), and expanded `MachineIRVerifier` enforced across all target backends.
- **Unwinding (`crates/adesh-runtime/src/unwind_abi.rs`, `crates/adesh-codegen/`, `linker/`):**
  - ELF x86-64 two-phase unwinding (`.eh_frame`/`.eh_frame_hdr`/ALSD v1/`adesh_eh_personality`, 3+ frame propagation, rethrow, and `defer`/ARC cleanup during unwind): **Verified on target platform** (Linux x86-64 via `native_phase19_memory_lifetime_test`, 19/19).
  - Windows x64 SEH (`.pdata`/`UNWIND_INFO`/`adesh_win64_seh_handler` + `Send` host-runtime fix): **Implemented & Structurally Verified** on Linux (`native_phase19_win64_seh_test`, 4/4); **Pending target platform verification** on `windows-latest` in `windows-pe-gate` CI.
- **Functional Native Stdlib (`crates/adesh-codegen/src/stdlib_builder.rs`, `crates/adesh-object/src/bundle.rs`, `linker/`):** **Verified on target platform** (Linux x86-64 via `native_phase19_stdlib_test`, 5/5). Compiled target-aware stdlib ADOB archives (`adesh_std_*` modules including `std:io`, `std:string`, `std:collections`, `std:math`, `std:time`, `std:fs`, `std:path`, `std:json`, `std:env`), linked by default with `--no-std` opt-out and `.adbb` bundle roundtrip; unsupported `std:*` modules fail with explicit diagnostics without Tokio/interpreter leakage.
- **Runtime Boundary, Parity, Parser & CLI (`crates/adesh-runtime/src/`, `src/parsing/parser/`, `src/toolchain/cli/args.rs`, `tests/`):** **Verified.** Added pointer provenance (`is_readable_ptr_range`), checked allocation arithmetic, `HANDLE_TAG_MASK` handle tagging, FFI `ffi_guard` (a panic inside the runtime stops the process; program errors use error words and pending exceptions) + poison-tolerant locks + bounded I/O allocations (`MAX_SINGLE_IO_READ`) + stdio FD protection, ALSD bounds caps, `adesh_rt_arc_set` drop-race CAS guard, iterative Pratt parsing + `PResult<T>` boxed errors + `#[inline(never)]` outlining in `Parser` (passes on 2 MiB thread stack at `max_recursion_depth = 64`), WASM `try/catch` stores the thrown value and runs the catch block; an uncaught throw still traps, and fast diagnostic refusal for removed `--bytecode`/`--vm` legacy flags (`tests/day1_regressions.rs`, 6/6).
- **i8086 32-bit legalization fix (`crates/adesh-codegen/src/legalize/mod.rs`, `crates/adesh-codegen/src/targets/i8086/mod.rs`, `linker/src/dos/mod.rs`):** **Verified on target emulator (`dosbox-x`).** Fixed 32-bit pair legalization (`Add`/`Sub` high-word destination preservation + `CompareWithBorrow` borrow flag preservation across `DX:AX`) and DOS `aot_print_u32` / `aot_print_i32`; `i8086_dos_exec_test` passes 4/4 across `.EXE`, `.COM`, `--fast`, and the arithmetic/control-flow conformance matrix.
- **Workspace verification notes:** `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets --all-features -- -D warnings` pass with 0 errors/warnings; `phase19_differential_parity_test` (9/9), `phase19_security_perf_test` (10/10), `native_phase19_memory_lifetime_test` (19/19), `native_phase19_runtime_bounds_test` (3/3), `native_phase19_stdlib_test` (5/5), `native_phase19_win64_seh_test` (4/4), `day1_regressions` (6/6), `static_imports_test` (17/17), and full `cargo test --workspace --no-fail-fast` pass on Linux x86-64. See `docs/phase19/PHASE_19_FINAL_CERTIFICATION.md` for full evidence and target platform status.

**Low-width Milestone 2 update — 2026-11-28:** Added DSP56000 emitted-bytes execution evidence via `Dsp56kVm` (`tests/support/dsp56k_vm.rs`) and resolved codegen bugs uncovered by executing backend-emitted `.LOD` images:
- **Emitted-bytes VM (`Dsp56kVm`):** Parses Motorola `.LOD` `P:/X:/Y:` words and executes the emitted 24-bit/48-bit instruction subset directly from `.LOD` bytes, capturing `X:$FFE0` SCI TX output and failing loudly on unrecognized opcodes (`dsp56000_vm_non_vacuity_and_loud_invalid_opcode`).
- **Representative execution (`dsp56000_codegen_lod_test` 6/6):** Executes 7-arg calls, loops, spills (`1094\n`), recursion, pointer dereferences, globals, signed arithmetic (`-42\n`, `1234\n`, `55\n`), and `X:$FFE0` SCI printing in both default and `--fast` modes.
- **Codegen fixes in `crates/adesh-codegen/src/targets/dsp56000/mod.rs`:** Post-`.rodata`/`.data` relocation symbol registration; AGU `R7` adjustment via `N7` (`emit_adjust_r7`) preserving `A1` across call cleanup and prologue; `Sub` `B1`-staging avoiding `Y1` clobber; `Mul` `REG5_Y0` alias handling; `emit_compute_addr_r4` using `R4/N4/R5` instead of `A1`/`Y1`; and `ParallelMove` negative `StackSlot` offset normalization + `R7` move ordering.
- **Tier & exclusions:** `dsp56000-unknown-unknown` remains **Tier 2 Experimental** (no external third-party `sim56000` simulator or hardware run). Remaining exclusions: `__dsp56k_{div,mod,shl,shr,sar}32` in `linker/src/dsp56k/mod.rs` are stubs (`B1=0`), and `i64`/`u64`, `f32`/`f64`, async, dynamic allocation, and OS runtime features remain refused.
- **Kali WSL i686 rebuild:** With `gcc-i686-linux-gnu`, `simavr`, and `dosbox-x` installed in `kali-linux` and `target/i686-unknown-linux-gnu/debug/libadesh_runtime.a` rebuilt, `native_phase22_i686_exec_test` passes 19/19 and `i686_gcc_interop_test` passes 6/6 under `ADESH_REQUIRE_FOREIGN_EXEC=1` (`ADESH_TEST_WSL_DISTRO=kali-linux`).

**Low-width Milestone 1 update — 2026-11-27:** Hardened 8/16/32-bit backends:
- **AVR ATmega2560 (`avr6`) support:** `atmega2560-unknown-unknown` now uses `AVR_ATMEGA2560_DESC` (256 KiB Flash, 8 KiB SRAM, `address_width_bits: 18`), 3-byte PC incoming stack-arg offset in `crates/adesh-codegen/src/targets/avr/mod.rs`, `AvrDeviceSpec::Atmega2560` (`RAMEND = 0x21FF`, `sram_start = 0x0200`, 57-vector IVT, `EF_AVR_ARCH_AVR6 = 0x06`) in `linker/src/avr/mod.rs`, and Extended Linear Address (`04`) Intel HEX records above 64 KiB. Pinned by `avr_atmega2560_builds_avr6_elf_and_hex_and_executes_in_simavr` and `intel_hex_emits_extended_linear_address_above_64kib` (`simavr` execution pending `simavr` installation).
- **i8086/DOS `i32`/`u32` software legalization:** Implemented `PairLegalizeProfile::i8086()` (`AX:DX` return, stack-passed `arg1` preserving callee-saved `BX`), `AddWithCarry`/`SubWithBorrow`/`CompareWithBorrow` (preserving low-word `ZF` into `DX` across reloads) in `crates/adesh-codegen/src/targets/i8086/mod.rs`, and synthesized `__i8086_{mul,div,mod,shl,shr,sar}32` + `aot_print_{i32,u32}` in `linker/src/dos/mod.rs`. Re-enabled `i32`/`u32` in `I8086_DOS_DESC` and `lower.rs` (`i64`/`u64` and `f32`/`f64` stay refused). Pinned by `sixteen_bit_target_builds_narrow_fixture_and_refuses_wide_integers` (5/5) and `i8086_32bit_legalized_exe_com_and_fast_build_and_execute` (`dosbox-x` execution pending `dosbox-x` installation).
- **i686:** Explicit refusals for `i64`/`u64`, `f32`, dynamic/PIE ELF32, and PE32 remain intact (`phase11_x86_handler_refusal_test` 6/6, `native_phase22_i686_exec_test` 9/19 with `ADESH_TEST_WSL_DISTRO=kali-linux`; 10 tests + `i686_gcc_interop_test` await `gcc-i686-linux-gnu` to rebuild `libadesh_runtime.a`).

**Low-width Milestone 0 audit — 2026-11-27:** Re-audited low-width descriptors, backends, linker paths, tests, and documentation against the current tree:
- **Tests verified locally:** `low_width_conformance_test` (5/5), `low_width_no_silent_fallback_test` (4/4), `low_width_contract_test` (7/7), `dsp56000_codegen_lod_test` (4/4), `phase11_target_tiers_test`, `phase11_x86_handler_refusal_test`.
- **Foreign execution status on this host (`ADESH_REQUIRE_FOREIGN_EXEC=1`):**
  - Default WSL distro is `docker-desktop`; setting `ADESH_TEST_WSL_DISTRO=kali-linux` provides `qemu-i386`, `qemu-riscv32`, `qemu-arm`, `as`, `readelf`, and `timeout`, but `simavr`, `dosbox-x`, and `i686-linux-gnu-gcc` are **not installed** on Windows or Kali WSL.
  - `target/i686-unknown-linux-gnu/debug/libadesh_runtime.a` on disk is from 2026-11-25 and lacks `aot_print_i32_narrow` and `aot_print_f64_narrow`. As a result, `native_phase22_i686_exec_test` ran 9/19 passing and 10 failing on missing runtime symbols, `i686_gcc_interop_test` ran 2/6 passing and 4 failing (3 missing `i686-linux-gnu-gcc`, 1 stale archive), `avr_simavr_exec_test` 1/2 (missing `simavr`), `i8086_dos_exec_test` 1/2 (missing `dosbox-x`), and `low_width_differential_test` 2/6 (stale archive / missing `simavr` / missing `i686-linux-gnu-gcc`).
- **Contradictions reconciled in code/docs:**
  - `I8086_DOS_DESC.supported_data_types` in `crates/adesh-object/src/arch.rs` no longer claims `i32`/`u32` while `lower.rs` refuses 32-bit integers on i8086.
  - `DSP56000_DESC.supported_data_types` now lists `i8`, `u8`, `i16`, `u16`, `i24`, `u24`, `i32`, `u32`, `i48`, `i56-acc`, and `x-ptr`, and its `max_addressable_bytes` comment clarifies 64K 16-bit word addresses per space (192 KiB/space, 576 KiB total).
  - `linker/src/target.rs` and `docs/TOOLCHAIN_CAPABILITIES.md` now accurately describe `thumbv7em-none-eabihf` as return-only (`Nop`/`Return` -> `bx lr`), `i686-pc-windows-gnu` as having an IA-32 backend with PE32 refused (`UnsupportedFormat`), and remove the stale comment claiming i686 uses the x86-64 relocation handler.
  - `tests/low_width_contract_test.rs` comments updated to match active i686 codegen and `Ia32Handler`.
  - `docs/DSP56000_ARCHITECTURE.md` `_START` record updated to `_START <stem> 0000 0000 0000 AdeshLang DSP56000`.
- **Open defects noted for Milestone 1+:** `atmega2560` is accepted as an alias for `Avr` but implementation/UART/I8HEX (64 KiB limit without Extended Linear Address `04` records) are ATmega328P-specific; `Arm` and `RiscV32` still fall back to `GENERIC_EMBEDDED_32_DESC` in `arch.rs`; `low-width-execution` CI job triggers on `pull_request` / `workflow_dispatch` (not `push`).

**Low-width Phase 4 hardening update — 2026-11-27:** audited and hardened the i686 ABI, x87 `f64`, static TLS, ELF32 linker, shared register allocator, and PE32/dynamic-ELF32 capability boundaries:
1. **x87 `f64` hardening:** prevented DCE from eliminating unused `f64`-call `ST(0)` pops (`crates/adesh-codegen/src/opt/dce.rs`), added CFG-level `verify_x87_stack_discipline` (`crates/adesh-codegen/src/targets/i686/x87.rs`) to enforce balanced post-call `ST(0)` consumption and FP return definitions, fixed unsigned integer-to-`f64` (`is_expr_signed_int`), `f64`-to-unsigned (`u32`/`u16`/`u8`), signed `i8`/`i16` cast sign-extension, NaN-safe `float as bool`, and 8-byte split `emit_global_load`/`emit_global_store` for `f64` globals and TLS variables (`src/backends/native/lower.rs`). Pinned by `native_phase22_i686_exec_test` (19/19 under `qemu-i386`), bidirectional `double` interop in `i686_gcc_interop_test` (6/6), and 68-case `f64` formatting/arithmetic fuzzing in `low_width_differential_test` (6/6).
2. **Static single-thread ELF32 TLS & section mapping:** split `.tdata` (`PROGBITS`, `SHF_ALLOC | SHF_WRITE | SHF_TLS`) and `.tbss` (`NOBITS`, `SHF_ALLOC | SHF_WRITE | SHF_TLS`, including `.tbss`-only blocks), mapped `R_386_TLS_LE` (17) in `linker/src/elf/reader.rs`, placed TLS before `.bss` in `linker/src/layout.rs`, scoped Variant II `align_to(memsz, align)` TP span to `Arch::X86` (preserving `x86_64` `__tls_end` behavior), fixed `TLS_PROLOGUE` in `linker/src/elf/i686.rs` to preserve `mmap2` base across `set_thread_area`, fixed pure-`NOBITS` RW `PT_LOAD` (`p_offset = 0`, `p_filesz = 0`), and computed `.shstrtab` index dynamically (`writer32.rs`). Validated with `readelf -h -l -S -s -r` in `i686_elf32_readelf_structural_tls_and_section_audit` and `.tbss`-only/mixed/no-TLS execution tests. Multithreaded TLS remains **unverified** (no `clone`/thread creation path).
3. **64-bit runtime helper marshalling & capability enforcement:** tightened `RuntimeCapabilities::i686_freestanding_native()` (`crates/adesh-object/src/arch.rs`), gated scope tracking on `runtime_capabilities.allocation`, hardened `wide_helper_params`/`marshal_wide_helper_args` with `adesh_native_print_cstr` + length/class assertions, fixed `u32`-range literal inference (`4000000000`) on `X86`, and enforced explicit refusals for `f32`, genuine `i64`/`u64`, dynamic/PIE ELF32, PE32 (`PeWriter` `UnsupportedFormat`), and unsupported runtime helpers (`native_phase22_i686_exec_test`, `phase11_x86_handler_refusal_test`).
4. **Shared register allocator:** seeded `func.vreg_widths` into `spill_widths`, guarded `Move` width propagation by `vreg_class`, and used per-vreg resolved widths for callee-saved preservation slots (`crates/adesh-codegen/src/register_alloc/mod.rs`).

**Low-width Phase 3 update — 2026-11-26:** the M6 conformance work closes four
gaps found by a differential suite. (1) On i686, negative `i16`/`i32`/`int`
values printed as zero-extended unsigned values, because the native lowering
passed 4-byte values to `aot_print_i64`, which reads a 64-bit parameter. Signed
values on 32-bit targets now print through `aot_print_i32_narrow` (C, 32-bit
parameters) and box through `aot_make_i32`; pinned by
`negative_narrow_and_int_values_print_signed` (i686 under `qemu-i386`).
(2) `tests/low_width_differential_test.rs` generates seeded programs, runs them
on i686 (qemu-i386), 8086 (DOSBox-X), and AVR (simavr), and compares each output
with a reference evaluator: 4/4 locally. (3) The `low-width-execution` CI job runs
the conformance, differential, i686, AVR, 8086, and DSP56000 suites with
`ADESH_REQUIRE_FOREIGN_EXEC=1`; it passes in CI (run on `655841f`), so i686, 8086, and AVR are Tier 1. (4) Bare-metal AVR and
DSP56000 are named `avr-unknown-unknown` and `dsp56000-unknown-unknown` in
diagnostics, the same spelling the advertised target list uses.

### Workspace test triage (2026-11-27)

Earlier runs recorded 8 failing integration targets (`lto_promoted_runtime_probe`,
`native_phase3_linux_e2e_test`, `native_phase8_pic_e2e_test`,
`comprehensive_backend_array_tests`, `native_phase11_codegen_loudness_test`,
`njit_native_e2e_suite`, `static_imports_test`, `wasm_standalone_source_test`).
Re-running `cargo test --workspace --no-fail-fast` on the hardened branch passes
all 8 of those integration targets. Note: `adesh-monitor-core`
`ipc::tests::test_concurrent_lease_renewals` can flake under heavy parallel CPU
load (`Missing` vs `Active { pid }`) and passes standalone; `aarch64_scalar_fp_exec`
under `adesh-codegen` requires `aarch64-linux-gnu-as` when `ADESH_REQUIRE_FOREIGN_EXEC=1`.
The earlier fixes are preserved below:

| Test target | Root cause | Fix |
| :--- | :--- | :--- |
| `linker/tests/lto_promoted_runtime_probe.rs` | Needs the cross-built `target/x86_64-pc-windows-msvc/debug/adesh_runtime.lib`, which is not produced locally | Skips loudly when the archive is absent; fails if `ADESH_REQUIRE_FOREIGN_EXEC=1` |
| `tests/native_phase3_linux_e2e_test.rs` | Phase 19 emitted `adesh_rt_scope_enter/exit` in every function, so scalar-only static ELFs pulled in the whole runtime archive (libc and `_Unwind_*` imports) | Native lowering strips the scope bracket from functions that make no runtime call and prunes unused scope imports |
| `tests/native_phase8_pic_e2e_test.rs` | Stale expectation: `RiscV_Call` is an AUIPC+JALR pair, width 8 | Test expectation corrected |
| `tests/comprehensive_backend_array_tests.rs` | `[T; N]` declares a capacity, not a length, but the interpreter padded to N | Array keeps its literal length and declared capacity; `[T; N; raw]` still pads |
| `tests/native_phase11_codegen_loudness_test.rs` | AArch64 now encodes base-register `ldr`/`str`, local-exec TLS and the LL/SC atomic add; the test still listed them as refused | Test lists updated to the forms that are still genuinely unencodable |
| `tests/njit_native_e2e_suite.rs` | `StandardHostSymbolResolver` did not register the Phase 19 scope and tracked-allocation runtime symbols | Symbols registered |
| `tests/static_imports_test.rs` | Native JIT dispatches `value.method()` to `runtime_call_method`, which had no numeric receivers, so `(x).abs()` yielded null | Numeric math methods added to the runtime dispatcher |
| `tests/wasm_standalone_source_test.rs` | The missing-return check also rejected `void` functions | `void` is exempt |



**Low-width Phase 2 update — 2026-11-25:** `i686-unknown-linux-gnu` now
builds real Adesh source through the CLI/internal linker into static non-PIE
ELF32 and executes it under `qemu-i386`. The checked-in
`native_phase22_i686_exec_test` passes 7/7 locally: integer exit status, exact
string output, local arithmetic/loops, parameters/calls, integer operators,
six-argument register pressure in default and `--fast` modes, plus loud refusal
of genuine 64-bit integers. IA-32 relocation decoding now rejects unknown forms
and preserves width-correct implicit addends for x86/x86-64 `SHT_REL`; the i686
runtime archive is non-PIC and uses direct Linux syscalls for its output member.
This proves the static Linux integer/string subset only. (Update 2026-11-27: `native_phase22_i686_exec_test` now passes 19/19 and also covers x87 `f64` edge cases/conversions, `.tbss`-only & mixed static TLS, non-TLS `f64` globals, and 64-bit runtime-helper parameter marshalling; `f32`, genuine `i64`/`u64`, dynamic/PIE ELF32, and PE32 stay refused.) Aggregates,
genuine 64-bit integers, dynamic/PIE, indexed memory, closures/captures, and broader runtime ABI
coverage remain open; see `LOW_WIDTH_ARCHITECTURE_PLAN.md` for the design and CI plan of each. Linux i686 is Tier 1 for the verified subset (CI executes it under qemu-i386); Windows PE32
remains Tier 3.
**Generated:** 2026-10-24 (native codegen + linker audit revision)
**Latest execution update:** 2026-11-22, **Phase 18 source ABI complete** on tip `da2a8f9` (PR #44 CI green: Light, Workspace, `macho-dyld-gate` both Apple arches, `windows-pe-gate`, cargo audit). Source-level `extern "C"` (`puts`) on Linux x86-64 / macOS / Linux AArch64 (qemu) / Windows PE (msvcrt); C variadic `printf` on Linux x86-64; SysV POD aggregates (≤8/`div`, ≤16/`lldiv`, sret/`make_big`, ≤8-byte args/`pair_sum`); `thread_local let` on Linux x86-64 (ELF IE), Linux AArch64 (local-exec under qemu), Windows TEB (`windows-pe-gate`), macOS TLV (`macho-dyld-gate`); `atomic let` + `atomic_fetch_add` on Linux x86-64 + AArch64 qemu. Suites: `native_phase18_source_extern_c_test`, `native_phase18_source_tls_test`, `native_phase18_source_atomic_test`. Next open: Phase 19 unwind + native stdlib (memory-lifetime HIR path already partial — §0.27).

**Previous update:** 2026-11-21, Phase 16 Mach-O **execution-verified** on both Apple arches (`ecda3dd`: Light + `macho-dyld-gate` aarch64/x86_64 green) + Phase 18 slice 0 (`extern "C"` on Linux x86-64) + §0.27 Phase 19 memory-lifetime (partial). Phase 16 host dyld: Phase 13 source suite + TLV counter + `dlopen`/`dlsym` add42 + `codesign --verify` on both `aarch64-apple-darwin` and `x86_64-apple-darwin`. Phase 19 memory lifetime: native HIR lowering emits `adesh_rt_scope_enter`/`adesh_rt_scope_exit`, tracked `alloc`/`free`, ARC `share`/`weak`, loud ownership-bitcast refusal; `tests/native_phase19_memory_lifetime_test.rs`. OS unwind landing pads and native stdlib precompile remain open Phase 19 items.

**Previous update:** 2026-11-20, §0.26: Phase 15 RISC-V 64 native backend completion — register/StackSlot lowering, TLS General Dynamic & GOT relocation engine, memory intrinsics, and full conformance suite execution. Implemented RISC-V 64 register <-> StackSlot moves (`ld`/`sd` for integer, `fld`/`fsd` for FP), frame pointer setup (`sp`/`s0`), callee-saved preservation, and function return value routing (`a0`/`fa0`). Corrected RISC-V relocation type constants in `adesh-linker` (inverting 21/22 per psABI: `R_RISCV_TLS_GOT_HI20=21`, `R_RISCV_TLS_GD_HI20=22`) and implemented General Dynamic TLS GOT lowering (allocating 16-byte `struct tls_index [1, (sym_va - tls_start) - 2048]`), resolving the segfault in Rust std thread-local stdout buffers. Fixed S-type store relocation mask (`0x01FF_F07F` preserving bit 12) and synthesized `environ` and RISC-V memory intrinsics (`memcpy`, `memset`, `memcmp`, `memmove`). Standardized `HirType::Int` lowering to `aot_make_i64`. All 5 conformance fixtures (`arithmetic.adesh`, `branching.adesh`, `loops.adesh`, `functions.adesh`, `arrays.adesh`) compile cleanly and execute byte-exact under `qemu-riscv64` in both default and fast modes (`native_phase15_riscv64_conformance_test`, 6/6 passing). Full differential parity with `x86_64-unknown-linux-gnu` is verified with matching exit statuses and stdout. RV32 disposition confirmed as Option B (explicitly refused at validation/selection).

**Previous update:** 2026-11-19, §0.25: Phase 14 AArch64 backend completion — memory intrinsics, GOT/TLSDESC relocations, and full conformance suite execution. Identified and resolved critical machine-code corruption in synthesized AArch64 memory intrinsics (`memcpy`, `memmove`, `memset`, `memcmp` in `linker/src/intrinsics/mod.rs`), where invalid condition checks (`cbz x0` instead of `cbz x2`) and unindexed memory instructions spun infinitely in QEMU. Implemented `R_AARCH64_ADR_GOT_PAGE` (311), `R_AARCH64_LD64_GOT_LO12_NC` (312), and `R_AARCH64_TLSDESC_*` (562..569) relocations with Local-Exec relaxation and ADOB v3 tags 34..=39 in `adesh-linker`. All 5 Phase 14 fixtures (`arithmetic.adesh`, `branching.adesh`, `loops.adesh`, `functions.adesh`, `arrays.adesh` in `tests/fixtures/phase14_aarch64/`) compile cleanly and execute byte-exact under `qemu-aarch64` in both default and fast modes (`native_phase14_aarch64_conformance_test`, 6/6 passing). Full differential parity with `x86_64-unknown-linux-gnu` is verified with matching exit statuses and stdout.

**Previous update:** 2026-11-17, §0.24: Phase 14 AArch64 conformance
corpus — relocation ABI corrections. Verified the AArch64 relocation type
numbers against `readelf -rW` on the cross-built std object (ARM IHI 0056):
`PREL64`=260 (was wrongly 262), `LD64_GOT_LO12_NC`=312 (was wrongly 286),
`LDST{8,16,32,64,128}_ABS_LO12_NC`=278/284/285/286/299. Mapped the five LDST
load/store page-offset relocations to scaled-imm12 handlers (new
`AArch64LdSt{8,16,32,128}Lo12` kinds + ADOB v3 tags 26–29) instead of the silent
`Absolute64` fallback that overwrote 4-byte instruction slots. This eliminated
the SIGILL in `__aarch64_ldadd8_relax`. Measured under `qemu-aarch64 -L
/usr/aarch64-linux-gnu`: arithmetic/branching/loops execute byte-exact (no
regression). functions/arrays now LINK but hang during dynamic-loader library
init — `LD_DEBUG=reloc,bindings` shows all 175 JUMP_SLOT bindings complete, then
stall at `calling init: /lib/libc.so.6`. The x86-64 build of the same source
runs byte-exact (`21\n60\n`, exit 0) with an identical gnu.hash header, so
symbol/hash emission is not the cause; the remaining hang is tracked as the
GOT/TLSDESC follow-up (ADR_GOT_PAGE=311 / LD64_GOT_LO12_NC=312 / TLSDESC 562–569
still fall back to Absolute64). functions/arrays are NOT yet verified passing.

**Previous update:** 2026-11-17, §0.23: Phase 13 macOS link-and-run gate
(`native_phase13_macho_exec_test`, macOS-only, CI-wired) and a dedicated musl CI
job (`musl-execution`). The TLS suite passes 8/8 locally against the real musl
loader via the opt-in `ADESH_TLS_TEST_MUSL=1` override (dynamic initial-exec exits
47, static local-exec 42); the default glibc path is unchanged (8/8). macOS
execution and musl CI execution await dispatch. (Mach-O / Windows / AArch64
source extern+TLS later completed under Phase 18 — see latest update above.)

**Previous update:** 2026-11-16, §0.22: RISC-V source execution suite
checked in and wired into CI (`native_phase13_riscv64_exec_test`, 3/3 locally).
Hello-world prints byte-exact stdout and a bare integer return exits 42 under
qemu-riscv64; an integer return-register bug (result discarded into x0 instead
of a0) was found and fixed. Stack-slot programs are pinned as loud Phase 15
refusals. CI execution pending the next dispatch run.

**Previous update:** 2026-11-16, §0.21: RISC-V links and runs a source program
(first manual RV64 QEMU measurement; three fixes — call width, calling
convention, PCREL_LO12/HI20 pairing).

**Previous update:** 2026-11-13, §0.20: desktop hardening. The Mach-O
code signature is now inside `__LINKEDIT`, cross-build output names follow the
target, and an explicitly supplied runtime is no longer supplemented by a host
runtime. A real-CLI desktop corpus executes on Windows; macOS execution and
`codesign` acceptance are wired in CI but not run. No tier changes.

**Previous update:** 2026-11-13, §0.19: AArch64 scalar FP32/FP64 arithmetic.

**Previous update:** 2026-11-07 (RISC-V passes codegen — §0.12. A `Move` from a `Symbol` now
encodes as `auipc`/`addi`, `ParallelMove` is expanded before encoding, and `emit_object`
defines the string pool it names, so `riscv64gc-unknown-linux-gnu` hello-world builds stop
at `No runtime archive` instead of `unsupported machine instruction`. The `+4` LO12 addend
that makes the pair correct is proven on **linked image bytes**: 17/17 pairs reconstruct
their symbol exactly across a `0x1080` delta span, 8 of them with `lo12` bit 11 set so
`hi20` rounds up, and an A/B link with the addend removed lands four bytes low. Writing
that test surfaced a silent-corruption bug — `AdobV2::encode`/`decode` downgraded every
RISC-V relocation kind to `Absolute64`, which `adeshlink strip` exercises on real objects;
ids 30–33 now round-trip and unknown kinds refuse with `LNK008`. Linker suite green,
codegen 107, loudness 20, cross-link 9, phase7 RISC-V 5, fmt and clippy clean. Still no
execution: no riscv64 archive on this host, no qemu. Earlier: 2026-11-05 (Mach-O link fix — §0.11. `x86_64-apple-darwin` now links a
source program. The `LNK009` measured on 2026-11-04 was in the compiler, not the writer:
the x86_64 backend materialized a symbol address as `movabs` + `Absolute64` inside
`.text`, and a Mach-O image is always PIE while dyld applies rebase fixups only in
`__DATA`/`__DATA_CONST`, so no source program could link. The backend emits
`lea r64, [rip + disp32]` + `PcRelative32` when the image is Mach-O and keeps `movabs`
for PE and ELF; the linked image is byte-verified (the `lea` resolves onto the program's
own string in `.rodata`, `MH_PIE` set, archive `aot_*` symbols present). Two findings
along the way: the first attempt at this fix could not fire, because
`TargetDescriptor::object_format` names the ADOB *container* and is always `Adob` —
image format now comes from a new `image_format()`; and `LNK009` was unactionable, so
Mach-O rebase records carry the object, section, offset and symbol behind them. Suite is
9/9. Same day, earlier: Phase 12 item 4 — `tests/native_phase12_cross_link_test.rs`
links a hello-world to each of the 8
advertised triples and asserts on the **image bytes** (ELF/PE/Mach-O headers plus the
`aot_*` symbols), not the exit code: 8/8 pass, 4 targets link (three x86-64 archives
and `aarch64-unknown-linux-gnu`), the rest fail loudly for named reasons. Getting
AArch64 to link needed a codegen fix — `emit_object` referenced `__str_<n>` without
defining the string pool, so the link failed `LNK001`; `emit_module_data_sections`
now emits `.rodata`/`.tls`/`.data` as x86_64 always has. Measuring Mach-O found a
codegen defect instead of a packaging gap: `x86_64-apple-darwin` resolved its archive
and failed `LNK009`, because the x86_64 backend baked an absolute symbol address into
`.text`, which no PIE image can carry — first blamed on the writer, closed 2026-11-05
(§0.11). A `cross-link` CI
job stages the `runtime-archives` artifacts at `target/<triple>/debug/` on all three
OSes and runs the suite (neither job dispatched yet). Same day, earlier revision:
Phase 12 items 2
and 3 — `scripts/build-runtime-
archives.sh` builds and stages one runtime archive per triple at the debug
profile, packaging now ships `lib/<triple>/` archives on Unix, Docker and
Windows, `adl repair` and `adl doctor` name the archive that actually exists and
repair builds at the profile the binary searches first,
`.github/workflows/ci.yml` gains a `runtime-archives` job for the Linux and Apple
cross targets (code-complete, not yet dispatched), and the archive story is
written through `TARGET_MATRIX.md`, `ARCHITECTURE_GAPS.md`,
`docs/AOT_COMPILATION.md`, `docs/RELEASE.md` and `docs/cli-guide.md`. Measuring it
removed the last
`adeshlang.*` runtime-archive candidate: on a real host that name is the cdylib's
import library, so a host link resolved "a runtime", linked it, and died on
`undefined reference to aot_print_cstr`. §0.9. Previous revision the same day:
Phase 12 item 1 — runtime archive resolution is
target-scoped: `src/backends/aot/cranelift_impl/linking.rs` searches only
locations that name the requested triple before it consults anything else, the
process-wide memo cache is keyed by triple, and a missing archive is an error
naming the triple, every path searched and the command that builds it; §0.8.
Previous revision: 2026-11-02, Phase 11 tier realignment and truth-in-the-CLI:
`linker/src/target.rs` derives its tiers from CI verification, both `adesh
target list` and `adeshlink targets` render that one table, RV32 is refused at
backend selection and at entry-stub synthesis, the Windows JIT suite escapes
import paths and is named in CI — §0.5, §0.7. Earlier: 2026-11-01,
Phase 11 silent-fallback gate — AArch64 and RISC-V codegen both fail loudly
instead of emitting `NOP` placeholders or placeholder registers and condition
codes (§0, §0.5, §2.4); 2026-10-31, §0.6 workspace format & lint gate)
**Toolchain Version:** 0.3.0
**Target:** Production-Grade Self-Contained Native Toolchain
**Companion per-target document:** `TARGET_MATRIX.md` (same audit date) — the two
files must agree; any contradiction between them is a bug in the documentation.

---

## 0. Honest Status Summary

| Area | Verified Status |
| :--- | :--- |
| ADOB object format (v3) | **Implemented** — real binary spec, symmetric writer/reader, strict validator (enforced on write), round-trip tests. v3 adds an explicit per-section size field (v2 derived size from data length, silently dropping `.tbss`/`.bss` zero-fill tails) and distinguishes the TLS section kinds; the reader accepts both v2 and v3 and routes ADOB by version before any other format probe. |
| Native linker engine | **Implemented, actively maturing** — parse → GC → ICF → resolve → layout → relocate; indexed GNU/COFF archives use lazy member resolution with fallback scanning. |
| Windows PE generation | **Significantly implemented** — real PE32+ with imports/IAT/TLS/base-reloc/ASLR; tests execute produced binaries, including a real `msvcrt!puts` import. |
| x86-64 native codegen | **Substantial for its tested subset** — integer GPR operations, scalar SSE2 encodings, XMM allocation, branches/calls, stack arguments, parallel moves, Win64 shadow space, full-width locked atomics, and Win64 TLS access sequences. Vector calling-convention support remains incomplete. |
| AArch64 codegen | **Implemented subset, execution-verified across full Phase 14 corpus under QEMU; CI pending (Tier 2)** — integer/source cases execute in default and fast modes (§0.16). S/D/Q transfers cover unaligned slots, V31 and large frames (§0.17). Scalar/vector pressure fixtures, full-width copies/spills, v4f32 add/sub/mul and vector call preservation execute (§0.18). Scalar add/sub/mul/div now honor FP32/FP64 widths, with GNU-oracle results/exception checks and FP32 spills (§0.19). Synthesized memory intrinsics (`memcpy`, `memmove`, `memset`, `memcmp`) corrected to AAPCS64 block-copy/fill machine code (§0.25). GOT (`ADR_GOT_PAGE`/`LD64_GOT_LO12_NC`) and TLSDESC Local-Exec relaxation implemented. Full Phase 14 corpus (arithmetic, branching, loops, functions, arrays) passes byte-exact under QEMU with differential x86-64 parity (`native_phase14_aarch64_conformance_test`, 6/6). Unsupported forms fail loudly. FP negation/comparisons/conversions, complete FP/SIMD ABI validation and broader source conformance remain open. |
| RISC-V codegen | **Implemented backend, execution-verified across full Phase 15 corpus under QEMU (Tier 1 parity)** — RV64GC (LP64D), scalar FP, atomics, vector encodings, and RVC alignment; unsupported instruction variants fail loudly. Integer and FP register <-> StackSlot moves (`ld`/`sd`, `fld`/`fsd`), frame setup (`sp`/`s0`), callee-saved preservation, and function return routing (`a0`/`fa0`) are fully implemented. PCREL_HI20/PCREL_LO12 pairs, GOT sequences, and TLS General Dynamic relocations (`R_RISCV_TLS_GD_HI20=22`) with 16-byte `struct tls_index` GOT lowering operate correctly without crash or miscompile. Native memory intrinsics (`memcpy`, `memmove`, `memset`, `memcmp`, `fabs`, `fabsf`) and `environ` synthesis are wired. Full Phase 15 corpus (arithmetic, branching, loops, functions, arrays) passes byte-exact under `qemu-riscv64` with differential x86-64 parity (`native_phase15_riscv64_conformance_test`, 6/6; `native_phase13_riscv64_exec_test`, 4/4). RV32 is explicitly refused (Option B). |
| ELF generation | **Static and dynamic x86-64 executables execution-tested; TLS execution-verified** — AOT executables dynamically import libc and libgcc (`libc.so.6`, `libgcc_s.so.1`). ELF dynamic links emit PLT/JUMP_SLOT imports, local GOTPCREL slots, and COPY relocations for supported imported data objects such as `environ`; fixed-base `ET_EXEC` does not emit PIE-only `RELATIVE` relocations. Locally defined general-/local-dynamic TLS sequences are relaxed to initial-/local-exec forms; unsupported shapes remain loud errors. A glibc-target AOT print repro was linked and executed in Ubuntu 24.04. **Shared-library loading is execution-verified**: `tests/native_phase8_dynamic_elf_test.rs` builds `libadd42.so` (`ET_DYN` + `DT_SONAME` + exported dynsym) and drives it from a PIE caller through `dlopen`/`dlsym` with an asserted result. Static `ET_EXEC` with native Linux `_start` synthesis (argc/argv/envp + `exit` syscall 60) runs on Linux CI and WSL with asserted exit codes. TLS: merged `.tls` block (initialized sections first, zero-fill after), `PT_TLS`, `.tdata` (PROGBITS) / `.tbss` (NOBITS) section-header split, static local-exec relocation (`%fs:(off − memsz)`), and dynamic initial-exec (GOT slot + `R_X86_64_TPOFF64` resolved by the real loader) — **executed against a real musl `ld.so` in WSL with asserted exit codes** (`tests/native_phase8_tls_ehframe_test.rs`). `.eh_frame`/`.eh_frame_hdr` synthesis with `PT_GNU_EH_FRAME` (see DWARF row). |
| Mach-O generation | **Artifact emission, libSystem routing, and dyld binding structure implemented; a real source program links; execution pending** — emits 64-bit Mach-O executables and dylibs with `LC_LOAD_DYLIB`, `LC_SYMTAB`, partitioned `LC_DYSYMTAB`, and `LC_DYLD_INFO_ONLY` (bind/rebase opcode streams and an exports trie), an indirect symbol table, and synthesized `__stubs`/`__got`/lazy-pointer/helper sections forming a full call → stub → lazy-pointer → binder chain — all **verified by independent parse-back decoders** (`linker/tests/macho_dyld_binding_test.rs`). Both x86-64 and AArch64 images are supported; relocations include x86-64 SIGNED/BRANCH/GOT/TLV and ARM64 BRANCH26/PAGE21/PAGEOFF12/TLVP/ADDEND. TLS is emitted as `__thread_data`/`__thread_bss` plus a `__thread_vars` TLV descriptor table bound through `__tlv_bootstrap`. Chained fixups are not emitted. No macOS execution test exists yet: dyld execution verification is pending, covered structurally on the macOS CI runner which runs the conformance suite on the only host where Mach-O is native. **Measuring a real source link on top of that (2026-11-04) found a blocker the structural tests could not see, and it is closed (2026-11-05, §0.11):** `adesh build --target x86_64-apple-darwin --emit=exe` used to fail `error[LNK009]: cannot rebase address 0x100001006`, because the x86_64 backend materialized a symbol address as `movabs` + `Absolute64` inside `.text` while a Mach-O image is always PIE and dyld rebases only `__DATA`/`__DATA_CONST` (`__TEXT` is `r-x` with `maxprot r-x`). The backend now emits `lea r64, [rip + disp32]` + `PcRelative32` for a Mach-O image and keeps `movabs` for PE/ELF, and the triple links a source program: 17,178 bytes, `MH_MAGIC_64`, `cputype` `0x01000007`, `MH_EXECUTE` with `MH_PIE`, the archive's `aot_*` runtime, `_write`/`__exit` bound through `__got`. The linker's own refusal was correct and stays — accepting an absolute in `__TEXT` would have produced an image that dies at launch. `aarch64-apple-darwin` still does not reach the link: no job has built its archive, and it cannot hit this defect because the AArch64 backend emits no `Absolute64` relocation. |
| WASM | **Compiler emits WASI Preview 1 for `-wasi` triples; linker links multi-object programs; both executed on two engines in CI** — for `adesh build --target wasm32-*-wasi` the compiler backend imports exactly one host function, `wasi_snapshot_preview1.fd_write`, and emits its own write/alloc/print adapters, a mutable `__heap` global, and on-demand `memory.grow`, so the module runs on a bare WASI host (`tests/wasm_wasi_compiler_test.rs` drives the real CLI and asserts stdout under wasmtime). Non-WASI wasm targets (`--emit=wasm`, `wasm32-unknown-unknown`) keep the `env.*` imports (`print_f64`, `print_str`, `alloc`, `concat2`, `file_write_str`) served by a generated Node loader. The linker's WASM writer emits type/import/function/table/memory/global/export/element/data-count/code/data sections from a link plan built out of the parsed objects, applies function/global/data/table-index/table-number/type-index `R_WASM_*` relocations in place, resolves calls and data references that another input defines (dropping the phantom import and binding to the definition), rejects two strong definitions of one name and a signature disagreement loudly, defines the one `funcref` table and fills it from the inputs' element segments with slot 0 reserved for a null trap (so `call_indirect` links), parses object export sections (including `export_name` renames), and exports the entry instead of emitting a start section. `linker/tests/wasm_hello_world_test.rs`, `linker/tests/wasm_cross_object_test.rs`, `linker/tests/wasm_pure_module_test.rs`, `linker/tests/wasm_table_test.rs` and `tests/wasm_wasmtime_execution_test.rs` link real clang objects one and two at a time and execute the results with asserted output on **two engines** — V8 through Node and Cranelift through the workspace's `wasmtime` 36 dependency (which supplies its own `wasi_snapshot_preview1.fd_write` host, because wasmtime 33+ dropped WASI preview1, so no runner-installed CLI could). A two-object program whose calls stay inside the link produces a module with an **empty import section** that both engines instantiate with no host at all. The ubuntu CI job runs the nine WASM linker suites, the wasmtime execution suite, and the compiler's WASI suite. Defined tables/globals and non-MVP element segments remain loud errors. `wasm32-wasi`/`wasm32-none` are `Tier1Supported` — CI builds and runs their linked
modules on two engines with asserted output, which is exactly what the tier
now means (the linker still supplies no WASI runtime of its own; the host
provides `fd_write`). Executable builds never go through the linker — see the WASM executable-path note below. |
| Static libraries | **Implemented** — Target-aware GNU/COFF indexed archives resolve members lazily without host triple leakage; archives without a usable index fall back to scanning. The archive writer emits a real GNU `/` symbol index (big-endian offsets + string pool) and the reader consumes it directly. Thin archives are not supported. |
| Shared libraries | **Artifact emission for all three formats; ELF and Win64 PE loading execution-verified locally** — `--shared` produces PE DLLs (with export tables), ELF `.so` (`ET_DYN` + `DT_SONAME` + exported dynsym + synthesized `.got`/`.dynamic`), and Mach-O `.dylib` (`MH_DYLIB` + export trie + dyld bind info). ELF `.so` is loaded with `dlopen`, resolved with `dlsym`, and called in `tests/native_phase8_dynamic_elf_test.rs`. Win64 PE DLL loading, export calls, rebasing and initialization execute in `linker/tests/phase13_pe_dll_test.rs` (local Windows pass; CI pending). Mach-O `.dylib` loading is emission-tested only. |
| TLS generation | **Implemented for Win64 (codegen) and ELF (linker), both execution-verified at their level** — Win64: PE TLS directory/`_tls_index` synthesis plus real thread-pointer access sequences (`gs:[0x58]` + SECREL relocations), execution-tested via MachineIR (`tests/native_phase2_abi_tls_test.rs`). ELF: `PT_TLS` with `.tdata`/`.tbss` split; static local-exec (`%fs:(off − memsz)`, verified by executing a binary that sets the thread pointer via `arch_prctl(ARCH_SET_FS)` and reads/updates its counter through `%fs`) and dynamic initial-exec (GOT slot + `R_X86_64_TPOFF64`, verified against a real musl `ld.so` in WSL) — `tests/native_phase8_tls_ehframe_test.rs`. General-dynamic is rejected loudly. Mach-O emits TLV sections (`__thread_data`/`__thread_bss` plus `__thread_vars` descriptors) but has no execution test. No Adesh source syntax emits TLS accesses yet — the executed tests drive the linker with hand-built ADOB objects. |
| Native JIT (`--jit-native` / `--njit`) | **Functional for the tested subset; imports handled by the shared static pre-link** — raw-pointer and array-indexing semantics now match the interpreter. Static imports are resolved and tree-shaken before codegen by the same path used by AOT/WASM (`src/cli/import_linking.rs`, `tests/static_imports_test.rs`); a module import that still reaches the native JIT compiler errors loudly (`"import of module '…' is not supported by --jit-native"` in `src/backends/jit/native/compiler.rs`). Conformance is asserted by `tests/native_phase8_jit_native_conformance_test.rs`, which is **10/10 on Windows and named in the Windows CI job since 2026-11-02** — three tests used to embed an unescaped Windows path in generated Adesh source (OS error 123); interpolated paths now go through `adesh_string_body`, which escapes `\` and `"`. |
| Full ABI aggregates/variadic | **Implemented at the codegen/FFI level** — shared SysV eightbyte + Win64 by-value classifier, sret for large aggregates, struct-by-value (1/2/4/8-byte) in registers and on the stack, Win64 shadow spill and SysV register-save-area/`va_list` variadic helpers; execution-tested via MachineIR/FFI suites. Reachability from source is split by backend: `extern "C"`/`extern` blocks **do parse** (`src/parsing/parser/extern_ffi.rs`, `TokenKind` for `extern` in `src/parsing/lexer.rs`) and **the interpreter binds them through libffi** (`StmtKind::ExternFunction` / `StmtKind::ExternBlock` in `src/execution/runtime_core/interpreter_core.rs` via `register_extern_function` + `wrap_foreign_function`), but HIR lowering discards those declarations (`src/parsing/hir_lower.rs`, the arm that lowers `ExternFunction`/`ExternBlock` to an empty block), so the native-JIT and AOT paths never see them. Variadic functions and aggregate value types remain unreachable from Adesh source syntax in every backend. |
| DWARF / CodeView / SEH / eh_frame | **Implemented; ELF x86-64 Verified on target platform; Win64 SEH pending Windows CI** — Windows SEH `.pdata`/`.xdata` `UNWIND_INFO` (`adesh_win64_seh_handler`) is implemented and structurally verified on Linux (`native_phase19_win64_seh_test`, 4/4) with real execution wired in `windows-pe-gate`; DWARF 5 `.debug_line` state machine program and compilation unit headers implemented; ELF `.eh_frame`/`.eh_frame_hdr` + ALSD v1 + `adesh_eh_personality` two-phase unwinding (3+ frames, rethrow, `defer`/ARC cleanup) is **Verified on Linux x86-64** (`native_phase19_memory_lifetime_test`, 19/19). |
| Link-time optimization (`--lto`) | **Implemented at two levels** — the CLI routes native emission through `CompilerDriver` with `enable_lto`, where `LtoEngine` performs global dead-function elimination and inlining over the module set (the CLI currently passes a single module, so cross-module inlining has nothing to act on); the linker then applies section GC, ICF (`IcfMode::All`), and symbol stripping. |
| Build time & binary size | **Optimized** — standalone C runtime print/abort; Windows PE hello-world reduced to 4,096 bytes (string) and 5,120 bytes (numeric), well below <40 KB target; `-Os`/`-Oz` flags implemented; Criterion benchmark harness across 10-10K LOC. |
| Async runtime | **Not implemented** — the runtime crate has no executor/waker/reactor; the HTTP stdlib uses Tokio. The native runtime does have a reusable worker pool for parallel iteration. |
| GPU / NPU / TPU codegen | **Scaffolding** — kernel "compilation" re-embeds source text; container writers require externally produced ISA; the MLIR GPU path shells out to external `mlir-opt`/`llc`; no kernel-launch runtime. |
| Quantum pipeline | **Not end-to-end** — real circuit IR, QASM 3.0 export, decomposer, and state-vector simulator, but no language-level `qubit` construct, mock measurement, and no hardware backend. |

## 0.1 Changes in This Revision (2026-10-02)

Native x86-64 codegen correctness fixes (previously silent miscompiles, now correct or loud):

- **Forward branches no longer miscompile.** Branches used to resolve forward
  targets with `unwrap_or(0)` in a single pass; they now emit placeholder
  displacements patched by a fixup pass, with unknown targets turned into
  PC-relative relocations (e.g. `__stack_chk_fail`).
- **Calls are now linked.** `call rel32` used to emit a `0` placeholder with a
  never-populated relocation vector. Calls to symbols now emit real
  `RelocationKind::PcRelative32` relocations (addend `-4`) that the linker
  resolves against definitions or import thunks; `mov reg, imm64` symbol
  materialization emits `Absolute64` relocations (string literals).
- **Arguments beyond the register file are passed on the stack**, with the
  Win64 32-byte shadow space and 16-byte alignment; the callee loads incoming
  stack parameters from `[rbp + 16 + shadow + 8k]`. Previously they were
  silently dropped.
- **Callee-saved registers (RBX, R12–R15, RSI, RDI per convention) are now
  saved/restored** in a dedicated frame area below locals and spills.
- **Register allocator spill slots no longer collide with locals** (they used
  to start at `[rbp-8]`, overlapping lowered locals at `[rbp-16]`). Allocation
  now prefers callee-saved registers so values that live across calls survive.
- **Instruction coverage extended**: Load/Store (incl. memory forms with SIB),
  Shl/Shr/Sar, Test, Push/Pop (register, stack-slot, and immediate), Neg/Not
  on stack slots, Compare/Test with stack-slot operands, Mul/Div/Mod with
  immediate and stack operands, FloatImmediate bit materialization.
- **Unsupported instructions now fail loudly** with structured
  `CodegenError`s instead of silently emitting nothing (Vector, Atomic,
  Custom, and unknown operand combinations).
- **Encoder fixes**: `SETcc` to byte registers 4–7 (SPL/BPL/SIL/DIL) required a
  bare `REX 0x40` that was dropped, and `SETcc` results are now zero-extended
  with `MOVZX` so the full register holds 0/1.
- **Scratch registers reserved**: RAX (div/return), R10, R11 are no longer
  allocatable, eliminating clobber hazards in spill and shift sequences.
- **`--shared` now fails loudly** in `adeshlink` instead of silently emitting
  a static executable (matching the existing `--lto` behavior).
  *(Superseded by the 2026-10-05 revision: `--shared` now emits PE DLL /
  ELF `.so` / Mach-O `.dylib` artifacts — structure-tested only, see §0.)*
- **`AdobWriter::write` now validates** the object before encoding
  (alignments, duplicates, symbol bounds, dangling relocations).
- **New end-to-end test** (`tests/native_x86_64_e2e_test.rs`): Machine IR →
  native codegen → validated ADOB → native PE link → execute, asserting the
  computed exit value. It exercises cross-function call relocations, forward
  branch fixups, `[rsp+disp]` stack-argument stores, and shadow-space-aware
  callee loads.

The x86-64 backend now resolves parallel argument moves, including register
cycles and register/stack combinations. Full aggregate, sret, variadic, and
floating-point argument classification remain outside the implemented ABI
subset. *(Superseded in part: scalar FP argument/return registers, sret, and
struct-by-value were added later and are execution-tested at the
MachineIR/FFI level; vector classification and source-level reachability are
still missing. See §0 and §2.4.)*

## 0.2 Audit Follow-up

- Native lowering fixes cover operand-valued `&&`/`||`, float annotation and
  result boxing, active-catch throw routing, defer emission across alternate
  exits, string-handle-safe concatenation, and in-place array/object mutation.
- Runtime fixes cover tracked-allocation bookkeeping and nested scope tokens,
  allocator alignment/overflow/duplicate-free cases, ARC weak-reference
  behavior, selected FFI panic guards, raw-word/pointer separation, checked
  FFI slice counts, and a reusable worker pool with panic containment. The
  tracked-scope ABI is **emitted by native lowering** (2026-11-21): user
  `Alloc`/`Free` call `adesh_rt_alloc_tracked`/`adesh_rt_free_tracked` with
  matching `adesh_rt_scope_enter`/`adesh_rt_scope_exit` frames. Closures and
  the enum cells of targets with 32-bit words still use untracked `aot_alloc`.
- Indexed archive resolution and linker output have targeted tests for archive
  extraction, PE, ELF, and Mach-O pipelines. COFF import objects are excluded
  from ordinary archive-member lookup so Windows system imports are not
  mistaken for object files.
- Windows debug-build measurement (2026-10-02; no Cargo release build):
  `adesh build --fast` produces a `print("hello")` executable of 127,488
  bytes, both with the linker's default stripping and `--strip`. A MinGW
  Clang `-Os -s` C executable is 22,016 bytes. The native output is much
  smaller than the earlier ~363 KB probe, but is still about 5.8× the C
  baseline.
- On this machine, three `adesh --help` process launches took 0.96–1.09 s;
  three warm `adesh build --fast` invocations took 2.23–2.33 s end-to-end,
  with the CLI reporting 1.21–1.26 s for the build itself. An earlier cold
  build took 10.6 s wall time while the CLI reported 1.69 s internally.
  These are Windows debug-build observations, not release performance
  claims; the cold-build outlier needs repeated profiling.

## 0.3 Phase 0 Truth Reset (2026-10-05)

Per `IMPLEMENTATION_PLAN.md` Phase 0, this file is now the canonical status
document for the toolchain. `TARGET_MATRIX.md`, `ARCHITECTURE_GAPS.md`,
`TOOLCHAIN_CAPABILITIES.md`, `ABI_MATRIX.md`, `linker/docs/abi_v1.md`, and
the docs-website compiler pages must agree with it; any status claim
elsewhere that contradicts this file is stale.

Changes in this revision:

- Corrected the internal contradiction on `--shared` and `--lto` between
  §0 and §2.3 (the working tree implements shared-object emission for
  PE/ELF/Mach-O and maps `--lto` to GC + ICF + stripping).
- Corrected Mach-O status: artifact emission exists, but no dyld
  info/chained fixups/exports trie/indirect symbol table means nothing with
  an external call can run; there is no macOS execution test.
  *(Superseded 2026-10-24: dyld info, exports trie, and the indirect symbol
  table are now emitted and parse-back verified; execution is still
  unverified. See §0.5.)*
- Corrected the x86-64 calling-convention row: scalar FP argument/return
  registers are implemented (Win64 XMM0-3, SysV XMM0-7); aggregate
  classification, sret, vector classification, and variadics are not.
  *(Superseded in part: aggregate/sret/variadic support was added at the
  codegen/FFI level and is execution-tested, but is still not reachable from
  Adesh source syntax, and vector classification remains missing. See §0.)*
- Every native e2e test that links and executes a produced **Windows PE**
  binary is gated `#[cfg(all(target_os = "windows", target_arch = "x86_64"))]`,
  so Ubuntu's `cargo test --tests` compiles them out instead of attempting to
  run Windows PEs; all phase 8 suites were added to the Windows CI step
  list (`.github/workflows/ci.yml`). The Linux ELF execution suites run
  natively on Linux CI and through WSL on Windows.
- Deleted the orphaned duplicate HIR at `src/ir/hir/` (never compiled;
  `crate::ir::hir` resolves to `crate::parsing::hir` via re-export).
- `adeshlink`'s `--lto` help text now describes what the flag does.

### Documentation Policy

Every capability claim in this repository must be verifiable. A capability
is "implemented" only when a produced artifact is executed and its behavior
asserted by a test that runs in CI. Emitting bytes without running them is
"emission", not "support". No document may claim a capability that no
execution test verifies. When behavior changes, update this file in the
same change set.

## 0.4 Phase 8 Revision (2026-10-11)

Execution-verified changes in this revision:

- **Linux AOT dynamic linking now covers the bundled Rust standard library.**
  ELF AOT executables link against the target platform loader/libc instead of
  attempting an incomplete static link. The linker classifies the libc symbols
  referenced by bundled Rust std CGUs, emits COPY relocations for imported
  data objects, and uses real GOT slots for local GOTPCREL references. COPY
  slots are preserved by section GC; PIE/shared images alone receive
  `R_X86_64_RELATIVE` relocations for local GOT addresses. Locally defined
  x86-64 GD/LD TLS sequences are relaxed to IE/LE forms. The end-to-end
  glibc-target print repro linked and executed in Ubuntu 24.04; the linker
  regression test checks local GOT-slot contents, displacement, and PIE
  rebasing metadata.
- **ELF TLS is implemented and executed.** Static local-exec (the binary
  itself installs the thread pointer via `arch_prctl(ARCH_SET_FS, block
  end)` and accesses variables at `%fs:(off − memsz)`) executes and exits
  with the expected counter value; dynamic initial-exec runs against the
  real musl `ld.so` in WSL, which processes `PT_TLS`, installs the thread
  pointer, and applies the `R_X86_64_TPOFF64` relocation on the GOT slot
  (`tests/native_phase8_tls_ehframe_test.rs`, 8/8). Two real bugs were
  fixed by these tests: the TLS contribution order (a purely lexical sort
  placed `.tbss` before `.tdata`, materializing the zero-fill as file
  bytes ahead of the image so `PT_TLS` `p_filesz` covered 24 bytes instead
  of the 8 initialized ones — initialized sections now come first, matching
  GNU ld), and the test probe itself (`ARCH_SET_FS` is `0x1002`; `0x1001`
  is `ARCH_SET_GS`, which set `%GS` and left `%FS` at 0). General-dynamic
  TLS access remains a loud error. *(Superseded 2026-10-24: Mach-O TLS no
  longer fails the link — TLV sections are emitted, though untested under
  dyld. See §0.5.)*
- **`.eh_frame`/`.eh_frame_hdr` emission** with `PT_GNU_EH_FRAME`:
  synthesized from the codegen's real standard frame, one FDE per sized
  function, none for size-0 functions, verified by an independent decoder
  written in the tests (not by re-reading the generator's own output).
- **ADOB v3**: explicit per-section `size` (v2 lost `.tbss`/`.bss`
  zero-fill tails through the object round-trip) and correct TLS/meta kind
  ids; the reader accepts v2 and v3 and probes the ADOB version before
  any other format heuristic.
- **Ownership gate scope fix**: the per-function locals map was being
  dropped across nested scopes, causing false positives; now per-function,
  with three new adversarial borrow tests.
- **Runtime ABI hardening** (`d41aa90`): value-to-string conversion
  hardened against panics and invalid dereferences with a 9-test ABI
  suite; doctest failures fixed.
- **JIT-native divergences fixed** (`18d9909`): raw-pointer and
  array-indexing semantics now match the interpreter; imported modules
  fail loudly instead of misbehaving. *(Follow-up 2026-10-24: static imports
  are now resolved before codegen by the shared pre-link path; a module
  import that reaches the JIT compiler itself still fails loudly. See §0.5.)*
- **Cross-platform AOT CI follow-up**: GNU ELF imports now add `libm.so.6`
  when recognized math functions such as `sin` or `log` are imported; musl
  continues to use its libc math implementation. Mach-O archive scanning
  normalizes Darwin's external-symbol underscore so portable `aot_*` names
  resolve from the Rust runtime static library. Native-JIT tests are gated
  off on non-x86-64 hosts because Cranelift PLT support is x86-64-only;
  interpreter and AOT regression coverage remains enabled on Apple Silicon.
- **OS-specific CI jobs** (`.github/workflows/ci.yml`), started **manually only**
  (`on: workflow_dispatch`; a full matrix run is expensive, so nothing triggers on
  push or pull request): Linux runs the
  full integration set including the ELF-execution suites natively
  (static ELFs, dynamic linking against the host loader, TLS local-exec
  and initial-exec) and the WASM suites on two engines; macOS runs the Mach-O dyld-binding structural
  conformance suite plus the full integration set (Windows PE suites
  compile out; Linux ELF execution suites SKIP loudly there); Windows
  runs the PE e2e suites plus the Linux ELF execution suites through WSL
  when present (loud SKIP otherwise).
- **Language honesty note**: Adesh has no `mut` keyword (variables are
  mutable by default); the parser rejects `mut` with an explicit
  re-write hint rather than accepting or ignoring it
  (`src/parsing/parser/declarations.rs`).

## 0.5 Native Codegen & Linker Audit (2026-10-24)

Scope: `crates/adesh-codegen`, `src/backends/native`, and `linker/` for every
advertised target. Method: source inspection plus targeted test runs on a
Windows x86-64 development host. Execution claims below are only those a
checked-in test asserts; everything else is labelled emission-tested or
unverified.

Local test results (Windows x86-64, debug build; recorded in the 2026-10-24 audit and
not re-run since — the two structural suites have grown since, so the fractions below
describe that run, not today's suite size):

| Suite | Result |
| :--- | :--- |
| `adesh-codegen --lib` | 84 passed |
| `adesh-linker` library and integration tests | all passed |
| `linker/tests/macho_dyld_binding_test.rs` | all passed structurally (10 tests in the file as of 2026-10-31) |
| `linker/tests/platform_native_linking_conformance_test.rs` | all passed structurally (9 tests in the file as of 2026-10-31) |
| AArch64-specific suites | 7/7 |
| RISC-V-specific suites | 5/5 |
| Cross-target / cross-compile suites | 3/3 and 2/2 |
| `tests/static_imports_test.rs` | 17/17 |
| `tests/native_phase8_jit_native_conformance_test.rs` | 7/10 on Windows (test-side path escaping; suite is absent from Windows CI) |

Phase 11 loudness-gate run (Windows x86-64, debug build, 2026-11-01 — the suites
the AArch64 change touches, re-run after it landed):

| Suite | Result |
| :--- | :--- |
| `adesh-codegen --lib` | 87 passed |
| `tests/native_phase11_codegen_loudness_test.rs` | 6/6 (new) |
| `native_phase6_aarch64_full_e2e`, `native_phase7_aarch64_e2e`, `native_phase7_cross_target`, `native_phase8_cross_compile`, `native_phase8_determinism`, `native_phase8_pic_e2e`, `native_phase8_simd_e2e`, `native_phase8_abi_e2e`, `codegen_integration`, `adob_integration` | all passed, 0 failures |
| `adesh-linker` `codegen_machine_code_test` | 3/3 |
| `cargo clippy -p adesh-codegen --lib --all-features` | clean; `rustfmt --check` clean on the touched files |

Phase 11 loudness-gate run — RISC-V (Windows x86-64, debug build, 2026-11-01 — the
suites the RISC-V change touches, re-run after it landed):

| Suite | Result |
| :--- | :--- |
| `adesh-codegen --lib` | 87 passed |
| `tests/native_phase11_codegen_loudness_test.rs` | 14/14 (6 AArch64 + 8 new RISC-V) |
| `native_phase7_riscv64_e2e`, `native_phase7_cross_target`, `native_phase8_cross_compile`, `native_phase8_determinism`, `codegen_integration`, `adob_integration`, `test_all_backends_input` | all passed, 0 failures (31 tests) |
| `cargo clippy -p adesh-codegen --lib --all-features` | clean; `rustfmt --check` clean on the touched files |
| `cargo fmt --all --check` | still fails, **47 diffs in 7 files**, none of them touched by this change: `src/backends/wasm/compiler.rs` (41 sites, the in-flight `typeof`/`__type__` work), and one site each in `crates/adesh-runtime/src/lib.rs`, `src/backends/aot/cranelift_impl/instructions/calls/mod.rs`, `src/backends/native/lower.rs`, `src/execution/runtime_core/exec/stmt.rs`, `src/execution/runtime_core/interpreter_core.rs`, `src/parsing/hir_lower.rs` — the §8 workspace-format item, not this step |

Audited defects and gaps:

- **AArch64 silent miscompile — FIXED (2026-11-01)** — the instruction encoder no
  longer ends in a `_ =>` arm that emits a `NOP`; its final arm is a binding
  (`unsupported =>`) that returns an error, so a variant added later fails loudly
  too. Unsupported `MachineInstruction` variants (29 of them,
  `ParallelMove` through `TlsAddress`) and unsupported operand forms return a
  `CodegenError` that names the variant and the containing function; an unallocated
  virtual register is refused before encoding starts. Previously such instructions
  became a `NOP`: a hello-world `--emit=adob` produced 0xC0 bytes of `.text`
  containing 7 NOPs. `tests/native_phase11_codegen_loudness_test.rs` (6 tests) pins
  the gate, including a scan asserting emitted `.text` contains no unintended `NOP`
  and that every `AArch64_Call26` relocation lands on a word that is really a `BL`.
  Two miscompiles were proven by the new tests and are now loud rather than silent:
  spilled FP/vector operands arriving as stack slots previously encoded as 64-bit
  GPR loads with the register number truncated to 5 bits (`V30` became `X30`, the
  link register), and `VectorAdd` between stack slots became `ADD V0.4S, V0, V0`.
  Making those forms work needs `LDR`/`STR Dd, [SP]` (not implemented). The suite
  is not yet wired into CI.
- **RISC-V silent register substitution — FIXED (2026-11-01)** — the encoder no
  longer substitutes a placeholder register. Every arm now routes its operands
  through class-checked helpers — `get_gpr`/`get_fpr` (float and vector registers
  are numbered 32..63, so a 5-bit field reached by `f30` names `x30` instead of
  failing), `atomic_address` + `materialize_address`, `amo_funct3`, `mem_funct3` +
  `fp_mem_funct3`, `shift_amount`, `vector_arith` — and an unrecognized form
  returns a `CodegenError` naming the instruction and the function. Three concrete
  miscompiles the AArch64 gate had found here are now loud, and each was pinned by
  a test first: `VectorLoad`/`VectorStore` dropped their address operand and emitted
  `vle.d v0, (sp)` (refused outright, since making them work needs unit-stride
  vector addressing that is not implemented); `AtomicFetchAdd`/`AtomicExchange`/
  `AtomicCompareExchange` with an operand the allocator had spilled encoded against
  `sp`, updating the frame — and an `AMO` whose destination *was* understood still
  wrote `amoadd.d a0, a1, (sp)` because `rd` defaulted to 10 and the base to 2,
  which is now `amoadd.d a5, a5, (a4)`: the addend register is also the destination,
  matching what `defs()` declares; `Move` of an integer immediate into a float
  register emitted `addi x0, x0, imm`, discarding the value into the zero register.
  Widths default no more either: an access size outside {1,2,4,8} and a shift amount
  outside `shamt` both fail instead of silently using the doubleword form or a
  masked count, and the prologue save/restore helpers dropped their vestigial size
  parameter. A virtual register that reaches the encoder is refused with an error
  naming `lower_module`. `riscv64_rejects_unencodable_operand_forms` pins 43 forms
  and `riscv64_rejects_every_unencodable_instruction` the 21 variants with no arm.
  An atomic whose operands the allocator spilled is now a loud error rather than a
  frame write — the same contract AArch64 has; making it work needs scratch
  materialization (not implemented).
- **RISC-V silent condition-code fallback — FIXED (2026-11-01)** — `SetCc` and
  `BranchCc` enumerate all 14 `ConditionCode` variants, and `Parity`/`NotParity`
  are refused because RV64 has no parity flag to read; `encode_branch` returns
  `Option<u32>` so there is no path that maps them onto `beq`. Flag state is an
  `Option<(u32, u32)>` invalidated at every block entry and after every `Call`
  (which clobbers the scratch registers an immediate operand was materialized
  into), so a `setcc`/`branchcc` with no compare in its own block is an error
  instead of a stale register pair. Branch fixups can no longer resolve to a
  placeholder: an undefined target label, a conditional displacement beyond B-type
  ±4096, and a jump beyond JAL ±1 MiB each fail with the label named.
- **AArch64 relocation offsets — FIXED (2026-10-24/25)** — `emit_object` no longer
  derives a per-function `func_offset` as `index * 8`; it accumulates
  `text_bytes.len()` per function and adds that base to every relocation offset, so
  call relocations land on their real call sites. ADRP/ADD symbol materialization is
  also emitted now (`AArch64_AdrPage21` + `AArch64_AddAbsLo12` relocation kinds), so
  the "only `AArch64_Call26`" limitation recorded by the audit no longer holds.
- **AArch64 source builds now link — the gap moved from build to execution** —
  until 2026-11-03 the cross build consumed the host archive and the link then
  failed with `aot_make_i64`, `aot_make_string`, `aot_print_cstr`,
  `aot_print_newline`, and `aot_string_concat` unresolved; Phase 12 item 1 (§0.8)
  made that halt loud and one step earlier. Item 4 (2026-11-04, §0.10) then found
  the build could not link even *with* an archive — `error[LNK001]: undefined
  reference to __str_0`, the string pool referenced but never defined — and fixed
  it. With `target/aarch64-unknown-linux-gnu/debug/libadesh_runtime.a` staged the
  target links a hello-world into a 277,416-byte `e_machine` 183 ELF. What is still
  missing: an archive built by a CI run (the `runtime-archives` job has never been
  dispatched) and any execution test.
- **Mach-O `x86_64-apple-darwin` links a source program as of 2026-11-05 (§0.11)** —
  it resolves its archive and produces a 17,178-byte `MH_EXECUTE`+`MH_PIE` image with
  the archive's `aot_*` runtime and `_write`/`__exit` bound through `__got`. Until this
  step the same command failed `error[LNK009]: cannot rebase address 0x100001006`: the
  codegen baked a symbol address into `.text` as `movabs` + `Absolute64`, and dyld
  cannot rebase a pointer inside `__TEXT`, which `maxprot r-x` forbids it writing
  (measured 2026-11-04, §0.10). What is still missing is any execution: the image is
  parsed back, never run, so the triple stays Tier 2. `aarch64-apple-darwin` stops one
  step earlier — no job has built its archive — and does not share the defect, because
  the AArch64 backend emits no `Absolute64` relocation at all.
- **RISC-V source builds stop at the runtime archive** — symbol materialization and
  `ParallelMove` landed 2026-11-07 (§0.12), so a hello-world encodes completely and the
  build reports `No runtime archive for target riscv64gc-unknown-linux-gnu`. No such
  archive exists on this host and no qemu is present, so nothing has been executed.
  RV32 is refused outright, and `riscv32imac-unknown-none-elf` /
  `thumbv7em-none-eabihf` have no end-to-end firmware path.
- **Opt-in standalone WASM source path (2026-11-14)** — additive
  `--codegen=wasm-standalone --target wasm32-unknown-unknown` lowers the
  mandatory-gated HIR to typed Machine IR, emits standard relocatable WASM,
  and runs adeshlink's reader/planner/relocations/writer in memory.
  `--emit=obj` exposes the intermediate object. The existing compiler remains
  the default; neither historical emitter is removed.
  This is a fixed-width scalar, function-only subset, not runtime parity:
  dynamic `int`, strings/collections, globals, closures/indirect calls,
  exceptions and WASI/browser adapters are refused. See
  `docs/WASM_STANDALONE.md` for commands, limits and validation suites.
- **Default WASM executable path** — `linker/src/wasm/writer.rs` emits a module from a
  link plan and `linker/src/wasm/relocations.rs` applies the `R_WASM_*` fixups.
  `linker/tests/wasm_hello_world_test.rs` links each of two single-object clang
  hello-world variants (plain, and `export_name("_start")`) and executes them
  under Node with asserted stdout; `linker/tests/wasm_cross_object_test.rs` and
  `linker/tests/wasm_pure_module_test.rs` link two objects at a time — a caller
  whose callee imports a host function, a reader/writer of another object's
  data, and a pair that references nothing outside itself. The same fixtures are
  linked and executed again under Cranelift by
  `tests/wasm_wasmtime_execution_test.rs`, which uses the workspace's own
  `wasmtime` 36 dependency and provides the `wasi_snapshot_preview1.fd_write`
  host in-test — wasmtime 33+ dropped WASI preview1, so a `wasmtime run` of the
  CLI could never execute these modules and the runner does not need the binary.
  The last two suites instantiate the two-object modules with no host at all, so
  what `adeshlink` produces for a self-contained program is an independent
  module, not one that needs a runtime supplied to it. The ubuntu CI job runs
  every one of these suites. Function pointers link too: the plan defines one
  `funcref` table, fills it from the inputs' element segments with slot 0
  reserved for a null trap, and `linker/tests/wasm_table_test.rs` executes an
  indirect call inside one object, function pointers stored in data, and a
  cross-object `call_indirect` — on both engines. Defined tables/globals and
  non-MVP element segments are still loud errors.
  Default `adesh build` does **not** route WASM executables through the linker (the
  claim in an earlier revision was wrong): without `--codegen=wasm-standalone`,
  `src/cli/build.rs` sends wasm
  target to the compiler backend, and the older `WasmWriter::encode_binary` call
  site is unreachable because that branch returns first. The working path is the
  compiler backend: it emits `wasi_snapshot_preview1.fd_write` for `-wasi`
  triples and the `env.*` imports plus a generated Node loader for every other
  wasm target. The new explicitly selected scalar source path also uses the
  linker writer; `adeshlink --target wasm32-*` remains the general object route.
- **Mach-O has no execution test** on either architecture; dyld acceptance of
  the produced bind/rebase/stub chain is unverified.
- **Target tiers now report verification — closed 2026-11-02.** `Target::tier()`
  in `linker/src/target.rs` used to label every x86-64 **and AArch64** target
  `Tier1Supported` and RISC-V `Tier2Experimental` regardless of evidence. It is
  now derived from what CI does: **Tier 1** = a CI job builds the artifact and
  runs it with asserted output or exit status (`x86_64-pc-windows-*`,
  `x86_64-unknown-linux-gnu`, `wasm32-unknown-wasi`, `wasm32-unknown-unknown`
  — the WASM pair executes on V8 and Cranelift, which is why they moved *up*
  from the earlier realignment while AArch64 moved down); **Tier 2** = emitted
  and parsed back in CI, never executed (AArch64 Linux/macOS/Windows,
  `x86_64-apple-darwin`, RISC-V 64, musl — musl is emission-covered by
  `native_phase8_cross_compile_test` but no CI job loads it); **Tier 3** =
  declared only. `linker/tests/phase11_target_tiers_test.rs` pins each label
  and forbids an advertised summary from claiming more than its tier.
- **The target lists are data-driven — closed 2026-11-02.** `adesh target list`
  (`src/main.rs`) and `adeshlink targets` (`linker/src/main.rs`) both render
  `ADVERTISED_TARGETS` / `advertised_by_tier()` / `TargetTier::advertised_heading()`,
  so neither can advertise a target the tier table grades higher than its
  evidence. What changed hands: Android (`aarch64-linux-android`,
  `armv7-linux-androideabi`, `aarch64-apple-ios`) and the old "Mobile"/"Embedded"
  prose groups are **gone**; `i686`, `riscv32*`, `armv7`/Thumb and
  `powerpc64le` are still printed, but under **Tier 3 with a summary that names
  the refusal**, and `refused_targets_are_not_advertised_as_supported` forbids a
  Tier-3 summary from reading like support. Reader-only formats (MIPS,
  LoongArch, SPARC, AIX XCOFF, SPIR-V, Hexagon, ANE, Ethos-U, TPU) are not
  offered as build targets at all.
- **`x86_64-pc-windows-gnu` moved Tier 1 → Tier 2 while realigning.** Every
  suite that links **and runs** a PE asks for `-msvc`; nothing requests a MinGW
  triple, so the shared PE writer's `-gnu` flavour has no execution evidence.
  `LibcFlavor::Msvc` was added to `linker/src/target.rs` to make that
  distinguishable — `triple_string()` normalizes to `arch-os` and cannot tell
  the two apart on its own.
- **Windows CI gap — closed 2026-11-02.** The native-JIT conformance suite failed
  3/10 because generated `import ... from "C:\..."` statements embedded an
  unescaped absolute path (the lexer turns an unknown `\X` into `X`, so
  `C:\Users\…` became `C:Users…` → OS error 123). Every interpolated path now
  goes through `adesh_string_body`, the suite passes 10/10, and it is named in
  the Windows CI job alongside the Phase 11 loudness and tier suites.
- **A silent fallback remains in the linker** — `linker/src/arch/mod.rs:44`
  maps `Arch::X86` to `X86_64Arch`, so an i686 link runs the 64-bit relocation
  handler instead of failing. It is Tier 3 and un-advertised, and is recorded
  in `TARGET_MATRIX.md` as the next application of the Phase 11 rule outside the
  backends.

Verified improvements recorded by this audit (previously understated or
contradicted in this file):

- Mach-O TLV emission exists (`__thread_vars` descriptors plus x86-64
  `X86_64_RELOC_TLV` and ARM64 TLVP/ADDEND), and Mach-O x86-64 relocations
  (SIGNED/BRANCH/GOT/TLV) exist.
- ELF shared libraries execute: `dlopen`/`dlsym`/indirect call is asserted.
- Static imports (named/default/transitive/duplicate, tree-shaking, loud
  failures) work across NJIT, AOT, and WASM.
- `--lto` does run the IR-level `LtoEngine` before the linker's section pass.

Consequence under the Documentation Policy: no AArch64, Mach-O or RISC-V
capability may be called "implemented" until an artifact is executed and
asserted in CI — they are Tier 2, and `TARGET_MATRIX.md` says "emission-tested"
for those rows. The WASM linker path no longer belongs in that list: CI has run
its linked modules on two engines with asserted output since 2026-10-31, which
is why `linker/src/target.rs` now grades it Tier 1. The ordered remediation
priorities are under "Next important" in `TARGET_MATRIX.md`; the phase-by-phase
execution plan is `NEXT_IMPLEMENTATION_PLAN.md` (Phases 11–21).

## 0.6 Workspace Format & Lint Gate (2026-10-31)

Measured on this working tree, uncommitted (Windows x86-64, `-j 2`). **Re-measured 2026-11-01**; the in-flight `typeof`/`__type__` edits grew both counts since the 2026-10-31 pass.

| Check | Command | Result |
| :--- | :--- | :--- |
| Formatting | `cargo fmt --all -- --check` | **Failing** — re-measured 2026-11-01 after the RISC-V loudness gate landed: **47 diffs across 7 files**, all inside the in-flight work: `src/backends/wasm/compiler.rs` (41 sites), and one site each in `src/backends/aot/cranelift_impl/instructions/calls/mod.rs`, `src/backends/native/lower.rs`, `crates/adesh-runtime/src/lib.rs`, `src/execution/runtime_core/exec/stmt.rs`, `src/execution/runtime_core/interpreter_core.rs`, `src/parsing/hir_lower.rs`. `cargo fmt --all` clears them. The workspace was fmt-clean before those edits landed. None of the seven is a file this round touched — the three it did touch (`targets/riscv/mod.rs`, `tests/native_phase11_codegen_loudness_test.rs`, `tests/native_phase7_riscv64_e2e_test.rs`) pass `rustfmt --edition 2024 --check` individually. |
| Clippy errors | `cargo clippy --workspace --all-targets --all-features` | **Exit 0 — no errors.** `correctness` is denied workspace-wide, so this is a real gate, not a silence. |
| Clippy warnings | same command | **31 remain** (was 30), in four places (see below). CI does not fail on these: the `Run Clippy` step has no `-D warnings`. |

Where the warnings live:

- `adesh-runtime` — **25** (was 24): 23 `manual_c_str_literals` (still hand-building
  nul-terminated strings, e.g. `b"u8\0".as_ptr() as *const c_char`, in `aot_typeof`
  in `crates/adesh-runtime/src/lib.rs`) and 2 `collapsible_if` in the same file
  (the `__type__` lookups). `crates/adesh-runtime/src/sys_io.rs` was already
  converted to `c"…"` literals.
- `adeshlang` (root lib) — **1**: unused variable `is_export` on
  `StmtKind::TypeAlias(ta, is_export)` in
  `src/execution/runtime_core/interpreter_core.rs` — part of the in-flight work.
- `als` — **1**: unused variable `doc` in `als/src/diagnostics.rs`.
- `tests/native_phase9_pgo_e2e_test.rs` — **4**: 2 needless `mut`, and 2 cases
  where this pass added struct-update syntax to a literal that already specified
  every field, so the update is a no-op. Those two are self-inflicted by the lint
  sweep and should be reverted rather than "fixed" another way.

Cleared to zero warnings in this round: `adesh-editor`, `adesh-format`,
`adesh-wasm`, `adesh-codegen`, `adesh-object`, `mobile/bridge` (safety docs), plus
the workspace's `correctness` errors everywhere.

**What "clean" does not mean here.** Two crates silence their own lints, and an
in-source attribute overrides Cargo's `[lints]` flags, so their zero-warning output
is not evidence:

- `linker/src/lib.rs` and `linker/src/main.rs` set `#![allow(clippy::all)]`, which
  suppresses even the denied `correctness` group in the linker.
- `src/lib.rs` carries a long `#![allow(...)]` block with per-lint rationale
  (`collapsible_if`, `manual_strip`, `needless_borrow`, `too_many_arguments`, …)
  covering the root crate's own sources. It does **not** apply to `tests/` or
  `benches/`, which are separate crates — that is why the test-only fixes in this
  round were necessary.

Ordered next actions for this gate are recorded in `NEXT_IMPLEMENTATION_PLAN.md` §8.
Nothing from this round is committed: the tree still holds the `typeof`/`__type__`
work alongside it, and that work is what currently fails `cargo fmt --all -- --check`.

## 0.7 Phase 11 Tier Realignment (2026-11-02)

Phase 11's remaining items — RV32 refusal at validation, Windows JIT test
honesty, and tier realignment — landed with this change set. The rule the step
enforces is that a tier describes **what CI verifies**, never what a backend
claims.

**Code changes**

- `linker/src/target.rs`: `Target::tier()` re-derived from CI evidence, each arm
  commented with the suite that earns it. Tier 1 — `x86_64-pc-windows-msvc`,
  `x86_64-unknown-linux-gnu`, `wasm32` WASI and freestanding. Tier 2 —
  AArch64 (Linux/macOS/Windows), `x86_64-apple-darwin`,
  `x86_64-pc-windows-gnu`, `x86_64-unknown-linux-musl`, RISC-V 64. Tier 3 —
  everything else, including the targets previously printed as
  production-ready (`i686`, `armv7`, `riscv32*`). Distinguishing the two
  Windows flavours needed a new `LibcFlavor::Msvc`, because `triple_string()`
  normalizes to `arch-os` and reports `-gnu` and `-msvc` identically.
  New `AdvertisedTarget`/`ADVERTISED_TARGETS`/`advertised_by_tier()` and
  `TargetTier::advertised_heading()` make one table feed every user-facing list.
- `src/main.rs` (`adesh target list`), `linker/src/main.rs` (`adeshlink
  targets`) and `src/toolchain/cli/help.rs` render that table instead of
  hand-maintained lists; Android, iOS, i686 and ARM32 are no longer offered.
- `crates/adesh-codegen/src/targets/mod.rs`: `create_backend` refuses
  `Architecture::RiscV32` with a `CodegenError` that names the canonical triple,
  the reason and a `riscv64gc` alternative — before a single function body is
  encoded, so no RV64 doubleword prologue can reach an RV32 object.
- `linker/src/linker.rs`: `_start` synthesis is gated on x86_64/AArch64/RISC-V-64;
  an RV32 executable without a provided `_start` is a loud error rather than a
  64-bit stub.
- `tests/native_phase8_jit_native_conformance_test.rs`: interpolated paths go
  through `adesh_string_body`, which escapes `\` and `"` — the lexer collapses an
  unknown `\X` to `X`, so an unescaped `C:\Users\…` import path named a
  nonexistent file (OS error 123).
- `.github/workflows/ci.yml`: a `Test Phase 11 loudness and tier suites` step on
  all three hosts, and `native_phase8_jit_native_conformance_test` added to the
  Windows job. **Local edit only — the workflow is `workflow_dispatch`-only, so
  no CI run has executed these steps yet.**

**Measured on this working tree (Windows x86-64, debug, `-j 1`)**

| Check | Result |
| :--- | :--- |
| `cargo test --test native_phase11_codegen_loudness_test` | **15 passed** — the 14 from 2026-11-01 plus `riscv32_is_refused_at_backend_selection` |
| `cargo test -p adesh-linker --test phase11_target_tiers_test` | **5 passed** (new) |
| `cargo test -p adesh-linker --test phase11_riscv32_entry_stub_test` | **3 passed** (new) |
| `cargo test -p adesh-linker --test abi_and_unwind_actions_test` | **4 passed** — `test_target_maturity_tier_classification` rewritten for the verification semantics |
| `cargo test -p adesh-linker` (whole package) | **all suites passed** — re-run after `LibcFlavor::Msvc` was introduced and the `tier()` Windows arms were split; 0 failures across the package |
| `cargo test --test native_phase8_jit_native_conformance_test` | **10 passed** (was 7/10 on this host before the escaping fix) |
| `cargo test --test native_phase8_cross_compile_test` | **2 passed** with `x86_64-unknown-linux-musl` added to the emission triple list |
| `cargo test --lib` | **933 passed**, 0 failed — after the `src/main.rs` / `src/toolchain/cli/help.rs` list changes |
| `cargo test --test diagnostics_cli` | **8 passed** |
| `adesh build --target riscv32imac-unknown-none-elf` on a hello-world | **exit 1** with `Target: riscv32-none-eabi` / `Architecture: riscv32` and no `Function:` line — proof the refusal happens before encoding. The same file on `riscv64gc-unknown-linux-gnu` exits 1 too, but with `Function: main` and an unencodable `Move`, i.e. a different, later failure |
| `rustfmt --edition 2024 --check` on every file touched here | **clean** |
| `cargo clippy -p adesh-codegen -p adesh-linker --all-targets` | **no errors, no warnings** |

**Open at the time of writing**

- `x86_64-unknown-linux-musl` was added to
  `tests/native_phase8_cross_compile_test.rs::test_cross_target_emission_and_validation`
  so its Tier-2 label is backed by an emission check CI actually runs, not only
  on a developer's WSL session. It passes locally (2/2); like the CI steps
  above, it is only *claimed* for CI until a dispatch run proves it.
- `linker/src/arch/mod.rs:44` still routes `Arch::X86` to `X86_64Arch`. Found
  while writing the Tier-3 comments; recorded in `TARGET_MATRIX.md` and left
  open rather than fixed in passing, since closing it needs the same
  refuse-loudly decision as RV32 and its own test.
- The Phase 11 CI steps are unverified by CI itself until a dispatch run.

## 0.8 Phase 12 Item 1 — Target Runtime Archive Resolution (2026-11-03)

Phase 12's goal is a linked artifact for every advertised native target "with
no host-architecture fallback". Item 1 is the second half of that sentence: the
compiler now refuses a cross build instead of silently consuming the host's
runtime.

**The defect.** `get_static_runtime_lib` built one candidate list in which
host and target paths were interleaved — `target/debug/libadesh_runtime.a`
appeared before `target/<triple>/debug/libadesh_runtime.a` for the same
profile, and the legacy `libadeshlang.a` / `libadesh_runtime.rlib` entries were
host paths too. A `--target aarch64-unknown-linux-gnu` build therefore resolved
to the x86-64 archive sitting in the host tree. The link either failed on the
archive's object headers or, where it did not, produced an image that cannot
run — and the toolchain reported success. `RUNTIME_LIB_CACHE` made it worse: a
single `OnceLock<Option<PathBuf>>` for the whole process, so a host build
followed by a cross build answered the cross build from the host's resolution
without consulting any path at all.

**Code changes** (`src/backends/aot/cranelift_impl/linking.rs`)

- `RuntimeArchiveSearch` produces the ordered candidate list:
  `target/<triple>/<profile>/{,deps/}` (including Cargo's hashed
  `adesh_runtime-<hash>.a`), an install's `lib/<triple>/`, and
  `$ADESH_RUNTIME_DIR/<triple>/` — then, **only for the host triple**,
  `target/<profile>/`, the install `lib/`/root, and a flat
  `$ADESH_RUNTIME_DIR`. `release` is in the profile list even for a debug
  toolchain: a cross archive is built deliberately, not incidentally.
- `is_host_triple` compares architecture, operating system **and libc
  environment**. The environment matters: a glibc and a musl archive are both
  x86-64 ELF, so nothing at the file level distinguishes them, but a musl image
  needs `libc.musl-x86_64.so.1` as its `DT_NEEDED` and glibc symbols carry
  version tags. Swapping them is a load-time failure after a successful link.
- Host-only fallbacks removed: the `libadeshlang.a` / `libadeshlang.rlib`
  entries (the root crate is `crate-type = ["rlib", "cdylib"]`, so an
  `adeshlang` static archive has never been producible) and the
  `libadesh_runtime.rlib` entry (an `.rlib` carries Rust bytecode for `rustc`,
  not the C runtime objects the linker needs). `adeshlang.*` initially stayed in
  the bundled-install search; measuring item 2 removed it, because the only
  `adeshlang.*` archive on a real host is the DLL's import library — see §0.9.
- `RUNTIME_LIB_CACHE` is now `Mutex<Option<(String, PathBuf)>>` and
  `cached_archive_matches` requires the triple to match before the memo counts.
- `get_static_runtime_lib` returns "No runtime archive for target `<triple>`",
  lists every candidate it asked for, prints the command that stages an archive
  at the path that just failed, and — for a cross build — states that nothing
  built for this machine was considered.
- `runtime_project_roots` / `runtime_install_roots` replace the old inline root
  discovery; the `is_dev_env` probe is gone because those functions return
  nothing outside a checkout, which is what the probe was for.

**Measured** (Windows 11 x86-64 host, `target/debug/adesh_runtime.lib` present
for the whole session)

| Check | Result |
| :--- | :--- |
| `cargo test --lib runtime_archive_tests` | **7 passed** |
| `cargo test --lib` | **940 passed, 0 failed, 1 ignored** |
| `cargo test --test native_semantics_e2e_test` | **23 passed** — the host AOT path still links and runs |
| `cargo test --test native_phase8_runtime_e2e_test` | **6 passed** |
| `adesh build hello.adesh --emit=exe` | **built**, printed `hello`, exit 0 |
| `adesh build hello.adesh --target aarch64-unknown-linux-gnu --emit=exe` | **exit 1**, "No runtime archive for target aarch64-unknown-linux-gnu", 14 searched paths, the build command, and the cross-build sentence |
| `adesh build hello.adesh --target riscv64gc-unknown-linux-gnu --emit=exe` | **exit 1** at codegen: `unsupported machine instruction Move { dst: Register(Physical(PhysicalRegister(5))), src: Symbol("__str_0") }` — reached before archive resolution, and unchanged by this step |
| `adl doctor` | **✓ Runtime Library : D:\Projects\AdeshLang\target\debug\adesh_runtime.lib** |
| `rustfmt --edition 2024 --check` on the touched file | **clean** |
| `cargo clippy --lib` | **no warning names `cranelift_impl/linking.rs`** |

**Consequences for the documentation** — `docs/AOT_COMPILATION.md` described the
old resolution in three places, one of them as a correction ("use the host OS to
pick the library format") that was the opposite of the truth; its Runtime
Library Resolution section, cross-compilation blocker commands, error-message
sample, file-locations table and historical changelogs are updated, with a
header note marking pre-2026-11-03 passages as historical records.

**Open at the time of writing**

- Item 1 only makes the failure honest. No `aarch64`, `riscv64`, or Mach-O
  runtime archive exists yet — that was Phase 12 item 2 (build tooling) and item
  3 (CI), which landed the same day as §0.9. What still does not exist is an
  archive *built by a CI run* and item 4's
  `tests/native_phase12_cross_link_test.rs`, the proof that a cross build links.
- `--target x86_64-unknown-linux-musl` is now treated as foreign on a glibc
  host, which is correct but means a musl build needs its own archive; the item-2
  script can build one (`--targets x86_64-unknown-linux-musl`, with `musl-gcc`
  present), and the CI job does not list it yet.
- The host-scoped search still accepts an archive found next to the executable
  without verifying that its object members match the target; the guarantee here
  is that a foreign triple is never *offered* a host directory, not that an
  archive mislabelled into a `lib/<triple>/` directory is caught.

## 0.9 Phase 12 Items 2 and 3 — Archive Tooling, Packaging, Cross CI (2026-11-03/04)

Item 1 made a missing target archive an honest failure. Items 2 and 3 are the
parts that make it not missing: a script that builds and stages one per triple,
packaging that ships what the resolver looks for, and a CI job that runs the
script for the cross targets. All profiles here are **debug**; the user's
standing instruction for this session is no release builds, so the script
defaults to debug and the CI job passes `--profile debug` explicitly.

**New: `scripts/build-runtime-archives.sh`.** One `cargo build -p adesh-runtime
--target <triple>` per triple, independent failures, summary counts, non-zero
exit if anything is missing. Flags: `--profile debug|release` (default debug),
`--targets "<list>"`, `--all`, `--install-targets`, `--list`, `--help`. It
normalises Cargo's hashed `deps/adesh_runtime-<hash>.lib` to the canonical
`target/<triple>/<profile>/` name so resolution has one predictable path, and it
checks the `!<arch>` magic rather than trusting a file to exist — an empty or
half-written archive is exactly as useless to a link as no archive, and much
harder to diagnose. `archive_name_for` is a copy of `runtime_archive_names` in
`linking.rs` with a comment naming it; those two must not drift.

**The defect this found.** Staging the first archive meant hiding every other
one, and the build still "succeeded" — far enough to reach the link, which then
failed on `undefined reference to aot_print_cstr`. Item 1 had left
`adeshlang.lib` / `libadeshlang.a` in `runtime_archive_names` for pre-split
installs, and `push_archive_dir`'s hashed-name search turned that name into
`target/debug/deps/adeshlang-<hash>.lib`: the root crate's **cdylib import
library**. It is a structurally valid COFF archive containing no `aot_*`
definition. So a host build resolved "a runtime archive", linked an import
library, and produced a confusing symbol error instead of the honest missing-
archive error — and the same name in `lib/` is what an installed Windows
toolchain had been shipping as "the runtime".

- `runtime_archive_names` is now one entry per ABI: `adesh_runtime.lib` /
  `libadesh_runtime.a`. `docs/AOT_COMPILATION.md` and the plan keep the history.
- `adl repair` was worse than wrong: it copied `adeshlang.lib` into the install
  and printed "Restored runtime library", and when that name was nowhere to find
  it ran `cargo build --release --lib`, which produces the root crate's cdylib
  and its import library — never a runtime archive. Repair now goes through
  `get_static_runtime_lib`, stages the resolved archive into `lib/` **and**
  `lib/<host triple>/`, and on a miss (inside a checkout) builds
  `cargo build -p adesh-runtime --target <host triple>` before looking again.
  The profile follows the binary: a debug `adl repair` builds debug, so repairing
  a checkout no longer forces a 20 MB release archive the resolver would have
  taken from `target/debug/` anyway; the release form is what an installed
  release toolchain asks for, and the printed script command matches.
- `adl doctor`'s failure line named `adeshlang.lib` / `libadeshlang.a`; it now
  names the real archive, the host triple, and the script.

**Measured** (Windows 11 x86-64 host; `--profile debug` throughout)

| Check | Result |
| :--- | :--- |
| `scripts/build-runtime-archives.sh --help` / `--list` | usage text; 8 triples with their staged paths, exit 0 |
| `--targets "x86_64-pc-windows-msvc"` | staged `target/x86_64-pc-windows-msvc/debug/adesh_runtime.lib`, **20,895,594 bytes**, built 1 / skipped 0 / failed 0, exit 0 |
| `--targets "aarch64-unknown-linux-gnu riscv64gc-unknown-linux-gnu"` | two `target not installed — run rustup target add …` lines, built 0 / **skipped 2**, **exit 1** |
| `--profile turbo` | `--profile must be debug or release`, exit 2 |
| All archives hidden, `--target=x86_64-pc-windows-msvc` build | **exit 1**, "No runtime archive for target x86_64-pc-windows-msvc", 16 paths, `scripts/build-runtime-archives.sh --profile debug --targets x86_64-pc-windows-msvc` |
| Only the script-staged archive present (host `target/debug/` copies moved out) | **built**, ran, printed `phase12 archive probe`, exit 0 |
| `cargo test --lib runtime_archive` | **7 passed** (after the name change, and again on the rebuilt tree) |
| `cargo build --bin adesh` | **exit 0** |
| `cargo clippy --lib` | 1 warning, `src/backends/wasm/compiler.rs:3800` unreachable pattern — the user's in-flight file, not named in this step |
| `rustfmt --edition 2024 --check` on `linking.rs`, `repair.rs`, `doctor.rs`, `update/manifest.rs` | clean |
| `adl doctor` (archives hidden / restored) | `✗ … adesh_runtime.lib not found for x86_64-pc-windows-msvc (… build it with scripts/build-runtime-archives.sh …)` → `✓ … target\x86_64-pc-windows-msvc\debug\adesh_runtime.lib` |
| `package_unix.sh` staging block, sandbox | `lib/libadesh_runtime.a` + `lib/<dist triple>/` + `lib/<other triple>/` for cross archives built in the tree; `target/release/deps/libadesh_runtime-<hash>.a` correctly left out; missing archive → error + exit 1 |
| `build_windows_dist.ps1` staging + gate, run against `target/x86_64-pc-windows-msvc/debug` | `lib\adesh_runtime.lib` and `lib\x86_64-pc-windows-msvc\adesh_runtime.lib`; gate **throws** when neither exists |
| `ISCC.exe installer.iss` | **Successful compile (120.9 s)** — the changed `[Code]` verification block parses |
| `.github/workflows/ci.yml` | parses; 17 `run` blocks pass `bash -n`; the collect loop staged 2 canonical archives and ignored a hashed `target/debug/deps/` copy |

**The Windows packaging bug this found.** `build_windows_dist.ps1` collected
libraries with `Get-ChildItem "$dir" -Include "*.lib","*.a"`. `-Include` only
filters when `-Path` carries a wildcard, so those two calls matched nothing, and
`dist/windows-x86_64/lib/` has never existed in a built Windows distribution —
an installed toolchain shipped **no** runtime archive, which the installer's own
check then reported as "runtime library not bundled" while the fallback list it
tested included the import library it called the runtime. Both calls now use
`-Path "$dir\*"`, the hashed `deps/` twin of the runtime archive is filtered out
(it would have duplicated 20 MB inside the installer), and the payload gate
accepts only `adesh_runtime.*` and requires the per-triple directory.

**CI: the `runtime-archives` job (code-complete, not yet run).** Two matrix
entries — `linux` on `ubuntu-22.04` (`x86_64-unknown-linux-gnu
aarch64-unknown-linux-gnu riscv64gc-unknown-linux-gnu`, after installing
`gcc-aarch64-linux-gnu libc6-dev-arm64-cross gcc-riscv64-linux-gnu
libc6-dev-riscv64-cross`) and `darwin` on `macos-latest`
(`aarch64-apple-darwin x86_64-apple-darwin`). Each adds its rustup targets, runs
the script at `--profile debug`, collects
`target/<triple>/debug/<archive>` into `runtime-archives/<triple>/` — the shape
an install's `lib/<triple>/` uses — and uploads it.
Two deviations from the phase text, both commented in the workflow: the Apple
archives build on a macOS runner (crates/adesh-runtime/src/native_output.c
includes `<unistd.h>`, and the runtime's `build.rs` runs `cc` for the target, so
an `*-apple-darwin` archive needs the macOS SDK an Ubuntu runner does not have),
and the profile is debug because this job proves each target builds while the
packaging scripts remain the source of release archives.

**Re-measured 2026-11-04** (after the `adl repair` profile change and the
documentation sweep, debug throughout): `cargo test --lib` **940 passed, 0
failed, 1 ignored**; `cargo test --lib runtime_archive_tests` **7 passed**;
`cargo test --test native_semantics_e2e_test` **23 passed** (the host AOT path
still links and runs PE artifacts); `cargo build --lib --bin adesh` exit 0 with
the single pre-existing warning in the user's `src/backends/wasm/compiler.rs`;
`rustfmt --edition 2024 --check` clean on all four touched Rust files;
`cargo clippy --lib` names none of them. `ADESH_HOME=<temp> adl repair` printed
`✓ Runtime archive staged:` twice — `lib\adesh_runtime.lib` and
`lib\x86_64-pc-windows-msvc\adesh_runtime.lib`, 20,895,594 bytes each — and
`adl doctor` then reported `✓ Runtime Library`.
`scripts/build-runtime-archives.sh --list` printed all 8 triples with their
debug staged paths, and `--targets x86_64-pc-windows-msvc` re-staged the host
archive (built 1 / skipped 0 / failed 0, exit 0).

**Documentation shipped with the step.** `NEXT_IMPLEMENTATION_PLAN.md` items 2
and 3 carry the measured status; `TARGET_MATRIX.md` (header, the aarch64 link
and gap rows, "Next important" item 3) now says the tooling exists and the job
has never run, rather than "nothing builds an archive"; `ARCHITECTURE_GAPS.md`
§1.5 records the import-library masquerade next to the host-fallback it sits
with, and §3.5 states the gap as "no archive exists yet", not "no tooling
exists"; `docs/AOT_COMPILATION.md`'s live sections (cross-compilation
infrastructure, Runtime Library Resolution + a new "Building the archives"
subsection, the blockers list, the troubleshooting entry and the measured error
sample) describe the script and the single archive name; `docs/RELEASE.md` §3.1
lists the Windows steps in the order the script runs them (including the
`-Include` bug and the `[3c/6]` gate) and §4.1 gains the payload rules for
`package_unix.sh`; `docs/cli-guide.md` has a "Native runtime archives per
target" subsection under the environment table.

**Open after this step**

- The job has never run. `ci.yml` is `workflow_dispatch`-only and dispatching or
  pushing needs the user's approval, so no `aarch64`, `riscv64` or Mach-O archive
  has been built by CI, and Phase 12's first exit criterion stays open until
  item 4's link test runs against real per-target archives.
  *(Still true of CI, and now the only half of this bullet that is: item 4 landed
  on 2026-11-04 and ran against hand-staged archives — see §0.10.)*
- No full release build has run since the packaging changes (the root lib is in
  the user's `variables.rs` edits and was briefly non-compiling during this
  step; the blocks were verified by targeted probes instead).
- `scripts/build-runtime-archives.sh --targets x86_64-unknown-linux-musl` needs
  `musl-gcc`; the CI job does not list musl, so a musl archive is still
  build-it-yourself.
- Resolution still trusts a file's location over its contents: an archive
  mislabelled into `lib/<triple>/` would be used. The `!<arch>` check is in the
  build script, not in the linker.

## 0.10 Phase 12 Item 4 — Cross-Target Link Coverage (2026-11-04)

Phase 12's goal is a linked artifact for every advertised native target with no
host-architecture fallback. Items 1–3 made a missing archive honest, buildable and
shippable; item 4 is the half that proves the two ends fit together, and it is
`tests/native_phase12_cross_link_test.rs` — **8 tests, 8/8 passing on this Windows
host** (`cargo test --test native_phase12_cross_link_test`, 27.26 s).

**Every assertion is on the produced image's bytes, not on the exit code.** The
defect class item 1 exposed was a link that *reported success* while carrying the
wrong runtime, so an exit-code test would have passed on the exact bug this suite
exists to catch. ELF `e_ident`/`e_type`/`e_machine`, the `aot_*` names read out of
`.symtab`+`.dynstr`, PE `Machine`, Mach-O `cputype`/`filetype` and `PT_INTERP` are
decoded by the test itself from the file on disk. `adesh build --target <triple>
--emit=exe` drives the pipeline rather than calling `adeshlink` on a hand-made
object, because the resolver's own search is part of what is being proved. The one
image that is executed is the host-triple control, which is what shows the `aot_*`
definitions those header checks read are reachable rather than merely recorded;
running a cross-built image is Phase 13 and the file says so.

Measured state on this host (archives staged locally; `x86_64-apple-darwin` used an
existing `target/x86_64-apple-darwin/release/libadesh_runtime.a`, which the resolver
reaches because `<triple>/release/` is searched for every triple by design):

| Triple | Outcome |
| :--- | :--- |
| `x86_64-unknown-linux-gnu` | **LINKED** — ELF `e_machine` 62, 8 `aot_*` definitions, 36,208 B |
| `x86_64-unknown-linux-musl` | **LINKED** — ELF `e_machine` 62, 8 `aot_*` definitions, 36,064 B |
| `aarch64-unknown-linux-gnu` | **LINKED** — ELF `e_machine` 183, 8 `aot_*` definitions, 277,416 B |
| `riscv64gc-unknown-linux-gnu` | **REFUSED in codegen** on 2026-11-04 — `ADOB emit error: Adesh CodeGen Error`, before the archive is resolved. **Closed 2026-11-07** (§0.12): the same command now passes codegen and reports `No runtime archive for target riscv64gc-unknown-linux-gnu` |
| `aarch64-apple-darwin` | **REFUSED** — `No runtime archive for target aarch64-apple-darwin` |
| `x86_64-apple-darwin` | **REFUSED at the link** on 2026-11-04 — `error[LNK009]: cannot rebase address 0x100001006`; a dyld fixup target must live in `__DATA_CONST` or `__DATA`. **Closed 2026-11-05** (§0.11): the same command now links |
| `x86_64-pc-windows-msvc` | **LINKED** — PE `Machine` 0x8664, 47,616 B, and the image runs |
| `aarch64-pc-windows-msvc` | **REFUSED** — `No runtime archive for target aarch64-pc-windows-msvc` |

**AArch64 had to be fixed to get there.** With a real `aarch64-linux-gnu` archive
staged, the build failed `error[LNK001]: undefined reference to __str_0`. The shared
lowering fills `NativeModule::string_pool` for every backend and the AArch64 encoder
emits `ADRP`/`ADD` pairs naming `__str_<n>`, but `emit_object` wrote `.text` and
nothing else — x86_64 has always emitted `.rodata`, `.tls` and `.data`. Added
`emit_module_data_sections` to `crates/adesh-codegen/src/targets/aarch64/mod.rs` with
the same layout rules (8-byte alignment for `.tls`/`.data`, one null-terminated copy
per distinct pool string, pool symbols `Local`, TLS/global symbols `Global`), and the
target went from refused-at-the-link to linking. The pin is a unit test —
`test_aarch64_emit_object_defines_the_string_pool` — because the cross-OS link test
needs an archive only a host with a cross `gcc` can produce; 7/7 `aarch64` codegen
tests pass. Note the ordering this suite defends: before item 1 the *same* command
failed at archive resolution, which let a codegen gap hide behind a packaging gap.
`the_aarch64_archive_resolves_so_the_archive_is_never_the_blocker` fails if that
regression returns, and prints `PROMOTED:` with the docs to update once the target
links.

**`x86_64-apple-darwin` reached the Mach-O writer and failed there — but the fault was
in the compiler, not the linker, and that is a correction to this section's original
claim ("a linker bug, not a packaging gap").** Measured §0.11: the address the writer
refused was a pointer the *codegen* had baked into `.text`, and the writer's refusal
was correct — dyld has no fixup it may apply inside `__TEXT`, so accepting it would
have produced an image that dies at launch. Every existing Mach-O test builds its
input objects by hand, so nothing had connected a real source program to that path
before now, and the failure looked like a linker defect because the error named the
writer. It is the blocker recorded for the triple in `TARGET_MATRIX.md`, and it came
before Phase 13's execution work.

**CI wiring.** `.github/workflows/ci.yml` gains a `cross-link` job: `needs:
runtime-archives`, on all three OSes, downloading the
`runtime-archives-*-debug-<run>` artifacts and staging each at
`target/<triple>/debug/` — the first path the resolver searches. It **fails if the
artifact arrives with no archive in it**, because otherwise the suite's own loud
`SKIP:` lines would read as CI doing its job. It also builds the host archive, which
the control test needs and which the cross matrix does not contain for Windows. All
three OSes run it on purpose: linking a Linux image on a Windows or macOS runner, and
a Mach-O image on a Linux runner, is the claim the phase makes. Like
`runtime-archives`, **it has never been dispatched** — pushing or dispatching needs
explicit approval.

**Verification of this step.** `cargo test --test native_phase12_cross_link_test` →
8 passed / 0 failed. `cargo test -p adesh-codegen --lib aarch64` → 7 passed.
`cargo fmt -p adesh-codegen -- --check` and `rustfmt --check` on the new test file →
clean. `cargo clippy -p adesh-codegen --lib` and `cargo clippy --test
native_phase12_cross_link_test` name none of the changed files. The per-triple table
above is the gate test's own `LINKED`/`REFUSED` output from this run, and the suite
prints that table into any CI log.

**Open after this step**

- Neither `runtime-archives` nor `cross-link` has been dispatched, so every non-host
  archive in the table above was built by hand on this machine (the AArch64 one with
  `clang --target=aarch64-unknown-linux-gnu` plus an extracted
  `libc6-dev-arm64-cross` header set). No CI log has produced or consumed one.
- Phase 12's first exit criterion is now target-specific rather than
  archive-specific: `riscv64gc` needed symbol materialization and `ParallelMove` in
  codegen — both landed 2026-11-07 (§0.12), so it now needs only an archive;
  `aarch64-apple-darwin` / `aarch64-pc-windows-msvc` need an archive from a
  job that can build one, and `x86_64-apple-darwin` — which on this date still needed
  its `__TEXT` rebase fixed — has since had it closed and links (§0.11), leaving
  execution as its only gap.
- `riscv64gc` **is** in the CI `runtime-archives` Linux matrix
  (`.github/workflows/ci.yml`, which installs `gcc-riscv64-linux-gnu
  libc6-dev-riscv64-cross`), contrary to what this bullet originally claimed; the job
  has simply never been dispatched. This host could not build one without that cross
  toolchain.
- Nothing yet asserts that a *mislabelled* archive is caught: resolution trusts a
  file's location, and the `!<arch>` magic check lives in the build script, not the
  linker (carried over from §0.9).

## 0.11 Mach-O `LNK009` Closed — `x86_64-apple-darwin` Links a Source Program (2026-11-05)

§0.10 left one target that resolved an archive, reached the link, and still failed:
`x86_64-apple-darwin`. This step fixes that. A hello-world now produces a real Mach-O
executable, and the target's only remaining gap is that nothing runs it.

**What the failure actually was.** The writer refused to rebase `0x100001006`, and once
the refusal named its contributor the answer was immediate: the address was
`.text`+0x6 in the compiler's own ADOB, pointing at `__str_0`. The x86_64 backend
materializes a symbol address as `movabs r64, imm64` with an `Absolute64` relocation,
which is right on PE (a base-relocation directory records absolutes) and right on the
non-PIE ELF images this toolchain emits — and impossible on Mach-O, where the writer
always sets `MH_PIE` and dyld applies rebase fixups only inside `__DATA`/`__DATA_CONST`.
So every source program for the triple failed, not some edge case: the first instruction
a `print` needs is a symbol address. The backend now picks the form per **image**
format, `lea r64, [rip + disp32]` + `PcRelative32` with addend −4 for Mach-O, `movabs`
for PE and ELF. A PC-relative displacement is final at link time, so the image needs no
dynamic fixup at all.

**Why the first attempt did nothing, which is the part worth keeping.** The branch was
originally written against `TargetDescriptor::object_format`, and the fix changed no
behavior and reproduced the identical message. `object_format` names the container this
toolchain *emits* — every triple, darwin included, is `Adob` — so a guard comparing it
to `MachO` cannot fire and fails silently rather than loudly. Image format now comes
from `TargetDescriptor::image_format()`, derived from the operating system the same way
`crates/adesh-codegen/src/target_spec.rs` already derives it, and
`crates/adesh-object/src/target.rs::image_format_comes_from_the_operating_system_not_the_emitted_container`
pins both halves: that `object_format` is `Adob` for all four tested triples, and that
`image_format()` separates them. The renamed `FunctionEncoding::image_format` field
carries a comment saying which descriptor field is the wrong one, because this cost a
full debugging cycle.

**The error was also unactionable.** `LNK009` named an address and a rule but nothing
that produced the address, so it read as a linker defect and pointed investigation at
the writer for a compiler bug. Mach-O rebase records now carry the input object, output
section, offset and symbol, and the refusal prints them:

```
error[LNK009]: cannot rebase address 0x100001006 (`.text`+0x6 in `...hello_23908.adob`,
pointing at `__str_0`): a dyld fixup target must live in `__DATA_CONST` or `__DATA` ...
```

**Measured image** (`adesh build hello.adesh --target x86_64-apple-darwin --emit=exe`):
17,178 bytes, `MH_MAGIC_64`, `cputype` `0x01000007`, `cpusubtype` `0x80000003`
(`CPU_SUBTYPE_X86_64_ALL|LIB64`), `filetype` `MH_EXECUTE`, `MH_PIE` set in `flags`.
Segments `__PAGEZERO`/`__TEXT`/`__DATA_CONST`/`__DATA`/`__LINKEDIT`; sections `.text`
at `0x100001000`, `.rodata` at `0x100002000`, `__got` at `0x100003000`; 16 symbols
including `main` at `0x100001000` and `aot_print_cstr` at `0x100001100`, with `_write`
and `__exit` routed through libSystem. The archive contributed the `aot_*` runtime, so
this is the same Phase 12 resolution path the Linux links use.

**Correctness, not just success.** A link that stops failing is not proof the pointer is
right, so the image was decoded rather than trusted. `main` opens
`55 | 48 89 e5 | 48 8d 0d f5 0f 00 00` — `push rbp`, `mov rbp, rsp`, then
`lea rcx, [rip+0xff5]` at `.text`+4. Instruction end `0x10000100b` + `0xff5` =
`0x100002000` = `.rodata`+0, whose bytes are `lnk009 probe` — the program's own string,
exactly. As a control, the same source built for the host triple prints
`lnk009 probe`, so the two paths agree on the value the linker computed.

**Verification of this step.**
`cargo test --test native_phase12_cross_link_test` → **9 passed / 0 failed**, the new
test being `the_mach_o_image_needs_no_fixup_inside_text`: it requires the link (a
failure prints the LNK009 diagnosis and the codegen site to fix), asserts the header
matches the triple, and asserts `MH_PIE` is still set so nobody "fixes" the error by
dropping position independence. Its non-vacuity was checked directly — reverting the
guard to `object_format` makes it fail with the original
`cannot rebase address 0x100001006 ... pointing at __str_0`. Unit pins:
`a_symbol_address_is_pc_relative_only_on_mach_o` (both encoding arms, byte-exact, with
the −4 addend and the disp32 field offset) and the `image_format` test above.
`cargo test -p adesh-codegen` → 89 + 17 passed; `cargo test -p adesh-object` → all
passed; `cargo test -p adesh-linker` → 56 + every integration suite passed, including
`macho_dyld_binding_test.rs`, which decodes the rebase and bind streams the changed
layout records feed; `cargo test --test native_phase8_tls_ehframe_test --test
phase_7_integration` (the other two suites that touch darwin) → 8 + 19 passed.
`cargo fmt` and `cargo clippy -p adesh-object -p adesh-codegen -p adesh-linker
--all-targets` are clean.

**Open after this step**

- The Mach-O image has never been executed. It is parsed back, and that is the whole of
  its verification, so the triple stays Tier 2 by this file's own rule. A macOS runner
  must build, run and assert its output, and check a dyld-bound import and a TLV access.
- `aarch64-apple-darwin` still stops at archive resolution. Checked so the same class of
  bug is not waiting there: the AArch64 backend emits no `Absolute64` relocation at all,
  so its blocker is only the archive no job has built.
- Neither `runtime-archives` nor `cross-link` has been dispatched, so the Apple archive
  this used is a hand-built `target/x86_64-apple-darwin/release/libadesh_runtime.a`.
- PE and ELF still take the `movabs` path. If an ELF link ever becomes PIE-by-default,
  an absolute pointer in `.text` breaks the same way: this toolchain's ELF layout turns
  every `Absolute64` in an alloc section into an `R_X86_64_RELATIVE`, including one in
  code, which a loader cannot write into an execute-only segment. Measured not
  reachable today — `x86_64-unknown-linux-gnu` produces `e_type` 2 (`ET_EXEC`,
  fixed-base), so no dynamic relocs are emitted for it at all — but it is the same
  defect one flag away.

## 0.12 RISC-V Passes Codegen — Symbol Materialization, `ParallelMove`, and a Silent Relocation Downgrade (2026-11-07)

Phase 12 exit criterion 1 names two triples that must link a source program:
`riscv64gc-unknown-linux-gnu` and `aarch64-apple-darwin`. This step closes the RISC-V
*backend* half. The triple still does not link on this host, and the reason is now
packaging rather than codegen — which is the distinction the phase is written against.

**What was missing.** Three things, all in `crates/adesh-codegen/src/targets/riscv/mod.rs`:

- A `Move` whose source is `MachineOperand::Symbol` had no arm, so the first string
  literal in any program aborted encoding. It now emits
  `auipc rd, %pcrel_hi(sym)` + `addi rd, rd, %pcrel_lo(sym)` with `RiscV_PcrelHi20`
  (addend 0) and `RiscV_PcrelLo12I` (addend 4) relocations.
- `ParallelMove` had no encoding either, and an unresolved one reaching the encoder was
  a silently dropped instruction. `generate_function_with_relocs` now expands it through
  `ParallelMoveResolver::for_riscv64()` before encoding. The scratch pool is t0/t1/t2
  (x5–x7): they are the ABI's caller-saved temporaries, the encoder already clobbers
  them for immediate and address synthesis, and they are the only GPR scratch ids below
  16 — `PhysicalRegister::class` reports `Float` for ids 16..31, so a higher pool entry
  would never be selected for an integer cycle. Reserved: ra, sp, gp, tp, s0/fp.
- `emit_object` emitted no `.rodata`, so the `__str_<n>` the new pair names would have
  been an undefined reference — the exact `LNK001` AArch64 hit on 2026-11-04. The
  data-section emitter is now shared (`targets::emit_module_data_sections`) instead of
  duplicated; AArch64 calls the same function and its local 87-line copy is gone.

**The `+4` addend is the part worth keeping.** RISC-V defines `%pcrel_lo(sym)` relative
to the `AUIPC`, but `linker/src/relocation.rs` computes `S + A − place_va` for *each*
relocation using its own address. For an adjacent pair the `ADDI` is four bytes past its
`AUIPC`, so codegen passes `addend = 4` on the LO12 to cancel the gap. Nothing in the
object format enforces this, and a wrong pair still links — it just loads the wrong
address at run time. The compensation holds only while the pair stays adjacent and
uncompressed; the backend emits no RVC, so it does today.

**Measured on linked image bytes**, not object bytes
(`linker/tests/riscv64_pcrel_symbol_pair_test.rs`, 3 tests, no runtime archive needed —
`riscv64gc-unknown-none-elf` links statically and the linker synthesizes `_start`):

| Measurement | Value |
| :--- | :--- |
| `.text` / `.rodata` virtual addresses | `0x401000` / `0x402000` (delta `0x1000`) |
| Pairs decoded | 17, spanning a `0x1080` delta range — every low-12 residue |
| Exact reconstructions | 17/17 (`auipc_va + sext20(hi20)<<12 + sext12(lo12) == symbol_va`) |
| Pairs with `lo12` bit 11 set | 8 (indices 8–15), so `hi20` rounds up past the true delta |
| Rounding example | pair 8: delta `0x1840` = `0x2000` + sign-extended `0x840` (−1984) |
| A/B with LO12 addend 0 | still links, still well-formed instructions, lands 4 bytes low |
| Backward reference (`.text+0x2000` → `main` at `.text+0`) | `hi20 = -2`, `lo12 = 0`, exact |

The A/B is what makes the `+4` load-bearing rather than incidental: without it the
failure is invisible at link time. The test also asserts the fixups did not clobber the
`AUIPC` opcode/rd or the `ADDI` opcode/rd/rs1, and that section GC kept both sections.

**A silent-corruption bug found on the way.** The first version of that test built its
object with the linker's own `ObjectWriter` and failed with `relocation at 0x84 exceeds
section size 0x88` — a 4-byte relocation being bounds-checked as 8 bytes. Cause:
`AdobV2::encode` maps every relocation kind outside its table to id 0 (`Absolute64`) via
`_ => 0`, `decode` maps unknown ids back to `Absolute64` via `_ => Absolute64`, and the
table had **no RISC-V entries at all**. This is not test-only: `adeshlink strip`
(`linker/src/main.rs`) re-encodes an ADOB object through this codec while preserving
`sec.relocations`, so stripping a RISC-V object turned every PC-relative fixup into an
8-byte absolute one and the result still linked, just wrong. Ids 30–33 (the authoritative
universal-ADOB ids for `RiscV_Call`/`PcrelHi20`/`PcrelLo12I`/`PcrelLo12S`) now round-trip,
and both catch-alls refuse with `LNK008` naming the kind or id instead of downgrading.
Kinds with no assigned id are refused rather than given a newly invented persisted id —
that is a format decision, not a bug fix. The image test uses `adesh_object::AdobWriter`,
the production encoder, so it travels the path real codegen output takes.

**Measured CLI promotion.** `adesh build hello.adesh --target riscv64gc-unknown-linux-gnu
--emit=exe` previously reported `unsupported machine instruction Move { dst:
Register(Physical(PhysicalRegister(5))), src: Symbol("__str_0") }`. It now reports
`No runtime archive for target riscv64gc-unknown-linux-gnu` with the searched paths and
`scripts/build-runtime-archives.sh --profile debug --targets …`. The cross-link suite's
expectation was rewritten to match
(`riscv64gc_passes_codegen_and_stops_at_the_runtime_archive`), and its two loops that
excluded `RISCV_TRIPLE` on the grounds that "codegen refuses it, so no archive can make it
link" no longer exclude it — the exclusion had outlived its justification.

**Verification** (Windows x86-64 host, debug):

| Suite | Result |
| :--- | :--- |
| `cargo test -p adesh-linker` | all green — 59 lib tests (4 ADOB codec) plus every integration suite, including the 3 new image tests |
| `cargo test -p adesh-codegen` | **107 passed**, 0 failed |
| `cargo test --test native_phase11_codegen_loudness_test` | **20 passed** — 5 new RISC-V tests (symbol pair, parallel move, cycle break, indexed-source refusal, string pool) |
| `cargo test --test native_phase12_cross_link_test` | **9 passed**, prints `PROMOTED: riscv64gc-unknown-linux-gnu passes codegen` |
| `cargo test --test native_phase7_riscv64_e2e_test` | **5 passed** |
| `cargo fmt -p adesh-linker -p adesh-codegen --check`, `rustfmt --edition 2024 --check tests/native_phase12_cross_link_test.rs` | clean |
| `cargo clippy -p adesh-linker -p adesh-codegen --all-targets` | clean |

The loudness gate needed an honest edit rather than a weakened assertion:
`riscv64_rejects_every_unencodable_instruction` had pinned `ParallelMove` as unencodable,
so once it encoded, the gate failed. `ParallelMove` was removed from the refusal list and
replaced by positive tests that pin the expansion and the cycle break
(`mv_pairs == [(5,11),(11,10),(10,5)]`, i.e. the scratch really is used).

**What this does not claim.** No RISC-V program has been executed. There is no
`riscv64gc-unknown-linux-gnu` runtime archive on this host and no qemu anywhere on it;
building the archive needs a cross C toolchain because `crates/adesh-runtime/build.rs`
compiles `native_output.c` for the target. The CI `runtime-archives` matrix already
installs `gcc-riscv64-linux-gnu` and `libc6-dev-riscv64-cross` but has never been
dispatched, and dispatching it needs the user's approval. `aarch64-apple-darwin`, the
other half of exit criterion 1, still needs a macOS/SDK build of its archive. RISC-V
therefore stays **emission-tested and image-relocation-tested, not execution-verified**,
and its tier label does not move.

## 0.13 Phase 12 verification follow-up (2026-11-08)

- Kali WSL now has GCC cross toolchains for AArch64 and RV64, QEMU 11.1.0,
  and Rust cross targets. The RV64 runtime archive built from committed source
  is 44,077,682 bytes with 104 defined `aot_*` symbols and RV64 object members;
  it is staged under `target/riscv64gc-unknown-linux-gnu/debug/`.
- This closes archive availability locally, not source linking. The real CLI
  exposed compressed ELF relocations incorrectly decoded as ABS64. Two-byte
  RVC branch/jump fixups and ELF/ADOB mappings now pass six focused tests.
  NONE/RELAX markers patch no bytes; other unsupported RISC-V kinds fail LNK008.
  ADD/SUB relocations for 8/16/32/64-bit fields now implement endian-aware wrapping
  read-modify-write semantics; all eight focused tests pass. The real source-link
  retry advances past ADD64 and stops at unsupported relocation type 60 at offset
  `0x10b`. The cross-link test permits this loud failure: its passing assertion is
  not a successful link. No RISC-V source image has been execution-verified.
- Full linker regression attempts were blocked by Windows LNK1104 executable
  locks. The six focused tests ran; the full suite must not be recorded as passed.
- CI run 42396244918 failed: archive jobs inherited `RUSTC_WRAPPER=sccache`
  without installing it, while check jobs failed formatting. The local workflow
  now scopes sccache to the job that installs it; that change has not been
  verified by a new CI run. No Apple archive evidence was produced.
- Windows packaging produced a ZIP and installer and passed its staged toolchain
  check, with flat and per-triple runtime archives present. However, an earlier
  linker compilation failed with nine argument-count errors, so this is not a
  clean release. The packaging script now checks every Cargo build exit status
  and frontend install/build failures before staging. A PowerShell harness
  verified parsing, a rejected mock Cargo exit 23, and an accepted exit 0.
  The payload smoke test now passes: the packaged compiler, invoked from its
  distribution directory, builds a 47,616-byte AMD64 PE that prints
  `phase12 packaged runtime`. Flat and per-triple runtime copies are identical:
  15,305,560 bytes, SHA-256
  `f557f97de29950d07a44be93d33d4122c2d98c2903cb5754dadd4e63889bbcd7`.
  A fresh successful build remains required; this smoke test does not establish
  that the bundled linker matches current source.

Phase 12 remains open. Phase 13 now has local PE DLL execution coverage (§0.14);
its CI execution gate remains open. Phase 14 has not started.

## 0.14 Linker target safety and PE DLL execution (2026-11-12)

- IA-32 relocations now select `X86Arch`, which refuses them with `LNK008`
  naming the missing handler instead of applying x86-64 semantics.
  `phase11_x86_handler_refusal_test` passes both tests. This does not implement
  IA-32 linking; objects without relocations can still bypass the handler.
- Shared PE images no longer inherit the executable entry fallback. The
  linker selects an explicit entry or `_DllMainCRTStartup`,
  `DllMainCRTStartup`, then `DllMain`, requiring executable code. With no
  initializer it writes `AddressOfEntryPoint = 0`. Missing explicit entries
  and data-symbol entries fail with `EntryPointNotFound`.
- `linker/tests/phase13_pe_dll_test.rs` builds a DLL via the real
  `adeshlink --shared` CLI, loads it with `LoadLibraryW`, resolves `probe`
  with `GetProcAddress`, and asserts 42. A simultaneous copy verifies base
  relocation of an absolute data pointer. Further linked fixtures assert
  process-attach initialization, custom initializer selection, and load
  rejection when DllMain returns FALSE. Loader execution is isolated with a
  30-second timeout.
- Local Windows result: full `cargo test -p adesh-linker` passes, including
  5 PE DLL tests (the ignored loader child is run by its parent). Linker fmt
  passes. Linker all-target/all-feature clippy exits successfully with one
  `unnecessary_mut_passed` warning in `lto_promoted_runtime_probe.rs`.
  Workspace fmt fails on files outside the linker; workspace all-target,
  all-feature clippy fails on `clippy::approx_constant` in
  `crates/adesh-runtime/tests/stream_io_endianness_tests.rs:147`.
  These unrelated files were not changed for this work.
- The Windows CI job now names the DLL suite. It has not been dispatched,
  so this is local linker/CLI execution evidence, not a CI completion claim
  or source-language shared-library coverage. Mach-O dylib execution remains
  unverified. JIT work remains parked.

## 0.15 AArch64 ELF startup execution (2026-11-12)

Phase 13 linker-level execution has started. This does not complete the
source-language AArch64 execution suite or promote the target from Tier 2.

- QEMU exposed two real `_start` encoding defects in
  `linker/src/elf/aarch64.rs`: the purported `ldr x0, [sp]` used X0 as its
  base (`F9400000`), and the purported `argc * 8` used a shift of 1 rather
  than 3 (`8B000422`). They are now `F94003E0` and `8B000C22`.
- Regression evidence: both new instruction-field tests failed before the
  fix. The original linked image crashed with target SIGSEGV. Correcting
  only the load reached `main` but returned the fixture's bad-envp status
  84. Correcting both passes all three argument cases, prints exactly
  `aarch64 startup ok\n`, and exits 37.
- `linker/tests/phase13_aarch64_exec_test.rs` assembles a real GNU ELF input,
  links through `adeshlink --target=aarch64-unknown-linux-gnu --static`,
  and executes under `qemu-aarch64`. The fixture independently checks
  argc/argv against the initial stack, derives envp by walking argv to its
  null terminator, finds an injected environment sentinel, and verifies
  16-byte stack alignment and syscall output. Cases have zero, one and
  seven extra arguments, including spaces and quotes.
- `linker/tests/support/foreign_exec.rs` provides bounded execution and
  stdout/stderr capture on Linux and Windows/WSL. Local missing tools print
  `SKIP`; `ADESH_REQUIRE_FOREIGN_EXEC=1` makes missing tools fatal.
  `ADESH_TEST_WSL_DISTRO=kali-linux` selects the local WSL distribution.
- Validation: the QEMU test passes from both a Windows test binary through
  WSL and a native Linux build inside Kali WSL, each with required execution
  enabled. Full Windows `cargo test -p adesh-linker` passes (62 library
  tests plus all integration suites); an initial attempt hit an LNK1104
  executable lock and the retry passed. Both local-skip and required-failure
  behavior were exercised with an intentionally nonexistent WSL distribution.
  Linker fmt passes; the new execution test passes clippy with `-D warnings`.
  All-target/all-feature linker clippy exits 0 with the existing probe-test
  `unnecessary_mut_passed` warning. Workspace fmt still fails outside the
  linker; workspace clippy still fails on the runtime test's approximate PI
  constant at `crates/adesh-runtime/tests/stream_io_endianness_tests.rs:147`.
  Standalone CI YAML parser validation was unavailable (PyYAML not installed).
- The independent `foreign-linker-execution` CI job installs the AArch64
  assembler and QEMU and requires the test to execute, not skip. It has
  not been dispatched. No runtime archive is needed for this freestanding
  linker fixture. Adesh-source execution, FP/SIMD stack lowering, and
  AArch64 dynamic-link/TLS execution remain open. JIT is out of scope.

## 0.16 AArch64 source execution and comparison fix (2026-11-12)

- `tests/native_phase13_aarch64_exec_test.rs` drives the real CLI from source
  through native codegen, target runtime resolution and ELF linking, then
  executes under QEMU with the target libc sysroot. Four fixtures cover print
  output, main returning 42, arithmetic/nested calls returning 50, and a loop
  returning 55. Each runs in default and `--fast` modes (eight executions).
  Headers assert ELF64/AArch64/ET_EXEC and the target `PT_INTERP`.
- The loop exposed inverted comparison results: CSET aliases CSINC with the
  opposite condition. The encoder now XORs the condition with 1. Before the
  fix the default loop returned 0 and fast mode failed to finish. Both now
  return 55. The new unit test failed before the fix and passes afterward;
  it checks all 14 condition variants across three destination registers
  against architectural words, including `CSET X0, EQ = 0x9A9F17E0`.
- Local required execution: `ADESH_TEST_WSL_DISTRO=kali-linux` and
  `ADESH_REQUIRE_FOREIGN_EXEC=1`, four tests passed in 40.42 seconds, no skips.
  The first Cargo run built the fixed compiler and harness successfully but
  skipped execution in the default WSL distribution. A later Cargo rebuild
  encountered concurrent config edits with missing `native_jit_engine`
  fields. Required execution therefore used the already-built harness and
  fixed compiler directly. Those unrelated config/JIT changes were not edited.
  A fresh Cargo retry on 2026-11-13 remains blocked by concurrent CLI changes:
  `src/toolchain/cli/args.rs:301` calls `.next()` on `&[String]` (E0599).
  The earlier eight-execution result is not a successful build of that later tree.
- Validation: codegen library 93 passed; phase 6 AArch64 7 passed; phase 7
  AArch64 2 passed; full linker suite passed (62 library tests and integration
  suites, including PE DLL loading). Changed AArch64 files pass rustfmt.
  Scoped codegen/linker all-target/all-feature clippy exits 0 with warnings
  confined to parked JIT code and the existing LTO probe. Workspace fmt still
  fails outside these files. Workspace clippy still fails on
  `clippy::approx_constant` in runtime `stream_io_endianness_tests.rs:147`.
- The required `foreign-linker-execution` CI job now stages an AArch64
  runtime and installs target libc before running the source suite. Local
  missing runtime/sysroot/tools print SKIP; required CI mode makes them fatal.
  CI has not been dispatched, so Phase 13 and Tier 2 remain unchanged.
  FP/SIMD stack access, broader dynamic-link/TLS execution, and other target
  execution suites remain open. The earlier root cdylib duplicate-runtime
  symbol blocker was not addressed; JIT stays out of scope.

## 0.17 AArch64 FP/SIMD stack transfers (2026-11-13)

- The encoder now emits S/D/Q `LDR`/`STR` for 4/8/16-byte accesses instead of
  rejecting every FP/SIMD stack load/store. GPR accesses also honor their
  1/2/4/8-byte widths rather than always transferring eight bytes. Unsupported
  widths, non-register operands and non-frame/indexed addresses remain loud
  errors. Existing Move slot forms retain their 64-bit GPR contract.
- Slots still resolve from X29 to SP using the allocated frame size. Aligned
  offsets use the width-scaled unsigned imm12; unaligned, negative and large
  offsets materialize an address through reserved IP0/IP1. This exposed and
  fixed a second miscompile: large address formation used the shifted ADD
  form, where register 31 means XZR. It now uses extended ADD with SP.
- `test_aarch64_fp_stack_access_widths_and_addressing` failed on the original
  encoder, then passed after the fix. It pins S/D/Q opcode words, registers
  V0/V15/V30/V31, the maximum scaled immediate, unaligned/negative offsets
  and a beyond-range offset. Invalid-width tests assert named errors.
- `crates/adesh-codegen/tests/aarch64_stack_exec.rs` passes in required mode
  through Kali WSL/QEMU: nine exact-bit roundtrips (S/D/Q, small/unaligned/
  large frames) plus the production allocator's 40-value scalar FP spill path,
  summing forty 2.0 values to 80.0. GNU-assembled code seeds and independently
  checks both 64-bit vector halves and SP restoration. Emitted ADOB is linked
  through the native linker; no target runtime archive or root compiler build
  is needed for this focused test. The CI foreign-execution job now names it.
- Validation: `cargo test -p adesh-codegen` passes (95 unit tests, the QEMU
  integration test, and 17 existing integration tests). Existing root suites:
  loudness 20, AArch64 phase 6 seven, phase 7 two, all pass. A fresh real CLI
  build and all four source QEMU cases pass in default/fast modes (30.21 seconds
  execution). The earlier CLI E0599 build blocker is no longer present in this
  tree; its concurrent fix was not part of this change.
- Scoped all-target/all-feature clippy exits 0 with only existing JIT warnings.
  Touched Rust files pass rustfmt. Workspace fmt still fails outside these
  files; workspace clippy fails at the existing approximate PI constant in
  `crates/adesh-runtime/tests/stream_io_endianness_tests.rs:147`. CI was not
  dispatched, no tier was promoted, and unrelated JIT/CLI edits were preserved.
- Remaining at this checkpoint (vector spills closed in §0.18): full vector spill rewriting and 16-byte allocator slots; the
  existing vector-stack refusal test now reaches that specific error rather
  than stopping at an FP reload. S-register transfers are not a claim that
  FP32 arithmetic is implemented (arithmetic selection still uses D forms).
  Full FP/SIMD call preservation and broader source/GOT/TLS coverage remain
  open. This is a scoped Phase 14 lowering fix, not completion of Phases 13/14.

## 0.18 Full-width vector spills and typed NEON arithmetic (2026-11-13)

- The shared allocator infers spill widths from vector/memory operations and
  parallel moves, propagates widths through copy chains, and allocates aligned
  16-byte slots for 128-bit values, including evicted intervals. Spill class
  comes from the function's virtual-register metadata, not the access width.
  Allocation verification uses the target register file instead of x86 IDs.
- Vector operands now reload into distinct scratch registers and every spilled
  definition writes back. This also covers scalar/vector Load destinations and
  Store sources. Register copies preserve all 128 bits. x86 uses MOVUPS for
  16-byte spill transfers; its assembly printer mirrors the encoder.
- AArch64 reserves V30/V31 for spills and avoids V8..V15 in allocation rather
  than treating their partially preserved ABI state as full-vector saves.
  FP/SIMD values live across calls spill conservatively. The execution oracle
  checks D8..D15 and SP preservation, and destroys all caller-saved vectors
  inside a real call before checking restored four-lane results.
- The new floating-vector execution fixture first exited 91: VectorAdd had
  selected integer ADD even for v4f32. Add/sub/mul now distinguish v4f32 from
  v4i32, emitting FADD/FSUB/FMUL for floats. Other lane types for these three
  operations are named errors, not implicit v4i32 encodings.
- GNU-assembled oracles and QEMU verify forty live vectors on AArch64 and
  x86-64, repeated updates of spilled destinations, aliased operands, all four
  result lanes, and AArch64 multiply/subtract and call preservation. The ADOB
  artifacts go through the native linker. Existing S/D/Q and scalar tests stay.
  CI's required foreign-execution job names both integration suites, but has
  not been dispatched. No target tier is promoted.
- Validation: `cargo test -p adesh-codegen` passes 102 unit and 19 integration
  tests. AArch64 phase 6 (7), phase 7 (2), loudness (20), and existing x86
  execution/SIMD (4) tests pass. All four real CLI fixtures pass in default/fast modes
  (eight QEMU executions). Scoped all-target/all-feature clippy passes with
  only unrelated JIT warnings; touched files pass rustfmt. Workspace formatting
  still differs outside this change, and workspace clippy stops on the existing
  approximate PI constant in
  `crates/adesh-runtime/tests/stream_io_endianness_tests.rs:147`.
- Remaining at this checkpoint (binary FP32 arithmetic closed in §0.19):
  scalar FP32 arithmetic, wider vector/type coverage, source-level
  SIMD ABI conformance, GOT/TLS and required CI execution. This does not
  complete Phase 14. Unrelated JIT/CLI work is preserved.

## 0.19 Width-correct scalar FP32/FP64 arithmetic (2026-11-13)

- AArch64 FAdd/FSub/FMul/FDiv previously ignored `size` and always selected
  D-register instructions. They now select S encodings for four bytes and
  D encodings for eight bytes. Other widths return a named `CodegenError`,
  rather than silently using FP64. Non-FP registers and unreloaded operands
  still fail loudly.
- Regression proven before the fix: both width/refusal unit tests failed;
  `aarch64_scalar_fp_exec` linked successfully but exited 92 under QEMU.
  All pass after the fix. Encoding tests cover low, middle and highest FP
  register IDs. Refusal tests cover all four operations, invalid widths
  including 0/2/16/255, and invalid source/destination forms at both precisions.
- `crates/adesh-codegen/tests/aarch64_scalar_fp_exec.rs` emits ADOB, links it
  with an independent GNU-assembled oracle through the native ELF linker,
  and executes under QEMU. Four operations at two precisions over nine input
  pairs produce 72 result-bit and FPSR comparisons. Cases include finite
  arithmetic, overflow, underflow, subnormal values, signed zero, division
  by zero, infinities, NaN payloads and inexact rounding (FPCR = 0).
  FP32 inputs have poisoned upper halves, so an accidental D instruction
  cannot masquerade as S arithmetic. SP and zeroed upper result bits are
  checked. A production-allocator fixture forces spills for forty FP32
  values and checks their sum, 60.0.
- Validation: `cargo test -p adesh-codegen` passes 105 unit and 20 integration
  tests, including all three required QEMU suites. Root loudness (20),
  AArch64 phase 6 (7), phase 7 (2), and four source tests pass; source tests
  execute default/fast builds, eight runs. Scoped all-target/all-feature
  clippy passes with only unrelated JIT warnings. Touched Rust files pass
  rustfmt. Workspace fmt still differs outside this change; workspace clippy
  still fails at the existing runtime PI approximation test, line 147.
- The required foreign-execution CI job names `aarch64_scalar_fp_exec`.
  It has not been dispatched, so no tier is promoted. FP negation,
  comparisons and conversions remain refused; source-level FP/aggregate/
  variadic ABI conformance, wider vectors and GOT/TLS execution remain open.
  This closes one Phase 14 lowering gap, not the whole phase.

## 0.20 Desktop execution hardening (2026-11-13)

- **Mach-O signature mapping (both architectures).** The writer sized
  `__LINKEDIT` before the ad-hoc signature was appended, so the signature lay
  outside the segment's file and VM range. The writer now includes the 16-byte
  alignment padding and the exact signature size before encoding the segment
  commands, so the hashes cover the final header. Regressions
  `x86_64_code_signature_is_inside_linkedit` and
  `aarch64_code_signature_is_inside_linkedit` in
  `linker/tests/macho_dyld_binding_test.rs` failed before the fix (segment end
  8,233 vs file end 8,410; 32,809 vs 33,178) and pass now. They cover small and
  2 MiB images and independently re-hash every 4 KiB page.
- **Target-specific output names.** `adesh build --target` chose
  `.exe`/`.obj`/`.lib`/`.dll`/`.asm` and the `lib` prefix from the build host.
  They now follow the target OS. Pinned by
  `tests/native_desktop_output_paths_test.rs` (3 tests).
- **Runtime isolation.** The linker always added an automatic `adesh_runtime`
  search, even when the compiler had passed the target runtime explicitly. On a
  Windows host, a Linux link pulled in the Windows archive and failed with 127
  Win32 undefined symbols. Now an explicit runtime is never supplemented, a
  cross link gets no automatic runtime, and `-ladesh_runtime` with `-L` still
  works. Pinned by `explicit_runtime_is_not_supplemented_by_an_automatic_runtime`
  in `linker/tests/aot_runtime_linking_regression_test.rs` (failed before the fix).
- **Desktop corpus.** `tests/native_desktop_exec_test.rs` builds through the
  real CLI in default and `--fast` mode, checks image headers, then executes
  print, exit status, nested calls, loops, nine runtime calls in one frame, a
  capturing closure, short-circuit order, defer with return, and ten-argument
  stack passing. On macOS it runs `codesign --verify --strict` on the exact
  image the CLI wrote, without re-signing. Missing tools fail rather than skip.
- **Validation.** Windows x86-64: 9/9 desktop cases (18 executions) and 3/3
  output-name tests pass. Mach-O suite 12/12, linker lib 62/62, PE DLL 5 pass,
  runtime-linking regression 6/6. Linux x86-64 through WSL (kali-linux, freshly
  staged runtime, `ADESH_DESKTOP_TEST_TARGET=x86_64-unknown-linux-gnu`): 9/9
  cases pass, 18 executions. One case first failed before building anything,
  because the 20-second WSL tool probe timed out on a cold start; it passed on
  rerun. Native Linux CI runs the host loader and does not use that probe.
- **CI.** New `desktop-execution` job on `windows-latest`, `ubuntu-22.04`,
  `macos-15-intel` (x86-64 Mach-O) and `macos-15` (arm64 Mach-O), independent
  of the fmt/clippy gate. First run,
  [43579539399](https://github.com/adeshlang/adeshlang/actions/runs/43579539399)
  on `5cec5a7`, executed nothing, so no tier is promoted. Three desktop jobs
  failed to compile `tests/native_desktop_output_paths_test.rs`, which still
  imported the renamed `BuildConfig` (now `AotBuildConfig`). The arm64 macOS
  desktop job, both runtime-archive jobs and the AArch64 QEMU job failed
  building `adesh-runtime` for AArch64: the newly added JIT page allocator
  (`crates/adesh-runtime/src/platform/jit_mem.rs`) called
  `libc::sys_icache_invalidate` and `std::arch::aarch64::__clear_cache`, neither
  of which exists. It now runs the architectural `DC CVAU`/`IC IVAU`/`DSB`/`ISB`
  sequence (line sizes from `CTR_EL0`), which needs no external symbol. The
  aarch64 Linux runtime builds again in WSL, and a probe that rewrites,
  re-seals and calls code returns the new value under `qemu-aarch64`. The
  `checks` jobs still fail on existing formatting differences in JIT files.
- **Still open.** No Mach-O image has run under dyld on this host. Phase 16
  structural hardening (data imports, dylib `install_name`/`LC_RPATH`, export
  trie ABI names, `__DATA_CONST`, ad-hoc signature identifier) is implemented
  and CI-wired via `linker/tests/macho_phase16_hardening_test.rs` (2026-11-21);
  host TLV/`dlopen`/`codesign -v` under real dyld remain open, as do the Linux
  unwinder test and a dedicated musl job.

## 0.21 RISC-V links and runs a source program (2026-11-16)

`riscv64gc-unknown-linux-gnu` now **links a source program and executes it**.
A hello-world (`print("phase12 cross link");`) cross-builds through the real CLI
(`adesh build --target riscv64gc-unknown-linux-gnu --emit=exe --fast`) to a
**28,608-byte ELF64** (`e_machine` 243) and runs under
`qemu-riscv64 -L /usr/riscv64-linux-gnu` in Kali WSL. Measured stdout is
byte-exact: `70 68 61 73 65 31 32 20 63 72 6f 73 73 20 6c 69 6e 6b 0a`
("phase12 cross link\n", **19 bytes**), exit **0**. This is the first RV64
execution measurement; it supersedes the "no RV64 execution is verified" claim
in §0.13.

Three fixes turned the archived runtime + codegen into a running image:

- **`RiscV_Call` width is 8, not 4.** A RISC-V call is an AUIPC+JALR pair
  (8 bytes). `crates/adesh-object/src/relocation.rs` defaulted the kind to a
  4-byte width, so the linker patched half of each call site. The default width
  match now groups `RiscV_Call` with the 8-byte kinds; the ADOB roundtrip test
  asserts the per-kind width (`riscv_relocation_kinds_survive_an_encode_decode_roundtrip`).
- **RISC-V calling convention in lowering.** `FunctionLoweringContext` in
  `src/backends/native/lower.rs` special-cased only AArch64 and let RISC-V fall
  through to `SystemVX64CallingConvention`, whose argument registers are
  RDI=x7/RSI=x6 — on RISC-V those are `t2`/`t1`, so `aot_print_cstr` received
  its arguments in the wrong registers (qemu segfaulted with `a0=1`). Both
  call-convention matches now select `RiscVCallingConvention` for
  `RiscV64`/`RiscV32`, marshalling arguments into `a0`/`a1` (x10/x11).
- **`PCREL_LO12` pairs with its `PCREL_HI20` target.** GCC archives use the
  psABI label convention: a `LO12_I/S` relocation names a *local label at the
  paired AUIPC* (addend 0), so the correct value is
  `low12(HI20_target + LO12_addend − label_VA)`. The generic `S+A−P` handler
  subtracts the LO12's own PC (label+4) instead, landing 4 bytes low — the
  newline pointer resolved to `0x402098` (`addi s2,s2,-4`) and printed `0x88`
  rather than the `\n` at `0x402018`. `linker/src/layout.rs` now builds a map of
  HI20 place→target VAs per merged section and intercepts a LO12 whose symbol
  resolves to a paired AUIPC, applying `apply_riscv_pcrel_lo12_pair`
  (`linker/src/relocation.rs`). After the fix the disassembly shows
  `addi s2,s2,-132 # 402018`. Adesh-native ADOB objects emit LO12 against the
  target directly with a compensating `+4` addend; unmatched LO12s fall through
  to the generic handler, so that convention is preserved.

**Verification (measured this revision).**
`linker/tests/riscv_compressed_relocation_test.rs` **17/17**, including two new
regressions: `pcrel_lo12_pair_uses_hi20_target_not_lo12_pc` (helper arithmetic
for I- and S-forms, addend handling, short-buffer refusal) and
`pcrel_lo12_label_convention_links_to_hi20_target` (a full `Linker::link` of a
custom HI20+LO12 ELF whose LO12 must equal `low12(target − label)`, not the
unpaired `0xffc`). `tests/native_phase12_cross_link_test.rs` **9/9**. The
no-host-fallback test (`a_cross_build_does_not_fall_back_to_the_host_build_tree`)
was fixed to hide **every** resolver candidate — Cargo parks a hashed
`deps/libadesh_runtime-<hash>.a` copy that the resolver also searches, so hiding
only the top-level archive left a foreign-arch copy and the link still succeeded
on a dev box with a build tree. Hiding all copies reproduces the loud
"No runtime archive for target" refusal (verified by hand before the fix).
`aarch64-unknown-linux-gnu` cross-links (277,416-byte ELF, `e_machine` 183).

**Tier and scope.** The RV64 run is a **local manual QEMU measurement**, not yet
a checked-in execution suite or CI job, so `riscv64gc` stays **Tier 2** under the
verification rule (Tier 1 requires a checked-in test/CI that runs the artifact).
Phase 13 adds the qemu harness (`tests/support/foreign_exec.rs`) and the
aarch64/riscv64/macho execution suites. **Superseded by §0.22:** the RV64
execution suite is now checked in and wired into CI.

**Still open for RISC-V beyond hello-world.** `stack_pointer_reg`/
`frame_pointer_reg` in `lower.rs` still fall through to x86 RSP(x4)/RBP(x5) for
RISC-V (need sp=x2/s0=x8), so programs with locals or stack arguments are not yet
correct; `RiscVCallingConvention` does not separate FP argument registers;
spilled atomic operands, indexed `Load`/`Store` and vector load/store are refused
rather than encoded. The full `adesh-linker` suite remains unverified on this
Windows host (LNK1104 file-lock storms); only the focused suites above are
claimed.

## 0.22 RISC-V source execution suite + integer return-register fix (2026-11-16)

Phase 13's RISC-V qemu harness is now **checked in and wired into CI**, turning
the §0.21 manual measurement into a repeatable suite.
`tests/native_phase13_riscv64_exec_test.rs` mirrors the AArch64 suite and reuses
the shared `linker/tests/support/foreign_exec.rs` harness
(`LinuxTools::discover("riscv64-linux-gnu-as", "qemu-riscv64")`, sysroot
`/usr/riscv64-linux-gnu`, loader `ld-linux-riscv64-lp64d.so.1`). It builds each
fixture through the real CLI in **both default and `--fast` modes**, asserts the
ELF header (`ELF64`, little-endian, `ET_EXEC`, `e_machine` 243, `PT_INTERP`
`/lib/ld-linux-riscv64-lp64d.so.1`), then executes under
`qemu-riscv64 -L /usr/riscv64-linux-gnu` and compares **stdout bytes and exit
code**, not just success.

**A real return-register bug was found and fixed.** The RV64 `exit` fixture
(`fn main(): int { return 42; }`) returned **1**, not 42: lowering emitted
`li t0,42; mv zero,t0`, discarding the result into **x0 (hardwired zero)** and
leaving stale `a0=argc=1` as the exit status. The integer-return path in
`src/backends/native/lower.rs` hardcoded `PhysicalRegister::gpr(0)` (RAX/X0 on
x86-64/AArch64). It now uses `self.call_conv.return_registers()[0]`, which is
**a0 (x10)** on RISC-V. After the fix the disassembly shows `mv a0,t0` and the
process exits **42**. The FP-return branch is unchanged (RISC-V FP returns are
Phase 15); the aggregate `sret` path still names physical 0 (Phase 18).

**Measured this revision (Kali WSL, `ADESH_TEST_WSL_DISTRO=kali-linux`).**
`native_phase13_riscv64_exec_test` **3/3**:
- `hello_uses_target_runtime_and_prints` — 28,608-byte ELF; qemu stdout
  byte-exact `phase13 riscv64 source\n` (**23 bytes**), exit **0**, empty stderr.
- `main_return_becomes_process_exit_status` — 9,432-byte ELF; exit **42**, empty
  stdout/stderr.
- `stack_slot_programs_are_refused_loudly_until_phase15` — the `functions` and
  `loop` fixtures must **fail** with a codegen error naming `StackSlot` and
  `unsupported machine instruction`, and write **no image**. This pins the
  Phase 15 gap (no register↔StackSlot move form) so a silent miscompile cannot
  slip in; when Phase 15 lands, flip these into execution cases
  (`functions`→50, `loop`→55).

No regression: `native_phase13_aarch64_exec_test` **4/4** after the return fix,
and a host `x86_64` build of the `exit` fixture exits **42**.

**CI.** `.github/workflows/ci.yml` `foreign-linker-execution` (renamed
"AArch64 + RISC-V native execution (QEMU)") now installs
`gcc-riscv64-linux-gnu libc6-dev-riscv64-cross`, adds the
`riscv64gc-unknown-linux-gnu` rust target, stages the RV64 runtime archive
(`build-runtime-archives.sh --profile debug --targets riscv64gc-unknown-linux-gnu`),
and runs the suite under `ADESH_REQUIRE_FOREIGN_EXEC=1` so a missing
emulator/loader/archive **fails CI rather than skipping**. CI execution itself is
pending the next dispatch run; locally the suite is green.

**Still open.** Same RISC-V gaps as §0.21 (stack/frame-pointer register IDs,
register↔StackSlot moves, FP argument/return classification) remain Phase 15.
The full `adesh-linker` suite is still unverified on this Windows host (LNK1104
file-lock storms); only the focused suites above are claimed.

## 0.23 Phase 13 macOS link-and-run gate + dedicated musl job (2026-11-17)

Two Phase 13 execution-matrix items landed: a dedicated Mach-O link-and-run
suite (item 4) and a dedicated musl CI job (item 6).

**macOS link-and-run (item 4).** `tests/native_phase13_macho_exec_test.rs` is a
macOS-only Phase 13 gate (loud SKIP off macOS; failure under
`ADESH_REQUIRE_FOREIGN_EXEC=1`). It builds hello/exit/nested-call/loop through the
real CLI for the runner's native Apple triple in default/fast modes, asserts the
Mach-O64 `MH_EXECUTE`+`MH_PIE` header and cputype, runs `codesign --verify
--strict` on the exact bytes the CLI produced (never re-signed), and compares
byte-exact stdout/exit. `hello`/`print` reaches the runtime's `_write` through
`__got`, so a passing print case proves a real dyld-bound libSystem import
resolved and executed. It is wired into the `desktop-execution` CI job's macOS
matrix entries (macos-15-intel, macos-15). **Not run locally** — a Windows host
cannot execute Mach-O; on Windows the suite compiles and prints four loud SKIPs
(verified). The user-source `extern "C"` `puts`, TLS-access, and
`dlopen`/`dlsym` dylib cases named in the plan are **blocked, not asserted**: the
native backend lowers an `extern` declaration to an empty block
(`src/parsing/hir_lower.rs`) and has no verified source-level FFI/TLS/dynamic
loading path (Phase 18). Wiring assertions for those would test an unimplemented
feature, so they stay open.

**Dedicated musl job (item 6).** The `musl-execution` CI job (ubuntu-22.04)
installs `musl`/`musl-tools` and runs `tests/native_phase8_tls_ehframe_test.rs`
with `ADESH_TLS_TEST_MUSL=1`. The override (opt-in, default behaviour unchanged)
forces the musl triple even on a glibc host; the linker emits
`PT_INTERP=/lib/ld-musl-x86_64.so.1` (`linker/src/target.rs::elf_interpreter`) and
the kernel runs the dynamic initial-exec binary against the **real musl loader**,
which must process `PT_TLS` and apply the `TPOFF64` GOT relocation. A
`test -x /lib/ld-musl-x86_64.so.1` guard plus the override's assert make a missing
loader a failure, never a silent glibc fallback. The suite's WSL helpers now
honour `ADESH_TEST_WSL_DISTRO` like the shared `foreign_exec` harness, so a
musl-equipped distro is selectable without changing the machine default.

**Measured this revision (Kali WSL, musl loader present).**
`native_phase8_tls_ehframe_test` **8/8 with `ADESH_TLS_TEST_MUSL=1`**: dynamic
initial-exec exits **47** against the musl loader, static local-exec exits **42**;
**8/8 without the override** (default glibc path unchanged). `phase11_target_tiers_test`
**5/5** after the musl description/comment update. The musl job is wired but not
dispatched, so `x86_64-unknown-linux-musl` stays **Tier 2** until CI runs it; the
target description now reads "dedicated musl CI job wired, not yet dispatched".

**Still open.** macOS execution awaits a dispatched macOS runner; the Mach-O
extern/TLS/dlopen cases await Phase 18. musl CI execution awaits dispatch. The
full `adesh-linker` suite remains unverified on this Windows host (LNK1104
file-lock storms); only the focused suites above are claimed.

## 0.25 Phase 14 AArch64 Backend Completion — Memory Intrinsics, TLSDESC/GOT Relocations & Full Conformance Suite (2026-11-19)

Phase 14's goal is reaching x86-64 feature parity for the supported language subset on AArch64 Linux (`aarch64-unknown-linux-gnu`).

Investigation of the dynamic initialization hang reported in §0.24 revealed two critical issues, which have now been completely resolved:

1. **Synthesized AArch64 Memory Intrinsics Corrected (`linker/src/intrinsics/mod.rs`).**
   The initial machine code emitted for runtime memory intrinsics contained severe defects:
   - In `memcpy`, `memmove`, and `memset`, the count check was encoded as `cbz x0, ...` instead of `cbz x2, ...`, checking the destination pointer instead of the byte length.
   - Pointer loads/stores used unindexed forms (`[x1], #0` instead of `[x1], #1`), causing pointers to never advance.
   - Loop counters were decremented with `sub x2, x2, #1` after zero checks, wrapping around to `u64::MAX` when count was zero, locking QEMU into an infinite clobbering loop.
   - Return values (`x0` destination buffer pointer per AAPCS64) were clobbered.
   **Fix:** Hand-crafted, GNU-as-verified, AAPCS64-compliant machine code was implemented for `memcpy` (8-byte chunk copy + byte loop, preserving `x0`), `memmove` (overlap-safe forward/backward chunk copy), `memset` (8-byte broadcast word fill + byte loop, returning `x0`), `memcmp` (32-bit diff return), math intrinsics (`trunc`, `floor`, `ceil`, `round`, `fabs`), and panic traps.

2. **AArch64 GOT & TLSDESC Relocations with Local-Exec Relaxation (`adesh-linker`).**
   Programs utilizing std (such as `functions.adesh` and `arrays.adesh`) reference TLS data via the standard AArch64 4-instruction TLSDESC sequence:
   - `R_AARCH64_TLSDESC_ADR_PAGE21` (562)
   - `R_AARCH64_TLSDESC_LD64_LO12` (563)
   - `R_AARCH64_TLSDESC_ADD_LO12` (564)
   - `R_AARCH64_TLSDESC_CALL` (569)
   And GOT data via:
   - `R_AARCH64_ADR_GOT_PAGE` (311)
   - `R_AARCH64_LD64_GOT_LO12_NC` (312)
   Previously, these relocation numbers were unmapped in `linker/src/elf/reader.rs` and fell back to `Absolute64`, overwriting 4-byte instruction words with 64-bit addresses (`0x004f00e8`), resulting in `SIGILL` (signal 4) in `write_fmt`.
   **Fix:**
   - Added `RelocationKind` variants: `AArch64AdrGotPage`, `AArch64Ld64GotLo12`, `AArch64TlsDescAdrPage21`, `AArch64TlsDescLd64Lo12`, `AArch64TlsDescAddLo12`, `AArch64TlsDescCall`.
   - Mapped ELF type numbers in `linker/src/elf/reader.rs` and `linker/src/elf/reloc.rs`, and ADOB v3 tags 34..=39 in `linker/src/object/adob.rs`.
   - Replaced silent fallback in `linker/src/elf/reader.rs` with loud `LNK008` refusal for any unknown AArch64 relocation type.
   - Added GOT pre-allocation and resolution in `linker/src/layout.rs`.
   - Implemented GNU ld-style TLSDESC Local-Exec relaxation in `linker/src/layout.rs`:
     - 562 (`ADR_PAGE21`): `movz x0, #((tpoff >> 16) & 0xffff), lsl #16`
     - 563 (`LD64_LO12`): `movk x0, #(tpoff & 0xffff)`
     - 564 (`ADD_LO12`): `nop`
     - 569 (`CALL`): `nop`
     where `tpoff = (sym_va - tls_start) + 16 + addend` (Variant I TLS, 16-byte TCB offset).

3. **Phase 14 Conformance Suite & Differential Testing (`tests/native_phase14_aarch64_conformance_test.rs`).**
   - Verified that all 5 corpus fixtures in `tests/fixtures/phase14_aarch64/` compile to native AArch64 ELF executables and run under `qemu-aarch64 -L /usr/aarch64-linux-gnu` in both default and fast (`--fast`) profiles:
     - `arithmetic.adesh` -> `70\n30\n3\n`, exit 0
     - `branching.adesh` -> `x is greater\nvalid branch\n`, exit 0
     - `loops.adesh` -> `55\n`, exit 0
     - `functions.adesh` -> `21\n60\n`, exit 0 (fibonacci recursion + multiple arguments)
     - `arrays.adesh` -> `100\n200\n300\n`, exit 0 (array indexing and allocation)
   - Implemented differential testing against `x86_64-unknown-linux-gnu`, confirming identical exit status and byte-for-byte stdout output across all 5 test cases.
   - All 6 tests in `tests/native_phase14_aarch64_conformance_test.rs` pass cleanly (6/6 passing in 1.58s).

## 0.26 Phase 15 RISC-V 64 Native Backend Completion — Register/Stack Moves, TLS General Dynamic & Conformance Suite (2026-11-20)

Phase 15's goal is bringing the RISC-V 64 native backend (`riscv64gc-unknown-linux-gnu`) to full production grade and feature parity for the supported language subset, resolving the RV32 disposition, and verifying complete end-to-end execution under QEMU with differential parity against x86-64.

1. **StackSlot Lowering & Frame Management (`crates/adesh-codegen`).**
   - Implemented register <-> StackSlot moves in `crates/adesh-codegen/src/targets/riscv/mod.rs` for integer (`ld`/`sd` with signed 12-bit offset calculation and scratch `t0` materialization for large frames) and floating-point registers (`fld`/`fsd`).
   - Standardized frame pointer setup (`sp`/`s0`) and callee-saved register preservation for RISC-V 64 LP64D ABI.
   - Updated function return value routing in `src/backends/native/lower.rs` and `calling_convention/mod.rs` to route scalar integer returns to `a0` (x10) and scalar floating-point returns to `fa0` (f10).

2. **Linker Relocations & General Dynamic TLS Lowering (`adesh-linker`).**
   - Corrected inverted psABI relocation constants in `linker/src/elf/header.rs`: `R_RISCV_TLS_GOT_HI20 = 21` (Initial Exec) and `R_RISCV_TLS_GD_HI20 = 22` (General Dynamic).
   - Added `RelocationKind::RiscvTlsGdHi20` and ADOB v3 tag 42 across `adesh-object` and `adesh-linker`.
   - Implemented General Dynamic TLS resolution in `linker/src/layout.rs`: pre-scans `RiscvTlsGdHi20` symbols, allocates 16-byte `struct tls_index` entries in `.got`, links paired `PCREL_LO12_I` AUIPC targets, and populates `ti_module = 1` and `ti_offset = (sym_va - tls_start) - 2048` at link time without dynamic relocation overhead. This completely resolved the segfault inside Rust std thread-local stdout buffers.
   - Fixed S-type store relocation bitmask in `linker/src/relocation.rs` (`0x01FF_F07F` preserving bit 12 of `funct3`) preventing corruption of `sd` into `sw`.
   - Synthesized `.bss.environ` slot and RISC-V memory intrinsics (`memcpy`, `memmove`, `memset`, `memcmp`, `fabs`, `fabsf`, personality/panic/guards) in `linker/src/intrinsics/mod.rs`.

3. **Runtime & Lowering Parity (`src/backends/native/lower.rs`).**
   - Unified integer literal and type lowering to `aot_make_i64`, ensuring compatibility with both newer runtime archives and existing target libraries across all architectures.

4. **Phase 15 Conformance Suite & Differential Testing (`tests/native_phase15_riscv64_conformance_test.rs`).**
   - Added comprehensive end-to-end conformance test suite executing all 5 language fixtures under `qemu-riscv64 -L /usr/riscv64-linux-gnu` in both debug and `--fast` modes:
     - `arithmetic.adesh` -> `70\n30\n3\n`, exit 0
     - `branching.adesh` -> `x is greater\nvalid branch\n`, exit 0
     - `loops.adesh` -> `55\n`, exit 0
     - `functions.adesh` -> `21\n60\n`, exit 0 (recursion & multi-arg calls)
     - `arrays.adesh` -> `100\n200\n300\n`, exit 0 (array indexing and dynamic runtime values)
   - Verified byte-for-byte differential parity against `x86_64-unknown-linux-gnu` with matching exit codes and identical stdout across all fixtures.
   - All 6 tests in `tests/native_phase15_riscv64_conformance_test.rs` pass cleanly (6/6 passing in 1.31s); `tests/native_phase13_riscv64_exec_test.rs` updated and passing 4/4.

5. **Explicit RV32 Disposition.**
   - Confirmed Option B: RV32 (`riscv32imac-unknown-none-elf`) is classified as unsupported Tier 3, refused loudly at validation and backend selection, leaving RV64 as the verified Tier 1 RISC-V architecture.

## 1. Executive Summary

Adesh is transitioning from an external dependency toolchain
(Cranelift/LLVM/system `lld`/`link.exe`) to a self-contained native toolchain.
The **default executable path is now the self-contained native pipeline**
(native adesh codegen → ADOB → `adeshlink`), verified end-to-end on Windows
x64 by executing produced binaries. Cranelift remains in the tree as an
opt-in alternative backend (`--codegen=cranelift`; the root crate depends on
`cranelift` 0.110 and `wasmtime`), and its final link step can be delegated
to an external LLVM toolchain (clang + lld) with `--external-linker`.
Installers bundle the native components and no longer require or download
LLVM/MSVC; `adesh gpu-check` reports the native toolchain first and only
requires external LLVM in `--external-linker` mode.

Real, working subsystems:

1. **ADOB format (`crates/adesh-object`)**: complete v1.0 binary format,
   writer (now validating), reader, strict validator, bundle packager.
2. **x86-64 native codegen (`crates/adesh-codegen`)**: Machine IR, linear-scan
   register allocation, real x86-64 encoding, correct control flow and calls.
3. **Native linker (`linker`)**: PE/COFF (Windows x64, execution-tested), ELF
   (static and dynamic executable pipelines executed, including `dlopen`
   shared libraries and TLS), Mach-O (emission plus dyld binding structure,
   no execution test), WASM (linker links one- and two-object clang programs,
   applies relocations, resolves cross-object calls and indirect calls through
   a table it defines, and CI executes the results on two engines — V8/Node and
   wasmtime/Cranelift; the compiler's own WASI Preview 1 path is
   execution-verified for `-wasi` triples, while the linker still supplies no
   WASI runtime), archive
   ingestion/production, section GC, ICF, OS API routing, link maps.
4. **Native runtime (`crates/adesh-runtime`)**: C ABI memory management,
   composite data structures, pretty printing, tracked-allocation APIs,
   ARC/weak-reference support, and a reusable worker pool. Tracked scopes are
   not yet connected to native lowering; no async machinery.
5. **Quantum simulator (`linker/src/quantum`)**: circuit IR, QASM 3.0 export,
   gate decomposition, topological routing, state-vector simulation.

---

## 2. Detailed Subsystem Status

### 2.1 Compiler Frontend & Middle End
| Subsystem | Status | Notes |
| :--- | :--- | :--- |
| **Lexer & Parser** | Production ready | Full grammar, error recovery. |
| **Type System** | Production ready | Inference, interfaces, generics, layouts, vtables. |
| **Borrow / Ownership** | Production ready | Ownership, lifetimes, borrow tracking, escape analysis. |
| **HIR / MIR** | Production ready | SSA control-flow IR with constant folding, DCE, CSE. |
| **Native lowering (HIR → Machine IR)** | **Partial; unsupported constructs fail the build** | Focused end-to-end tests cover integers, scalar floats/math, strings, ranges, membership, indexing/mutation, methods, short-circuit values, try/catch, defer, integer `match` (switch lowering), and non-capturing lambdas. Since Phase 1 (2026-10-06), `lower_hir_module` returns structured errors for constructs it cannot compile correctly: module imports, `region` blocks, enum variant patterns, `async fn`/`await`/`spawn`, closures that capture enclosing locals, `instanceof`, and unknown expressions. Not full language coverage; no `examples/` conformance sweep yet (planned for Phase 2). |

### 2.2 Native Object Format (ADOB v3)
| Component | Status |
| :--- | :--- |
| Specification | **Complete** (magic `ADOB`; versions v2 and v3 — v3 adds an explicit per-section `size` field and distinguishes the TLS section kinds) |
| Sections | **Complete** (11 kinds incl. TLS/unwind/debug/custom; `.text`, `.rodata`, `.data`, `.bss`, `.tdata`, `.tbss`; NOBITS-style sections keep their full size through round-trips under v3) |
| Symbols & Relocations | **Complete** (~28 relocation kinds incl. TLS general-dynamic/initial-exec/local-exec; symbol binding/visibility; imports/exports) |
| Validation | **Complete and enforced on write** |
| Inspection CLI | **Complete** (`adesh adob inspect/dump-*/validate`) |

### 2.3 Native Linker (`linker`)
| Feature | Status | Notes |
| :--- | :--- | :--- |
| **PE/COFF (Windows)** | **Significantly implemented** | PE32+ generator, import tables (IDT/ILT/IAT), base relocations, TLS directory, ASLR/NX flags, entry synthesis, DLL export tables + COFF import libraries for `--shared`, and SEH `.pdata`/`.xdata` exception directory synthesis. Missing: delay imports, Authenticode, and resources. Execution-tested. |
| **ELF (Linux)** | **Static + TLS executables, execution-tested; dynamic loading verified via real `ld.so`** | ET_EXEC, program headers, symtab, build-id, `_start` synthesis (argc/argv/envp from the initial stack, `exit` syscall 60); in static `ET_EXEC` links, non-intrinsic imports are a loud link error, never VA-0. Executed natively on Linux CI and via WSL on Windows with asserted exit codes (`tests/native_phase3_linux_e2e_test.rs`). TLS: merged `.tls` block with `PT_TLS` (initialized image as a prefix, zero-fill tail), `.tdata`/`.tbss` section-header split, local-exec relocation math, initial-exec GOT slot with `R_X86_64_TPOFF64` for dynamic links — executed against a real musl loader in WSL (`tests/native_phase8_tls_ehframe_test.rs`). `.eh_frame`/`.eh_frame_hdr` synthesis with `PT_GNU_EH_FRAME`. General-dynamic TLS is a loud error. Dynamic `ET_DYN` emission (`.interp`, `.dynsym`, `PT_GNU_RELRO`, ...) is execution-tested: `tests/native_phase8_dynamic_elf_test.rs` runs dynamic binaries through the real loader, and also `dlopen`s a produced `.so`, resolves an export with `dlsym`, and calls it. Non-intrinsic imports are resolved through PLT/JUMP_SLOT entries; the ELF writer emits local GOTPCREL slots, COPY relocations for imported data, and PIE-only `R_X86_64_RELATIVE` rebasing. |
| **Mach-O (macOS)** | **Artifact emission + dyld binding structure; a source program links; execution pending** | Emits `MH_EXECUTE`/`MH_DYLIB` layouts with `LC_LOAD_DYLIB`, `LC_SYMTAB`, partitioned `LC_DYSYMTAB`, and `LC_DYLD_INFO_ONLY` with bind/rebase opcode streams and an exports trie; synthesizes `__stubs`, `__got`, lazy-pointer and helper sections with the indirect symbol table, forming a full call → stub → lazy-pointer → binder chain — verified by independent parse-back decoders (`linker/tests/macho_dyld_binding_test.rs`). Chained fixups are not emitted; no macOS execution test exists yet, so dyld behavior is unverified (the macOS CI runner executes the structural conformance suite). Both x86-64 and AArch64 images are supported, with x86-64 SIGNED/BRANCH/GOT/TLV and ARM64 BRANCH26/PAGE21/PAGEOFF12/TLVP/ADDEND relocations. TLS is emitted as `__thread_data`/`__thread_bss` plus a `__thread_vars` TLV descriptor table bound through `__tlv_bootstrap`; it has no execution test. **The link-level blocker found on 2026-11-04 is closed (2026-11-05, §0.11):** `adesh build --target x86_64-apple-darwin --emit=exe` used to fail `error[LNK009]` because the compiler put an absolute symbol address in `.text` and dyld could never rebase it inside `__TEXT` (`maxprot r-x`); the x86_64 backend now uses `lea`+PC-relative addressing when the image is Mach-O, so the triple links a source program and only execution is missing. `aarch64-apple-darwin` still stops earlier, at archive resolution, since no job has built its archive — and it cannot meet the same defect, because the AArch64 backend emits no `Absolute64` relocation. `tests/native_phase12_cross_link_test.rs` pins both: the gate test reports each triple's outcome, and `the_mach_o_image_needs_no_fixup_inside_text` requires the Mach-O link and that it stayed PIE. |
| **WASM** | **Linker links multi-object programs and indirect calls; CI executes its output on two engines** | The module writer emits type/import/function/table/memory/global/export/element/data-count/code/data from a link plan built out of the parsed objects; `linker/src/wasm/relocations.rs` patches the function/global/data/table placeholders in place; a call or data reference that another input defines binds to that definition and its phantom `env` import is dropped, while two strong definitions of one name (`LNK002`), a signature disagreement (`LNK007`), the address of data nobody defines (`LNK001`) and a table entry naming a host function (`LNK001`) are loud errors; the plan defines the one `funcref` table, fills it from element segments with slot 0 reserved for a null trap, and binds `call_indirect`'s table-index/table-number/type-index fixups; object export sections are parsed and the entry is exported (no start section). Real clang objects are linked singly and two at a time — including indirect calls inside one object, function pointers stored in data, and a cross-object `call_indirect` — then executed in the ubuntu CI job under V8 (`linker/tests/wasm_hello_world_test.rs`, `wasm_cross_object_test.rs`, `wasm_pure_module_test.rs`, `wasm_table_test.rs`) and under Cranelift (`tests/wasm_wasmtime_execution_test.rs`, on the workspace's `wasmtime` dependency with an in-test `fd_write` host), all with asserted output. A two-object program that calls only itself links to a module with an empty import section, which both engines instantiate with no host. Defined tables/globals and non-MVP element segments remain loud errors. Real WASM output for normal builds still comes from the compiler backend (`src/backends/wasm`), which emits `wasi_snapshot_preview1.fd_write` for `-wasi` triples — `tests/wasm_wasi_compiler_test.rs` builds through the real CLI and executes the result under wasmtime with asserted stdout — and `env.*` host imports plus a generated Node loader for every other wasm target; the linker itself supplies no WASI runtime. |
| **Section GC & ICF** | **Complete** | Reachability GC (`--gc-sections`) with strong-over-weak authoritative definitions and conservative name-only fallback (unit-tested in `linker/src/gc.rs`); FNV-1a-hashed ICF (`--icf`) where `Safe` mode preserves address-taken functions and `All` folds regardless (unit-tested in `linker/src/icf.rs`). |
| **Static archives** | **Implemented** | Lazy GNU/COFF indexed member resolution with fallback scanning; the writer emits a GNU `/` symbol index that the reader consumes directly (execution-tested end-to-end on Linux). |
| **Shared libraries** | **Emission for all three formats; ELF and Win64 PE loading execution-tested locally** | `--shared` emits PE DLLs (export tables), ELF `.so` (`ET_DYN` + `DT_SONAME` + exported dynsym + GOT/`.dynamic`), and Mach-O `.dylib` (`MH_DYLIB` + export trie + dyld bind info). ELF `.so` is loaded via `dlopen`/`dlsym` and called in `tests/native_phase8_dynamic_elf_test.rs`; Win64 PE DLL loading, export calls, rebasing and initialization execute in `linker/tests/phase13_pe_dll_test.rs` (local Windows pass; CI pending). Mach-O `.dylib` loading remains emission-tested only. |
| **LTO** | **IR-level plus section-level** | `--lto` runs `LtoEngine` (global dead-function elimination and inlining) through `CompilerDriver`, then enables linker GC + ICF(All) + stripping. The CLI currently feeds one module, so cross-module inlining has nothing to act on; there is no whole-program multi-module pipeline yet. Help text matches as of 2026-10-05. |
| **OS API Router** | **Complete for Windows; dynamic routing on ELF and Mach-O** | Real DLL routing database (incl. ucrtbase/msvcrt); libc functions are imported from the CRT, never stubbed. On ELF, dynamic links emit PLT/JUMP_SLOT imports resolved by the real loader (static links still fail loudly on unresolved symbols); Mach-O routes to `libSystem.B.dylib` and the writer emits dyld bind info for those imports. |

### 2.4 Code Generation & ABI (`crates/adesh-codegen`)
| Architecture | Status | Notes |
| :--- | :--- | :--- |
| **x86_64** | **Substantial for its tested subset** | Real REX/ModR/M/SIB encoding, scalar SSE2/XMM paths, branches/calls, stack args + shadow space, parallel moves, callee-saved handling, full-width atomics (8/16/32/64), and Win64 TLS sequences. Vector ABI classification remains incomplete. |
| **AArch64** | **Implemented, loud about what it cannot encode, execution-unverified** | AAPCS64 register allocation, callee-saved X19-X28/D8-D15, 64-bit immediate materialization, scalar FP, NEON, atomics, and ADRP+ADD (`AArch64_AdrPage21`/`AArch64_AddAbsLo12`) symbol materialization. Both audited codegen defects are fixed: `emit_object` bases each relocation on the accumulated `.text` length instead of `index * 8`, and (2026-11-01) the encoder's `_ =>` NOP fallback is gone — every unencodable variant and operand form returns a `CodegenError` naming the instruction and its function. Pinned by `tests/native_phase11_codegen_loudness_test.rs`. Refused rather than mis-encoded today: FP/SIMD stack access (needs `LDR`/`STR Dd, [SP]`), and the 29 variants with no AArch64 encoding. **A source build links** (2026-11-04): `emit_object` also emits `.rodata`/`.tls`/`.data`, which it had never done — the encoder names `__str_<n>` for every string literal, so a hello-world link failed `LNK001: undefined reference to __str_0` until then. `tests/native_phase12_cross_link_test.rs` measures the linked 277,416-byte `e_machine` 183 ELF with 8 `aot_*` definitions against a staged archive; no CI job has produced one yet, and there is still no execution test. |
| **RISC-V** | **Implemented backend, execution-verified across full Phase 15 corpus under QEMU (Tier 1 parity)** | RV64GC LP64D, scalar FP, atomics, vector encodings, and RVC alignment; unsupported instruction variants fail loudly. Integer and FP register <-> StackSlot moves (`ld`/`sd`, `fld`/`fsd`), frame setup (`sp`/`s0`), callee-saved preservation, and function return routing (`a0`/`fa0`) are fully implemented. PCREL_HI20/PCREL_LO12 pairs, GOT sequences, and TLS General Dynamic relocations (`R_RISCV_TLS_GD_HI20=22`) with 16-byte `struct tls_index` GOT lowering operate correctly without crash or miscompile. Native memory intrinsics (`memcpy`, `memmove`, `memset`, `memcmp`, `fabs`, `fabsf`) and `environ` synthesis are wired. Full Phase 15 corpus (arithmetic, branching, loops, functions, arrays) passes byte-exact under `qemu-riscv64` with differential x86-64 parity (`native_phase15_riscv64_conformance_test`, 6/6; `native_phase13_riscv64_exec_test`, 4/4). RV32 is explicitly refused (Option B). |
| **WASM** | **Real compiler backend; emits WASI Preview 1 for `-wasi` triples; linker writes, relocates and cross-links modules** | Stack-based opcode stream with SLEB128, locals, and control structures; for `-wasi` triples it imports only `wasi_snapshot_preview1.fd_write` and emits in-module write/alloc/print adapters, a `__heap` global and `memory.grow`, while other wasm targets keep `env.*` imports consumed by a generated Node loader. The linker (separate crate path) emits, relocates and cross-links clang objects, and needs no external toolchain to do it. |
| **Embedded ARM** | **Proof-of-concept** | Minimal Thumb-2 ALU. |
| **Register allocator** | **Working linear scan with live-range splitting** | Callee-saved-first allocation, live-range splitting around calls, weighted pressure eviction, and verifier-driven fallback retry. |
| **Calling conventions** | **Unified classifier + stack args + scalar FP regs** | SysV AMD64 (eightbyte psABI), Win64 (by-value rules), AAPCS64/32, RISC-V, WASM tables; arg registers, stack arguments, shadow space; scalar FP args/returns via XMM0-3 (Win64) / XMM0-7 (SysV); sret and struct-by-value implemented and execution-tested at the MachineIR/FFI level. Missing: vector-register classification; aggregate features not yet reachable from source syntax. |

### 2.5 Runtime Subsystem (`crates/adesh-runtime`)
| Subsystem | Status | Notes |
| :--- | :--- | :--- |
| **Memory & Allocator** | Active | System allocator, handle table, ARC tracking, leak diagnostics. |
| **Composite Structures** | Active | Arrays, tuples, sets, objects, strings, boxed values. |
| **I/O & Pretty Printer** | Active | ANSI color structured printer. |
| **Threading & Sync** | Active, limited | `AdeshThreadPool` reuses workers and contains task panics; native parallel iteration uses the shared pool. Mutex/condition-variable behavior comes from Rust `std`. |
| **Async Runtime** | **Absent** | No executor/waker/reactor anywhere; HTTP stdlib uses Tokio; interpreter has JS-style Promise/timers only. |

### 2.6 Quantum & Accelerator Subsystems
| Subsystem | Status | Notes |
| :--- | :--- | :--- |
| **Quantum IR & Simulator** | Implemented (library-level) | 15-gate circuit IR, QASM 3.0 export, state-vector simulator (deterministic mock measurement), decomposer, topological routing. No language-level `qubit` construct; no hardware backend. |
| **GPU / NPU / TPU** | Scaffolding | Metadata + container packaging only; no device ISA generation; MLIR path requires external tools; no kernel-launch runtime. |

## Runtime ABI v2 development

The runtime provides a partial v2 contract and handle table. Existing engines continue using legacy paths. See [implementation status](docs/runtime-abi-v2/IMPLEMENTATION_STATUS.md) for verification and pending work.
