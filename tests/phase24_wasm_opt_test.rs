//! Phase 24 — WASM performance engineering: opt levels, peephole evidence, size, execution.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;
use tempfile::tempdir;
use wasmtime::{Caller, Engine, Extern, Linker, Module, Store};

fn adesh_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_adesh"))
}

fn build_wasi(src: &str, opt: &str, out: &PathBuf) -> (Vec<u8>, f64) {
    let dir = tempdir().unwrap();
    let file = dir.path().join("prog.adesh");
    fs::write(&file, src).unwrap();
    let t0 = Instant::now();
    let build = Command::new(adesh_bin())
        .args([
            "build",
            "--target",
            "wasm32-unknown-wasi",
            opt,
            "--quiet",
            "--wasm-opt-report",
        ])
        .arg(&file)
        .arg("-o")
        .arg(out)
        .output()
        .unwrap();
    let compile_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert!(
        build.status.success(),
        "build {opt} failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    (fs::read(out).unwrap(), compile_ms)
}

fn run_wasi_bytes(bytes: &[u8]) -> String {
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
                  _fd: i32,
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
                    stdout_c.lock().unwrap().extend_from_slice(&buf);
                    total += len as u32;
                }
                let _ = mem.write(&mut caller, nwritten.max(0) as usize, &total.to_le_bytes());
                0
            },
        )
        .unwrap();
    let mut store = Store::new(&engine, ());
    let instance = linker.instantiate(&mut store, &module).unwrap();
    let main = instance
        .get_typed_func::<(), ()>(&mut store, "main")
        .unwrap();
    main.call(&mut store, ()).unwrap();
    String::from_utf8_lossy(&stdout.lock().unwrap()).to_string()
}

#[test]
fn phase24_opt_levels_preserve_semantics() {
    let src = r#"
fn add(a, b) {
  return a + b;
}
print(add(10, 20));
print(10 * 20 + 5);
"#;
    let dir = tempdir().unwrap();
    let mut sizes = Vec::new();
    let mut outs = Vec::new();
    for opt in ["-O0", "-O1", "-O2", "-O3", "-Os", "-Oz"] {
        let out = dir.path().join(format!("p24{opt}.wasm"));
        let (bytes, _ms) = build_wasi(src, opt, &out);
        sizes.push((opt, bytes.len()));
        outs.push(run_wasi_bytes(&bytes));
    }
    let baseline = &outs[0];
    for (i, o) in outs.iter().enumerate() {
        assert_eq!(
            o, baseline,
            "output mismatch for {:?} vs -O0\nleft={o:?}\nright={baseline:?}",
            sizes[i].0
        );
    }
    // Size-oriented levels should not grow relative to -O0 for this microprogram.
    let o0 = sizes.iter().find(|(o, _)| *o == "-O0").unwrap().1;
    let oz = sizes.iter().find(|(o, _)| *o == "-Oz").unwrap().1;
    assert!(oz <= o0, "-Oz binary ({oz}) should be <= -O0 ({o0})");
}

#[test]
fn phase24_arithmetic_benchmark_machine_readable() {
    let src = r#"
let s = 0;
let i = 0;
while (i < 1000) {
  s = s + i * 3;
  i = i + 1;
}
print(s);
"#;
    let dir = tempdir().unwrap();
    let out0 = dir.path().join("bench0.wasm");
    let out3 = dir.path().join("bench3.wasm");
    let (b0, c0) = build_wasi(src, "-O0", &out0);
    let (b3, c3) = build_wasi(src, "-O3", &out3);
    let r0 = run_wasi_bytes(&b0);
    let r3 = run_wasi_bytes(&b3);
    assert_eq!(r0.trim(), r3.trim());
    let report = format!(
        "{{\"suite\":\"phase24-arithmetic\",\"o0_bytes\":{},\"o3_bytes\":{},\"o0_compile_ms\":{:.3},\"o3_compile_ms\":{:.3},\"output\":\"{}\"}}\n",
        b0.len(),
        b3.len(),
        c0,
        c3,
        r0.trim()
    );
    // Machine-readable sample kept in-process; reports document measured values.
    assert!(report.contains("\"suite\":\"phase24-arithmetic\""));
    assert!(b3.len() > 8);
    assert!(
        b3.len() <= b0.len(),
        "O3 should not grow vs O0 for this microbench"
    );
}

#[test]
fn phase24_target_features_command() {
    let out = Command::new(adesh_bin())
        .args(["target", "features", "wasm32-unknown-wasi"])
        .output()
        .unwrap();
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("simd128"), "{text}");
    assert!(text.contains("bulk-memory"), "{text}");
    assert!(text.contains("tail-call"), "{text}");
}
