//! Compiler-grounded ADI diagnostics use the real Adesh frontend.

use adesh_ai::compiler::CompilerHost;
use adeshlang::cli::adi::AdeshCompilerHost;

#[test]
fn diagnose_accepts_simple_valid_source() {
    let host = AdeshCompilerHost;
    let src = r#"
fn add(a: i64, b: i64): i64 {
    return a + b;
}
"#;
    let report = host.diagnose_source(Some("add.adesh"), src);
    assert!(
        report.ok,
        "expected valid source, got {:?}",
        report.diagnostics
    );
}

#[test]
fn diagnose_reports_invalid_syntax() {
    let host = AdeshCompilerHost;
    let report = host.diagnose_source(Some("bad.adesh"), "fn (");
    assert!(!report.ok);
    assert!(!report.diagnostics.is_empty());
}

#[test]
fn inspect_ast_uses_real_parser() {
    let host = AdeshCompilerHost;
    let ast = host
        .inspect_ast(Some("add.adesh"), "fn add(a, b) { return a + b; }")
        .expect("parse");
    assert!(ast.contains("Function") || ast.contains("add"));
}
