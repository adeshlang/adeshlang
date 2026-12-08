//! Phase 25 — SIMD128 / bulk-memory / atomics / tail-call codegen verification.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tempfile::tempdir;
use wasmtime::{Config, Engine, Module};

fn adesh_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_adesh"))
}

fn build_with_features(src: &str, features: &str, opt: &str) -> Vec<u8> {
    let dir = tempdir().unwrap();
    let file = dir.path().join("prog.adesh");
    let wasm = dir.path().join("prog.wasm");
    fs::write(&file, src).unwrap();
    let mut args = vec![
        "build".into(),
        "--target".into(),
        "wasm32-unknown-wasi".into(),
        opt.into(),
        "--quiet".into(),
    ];
    if !features.is_empty() {
        args.push("--features".into());
        args.push(features.into());
    }
    args.push(file.display().to_string());
    args.push("-o".into());
    args.push(wasm.display().to_string());
    let build = Command::new(adesh_bin()).args(&args).output().unwrap();
    assert!(
        build.status.success(),
        "build failed features={features}:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    fs::read(&wasm).unwrap()
}

#[test]
fn phase25_simd_builtin_emits_fd_prefix() {
    // Pointers into linear memory scratch (below string data / WASI scratch).
    let src = r#"
__wasm_simd_i32x4_add(256, 272, 288);
print(1);
"#;
    let bytes = build_with_features(src, "simd128", "-O2");
    assert!(
        adeshlang::backends::wasm::simd::module_contains_simd(&bytes),
        "expected 0xFD SIMD opcodes in module"
    );
    let mut cfg = Config::new();
    cfg.wasm_simd(true);
    let engine = Engine::new(&cfg).unwrap();
    Module::from_binary(&engine, &bytes).expect("simd module must validate under Wasmtime");
}

#[test]
fn phase25_simd_requires_feature_flag() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("prog.adesh");
    let wasm = dir.path().join("prog.wasm");
    fs::write(&file, "__wasm_simd_i32x4_add(256, 272, 288);\n").unwrap();
    let build = Command::new(adesh_bin())
        .args([
            "build",
            "--target",
            "wasm32-unknown-wasi",
            "--quiet",
            file.to_str().unwrap(),
            "-o",
            wasm.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !build.status.success(),
        "SIMD without --features=simd128 must fail"
    );
    let err = format!(
        "{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    assert!(err.contains("WASM-SIMD-E001"), "{err}");
}

#[test]
fn phase25_bulk_memory_emits_memory_copy() {
    let src = r#"
__wasm_memory_copy(300, 400, 16);
print(2);
"#;
    let bytes = build_with_features(src, "bulk-memory", "-O2");
    assert!(adeshlang::backends::wasm::bulk_memory::module_contains_bulk_memory(&bytes));
    let mut cfg = Config::new();
    cfg.wasm_bulk_memory(true);
    let engine = Engine::new(&cfg).unwrap();
    Module::from_binary(&engine, &bytes).expect("bulk-memory module must validate");
}

#[test]
fn phase25_tail_call_emits_return_call() {
    let src = r#"
fn fib(n, a, b) {
  if (n == 0) {
    return a;
  }
  return fib(n - 1, b, a + b);
}
print(fib(10, 0, 1));
"#;
    let bytes = build_with_features(src, "tail-call", "-O2");
    assert!(
        adeshlang::backends::wasm::tail_call::module_contains_tail_call(&bytes),
        "expected return_call opcode 0x12"
    );
}

#[test]
fn phase25_atomics_refuse_without_feature() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("prog.adesh");
    let wasm = dir.path().join("prog.wasm");
    fs::write(&file, "__wasm_atomic_i32_add(256, 1);\n").unwrap();
    let build = Command::new(adesh_bin())
        .args([
            "build",
            "--target",
            "wasm32-unknown-wasi",
            "--quiet",
            file.to_str().unwrap(),
            "-o",
            wasm.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!build.status.success());
    let err = format!(
        "{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    assert!(err.contains("WASM-ATOMIC-E001"), "{err}");
}

#[test]
fn phase25_atomics_emit_when_enabled() {
    let src = r#"
__wasm_atomic_i32_store(256, 7);
print(__wasm_atomic_i32_add(256, 1));
"#;
    let bytes = build_with_features(src, "atomics", "-O2");
    assert!(adeshlang::backends::wasm::atomics::module_contains_atomics(
        &bytes
    ));
}

#[test]
fn phase25_vectorize_decision_fail_closed() {
    use adeshlang::backends::wasm::features::WasmFeatureSet;
    use adeshlang::backends::wasm::vectorize::{LoopVectorizeQuery, decide_vectorization};
    let q = LoopVectorizeQuery {
        trip_count_known: true,
        trip_count: Some(64),
        independent_iterations: true,
        stride_bytes: 4,
        element_bytes: 4,
        may_alias: true,
        reduction: false,
        floating_point: false,
        alignment_bytes: 16,
    };
    let feats = WasmFeatureSet {
        simd128: true,
        ..Default::default()
    };
    assert!(matches!(
        decide_vectorization(&q, &feats),
        adeshlang::backends::wasm::vectorize::VectorizeDecision::Scalar { .. }
    ));
}
