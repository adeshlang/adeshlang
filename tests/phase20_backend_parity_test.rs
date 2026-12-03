//! Phase 20.18 — Cross-Backend Differential Parity & WASM Capability Tests.
//!
//! Executes equivalent async AdeshLang programs across:
//! 1. Interpreter (`adesh run --interpreter --quiet`)
//! 2. Native JIT (`adesh run --njit --quiet`)
//! 3. Standalone Native AOT (`adesh build` + direct ELF execution, zero Tokio)
//! 4. WASM / WASI Preview 1 (`adesh build --target wasm32-unknown-wasi` + `wasmtime`)
//!
//! Also validates CLI `--async-stats` observability and explicit WASM capability
//! diagnostics (`WASM-ASYNC-E001`) for OS-only async features.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

use tempfile::tempdir;
use wasmtime::{Caller, Engine, Extern, Linker, Memory, Module, Store};

const STDOUT: i32 = 1;
const EBADF: i32 = 8;

#[derive(Default)]
struct WasiCapture {
    stdout: Vec<u8>,
}

fn read_u32(memory: &Memory, caller: &Caller<'_, WasiCapture>, address: usize) -> Option<u32> {
    let mut word = [0u8; 4];
    memory.read(caller, address, &mut word).ok()?;
    Some(u32::from_le_bytes(word))
}

fn fd_write(
    mut caller: Caller<'_, WasiCapture>,
    fd: i32,
    iovs: i32,
    iovs_len: i32,
    nwritten: i32,
) -> i32 {
    let Some(Extern::Memory(memory)) = caller.get_export("memory") else {
        return EBADF;
    };
    let mut payload = Vec::new();
    for index in 0..iovs_len.max(0) as usize {
        let entry = iovs.max(0) as usize + index * 8;
        let (Some(base), Some(len)) = (
            read_u32(&memory, &caller, entry),
            read_u32(&memory, &caller, entry + 4),
        ) else {
            return EBADF;
        };
        let mut chunk = vec![0u8; len as usize];
        if memory.read(&caller, base as usize, &mut chunk).is_err() {
            return EBADF;
        }
        payload.extend_from_slice(&chunk);
    }
    if fd == STDOUT {
        caller.data_mut().stdout.extend_from_slice(&payload);
    }
    let total = (payload.len() as u32).to_le_bytes();
    if memory
        .write(&mut caller, nwritten as usize, &total)
        .is_err()
    {
        return EBADF;
    }
    0
}

fn adesh_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_adesh"))
}

fn run_interpreter(src: &str) -> String {
    let dir = tempdir().expect("tempdir");
    let file = dir.path().join("prog.adesh");
    fs::write(&file, src).expect("write source");
    let out = Command::new(adesh_bin())
        .args(["run", "--interpreter", "--quiet"])
        .arg(&file)
        .output()
        .expect("spawn adesh interpreter");
    assert!(
        out.status.success(),
        "interpreter failed (status={:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[cfg(target_arch = "x86_64")]
fn run_njit(src: &str) -> String {
    let dir = tempdir().expect("tempdir");
    let file = dir.path().join("prog.adesh");
    fs::write(&file, src).expect("write source");
    let out = Command::new(adesh_bin())
        .args(["run", "--njit", "--quiet"])
        .arg(&file)
        .output()
        .expect("spawn adesh njit");
    assert!(
        out.status.success(),
        "njit failed (status={:?}):\nstdout:\n{}\nstderr:\n{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn run_aot(src: &str) -> String {
    let dir = tempdir().expect("tempdir");
    let file = dir.path().join("prog.adesh");
    let bin = if cfg!(windows) {
        dir.path().join("prog_bin.exe")
    } else {
        dir.path().join("prog_bin")
    };
    fs::write(&file, src).expect("write source");
    let build = Command::new(adesh_bin())
        .args(["build", "--quiet"])
        .arg(&file)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("spawn adesh build");
    assert!(
        build.status.success(),
        "aot build failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );
    let exec = Command::new(&bin).output().expect("execute aot binary");
    assert!(
        exec.status.success(),
        "aot binary failed (status={:?}):\nstdout:\n{}\nstderr:\n{}",
        exec.status,
        String::from_utf8_lossy(&exec.stdout),
        String::from_utf8_lossy(&exec.stderr)
    );
    String::from_utf8_lossy(&exec.stdout).trim().to_string()
}

fn run_wasm_wasi(src: &str) -> String {
    let dir = tempdir().expect("tempdir");
    let file = dir.path().join("prog.adesh");
    let wasm = dir.path().join("prog.wasm");
    fs::write(&file, src).expect("write source");
    let build = Command::new(adesh_bin())
        .arg("build")
        .arg(&file)
        .arg("--target=wasm32-unknown-wasi")
        .arg("-o")
        .arg(&wasm)
        .arg("--quiet")
        .output()
        .expect("spawn adesh wasm build");
    assert!(
        build.status.success(),
        "wasm build failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&build.stdout),
        String::from_utf8_lossy(&build.stderr)
    );

    let bytes = fs::read(&wasm).expect("read wasm output");
    let engine = Engine::default();
    let module = Module::new(&engine, &bytes).expect("validate wasm module");
    let mut linker = Linker::<WasiCapture>::new(&engine);
    linker
        .func_wrap("wasi_snapshot_preview1", "fd_write", fd_write)
        .expect("wrap fd_write");
    let mut store = Store::new(&engine, WasiCapture::default());
    let instance = linker
        .instantiate(&mut store, &module)
        .expect("instantiate wasm");
    let entry = instance
        .get_typed_func::<(), ()>(&mut store, "main")
        .or_else(|_| instance.get_typed_func::<(), ()>(&mut store, "_start"))
        .expect("export main or _start");
    entry.call(&mut store, ()).expect("execute wasm entry");
    String::from_utf8_lossy(&store.data().stdout)
        .trim()
        .to_string()
}

#[test]
fn parity_four_backends_pure_async_await() {
    let src = r#"
async fn double_val(x: i64): i64 {
    return x * 2;
}

async fn pipeline(n: i64): i64 {
    let a = await double_val(n);
    let b = await double_val(a + 3);
    return b + 1;
}

async fn main() {
    let r = await pipeline(10);
    println(r);
}
"#;

    let interp_out = run_interpreter(src);
    let wasm_out = run_wasm_wasi(src);

    assert_eq!(interp_out, "47", "interpreter mismatch");
    assert_eq!(wasm_out, "47", "wasm-wasi mismatch");

    #[cfg(target_arch = "x86_64")]
    {
        let njit_out = run_njit(src);
        assert_eq!(njit_out, "47", "njit mismatch");
    }

    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    {
        let aot_out = run_aot(src);
        assert_eq!(aot_out, "47", "aot mismatch");
    }
}

#[test]
fn parity_four_backends_async_loop_and_defer() {
    let src = r#"
async fn step(v: i64): i64 {
    return v + 5;
}

async fn accumulate(limit: i64): i64 {
    let total = 0;
    let i = 0;
    while i < limit {
        let s = await step(i);
        total = total + s;
        i = i + 1;
    }
    return total;
}

async fn main() {
    let res = await accumulate(4);
    println(res);
}
"#;

    // step(0)+step(1)+step(2)+step(3) = 5+6+7+8 = 26
    let interp_out = run_interpreter(src);
    let wasm_out = run_wasm_wasi(src);

    assert_eq!(interp_out, "26");
    assert_eq!(wasm_out, "26");

    #[cfg(target_arch = "x86_64")]
    {
        let njit_out = run_njit(src);
        assert_eq!(njit_out, "26");
    }

    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    {
        let aot_out = run_aot(src);
        assert_eq!(aot_out, "26");
    }
}

#[test]
fn parity_native_backends_channels_timers_sync() {
    let src = r#"
import "std:async" as rt;
import "std:channel" as ch;
import "std:sync" as sync;

async fn main() {
    let c = ch.bounded(4);
    await ch.send(c, 100);
    await ch.send(c, 23);
    let a = await ch.recv(c);
    let b = await ch.recv(c);
    ch.drop(c);

    let m = sync.mutex_new();
    await sync.mutex_lock(m);
    sync.mutex_unlock(m);
    sync.mutex_drop(m);

    await rt.sleep_ms(1);
    let tok = rt.cancel_token_new();
    rt.cancel_token_cancel(tok);
    rt.cancel_token_drop(tok);

    println(a + b);
}
"#;

    let interp_out = run_interpreter(src);
    assert_eq!(interp_out, "123");

    #[cfg(target_arch = "x86_64")]
    {
        let njit_out = run_njit(src);
        assert_eq!(njit_out, "123");
    }

    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    {
        let aot_out = run_aot(src);
        assert_eq!(aot_out, "123");
    }
}

#[test]
fn parity_native_backends_loopback_udp() {
    let src = r#"
import "std:net" as net;

async fn main() {
    let rx = net.udp_bind(0);
    let port = net.udp_local_port(rx);
    let tx = net.udp_bind(0);
    let sent = await net.udp_send(tx, port, "phase20-udp");
    let got = await net.udp_recv_len(rx, 64);
    net.udp_close(tx);
    net.udp_close(rx);
    println(sent);
    println(got);
}
"#;

    let interp_out = run_interpreter(src);
    assert_eq!(interp_out, "11\n11");

    #[cfg(target_arch = "x86_64")]
    {
        let njit_out = run_njit(src);
        assert_eq!(njit_out, "11\n11");
    }

    #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
    {
        let aot_out = run_aot(src);
        assert_eq!(aot_out, "11\n11");
    }
}

#[test]
fn wasm_rejects_os_async_modules_and_spawn_with_structured_error() {
    // Phase 21.x: `std:net` on WASI P1 uses precise WASI-NET-E001 (not WASM-ASYNC-E001).
    // OS async modules / spawn still use WASM-ASYNC-E001.
    let cases = [
        (
            "std:net",
            r#"
import "std:net" as net;
async fn main() {
    let _ = net.udp_bind(0);
}
"#,
            "WASI-NET-E001",
        ),
        (
            "std:async",
            r#"
import "std:async" as rt;
async fn main() {
    await rt.sleep_ms(1);
}
"#,
            "WASM-ASYNC-E001",
        ),
        (
            "spawn",
            r#"
async fn work(): i64 { return 1; }
async fn main() {
    let _ = spawn work();
}
"#,
            "WASM-ASYNC-E001",
        ),
    ];

    for (label, src, expected_code) in cases {
        let dir = tempdir().expect("tempdir");
        let file = dir.path().join("prog.adesh");
        let wasm = dir.path().join("prog.wasm");
        fs::write(&file, src).expect("write source");
        let out = Command::new(adesh_bin())
            .args(["build", "--target", "wasm32-unknown-wasi"])
            .arg(&file)
            .arg("-o")
            .arg(&wasm)
            .output()
            .expect("spawn adesh wasm build");
        assert!(
            !out.status.success(),
            "WASM build unexpectedly succeeded for OS-only feature `{label}`"
        );
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            combined.contains(expected_code),
            "expected structured {expected_code} diagnostic for `{label}`, got:\n{combined}"
        );
    }
}

#[test]
fn cli_async_stats_flag_prints_runtime_diagnostics() {
    let src = r#"
import "std:async" as rt;

async fn work(x: i64): i64 {
    await rt.yield_now();
    return x + 1;
}

async fn main() {
    let r = await work(41);
    println(r);
}
"#;
    let dir = tempdir().expect("tempdir");
    let file = dir.path().join("prog.adesh");
    fs::write(&file, src).expect("write source");
    let mode_flag = if cfg!(target_arch = "x86_64") {
        "--njit"
    } else {
        "--interpreter"
    };
    let out = Command::new(adesh_bin())
        .args(["run", mode_flag, "--quiet", "--async-stats"])
        .arg(&file)
        .output()
        .expect("spawn adesh --async-stats");
    assert!(
        out.status.success(),
        "adesh --async-stats failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(stdout.trim(), "42");
    assert!(
        stderr.contains("[adesh-async-stats]") && stderr.contains("workers="),
        "expected async runtime diagnostics on stderr, got:\n{stderr}"
    );
}
