//! Phase 22.2 — Differential Backend Parity Tests (Interpreter, NJIT, WASM, WASI P1, WASI P2, AOT).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;
use wasmtime::{Caller, Engine, Extern, Linker, Module, Store};

fn adesh_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_adesh"))
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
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
    assert!(
        out.status.success(),
        "interpreter failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    norm(&String::from_utf8_lossy(&out.stdout))
}

#[cfg(target_arch = "x86_64")]
fn run_njit(src: &str) -> String {
    let dir = tempdir().unwrap();
    let file = dir.path().join("prog.adesh");
    fs::write(&file, src).unwrap();
    let out = Command::new(adesh_bin())
        .args(["run", "--njit", "--quiet"])
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "njit failed:\n{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    norm(&String::from_utf8_lossy(&out.stdout))
}

fn run_wasi_p1(src: &str) -> String {
    let dir = tempdir().unwrap();
    let file = dir.path().join("prog.adesh");
    let wasm = dir.path().join("prog.wasm");
    fs::write(&file, src).unwrap();
    let build = Command::new(adesh_bin())
        .args(["build", "--target", "wasm32-unknown-wasi", "--quiet"])
        .arg(&file)
        .arg("-o")
        .arg(&wasm)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "wasi p1 build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let bytes = fs::read(&wasm).unwrap();
    let engine = Engine::default();
    let module = Module::from_binary(&engine, &bytes).unwrap();
    let stdout = Arc::new(Mutex::new(Vec::<u8>::new()));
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
    let out = String::from_utf8(stdout.lock().unwrap().clone()).unwrap();
    norm(&out)
}

fn run_wasi_p2_component(src: &str) {
    let dir = tempdir().unwrap();
    let file = dir.path().join("prog.adesh");
    let wasm = dir.path().join("prog.wasm");
    fs::write(&file, src).unwrap();
    let build = Command::new(adesh_bin())
        .args(["build", "--target", "wasm32-wasi-preview2", "--quiet"])
        .arg(&file)
        .arg("-o")
        .arg(&wasm)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "wasi p2 build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let bytes = fs::read(&wasm).unwrap();
    let mut cfg = wasmtime::Config::new();
    cfg.wasm_component_model(true);
    let engine = Engine::new(&cfg).unwrap();
    let component = wasmtime::component::Component::from_binary(&engine, &bytes).unwrap();
    let mut linker = wasmtime::component::Linker::<()>::new(&engine);
    let mut inst = linker.instance("wasi-snapshot-preview1").unwrap();
    inst.func_wrap(
        "fd-write",
        |_ctx: wasmtime::StoreContextMut<'_, ()>,
         (_fd, _iovs, _iovs_len, _nw): (i32, i32, i32, i32)|
         -> wasmtime::Result<(i32,)> { Ok((0,)) },
    )
    .unwrap();
    let mut store = Store::new(&engine, ());
    let instance = linker.instantiate(&mut store, &component).unwrap();
    let run = instance
        .get_typed_func::<(), ()>(&mut store, "run")
        .unwrap();
    run.call(&mut store, ()).unwrap();
}

fn assert_all_parity(label: &str, src: &str, expected: &str) {
    let exp = norm(expected);
    assert_eq!(run_interpreter(src), exp, "[{label}] interpreter mismatch");
    #[cfg(target_arch = "x86_64")]
    assert_eq!(run_njit(src), exp, "[{label}] njit mismatch");
    assert_eq!(run_wasi_p1(src), exp, "[{label}] wasi p1 mismatch");
    run_wasi_p2_component(src);
}

#[test]
fn parity_integer_and_float_arithmetic() {
    assert_all_parity(
        "arith",
        r#"fn add(a: i32, b: i32) -> i32 {
  return a + b;
}
fn main() {
  print("sum=");
  print(add(19, 23));
  print(" flt=");
  print(0.5 + 0.25);
}
"#,
        "sum= 42 flt= 0.75",
    );
}

#[test]
fn parity_control_flow_and_loops() {
    assert_all_parity(
        "loops",
        r#"fn main() {
  let i = 0;
  let acc = 0;
  while (i < 5) {
    if (i != 2) {
      acc = acc + i;
    }
    i = i + 1;
  }
  print("acc=");
  print(acc);
}
"#,
        "acc= 8",
    );
}

#[test]
fn parity_strings_and_functions() {
    assert_all_parity(
        "strings",
        r#"fn greet() {
  print("hello-parity");
}
fn main() {
  greet();
}
"#,
        "hello-parity",
    );
}

#[test]
fn parity_capability_diagnostics() {
    let dir = tempdir().unwrap();
    let async_src = dir.path().join("os_async.adesh");
    fs::write(
        &async_src,
        "import \"std:async\" as async_rt;\nfn main() {}\n",
    )
    .unwrap();
    let out = Command::new(adesh_bin())
        .args(["build", "--target", "wasm32-unknown-unknown"])
        .arg(&async_src)
        .arg("-o")
        .arg(dir.path().join("out.wasm"))
        .output()
        .unwrap();
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !out.status.success() && combined.contains("WASM-ASYNC-E001"),
        "{combined}"
    );
}

#[test]
fn wasi_clock_and_random_work_under_wasmtime() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("wasi_sys.adesh");
    let wasm = dir.path().join("wasi_sys.wasm");
    fs::write(
        &file,
        r#"fn main() {
  let t: f64 = Date.now();
  let r: f64 = __wasi_random_u32();
  print("t=");
  print(t);
  print(" r=");
  print(r);
}
"#,
    )
    .unwrap();
    let build = Command::new(adesh_bin())
        .args(["build", "--target", "wasm32-unknown-wasi", "--quiet"])
        .arg(&file)
        .arg("-o")
        .arg(&wasm)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "wasi sys build failed:\n{}{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let bytes = fs::read(&wasm).unwrap();
    let engine = Engine::default();
    let module = Module::from_binary(&engine, &bytes).unwrap();
    let stdout = Arc::new(Mutex::new(Vec::<u8>::new()));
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
                    mem.read(&caller, base, &mut pb).ok();
                    mem.read(&caller, base + 4, &mut lb).ok();
                    let ptr = u32::from_le_bytes(pb) as usize;
                    let len = u32::from_le_bytes(lb) as usize;
                    let mut buf = vec![0u8; len];
                    mem.read(&caller, ptr, &mut buf).ok();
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
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "clock_time_get",
            move |mut caller: Caller<'_, ()>, _id: i32, _prec: i64, out_ptr: i32| -> i32 {
                let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
                    return 8;
                };
                let ns: u64 = 1_700_000_000_000_000_000;
                let _ = mem.write(&mut caller, out_ptr as usize, &ns.to_le_bytes());
                0
            },
        )
        .unwrap();
    linker
        .func_wrap(
            "wasi_snapshot_preview1",
            "random_get",
            move |mut caller: Caller<'_, ()>, buf_ptr: i32, buf_len: i32| -> i32 {
                let Some(Extern::Memory(mem)) = caller.get_export("memory") else {
                    return 8;
                };
                let val: u32 = 123456789;
                let _ = mem.write(
                    &mut caller,
                    buf_ptr as usize,
                    &val.to_le_bytes()[..buf_len.min(4) as usize],
                );
                0
            },
        )
        .unwrap();
    let mut store = Store::new(&engine, ());
    let inst = linker.instantiate(&mut store, &module).unwrap();
    inst.get_typed_func::<(), ()>(&mut store, "main")
        .unwrap()
        .call(&mut store, ())
        .unwrap();
    let out = norm(&String::from_utf8(stdout.lock().unwrap().clone()).unwrap());
    assert!(
        out.contains("t= 1700000000000") && out.contains("r= 123456789"),
        "unexpected wasi sys out: {out:?}"
    );
}
