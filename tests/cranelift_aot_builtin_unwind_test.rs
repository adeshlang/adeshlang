//! Cranelift AOT links its runtime through the built-in linker.

#[test]
fn builtin_linker_resolves_runtime_unwind_imports() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("unwind.adesh");
    let output = dir.path().join(if cfg!(windows) {
        "unwind.exe"
    } else {
        "unwind"
    });
    std::fs::write(
        &source,
        "fn boom() { throw \"x\"; } fn main() { try { boom(); } catch (e) { print(\"caught\", e); } } main();",
    )
    .unwrap();
    let build = std::process::Command::new(env!("CARGO_BIN_EXE_adesh"))
        .args(["build", "--codegen=cranelift", "--fast", "--quiet"])
        .arg(&source)
        .arg("-o")
        .arg(&output)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let run = std::process::Command::new(&output).output().unwrap();
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&run.stdout), "caught x\n");
}
