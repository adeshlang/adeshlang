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

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn native_levels_reach_the_linker() {
    use std::{fs, process::Command};
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("levels.adesh");
    fs::write(&source, "fn main() { let x = 42; print(x); }").unwrap();
    for (flag, debug, keep_symbols) in [
        ("-O0", false, true),
        ("-o1", false, false),
        ("-O2", false, false),
        ("--opt-level=3", false, false),
        ("-O3", true, true),
    ] {
        for command in ["compile-aot", "build"] {
            let exe = dir.path().join("levels");
            let mut build = Command::new(env!("CARGO_BIN_EXE_adesh"));
            build.arg(command).arg(&source);
            if command == "build" {
                build.arg("-o");
            }
            build.arg(&exe).arg(flag).arg("--no-cache");
            if debug {
                build.arg("-g");
            }
            let result = build.output().unwrap();
            assert!(result.status.success(), "{command} {flag}: {result:?}");
            let run = Command::new(&exe).output().unwrap();
            assert!(run.status.success(), "{command} {flag}: {run:?}");
            assert_eq!(String::from_utf8(run.stdout).unwrap().trim(), "42");
            let bytes = fs::read(&exe).unwrap();
            assert_eq!(
                bytes.windows(8).any(|w| w == b".symtab\0"),
                keep_symbols,
                "{command} {flag} debug={debug}"
            );
        }
    }
}

#[cfg(target_os = "linux")]
#[test]
fn native_link_needs_no_temporary_adob_files() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("input.adesh");
    let output = dir.path().join("program");
    std::fs::write(&source, "fn main() { let n = 42; print(n); }").unwrap();
    let result = std::process::Command::new(env!("CARGO_BIN_EXE_adesh"))
        .env("TMPDIR", dir.path().join("missing"))
        .arg("build")
        .arg(&source)
        .args(["-O2", "--no-cache", "-o"])
        .arg(&output)
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let run = std::process::Command::new(output).output().unwrap();
    assert!(run.status.success());
    assert_eq!(run.stdout, b"42\n");
}

#[test]
fn sequence_calls_do_not_import_the_network_dispatcher() {
    use std::{fs, process::Command};
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("sequence.adesh");
    let obj = dir.path().join("sequence.adob");
    fs::write(
        &source,
        r#"fn main() {
        let text = "a,b";
        for (part in text.split(",")) { print(part.toUpperCase()); }
    }"#,
    )
    .unwrap();
    let build = Command::new(env!("CARGO_BIN_EXE_adesh"))
        .arg("build")
        .arg(&source)
        .args(["-O2", "--no-cache", "-c", "-o"])
        .arg(&obj)
        .output()
        .unwrap();
    assert!(build.status.success(), "{build:?}");
    let bytes = fs::read(&obj).unwrap();
    let mentions = |name: &[u8]| bytes.windows(name.len()).any(|w| w == name);
    assert!(!mentions(b"aot_call_named"));
    assert!(mentions(b"aot_call_sequence"));
    assert!(mentions(b"aot_split_item"));
}

#[test]
fn split_loop_keeps_snapshot_and_empty_fields() {
    use std::{fs, process::Command};
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("iter.adesh");
    let exe = dir.path().join("iter.exe");
    fs::write(
        &source,
        r#"fn main() {
        let text = ",é,,second field,";
        for (part in text.split(",")) {
            text = "changed";
            if (part == "é") { continue; }
            print("[" + part + "]");
        }
        for (line in "one|two".split("|")) {
            for (item in "A:B".split(":")) { print(line, item); break; }
        }
    }"#,
    )
    .unwrap();
    for level in ["-O0", "-O3"] {
        let build = Command::new(env!("CARGO_BIN_EXE_adesh"))
            .arg("build")
            .arg(&source)
            .args([level, "--no-cache", "-o"])
            .arg(&exe)
            .output()
            .unwrap();
        assert!(build.status.success(), "{build:?}");
        let run = Command::new(&exe).output().unwrap();
        assert!(run.status.success(), "{run:?}");
        assert_eq!(
            String::from_utf8(run.stdout).unwrap().replace("\r\n", "\n"),
            "[]\n[]\n[second field]\n[]\none A\ntwo A\n"
        );
    }
}

/// An error that nothing can catch needs no exception, so a program that only
/// computes and prints integers needs no more than the C library.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn integer_programs_leave_out_the_runtime() {
    use std::process::Command;
    let product =
        "fn product(n: i64): i64 { let p: i64 = 1; for (i in 1..n) { p = p * i; } return p; }\n";
    let uncaught = "print(product(20)); print(product(50));";
    let failure = "adesh runtime: unhandled exception (unwind rc=5): integer overflow\n";
    // `down` has a check of the stack, and too little of it in the end.
    let product = format!(
        "{product}fn down(n: i64): i64 {{ if (n == 0) {{ return 0; }} return down(n - 1) ^ down(0) ^ n; }}\n"
    );
    let endless = "adesh runtime: unhandled exception (unwind rc=5): stack overflow: too many nested calls in down\n";
    // What the program prints, how it ends, and whether it is small.
    for (main, output, error, small) in [
        ("print(down(1003));", "0\n", "", true),
        ("print(1); print(down(0 - 1));", "1\n", endless, true),
        ("print(product(20));", "121645100408832000\n", "", true),
        (uncaught, "121645100408832000\n", failure, true),
        (
            "try { print(product(50)); } catch (e) { print(e); } print(product(50));",
            "integer overflow\n",
            failure,
            false,
        ),
        (
            // No engine runs it when nothing catches the error.
            "defer { print(1); } print(product(50));",
            "",
            failure,
            false,
        ),
        (
            "let all = [20, 50]; for (n in all) { print(product(n)); }",
            "121645100408832000\n",
            failure,
            false,
        ),
        (
            "print(\"text\" + \"s\"); print(product(50));",
            "texts\n",
            failure,
            false,
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("sum.adesh");
        std::fs::write(&source, format!("{product}fn main() {{ {main} }}")).unwrap();
        for level in ["-O0", "-O2", "-O3"] {
            let exe = dir.path().join("sum");
            let built = Command::new(env!("CARGO_BIN_EXE_adesh"))
                .args(["build", level, "--no-cache", "-o"])
                .args([&exe, &source])
                .output()
                .unwrap();
            assert!(built.status.success(), "{level} {main}: {built:?}");
            let run = Command::new(&exe).output().unwrap();
            let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).unwrap();
            assert_eq!(text(&run.stdout), output, "{level} {main}");
            assert_eq!(text(&run.stderr), error, "{level} {main}");
            let code = if error.is_empty() { 0 } else { 101 };
            assert_eq!(run.status.code(), Some(code), "{level} {main}");
            let size = std::fs::metadata(&exe).unwrap().len();
            if small && level != "-O0" {
                assert!(size < 20_000, "{level} {main}: {size} bytes");
            }
        }
    }
}
