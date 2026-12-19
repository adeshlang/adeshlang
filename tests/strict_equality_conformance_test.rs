use std::path::Path;
use std::process::Command;

fn check_program(path: &Path, expected: &[&str], engine: Option<&str>) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_adesh"));
    command
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .arg("run")
        .arg(path);
    if let Some(engine) = engine {
        command.arg(engine);
    }
    let output = command.output().expect("run adesh");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{engine:?}:\n{stdout}\n{stderr}");
    let actual: Vec<_> = stdout
        .lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty() && !line.contains("Interpreter ready") && !line.starts_with("[engine]")
        })
        .collect();
    assert_eq!(actual, expected, "{engine:?}:\n{stderr}");
}

#[test]
fn strict_equality_example_matches_in_all_engines() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/operators/strict_equality.adesh");
    let expected = [
        "typeof a: u8",
        "typeof b: string",
        "a==b: false",
        "a===b: false",
        "x==y: true",
        "x===y: false",
        "x===z: false",
        "s1==s2: true",
        "s1===s2: true",
        "n1==n2: false",
        "n1===n2: false",
        "t===1: false",
        "t==1: true",
    ];
    for engine in [None, Some("--njit"), Some("--adesh-njit")] {
        check_program(&path, &expected, engine);
    }
}

#[test]
fn numeric_types_assignments_and_comparison_variants() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("numeric_equality.adesh");
    std::fs::write(
        &path,
        r#"
let a = 2;
print("initial:", typeof a, a);
a = 255;
print("u8 max:", typeof a, a);
a = 256;
print("u16:", typeof a, a);
a = 65536;
print("u32:", typeof a, a);
a = -1;
print("i8:", typeof a, a);
a = -129;
print("i16:", typeof a, a);
let f = 1.5;
print("float:", typeof f, f);
let u: u8 = 2;
let i: i16 = 2;
print("same:", u === u, i === i, u !== u);
print("width:", u == i, u === i, u !== i);
print("literal:", u === 2, u !== 2);
print("bool:", true == 1, false == 0, true === 1, false !== 0);
let x = [1, 2];
let y = [1, 2];
let z = [1, 3];
print("arrays:", x == y, x != y, x === y, x !== y, x == z);
print("identity:", x === x, (x) === (x), x !== x);
print("nested:", [[1], [2]] == [[1], [2]], [[1]] != [[2]]);
"#,
    )
    .unwrap();
    let expected = [
        "initial: u8 2",
        "u8 max: u8 255",
        "u16: u16 256",
        "u32: u32 65536",
        "i8: i8 -1",
        "i16: i16 -129",
        "float: f64 1.5",
        "same: true true false",
        "width: true false true",
        "literal: true false",
        "bool: true true false true",
        "arrays: true false false true false",
        "identity: true true false",
        "nested: true true",
    ];
    for engine in [None, Some("--njit"), Some("--adesh-njit")] {
        check_program(&path, &expected, engine);
    }
}
