//! ADI gives every model a tour of Adesh, so the tour has to be valid Adesh.

use std::process::Command;

const TOUR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/crates/adesh-ai/assets/language_tour.adesh"
);

#[test]
fn the_tour_runs_and_its_test_passes() {
    for command in ["run", "test"] {
        let output = Command::new(env!("CARGO_BIN_EXE_adesh"))
            .args([command, TOUR])
            .output()
            .expect("adesh starts");
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success(), "{command}: {text}");
        if command == "run" {
            assert!(text.contains("Hello, Ada many 4"), "{text}");
        }
    }
}
