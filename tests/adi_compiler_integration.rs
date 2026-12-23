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
fn inspect_lir_vir_and_cfg_use_real_compiler() {
    let host = AdeshCompilerHost;
    let src = "fn add(a: i64, b: i64): i64 {\n    return a + b;\n}\n";
    let lir = host.inspect_lir(Some("add.adesh"), src).expect("lir");
    assert!(lir.contains("add") || lir.contains("Lir"));
    let vir = host.inspect_vir(Some("add.adesh"), src).expect("vir");
    assert!(!vir.is_empty());
    let cfg = host.inspect_cfg(Some("add.adesh"), src).expect("cfg");
    assert!(cfg.contains("bb") || cfg.contains("function"));
    let trace = host.trace_pipeline(Some("add.adesh"), src).expect("trace");
    assert!(trace.contains("ast:"));
    assert!(trace.contains("mir:"));
    let ssa = host.inspect_ssa(Some("add.adesh"), src).expect("ssa");
    assert!(ssa.contains("compiler fact: VIR SSA"));
    assert!(ssa.contains("fn add") || ssa.contains("add"));
    let optimized = host
        .inspect_optimize(Some("add.adesh"), src)
        .expect("optimize");
    assert!(optimized.contains("compiler fact: native optimization"));
    let allocated = host
        .inspect_regalloc(Some("add.adesh"), src)
        .expect("regalloc");
    assert!(allocated.contains("compiler fact: register allocation"));
    let linked = host.inspect_link(Some("add.adesh"), src).expect("link");
    assert!(linked.contains("compiler fact: object emission"));
}

#[test]
fn inspect_ast_uses_real_parser() {
    let host = AdeshCompilerHost;
    let ast = host
        .inspect_ast(Some("add.adesh"), "fn add(a, b) { return a + b; }")
        .expect("parse");
    assert!(ast.contains("Function") || ast.contains("add"));
}

#[test]
fn diagnose_reports_use_after_move() {
    let host = AdeshCompilerHost;
    let src = r#"
    fn consume(v: [int]) {
        print(v);
    }
    fn main() {
        let x = [1, 2, 3];
        consume(x);
        consume(x);
    }
    "#;
    let report = host.diagnose_source(Some("move.adesh"), src);
    assert!(
        !report.ok,
        "use-after-move should be rejected: {:?}",
        report
    );
    let blob = format!("{report:?}").to_ascii_lowercase();
    assert!(
        blob.contains("move") || blob.contains("own") || blob.contains("borrow"),
        "expected ownership diagnostic, got {report:?}"
    );
}

#[test]
fn diagnose_accepts_class_example() {
    let host = AdeshCompilerHost;
    let src = r#"
class Person {
    Person(name) {
        this.name = name;
    }
    fn greet() {
        print("Hello, my name is", this.name);
    }
}
let p = new Person("Ajay");
p.greet();
"#;
    let report = host.diagnose_source(Some("class.adesh"), src);
    assert!(
        report.ok,
        "class example should compile, got {:?}",
        report.diagnostics
    );
}

#[test]
fn inspect_hir_and_mir_from_real_compiler() {
    let host = AdeshCompilerHost;
    let src = "fn add(a, b) { return a + b; }";
    let hir = host.inspect_hir(Some("add.adesh"), src).expect("hir");
    let mir = host.inspect_mir(Some("add.adesh"), src).expect("mir");
    assert!(!hir.is_empty());
    assert!(!mir.is_empty());
}
