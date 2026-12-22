#[path = "support/performance_cases.rs"]
mod cases;

use std::process::Command;

#[test]
fn workloads_agree_across_backends() {
    for &(engine, flag) in cases::ENGINES {
        for case in cases::CASES {
            let output = Command::new(env!("CARGO_BIN_EXE_adesh"))
                .args(["run", flag, "-e", case.source])
                .output()
                .expect("launch adesh");
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success(),
                "{engine}/{} failed: {stdout}\n{stderr}",
                case.name
            );
            assert!(
                stdout.lines().any(|line| line.trim() == case.expected),
                "{engine}/{} expected {}, got: {stdout}\n{stderr}",
                case.name,
                case.expected
            );
        }
    }
}
