//! Regression: three-engine backend selection must be explicit and non-silent.
//!
//! - `--jit-backend` rejects unknown engines
//! - `--adesh-njit` selects Adesh Native JIT (identity on stderr)
//! - `--njit --jit-backend=cranelift` selects Cranelift and is not overridden
//! - unknown `--runtimes=` tokens fail the CLI (no silent ignore)

use std::process::Command;

fn adesh() -> Command {
    Command::new(env!("CARGO_BIN_EXE_adesh"))
}

fn write_temp(src: &str) -> tempfile::NamedTempFile {
    let mut f = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .expect("tempfile");
    use std::io::Write;
    f.write_all(src.as_bytes()).unwrap();
    f.flush().unwrap();
    f
}

#[test]
fn rejects_unknown_jit_backend() {
    let f = write_temp("fn main() { return 0; }\n");
    let out = adesh()
        .args(["run", "--njit", "--jit-backend=nope"])
        .arg(f.path())
        .output()
        .expect("run");
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unknown --jit-backend"), "stderr={err}");
}

#[test]
fn rejects_unknown_runtimes_token() {
    let f = write_temp(
        r#"
fn test_ok() {
    assert(true);
}
"#,
    );
    let out = adesh()
        .args(["test", "--runtimes=nope"])
        .arg(f.path())
        .output()
        .expect("run");
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("unknown runtime backend"), "stderr={err}");
}

#[test]
fn adesh_njit_prints_engine_identity() {
    let f = write_temp("fn main() { print(40 + 2); }\n");
    let out = adesh()
        .args(["run", "--adesh-njit", "--profile"])
        .arg(f.path())
        .output()
        .expect("run");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(err.contains("[engine] Adesh Native JIT"), "stderr={err}");
    assert!(
        stdout.contains('4') && stdout.contains('2') || stdout.contains("42"),
        "stdout={stdout}"
    );
}

#[test]
fn cranelift_njit_prints_engine_identity() {
    let f = write_temp("fn main() { print(40 + 2); }\n");
    let out = adesh()
        .args(["run", "--njit", "--jit-backend=cranelift", "--profile"])
        .arg(f.path())
        .output()
        .expect("run");
    assert!(
        out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let err = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        err.contains("[engine] Cranelift Native JIT"),
        "stderr={err}"
    );
    assert!(!err.contains("[engine] Adesh Native JIT"), "stderr={err}");
    assert!(
        stdout.contains("42") || (stdout.contains('4') && stdout.contains('2')),
        "stdout={stdout}"
    );
}
