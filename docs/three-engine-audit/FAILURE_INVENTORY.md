# Three-Engine Failure Inventory

- Failures re-executed: **267**
- Clusters: **229**
- Binary: `/agent/repos/adeshlang/target/debug/adesh`

## By status

| Status | Count |
|---|---:|
| BACKEND_IDENTITY_FAILURE | 47 |
| EXIT_MISMATCH | 145 |
| STDOUT_MISMATCH | 71 |
| TIMEOUT | 4 |

## By suspected subsystem

| Subsystem | Count |
|---|---:|
| jit_runtime | 76 |
| stdout_formatting_or_eval_order | 58 |
| uncategorized | 41 |
| memory_safety/ownership | 39 |
| stdlib_dispatch | 24 |
| type_system | 9 |
| parser | 8 |
| json | 5 |
| frontend_or_identity | 4 |
| timeout_or_hang | 3 |

## Top clusters (by size)

### Cluster 1 — size 17 — `EXIT_MISMATCH`

Samples:
- `examples/input/from_pipe.adesh`
- `examples/input/piped_input.adesh`
- `examples/input/select_input.adesh`
- `examples/input/test.adesh`
- `examples/input/tui_ai_predictive.adesh`
- `examples/input/tui_calendar_datepicker.adesh`
- `examples/input/tui_color_palette.adesh`
- `examples/input/tui_diff_editor.adesh`

Signature (truncated):

```
EXIT_MISMATCH || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=0:id=True:t=False:[engine] Cranelift Native JIT || adesh-njit:exit=1:id=True:t=False:[engine] Adesh Native JIT Native JIT runtime error: [main] panic: undefined variable 'input'
```

### Cluster 2 — size 7 — `EXIT_MISMATCH`

Samples:
- `examples/arrays/readonly_demo.adesh`
- `examples/arrays/simd_vector.adesh`
- `examples/basics/all_in_one.adesh`
- `examples/data_structures/data_structures_combined.adesh`
- `examples/datatype/all_in_one.adesh`
- `examples/errors/error_system_showcase.adesh`
- `examples/generics/all_in_one.adesh`

Signature (truncated):

```
EXIT_MISMATCH || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=0:id=True:t=False:[engine] Cranelift Native JIT || adesh-njit:exit=-6:id=True:t=False:[engine] Adesh Native JIT error: internal compiler error: Adesh encountered an unexpected failure --> src/backends/aot/runtime_bridge.rs<loc> = note: RefCell al
```

### Cluster 3 — size 6 — `EXIT_MISMATCH`

Samples:
- `examples/decorators/basic_examples.adesh`
- `examples/decorators/comprehensive_test.adesh`
- `examples/decorators/decorator_limit_test.adesh`
- `examples/decorators/function_log.adesh`
- `examples/decorators/log_measure.adesh`
- `examples/decorators/stacking_log_cache.adesh`

Signature (truncated):

```
EXIT_MISMATCH || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=1:id=True:t=False:[engine] Cranelift Native JIT Native JIT error: unhandled runtime exception: jit_call_closure called on invalid function reference || adesh-njit:exit=0:id=True:t=False:[engine] Adesh Native JIT
```

### Cluster 4 — size 3 — `EXIT_MISMATCH`

Samples:
- `examples/errors/features/jit_optimization.adesh`
- `examples/oop/generics_strict_typing_demo.adesh`
- `examples/oop/ownership_borrowing_oop.adesh`

Signature (truncated):

```
EXIT_MISMATCH || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=1:id=True:t=False:[engine] Cranelift Native JIT Native JIT error: unhandled runtime exception: operation requires a numeric value, got null || adesh-njit:exit=0:id=True:t=False:[engine] Adesh Native JIT
```

### Cluster 5 — size 2 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/debug_struct.adesh`
- `examples/memory/simple_struct_test.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:error: struct declarations must be at module scope || cranelift-njit:exit=1:id=False:t=False:error: struct declarations must be at module scope || adesh-njit:exit=1:id=False:t=False:error: struct declarations must be at module scope
```

### Cluster 6 — size 2 — `EXIT_MISMATCH`

Samples:
- `examples/arrays/comprehensive_array_demo.adesh`
- `examples/print/04_type_hints.adesh`

Signature (truncated):

```
EXIT_MISMATCH || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=0:id=True:t=False:[engine] Cranelift Native JIT || adesh-njit:exit=1:id=True:t=False:[engine] Adesh Native JIT Native JIT error: Native HIR lowering error: NativeLoweringError { target: "x86_64-linux-gnu", diagnostics: ["[HIR-T010] <module>: can
```

### Cluster 7 — size 2 — `EXIT_MISMATCH`

Samples:
- `examples/oop/current_oop_test.adesh`
- `examples/oop/oop_features_summary.adesh`

Signature (truncated):

```
EXIT_MISMATCH || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=1:id=True:t=False:[engine] Cranelift Native JIT Native JIT error: Failed to compile function Employee___ctor__: call to function 'super' cannot be resolved by the native JIT || adesh-njit:exit=0:id=True:t=False:[engine] Adesh Native JIT
```

### Cluster 8 — size 2 — `EXIT_MISMATCH`

Samples:
- `examples/operators/bitwise_operations.adesh`
- `examples/operators/bitwise_twos_complement.adesh`

Signature (truncated):

```
EXIT_MISMATCH || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=1:id=True:t=False:[engine] Cranelift Native JIT Native JIT error: unhandled runtime exception: unsupported stdlib builtin 'bit_count' || adesh-njit:exit=0:id=True:t=False:[engine] Adesh Native JIT
```

### Cluster 9 — size 2 — `EXIT_MISMATCH`

Samples:
- `examples/operators/bitwise_hashes.adesh`
- `examples/operators/bitwise_rotations_endianness.adesh`

Signature (truncated):

```
EXIT_MISMATCH || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=1:id=True:t=False:[engine] Cranelift Native JIT Native JIT error: unhandled runtime exception: unsupported stdlib builtin 'rotate_left' || adesh-njit:exit=0:id=True:t=False:[engine] Adesh Native JIT
```

### Cluster 10 — size 2 — `EXIT_MISMATCH`

Samples:
- `examples/parallel/matrix_parallel.adesh`
- `examples/parallel/parallel_for.adesh`

Signature (truncated):

```
EXIT_MISMATCH || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=1:id=True:t=False:[engine] Cranelift Native JIT Native JIT error: unhandled runtime exception: unsupported stdlib builtin 'workers' || adesh-njit:exit=1:id=True:t=False:[engine] Adesh Native JIT Native JIT error: Native HIR lowering error: NativeLoweringError { target: "x86_64-linux-gnu", diagnostics: ["in `main`: import o
```

### Cluster 11 — size 2 — `EXIT_MISMATCH`

Samples:
- `examples/async/full_async_demo.adesh`
- `examples/async/simple_promise.adesh`

Signature (truncated):

```
EXIT_MISMATCH || interpreter:exit=0:id=True:t=False:warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused parameter `reject || cranelift-njit:exit=1:id=True:t=False:warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused par
```

### Cluster 12 — size 2 — `STDOUT_MISMATCH`

Samples:
- `examples/memory/pointer_basic.adesh`
- `examples/memory/raii_test.adesh`

Signature (truncated):

```
STDOUT_MISMATCH || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=0:id=True:t=False:[engine] Cranelift Native JIT || adesh-njit:exit=0:id=True:t=False:[engine] Adesh Native JIT || stdout_diff=L4:{'interpreter': '65', 'cranelift-njit': '65', 'adesh-njit': 'null'};L5:{'interpreter': '66', 'cranelift-njit': '66', 'adesh-njit': 'null'}
```

### Cluster 13 — size 2 — `STDOUT_MISMATCH`

Samples:
- `examples/async/closure_capture_test.adesh`
- `examples/async/then_catch_test.adesh`

Signature (truncated):

```
STDOUT_MISMATCH || interpreter:exit=0:id=True:t=False:warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused parameter `reject || cranelift-njit:exit=0:id=True:t=False:warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused p
```

### Cluster 14 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/async/basics_jit.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=1:id=False:t=False:Native JIT error: cannot resolve import 'examples<path>.adesh' from '/agent/repos/adeshlang/examples/async': No such file or directory (os error 2) || adesh-njit:exit=1:id=False:t=False:Native JIT error: cannot resolve import 'examples<path>.adesh' from '/agent/repos/adeshlang/examples/async':
```

### Cluster 15 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/region/region_escape_error.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0106]: lifetime mismatch: reference `inner` may outlive owner `inner` --> <path>.a || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0106]: lifetime mismatch: reference `inner` may outlive 
```

### Cluster 16 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/allocation_strategies.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `allocation` --> <path>.adesh<loc> | 1 | // ============ || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `allocation` --> <path>.adesh<
```

### Cluster 17 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/pointer_fn_args.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `buffer` --> <path>.adesh<loc> | 1 | // Function paramet || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `buffer` --> <path>.adesh<loc>
```

### Cluster 18 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/safety_integration.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `cache` --> <path>.adesh<loc> | 1 | in function 'main' | || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `cache` --> <path>.adesh<loc> 
```

### Cluster 19 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/shared_unique_weak.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `data` --> <path>.adesh<loc> | 1 | // ================== || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `data` --> <path>.adesh<loc> |
```

### Cluster 20 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory_safety/borrowing/shared_borrow.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `data` --> <path>.adesh<loc> | 1 | in function 'main' |  || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `data` --> <path>.adesh<loc> |
```

### Cluster 21 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/real_world/01_task_manager.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `manager` --> <path>.adesh<loc> | 1 | in function 'main' || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `manager` --> <path>.adesh<loc
```

### Cluster 22 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/errors/features/memory_model.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `obj1` --> <path>.adesh<loc> | 1 | // ================== || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `obj1` --> <path>.adesh<loc> |
```

### Cluster 23 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/borrow_fail.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `p` --> <path>.adesh<loc> | 1 | in function 'error_use_a || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `p` --> <path>.adesh<loc> | 1 
```

### Cluster 24 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/unsafe_alloc.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `ptr` --> <path>.adesh<loc> | 1 | in function 'main' | ^ || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `ptr` --> <path>.adesh<loc> | 
```

### Cluster 25 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/borrowing/ownership.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `s` --> <path>.adesh<loc> | 1 | in function 'main' | ^ u || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `s` --> <path>.adesh<loc> | 1 
```

### Cluster 26 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/arc/09_arc_with_classes.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `subsys_a` --> <path>.adesh<loc> | 1 | // examples<path> || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `subsys_a` --> <path>.adesh<lo
```

### Cluster 27 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/memory_safety_demo.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `value` --> <path>.adesh<loc> | 1 | // ================= || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `value` --> <path>.adesh<loc> 
```

### Cluster 28 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/borrowing/invalid_mutable_borrow.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0502]: cannot borrow `numbers` as exclusive (mutable) because it is already borrow || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0502]: cannot borrow `numbers` as exclusive (mutable) be
```

### Cluster 29 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/ownership_transfer.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0382]: use of moved value `p2` --> <path>.adesh<loc> | 1 | in function 'main' | ^  || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0382]: use of moved value `p2` --> <path>.adesh<loc> | 1
```

### Cluster 30 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/function_pointer_patterns.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0382]: use of moved value `p` --> <path>.adesh<loc> | 1 | in function 'main' | ^ u || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0382]: use of moved value `p` --> <path>.adesh<loc> | 1 
```

### Cluster 31 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/ownership/debug_vs_release.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0384]: double free of `p` --> <path>.adesh<loc> | 1 | in function 'main' | ^ doubl || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0384]: double free of `p` --> <path>.adesh<loc> | 1 | in
```

### Cluster 32 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/edge_case_multi_alloc_lifo.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `p2` --> <path>.adesh<loc> | 1 | ﻿// Edge case: Multiple || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `p2` --> <path>.adesh<loc> | 1
```

### Cluster 33 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/pointer_uaf_fail.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `p` --> <path>.adesh<loc> | 1 | // Use-after-free detect || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `p` --> <path>.adesh<loc> | 1 
```

### Cluster 34 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/pointer_types.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `ptr` --> <path>.adesh<loc> | 1 | // Test pointer type a || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `ptr` --> <path>.adesh<loc> | 
```

### Cluster 35 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/unsafe/manual_allocation.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `ptrs` --> <path>.adesh<loc> | 1 | | ^ use of freed valu || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `ptrs` --> <path>.adesh<loc> |
```

### Cluster 36 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/borrow_ok.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0505]: cannot free `p` because it is borrowed --> <path>.adesh<loc> | 1 | in funct || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0505]: cannot free `p` because it is borrowed --> <path>
```

### Cluster 37 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/errors/features/smart_pointers.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 3 error(s): ── Error 1 ── error[E0382]: use of moved value `arr1` --> <path>.adesh<loc> | 1 | // ================== || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 3 error(s): ── Error 1 ── error[E0382]: use of moved value `arr1` --> <path>.adesh<loc> |
```

### Cluster 38 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/edge_case_nested_unsafe.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 3 error(s): ── Error 1 ── error[E0382]: use of moved value `val` --> <path>.adesh<loc> | 1 | in function 'level_2'  || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 3 error(s): ── Error 1 ── error[E0382]: use of moved value `val` --> <path>.adesh<loc> | 
```

### Cluster 39 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/package_management_demo/my_app/src/main.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Symbol 'custom_multiply' not found in current process: /agent/repos/adeshlang/target/debug/adesh: undefined symbol: custom_multiply [at <path>.adesh] || cranelift-njit:exit=1:id=False:t=False:Native JIT error: cannot resolve import 'my_lib' from '/agent/repos/adeshlang/examples/package_management_demo/my_app/src': No such file or direc
```

### Cluster 40 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/ml/matmul.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:error[AD0002]: Expect ')' after arguments --> <path>.adesh<loc> | 10 | let a = Tensor.randn([size, size], dtype="f32"); | ^ Expect ')' after arguments | = help: || cranelift-njit:exit=1:id=False:t=False:error[AD0002]: Expect ')' after arguments --> <path>.adesh<loc> | 10 | let a = Tensor.randn([size, size], dtype="f32"); | ^ Expect ')'
```

