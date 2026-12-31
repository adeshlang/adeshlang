#[test]
fn literal_output_size_and_execution() {
    use std::{fs, process::Command};
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("example.adesh");
    let exe = dir.path().join("example.exe");
    fs::write(
        &source,
        r#"fn main() { print("Hello, World!"); println("second"); }"#,
    )
    .unwrap();
    for flag in [
        "--fast",
        "-O0",
        "-O1",
        "-O2",
        "-O3",
        "--release",
        "-Os",
        "-Oz",
        "--strip",
    ] {
        let build = Command::new(env!("CARGO_BIN_EXE_adesh"))
            .arg("build")
            .arg(&source)
            .arg(flag)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "{flag} {}",
            String::from_utf8_lossy(&build.stderr)
        );
        let size = fs::metadata(&exe).unwrap().len();
        if cfg!(any(
            all(
                target_os = "linux",
                any(
                    target_arch = "x86_64",
                    target_arch = "aarch64",
                    target_arch = "riscv64"
                )
            ),
            all(target_os = "windows", target_arch = "x86_64")
        )) {
            assert!(size < 5000, "{flag} produced {size} bytes");
        }
        let output = Command::new(&exe).output().unwrap();
        assert!(output.status.success(), "{flag}");
        assert_eq!(output.stdout, b"Hello, World!\nsecond\n", "{flag}");
        fs::remove_file(&exe).unwrap();
    }
}
