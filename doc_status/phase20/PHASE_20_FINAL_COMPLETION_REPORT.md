# Phase 20 — Final Completion Report

**Branch:** `phase-20-native-async-runtime` (PR #52, base `main`)
**Final commit:** `5539780` — `native(aot): fail the process on uncaught cooperative throws in the entry function`
**Final CI:** GitHub Actions run [`46263565126`](https://github.com/adeshlang/adeshlang/actions/runs/46263565126) — all 13 checks completed without failure.
**Companion document:** [`PHASE_20_FINAL_CERTIFICATION.md`](PHASE_20_FINAL_CERTIFICATION.md)

---

## 1. Outcome

Phase 20 (native async runtime, coroutine compiler, concurrency, and async I/O) is complete on every gated platform. The last open items from the previous certification draft were Windows and macOS live execution and the green CI run. Both are now closed by CI on the final commit.

## 2. CI Evidence (final commit `5539780`)

| Check | Result |
| --- | --- |
| Light checks | pass |
| Workspace checks | pass |
| Windows PE gate (`windows-latest`) | pass |
| Mach-O dyld gate (`aarch64-apple-darwin`) | pass |
| Mach-O dyld gate (`x86_64-apple-darwin`) | pass |
| Low-width targets (i686, 8086, AVR, DSP56000) | pass |
| cargo audit | pass |
| AArch64 + RISC-V native execution (QEMU) | skipped (matrix job, not required on this trigger) |
| Runtime archives (matrix) | skipped (matrix job) |
| musl TLS execution (dedicated) | skipped (dedicated job) |
| Cross link (matrix) | skipped (matrix job) |
| Checks (matrix) | skipped (matrix job) |
| Desktop native execution (matrix) | skipped (matrix job) |

The six skipped jobs are conditional matrix or dedicated jobs. The CI run reports them as skipped, not failed. The required gates for this phase (Light, Workspace, Windows PE, both Mach-O arches, low-width, and cargo audit) all completed successfully.

## 3. Defects Closed During CI Convergence

Each row was a failure observed on a CI run. The fixes are in production code; the only test change is the new regression test added with `5539780`.

| Commit | Platform | Defect | Fix |
| --- | --- | --- | --- |
| `fc78667` | macOS, Windows | Darwin JIT `mmap`/`RTLD_DEFAULT`, Mach-O `_tlv_atexit` import, AArch64 regalloc in E2E, Win64 SEH rethrow test | Fixes for each item in the commit message |
| `32eeaa3` | AArch64 | `Move` into a `StackSlot` was unsupported, so ADOB emission failed | `StackSlot` destination encoding for immediate, symbol, and slot sources |
| `920285a` | macOS (Mach-O) | Stale PC-relative addends for non-extern and `SIGNED_n` relocations; `SUBTRACTOR`/`UNSIGNED` pairs ignored; TBss alignment | Correct addend math in `linker/src/macho/reader.rs`; `DiffSet`/`DiffSub` pair resolution and TData padding in `linker/src/layout.rs` |
| `d5a7166` | AArch64 (macOS) | Undefined imports not emitted, so stdlib shims such as `adesh_std_async_sleep_ms` were not selected | `AArch64Backend::emit_object` emits undefined import symbols for every referenced import |
| `5539780` | macOS (both arches) | An uncaught `throw` on cooperative-exception targets left the process exiting 0 | Entry function calls `adesh_rt_exit_if_uncaught`, which exits 101 when an exception is still pending |

Earlier in the phase, a CLI CFG validation regression (E0502) was traced to CFG construction and fixed in `2236e7d`, which preserves structural `try`/`catch` blocks. The runtime audit (waker, executor, coroutine frame, scope, sync, and I/O resource safety) and the low-width and four-backend parity audit also produced fixes in `f7d7e54`.

## 4. Local Verification on the Final Commit

- `cargo fmt --all` — clean.
- `cargo clippy --workspace --all-targets -- -D warnings` — clean.
- `cargo test -p adeshlang --tests` — full root-crate integration suite passes, with no `test result: FAILED` lines.
- `cargo test --test phase20_async_e2e_test --test phase20_backend_parity_test --test cli_exception_cfg_regression_test` — 7/7 CLI exception tests, 14/14 E2E (including the new `test_uncaught_throw_in_entry_exits_through_runtime_on_cooperative_targets`), 6/6 parity.

Local runs were on Linux x86_64 only. The macOS and Windows behavior is established by the CI runs above, not by local execution.

## 5. Known Limitations

1. **Regular file I/O** dispatches through the bounded blocking pool; a kernel-async `io_uring` backend is a documented future optimization.
2. **WASM-WASI** rejects OS-only async modules, `spawn`, and standalone scalar async mode with `WASM-ASYNC-E001`. This is deliberate and not a silent fallback.
3. **TLS, HTTP, DNS, and WebSocket** are not part of Phase 20. The stream and socket abstractions are ready for Phase 21.

## 6. Follow-Ups

- Phase 21 ecosystem layers: audited TLS, async DNS, HTTP client and server, and a live runtime telemetry viewer consuming `global_runtime_snapshot()`.
- Optional `io_uring` backend behind a feature flag.
