//! Documented type-overload boundary for compiled methods.

#[test]
fn equal_arity_type_overloads_fail_loudly() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("overloads.adesh");
    let output = dir.path().join("overloads");
    std::fs::write(
        &source,
        "class C { fn f(x: int) { return 1; } fn f(x: string) { return 2; } } print(new C().f(1));",
    )
    .unwrap();
    let build = std::process::Command::new(env!("CARGO_BIN_EXE_adesh"))
        .args(["build", "--fast", "--quiet"])
        .arg(&source)
        .arg("-o")
        .arg(&output)
        .output()
        .unwrap();
    assert!(!build.status.success());
    assert!(
        String::from_utf8_lossy(&build.stderr).contains("duplicate method `f`"),
        "{}",
        String::from_utf8_lossy(&build.stderr)
    );
    assert!(!output.exists());
}
