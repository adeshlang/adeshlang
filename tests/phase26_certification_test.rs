//! Phase 26 — production certification smoke: validate, differential, reproducibility.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use tempfile::tempdir;
use wasmtime::{Caller, Engine, Extern, Linker, Module, Store};

fn adesh_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_adesh"))
}

fn build_wasi(src: &str, out: &PathBuf, extra: &[&str]) -> Vec<u8> {
    let dir = tempdir().unwrap();
    let file = dir.path().join("prog.adesh");
    fs::write(&file, src).unwrap();
    let mut cmd = Command::new(adesh_bin());
    cmd.args(["build", "--target", "wasm32-unknown-wasi", "-O2", "--quiet"])
        .args(extra)
        .arg(&file)
        .arg("-o")
        .arg(out);
    let build = cmd.output().unwrap();
    assert!(
        build.status.success(),
        "build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    fs::read(out).unwrap()
}

fn run_wasi(bytes: &[u8]) -> String {
    let engine = Engine::default();
    let module = Module::from_binary(&engine, bytes).unwrap();
    let stdout = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let stdout_c = stdout.clone();
    let mut linker = Linker::new(&engine);
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "fd_write",
            move |mut caller: Caller<'_, ()>,
                  fd: i32,
                  iovs: i32,
                  iovs_len: i32,
                  nwritten: i32|
                  -> i32 {
                let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
                    return 8;
                };
                let mut total = 0u32;
                for i in 0..iovs_len.max(0) as usize {
                    let base = iovs.max(0) as usize + i * 8;
                    let mut pb = [0u8; 4];
                    let mut lb = [0u8; 4];
                    if mem.read(&caller, base, &mut pb).is_err()
                        || mem.read(&caller, base + 4, &mut lb).is_err()
                    {
                        return 8;
                    }
                    let ptr = u32::from_le_bytes(pb) as usize;
                    let len = u32::from_le_bytes(lb) as usize;
                    let mut buf = vec![0u8; len];
                    if mem.read(&caller, ptr, &mut buf).is_err() {
                        return 8;
                    }
                    if fd == 1 || fd == 2 {
                        stdout_c.lock().unwrap().extend_from_slice(&buf);
                    }
                    total += len as u32;
                }
                let _ = mem.write(&mut caller, nwritten as usize, &total.to_le_bytes());
                0
            },
        )
        .unwrap();
    let mut store = Store::new(&engine, ());
    let inst = linker.instantiate(&mut store, &module).unwrap();
    let main = inst.get_typed_func::<(), ()>(&mut store, "main").unwrap();
    main.call(&mut store, ()).unwrap();
    String::from_utf8_lossy(&stdout.lock().unwrap())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn run_interpreter(src: &str) -> String {
    let dir = tempdir().unwrap();
    let file = dir.path().join("prog.adesh");
    fs::write(&file, src).unwrap();
    let out = Command::new(adesh_bin())
        .args(["run", "--interpreter", "--quiet"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn phase26_wasm_validate_cli() {
    let dir = tempdir().unwrap();
    let wasm = dir.path().join("v.wasm");
    let bytes = build_wasi("print(42);\n", &wasm, &[]);
    assert!(bytes.starts_with(b"\0asm"));
    let out = Command::new(adesh_bin())
        .args(["wasm", "validate", wasm.to_str().unwrap()])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    assert!(text.contains("PASS"), "{text}");
}

#[test]
fn phase26_wasm_inspect_cli() {
    let dir = tempdir().unwrap();
    let wasm = dir.path().join("i.wasm");
    let _ = build_wasi("print(1);\n", &wasm, &[]);
    let out = Command::new(adesh_bin())
        .args(["wasm", "inspect", wasm.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("version:"), "{text}");
    assert!(text.contains("sections:"), "{text}");
}

#[test]
fn phase26_differential_interpreter_vs_wasi() {
    let src = r#"
fn square(x) { return x * x; }
print(square(7));
print(1 + 2 * 3);
"#;
    let dir = tempdir().unwrap();
    let wasm = dir.path().join("d.wasm");
    let bytes = build_wasi(src, &wasm, &[]);
    let interp = run_interpreter(src);
    let wasi = run_wasi(&bytes);
    assert_eq!(
        interp, wasi,
        "differential mismatch interp={interp:?} wasi={wasi:?}"
    );
}

#[test]
fn phase26_reproducible_deterministic_build() {
    let src = "print(123);\n";
    let dir = tempdir().unwrap();
    let a = dir.path().join("a.wasm");
    let b = dir.path().join("b.wasm");
    let ba = build_wasi(src, &a, &["--deterministic"]);
    let bb = build_wasi(src, &b, &["--deterministic"]);
    assert_eq!(
        ba,
        bb,
        "deterministic builds must be byte-identical (len {} vs {})",
        ba.len(),
        bb.len()
    );
}

#[test]
fn phase26_security_malformed_feature_rejected() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("prog.adesh");
    let wasm = dir.path().join("prog.wasm");
    fs::write(&file, "print(1);\n").unwrap();
    let build = Command::new(adesh_bin())
        .args([
            "build",
            "--target",
            "wasm32-unknown-wasi",
            "--features",
            "not-a-real-feature",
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
    assert!(err.contains("WASM-FEATURE-E001"), "{err}");
}
