# AdeshLang `examples/` Inventory

_Generated from filesystem verification on 2026-12-08 (not solely from README)._

## Summary

| Metric | Count |
|--------|------:|
| Total `.adesh` files | **1110** |
| Total directories under `examples/` | **219** |
| Top-level directories | **78** |
| Loose `.adesh` at `examples/` root | **9** |
| Top-level README files found | 85 (recursive `README*`) |

### Totals by primary classification (top-level assignment)

Each top-level directory (and each root `.adesh` file) is assigned one **primary** classification. Nested test fixtures inside otherwise-STANDALONE trees are counted under the parent primary here; see `examples_inventory.json` for per-file classifications.

| Classification | `.adesh` files (primary) |
|----------------|-------------------------:|
| BENCHMARK | 43 |
| DEPRECATED | 2 |
| EMBEDDED | 4 |
| EXTERNAL_DEPENDENCY | 64 |
| FIXTURE | 40 |
| INTERACTIVE | 25 |
| MODULE | 401 |
| MULTI_FILE | 13 |
| STANDALONE | 465 |
| TARGET_SPECIFIC | 16 |
| WASM_ONLY | 37 |
| **TOTAL** | **1110** |

### Per-file classification totals (from JSON heuristics)

| Classification | Files |
|----------------|------:|
| BENCHMARK | 47 |
| DEPRECATED | 2 |
| EMBEDDED | 4 |
| EXTERNAL_DEPENDENCY | 63 |
| FIXTURE | 146 |
| INTERACTIVE | 25 |
| MODULE | 404 |
| MULTI_FILE | 11 |
| STANDALONE | 355 |
| TARGET_SPECIFIC | 16 |
| WASM_ONLY | 37 |
| **TOTAL** | **1110** |

### Top-level directory counts

| Directory | `.adesh` | Primary classification | Category |
|-----------|--------:|------------------------|----------|
| `Libraries/` | 396 | MODULE | stdlib |
| `memory/` | 62 | STANDALONE | memory |
| `decorators/` | 28 | STANDALONE | core_language |
| `ffi/` | 27 | EXTERNAL_DEPENDENCY | ffi |
| `phase-21-networking/` | 27 | EXTERNAL_DEPENDENCY | networking |
| `tests/` | 27 | FIXTURE | testing |
| `input/` | 25 | INTERACTIVE | io |
| `arc/` | 24 | STANDALONE | memory |
| `arrays/` | 23 | STANDALONE | core_language |
| `extend/` | 22 | STANDALONE | types |
| `oop/` | 21 | STANDALONE | oop |
| `formatting/` | 17 | STANDALONE | core_language |
| `memory_safety/` | 17 | STANDALONE | memory_safety |
| `structures/` | 17 | STANDALONE | types |
| `misc/` | 16 | STANDALONE | misc |
| `async/` | 15 | STANDALONE | concurrency |
| `perf/` | 15 | BENCHMARK | performance |
| `errors/` | 13 | STANDALONE | core_language |
| `fib/` | 13 | BENCHMARK | performance |
| `phase-21x-wasm/` | 13 | WASM_ONLY | wasm |
| `print/` | 12 | STANDALONE | io |
| `loops/` | 11 | STANDALONE | core_language |
| `type_keyword/` | 11 | STANDALONE | types |
| `01_Basics/` | 10 | STANDALONE | core_language |
| `advanced_types/` | 10 | STANDALONE | types |
| `ATP/` | 10 | EXTERNAL_DEPENDENCY | networking |
| `defer/` | 10 | STANDALONE | core_language |
| `basics/` | 9 | STANDALONE | core_language |
| `datatype/` | 9 | STANDALONE | stdlib_datatypes |
| `phase-21x-wasi/` | 9 | WASM_ONLY | wasm_wasi |
| `wasm/` | 9 | WASM_ONLY | wasm |
| `borrowing/` | 8 | STANDALONE | memory_safety |
| `enum/` | 8 | STANDALONE | types |
| `memory_allocator/` | 8 | STANDALONE | memory |
| `operators/` | 8 | STANDALONE | core_language |
| `DSA/` | 7 | STANDALONE | algorithms |
| `borrow/` | 6 | FIXTURE | memory_safety |
| `generics/` | 6 | STANDALONE | types |
| `memory_combined/` | 6 | STANDALONE | memory |
| `recursion/` | 6 | BENCHMARK | performance |
| `simd/` | 6 | TARGET_SPECIFIC | performance |
| `syntax/` | 6 | STANDALONE | core_language |
| `testing/` | 6 | FIXTURE | testing |
| `jit/` | 5 | BENCHMARK | performance |
| `package_management_demo/` | 5 | MULTI_FILE | package_management |
| `benchmarks/` | 4 | BENCHMARK | performance |
| `embedded/` | 4 | EMBEDDED | embedded |
| `ml/` | 4 | STANDALONE | ml |
| `ownership/` | 4 | STANDALONE | memory_safety |
| `phase-25-wasm/` | 4 | WASM_ONLY | wasm |
| `types/` | 4 | STANDALONE | types |
| `backends/` | 3 | TARGET_SPECIFIC | backends |
| `data_structures/` | 3 | STANDALONE | core_language |
| `functions/` | 3 | STANDALONE | core_language |
| `gpu/` | 3 | TARGET_SPECIFIC | gpu |
| `interfaces/` | 3 | STANDALONE | types |
| `modules/` | 3 | MULTI_FILE | modules |
| `parallel/` | 3 | STANDALONE | concurrency |
| `region/` | 3 | STANDALONE | memory |
| `showcase/` | 3 | MULTI_FILE | showcase |
| `unsafe/` | 3 | STANDALONE | memory |
| `utils/` | 3 | MODULE | modules |
| `adl/` | 2 | MULTI_FILE | package_management |
| `conditionals/` | 2 | STANDALONE | core_language |
| `new/` | 2 | STANDALONE | misc |
| `numerics/` | 2 | STANDALONE | numerics |
| `phase-24-wasm/` | 2 | WASM_ONLY | wasm |
| `ranges/` | 2 | STANDALONE | core_language |
| `real_world/` | 2 | STANDALONE | applications |
| `stdlib/` | 2 | MODULE | stdlib |
| `transpiler/` | 2 | STANDALONE | compiler |
| `directives/` | 1 | STANDALONE | compiler |
| `pointers/` | 1 | STANDALONE | memory |
| `searching/` | 1 | STANDALONE | algorithms |
| `security/` | 1 | STANDALONE | security |
| `timers/` | 1 | STANDALONE | async |
| `unicode/` | 1 | STANDALONE | io |
| `wrong_error_test/` | 1 | FIXTURE | testing |
| *(root loose files)* | 9 | *(mixed)* | *(mixed)* |

---

## README vs filesystem (verification)

`examples/README.md` documents a subset of categories. Verified gaps:

- **Listed in README but missing on disk:** `math/`, `concurrency/` (math examples live under `Libraries/math/`; concurrency under `Libraries/concurrency/`).
- **Present on disk but not in README category tables:** 59 top-level dirs including `Libraries/`, `ffi/`, `memory/`, `phase-21x-*`, `embedded/`, `simd/`, etc.
- **README claims** ~25 verified phase-21 networking examples; filesystem has **26** numbered project dirs (`01`–`26`).
- **Duplicate/overlapping trees:** `01_Basics/` vs `basics/`; `borrow/` vs `borrowing/`; `ATP/` vs `Libraries/atp/`; `stdlib/` vs `Libraries/*`.
- Root docs also present: `ARCHITECTURE_PERFORMANCE_COMPARISON.md`, `ARCHITECTURE_TARGETING_COMPLETE.md`, `memory.md`.

---

## Loose `.adesh` files at `examples/` root

| File | Classification | Notes |
|------|----------------|-------|
| `all_in_one.adesh` | STANDALONE | Master language feature demonstration/verification suite |
| `aot_test.adesh` | TARGET_SPECIFIC | AOT print feature test; import Math |
| `architecture_guide.adesh` | TARGET_SPECIFIC | Architecture targeting guide (x86-64/ARM64/RISC-V/etc.) |
| `arm64_target.adesh` | TARGET_SPECIFIC | ARM64-specific targeting examples |
| `gpu_target.adesh` | DEPRECATED | Marked CONCEPTUAL/ASPIRATIONAL — GPU kernel generation not implemented |
| `multiarch_examples.adesh` | TARGET_SPECIFIC | Architecture-agnostic source compiling to multiple targets |
| `string_methods_test.adesh` | STANDALONE | String method OO-style tests |
| `template_literals.adesh` | STANDALONE | Template literal demo |
| `webassembly_target.adesh` | DEPRECATED | Marked CONCEPTUAL/PLANNED — points to use Rust/C++ for WASM currently |

Other root files: `README.md`, `ARCHITECTURE_PERFORMANCE_COMPARISON.md`, `ARCHITECTURE_TARGETING_COMPLETE.md`, `memory.md`.

---

## Top-level directories

### `01_Basics/` — 10 `.adesh` — `STANDALONE`

- **Purpose:** Introductory language basics: variables, types, loops, patterns; includes nested test fixtures.
- **Category:** `core_language`
- **Notable entry points:** `main.adesh`, `all_in_one.adesh`, `tests/main.adesh`
- **Dependencies:** None (stdlib builtins only)
- **Notes:** Also contains tests/*.test.adesh FIXTUREs. Overlaps thematically with basics/.
- **Files:** `all_in_one.adesh`, `loops.adesh`, `main.adesh`, `pattern.adesh`, `tests/01_variables_types.test.adesh`, `tests/02_control_flow.test.adesh`, `tests/03_patterns.test.adesh`, `tests/main.adesh`, `types.adesh`, `variable.adesh`

### `adl/` — 2 `.adesh` — `MULTI_FILE`

- **Purpose:** ADL ecosystem demo: package manifest (adesh.adl), lockfile, and simple lib/main layout.
- **Category:** `package_management`
- **Notable entry points:** `main.adesh`, `lib.adesh`
- **Dependencies:** ADL toolchain (adl install/build); adesh.adl + adesh.lock.adl
- **Notes:** Companion to package_management_demo/.
- **Files:** `lib.adesh`, `main.adesh`

### `advanced_types/` — 10 `.adesh` — `STANDALONE`

- **Purpose:** Option/Result/struct/enum advanced type demos with nested tests.
- **Category:** `types`
- **Notable entry points:** `all_in_one.adesh`, `01_option_type.adesh`, `tests/main.adesh`
- **Dependencies:** None
- **Files:** `01_option_type.adesh`, `02_result_type.adesh`, `03_struct_type.adesh`, `04_enum_type.adesh`, `all_in_one.adesh`, `tests/01_option_type.test.adesh`, `tests/02_result_type.test.adesh`, `tests/03_struct_type.test.adesh`, `tests/04_enum_type.test.adesh`, `tests/main.adesh`

### `arc/` — 24 `.adesh` — `STANDALONE`

- **Purpose:** Atomic reference counting (Arc/Weak) sharing, cycles, classes, edge cases.
- **Category:** `memory`
- **Notable entry points:** `all_in_one.adesh`, `01_basic_share.adesh`, `tests/run_all.adesh`
- **Dependencies:** None (language Arc primitives)
- **Representative files (24 total):** `01_basic_share.adesh`, `02_strong_references.adesh`, `03_weak_references.adesh`, `04_scope_cleanup.adesh`, `05_upgrade_and_failure.adesh`, `06_reference_counts.adesh`, `07_arc_in_functions.adesh`, `08_breaking_cycles.adesh` …

### `arrays/` — 23 `.adesh` — `STANDALONE`

- **Purpose:** Array/tuple methods, raw vs dynamic arrays, SIMD vector demo, AOT/JIT array tests.
- **Category:** `core_language`
- **Notable entry points:** `all_in_one.adesh`, `comprehensive_array_demo.adesh`, `tests/main.adesh`
- **Dependencies:** Some files TARGET_SPECIFIC (method_syntax_demo_vm_only.adesh, simple_aot_test/simple_jit_test)
- **Representative files (23 total):** `advanced_array_ops.adesh`, `all_in_one.adesh`, `array_methods_interpreter.adesh`, `array_types_demo.adesh`, `comprehensive_array_demo.adesh`, `metadata_analysis.adesh`, `method_syntax_demo.adesh`, `method_syntax_demo_vm_only.adesh` …

### `async/` — 15 `.adesh` — `STANDALONE`

- **Purpose:** Async/await, promises, combinators, timers, closures, generics.
- **Category:** `concurrency`
- **Notable entry points:** `all_in_one.adesh`, `full_async_demo.adesh`, `simple_promise.adesh`
- **Dependencies:** Async runtime; timers_settimeout.adesh uses timer APIs
- **Representative files (15 total):** `all_in_one.adesh`, `async_combined.adesh`, `async_fn_test.adesh`, `async_generics.adesh`, `async_safe_closure.adesh`, `basics_jit.adesh`, `closure_capture_test.adesh`, `errors.adesh` …

### `ATP/` — 10 `.adesh` — `EXTERNAL_DEPENDENCY`

- **Purpose:** Adesh Transport Protocol demos (client/server, identity, migration, loss recovery).
- **Category:** `networking`
- **Notable entry points:** `atp_examples.adesh`, `atp_server.adesh`, `atp_client.adesh`, `atp_production.adesh`
- **Dependencies:** import ./lib/atp_ports.adesh; ATP/Net/Crypto stdlibs; network sockets
- **Notes:** MULTI_FILE via lib/atp_ports.adesh. Overlaps Libraries/atp/.
- **Files:** `atp_client.adesh`, `atp_examples.adesh`, `atp_identity.adesh`, `atp_loss_recovery.adesh`, `atp_migration.adesh`, `atp_priority_streams.adesh`, `atp_production.adesh`, `atp_retry_handshake.adesh`, `atp_server.adesh`, `lib/atp_ports.adesh`

### `backends/` — 3 `.adesh` — `TARGET_SPECIFIC`

- **Purpose:** Multi-backend / inter-backend compilation demos.
- **Category:** `backends`
- **Notable entry points:** `multibackend.adesh`, `inter_backend_demo.adesh`, `example1.adesh`
- **Dependencies:** Multiple compiler backends
- **Files:** `example1.adesh`, `inter_backend_demo.adesh`, `multibackend.adesh`

### `basics/` — 9 `.adesh` — `STANDALONE`

- **Purpose:** Basic arrays, collections, tuples, data-structure quicklook.
- **Category:** `core_language`
- **Notable entry points:** `all_in_one.adesh`, `tests/main.adesh`
- **Dependencies:** None
- **Notes:** Overlaps 01_Basics/; both exist on disk.
- **Files:** `all_in_one.adesh`, `arrays.adesh`, `collections_demo.adesh`, `data_structures_quicklook.adesh`, `tests/01_arrays_tuples.test.adesh`, `tests/02_structs_objects.test.adesh`, `tests/03_collections.test.adesh`, `tests/main.adesh`, `tuple_size_demo.adesh`

### `benchmarks/` — 4 `.adesh` — `BENCHMARK`

- **Purpose:** Numeric ops and threaded 'bill' microbenchmarks.
- **Category:** `performance`
- **Notable entry points:** `01_numeric_ops.adesh`, `bill.adesh`, `bill_threads.adesh`
- **Dependencies:** Threads for bill_threads.adesh
- **Files:** `01_numeric_ops.adesh`, `bill.adesh`, `bill_threads.adesh`, `test.adesh`

### `borrow/` — 6 `.adesh` — `FIXTURE`

- **Purpose:** Borrow-checker / CFG (control-flow graph) borrow rule examples and error catalog.
- **Category:** `memory_safety`
- **Notable entry points:** `all_in_one.adesh`, `borrow_rules.adesh`, `cfg_error_catalog.adesh`
- **Dependencies:** None
- **Notes:** Distinct from borrowing/; focuses on CFG borrow analysis cases.
- **Files:** `all_in_one.adesh`, `borrow_rules.adesh`, `cfg_comprehensive_examples.adesh`, `cfg_edge_types.adesh`, `cfg_error_catalog.adesh`, `cfg_valid_examples.adesh`

### `borrowing/` — 8 `.adesh` — `STANDALONE`

- **Purpose:** Immutable/mutable/shared borrow rules and ownership interaction demos.
- **Category:** `memory_safety`
- **Notable entry points:** `all_in_one.adesh`, `borrowing_rules.adesh`
- **Dependencies:** None
- **Files:** `all_in_one.adesh`, `borrowing_rules.adesh`, `comprehensive_borrow_test.adesh`, `immutable_borrow.adesh`, `invalid_mutable_borrow.adesh`, `mutable_borrow.adesh`, `ownership.adesh`, `shared_borrow.adesh`

### `conditionals/` — 2 `.adesh` — `STANDALONE`

- **Purpose:** If/elif/else control flow demos.
- **Category:** `core_language`
- **Notable entry points:** `all_in_one.adesh`, `elif.adesh`
- **Dependencies:** None
- **Files:** `all_in_one.adesh`, `elif.adesh`

### `data_structures/` — 3 `.adesh` — `STANDALONE`

- **Purpose:** Lists/dicts/sets/tuples combined demos plus a nested test.
- **Category:** `core_language`
- **Notable entry points:** `all_in_one.adesh`, `data_structures_combined.adesh`
- **Dependencies:** None
- **Files:** `all_in_one.adesh`, `data_structures_combined.adesh`, `tests/01_arrays_lists.test.adesh`

### `datatype/` — 9 `.adesh` — `STANDALONE`

- **Purpose:** Native datatype associated methods for strings, arrays, tuples, sets, dictionaries, numbers, complex.
- **Category:** `stdlib_datatypes`
- **Notable entry points:** `all_in_one.adesh`, `typed_datatypes.adesh`, `*/methods.adesh`
- **Dependencies:** None (language builtins)
- **Notes:** Subdirs: arrays/, tuples/, dictionaries/, sets/, strings/, numbers/, complex/.
- **Files:** `all_in_one.adesh`, `arrays/methods.adesh`, `complex/methods.adesh`, `dictionaries/methods.adesh`, `numbers/methods.adesh`, `sets/methods.adesh`, `strings/methods.adesh`, `tuples/methods.adesh`, `typed_datatypes.adesh`

#### Method modules
- `arrays/methods.adesh`
- `tuples/methods.adesh`
- `dictionaries/methods.adesh`
- `sets/methods.adesh`
- `strings/methods.adesh`
- `numbers/methods.adesh`
- `complex/methods.adesh`

### `decorators/` — 28 `.adesh` — `STANDALONE`

- **Purpose:** Function/class decorators, factories, stacking, builtin decorators, stress tests.
- **Category:** `core_language`
- **Notable entry points:** `basic_examples.adesh`, `comprehensive_test.adesh`, `tests/main.adesh`
- **Dependencies:** None
- **Notes:** Includes BENCHMARK-like stress_test_100_decorators.adesh and multiple test_* fixtures.
- **Representative files (28 total):** `advanced_patterns.adesh`, `advanced_performance.adesh`, `basic_examples.adesh`, `builtin_decorators.adesh`, `class_sealed.adesh`, `comprehensive_test.adesh`, `decorator_limit_test.adesh`, `decorator_pipeline_demo.adesh` …

### `defer/` — 10 `.adesh` — `STANDALONE`

- **Purpose:** Defer/cleanup semantics: scopes, early return, loops, resource cleanup.
- **Category:** `core_language`
- **Notable entry points:** `all_in_one.adesh`, `basic_defer.adesh`, `comprehensive_demo.adesh`
- **Dependencies:** None
- **Files:** `all_in_one.adesh`, `basic_defer.adesh`, `comprehensive_demo.adesh`, `comprehensive_demo_ascii.adesh`, `early_return.adesh`, `loop_control.adesh`, `nested_scopes.adesh`, `resource_cleanup.adesh`, `tempCodeRunnerFile.adesh`, `vm_test.adesh`

### `directives/` — 1 `.adesh` — `STANDALONE`

- **Purpose:** Compile-time directive demo.
- **Category:** `compiler`
- **Notable entry points:** `compile_demo.adesh`
- **Dependencies:** Compile directives
- **Files:** `compile_demo.adesh`

### `DSA/` — 7 `.adesh` — `STANDALONE`

- **Purpose:** Data-structure/algorithm snippets (binary search, two-sum, linked list, etc.).
- **Category:** `algorithms`
- **Notable entry points:** `binary_search.adesh`, `two_sum.adesh`, `linked.adesh`
- **Dependencies:** None
- **Files:** `binary_search.adesh`, `container_constructors_and_defaults.adesh`, `duplicateArr.adesh`, `frequency_counter.adesh`, `linked.adesh`, `two_sum.adesh`, `union_and_optional_types.adesh`

### `embedded/` — 4 `.adesh` — `EMBEDDED`

- **Purpose:** Embedded-safe mode: heap blocked, Arc forbidden, constrained allocation.
- **Category:** `embedded`
- **Notable entry points:** `embedded_safe.adesh`, `test_embedded_mode.adesh`
- **Dependencies:** Embedded execution mode / --embedded-like constraints
- **Files:** `arc_forbidden.adesh`, `embedded_safe.adesh`, `test_embedded_mode.adesh`, `test_heap_blocked.adesh`

### `enum/` — 8 `.adesh` — `STANDALONE`

- **Purpose:** Unit/payload enums, match, edge cases with nested tests.
- **Category:** `types`
- **Notable entry points:** `all_in_one.adesh`, `basic_enum.adesh`, `tests/main.adesh`
- **Dependencies:** None
- **Files:** `all_in_one.adesh`, `basic_enum.adesh`, `edge_cases.adesh`, `payload_enum.adesh`, `tests/01_unit_variants.test.adesh`, `tests/02_payload_variants.test.adesh`, `tests/03_match_option.test.adesh`, `tests/main.adesh`

### `errors/` — 13 `.adesh` — `STANDALONE`

- **Purpose:** Error handling, custom errors, plus a features/ showcase of related language features.
- **Category:** `core_language`
- **Notable entry points:** `all_in_one.adesh`, `error_system_showcase.adesh`, `custom_error.adesh`
- **Dependencies:** None
- **Notes:** features/ subdirectory mixes error-adjacent demos (nullable, type narrowing, JIT opt).
- **Representative files (13 total):** `all_in_one.adesh`, `custom_error.adesh`, `custom_error_debug.adesh`, `error.adesh`, `error_system_showcase.adesh`, `features/jit_optimization.adesh`, `features/math_extended.adesh`, `features/memory_model.adesh` …

### `extend/` — 22 `.adesh` — `STANDALONE`

- **Purpose:** Type/class/enum/interface extend rules, mismatches, performance bench, debug tests.
- **Category:** `types`
- **Notable entry points:** `01_basic_extend.adesh`, `04_performance_bench.adesh`, `06_interface_extend.adesh`
- **Dependencies:** None
- **Notes:** Many test_*.adesh are FIXTUREs; 04_performance_bench.adesh is BENCHMARK-like.
- **Representative files (22 total):** `01_basic_extend.adesh`, `02_use_cases.adesh`, `03_edge_cases.adesh`, `04_performance_bench.adesh`, `05_enum_extend.adesh`, `06_interface_extend.adesh`, `07_no_extend_rule.adesh`, `08_interface_mismatch.adesh` …

### `ffi/` — 27 `.adesh` — `EXTERNAL_DEPENDENCY`

- **Purpose:** Foreign Function Interface demos with C/Rust: $cImport, libc, custom libs, Windows GUI, multi-ABI.
- **Category:** `ffi`
- **Notable entry points:** `mylib/example1_basic_math.adesh`, `libc_strlen/libc_strlen.adesh`, `test_ffi_complete/test_ffi_complete.adesh`, `wingui/demo_window.adesh`
- **Dependencies:** C toolchain, platform libc/libm, optional Rust consumer (use_from_rust/), Windows for wingui/
- **Notes:** MULTI_FILE per subfolder (C sources + .adesh). Docs in ffi/docs/.
- **Representative files (27 total):** `advanced_math/advanced_math.adesh`, `advanced_types/advanced_types.adesh`, `concurrent_demo/concurrent_demo.adesh`, `crypto_utils/crypto_utils.adesh`, `custom_lib/custom_lib.adesh`, `debug_test/debug_test.adesh`, `ffi_import_demo/ffi_import_demo.adesh`, `libc_strlen/libc_strlen.adesh` …

#### `ffi/` subprojects

| Subproject | `.adesh` |
|------------|--------:|
| `advanced_math/` | 1 |
| `advanced_types/` | 1 |
| `concurrent_demo/` | 1 |
| `crypto_utils/` | 1 |
| `custom_lib/` | 1 |
| `debug_test/` | 1 |
| `docs/` | 0 |
| `ffi_import_demo/` | 1 |
| `libc_strlen/` | 1 |
| `math_functions/` | 1 |
| `math_lib/` | 1 |
| `multi_abi/` | 1 |
| `mylib/` | 10 |
| `mymath/` | 1 |
| `string_utils/` | 1 |
| `test_ffi_complete/` | 1 |
| `use_from_rust/` | 0 |
| `wingui/` | 3 |

### `fib/` — 13 `.adesh` — `BENCHMARK`

- **Purpose:** Fibonacci variants for recursion/DP/bytecode/benchmark comparison.
- **Category:** `performance`
- **Notable entry points:** `fib_benchmark.adesh`, `naive_fib.adesh`, `fib_iterative.adesh`, `fib_recursive.adesh`
- **Dependencies:** Optional --jit --fast-recursion; imports ./factorial.adesh in some utilities
- **Representative files (13 total):** `factorial.adesh`, `fib_benchmark.adesh`, `fib_benchmarks.adesh`, `fib_bytecode.adesh`, `fib_combined.adesh`, `fib_dp.adesh`, `fib_dp_break.adesh`, `fib_dp_simple.adesh` …

### `formatting/` — 17 `.adesh` — `STANDALONE`

- **Purpose:** F-strings / format / alignment / currency / radix / unicode text formatting.
- **Category:** `core_language`
- **Notable entry points:** `all_in_one.adesh`, `basic.adesh`, `comprehensive.adesh`
- **Dependencies:** None
- **Representative files (17 total):** `align_width.adesh`, `all_in_one.adesh`, `basic.adesh`, `comprehensive.adesh`, `currency_all.adesh`, `currency_variants.adesh`, `currency_width_sign.adesh`, `errors.adesh` …

### `functions/` — 3 `.adesh` — `STANDALONE`

- **Purpose:** Basic functions, higher-order functions, nested functions.
- **Category:** `core_language`
- **Notable entry points:** `01_basic_functions.adesh`, `02_higher_order.adesh`
- **Dependencies:** None
- **Files:** `01_basic_functions.adesh`, `02_higher_order.adesh`, `nested_functions.adesh`

### `generics/` — 6 `.adesh` — `STANDALONE`

- **Purpose:** Generic types/functions, data structures, security bounds, efficiency bench.
- **Category:** `types`
- **Notable entry points:** `all_in_one.adesh`, `01_basic_generics.adesh`, `05_efficiency_bench.adesh`
- **Dependencies:** None
- **Files:** `01_basic_generics.adesh`, `02_data_structures.adesh`, `03_security_bounds.adesh`, `04_edge_cases.adesh`, `05_efficiency_bench.adesh`, `all_in_one.adesh`

### `gpu/` — 3 `.adesh` — `TARGET_SPECIFIC`

- **Purpose:** GPU device info, matmul, reduction demos (CUDA/Metal/Vulkan flags).
- **Category:** `gpu`
- **Notable entry points:** `matmul_gpu.adesh`, `device_info.adesh`, `reduction.adesh`
- **Dependencies:** GPU device (--device=cuda/metal/vulkan); matmul_gpu.mlir companion artifact
- **Notes:** Root gpu_target.adesh marks GPU as conceptual/aspirational; these demos still exist.
- **Files:** `device_info.adesh`, `matmul_gpu.adesh`, `reduction.adesh`

### `input/` — 25 `.adesh` — `INTERACTIVE`

- **Purpose:** Interactive CLI/TUI input: forms, passwords, pickers, fuzzy search, voice, pipes.
- **Category:** `io`
- **Notable entry points:** `simple_input.adesh`, `tui_all_features_showcase.adesh`, `form_input.adesh`
- **Dependencies:** Terminal/TUI; some need pipes (from_pipe/piped_input); voice_input may need external audio
- **Representative files (25 total):** `callbacks_input.adesh`, `form_input.adesh`, `from_pipe.adesh`, `multiline_input.adesh`, `password_input.adesh`, `piped_input.adesh`, `select_input.adesh`, `simple_input.adesh` …

### `interfaces/` — 3 `.adesh` — `STANDALONE`

- **Purpose:** Interfaces, generics on interfaces, inheritance.
- **Category:** `types`
- **Notable entry points:** `01_basic_interfaces.adesh`, `02_generic_interfaces.adesh`, `03_interface_inheritance.adesh`
- **Dependencies:** None
- **Files:** `01_basic_interfaces.adesh`, `02_generic_interfaces.adesh`, `03_interface_inheritance.adesh`

### `jit/` — 5 `.adesh` — `BENCHMARK`

- **Purpose:** JIT modes: tiered, adaptive, optimizations, benchmarks.
- **Category:** `performance`
- **Notable entry points:** `benchmark.adesh`, `tiered_demo.adesh`, `adaptive_demo.adesh`
- **Dependencies:** --jit / --tiered / --adaptive flags
- **Files:** `adaptive_demo.adesh`, `benchmark.adesh`, `jit_optimizations.adesh`, `tier2_transition.adesh`, `tiered_demo.adesh`

### `Libraries/` — 396 `.adesh` — `MODULE`

- **Purpose:** Standard-library example suite: Collections, Concurrency, Crypto, Net, HTTP, ATP, FS, etc.
- **Category:** `stdlib`
- **Notable entry points:** `collections/ (import Collections)`, `concurrency/01_basic_thread.adesh (paths in README may say examples/concurrency/)`, `http/client.adesh`, `net/03_tcp_echo_server_full.adesh`, `crypto/01_hashing_basic.adesh`, `atp/atp_examples.adesh`, `fs/basic_demo.adesh`
- **Dependencies:** Stdlib modules via import Collections/Crypto/Net/HTTP/TLS/WebSocket/ATP/etc.; many networking examples need sockets; crypto apps may use FS
- **Notes:** Largest tree (~396 .adesh). Subdirs detailed below. Not listed as 'Libraries/' in examples/README.md categories table.
- **Representative files (396 total):** `all_in_one.adesh`, `atp/atp_client.adesh`, `atp/atp_examples.adesh`, `atp/atp_identity.adesh`, `atp/atp_loss_recovery.adesh`, `atp/atp_migration.adesh`, `atp/atp_priority_streams.adesh`, `atp/atp_production.adesh` …

#### `Libraries/` subdirectories

| Subdir | `.adesh` | Classification | Notes |
|--------|--------:|----------------|-------|
| `atp/` | 14 | MODULE | ATP transport protocol library examples; overlaps examples/ATP/ |
| `collections/` | 37 | MODULE | Collections stdlib (Vec/HashMap/etc.); import Collections |
| `compression/` | 16 | MODULE | Compression codecs; import Compression |
| `concurrency/` | 37 | MODULE | OS threads/channels/pools; README paths say examples/concurrency/ but live under Libraries/concurrency/ |
| `crypto/` | 26 | MODULE | Crypto suite + crypto_apps/; import Crypto |
| `dns/` | 10 | MODULE | DNS resolution examples; import DNS |
| `encoding/` | 15 | MODULE | Encoding helpers; import Encoding |
| `env/` | 22 | MODULE | Env/args examples; import Env; nested env/args/ |
| `fs/` | 7 | MODULE | Filesystem API demos; import fs/FS |
| `http/` | 18 | MODULE | Synchronous HTTP convenience module demos; import HTTP |
| `io/` | 11 | MODULE | IO library demos; import IO |
| `json/` | 10 | MODULE | JSON library demos; import JSON |
| `math/` | 7 | MODULE | Math library examples — THIS is where README's math/ effectively lives |
| `net/` | 27 | MODULE | Net TCP/UDP/IP/SSRF demos; import Net |
| `path/` | 12 | MODULE | Path utilities; import Path |
| `process/` | 12 | MODULE | Process/pipeline demos; import Process |
| `random/` | 20 | MODULE | RNG/distributions; import Random |
| `regex/` | 4 | MODULE | Regex examples; import Regex / std:Regex |
| `time/` | 20 | MODULE | Time library demos; import Time |
| `tls/` | 17 | MODULE | TLS client/server demos; import TLS |
| `url/` | 28 | MODULE | URL parsing demos; import URL |
| `websocket/` | 25 | MODULE | WebSocket demos + certs/; import WebSocket |

### `loops/` — 11 `.adesh` — `STANDALONE`

- **Purpose:** For/while/do-while constructs, bigint while, nested tests.
- **Category:** `core_language`
- **Notable entry points:** `all_in_one.adesh`, `loops.adesh`, `tests/main.adesh`
- **Dependencies:** None
- **Files:** `all_in_one.adesh`, `bigint_while.adesh`, `constructs_showcase.adesh`, `do_while.adesh`, `for_test.adesh`, `loops.adesh`, `test_loop_in_function.adesh`, `test_while_global.adesh`, `tests/01_control_flow.test.adesh`, `tests/02_loop_algorithms.test.adesh`, `tests/main.adesh`

### `memory/` — 62 `.adesh` — `STANDALONE`

- **Purpose:** Deep memory model: pointers, RAII, ownership, borrow enforcement, allocators, escape analysis, unsafe.
- **Category:** `memory`
- **Notable entry points:** `all_in_one.adesh`, `memory_safety_demo.adesh`, `pointer_comprehensive.adesh`, `tests/`
- **Dependencies:** Some failure demos are FIXTUREs expecting borrow/UAF errors; embedded_alloc_fail.adesh ties to EMBEDDED
- **Notes:** Largest single-topic dir outside Libraries (~62).
- **Representative files (62 total):** `advanced_borrow_patterns.adesh`, `advanced_type_layout.adesh`, `all_in_one.adesh`, `allocation_strategies.adesh`, `borrow_enforcement.adesh`, `borrow_enforcement_example.adesh`, `borrow_fail.adesh`, `borrow_ok.adesh` …

### `memory_allocator/` — 8 `.adesh` — `STANDALONE`

- **Purpose:** Static/dynamic/hybrid allocator strategies and stress tests.
- **Category:** `memory`
- **Notable entry points:** `static_mode.adesh`, `dynamic_growth.adesh`, `hybrid_strategy.adesh`, `tests/main.adesh`
- **Dependencies:** Allocator runtime modes
- **Files:** `dynamic_growth.adesh`, `hybrid_strategy.adesh`, `static_mode.adesh`, `stress_test.adesh`, `tests/01_growth_strategies.test.adesh`, `tests/02_static_budget.test.adesh`, `tests/03_hybrid_stress.test.adesh`, `tests/main.adesh`

### `memory_combined/` — 6 `.adesh` — `STANDALONE`

- **Purpose:** Combined memory features: ownership+borrowing, region, Arc/Weak, embedded mode.
- **Category:** `memory`
- **Notable entry points:** `ownership_with_borrowing.adesh`, `region_with_ownership.adesh`, `embedded_mode_example.adesh`
- **Dependencies:** May require embedded mode for embedded_mode_example.adesh
- **Files:** `arc_with_weak.adesh`, `embedded_mode_example.adesh`, `ownership_with_borrowing.adesh`, `region_with_ownership.adesh`, `tests/01_ownership_borrowing.test.adesh`, `tests/02_region_embedded.test.adesh`

### `memory_safety/` — 17 `.adesh` — `STANDALONE`

- **Purpose:** Structured memory-safety curriculum: ownership/, borrowing/, unsafe/, edge_cases/.
- **Category:** `memory_safety`
- **Notable entry points:** `ownership/basic_move.adesh`, `borrowing/shared_borrow.adesh`, `unsafe/raw_pointers.adesh`
- **Dependencies:** None; unsafe/ demos use unsafe keyword
- **Representative files (17 total):** `borrowing/aliasing_prevention.adesh`, `borrowing/exclusive_borrow.adesh`, `borrowing/nll_example.adesh`, `borrowing/shared_borrow.adesh`, `edge_cases/deep_inline_nesting.adesh`, `edge_cases/empty_collections.adesh`, `edge_cases/inline_nesting.adesh`, `edge_cases/loops_and_control_flow.adesh` …

#### Subdirs
- `borrowing/` (4 `.adesh`)
- `edge_cases/` (6 `.adesh`)
- `ownership/` (5 `.adesh`)
- `unsafe/` (2 `.adesh`)

### `misc/` — 16 `.adesh` — `STANDALONE`

- **Purpose:** Catch-all demos: basics, builtins, JSON file IO, VM bytecode, match, server snippet.
- **Category:** `misc`
- **Notable entry points:** `basic.adesh`, `run_all.adesh`, `features.adesh`, `docs_demo.adesh`
- **Dependencies:** json_file.adesh needs sample.json (EXTERNAL file fixture); server.adesh may need networking
- **Representative files (16 total):** `basic.adesh`, `builtins.adesh`, `data.adesh`, `demo_vm_bytecode.adesh`, `docs_demo.adesh`, `features.adesh`, `generics.adesh`, `if_else.adesh` …

### `ml/` — 4 `.adesh` — `STANDALONE`

- **Purpose:** Tensors, matmul, dataloader, simple neural net.
- **Category:** `ml`
- **Notable entry points:** `tensor_basics.adesh`, `matmul.adesh`, `simple_nn.adesh`, `dataloader.adesh`
- **Dependencies:** Recommended --jit per examples/README.md
- **Files:** `dataloader.adesh`, `matmul.adesh`, `simple_nn.adesh`, `tensor_basics.adesh`

### `modules/` — 3 `.adesh` — `MULTI_FILE`

- **Purpose:** Module import/export demos including async exports.
- **Category:** `modules`
- **Notable entry points:** `imports.adesh`, `import_async_examples.adesh`, `mod_a.adesh (library)`
- **Dependencies:** Path imports between files; comments reference planned std: imports
- **Files:** `import_async_examples.adesh`, `imports.adesh`, `mod_a.adesh`

### `new/` — 2 `.adesh` — `STANDALONE`

- **Purpose:** Small newer demos (datetime, main) plus Checks.md notes.
- **Category:** `misc`
- **Notable entry points:** `main.adesh`, `datetime.adesh`
- **Dependencies:** None evident
- **Files:** `datetime.adesh`, `main.adesh`

### `numerics/` — 2 `.adesh` — `STANDALONE`

- **Purpose:** Matrix operations and multidimensional numerics.
- **Category:** `numerics`
- **Notable entry points:** `matrix_operations.adesh`, `matrix_multidimensional.adesh`
- **Dependencies:** None / Math
- **Files:** `matrix_multidimensional.adesh`, `matrix_operations.adesh`

### `oop/` — 21 `.adesh` — `STANDALONE`

- **Purpose:** Classes, inheritance, visibility, abstract classes, OOP+ownership.
- **Category:** `oop`
- **Notable entry points:** `all_in_one.adesh`, `class.adesh`, `comprehensive_oop_test.adesh`
- **Dependencies:** None
- **Representative files (21 total):** `abstract_classes_demo.adesh`, `advanced_visibility.adesh`, `all_in_one.adesh`, `class.adesh`, `comprehensive_features_demo.adesh`, `comprehensive_oop_test.adesh`, `current_oop_test.adesh`, `enhanced_oop.adesh` …

### `operators/` — 8 `.adesh` — `STANDALONE`

- **Purpose:** Bitwise operators, packing, rotations, strict equality.
- **Category:** `core_language`
- **Notable entry points:** `bitwise_operations.adesh`, `strict_equality.adesh`
- **Dependencies:** None
- **Files:** `bitwise_hashes.adesh`, `bitwise_ipv4_packing.adesh`, `bitwise_operations.adesh`, `bitwise_rgba_packing.adesh`, `bitwise_rotations_endianness.adesh`, `bitwise_toggle_and_test.adesh`, `bitwise_twos_complement.adesh`, `strict_equality.adesh`

### `ownership/` — 4 `.adesh` — `STANDALONE`

- **Purpose:** Move semantics, move errors, debug vs release ownership checks.
- **Category:** `memory_safety`
- **Notable entry points:** `all_in_one.adesh`, `move_semantics.adesh`, `move_error.adesh`
- **Dependencies:** None; move_error is FIXTURE-like expected failure
- **Files:** `all_in_one.adesh`, `debug_vs_release.adesh`, `move_error.adesh`, `move_semantics.adesh`

### `package_management_demo/` — 5 `.adesh` — `MULTI_FILE`

- **Purpose:** End-to-end package manager demo: my_lib, my_native_lib (C), my_app with adl_modules.
- **Category:** `package_management`
- **Notable entry points:** `my_app/src/main.adesh`, `my_lib/src/lib.adesh`, `my_native_lib/src/lib.adesh`
- **Dependencies:** ADL package manager; C toolchain for my_native_lib; adesh.adl manifests
- **Files:** `my_app/adl_modules/my_lib/src/lib.adesh`, `my_app/adl_modules/my_native_lib/src/lib.adesh`, `my_app/src/main.adesh`, `my_lib/src/lib.adesh`, `my_native_lib/src/lib.adesh`

#### Layout
- `my_lib/` — pure Adesh library
- `my_native_lib/` — Adesh + C (`custom_math.c/h`)
- `my_app/` — app with `adl_modules/` vendors of both libs

### `parallel/` — 3 `.adesh` — `STANDALONE`

- **Purpose:** Parallel for/reduce and matrix parallel demos.
- **Category:** `concurrency`
- **Notable entry points:** `parallel_for.adesh`, `parallel_reduce.adesh`, `matrix_parallel.adesh`
- **Dependencies:** import Parallel; --parallel flag
- **Files:** `matrix_parallel.adesh`, `parallel_for.adesh`, `parallel_reduce.adesh`

### `perf/` — 15 `.adesh` — `BENCHMARK`

- **Purpose:** Performance microbenchmarks, clocks, map-reduce, VM baseline, profiling.
- **Category:** `performance`
- **Notable entry points:** `perf.adesh`, `1billion.adesh`, `iteration_benchmarks.adesh`, `profile_demo.adesh`
- **Dependencies:** Companion 1billion.py for cross-language comparison
- **Representative files (15 total):** `1billion.adesh`, `clock_test.adesh`, `clock_test2.adesh`, `clock_test3.adesh`, `clock_test4.adesh`, `conformance.adesh`, `f64_mul_test.adesh`, `fast_map_reduce.adesh` …

### `phase-21-networking/` — 27 `.adesh` — `EXTERNAL_DEPENDENCY`

- **Purpose:** Phase 21 production networking suite: TCP/UDP/DNS/TLS/HTTP/1.1/HTTP/2/WebSocket/pooling/async/diagnostics/ATP.
- **Category:** `networking`
- **Notable entry points:** `01-tcp-client/`, `12-http-server/`, `26-atp-loopback/`, `README.md index`
- **Dependencies:** Net/TLS/HTTP/WebSocket/DNS/ATP; generate_dev_certs.sh for TLS; loopback preferred (no internet required per suite design)
- **Notes:** 26 numbered project dirs + README. MULTI_FILE per project. Cross-backend: adesh build, --njit, interpreter.
- **Representative files (27 total):** `01-tcp-client/main.adesh`, `02-tcp-server/main.adesh`, `03-tcp-echo/main.adesh`, `04-udp-client/main.adesh`, `05-udp-server/main.adesh`, `06-dns-lookup/main.adesh`, `07-https-get/main.adesh`, `08-http-post-json/main.adesh` …

#### Projects (`01`–`26`)

| Project | `.adesh` |
|---------|--------:|
| `01-tcp-client/` | 1 |
| `02-tcp-server/` | 1 |
| `03-tcp-echo/` | 1 |
| `04-udp-client/` | 1 |
| `05-udp-server/` | 1 |
| `06-dns-lookup/` | 1 |
| `07-https-get/` | 1 |
| `08-http-post-json/` | 1 |
| `09-http-custom-headers/` | 1 |
| `10-http-streaming-download/` | 1 |
| `11-http-streaming-upload/` | 1 |
| `12-http-server/` | 1 |
| `13-http-routing/` | 1 |
| `14-http2-client/` | 1 |
| `15-http2-server/` | 1 |
| `16-websocket-client/` | 1 |
| `17-websocket-server/` | 1 |
| `18-tls-client/` | 1 |
| `19-tls-server/` | 1 |
| `20-connection-pooling/` | 1 |
| `21-concurrent-http-requests/` | 1 |
| `22-async-networking/` | 1 |
| `23-request-cancellation/` | 1 |
| `24-request-timeouts/` | 1 |
| `25-network-diagnostics/` | 1 |
| `26-atp-loopback/` | 2 |

### `phase-21x-wasi/` — 9 `.adesh` — `WASM_ONLY`

- **Purpose:** WASI capability demos: hello, CLI args/env, FS capability, host HTTP, unsupported TCP/HTTP, WIT world.
- **Category:** `wasm_wasi`
- **Notable entry points:** `hello-p1/main.adesh`, `fs-capability/main.adesh`, `host-http-get/main.adesh`, `p2-component-run/main.adesh`
- **Dependencies:** WASI host; wit/world.wit; some demos intentionally unsupported
- **Files:** `cli-args-env/main.adesh`, `dynamic-strings/main.adesh`, `fs-capability/main.adesh`, `hello-p1/main.adesh`, `host-http-get/main.adesh`, `host-http-p2/main.adesh`, `p2-component-run/main.adesh`, `unsupported-http/main.adesh`, `unsupported-tcp/main.adesh`

#### Projects
- `cli-args-env/` (1 `.adesh`)
- `dynamic-strings/` (1 `.adesh`)
- `fs-capability/` (1 `.adesh`)
- `hello-p1/` (1 `.adesh`)
- `host-http-get/` (1 `.adesh`)
- `host-http-p2/` (1 `.adesh`)
- `p2-component-run/` (1 `.adesh`)
- `unsupported-http/` (1 `.adesh`)
- `unsupported-tcp/` (1 `.adesh`)
- `wit/` (0 `.adesh`)

### `phase-21x-wasm/` — 13 `.adesh` — `WASM_ONLY`

- **Purpose:** WASM browser/host HTTP & async networking: adesh sources, Node host runners, Playwright browser e2e.
- **Category:** `wasm`
- **Notable entry points:** `adesh/std_http_get.adesh`, `adesh/host_http_get.adesh`, `browser/fetch-get/`, `host/*.mjs`
- **Dependencies:** Node.js host ABI (package.json), Playwright for browser e2e, WASM runtime
- **Notes:** Mostly .adesh under adesh/; browser/ has JS + one unsupported-tcp main.adesh.
- **Representative files (13 total):** `adesh/async_fn_two_awaits.adesh`, `adesh/async_loop_await.adesh`, `adesh/host_http_await_poll.adesh`, `adesh/host_http_cancel.adesh`, `adesh/host_http_get_status.adesh`, `adesh/host_http_get_text.adesh`, `adesh/host_http_post.adesh`, `adesh/host_http_stream.adesh` …

#### Layout
- `adesh/` — 12 `.adesh` WASM HTTP/async samples
- `host/` — Node `.mjs` / `.cjs` host ABI runners (not `.adesh`)
- `browser/` — Playwright e2e + 1 `.adesh`
- `package.json` / `package-lock.json` — Node dependency for host/browser tooling

### `phase-24-wasm/` — 2 `.adesh` — `WASM_ONLY`

- **Purpose:** Phase 24 WASM examples: fibonacci, matrix multiply.
- **Category:** `wasm`
- **Notable entry points:** `fibonacci.adesh`, `matrix_mul.adesh`
- **Dependencies:** WASM backend
- **Files:** `fibonacci.adesh`, `matrix_mul.adesh`

### `phase-25-wasm/` — 4 `.adesh` — `WASM_ONLY`

- **Purpose:** Phase 25 WASM: atomics, bulk memory, SIMD i32x4, tail fib.
- **Category:** `wasm`
- **Notable entry points:** `atomic_counter.adesh`, `bulk_memory_copy.adesh`, `simd_i32x4_add.adesh`, `tail_fib.adesh`
- **Dependencies:** WASM features (threads/atomics/SIMD/bulk-memory)
- **Files:** `atomic_counter.adesh`, `bulk_memory_copy.adesh`, `simd_i32x4_add.adesh`, `tail_fib.adesh`

### `pointers/` — 1 `.adesh` — `STANDALONE`

- **Purpose:** Pointer-based tree structure demo.
- **Category:** `memory`
- **Notable entry points:** `tree_structure.adesh`
- **Dependencies:** Unsafe/pointer primitives
- **Files:** `tree_structure.adesh`

### `print/` — 12 `.adesh` — `STANDALONE`

- **Purpose:** Pretty-print modes, type hints, complex structures, real-world print cases.
- **Category:** `io`
- **Notable entry points:** `all_in_one.adesh`, `01_basic_pretty_print.adesh`, `print_demo.adesh`
- **Dependencies:** None
- **Files:** `01_basic_pretty_print.adesh`, `02_pretty_modes.adesh`, `03_complex_structures.adesh`, `04_type_hints.adesh`, `05_combined_options.adesh`, `06_real_world_cases.adesh`, `all_in_one.adesh`, `print_demo.adesh`, `print_enhanced.adesh`, `print_enhanced_backup.adesh`, `print_extended.adesh`, `print_verification.adesh`

### `ranges/` — 2 `.adesh` — `STANDALONE`

- **Purpose:** Range syntax and range variables.
- **Category:** `core_language`
- **Notable entry points:** `ranges_combined.adesh`, `range_variables.adesh`
- **Dependencies:** None
- **Files:** `range_variables.adesh`, `ranges_combined.adesh`

### `real_world/` — 2 `.adesh` — `STANDALONE`

- **Purpose:** Small real-world-style apps (task manager, multiple returns).
- **Category:** `applications`
- **Notable entry points:** `01_task_manager.adesh`, `02_test_multiple_returns.adesh`
- **Dependencies:** None evident
- **Files:** `01_task_manager.adesh`, `02_test_multiple_returns.adesh`

### `recursion/` — 6 `.adesh` — `BENCHMARK`

- **Purpose:** Recursion demos with memoization/TCO focus: fib, factorial, gcd, Hanoi.
- **Category:** `performance`
- **Notable entry points:** `naive_fib.adesh`, `tail_fib.adesh`, `dp_fib.adesh`, `factorial.adesh`
- **Dependencies:** --fast-recursion / --memo / --tco / --jit recommended
- **Files:** `dp_fib.adesh`, `factorial.adesh`, `gcd.adesh`, `naive_fib.adesh`, `tail_fib.adesh`, `tower_hanoi.adesh`

### `region/` — 3 `.adesh` — `STANDALONE`

- **Purpose:** Region/arena allocation and escape errors.
- **Category:** `memory`
- **Notable entry points:** `arena_allocation.adesh`, `region_scope.adesh`, `region_escape_error.adesh`
- **Dependencies:** Region allocator; region_escape_error is FIXTURE-like
- **Files:** `arena_allocation.adesh`, `region_escape_error.adesh`, `region_scope.adesh`

### `searching/` — 1 `.adesh` — `STANDALONE`

- **Purpose:** Binary search algorithm demo.
- **Category:** `algorithms`
- **Notable entry points:** `binary_search.adesh`
- **Dependencies:** None
- **Files:** `binary_search.adesh`

### `security/` — 1 `.adesh` — `STANDALONE`

- **Purpose:** SSRF prevention / network security policy demo.
- **Category:** `security`
- **Notable entry points:** `ssrf_prevention.adesh`
- **Dependencies:** Net NetworkPolicy APIs
- **Files:** `ssrf_prevention.adesh`

### `showcase/` — 3 `.adesh` — `MULTI_FILE`

- **Purpose:** Feature showcase with imported math_lib module and all-in-one suite.
- **Category:** `showcase`
- **Notable entry points:** `main.adesh`, `all_in_one.adesh`, `math_lib.adesh (MODULE)`
- **Dependencies:** import from ./math_lib.adesh
- **Files:** `all_in_one.adesh`, `main.adesh`, `math_lib.adesh`

### `simd/` — 6 `.adesh` — `TARGET_SPECIFIC`

- **Purpose:** SIMD vector ops: add, dot product, matrix, reductions, explicit SIMD.
- **Category:** `performance`
- **Notable entry points:** `all_in_one.adesh`, `vector_add.adesh`, `explicit_simd.adesh`
- **Dependencies:** import Simd; CPU SIMD support
- **Files:** `all_in_one.adesh`, `dot_product.adesh`, `explicit_simd.adesh`, `matrix_simd.adesh`, `reductions.adesh`, `vector_add.adesh`

### `stdlib/` — 2 `.adesh` — `MODULE`

- **Purpose:** Thin stdlib Math/string examples.
- **Category:** `stdlib`
- **Notable entry points:** `math_examples.adesh`, `string_examples.adesh`
- **Dependencies:** Math/string stdlib
- **Notes:** Much smaller than Libraries/; appears supplementary.
- **Files:** `math_examples.adesh`, `string_examples.adesh`

### `structures/` — 17 `.adesh` — `STANDALONE`

- **Purpose:** Structs: fields, nested, collections, validation, strict overflow, ecommerce example.
- **Category:** `types`
- **Notable entry points:** `main.adesh`, `basic_struct.adesh`, `ecommerce_example.adesh`, `tests/main.adesh`
- **Dependencies:** None
- **Representative files (17 total):** `basic_struct.adesh`, `dynamic_types.adesh`, `ecommerce_example.adesh`, `main.adesh`, `mixed_types.adesh`, `nested_struct.adesh`, `struct_collections.adesh`, `struct_fields.adesh` …

### `syntax/` — 6 `.adesh` — `STANDALONE`

- **Purpose:** Syntax sugar: operators, nullish coalescing, optional chaining, spread, template literals.
- **Category:** `core_language`
- **Notable entry points:** `all_in_one.adesh`, `test_template_literals.adesh`, `operators.adesh`
- **Dependencies:** operators.wasm companion artifact (WASM_ONLY artifact alongside)
- **Files:** `all_in_one.adesh`, `operators.adesh`, `test_nullish_coalescing.adesh`, `test_optional_chaining.adesh`, `test_spread_comprehensive.adesh`, `test_template_literals.adesh`

### `testing/` — 6 `.adesh` — `FIXTURE`

- **Purpose:** Language test-framework examples (test blocks, selection).
- **Category:** `testing`
- **Notable entry points:** `01_basic_tests.adesh`, `06_test_blocks.adesh`, `05_single_test_selection.adesh`
- **Dependencies:** Adesh test runner conventions
- **Files:** `01_basic_tests.adesh`, `02_function_tests.adesh`, `03_data_structure_tests.adesh`, `04_control_flow_tests.adesh`, `05_single_test_selection.adesh`, `06_test_blocks.adesh`

### `tests/` — 27 `.adesh` — `FIXTURE`

- **Purpose:** Borrow/move/print/type regression and unit-style test programs.
- **Category:** `testing`
- **Notable entry points:** `test_suite.adesh`, `auto_main_test.adesh`, `cfg_borrow_test_cases.adesh`
- **Dependencies:** Some import ./test_suite.adesh; expected-error borrow fixtures
- **Representative files (27 total):** `auto_main_test.adesh`, `borrow_error.adesh`, `borrow_in_function.adesh`, `borrow_move.adesh`, `borrow_multiple.adesh`, `borrow_mut_conflict.adesh`, `borrow_mut_ok.adesh`, `borrow_shared.adesh` …

### `timers/` — 1 `.adesh` — `STANDALONE`

- **Purpose:** Timer/setTimeout combined demo.
- **Category:** `async`
- **Notable entry points:** `timers_combined.adesh`
- **Dependencies:** Timer APIs
- **Files:** `timers_combined.adesh`

### `transpiler/` — 2 `.adesh` — `STANDALONE`

- **Purpose:** Transpiler / fixed-width demos.
- **Category:** `compiler`
- **Notable entry points:** `demo.adesh`, `fixed_width_demo.adesh`
- **Dependencies:** Transpiler backend
- **Files:** `demo.adesh`, `fixed_width_demo.adesh`

### `type_keyword/` — 11 `.adesh` — `STANDALONE`

- **Purpose:** Type aliases, nested types, generic utility types, TS-like patterns.
- **Category:** `types`
- **Notable entry points:** `main.adesh`, `example.adesh`, `tests/main.adesh`
- **Dependencies:** None
- **Files:** `01_scalar_and_member_types.adesh`, `02_deeply_nested_types.adesh`, `03_generic_utility_types.adesh`, `example.adesh`, `generics_and_defaults.adesh`, `main.adesh`, `tests/01_type_aliases.test.adesh`, `tests/02_generic_aliases.test.adesh`, `tests/03_advanced_typescript_patterns.test.adesh`, `tests/main.adesh`, `ts.adesh`

### `types/` — 4 `.adesh` — `STANDALONE`

- **Purpose:** Numeric literals and object/nullable type tests.
- **Category:** `types`
- **Notable entry points:** `test_numeric_literals.adesh`, `tests/main.adesh`
- **Dependencies:** None
- **Files:** `test_numeric_literals.adesh`, `tests/01_numeric_literals.test.adesh`, `tests/02_objects_nullable.test.adesh`, `tests/main.adesh`

### `unicode/` — 1 `.adesh` — `STANDALONE`

- **Purpose:** Unicode print demo.
- **Category:** `io`
- **Notable entry points:** `print_unicode.adesh`
- **Dependencies:** Unicode-capable terminal
- **Files:** `print_unicode.adesh`

### `unsafe/` — 3 `.adesh` — `STANDALONE`

- **Purpose:** Unsafe manual allocation / alloc-free demos.
- **Category:** `memory`
- **Notable entry points:** `manual_allocation.adesh`, `unsafe_alloc_free.adesh`, `test_alloc_free.adesh`
- **Dependencies:** unsafe keyword / allocator
- **Files:** `manual_allocation.adesh`, `test_alloc_free.adesh`, `unsafe_alloc_free.adesh`

### `utils/` — 3 `.adesh` — `MODULE`

- **Purpose:** Small utility module + consumers (export/import demo).
- **Category:** `modules`
- **Notable entry points:** `utils.adesh (MODULE)`, `util_demo.adesh (MODULE)`, `test.adesh`
- **Dependencies:** Path import utils.adesh
- **Files:** `test.adesh`, `util_demo.adesh`, `utils.adesh`

### `wasm/` — 9 `.adesh` — `WASM_ONLY`

- **Purpose:** WASM compilation/run demos: basic, control, functions, arrays, strings, math.
- **Category:** `wasm`
- **Notable entry points:** `all_in_one.adesh`, `wasm_basic.adesh`, `run_compiled.adesh`, `to_wasm_math.adesh`
- **Dependencies:** --wasm; companion .wasm artifacts and gen_*.py generators
- **Files:** `all_in_one.adesh`, `run_compiled.adesh`, `test_array.adesh`, `test_string.adesh`, `test_wasm.adesh`, `to_wasm_math.adesh`, `wasm_basic.adesh`, `wasm_control.adesh`, `wasm_functions.adesh`

### `wrong_error_test/` — 1 `.adesh` — `FIXTURE`

- **Purpose:** Single fixture for incorrect/expected error messaging.
- **Category:** `testing`
- **Notable entry points:** `main.adesh`
- **Dependencies:** None
- **Files:** `main.adesh`

---

## Nested `tests/` fixture directories

These are FIXTURE suites nested under feature directories (counts included in parent totals above):

| Path | `.adesh` |
|------|--------:|
| `01_Basics/tests/` | 4 |
| `advanced_types/tests/` | 5 |
| `arc/tests/` | 12 |
| `arrays/tests/` | 4 |
| `basics/tests/` | 4 |
| `data_structures/tests/` | 1 |
| `decorators/tests/` | 4 |
| `enum/tests/` | 4 |
| `loops/tests/` | 3 |
| `memory/tests/` | 5 |
| `memory_allocator/tests/` | 4 |
| `memory_combined/tests/` | 2 |
| `structures/tests/` | 4 |
| `tests/` | 27 |
| `type_keyword/tests/` | 4 |
| `types/tests/` | 3 |

---

## Classification legend

| Tag | Meaning |
|-----|---------|
| STANDALONE | Runnable demo program (usually `main()` / top-level script) |
| MODULE | Library/export source or stdlib example meant to be imported |
| LIBRARY | Alias treated as MODULE in this inventory |
| FIXTURE | Test/expected-error/regression fixture |
| BENCHMARK | Performance measurement / microbench |
| MULTI_FILE | Multi-file project with imports across local modules |
| TARGET_SPECIFIC | Tied to a backend/arch/device (AOT, ARM64, GPU, SIMD, multi-backend) |
| WASM_ONLY | Requires WASM/WASI toolchain or host |
| EMBEDDED | Embedded-safe / no-heap constrained mode |
| INTERACTIVE | Needs TTY/TUI/user interaction |
| EXTERNAL_DEPENDENCY | Needs FFI/C/Rust/network/certs/external tooling |
| DEPRECATED | Explicitly marked conceptual/planned/not implemented |
| UNKNOWN | Unclear or non-executable support file |

---

## Companion machine-readable inventory

See [`examples_inventory.json`](./examples_inventory.json): array of `{path, classification, category, notes}` covering root files, every top-level directory, key subprojects (`Libraries/*`, `ffi/*`, `phase-21-networking/*`), and every `.adesh` file.

