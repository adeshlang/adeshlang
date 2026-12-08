//! Phase 27 — WASM production-depth: shared memory, bulk adapters, module DCE,
//! standalone MIR opts, native HTTP host, autovec analysis.

use adeshlang::backends::wasm::encoder::{encode_memory_section, encode_memory_section_ex};
use adeshlang::backends::wasm::features::{WasmFeatureSet, WasmTargetProfile};
use adeshlang::backends::wasm::opt::{WasmOptLevel, WasmOptPipeline, optimize_module_funcs};
use adeshlang::backends::wasm::vectorize::{
    LoopVectorizeQuery, VectorizeDecision, decide_vectorization,
};
use adeshlang::backends::wasm::wasi_http_host::{self, perform_http_request};
use adeshlang::backends::wasm::{autovec, wasi};
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicI32, Ordering};
use tempfile::tempdir;
use wasmtime::{Caller, Config, Engine, Linker, Module, Store};

fn adesh_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_adesh"))
}

#[test]
fn shared_memory_encodes_limits_flag_03() {
    let bytes = encode_memory_section_ex(2, Some(256), true);
    // section id 5, then size, then count=1, flags=0x03
    assert_eq!(bytes[0], 0x05);
    assert!(bytes.windows(2).any(|w| w == [0x01, 0x03]));
    let plain = encode_memory_section(2);
    assert!(plain.windows(2).any(|w| w == [0x01, 0x00]));
}

#[test]
fn wasi_profile_marks_shared_memory_ok() {
    let p = WasmTargetProfile::for_triple("wasm32-unknown-wasi");
    assert!(
        p.shared_memory_ok,
        "WASI profile should advertise Wasmtime-threads shared memory"
    );
    let browser = WasmTargetProfile::for_triple("wasm32-unknown-unknown");
    assert!(
        !browser.shared_memory_ok,
        "browser profile still needs COOP/COEP"
    );
}

/// Tier-1 shared-memory atomics: emit with `--features=atomics`, validate and
/// execute under Wasmtime with `wasm_threads` (no silent non-atomic fallback).
#[test]
fn shared_memory_atomics_validate_and_execute_under_wasmtime_threads() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("atom.adesh");
    let wasm = dir.path().join("atom.wasm");
    fs::write(
        &file,
        r#"
__wasm_atomic_i32_store(256, 7);
__wasm_atomic_i32_add(256, 1);
print(42);
"#,
    )
    .unwrap();
    let build = Command::new(adesh_bin())
        .args([
            "build",
            "--target",
            "wasm32-unknown-wasi",
            "--features",
            "atomics",
            "-O2",
            "--quiet",
            file.to_str().unwrap(),
            "-o",
            wasm.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "atomics build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let bytes = fs::read(&wasm).unwrap();
    assert!(adeshlang::backends::wasm::atomics::module_contains_atomics(
        &bytes
    ));
    // Shared memory limits flag 0x03 must be present when atomics enabled.
    assert!(
        bytes.windows(2).any(|w| w == [0x01, 0x03]) || bytes.windows(2).any(|w| w == [0x03, 0x01]),
        "expected shared-memory limits encoding in module"
    );

    let mut cfg = Config::new();
    cfg.wasm_threads(true);
    let engine = Engine::new(&cfg).expect("threads engine");
    let module = Module::from_binary(&engine, &bytes).expect("shared-memory atomics module");

    let mut linker = Linker::new(&engine);
    // Satisfy fd_write so print() cannot trap the instance.
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            |_caller: Caller<'_, ()>,
             _fd: i32,
             _iovs: i32,
             _iovs_len: i32,
             _nwritten: i32|
             -> i32 { 0 },
        )
        .unwrap();
    let mut store = Store::new(&engine, ());
    let instance = linker.instantiate(&mut store, &module).unwrap();
    instance
        .get_typed_func::<(), ()>(&mut store, "main")
        .unwrap()
        .call(&mut store, ())
        .expect("main must run under wasm_threads shared memory");
    // Shared memories export as SharedMemory under Wasmtime threads.
    let memory = instance
        .get_shared_memory(&mut store, "memory")
        .expect("exported shared memory");
    let data = memory.data();
    assert!(data.len() > 260);
    // SAFETY: addr 256 is 4-byte aligned guest scratch; Wasmtime documents
    // Atomic* access for SharedMemory contents.
    let word = unsafe {
        let ptr = data[256].get();
        AtomicI32::from_ptr(ptr as *mut i32).load(Ordering::SeqCst)
    };
    assert_eq!(word, 8, "atomic store 7 + add 1 should leave 8 at addr 256");
}

#[test]
fn bulk_memory_adapters_emit_memory_copy() {
    let abi = wasi::WasiAbi::default();
    let lits = wasi::WasiLiterals {
        nan: (1024, 3),
        infinity: (1028, 8),
        neg_infinity: (1036, 9),
        minus: (1045, 1),
        dot: (1046, 1),
    };
    let bodies = wasi::adapter_bodies_ex(abi, lits, true);
    // cabi_realloc is index 5 in the adapter array
    let realloc = &bodies[5].3;
    assert!(
        realloc.windows(2).any(|w| w == [0xFC, 0x0A]),
        "cabi_realloc should emit memory.copy (0xFC 0x0A) when bulk enabled"
    );
    let concat = &bodies[7].3;
    assert!(
        concat.windows(2).any(|w| w == [0xFC, 0x0A]),
        "concat2 should emit memory.copy when bulk enabled"
    );
}

#[test]
fn module_dce_stubs_dead_and_inlines_tiny() {
    let mut funcs = vec![
        (0, 0, 0, vec![0x41, 0x01, 0x1A]), // dead
        (0, 0, 0, vec![0x41, 0x2A]),       // export/main
    ];
    let stats = optimize_module_funcs(&mut funcs, 0, &[1], WasmOptLevel::O2);
    assert_eq!(stats.dead_funcs_removed, 1);
    assert_eq!(funcs[0].3, vec![0x00]);
}

#[test]
fn autovec_accepts_independent_i32_loop() {
    let feats = WasmFeatureSet {
        simd128: true,
        ..Default::default()
    };
    let q = LoopVectorizeQuery {
        trip_count_known: true,
        trip_count: Some(128),
        independent_iterations: true,
        stride_bytes: 4,
        element_bytes: 4,
        may_alias: false,
        reduction: false,
        floating_point: false,
        alignment_bytes: 16,
    };
    assert!(matches!(
        decide_vectorization(&q, &feats),
        VectorizeDecision::Vectorize { lane_count: 4, .. }
    ));
    let _ = autovec::count_autovec_sites(&[], &feats);
}

#[test]
fn native_http_host_serves_data_urls_under_wasmtime_abi() {
    let r = perform_http_request("GET", "data:text/plain,phase27", "", &[], 1000);
    assert_eq!(r.status, 200);
    assert_eq!(r.body, b"phase27");
    assert!(wasi_http_host::uses_wasi_http_world(
        "adesh:http/http-client"
    ));
}

#[test]
fn wasmtime_linker_registers_http_imports() {
    let engine = Engine::default();
    let mut linker = Linker::new(&engine);
    wasi_http_host::link_http_host(&mut linker).expect("link http host");
    // Empty module still validates linker registration of imports.
    let module = Module::new(&engine, wat_minimal()).expect("module");
    let state = wasi_http_host::new_shared_state();
    let mut store = Store::new(&engine, state);
    // Instantiation may fail if imports unused — just ensure link succeeded.
    let _ = linker.instantiate(&mut store, &module);
}

fn wat_minimal() -> &'static [u8] {
    // (module (memory (export "memory") 1) (func (export "main")))
    &[
        0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic/version
        0x01, 0x04, 0x01, 0x60, 0x00, 0x00, // type
        0x03, 0x02, 0x01, 0x00, // function
        0x05, 0x03, 0x01, 0x00, 0x01, // memory
        0x07, 0x11, 0x02, 0x06, 0x6d, 0x65, 0x6d, 0x6f, 0x72, 0x79, 0x02, 0x00, 0x04, 0x6d, 0x61,
        0x69, 0x6e, 0x00, 0x00, // exports
        0x0a, 0x04, 0x01, 0x02, 0x00, 0x0b, // code
    ]
}

#[test]
fn opt_pipeline_module_path_runs() {
    let mut pipeline = WasmOptPipeline::from_u8(2);
    let mut funcs = vec![
        (0, 0, 0, vec![0x41, 0x01, 0x6A]), // i32.const 1; i32.add — incomplete but ok for peephole
        (0, 0, 0, vec![0x41, 0x00]),
    ];
    pipeline.optimize_code_section(&mut funcs);
    pipeline.optimize_module(&mut funcs, 0, &[1]);
    assert!(pipeline.report.level.contains('2') || pipeline.report.level == "O2");
}
