//! Mandatory CLI & Differential Regression Tests for Exception CFG Validation (E0502 Fix).
//!
//! Verifies that `adesh build` and `adesh run` accept valid programs containing
//! `try`/`catch`/`throw`/`defer` in the same function, nested handlers, rethrows,
//! control-flow branches/loops, cleanup, and ownership/borrowing, while
//! continuing to reject invalid exception/ownership programs with proper
//! diagnostics.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::tempdir;

fn adesh_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_adesh"))
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn run_with_timeout(cmd: &mut Command, timeout: Duration) -> (String, String, i32) {
    let mut child = cmd
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn command");
    let start = Instant::now();
    loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => {
                let output = child.wait_with_output().expect("wait_with_output");
                let stdout = strip_ansi(&String::from_utf8_lossy(&output.stdout).replace('\r', ""));
                let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr).replace('\r', ""));
                return (stdout, stderr, status.code().unwrap_or(-1));
            }
            None => {
                if start.elapsed() > timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("command timed out after {:?}", timeout);
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }
    }
}

fn assert_no_cfg_validation_error(label: &str, stderr: &str) {
    assert!(
        !stderr.contains("internal CFG validation failure") && !stderr.contains("E0502"),
        "{label}: unexpected CFG validation / E0502 error:\n{stderr}"
    );
}

fn run_cli_case(name: &str, source: &str, expected_stdout: &str) {
    let dir = tempdir().expect("tempdir");
    let src_path = dir.path().join(format!("{name}.adesh"));
    std::fs::write(&src_path, source).expect("write source");

    // 1. Interpreter (`adesh run`)
    let mut interp_cmd = Command::new(adesh_bin());
    interp_cmd.args(["run", "--quiet"]).arg(&src_path);
    let (i_out, i_err, i_code) = run_with_timeout(&mut interp_cmd, Duration::from_secs(30));
    assert_no_cfg_validation_error(&format!("{name} [interp]"), &i_err);
    assert_eq!(
        i_code, 0,
        "{name} [interp] failed (rc={i_code}):\nstdout:\n{i_out}\nstderr:\n{i_err}"
    );
    assert_eq!(
        i_out.trim(),
        expected_stdout.trim(),
        "{name} [interp] output mismatch\nstderr:\n{i_err}"
    );

    // 2. Native JIT (`ADESH_JIT_BACKEND=adesh adesh run --njit`) on x86_64
    #[cfg(target_arch = "x86_64")]
    {
        let mut njit_cmd = Command::new(adesh_bin());
        njit_cmd
            .env("ADESH_JIT_BACKEND", "adesh")
            .args(["run", "--quiet", "--njit"])
            .arg(&src_path);
        let (j_out, j_err, j_code) = run_with_timeout(&mut njit_cmd, Duration::from_secs(30));
        assert_no_cfg_validation_error(&format!("{name} [njit]"), &j_err);
        assert_eq!(
            j_code, 0,
            "{name} [njit] failed (rc={j_code}):\nstdout:\n{j_out}\nstderr:\n{j_err}"
        );
        assert_eq!(
            j_out.trim(),
            expected_stdout.trim(),
            "{name} [njit] output mismatch\nstderr:\n{j_err}"
        );
    }

    // 3. AOT Build (`adesh build`) + native execution on supported hosts
    let exe_name = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    let exe_path = dir.path().join(exe_name);
    let mut build_cmd = Command::new(adesh_bin());
    build_cmd
        .arg("build")
        .arg(&src_path)
        .arg("-o")
        .arg(&exe_path)
        .arg("--quiet");
    let (b_out, b_err, b_code) = run_with_timeout(&mut build_cmd, Duration::from_secs(60));
    assert_no_cfg_validation_error(&format!("{name} [build]"), &b_err);
    assert_eq!(
        b_code, 0,
        "{name} [build] failed (rc={b_code}):\nstdout:\n{b_out}\nstderr:\n{b_err}"
    );
    assert!(exe_path.exists(), "{name}: AOT binary missing");

    let mut run_cmd = Command::new(&exe_path);
    let (a_out, a_err, a_code) = run_with_timeout(&mut run_cmd, Duration::from_secs(30));
    assert_eq!(
        a_code, 0,
        "{name} [aot] exited with {a_code}:\nstdout:\n{a_out}\nstderr:\n{a_err}"
    );
    assert_eq!(
        a_out.trim(),
        expected_stdout.trim(),
        "{name} [aot] output mismatch"
    );
}

#[test]
fn cli_throw_inside_try_and_return_from_catch() {
    // Exact reproduction of the original E0502 bug:
    // throw inside try + return in catch in the same function.
    run_cli_case(
        "same_fn_throw_return_catch",
        r#"
fn f(v: int): int {
    try {
        if v < 0 {
            throw "neg";
        }
        return v + 1;
    } catch (e) {
        return 100;
    }
}
println(f(-5));
println(f(4));
"#,
        "100\n5",
    );

    run_cli_case(
        "direct_throw_in_try",
        r#"
fn f(): int {
    try {
        throw "boom";
    } catch (e) {
        return 42;
    }
}
println(f());
"#,
        "42",
    );

    run_cli_case(
        "catch_thrown_payload_value",
        r#"
fn f(): string {
    try {
        throw "specific_error";
    } catch (e) {
        println(e);
        return "ok";
    }
    return "unreachable";
}
println(f());
"#,
        "specific_error\nok",
    );
}

#[test]
fn cli_throw_from_called_function_inside_try() {
    run_cli_case(
        "throw_from_callee",
        r#"
fn inner(x: int): int {
    if x < 0 {
        throw "bad_input";
    }
    return x * 2;
}
fn outer(x: int): int {
    try {
        return inner(x);
    } catch (e) {
        return 999;
    }
}
println(outer(-3));
println(outer(6));
"#,
        "999\n12",
    );
}

#[test]
fn cli_nested_try_catch_and_rethrow() {
    run_cli_case(
        "nested_inner_handles",
        r#"
fn f(): int {
    try {
        try {
            throw "inner";
        } catch (e1) {
            return 11;
        }
        return 22;
    } catch (e2) {
        return 33;
    }
}
println(f());
"#,
        "11",
    );

    run_cli_case(
        "nested_inner_rethrows_outer_catches",
        r#"
fn f(): int {
    let trace = 0;
    try {
        try {
            throw "inner";
        } catch (e1) {
            trace = trace + 1;
            throw e1;
        }
    } catch (e2) {
        trace = trace + 10;
        println(e2);
    }
    return trace;
}
println(f());
"#,
        "inner\n11",
    );
}

#[test]
fn cli_exception_escapes_all_handlers() {
    let dir = tempdir().expect("tempdir");
    let src_path = dir.path().join("escape.adesh");
    std::fs::write(
        &src_path,
        r#"
fn boom(): int {
    throw "uncaught_escape";
    return 1;
}
println(boom());
"#,
    )
    .expect("write");

    let mut interp_cmd = Command::new(adesh_bin());
    interp_cmd.args(["run", "--quiet"]).arg(&src_path);
    let (_i_out, i_err, i_code) = run_with_timeout(&mut interp_cmd, Duration::from_secs(30));
    assert_no_cfg_validation_error("escape [interp]", &i_err);
    assert_ne!(i_code, 0, "uncaught exception must fail interpreter");

    let exe_path = dir.path().join(if cfg!(windows) {
        "escape.exe"
    } else {
        "escape"
    });
    let mut build_cmd = Command::new(adesh_bin());
    build_cmd
        .arg("build")
        .arg(&src_path)
        .arg("-o")
        .arg(&exe_path)
        .arg("--quiet");
    let (_b_out, b_err, b_code) = run_with_timeout(&mut build_cmd, Duration::from_secs(60));
    assert_no_cfg_validation_error("escape [build]", &b_err);
    assert_eq!(b_code, 0, "build must succeed for uncaught exception");

    let mut run_cmd = Command::new(&exe_path);
    let (_a_out, a_err, a_code) = run_with_timeout(&mut run_cmd, Duration::from_secs(30));
    assert_ne!(
        a_code, 0,
        "uncaught exception AOT binary must exit non-zero, stderr={a_err}"
    );
}

#[test]
fn cli_control_flow_branches_loops_multiple_throws_and_unreachable_catch() {
    run_cli_case(
        "control_flow_exception_matrix",
        r#"
fn matrix(mode: int, a: int, b: int): int {
    try {
        let i = 0;
        while i < 5 {
            if mode == 1 && i == 2 {
                throw "loop_throw";
            }
            i = i + 1;
        }
        if mode == 2 {
            if a > 0 {
                if b > 0 {
                    throw "nested_branch_throw";
                } else {
                    return 77;
                }
            }
            throw "outer_branch_throw";
        }
        return 100;
    } catch (e) {
        return 42;
    }
}
fn unreachable_catch_fn(): int {
    return 5;
    try {
        throw "never";
    } catch (e) {
        return 99;
    }
}
println(matrix(1, 0, 0));
println(matrix(2, 1, 1));
println(matrix(2, 1, 0));
println(matrix(2, 0, 0));
println(matrix(0, 0, 0));
println(unreachable_catch_fn());
"#,
        "42\n42\n77\n42\n100\n5",
    );
}

#[test]
fn cli_defer_cleanup_lifo_rethrow_and_exactly_once() {
    run_cli_case(
        "defer_cleanup_rethrow_and_return",
        r#"
let log = "";
fn middle(): int {
    defer { log = log + "M"; }
    try {
        defer { log = log + "T1"; }
        defer { log = log + "T2"; }
        if true {
            defer { log = log + "N"; }
            throw "boom";
        }
        return 0;
    } catch (e) {
        defer { log = log + "C"; }
        throw e;
    }
    return 0;
}
fn top(): int {
    try {
        return middle();
    } catch (e) {
        return 7;
    }
}
let normal_count = 0;
fn try_return_skips_catch(): int {
    try {
        defer { normal_count = normal_count + 1; }
        return 55;
    } catch (e) {
        normal_count = normal_count + 100;
        return -1;
    }
}
println(top());
println(log);
println(try_return_skips_catch());
println(normal_count);
"#,
        "7\nNT2T1CM\n55\n1",
    );
}

#[test]
fn cli_ownership_and_borrowing_around_exceptions() {
    // Valid scoped borrow before try/throw/catch should compile and run cleanly
    run_cli_case(
        "valid_borrow_across_try_catch",
        r#"
fn sum_with_try(flag: int): int {
    let data = [10, 20, 30];
    let first = 0;
    {
        let r = &data;
        first = r[0];
    }
    try {
        if flag < 0 {
            throw "err";
        }
        return first + data[1];
    } catch (e) {
        return first + data[2];
    }
}
println(sum_with_try(-1));
println(sum_with_try(1));
"#,
        "40\n30",
    );

    // Invalid borrow conflict across try/catch MUST still be rejected with E0502
    let dir = tempdir().expect("tempdir");
    let bad_borrow_path = dir.path().join("bad_borrow.adesh");
    std::fs::write(
        &bad_borrow_path,
        r#"
fn f() {
    let data = [1, 2, 3];
    let ref1 = &mut data;
    try {
        throw "err";
    } catch (e) {
        let ref2 = &mut data;
        print(ref1);
        print(ref2);
    }
}
f();
"#,
    )
    .expect("write");

    let mut bad_cmd = Command::new(adesh_bin());
    bad_cmd.args(["run", "--quiet"]).arg(&bad_borrow_path);
    let (_out, err, code) = run_with_timeout(&mut bad_cmd, Duration::from_secs(30));
    assert_ne!(code, 0, "borrow conflict across try/catch must fail");
    assert!(
        err.contains("E0502") && !err.contains("internal CFG validation failure"),
        "expected user borrow-conflict E0502 (not internal CFG error), got:\n{err}"
    );

    // Invalid syntax (try without catch) must fail with parse error
    let bad_syntax_path = dir.path().join("bad_syntax.adesh");
    std::fs::write(&bad_syntax_path, "fn main() { try { throw \"x\"; } }\n").expect("write");
    let mut syn_cmd = Command::new(adesh_bin());
    syn_cmd.args(["build", "--quiet"]).arg(&bad_syntax_path);
    let (_s_out, s_err, s_code) = run_with_timeout(&mut syn_cmd, Duration::from_secs(30));
    assert_ne!(s_code, 0, "try without catch must fail: {s_err}");
}
