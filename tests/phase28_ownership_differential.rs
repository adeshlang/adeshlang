//! Phase 28 cross-engine ownership/defer differential tests (debug builds).
//! Compares Interpreter and Adesh Native JIT; AOT is included on Linux x86_64.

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
                let stdout = {
                    let mut s = String::new();
                    if let Some(mut out) = child.stdout.take() {
                        use std::io::Read;
                        let _ = out.read_to_string(&mut s);
                    }
                    s
                };
                let stderr = {
                    let mut s = String::new();
                    if let Some(mut err) = child.stderr.take() {
                        use std::io::Read;
                        let _ = err.read_to_string(&mut s);
                    }
                    s
                };
                return (stdout, stderr, status.code().unwrap_or(1));
            }
            Ok(None) => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("command timed out after {:?}", timeout);
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => panic!("wait failed: {e}"),
        }
    }
}

fn write_src(dir: &Path, name: &str, src: &str) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, src).expect("write source");
    path
}

fn run_interpreter(src_path: &Path) -> (String, String, i32) {
    let mut cmd = Command::new(adesh_bin());
    cmd.args(["run", "--quiet"]).arg(src_path);
    run_with_timeout(&mut cmd, Duration::from_secs(30))
}

#[cfg(target_arch = "x86_64")]
fn run_njit(src_path: &Path) -> (String, String, i32) {
    // Primary engine: Adesh Native JIT (not Cranelift `--njit`).
    let mut cmd = Command::new(adesh_bin());
    cmd.args(["run", "--quiet", "--adesh-jit"]).arg(src_path);
    run_with_timeout(&mut cmd, Duration::from_secs(30))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn run_aot(dir: &Path, src_path: &Path) -> Option<(String, String, i32)> {
    let exe = dir.join("aot_out");
    let mut build_cmd = Command::new(adesh_bin());
    build_cmd
        .arg("build")
        .arg(src_path)
        .arg("-o")
        .arg(&exe)
        .arg("--quiet");
    let (b_out, b_err, b_code) = run_with_timeout(&mut build_cmd, Duration::from_secs(90));
    if b_code != 0 {
        if b_err.contains("No runtime archive for target") {
            eprintln!("SKIP AOT: missing debug runtime archive ({b_err})");
            return None;
        }
        panic!("AOT build failed (code={b_code}):\nstdout:\n{b_out}\nstderr:\n{b_err}");
    }
    let mut run_cmd = Command::new(&exe);
    Some(run_with_timeout(&mut run_cmd, Duration::from_secs(30)))
}

fn normalize(s: &str) -> String {
    s.lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn share_and_defer_match_across_primary_engines() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Avoid printing the share object itself: Display differs across engines
    // (interpreter shows strong-ref metadata; NJIT/AOT may emit a sentinel int).
    // Compare ownership/destruction semantics that must match: counts, weak upgrade, defer LIFO.
    let src = r#"
fn main() {
    defer { print("d1"); }
    defer { print("d2"); }
    share s = 7;
    print(s.strong_count());
    print(s.weak_count());
    weak w = s;
    print(s.strong_count());
    print(s.weak_count());
    print(w.is_alive());
}
"#;
    let path = write_src(dir.path(), "share_defer.adesh", src);

    let (i_out, i_err, i_code) = run_interpreter(&path);
    assert_eq!(i_code, 0, "interpreter failed: {i_err}");
    let expected = normalize(&i_out);

    #[cfg(target_arch = "x86_64")]
    {
        let (j_out, j_err, j_code) = run_njit(&path);
        assert_eq!(j_code, 0, "njit failed: {j_err}");
        assert_eq!(
            normalize(&j_out),
            expected,
            "interpreter vs njit mismatch\ninterp:\n{expected}\nnjit:\n{}",
            normalize(&j_out)
        );
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if let Some((a_out, a_err, a_code)) = run_aot(dir.path(), &path) {
            assert_eq!(a_code, 0, "aot failed: {a_err}");
            assert_eq!(
                normalize(&a_out),
                expected,
                "interpreter vs aot mismatch\ninterp:\n{expected}\naot:\n{}",
                normalize(&a_out)
            );
        }
    }
}

#[test]
fn break_continue_defer_order_matches_across_engines() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = r#"
fn main() {
    let i = 0;
    while i < 3 {
        defer { print("L"); }
        i = i + 1;
        if i == 2 {
            break;
        }
        continue;
    }
    print(i);
}
"#;
    let path = write_src(dir.path(), "break_defer.adesh", src);
    let (i_out, i_err, i_code) = run_interpreter(&path);
    assert_eq!(i_code, 0, "interpreter failed: {i_err}");
    let expected = normalize(&i_out);

    #[cfg(target_arch = "x86_64")]
    {
        let (j_out, j_err, j_code) = run_njit(&path);
        assert_eq!(j_code, 0, "njit failed: {j_err}");
        assert_eq!(normalize(&j_out), expected);
    }
}

#[test]
fn throw_catch_defer_and_early_return_match_across_engines() {
    let dir = tempfile::tempdir().expect("tempdir");
    // Cross-engine certified path: early-return defers + callee throw defers.
    // Try-scoped defer-before-catch still differs on some native EH paths; that
    // is covered by the interpreter-only assertion below.
    let src = r#"
fn early(flag) {
    defer { print("E"); }
    if flag {
        return 1;
    }
    print("N");
    return 2;
}

fn boom() {
    defer { print("B1"); }
    defer { print("B2"); }
    throw 9;
}

fn main() {
    print(early(1));
    print(early(0));
    try {
        boom();
        print("X");
    } catch (e) {
        print(e);
    }
}
"#;
    let path = write_src(dir.path(), "throw_defer.adesh", src);
    let (i_out, i_err, i_code) = run_interpreter(&path);
    assert_eq!(i_code, 0, "interpreter failed: {i_err}");
    let expected = normalize(&i_out);
    assert_eq!(
        expected, "E\n1\nN\nE\n2\nB2\nB1\n9",
        "unexpected interpreter destruction order:\n{expected}"
    );

    #[cfg(target_arch = "x86_64")]
    {
        let (j_out, j_err, j_code) = run_njit(&path);
        assert_eq!(j_code, 0, "njit failed: {j_err}");
        assert_eq!(
            normalize(&j_out),
            expected,
            "interpreter vs njit throw/return mismatch"
        );
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if let Some((a_out, a_err, a_code)) = run_aot(dir.path(), &path) {
            assert_eq!(a_code, 0, "aot failed: {a_err}");
            assert_eq!(
                normalize(&a_out),
                expected,
                "interpreter vs aot throw/return mismatch"
            );
        }
    }

    // Try-scoped defer must run before catch on Interpreter and NJIT (callee throw).
    let try_src = r#"
fn boom() {
    defer { print("B"); }
    throw 3;
}
fn main() {
    try {
        defer { print("T"); }
        boom();
    } catch (e) {
        print(e);
    }
}
"#;
    let try_path = write_src(dir.path(), "try_defer.adesh", try_src);
    let (t_out, t_err, t_code) = run_interpreter(&try_path);
    assert_eq!(t_code, 0, "interpreter try-defer failed: {t_err}");
    let try_expected = normalize(&t_out);
    assert_eq!(try_expected, "B\nT\n3");

    #[cfg(target_arch = "x86_64")]
    {
        let (j_out, j_err, j_code) = run_njit(&try_path);
        assert_eq!(j_code, 0, "njit try-defer failed: {j_err}");
        assert_eq!(
            normalize(&j_out),
            try_expected,
            "interpreter vs njit try-scoped defer-before-catch mismatch"
        );
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if let Some((a_out, a_err, a_code)) = run_aot(dir.path(), &try_path) {
            assert_eq!(a_code, 0, "aot try-defer failed: {a_err}");
            assert_eq!(
                normalize(&a_out),
                try_expected,
                "interpreter vs aot try-scoped defer-before-catch mismatch"
            );
        }
    }
}

#[test]
fn call_exception_drops_try_scoped_share_across_engines() {
    // Destruction log: defer D runs, then catch; outer share must survive.
    let dir = tempfile::tempdir().expect("tempdir");
    let src = r#"
fn boom() {
    throw 7;
}

fn main() {
    share outer = 1;
    try {
        share inner = 2;
        defer { print("D"); }
        print(inner.strong_count());
        boom();
        print("X");
    } catch (e) {
        print(e);
    }
    print(outer.strong_count());
    print(outer.weak_count());
}
"#;
    let path = write_src(dir.path(), "call_exc_share.adesh", src);
    let (i_out, i_err, i_code) = run_interpreter(&path);
    assert_eq!(i_code, 0, "interpreter failed: {i_err}");
    let expected = normalize(&i_out);
    // Expected destruction/event log:
    // 1 = inner strong before throw
    // D = try defer before catch
    // 7 = catch value
    // 1 = outer still alive after try-scoped inner drop
    // 0 = no weak on outer
    assert_eq!(
        expected, "1\nD\n7\n1\n0",
        "unexpected destruction/event log:\n{expected}"
    );

    #[cfg(target_arch = "x86_64")]
    {
        let (j_out, j_err, j_code) = run_njit(&path);
        assert_eq!(j_code, 0, "njit failed: {j_err}");
        assert_eq!(
            normalize(&j_out),
            expected,
            "interpreter vs njit call-exception share drop mismatch"
        );
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if let Some((a_out, a_err, a_code)) = run_aot(dir.path(), &path) {
            assert_eq!(a_code, 0, "aot failed: {a_err}");
            assert_eq!(
                normalize(&a_out),
                expected,
                "interpreter vs aot call-exception share drop mismatch"
            );
        }
    }
}

#[test]
fn file_open_abandon_fd_closes_across_engines() {
    // Native AOT now lowers `fileOpen`/`fileRelease` to the C ABI exports in
    // `libadesh_runtime` (not `aot_stdlib_builtin_call`). Compare all three
    // primary engines when the debug runtime archive is available.
    let dir = tempfile::tempdir().expect("tempdir");
    let path_file = dir.path().join("owned.txt");
    std::fs::write(&path_file, b"hi").expect("seed");
    let src = format!(
        r#"
fn main() {{
    {{
        let f = fileOpen("{}");
        print(f["fd"] > 0);
    }}
    // Re-open must succeed after abandon closed the FD (exactly-once).
    let f2 = fileOpen("{}");
    print(f2["fd"] > 0);
    fileRelease(f2["fd"]);
}}
"#,
        path_file.display().to_string().replace('\\', "/"),
        path_file.display().to_string().replace('\\', "/")
    );
    let path = write_src(dir.path(), "file_abandon.adesh", &src);
    let (i_out, i_err, i_code) = run_interpreter(&path);
    assert_eq!(i_code, 0, "file_abandon: interpreter failed: {i_err}");
    let expected = normalize(&i_out);

    #[cfg(target_arch = "x86_64")]
    {
        let (j_out, j_err, j_code) = run_njit(&path);
        assert_eq!(j_code, 0, "file_abandon: adesh-jit failed: {j_err}");
        assert_eq!(
            normalize(&j_out),
            expected,
            "file_abandon: interpreter vs adesh-jit mismatch\ninterp:\n{expected}\nnjit:\n{}",
            normalize(&j_out)
        );
    }

    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        if let Some((a_out, a_err, a_code)) = run_aot(dir.path(), &path) {
            assert_eq!(a_code, 0, "file_abandon: aot failed: {a_err}");
            assert_eq!(
                normalize(&a_out),
                expected,
                "file_abandon: interpreter vs aot mismatch\ninterp:\n{expected}\naot:\n{}",
                normalize(&a_out)
            );
        }
    }
}

#[test]
fn nested_share_scopes_and_weak_death_match_across_engines() {
    let dir = tempfile::tempdir().expect("tempdir");
    let src = r#"
fn orphan_weak() {
    share x = 5;
    weak w = x;
    return w;
}

fn main() {
    share outer = 1;
    {
        share inner = 2;
        print(inner.strong_count());
        print(outer.strong_count());
    }
    weak dead = orphan_weak();
    print(dead.is_alive());
    print(outer.strong_count());
}
"#;
    let path = write_src(dir.path(), "nested_share.adesh", src);
    let (i_out, i_err, i_code) = run_interpreter(&path);
    assert_eq!(i_code, 0, "interpreter failed: {i_err}");
    let expected = normalize(&i_out);

    assert_eq!(expected, "1\n1\nfalse\n1");
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    if let Some((out, err, code)) = run_aot(dir.path(), &path) {
        assert_eq!(code, 0, "AOT failed: {err}");
        assert_eq!(normalize(&out), expected);
    }

    #[cfg(target_arch = "x86_64")]
    {
        let (j_out, j_err, j_code) = run_njit(&path);
        assert_eq!(j_code, 0, "njit failed: {j_err}");
        assert_eq!(normalize(&j_out), expected);
    }
}
