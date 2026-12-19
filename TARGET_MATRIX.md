## WASM Phases 24–26 feature gates

| Feature | Default | Enable | Notes |
| --- | --- | --- | --- |
| Opt pipeline `-O*` | on (O2+ folds) | `-O0`…`-Oz` | AdeshLang peephole; not Cranelift |
| `simd128` | disabled | `--features=simd128` | builtins `__wasm_simd_*`; Phase 27 AST autovec for independent i32 loops |
| `bulk-memory` | disabled | `--features=bulk-memory` | `memory.copy`/`fill`; WASI realloc/concat2 adapters |
| `tail-call` | disabled | `--features=tail-call` | `return_call` for self-recursion |
| `atomics` | runtime-dependent | `--features=atomics` | shared memory limits `0x03`; no non-atomic emulation |
| `reference-types` / `multi-value` | unsupported | — | explicit refuse |

CLI: `adesh target features wasm32-unknown-wasi`, `adesh wasm inspect|validate|benchmark|report`.

# Adesh Native Target Support Matrix

**Phase 23 WASM / WASI Full Platform Integration & Component Interop update — 2026-12-04:** Completed Phase 23 across `wasm32-unknown-unknown`, `wasm32-unknown-wasi`, and `wasm32-wasi-preview2`: dynamic string params/concat/returns (`concat2` + `gen_expr_i32` string literal pointers), WASI CLI (`args_sizes_get`, `args_get`, `environ_sizes_get`, `environ_get`, `fd_read`, `proc_exit`), capability-safe WASI FS (`path_open`, `fd_close`, `fd_seek`, `fd_filestat_get`, `fd_readdir`, traversal rejection `-76`), standard WASI 0.2.0 WIT (`src/backends/wasm/wit/wasi/world.wit`), genuine two-component `wasmtime::component::Linker` interop (`tests/phase23_component_interop_test.rs` 4/4, `tests/phase23_wasi_platform_test.rs` 3/3, `certify_examples.mjs` 20/20), and cross-browser Playwright verification across Chromium, Firefox, and WebKit (3/3). See `docs/phase-23/PHASE_23_WASI_CAPABILITY_MATRIX.md` and `docs/phase-23/PHASE_23_TEST_CERTIFICATION.md`.

**Phase 22.2 WASM / WASI / Canonical WIT ABI / Browser Interop update — 2026-12-04:** Completed Phase 22.2 across `wasm32-unknown-unknown` (Browser/Node), `wasm32-unknown-wasi` (WASI Preview 1), and `wasm32-wasi-preview2` (WASI Preview 2 Component Model). Implemented Canonical WIT ABI (`src/backends/wasm/wit_abi.rs`: layouts, flattening, `WitBundle` discovery/semver checks, `CanonicalMemory`, `ResourceTable`), instantiable Component Model encoding (`src/backends/wasm/component.rs`: `canon lower`/`canon lift`/`InstanceSection`, `run: func()`, `cabi_realloc` + `free` free-list allocator in `wasi.rs`), conditional WASI `clock_time_get` (`Date.now()` / `__wasi_clock_now_ms`), `random_get` (`__wasi_random_u32`), `proc_exit` (`__wasi_exit`), WASM async state-machine futures & cancellation (`async_sm.rs`), runtime string args (`emit_expr_str_ptr_len`), binary WebSocket support, and real `.wasm` Playwright Chromium JSPI execution (`playwright_wasm_e2e.mjs` 4/4, `phase22_wit_canonical_abi_test` 5/5, `phase22_differential_parity_test` 5/5, `phase21x_wasm_host_test` 9/9 incl. 17/17 examples & failure-injection). See `docs/phase-22/PHASE_22_2_FINAL_REPORT.md` and `docs/phase-22/PHASE_22_2_CAPABILITY_MATRIX.md`.

**Phase 21 unification + ATP/HTTP3 — 2026-12-02:** Unified OOP+`std:*` networking/URL/ATP on `adesh-runtime` for all native backends; HTTP/3 (`adesh_h3_*`) and ATP (`adesh_atp_*`) C-ABI wired; linker Mach-O/Windows crypto imports extended; Linux x86-64 verified (parity 9/9, examples incl. `26-atp-loopback`, runtime 132). WASM continues structured OS-network refusal. See `docs/phase-21/UNIFICATION_HANDOFF.md`.

**Phase 21 Production Networking & Secure Web Ecosystem update — 2026-11-30:** Completed Phase 21 async networking (`std:net`, `std:net:dns`, `std:crypto:tls`, `std:http` HTTP/1.1 & HTTP/2, `std:websocket`, `std:net:diagnostics`) atop Phase 20 `AsyncRuntime` and `adeshlink`. **Linux x86-64** verified on target platform across Interpreter, NJIT, and Standalone Native AOT (`phase21_foundation_tests` 6/6, `phase21_web_protocols_tests` 10/10, `phase21_benchmarks_test` 2/2, `phase21_backend_parity_test` 9/9, `phase21_examples_test` 26/26); **WASM/WASI** rejects raw OS networking with `WASM-NET-E001` / `WASI-NET-E00x`; Browser Env host Fetch/WebSocket is Phase 21.x (`examples/phase-21x-wasm/`, not capability-JSON-only); **Windows x86-64** (`IOCP` + `crypt32.dll` PE routing) and **macOS x86-64/AArch64** (`kqueue` + `CoreFoundation`/`Security.framework` Mach-O routing) are implemented and wired into `windows-pe-gate` and `macho-dyld-gate` pending remote CI execution. See `docs/phase-21/PHASE_21_PLATFORM_MATRIX.md` and `docs/phase-21/PHASE_21_FINAL_REPORT.md`.

**Phase 20 Native Async Runtime & Coroutine Compiler update — 2026-11-29:** Completed native async runtime (`crates/adesh-runtime/src/async_rt/`), state-machine coroutine lowering (`src/backends/native/coroutine.rs`), native stdlib archives (`std:async`, `std:sync`, `std:channel`, `std:net`), and ELF `SYS_exit_group` multithreaded exit stubs. **Linux x86-64** verified on target platform across Interpreter, NJIT, and standalone AOT (`phase20_async_e2e_test` 12/12, `phase20_backend_parity_test` 6/6, `phase20_stress_security_test` 9/9, `adesh-runtime` async tests 56/56); **WASM/WASI** pure async/await verified via `wasmtime` with OS-only async modules/spawn explicitly refused (`WASM-ASYNC-E001`); **Windows x86-64** (IOCP reactor) and **macOS x86-64/AArch64** (`kqueue` reactor) are executed on GitHub Actions runners through `windows-pe-gate` and `macho-dyld-gate`, green on `5539780`. See `docs/phase20/PHASE_20_FINAL_CERTIFICATION.md`.

**Phase 19 Runtime Reliability & Native Stdlib update — 2026-11-28:** Completed and stabilized Phases 19.0–19.15: ELF x86-64 two-phase unwinding (`.eh_frame`/`.eh_frame_hdr`/ALSD v1/`adesh_eh_personality` across 3+ frames with `defer`/ARC cleanup — **Verified on Linux x86-64**), Windows x64 SEH `.pdata`/`UNWIND_INFO` (**Implemented & Structurally Verified**, pending `windows-pe-gate` CI run on Windows), target-aware compiled native stdlib ADOB archive (`StdlibAdobBuilder`, default link + `--no-std` opt-out — **Verified on Linux x86-64**), runtime pointer provenance / `HANDLE_TAG_MASK` / FFI panic-containment hardening, cross-backend differential parity (`tests/phase19_differential_parity_test.rs`, 9/9), parser 2 MiB stack safety + fuzz/concurrency tests (`tests/phase19_security_perf_test.rs`, 10/10), Day 1 CLI no-hang regression (`tests/day1_regressions.rs`, 6/6), and i8086 32-bit legalization fix verified under `dosbox-x` (`tests/i8086_dos_exec_test.rs`, 4/4 across `.EXE`, `.COM`, `--fast`, and arithmetic conformance matrix). See `docs/phase19/PHASE_19_FINAL_CERTIFICATION.md`.

**Low-width Milestone 2 update — 2026-11-28:** Added `Dsp56kVm` (`tests/support/dsp56k_vm.rs`) to execute backend-emitted Motorola `.LOD` images (`dsp56000_codegen_lod_test` 6/6 covering default and `--fast` modes, calls, recursion, spills, loops, pointers, globals, signed arithmetic, `X:$FFE0` SCI printing, and loud invalid-opcode non-vacuity). Fixed DSP56000 codegen bugs in `crates/adesh-codegen/src/targets/dsp56000/mod.rs` (`emit_adjust_r7` preserving `A1`, post-data relocations, `Sub`/`Mul`/AGU `R4` register clobbers, `ParallelMove` stack-slot normalization). `dsp56000-unknown-unknown` stays **Tier 2 Experimental** until a third-party simulator or hardware run is available (`__dsp56k_{div,mod,shl,shr,sar}32` linker helpers remain stubs). Also rebuilt `libadesh_runtime.a` in `kali-linux` WSL: `native_phase22_i686_exec_test` 19/19 and `i686_gcc_interop_test` 6/6 pass under `ADESH_REQUIRE_FOREIGN_EXEC=1`.

**Low-width Milestone 1 update — 2026-11-27:** Implemented ATmega2560 (`avr6`, 256 KiB Flash, 8 KiB SRAM, 3-byte PC stack offset, 57 vectors, `EF_AVR_ARCH_AVR6`, Extended Linear Address `04` I8HEX records) and i8086/DOS `i32`/`u32` software legalization (`PairLegalizeProfile::i8086`, `AddWithCarry`/`SubWithBorrow`/`CompareWithBorrow`, `__i8086_{mul,div,mod,shl,shr,sar}32`, `aot_print_{i32,u32}` across `.COM`/MZ `.EXE`/`--fast`). `simavr`, `dosbox-x`, and `i686-linux-gnu-gcc` execution remain pending tool installation in Kali WSL.

**Low-width Milestone 0 audit — 2026-11-27:** Reconciled descriptor/CLI/doc contradictions (`I8086_DOS_DESC` `i32`/`u32`, `DSP56000_DESC` data types & 24-bit word comments, `i686-pc-windows-gnu` and `thumbv7em-none-eabihf` summaries, `Ia32Handler` comment, DSP `.LOD` `_START` format). Local host lacks `simavr`, `dosbox-x`, and `i686-linux-gnu-gcc` (and has a stale 2026-11-25 `libadesh_runtime.a`), so strict foreign execution (`ADESH_REQUIRE_FOREIGN_EXEC=1`) could not re-run AVR, 8086, or full i686/GCC interop locally; `atmega2560` alias (currently ATmega328P-only, I8HEX 64 KiB limit) and `Arm`/`RiscV32` descriptor fallbacks are recorded in `CURRENT_STATE.md` for Milestone 1+.

**Low-width Phase 4 hardening update — 2026-11-27:** audited and hardened i686 x87 `f64` (DCE `ST(0)` pop preservation, CFG-level `verify_x87_stack_discipline`, unsigned `int -> f64` / `f64 -> u32/u16/u8`, NaN-safe `float as bool`, 8-byte global/TLS `f64` split load/store, bidirectional GCC `double` ABI interop, 68-case `f64` formatting/arithmetic differential fuzzing), static single-thread ELF32 TLS (`.tdata`/`.tbss` split, `PT_TLS`, `R_386_TLS_LE`, `TLS_PROLOGUE` fix, `readelf -h -l -S -s -r` audit), 64-bit runtime-helper marshalling (`u32`-range literal inference, narrow/mixed width checks), shared register allocator spill/preservation width fixes, and explicit refusal of PE32 (`UnsupportedFormat`), dynamic/PIE ELF32, `f32`, genuine `i64`/`u64`, and aggregates (`native_phase22_i686_exec_test` 19/19, `i686_gcc_interop_test` 6/6, `low_width_differential_test` 6/6, `phase11_x86_handler_refusal_test` 2/2). See `LOW_WIDTH_ARCHITECTURE_PLAN.md` for the full i686 capability matrix.

**Low-width Phase 3 update — 2026-11-26:** signed narrow and `int` values print
correctly on i686 (`aot_print_i32_narrow`, `aot_make_i32`; regression
`negative_narrow_and_int_values_print_signed`). The new differential suite
`low_width_differential_test` executes seeded generated programs on i686, 8086,
and AVR and matches a reference evaluator (4/4 locally). The `low-width-execution`
CI job runs the low-width suites on pull requests and on demand; its first run is
pending. Bare-metal AVR and DSP56000 use the canonical spellings
`avr-unknown-unknown` / `dsp56000-unknown-unknown` in diagnostics. Workspace test
triage is recorded in `CURRENT_STATE.md`.

**Low-width Phase 2 update — 2026-11-25:** `i686-unknown-linux-gnu` now
builds and executes real Adesh source through the CLI/internal linker under
`qemu-i386`. `native_phase22_i686_exec_test` passes 8/8 locally: integer exit,
string output, loop/arithmetic, calls, operators, six-argument register pressure
(default and fast modes), signed negative printing, and loud 64-bit refusal. Static non-PIE ELF32 and the
integer/string subset are proven; FP, aggregates, TLS, dynamic/PIE, and broader
runtime ABI support remain open. Linux i686 is Tier 2 until CI executes the suite;
Windows PE32 remains Tier 3.
**Generated:** 2026-10-24 (native codegen + linker audit)
**Phase 18 source ABI complete — 2026-11-22 (`da2a8f9`, PR #44 CI green):**
source `extern "C"` / variadic / POD aggregates / `thread_local` / atomics
language-reachable and execution-verified (Linux x86-64 + AArch64 qemu;
macOS both arches via `macho-dyld-gate`; Windows PE via `windows-pe-gate`).
Suites: `native_phase18_source_{extern_c,tls,atomic}_test`. Next open native
items are Phase 19 (runtime unwind + native stdlib).
**Phase 16 Mach-O execution-verified — 2026-11-21 (`ecda3dd`):** both
`macho-dyld-gate` jobs green (aarch64-apple-darwin + x86_64-apple-darwin):
Phase 13 source suite + Phase 16 TLV counter + `dlopen`/`dlsym` add42 dylib +
`codesign --verify` under real dyld. Structural suite
`macho_phase16_hardening_test` 10/10.
**Phase 13 macOS + musl update — 2026-11-17 (§0.23):** dedicated Mach-O
link-and-run gate + `musl-execution` CI job wired; musl TLS 8/8 locally;
musl CI dispatch still pending.
**RV64 link + run update — 2026-11-16:** `riscv64gc-unknown-linux-gnu` now
**links a source program and runs it**. A hello-world (`print("phase12 cross
link");`) cross-builds to a 28,608-byte ELF64 (`e_machine` 243) and executes
under `qemu-riscv64 -L /usr/riscv64-linux-gnu` (Kali WSL), printing byte-exact
stdout `70 68 61 73 65 31 32 20 63 72 6f 73 73 20 6c 69 6e 6b 0a`
("phase12 cross link\n", 19 bytes), exit 0. Three fixes landed the run:
(1) `RiscV_Call` is an 8-byte AUIPC+JALR pair, so its relocation width is 8 in
both `adesh-object` and the linker (it was 4, halving every call fixup);
(2) lowering selects `RiscVCallingConvention` for RV64/RV32 instead of falling
through to SysV x86-64, so arguments marshal into `a0`/`a1` (x10/x11), not
`t1`/`t2` (x6/x7); (3) the linker pairs `PCREL_LO12` with its `PCREL_HI20`
target for the GCC-archive label convention (LO12 names a local label at the
AUIPC, so the value is `low12(HI20_target + addend − label_VA)`, not the LO12's
own `S+A−P`, which landed 4 bytes low and printed `0x88` instead of `\n`).
Adesh-native ADOB objects keep the direct `+4`-addend convention and fall
through unchanged. Pinned by `linker/tests/riscv_compressed_relocation_test.rs`
(17/17, incl. `pcrel_lo12_pair_uses_hi20_target_not_lo12_pc` and the full-link
`pcrel_lo12_label_convention_links_to_hi20_target`). The cross-link suite
`tests/native_phase12_cross_link_test.rs` is 9/9; its no-host-fallback test now
hides Cargo's hashed `deps/` archive copies as well as the top-level archive.
`aarch64-unknown-linux-gnu` cross-links (277,416-byte ELF, `e_machine` 183).
**Checked-in exec suite + CI now landed (2026-11-16, §0.22):**
`tests/native_phase13_riscv64_exec_test.rs` (3/3 locally) builds hello-world and
a bare integer return through the real CLI in default/fast modes and executes
them under qemu-riscv64, asserting stdout bytes and exit code; stack-slot
programs are pinned as loud Phase 15 refusals. An integer return-register bug
(result discarded into x0 instead of a0) was found and fixed in `lower.rs`. The
suite is wired into the `foreign-linker-execution` CI job under
`ADESH_REQUIRE_FOREIGN_EXEC=1`; CI execution itself awaits the next dispatch run,
so the tier stays Tier 2 until CI runs it. See `CURRENT_STATE.md` §0.22.

**Desktop update — 2026-11-13:** the Mach-O signature now lies inside
`__LINKEDIT` on both architectures (it was past the segment end). Cross-build
output names follow the target. Explicit runtimes are no longer mixed with a
host runtime. A real-CLI desktop corpus passes 9/9 on Windows and on Linux
x86-64 via WSL; the macOS
execution and `codesign` jobs are wired, not run. Tiers unchanged. See
`CURRENT_STATE.md` §0.20.

**Scalar FP update — 2026-11-13:** AArch64 add/sub/mul/div now honor FP32
and FP64 widths and refuse other sizes. Native ELF/QEMU execution checks
72 GNU-reference result/exception cases plus forty-value FP32 spills.
FP negation/comparison/conversions and broader ABI work remain open.
CI is wired, not dispatched; Tier 2 unchanged. See `CURRENT_STATE.md` §0.19.

**Vector spill update — 2026-11-13:** aligned 16-byte slots, full-width
reload/writeback and register copies execute through the native ELF linker
under AArch64 and x86-64 QEMU. AArch64 v4f32 add/sub/mul and vector survival
across a clobbering call are checked. Required CI is wired, not dispatched;
no tier change. See `CURRENT_STATE.md` §0.18.

**AArch64 stack update — 2026-11-13:** S/D/Q stack transfers and scalar FP
allocator spills execute locally under QEMU, including unaligned slots and
large frames. Widths are honored and large addresses now use SP, not XZR.
Vector spill lowering followed in §0.18; scalar FP32 binary arithmetic in
§0.19. Full FP/SIMD ABI conformance remains open; required CI execution is
pending. See `CURRENT_STATE.md` §§0.17–0.19.

**AArch64 source update — 2026-11-12:** four real CLI source cases execute
under QEMU in both default and fast modes with a staged target runtime and
target libc. Print, exit, nested calls and a loop pass (eight executions).
The loop exposed reversed CSET predicates, now fixed with a failing-before
encoding regression. Required CI coverage is wired, not dispatched; Tier 2
is unchanged. See `CURRENT_STATE.md` §0.16.

**AArch64 startup update — 2026-11-12:** the linker-generated ELF entry now
passes QEMU execution locally (GNU assembly input, argc/argv/envp, stack
alignment, stdout and exit status). The old image crashed; its argc load
and envp scaling were wrongly encoded. Dedicated required CI job wired,
not dispatched. This is linker-startup coverage, not Adesh-source/codegen
execution conformance by itself; source coverage is recorded above.
AArch64 stays Tier 2. See `CURRENT_STATE.md` §0.15.

**PE DLL update — 2026-11-12:** Win64 DLL load, exported call, rebasing and
initializer behavior pass locally through `linker/tests/phase13_pe_dll_test.rs`.
Export-only DLLs now have a zero entry RVA; explicit missing/data entries fail.
The Windows CI step is wired but has not run. See `CURRENT_STATE.md` §0.14.

**Verification update — 2026-11-08:** the RV64 archive is built and staged locally
(44,077,682 bytes; 104 defined `aot_*` symbols). The remaining source-link blocker
is ELF relocation support, not packaging. Compressed branch/jump and ADD/SUB fixups pass eight
focused tests; the current refusal is relocation type 60 at offset `0x10b`. No RV64 execution is verified.
CI run 42396244918 failed before producing Apple archives. Windows payloads exist,
but compiler errors during packaging prevent a clean-release claim. See
`CURRENT_STATE.md` §0.13. This supersedes the archive-blocked descriptions below.

**Previous update:** 2026-11-07 (RISC-V **passes codegen**: `riscv64gc-unknown-linux-gnu`
no longer dies on the first symbol materialization. The backend now emits
`auipc rd, %pcrel_hi(sym)` + `addi rd, rd, %pcrel_lo(sym)` for a `Move` whose source is
a `Symbol`, expands `ParallelMove` through `ParallelMoveResolver::for_riscv64()` before
encoding, and defines the string pool it references via the shared
`targets::emit_module_data_sections`. Measured on a hello-world: the command that
reported `unsupported machine instruction Move { dst: Physical(5), src: Symbol("__str_0") }`
now reports `No runtime archive for target riscv64gc-unknown-linux-gnu` — the blocker
moved from the backend to packaging.
The relocation contract that link depends on is proven on **linked image bytes**, not
object bytes, by `linker/tests/riscv64_pcrel_symbol_pair_test.rs` (3 tests). RISC-V
defines `%pcrel_lo` relative to the `AUIPC`, but the relocation engine subtracts each
relocation's own address, so codegen passes `addend = 4` on `RiscV_PcrelLo12I`. Measured:
`.text` at `0x401000`, `.rodata` at `0x402000`; 17 pairs spanning a `0x1080` delta range
all reconstruct their symbol exactly; pairs 8–15 have `lo12` bit 11 set, so `hi20` rounds
up past the true delta (pair 8: delta `0x1840` = `0x2000` + sign-extended `0x840`). The
A/B that makes the `+4` load-bearing: the same object with addend 0 still links and still
produces well-formed instructions, but lands four bytes low. A backward reference at
`.text+0x2000` to `main` at `.text+0` decodes `hi20 = -2`, exercising the arithmetic
shift on a negative delta.
A silent-corruption bug surfaced while writing that test: `AdobV2::encode` mapped every
relocation kind outside its table to id 0 (`Absolute64`) and `decode` mapped unknown ids
back to `Absolute64`, and the table had no RISC-V entries — so `adeshlink strip` on a
RISC-V ADOB object turned 4-byte PC-relative fixups into 8-byte absolute ones and the
object still linked, just wrong. Ids 30–33 now round-trip and both catch-alls refuse with
`LNK008` instead of downgrading; kinds with no assigned id are refused rather than given
a newly invented persisted id.
Verification: `cargo test -p adesh-linker` green (59 lib + all integration suites,
including the 3 new image tests and 4 ADOB codec tests), `-p adesh-codegen` **107 passed**,
`native_phase11_codegen_loudness_test` **20 passed**, `native_phase12_cross_link_test`
**9 passed**, `native_phase7_riscv64_e2e_test` **5 passed**, `cargo fmt` and
`cargo clippy -p adesh-linker -p adesh-codegen --all-targets` clean.
Still **not execution-verified**: no riscv64 runtime archive exists on this host (building
one needs `gcc-riscv64-linux-gnu` + `libc6-dev-riscv64-cross`, which the never-dispatched
CI `runtime-archives` matrix already installs) and no qemu is present.)
Earlier: 2026-11-05 (Mach-O `LNK009` closed: `x86_64-apple-darwin` **links a
source program**. The compiler materialized a symbol address as `movabs` + an absolute
relocation inside `.text`; a Mach-O image is always PIE and dyld applies rebase fixups
only in `__DATA`/`__DATA_CONST`, so the first real source link failed
`error[LNK009]` for *every* program. The x86_64 backend now emits
`lea r64, [rip + disp32]` + a PC-relative relocation when the image format is Mach-O
and keeps `movabs` for PE and ELF. Byte-verified on the linked image:
`lea rcx, [rip+0xff5]` at `.text+4` resolves to `.rodata+0` — the program's own string.
Pinned by `tests/native_phase12_cross_link_test.rs::the_mach_o_image_needs_no_fixup_inside_text`
(9/9 in the suite now), whose non-vacuity was checked by reverting the guard: the test
fails with `LNK009`. Two findings came out of the fix: the guard originally could not
fire because `TargetDescriptor::object_format` names the ADOB *container* and is always
`Adob`, so `linker`-side image choice now comes from a new `TargetDescriptor::image_format()`;
and `LNK009` used to be unactionable, so Mach-O rebase records carry the object, section,
offset and symbol that produced them.
Earlier: 2026-11-04 (Phase 12 item 4: `tests/native_phase12_cross_link_test.rs`
links a hello-world source program to each of the 8 advertised native targets on a
Windows host and asserts the produced **image bytes** — ELF/PE/Mach-O header plus the
`aot_*` symbol table — not the exit code. 8/8 pass. Measured per target: the three
x86-64 archives (glibc, musl, Windows) and `aarch64-unknown-linux-gnu` **link**;
`riscv64gc` is refused in codegen before the archive is resolved; `x86_64-apple-darwin`
resolves its archive and fails the Mach-O link at `error[LNK009]` — closed the next
day, above; the two triples no CI job builds (`aarch64-apple-darwin`,
`aarch64-pc-windows-msvc`) fail with the missing-archive error. AArch64 links because
`emit_object` now defines the string pool it references (`__str_0` was an undefined
reference until this change). A `cross-link` CI job stages the `runtime-archives`
artifacts at `target/<triple>/debug/` and runs the suite on all three OSes; neither new
job has been dispatched.)
Earlier: 2026-11-03 (Phase 12 items 1–3: runtime archive resolution is
target-scoped — a cross build is offered only paths naming its own triple, the
memo cache is keyed by triple, and a missing archive names the triple, every
path searched and the build command; `scripts/build-runtime-archives.sh` builds
and stages the per-triple archives, packaging (`installer`, `Dockerfile`,
`scripts/release/*`) ships `lib/<triple>/`, and the CI `runtime-archives` job
builds 3 Linux + 2 Apple archives at debug and uploads them. The job has never
been dispatched, so no non-host archive exists yet.)
Earlier: 2026-11-02 Phase 11 tier realignment — `linker/src/target.rs`
now derives its tiers from what CI verifies and both CLIs print that same
table; RV32 is refused at backend selection and at entry-stub synthesis.
Earlier: 2026-11-01 silent-fallback gate — AArch64 and RISC-V both fail loudly
instead of emitting placeholders)
**Canonical status source:** `CURRENT_STATE.md` — reconciled in the same change
set as this audit; the two files agree.
**Verification rule:** a target is **execution-verified** only when a checked-in
test or CI job builds an artifact and runs it, asserting behavior. Emitting
bytes that nothing runs is **emission-tested**, not support. Since 2026-11-02
the tier labels in `linker/src/target.rs` follow this rule rather than
capability: Tier 1 = CI runs the artifact, Tier 2 = CI emits and parses it
back, Tier 3 = declared only. `linker/tests/phase11_target_tiers_test.rs`
pins each label to the suite that earns it.

---

## Matrix

**Additive WASM source path (2026-11-14):** explicitly selecting
`--codegen=wasm-standalone --target wasm32-unknown-unknown` now uses Adesh's
typed scalar HIR -> Machine IR -> relocatable WASM emitter and adeshlink's
in-memory module link. The default compiler described below is unchanged.
This new function-only path has no WASI/browser runtime, strings/collections,
globals or indirect calls yet, and does not change target tiers.
See `docs/WASM_STANDALONE.md` for the precise subset and validation commands.

| Target | Object format | Codegen | Linker / relocations | Execution verification | Pending / next blocker |
| :--- | :--- | :--- | :--- | :--- | :--- |
| `x86_64-pc-windows-msvc` | PE32+ | **Native** — 64-bit GPR + scalar SSE2, XMM0-13, stack args, Win64 shadow space, callee-saved, atomics, Win64 TLS, SEH `.pdata`/`UNWIND_INFO` | **Native PE** — imports/IAT, TLS dir, exception dir (`.pdata`/`UNWIND_INFO`), base relocs, ASLR, DLL export tables; ABS64 + PC32 | **Execution-verified (Tier 1)** — PE executables run incl. `msvcrt!puts` & TEB `thread_local` via `windows-pe-gate`; DLL load/export call locally verified (`phase13_pe_dll_test`). Win64 SEH (`native_phase19_win64_seh_test`, 4/4) is **Structurally Verified** on Linux and **Pending target platform execution** in `windows-pe-gate` CI. | vector ABI; PE DLL CI dispatch; Win64 SEH Windows CI run |
| `x86_64-unknown-linux-gnu` | ELF64 | **Native** — same subset as Windows (SysV variant) + `.eh_frame`/ALSD v1 landing pads | **Native ELF** — static + dynamic, PLT/GOT, JUMP_SLOT, COPY, GOTPCREL, PIE `RELATIVE`, TLS LE/IE, `.eh_frame`/`.eh_frame_hdr`, `_start` synthesis, GNU/COFF archives, GC + ICF | **Verified on target platform (Tier 1)** — static/dynamic ELF + `dlopen`; TLS LE/IE; Phase 18 source extern/variadic/aggregates/TLS/atomics; Phase 19 ELF x86-64 unwinding (3+ frames, rethrow, `defer`/ARC cleanup in `native_phase19_memory_lifetime_test`, 19/19), runtime bounds (`native_phase19_runtime_bounds_test`, 3/3), and native stdlib (`native_phase19_stdlib_test`, 5/5). Minimum GLIBC baseline: **GLIBC 2.35 (Ubuntu 22.04 LTS)** | cross-target runtime archives for non-host triples |
| `x86_64-unknown-linux-musl` | ELF64 (static + dynamic) | **Native** — same x86-64 subset | **Native ELF** — same relocations; TLS TPOFF64 | **Emission-tested in CI + dedicated musl job wired (locally executed against real musl `ld.so`)** — `tests/native_phase8_cross_compile_test.rs` emits/validates a musl ADOB on ubuntu/Windows/macOS (2026-11-02). The `musl-execution` CI job (ubuntu + `musl`/`musl-tools`, `ADESH_TLS_TEST_MUSL=1`) runs `tests/native_phase8_tls_ehframe_test.rs` against the real musl loader: **8/8 locally** (Kali WSL, 2026-11-17), dynamic initial-exec exits 47, static local-exec 42; default glibc path unchanged (8/8). CI execution pending dispatch. | **Dedicated musl CI job wired, not dispatched** — the opt-in `ADESH_TLS_TEST_MUSL=1` override forces the musl triple (linker emits `PT_INTERP=/lib/ld-musl-x86_64.so.1`; a missing loader fails loudly, never a glibc fallback). Tier 2 until the job runs in CI. |
| `aarch64-unknown-linux-gnu` | ELF64 | **Implemented subset, loud on unsupported forms** — integer/AAPCS64 path; width-correct scalar FP32/FP64 add/sub/mul/div; S/D/Q transfers including unaligned/large-frame slots; full-width vector allocation/spills; typed v4f32 add/sub/mul (§§0.18–0.19); verified AAPCS64 memory intrinsics (`memcpy`, `memmove`, `memset`, `memcmp`). | **Native ELF** — ADRP/ADD and GOT (`ADR_GOT_PAGE`/`LD64_GOT_LO12_NC`) symbol materialization, TLSDESC Local-Exec relaxation, real BL relocation offsets, module data sections and static startup; dynamic CLI subset consumes target runtime/libc. Missing target archives are loud errors, never host fallbacks. | **Locally executed under QEMU across Phase 14 conformance corpus with differential x86-64 parity, CI pending** — all 5 fixtures (`arithmetic`, `branching`, `loops`, `functions`, `arrays`) execute byte-exact under QEMU in default and fast modes (`native_phase14_aarch64_conformance_test`, 6/6); startup and Phase 13 source fixtures pass (`native_phase13_aarch64_exec_test`, 4/4); S/D/Q roundtrips; scalar/vector pressure and call preservation (`aarch64_stack_exec`); 72 GNU-reference scalar result/FPSR checks and FP32 spills (`aarch64_scalar_fp_exec`). Tier 2 unchanged. | Required CI execution and CI-produced archives; FP negation/comparison/conversions; wider vector types; broader FP/SIMD ABI. Apple/Windows AArch64 runtime and execution coverage remain separate gaps. |
| `aarch64-apple-darwin` | Mach-O 64 | **Implemented** — AAPCS64 path | **Native Mach-O** — BRANCH26, PAGE21, PAGEOFF12, TLVP, ADDEND; TLS is emitted as `__thread_data`/`__thread_bss` plus a `__thread_vars` descriptor table; dyld bind/rebase, exports trie, stubs/GOT parse-back tested | **None** — `linker/tests/macho_dyld_binding_test.rs` decodes the dyld structures but never runs under dyld | **Measured 2026-11-04:** a source build does not reach the Mach-O link — `adesh build --target aarch64-apple-darwin` fails at archive resolution ("No runtime archive for target aarch64-apple-darwin"), because no job has yet built the archive the `runtime-archives` macOS entry would produce. Then: dedicated link-and-run on the macOS CI runner; TLV execution; code-signature acceptance by real dyld |
| `x86_64-apple-darwin` | Mach-O 64 | **Native** — x86-64 subset. A symbol address is materialized per **image** format: `lea r64, [rip + disp32]` + `PcRelative32` (addend −4) on Mach-O, `movabs` + `Absolute64` on PE and ELF, because dyld cannot rebase a pointer inside `__TEXT`. Gated on `TargetDescriptor::image_format()` — the descriptor's `object_format` is always `Adob` (it names the emitted container), so branching on it silently never fires; pinned by `crates/adesh-object/src/target.rs::image_format_comes_from_the_operating_system_not_the_emitted_container` and `crates/adesh-codegen`'s `a_symbol_address_is_pc_relative_only_on_mach_o` | **Native Mach-O** — x86_64 SIGNED/BRANCH/GOT/TLV relocations, libSystem routing, runtime archive symbol lookup. **Links a source program since 2026-11-05:** `adesh build --target x86_64-apple-darwin --emit=exe` resolves `target/x86_64-apple-darwin/release/libadesh_runtime.a` and produces a 17,194-byte `MH_MAGIC_64` / `MH_EXECUTE` / `MH_PIE` image, `cputype` `0x01000007`, with the `aot_*` runtime from the archive and `_write`/`__exit` bound through `__got`. Before that it failed `error[LNK009]: cannot rebase address 0x100001006` for *every* program, because the compiler put an absolute pointer in `__text`; the refusal is now actionable — rebase records name the object, section, offset and symbol | **Indirect only; dedicated link-and-run suite wired, not run** — `tests/static_imports_test.rs` `--aot` path executes Mach-O binaries on macOS CI; `tests/native_phase13_macho_exec_test.rs` (Phase 13 item 4, 2026-11-17) is a dedicated macOS link-and-run gate (build → dyld → execute, asserted stdout/exit + `codesign --verify`; hello/print exercises a dyld-bound libSystem `_write`), wired into the `desktop-execution` macOS matrix but not dispatched. No bind/rebase runtime assertion yet; a Windows host cannot execute the image | A dedicated macOS execution test (build + run + asserted output on the macOS runner) and runtime verification of `__stubs`/lazy binding; `x86_64-apple-darwin` stays Tier 2 — link-verified, not run — until then |
| `riscv64gc-unknown-linux-gnu` | ELF64 | **Implemented, execution-verified across full Phase 15 corpus under QEMU (Tier 1 parity)** — RV64GC LP64D, scalar FP, atomics, vector encodings, RVC alignment; unencodable variants fail loudly. Integer and FP register <-> StackSlot moves (`ld`/`sd`, `fld`/`fsd`), frame setup (`sp`/`s0`), callee-saved preservation, and function return routing (`a0`/`fa0`) are fully implemented. PCREL_HI20/PCREL_LO12 pairs, GOT sequences, and TLS General Dynamic relocations (`R_RISCV_TLS_GD_HI20=22`) with 16-byte `struct tls_index` GOT lowering operate correctly without crash or miscompile. Native memory intrinsics (`memcpy`, `memmove`, `memset`, `memcmp`, `fabs`, `fabsf`) and `environ` synthesis are wired. | **Native ELF** — CALL/JAL/BRANCH/HI20/LO12_I/LO12_S/PCREL_HI20/PCREL_LO12, TLS GD/GOT, `_start` synthesis, PLT/GOT; static structure tested | **Locally executed under QEMU across Phase 15 conformance corpus with differential x86-64 parity, CI pending** — all 5 fixtures (`arithmetic`, `branching`, `loops`, `functions`, `arrays`) execute byte-exact under QEMU in default and fast modes (`native_phase15_riscv64_conformance_test`, 6/6); hello-world, integer-return, functions and loops pass (`native_phase13_riscv64_exec_test`, 4/4). Full differential parity with `x86_64-unknown-linux-gnu` is verified with matching exit statuses and stdout. Tier 2 unchanged until CI executes. | Required CI execution of the checked-in qemu-riscv64 suite (wired in CI); scalar FP comparisons/conversions; wider vector encodings. RV32 is explicitly refused (Option B). |
| `riscv32imac-unknown-none-elf` | ELF32 | **Refused at backend selection** — `create_backend` rejects `Architecture::RiscV32` with a `CodegenError` naming the triple and the reason (the RV backend is RV64-only), before any function body is encoded. Pinned by `tests/native_phase11_codegen_loudness_test.rs::riscv32_is_refused_at_backend_selection`. | **Refused for executables** — the linker synthesizes only x86_64/AArch64/RISC-V-64 `_start` stubs, so an RV32 link without a provided `_start` is a loud error instead of an RV64 stub. Pinned by `linker/tests/phase11_riscv32_entry_stub_test.rs`. | **None** — and no longer claimed otherwise: the target is Tier 3 and is not advertised as codegen-validated | Either implement ILP32 lowering + a real RV32 entry (Phase 15), or keep it refused |
| `wasm32-unknown-wasi` | WASM binary | **Real compiler backend** — emits `wasi_snapshot_preview1.fd_write` plus conditional `clock_time_get` (`Date.now()` / `__wasi_clock_now_ms`), `random_get`, `proc_exit`, `env.adesh_*` host net ABI, first-fit free-list `__adesh_alloc`/`__adesh_free`, and `cabi_realloc`; exports `main`/`malloc`/`free`/`cabi_realloc`/`memory`; execution-verified under `wasmtime` (`tests/wasm_wasi_compiler_test.rs` 3/3, `tests/phase22_differential_parity_test.rs` 5/5) | **Linker cross-links objects** — type/import/function/table/memory/global/export/element/data-count/code/data are emitted from a link plan; `R_WASM_*` fixups patched in place; `adeshlink --target wasm32-*` / `--format wasm` | **Execution-verified on two engines (V8 + Cranelift/wasmtime)** — `tests/wasm_wasmtime_execution_test.rs` 7/7, `tests/wasm_wasi_compiler_test.rs` 3/3, `tests/phase22_differential_parity_test.rs` 5/5, `tests/phase21x_wasm_host_test.rs` 9/9 | `args_get`/`environ_get`; raw OS sockets/threads refused (`WASI-NET-E001`, `WASM-ASYNC-E001`); float printing is six-digit rounded decimal |
| `wasm32-wasi-preview2` | WASM Component (`\0asm` `0x0d`) | **Real Component Model compiler** — wraps core WASI module via `component::wrap_core_as_component` + `wit_abi.rs` (`ComponentTypeSection`, `ComponentImportSection` kebab-case, `canon lower`/`canon lift`, `InstanceSection`, `run: func()`, `cabi_realloc`, `main-module`) | Component Model wrapping via `wasm-encoder` 0.236.1 + `wit-parser` 0.236.1 | **Execution-verified under `wasmtime` Component Linker** — `tests/phase22_wit_canonical_abi_test.rs` 5/5 (`wasmtime::component::Linker::instantiate` + `run`), `tests/phase21x_component_test.rs` 1/1, `tests/phase22_differential_parity_test.rs` 5/5 | Full `wasi:http` / `wasi:filesystem` / `wasi:sockets` WIT world bindings beyond `run` + `fd-write` |
| `wasm32-unknown-unknown` | WASM binary | **Real compiler backend** — `env.*` imports (`print_f64`, `print_str`, `alloc`, `concat2`, `file_write_str`, optional `date_op`, 14 `adesh_http_*`/`adesh_ws_*` host imports incl. binary WS & runtime string args), `async fn` state-machine coroutines (`async_sm.rs`); exports `main`/`malloc`/`memory` | **Same linker** — relocations applied, cross-object and indirect calls resolved, entry exported; defined tables/globals remain loud | **Execution-verified in Node, wasmtime, and headless Chromium (Playwright JSPI)** — `playwright_wasm_e2e.mjs` 4/4 (`jspi=true`), `playwright_{fetch_get,websocket_echo,cors_denied}.mjs` 3/3, `tests/phase21x_wasm_host_test.rs` 9/9 (incl. 17/17 examples & `failure_injection_test.mjs`) | Raw TCP/UDP/DNS/TLS/ATP & OS threads explicitly refused (`WASM-NET-E001..E004`, `WASM-ASYNC-E001`) |
| `thumbv7em-none-eabihf` | ELF32 | **Proof-of-concept** — 146-line Thumb-2 ALU subset only | Embedded library modules (linkscripts, IVT, crt0, flash/HEX/SREC writers) are unit-level only; no end-to-end firmware link | **None** | Either build an end-to-end firmware link + qemu/hardware test, or mark the target unsupported |
| `i686-unknown-linux-gnu` | ELF32 (static non-PIE) | **Implemented integer/string/x87-`f64`/static-TLS subset, loud on unsupported forms** — 32-bit GPRs, cdecl stack arguments (4-byte int/ptr, 8-byte `f64`), EAX/ST(0) returns, frame-resident `fstp qword` x87 `f64` with CFG stack-depth verifier (`verify_x87_stack_discipline`), loads/stores (including 8-byte split global/TLS `f64`), unsigned/signed narrow conversions, NaN-safe `fucomip`, spills, 64-bit runtime-helper parameter marshalling; `f32`, genuine `i64`/`u64`, and aggregates refused | **Native static ELF32** — `.text`/`.rodata`/`.data`/`.bss`/`.tdata`/`.tbss`, `PT_TLS`, `R_386_{32,PC32,PLT32,16,8,TLS_LE}`, dynamic `shstrtab` index, width-correct REL implicit addends, TLS-aware `_start` (`mmap2` + `set_thread_area` only when `PT_TLS` present); dynamic/PIE ELF32, GOT/general-dynamic TLS, and PE32 refused | **Emulator executed (`qemu-i386`) and structurally validated (`readelf`) in CI (`low-width-execution`, Tier 1)** — `native_phase22_i686_exec_test` 19/19 (default and `--fast` modes, x87 edge cases, `.tbss`-only/mixed TLS, non-TLS `f64` globals, narrow/mixed helper marshalling, loud diagnostics), `i686_gcc_interop_test` 6/6 (bidirectional C `double` & int interop + `readelf -h -l -S -s -r` audit), `low_width_differential_test` 6/6 (incl. 68-case `f64` print/arithmetic fuzzing & high register pressure) | `f32`, genuine `i64`/`u64` (requires 64→32 pair legalization + runtime helpers), aggregates/handles, multithreaded TLS (no thread-creation path), dynamic/PIE ELF32, PE32 (`UnsupportedFormat`). Tier 1 covers only this verified subset |
| `i8086-unknown-dos` | MZ `.EXE` / `.COM` | **Implemented 16-bit + 32-bit pair-legalized (`i32`/`u32`) subset, loud on unsupported forms** — 16-bit registers and pointers, real-mode segmented memory model (Profile B), `PairLegalizeProfile::i8086()` (`AddWithCarry`/`SubWithBorrow`/`CompareWithBorrow`); `i64`/`u64` and `f32`/`f64` refused at compile time (`low_width_conformance_test`, `i8086_dos_exec_test`) | **Native MZ/COM images** from the 16-bit backend + `__i8086_{mul,div,mod,shl,shr,sar}32` and `aot_print_{i32,u32}` | **Verified on target emulator (`dosbox-x`) locally and in CI (`low-width-execution`, Tier 1)** — `i8086_dos_exec_test` 4/4 (`.EXE`, `.COM`, `--fast`, 32-bit arithmetic & control-flow conformance matrix); `low_width_differential_test` 6/6 | `f32`/`f64`, `i64`/`u64`, and runtime features that need an OS remain refused; Tier 1 covers only the verified 16/32-bit integer subset |
| `avr-unknown-unknown` | ELF32 / Intel HEX firmware | **Implemented 8-bit subset, loud on unsupported forms** — 8-bit registers, 16-bit pointers, Harvard flash/SRAM (Profile C); i8/i16 native, i32 legalized; floating point refused (no FPU) | **Native firmware image** for ATmega328P (`avr5`) | **Emulator executed under simavr locally and in CI (`low-width-execution`, Tier 1)** — `avr_simavr_exec_test` 2/2 (ATmega328P, 16 MHz); differential i16 programs & high-pressure spills match the reference (`low_width_differential_test` 6/6) | No hardware execution; floating point refused; Tier 1 covers only the verified ATmega328P subset |
| `dsp56000-unknown-unknown` | Motorola `.LOD` (P/X/Y records) | **Experimental Tier 2, emitted-bytes VM executed** — 24-bit words, i8–i32 legalized (`div/mod/shift` 32-bit linker helpers stubbed), i64/f32/f64 refused at lowering (Profile D) | **Native `.LOD` writer**; no ADOB execution container | **Emitted-bytes VM executed (`Dsp56kVm`, `dsp56000_codegen_lod_test` 6/6)** — executes `.LOD` `P:/X:/Y:` words in default and `--fast` modes (calls, recursion, spills, loops, pointers, globals, signed output via `X:$FFE0` SCI, non-vacuity); no external third-party `sim56000` simulator in CI or on host | External third-party DSP56000 simulator or hardware run before Tier 1 promotion; full 32-bit `div/mod/shift` linker helpers (currently stubs); `i64`/`f32`/`f64`/async/OS runtime refused |
| `i686-pc-windows-gnu` | PE32 | **Refused / not implemented** | **PE32 loudly refused (`UnsupportedFormat`)** (`phase11_x86_handler_refusal_test`) | **Unverified / None** — no Wine or Windows i686 execution exists | Implement PE32 and a Wine/Windows i686 execution gate; remains Tier 3 |
| `nvptx64-nvidia-cuda` | ADOB kernel package | **None** — source text re-embedded | Container packaging only | **None** | Unchanged scaffolding |
| `amdgcn-amd-amdhsa` | ADOB kernel package | **None** — source text re-embedded | Container packaging only | **None** | Unchanged scaffolding |
| `quantum-circuit-qasm3` | QIRB container | **None** — no language-level `qubit` construct | Container embed | State-vector simulator + QASM 3.0 export only | Unchanged; no hardware backend |

---

## Pending by target (summary)

| Target | Blocking gap | Severity |
| :--- | :--- | :--- |
| `aarch64-unknown-linux-gnu` | Full Phase 14 conformance corpus (arithmetic, branching, loops, functions, arrays) passes byte-exact under QEMU with differential x86-64 parity; memory intrinsics and TLSDESC Local-Exec relaxation implemented. CI execution remains pending; FP negation/comparison/conversions, wider vectors, and full FP/SIMD ABI remain open. See §0.25. | **Medium** — verified subset complete; Tier 2 until required CI executes. |
| `i8086-unknown-dos` | Execution and differential coverage run only in the `low-width-execution` CI job (green on `655841f`); wider integers, FP, and OS-dependent runtime features stay refused | Medium |
| `avr-unknown-unknown` | Same as `i8086-unknown-dos`; no hardware validation of firmware images | Medium |
| `dsp56000-unknown-unknown` | Verified via in-repo emitted-bytes `Dsp56kVm` (`dsp56000_codegen_lod_test` 6/6), but no external third-party simulator or hardware run; 32-bit `div/mod/shift` linker helpers are stubs | Medium (VM-executed, Tier 2) |
| `x86_64-pc-windows-msvc` | PE DLL CI dispatch (locally verified); vector ABI. Phase 18 source ABI done (`windows-pe-gate`) | Medium |
| `x86_64-unknown-linux-gnu` | Runtime unwinder test; cross-target runtime archives. Phase 18 source ABI done | Medium |
| `x86_64-unknown-linux-musl` | Dedicated musl CI job **wired** (`musl-execution`, `ADESH_TLS_TEST_MUSL=1`); TLS suite 8/8 locally against the real musl loader (2026-11-17). CI execution pending dispatch; emission covered since 2026-11-02 | Low |
| `aarch64-apple-darwin` | Any execution at all under dyld; TLV execution; and no archive builder has ever run for it, so a source build still stops at resolution (2026-11-04). Measured again 2026-11-05: the archive is the *only* blocker — the AArch64 backend emits no `Absolute64` relocation at all (a repo-wide grep over `crates/adesh-codegen/src/targets` finds them only in the x86_64 backend), so the `LNK009` class that blocked `x86_64-apple-darwin` is not waiting behind it | High |
| `x86_64-apple-darwin` | **`LNK009` — FIXED 2026-11-05.** The compiler baked a symbol address into `__text` as `movabs` + an absolute relocation; a Mach-O image is always PIE and dyld rebases only writable segments, so *every* source link failed in the writer. The x86_64 backend now emits `lea r64, [rip + disp32]` for a Mach-O image (and keeps `movabs` for PE/ELF), and the target links: 17,194-byte `MH_EXECUTE`+`MH_PIE` image with the archive's `aot_*` runtime and `_write`/`__exit` bound via `__got`, with the `lea` verified to resolve onto the program's own string. Still open: any execution under real dyld — the image is parsed back, never run (a Windows host cannot), which is why it stays Tier 2 | **Medium** — it links; running it is the gap |
| `riscv64gc-unknown-linux-gnu` | Full Phase 15 conformance corpus (arithmetic, branching, loops, functions, arrays) passes byte-exact under QEMU with differential x86-64 parity; register/StackSlot lowering, TLS General Dynamic GOT resolution, and memory intrinsics implemented. CI execution remains pending; scalar FP comparisons/conversions and wider vector encodings remain open. See §0.26. | **Medium** — verified subset complete; Tier 2 until required CI executes. |
| `riscv32imac-unknown-none-elf` | Refused at backend selection and at `_start` synthesis — no RV64 bytes reach an RV32 image; ILP32 lowering itself is still absent | High (not functional) — **no longer advertised as validated** |
| `wasm32-unknown-wasi` / `-unknown-unknown` | The linker routes imports but provides no WASI runtime of its own. Multi-object linking, indirect calls, execution on two engines in CI, and the compiler's `wasi_snapshot_preview1.fd_write` ABI are **done** | Medium |
| `thumbv7em-none-eabihf` | No end-to-end firmware link or execution | Medium (PoC) |
| GPU / quantum | Unchanged scaffolding | — |

## Next important (ordered)

The phase-by-phase execution plan for these items is
`NEXT_IMPLEMENTATION_PLAN.md` (Phases 11–21).

1. **Backend correctness gate — DONE for AArch64 and RISC-V 2026-11-01.** The `_
   =>` NOP fallback and every silent operand-drop in
   `crates/adesh-codegen/src/targets/aarch64/mod.rs` now return a `CodegenError`
   naming the `MachineInstruction` variant and its function;
   `tests/native_phase11_codegen_loudness_test.rs` pins the gate (29 unencodable
   variants, 14 unencodable operand forms, the unallocated-register pre-encode
   check, a no-unintended-NOP scan over emitted `.text`, and BL-site relocation
   offsets). The same gate was applied to RISC-V the same day: 21 variants and 43
   operand forms refused, the `sp`-based vector load/store and `Parity`/`NotParity`
   defaults gone, plus branch-fixup range checks. x86_64 was already loud and the
   embedded backend ships as a loud stub; the wasm backend has its own
   unsupported-instruction suite. On 2026-11-02 the same rule was applied one
   level up: RV32 is refused while the backend is selected, and the linker
   refuses to hand an RV32 executable its RV64 `_start` stub. The IA-32
   linker fallback is also closed: `Arch::X86` selects `X86Arch`, which
   refuses unsupported relocations with `LNK008` (see the i686 row above).
   AArch64 startup and four source fixtures execute locally under QEMU in
   default/fast modes; required CI execution remains pending (§0.16).
2. **Execution verification for Mach-O** — link and run a produced binary on
   the macOS CI runner for both `aarch64-apple-darwin` and
   `x86_64-apple-darwin`, including a dyld-bound import and a TLV access. Every
   structural test passing means nothing until dyld accepts the image. Ordered
   ahead of it as of 2026-11-04: `x86_64-apple-darwin` cannot link a source
   program at all (`error[LNK009]` — measured again below, the x86_64 backend
   baking an absolute address into `.text`, not a fixup placed by the writer), and
   `aarch64-apple-darwin` has no archive in any CI run, so neither reaches the
   stage where a run could be attempted. **The first of those two is closed
   2026-11-05** — `x86_64-apple-darwin` links a source program (see the matrix
   row), so its only remaining gap is the run itself; `aarch64-apple-darwin`
   still stops at archive resolution, which is now the sole item keeping it back.
3. **Target runtime archives** — **done in code, and a cross link is now proven
   on a host that can stage an archive (2026-11-04).**
   Resolution is target-scoped: `target/<triple>/<profile>/`, an install's
   `lib/<triple>/` and `$ADESH_RUNTIME_DIR/<triple>/` are searched before
   anything else, host directories are only reachable for the host triple, and
   the missing-archive error names the triple, lists every path asked for and
   prints the command that stages one. `scripts/build-runtime-archives.sh` builds
   and stages the archive per triple (default `--profile debug`), the CI
   `runtime-archives` job runs it for the Linux cross targets on Ubuntu and for
   both Apple triples on macOS, Unix/Docker/Windows packaging ships
   `lib/<triple>/`, and a new `cross-link` job downloads those artifacts, stages
   them at `target/<triple>/debug/` and runs Phase 12 item 4 —
   `tests/native_phase12_cross_link_test.rs`, 8 tests, which asserts on the image
   bytes rather than the exit code. Locally measured on a Windows host: 4 of the 8
   targets link (three x86-64 archives and `aarch64-unknown-linux-gnu`), the rest
   fail loudly for reasons named in their matrix rows. One thing keeps this open:
   **neither job has been dispatched**, so every non-host archive in that run was
   built by hand on this machine and no CI log yet shows one being built or
   consumed.
4. **RISC-V archive + execution** — the archive is built and staged, and a
   hello-world **links and runs under qemu-riscv64 locally** (2026-11-16,
   byte-exact stdout). The 8-byte `RiscV_Call` width, the RISC-V calling
   convention (`a0`/`a1`) and `PCREL_LO12`↔`HI20` pairing are landed and pinned
   (`riscv_compressed_relocation_test` 17/17). The qemu-riscv64 execution suite
   is now **checked in** (`tests/native_phase13_riscv64_exec_test.rs`, 3/3:
   hello-world + integer-return execute, stack-slot programs pinned as loud
   Phase 15 refusals) and **wired into CI** (`foreign-linker-execution`,
   `ADESH_REQUIRE_FOREIGN_EXEC=1`); an integer return-register bug (x0→a0) was
   fixed in `lower.rs`. Remaining: CI execution of that suite, and lowering
   beyond hello-world (RISC-V stack/frame-pointer registers, FP argument
   classification, spilled atomics, indexed/vector load/store).
5. **WASM linker coverage** — execution is now verified on two engines in CI
   (V8 through Node, Cranelift through the workspace `wasmtime` dependency),
   multi-object links resolve cross-object calls and data, and indirect calls
   dispatch through a linker-defined table. The compiler emits real
   `wasi_snapshot_preview1` imports for `-wasi` triples; the linker still
   routes imports but provides no WASI runtime of its own.
6. **Source-level ABI surface** — `extern`, variadic functions, aggregate
   parameters, atomics, and TLS syntax, so the Phase 2 MachineIR/FFI features
   become reachable from Adesh source.
7. **Shared-library execution** — PE DLL load/export call, rebasing and
   initialization pass locally (2026-11-12); the named Windows CI step awaits
   execution. Mach-O dylib loading remains unverified. ELF is already verified
   through `dlopen`/`dlsym`.
8. **Windows CI gap — DONE 2026-11-02.** The three
   `tests/native_phase8_jit_native_conformance_test.rs` failures were generated
   import statements embedding unescaped Windows paths (the lexer collapses an
   unknown `\X` to `X`, so `C:\Users\…` became `C:Users…` → OS error 123). The
   suite now renders every interpolated path through `adesh_string_body`, which
   escapes `\` and `"`; it passes 10/10 on Windows and is named in the Windows
   CI job.
9. **Realign target tiers — DONE 2026-11-02.** `Target::tier()` in
   `linker/src/target.rs` is derived from CI verification, not capability:
   Tier 1 = a CI job builds the artifact **and runs it** with asserted output or
   exit status (`x86_64` Windows/Linux-GNU, `wasm32` WASI and freestanding, the
   last on two engines); Tier 2 = emitted and parsed back, never executed
   (AArch64 Linux/macOS/Windows, `x86_64-apple-darwin`, RISC-V 64, musl);
   Tier 3 = declared only. The previous labels overstated AArch64 (it was
   `Tier1Supported`) and understated WASM (an earlier revision moved it to
   Tier 2 before CI ran its linked modules on two engines). The user-visible
   lists are now data-driven from the same table
   (`ADVERTISED_TARGETS` + `advertised_by_tier()` +
   `TargetTier::advertised_heading()`), so `adesh target list` and
   `adeshlink targets` cannot drift from `tier()`; Android
   (`aarch64-linux-android`, `armv7-linux-androideabi`, `aarch64-apple-ios`) is
   no longer offered at all, and `i686`, `riscv32*`, `armv7`/Thumb and
   `powerpc64le` appear only under Tier 3 with a summary that names the refusal.
   `x86_64-pc-windows-gnu` dropped from Tier 1 to Tier 2 for the same reason:
   every suite that links **and runs** a PE asks for the `-msvc` triple.
   `linker/tests/phase11_target_tiers_test.rs` pins
   each label to the suite that earns it and refuses any advertised summary
   that claims more than its tier, and
   `linker/tests/phase11_riscv32_entry_stub_test.rs` pins that a refused
   target is not labelled codegen-validated.

## Corrections applied to CURRENT_STATE.md (2026-10-24)

The following stale claims were corrected in `CURRENT_STATE.md` in the same
change set:

* **Mach-O TLS "fails the link loudly (no TLV emission)"** — the Mach-O writer
  emits `__thread_data`/`__thread_bss` plus `__thread_vars` descriptors and
  TLVP/ADDEND relocations. Execution is still unverified.
* **"Shared-library execution remains unverified"** — ELF shared-library
  execution *is* verified by `test_shared_lib_dlopen_dlsym_and_call_executes`
  in `tests/native_phase8_dynamic_elf_test.rs`. PE DLL and Mach-O dylib
  execution were unverified at that audit. PE DLL execution is now locally
  verified (2026-11-12, §0.14); Mach-O dylib execution remains unverified.
* **AArch64 "Implemented & Tested"** — codegen and relocations are implemented,
  but the backend silently NOPs unsupported instructions and emits approximate
  relocation offsets. The stale row overstated correctness, not just execution.
  Both defects are now closed: real call-site relocation offsets landed first, and
  the silent NOP fallthrough became a loud `CodegenError` on 2026-11-01. Execution
  remains unverified, so the row still is not a "Tested" claim. On 2026-11-04 the
  "cannot build a source program at all" half of the claim also became false: with
  a per-target archive staged the target links, the last gap having been
  `emit_object` emitting string references without defining the string pool.
* **RISC-V "Proof-of-concept"** — the backend is broader than that (RV64GC, FP,
  atomics, vectors), and since 2026-11-07 a hello-world encodes completely and
  stops at the missing runtime archive, so "unreachable from source" is no longer
  accurate either; treat it as "implemented backend, archive-blocked".
  The 2026-11-01 silent-fallback review gate found RISC-V was *not* uniformly loud
  there — its vector, load/store and atomic arms substituted placeholder registers
  (`unwrap_or`) for operands they did not recognize, `VectorLoad`/`VectorStore`
  hardcoded `sp` as the base, `SetCc`/`BranchCc` collapsed `Parity`/`NotParity` onto
  a constant `0` and onto `Equal`, and widths and shift counts outside their fields
  defaulted. That whole class is closed on 2026-11-01: each case is a `CodegenError`
  naming the instruction and function, and the forms that need unimplemented
  addressing (spilled atomics, indexed `Load`/`Store`, vector load/store) are refused
  instead of approximated.
* **`x86_64-apple-darwin` relocations listed as "—"** — x86_64 Mach-O
  relocations (SIGNED, BRANCH, GOT, TLV) are implemented and tested.
* **Native JIT "imported modules are rejected"** — imports are now handled by
  the shared static pre-link path for NJIT/AOT/WASM (`tests/static_imports_test.rs`).
  Conformance is still not systematically asserted; the Windows-only 3/10
  failure in the conformance suite is a test-side path-escaping bug.

## Target Discovery & Capability Inspection

The compiler provides introspection for all targets:

```bash
adesh target list
adesh target info x86_64-pc-windows-msvc
adesh target info aarch64-apple-darwin
```

## Runtime ABI v2 development

The runtime provides a partial v2 contract and handle table. Existing engines continue using legacy paths. See [implementation status](docs/runtime-abi-v2/IMPLEMENTATION_STATUS.md) for verification and pending work.
