//! The same program must behave the same on every engine: the interpreter, the
//! Cranelift JIT, the Adesh JIT and AOT executables.

use std::path::Path;
use std::process::{Command, Output};

const JIT_AND_INTERPRETER: [&[&str]; 3] = [
    &["run", "--backend=interpreter", "--quiet"],
    &["run", "--njit", "--quiet"],
    &["run", "--adesh-njit", "--quiet"],
];

fn adesh() -> Command {
    Command::new(env!("CARGO_BIN_EXE_adesh"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .replace("\r\n", "\n")
        .trim()
        .to_string()
}

/// Run `source` on every engine; yields the engine name and its output.
fn on_every_engine(source: &str) -> Vec<(String, Output)> {
    let dir = tempfile::tempdir().expect("tempdir");
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, source).unwrap();
    let mut runs: Vec<(String, Output)> = JIT_AND_INTERPRETER
        .iter()
        .map(|args| {
            let output = adesh().args(*args).arg(&program).output().unwrap();
            (args[1].to_string(), output)
        })
        .collect();
    for opt in ["-O0", "-O2", "-O3"] {
        runs.push((
            format!("aot {opt}"),
            build_and_run(&program, dir.path(), opt),
        ));
    }
    runs
}

fn build_and_run(program: &Path, dir: &Path, opt: &str) -> Output {
    let exe = dir.join(format!("program{opt}{}", std::env::consts::EXE_SUFFIX));
    let build = adesh()
        .arg("build")
        .arg(program)
        .arg(opt)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "aot build {opt} failed:\n{}\n{}",
        text(&build.stdout),
        text(&build.stderr)
    );
    Command::new(&exe).output().unwrap()
}

#[track_caller]
fn assert_prints(source: &str, expected: &str) {
    for (engine, output) in on_every_engine(source) {
        assert_eq!(
            text(&output.stdout),
            expected,
            "{engine} printed the wrong output; stderr:\n{}",
            text(&output.stderr)
        );
        assert!(output.status.success(), "{engine}: {:?}", output.status);
    }
}

/// The program must stop with `message` after printing `before`.
#[track_caller]
fn assert_fails(source: &str, before: &str, message: &str) {
    for (engine, output) in on_every_engine(source) {
        let all = format!("{}\n{}", text(&output.stdout), text(&output.stderr));
        assert!(!output.status.success(), "{engine} succeeded:\n{all}");
        assert!(all.contains(message), "{engine} lacks `{message}`:\n{all}");
        assert!(all.contains(before), "{engine} lacks `{before}`:\n{all}");
        assert!(!all.contains("UNREACHABLE"), "{engine} ran on:\n{all}");
    }
}

/// `probe` runs with `a` (three elements) and `i` in scope, once per index.
fn index_program(array: &str, probe: &str) -> String {
    let mut source = String::new();
    for (k, index) in ["-1", "3", "4", "9223372036854775807"].iter().enumerate() {
        source.push_str(&format!(
            "fn probe{k}() {{\n  let a = {array};\n  let i: i64 = {index};\n  \
             try {{ {probe} print(\"ok\"); }} catch (e) {{ print(\"error\"); }}\n  \
             print(len(a));\n}}\nprobe{k}();\n"
        ));
    }
    source
}

const ELEMENT_TYPES: [(&str, &str, &str); 4] = [
    ("[1, 2, 3]", "9", "3"),
    ("[1.5, 2.5, 3.25]", "9.5", "3.25"),
    ("[\"a\", \"b\", \"c\"]", "\"z\"", "c"),
    ("[[1], [2], [3]]", "[9]", "[3]"),
];

#[test]
fn array_reads_outside_the_array_are_errors() {
    // Reading counts a negative index from the end; everything else fails.
    let mut source = String::new();
    let mut expected = String::new();
    for (n, (array, _, last)) in ELEMENT_TYPES.iter().enumerate() {
        source.push_str(
            &index_program(array, "let x = a[i]; print(x);").replace("probe", &format!("read{n}_")),
        );
        expected.push_str(&format!("{last}\nok\n3\n{}", "error\n3\n".repeat(3)));
    }
    assert_prints(&source, expected.trim());
}

#[test]
fn array_writes_outside_the_array_are_errors() {
    let mut source = String::new();
    for (n, (array, value, _)) in ELEMENT_TYPES.iter().enumerate() {
        source.push_str(
            &index_program(array, &format!("a[i] = {value};"))
                .replace("probe", &format!("write{n}_")),
        );
    }
    assert_prints(&source, "error\n3\n".repeat(16).trim());
}

#[test]
fn nested_arrays_check_every_level() {
    assert_prints(
        r#"
fn read(i: i64, j: i64) { let g = [[1, 2], [3]]; try { print(g[i][j]); } catch (e) { print("error"); } }
fn write(i: i64, j: i64) { let g = [[1, 2], [3]]; try { g[i][j] = 9; } catch (e) { print("error"); } print(g); }
read(0, 1); read(1, 1); read(2, 0);
write(0, 1); write(1, 1); write(2, 0);
"#,
        "2\nerror\nerror\n[[1, 9], [3]]\nerror\n[[1, 2], [3]]\nerror\n[[1, 2], [3]]",
    );
}

#[test]
fn an_uncaught_index_error_stops_the_program() {
    assert_fails(
        "fn f(i: i64) -> i64 { let a = [1, 2]; return a[i]; }\nprint(\"start\");\nlet x = f(2);\nprint(\"UNREACHABLE\");",
        "start",
        "index out of bounds",
    );
    assert_fails(
        "let a = [1, 2]; let i = -1; print(\"start\"); a[i] = 5; print(\"UNREACHABLE\");",
        "start",
        "negative index not supported",
    );
}

/// The Adesh JIT used to run on after a callee threw.
#[test]
fn an_exception_stops_every_caller() {
    assert_fails(
        "fn f(x: i64) -> i64 { if (x > 1) { throw \"boom\"; } return x; }\n\
         fn g(x: i64) -> i64 { let y = f(x); print(\"UNREACHABLE\"); return y; }\n\
         print(\"start\"); g(5); print(\"UNREACHABLE\");",
        "start",
        "boom",
    );
    assert_prints(
        "fn f(x: i64) -> i64 { if (x > 1) { throw \"boom\"; } return x; }\n\
         fn g(x: i64) -> i64 { let y = f(x); return y + 1; }\n\
         try { print(g(1)); print(g(2)); print(\"UNREACHABLE\"); } catch (e) { print(\"caught\"); }\n\
         print(\"after\");",
        "2\ncaught\nafter",
    );
}

#[test]
fn strings_are_indexed_by_character() {
    assert_prints(
        r#"
let s = "héllo wörld"; let n = 0; let i = 0;
while (i < 11) { if (s[i] == "l") { n = n + 1; } i = i + 1; }
print(n); print(s[1]); print(s[-1]); let c = s[7]; print(c + "!");
let k = 11; try { print(s[k]); } catch (e) { print("error"); }
"#,
        "3\né\nd\nö!\nerror",
    );
}

/// Elements exact at `f32` are stored that way; typed reads must widen them.
#[test]
fn float_elements_read_back_at_their_static_type() {
    assert_prints(
        r#"
let a = [1.5, 2.5, 3.5]; let i = 1; print(a[i]); print(a[i] + 1.0);
let f: [f64] = [1.5, 2.0]; f[0] = 0.25; print(f[0] + f[1]);
"#,
        "2.5\n3.5\n2.25",
    );
    assert_prints(
        "let f: [f64] = [1.5, 2.0]; let a = f[0]; let b = f[1]; print(a + b);\n\
         fn s(q: [f64]) -> f64 { return q[0] + q[1]; }\nprint(s(f));",
        "3.5\n3.5",
    );
}

#[test]
fn a_missing_key_reads_as_null() {
    assert_prints(
        r#"let o = {x: 1, s: "q"}; print(o["y"]); print(o["x"]); print(o["s"]); let z = o["y"]; print(z == null);"#,
        "null\n1\nq\ntrue",
    );
}

#[test]
fn typed_array_literals_are_range_checked() {
    assert_prints(
        r#"let a: [u8] = [1, 255]; print(a); let g: [[i64]] = [[1, 2], [3]]; g[1][0] = 9; print(g[1][0]);"#,
        "[1, 255]\n9",
    );
    assert_fails(
        "print(\"start\"); let a: [u8] = [1, 300]; print(\"UNREACHABLE\");",
        "",
        "out of range for u8",
    );
}

/// The interpreter computes these in `f64`, so only compiled engines are exact.
#[test]
fn large_integer_literals_are_exact_in_compiled_code() {
    let source = "let y: i64 = 9007199254740993; print(y - 1);\n\
                  fn f(q: i64) -> i64 { return q - 7; }\n\
                  print(f(9223372036854775807));\n\
                  fn g() -> i64 { return -9223372036854775808; }\nprint(g() + 1);";
    for (engine, output) in on_every_engine(source).into_iter().skip(1) {
        assert_eq!(
            text(&output.stdout),
            "9007199254740992\n9223372036854775800\n-9223372036854775807",
            "{engine}: {}",
            text(&output.stderr)
        );
    }
}

/// These names used to replace libc's in the executable, so `print` called the
/// program's own `write` until the stack ran out.
#[test]
fn functions_may_share_a_name_with_libc() {
    assert_prints(
        "fn write(x: i64) -> i64 { print(x); return x; }\n\
         fn free(x: i64) -> i64 { return x + 1; }\nprint(write(free(1)));",
        "2\n2",
    );
}
