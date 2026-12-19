//! Deterministic parity test for the native optimization benchmark example.
//!
//! This is a debug-build conformance check. Timing is intentionally kept out
//! of the assertion so the test verifies optimization legality and execution
//! parity rather than making a machine-specific performance claim.

use std::path::Path;
use std::process::Command;

fn adesh() -> Command {
    Command::new(env!("CARGO_BIN_EXE_adesh"))
}

fn run_backend(args: &[&str], source: &Path) -> String {
    let output = adesh()
        .args(args)
        .arg(source)
        .output()
        .expect("run benchmark example");
    assert!(
        output.status.success(),
        "backend {:?} failed: stderr={} stdout={}",
        args,
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout)
    );
    String::from_utf8_lossy(&output.stdout)
        .replace("\r\n", "\n")
        .trim()
        .to_owned()
}

#[test]
fn native_optimization_benchmark_is_deterministic_across_debug_engines() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join("perf")
        .join("native_optimization_benchmark.adesh");
    let expected = "reduction 31249875000\naffine_cse 250005875000\nbranch_raw 15623000064\nwhile_mask 1875000\nnested_raw 240000\nbucket_sum 31249875000\nvec_exact 62499875000\nvec_rem 62501375009";

    for args in [
        ["run", "--backend=interpreter", "--quiet"],
        ["run", "--njit", "--quiet"],
        ["run", "--adesh-njit", "--quiet"],
    ] {
        assert_eq!(run_backend(&args, &source), expected, "backend {args:?}");
    }
}
