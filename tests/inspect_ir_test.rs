//! `adesh inspect-ir` and the machine-readable test report: both are read by
//! editors, so stdout must be exactly one JSON document.

use serde_json::Value;
use std::path::PathBuf;
use std::process::{Command, Output};

fn adesh(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_adesh"))
        .args(args)
        .output()
        .expect("adesh starts")
}

fn source(dir: &tempfile::TempDir, name: &str, text: &str) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, text).unwrap();
    path
}

const PROGRAM: &str = "fn classify(n: int): string {
    if (n > 10) { return \"large\"; }
    return \"small\";
}
print(classify(42));
print(\"PROGRAM-WAS-EXECUTED\");
";

#[test]
fn every_stage_is_one_json_envelope_and_never_runs_the_program() {
    let dir = tempfile::tempdir().unwrap();
    let marker = dir.path().join("marker.txt");
    let text = format!(
        "import fs;\n{PROGRAM}fs.write({:?}, \"ran\");\n",
        marker.to_string_lossy()
    );
    let without_import = source(&dir, "plain.adesh", PROGRAM);
    let with_side_effect = source(&dir, "effect.adesh", &text);

    for stage in ["ast", "hir", "cfg", "mir", "vir", "lir", "mlir"] {
        let output = adesh(&[
            "inspect-ir",
            "--stage",
            stage,
            "--format",
            "json",
            without_import.to_str().unwrap(),
        ]);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stage}: {stderr}");
        let envelope: Value = serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|error| panic!("{stage}: stdout is not JSON: {error}"));
        assert_eq!(envelope["stage"], stage);
        assert_eq!(
            envelope["source_fingerprint"],
            blake3::hash(PROGRAM.as_bytes()).to_hex().as_str()
        );
        assert!(!envelope["text"].as_str().unwrap().is_empty(), "{stage}");
        assert!(!stderr.contains("PROGRAM-WAS-EXECUTED"), "{stage}");

        let output = adesh(&[
            "inspect-ir",
            "--stage",
            stage,
            with_side_effect.to_str().unwrap(),
        ]);
        assert!(output.status.success(), "{stage}");
        assert!(!marker.exists(), "{stage} executed the program");
    }
    // The program does leave the marker when it runs.
    adesh(&["run", with_side_effect.to_str().unwrap()]);
    assert!(marker.exists());
}

#[test]
fn control_flow_edges_match_in_both_directions() {
    let dir = tempfile::tempdir().unwrap();
    let file = source(&dir, "plain.adesh", PROGRAM);
    let output = adesh(&[
        "inspect-ir",
        "--stage=cfg",
        "--format=json",
        file.to_str().unwrap(),
    ]);
    let envelope: Value = serde_json::from_slice(&output.stdout).unwrap();
    // The top-level calls have no graph, and the envelope says so.
    assert_eq!(envelope["completeness"], "partial");
    assert!(!envelope["diagnostics"].as_array().unwrap().is_empty());
    let functions = envelope["cfg"].as_array().unwrap();
    assert_eq!(functions.len(), 1);
    assert_eq!(functions[0]["function_name"], "classify");
    let blocks = functions[0]["blocks"].as_array().unwrap();
    for block in blocks {
        for next in block["successors"].as_array().unwrap() {
            let target = blocks.iter().find(|b| &b["id"] == next).unwrap();
            assert!(
                target["predecessors"]
                    .as_array()
                    .unwrap()
                    .contains(&block["id"])
            );
        }
    }
}

#[test]
fn bad_requests_fail_with_a_reason_and_no_stdout() {
    let dir = tempfile::tempdir().unwrap();
    let good = source(&dir, "good.adesh", PROGRAM);
    let broken = source(&dir, "broken.adesh", "fn (");
    let cases: [(&[&str], &str); 4] = [
        (
            &["inspect-ir", "--stage", "nope", good.to_str().unwrap()],
            "unsupported IR stage",
        ),
        (
            &["inspect-ir", good.to_str().unwrap()],
            "--stage is required",
        ),
        (
            &["inspect-ir", "--stage", "ast", "missing.adesh"],
            "cannot read",
        ),
        (
            &["inspect-ir", "--stage", "ast", broken.to_str().unwrap()],
            "parser",
        ),
    ];
    for (args, reason) in cases {
        let output = adesh(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?}");
        assert!(stderr.contains(reason), "{args:?}: {stderr}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
}

#[test]
fn separated_format_option_still_runs_the_tests() {
    let dir = tempfile::tempdir().unwrap();
    let file = source(
        &dir,
        "t.adesh",
        "test fn good() { assert_eq(1, 1); }\ntest fn bad() { assert_eq(1, 2); }\n",
    );
    for args in [
        ["test", "--format", "json", file.to_str().unwrap()],
        ["test", file.to_str().unwrap(), "--format", "json"],
    ] {
        let output = adesh(&args);
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["summary"]["total"], 2, "{args:?}");
        assert_eq!(report["summary"]["failed"], 1, "{args:?}");
        assert!(!output.status.success(), "{args:?}");
    }
}
