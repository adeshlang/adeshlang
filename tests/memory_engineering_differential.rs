//! Cross-engine memory lifecycle differentials (Interpreter / Adesh JIT / AOT).
//! Compares semantic invariants (output + exit), not exact byte counters.

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

fn adesh_bin() -> String {
    std::env::var("CARGO_BIN_EXE_adesh").unwrap_or_else(|_| "target/debug/adesh".into())
}

fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> (String, String, i32) {
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn");
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                let mut stderr = String::new();
                if let Some(mut out) = child.stdout.take() {
                    use std::io::Read;
                    let _ = out.read_to_string(&mut stdout);
                }
                if let Some(mut err) = child.stderr.take() {
                    use std::io::Read;
                    let _ = err.read_to_string(&mut stderr);
                }
                return (stdout, stderr, status.code().unwrap_or(1));
            }
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("timeout");
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => panic!("{e}"),
        }
    }
}

fn write_src(dir: &Path, name: &str, src: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).expect("write");
    path
}

fn normalize(s: &str) -> String {
    s.lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn run_interp(path: &Path) -> (String, String, i32) {
    let mut cmd = Command::new(adesh_bin());
    cmd.args(["run", "--quiet"]).arg(path);
    run_with_timeout(&mut cmd, Duration::from_secs(45))
}

#[cfg(target_arch = "x86_64")]
fn run_adesh_jit(path: &Path) -> (String, String, i32) {
    let mut cmd = Command::new(adesh_bin());
    cmd.args(["run", "--quiet", "--adesh-jit"]).arg(path);
    run_with_timeout(&mut cmd, Duration::from_secs(45))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn run_aot(dir: &Path, path: &Path) -> Option<(String, String, i32)> {
    let exe = dir.join("mem_aot");
    let mut build = Command::new(adesh_bin());
    build
        .arg("build")
        .arg(path)
        .arg("-o")
        .arg(&exe)
        .arg("--quiet");
    let (_o, err, code) = run_with_timeout(&mut build, Duration::from_secs(120));
    if code != 0 {
        if err.contains("No runtime archive") || err.contains("undefined reference") {
            eprintln!("SKIP AOT: {err}");
            return None;
        }
        panic!("AOT build failed: {err}");
    }
    Some(run_with_timeout(
        &mut Command::new(&exe),
        Duration::from_secs(30),
    ))
}

#[test]
fn share_weak_defer_memory_lifecycle_matches_engines() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = r#"
fn main() {
    defer { print("d"); }
    share s = 1;
    weak w = s;
    print(s.strong_count());
    print(w.is_alive());
}
"#;
    let path = write_src(dir.path(), "mem_share.adesh", src);
    let (i_out, i_err, i_code) = run_interp(&path);
    assert_eq!(i_code, 0, "interp: {i_err}");
    let expected = normalize(&i_out);

    #[cfg(target_arch = "x86_64")]
    {
        let (j_out, j_err, j_code) = run_adesh_jit(&path);
        assert_eq!(j_code, 0, "adesh-jit: {j_err}");
        assert_eq!(normalize(&j_out), expected, "interp vs adesh-jit");
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if let Some((a_out, a_err, a_code)) = run_aot(dir.path(), &path) {
            assert_eq!(a_code, 0, "aot: {a_err}");
            assert_eq!(normalize(&a_out), expected, "interp vs aot");
        }
    }
}

#[test]
fn nested_scope_alloc_pattern_matches_engines() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = r#"
fn main() {
    let n = 0;
    for i in 0..100 {
        n = n + 1;
    }
    print(n);
}
"#;
    let path = write_src(dir.path(), "mem_loop.adesh", src);
    let (i_out, i_err, i_code) = run_interp(&path);
    assert_eq!(i_code, 0, "{i_err}");
    let expected = normalize(&i_out);

    #[cfg(target_arch = "x86_64")]
    {
        let (j_out, j_err, j_code) = run_adesh_jit(&path);
        assert_eq!(j_code, 0, "{j_err}");
        assert_eq!(normalize(&j_out), expected);
    }
}
