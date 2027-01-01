# Performance and footprint evidence

Phase 0 baseline, 2026-12-30.

## Current measurements

There is no Studio executable, installer or frontend build. Studio startup, idle
memory/CPU, binary size, dependency size and build time are **not measured**.
There is no valid performance regression percentage yet.

Observed existing-tool inputs (not Studio results):

| Input | Result |
|---|---:|
| Toolchain root Cargo.lock packages | 671 |
| Toolchain root Cargo.lock bytes | 169,220 |
| Root normal/target direct dependency names | 92 |
| ALS normal direct dependencies | 10 |
| TUI normal direct dependencies | 11 |
| adesh-object normal direct dependencies | 0 |
| Existing target/debug/adesh.exe | 81,902,080 bytes (78.11 MiB) |
| Existing target/debug/adl.exe | 70,241,280 bytes (66.99 MiB) |
| Installed als.exe | 4,863,488 bytes (4.64 MiB) |

These binaries were not rebuilt and do not have equivalent profiles/provenance.
No compressed-size estimate is inferred from them. Package count is not linked
size, memory usage or vulnerability count.

## Goals and report scope

User engineering goals: 20-40 MB core installer where packaging allows; below
150 MB idle memory on a representative desktop; startup below two seconds on a
representative modern machine. They are goals, not guaranteed specifications.
Use decimal MB for those targets, exact bytes plus MiB for native artifacts.

Every phase report records hardware/OS, source revision, Rust/Node/WebView versions,
build profile, enabled modules, workspace corpus, method, repetitions, raw
measurements, median/p95/max, failures and comparison with previous same-host
baseline. Phase 0's performance result is the inventory above and explicit N/A
for application metrics, not invented zero resource use.

## Measurement protocol to implement

1. **Pilot first:** run a 30-60 second pilot before any sweep expected over two
   minutes. Check correct signal, missing prerequisites and expected duration.
   Serialize timing/resource measurements; no builds, indexers or parallel
   benchmarks competing for CPUs. Use fresh processes and bounded case timeouts.
2. **Startup:** external harness timestamps process creation to a Rust-backed
   readiness event emitted after the first useful frame is painted, workspace
   explorer appears, editor accepts input and event routing is ready. Record ALS
   readiness separately. No fake ready marker before usable UI.
3. Run at least 20 starts per configuration: empty/recent project, first ALS
   session and real Adesh project. Distinguish machine-cold, process-cold and
   warm filesystem caches; don't call a process restart an OS cold boot.
   Report first run and worst case, not only median.
4. **Memory/CPU:** sample entire owned process tree including WebView helpers.
   Report private/committed bytes and working set on Windows, RSS and available
   proportional/private metrics on Linux, resident/physical footprint on macOS.
   Avoid counting shared WebView mappings twice; explain attribution.
   Measure after 30 seconds idle and for five minutes after project indexing.
5. Report core-only, core+ALS, active run/compiler peak and terminal/plugin
   increments separately. Include full IDE+ALS total beside core-only results
   so excluding child processes cannot hide the usable product's memory.
   Record idle CPU and wakeups, not just memory.
6. **Large workspace:** reproducible fixtures with 10,000 and 100,000 paths,
   ignored build directories, nested symlinks, inaccessible dirs and Unicode.
   Measure first-page explorer, cancellation, global search, edit input latency,
   watcher overflow recovery and peak memory. Also use a real project.
   Initial large-file limit is explicit; don't pass by silently skipping inputs.
7. **Build time:** fresh source checkout with separate fresh target/dependency
   cache directories, debug build, dependency fetch reported separately, then
   incremental edit build. Do not `cargo clean` the parent or delete user caches.
   Include frontend/native steps and total wall time. Record toolchain setup.
8. **Size:** exact executable/bundle/installer bytes; uncompressed frontend and
   compressed chunks; duplicate package versions; direct versus transitive
   dependency graph; system prerequisites and optional SDK downloads separately.
   Use locked `cargo metadata`/`cargo tree -e features` reports and a native
   section/link-map size tool when available. Do not call source download bytes
   a binary-size breakdown.
9. **Release:** separately authorized per-platform release build before
   publishing size/startup promises. Evaluate LTO/strip/frontend production output
   against debug baselines, with functional tests repeated against packaged app.
   Debug performance does not certify release exception/lifecycle behavior.

## Incremental phase reporting

| Phase | Measure in addition to earlier baselines |
|---|---|
| 1 | Launch readiness, empty-window idle tree, JS/native bytes, clean/incremental debug build |
| 2 | Project open, edit/save, recovery overhead, explorer/search worst case |
| 3 | First ALS initialization, full-sync large-doc bytes, completion/diagnostic latency, crash/restart memory |
| 4 | CLI startup/action wall time, stdout flood/cancellation latency, process peak |
| 5 | PTY startup/resize/output throughput, multiple sessions, bounded scrollback |
| 6 | Large-repo status/diff/history, unusual paths, cancellation |
| 7 | Dump/inspection bytes/time, large graph rendering, module size increment |
| 8 | Sampling overhead, adapter start/stop, history query limits |
| 9 | Plugin host cold start/limits, disabled-plugin cost, install size increment |
| 10 | Core without embedded unchanged; optional tool/cache sizes and device operation timings |
| 11 | Signed packaged app, platform installation/update/uninstall, all published goals |

Do not silently relax correctness, output caps, input sizes or inclusion of child
processes to meet a goal. Investigate regressions against the same corpus and
retain raw failed runs. Long-running jobs and benchmark cancellation must reap
all owned children.

## Measured Linux Debug Baseline (2027-01-01)

Host: Linux x86_64, `rustc 1.100.1 (20ddd0171 2026-11-25)`, `node v22.23.5`, `npm 12.2.2`.
Profile: debug only (no release optimization or packaging run).

| Metric | Measured Result | Notes |
| --- | --- | --- |
| `adesh-studio/Cargo.lock` packages | 501 | `128,124 bytes` |
| `adesh-studio/package-lock.json` | `113,057 bytes` | 172 npm packages installed via `npm ci` |
| Frontend debug bundle (`bundle:debug`) | `15.12s` | 187 modules transformed (`vite v7.3.8`, unminified) |
| `dist/index.html` | `526 B` (`0.53 kB`, gzip `0.32 kB`) | Unminified |
| `dist/assets/Logo-*.svg` | `10.05 kB` (gzip `4.47 kB`) | Local asset |
| `dist/assets/index-*.css` | `60.23 kB` (gzip `13.42 kB`) | Unminified |
| `dist/assets/index-*.js` | `2,521.99 kB` (gzip `637.09 kB`) | Unminified debug bundle; source map `4,678.75 kB` |
| Total `apps/desktop/dist/` | `7,271,548 bytes` | Includes `4.5M` source map |
| `studio-core` + `studio-toolchain` tests | 51 passed, 0 failed, 1 ignored | `26` unit + `10` workspace + `15` toolchain (1 Windows-only ALS test ignored) |
| Frontend `svelte-check` / `vitest` | 0 errors, 0 warnings / 91 passed | 10 test files |

## Pending reports

- Tauri native desktop binary & launch on Linux: blocked on missing system dev libraries (`gtk+-3.0`, `webkit2gtk-4.1`, `libsoup-3.0`, `javascriptcoregtk-4.1`).
- Live `adesh` / `als` / `adl` execution on Linux: `../target/debug/adesh` and `../target/debug/als` not built on this host.
- Studio linked dependency-size attribution: pending resolved graph/link map.
- Startup and first-use benchmark: pending launched desktop application.
- Idle/peak memory and CPU report: pending application and process-tree harness.
- Windows ARM64/macOS certification: not run here.
- Release certification: pending explicit authorization for each requested build.
