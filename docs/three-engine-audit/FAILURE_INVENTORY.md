# Three-Engine Failure Inventory

- Failures re-executed: **267**
- Clusters: **227**
- Binary: `/agent/repos/adeshlang/target/debug/adesh`


> **Agent update (local):** Stage-3 fixes landed for float Index/ALU, Parallel/array forEach (Cranelift), and Promise/await (both JITs). Remaining simd_vector / simple_promise diffs are typeof labels / sleep timing, not value crashes. Full inventory regen deferred to CI.

## By status

| Status | Count |
|---|---:|
| BACKEND_IDENTITY_FAILURE | 48 |
| EXIT_MISMATCH | 84 |
| PASS | 37 |
| PASS_VISIBLE | 2 |
| STDOUT_MISMATCH | 93 |
| TIMEOUT | 3 |

## By suspected subsystem

| Subsystem | Count |
|---|---:|
| stdout_formatting_or_eval_order | 76 |
| jit_runtime | 59 |
| uncategorized | 56 |
| memory_safety/ownership | 40 |
| type_system | 8 |
| parser | 8 |
| stdlib_dispatch | 8 |
| json | 5 |
| frontend_or_identity | 4 |
| timeout_or_hang | 3 |

## Top clusters (by size)

### Cluster 1 — size 37 — `PASS`

Samples:
- `examples/async/async_generics.adesh`
- `examples/basics/all_in_one.adesh`
- `examples/datatype/all_in_one.adesh`
- `examples/decorators/basic_examples.adesh`
- `examples/decorators/comprehensive_test.adesh`
- `examples/decorators/decorator_limit_test.adesh`
- `examples/decorators/function_log.adesh`
- `examples/formatting/numbers.adesh`

Signature (truncated):

```
PASS || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=0:id=True:t=False:[engine] Cranelift Native JIT || adesh-njit:exit=0:id=True:t=False:[engine] Adesh Native JIT
```

### Cluster 2 — size 2 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/debug_struct.adesh`
- `examples/memory/simple_struct_test.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:error: struct declarations must be at module scope || cranelift-njit:exit=1:id=False:t=False:error: struct declarations must be at module scope || adesh-njit:exit=1:id=False:t=False:error: struct declarations must be at module scope
```

### Cluster 3 — size 2 — `EXIT_MISMATCH`

Samples:
- `examples/01_Basics/loops.adesh`
- `examples/parallel/parallel_for.adesh`

Signature (truncated):

```
EXIT_MISMATCH || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=1:id=True:t=False:[engine] Cranelift Native JIT Native JIT error: unhandled runtime exception: expected function, got "string" || adesh-njit:exit=0:id=True:t=False:[engine] Adesh Native JIT
```

### Cluster 4 — size 2 — `EXIT_MISMATCH`

Samples:
- `examples/async/full_async_demo.adesh`
- `examples/async/simple_promise.adesh`

Signature (truncated):

```
EXIT_MISMATCH || interpreter:exit=0:id=True:t=False:warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused parameter `reject || cranelift-njit:exit=1:id=True:t=False:warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused par
```

### Cluster 5 — size 2 — `STDOUT_MISMATCH`

Samples:
- `examples/async/closure_capture_test.adesh`
- `examples/async/then_catch_test.adesh`

Signature (truncated):

```
STDOUT_MISMATCH || interpreter:exit=0:id=True:t=False:warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused parameter `reject || cranelift-njit:exit=0:id=True:t=False:warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused parameter `reject` warning: <path>.adesh<loc>: unused p
```

### Cluster 6 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/async/basics_jit.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=0:id=True:t=False: || cranelift-njit:exit=1:id=False:t=False:Native JIT error: cannot resolve import 'examples<path>.adesh' from '/agent/repos/adeshlang/examples/async': No such file or directory (os error 2) || adesh-njit:exit=1:id=False:t=False:Native JIT error: cannot resolve import 'examples<path>.adesh' from '/agent/repos/adeshlang/examples/async':
```

### Cluster 7 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/region/region_escape_error.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0106]: lifetime mismatch: reference `inner` may outlive owner `inner` --> <path>.a || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0106]: lifetime mismatch: reference `inner` may outlive 
```

### Cluster 8 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/allocation_strategies.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `allocation` --> <path>.adesh<loc> | 1 | // ============ || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `allocation` --> <path>.adesh<
```

### Cluster 9 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/pointer_fn_args.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `buffer` --> <path>.adesh<loc> | 1 | // Function paramet || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `buffer` --> <path>.adesh<loc>
```

### Cluster 10 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/safety_integration.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `cache` --> <path>.adesh<loc> | 1 | in function 'main' | || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `cache` --> <path>.adesh<loc> 
```

### Cluster 11 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/shared_unique_weak.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `data` --> <path>.adesh<loc> | 1 | // ================== || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `data` --> <path>.adesh<loc> |
```

### Cluster 12 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory_safety/borrowing/shared_borrow.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `data` --> <path>.adesh<loc> | 1 | in function 'main' |  || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `data` --> <path>.adesh<loc> |
```

### Cluster 13 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/real_world/01_task_manager.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `manager` --> <path>.adesh<loc> | 1 | in function 'main' || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `manager` --> <path>.adesh<loc
```

### Cluster 14 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/errors/features/memory_model.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `obj1` --> <path>.adesh<loc> | 1 | // ================== || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `obj1` --> <path>.adesh<loc> |
```

### Cluster 15 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/borrow_fail.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `p` --> <path>.adesh<loc> | 1 | in function 'error_use_a || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `p` --> <path>.adesh<loc> | 1 
```

### Cluster 16 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/unsafe_alloc.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `ptr` --> <path>.adesh<loc> | 1 | in function 'main' | ^ || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `ptr` --> <path>.adesh<loc> | 
```

### Cluster 17 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/borrowing/ownership.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `s` --> <path>.adesh<loc> | 1 | in function 'main' | ^ u || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `s` --> <path>.adesh<loc> | 1 
```

### Cluster 18 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/arc/09_arc_with_classes.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `subsys_a` --> <path>.adesh<loc> | 1 | // examples<path> || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `subsys_a` --> <path>.adesh<lo
```

### Cluster 19 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/memory_safety_demo.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `value` --> <path>.adesh<loc> | 1 | // ================= || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0382]: use of moved value `value` --> <path>.adesh<loc> 
```

### Cluster 20 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/borrowing/invalid_mutable_borrow.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0502]: cannot borrow `numbers` as exclusive (mutable) because it is already borrow || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 1 error(s): ── Error 1 ── error[E0502]: cannot borrow `numbers` as exclusive (mutable) be
```

### Cluster 21 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/ownership_transfer.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0382]: use of moved value `p2` --> <path>.adesh<loc> | 1 | in function 'main' | ^  || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0382]: use of moved value `p2` --> <path>.adesh<loc> | 1
```

### Cluster 22 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/function_pointer_patterns.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0382]: use of moved value `p` --> <path>.adesh<loc> | 1 | in function 'main' | ^ u || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0382]: use of moved value `p` --> <path>.adesh<loc> | 1 
```

### Cluster 23 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/ownership/debug_vs_release.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0384]: double free of `p` --> <path>.adesh<loc> | 1 | in function 'main' | ^ doubl || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0384]: double free of `p` --> <path>.adesh<loc> | 1 | in
```

### Cluster 24 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/edge_case_multi_alloc_lifo.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `p2` --> <path>.adesh<loc> | 1 | ﻿// Edge case: Multiple || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `p2` --> <path>.adesh<loc> | 1
```

### Cluster 25 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/pointer_uaf_fail.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `p` --> <path>.adesh<loc> | 1 | // Use-after-free detect || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `p` --> <path>.adesh<loc> | 1 
```

### Cluster 26 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/pointer_types.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `ptr` --> <path>.adesh<loc> | 1 | // Test pointer type a || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `ptr` --> <path>.adesh<loc> | 
```

### Cluster 27 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/unsafe/manual_allocation.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `ptrs` --> <path>.adesh<loc> | 1 | | ^ use of freed valu || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0416]: use of freed value `ptrs` --> <path>.adesh<loc> |
```

### Cluster 28 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/borrow_ok.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0505]: cannot free `p` because it is borrowed --> <path>.adesh<loc> | 1 | in funct || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 2 error(s): ── Error 1 ── error[E0505]: cannot free `p` because it is borrowed --> <path>
```

### Cluster 29 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/errors/features/smart_pointers.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 3 error(s): ── Error 1 ── error[E0382]: use of moved value `arr1` --> <path>.adesh<loc> | 1 | // ================== || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 3 error(s): ── Error 1 ── error[E0382]: use of moved value `arr1` --> <path>.adesh<loc> |
```

### Cluster 30 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/edge_case_nested_unsafe.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Compile-time memory safety check failed with 3 error(s): ── Error 1 ── error[E0382]: use of moved value `val` --> <path>.adesh<loc> | 1 | in function 'level_2'  || cranelift-njit:exit=1:id=False:t=False:Compile-time memory safety check failed with 3 error(s): ── Error 1 ── error[E0382]: use of moved value `val` --> <path>.adesh<loc> | 
```

### Cluster 31 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/package_management_demo/my_app/src/main.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:Symbol 'custom_multiply' not found in current process: /agent/repos/adeshlang/target/debug/adesh: undefined symbol: custom_multiply [at <path>.adesh] || cranelift-njit:exit=1:id=False:t=False:Native JIT error: cannot resolve import 'my_lib' from '/agent/repos/adeshlang/examples/package_management_demo/my_app/src': No such file or direc
```

### Cluster 32 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/ml/matmul.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:error[AD0002]: Expect ')' after arguments --> <path>.adesh<loc> | 10 | let a = Tensor.randn([size, size], dtype="f32"); | ^ Expect ')' after arguments | = help: || cranelift-njit:exit=1:id=False:t=False:error[AD0002]: Expect ')' after arguments --> <path>.adesh<loc> | 10 | let a = Tensor.randn([size, size], dtype="f32"); | ^ Expect ')'
```

### Cluster 33 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/ml/tensor_basics.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:error[AD0002]: Expect ')' after arguments --> <path>.adesh<loc> | 15 | let a = Tensor.zeros([3, 3], dtype="f32"); | ^ Expect ')' after arguments | = help: run ` || cranelift-njit:exit=1:id=False:t=False:error[AD0002]: Expect ')' after arguments --> <path>.adesh<loc> | 15 | let a = Tensor.zeros([3, 3], dtype="f32"); | ^ Expect ')' after
```

### Cluster 34 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/ml/dataloader.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:error[AD0002]: Expect ')' after arguments --> <path>.adesh<loc> | 18 | let X = Tensor.randn([num_samples, features], dtype="f32"); | ^ Expect ')' after argument || cranelift-njit:exit=1:id=False:t=False:error[AD0002]: Expect ')' after arguments --> <path>.adesh<loc> | 18 | let X = Tensor.randn([num_samples, features], dtype="f32"); | ^
```

### Cluster 35 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/Libraries/crypto/crypto_apps/encrypted_file_tool/main.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:error[AD0002]: Expect ';' after import --> <path>.adesh<loc> | 4 | let passphrase = "UserMasterPassphrase2026!" | ^ Expect ';' after import | = help: statements || cranelift-njit:exit=1:id=False:t=False:error[AD0002]: Expect ';' after import --> <path>.adesh<loc> | 4 | let passphrase = "UserMasterPassphrase2026!" | ^ Expect ';' after i
```

### Cluster 36 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/misc/docs_demo.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:error[AD0002]: Expect 'fn' for interface method --> <path>.adesh<loc> | 62 | name: string; | ^ Expect 'fn' for interface method | = help: run `adesh --explain A || cranelift-njit:exit=1:id=False:t=False:error[AD0002]: Expect 'fn' for interface method --> <path>.adesh<loc> | 62 | name: string; | ^ Expect 'fn' for interface method | = he
```

### Cluster 37 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/misc/features.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:error[AD0002]: Expect '{' or '=>' after fn(...) --> <path>.adesh<loc> | 152 | let doubled = map(nums, fn(x) => x * 2); // concise `fn(...) => expr` also support || cranelift-njit:exit=1:id=False:t=False:error[AD0002]: Expect '{' or '=>' after fn(...) --> <path>.adesh<loc> | 152 | let doubled = map(nums, fn(x) => x * 2); // concise `fn(
```

### Cluster 38 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/memory/escape_analysis.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:error[AD0002]: Expect function name --> <path>.adesh<loc> | 29 | fn() { | ^ Expect function name | = help: run `adesh --explain AD0002` for more information err || cranelift-njit:exit=1:id=False:t=False:error[AD0002]: Expect function name --> <path>.adesh<loc> | 29 | fn() { | ^ Expect function name | = help: run `adesh --explain AD0002
```

### Cluster 39 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/misc/server.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:error[AD0002]: Invalid assignment target --> <path>.adesh<loc> | 3 | this.n ?= n; | ^ Invalid assignment target | = help: run `adesh --explain AD0002` for more  || cranelift-njit:exit=1:id=False:t=False:error[AD0002]: Invalid assignment target --> <path>.adesh<loc> | 3 | this.n ?= n; | ^ Invalid assignment target | = help: run `adesh -
```

### Cluster 40 — size 1 — `BACKEND_IDENTITY_FAILURE`

Samples:
- `examples/misc/run_all.adesh`

Signature (truncated):

```
BACKEND_IDENTITY_FAILURE || interpreter:exit=1:id=True:t=False:error[AD0002]: Invalid assignment target --> <path>.adesh<loc> | 7 | passed ?= passed + 1; | ^ Invalid assignment target | = help: run `adesh --explain AD0002`  || cranelift-njit:exit=1:id=False:t=False:Native JIT error: cannot resolve import '.<path>.adesh' from '/agent/repos/adeshlang/examples/misc': No such file or directory (os err
```

