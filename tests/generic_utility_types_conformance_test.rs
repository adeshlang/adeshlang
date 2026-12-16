use std::io::Write;
use std::process::Command;

fn run_tests(path: &std::path::Path) {
    let output = Command::new(env!("CARGO_BIN_EXE_adesh"))
        .args(["test", "--runtimes", "interp,njit,adesh-njit"])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn generic_utility_example_agrees_across_backends() {
    run_tests(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/examples/type_keyword/03_generic_utility_types.adesh"
    )));
}

#[test]
fn imported_type_keyword_suite_agrees_across_backends() {
    run_tests(std::path::Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/examples/type_keyword/tests/main.adesh"
    )));
}

#[test]
fn generic_defaults_and_returned_boolean_fields_agree_across_backends() {
    let mut file = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .unwrap();
    file.write_all(
        br#"
type Flags = { enabled: bool };
fn flags(value: bool): Flags { return { enabled: value }; }
fn identity<T>(value: T, unused: int = 10): T { return value; }
test fn roundtrip() {
    assert_eq(identity(42), 42);
    assert_eq(identity<string>("hello"), "hello");
    let off = flags(false);
    let enabled = flags(true);
    assert_eq(off.enabled, false);
    assert_eq(enabled.enabled, true);
    assert_eq(type(off.enabled), "boolean");
    if (off.enabled) { assert(false, "false field entered branch"); }
    if (enabled.enabled) {} else { assert(false, "true field skipped branch"); }
}
"#,
    )
    .unwrap();
    file.flush().unwrap();
    run_tests(file.path());
}

#[test]
fn erased_alias_arguments_preserve_concrete_nominal_checks() {
    use adeshlang::parsing::hir::HirType;
    use adeshlang::parsing::hir_type_verify::types_compatible;
    let alias = |name: &str| HirType::Class(name.into());
    assert!(types_compatible(&alias("Box<any>"), &alias("Box<int>")));
    assert!(types_compatible(&alias("Box<int>"), &alias("Box<any>")));
    assert!(types_compatible(
        &alias("Pair<Box<any>, string>"),
        &alias("Pair<Box<int>, string>")
    ));
    assert!(!types_compatible(&alias("Box<string>"), &alias("Box<int>")));
    assert!(!types_compatible(&alias("Box<any>"), &alias("Other<int>")));
    assert!(!types_compatible(
        &alias("Pair<any, string>"),
        &alias("Pair<int, int>")
    ));
    assert!(!types_compatible(
        &alias("Pair<any, string>"),
        &alias("Pair<int>")
    ));
}

#[test]
fn generic_alias_argument_mismatches_are_rejected_by_ast_checker() {
    for call in ["same(int_box, str_box)", "access<string>(int_box)"] {
        let mut file = tempfile::Builder::new()
            .suffix(".adesh")
            .tempfile()
            .unwrap();
        write!(
            file,
            r#"
type Box<T> = {{ value: T }};
fn same<T>(left: Box<T>, right: Box<T>): T {{ return left.value; }}
fn access<T>(value: Box<T>): T {{ return value.value; }}
test fn invalid() {{
    let int_box: Box<int> = {{ value: 42 }};
    let str_box: Box<string> = {{ value: "hello" }};
    {call};
}}
"#
        )
        .unwrap();
        file.flush().unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_adesh"))
            .args(["test", "--runtimes", "njit,adesh-njit"])
            .arg(file.path())
            .output()
            .unwrap();
        let report = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!output.status.success(), "{call}: {report}");
        assert!(report.contains("E0308"), "{call}: {report}");
    }
}

#[test]
fn optional_strings_distinguish_missing_empty_and_present_values() {
    let mut file = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .unwrap();
    file.write_all(
        br#"
type Response<T> = { payload: T, error?: string };
fn response<T>(value: T): Response<T> {
    return { payload: value };
}
fn with_error<T>(value: T, message: string): Response<T> {
    return { payload: value, error: message };
}
test fn optional_values() {
    let missing = response(42);
    assert_eq(missing.error, null);
    assert_eq(null, missing.error);
    assert_eq(type(missing.error), "null");
    let empty = with_error("data", "");
    assert_eq(empty.error, "");
    assert_ne(empty.error, null);
    let present = with_error(7, "failed");
    assert_eq(present.error, "failed");
    assert_eq(type(present.error), "string");
    assert_ne(present.error, null);
    assert_eq(response("hello").payload, "hello");
    assert_eq(response(0).payload, 0);
}
"#,
    )
    .unwrap();
    file.flush().unwrap();
    run_tests(file.path());
}

fn lower(source: &str) -> adeshlang::parsing::hir::HirModule {
    let tokens = adeshlang::parsing::lexer::Lexer::new(source)
        .tokenize()
        .unwrap();
    let mut parser = adeshlang::parsing::parser::Parser::new(tokens, None);
    let ast = parser.parse_program().unwrap();
    adeshlang::parsing::hir_lower::ast_to_hir(&ast, true).unwrap()
}

#[test]
fn only_declared_generic_parameters_use_dynamic_types() {
    use adeshlang::parsing::hir::HirType;
    let module = lower(
        r#"
type Token = { name: string };
fn identity<T>(value: T, token: Token): T { return value; }
fn concrete(value: string): string { return value; }
"#,
    );
    let generic = module
        .functions
        .iter()
        .find(|f| f.name == "identity")
        .unwrap();
    assert_eq!(generic.params[0].1, Some(HirType::Any));
    assert_eq!(generic.params[1].1, Some(HirType::Class("Token".into())));
    assert_eq!(generic.ret_type, Some(HirType::Any));
    let concrete = module
        .functions
        .iter()
        .find(|f| f.name == "concrete")
        .unwrap();
    assert_eq!(concrete.params[0].1, Some(HirType::String));
    assert_eq!(concrete.ret_type, Some(HirType::String));
}

#[test]
fn concrete_argument_mismatches_are_still_rejected() {
    let module = lower(
        r#"
fn typed<T>(value: T, message: string) {}
fn main() { typed(1, 2); }
"#,
    );
    let errors = adeshlang::parsing::hir_type_verify::verify_hir_module(&module).unwrap_err();
    assert!(errors.iter().any(|error| {
        error.code == "HIR-T016" && error.message.contains("argument 2 to `typed`")
    }));
}
