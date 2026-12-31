//! Tests that depend on state of the whole process.
//!
//! Other tests register destructors, start threads and store values in the
//! same process at the same time.

use std::process::Command;

const ALONE: &str = "ADESH_RUNTIME_TEST_ALONE";

/// A user-mode emulator without binfmt cannot re-exec a guest binary
/// directly. The test runner is an executable path, never a shell command.
pub(crate) fn test_command() -> Command {
    let exe = std::env::current_exe().unwrap();
    if let Some(runner) = std::env::var_os("ADESH_RUNTIME_TEST_RUNNER") {
        let mut cmd = Command::new(runner);
        cmd.arg(exe);
        cmd
    } else {
        Command::new(exe)
    }
}

/// Run `body`, which has to be all of a test, with nothing else in its process.
/// The first call starts the test again on its own.
pub(crate) fn alone<F: FnOnce()>(body: F) {
    if std::env::var_os(ALONE).is_some() {
        return body();
    }
    // The path of the test: `crate::module::test::{{closure}}`.
    let path = std::any::type_name::<F>();
    let path = path.trim_end_matches("::{{closure}}");
    let (_, test) = path.split_once("::").expect("a path in this crate");
    let output = test_command()
        .args([test, "--exact", "--nocapture"])
        .env(ALONE, "1")
        .output()
        .unwrap();
    let text = [output.stdout, output.stderr].concat();
    let text = String::from_utf8_lossy(&text);
    assert!(output.status.success(), "{text}");
    assert!(text.contains("1 passed"), "{test} did not run: {text}");
}

#[test]
fn a_test_can_run_alone() {
    alone(|| assert!(std::env::var_os(ALONE).is_some()));
}
