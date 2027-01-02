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

/// Run `source` on every engine; yields the engine name and its output. The
/// engines run side by side: linking takes most of the time.
fn on_every_engine(source: &str) -> Vec<(String, Output)> {
    let dir = tempfile::tempdir().expect("tempdir");
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, source).unwrap();
    let (dir, program) = (dir.path(), program.as_path());
    std::thread::scope(|scope| {
        let mut runs = Vec::new();
        for args in JIT_AND_INTERPRETER {
            let run = move || adesh().args(args).arg(program).output().unwrap();
            runs.push((args[1].to_string(), scope.spawn(run)));
        }
        for opt in ["-O0", "-O2", "-O3"] {
            let run = move || build_and_run(program, dir, opt);
            runs.push((format!("aot {opt}"), scope.spawn(run)));
        }
        runs.into_iter()
            .map(|(engine, run)| match run.join() {
                Ok(output) => (engine, output),
                Err(panic) => std::panic::resume_unwind(panic),
            })
            .collect()
    })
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
    let mut failures = Vec::new();
    for (engine, output) in on_every_engine(source) {
        let stdout = text(&output.stdout);
        if !output.status.success() || stdout != expected {
            failures.push(format!(
                "{engine} exited with {} and printed {stdout:?}, expected {expected:?}; stderr:\n{}",
                output.status, text(&output.stderr)
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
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
         fn read(x: i64) -> i64 { return x + 1; }\nprint(write(read(1)));",
        "2\n2",
    );
}

/// Integer arithmetic is checked in every width, and the error can be caught.
#[test]
fn integer_overflow_is_an_error() {
    let mut source = String::new();
    let mut expected = Vec::new();
    for (k, (ty, op, fits, fails)) in [
        (
            "i64",
            "+",
            "9223372036854775806, 1",
            "9223372036854775807, 1",
        ),
        (
            "i64",
            "-",
            "0, 9223372036854775807",
            "-9223372036854775807, 2",
        ),
        (
            "i64",
            "*",
            "4611686018427387903, 2",
            "4611686018427387904, 2",
        ),
        ("i32", "+", "2147483646, 1", "2147483647, 1"),
        ("i32", "*", "46340, 46340", "46341, 46341"),
        ("i16", "-", "-32767, 1", "-32768, 1"),
        ("i8", "*", "-64, 2", "-64, 3"),
        ("u8", "+", "254, 1", "255, 1"),
        ("u8", "-", "5, 5", "5, 6"),
        ("u32", "*", "65535, 65537", "65536, 65536"),
        ("u64", "-", "7, 7", "7, 8"),
    ]
    .iter()
    .enumerate()
    {
        source.push_str(&format!(
            "fn op{k}(a: {ty}, b: {ty}) -> {ty} {{ return a {op} b; }}\nprint(op{k}({fits}));\n\
             try {{ print(op{k}({fails})); }} catch (e) {{ print(\"error\"); }}\n"
        ));
        expected.push(
            [
                "9223372036854775807\nerror",
                "-9223372036854775807\nerror",
                "9223372036854775806\nerror",
                "2147483647\nerror",
                "2147395600\nerror",
                "-32768\nerror",
                "-128\nerror",
                "255\nerror",
                "0\nerror",
                "4294967295\nerror",
                "0\nerror",
            ][k],
        );
    }
    assert_prints(&source, &expected.join("\n"));
}

/// The optimizer folds constants, and must not fold the error away. A result
/// that is never used still overflows.
#[test]
fn folding_and_dead_code_keep_the_overflow_error() {
    assert_prints(
        "fn folded() -> i64 { let a: i64 = 9223372036854775807; let b: i64 = 1; return a + b; }\n\
         fn unused(a: i32) -> i32 { let b: i32 = a * 3; return 1; }\n\
         fn in_loop(n: i64) -> i64 { let s: i64 = 1; for (i in 0..n) { s = s * 3; } return s; }\n\
         try { print(folded()); } catch (e) { print(\"folded\"); }\n\
         try { print(unused(2000000000)); } catch (e) { print(\"unused\"); }\n\
         print(in_loop(39));\n\
         try { print(in_loop(40)); } catch (e) { print(\"loop\"); }",
        "folded\nunused\n4052555153018976267\nloop",
    );
}

#[test]
fn an_uncaught_overflow_stops_the_program() {
    assert_fails(
        "fn add(a: i64, b: i64) -> i64 { return a + b; }\nprint(\"start\");\n\
         print(add(9223372036854775807, 1));\nprint(\"UNREACHABLE\");",
        "start",
        "overflow",
    );
}

#[test]
fn wrapping_and_saturating_arithmetic_is_explicit() {
    assert_prints(
        "let a: u8 = 255; print(a.wrapping_add(1), a.saturating_add(1), a.wrapping_mul(2));\n\
         let b: i8 = -128; print(b.wrapping_sub(1), b.saturating_sub(1), b.saturating_mul(-1));\n\
         let c: i64 = 9223372036854775807;\n\
         print(c.wrapping_add(1), c.saturating_add(1), c.wrapping_mul(3), c.saturating_mul(-3));\n\
         let d: u64 = 5; print(d.saturating_sub(6), d.wrapping_sub(6));\n\
         let h: u32 = 2166136261;\n\
         for (i in 0..5) { h = h.wrapping_mul(16777619); h = h ^ i; }\nprint(h);\n\
         class Acc { fn wrapping_add(x) { return x + 100; } }\n\
         let own = new Acc(); print(own.wrapping_add(1));",
        "0 255 254\n127 -128 127\n\
         -9223372036854775808 9223372036854775807 9223372036854775805 -9223372036854775808\n\
         0 18446744073709551615\n506400775\n101",
    );
}

/// The Cranelift JIT still truncates floats passed to untyped parameters, and
/// has a few differences named where they matter.
const WITHOUT_CRANELIFT_JIT: &str = "--njit";
/// The JITs return 0 from functions without a result, and copy instances that
/// they read from a container.
const WITHOUT_JITS: &str = "--njit --adesh-njit";

#[track_caller]
fn assert_prints_except(skipped: &str, source: &str, expected: &str) {
    for (engine, output) in on_every_engine(source) {
        if !skipped.split(' ').any(|skipped| skipped == engine) {
            assert_eq!(
                text(&output.stdout),
                expected,
                "{engine} printed the wrong output; stderr:\n{}",
                text(&output.stderr)
            );
        }
    }
}

#[test]
fn integer_division_checks_its_divisor() {
    assert_prints(
        "fn d(a: i64, b: i64) -> i64 { return a / b; }\n\
         fn m(a: i64, b: i64) -> i64 { return a % b; }\n\
         try { print(d(1, 0)); } catch (e) { print(\"error\"); }\n\
         try { print(m(1, 0)); } catch (e) { print(\"error\"); }\n\
         let least: i64 = -9223372036854775807 - 1;\n\
         try { print(d(least, -1)); } catch (e) { print(\"error\"); }\n\
         print(d(6, 3), m(7, 3));",
        "error\nerror\nerror\n2 1",
    );
}

/// Untyped operands carry their type at run time.
#[test]
fn untyped_operands_keep_their_type() {
    assert_prints_except(
        WITHOUT_CRANELIFT_JIT,
        "fn mul(a, c) { return a * c; } fn less(a, b) { return a < b; }\n\
         fn sum(a, b) { return a + b; }\n\
         print(mul(50, 1.5) == 75, mul(2, 3), sum(1, 2), sum(0.5, 2), sum(\"a\", \"b\"));\n\
         print(less(1, 2.5), less(3, 2.5), less(3, 2));",
        "true 6 3 2.5 ab\ntrue false false",
    );
}

#[test]
fn float_parameters_convert_integer_arguments() {
    assert_prints(
        "fn mul(a: f64, c: f64) -> f64 { return a * c; }\n\
         fn half(a: f32) -> f32 { return a / 2.0; }\n\
         print(mul(2, 1.25), mul(0.5, 5)); print(half(3), half(1.5));",
        "2.5 2.5\n1.5 0.75",
    );
}

/// Inlined calls once moved their arguments over values that were still live.
#[test]
fn neighbouring_calls_keep_their_arguments_apart() {
    assert_prints(
        "fn half(a: f32) -> f32 { return a / 2.0; }\nfn twice(a: i64) -> i64 { return a * 2; }\n\
         print(half(1.5), half(3), twice(4), twice(5)); print(half(5), twice(6), half(7));",
        "0.75 1.5 8 10\n2.5 12 3.5",
    );
}

#[test]
fn truth_is_the_same_everywhere() {
    assert_prints(
        "fn t(v) { return v ? \"T\" : \"F\"; }\n\
         print(t(\"a\"), t(\"\"), t(0), t(2), t(null), t([]), t([1]), t(true), t(false));",
        "T F F T F F T T F",
    );
}

#[test]
fn float_fields_and_methods_keep_their_value() {
    assert_prints_except(
        WITHOUT_CRANELIFT_JIT,
        "class P { constructor(x: f64) { self.x = x; } fn add(d: f64) { self.x = self.x + d; } }\n\
         let p = new P(1.5); print(p.x); p.add(1); print(p.x);\n\
         class M { static fn sq(x: f64) -> f64 { return x * x; } }\nprint(M.sq(1.5), M.sq(2.5));",
        "1.5\n2.5\n2.25 6.25",
    );
}

/// `pop` returns the element it removes, and fails when there is none.
#[test]
fn pop_returns_the_removed_element() {
    assert_prints(
        "let a = [1, 2, 3]; let last = a.pop(); print(last, a.len()); print(a.pop(0), a);\n\
         try { print(a.pop(9)); } catch (e) { print(\"error\"); }\n\
         let empty = []; try { print(empty.pop()); } catch (e) { print(\"error\"); }\n\
         print(a.remove(0), a);",
        "3 2\n1 [2]\nerror\nerror\n[] []",
    );
}

/// Changing a container inside another one changes the original.
#[test]
fn nested_containers_change_in_place() {
    assert_prints(
        "class S { constructor() { self.items = []; } fn add(x) { self.items.push(x); }\n\
           fn size() { return self.items.len(); } }\n\
         let s = new S(); s.add(4); s.add(5); print(s.size(), s.items);\n\
         let o = { xs: [1, 2], m: { a: 1 } };\n\
         o.xs.push(3); o.xs[0] = 9; o.m.a = 5; print(o.xs, o.m.a);\n\
         let a = [[1], [2]]; a[0].push(7); a[1][0] = 8; print(a);\n\
         struct P { x: i64, y: i64 }\n\
         let ps = [P { x: 1, y: 2 }, P { x: 3, y: 4 }]; ps[0].x = 10; print(ps[0].x, ps[1].x);",
        "2 [4, 5]\n[9, 2, 3] 5\n[[1, 7], [8]]\n10 3",
    );
}

#[test]
fn an_untyped_string_can_be_returned() {
    assert_prints(
        "fn describe(v): string { if v == null { return \"nothing\"; }\n\
           if typeof v == \"string\" { return v; } return \"other\"; }\n\
         print(describe(null), describe(\"hi\"), describe(5));",
        "nothing hi other",
    );
}

/// An exception may leave a function that the runtime calls: a function value,
/// or the callback of an array method.
#[test]
fn callbacks_can_throw() {
    assert_prints(
        "let f = fn(x) { if x > 1 { throw \"boom\"; } return x; };\n\
         try { print(f(1)); print(f(2)); } catch (e) { print(\"caught\", e); }\n\
         let g = fn(x) { let b = [1]; return b[x]; };\n\
         try { print(g(0)); print(g(2)); } catch (e) { print(\"caught\"); }\n\
         fn outer(h) { let r = h(5); return r; }\n\
         try { print(outer(f)); } catch (e) { print(\"caught\", e); }\n\
         let a = [1, 2, 3];\n\
         print(a.map(fn(x) { return x * 2; }), a.filter(fn(x) { return x > 1; }));\n\
         print(a.reduce(fn(s, x) { return s + x; }, 0));\n\
         try { print(a.map(f)); } catch (e) { print(\"map\", e); }\n\
         try { print(a.filter(f)); } catch (e) { print(\"filter\", e); }\n\
         try { a.forEach(fn(x) { if x == 2 { throw \"stop\"; } print(x); }); }\n\
         catch (e) { print(\"forEach\", e); }\n\
         try { print(a.reduce(fn(s, x) { if x == 3 { throw \"sum\"; } return s + x; }, 0)); }\n\
         catch (e) { print(\"reduce\", e); }\n\
         print(\"end\");",
        "1\ncaught boom\n1\ncaught\ncaught boom\n[2, 4, 6] [2, 3]\n6\nmap boom\nfilter boom\n\
         1\nforEach stop\nreduce sum\nend",
    );
}

#[test]
fn callbacks_receive_floats() {
    assert_prints_except(
        WITHOUT_CRANELIFT_JIT,
        "let x: [f64] = [1.25, 2.6, 0.1];\n\
         fn twice(v: f64) -> f64 { return v * 2.0; }\n\
         print(x.map((v) => v * 2.0)); print(x.map((v) => v)); print(x.filter((v) => v > 1.0));\n\
         print(x.reduce((a, b) => a + b, 0.0)); x.forEach((v) => { print(v); });\n\
         print(x.map((v: f64) => v * 2.0)); print(x.map(twice));\n\
         print(x.reduce((a: f64, b: f64) => a + b, 0.0));\n\
         let triple = (v: f64) => v * 3.0; print(triple(1.5));\n\
         let same = twice; print(same(1.25));\n\
         let y: [f32] = [1.25, 2.75]; print(y.map((v: f32) => v * 2.0));",
        "[2.5, 5.2, 0.2]\n[1.25, 2.6, 0.1]\n[1.25, 2.6]\n3.95\n1.25\n2.6\n0.1\n\
         [2.5, 5.2, 0.2]\n[2.5, 5.2, 0.2]\n3.95\n4.5\n2.5\n[2.5, 5.5]",
    );
}

#[test]
fn an_uncaught_exception_in_a_callback_stops_the_program() {
    assert_fails(
        "print(\"start\"); [1, 2].map(fn(x) { throw \"boom\"; }); print(\"UNREACHABLE\");",
        "start",
        "boom",
    );
}

/// The runtime used to panic when it could not write, which ends the program
/// in builds with `panic = "abort"`.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_write_does_not_stop_the_program() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, "print(\"lost\"); print([1, 2]); print(1.5);").unwrap();
    build_and_run(&program, dir.path(), "-O2");
    let full = std::fs::File::options().write(true).open("/dev/full");
    let output = Command::new(dir.path().join("program-O2"))
        .stdout(full.unwrap())
        .output()
        .unwrap();
    assert_eq!(text(&output.stderr), "");
    assert!(output.status.success(), "{:?}", output.status);
}

#[test]
fn remainder_follows_the_operand_types() {
    assert_prints(
        r#"
fn f(a: f64, b: f64) -> f64 { return a % b; }
fn s(a: f32, b: f32) -> f32 { return a % b; }
fn i(a: i64, b: i64) -> i64 { return a % b; }
print(f(7.5, 2.0), f(-7.5, 2.0), s(5.5, 1.5));
let n: i64 = 7;
print(n % 2.5);
let low: i64 = -9223372036854775807;
print(i(low - 1, -1), i(7, -1), i(-7, 3), i(7, -2));
try { print(i(7, 0)); } catch (e) { print("caught"); }
"#,
        "1.5 -1.5 1.0\n2.0\n0 0 -1 1\ncaught",
    );
}

#[test]
fn large_integer_literals_keep_their_value() {
    assert_prints(
        r#"
print(9007199254740993 + 1);
print(-9223372036854775806 - 1);
let x = 1152921504606846976;
print(x, -x, x - 5, x * 2);
let y: i64 = 4611686018427387904;
let one: i64 = 1;
print(y + one);
"#,
        "9007199254740994\n-9223372036854775807\n1152921504606846976 -1152921504606846976 1152921504606846971 2305843009213693952\n4611686018427387905",
    );
}

#[test]
fn zero_is_an_index_in_untyped_code() {
    assert_prints(
        r#"
let h = fn(x) { let b = [4, 5]; return b[x]; };
fn k(x) { let b = [4, 5]; return b[x]; }
print(h(1), h(0), k(0));
"#,
        "5 4 4",
    );
}

/// `f32` combined with an `f64` literal is an `f64`.
#[test]
fn f32_variables_keep_their_format() {
    assert_prints(
        r#"
let a: f32 = 0.1;
print(a * 3.0, typeof (a / 2.0));
fn f(a: f32) -> f32 { let b: f32 = 0.5; let c = a * b; print(c); return c; }
print(f(0.5));
fn g(a: f32) { let c = a * 3.0; print(c); let d: f32 = a * 3.0; print(d); }
g(0.1);
"#,
        "0.30000000447034836 f64\n0.25\n0.25\n0.30000000447034836\n0.3",
    );
}

/// The benchmark programs, with small sizes. The expected output comes from
/// the Rust version next to each program.
/// Run a program of `examples/perf/native_core` at `size`.
fn assert_benchmark(name: &str, size: usize, expected: &str) {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/perf/native_core");
    let source = std::fs::read_to_string(dir.join(format!("{name}.adesh"))).unwrap();
    let start = source.find("let n").unwrap();
    let value = start + source[start..].find("= ").unwrap() + 2;
    let end = value + source[value..].find(';').unwrap();
    let source = format!("{}{size}{}", &source[..value], &source[end..]);
    assert_prints(&source, expected);
}

#[test]
fn benchmark_array_fill_sum_agrees_on_every_engine() {
    assert_benchmark("array_fill_sum", 1000, "501300");
}

#[test]
fn benchmark_bubble_sort_agrees_on_every_engine() {
    assert_benchmark("bubble_sort", 30, "722576");
}

#[test]
fn benchmark_matmul_agrees_on_every_engine() {
    assert_benchmark("matmul", 8, "2720.25");
}

#[test]
fn benchmark_struct_update_agrees_on_every_engine() {
    assert_benchmark("struct_update", 500, "162261");
}

#[test]
fn benchmark_nbody_agrees_on_every_engine() {
    assert_benchmark("nbody", 20, "0.23230693239190628");
}

#[test]
fn benchmark_binary_trees_agrees_on_every_engine() {
    assert_benchmark("binary_trees", 5, "252");
}

#[test]
fn benchmark_string_scan_agrees_on_every_engine() {
    assert_benchmark("string_scan", 100, "34");
}

#[test]
fn benchmark_calls_agrees_on_every_engine() {
    assert_benchmark("calls", 12, "724375");
}

#[test]
fn array_functions_return_new_arrays() {
    // The Cranelift JIT changes the argument as well.
    assert_prints_except(
        WITHOUT_CRANELIFT_JIT,
        r#"
let a = [3, 1, 2];
print(push(a, 9), a);
print(insert(a, 1, 7), a);
print(reverse(a), reverse("abc"));
for k in { x: 1, y: 2 } { print(k); }
print(1 === 1, 1 === 300, "a" === "a", true === 1);
"#,
        "[3, 1, 2, 9] [3, 1, 2]\n[3, 7, 1, 2] [3, 1, 2]\n[2, 1, 3] cba\nx\ny\ntrue false true false",
    );
}

#[test]
fn array_searches_call_their_function() {
    assert_prints(
        r#"
let a = [1, 2, 3];
print(a.some(fn(x) { return x > 2; }), a.every(fn(x) { return x > 2; }));
print(a.some(fn(x) { return x > 9; }), a.every(fn(x) { return x > 0; }));
print(a.find(fn(x) { return x > 1; }), a.findIndex(fn(x) { return x > 1; }));
print(a.find(fn(x) { return x > 9; }), a.findIndex(fn(x) { return x > 9; }));
try { a.find(fn(x) { throw "stop"; }); } catch (e) { print("caught", e); }
if a.some(fn(x) { return x == 2; }) { print("yes"); }
"#,
        "true false\nfalse true\n2 1\nnull -1\ncaught stop\nyes",
    );
}

#[test]
fn enum_payloads_keep_their_type() {
    assert_prints(
        r#"
enum Shape { Circle(f64), Dot, Named(string), Flag(bool), Side(i64) }
fn show(s) {
    match s {
        Shape.Circle(r) => print("circle", r, r * 3),
        Shape.Dot => print("dot"),
        Shape.Named(n) => print("named", n),
        Shape.Flag(b) => print("flag", b),
        Shape.Side(n) => print("side", n + 1)
    }
}
show(Shape.Circle(1.5)); show(Shape.Dot); show(Shape.Named("q")); show(Shape.Flag(true)); show(Shape.Side(4));
"#,
        "circle 1.5 4.5\ndot\nnamed q\nflag true\nside 5",
    );
}

#[test]
fn enum_values_are_values() {
    assert_prints(
        r#"
enum E { A(v), B(v), C }
let a = E.A(2.5); let b = E.B("text"); let m = E.A(1, "q");
print(a, b, m); print([a, b]); print(a.tag, a.value + 1.0, b.value, m.value[1], a.__enum);
print(E.A(1) == E.A(1), E.A(1) == E.A(2), E.A(1) == E.B(1), b == E.B("text"), typeof(a));
print(E.A(0), E.A(true).value, match E.A(0) { E.A(r) => r, _ => 9 });
"#,
        "{tag: \"A\", value: 2.5, __enum: \"E\"} {tag: \"B\", value: \"text\", __enum: \"E\"} {tag: \"A\", value: [1, \"q\"], __enum: \"E\"}\n\
         [{tag: \"A\", value: 2.5, __enum: \"E\"}, {tag: \"B\", value: \"text\", __enum: \"E\"}]\n\
         A 3.5 text q E\ntrue false false true object\n{tag: \"A\", value: 0, __enum: \"E\"} true 0",
    );
}

#[test]
fn enum_values_share_the_instance_they_carry() {
    assert_prints_except(
        WITHOUT_JITS,
        r#"
enum E { A(v), B(v), C }
class P { let v = 0; constructor(v) { this.v = v; } }
let a = E.A(2.5);
let shared = E.B(new P(1)); shared.value.v = 2; print(shared.value.v, "s=" + a);
"#,
        "2 s={tag: \"A\", value: 2.5, __enum: \"E\"}",
    );
}

#[test]
fn match_arms_bind_names_of_their_own() {
    // The Cranelift JIT cannot call a function from an array.
    assert_prints_except(
        WITHOUT_CRANELIFT_JIT,
        r#"
let r = 7; let fs = [];
match Some(3) { Some(r) => print(r), None => print("none") }
print(r);
print(match Some(2) { Some(2) => "two", Some(n) => "other", None => "none" });
print(match Some(Ok("in")) { Some(Ok(t)) => t + r, Some(Err(t)) => "err", None => "none" });
print((match Some(1) { Some(n) => 1.5, None => 2.5 }) + 1.0, match 5 { 1 => "a" });
match Some("cap") { Some(c) => fs.push(() => c), None => 0 }
print(fs[0](), match 2.5 { 2.5 => "f", _ => "g" }, match "b" { "a" => 1, "b" => 2, _ => 3 });
"#,
        "3\n7\ntwo\nin7\n2.5 null\ncap f 2",
    );
}

/// The payload has the type that the value has, not that of an integer.
#[test]
fn a_match_computes_with_what_a_variant_carries() {
    assert_prints(
        r#"
enum E { A(v), B(v), C }
fn calc(e) { return match e { E.A(r) => r * 2, E.B(r) => r + "!", _ => "none" }; }
for e in [E.A(1.25), E.A(4), E.B("z"), E.C()] { print(calc(e)); }
let r = 7;
print(match E.A(2) { E.A(r) => r * 10, _ => 0 }, r);
print(match E.A(5) { E.A(r) => match E.B(6) { E.B(r) => r, _ => 0 } + r, _ => 0 });
print(match E.C() { E.A(q) => 1, E.B(q) => 2, E.C => 3 }, match E.C() { E.A(q) => 1 }, match 5 { 1 => 10, 2 => 20 });
print(match E.A(E.B(3)) { E.A(E.B(q)) => q + 1, _ => 0 }, match E.A(2.5) { E.A(2.5) => "f", _ => "x" });
fn tot(e, n: i64): i64 { let s: i64 = 0; for (i in 0..n) { s = s + match e { E.A(v) => v, _ => 1 }; } return s; }
print(tot(E.A(3), 4), tot(E.C(), 4));
"#,
        "2.5\n8\nz!\nnone\n20 7\n11\n3 null null\n4 f\n12 4",
    );
}

/// The Cranelift JIT copied the body of a short loop, which left `continue` and
/// `break` without a target.
#[test]
fn short_loops_can_be_left_early() {
    assert_prints(
        r#"
for i in 0..3 { if i == 1 { continue; } print("a", i); }
for i in 0..3 { if i == 1 { break; } print("b", i); }
for i in 0..3 { for j in 0..3 { if j == 1 { continue; } if i == 1 { break; } print(i, j); } }
fn f() { for i in 0..3 { try { if i == 1 { continue; } print("d", i); } catch (e) { print(e); } } }
f();
let n = 0; for i in 0...4 { while true { n = n + 1; if n % 3 == 0 { break; } } } print(n);
"#,
        "a 0\na 2\nb 0\n0 0\n0 2\n2 0\n2 2\nd 0\nd 2\n15",
    );
}

#[test]
fn a_function_without_result_returns_null() {
    assert_prints_except(
        WITHOUT_JITS,
        r#"
fn end() { let x = 1; } fn some(n) { if n > 5 { return 1; } } fn bare() { return; }
print(end(), some(0), some(6), bare()); print([end(), some(0), bare()]);
print(end() == null, "s" + end()); let c = () => { let y = 2; }; print(c(), [c()]);
"#,
        "null null 1 null\n[null, null, null]\ntrue snull\nnull [null]",
    );
}

#[test]
fn an_untyped_zero_is_a_number() {
    assert_prints(
        r#"
fn f(n) { return "s" + n; } fn g(n) { let k = n; return `v${n}` + k; }
fn h(n) { print(n, [n], n == null); }
print(f(0), g(0)); h(0);
"#,
        "s0 v00\n0 [0] false",
    );
}

#[test]
fn stored_closures_take_all_their_arguments() {
    assert_prints_except(
        WITHOUT_CRANELIFT_JIT,
        r#"
let four = (a, b, c, d) => a + b * 10 + c * 100 + d * 1000; print(four(1, 2, 3, 4));
let h = [(x) => x + 1, (x) => x * 2.5]; for g in h { print(g(3)); } print(h[1](3));
fn mk(k) { return (a, b, c, d) => a + b + c + d + k; }
let m = [mk(1)]; print(mk(10)(1, 2, 3, 4), mk(10)(1.5, 2, 3, 4), m[0](1, 1, 1, 1));
let xs = [1]; try { print(xs[0](2)); } catch (e) { print("not callable"); }
"#,
        "4321\n4\n7.5\n7.5\n20 20.5 5\nnot callable",
    );
}

/// The scheduler moved the store of a constant between the moves of the
/// arguments of a call, whose scratch register the store used.
#[test]
fn a_constant_store_does_not_disturb_the_arguments_of_a_call() {
    assert_prints(
        r#"
enum E { A(v), B(v), C }
let t: E = E.B(2.5);
print(t.tag, t.__enum);
"#,
        "B E",
    );
}

#[test]
fn loops_over_floats_run_until_their_condition_fails() {
    assert_prints(
        r#"
fn a() { let f: f64 = 0.0; let n: i64 = 0; while f < 2.5 { f = f + 0.5; n = n + 1; } print(n, f); }
fn b() { let f: f64 = 0.0; let n: i64 = 0; for i in 0..6 { if f > 1.0 { n = n + 1; } f = f + 0.5; } print(n); }
fn c() { let f: f64 = 0.0; let s: f32 = 0.1; for i in 0..3 { f = f + s; } print(f); }
fn d(k: i64) { let f: f64 = 0.0; let m: i64 = 3; try { for i in 0..3 { f = f + k * m; } print(f > 0.0); } catch (e) { print("overflow"); } }
fn e(k: i64) { let f: f64 = 0.5; for i in 0..3 { f = f * 0.5 + ((k ^ i) & 7); } print(f); }
fn g(x: f64) { let n: i64 = 0; for i in 0..3 { if x < 1.0 { n = n + 1; } if !(x >= 1.0) { n = n + 10; } } print(n); }
a(); b(); c(); d(4611686018427387904); e(5); g(0.0 / 0.0);
"#,
        "5 2.5\n3\n0.30000000447034836\noverflow\n10.3125\n30",
    );
}

#[test]
fn a_loop_variable_may_be_assigned_and_outlives_the_loop() {
    assert_prints(
        r#"
fn a() { let i: i64 = 9; for i in 0..3 { } print(i); }
fn b() { let n: i64 = 0; for i in 0..6 { i = i + 2; n = n + 1; } print(n); }
fn d() { let i: i64 = 9; for i in 3..0 { } print(i); }
a(); b(); d();
"#,
        "2\n6\n9",
    );
}

#[test]
fn unsigned_loops_and_shadowed_names_keep_their_meaning() {
    // The Cranelift JIT compares `u64` as signed, and has one variable for
    // each name in a function.
    assert_prints_except(
        WITHOUT_CRANELIFT_JIT,
        r#"
fn a() { let x: u64 = 18446744073709551615; let n: i64 = 0; for i in 0..3 { if x > 5 { n = n + 1; } x = x >> 1; } print(n, x); }
fn b() { let x: i64 = 1; let n: i64 = 0; while n < 3 { let x: i64 = 5; n = n + x; } print(x, n); }
a(); b();
"#,
        "3 2305843009213693951\n1 5",
    );
}

#[test]
fn integer_division_by_a_literal_zero_is_an_error() {
    assert_prints(
        r#"
fn a(x: i64): i64 { return x / 0; }
fn b(x: i64): f64 { let q: f64 = 1.0; return q + (x / 0); }
fn c(x: i64): i64 { return x % 0; }
try { print(a(7)); } catch (e) { print("error"); }
try { print(b(7)); } catch (e) { print("error"); }
try { print(c(7)); } catch (e) { print("error"); }
try { print(1 / 0); } catch (e) { print("error"); }
print(7.0 / 0);
"#,
        "error\nerror\nerror\nerror\ninf",
    );
}

#[test]
fn an_inclusive_loop_can_end_at_the_largest_integer() {
    // The interpreter rejects range bounds above 2^53.
    assert_prints_except(
        "--backend=interpreter",
        r#"
fn c() { let n: i64 = 0; for i in 9223372036854775805...9223372036854775807 { n = n + 1; } print(n); }
c();
"#,
        "3",
    );
}

#[test]
fn a_loop_whose_body_starts_with_a_branch_keeps_its_constants() {
    // The way out of such a loop was missing from the control flow graph.
    assert_prints(
        r#"
fn main() {
    let px: [f64] = [0.0, 4.0];
    let vx: [f64] = [0.0, 0.5];
    for (s in 0..3) {
        for (i in 0..2) {
            for (j in 0..2) {
                if (i != j) { vx[i] = vx[i] - px[j]; }
            }
        }
        for (i in 0..2) { px[i] = px[i] + vx[i]; }
    }
    print(px[0], px[1]);
}
"#,
        "-30.0 26.0",
    );
}

#[test]
fn an_exception_releases_scoped_allocations() {
    // Only functions that allocate in a scope open one at run time.
    assert_prints(
        r#"
fn plain(x: i64) -> i64 { if x > 2 { throw "stop"; } return x + 1; }
fn holder(x: i64) -> i64 {
    let r: i64 = 0;
    unsafe { let p = alloc(16); r = plain(x); free(p); }
    return r;
}
let caught = 0;
for i in 0..50 { try { holder(i % 5); } catch (e) { caught = caught + 1; } }
print(caught);
"#,
        "20",
    );
}

#[test]
fn a_summing_loop_reports_overflow() {
    // The native engines add up such loops at compile time when they can.
    assert_prints(
        r#"
fn f(start: i64) -> i64 {
    let s: i64 = start;
    try { for i in 0..10 { s = s + i; } } catch (e) { print("caught"); }
    return s;
}
fn down(start: i64) -> i64 { let s: i64 = start; for i in 1...4 { s = s - i * 3; } return s; }
fn mixed() -> i64 { let s: i64 = 5; for i in -3..6 { s = s + i; } return s; }
fn upto(n: i64) -> i64 { let s: i64 = 0; for i in 0..n { s = s + i; } return s; }
print(f(1));
print(f(9223372036854775800));
print(down(7));
print(mixed());
print(upto(1000));
"#,
        "46\ncaught\n9223372036854775806\n-23\n14\n499500",
    );
}

#[test]
fn range_bounds_lose_their_fraction() {
    assert_prints(
        r#"
let hits = 0;
let sum = 0.0;
for i in 0.5..3.7 { hits = hits + 1; sum = sum + i; }
for i in -1.5..1.5 { hits = hits + 1; sum = sum + i; }
let limit = 2.5;
for i in 0...limit { hits = hits + 1; }
print(hits);
print(sum + 0.5);
"#,
        "8\n2.5",
    );
}

#[test]
fn untyped_parameters_receive_elements_as_numbers() {
    assert_prints(
        r#"
fn mix(a, b) { return a * b + a - b; }
let xs = [3, 4];
print(mix(xs[0], xs[1]));
for x in xs { print(mix(x, 2)); }
for i in range(1, 3) { print(mix(i, 5)); }
"#,
        "11\n7\n10\n1\n7",
    );
}

#[test]
fn a_loop_may_repeat_any_operator_with_a_constant() {
    assert_prints(
        r#"
fn main() {
    let a = 0; for i in 0..3 { a = a ^ 1; }
    let b = 1; for i in 0..3 { b = b | 4; }
    let c = 7; for i in 0..3 { c = c & 5; }
    let d = 2; for i in 0..3 { d = d * 3; }
    let e = 17; for i in 0..3 { e = e % 5; }
    let f = 1; for i in 0..3 { f = f - 2; }
    print(a); print(b); print(c); print(d); print(e); print(f);
}
main();
"#,
        "1\n5\n5\n54\n2\n-5",
    );
}

/// The second run loads the compiled program from `.adesh_cache`.
#[test]
fn a_cached_program_still_reports_its_error() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(
        &program,
        "let a: i64 = 9223372036854775807;\nprint(\"start\");\nprint(a + 1);\n",
    )
    .unwrap();
    for run in ["first", "cached"] {
        let output = adesh()
            .args(["run", "--adesh-njit", "--quiet"])
            .arg(&program)
            .output()
            .unwrap();
        assert_eq!(text(&output.stdout), "start", "{run} run");
        assert!(!output.status.success(), "{run} run ended without an error");
        assert!(text(&output.stderr).contains("overflow"), "{run} run");
    }
}

#[test]
fn a_returned_call_inside_try_or_before_defer_is_not_a_tail_call() {
    assert_prints(
        r#"
fn f(n: int): int {
    if n == 0 { throw "bottom"; }
    try { return f(n - 1); } catch (e) { return n * 10; }
}
fn g(n: int): int {
    print("enter " + n);
    defer { print("leave " + n); }
    if n == 0 { return 0; }
    return g(n - 1);
}
fn h(): int { print("h"); return 1; }
fn k(): int { defer { print("k"); } return h(); }
fn sum(n: int, x: int): int {
    if n == 0 { return x; }
    return sum(n - 1, x + n);
}
print(f(3));
g(1);
k();
print(sum(20000, 0));
"#,
        "10\nenter 1\nenter 0\nleave 0\nleave 1\nh\nk\n200010000",
    );
}

/// The interpreter keeps numbers of a declared type in a packed buffer. An
/// assignment that did not go there was lost.
#[test]
fn typed_fields_can_be_assigned_from_outside() {
    assert_prints(
        r#"
class N {
    x: i64; f: f64; b: u8 = 7;
    constructor(x: i64) { this.x = x; this.f = 0.5; }
    setx(v: i64) { this.x = v; }
}
class H {
    c: N;
    constructor(c: N) { this.c = c; }
    poke(v: i64) { this.c.x = v; }
}
class Outer { h: H; constructor(h: H) { this.h = h; } }
fn main() {
    let n = new N(1); n.x = 3; n.f = 1.5; n.b = 9; n.x += 2;
    println(n.x, n.f, n.b);
    let h = new H(new N(1)); h.c.x = 5; println(h.c.x);
    h.c.setx(6); println(h.c.x); h.poke(7); println(h.c.x);
    let d = new Outer(new H(new N(1))); d.h.c.x = 8; println(d.h.c.x);
    let xs = [new N(1), new N(2)]; xs[0].x = 4; xs[1].setx(3); println(xs[0].x, xs[1].x);
}
main();
"#,
        "5 1.5 9\n5\n6\n7\n8\n4 3",
    );
}

/// Null must be one word: the Adesh JIT made a new handle for each null, and a
/// comparison with the word of null did not find it.
#[test]
fn a_null_from_any_place_is_null() {
    assert_prints(
        r#"
class T { l; v: i64; constructor(v: i64) { this.v = v; this.l = null; }
 t(): i64 { if (this.l == null) { return 1; } return 0; }
 n(): i64 { if (this.l != null) { return 1; } return 0; }
 e(): i64 { if (null == this.l) { return 1; } return 0; } 
 q(): i64 { let x = this.l; if (x == null) { return 1; } return 0; }
 c() { return this.l ?? 7; } }
fn main() { let t = new T(5); println(t.t(), t.n(), t.e(), t.q(), t.c()); println(t.l == null, t.l != null); let z = null; println(z == null, z != null); t.l = 0; println(t.t(), t.n()); t.l = new T(1); println(t.t(), t.n()); 
 let a = [null, 1]; println(a[0] == null, a[1] == null); }
main();
"#,
        "1 0 1 1 7\ntrue false\ntrue false\n0 1\n0 1\ntrue false",
    );
}

#[test]
fn a_tree_grows_where_its_links_are_null() {
    assert_prints(
        r#"
class T { l; r; v: i64; constructor(v: i64) { this.v = v; this.l = null; this.r = null; } 
 insert(v: i64) { if (v < this.v) { if (this.l == null) { this.l = new T(v); } else { this.l.insert(v); } } else { if (this.r == null) { this.r = new T(v); } else { this.r.insert(v); } } }
 sum(): i64 { let s = this.v; if (this.l != null) { s = s * 3 + this.l.sum(); } if (this.r != null) { s = s * 5 + this.r.sum(); } return s; } }
fn main() { let t = new T(5); for (v in [2, 8, 1, 9, 3, 7]) { t.insert(v); } println("tree", t.sum()); }
main();
"#,
        "tree 429",
    );
}

/// Integer literals above 2^53 are BigInts. Every native engine passed the
/// handle of one where an `i64` was declared, and computed with that.
#[test]
fn large_literals_become_words_where_a_type_is_declared() {
    assert_prints(
        r#"
class C {
    v: i64;
    constructor(v: i64) { this.v = v; }
    put(n: i64) { this.v = n; }
    twice(n: i64): i64 { return n + n; }
}
fn next(n: i64): i64 { return n + 1; }
fn half(x: f64): f64 { return x / 2.0; }
fn wide(n: u64): u64 { return n; }
fn big(): i64 { return 9007199254740993; }
fn same(n: i64): i64 { let m: i64 = 576460752303423488; m = 9007199254740995; return m - n; }
fn main() {
    let b = 9007199254740993; let i = 1;
    println(next(b), next(9007199254740993), next(b + i));
    println(half(9007199254740994), wide(18446744073709551615), big(), same(b));
    let typed: i64 = 576460752303423488 + i;
    println(typed, next(typed), typed - 1);
    let c = new C(b); println(c.v); c.put(b + 2); println(c.v, c.twice(b));
    c.v = 9007199254740997; println(c.v + 1);
    for k in 0..2 { println(next(576460752303423488 + k)); }
    println(b * b);
}
main();
"#,
        "9007199254740994 9007199254740994 9007199254740995\n\
         4503599627370497.0 18446744073709551615 9007199254740993 2\n\
         576460752303423489 576460752303423490 576460752303423488\n\
         9007199254740993\n9007199254740995 18014398509481986\n9007199254740998\n\
         576460752303423489\n576460752303423490\n81129638414606699710187514626049",
    );
}

/// The same for elements, fields without a static type, and variables.
#[test]
fn large_literals_keep_their_value_where_they_are_stored() {
    assert_prints(
        r#"
class P { a: u64; f: f64; any; constructor() { this.a = 1; this.f = 0.5; this.any = 0; } }
fn step(n: i64): i64 { let x: i64 = n; x = 9007199254740993; x += 1; return x; }
fn small(n: i32): i32 { return n; }
fn main() {
    let p = new P(); p.a = 18446744073709551615; p.f = 9007199254740994; println(p.a, p.f);
    p.any = 9007199254740993; println(p.any + 1);
    let xs: [i64] = [1, 2]; xs[0] = 9007199254740993; println(xs[0] + 1);
    xs.push(9007199254740995); println(xs[2] - 1);
    println(step(2)); let q = 9007199254740993; let r = -q; println(r, r + 1, q / 3, q % 10);
    let y: u64 = 9223372036854775809; println(y, y - 1);
    let z: f64 = 9007199254740994; println(z / 2.0);
    try { println(small(q + 1)); } catch (e) { println("out of range"); }
}
main();
"#,
        "18446744073709551615 9007199254740994.0\n9007199254740994\n9007199254740994\n\
         9007199254740994\n9007199254740994\n\
         -9007199254740993 -9007199254740992 3002399751580331 3\n\
         9223372036854775809 9223372036854775808\n4503599627370497.0\nout of range",
    );
}

/// The interpreter gave a field without a type the type of its first value,
/// and dropped every later value of another type.
#[test]
fn untyped_fields_can_hold_any_type() {
    assert_prints(
        r#"
class P { any; constructor() { this.any = 0; } put(x) { this.any = x; } }
fn main() {
    let p = new P(); p.any = "text"; println(p.any); p.any = [1]; println(p.any); p.any = 2; println(p.any); p.any = null; println(p.any); p.put("in"); println(p.any);
    p.any = 9007199254740993; println(p.any);
}
main();
"#,
        "text\n[1]\n2\nnull\nin\n9007199254740993",
    );
}

/// Overwriting an integer in a field released the handle with the same bits.
#[test]
fn numbers_in_fields_are_never_references() {
    assert_prints(
        r#"
class C { v: i64; constructor() { this.v = 0; } }
fn word(n: i64): string { return "text number " + n; }
fn main() {
    let xs = [];
    for i in 0..40 { xs.push(word(i)); }
    let keep = word(777);
    let c = new C();
    for i in 0..400 { c.v = 5764607523034234880 + i; c.v = 0; }
    println(keep, xs.len(), c.v);
}
main();
"#,
        "text number 777 40 0",
    );
    assert_prints(
        r#"
class C { v: i64; constructor() { this.v = 0; } poke(n: i64) { this.v = n; this.v = 0; } }
fn word(n: i64): string { return "text number " + n; }
fn main() {
    let keep = [word(777), word(778)];
    let t = word(5);
    let c = new C();
    for i in 0..4000 { c.poke(5764607523034234880 + i); }
    println(keep[0], keep.len(), t, c.v);
}
main();
"#,
        "text number 777 2 text number 5 0",
    );
}

/// For features that the two JITs do not have yet.
#[track_caller]
fn assert_executables_print(source: &str, expected: &str) {
    for (engine, output) in on_every_engine(source) {
        if engine.starts_with("aot") || engine.starts_with("--backend") {
            let (out, err) = (text(&output.stdout), text(&output.stderr));
            assert_eq!(out, expected, "{engine} printed the wrong output:\n{err}");
            assert!(output.status.success(), "{engine}: {:?}", output.status);
        }
    }
}

#[test]
fn containers_and_variables_share_an_instance() {
    assert_prints(
        r#"
class Node { let v = 0; let next = null; constructor(v) { this.v = v; } fn bump() { this.v = this.v + 1; } }
fn main() {
    let a = new Node(1);
    let xs = [a, new Node(2)];
    a.v = 10;
    println(xs[0].v);
    xs[0].bump();
    println(a.v);
    for n in xs { n.v = n.v + 100; }
    println(a.v, xs[1].v);
    let part = xs.slice(0, 1);
    part[0].v = 5;
    println(a.v);
    let b = new Node(7);
    a.next = b;
    b.v = 8;
    println(a.next.v);
    a.next.next = new Node(9);
    println(b.next.v);
    let o = { k: b };
    o.k.v = 6;
    println(b.v, a.next.v);
    let last = xs.pop();
    last.v = 1;
    println(last.v, xs.len());
}
main();
"#,
        "10\n11\n111 102\n5\n8\n9\n6 6\n1 1",
    );
}

#[test]
fn array_methods_agree_with_the_interpreter() {
    assert_executables_print(
        r#"
fn main() {
    let xs = [3, 1, 2, 1];
    println(xs.slice(1, 3), xs.slice(-2), xs.slice(9), xs.slice(0, 99));
    println(xs.first(), xs.last(), [].first(), [].last());
    println(xs.indexOf(1), xs.lastIndexOf(1), xs.indexOf(9));
    println(xs.concat([4], 5), [[1], [2, 3], 4].flat());
    println(xs.sum(), xs.min(), xs.max());
    println(xs.toString(), xs.join(), xs.join("-"));
    println(xs);
}
main();
"#,
        "[1, 2] [2, 1] [] [3, 1, 2, 1]\n3 1 null null\n1 3 -1\n[3, 1, 2, 1, 4, 5] [1, 2, 3, 4]\n\
         7 1 3\n[3, 1, 2, 1] 3,1,2,1 3-1-2-1\n[3, 1, 2, 1]",
    );
}

#[test]
fn string_methods_agree_with_the_interpreter() {
    assert_executables_print(
        r#"
fn main() {
    let s = "héllo";
    println(s.slice(-3), s.slice(1, 3), s.substring(2, 4), s.charAt(1), s.len());
    println(s.repeat(2), s.padStart(7, "xy"), s.padEnd(7, "-"), s.reverse());
    println("a-b-a".replace("a", "c"), "a-b-a".lastIndexOf("a"), "a".indexOf("z"));
    println("[" + "  a ".trimStart() + "][" + "  a ".trimEnd() + "]");
}
main();
"#,
        "llo él ll é 5\nhéllohéllo xyhéllo héllo-- olléh\nc-b-a 4 -1\n[a ][  a]",
    );
}

#[test]
fn an_unknown_method_is_an_error() {
    for (value, method) in [("[1, 2]", "nosuch"), ("\"ab\"", "charCodeAt")] {
        let source = format!(
            "fn main() {{ let v = {value}; println(\"start\"); v.{method}(0); println(\"UNREACHABLE\"); }}\nmain();\n"
        );
        for (engine, output) in on_every_engine(&source) {
            if engine.starts_with("aot") || engine.starts_with("--backend") {
                let all = format!("{}{}", text(&output.stdout), text(&output.stderr));
                assert!(!output.status.success(), "{engine} succeeded:\n{all}");
                assert!(
                    all.contains(&format!("Unknown method: '{method}'")),
                    "{engine}:\n{all}"
                );
                assert!(!all.contains("UNREACHABLE"), "{engine} ran on:\n{all}");
            }
        }
    }
}

#[test]
fn string_positions_count_characters_on_every_engine() {
    assert_prints(
        r#"
fn main() {
    let s = "héllo wörld";
    let n = 0;
    for i in 0..s.len() { if s[i] == "l" { n = n + 1; } }
    let text = "";
    for c in s { text = c + text; }
    println(text);
    println(n, s.len(), s.length, len(s), s.charAt(s.len() - 1));
    println(s.substring(1, 5), "abcdef".substring(2, 4));
    println([2.5, 1.25].sum(), [1, 2].toString(), "é".toString());
}
main();
"#,
        "dlröw olléh\n3 11 11 13 d\néllo cd\n3.75 [1, 2] é",
    );
}

/// A float prints as the shortest text that reads back as the same number, with
/// `.0` if it is whole. An integer has no point.
#[test]
fn whole_floats_print_with_a_point_on_every_engine() {
    assert_prints(
        r#"
struct P { x: f64; };
class C {
    w: float;
    constructor(w: float) { this.w = w; }
    half(): float { return this.w / 2.0; }
}
fn main() {
    let a: f64 = 3.0;
    println(a, a * 2.0, a * 2, a + 1, 6.0 / 2.0, -a, 2.0 ** 3);
    let u: float = 2;
    println(u);
    let c: f32 = 2.0;
    println(c, c * 2.0);
    println("s " + a, `t ${a}`);
    println([1.0, 2.5], (1.0, 2), { k: 4.0 }, P { x: 2.0 }.x);
    println([1.0, 3], [3, 1.5]);
    let m = [1.5, 2.5];
    println(m[0] + m[1], m.sum(), [2.0, 4.0][0]);
    println([1.0, 2.0].map(v => v * 2.0));
    println(new C(5.0).w, new C(4.0).half());
    println(a.toString(), (2.5).toString(), (5).toString());
    let s = 0.0;
    for (i in 0..4) { s = s + i; }
    println(s);
    let q = 1.0;
    q += 2;
    println(q);
    println(-0.0, 1e21, 1.5e-7, 0.1 + 0.2, 1.0 / 3.0);
    println(3, 7 / 2, 2 ** 3, [1, 2, 3].sum(), "abc".len(), a as i64, 3 as f64);
}
main();
"#,
        "3.0 6.0 6.0 4.0 3.0 -3.0 8.0\n\
         2.0\n\
         2.0 4.0\n\
         s 3.0 t 3.0\n\
         [1.0, 2.5] (1.0, 2) {k: 4.0} 2.0\n\
         [1.0, 3.0] [3.0, 1.5]\n\
         4.0 4.0 2.0\n\
         [2.0, 4.0]\n\
         5.0 2.0\n\
         3.0 2.5 5\n\
         6.0\n\
         3.0\n\
         -0.0 1000000000000000000000.0 0.00000015 0.30000000000000004 0.3333333333333333\n\
         3 3 8 6 3 3 3.0",
    );
}

/// The interpreter kept the elements of `[1.0, 3.0]` as 32-bit floats.
#[test]
fn elements_of_a_float_array_keep_their_precision() {
    assert_prints(
        "fn main() { let x = [1.0, 3.0]; println(x[0] / x[1]); }\nmain();\n",
        "0.3333333333333333",
    );
}

/// The results of `Math` had no static type: a variable that held one was used
/// as an integer.
#[test]
fn math_results_are_floats_on_every_engine() {
    assert_prints(
        r#"
import "Math" as Math;
fn dist(x: f64, y: f64): f64 { return Math.sqrt(x * x + y * y); }
fn main() {
    println(Math.sqrt(2.0) + 1, Math.sqrt(2.0) * 2.0);
    let r = Math.sqrt(16.0);
    println(r, r + 1, r * r);
    let d: f64 = Math.sqrt(16.0);
    println(d + 1);
    if Math.sqrt(2.0) > 1.0 { println("greater"); }
    println(dist(3.0, 4.0));
    println(Math.abs(-3), Math.abs(-3.0), Math.max(1, 2), Math.max(1.0, 2.0), Math.min(4, 3));
    println(Math.floor(2.7), Math.pow(2.0, 3.0), Math.round(2.4) + 1);
    let i: int = Math.floor(2.7);
    println(i, [1, 2, 3][Math.floor(1.5)]);
}
main();
"#,
        "2.414213562373095 2.8284271247461903\n\
         4.0 5.0 16.0\n\
         5.0\n\
         greater\n\
         5.0\n\
         3 3.0 2 2.0 3\n\
         2.0 8.0 3.0\n\
         2 2",
    );
}

/// `--njit` passed the arguments of a method as integers, and compiled no
/// negation of a float.
#[test]
fn methods_take_float_arguments_on_every_engine() {
    assert_prints(
        r#"
class Q {
    v: f64;
    constructor(v: f64) { this.v = v; }
    mul(k: f64): f64 { return this.v * k; }
    mix(n: i64, k: f64, m: i64): f64 { return this.v * k + n - m; }
}
fn main() {
    let q = new Q(1.5);
    println(q.mul(2.5), q.mul(2.0), q.mix(7, 2.0, 4));
    let x = 2.5;
    println(-x, q.mul(-x));
}
main();
"#,
        "3.75 3.0 6.0\n-2.5 -3.75",
    );
}

/// A whole float and the integer name the same key. The interpreter takes only
/// strings here.
#[test]
fn a_whole_float_is_the_same_key_as_the_integer() {
    assert_prints_except(
        "--backend=interpreter",
        r#"
fn main() {
    let m = {};
    m[2] = 6;
    m[3.0] = 7;
    println(m[2.0], m[3]);
}
main();
"#,
        "6 7",
    );
}

/// The three spellings select the same engine.
#[test]
fn every_spelling_of_the_adesh_jit_flag_works() {
    let dir = tempfile::tempdir().expect("tempdir");
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, "let a: f64 = 3.0;\nprintln(a, a / 2.0, 7 / 2);\n").unwrap();
    for flag in ["--adesh-jit", "--adesh-njit", "--adesh-native-jit"] {
        let output = adesh().args(["run", flag]).arg(&program).output().unwrap();
        assert_eq!(text(&output.stdout), "3.0 1.5 3", "{flag}: {output:?}");
        assert!(output.status.success(), "{flag}: {:?}", output.status);
    }
}

/// An integer stored in a place that is declared as a float became the integer
/// itself, so that `p.f / 4` was an integer division.
#[test]
fn places_declared_as_floats_hold_floats() {
    assert_prints(
        r#"
class P {
    f: f64;
    constructor(x: f64) { this.f = x; }
    put(n: i64) { this.f = n as f64; }
    bump() { this.f = 9; }
}
class Q extends P {
    g: float = 1;
    any;
    constructor() { super(3); this.any = 1.5; }
    total(): f64 { return this.f + this.g; }
}
struct T { f: f64; };
fn g(x: f64): f64 { return x; }
fn main() {
    let p = new P(1); println(p.f); p.f = 2; println(p.f, p.f / 4);
    p.bump(); println(p.f, p.f / 2); p.put(4); println(p.f);
    let q = new Q(); println(q.f, q.g, q.total()); q.g = 7; println(q.g / 2, q.total());
    q.any = 7; println(q.any);
    let list = [new Q()]; list[0].g = 9; println(list[0].g / 2);
    let t = T { f: 1 }; println(t.f); t.f = 6; println(t.f, t.f / 4, g(3));
    let z: f64 = 1; z = 5; println(z, z / 2);
    let xs: [f64] = [1.0, 2.0]; xs[0] = 7; xs.push(8); println(xs, xs[0] / 2);
    let ys = [1.5, 2.5]; ys[0] = 7; ys.push(8); println(ys, ys.sum());
    ys.append(4); ys.insert(0, 3); ys.unshift(9); println(ys);
    let e: [f64] = []; e.push(3); println(e);
    let mixed = [1.5, "a"]; mixed[0] = 7; println(mixed);
    let m: [[f64]] = [[1.0]]; m[0][0] = 4; println(m);
}
main();
"#,
        "1.0\n2.0 0.5\n9.0 4.5\n4.0\n\
         3.0 1.0 4.0\n3.5 10.0\n7\n4.5\n\
         1.0\n6.0 1.5 3.0\n5.0 2.5\n\
         [7.0, 2.0, 8.0] 3.5\n[7.0, 2.5, 8.0] 17.5\n[9.0, 3.0, 7.0, 2.5, 8.0, 4.0]\n[3.0]\n[7, \"a\"]\n[[4.0]]",
    );
}

/// `--njit` applied no default values, and the other native engines none of
/// the fields that a class inherits.
#[test]
fn fields_get_their_default_values() {
    assert_prints(
        r#"
class A { w: int; constructor(w: int) { this.w = w; } }
class B extends A { z: int = 5; s: string = "text"; constructor() { super(3); } }
class C { q: int = 6; r: int = 1; constructor() { this.r = this.q + 1; } }
class D { q: int = 7; xs: [int] = [1, 2]; }
class E extends D { r: int = 8; }
class F extends E { q: int = 9; }
fn main() {
    let b = new B(); println(b.w, b.z, b.s);
    let c = new C(); println(c.q, c.r);
    println(new D().q, new E().q, new E().r, new F().q, new F().r);
    let d = new D(); d.xs.push(3); println(d.xs.len(), new D().xs.len());
}
main();
"#,
        "3 5 text\n6 7\n7 7 8 9 8\n3 2",
    );
}

/// Only the value tells whether `/`, `%` and `-` give an integer or a float.
#[test]
fn remainders_of_untyped_values_keep_their_type_on_every_engine() {
    assert_prints(
        r#"
class B { v; constructor(v) { this.v = v; } }
let b = new B(1.5);
print(b.v % 1);
let q = b.v % 1;
print(q, q + 1, q * 2);
let c = new B(7);
let r = c.v % 4;
print(r, r + 1, c.v % 4 == 3);
fn t(o) { return o.v % 1; }
print(t(b), t(c));
let z: f64 = b.v;
print(z, z % 1);
let w: i64 = c.v;
print(w);
let y: f64 = c.v;
print(y);
fn h(x) { return x / 2; }
print(h(7), h(9) + 1, [1, 2, 4].sum() / 4);
"#,
        "0.5\n0.5 1.5 1.0\n3 4 true\n0.5 0\n1.5 0.5\n7\n7.0\n3 5 1",
    );
}

/// A struct that leaves its function is an object with fixed field positions.
/// It is still a value: containers copy it, and equal fields make it equal.
#[test]
fn structs_that_leave_their_function_stay_values() {
    assert_prints(
        r#"
struct P { x: f64, n: i64 }
struct L { a: P, s: string }
struct B { small: u8, flag: bool, t: [i64] }
struct Big { a: i64, b: i64, c: i64, d: i64, e: i64, f: i64, g: i64 }
fn make(i: i64): P { return P { x: 1.5, n: i }; }
fn line(i: i64): L { return L { a: make(i), s: "s" + i }; }
fn bad(i: i64): i64 { if (i > 2) { throw "too big"; } return i; }
fn risky(i: i64): P { return P { n: bad(i), x: 0.5 }; }
fn untyped(v): P { return P { x: v, n: v }; }
fn add(a: P, b: P): P { return P { x: a.x + b.x, n: a.n + b.n }; }
let sum = make(0);
for (let i = 0; i < 20; i++) { sum = add(sum, make(i)); }
print(sum.n, sum.x);
print(make(3) == make(3), make(3) == make(4));
let l = line(7);
l.a.n = 4;
print(l.a.n, l.s);
print(l);
let xs = [make(1), make(2)];
xs[0].n = 8;
xs.push(make(3));
print(xs[0].n, xs[2].n, xs.length);
try { print(risky(1).n); print(risky(3).n); } catch (e) { print("caught"); }
print(untyped(4).n);
let b = B { small: 200, flag: true, t: [1, 2] };
b.t.push(3);
print(b);
print(Big { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7 }.g);
"#,
        "190 31.5\ntrue false\n4 s7\n{a: {x: 1.5, n: 4, __struct: \"P\"}, s: \"s7\", __struct: \"L\"}\n\
         8 3 3\n1\ncaught\n4\n{small: 200, flag: true, t: [1, 2, 3], __struct: \"B\"}\n7",
    );
}

#[test]
fn an_integer_in_a_float_field_of_a_struct_literal_is_a_float() {
    assert_prints(
        "struct P { x: f64, n: i64 }\n\
         fn make(): P { return P { x: 5, n: 1 }; }\n\
         let p = P { x: 3, n: 2 }; print(p.x / 2, p);\n\
         let q = make(); print(q.x / 2, q);\n\
         q.x = 7; print(q.x / 2, q);",
        "1.5 {x: 3.0, n: 2, __struct: \"P\"}\n2.5 {x: 5.0, n: 1, __struct: \"P\"}\n\
         3.5 {x: 7.0, n: 1, __struct: \"P\"}",
    );
}

/// Length and index count characters, and stay right while the text grows.
#[test]
fn a_growing_text_is_measured_and_indexed_by_character() {
    assert_prints(
        r#"
fn scan(part: string, wanted: string): i64 {
    let s = "";
    let found = 0;
    for (let i = 0; i < 300; i++) {
        s = s + part;
        if (s[s.length - 1] == wanted) { found = found + 1; }
    }
    for (let i = 0; i < s.length; i++) { if (s[i] == wanted) { found = found + 1; } }
    for (let i = s.length - 1; i >= 0; i--) { if (s[i] == wanted) { found = found + 1; } }
    return found * 10000 + s.length;
}
print(scan("ab", "b"), scan("né", "é"), scan("a😀€", "€"));
let t = "aé";
try { print(t[1]); print(t[2]); } catch (e) { print("outside"); }
"#,
        "9000600 9000600 9000900\né\noutside",
    );
}

#[test]
fn text_joins_and_comparisons_agree() {
    assert_prints(
        r#"
fn sizes(n: i64): i64 {
    let c = 0;
    for (let i = 0 - n; i < n; i++) { let t = "n" + i; c = c + t.length; }
    return c;
}
fn hits(words: [string], wanted: string): i64 {
    let c = 0;
    for (let i = 0; i < words.length; i++) {
        if (words[i] == wanted) { c = c + 1; }
        if (words[i] == "beta") { c = c + 10; }
        if (words[i] != "a word that is longer") { c = c + 100; }
    }
    return c;
}
fn measure(s: string): i64 { return s.length + 1; }
print(sizes(120));
let words = ["alpha", "beta", "a word that is longer", "é", ""];
print(hits(words, "é"), hits(words, "a word that is longer"), hits(words, ""));
print(measure("literal"), measure("a" + "é"), measure(""));
print("x" + 0 + -7 + 9223372036854775807 + 1.0 + true + null);
let t = "abc"; print(t.length * 2, "abc".length + t.length, words.length / 2);
"#,
        "862\n411 411 411\n8 3 1\nx0-792233720368547758071.0truenull\n6 6 2",
    );
}

#[test]
fn a_number_that_is_an_address_stays_a_number() {
    // An executable is loaded at 0x400000, so these are addresses of its code
    // and texts.
    assert_prints(
        r#"
fn id(x) { return x; }
fn next(x) { return x + 1; }
fn some(n: i64) { return Some(n); }
class Box { value; constructor(v) { this.value = v; } }
fn wrong(n: i64): i64 {
    let bad = 0;
    if (next(n) != n + 1) { bad = bad + 1; }
    if (id(n) + id(1) != n + 1) { bad = bad + 1; }
    let sum = 0;
    match some(n) { Some(v) => { sum = sum + v; }, None => { sum = 0; } }
    if (sum != n) { bad = bad + 1; }
    let b = new Box(n);
    if (b.value + 1 != n + 1) { bad = bad + 1; }
    if (("" + id(n)).length != 7) { bad = bad + 1; }
    return bad;
}
let bad = 0;
for (let n = 4194304; n < 9000000; n = n + 4099) { bad = bad + wrong(n); }
print(bad);
fn show(x) { return "<" + x + ">"; }
fn typed(s: string) { return "" + show(s) + show(id(s)); }
print(typed("text"), show("text"), "" + id("text") + 1, id("text").length);
let list = [id("in a list"), id(5000000)]; print(list);
"#,
        "0\n<text><text> <text> text1 4\n[\"in a list\", 5000000]",
    );
}

#[test]
fn a_shared_number_can_grow() {
    assert_prints(
        r#"
fn grow(n: i64): i64 {
    let s = 0;
    match Some(n) { Some(v) => { s = s + v; }, None => { s = 0; } }
    return s;
}
fn count(): i64 {
    let c = 0;
    let add = fn(n: i64) { c = c + n; return c; };
    add(200); add(200); add(5000000000);
    return c;
}
print(grow(300), grow(5000000000), count());
"#,
        "300 5000000000 5000000400",
    );
}

#[test]
fn closures_share_variables_and_parameters() {
    assert_prints(
        r#"
class P { x: i64; constructor(x: i64) { this.x = x; } }
fn int(p: i64): i64 { let s = fn(x) { p = p + x; return p; }; s(3); s(4); return p; }
fn float(p: f64): f64 { let s = fn() { p = p * 2.0; return p; }; s(); s(); return p + 0.5; }
fn flag(p: bool) { let g = fn() { p = !p; return p; }; g(); return p; }
fn text(s: string) { let g = fn() { s = s + "!"; return 0; }; g(); g(); return s; }
fn list(a: [i64]): i64 { let g = fn() { a = [7, 8]; return 0; }; g(); return a.length + a[1]; }
fn object(p: P) { let g = fn() { p = new P(9); return 0; }; g(); return p.x; }
fn untyped(p) { let s = fn(x) { p = x; return 0; }; s("t"); let first = "" + p; s(3); return first + p; }
fn seen(p: i64): i64 { let g = fn() { return p; }; p = 300; p++; return g(); }
fn nested(n: i64): i64 {
    let t = 0;
    let a = fn(k: i64) { let b = fn() { k = k + 1; t = t + k; return 0; }; b(); b(); return k; };
    let r = a(n);
    return t * 100 + r;
}
fn word() { let v = "a"; let s = fn(x) { v = x; return 0; }; s("t"); let w = "" + v; s(3); return w + v; }
print(int(1), float(1.25), flag(true), text("a"), list([1]), object(new P(1)));
print(untyped(1), seen(1), nested(5), word());
"#,
        "8 5.5 false a!! 10 9\nt3 301 1307 t3",
    );
}

#[test]
fn a_function_hides_a_built_in_one() {
    assert_prints(
        r#"
fn min(a: i64, b: i64): i64 { return a * 10 + b; }
fn len(a: [i64]): i64 { return a.length + 100; }
fn list(n: i64): [i64] { return [n, n]; }
fn int(p: i64): i64 { return p + 7; }
fn range(n: i64): i64 { if (n == 0) { return 0; } return n + range(n - 1); }
fn string(n: i64) { return "<" + n + ">"; }
fn apply(f, x: i64): i64 { return f(x); }
class Box { v: i64; constructor(v: i64) { this.v = int(v); } sum(): i64 { return min(this.v, 1); } }
print(min(1, 2), len([1]), list(4), int(1), range(4), string(5), apply(int, 1), new Box(2).sum());
export fn sqrt(n: i64): i64 { return n + 1; }
fn local(max: i64): i64 { let sum = max + 1; return sum; }
fn closures(): i64 {
    let max = fn(a: i64, b: i64) { return a * 10 + b; };
    let len = fn(a) { return 5; };
    return max(3, 4) + len([1]);
}
fn called(floor) { return floor(3); }
print(local(3), closures(), called(fn(x) { return x + 70; }), sqrt(9));
"#,
        "12 101 [4, 4] 8 10 <5> 8 91\n4 39 73 10",
    );
}

#[test]
fn names_and_messages_of_the_program_are_text() {
    // Literals reach the runtime as addresses.
    assert_prints(
        r#"
import "std:channel" as ch;
class Item { ping() { return "ping"; } }
async fn main() {
    let c = ch.bounded(3);
    let word = "a literal in a variable";
    await ch.send(c, "a literal");
    await ch.send(c, word);
    await ch.send(c, new Item());
    print(await ch.recv(c));
    print(await ch.recv(c));
    let item = await ch.recv(c);
    print(item.ping());
    try { throw "message"; } catch (e) { print(e); }
}
"#,
        "a literal\na literal in a variable\nping\nmessage",
    );
}

#[test]
fn arguments_of_closures_keep_their_type_in_containers() {
    assert_prints(
        r#"
class C { v; constructor(v) { this.v = v; } }
let list = fn(k) { return [k]; };
let dict = fn(k) { return {"v": k}; };
let object = fn(k) { return new C(k); };
print(list(5), list(0), list("x"), list(1.5), list(true), list(null), list(-3));
print(dict(5)["v"], dict(0)["v"], dict("x")["v"], dict(1.5)["v"], dict(null)["v"]);
print(object(5).v, object(0).v, object(null).v);
fn stored(i: i64) { let n = 1; let s = fn(x) { n = x; return 0; }; s(i); return n; }
fn text(x) { let v = "a"; let s = fn(y) { v = y; return 0; }; s(x); return "" + v; }
print(stored(0), stored(300), text(3), text("b"));
let pick = fn(b: bool) { if (b) { return "yes"; } return "no"; };
print(pick(true), pick(false), pick(1 > 2));
"#,
        "[5] [0] [\"x\"] [1.5] [true] [null] [-3]\n5 0 x 1.5 null\n5 0 null\n0 300 3 b\nyes no no",
    );
}

/// Such an arm runs in place: it changes the variables of the function, also of
/// the module, and its own end with it.
#[test]
fn arms_of_a_match_can_be_blocks() {
    assert_prints(
        r#"
enum Tree { Leaf, Node(i64), Pair(string) }
enum Wrap { One(Tree), None2 }
class Box { v; constructor(v) { this.v = v; } }
fn half(n: i64) { if (n % 2 == 0) { return Some(n / 2); } return None; }
fn sums(n: i64) {
    let t = 0; let f = 0.5; let s = "";
    for (let i = 0; i < n; i++) {
        match half(i) {
            Some(v) => { t = t + v; let t2 = v * 2; f = f + 1.0; if (t2 > 4) { s = s + "x"; } },
            None => { for (let j = 0; j < 2; j++) { if (j == 1) { break; } t += 1; } s = s + "-"; }
        }
    }
    print(t, f, s);
}
sums(9);
fn count(n: i64): i64 { let k = 0; let i = 0; while (i < n) { match i % 3 { 0 => { k = k + 1; i = i + 2; }, _ => { i = i + 1; } } } return k * 100 + i; }
print(count(10), count(50));
fn shadow(x) { let y = "out"; match x { 1 => { let y = "in"; print(y); y = "changed"; }, _ => { y = "other"; } } return y; }
print(shadow(1), shadow(2));
fn closures() { let n = 0; let fs = fn() { n = n + 1; return n; }; match Some(5) { Some(v) => { let g = fn() { n = n + v; return n; }; g(); fs(); }, None => { n = 7; } } return n; }
print(closures());
fn thrown(x) { let r = "none"; try { match x { Some(v) => { r = "before"; throw "bad " + v; }, None => { r = "empty"; } } r = "after"; } catch (e) { r = r + " " + e; } return r; }
print(thrown(Some(3)), thrown(None));
let a = Tree.Node(4); let b = Wrap.One(a); let c = Wrap.One(Tree.Pair("text")); let d = Some(new Box([1, 2]));
fn show(w: Wrap) { return match w { Wrap.One(Tree.Node(n)) => "node " + n, Wrap.One(Tree.Pair(s)) => "pair " + s, Wrap.One(Tree.Leaf) => "leaf", Wrap.None2 => "none" }; }
print(show(b), show(c), show(Wrap.One(Tree.Leaf)), show(Wrap.None2));
match d { Some(box) => { print(box.v.length, d.value.v); }, None => { print("no"); } }
print(a == Tree.Node(4), a == Tree.Node(5), a, [a, Tree.Leaf], a.tag, a.value);
let list = [Some(1), None, Some("two"), Some(2.5), Some(true), Some(null)]; let seen = [];
for (x in list) { match x { Some(v) => { seen.push(v); }, None => { seen.push("nothing"); } } }
print(seen);
let total = 0; match Some(3) { Some(v) => { total = total + v; }, None => {} } print(total);
"#,
        r#"14 5.5 ---x-x
411 1750
in
out other
6
before bad 3 after
node 4 pair text leaf none
2 [1, 2]
true false {tag: "Node", value: 4, __enum: "Tree"} [{tag: "Node", value: 4, __enum: "Tree"}, {tag: "Leaf", __enum: "Tree"}] Node 4
[1, "nothing", "two", 2.5, true, null]
3"#,
    );
    assert_prints(
        r#"
let total = 0; match 3 { 3 => { total = total + 1; }, _ => {} } print(total);
let t2 = 0; let f = fn() { t2 = t2 + 5; }; f(); print(t2);
fn g() { t2 = t2 + 1; } g(); print(t2);
"#,
        "1\n5\n6",
    );
}

#[test]
fn a_variant_without_payload_is_a_value() {
    assert_prints(
        r#"
enum T { A, B(i64) }
let x = T.A;
print(x, [x], None, x.tag, x.__enum);
print(x == T.A, x == T.B(1), T.B(1) == T.B(1), None == None, Some(1) == None);
"#,
        r#"{tag: "A", __enum: "T"} [{tag: "A", __enum: "T"}] {tag: "None", __enum: "Option"} A T
true false true true false"#,
    );
}

/// `--njit` is left out: a value it knows no type for cannot be a float there.
#[test]
fn generic_functions_work_for_every_type() {
    let source = r#"
fn id2<T>(x: T): T { return x; }
fn pick<T>(a: [T], i: i64): T { return a[i]; }
fn swap<T>(a: [T], i: i64, j: i64): [T] { let t: T = a[i]; a[i] = a[j]; a[j] = t; return a; }
fn largest<T>(a: [T]): T { let m: T = a[0]; for (let i = 1; i < a.length; i++) { if (a[i] > m) { m = a[i]; } } return m; }
fn eq<T>(a: T, b: T): bool { return a == b; }
fn cat<T>(a: T): string { return "" + a; }
fn two<A, B>(a: A, b: B): B { return b; }
fn apply<T>(x: T, n: i64): T { if (n == 0) { return x; } return apply(x, n - 1); }
fn deep<T>(x: T, n: i64): i64 { if (n == 0) { return 0; } return 1 + deep([x], n - 1); }
fn wrap<T>(x: T): [T] { return [x]; }
fn some<T>(x: T) { return Some(x); }
fn late<T>(x: T) { let f = fn() { return x; }; return f(); }
fn typed(): f64 { return id2(2.5); }
fn count(): i64 { return id2(7); }
fn hide(id2) { return id2(1); }
class P { v; constructor(v) { this.v = v; } }
print(id2(3), id2("x"), id2(2.5), id2(true), id2([1, 2]), id2(new P(4)).v);
print(pick([1.5, 2.5], 1), pick(["a"], 0), pick([[1], [2]], 1), pick([true], 0));
print(swap([3, 1, 2], 0, 2), largest([3, 1, 2]), largest([1.5, 9.25]), largest([0, -1]));
print(swap(["bb", "a"], 0, 1), swap([1.5, 2.0], 0, 1));
print(eq(1, 1), eq("a", "b"), eq(1.5, 1.5), eq([1], [1]));
print(largest(["b longer text", "c longer text", "a"]), largest(["z", "é"]));
print(cat(3), cat(2.0), cat("s"), cat([1]), cat(true));
print(two(1, "z"), two<i64, f64>(1, 2.5), two("q", 9), id2<i64>(42), id2<string>("hi"), id2<any>(5));
print(apply(4, 3), apply("text", 5), apply(0.5, 2), deep(1, 20), wrap(1), wrap("a"), wrap(2.0));
print(some(1), some("s"), late(5), late("l"), typed(), count(), hide(fn(x) { return x + 1; }));
let u = id2(9007199254740993); let big: i64 = 5; big = id2(u) + 1; print(u, big, id2(big) * 2, id2(1.5) + 1);
try { print(pick([1], 4)); } catch (e) { print("bounds"); }
"#;
    let expected = r#"3 x 2.5 true [1, 2] 4
2.5 a [2] true
[2, 1, 3] 3 9.25 0
["a", "bb"] [2.0, 1.5]
true false true true
c longer text é
3 2.0 s [1] true
z 2.5 9 42 hi 5
4 text 0.5 20 [1] ["a"] [2.0]
{tag: "Some", value: 1, __enum: "Option"} {tag: "Some", value: "s", __enum: "Option"} 5 l 2.5 7 2
9007199254740993 9007199254740994 18014398509481988 2.5
bounds"#;
    for (engine, output) in on_every_engine(source) {
        if engine != "--njit" {
            assert_eq!(text(&output.stdout), expected, "{engine}: {output:?}");
        }
    }
}

/// The reference orders strings in its example of a generic `max`.
#[test]
fn strings_have_an_order() {
    assert_prints(
        r#"
print("a" < "b", "ab" <= "ab", "b" > "é", "" >= "a", "abc" < "abcd", "Z" < "a");
let s = "héllo";
print(s[0] < s[1], s[4] > s[0], s < "i", s >= "héllo", s[1] < "z", s[0] <= s[0]);
let w = ["pear", "fig", "apple", "kiwi"];
for (let i = 0; i < w.length; i++) {
    for (let j = 0; j + 1 < w.length - i; j++) {
        if (w[j] > w[j + 1]) { let t = w[j]; w[j] = w[j + 1]; w[j + 1] = t; }
    }
}
print(w);
"#,
        r#"true true false false true true
true true true true false true
["apple", "fig", "kiwi", "pear"]"#,
    );
}

/// Arithmetic on anything but numbers is an error, not `null`, and stops the
/// caller too. `--njit` knows no types for these values.
#[test]
fn untyped_arithmetic_takes_numbers_only() {
    for (body, shown) in [
        (r#"a * b; } print(f("x", 2));"#, r#""x""#),
        (r#"a - b; } print(f(null, 1));"#, "null"),
        (r#"a / b; } print(f(3, {x: 1}));"#, "{x: 1}"),
        (r#"a % b; } print(f("x", 2));"#, r#""x""#),
        (r#"a < b; } print(f("a", 1));"#, r#""a""#),
        (r#"a >= b; } print(f(1, null));"#, "null"),
    ] {
        let source = format!("fn f(a, b) {{ return {body} print(\"UNREACHABLE\");");
        for (engine, output) in on_every_engine(&source) {
            let all = format!("{}\n{}", text(&output.stdout), text(&output.stderr));
            if engine != "--njit" {
                assert!(!output.status.success(), "{engine}: {body}\n{all}");
                assert_eq!(text(&output.stdout).trim(), "", "{engine}: {body}");
                assert!(
                    all.contains(&format!("Expected number, got: {shown}")),
                    "{engine}: {body}\n{all}"
                );
            }
        }
    }
}

/// `--njit` read the bits of the number as an integer.
#[test]
fn functions_and_closures_read_floats_of_the_module() {
    assert_prints(
        r#"
let half = 0.5;
let sum = half * 2.0 + 1;
class K { fn m() { return half; } }
fn read() { return half; }
fn math() { return half + 1.0; }
fn bump() { half = half + 0.25; return half; }
fn local() { let half = 7; return half; }
fn parameter(half) { return half; }
fn each() { let t = 0; for (sum in 0..3) { t = t + sum; } return t; }
fn show() { return sum - 0.5; }
print(read(), math(), new K().m());
print(bump(), half, read(), local(), parameter(4), each(), sum, show());
let add = fn() { half = half + 0.25; return half; };
let nested = fn() { let inner = fn() { return half * 2.0; }; return inner(); };
fn named() { let inner = fn() { return half + 1.0; }; return inner(); }
print(add(), half, nested(), named());
"#,
        "0.5 1.5 0.5\n0.75 0.75 0.75 7 4 3 2.0 1.5\n1.0 1.0 2.0 2.0",
    );
}

/// For programs that still differ on the JITs, which copy instances and do not
/// know the types of all values.
fn assert_executable_prints(source: &str, expected: &str) {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, source).unwrap();
    let interpreter = adesh()
        .args(["run", "--quiet", "--backend=interpreter"])
        .arg(&program)
        .output()
        .unwrap();
    let mut results = vec![("interpreter", interpreter)];
    for opt in ["-O0", "-O2", "-O3"] {
        results.push((opt, build_and_run(&program, dir.path(), opt)));
    }
    for (engine, output) in results {
        assert!(
            output.status.success(),
            "{engine}: {}",
            text(&output.stderr)
        );
        assert_eq!(text(&output.stdout).trim(), expected, "{engine}");
    }
}

/// One access sees several classes, kinds of value and storage.
#[test]
fn fields_are_found_wherever_they_are() {
    assert_executable_prints(
        r#"
class A { x: i64; y: f64; next; constructor(x) { this.x = x; this.y = 0.5; this.next = null; } }
class B { next; y: f64; x: i64; constructor(x) { this.next = null; this.y = 1.5; this.x = x; } }
class V { v; constructor(v) { this.v = v; } fn set(w) { this.v = w; } fn get() { return this.v; } }
class Big { a; b; c; d; e; f; g; constructor() { this.a = 1; this.b = 2; this.c = 3; this.d = 4; this.e = 5; this.f = 6; this.g = 7; } }
fn x_of(o) { return o.x; }
fn sum(o) { return o.a + o.g; }
let a = new A(1); let b = new B(2);
let total = 0;
for (i in 0..10) { total = total + x_of(a) * 10 + x_of(b); a.x = a.x + 1; b.x = b.x + 2; }
print(total, a.x, b.x, a.y + b.y);
for (w in [1, null, 2.5, "text", true, 9000000000000000, "x"]) { let h = new V(1); h.set(2); h.set(w); print(h.get()); }
let h = new V(1); h.v = new A(11); print(h.v.x, h.v.y);
h.v = new V(new V(7)); print(h.v.v.v);
h.v = 5; h.v = h.v + 1; print(h.v);
let head = null;
for (i in 0..5) { let n = new A(i); n.next = head; head = n; }
let c = head; let s = 0;
while (c != null) { s = s * 10 + c.x; c = c.next; }
print(s);
fn last(): i64 { let t = new A(41); t.x = t.x + 1; return t.x; }
for (i in 0..3) { print(last()); }
print(sum(new Big()));
let arr = [new V(1), new V(2)];
for (e in arr) { e.v = e.v + 1; }
print(arr[0].v, arr[1].v);
print(a);
a.x = a.x + 1; print(a.x);
"#,
        r#"660 11 22 2.0
1
null
2.5
text
true
9000000000000000
x
11 0.5
7
6
43210
42
42
42
8
2 3
<A instance>
12"#,
    );
}

/// Compiled code leaves instances to the runtime once there are threads.
#[test]
fn fields_are_found_after_a_thread_started() {
    assert_executable_prints(
        r#"
class A { x: i64; next; constructor(x) { this.x = x; this.next = null; } }
fn x_of(o: A) { return o.x; }
let a = new A(1); a.next = new A(5);
for (i in 0..5) { a.x = a.x + 1; }
print(x_of(a), a.next.x);
let t = spawn(fn() { return 1; });
for (i in 0..5) { a.x = a.x + 1; }
print(x_of(a), a.next.x);
"#,
        r#"6 5
11 5"#,
    );
}

/// Fast arrays and slots come back once every thread has been joined.
#[test]
fn arrays_and_fields_work_after_threads_were_joined() {
    let source = r#"
class A { x: i64; constructor(x) { this.x = x; } }
fn work(xs: [i64], a: A) {
    for (i in 0..xs.length) { xs[i] = xs[i] + 1; a.x = a.x + xs[i]; }
    xs.push(a.x);
    return new A(a.x);
}
let xs: [i64] = [1, 2, 3];
let a = work(xs, new A(0));
print(xs, a.x);
let t = spawn(fn() { let ys: [i64] = [4, 5]; let b = work(ys, new A(1)); return b.x + ys.length; });
print(t.join());
a = work(xs, a);
print(xs, a.x);
Parallel.forEach(0, 64, fn(i) { let zs: [i64] = [i, i]; work(zs, new A(0)); });
a = work(xs, a);
print(xs, a.x);
"#;
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, source).unwrap();
    for opt in ["-O0", "-O2", "-O3", "--adesh-njit"] {
        let output = if opt.starts_with("--") {
            let mut run = adesh();
            run.args(["run", "--quiet", opt]).arg(&program);
            run.output().unwrap()
        } else {
            build_and_run(&program, dir.path(), opt)
        };
        assert!(output.status.success(), "{opt}: {}", text(&output.stderr));
        assert_eq!(
            text(&output.stdout),
            "[2, 3, 4, 9] 9\n15\n[3, 4, 5, 10, 31] 31\n[4, 5, 6, 11, 32, 89] 89",
            "{opt}"
        );
    }
}

/// `true` became `1` and a character its code where no type was known.
#[test]
fn untyped_booleans_and_characters_stay_what_they_are() {
    assert_executable_prints(
        r#"
class V { v; constructor(v) { this.v = v; } fn get() { return this.v; } }
let h = new V('q'); print(h.v, h.get(), h.v == 'q');
let (x, y, z) = (true, 1, 'c'); print(x, y, z);
let a = [1, true, 'c', 2.5, "s"];
while (a.length > 0) { print(a.pop()); }
let m = { "k": true, "c": 'x' }; print(m["k"], m.k, m["c"]);
if (m["k"]) { print("in"); } if (m["k"] == true) { print("eq"); } if (m["c"] == 'x') { print("ch"); }
print([1, true].map(fn(q) { return q; }), [true, false].map(fn(q) { return q; }), ['a'].map(fn(q) { return q; }));
print([true, false].map(fn(q: bool): bool { return !q; }), [true, false].map(fn(q) { return !q; }));
[1, true, 'c'].forEach(fn(q) { print(q); });
fn named(b: bool): bool { return !b; } print([true, false].map(named));
fn loose(b) { return b == true; } print([true, 1, false].map(loose));
print(["ab", "c"].map(fn(s) { return s.contains("a"); }), [3, 1].reduce(fn(p, q) { return p + q; }, 0), [true, true].reduce(fn(p, q) { return p && q; }, true));
print([1, 2].contains(2), "abc".startsWith("a")); let ok = [1, 2].contains(3); if (!ok) { print("not"); }
for (e in ['a', 'b', 1]) { print(e, e == 'a'); }
for (e in ['a', 'b']) { print(e, e == 'a'); }
for (e in [true, false]) { print(e, !e); }
let s = [[true, 'x'], [2, false]]; print(s[0][0], s[1][1], s[0][1]);
for (r in s) { for (c in r) { print(c); } }
"#,
        r#"q q true
true 1 c
s
2.5
c
true
1
true true x
in
eq
ch
[1, true] [true, false] ['a']
[false, true] [false, true]
1
true
c
[false, true]
[true, true, false]
[true, false] 4 true
true true
not
a true
b false
1 false
a true
b false
true false
false true
true false x
true
x
2
false"#,
    );
}

/// The variable of a loop over mixed values.
#[test]
fn loop_variables_keep_booleans() {
    assert_executable_prints(
        r#"
let a = [1, true]; print(a); print(a[1]);
let b = [true, 1]; print(b); print(b[0]);
for (w in a) { print(w); }
for (w in b) { print(w); }
for (w in [2.5, true, "s"]) { print(w); }
for (w in ["s", true]) { print(w); }
for (w in [true, false]) { print(w); }
"#,
        r#"[1, true]
true
[true, 1]
true
1
true
true
1
2.5
true
s
s
true
true
false"#,
    );
}

/// Closures return booleans and characters to callers with and without types.
#[test]
fn closures_return_booleans_and_characters() {
    assert_executable_prints(
        r#"
print(['a', 1], ('a', "b"), {"k": 'a', "s": "t"}, 'a', "" + ['a']);
let f = fn(x: i64): bool { return x > 1; }; if (f(2)) { print("y"); } if (!f(0)) { print("n"); } print(f(3), f(3) == true, f(0) == f(1));
let g = fn(x) { return x > 1; }; if (g(2) && !g(0)) { print("y"); } print(g(3), [1, 2, 3].filter(g), [1, 2].some(g), [1, 2].every(g));
fn h(q) { return q(5); } print(h(f), h(g)); if (h(f)) { print("hy"); }
let c = fn(): char { return 'z'; }; print(c(), c() == 'z');
let nested = fn(x) { return fn(y) { return x == y; }; }; print(nested(1)(1), nested(1)(2)); if (nested(2)(2)) { print("nn"); }
print([3, 1, 2].sort(fn(a, b) { return a - b; }));
fn mk(): bool { let t = fn() { return true; }; return t(); } print(mk()); if (mk()) { print("mk"); }
"#,
        r#"['a', 1] ('a', "b") {k: 'a', s: "t"} a ['a']
y
n
true true true
y
true [2, 3] true false
true true
hy
z true
true false
nn
[1, 2, 3]
true
mk"#,
    );
}

/// `print` showed the code of a character variable.
#[test]
fn characters_print_as_characters() {
    assert_executable_prints(
        r#"
let z = 'c'; print(z);
fn f() { let w = 'd'; print(w); let (a, b) = ('e', true); print(a); print(b); print(a, b); let q = [a]; print(q); return a; }
print(f());
print('c'); print('é', 1, "s"); println(z);
fn up(c: char): char { return c; } print(['a', 'b'].map(up)); let k = up; print(k('q'));
fn inv(b: bool): bool { return !b; } let i2 = inv; print(i2(true), i2(false)); if (i2(false)) { print("i"); }
fn app(ff, v) { return ff(v); } print(app(fn(b: bool): bool { return !b; }, true));
for (c in ['x', 'y']) { print(c); if (c == 'y') { print("Y"); } }
class C { c: char; b: bool; constructor(c, b) { this.c = c; this.b = b; } fn g(): char { return this.c; } }
let o = new C('p', false); print(o.c, o.b, o.g()); print(o.c); if (o.c == 'p' && !o.b) { print("ok"); } o.b = true; o.c = 'u'; print(o.b, o.c, o.g() == 'u');
"#,
        r#"c
d
e
true
e true
['e']
e
c
é 1 s
c
['a', 'b']
q
false true
i
false
x
y
Y
p false p
p
ok
true u true"#,
    );
}

/// Native code ran the module first and `main` once at the end, however the
/// module called it.
#[test]
fn main_runs_where_it_is_called() {
    assert_prints(
        r#"
let x = 1;
fn main() { print("main", x); x = x + 1; }
print("before");
main();
print("after", x);
main();
print("last", x);
"#,
        "before\nmain 1\nafter 2\nmain 2\nlast 3",
    );
    // Without a call in the module it also runs at the end.
    assert_prints(
        r#"
fn main() { print("main"); }
fn go() { main(); }
go();
print("module");
"#,
        "main\nmodule\nmain",
    );
    assert_prints(
        "fn main() { print(\"main\"); }\nprint(\"module\");",
        "module\nmain",
    );
    assert_prints(
        "print(\"module\");\nfn main() { print(\"main\"); }\nmain();",
        "module\nmain",
    );
}

/// `--njit` runs the module again for each call.
#[test]
fn main_can_call_itself() {
    assert_executable_prints(
        r#"
let n = 0;
fn main() { n = n + 1; print("main", n); if (n < 3) { main(); } }
print("module");
main();
"#,
        "module\nmain 1\nmain 2\nmain 3",
    );
}

/// The thread took a closure for the address of code, or called its code
/// without what it had captured.
#[test]
fn threads_run_closures() {
    let source = r#"
import thread;
fn work() { print("function"); }
fn failing() { throw "bad"; }
let k = 5;
let words = ["a", "b"];
let t = thread.spawn(fn() { print(k + 1, words[1], words.length); });
t.join();
fn start() {
    let own = 7;
    let named = fn() { print("named", own, k); };
    return thread.spawn(named);
}
start().join();
thread.spawn(work).join();
for (i in 0..20) { let t = thread.spawn(fn() { let s = "text " + i; }); t.join(); }
thread.spawn(failing).join();
fn count(name) { let n = 0; for (i in 0..200000) { n = n + 1; } print(name, n); }
let threads = [thread.spawn(fn() { count("stored"); })];
for (t in threads) { t.join(); }
fn wait(t) { t.join(); }
wait(thread.spawn(fn() { count("passed"); }));
print("end");
"#;
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, source).unwrap();
    for opt in ["-O0", "-O2", "-O3", "--adesh-njit"] {
        let output = if opt.starts_with("--") {
            let mut run = adesh();
            run.args(["run", "--quiet", opt]).arg(&program);
            run.output().unwrap()
        } else {
            build_and_run(&program, dir.path(), opt)
        };
        let errors = text(&output.stderr);
        assert!(output.status.success(), "{opt}: {errors}");
        assert_eq!(
            text(&output.stdout),
            "6 b 2\nnamed 7 5\nfunction\nstored 200000\npassed 200000\nend",
            "{opt}"
        );
        assert!(errors.contains("error]: bad"), "{opt}: {errors}");
    }
}

/// `spawn` of a call evaluates the argument here and the rest in the thread.
#[test]
fn spawned_calls_return_their_result() {
    let source = r#"
fn twice(n: i64): i64 { return n * 2; }
fn inverse(b: bool): bool { return !b; }
async fn main() {
    let k = 5;
    let a = spawn twice(21);
    print(await a);
    let b = spawn (fn() { return k + 1; });
    print(await b);
    let c = spawn inverse(false);
    print(await c);
}
main();
"#;
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, source).unwrap();
    for opt in ["-O0", "-O2", "-O3"] {
        let output = build_and_run(&program, dir.path(), opt);
        assert!(output.status.success(), "{opt}: {}", text(&output.stderr));
        assert_eq!(text(&output.stdout), "42\n6\ntrue", "{opt}");
    }
}

/// Tables with a random order must not decide about registers or imports.
#[test]
fn repeated_builds_give_the_same_files() {
    let source = r#"
fn f(a: i64, b: i64, c: i64): i64 {
    let x = a; let y = b; let z = c; let i = 0;
    while (i < 100) { x = x + y % 7; y = y + z; z = z + x % 3; i = i + 1; }
    return x + y + z;
}
let names = ["b", "a"]; names.push("c");
for (n in names) { print(n, f(1, 2, 3), 1.5); }
"#;
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, source).unwrap();
    for (kind, name) in [("--emit=obj", "output.o"), ("--emit=exe", "output")] {
        let build = || {
            let file = dir.path().join(name);
            let output = adesh()
                .args(["build", "-O2", kind])
                .arg(&program)
                .arg("-o")
                .arg(&file)
                .output()
                .unwrap();
            assert!(output.status.success(), "{}", text(&output.stderr));
            std::fs::read(&file).unwrap()
        };
        let first = build();
        for _ in 0..5 {
            assert!(build() == first, "{kind} differs");
        }
    }
}

/// Compiled code writes the fields of a new instance itself, if they come in
/// the usual order.
#[test]
fn constructors_write_fields_in_any_order() {
    assert_executable_prints(
        r#"
class P { a; b; c;
  constructor(m, v) {
    if (m == 0) { this.a = v; this.b = v; this.c = v; }
    if (m == 1) { this.c = v; this.a = v; this.b = null; }
    if (m == 2) { this.a = v; this.a = 5; this.a = v; this.b = this; this.b = null; this.c = 2.5; }
    if (m == 3) { this.a = v; throw "stop"; }
    if (m == 4) { this.a = null; this.b = 1; this.c = "x"; }
  }
}
struct S { x: i64; y: f64; }
class Q { s; n: i64; f: f64; next; constructor(s, n) { this.s = s; this.n = n; this.f = 0.5; this.next = null; } }
class Base { id; constructor(id) { this.id = id; } fn name() { return "base"; } }
class Derived extends Base { extra; constructor(id, extra) { super(id); this.extra = extra; } fn name() { return "derived"; } }
class Plain { n = 3; fn get() { return this.n; } }
fn show(o) { if (o == null) { return "null"; } return "" + o; }
for (round in 0..3) {
  for (m in [0, 1, 2, 4]) {
    let inner = new Base(m + 10);
    let p = new P(m, inner);
    let id = 0; if (p.a != null) { id = p.a.id; }
    print(round, m, id, p.b == null, inner.id);
    inner.id = 99;
    if (p.a != null) { print(p.a.id); }
  }
  for (v in [1, 2.5, true, "text", 9000000000000000, null]) { let p = new P(0, v); print(p.a, p.b, p.c); }
  try { let p = new P(3, new Base(1)); print("no"); } catch (e) { print("caught", e); }
  let s = S { x: 1, y: 2.0 };
  let q = new Q(s, round);
  s.x = 50;
  print(q.s.x, q.s.y, q.n, q.f, q.next == null);
  q.s.x = 7; q.n = q.n + 1; q.f = q.f * 3.0; q.next = new Q(s, 8); q.next = q.next; print(q.s.x, s.x, q.n, q.f, q.next.s.x, q.next.n);
  q.next = null; q.next = new Q(s, 9); print(q.next.n);
  let d = new Derived(round, new Derived(5, 6));
  print(d.id, d.name(), d.extra.id, d.extra.extra, d instanceof Base);
  print(new Plain().get());
}
let chain = null;
for (i in 0..1000) { let b = new P(0, chain); chain = b; }
let n = 0; let c = chain; while (c != null) { n = n + 1; c = c.b; }
print(n);
"#,
        "\
0 0 10 false 10
99
0 1 11 true 11
99
0 2 12 true 12
99
0 4 0 false 14
1 1 1
2.5 2.5 2.5
true true true
text text text
9000000000000000 9000000000000000 9000000000000000
null null null
caught stop
1 2.0 0 0.5 true
7 50 1 1.5 50 8
9
0 derived 5 6 true
3
1 0 10 false 10
99
1 1 11 true 11
99
1 2 12 true 12
99
1 4 0 false 14
1 1 1
2.5 2.5 2.5
true true true
text text text
9000000000000000 9000000000000000 9000000000000000
null null null
caught stop
1 2.0 1 0.5 true
7 50 2 1.5 50 8
9
1 derived 5 6 true
3
2 0 10 false 10
99
2 1 11 true 11
99
2 2 12 true 12
99
2 4 0 false 14
1 1 1
2.5 2.5 2.5
true true true
text text text
9000000000000000 9000000000000000 9000000000000000
null null null
caught stop
1 2.0 2 0.5 true
7 50 3 1.5 50 8
9
2 derived 5 6 true
3
1000",
    );
}

/// A struct is a value: what a function does to its argument stays there.
#[test]
fn functions_get_their_own_copy_of_a_struct() {
    assert_prints(
        r#"
struct S { x: i64; y: f64; }
struct T { s: S; n: i64; }
class C { fn m(s: S) { s.x = 11; return s.x; } }
class Q { s; constructor(s) { this.s = s; } }
class N { n: i64 = 1; }
fn typed(s: S) { s.x = 9; return s.x; }
fn untyped(s) { s.x = 8; return s.x; }
fn deep(t: T) { t.s.x = 5; t.n = 6; return t.s.x + t.n; }
fn give(s: S): S { s.x = 77; return s; }
fn same(s: S): S { return s; }
fn alias(s: S) { let t = s; t.x = 31; return t.x; }
fn rebind(s: S) { s = S { x: 4, y: 1.0 }; s.x = 44; return s.x; }
fn pass(s: S) { return typed(s) * 100 + s.x; }
fn branch(s: S, yes: bool) { if (yes) { s.x = 6; } for (i in 0..2) { s.y = 1.5; } return s.y; }
fn fails(s: S) { s.x = 3; throw "stop"; }
fn shared(c) { c.n = 5; return c.n; }
let a = S { x: 1, y: 2.0 };
print(typed(a), untyped(a), new C().m(a), rebind(a), pass(a), branch(a, true), a.x, a.y);
let b = S { x: 1, y: 2.0 };
let t = T { s: b, n: 2 };
print(deep(t), t.s.x, t.n);
let d = S { x: 1, y: 2.0 };
let e = give(d);
print(e.x, d.x);
let f = S { x: 1, y: 2.0 };
let g = same(f);
g.x = 40;
print(g.x, f.x);
let h = S { x: 1, y: 2.0 };
print(alias(h), h.x);
let l = fn(s) { s.x = 12; return s.x; };
let k = S { x: 1, y: 2.0 };
print(l(k), k.x);
try { fails(k); } catch (error) { print(error, k.x); }
let q = new Q(k);
k.x = 50;
print(q.s.x);
let n = new N();
print(shared(n), n.n);
"#,
        "9 8 11 44 901 1.5 1 2.0\n11 1 2\n77 1\n40 1\n31 1\n12 1\nstop 1\n1\n5 5",
    );
}

#[test]
fn increments_give_the_right_value_everywhere() {
    assert_prints(
        r#"
struct S { x: i64; y: f64; }
class C {
    n: i64 = 0; f: f64 = 1.5; s;
    constructor() { this.n++; }
    fn next() { this.n++; return this.n; }
    fn old() { return this.n++; }
}
fn bump(s: S) { s.x++; s.y++; ++s.x; return s.x; }
fn half(x: f64) { let y = x++; return y + x; }
let z = 5;
let a = ++z;
let b = z++;
print(a, b, z);
let s = S { x: 1, y: 2.5 };
print(bump(s), s.x);
s.x++; s.y--;
print(s.x, s.y);
let c = new C();
print(c.n, c.next(), c.old(), c.n);
c.f++;
let d = c.n++; let e = ++c.n; let f = c.f--;
print(d, e, f, c.n, c.f);
c.s = S { x: 7, y: 0.5 };
c.s.x++;
print(c.s.x);
let g = 1.5;
let h = g++;
print(g, h, half(1.5));
let l = [1.5, 2.5];
l[0]++;
let m = l[1]--;
print(l[0], l[1], m);
let i = [1, 2];
i[1]++;
let j = i[0]++;
print(i[0], i[1], j);
let o = {"k": 1};
o["k"]++;
print(o["k"]);
let w: i32 = 5;
w++;
let v = ++w;
print(w, v);
"#,
        "6 6 7\n3 1\n2 1.5\n1 2 2 3\n3 5 2.5 5 1.5\n8\n2.5 1.5 4.0\n2.5 1.5 2.5\n2 3 1\n2\n7 7",
    );
}

/// The largest numbers, in places without a static type. The interpreter and
/// `--njit` continue with a larger number instead.
#[test]
fn untyped_sums_do_not_wrap() {
    assert_prints_except(
        "--backend=interpreter --njit",
        r#"
class C { n: i64 = 0; u = 0; }
fn field(c: C) { return c.n + 1; }
fn stored(c: C) { c.n = c.n + 1; return c.n; }
fn step(c: C) { c.n++; return c.n; }
fn untyped(c) { return c.u + 1; }
fn argument(x) { return x + 1; }
let c = new C();
c.n = 9223372036854775807;
c.u = 9223372036854775807;
try { print(field(c)); } catch (e) { print(e); }
try { print(stored(c)); } catch (e) { print(e); }
try { print(step(c)); } catch (e) { print(e); }
try { print(untyped(c)); } catch (e) { print(e); }
try { print(argument(9223372036854775807)); } catch (e) { print(e); }
print(c.n);
"#,
        "integer overflow\ninteger overflow\ninteger overflow\ninteger overflow\ninteger overflow\n9223372036854775807",
    );
}

#[test]
fn bit_operations_keep_the_width_of_their_type() {
    assert_prints(
        r#"
let b: u8 = 200; let w: i32 = 3; let sm: i8 = 100; let k = 3; let u2: u16 = 65535;
print(b << 1, ~b, sm << 1, b << k, b ^ 255, w << 31, ~w, u2 << 4, ~u2, sm >> 1, b >> 2, k << 62, ~sm);
for (c in [-1, 0, 7, 8, 31, 32, 63, 64]) {
  try { print(b << c); } catch (e) { print(c, e); }
  try { print(w >> c); } catch (e) { print(c, e); }
  try { print(k << c); } catch (e) { print(c, e); }
}
fn narrow(n: i64): u8 { let r: u8 = 200; for (_i in 0..n) { r = (r << 1) ^ 3; r = ~r; } return r; }
fn signed(n: i64): i32 { let r: i32 = 77; for (_i in 0..n) { r = (r << 5) ^ 3; } return r; }
fn wide(n: i64): u64 { let r: u64 = 1; for (_i in 0..n) { r = (r << 1) | 1; } return r >> 1; }
fn sum(n: i64): i64 { let r: i64 = 0; for (i in 60..n) { r = r + (1 << i); } return r; }
print(narrow(1), narrow(2), narrow(9), signed(9), wide(70), sum(63));
try { print(sum(66)); } catch (e) { print(e); }
"#,
        "144 55 -56 64 55 -2147483648 -4 65520 0 50 50 -4611686018427387904 -101\n-1 invalid shift amount: expected 0 <= count < 8\n-1 invalid shift amount: expected 0 <= count < 32\n-1 invalid shift amount: expected 0 <= count < 64\n200\n3\n3\n0\n0\n384\n8 invalid shift amount: expected 0 <= count < 8\n0\n768\n31 invalid shift amount: expected 0 <= count < 8\n0\n6442450944\n32 invalid shift amount: expected 0 <= count < 8\n32 invalid shift amount: expected 0 <= count < 32\n12884901888\n63 invalid shift amount: expected 0 <= count < 8\n63 invalid shift amount: expected 0 <= count < 32\n-9223372036854775808\n64 invalid shift amount: expected 0 <= count < 8\n64 invalid shift amount: expected 0 <= count < 32\n64 invalid shift amount: expected 0 <= count < 64\n108 36 84 -969831325 9223372036854775807 8070450532247928832\ninvalid shift amount: expected 0 <= count < 64",
    );
}

#[test]
fn truth_of_nan_and_empty_values() {
    assert_prints(
        r#"
let nan = 0.0 / 0.0; let zero = 0.0; let one = 1.5;
print(nan ? 1 : 2, zero ? 1 : 2, one ? 1 : 2, !nan, !zero, !one, nan || 5, nan && 5);
let c = 0; while (nan && c < 3) { c = c + 1; } print(c);
"#,
        "2 2 1 true true false 5 NaN\n0",
    );
}

#[test]
fn untyped_operands_are_checked_by_every_operator() {
    assert_prints_except(
        "--njit",
        r#"
fn id(x) { return x; }
fn add(x, y: f64) { return x + y; }
print(id("x") + 1.5, 1.5 + id("x"), id(2) + 1.5, add("s", 2.0), add(1, 2.0), id([1]) + id([2]));
print(id("a") == 0.0, id(null) == 0.0, id(0) == 0.0, 1.5 == id(1.5), id("a") != 1.5);
print(id(3) * 0.5, id(7) % 2.5, id(6) & 3, id(1) << 62, ~id(5), -id(1.5));
let d: i64 = 5764607523034234885; let u: u64 = 18446744073709551615;
print(id(d) & 7, id(d) | 8, id(d) ^ 1, id(d) >> 3, 7 & id(d), ~id(d), id(d) + 0.0);
print(id(u) & 255, id(u) >> 60, ~id(u), id(u) ^ 1, id(u));
let bad = [
  () => { return id("a") * 2.0; }, () => { return id(null) - 2.0; }, () => { return 2.0 / id("3"); },
  () => { return id(null) + 2.0; }, () => { return id(null) + 1; }, () => { return id(true) + 1; },
  () => { return id(1.5) & 1; }, () => { return id("a") | 1; }, () => { return ~id(1.5); },
  () => { return id(4.0) >> 1; }, () => { return id(true) & 1; }, () => { return 1 << id(64); },
];
for (f in bad) { try { print(f()); } catch (e) { print(e); } }
"#,
        "x1.5 1.5x 3.5 s2.0 3.0 [1, 2]\nfalse false true true true\n1.5 2.0 2 4611686018427387904 -6 -1.5\n5 5764607523034234893 5764607523034234884 720575940379279360 5 -5764607523034234886 5764607523034235000.0\n255 15 0 18446744073709551614 18446744073709551615\nExpected number, got: \"a\"\nExpected number, got: null\nExpected number, got: \"3\"\nExpected number, got: null\nExpected number, got: null\nExpected number, got: true\nbitwise operation requires an integer operand (use a typed integer for values beyond the exact number range)\nbitwise operation requires an integer operand (use a typed integer for values beyond the exact number range)\nbitwise operation requires an integer operand (use a typed integer for values beyond the exact number range)\nbitwise operation requires an integer operand (use a typed integer for values beyond the exact number range)\nbitwise operation requires an integer operand (use a typed integer for values beyond the exact number range)\ninvalid shift amount: expected 0 <= count < 64",
    );
}

#[test]
fn operators_that_choose_an_operand_keep_its_type() {
    assert_prints_except(
        "--njit",
        r#"
fn id(x) { return x; }
let f = 1.5; let z = 0.0; let n: i64 = 7; let t = true; let s = "text";
print(id("x") || f, id(0) || f, f || id("x"), z || id("x"));
print(f && n, n && f, z || n, t && n, n && t, s || n, t && s, s && t);
print(id(null) || "lit", id("a") && "lit", !(id(0) || f), id(null) && f);
print(t ? f : id("x"), t ? id("x") : n, t ? n : f);
if (id("")) { print("text"); } else { print("empty"); }
"#,
        "x 1.5 1.5 x\n7 1.5 7 7 true text text true\nlit lit false null\n1.5 x 7\nempty",
    );
}

#[test]
fn large_integers_without_static_type() {
    assert_prints_except(
        "--njit --adesh-njit",
        r#"
fn id(x) { return x; }
class Box { v = 0; }
let d: i64 = 5764607523034234885; let e: i64 = 8070450532247928839;
print(id(d), id(e), id(d) == d, id(d) < e, id(d) - 1, id(d) + 0);
let list = [id(d), e]; print(list, list.map((x) => x - 1));
let v = id(d); v = v - 3; print(v);
"#,
        "5764607523034234885 8070450532247928839 true true 5764607523034234884 5764607523034234885\n[5764607523034234885, 8070450532247928839] [5764607523034234884, 8070450532247928838]\n5764607523034234882",
    );
}

#[test]
fn numbers_have_their_methods() {
    assert_prints(
        r#"
fn id(x) { return x; }
let f = 1.5; let n = -3; let big: i64 = 9007199254740991; let nan = 0.0 / 0.0;
print(f.abs(), (f - 3.0).abs(), n.abs(), id(f).abs(), id(n).abs(), big.abs());
print(f.floor(), f.ceil(), f.round(), f.trunc(), n.floor(), id(f).floor(), id(n).round());
print(f.sqrt(), (9).sqrt(), (27).cbrt(), f.fract(), f.sign(), n.sign(), id(-2.5).sign());
print(f.pow(2), n.pow(2), (2).pow(-1), id(2).pow(10), f.clamp(0.0, 1.0), (7).clamp(1, 5));
print(f.toFixed(1), (5).toFixed(2), id(2.0).toFixed(3), f.toString(), n.toString());
print((4).isEven(), (4).isOdd(), n.isOdd(), f.isInteger(), nan.isNaN(), f.isFinite(), (1.0 / 0.0).isInfinite());
let total = 0.0; for (i in 0..5) { total = total + (i * 0.5 - 1.0).abs(); } print(total);
try { print(id(1.5).foo()); } catch (e) { print("failed"); }
try { print(id(null).foo()); } catch (e) { print("failed"); }
try { print((7).clamp(5, 1)); } catch (e) { print("failed"); }
"#,
        "1.5 1.5 3 1.5 3 9007199254740991\n1.0 2.0 2.0 1.0 -3 1.0 -3\n1.224744871391589 3.0 3.0 0.5 1.0 -1 -1.0\n2.25 9 0.5 1024 1.0 5\n1.5 5.00 2.000 1.5 -3\ntrue false true false true true true\n3.0\nfailed\nfailed\nfailed",
    );
}

#[test]
fn narrow_arrays_keep_their_elements() {
    assert_prints(
        r#"
fn sieve(n: i64): i64 { let p: [bool] = []; let i = 0; while (i <= n) { p.push(true); i = i + 1; } p[0] = false; p[1] = false; i = 2; while (i * i <= n) { if (p[i]) { let j = i * i; while (j <= n) { p[j] = false; j = j + i; } } i = i + 1; } let c = 0; i = 0; while (i <= n) { if (p[i]) { c = c + 1; } i = i + 1; } return c; }
fn bytes(n: i64): i64 { let a: [u8] = []; let i = 0; while (i < n) { a.push((i % 256) as u8); i = i + 1; } let s = 0; i = 0; while (i < n) { a[i] = a[i] ^ 85; s = s + (a[i] as i64); i = i + 1; } return s; }
fn signed(n: i64): i64 { let a: [i8] = []; let b: [i16] = []; let c: [i32] = []; let i = 0; while (i < n) { a.push((i % 200 - 100) as i8); b.push(((i * 37) % 60000 - 30000) as i16); c.push((0 - i) as i32); i = i + 1; } let s = 0; i = 0; while (i < n) { s = s + (a[i] as i64) + (b[i] as i64) * 2 + (c[i] as i64); i = i + 1; } return s; }
print(sieve(300), bytes(400), signed(300));
let u: [u8] = [1, 2, 3]; for (let k = 0; k < 20; k++) { u[k % 3] = (u[k % 3] + 1) as u8; } print(u, u[-1], u.length);
try { u[0] = 300; print(u); } catch (e) { print("range"); }
try { print(u[3]); } catch (e) { print("bounds"); }
let v: [i8] = [-1, -128, 127]; let t = 0; for (let k = 0; k < 30; k++) { t = t + (v[k % 3] as i64); } print(t, v); v.push(-5); print(v[3], v);
let fl: [bool] = [true, false]; for (let k = 0; k < 9; k++) { fl[0] = !fl[0]; } print(fl, fl[0]);
"#,
        "62 44216 -14731100\n[8, 9, 9] 9 3\nrange\nbounds\n-20 [-1, -128, 127]\n-5 [-1, -128, 127, -5]\n[false, false] false",
    );
}

#[test]
fn single_precision_fields_and_elements_are_widened() {
    assert_prints_except(
        WITHOUT_CRANELIFT_JIT,
        r#"
fn wide(n: i64): u64 { let a: [u64] = []; let i = 0; while (i < n) { a.push(9223372036854775808 as u64); i = i + 1; } a[1] = 7; return a[0] + a[1]; }
fn single(n: i64): f64 { let a: [f32] = []; let i = 0; while (i < n) { a.push((i as f32) * (0.5 as f32)); i = i + 1; } let s = 0.0; i = 0; while (i < n) { s = s + (a[i] as f64); i = i + 1; } return s; }
print(wide(40), single(100));
struct P { x: f32, n: i64 }
class C { v: f32; constructor(v: f32) { this.v = v; } twice(): f32 { return this.v + this.v; } wide(): f64 { return this.v as f64; } }
fn half(x: f32): f32 { return x * (0.5 as f32); }
let p = P { x: 1.5, n: 2 }; print(p.x as f64, p.x + p.x, (p.x + p.x) as f64, -p.x, p.x * 2.0);
p.x = p.x + (0.25 as f32); print(p.x, half(p.x));
let c = new C(2.5 as f32); print(c.v, c.twice(), c.wide(), c.v * c.v);
let a: [f32] = [1.5, -2.0]; print(a[0] + a[0], a[0] * 2.0, (a[0] + a[0]) as f64, -a[0], a[0] > a[1]);
let q = a[0]; print(q as f64, q + a[1], half(a[1])); let s: f64 = a[0]; print(s);
let t = 0.0; for (let i = 0; i < 20; i++) { a[i % 2] = a[i % 2] + (0.5 as f32); t = t + a[0]; } print(t, a, a[0] as i64);
print(9223372036854775813 as u64, 9223372036854775813 as f64 > 1.0); let b = 9223372036854775813; let u = b as u64; print(u - 5);
"#,
        "9223372036854775815 2475.0\n1.5 3.0 3.0 -1.5 3.0\n1.75 0.875\n2.5 5.0 2.5 6.25\n3.0 3.0 3.0 -1.5 true\n1.5 -0.5 -1.0\n1.5\n85.0 [6.5, 3.0] 6\n9223372036854775813 true\n9223372036854775808",
    );
}

#[test]
fn computed_booleans_stay_booleans_in_containers() {
    assert_prints(
        r#"
let f = [true]; f[0] = !f[0]; f.push(1 > 2); f.push(!f[0]); print(f, f.includes(2 > 1), f.indexOf(1 > 2));
let o = {"a": 1}; o["b"] = 3 > 2; print(o["b"]);
"#,
        "[false, false, true] true 0\ntrue",
    );
}

#[test]
fn nested_arrays_keep_their_rows() {
    assert_prints(
        r#"
fn make(n: i64): [[f64]] { let m: [[f64]] = []; for (i in 0..n) { let r: [f64] = []; for (j in 0..n) { r.push((i * j) as f64 + 0.5); } m.push(r); } return m; }
fn trace(a: [[f64]], b: [[f64]], n: i64): f64 { let t = 0.0; for (i in 0..n) { for (j in 0..n) { for (k in 0..n) { t = t + a[i][k] * b[k][j]; } } } return t; }
fn paths(n: i64): i64 { let d: [[i64]] = []; for (i in 0..n) { let r: [i64] = []; for (j in 0..n) { r.push(1); } d.push(r); } for (let i = 1; i < n; i++) { for (let j = 1; j < d[i].length; j++) { d[i][j] = d[i - 1][j] + d[i][j - 1]; } } return d[n - 1][n - 1]; }
fn jagged(): i64 { let g: [[i32]] = [[1, 2, 3], [], [-4]]; let s = 0; for (let r = 0; r < 12; r++) { for (let i = 0; i < g.length; i++) { for (let j = 0; j < g[i].length; j++) { s = s + (g[i][j] as i64); } } } g[1].push(7); g.push([9, 9]); for (let r = 0; r < 12; r++) { s = s + (g[1][0] as i64) + (g[3][1] as i64) + g[1].length; } return s; }
fn deep(): i64 { let c: [[[i64]]] = [[[1, 2], [3, 4]], [[5, 6], [7, 8]]]; let s = 0; for (let r = 0; r < 6; r++) { for (i in 0..2) { for (j in 0..2) { for (k in 0..2) { c[i][j][k] = c[i][j][k] + 1; s = s + c[i][j][k]; } } } } return s; }
fn flags(): i64 { let f: [[bool]] = [[true, false], [false, false]]; let c = 0; for (let r = 0; r < 10; r++) { f[1][r % 2] = !f[1][r % 2]; if (f[1][0]) { c = c + 1; } } return c; }
print(trace(make(8), make(8), 8), paths(10), jagged(), deep(), flags());
let m = make(3); let t = 0.0; for (let r = 0; r < 9; r++) { t = t + m[r % 3][1]; }
let row = m[1]; row[0] = 99.0; m[2][2] = -1.0; print(t, m, row, m[1][-1], m[-1][0]);
m[0] = [7.5]; for (let r = 0; r < 9; r++) { t = t + m[r % 3][0]; } print(t, m[0].length, m.length);
try { print(m[0][1]); } catch (e) { print("read"); }
try { print(m[3][0]); } catch (e) { print("row"); }
try { m[1][3] = 1.0; } catch (e) { print("write"); }
try { m[1][9223372036854775807] = 1.0; } catch (e) { print("far"); }
print(m);
"#,
        "116160.0 48620 228 384 6\n13.5 [[0.5, 0.5, 0.5], [0.5, 1.5, 2.5], [0.5, 2.5, -1.0]] [99.0, 1.5, 2.5] 2.5 0.5\n39.0 1 3\nread\nrow\nwrite\nfar\n[[7.5], [0.5, 1.5, 2.5], [0.5, 2.5, -1.0]]",
    );
}

#[test]
fn shared_float_variables_hold_floats() {
    assert_prints(
        r#"
let m: [[f64]] = [[0.5, 1.5]]; let t = 0.0; let calls = 0; let kept = 0.5;
fn seen() { return kept; }
for (let r = 0; r < 4; r++) { t = t + m[0][1]; calls = calls + 1; }
for (let r = 0; r < 4; r++) { kept = kept + m[0][r % 2]; }
print(t, calls, kept, seen());
let word = "a"; for (let r = 0; r < 3; r++) { word = word + r; } print(word);
let f = () => t + 1.0; t = 2.0; print(t);
let sum = 0.0; let n2: [[f64]] = [[0.5, 1.5]]; fn add(m2: [[f64]]) { for (let r = 0; r < 4; r++) { sum = sum + m2[0][r % 2]; } } sum = sum + n2[0][0]; add(n2); print(sum);
"#,
        "6.0 4 4.5 4.5\na012\n2.0\n4.5",
    );
}

/// `-O2` and `-O3` put the bodies of small functions in the place of calls.
#[test]
fn small_functions_do_the_same_inside_their_callers() {
    assert_prints(
        r#"
struct P { x: f64, y: f64 }
class Box { v: i64; constructor(v: i64) { this.v = v; } held(): i64 { return this.v; } bump(by: i64) { this.v = this.v + by; } }
fn clamp3(x: i64, lo: i64, hi: i64): i64 { if (x < lo) { return lo; } if (x > hi) { return hi; } return x; }
fn sign(x: f64): f64 { if (x < 0.0) { return -1.0; } else if (x > 0.0) { return 1.0; } return 0.0; }
fn pick(n: i64, i: i64): i64 { let a: [i64] = [n, n + 1, n * 2]; a[1] = a[1] + a[0]; return a[i]; }
fn norm(p: P): f64 { return p.x * p.x + p.y * p.y; }
fn collatz(n: i64): i64 { let c = 0; let x = n; while (x != 1) { if (x % 2 == 0) { x = x / 2; } else { x = 3 * x + 1; } c = c + 1; } return c; }
fn check(x: i64): i64 { if (x == 13) { throw "unlucky"; } return x + 1; }
fn twice(x: i64): i64 { return check(x) + check(x + 1); }
fn even(n: i64): bool { if (n == 0) { return true; } return odd(n - 1); }
fn odd(n: i64): bool { if (n == 0) { return false; } return even(n - 1); }
fn small(x: i64): u8 { return (x & 255) as u8; }
fn name(x: i64): string { if (x > 2) { return "big"; } return "small" + x; }
fn swap(a: i64, b: i64): i64 { return a * 10 - b; }
fn note(x: i64) { if (x == 3) { print("three"); } }
fn main() {
    let a: [i64] = [5, 1, 4, 2, 3]; let s = 0; let f = 0.0;
    for (let i = 0; i < 5; i++) { s = s + clamp3(a[i], 2, 4) * pick(i, i % 3) * swap(i, swap(i, 1)); f = f + sign(f - 1.5) + sign(i as f64); a[i] = s + 0; note(i); }
    print(s, f, a);
    let p = P { x: 1.5, y: 2.0 }; for (let i = 0; i < 3; i++) { p.x = p.x + norm(p) * 0.5; } print(p.x);
    let t = 0; for (let n = 1; n < 30; n++) { t = t + collatz(n) - (small(n * 100) as i64); } print(t);
    for (let i = 10; i < 14; i++) { try { print(i, twice(i)); } catch (e) { print("caught", i, e); } }
    print(even(10), odd(7), even(3));
    let b = new Box(4); for (let i = 0; i < 4; i++) { b.bump(b.held() + i); } print(b.held());
    for (let i = 1; i < 5; i++) { let n = name(i); print(n, n.length); }
    try { print(pick(1, 5)); } catch (e) { print("range"); }
    try { let big = 4611686018427387904; print(swap(big, 1)); } catch (e) { print("overflow"); }
}
"#,
        "three\n55 -1.0 [0, 6, 22, 28, 55]\n169.31692504882813\n-3397\n10 23\n11 25\ncaught 12 unlucky\ncaught 13 unlucky\ntrue true false\n75\nsmall1 6\nsmall2 6\nbig 3\nbig 3\nrange\noverflow",
    );
}

/// Compiled loops check only once that a variable still has the same array, so
/// everything that gives it another one has to be noticed.
#[test]
fn arrays_change_while_loops_use_them() {
    assert_prints(
        r#"
fn total(a: [i64]): [i64] {
    let s = 0;
    for (i in 0..a.length) { s = s + a[i]; }
    a[1] = s % 1000;
    return a;
}
fn bump(a: i64): i64 { return a + 1; }
fn make(n: i64): [i64] {
    let a: [i64] = [];
    for (i in 0..n) { a.push(i * 3); }
    return a;
}
// Grows the array that the loop reads.
fn grow(): i64 {
    let a: [i64] = [1];
    let s = 0;
    for (i in 0..200) {
        s = s + a[i];
        a.push(a[i] + i);
        if (i % 50 == 0) { s = s + a.length; }
    }
    return s + a.length;
}
// Replaces it.
fn replace(): i64 {
    let a: [i64] = make(5);
    let s = 0;
    for (round in 0..20) {
        for (i in 0..5) { s = s + a[i]; a[i] = s % 1000; }
        if (round % 3 == 2) { a = make(5 + round); }
    }
    return s + a[0];
}
// Two loops deep, and an array for each.
fn grid(n: i64): i64 {
    let g: [[i64]] = [];
    let sums: [i64] = [];
    for (i in 0..n) { g.push(make(n)); sums.push(0); }
    for (k in 0..3) {
        for (i in 0..n) {
            for (j in 0..n) {
                g[i][j] = g[i][j] + g[j][i] % 7 + k;
                sums[i] = sums[i] + g[i][j];
            }
        }
        g[k] = make(n);
    }
    let s = 0;
    for (i in 0..n) { s = s * 3 % 1000003 + sums[i]; }
    return s;
}
// Leaves the usual path and comes back.
fn errors(): i64 {
    let a: [i64] = make(6);
    let b: [f64] = [0.5, 1.5, 2.5];
    let missed = 0;
    let s = 0;
    for (i in 0..12) {
        try {
            s = s + a[i];
            b[i] = b[i] + 1.0;
        } catch (e) {
            missed = missed + 1;
            a[i % 6] = a[i % 6] + 100;
        }
    }
    println(b[0], b[1], b[2]);
    return s * 100 + missed;
}
fn small(): i64 {
    let a: [i64] = make(9);
    let s = 0;
    for (i in 0..9) {
        a[i] = bump(a[i]);
        s = s + a[8 - i] * i;
    }
    return s;
}
fn whiles(): f64 {
    let x: [f64] = [1.0, 2.0, 3.0, 4.0];
    let y: [f64] = [0.0, 0.0, 0.0, 0.0];
    let flags: [bool] = [true, false, true, false];
    let i = 0;
    while (true) {
        if (i >= 40) { break; }
        let k = i % 4;
        i = i + 1;
        if (flags[k]) { continue; }
        y[k] = y[k] + x[3 - k] * 0.5;
        x[k] = x[k] - 0.25;
        flags[(k + i) % 4] = !flags[(k + i) % 4];
    }
    return y[0] + y[1] * 2.0 + y[2] * 4.0 + y[3] * 8.0 + x[0] + x[1];
}
fn unused(n: i64): i64 {
    let a: [i64] = make(3);
    let s = 0;
    for (i in 0..n) { if (i > 100) { s = s + a[i]; } }
    return s + a[2];
}
fn main() {
    println(grow());
    println(replace());
    println(grid(8));
    println(errors());
    println(small());
    println(whiles());
    println(unused(50));
    let shared: [i64] = make(4);
    let t = 0;
    for (r in 0..4) {
        shared = total(shared);
        t = t + shared[r];
    }
    println(t);
}
"#,
        "1314109\n30680\n191814\n1.5 2.5 3.5\n4509\n282\n66.5\n6\n48",
    );
}

/// A name of a built-in function can also be the name of a variable that holds
/// a function.
#[test]
fn variables_named_like_built_in_functions_are_called() {
    assert_prints_except(
        WITHOUT_JITS,
        r#"
fn add(f, list) { list.push(f); return list; }
fn main() {
    let k = 3;
    let list = add(fn(x) { return x + k; }, []);
    let first = list[0];
    let range = fn(x) { return x * k; };
    println(first(1));
    println(range(first(2)));
}
"#,
        "4\n15",
    );
}

/// The type of each operand of a long expression was inferred twice, so that
/// each operator doubled the time to compile it.
#[test]
fn long_expressions_compile() {
    let sum = |odd: &str, even: &str| {
        let terms: Vec<_> = (0..80)
            .map(|i| if i % 2 == 1 { odd } else { even })
            .collect();
        terms.join(" + ")
    };
    let source = format!(
        "fn typed(a: i64, b: i64): i64 {{ return {}; }}\n\
         fn mixed(a: i64, b: i32): i64 {{ return {}; }}\n\
         fn untyped(a, b) {{ return {}; }}\n\
         fn main() {{ println(typed(1, 2)); println(mixed(3, 4)); println(untyped(5, 6)); }}\n",
        sum("a", "b"),
        sum("a", "b"),
        sum("a", "b"),
    );
    assert_prints(&source, "120\n280\n440");
    // This JIT gives the result the type of the first number.
    let large = sum("100000000000000000000", "1");
    let source = format!("fn large() {{ return {large}; }}\nfn main() {{ println(large()); }}\n");
    assert_prints_except(WITHOUT_CRANELIFT_JIT, &source, "4000000000000000000040");
}

/// A function works on the array or dictionary that a variable of its caller
/// holds. Giving the parameter another value leaves the caller's alone.
#[test]
fn functions_change_the_arrays_and_dictionaries_they_are_given() {
    assert_prints(
        r#"
class R {
  let last = null;
  fn add(a) { a.push(2); a[0] = 50; a[1] += 1; }
  fn sorts(a) { a.push(1); a.sort(); a.pop(); return a.length; }
  fn dict(d) { d.b = 2; d["c"] = 3; }
  fn rec(a, n) { if (n == 0) { return 0; } a.push(n); return this.rec(a, n - 1); }
  fn two(a, b) { a.push(1); b.push(2); println(a); }
  fn keep(a) { let f = fn() { a.push(5); return a.length; }; a.push(4); return f; }
  fn each(a) { for (v in [10, 20]) { a.push(v); } }
  fn typed(a: [i64]) { a.push(4); a[0] = 9; }
  fn reb(a) { a = [5]; a.push(6); return a; }
  fn grid(a) { a[0][1] = 8; a[1].push(3); }
  fn fails(a) { a.push(1); throw "stop"; }
  fn chars(a: [string], s) { a.push("x"); s = "changed"; }
  fn swap(a, i, j) { let t = a[i]; a[i] = a[j]; a[j] = t; }
  fn sort2(a, lo, hi) { if (lo >= hi) { return null; } let p = a[hi]; let i = lo; for (let j = lo; j < hi; j++) { if (a[j] < p) { this.swap(a, i, j); i = i + 1; } } this.swap(a, i, hi); this.sort2(a, lo, i - 1); this.sort2(a, i + 1, hi); }
}
fn main() {
  let r = new R();
  let a = [1]; r.add(a); println(a);
  let b = [3, 1, 2]; println(r.sorts(b), b);
  let c = {"a": 1}; r.dict(c); println(c["a"], c["b"], c["c"]);
  let d = [0]; r.rec(d, 3); println(d);
  let e = [0]; r.two(e, e); println(e);
  let f = [0]; r.keep(f); println(f);
  let g = [0]; r.each(g); println(g);
  let i: [i64] = [1]; r.typed(i); println(i);
  let j = [1]; r.typed(j); println(j);
  let l = [1]; println(r.reb(l)); println(l);
  let n = [[1, 2], [3]]; r.grid(n); println(n);
  let o = [0]; try { r.fails(o); } catch (x) { println(x); } println(o);
  let p = ["a"]; let q = "q"; r.chars(p, q); println(p, q);
  let s = [5, 2, 9, 1, 7, 3]; r.sort2(s, 0, 5); println(s);
}
main();
"#,
        "[50, 3]\n\
         3 [1, 1, 2]\n\
         1 2 3\n\
         [0, 3, 2, 1]\n\
         [0, 1, 2]\n\
         [0, 1, 2]\n\
         [0, 4]\n\
         [0, 10, 20]\n\
         [9, 4]\n\
         [9, 4]\n\
         [5, 6]\n\
         [1]\n\
         [[1, 8], [3, 3]]\n\
         stop\n\
         [0, 1]\n\
         [\"a\", \"x\"] q\n\
         [1, 2, 3, 5, 7, 9]",
    );
}

/// The same for module variables, through nested and tail calls. A struct is
/// a value and stays as it was.
#[test]
fn module_variables_are_shared_with_functions_and_structs_are_not() {
    assert_prints(
        r#"
struct P { x: i64, y: i64 }
class R { fn mv(p) { p.x = 9; } fn mvt(p: P) { p.x = 9; } fn arr(ps) { ps[0].x = 7; } }
let g = [1];
let d = {"k": 1};
fn add(a) { a.push(2); println(g); g.push(3); println(a); }
fn addd(m) { m["z"] = 5; println(d["z"]); }
fn outer(a) { inner(a); a.push(100); }
fn inner(a) { a.push(50); }
fn tail(a, n) { if (n == 0) { return 0; } a.push(n); return tail(a, n - 1); }
fn tail2(a) { a.push(77); return inner(a); }
fn local() { let t = [1]; return total(t); }
fn total(t) { let s = 0; for (v in t) { s = s + v; } return s; }
fn main() {
  add(g); println(g); addd(d); println(d["z"]);
  outer(g); println(g); tail(g, 2); println(g); tail2(g); println(g); println(local());
  let r = new R(); let p = P { x: 1, y: 2 }; r.mv(p); println(p.x); r.mvt(p); println(p.x);
  let ps = [P { x: 1, y: 2 }]; r.arr(ps); println(ps[0].x);
}
main();
"#,
        "[1, 2]\n\
         [1, 2, 3]\n\
         [1, 2, 3]\n\
         5\n\
         5\n\
         [1, 2, 3, 50, 100]\n\
         [1, 2, 3, 50, 100, 2, 1]\n\
         [1, 2, 3, 50, 100, 2, 1, 77, 50]\n\
         1\n\
         1\n\
         1\n\
         7",
    );
}

/// A closure that keeps a parameter outlives the variable it was given.
#[test]
fn closures_keep_a_shared_parameter_after_the_call() {
    assert_prints_except(
        WITHOUT_CRANELIFT_JIT,
        r#"
class Maker { fn make(a) { a.push(2); return fn() { a.push(5); return a.length; }; } }
fn local() { let m = new Maker(); let a = [1]; return m.make(a); }
fn other() { let b = [9, 9, 9, 9, 9, 9]; let c = "text"; return b.length; }
fn main() { let f = local(); println(other()); println(f()); println(f()); }
main();
"#,
        "6\n3\n4",
    );
}

/// The scope that made a value does not release it while a closure, a field, a
/// variable of the module or the result of the function refers to it.
#[test]
fn values_outlive_the_scope_that_made_them() {
    assert_prints(
        r#"
class H { let v = null; constructor(a) { this.v = a; } fn set(a) { this.v = a; } }
class M { fn make(a) { return fn() { return a.length; }; } fn wrap(a) { return [a]; } fn same(a) { return a; } fn d(a) { return {"k": a}; } }
let g = null;
fn put(a) { g = a; }
fn l1() { let a = [1, 2]; let h = new H(a); return h; }
fn l2() { let m = new M(); let a = [1, 2]; return m.make(a); }
fn l3() { let m = new M(); let a = [1, 2]; return m.wrap(a); }
fn l4() { let m = new M(); let a = [1, 2]; return m.same(a); }
fn l5() { let m = new M(); let a = [1, 2]; return m.d(a); }
fn l6() { let a = [1, 2]; put(a); }
fn l7() { let a = [1, 2]; return fn() { return a.length; }; }
fn l8() { let a = "te" + "xt"; let m = new M(); return m.make(a); }
fn noise() { let q = [7, 7, 7]; let r = {"z": 1}; return q.length; }
fn main() {
 let h = l1(); noise(); println(h.v); let c = l2(); noise(); println(c());
 let w = l3(); noise(); println(w); println(l4()); let d = l5(); noise(); println(d["k"]); l6(); noise(); println(g); let z = l7(); noise(); println(z()); let y = l8(); noise(); println(y());
}
main();
"#,
        "[1, 2]\n2\n[[1, 2]]\n[1, 2]\n[1, 2]\n[1, 2]\n2\n4",
    );
}

/// `null` as the first value does not fix the type of a variable.
#[test]
fn a_module_variable_that_starts_as_null_takes_any_value() {
    assert_prints(
        r#"
let g = null;
fn put(a) { g = a; }
fn main() {
  put(5); println(g); put([1]); println(g); put("s"); println(g); put(null); println(g);
}
main();
"#,
        "5\n[1]\ns\nnull",
    );
}

/// A missing argument has the default value of the parameter, in functions,
/// methods of any class of the object, constructors and closures.
#[test]
fn missing_arguments_have_their_default_value() {
    assert_prints(
        r#"
class Base { fn hi(a, b = "base") { return "B" + a + b; } }
class K extends Base { let v = 0; constructor(x = 4, y = "why") { this.v = x; println(y); }
  fn m(a, b = 3, c = "see") { return "" + a + "," + b + "," + c; }
  fn t(a: i64, b: i64 = 7): i64 { return a * b; }
  static fn s(a, b = 9) { return a + b; }
  fn miss(a, b) { return b == null; }
}
class L extends K { fn hi(a, b = "l") { return "L" + a + b; } fn callp() { return this.m(1); } }
fn dyn(o) { return o.m(5); }
fn main() {
  let k = new K(); println(k.v); let k2 = new K(6); println(k2.v);
  println(k.m(1)); println(k.m(1, 2)); println(k.m(1, 2, "z"));
  println(k.t(6)); println(k.t(6, 2)); println(K.s(1)); println(K.s(1, 1));
  println(k.hi("x")); let l = new L(1, "q"); println(l.hi("x")); println(l.callp());
  println(dyn(k)); println(dyn(l));
  let f = fn(a, b = 8) { return a + b; }; println(f(1)); println(f(1, 1));
  println(k.miss(1));
}
main();
"#,
        r#"why
4
why
6
1,3,see
1,2,see
1,2,z
42
12
10
2
Bxbase
q
Lxl
1,3,see
5,3,see
5,3,see
9
2
true"#,
    );
}

/// A default value can use the parameters before it, and means what it says
/// where the function is declared. Without one, the argument is `null`.
#[test]
fn default_values_can_use_other_parameters() {
    assert_prints(
        r#"
let top = 100;
fn f(a, b = a + 1, c = b * 2) { return a + b + c; }
fn g(a, b) { return b == null; }
fn h(a, b = top) { return a + b; }
fn t(a: i64, b: i64) { return a + b; }
class P { fn area(k = 2) { return k; } fn both(a, b = a) { return this.area() + a + b; } }
class Q extends P { let w = 0; constructor(w, h = w) { this.w = w * h; } fn area(k = 3) { return k * this.w; } fn up() { return super.area(); } }
class R extends Q { constructor(x = 2) { super(x); } fn add(a, b = 5) { return a + b; } fn miss(a: i64, b: i64): i64 { return a + b; } }
fn use(p) { return p.area(); }
fn nested() { fn inner(a, b = 3) { return a * b; } return inner(2); }
fn local_top() { let top = 1; return h(1) + top; }
fn main() {
  println(f(1)); println(f(1, 5)); println(f(1, 5, 1)); println(g(1)); println(h(1)); println(local_top());
  let q = new Q(3); println(q.w); println(q.area()); println(q.up()); println(q.both(1)); println(use(q)); println(use(new P()));
  let r = new R(); println(r.w); println(r.add(1)); println(new R(5).add(2)); println(nested());
   
  try { println(r.miss(1)); } catch (e) { println("E", e); }
  try { println(t(1)); } catch (e) { println("E", e); }
}
main();
"#,
        r#"7
16
7
true
101
102
9
27
2
29
27
2
4
6
7
6
E argument 2 ('b') expected i64, found null
E argument 2 ('b') expected i64, found null"#,
    );
}

/// `super` is the parent of the class that declares the method, and a class
/// without a constructor uses the one that it inherits.
#[test]
fn constructors_and_super_follow_the_declaring_class() {
    assert_prints(
        r#"
class A { let n = 0; constructor(x) { this.n = x; println("A", x); } fn who(k) { return "A" + k; } fn only() { return "only"; } }
class B extends A { constructor(x) { super(x + 1); println("B", x); } fn who(k) { return "B" + super.who(k); } }
class C extends B { constructor(x) { super(x * 2); println("C", x); } fn who(k) { return "C" + super.who(k); } fn deep() { return super.only(); } }
class D extends C { }
class E extends D { fn who(k) { return "E" + super.who(k); } }
fn main() { let c = new C(5); println(c.n, c.who("k"), c.deep()); let e = new E(1); println(e.n, e.who("j"), e.deep()); }
main();
"#,
        r#"A 11
B 10
C 5
11 CBAk only
A 3
B 2
C 1
3 ECBAj only"#,
    );
}

/// Static methods run on every engine, and are inherited.
#[test]
fn static_methods_are_inherited() {
    assert_prints(
        r#"
class K { static fn s(a, b) { return a + b; } static fn mk(a: i64): i64 { return a * 2; } }
class L extends K { }
fn main() { println(K.s(1, 1)); println(K.mk(4)); println(L.mk(5)); }
main();
"#,
        r#"2
8
10"#,
    );
}

/// A new variable with the name of a parameter does not share with the caller.
#[test]
fn a_variable_that_hides_a_shared_parameter_has_its_own_array() {
    assert_prints_except(
        WITHOUT_CRANELIFT_JIT,
        r#"
class R { fn shadow(a) { { let a = [7]; a.push(8); println(a); } a.push(1); } }
fn main() { let r = new R(); let m = [1]; r.shadow(m); println(m); }
main();
"#,
        "[7, 8]\n[1, 1]",
    );
}

/// Numbers, booleans and characters are copied, so the variable they come from
/// can still be used.
#[test]
fn an_assignment_copies_a_number_and_moves_a_string() {
    let source = r#"
fn five(): int { return 5; }
fn typed(i: int, b: bool) {
    let x = 1; let c = false; let a = [1, 2]; let d = {"k": 1};
    x = i; c = b; a[0] = i; d["k"] = i;
    print(i, b, x, c, a, d["k"]);
}
fn inferred() {
    let i = five() * 2; let f = 2.5; let x = 1; let y = 0.5;
    x = i; y = f;
    print(i, f, x, y);
}
typed(3, true);
inferred();
for i in 0..2 { let x = [7]; x[0] = i; print(i, x); }
"#;
    assert_prints(
        source,
        "3 true 3 true [3, 2] 3\n10 2.5 10 2.5\n0 [0]\n1 [1]",
    );
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("moved.adesh");
    let source = "fn f(s: string) { let t = \"b\"; t = s; print(s); }\nf(\"a\");\n";
    std::fs::write(&program, source).unwrap();
    let check = adesh().arg("check").arg(&program).output().unwrap();
    assert!(!check.status.success(), "a moved string was used");
}

/// Instances with more fields than one slot has, inherited and added ones too.
#[test]
fn objects_with_many_fields_keep_them_apart() {
    let source = r#"
class Animal { let name = ""; let age = 0; let w = 1.5; let h = 2.5; let alive = true; constructor(n: string, a: int) { this.name = n; this.age = a; } fn older() { this.age = this.age + 1; return this.age; } }
class Dog extends Animal { let tricks = [1]; let owner = null; let score = 0; let x = 1; let y = 2; let z = 3; let q = 4; let r = 5; let last = "end";
  constructor(n: string, a: int, o) { super(n, a); this.owner = o; this.extra = "x" + a; } fn total() { return this.x + this.y + this.z + this.q + this.r + this.age; } }
struct Big { a: int, b: f64, c: string, d: int, e: int, f: int, g: int, h: f64, i: int, j: string }
fn mk(n: int): Big { return Big { a: n, b: 1.5, c: "c" + n, d: 4, e: 5, f: 6, g: 7, h: 8.5, i: n * 2, j: "j" }; }
fn change(b: Big) { b.i = 99; b.j = "changed"; return b.i; }
class Late { constructor(n: int) { this.a = n; this.b = n; this.c = n; this.d = n; this.e = n; this.f = n; this.g = n + 1; this.last = n + 2; } }
fn main() {
  let boss = new Animal("Ann", 40);
  let d = new Dog("Rex", 3, boss);
  print(d.older(), d.total(), d.name, d.w + d.h, d.alive, d.tricks, d.last, d.extra);
  d.owner.age = 50; d.tricks.push(2); d.last = "new " + d.last; d.score += 5; d.r = 50;
  print(boss.age, d.tricks, d.last, d.score, d.total());
  let list = []; for (let i = 0; i < 5; i++) { list.push(new Dog("d" + i, i, d)); }
  let sum = 0; for (x in list) { x.r = x.r + x.age; sum += x.total(); } print(sum, list[4].owner.name, list[3].extra);
  let b = mk(7); let c = mk(8); print(change(b), b.i, b.j, c.c, b.b + b.h);
  b.i = 5; b.c = "new"; print(b.i, b.c, c.i, b.j);
  let ls = []; for (let i = 0; i < 4; i++) { ls.push(new Late(i)); } print(ls[0].g, ls[3].last, ls[2].a);
}
main();
"#;
    assert_prints(
        source,
        "4 19 Rex 4.0 true [1] end x3\n50 [1, 2] new end 5 64\n95 Rex x3\n99 14 j c8 10.0\n5 new 16 j\n1 5 2",
    );
}

/// Fields that always hold floats are compiled as such, and others are not.
#[test]
fn a_field_that_starts_as_a_float_can_change_its_type() {
    let source = r#"
class P { let x = 0.0; let y = 1.5; let w = 2.0; let k = 0.0; let q = 0.0; let r = 0.0; let u = 0.0; let mi = 0.0; let ok = 0.5; let n = 3;
  fn go(d: f64) { this.x += d; this.ok = this.ok * 2.0 + this.n; this.y = this.x * this.n - 1; }
  fn any(v) { this.w = v; }
  fn both(c: bool) { this.k = c ? 1.0 : 2.5; }
  fn loopy() { let f = 1.0; for (let i = 0; i < 2; i++) { this.u = f; f = 7; } }
}
class C extends P { let own = 1.0; fn set() { this.q = "sub"; this.own = this.ok; } }
fn put(p, v) { p.r = v; return p; }
fn put2(p: P, v: f64): P { p.mi = v; return p; }
fn main() {
  let p1 = new P(); let c1 = new C();
  p1.go(0.5); c1.go(2); c1.set(); p1.any("s"); p1.both(false); c1.both(true); p1.loopy();
  let c = put2(c1, 3); let p = put2(p1, 2.5);
  print(p.x, p.y, p.w, p.k, p.q, p.r, p.mi, p.ok, p.n);
  print(c.x, c.y, c.w, c.k, c.q, c.r, c.mi, c.ok, c.n, c.own);
  p.x++; p.ok -= 0.25; print(p.x, p.ok, p.x > p.ok, p.x == 1.5, p.x + 1);
  let z = put(p, null); print(z.r, z.x);
}
main();
"#;
    assert_prints(
        source,
        "0.5 0.5 s 2.5 0.0 0.0 2.5 4.0 3\n2.0 5.0 2.0 1.0 sub 0.0 3.0 4.0 3 4.0\n1.5 3.75 false true 2.5\nnull 1.5",
    );
}

/// A default value can be any expression, not only one that starts with a name
/// or a plain literal.
#[test]
fn field_defaults_are_expressions() {
    let source = r#"
let count = 0;
fn next() { count += 1; return count; }
class D { let a = 1; let b = null; let c = "text that is longer than a word"; let e = true; let f = [1.5, 2.5]; let g = {}; let h = [1, 2]; let i = next(); let j: i32 = 7; let k: f64 = 3; let l = -4; let m: u8 = 200; let n = [[1], [2]]; let o = fn(x) { return x + 1; }; let p: string = "s"; let q = 12345678901; let nt = !true; let neg = -1.5; let r; }
class E extends D { let a2 = "own"; let ss = new D(); }
fn main() {
  let x = new D(); let y = new E();
  x.f.push(3.5); x.h.push(3); y.n[0].push(9); x.g["k"] = 1;
  print(x.a, x.b, x.c, x.e, x.f, x.g, x.h, x.i, x.j, x.k, x.l, x.m, x.n, x.p, x.q, x.r, x.nt, x.neg);
  print(y.a, y.b, y.c, y.e, y.f, y.g, y.h, y.i, y.j, y.k, y.l, y.m, y.n, y.p, y.q, y.a2, y.ss.c);
  print(typeof(x.a), typeof(x.q));
  let f = x.o; print(f(2), y.ss.i + y.i);
}
main();
"#;
    assert_prints(
        source,
        "1 null text that is longer than a word true [1.5, 2.5, 3.5] {k: 1} [1, 2, 3] 1 7 3.0 -4 200 [[1], [2]] s 12345678901 null false -1.5\n1 null text that is longer than a word true [1.5, 2.5] {} [1, 2] 2 7 3.0 -4 200 [[1, 9], [2]] s 12345678901 own text that is longer than a word\nu8 u64\n3 5",
    );
}

/// `--njit` took a `false` that a method or a function value gets for true, and
/// dropped the arguments of a method after the fourth.
#[test]
fn methods_get_all_arguments_with_their_types() {
    let source = r#"
class P {
    let q = 1;
    fn pick(c: bool): f64 { return c ? 1.0 : 2.5; }
    fn five(a: i64, b: i64, c: i64, d: i64, e: i64): i64 { return a + b * 10 + c * 100 + d * 1000 + e * 10000; }
    fn mixed(a: bool, b: f64, c: string, d: i64, e: f64, f: bool, g: i32, h: string) { print(a, b, c, d, e, f, g, h); }
}
class R extends P { fn pick(c: bool): f64 { return super.pick(c) + 10.0; } }
fn choose(c: bool) { return c ? 1 : 2; }
fn main() {
    let p = new P(); let r = new R(); let f = choose;
    print(p.pick(false), p.pick(true), r.pick(false), f(false), f(true));
    print(p.five(1, 2, 3, 4, 5));
    p.mixed(true, 1.5, "c", 4, 5.5, false, 7, "h");
}
main();
"#;
    assert_prints(
        source,
        "2.5 1.0 12.5 2 1\n54321\ntrue 1.5 c 4 5.5 false 7 h",
    );
}

/// Which method runs, and so the type of its result, can depend on the class at
/// run time. `super.method()` has the type that the parent declares.
#[test]
fn methods_of_the_same_name_can_return_different_types() {
    let source = r#"
class A { let q = 1; fn f(): f64 { return 2.5; } fn g(): f32 { return 0.5; } fn h(): bool { return false; } fn k(): u64 { return 5; } }
class B { let q = 1; fn f(): i64 { return 7; } fn g(): f64 { return 0.1; } fn h(): string { return "text of the second"; } fn k() { return null; } }
class C extends A { fn f() { return "third " + super.f(); } fn g(): f32 { return super.g() * 3.0; } fn h(): bool { return !super.h(); } fn k(): u64 { return super.k() + 1; } }
fn show(o) { print(o.f(), o.g(), o.h(), o.k()); }
class G { let q = 1; fn get(k): f64 { return 1.5; } fn slice(a, b) { return "x"; } }
fn get(o, k) { return o.get(k); }
fn cut(o) { return o.slice(0, 1); }
fn make(c: bool): A { return c ? new A() : new C(); }
fn main() {
    show(new A()); show(new B()); show(new C());
    let a = new A(); let b = new B(); let c = make(false);
    print(a.f() + 1, b.f() + 1, c.f(), b.h() + "!", !a.h());
    let d = {"k": 2.5}; let g = new G();
    print(get(d, "k"), get(g, "k"), cut([1, 2]), cut("abc"), cut(g));
    try { show(5); } catch (e) { print("no method"); }
}
main();
"#;
    assert_prints(
        source,
        "2.5 0.5 false 5\n7 0.1 text of the second null\nthird 2.5 1.5 true 6\n3.5 8 third 2.5 text of the second! true\n2.5 1.5 [1] a x\nno method",
    );
}

/// Elements of containers are the instances themselves, however they are read.
#[test]
fn every_way_to_read_an_element_gives_the_instance() {
    let source = r#"
class A { let l = []; let n = 1; fn me() { return this; } fn add(k) { this.n = this.n + k; return this; } }
fn same(d: A) { return d; }
fn main() {
    let d = {"k": new A()}; d["k"].n = 2; d.k.add(3);
    print(d.k.n, d["k"].me().n);
    let m = [[new A()], [new A()]]; m[0][0].n = 6; m[1][0].add(1).add(2);
    print(m[0][0].n, m[1][0].n);
    let q = [1, 2].map(fn(x) { return new A(); }); q[0].n = 7;
    let e = q.filter(fn(x) { return x.n == 7; }); e[0].n = 8;
    print(q[0].n, q[1].n, e.length);
    let a = same(q[1]); a.n = 9; print(q[1].n);
    let own = new A(); own.l.push(own); own.n = 4; print(own.l[0].l[0].n);
}
main();
"#;
    assert_prints(source, "5 5\n6 4\n8 1 1\n9\n4");
}

/// A container keeps its instances alive, and reading one does not.
#[test]
fn containers_decide_when_their_instances_are_destroyed() {
    let class =
        "class D { constructor(n: int) { this.n = n; } fn drop() { print(\"drop\", this.n); } }\n";
    let pushed = "fn f() { let l = []; let a = new D(1); l.push(a); print(\"in\", l[0].n); return 1; }\nf(); print(\"after\");\n";
    assert_prints(&format!("{class}{pushed}"), "in 1\ndrop 1\nafter");
    // Returning the container is no reason to destroy what it holds.
    let returned = "fn f() { let a = new D(1); let l = [a]; print(\"in\", l[0].n); return l; }\nlet k = f(); print(\"after\", k[0].n);\n";
    for (engine, output) in on_every_engine(&format!("{class}{returned}")) {
        let out = text(&output.stdout);
        assert!(out.starts_with("in 1\nafter 1"), "{engine}:\n{out}");
        assert!(output.status.success(), "{engine}: {:?}", output.status);
    }
}

/// Functions can be called wherever a value can be read, with arguments and
/// results of every type.
#[test]
fn function_values_can_be_stored_and_called() {
    assert_prints(
        r#"fn k(x) { return x + 1; } fn j(x) { return x * 10; } let l = [k, j]; print(l[0](2)); for f in l { print(f(2)); } let d = {"k": k, "in": {"j": j}}; print(d["k"](2), d.k(4), d["in"]["j"](7)); let g = d["k"]; print(g(3)); let m = l.pop(); print(m(1));
"#,
        "3\n3\n20\n3 5 70\n4\n10",
    );
    assert_prints(
        r#"let f = fn(x) { return x + 1; }; fn g() { return f(4); } print(g()); fn mk(n) { return [fn() { return n; }, fn(x) { return n + x; }]; } let m = mk(5); let z = mk(8); print(m[0](), m[1](6), z[1](1));
"#,
        "5\n5 11 9",
    );
    assert_prints(
        r#"fn t(x: f64, y: int, b: bool): bool { return b && x > y; } fn v(x) { print("v", x); } fn s(x: string): string { return x + "!"; } fn h(x: f64): f64 { return x * 2.0; } let l = [t, v, s, h]; print(l[0](2.5, 2, true), l[0](2.5, 2, false)); l[1]("q"); print(l[2]("a"), l[3](1.5)); if (l[0](0.5, 2, true)) { print("yes"); } else { print("no"); }
"#,
        "true false\nv q\na! 3.0\nno",
    );
    assert_prints(
        r#"fn main() { let n = 2; print([1, 2].map(fn(x) { return x * n; }), [1.5].map(fn(x) { return x * 2; }), [1, 2].filter(fn(x) { return x > n - 1; })); print([3, 4].reduce(fn(a, b) { return a + b + n; }, 10), [1, 2, 3].some(fn(x: int): bool { return x > n; })); let l = [1]; try { print(l[0](2)); } catch (e) { print("no function"); } } main();
"#,
        "[2, 4] [3.0] [2]\n21 true\nno function",
    );
    assert_prints(
        r#"fn k(x) { return x; } let l = [k]; print(k, typeof(k), typeof(l[0]), l); class A { let f = null; let n = 3; } let a = new A(); a.f = k; let g = a.f; print(g(4));
"#,
        "<fn> function function [<fn>]\n4",
    );
}

#[test]
fn methods_take_any_number_of_arguments() {
    assert_prints(
        r#"class M { let n = 1; fn ten(a, b, c, d, e, g, h, i, j, k) { return a + b + c + d + e + g + h + i * 10 + j * 100 + k + this.n; } fn mix(x: f64, y: int, z: f32, b: bool): f64 { return b ? x + y : z; } } let m = new M(); print(m.ten(1, 1, 1, 1, 1, 1, 1, 2, 3, 0.5)); print(m.mix(1.5, 2, 0.5, true), m.mix(1.5, 2, 0.5, false));
"#,
        "328.5\n3.5 0.5",
    );
}

#[test]
fn untyped_parameters_take_every_number() {
    assert_prints(
        r#"fn d(x) { return x * 2; } print(d(1.5), d(2)); let l = [1.5]; let y = l[0]; print(y * 2, 2 * y, y - 1, y / 2, y > 1); print([1.5].map(fn(x) { return x - 1; }), [1.5].map(fn(x) { return x > 1; }), [1.5].map(fn(x) { return -x; }), [4.5].map(fn(x) { return x / 2; }));
"#,
        "3.0 4\n3.0 3.0 0.5 0.75 true\n[0.5] [true] [-1.5] [2.25]",
    );
    assert_prints(
        r#"fn t(lo, hi) { for (let j = lo; j < hi; j++) { print(j); } let q = lo; q++; q += 1; q--; print(q, q++, ++q, -q, q % 2); } fn u(x) { t(x + 1, 5); } u(2); fn v(x) { x++; x += 0.5; x--; print(x); } v(1.5);
"#,
        "3\n4\n4 4 6 -6 0\n2.0",
    );
}

/// Another type with a field of the same name does not matter.
#[test]
fn a_field_has_the_type_of_its_own_class() {
    assert_prints(
        r#"struct P { h: f64, k: int } class L { constructor(n: int) { this.h = n; this.k = n + 0.5; } } let l = new L(3); let p = P { h: 1.5, k: 2 }; print(l.h, l.k, p.h * 2, p.k * 2); let o = {"h": 3, "k": "text"}; print(o.h, o.k);
"#,
        "3 3.5 3.0 4\n3 text",
    );
    assert_prints(
        r#"class A { let c = 'x'; let n = 1; } let a = new A(); print(a.c, typeof(a.c)); a.c = 'y'; print(a.c, a.c == 'y'); fn f(o) { return o.c; } print(f(a));
"#,
        "x char\ny true\ny",
    );
}

/// Storing an array, dictionary or struct in a field copies it, and so does
/// declaring a variable with the value of the field.
#[test]
fn an_object_has_containers_of_its_own() {
    assert_prints(
        r#"let s = [1]; class A { let h = s; let d = {}; } fn main() { let a = new A(); let b = new A(); a.h.push(2); b.h.push(3); print(a.h, b.h, s); let z = a.h; z.push(7); print(a.h, z); a.h = z; z.push(8); print(a.h, z); a.d["x"] = 1; let e = a.d; e["y"] = 2; print(a.d, e); a.h = a.h; a.h.push(5); print(a.h); a.h[0] = 9; print(a.h[0]); let l = [a.h]; l[0].push(1); print(a.h, l); } main();
"#,
        "[1, 2] [1, 3] [1]\n[1, 2] [1, 2, 7]\n[1, 2, 7] [1, 2, 7, 8]\n{x: 1} {x: 1, y: 2}\n[1, 2, 7, 5]\n9\n[9, 2, 7, 5] [[9, 2, 7, 5, 1]]",
    );
    assert_prints(
        r#"struct P { x: int, y: int } class C { let p = null; let l = [[1], [2]]; } fn main() { let p = P { x: 1, y: 2 }; let c = new C(); c.p = p; p.x = 5; print(c.p.x, p.x); let q = c.p; q.y = 7; print(c.p.y, q.y); c.p.x = 8; print(c.p.x, p.x); c.l[0].push(4); c.l[1][0] = 6; print(c.l); let m = c.l; m[0].push(1); print(c.l, m); } main();
"#,
        "1 5\n2 7\n8 5\n[[1, 4], [6]]\n[[1, 4], [6]] [[1, 4, 1], [6]]",
    );
    assert_prints(
        r#"class N { let v = 0; let kids = []; let up = null; } fn main() { let n = new N(); let k = new N(); k.up = n; n.kids.push(k); n.v = 3; print(k.up.v, n.kids[0].up.v); let u = k.up; u.v = 4; print(n.v); u.kids.push(n); print(n.kids.length); for (c in n.kids) { c.v = 1; } print(k.v, n.v); } main();
"#,
        "3 3\n4\n2\n1 1",
    );
    assert_prints(
        r#"let shared = [1, 2]; class A { let h = shared; } let a = new A(); a.h.push(3); print(a.h, shared); class B { constructor(v) { this.v = v; } } let b = new B(shared); b.v.push(4); print(b.v, shared); let z = a.h; z.push(9); print(a.h, z);
"#,
        "[1, 2, 3] [1, 2]\n[1, 2, 4] [1, 2]\n[1, 2, 3] [1, 2, 3, 9]",
    );
}

/// Small integers are computed in place, and everything else in the runtime.
#[test]
fn untyped_operators_agree_at_the_limits_of_small_integers() {
    assert_prints(
        r#"fn a(x, y) { return x + y; } fn s(x, y) { return x - y; } fn m(x, y) { return x * y; } print(a(65535, 1), a(65536, 65536), a(-65536, 1), a(4611686018427387903, 1), s(-4611686018427387904, 1), s(0, 65535), m(65535, 65535), m(-3, 65535), m(0, -1)); print(a(4611686018427387904, 1), s(4611686018427387905, 1), m(a(4611686018427387903, 1), 1));
"#,
        "65536 131072 -65535 4611686018427387904 -4611686018427387905 -65535 4294836225 -196605 0\n4611686018427387905 4611686018427387904 4611686018427387904",
    );
    assert_prints(
        r#"fn c(x, y) { return [x < y, x <= y, x > y, x >= y, x == y, x != y]; } print(c(65535, 65536)); print(c(65536, 65536)); print(c(-1, 1)); print(c(4611686018427387904, 1)); print(c(-9223372036854775807, 65535)); print(c(1, 1.5)); print(c(2.0, 2)); print(c(1, 1)); fn q(x, y) { return [x == y, x != y]; } print(q("a", "a"), q("a", "b"), q(true, true), q(true, false), q(null, 0), q(null, null), q(70000, 70000));
"#,
        "[true, true, false, false, false, true]\n[false, true, false, true, true, false]\n[true, true, false, false, false, true]\n[false, false, true, true, false, true]\n[true, true, false, false, false, true]\n[true, true, false, false, false, true]\n[false, true, false, true, true, false]\n[false, true, false, true, true, false]\n[true, false] [false, true] [true, false] [false, true] [false, true] [true, false] [true, false]",
    );
    assert_prints(
        r#"fn d(x, y) { return [x / y, x % y]; } print(d(7, 2), d(-7, 2), d(7, -2), d(100000, 7), d(7.5, 2), d(1, 4)); fn e(x) { try { return x / 0; } catch (z) { return "caught"; } } fn r(x) { try { return x % 0; } catch (z) { return "caught"; } } print(e(1), r(1)); fn t(x, y) { return x + y; } print(t("a", 1), t(1, "a"), t("a", 1.5), t([1], [2]));
"#,
        "[3, 1] [-3, -1] [-3, 1] [14285, 5] [3.75, 1.5] [0, 1]\ncaught caught\na1 1a a1.5 [1, 2]",
    );
    assert_prints(
        r#"fn w(x) { if (x < 3) { return 1; } if (x == 3 || x > 70000) { return 2; } return x >= 5 ? 3 : 4; } print(w(1), w(3), w(80000), w(5), w(4), w(2.5), w(3.0)); fn n(x) { let k = 0; while (k < x) { k += 1; } return k; } print(n(70000), !(n(2) < 1));
"#,
        "1 2 2 3 4 1 2\n70000 true",
    );
    assert_prints(
        r#"fn w(x) { return [x < 3, x == 3, x > 70000, 3 > x, x >= 3, x <= 3, x < 3.0]; } print(w(2.5)); print(w(3.5)); print(w(70001));
"#,
        "[true, false, false, true, false, true, true]\n[false, false, false, false, true, false, false]\n[false, false, true, false, true, false, false]",
    );
}

#[test]
fn only_numbers_and_texts_have_an_order() {
    assert_prints(
        r#"fn l(x, y) { return x < y; }
fn t(x, y) { try { print(l(x, y)); } catch (e) { print("no order"); } }
t([1], [2]); t(null, 1); t("a", 1); t("a", "b"); t(1.5, 2);
"#,
        "no order\nno order\nno order\ntrue\ntrue",
    );
}

/// Characters keep their type in variables, containers, fields and calls. They
/// compare as texts and are no numbers.
#[test]
fn characters_are_texts_on_every_engine() {
    assert_prints(
        r#"fn l(x, y) { return x < y; } print(l('a', 'b'), l('b', 'a')); print(l('a', "b"), l("b", 'a'), l('a', 'a')); fn g(x, y) { return [x > y, x >= y, x <= y, x == y, x != y]; } print(g('a', 'b'), g('b', 'b')); print(g("b", 'b'));
"#,
        "true false\ntrue false false\n[false, false, true, false, true] [false, true, true, true, false]\n[false, true, true, true, false]",
    );
    assert_prints(
        r#"let l = ['c', 'a', 'b']; let m = l[0]; for c in l { if (c < m) { print(c); } } print(m); fn f(x) { try { print(x < 1); } catch (e) { print("no order"); } } f('a'); let a: char = 'x'; let b: char = 'y'; print(a < b, a >= b, a < l[0]);
"#,
        "a\nb\nc\nno order\ntrue false false",
    );
    assert_prints(
        r#"let s = "hello"; let n = 0; for c in s { if (c > "h") { n += 1; } } print(n); print('a' < 'b', "a" < 'b', 'z' > "b"); fn h(c) { return c >= 'a' && c <= 'z'; } print(h('q'), h('Q'), h("q"));
"#,
        "3\ntrue true true\ntrue false true",
    );
    assert_prints(
        r#"let l = ['c', 'a']; print(l[0]); let m = l[0]; print(m); for c in l { print(c); } fn main() { let l = ['c', 'a']; let m = l[0]; print(m, l[1]); for c in l { print(c); } let t: [char] = ['q']; let u = t[0]; print(u, t[0]); } main();
"#,
        "c\nc\nc\na\nc a\nc\na\nq q",
    );
    assert_prints(
        r#"fn f(c: char): char { return c; } print(f('a')); let x = f('b'); print(x); class K { let c: char = 'k'; fn g(): char { return this.c; } } let k = new K(); print(k.c, k.g()); let y = k.c; print(y, y == 'k'); let a: char = 'x'; print(a, a == 'x', a < 'y');
"#,
        "a\nb\nk k\nk true\nx true true",
    );
    assert_prints(
        r#"struct T { c: char, n: int } let t = T { c: 'x', n: 1 }; print(t.c, t); let z = t.c; print(z); let h = fn(c: char): bool { return c > 'm'; }; print(h('z'), h('a')); for c in "hi" { let d: char = 'h'; print(c == d); }
"#,
        "x {c: 'x', n: 1, __struct: \"T\"}\nx\ntrue false\ntrue\nfalse",
    );
    assert_prints(
        r#"print('a' + "b", "a" + 'b', 'a' == 'a', 'a' == "a", "a" == 'a', 'a' != 'b'); let c = 'x'; print(c, c + "y", typeof(c)); let l = [c, 'y']; print(l, l.indexOf('y'), l.includes('x')); let d = {"k": 'z'}; print(d, d["k"] == 'z');
"#,
        "ab ab true true true true\nx xy char\n['x', 'y'] 1 true\n{k: 'z'} true",
    );
    assert_prints(
        r#"fn p(x, y) { return x + y; } fn m(x, y) { return x * y; } fn s(x, y) { return x - y; } print(p('a', "b"), p("a", 'b')); try { print(p('a', 1)); } catch (e) { print("err"); } try { print(m('a', 2)); } catch (e) { print("err"); } try { print(s('b', 'a')); } catch (e) { print("err"); } try { print(p('a', 'b')); } catch (e) { print("err"); }
"#,
        "ab ab\nerr\nerr\nerr\nerr",
    );
}

/// `Option<T>` is the type of `Some(value)` and `None`, as in the language
/// reference.
#[test]
fn options_and_results_can_be_declared() {
    assert_prints(
        r#"fn find_index(array: [i64], target: i64): Option<i64> { for (let i = 0; i < array.length; i++) { if (array[i] == target) { return Some(i); } } return None; } print(find_index([4, 5], 5), find_index([4, 5], 6)); let r: Result<string, i64> = Ok("s"); print(r);
"#,
        "{tag: \"Some\", value: 1, __enum: \"Option\"} {tag: \"None\", __enum: \"Option\"}\n{tag: \"Ok\", value: \"s\", __enum: \"Result\"}",
    );
    assert_prints(
        r#"let m: Option<i32> = Some(42); match m { Some(x) => print(x), None => print("no value") } let k: Option<i64> = None; print(k); k = Some(3); print(k); fn g(o: Option<i64>): i64 { let r: i64 = -1; match o { Some(v) => { r = v; }, None => {} } return r; } print(g(k), g(None), g(Some(9)));
"#,
        "42\n{tag: \"None\", __enum: \"Option\"}\n{tag: \"Some\", value: 3, __enum: \"Option\"}\n3 -1 9",
    );
    assert_prints(
        r#"fn w(s: string): Option<string> { if (s == "") { return None; } return Some(s + "!"); } match w("a") { Some(t) => { print(t); }, None => {} } fn main() { let m: Option<i64> = None; print(m); m = Some(3); print(m); m = None; print(m); } main();
"#,
        "a!\n{tag: \"None\", __enum: \"Option\"}\n{tag: \"Some\", value: 3, __enum: \"Option\"}\n{tag: \"None\", __enum: \"Option\"}",
    );
    assert_prints(
        r#"fn pick(n: i64): Result<Option<i64>, string> { if (n < 0) { return Err("neg"); } if (n == 0) { return Ok(None); } return Ok(Some(n)); } print(pick(-1), pick(0), pick(3)); class C { let o: Option<i64> = None; fn set(v: i64) { this.o = Some(v); } } let c = new C(); print(c.o); c.set(4); print(c.o); print(Some(1) == Some(1), None == None, Some(1) == None);
"#,
        "{tag: \"Err\", value: \"neg\", __enum: \"Result\"} {tag: \"Ok\", value: {tag: \"None\", __enum: \"Option\"}, __enum: \"Result\"} {tag: \"Ok\", value: {tag: \"Some\", value: 3, __enum: \"Option\"}, __enum: \"Result\"}\n{tag: \"None\", __enum: \"Option\"}\n{tag: \"Some\", value: 4, __enum: \"Option\"}\ntrue true false",
    );
    assert_prints(
        r#"fn t(o: Option<bool>) { match o { Some(b) => { if (b) { print("t"); } else { print("f"); } }, None => { print("n"); } } } t(Some(true)); t(Some(false)); t(None); fn h(o: Option<f64>): f64 { let r = 0.5; match o { Some(v) => { r = v * 2.0; }, None => {} } return r; } print(h(Some(1.5)), h(None));
"#,
        "t\nf\nn\n3.0 0.5",
    );
    assert_prints(
        r#"fn main() { let s = "none"; let o: Option<string> = Some("a" + "b"); match o { Some(t) => { s = t; }, None => {} } print(s); let v = 5; let r = 0; match Some(8) { Some(v) => { r = v; }, None => {} } print(v, r); r = v; print(r); } main();
"#,
        "ab\n5 8\n5",
    );
}

/// The names of a `match` arm do not touch the variables that they hide.
#[test]
fn names_of_match_arms_hide_other_variables() {
    assert_prints(
        r#"let v = 5; let r = 0; match Some(8) { Some(v) => { r = v; }, None => {} } print(v, r); fn f() { match Some(7) { Some(v) => { print(v); }, None => {} } print(v); } f(); print(v);
"#,
        "5 8\n7\n5\n5",
    );
    assert_prints(
        r#"fn g(v) { let k = 1.5; match Some("x") { Some(k) => { print(k); }, None => {} } print(k, v); match v { Some(v) => { print(v); }, None => { print("none"); } } print(v); for (let i = 0; i < 2; i++) { match Some(i * 10) { Some(i) => { print(i); }, None => {} } } } g(Some(3)); g(None);
"#,
        "x\n1.5 {tag: \"Some\", value: 3, __enum: \"Option\"}\n3\n{tag: \"Some\", value: 3, __enum: \"Option\"}\n0\n10\nx\n1.5 {tag: \"None\", __enum: \"Option\"}\nnone\n{tag: \"None\", __enum: \"Option\"}\n0\n10",
    );
    assert_prints(
        r#"fn h(v) { let add = fn(x) { return x + v; }; match Some(100) { Some(v) => { print(v); let q = fn() { return v; }; print(q()); }, None => {} } print(add(1), v); match None { Some(v) => { print("bad"); }, None => { print(v); } } } h(2);
"#,
        "100\n100\n3 2\n2",
    );
    assert_prints(
        r#"let v = 5; match Some(1) { Some(v) => { let v = 2; print(v); }, None => {} } print(v); fn f(v) { match v { Some(v) => { v += 1; print(v); }, None => {} } print(v); } f(Some(3)); match Some([1, 2]) { Some(l) => { l.push(3); print(l, l.length); }, None => {} } match Some(2) { Some(n) => print([1, 2, 3].map(fn(x) { return x * n; })), None => print(0) }
"#,
        "2\n5\n4\n{tag: \"Some\", value: 3, __enum: \"Option\"}\n[1, 2, 3] 3\n[2, 4, 6]",
    );
}

/// `return`, `break` and `continue` in the block of an arm act on the function
/// and loop around a `match` that is a statement. In a `match` that is an
/// expression, `return` gives the arm its value.
#[test]
fn arms_of_a_match_statement_leave_the_function() {
    assert_prints(
        r#"fn get(o: Option<f64>): f64 { match o { Some(v) => { return v; }, None => { return 0.5; } } } print(get(Some(1.5)), get(None));
"#,
        "1.5 0.5",
    );
    assert_prints(
        r#"fn f(o) { match o { Some(v) => { return v; }, None => { return 7; } } } print(f(Some(1)), f(None), f(Some("s")));
"#,
        "1 7 s",
    );
    assert_prints(
        r#"fn f(o) { match o { Some(v) => return v, None => return 7 } } print(f(Some(1)), f(None));
"#,
        "1 7",
    );
    assert_prints(
        r#"fn f(o) { let x = match o { Some(v) => { return v; }, None => { return 7; } }; return x + 100; } print(f(Some(1)), f(None));
"#,
        "101 107",
    );
    assert_prints(
        r#"fn f(o) { match o { Some(v) => { return v; }, None => { print("n"); } } return "after"; } print(f(Some(1)), f(None));
"#,
        "n\n1 after",
    );
    assert_prints(
        r#"fn f(l) { let t = 0; for (let i = 0; i < l.length; i++) { match l[i] { Some(v) => { if (v > 5) { break; } t += v; }, None => { continue; } } t += 100; } return t; } print(f([Some(1), None, Some(2), Some(9), Some(3)]));
"#,
        "203",
    );
    assert_prints(
        r#"fn f(l) { let t = 0; for (x in l) { match x { 1 => { continue; }, 2 => print("two"), 3 => { break; }, other => { t += other; } } t += 100; } return t; } print(f([1, 2, 5, 3, 7]));
"#,
        "two\n205",
    );
    assert_prints(
        r#"fn f(l) { let i = 0; while (true) { match i { 3 => { return "done"; }, _ => { i += 1; } } for (let k = 0; k < 9; k++) { match k { 2 => { break; }, _ => {} } print(i, k); } } } print(f([]));
"#,
        "1 0\n1 1\n2 0\n2 1\n3 0\n3 1\ndone",
    );
    assert_prints(
        r#"fn sq(n: i64): Result<i64, string> { match n { 0 => { return Err("zero"); }, _ => { return Ok(n * n); } } } fn both(n: i64): Result<i64, string> { match sq(n) { Ok(v) => { match sq(v - 4) { Ok(w) => { return Ok(v + w); }, Err(e) => { return Err(e + "!"); } } }, Err(e) => { return Err(e); } } } print(both(0), both(2), both(3));
"#,
        "{tag: \"Err\", value: \"zero\", __enum: \"Result\"} {tag: \"Err\", value: \"zero!\", __enum: \"Result\"} {tag: \"Ok\", value: 34, __enum: \"Result\"}",
    );
    assert_prints(
        r#"class C { let o: Option<string> = None; fn set(s: string) { this.o = Some(s); } fn name(): string { match this.o { Some(s) => { return s + "."; }, None => {} } return "?"; } } let c = new C(); print(c.name()); c.set("a" + "b"); print(c.name(), c.name());
"#,
        "?\nab. ab.",
    );
    assert_prints(
        r#"fn f(v) { match v { Some(v) => { v += 1; return v; }, None => {} } return v; } print(f(Some(3)), f(None)); let v = 1; for (let i = 0; i < 3; i++) { match Some(i) { Some(v) => { if (v == 1) { continue; } print(v); }, None => {} } } print(v);
"#,
        "4 {tag: \"None\", __enum: \"Option\"}\n0\n2\n1",
    );
    assert_prints(
        r#"fn f(o) { let g = fn(x) { match x { Some(v) => { return v * 2; }, None => { return 0; } } }; return g(o) + 1; } print(f(Some(4)), f(None)); print([Some(1), None].map(fn(x) { match x { Some(v) => { return v; }, None => { return -1; } } }));
"#,
        "9 1\n[1, -1]",
    );
    assert_prints(
        r#"fn f(o) { match o { Some(Some(v)) => { return v; }, Some(None) => { return "inner"; }, None => { return "outer"; } } } print(f(Some(Some(3))), f(Some(None)), f(None)); enum S { Circle(f64), Square(f64), Empty } fn area(s) { match s { Circle(r) => { return r * r * 3; }, Square(a) => { return a * a; }, Empty => { return 0; } } } print(area(S.Circle(2)), area(S.Square(3)), area(S.Empty));
"#,
        "3 inner outer\n12 9 0",
    );
    assert_prints(
        r#"fn f(l) { try { match l { Some(x) => { if (x < 0) { throw "neg"; } return x; }, None => { return "none"; } } } catch (e) { return "caught"; } } print(f(Some(1)), f(Some(-1)), f(None)); fn g(s: string): i64 { match s { "a" => { return 1; }, "b" => { return 2; }, _ => { return 3; } } } print(g("a"), g("b"), g("c"));
"#,
        "1 caught none\n1 2 3",
    );
    assert_prints(
        r#"fn f(a) { match a { Some(l) => { l.push(4); let k = l.length; return [k, l]; }, None => {} } return []; } print(f(Some([1, 2])), f(None)); fn h(o) { match o { Some(v) => { let g = fn() { return v; }; return g; }, None => {} } return fn() { return "no"; }; } print(h(Some("yes"))(), h(None)());
"#,
        "[3, [1, 2, 4]] []\nyes no",
    );
    assert_prints(
        r#"fn g(v): f64 { return v; } print(g(1.5));
"#,
        "1.5",
    );
    assert_prints(
        r#"fn g(v): i64 { return v; } print(g(4));
"#,
        "4",
    );
    assert_prints(
        r#"fn g(v): f64 { let x = v; return x; } print(g(1.5));
"#,
        "1.5",
    );
}

/// A variable of an inner block does not touch the one that it hides.
#[test]
fn inner_variables_are_not_the_outer_ones() {
    assert_prints(
        r#"let v = 1; { let v = "in"; print(v); { let v = [2]; print(v); } print(v); } print(v); fn f(a) { let r = 0.5; for (let i = 0; i < 2; i++) { let a = i * 1.5; r += a; } for (let i = 5; i < 7; i++) { print(i); } if (r > 0) { let r = "text"; print(r); } return [a, r]; } print(f("arg"));
"#,
        "in\n[2]\nin\n1\n5\n6\ntext\n[\"arg\", 2.0]",
    );
    assert_prints(
        r#"fn f() { let i = 9; for (i in [1, 2]) { print(i); } print(i); let e = "outer"; try { throw "x"; } catch (e) { print("caught"); } print(e); let t = 1; { let (t, u) = (2, 3); print(t, u); } print(t); } f();
"#,
        "1\n2\n2\ncaught\nouter\n2 3\n1",
    );
    assert_prints(
        r#"fn f(n) { let s = fn(x) { if (x > 1) { let x = "big"; return x; } return x; }; let n2 = n; { let n = n2 + 1; let g = fn() { return n * 2; }; print(g(), n); } print(n, s(1), s(2)); } f(10); let k = 3; fn g() { { let k = 4; print(k); } print(k); k += 1; } g(); print(k);
"#,
        "22 11\n10 1 big\n4\n3\n4",
    );
    assert_prints(
        r#"fn f(b) { let l = [1]; if (b) { let l = [5, 6]; l.push(7); print(l); while (l.length > 2) { let l2 = l.length; l.pop(); let l = l2; print(l); } } else { let l = 2.5; print(l); } return l; } print(f(true), f(false)); class C { let v = 1; fn m(v) { { let v = v + 1; print(v); } return v + this.v; } } print(new C().m(5));
"#,
        "[5, 6, 7]\n3\n2.5\n[1] [1]\n6\n6",
    );
    assert_prints(
        r#"let v = 5; let r = 0; match Some(8) { Some(v) => { let v = 2; v += 1; print(v); for (let v = 0; v < 1; v++) { print(v); } }, None => {} } print(v); fn f(v) { match v { Some(v) => { v += 1; print(v); for (let v = 0; v < 1; v++) { print(v); } }, None => {} } print(v); } f(Some(3));
"#,
        "3\n0\n5\n4\n0\n{tag: \"Some\", value: 3, __enum: \"Option\"}",
    );
}

/// A list of `Some` and `None` is an array of options.
#[test]
fn arrays_of_options_can_be_declared() {
    assert_prints(
        r#"let l: [Option<i64>] = [Some(1), None]; print(l, l.length); fn f(l: [Option<i64>]): i64 { let t: i64 = 0; for (x in l) { match x { Some(v) => { t += v; }, None => { return t; } } } return t * 10; } print(f([Some(1), Some(4)]), f([None, Some(4)]), f([Some(3), None, Some(4)]), f([]));
"#,
        "[{tag: \"Some\", value: 1, __enum: \"Option\"}, {tag: \"None\", __enum: \"Option\"}] 2\n50 0 3 0",
    );
}

/// Mistakes in the arms of a `match` that is a statement are found.
#[test]
fn arms_of_a_match_statement_are_checked() {
    let dir = tempfile::tempdir().expect("temporary directory");
    let program = dir.path().join("program.adesh");
    for (source, message) in [
        (
            "match Some(1) { Some(v) => { break; }, None => {} }",
            "'break' used outside of loop",
        ),
        (
            "fn f(o: Option<i64>): string { match o { Some(v) => { return v; }, None => { return \"a\"; } } }",
            "return type mismatch",
        ),
        (
            "let l: [Option<i64>] = [None, Some(\"a\")];",
            "type mismatch for 'l'",
        ),
    ] {
        std::fs::write(&program, source).expect("write the program");
        let output = Command::new(env!("CARGO_BIN_EXE_adesh"))
            .arg("run")
            .arg(&program)
            .output()
            .expect("run adesh");
        assert!(!output.status.success(), "{source} was accepted");
        let all = format!("{}{}", text(&output.stdout), text(&output.stderr));
        assert!(all.contains(message), "{source} lacks `{message}`:\n{all}");
    }
}

/// The variable of a loop is a number if the items are, holds anything if it exists
/// with another type, and is assigned if a closure or function shares it.
#[test]
fn loops_give_their_variable_each_item() {
    assert_prints(
        r#"for (d in [0.5, 1.5]) { print(d, d + 1.0, d > 1.0); let y = d * 2.0; print(y); }
"#,
        "0.5 1.5 false\n1.0\n1.5 2.5 true\n3.0",
    );
    assert_prints(
        r#"for (d in [0.5, "a"]) { print(d); }
"#,
        "0.5\na",
    );
    assert_prints(
        r#"for (d in [1.5, 2]) { print(d); }
"#,
        "1.5\n2.0",
    );
    assert_prints(
        r#"for (d in [true, false]) { print(d); if (d) { print("yes"); } let e = !d; print(e, d == true); }
"#,
        "true\nyes\nfalse true\nfalse\ntrue false",
    );
    assert_prints(
        r#"let l: [f32] = [0.5, 1.25]; for (d in l) { print(d, d * 2.0); }
"#,
        "0.5 1.0\n1.25 2.5",
    );
    assert_prints(
        r#"let d = 9.5; for (d in [0.5, 1.5]) { print(d); } print(d);
"#,
        "0.5\n1.5\n1.5",
    );
    assert_prints(
        r#"let d = 1; for (d in ["a", "b"]) { print(d); } print(d);
"#,
        "a\nb\nb",
    );
    assert_prints(
        r#"fn s(a: [f64]): f64 { let t = 0.0; for (x in a) { t += x; } return t; } print(s([0.5, 0.25, 0.1]));
"#,
        "0.85",
    );
    assert_prints(
        r#"fn s(a: [f64]) { let f = fn() { let t = 0.0; for (x in a) { let g = fn() { return x; }; t += g(); } return t; }; print(f()); } s([0.5, 0.25]);
"#,
        "0.75",
    );
    assert_prints(
        r#"for (r in [[0.5, 1.5], [2.5]]) { for (x in r) { print(x * 2.0); } }
"#,
        "1.0\n3.0\n5.0",
    );
    assert_prints(
        r#"fn b(n: bool): bool { return !n; } let l: [bool] = [true, false]; for (d in l) { print(b(d)); } for (c in ['a', 'b']) { print(c); }
"#,
        "false\ntrue\na\nb",
    );
    assert_prints(
        r#"for (d in [0.5, 1.5, 2.5]) { if (d == 1.5) { continue; } d = d + 1.0; print(d); }
"#,
        "1.5\n3.5",
    );
    assert_prints(
        r#"fn f(l: [f64]) { for (x in l) { try { if (x > 1.0) { throw "big"; } print(x); } catch (e) { print(e, x); } } } f([0.5, 1.5]);
"#,
        "0.5\nbig 1.5",
    );
    assert_prints(
        r#"fn f() { let l = []; for (i in 0..300) { let d = 0.5; for (d in ["x" + i, "y"]) { l.push(d); } } print(l.length, l[598]); } f();
"#,
        "600 x299",
    );
    assert_prints(
        r#"let d = 0; fn g() { return d; } for (d in [1, 2]) { print(g()); } print(d, g()); for (d in 5..7) { print(g()); }
"#,
        "1\n2\n2 2\n5\n6",
    );
    assert_prints(
        r#"fn h() { let d = 0; let f = fn() { return d; }; for (d in [4, 5]) { print(f()); } print(d); } h();
"#,
        "4\n5\n5",
    );
    assert_prints(
        r#"fn h() { let d = 0.5; let f = fn() { d = d * 2.0; return d; }; for (d in [4.0, 5.0]) { print(f()); } print(d); } h();
"#,
        "8.0\n10.0\n10.0",
    );
    assert_prints(
        r#"fn f(l: [string]) { for (x in l) { print(x); } for (x in l) { print(x + "!"); } for (x in 0..2) { print(x); } } f(["a", "b"]);
"#,
        "a\nb\na!\nb!\n0\n1",
    );
    assert_prints(
        r#"fn f(a: [i64], b: [f64]) { let t = 0.0; for (x in a) { t += 1.0; } for (x in b) { t += x; } return t; } print(f([1, 2], [0.5, 0.25]));
"#,
        "2.75",
    );
    assert_prints(
        r#"fn f(l: [i64]) { for (x in l) { if (x == 2) { for (y in ["p"]) { print(y); } } else { for (y in [1.5]) { print(y); } } } } f([1, 2]);
"#,
        "1.5\np",
    );
    assert_prints(
        r#"fn h() { let l = []; for (x in [1, 2]) { l.push(fn() { return x; }); } for (x in [3, 4]) { l.push(fn() { return x; }); } let t = 0; for (f in l) { t += f(); } return l.length; } print(h());
"#,
        "4",
    );
    assert_prints(
        r#"class A { let n = 0; fn go(l: [f64]) { let x = 0.0; let f = fn() { return x; }; for (x in l) { this.n += f(); } return this.n; } } print(new A().go([0.5, 0.25]));
"#,
        "0.75",
    );
    assert_prints(
        r#"fn h(x: i64) { let f = fn() { return x; }; for (x in [3, 4]) { print(f()); } for (x in 7..9) { print(f()); } } h(1);
"#,
        "3\n4\n7\n8",
    );
    assert_prints(
        r#"fn k(n: string): string { return n + "!"; } for (d in ["a", "b"]) { print(k(d)); } fn b(n: bool): bool { return !n; } for (d in [true, false]) { print(b(d)); }
"#,
        "a!\nb!\nfalse\ntrue",
    );
    assert_prints(
        r#"for (d in [0.5, 1.5]) { let x: f64 = d; print(x * 2.0); } for (d in [0.5]) { let l: [f64] = [d, 1.0]; print(l); }
"#,
        "1.0\n3.0\n[0.5, 1.0]",
    );
}

/// Names in a pattern are numbers if the type of the value says so.
#[test]
fn payloads_have_the_declared_type() {
    assert_prints(
        r#"fn h(n: i64): Option<i64> { if (n % 2 == 0) { return Some(n / 2); } return None; } fn m(n: i64): i64 { let t: i64 = 0; for (i in 0..n) { let v = match h(i) { Some(x) => x, None => -1 }; t += v; } return t; } print(m(10));
"#,
        "5",
    );
    assert_prints(
        r#"fn h(n: f64): Option<f64> { if (n > 1.0) { return Some(n / 3.0); } return None; } for (d in [0.5, 3.0, 4.5, 1.0e300]) { match h(d) { Some(x) => { print(x, x + 1.0); }, None => { print("no"); } } let r = match h(d) { Some(x) => x * 2.0, None => 0.5 }; print(r); }
"#,
        "no\n0.5\n1.0 2.0\n2.0\n1.5 2.5\n3.0\n333333333333333350000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000.0 333333333333333350000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000.0\n666666666666666700000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000.0",
    );
    assert_prints(
        r#"fn h(n: i64): Result<f64, string> { if (n > 3) { return Err("too large"); } if (n > 2) { return Err("big"); } return Ok(0.1 * 2.0); } fn g(n: i64) { match h(n) { Ok(v) => { return v; }, Err(e) => { return e + "!"; } } } for (i in 1..6) { print(g(i)); }
"#,
        "0.2\n0.2\nbig!\ntoo large!\ntoo large!",
    );
    assert_prints(
        r#"fn h(n: i64): Option<i64> { return Some(n); } fn m() { let l = []; for (i in 0..5) { match h(i) { Some(v) => { if (v == 3) { break; } if (v == 1) { continue; } l.push(fn() { return v * 10; }); }, None => {} } } for (f in l) { print(f()); } } m();
"#,
        "0\n20",
    );
    assert_prints(
        r#"fn h(n: i64): Result<i64, i64> { if (n < 0) { return Err(-n); } return Ok(n); } fn s(n) { match h(n) { Ok(v) => { return v; }, Err(e) => { return e * 100; } } } print(s(4), s(-4)); let q = match h(-7) { Ok(v) => v, Err(e) => e }; print(q + 1);
"#,
        "4 400\n8",
    );
    assert_prints(
        r#"let e = Err("a long literal"); print(e, e == Err("a long literal"), e == Err("a long" + " literal"), e == Err("another one")); match e { Err(m) => { print(m.length, m.toUpperCase()); m = m + "x"; print(m); }, _ => {} } let l = [Err("first one"), Err(""), Err("ab")]; for (x in l) { print(x.value); }
"#,
        "{tag: \"Err\", value: \"a long literal\", __enum: \"Result\"} true true false\n14 A LONG LITERAL\na long literalx\nfirst one\n\nab",
    );
    assert_prints(
        r#"fn f(o: Option<i64>) { let r = match o { Some(v) => v, None => null }; return r; } print(f(Some(3)), f(None)); fn g(o: Option<i64>): i64 { match o { Some(v) => { v += 1; return v; }, None => { return 0; } } } print(g(Some(9)));
"#,
        "3 null\n10",
    );
    assert_prints(
        r#"fn f(o: Option<string>) { match o { Some(s) => { return s + s; }, None => { return "-"; } } } print(f(Some("ab")), f(Some("long string")), f(None)); fn g(o: Option<[i64]>) { match o { Some(l) => { return l.length; }, None => { return 0; } } } print(g(Some([1, 2, 3])));
"#,
        "abab long stringlong string -\n3",
    );
    assert_prints(
        r#"fn f(o: Option<Option<i64>>) { match o { Some(Some(v)) => { return v + 1; }, Some(None) => { return -1; }, None => { return -2; } } } print(f(Some(Some(4))), f(Some(None)), f(None));
"#,
        "5 -1 -2",
    );
    assert_prints(
        r#"class P { let o: Option<i64> = None; fn set(n: i64) { this.o = Some(n); } fn get(): i64 { match this.o { Some(v) => { return v; }, None => { return -1; } } } } let p = new P(); print(p.get()); p.set(12); print(p.get());
"#,
        "-1\n12",
    );
    assert_prints(
        r#"fn f(n: i64): Option<i64> { try { if (n > 1) { throw "x"; } return Some(n); } catch (e) { return None; } } for (i in 0..4) { match f(i) { Some(v) => print("v", v), None => print("none") } }
"#,
        "v 0\nv 1\nnone\nnone",
    );
}

/// Small values of `Option` and `Result` are words in executables, others are not.
#[test]
fn small_options_are_values() {
    assert_prints(
        r#"fn k(n: i64): Option<i64> { return Some(n); } fn u(o) { match o { Some(v) => { print(v); }, None => { print("none"); } } } let big: i64 = 8589934591; for (d in [-1, 0, 1]) { u(k(big + d)); u(k(-big + d)); } u(k(9223372036854775807)); u(k(-9223372036854775807)); u(None); print(k(big + 1) == Some(8589934592), k(5) == Some(5), k(5) == k(6), Ok(5) == Err(5), None == None);
"#,
        "8589934590\n-8589934592\n8589934591\n-8589934591\n8589934592\n-8589934590\n9223372036854775807\n-9223372036854775807\nnone\ntrue true false false true",
    );
    assert_prints(
        r#"fn k(n: f64): Option<f64> { return Some(n); } fn u(o) { match o { Some(v) => { print(v, v * 2.0); }, None => { print("none"); } } } for (d in [0.0, -0.0, 0.1, 1.5, -2.25, 1e300, 1048576.0, 1048577.0]) { u(k(d)); } u(k(1.0 / 0.0)); print(k(0.5) == Some(0.5), k(0.1) == Some(0.1), Some(1) == Some(1.0));
"#,
        "0.0 0.0\n-0.0 -0.0\n0.1 0.2\n1.5 3.0\n-2.25 -4.5\n1000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000.0 2000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000.0\n1048576.0 2097152.0\n1048577.0 2097154.0\ninf inf\ntrue true true",
    );
    assert_prints(
        r#"let l = [Some(1), None, Some("ab"), Some([1]), Some(2.5)]; print(l); for (x in l) { match x { Some(v) => print(v), None => print("-") } } l.push(None); l[0] = Some(7); print(l, l.length, l.includes(None)); let d = {"a": Some(3)}; print(d["a"], d); class C { let o = None; let value = 1; fn set(v) { this.value = v; this.o = Some(v); } } let c = new C(); c.set(4); print(c.o, c.value); print(l[0].value, l[0].tag, typeof(l[0]));
"#,
        "[{tag: \"Some\", value: 1, __enum: \"Option\"}, {tag: \"None\", __enum: \"Option\"}, {tag: \"Some\", value: \"ab\", __enum: \"Option\"}, {tag: \"Some\", value: [1], __enum: \"Option\"}, {tag: \"Some\", value: 2.5, __enum: \"Option\"}]\n1\n-\nab\n[1]\n2.5\n[{tag: \"Some\", value: 7, __enum: \"Option\"}, {tag: \"None\", __enum: \"Option\"}, {tag: \"Some\", value: \"ab\", __enum: \"Option\"}, {tag: \"Some\", value: [1], __enum: \"Option\"}, {tag: \"Some\", value: 2.5, __enum: \"Option\"}, {tag: \"None\", __enum: \"Option\"}] 6 true\n{tag: \"Some\", value: 3, __enum: \"Option\"} {a: {tag: \"Some\", value: 3, __enum: \"Option\"}}\n{tag: \"Some\", value: 4, __enum: \"Option\"} 4\n7 Some object",
    );
    assert_prints(
        r#"enum Shape { Some(i64), Dot } enum Color { Red, None } match Shape.Some(4) { Some(n) => print("n", n), Dot => print("dot") } match Color.Red { Red => print("red"), None => print("none") }
"#,
        "n 4\nred",
    );
}

/// Arrays, objects and options are found by what they hold.
#[test]
fn searching_compares_what_values_hold() {
    assert_prints(
        r#"let a = Some(1); let l = [a, None]; print(a == Some(1), l[0] == Some(1), l[1] == None);
"#,
        "true true true",
    );
    assert_prints(
        r#"let l = [None]; print(l[0] == None); print(l.contains(None), l.indexOf(None), l.lastIndexOf(None));
"#,
        "true\ntrue 0 0",
    );
    assert_prints(
        r#"let l = [[1, 2], [3]]; print(l.includes([3]), l.indexOf([1, 2])); let m = [{"a": 1}]; print(m.includes({"a": 1}));
"#,
        "true 0\ntrue",
    );
    assert_prints(
        r#"print([1, 2].includes(true), [true].includes(1), [1, 2].includes(2.0), [1.5].includes(1.5), ["a"].includes("a"), [null].includes(null), [0].includes(null), [1].includes("1"));
"#,
        "true true true true true true false false",
    );
}

/// A number too large for a float is a big number, but in a bit operation it
/// takes the type of the other operand if it fits. Its handle was used before.
#[test]
fn large_numbers_in_bit_operations_take_the_other_type() {
    assert_prints(
        r#"fn main() { let x: i64 = 123456789012345678; let s: i64 = 5; let u: u64 = 7;
print(s ^ (x / 1000000000000000000), s ^ (x % 1000000000000000000));
print(s ^ 1000000000000000000, s & 999999999999999999, 1000000000000000000 | s);
print(u ^ 11400714819323198485); }
"#,
        "5 123456789012345675\n1000000000000000005 5 1000000000000000005\n11400714819323198482",
    );
    assert_prints(
        r#"fn main() { let s: i64 = 5; try { print(s ^ 11400714819323198485); } catch (e) { print("error"); } }
"#,
        "error",
    );
}

/// The interpreter divided these as floats.
#[test]
fn division_of_large_integers_is_exact() {
    assert_prints(
        r#"fn main() { let x: i64 = 123456789012345678; let y: i64 = -987654321098765432; let z: i64 = 4611686018427387904;
print(x / 9 * 3, y / 9, y % 1000, y / 9 * 3 + y % 9);
print((z / 1) + 1, z / 1000, z % 1000003); }
"#,
        "41152263004115226 -109739369010973936 -432 -329218107032921816\n4611686018427387905 4611686018427387 837674",
    );
}

/// Division by a constant is a multiplication in optimized code.
#[test]
fn division_by_constants_rounds_towards_zero() {
    let mut source = String::from("fn show(x: i64) {\n");
    let by: [i64; 12] = [
        1,
        2,
        3,
        5,
        7,
        10,
        64,
        100,
        641,
        1000003,
        4294967297,
        i64::MAX,
    ];
    for by in by {
        source.push_str(&format!(
            "print(x / {by} == quotient(x, {by}), x % {by} == rest(x, {by}));\n"
        ));
    }
    source.push_str("}\nfn quotient(x: i64, by: i64): i64 { return x / by; }\nfn rest(x: i64, by: i64): i64 { return x % by; }\n");
    let values = [
        0,
        1,
        -1,
        9,
        -9,
        99,
        100,
        -100,
        1 << 40,
        i64::MAX,
        -i64::MAX,
        123456789012345678,
    ];
    for value in values {
        source.push_str(&format!("show({value});\n"));
    }
    source.push_str("let low: i64 = -9223372036854775807; show(low - 1);\n");
    let expected = vec!["true true"; by.len() * (values.len() + 1)].join("\n");
    assert_prints(&source, &expected);
}

/// The checks of these loops are decided in front of them. When one fails, it
/// has to fail at the same access, after everything before it was done.
#[test]
fn loops_fail_at_the_access_that_is_wrong() {
    assert_prints(
        r#"fn fill(a: [i64], n: i64, w: i64, row: i64): i64 {
  let done: i64 = 0;
  try { for (i in 0..n) { a[row * w + i] = i + 10; done = done + 1; } } catch (e) { print("error"); }
  return done;
}
fn total(a: [i64], first: i64, end: i64, by: i64): i64 {
  let s: i64 = 0;
  try { for (let i: i64 = first; i < end; i = i + 2) { s = s + a[i * by]; } } catch (e) { print("error"); }
  return s;
}
let a: [i64] = [1, 2, 3, 4, 5, 6];
print(fill(a, 3, 3, 1)); print(a);
print(fill(a, 3, 2, 2)); print(a);
print(fill(a, 3, 9223372036854775807, 2)); print(fill(a, 3, 3, -1));
print(total(a, 0, 6, 1), total(a, 0, 3, 2));
print(total(a, 0, 4, 2)); print(total(a, -2, 3, 1)); print(total(a, 0, 6, 4611686018427387904));
"#,
        "3\n[1, 2, 3, 10, 11, 12]\nerror\n2\n[1, 2, 3, 10, 10, 11]\nerror\n0\nerror\n0\n14 11\n11\n14\nerror\n1",
    );
}

/// A constructor writes several fields at once if they are where it expects
/// them, and `new` starts an instance the way the last one started.
#[test]
fn constructors_write_every_kind_of_field() {
    assert_prints(
        r#"class Pair { a; b; constructor(a, b) { this.a = a; this.b = b; } }
class Base { x; y = 7; z; constructor(x, z) { this.x = x; this.z = z; } fn sum() { return this.x + this.y + this.z; } }
class Sub extends Base { p; q; constructor(p, q) { super(p, q); this.p = q; this.q = p; } }
class Typed { n: i64; f: f64; s: string; c: Pair; constructor(n: i64, f: f64, s: string, c: Pair) { this.n = n; this.f = f; this.s = s; this.c = c; } }
class Loose { constructor(a, b, c, d) { this.a = a; this.b = b; this.c = c; this.d = d; } }
class Order { a; b; c; constructor(a, b, flip) { if (flip) { this.b = b; this.a = a; } else { this.a = a; this.b = b; } this.c = a; } }
class Twice { a; b; constructor(a, b) { this.a = a; this.b = b; this.a = b; this.b = a; } }
class Mixed { a; b; c; d; constructor(a, b) { this.a = a; this.b = a + b; this.c = b; this.d = a; } }
class Many { a; b; c; d; e; f; g; h; constructor(a, b) { this.a = a; this.b = b; this.c = 3; this.d = null; this.e = b; this.f = 2.5; this.g = a; this.h = 8; } }
class Own { me; other; constructor(o) { this.me = null; this.other = o; } }
struct Point { x: f64, y: f64, n: i64 }
fn point(x: f64, y: f64, n: i64): Point { return Point { x: x, y: y, n: n }; }
fn show(p) { if (p == null) { return "-"; } return `${p.a}/${p.b}`; }
fn work(i: i64) {
    let one = new Pair(i, i + 1);
    let two = new Pair(one, one);
    let three = new Pair(two, null);
    let four = new Pair("text", three);
    let five = new Pair(null, 2.5);
    print(two.a.a, two.b.b, three.b == null, three.a == null, three.a.a.b, four.a, four.b.a.b.a, five.a == null, five.b == null, five.a != null, five.b);
    let s = new Sub(i, 10);
    print(s.x, s.y, s.z, s.p, s.q, s.sum());
    let b = new Base(1, i);
    print(b.sum());
    let t = new Typed(i, 1.5, "s", one);
    print(t.n, t.f, t.s, t.c.a);
    let l = new Loose(i, "b", one, null);
    print(l.a, l.b, l.c.b, l.d == null, l.a == null);
    let o = new Order(i, i * 2, i % 2 == 0);
    print(o.a, o.b, o.c);
    let w = new Twice(one, i);
    print(w.a, w.b.a);
    let m = new Mixed(i, 2);
    print(m.a, m.b, m.c, m.d);
    let y = new Many(one, two);
    print(y.a.a, y.b.a.b, y.c, y.d == null, y.e.b.a, y.f, y.g.b, y.h);
    let me = new Own(one);
    me.other = null;
    print(me.other == null, me.me == null);
    let p = point(1.0, 2.5, i);
    let q = Point { x: 0.5, y: 1.5, n: 3 };
    print(p.x, p.y, p.n, q.x + q.y, q.n);
}
fn fails(n) {
    if (n == 3) { throw "three"; }
    return new Pair(n, null);
}
for (i in 0..3) { work(i); }
for (i in 0..5) {
    try { let p = new Pair(fails(i), fails(i + 1)); print(show(p.a), show(p.b)); } catch (e) { print("caught", e); }
}
"#,
        r#"0 1 true false 1 text 0 true false false 2.5
0 7 10 10 0 17
8
0 1.5 s 0
0 b 1 true false
0 0 0
0 0
0 2 2 0
0 1 3 true 0 2.5 1 8
true true
1.0 2.5 0 2.0 3
1 2 true false 2 text 1 true false false 2.5
1 7 10 10 1 18
9
1 1.5 s 1
1 b 2 true false
1 2 1
1 1
1 3 2 1
1 2 3 true 1 2.5 2 8
true true
1.0 2.5 1 2.0 3
2 3 true false 3 text 2 true false false 2.5
2 7 10 10 2 19
10
2 1.5 s 2
2 b 3 true false
2 4 2
2 2
2 4 2 2
2 3 3 true 2 2.5 3 8
true true
1.0 2.5 2 2.0 3
0/null 1/null
1/null 2/null
caught three
caught three
4/null 5/null"#,
    );
}

/// A sum in a loop is only checked for overflow where it can be too large, and
/// then in the round in which it is.
#[test]
fn sums_in_loops_overflow_when_they_should() {
    assert_prints(
        r#"fn small(n: i64): i64 {
    let s: i64 = 0;
    for (i in 0..1000) { s = s + (i & 3); }
    for (i in 0..40) { s = s + n; }
    return s;
}
fn near(start: i64): i64 {
    let s = start;
    for (i in 0..1000) { s = s + (i & 3); }
    return s;
}
fn down(start: i64): i64 {
    let s = start;
    for (i in 0..1000) { s = s - (i & 7); }
    return s;
}
fn nested(big: i64): i64 {
    let s: i64 = 0;
    for (i in 0..100) {
        for (j in 0..100) { s = s + (i ^ j); }
        s = s + big;
    }
    return s;
}
fn whiles(limit: i64, start: i64): i64 {
    let s = start;
    let i: i64 = 0;
    while (i < limit) {
        s = s + (i & 1);
        i = i + 1;
    }
    return s;
}
fn mixed(n: i64): i64 {
    let s: i64 = 0;
    for (i in 0..200) {
        s = s + (i & 15);
        if (i == n) { s = 9223372036854775000; }
    }
    return s;
}
fn constant(): i64 {
    let s: i64 = 0;
    for (i in 0..10) { s = s + 1000000000000000000; }
    return s;
}
fn seen(): i64 {
    let s: i64 = 0;
    let t: i64 = 0;
    for (i in 0..100) { s = s + (i & 7); t = t ^ s; }
    return s * 1000 + t;
}
fn backwards(): i64 {
    let s: i64 = 0;
    let i: i64 = 500;
    while (i > 0) { s = s + (i & 6); i = i - 3; }
    return s;
}
fn try_it(name: string, f: fn(): i64) {
    try { print(name, f()); } catch (e) { print(name, "failed"); }
}
try_it("small", fn(): i64 { return small(5); });
try_it("small big", fn(): i64 { return small(230584300921369395); });
try_it("near", fn(): i64 { return near(9223372036854774307); });
try_it("near over", fn(): i64 { return near(9223372036854774308); });
try_it("down", fn(): i64 { return down(-9223372036854772308); });
try_it("down over", fn(): i64 { return down(-9223372036854772309); });
try_it("nested", fn(): i64 { return nested(3); });
try_it("nested over", fn(): i64 { return nested(92233720368547758); });
try_it("whiles", fn(): i64 { return whiles(1001, 7); });
try_it("whiles over", fn(): i64 { return whiles(1001, 9223372036854775308); });
try_it("mixed", fn(): i64 { return mixed(500); });
try_it("mixed late", fn(): i64 { return mixed(199); });
try_it("mixed over", fn(): i64 { return mixed(3); });
try_it("constant", constant);
try_it("seen", seen);
try_it("backwards", backwards);"#,
        "small 1700
small big failed
near 9223372036854775807
near over failed
down -9223372036854775808
down over failed
nested 597444
nested over failed
whiles 507
whiles over failed
mixed 1468
mixed late 9223372036854775000
mixed over failed
constant failed
seen 342452
backwards 498",
    );
}

/// Functions of the module are no variables that a literal has to capture.
#[test]
fn function_literals_use_functions_of_the_module() {
    assert_prints(
        r#"fn twice(f: fn(): i64): i64 { return f() + f(); }
fn main2() {
    let k: i64 = 3;
    let g = fn(): i64 { return late(k) + one(); };
    print(g(), twice(g));
    let one = fn(): i64 { return late(10); };
    let h = fn(): i64 { return one(); };
    print(h());
    let v = fn() { return late; };
    print(v()(9));
    fn inner(x: i64): i64 { return late(x) * 2; }
    let w = fn(): i64 { return inner(4) + rec(3); };
    print(w());
}
fn hidden(one: fn(): i64): i64 { let q = fn(): i64 { return one(); }; return q(); }
fn one(): i64 { return 1; }
fn late(x: i64): i64 { return x * 10; }
fn rec(n: i64): i64 { if (n == 0) { return 0; } return n + rec(n - 1); }
main2();
print(hidden(fn(): i64 { return late(55); }), hidden(one));
print(twice(fn(): i64 { return one() + late(1); }));
print([1, 2, 3].map(fn(x: i64): i64 { return late(x); }));
let text = fn(s: string): string { return s + str(one()); };
print(text("a"));"#,
        r#"31 62
100
90
86
550 1
22
[10, 20, 30]
a1"#,
    );
}

#[test]
fn functions_are_values_before_their_declaration_and_more_than_once() {
    assert_prints(
        r#"fn main2() {
    let v = late; print(v(9));
    let w = fn() { return late; }; print(w()(4));
    print([1, 2].map(late));
    let h = half; print(h(5.0));
    print(run(late, 7), late(1));
}
fn run(f: fn(i64): i64, x: i64): i64 { return f(x); }
fn half(x: f64): f64 { return x / 2.0; }
fn late(x: i64): i64 { return x * 10; }
main2();
let a = late; let b = late; print(a(1), b(2), late(3));"#,
        r#"90
40
[10, 20]
2.5
70 10
10 20 30"#,
    );
}

/// The largest integer is no float, although it has the same bits as one after
/// it was rounded up and cut off again.
#[test]
fn the_largest_integer_stays_an_integer() {
    assert_prints(
        r#"fn a(start: i64) {
    let t = start + 1; print(t, t - 1);
    let u = start; u = u + 1; print(u);
    let v: i64 = start + 1; print(v, v == t);
}
a(9223372036854775806);"#,
        r#"9223372036854775807 9223372036854775806
9223372036854775807
9223372036854775807 true"#,
    );
}

/// Loops with constant bounds and starts, so that the checks can be decided
/// when the program is compiled, on both sides of the limit.
#[test]
fn constant_loops_overflow_at_the_same_addition() {
    assert_prints(
        r#"fn up() { let s: i64 = 9223372036854774307; for (i in 0..1000) { s = s + (i & 3); } print("up", s); }
fn up_over() { let s: i64 = 9223372036854774308; for (i in 0..1000) { s = s + (i & 3); } print("up", s); }
fn down() { let s: i64 = -9223372036854774308; for (i in 0..1000) { s = s - (i & 3); } print("down", s); }
fn down_over() { let s: i64 = -9223372036854774309; for (i in 0..1000) { s = s - (i & 3); } print("down", s); }
fn nested() { let s: i64 = 9223372036854770807; for (i in 0..100) { for (j in 0..100) { s = s + ((i ^ j) & 1); } } print("nested", s); }
fn nested_over() { let s: i64 = 9223372036854770808; for (i in 0..100) { for (j in 0..100) { s = s + ((i ^ j) & 1); } } print("nested", s); }
fn last() { let i: i64 = 9223372036854775800; let n = 0; while (i < 9223372036854775807) { i = i + 1; n = n + 1; } print("last", i, n); }
fn last_over() { let i: i64 = 9223372036854775800; let n = 0; while (i <= 9223372036854775807) { i = i + 1; n = n + 1; } print("last", i, n); }
fn steps() { let i: i64 = 9223372036854775800; while (i < 9223372036854775805) { i = i + 3; } print("steps", i); }
fn steps_over() { let i: i64 = 9223372036854775801; while (i < 9223372036854775807) { i = i + 5; } print("steps", i); }
fn some() { let s: i64 = 0; for (i in 0..100) { if (i > 90) { s = s + 1000000000000000000; } else { s = s - 1; } } print("some", s); }
fn some_over() { let s: i64 = 0; for (i in 0..100) { if (i > 89) { s = s + 1000000000000000000; } else { s = s - 1; } } print("some", s); }
fn reset() { let s: i64 = 0; for (i in 0..100) { if ((i & 7) == 0) { s = 0; } s = s + 1000000000000000000; } print("reset", s); }
fn twice() { let s: i64 = 1; for (i in 0..62) { s = s + s; } print("twice", s); }
fn twice_over() { let s: i64 = 1; for (i in 0..63) { s = s + s; } print("twice", s); }
fn far() { let s: i64 = 1; for (i in 9223372036854775767..9223372036854775776) { s = s + i; } print("far", s); }
fn far_down() { let s: i64 = 9223372036854775807; for (i in 9223372036854775767..9223372036854775769) { s = s - i; } print("far", s); }
fn stop() { let s: i64 = 0; for (i in 0..100) { if (i == 9) { break; } if (i == 3) { continue; } s = s + 1000000000000000000; } print("stop", s); }
fn both() { let a: i64 = 0; let b: i64 = 50; let n = 0; while (a < b) { a = a + 1; if ((a & 1) == 0) { b = b - 1; } n = n + a; } print("both", a, b, n); }
fn kept() { let k = 0; for (i in 0..5) { k = k + (i | 1); } let i = 7; for (i in 0..3) { k = k + i * 100; } print("kept", k, i); }
try { up(); } catch (e) { print("up failed"); }
try { up_over(); } catch (e) { print("up failed"); }
try { down(); } catch (e) { print("down failed"); }
try { down_over(); } catch (e) { print("down failed"); }
try { nested(); } catch (e) { print("nested failed"); }
try { nested_over(); } catch (e) { print("nested failed"); }
try { last(); } catch (e) { print("last failed"); }
try { last_over(); } catch (e) { print("last failed"); }
try { steps(); } catch (e) { print("steps failed"); }
try { steps_over(); } catch (e) { print("steps failed"); }
try { some(); } catch (e) { print("some failed"); }
try { some_over(); } catch (e) { print("some failed"); }
reset();
twice();
try { twice_over(); } catch (e) { print("twice failed"); }
try { far(); } catch (e) { print("far failed"); }
far_down();
stop();
both();
kept();
"#,
        r#"up 9223372036854775807
up failed
down -9223372036854775808
down failed
nested 9223372036854775807
nested failed
last 9223372036854775807 7
last failed
steps 9223372036854775806
steps failed
some 8999999999999999909
some failed
reset 4000000000000000000
twice 4611686018427387904
twice failed
far failed
far -9223372036854775728
stop 8000000000000000000
both 34 33 595
kept 313 2"#,
    );
}

/// Short texts are compared without the runtime, longer ones with it.
#[test]
fn texts_are_compared_with_literals_of_every_length() {
    assert_prints(
        r##"fn kind(s: string): string {
    if (s == "") { return "empty"; }
    if (s == "a") { return "one"; }
    if ("hello" == s) { return "five"; }
    if (s == "hello!") { return "six"; }
    if (s != "é") { return "other"; }
    return "accent";
}
fn main() {
    let long = "hello";
    for (i in 0..3) { long = long + "!"; }
    for (s in ["", "a", "b", "hello", "hello!", "é", long, "hell"]) { print(kind(s)); }
    let built = "hel";
    built = built + "lo";
    print(built == "hello", built != "hello", built == "hellp");
    let hits = 0;
    for (i in 0..8) { if (long[i] == "l") { hits = hits + 1; } }
    print(hits, long == "hello!!!", (long + "x") == "a", ("a" + "") == "a");
    let word: string = "ab";
    while (word != "abccc") { word = word + "c"; }
    print(word);
}
main();
"##,
        "empty\none\nother\nfive\nsix\naccent\nother\nother\ntrue false false\n2 true false true\nabccc",
    );
}

/// Arguments are computed where the call takes them, and results are saved
/// from where it leaves them.
#[test]
fn arguments_and_results_survive_other_calls() {
    assert_prints(
        r#"fn last(a: i64, b: i64, c: i64, d: i64, e: i64, f: i64): i64 { return a + b * 10 + c * 100 + d * 1000 + e * 10000 + f * 100000; }
fn turn(n: i64, a: i64, b: i64, c: i64): i64 {
    if (n == 0) { return last(c - 1, b - 1, a - 1, a + b, b + c, c + a); }
    return turn(n - 1, b + 1, c - 1, a);
}
fn sums(n: i64, m: i64): i64 {
    if (n < 2) { return n + m; }
    let x = sums(n - 1, m + 1);
    let y = sums(n - 2, m - 1);
    let z = sums(n / 2, x - y);
    return (x ^ y) + z - (n - x);
}
fn drop_to(n: i64, limit: i64): i64 {
    let total = 0;
    while (n > limit) { total = total + turn(n & 3, n - 1, limit - n, n); n = n - 1; }
    return total + n;
}
fn main() {
    print(last(1, 2, 3, 4, 5, 6), turn(5, 1, 2, 3), turn(2, 9, 8, 7));
    print(sums(9, 1), sums(6, 0 - 4), drop_to(20, 3));
}
main();
"#,
        "654321 633192 1785678\n76848 2 25578486",
    );
}

#[test]
fn function_literals_return_what_they_declare() {
    assert_prints(
        r#"class P { constructor(n: i64) { this.n = n; } }
fn apply(f: fn(): i64): i64 { return f(); }
fn each(f: fn(i64): f64, n: i64): f64 { let t: f64 = 0.0; for (i in 0..n) { t = t + f(i); } return t; }
fn main() {
    print(apply(fn(): i64 { return 7; }));
    let base = 5;
    let pick = fn(x: i64): string {
        if (x > 3) { return "big"; }
        for (i in 0..5) { if (i == x) { return `found ${i + base}`; } }
        return "small";
    };
    print(pick(9), pick(2), pick(0 - 1));
    let half = fn(x: i64): f64 { return x / 2.0; };
    print(half(3), half(4), each(half, 5));
    let whole = fn(x: i64): f64 { return 3; };
    print(whole(3), whole(4) / 8);
    let outer = fn(n: i64): i64 {
        let inner = fn(s: string): string { return s + "!"; };
        let plain = fn(a, b) { return a + b; };
        print(inner("in"), plain("x", "y"));
        return n * 2;
    };
    print(outer(4));
    let make = fn(n: i64): P { let p = new P(n); return p; };
    print(make(6).n);
    let list = fn(n: i64): [i64] { return [n, n + 1]; };
    print(list(3), list(8)[1]);
    let nothing = fn(a: i64): void { print("void", a); return; };
    nothing(1);
}
main();
"#,
        "7\nbig found 7 small\n1.5 2.0 5.0\n3.0 0.375\nin! xy\n8\n6\n[3, 4] 9\nvoid 1",
    );
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(
        &program,
        "let f = fn(): i64 { return \"x\"; };\nprint(f());\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_adesh"))
        .arg("check")
        .arg(&program)
        .output()
        .unwrap();
    let text = [output.stdout, output.stderr].concat();
    let text = String::from_utf8_lossy(&text);
    assert!(!output.status.success(), "{text}");
    assert!(
        text.contains("return type mismatch: expected i64"),
        "{text}"
    );
}

#[test]
fn a_declared_float_starts_as_one() {
    assert_prints(
        r#"fn a() { let r: f64 = 3; return r; }
fn b(): f64 { let r: f64 = 3; return r; }
fn main() {
    print(a(), a() / 2, b());
    let v = fn() { let r: f64 = 3; return r; };
    print(v(), v() / 2);
    let y = fn() { let r: f64 = 3; print(r); };
    y();
}
main();
"#,
        "3.0 1.5 3.0\n3.0 1.5\n3.0",
    );
}

/// `+` on two texts or arrays whose types only the declarations tell.
#[test]
fn declared_texts_and_arrays_are_joined() {
    assert_prints(
        r#"
fn ar(): [i64] { return [1]; }
fn a(): string { return "one"; }
fn mk(n: i64): string { let s = "z"; for (i in 0..n) { s = s + "y"; } return s; }
fn join(s: string, u: string): string { return s + u; }
fn both(x: [i64], y: [i64]): [i64] { return x + y; }
fn twice(s: string) { let t = s + s; print(t, t.len(), t[0]); s = s + s; s = s + s; print(s); }
class C { p: string; constructor(p: string) { this.p = p; } fn j(q: string): string { return this.p + q; } fn k(q: string): string { return q + this.p; } }
fn main() {
    print(join("abc", "d"), a() + a(), mk(2) + mk(3), join(a(), mk(1)));
    print(both([1, 2], [3])); twice("ab"); twice(mk(2));
    let c = new C("p"); print(c.j("q"), c.k("q"), c.p + c.p);
    fn inner(s: string, t: string): string { return s + t; }
    print(inner("x", "y"));
    let f = fn(s: string, t: string): string { return s + t; }; print(f("m", "n"), ar() + ar());
    let d = {"k": "v"}; print(d["k"] + d["k"]);
    let l = ["i", "j"]; print(l[0] + l[1]);
    let s = mk(3); let u = mk(1); s = s + u; print(s < u, s == u, s + u);
    s = mk(1); s = s + s; print(s);
}
"#,
        "abcd oneone zyyzyyy onezy\n[1, 2, 3]\nabab 4 a\nabababab\nzyyzyy 6 z\nzyyzyyzyyzyy\npq qp pp\nxy\nmn [1, 1]\nvv\nij\nfalse false zyyyzyzy\nzyzy",
    );
}

/// Compiled code reads and appends characters itself while a string has one
/// owner. Other owners must not notice.
#[test]
fn texts_change_while_loops_read_them() {
    assert_prints(
        r#"
fn same(t: string): string { return t; }
fn build(n: i64): string {
    let s = "";
    for (i in 0..n) {
        if (i % 3 == 0) { s = s + "a"; } else { s = s + "b"; }
    }
    return s;
}
fn count(s: string, c: string): i64 {
    let hits = 0;
    for (i in 0..s.len()) { if (s[i] == c) { hits = hits + 1; } }
    return hits;
}
fn copies() {
    let s = build(40);
    let t = same(s);
    for (i in 0..12) { s = s + "x"; let q = s[i]; if (i == 5) { t = same(s); } }
    print(s); print(t); print(s.len(), t.len(), s[-1], t[-1], t[0]);
    let list = [same(s), same(t)];
    s = s + "y"; t = t + "z";
    print(list[0] == s, list[1].len(), s, t);
    list[0] = same(s); s = s + "!"; print(list[0], s);
}
fn mixed() {
    let s = build(30);
    let k = 0;
    for (i in 0..30) { if (s[i] == "a") { k = k + 1; } }
    s = s + "é";
    for (i in 0..s.len()) { if (s[i] == "é") { k = k + 100; } }
    s = s + "x"; s = s + "y";
    print(k, s, s.len(), s[30], s[31], s[-1]);
    s = s + s; print(s.len(), s[33], s);
    s = s + 12; s = s + 1.5; s = s + true; print(s);
}
fn bad(i: i64) {
    let s = build(30);
    let c = "";
    for (j in 0..20) { c = s[j]; }
    try { print(s[i]); } catch (e) { print("caught"); }
    print(c);
}
fn short() {
    for (r in 0..12) { let s = ""; for (i in 0..r) { s = s + "q"; } print(s, s.len()); let u = same(s); s = s + "w"; print(u, s); }
}
class Box { t: string; constructor(t: string) { this.t = t; } fn add() { this.t = this.t + "m"; return this.t.len(); } }
fn grow(t: string): string { t = t + "1"; let c = ""; for (i in 0..12) { c = t[i]; t = t + "2"; } return t + c; }
fn held() {
    let s = build(20);
    for (i in 0..12) { let c = s[i]; }
    print(grow(s), s); s = s + "3"; print(grow(s), s);
    let b = new Box(s); for (i in 0..12) { s = s + "4"; let n = b.add(); let c = s[i]; }
    print(b.t, s); 
    let f = fn() { return s.len(); }; s = s + "5"; print(f(), s);
    let d = {"k": same(s)}; s = s + "6"; print(d["k"], s, d["k"][3], s[-1]);
}
fn main() { held();
    let s = build(1000);
    print(count(s, "a"), count(s, "b"), count("héllo", "l"), count("abcabcabcabcabcabc", "c"));
    copies(); mixed(); bad(30); bad(-31); bad(-1); bad(9223372036854775807); short();
    let parts = ""; for (c in s) { if (c == "a") { parts = parts + c; } } print(parts.len());
    let keep = [""]; let w = "";
    for (i in 0..20) { w = w + "k"; let z = w[0]; keep.push(same(w)); }
    print(keep);
}
"#,
        r#"abbabbabbabbabbabbab1222222222222b abbabbabbabbabbabbab
abbabbabbabbabbabbab31222222222222b abbabbabbabbabbabbab3
abbabbabbabbabbabbab3mmmmmmmmmmmm abbabbabbabbabbabbab3444444444444
34 abbabbabbabbabbabbab34444444444445
abbabbabbabbabbabbab34444444444445 abbabbabbabbabbabbab344444444444456 a 6
334 666 2 6
abbabbabbabbabbabbabbabbabbabbabbabbabbaxxxxxxxxxxxx
abbabbabbabbabbabbabbabbabbabbabbabbabbaxxxxxx
52 46 x x a
false 46 abbabbabbabbabbabbabbabbabbabbabbabbabbaxxxxxxxxxxxxy abbabbabbabbabbabbabbabbabbabbabbabbabbaxxxxxxz
abbabbabbabbabbabbabbabbabbabbabbabbabbaxxxxxxxxxxxxy abbabbabbabbabbabbabbabbabbabbabbabbabbaxxxxxxxxxxxxy!
110 abbabbabbabbabbabbabbabbabbabbéxy 33 é x y
66 a abbabbabbabbabbabbabbabbabbabbéxyabbabbabbabbabbabbabbabbabbabbéxy
abbabbabbabbabbabbabbabbabbabbéxyabbabbabbabbabbabbabbabbabbabbéxy121.5true
caught
b
caught
b
b
b
caught
b
 0
 w
q 1
q qw
qq 2
qq qqw
qqq 3
qqq qqqw
qqqq 4
qqqq qqqqw
qqqqq 5
qqqqq qqqqqw
qqqqqq 6
qqqqqq qqqqqqw
qqqqqqq 7
qqqqqqq qqqqqqqw
qqqqqqqq 8
qqqqqqqq qqqqqqqqw
qqqqqqqqq 9
qqqqqqqqq qqqqqqqqqw
qqqqqqqqqq 10
qqqqqqqqqq qqqqqqqqqqw
qqqqqqqqqqq 11
qqqqqqqqqqq qqqqqqqqqqqw
334
["", "k", "kk", "kkk", "kkkk", "kkkkk", "kkkkkk", "kkkkkkk", "kkkkkkkk", "kkkkkkkkk", "kkkkkkkkkk", "kkkkkkkkkkk", "kkkkkkkkkkkk", "kkkkkkkkkkkkk", "kkkkkkkkkkkkkk", "kkkkkkkkkkkkkkk", "kkkkkkkkkkkkkkkk", "kkkkkkkkkkkkkkkkk", "kkkkkkkkkkkkkkkkkk", "kkkkkkkkkkkkkkkkkkk", "kkkkkkkkkkkkkkkkkkkk"]"#,
    );
}

/// A function whose first test returns at once does so before it has a frame.
#[test]
fn functions_return_early_without_a_frame() {
    assert_prints(
        r#"
fn fib(n: i64): i64 { if (n < 2) { return n; } return fib(n - 1) + fib(n - 2); }
fn climb(x: f64): f64 {
    if (x >= 3.0) { return x; }
    if (x != x) { return -1.0; }
    return climb(x + 1.0) + 0.5;
}
fn pick(a: i64, b: i64, c: i64, d: i64): i64 {
    if (a == b) { return d; }
    if (c > d) { return pick(a, b + 1, c - 1, d); }
    if (c < 0) { return b; }
    return pick(a, b, c - 3, d - 9) * 2 + a;
}
fn unsigned(a: u64, b: u64): u64 { if (a >= b) { return 7; } return unsigned(a + 1, b) + a; }
fn fails(n: i64): i64 {
    if (n > 3) { return 1; }
    if (n == 3) { throw "three"; }
    return fails(n + 1) + n;
}
fn caught(n: i64): i64 {
    if (n > 3) { return n; }
    try { return fails(n); } catch (e) { return caught(n + 2) * 10; }
}
fn main() {
    print(fib(20), fib(1), fib(-3));
    print(climb(0.0 / 0.0), climb(100.0), climb(0.25), climb(-5.0));
    print(pick(1, 4, 3, 2), pick(5, 5, 1, 9));
    print(unsigned(1, 6), unsigned(18446744073709551615, 3));
    print(caught(1), caught(4), caught(3));
}
"#,
        "6765 1 -3\n-1.0 100.0 4.75 7.0\n23 9\n22 7\n500 4 50",
    );
}

/// `new` stores what it is given itself if the constructor does nothing else.
/// Then a value that was made for it has one owner, also if a later argument
/// throws.
#[test]
fn constructors_take_what_was_made_for_them() {
    assert_prints(
        r#"
class Pair { left; right; constructor(l, r) { this.left = l; this.right = r; } }
class Item { let n: i64; let name: string; let seen = false; let tag = "none"; constructor(name: string, n: i64) { this.n = n; this.name = name; } }
class Swap { a; b; constructor(a, b) { this.b = b; this.a = a; } }
class Loud { let id: i64; constructor(id: i64) { this.id = id; } destructor() { print("drop", this.id); } }
class Kid extends Item { constructor(n: i64) { super("kid", n); } }
let armed = true;
fn boom(): i64 { if (armed) { throw "boom"; } return 1; }
fn pick(n: i64) { return new Pair(n, null); }
fn text(n: i64): string { return "t" + n; }
fn main() {
    let p = new Pair(new Pair(1, 2.5), new Pair("text", null));
    print(p.left.left, p.left.right, p.right.left, p.right.right);
    let shared = new Pair(1, true);
    let q = new Pair(shared, shared);
    q.left.left = 7;
    print(shared.left, q.right.left, q.left.right);
    let i = new Item("abcdefghij" + text(5), 3);
    i.name = i.name + "!";
    print(i.name, i.n, i.seen, i.tag);
    for (k in 0..3) {
        try { let bad = new Pair(pick(k), boom()); print(bad.left); } catch (e) { print("caught", k); }
        try { let bad = new Pair(pick(k), new Pair(text(k), pick(k + boom()))); print(bad.left); } catch (e) { print("again", k); }
    }
    let s = new Swap([1, 2, 3], {"k": [4]});
    s.a.push(9);
    print(s.a, s.b["k"][0], s.a.len());
    { let l = new Loud(4); print(l.id); }
    let k = new Kid(8);
    print(k.name, k.n, k.tag);
    let big = new Pair(9007199254740993, -4611686018427387905);
    print(big.left, big.right);
    let list = [];
    for (n in 0..4) { list.push(new Pair(text(n * 100000), new Pair(n, list.len()))); }
    let t = 0;
    for (n in 0..4) { t = t + list[n].right.left * list[n].right.right; }
    print(t, list[3].left);
    let words = ["alpha beta", "gamma delta"];
    let w = new Pair(words[1], words);
    print(w.left, w.right[0], words.len());
}
"#,
        "1 2.5 text null\n\
         7 7 true\n\
         abcdefghijt5! 3 false none\n\
         caught 0\n\
         again 0\n\
         caught 1\n\
         again 1\n\
         caught 2\n\
         again 2\n\
         [1, 2, 3, 9] 4 4\n\
         4\n\
         kid 8 none\n\
         9007199254740993 -4611686018427387905\n\
         14 t300000\n\
         gamma delta alpha beta 2",
    );
}

/// Loops over numbers and characters go through their indexes. They see the
/// items the loop started with, whatever the program does to the variables.
#[test]
fn loops_over_items_see_every_item() {
    assert_prints(
        r#"
fn sum(a: [i64]): i64 { let s = 0; for (x in a) { s = s + x; } return s; }
fn fsum(a: [f64]): f64 { let s = 0.0; for (x in a) { if (x < 0.0) { continue; } s = s + x; } return s; }
fn vowels(t: string): i64 { let n = 0; for (c in t) { if (c == "a" || c == "e") { n = n + 1; } } return n; }
fn first(a: [i64], w: i64): i64 { for (x in a) { if (x > w) { return x; } } return -1; }
fn back(t: string): string { let r = ""; for (c in t) { r = c + r; } return r; }
fn make(n: i64): [i64] { let a: [i64] = []; for (i in 0..n) { a.push(i * i); } return a; }
fn grow() { let a: [i64] = [1, 2, 3]; for (x in a) { a.push(x * 10); } print(a); }
fn swap() { let a: [i64] = [1, 2, 3]; for (x in a) { a = [7, 8, 9]; print(x); } print(a); }
fn text() { let s = "héllo"; for (c in s) { s = s + c; print(c); } print(s); }
fn flags(): i64 { let n = 0; let f: [bool] = [true, false, true]; for (b in f) { if (b) { n = n + 1; } } return n; }
fn nested() { let m: [[i64]] = [[1, 2], [3], []]; let t = 0; for (row in m) { for (x in row) { t = t + x; } print(row.len()); } print(t); }
fn narrow() { let a: [u8] = [250, 5]; for (x in a) { print(x, typeof(x)); } }
fn throws(a: [i64]) { for (x in a) { if (x == 4) { throw "four"; } } }
fn change() { let a: [i64] = [1, 2, 3]; for (x in a) { x = x * 2; print(x); } print(a); }
fn twice() { for (x in make(3)) { print(x); } for (x in make(2)) { print(x); } for (x in [5, 6]) { for (x2 in [x]) { print(x2); } } }
fn letters() { for (c in "") { print("no"); } for (c in "ab" + "c") { print(c); } let l: [string] = ["xx", "y"]; for (w in l) { for (c in w) { print(c); } } }
fn floats() { for (x in [1.0, 2.5]) { print(x); } }
fn late(): i64 { let x = 5; for (x in make(4)) { if (x == 4) { break; } } return x; }
print(sum(make(1000)), sum([]), fsum([1.5, -3.0, 2.0]), vowels("a tale of a sea"), first(make(50), 100), first([], 1));
print(back("abcdéf"), flags(), late());
grow(); swap(); text(); nested(); narrow(); change(); twice(); letters(); floats();
try { throws(make(10)); } catch (e) { print("caught"); }
for (g in make(3)) { print(g); }
for (g in "xyz") { print(g); }
"#,
        "332833500 0 3.5 6 121 -1\n\
         fédcba 2 4\n\
         [1, 2, 3, 10, 20, 30]\n\
         1\n\
         2\n\
         3\n\
         [7, 8, 9]\n\
         h\n\
         é\n\
         l\n\
         l\n\
         o\n\
         héllohéllo\n\
         2\n\
         1\n\
         0\n\
         6\n\
         250 u8\n\
         5 u8\n\
         2\n\
         4\n\
         6\n\
         [1, 2, 3]\n\
         0\n\
         1\n\
         4\n\
         0\n\
         1\n\
         5\n\
         6\n\
         a\n\
         b\n\
         c\n\
         x\n\
         x\n\
         y\n\
         1.0\n\
         2.5\n\
         caught\n\
         0\n\
         1\n\
         4\n\
         x\n\
         y\n\
         z",
    );
}

/// A place that changes is found again, and its indexes are evaluated once.
#[test]
fn changes_reach_the_place_they_are_made_in() {
    assert_prints(
        r#"
let n = 0;
fn t(): i64 { n = n + 1; return n % 2; }
fn v(x: i64): i64 { n = n + 10; return x; }
fn key(): string { n = n + 1; return "a rather long key " + n; }
class C { v = 0; fn inc() { this.v = this.v + 1; } }
fn computed(k: i64) {
    let b: [[i64]] = [[1], [2]];
    b[k % 2].push(5); b[k - 1].push(6); print(b);
    b[k].pop(); b[k * 0].sort(); print(b);
    b[k][0]++; ++b[k - 1][0]; let old = b[k][0]--; print(old, b);
    let d = {"x": [1.5]}; d["x"].push(2.5); d["x"][0]++; print(d);
}
fn once() {
    let m: [[i64]] = [[1, 2], [3, 4]];
    m[t()].push(9); print(m, n);
    m[t()][0] += 5; print(m, n);
    m[t()][1] = v(6); print(m, n);
    m[t()][0]--; print(m, n);
    let g: [[[i64]]] = [[[1]], [[2]]];
    g[t()][t()].push(7); print(g, n);
    let l = [new C(), new C()];
    l[t()].inc(); l[t()].v += v(2); print(l[0].v, l[1].v, n);
}
fn within(b: bool) {
    let m: [[i64]] = [[1, 2, 9], [1, 3, 4]];
    n = 0;
    print(n, m[t()].pop(), n);
    if (b && m[t()].push(8) != null) { print(m, n); }
    if (!b && m[t()].push(8) != null) { print("no"); }
    let x = b ? m[t()].pop() : 0; print(x, n);
    while (m[t()].pop() > 1) { print("more"); }
    print(m, n);
    defer { m[t()].push(5); print(m, n); }
    let d = {"a rather long key 6": [1]};
    if (d[key()].pop() == 1) { print(d, n); }
}
computed(1); once(); within(true);
"#,
        "[[1, 6], [2, 5]]\n\
         [[1, 6], [2]]\n\
         3 [[2, 6], [2]]\n\
         {x: [2.5, 2.5]}\n\
         [[1, 2], [3, 4, 9]] 1\n\
         [[6, 2], [3, 4, 9]] 2\n\
         [[6, 2], [3, 6, 9]] 13\n\
         [[5, 2], [3, 6, 9]] 14\n\
         [[[1]], [[2, 7]]] 16\n\
         2 1 28\n\
         0 4 1\n\
         [[1, 2, 9, 8], [1, 3]] 2\n\
         3 3\n\
         more\n\
         [[1, 2, 9], []] 5\n\
         {a rather long key 6: []} 6\n\
         [[1, 2, 9], [5]] 7",
    );
}

/// `m[i].push(x)` on nested arrays of numbers.
#[test]
fn rows_grow_in_place() {
    assert_prints(
        r#"
fn buckets(n: i64, k: i64) {
    let b: [[i64]] = [];
    for (i in 0..k) { b.push([]); }
    for (i in 0..n) { b[(i * 7) % k].push(i * i); }
    let s = 0;
    for (row in b) { for (x in row) { s = s + x; } }
    print(s, b[0].len(), b[k - 1].len());
}
fn shared() {
    let r: [i64] = [1];
    let m: [[i64]] = [[1], [2]];
    m[0] = r;
    for (i in 0..5) { m[0].push(i); m[1].push(i + 10); }
    print(m);
}
fn outside() {
    let m: [[f64]] = [[1.0]];
    try { m[1].push(2.0); print("no"); } catch (e) { print("outside"); }
    for (i in 0..4) { m[0].push(i * 0.5); }
    m[0].push(7);
    print(m);
}
fn deep() {
    let m: [[[i64]]] = [[[1], []], [[]]];
    for (i in 0..20) { m[0][1].push(i); m[1][0].push(i * 2); }
    print(m[0][1][19], m[1][0][19], m[0][0].len());
}
fn narrow() { let m: [[u8]] = [[1]]; for (i in 0..3) { m[0].push(200); } print(m); }
buckets(5000, 7); shared(); outside(); deep(); narrow();
"#,
        "41654167500 5000 0\n\
         [[1, 0, 1, 2, 3, 4], [2, 10, 11, 12, 13, 14]]\n\
         outside\n\
         [[1.0, 0.0, 0.5, 1.0, 1.5, 7.0]]\n\
         19 38 1\n\
         [[1, 200, 200, 200]]",
    );
}

/// Loops that do the same to every element run several elements at a time.
#[test]
fn loops_over_elements_give_the_same_bits() {
    assert_prints(
        r#"
fn f(n: i64, lo: i64) {
  let a: [f64] = []; let b: [f64] = []; let c: [f64] = []; let w: [i64] = []; let v: [i64] = [];
  for (i in 0..14) { a.push(i * 1.5 - 4.0); b.push(1.0 / (i + 1)); c.push(0.0); w.push(i * i); v.push(0); }
  let k = 1.1;
  for (i in lo..n) { c[i] = a[i] * k + b[i]; } print(c);
  for (i in lo..n) { c[i] = c[i] / (b[i] - a[i] * k) - 0.5; } print(c);
  for (i in lo..n) { c[i] = a[i + 1] + a[i]; } print(c);
  for (i in lo..n) { a[i] = a[i + 1]; } print(a);
  for (i in lo..n) { b[i + 1] = b[i] * k; } print(b);
  for (i in lo..n) { b[i] = k; } print(b);
  for (i in lo..n) { v[i] = w[i]; } print(v);
  for (i in lo..n) { w[i] = 7; } print(w);
  for (i in lo..n) { a[i] = b[i]; b[i] = c[i]; c[i] = a[i] * a[i]; } print(a); print(b); print(c);
  let t = 0.0; for (i in lo..n) { t = t + c[i]; c[i] = t; } print(c); print(t);
  let last = 0.0; for (i in lo..n) { last = c[i] * 2.0; b[i] = last; } print(last); print(b);
  try { for (i in lo..(n + 5)) { a[i] = a[i] * 2.0; } } catch (e) { print("outside"); } print(a);
}
f(4, 0); f(9, 0); f(12, 3);
"#,
        "[-3.4000000000000004, -2.25, -0.7666666666666668, 0.8, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]\n\
         [-1.1296296296296298, -1.1923076923076923, -1.0348837209302326, -3.1666666666666665, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]\n\
         [-6.5, -3.5, -0.5, 2.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]\n\
         [-2.5, -1.0, 0.5, 2.0, 2.0, 3.5, 5.0, 6.5, 8.0, 9.5, 11.0, 12.5, 14.0, 15.5]\n\
         [1.0, 1.1, 1.2100000000000002, 1.3310000000000004, 1.4641000000000006, 0.16666666666666666, 0.14285714285714285, 0.125, 0.1111111111111111, 0.1, 0.09090909090909091, 0.08333333333333333, 0.07692307692307693, 0.07142857142857142]\n\
         [1.1, 1.1, 1.1, 1.1, 1.4641000000000006, 0.16666666666666666, 0.14285714285714285, 0.125, 0.1111111111111111, 0.1, 0.09090909090909091, 0.08333333333333333, 0.07692307692307693, 0.07142857142857142]\n\
         [0, 1, 4, 9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]\n\
         [7, 7, 7, 7, 16, 25, 36, 49, 64, 81, 100, 121, 144, 169]\n\
         [1.1, 1.1, 1.1, 1.1, 2.0, 3.5, 5.0, 6.5, 8.0, 9.5, 11.0, 12.5, 14.0, 15.5]\n\
         [-6.5, -3.5, -0.5, 2.5, 1.4641000000000006, 0.16666666666666666, 0.14285714285714285, 0.125, 0.1111111111111111, 0.1, 0.09090909090909091, 0.08333333333333333, 0.07692307692307693, 0.07142857142857142]\n\
         [1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]\n\
         [1.2100000000000002, 2.4200000000000004, 3.630000000000001, 4.840000000000001, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]\n\
         4.840000000000001\n\
         9.680000000000001\n\
         [2.4200000000000004, 4.840000000000001, 7.260000000000002, 9.680000000000001, 1.4641000000000006, 0.16666666666666666, 0.14285714285714285, 0.125, 0.1111111111111111, 0.1, 0.09090909090909091, 0.08333333333333333, 0.07692307692307693, 0.07142857142857142]\n\
         [2.2, 2.2, 2.2, 2.2, 4.0, 7.0, 10.0, 13.0, 16.0, 9.5, 11.0, 12.5, 14.0, 15.5]\n\
         [-3.4000000000000004, -2.25, -0.7666666666666668, 0.8, 2.4000000000000004, 4.0166666666666675, 5.642857142857143, 7.275, 8.911111111111111, 0.0, 0.0, 0.0, 0.0, 0.0]\n\
         [-1.1296296296296298, -1.1923076923076923, -1.0348837209302326, -3.1666666666666665, -1.7000000000000002, -1.5904977375565612, -1.5533333333333335, -1.5355871886120998, -1.5255754475703325, 0.0, 0.0, 0.0, 0.0, 0.0]\n\
         [-6.5, -3.5, -0.5, 2.5, 5.5, 8.5, 11.5, 14.5, 17.5, 0.0, 0.0, 0.0, 0.0, 0.0]\n\
         [-2.5, -1.0, 0.5, 2.0, 3.5, 5.0, 6.5, 8.0, 9.5, 9.5, 11.0, 12.5, 14.0, 15.5]\n\
         [1.0, 1.1, 1.2100000000000002, 1.3310000000000004, 1.4641000000000006, 1.6105100000000008, 1.771561000000001, 1.9487171000000014, 2.1435888100000016, 2.357947691000002, 0.09090909090909091, 0.08333333333333333, 0.07692307692307693, 0.07142857142857142]\n\
         [1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 2.357947691000002, 0.09090909090909091, 0.08333333333333333, 0.07692307692307693, 0.07142857142857142]\n\
         [0, 1, 4, 9, 16, 25, 36, 49, 64, 0, 0, 0, 0, 0]\n\
         [7, 7, 7, 7, 7, 7, 7, 7, 7, 81, 100, 121, 144, 169]\n\
         [1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 9.5, 11.0, 12.5, 14.0, 15.5]\n\
         [-6.5, -3.5, -0.5, 2.5, 5.5, 8.5, 11.5, 14.5, 17.5, 2.357947691000002, 0.09090909090909091, 0.08333333333333333, 0.07692307692307693, 0.07142857142857142]\n\
         [1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 0.0, 0.0, 0.0, 0.0, 0.0]\n\
         [1.2100000000000002, 2.4200000000000004, 3.630000000000001, 4.840000000000001, 6.050000000000001, 7.260000000000001, 8.47, 9.680000000000001, 10.890000000000002, 0.0, 0.0, 0.0, 0.0, 0.0]\n\
         10.890000000000002\n\
         21.780000000000005\n\
         [2.4200000000000004, 4.840000000000001, 7.260000000000002, 9.680000000000001, 12.100000000000001, 14.520000000000001, 16.94, 19.360000000000003, 21.780000000000005, 2.357947691000002, 0.09090909090909091, 0.08333333333333333, 0.07692307692307693, 0.07142857142857142]\n\
         [2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 19.0, 22.0, 25.0, 28.0, 31.0]\n\
         [0.0, 0.0, 0.0, 0.8, 2.4000000000000004, 4.0166666666666675, 5.642857142857143, 7.275, 8.911111111111111, 10.55, 12.190909090909093, 13.833333333333336, 0.0, 0.0]\n\
         [0.0, 0.0, 0.0, -3.1666666666666665, -1.7000000000000002, -1.5904977375565612, -1.5533333333333335, -1.5355871886120998, -1.5255754475703325, -1.5193236714975844, -1.5151400454201365, -1.5121951219512195, 0.0, 0.0]\n\
         [0.0, 0.0, 0.0, 2.5, 5.5, 8.5, 11.5, 14.5, 17.5, 20.5, 23.5, 26.5, 0.0, 0.0]\n\
         [-4.0, -2.5, -1.0, 2.0, 3.5, 5.0, 6.5, 8.0, 9.5, 11.0, 12.5, 14.0, 14.0, 15.5]\n\
         [1.0, 0.5, 0.3333333333333333, 0.25, 0.275, 0.30250000000000005, 0.3327500000000001, 0.36602500000000016, 0.4026275000000002, 0.44289025000000026, 0.48717927500000036, 0.5358972025000004, 0.5894869227500005, 0.07142857142857142]\n\
         [1.0, 0.5, 0.3333333333333333, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 0.5894869227500005, 0.07142857142857142]\n\
         [0, 0, 0, 9, 16, 25, 36, 49, 64, 81, 100, 121, 0, 0]\n\
         [0, 1, 4, 7, 7, 7, 7, 7, 7, 7, 7, 7, 144, 169]\n\
         [-4.0, -2.5, -1.0, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 1.1, 14.0, 15.5]\n\
         [1.0, 0.5, 0.3333333333333333, 2.5, 5.5, 8.5, 11.5, 14.5, 17.5, 20.5, 23.5, 26.5, 0.5894869227500005, 0.07142857142857142]\n\
         [0.0, 0.0, 0.0, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 1.2100000000000002, 0.0, 0.0]\n\
         [0.0, 0.0, 0.0, 1.2100000000000002, 2.4200000000000004, 3.630000000000001, 4.840000000000001, 6.050000000000001, 7.260000000000001, 8.47, 9.680000000000001, 10.890000000000002, 0.0, 0.0]\n\
         10.890000000000002\n\
         21.780000000000005\n\
         [1.0, 0.5, 0.3333333333333333, 2.4200000000000004, 4.840000000000001, 7.260000000000002, 9.680000000000001, 12.100000000000001, 14.520000000000001, 16.94, 19.360000000000003, 21.780000000000005, 0.5894869227500005, 0.07142857142857142]\n\
         outside\n\
         [-4.0, -2.5, -1.0, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 2.2, 28.0, 31.0]",
    );
}

/// Small recursive functions get a copy of themselves.
#[test]
fn recursive_functions_keep_their_results() {
    assert_prints(
        r#"
fn fib(n: i64): i64 { if (n < 2) { return n; } return fib(n - 1) + fib(n - 2); }
fn trib(n: i64, k: i64): i64 { if (n < 3) { return k; } return trib(n - 1, k + 1) + trib(n - 2, k * 2) - trib(n - 3, k ^ n); }
fn ack(m: i64, n: i64): i64 { if (m == 0) { return n + 1; } if (n == 0) { return ack(m - 1, 1); } return ack(m - 1, ack(m, n - 1)); }
fn depth(n: i64): i64 { if (n == 0) { return 0; } return 1 + depth(n - 1); }
fn gcd(a: i64, b: i64): i64 { if (b == 0) { return a; } return gcd(b, a % b); }
fn even(n: i64): bool { if (n == 0) { return true; } return odd(n - 1); }
fn odd(n: i64): bool { if (n == 0) { return false; } return even(n - 1); }
fn power(x: f64, n: i64): f64 { if (n == 0) { return 1.0; } let h = power(x, n / 2); if (n % 2 == 0) { return h * h; } return h * h * x; }
fn grow(n: i64): i64 { if (n == 0) { return 1; } return grow(n - 1) * 3; }
fn hanoi(n: i64, a: i64, b: i64, c: i64): i64 { if (n == 0) { return a * 100 + b * 10 + c; } return (hanoi(n - 1, a, c, b) * 7 + hanoi(n - 1, c, b, a)) % 1000003; }
fn fails(n: i64): i64 { if (n == 0) { throw "bottom"; } return fails(n - 1) + 1; }
fn text(n: i64): string { if (n == 0) { return "."; } return text(n - 1) + n; }
fn search(a: [i64], x: i64, lo: i64, hi: i64): i64 { if (lo >= hi) { return -1; } let m = (lo + hi) / 2; if (a[m] == x) { return m; } if (a[m] < x) { return search(a, x, m + 1, hi); } return search(a, x, lo, m); }
print(fib(20), trib(14, 1), ack(2, 6), depth(150), gcd(1071, 462), even(77), odd(77));
print(power(1.5, 13), hanoi(9, 1, 2, 3), text(12));
try { print(grow(39)); print(grow(40)); } catch (e) { print("overflow"); }
try { print(fails(9)); } catch (e) { print(e); }
for (i in 0..5) { print(fib(i), fib(i + 0 - 3)); }
fn mk(): [i64] { let a: [i64] = []; for (i in 0..50) { a.push(i * 3); } return a; }
print(search(mk(), 42, 0, 50), search(mk(), 43, 0, 50), search(mk(), 147, 0, 50), search(mk(), 0, 0, 50));
"#,
        "6765 -5029 15 150 21 false true\n\
         194.6195068359375 868345 .123456789101112\n\
         4052555153018976267\n\
         overflow\n\
         bottom\n\
         0 -3\n\
         1 -2\n\
         1 -1\n\
         2 0\n\
         3 1\n\
         14 -1 49 0",
    );
}

/// What a function returns is a float where it is used, too.
#[test]
fn float_results_stay_floats() {
    assert_prints(
        r#"
fn half(n: i64): f64 { return n * 0.5; }
fn short(n: i64): f32 { return n * 0.5; }
fn fails(n: i64): f64 { if (n > 5) { throw "big"; } return n * 0.5; }
fn square(n: i64): f64 { let h = half(n); if (n == 2) { return 0.0; } return h * h; }
fn squares(n: i64): f64 { let h = short(n); return h * h; }
fn show(n: i64) { let h = half(n); if (n == 2) { return; } print(h * h, h + h, h - h, h < h, h); }
let g = half(3);
fn shared() { print(g * g, g); }
print(square(3), squares(3), half(3) * half(5), short(3) * short(5), half(3) / half(5));
show(3); shared();
g = half(5) + 1;
shared();
print(g * g, -g, [g, g], "x" + g, half(4) == half(4), half(4) as i64);
let s = 0.0; for (i in 0..4) { s += half(i) * half(i); }
print(s);
try { let h = fails(3); print(h * h); let k = fails(9); print(k * k); } catch (e) { print(e); }
"#,
        "2.25 2.25 3.75 3.75 0.6\n\
         2.25 3.0 0.0 false 1.5\n\
         2.25 1.5\n\
         12.25 3.5\n\
         12.25 -3.5 [3.5, 3.5] x3.5 true 2\n\
         3.5\n\
         2.25\n\
         big",
    );
}

/// A container inside another value is changed where it is, and nobody who
/// holds a copy sees the change.
#[test]
fn containers_change_inside_other_values() {
    assert_prints(
        r#"
let d = { a: { b: { c: [] } } };
d.a.b.c.push(1); d["a"]["b"]["c"].push(2);
let k = "b";
d.a[k].c.push(3); d.a[k]["z"] = 4;
print(d.a.b.c, d.a.b.z);

let e = { a: [1] }; let copy = e.a; e.a.push(2); print(e.a, copy);
let g = [[1], [2]];
for (i in 0..2) { let row = g[i]; g[i].push(9); print(row, g[i]); }
let t = [{ n: [] }, { n: [] }];
for (x in t) { x.n.push(1); }
t[0].n.push(2);
print(t[0].n, t[1].n);

let a = [[1, 2], [3]]; let i = 1;
a[i].push(a[0].pop()); print(a);
try { a[7].push(1); } catch (e) { print("index"); }
let text = { a: "text" };
try { text.a["k"] = 1; print("no"); } catch (e) { print("caught"); }
let self = { a: {} }; self.a["self"] = self.a; self.a["n"] = 1;
print(self.a.n, "n" in self.a["self"]);

class Tree {
    kids; name;
    constructor(n) { this.name = n; this.kids = []; }
    fn push(k) { this.kids.push(k); return this; }
}
let r = new Tree("r");
r.push(new Tree("a")).push(new Tree("b"));
r.kids[0].push(new Tree("c"));
r.kids[0].kids[0].name += "!";
let kids = r.kids;
kids[0].name += "?";
r.kids.push(5);
print(r.kids[0].kids[0].name, r.kids[1].kids.length, r.kids[0].name, kids.length);

struct P { xs: [i64], t: string }
let p = P { xs: [1], t: "a" };
p.xs.push(5); p.xs[0] = 3; p.t += "b"; p.t = p.t + 1;
print(p.xs); print(p.t);
"#,
        "[1, 2, 3] 4\n[1, 2] [1]\n[1] [1, 9]\n[2] [2, 9]\n[2] []\n[[1], [3, 2]]\nindex\ncaught\n\
         1 false\nc! 0 a? 2\n[3, 5]\nab1",
    );
}

/// `place += text` where the place is a field or an entry.
#[test]
fn texts_grow_inside_other_values() {
    assert_prints(
        r#"
class C { s; n; constructor() { this.s = "a"; this.n = 1; } }
let c = new C();
c.s += "b"; c.s = c.s + 5; c.s += c.s; c.n += 2; c.n = c.n + c.n;
let before = c.s;
c.s += "z";
print(c.s, c.n, before);
let d = {};
d["s"] = "q"; d["n"] = 1; d["f"] = 1.5;
let k = "s";
d[k] += "r"; d["s"] += d[k]; d["n"] += 4; d["f"] += 1;
print(d["s"], d["n"], d["f"]);
let l = ["a", "b"]; l[0] += "c"; l[1] = l[1] + l[0]; print(l);
"#,
        "ab5ab5z 6 ab5ab5\nqrqr 5 2.5\n[\"ac\", \"bac\"]",
    );
}

/// With a copy for every change this would take hours. Only for executables:
/// the interpreter has no `Map.set`, and the JITs do copy.
#[test]
fn containers_inside_other_values_grow_in_place() {
    let source = r#"
class S {
    items; d; s;
    constructor() { this.items = []; this.d = {}; this.s = ""; }
    fn push(x) { this.items.push(x); }
    fn put(k, v) { this.d[k] = v; }
}
fn main() {
    let o = { a: [], t: "" };
    let e = {}; e["a"] = []; e["m"] = {}; e["t"] = "";
    let s = new S();
    let m = new Map();
    for (i in 0..100000) {
        o.a.push(i); o.t += "ab";
        e["a"].push(i); e["m"]["k" + i] = i; e["t"] += "ab";
        s.push(i); s.put("k" + i, i); s.s += "ab";
        m.set(i, i);
    }
    print(o.a.length, o.t.length, e["a"].length, e["m"]["k99999"], e["t"].length);
    print(s.items.length, s.d["k99999"], s.s.length, m.get(99999), m.has(5), m.has(-1));
}
main();
"#;
    let expected = "100000 200000 100000 99999 200000\n100000 99999 200000 99999 true false";
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, source).unwrap();
    for opt in ["-O0", "-O2"] {
        let output = build_and_run(&program, dir.path(), opt);
        assert_eq!(text(&output.stdout).trim(), expected, "{opt}");
    }
}

/// An array declared with integers does not take anything else.
#[test]
fn declared_integer_arrays_refuse_other_elements() {
    for declared in [
        "class S { a: [i64]; constructor() { this.a = [1]; } } let s = new S();",
        "struct S { a: [i64] } let s = S { a: [1] };",
    ] {
        let source = format!(
            "fn id(x) {{ return x; }} {declared} print(s.a[0]); s.a = id([\"x\", \"y\"]); let n: i64 = s.a[0]; print(n + 1);"
        );
        for (engine, output) in on_every_engine(&source) {
            assert!(!output.status.success(), "{engine} accepted {declared}");
        }
    }
}

/// Fields that only hold integers or booleans have no box around them.
#[test]
fn plain_fields_keep_their_meaning() {
    assert_prints(
        r#"
class C {
    n: i64; b: bool;
    constructor() { this.n = 0; this.b = true; }
    fn inc() { this.n += 1; this.b = !this.b; }
}
let c = new C();
for (i in 0..5) { c.inc(); }
print(c.n, c.b, c.n / 2, c.n % 2, c.n == 5, -c.n, "n" + c.n, "b" + c.b, [c.n, c.b]);
class D { b: bool; constructor() { this.b = false; } }
struct S { b: bool, n: i64 }
let d = new D(); let s = S { b: false, n: 1 };
let all = [d, s];
// An object in an array or printed is in another place.
for (x in all) { if (x.b) { print("yes"); } else { print("no"); } }
if (d.b) { print("yes"); } else { print("no"); }
if (s.b) { print("yes"); } else { print("no"); }
class Late { n: i64; constructor() { print(this.n); this.n = 4; } }
class Never { n: i64; m: i64; constructor() { this.n = 4; } }
print(new Late().n);
let e = new Never(); print(e.n, e.m); e.m = 5; print(e.m + 1);
class Any { let n = 0; let b = false; fn set(v) { this.n = v; } }
let a = new Any(); a.set("text"); print(a.n, a.b); a.set(null); print(a.n);
class Base { let n = 1; }
class Sub extends Base { let m = 2; constructor() { this.m = 3; } fn sum() { return this.n + this.m; } }
let t = new Sub(); t.n = 10; print(t.sum(), t.n > 5);
class P {
    let up = true; let f = 1.5; let n = 2;
    fn t() { this.up = !this.up; if (this.up) { this.f *= 2; } else { this.n <<= 1; } return this.f * this.n; }
}
let p = new P(); for (i in 0..3) { print(p.t()); }
"#,
        "5 false 2 1 true -5 n5 bfalse [5, false]\nno\nno\nno\nno\nnull\n4\n4 null\n6\n\
         text false\nnull\n13 true\n6.0\n12.0\n24.0",
    );
    // `--njit` goes on with a big integer.
    assert_prints_except(
        "--njit",
        r#"
class C { let n = 0; fn add(d: i64) { this.n = this.n + d; } }
let c = new C();
c.add(9223372036854775807);
try { c.add(1); print("no"); } catch (e) { print("overflow"); }
print(c.n);
"#,
        "overflow\n9223372036854775807",
    );
}

/// Arrays that never leave their function become one variable for each element.
#[test]
fn small_local_arrays_keep_their_meaning() {
    assert_prints(
        r#"
fn first(i: i64) {
    let a: [i64] = [1, 2, 3, i];
    a[1] = a[0] + i; a[0] += 5;
    print(a[0] + a[3], a[1], a.length);
}
first(4); first(9);
fn floats(x: f64) {
    let v = [1.0, x, x * 0.5];
    v[0] = v[1] * v[2];
    print(v[0], v[1], v[2], v.length);
    if (x > 1.0) { let v = [2, 3]; print(v[0] * v[1]); }
}
floats(3.0);
fn outside(i: i64) {
    let a = [1, i];
    try { print(a[2]); } catch (e) { print("caught"); }
    print(a[-1]);
}
outside(2);
fn shared(i: i64) {
    let a = [1, i]; let b = a; b[0] = 9; print(b);
    let c = [i, i]; let g = fn() { return c[0]; }; print(g());
    let d = [5, i]; d[1] = "x"; print(d[1]); d[0] = 2.5; print(d[0], d);
    let e = [1, 2]; e.push(3); print(e.length);
    let f = [1, 2]; f = [3, 4]; f[0]++; print(f[0]);
    let k = 1; let h = [i, 5]; print(h[k]);
}
shared(2);
fn loops(i: i64) {
    for (k in 0..3) { let a = [k, i]; a[0] += k; print(a[0], a[1]); }
    let u: [u8] = [250, 5]; u[0] += 5; print(u[0]);
    let t: [f64] = [1.0, 2.5]; print(t[0] / 4);
}
loops(2);
class C {
    let n = 1;
    fn go(x: i64): i64 { let a = [x, x * 2, 7]; this.n += a[1]; return a[0] + a[2]; }
}
let c = new C(); print(c.go(5), c.n);
"#,
        "10 5 4\n15 10 4\n4.5 3.0 1.5 3\n6\ncaught\n2\n[9, 2]\n2\nx\n2.5 [2.5, \"x\"]\n3\n4\n5\n\
         0 2\n2 2\n4 2\n255\n0.25\n12 11",
    );
}

/// An array of variables and literals has elements that one can calculate with.
#[test]
fn elements_of_mixed_number_types_are_numbers() {
    assert_prints(
        r#"
fn f(x: i64, k: i64) {
    let a = [x, 7, 3];
    print(a[0] + a[1], a[k] * a[2] - a[0], a[k] < a[0], -a[1]);
    print(a[0] / a[2], a[0] % a[2], a[1] / a[2]);
}
f(10, 1);
"#,
        "17 11 true -7\n3 1 2",
    );
}

/// New arrays of numbers have typed storage at once. That must not show.
#[test]
fn new_arrays_have_the_elements_of_their_literal() {
    assert_prints(
        r#"
fn half(i: i64): f64 { return i / 2.0; }
fn f(i: i64) {
    let a = [i, 2, 3]; a.push("x"); print(a);
    let b = [1.5, 2.5]; print(b, typeof(b[0])); b.push(0.1); print(b);
    let c = [0.1, 2.5]; print(c); let d = [2.0, 3.0]; print(d, d[0]);
    let e = [true, i > 5]; print(e, e[1]);
    let w: [f64] = [0.5, half(i), half(3)]; w[0] += 0.1; print(w);
    let u: [i64] = [i, 2, i * 2]; u.push(9); print(u, u[3]);
    let o = {k: [i, 2]}; o.k.push(3); print(o);
    let s = Some([i, 2]); print(s); print([i, 2] == [2, 2], [i, 2] + [3, 4]);
    for (q in [i, 7]) { print(q); }
    for (q in [0.5, 1.5]) { print(q); }
    let z: [f64] = [0.0, -0.0, 1.5]; print(z);
    let big = [9007199254740993, 1]; print(big[0]);
    let m = [[1, 2], [i, 4]]; m[1][0] += 5; print(m, m[1]);
}
f(2);
"#,
        "[2, 2, 3, \"x\"]\n[1.5, 2.5] f64\n[1.5, 2.5, 0.1]\n[0.1, 2.5]\n[2.0, 3.0] 2.0\n[true, false] false\n\
         [0.6, 1.0, 1.5]\n[2, 2, 4, 9] 9\n{k: [2, 2, 3]}\n{tag: \"Some\", value: [2, 2], __enum: \"Option\"}\n\
         true [2, 2, 3, 4]\n2\n7\n0.5\n1.5\n[0.0, -0.0, 1.5]\n9007199254740993\n[[1, 2], [7, 4]] [7, 4]",
    );
}

/// A `throw` to a `catch` of the same function leaves the scopes in between.
#[test]
fn a_throw_in_a_try_block_cleans_up_what_it_leaves() {
    assert_prints(
        r#"
class D {
    n: i64;
    constructor(n: i64) { this.n = n; }
    fn drop() { print("drop", this.n); }
}
fn objects() {
    try { let a = new D(1); let b = new D(2); throw "t"; } catch (e) { print("caught", e); }
}
fn defers() {
    for (i in 0..3) {
        try {
            defer { print("defer", i); }
            if (i == 1) { throw "x" + i; }
            print("body", i);
        } catch (e) { print("caught", e); }
    }
}
fn nested() {
    try {
        try { throw "a"; } catch (e) { print("in", e); throw e + "b"; }
    } catch (e) { print("out", e); }
}
fn loops() {
    try {
        for (w in ["ab", "cd", "ef"]) { if (w == "cd") { throw w; } print(w); }
    } catch (e) { print("got", e); }
}
objects(); defers(); nested(); loops();
"#,
        "drop 2\ndrop 1\ncaught t\nbody 0\ndefer 0\ndefer 1\ncaught x1\nbody 2\ndefer 2\n\
         in a\nout ab\nab\ngot cd",
    );
}

/// A `defer` that runs because of an exception may handle others.
#[test]
fn a_defer_may_handle_exceptions_of_its_own() {
    assert_prints(
        r#"
fn far(x) { throw x; }
fn safe() { try { far("inside"); } catch (e) { print("safe", e); } }
fn same() {
    try {
        defer { try { throw "inner"; } catch (e) { print(e); } }
        throw "outer";
    } catch (e) { print(e); }
}
fn called() {
    try {
        defer { try { far("near"); print("no"); } catch (e) { print(e); } }
        far("far");
    } catch (e) { print(e); }
}
fn deeper() { defer { safe(); print("cleaned"); } far("deep"); }
fn twice() {
    defer {
        try {
            try { far("a"); } catch (e) { throw e + "b"; }
        } catch (e) { print(e); }
        safe();
    }
    far("c");
}
same(); called();
for (i in 0..2) { try { deeper(); } catch (e) { print("got", e); } }
try { twice(); } catch (e) { print("got", e); }
"#,
        "inner\nouter\nnear\nfar\nsafe inside\ncleaned\ngot deep\nsafe inside\ncleaned\ngot deep\n\
         ab\nsafe inside\ngot c",
    );
}

/// This sent the compiler into an endless recursion. The interpreter reports
/// such an error and goes on, as `docs/FEATURES.md` describes.
#[test]
fn a_defer_that_throws_does_not_start_again() {
    assert_prints_except(
        "--backend=interpreter",
        r#"
fn plain() { defer { throw "from defer"; } print("body"); }
fn guarded() {
    try {
        defer { print("first"); }
        defer { throw "second"; }
        print("body");
    } catch (e) { print("got", e); }
}
try { plain(); } catch (e) { print("got", e); }
guarded();
"#,
        "body\ngot from defer\nbody\nfirst\ngot second",
    );
}

#[test]
fn exceptions_keep_the_type_of_their_value() {
    assert_prints(
        r#"
fn typed(x: f64, b: bool, c: char, n: i32) {
    try { throw x; } catch (e) { print(e); }
    try { throw b; } catch (e) { print(e); }
    try { throw c; } catch (e) { print(e); }
    try { throw n; } catch (e) { print(e); }
}
fn pass(x) { throw x; }
typed(2.5, true, 'c', 9);
for (v in [1.5, "s", null, [1], true, 'x']) { try { pass(v); } catch (e) { print(e); } }
"#,
        "2.5\ntrue\nc\n9\n1.5\ns\nnull\n[1]\ntrue\nx",
    );
}

/// Each call remembers the class it saw. Other classes and other values at the
/// same place must still get their own method.
#[test]
fn calls_find_the_method_of_each_class() {
    assert_prints(
        r#"
class A {
    n = 0;
    fn f() { return "A"; }
    fn inc() { this.n += 1; return this.n; }
    fn push(x) { return "mine " + x; }
}
class B extends A { fn f() { return "B"; } fn inc() { this.n += 10; return this.n; } }
class C extends B { }
class G { fn g() { return 2; } }
fn main() {
    let xs = [new A(), new B(), new C(), new B(), new A()];
    for (i in 0..10) { print(xs[i % 5].f()); xs[i % 5].inc(); }
    print(xs[0].n, xs[1].n, xs[2].n);
    let ys = [new A(), [1]];
    for (i in 0..2) { let r = ys[i].push(5); }
    print(ys[1], ys[0].push(2));
    let zs = [new A(), new G()];
    for (i in 0..2) { try { print(zs[i].f()); } catch (e) { print("no method"); } }
}
main();
"#,
        "A\nB\nB\nB\nA\nA\nB\nB\nB\nA\n2 20 20\n[1, 5] mine 2\nA\nno method",
    );
}

/// Operations on strings and dictionaries that read without a copy.
#[test]
fn text_and_dictionaries_read_the_same_in_place() {
    assert_prints(
        r#"
fn main() {
    let d = {"a": 1, "longer key": "text"};
    d["a"] = d["a"] + 1;
    for (k in ["a", "longer key"]) { print(d[k]); }
    let s = "hello world";
    print(s.includes("wor"), s.includes("x"), s.substring(1, 4), s.indexOf("o"));
    print("a,b,cde".split(","), "\u{e9}t\u{e9}".length, "abcdefgh".length, "".length);
    let words = ["ab", "\u{e9}", "", "something long"];
    let n = 0;
    for (w in words) { n += w.length; }
    print(n, words);
}
main();
"#,
        "2\ntext\ntrue false ell 4\n[\"a\", \"b\", \"cde\"] 3 8 0\n17 [\"ab\", \"\u{e9}\", \"\", \"something long\"]",
    );
}

/// The length of a text or container is a count, but a class, struct or object
/// may have a field of the same name.
#[test]
fn a_field_may_have_the_name_of_a_count() {
    assert_prints(
        r#"
class List {
    constructor() { this.length = 0; this.head = null; }
    add(v) { this.head = [v, this.head]; this.length = this.length + 1; return this.length; }
}
class Box { capacity: i64; len: f64; constructor(c: i64) { this.capacity = c; this.len = 1.5; } }
struct Side { length: i64, width: i64 }
fn count(x) { return x.length; }
fn main() {
    let list = new List();
    print(list.length, list.add(1), list.add(2), list.length);
    let b = new Box(40);
    print(b.capacity, b.len + 1.0);
    let s = Side { length: 9, width: 2 };
    print(s.length * s.width);
    let o = {length: "x", a: 1};
    print(o.length, o["length"]);
    print(count(list), count([1, 2, 3]), count("h\u00e9y"), count({length: 2.5}));
    print(count({a: 1}), count(5));
    let c = 0;
    for (i in 0..list.length) { c += i + 1; }
    print(c);
}
main();
"#,
        "0 1 2 2\n40 2.5\n18\nx x\n2 3 3 2.5\nnull null\n3",
    );
}

/// The bound of a range and the operand of `as` may have no static type. Its
/// word is then no number until it was looked at.
#[test]
fn values_without_a_type_become_whole_numbers() {
    assert_prints(
        r#"
fn total(n) { let c = 0; for (i in 0..n) { c += i; } return c; }
fn between(a, b) { let r = []; for (i in a..b) { r.push(i); } return r; }
fn convert(n) { return [n as i64, n as u16, n as i8]; }
fn half(n) { let x = n as f64; let y = n as f32; return x + y; }
fn attempt(n) { try { return total(n); } catch (e) { return e; } }
fn main() {
    print(total(5), total(2.5), total(0), total(-3));
    print(between(3, 1), between(1.9, 4.9), between(-1.9, 1));
    print(attempt("abc"));
    print(attempt(null));
    print(attempt(true));
    print(convert(2.9), convert(-2.9), convert(7), convert(true));
    print(half(2), half(0.5));
    let big = 9000000000000000000;
    print(convert(big)[0], convert(4611686018427387904)[0], convert(-4611686018427387905)[0]);
}
main();
"#,
        "10 1 0 0\n[] [1, 2, 3] [-1, 0]\nExpected number, got: \"abc\"\n\
         Expected number, got: null\nExpected number, got: true\n\
         [2, 2, 2] [-2, 0, -2] [7, 7, 7] [1, 1, 1]\n4.0 1.0\n\
         9000000000000000000 4611686018427387904 -4611686018427387905",
    );
}

/// Integers of no declared type stay exact above 2^53, and an operand that is
/// no number is an error that can be caught.
#[test]
fn arithmetic_without_types_is_exact_or_an_error() {
    assert_prints(
        r#"
fn add(a, b) { try { return a + b; } catch (e) { return "error"; } }
fn sub(a, b) { try { return a - b; } catch (e) { return "error"; } }
fn mul(a, b) { try { return a * b; } catch (e) { return "error"; } }
fn all(a, b) { print(add(a, b), sub(a, b), mul(a, b)); }
fn sum(a) { let t = a[0]; let i = 1; while (i < a.length) { t = t + a[i]; i += 1; } return t; }
fn main() {
    all(3, 4); all(-5, 2.5); all("a", "b"); all("a", 1); all(null, 1); all(true, 1);
    let r = 3037000499;
    print(r * r, mul(r, r), mul(94906267, 94906267));
    print(add(4611686018427387903, 1), add(4611686018427387904, -1), add(-4611686018427387904, -1));
    let s = 1;
    for (i in 1..21) { s *= i; }
    let t = 0;
    for (i in 0..5) { t += 4503599627370497; }
    print(s, t);
    print(sum([1, 2, 3]), sum(["long text one ", "long text two"]), sum([1.5, 2]));
}
main();
"#,
        "7 -1 12\n-2.5 -7.5 -12.5\nab error error\na1 error error\nerror error error\n\
         error error error\n9223372030926249001 9223372030926249001 9007199515875289\n\
         4611686018427387904 4611686018427387903 -4611686018427387905\n\
         2432902008176640000 22517998136852485\n6 long text one long text two 3.5",
    );
}

/// Texts made of several parts, also when the variable they are added to is one
/// of them or a part throws.
#[test]
fn texts_are_joined_from_all_their_parts() {
    assert_prints(
        r#"
let g = "g";
fn add(n) { g = g + n + "|" + n; }
fn bad(n) { if (n > 2) { throw "too large"; } return "n" + n; }
fn join(a, b) { return "p" + a + b; }
fn sum(a, b) { return a + b; }
fn main() {
    let i = 7; let f = 2.5; let t = "abc";
    print(`x${i}:${f}:${t}${true}${null}!`);
    let u = "a" + i + t + f;
    print(u, u.length, 1 + 2 + "z" + 1 + 2);
    let s = "start ";
    for (k in 0..3) { s = s + k + "," + s.length + ";"; }
    print(s);
    let q = "ab";
    for (k in 0..2) { q = q + q + "x"; }
    print(q);
    let c = "a";
    for (k in 0..5) { try { c = c + "<" + bad(k) + ">"; } catch (e) { c = c + "!"; } }
    print(c);
    add(1); add("two"); add(2.5);
    print(g);
    print(join("longer text here", [1, 2]), join({a: 1}, -9223372036854775807));
    print(sum("t", [1]), sum([1], "t"), sum([1], [2]));
}
main();
"#,
        "x7:2.5:abctruenull!\na7abc2.5 8 3z12\nstart 0,6;1,10;2,15;\nababxababxx\n\
         a<n0><n1><n2>!!\ng1|1two|two2.5|2.5\n\
         plonger text here[1, 2] p{a: 1}-9223372036854775807\nt[1] [1]t [1, 2]",
    );
}

/// Reads and writes of dictionaries, by literal and computed keys, and `??`
/// for a missing one.
#[test]
fn dictionaries_are_read_and_written_by_key() {
    assert_prints(
        r#"
let counts = {"n": 0};
fn bump(k) { counts[k] = (counts[k] ?? 0) + 1; }
fn put(d, k) { d[k] = 5; return d[k]; }
fn or_seven(k) { let n: i64 = k ?? 7; return n * 2; }
fn main() {
    let d = {"a": 1};
    d["a"] = d["a"] + 1; d["b"] = 2.5; d["c"] = "text that is long"; d["b"] = "x";
    let k = "a";
    d[k] = 9; d["k" + 1] = 4;
    print(d, d["a"], d["zz"], d["k1"], d[k]);
    let many = {};
    for (i in 0..40) { many["k" + (i % 20)] = i; }
    let s = 0;
    for (i in 0..20) { s += many["k" + i]; }
    print(s);
    bump("n"); bump("n"); bump("m");
    print(counts, or_seven(2), or_seven(null));
    print(put({"q": 1}, "q"), put({"q": 1}, "a long key name"));
    let nested = {"a": {"b": 1}};
    nested["a"]["b"] = 7; nested["a"]["c"] = [1]; nested["a"]["c"].push(2);
    print(nested, nested["a"]["c"][1]);
    print([3, 1, 2].map(fn(x) { return x * 2; }), [0.5, "s", null, true].map(fn(x) { return x; }));
    try { [1, 2].map(fn(x) { throw "no"; }); } catch (e) { print("caught", e); }
}
main();
"#,
        "{a: 9, b: \"x\", c: \"text that is long\", k1: 4} 9 null 4 9\n590\n\
         {n: 2, m: 1} 4 14\n5 5\n{a: {b: 7, c: [1, 2]}} 2\n\
         [6, 2, 4] [0.5, \"s\", null, true]\ncaught no",
    );
}

/// The length of short and long texts, with and without other characters than
/// ASCII, and the methods that look for a text in another.
#[test]
fn texts_are_measured_and_searched() {
    assert_prints(
        r#"
fn find(s, p) {
    print(s.includes(p), s.startsWith(p), s.endsWith(p), s.indexOf(p), s.lastIndexOf(p));
}
fn main() {
    for (w in ["", "a", "é", "日本", "abcde", "abcdef", "né"]) { print(w.length); }
    find("hello world", "o"); find("hello world", "longer than the text");
    find("abc", ""); find("", ""); find("né日", "日"); find("hello world", "world");
}
main();
"#,
        "0\n1\n1\n2\n5\n6\n2\ntrue false false 4 7\nfalse false false -1 -1\n\
         true true true 0 3\ntrue true true 0 0\ntrue false true 3 3\ntrue false true 6 6",
    );
}

/// A method that a value does not have is an error at the call, whatever the
/// value turns out to be. The function must not go on.
#[test]
fn a_missing_method_of_an_untyped_value_is_an_error() {
    assert_prints(
        r#"
fn push(a) { a.push(1); print("went on"); return a; }
fn pushed(a) { return a.push(1); }
fn get(a) { return a.get("a"); }
fn has(a) { return a.has("a"); }
fn pop(a) { return a.pop(); }
fn tried(f, v) { try { print(f(v)); } catch (e) { print("error"); } }
fn main() {
    tried(push, "text"); tried(push, 3); tried(push, null); tried(push, 2.5);
    tried(push, {"a": 1}); tried(push, [1]);
    tried(pushed, "text"); tried(pushed, [1]);
    tried(get, "text"); tried(get, 3); tried(get, {"a": 1});
    tried(has, 3); tried(has, {"a": 1}); tried(has, {"b": 1});
    tried(pop, 4198400); tried(pop, [1, "a longer text"]);
}
main();
"#,
        "error\nerror\nerror\nerror\nerror\nwent on\n[1, 1]\nerror\n[1, 1]\n\
         error\nerror\n1\nerror\ntrue\nfalse\nerror\na longer text",
    );
}

/// `super(..)` may be called where no class above has a constructor: its
/// arguments are still evaluated, and what is above counts as made.
#[test]
fn super_without_a_constructor_above() {
    assert_prints(
        r#"
fn f(v) { print("argument"); return v; }
class A { x = 3; hi(): i64 { return this.x; } fn drop() { print("drop A"); } }
class M extends A { y = 2; }
class B extends M {
    constructor(s) { super(f(s)); this.s = s; if (s == 2) { throw "no"; } }
    sum(): i64 { return this.hi() + this.y + this.s; }
    fn drop() { print("drop B"); }
}
fn main() {
    let b = new B(4);
    print(b.sum());
    try { let c = new B(2); } catch (e) { print(e); }
}
main();
"#,
        "argument\n9\nargument\ndrop A\nno\ndrop B\ndrop A",
    );
}

/// Parts of texts by character, with and without other characters than ASCII.
#[test]
fn parts_of_texts_are_counted_in_characters() {
    assert_prints(
        r#"
fn main() {
    let s = "the quick brown fox"; let u = "naïve café 日本語";
    print(s.substring(4, 9), u.substring(2, 5), u.substring(11), s.substring(5, 2) == "");
    print(s.slice(-3), u.slice(-3, 13), s.slice(17, 900), u.charAt(2), u.charAt(12));
    print("[" + " ä b ".trim() + "]", "[" + " x ".trimStart() + "]", "[" + "é  ".trimEnd() + "]");
}
main();
"#,
        "quick ïve 日本語 true\nfox 日本 ox ï 本\n[ä b] [x ] [é]",
    );
}

/// A class of errors can be extended, and `catch` gets the value that was thrown.
#[test]
fn classes_can_extend_error() {
    assert_prints(
        r#"
class E1 extends Error { code: int; constructor(m: string, c: int) { super(m); this.code = c; } }
class E2 extends E1 { constructor(m) { super(m + "!", 9); this.name = "E2"; } show() { return this.name + ": " + this.message; } }
class P { x: int; constructor(x: int) { this.x = x; } }
fn f(n: int) { if (n > 1) { throw new E1("bad", n); } print("ok", n); }
fn main() {
    try { f(1); f(7); } catch (e) { print(e, e.message, e.code, e.name, typeof(e)); }
    let e = new E2("x");
    print(e.show(), e.code, e instanceof E2, e instanceof E1, e instanceof Error, e instanceof P);
    print("got " + e, str(e), [e], e == "x!");
    try { throw new P(3); } catch (p) { print(p, p.x, typeof(p), [p], p instanceof Error); }
    try { throw 5; } catch (n) { print(n + 1); }
    try { try { throw new E2("in"); } catch (e) { throw e; } } catch (e) { print(e instanceof E2, e.message); }
}
main();
"#,
        "ok 1\nbad bad 7 Error E1\nE2: x! 9 true true true false\ngot x! x! [x!] false\n\
         <P instance> 3 P [<P instance>] false\n6\ntrue in!",
    );
}

/// `Error(..)`, `error(..)` and `new Error(..)` make errors of built-in classes.
#[test]
fn errors_have_built_in_classes() {
    assert_prints(
        r#"
fn main() {
    try { throw Error("base"); } catch (e) { print(e, e.message, e.name, typeof(e), e instanceof Error); }
    let a = error("low"); let b = new Error("new"); let c = new TypeError("type");
    print(a, a instanceof UserError, b, b instanceof UserError, typeof(b), c, c instanceof Error, typeof(c));
    print(new Error().message);
    let l = [1]; try { print(l[3]); } catch (e) { print(e); }
}
main();
"#,
        "base base Error UserError true\nlow true new false Error type true TypeError\nError\n\
         index out of bounds",
    );
    assert_fails(
        r#"class E1 extends Error { constructor(m: string) { super(m); } } print("a"); throw new E1("gone");"#,
        "a",
        "gone",
    );
}

/// A program may still have an `Error` of its own.
#[test]
fn a_program_can_define_error_itself() {
    assert_prints(
        r#"
class Error { text; constructor(t) { this.text = t; } }
class E1 extends Error { constructor(t) { super(t + "?"); } }
fn main() { try { throw new E1("own"); } catch (e) { print(e.text, e instanceof Error); } }
main();
"#,
        "own? true",
    );
}

/// An assertion that fails is an exception, inside of `try` and outside.
#[test]
fn failed_assertions_can_be_caught() {
    assert_prints(
        r#"
fn half(n: int): int { assert(n > 1, "too small"); return n / 2; }
fn main() {
    try { print(half(8)); print(half(1)); print("not here"); } catch (e) { print(e); }
    try { assert(false); } catch (e) { print(e); }
    try { assert_eq(1, 2); } catch (e) { print(e); }
    try { assert_ne("a", "a"); } catch (e) { print(e); }
    assert(true); assert_eq("a", "a"); assert_ne(1, 2);
}
main();
"#,
        "4\nTest failed: too small\nTest failed: Assertion failed: condition is false\n\
         Test failed: Assertion failed: left != right\n  left: 1\n right: 2\n\
         Test failed: Assertion failed: left == right (expected not equal)\n  both values: \"a\"",
    );
    assert_fails(
        r#"print("a"); assert(1 > 2, "stop"); print("b");"#,
        "a",
        "stop",
    );
}

/// Classes are not functions. No engine makes something up instead.
/// Every engine refuses `source` with an error that contains `message`.
fn assert_refused(source: &str, message: &str) {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, source).unwrap();
    let engines: [&[&str]; 4] = [
        &["run", "--backend=interpreter"],
        &["run", "--njit"],
        &["run", "--adesh-njit"],
        &["build", "-O2"],
    ];
    for engine in engines {
        let output = adesh().args(engine).arg(&program).output().unwrap();
        assert!(!output.status.success(), "{engine:?}");
        let shown = text(&output.stdout) + &text(&output.stderr);
        assert!(shown.contains(message), "{engine:?}: {shown}");
    }
}

#[test]
fn a_class_cannot_be_called() {
    assert_refused(
        "class M { m; constructor(m) { this.m = m; } } let a = M(1); print(a.m);",
        "cannot call class 'M' as a function",
    );
}

/// A branch may have moved the value, or not: it is gone after both.
#[test]
fn a_value_that_one_branch_moves_is_gone_after_it() {
    for branches in [
        "if (c == 1) { let a: string = s; print(a); }",
        "if (c == 1) { let a: string = s; print(a); } else { print(1); }",
        "if (c == 1) { print(1); } else { let a: string = s; print(a); }",
    ] {
        let source = format!("fn f(c: int, s: string) {{ {branches} print(s); }} f(1, \"p\");");
        assert_refused(&source, "use of moved value `s`");
    }
}

/// A text that one function passes on to an untyped parameter stays a text.
#[test]
fn texts_are_passed_on_to_untyped_parameters() {
    assert_prints(
        r#"fn g(x) { print(x, x + "!"); } fn f(m: string) { g(m); } f("abc"); f("");"#,
        "abc abc!\n !",
    );
}

/// What is thrown belongs to the `catch`, together with a variable that still
/// holds it: its destructor runs once, after the last use.
#[test]
fn replacement_releases_previous_instance_after_construction() {
    assert_prints(
        r#"class D { n; constructor(n) { this.n = n; } fn drop() { print("drop", this.n); } }
        fn g() { let x = new D(1); x = new D(2); print("after", x.n); }
        g();"#,
        "drop 1\nafter 2\ndrop 2",
    );
    assert_prints(
        r#"class D { n; constructor(n) { this.n = n; } fn drop() { print("drop", this.n); } }
        fn g() { let x = new D(1); let a = [x]; x = new D(2); print("kept", a[0].n, x.n); }
        g();"#,
        "kept 1 2\ndrop 1\ndrop 2",
    );
    assert_prints(
        r#"class D { n; constructor(n) { if (n == 2) { throw "no"; } this.n = n; } fn drop() { print("drop", this.n); } }
        fn g() { let x = new D(1); try { x = new D(2); } catch(e) { print("kept", x.n); } }
        g();"#,
        "kept 1\ndrop 1",
    );
}

#[test]
fn moved_exception_is_released_by_its_last_binding() {
    assert_prints(
        r#"class D { n; constructor(n) { this.n = n; } fn drop() { print("drop", this.n); } }
        fn g() { try { throw new D(4); } catch (e) { let x = e; print(x.n); } print("end"); }
        g();"#,
        "4\ndrop 4\nend",
    );
}

#[test]
fn a_thrown_instance_is_destroyed_once() {
    let class =
        r#"class D { n; constructor(n) { this.n = n; } fn drop() { print("drop", this.n); } }"#;
    let cases = [
        (
            r#"fn make(): D { return new D(1); }
            fn g() { try { throw make(); } catch(e) { print("in",e.n); } print("end"); } g();"#,
            "in 1\ndrop 1\nend",
        ),
        (
            r#"fn g() { let a = [new D(2)]; try { throw a[0]; } catch(e) { print("in",e.n); } print("end",a[0].n); } g();"#,
            "in 2\nend 2\ndrop 2",
        ),
        // A variable of a function that ends.
        (
            r#"fn f() { let a = new D(1); let d = new D(2); throw d; }
            fn g() { try { f(); } catch (e) { print("in", e.n); } print("g"); } g();"#,
            "drop 1\nin 2\ndrop 2\ng",
        ),
        // A variable that is used after the `catch`, also when thrown again.
        (
            r#"fn g() { let d = new D(3); try { try { throw d; } catch (e) { throw e; } }
            catch (e) { e.n = 4; } print("g", d.n); } g();"#,
            "g 4\ndrop 4",
        ),
        // Each way out of a `catch`.
        (
            r#"fn g() { for (i in 0..3) { try { throw new D(i); }
            catch (e) { if (e.n == 1) { continue; } print("in", e.n); } } } g();"#,
            "in 0\ndrop 0\ndrop 1\nin 2\ndrop 2",
        ),
        // One `catch` variable hides another variable.
        (
            r#"fn g() { let e = new D(6); try { throw new D(7); } catch (e) { print("in", e.n); }
            print("a", e.n); } g();"#,
            "in 7\ndrop 7\na 6\ndrop 6",
        ),
    ];
    for (body, expected) in cases {
        assert_prints(&format!("{class} {body}"), expected);
    }
}

/// A value that leaves its `catch` stays usable. When its destructor runs is
/// not the same on every engine.
#[test]
fn a_caught_instance_can_be_kept() {
    let class = r#"class D { n; constructor(n) { this.n = n; } fn drop() { this.n = 0; } }
        class H { f; constructor() { this.f = null; } } fn id(x) { return x; }"#;
    let bodies = [
        "let x = null; try { throw new D(5); } catch (e) { x = e; } print(x.n);",
        "let x = null; try { throw new D(5); } catch (e) { let y = e; x = y; } print(x.n);",
        "let x = null; try { throw new D(5); } catch (e) { x = id(e); } print(x.n);",
        "let h = new H(); try { throw new D(5); } catch (e) { h.f = e; } print(h.f.n);",
        "let l = []; try { throw new D(5); } catch (e) { l.push(e); } print(l[0].n);",
        "let k = null; try { throw new D(5); } catch (e) { k = fn() { return e.n; }; } print(k());",
    ];
    for body in bodies {
        assert_prints(&format!("{class} fn g() {{ {body} }} g();"), "5");
    }
}

#[test]
#[cfg(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(windows, target_arch = "x86_64"),
    target_os = "macos"
))]
fn endless_recursion_can_be_caught() {
    let functions = [
        // One function, twice: the stack is free again after the first error.
        (
            r#"fn f(n: int): int { return f(n + 1) + 1; }
            fn g() { try { print(f(0)); } catch (e) { print(e); } } g(); g();"#,
            "stack overflow: too many nested calls in f\n\
             stack overflow: too many nested calls in f",
        ),
        // Two functions, without declared types.
        (
            r#"fn a(n) { return b(n) + 1; } fn b(n) { return a(n) + 1; }
            try { print(a(0)); } catch (e) { print("caught"); }"#,
            "caught",
        ),
        (
            r#"class C { x; constructor() { this.x = new C(); } }
            class M { fn m(n: int): int { return this.m(n + 1) + 1; } }
            try { let c = new C(); } catch (e) { print("constructor"); }
            let m = new M(); try { print(m.m(0)); } catch (e) { print(e); }"#,
            "constructor\nstack overflow: too many nested calls in m",
        ),
        // Through a function that is passed as a value.
        (
            r#"fn call(h, n) { return h(n) + 1; } fn f(n) { return call(f, n + 1) + 1; }
            try { print(f(0)); } catch (e) { print("caught"); }"#,
            "caught",
        ),
        // Through a built-in function that calls a closure.
        (
            r#"fn f(a) { return a.map(fn(x) { return f(a)[0]; }); }
            try { print(f([1])); } catch (e) { print("caught"); }"#,
            "caught",
        ),
        // A recursion that ends is no error.
        (
            "fn f(n: int): int { if (n == 0) { return 0; } return f(n - 1) + 1; } print(f(200));",
            "200",
        ),
    ];
    for (source, expected) in functions {
        assert_prints(
            &format!("{source} print(\"after\");"),
            &format!("{expected}\nafter"),
        );
    }
}

#[test]
fn an_error_of_a_deferred_block_reaches_the_next_catch() {
    let programs = [
        (
            r#"fn f(): int { defer { print("first"); } defer { throw "d"; } return 1; }
            try { print(f()); } catch (e) { print("caught", e); }"#,
            "first\ncaught d",
        ),
        (
            r#"fn f() { for (i in 0..3) { defer { if (i == 1) { throw "d"; } } print(i); } }
            try { f(); } catch (e) { print("caught", e); }"#,
            "0\n1\ncaught d",
        ),
        // One that the block handles itself does not replace the first error.
        (
            r#"fn f() { defer { try { throw "in"; } catch (e) { print(e); } } throw "out"; }
            try { f(); } catch (e) { print("caught", e); }"#,
            "in\ncaught out",
        ),
        (
            r#"async fn f() { defer { throw "d"; } return 1; }
            async fn main() { try { print(await f()); } catch (e) { print("caught", e); } }"#,
            "caught d",
        ),
    ];
    for (source, expected) in programs {
        assert_prints(source, expected);
    }
}

#[test]
fn the_number_of_arguments_selects_an_overload() {
    let programs = [
        (
            r#"class A { n: int;
                constructor() { this.n = 1; } constructor(n: int) { this.n = n; }
                fn f() { return "A0"; } fn f(x: int) { return "A1"; }
                fn both() { return this.f() + this.f(1); } }
            class B extends A { }
            class D extends A { constructor(x: int) { super(x * 2); } fn f(x: int) { return "D1"; } }
            print(new A().n, new B().n, new B(3).n, new D(4).n);
            let b = new B(); print(b.f(), b.f(1), b.both()); let d = new D(1); print(d.f(1));"#,
            "1 1 3 8\nA0 A1 A0A1\nD1",
        ),
        // Parameters of different types at one place, and a default value.
        (
            r#"class C { s: string; n: int;
                constructor(s: string = "none") { this.s = s; this.n = 0; }
                constructor(n: int, s: string) { this.n = n; this.s = s; } }
            let a = new C("x"); let b = new C(4, "y"); let c = new C();
            print(a.s, a.n, b.s, b.n, c.s);"#,
            "x 0 y 4 none",
        ),
        (
            r#"class C { fn m(a) { return a; } fn m(a, b, c) { return a + b + c; } }
            let c = new C(); print(c.m(1), c.m(1, 2, 3));
            try { print(c.m(1, 2)); } catch (e) { print(e); }"#,
            "1 6\nNo overload matches 2 arguments",
        ),
        (
            r#"class R { n: int; constructor(n: int) { this.n = n; } constructor() { this.n = 0; }
                fn drop() { print("drop", this.n); } }
            fn f() { let a = new R(1); let b = new R(); } f(); print("end");"#,
            "drop 0\ndrop 1\nend",
        ),
    ];
    for (source, expected) in programs {
        assert_prints(source, expected);
    }
}

/// Only one of the branches runs.
#[test]
fn both_branches_can_move_a_value() {
    assert_prints(
        r#"fn f(c: int, s: string) {
            if (c == 1) { let a: string = s; print("a", a); }
            else if (c == 2) { let b: string = s; print("b", b); }
            else { print(s); }
        } f(1, "p"); f(2, "q"); f(3, "r");"#,
        "a p\nb q\nr",
    );
}

/// `alloc(n)` reserves bytes, and an index counts bytes. Executables and the
/// Adesh JIT stored words, past the end of the block.
#[test]
fn raw_memory_is_checked_byte_by_byte() {
    assert_prints(
        r#"unsafe {
            let p = alloc(4);
            for (i in 0..4) { p[i] = i * 80; }
            print(p[0], p[1], p[2], p[3]);
            for (i in [4, -1, 1000000]) {
                try { p[i] = 1; print("wrote"); } catch (e) { print("no store"); }
                try { print(p[i]); } catch (e) { print("no load"); }
            }
            try { p[0] = 256; print("wrote"); } catch (e) { print("no byte"); }
            print(p[0], p[3]);
            free(p);
        }"#,
        "0 80 160 240\nno store\nno load\nno store\nno load\nno store\nno load\nno byte\n0 240",
    );
}

/// The block was freed when the function returned, and then used.
#[test]
fn a_function_can_return_raw_memory() {
    for alloc in ["alloc(n)", "alloc<u8>(n)"] {
        let source = format!(
            r#"fn make(n: int): *u8 {{ unsafe {{
                let p = {alloc}; for (i in 0..n) {{ p[i] = i + 1; }} return p;
            }} }}
            fn last(p: *u8, n: int): int {{ unsafe {{ p[0] = 9; return p[n - 1]; }} }}
            unsafe {{
                let a = make(3); let b = make(5);
                print(a[0], a[2], b[4]); free(a); print(last(b, 5));
            }}"#
        );
        assert_prints(&source, "1 3 5\n5");
    }
}

/// `*p` is the first element, `alloc<T>` keeps elements of `T`, a `*u8`
/// parameter can be indexed, and printing a pointer shows its address.
#[test]
fn raw_pointers_agree_on_every_engine() {
    assert_prints(
        r#"unsafe {
            let p = alloc(2);
            p[0] = 7;
            *p = 9;
            print(*p, p[0]);
            free(p);
        }"#,
        "9 9",
    );
    assert_prints(
        r#"unsafe {
            let p = alloc<i32>(2);
            p[0] = 1000;
            p[1] = -2;
            print(p[0], p[1], *p);
            free(p);
        }"#,
        "1000 -2 1000",
    );
    assert_prints(
        r#"fn first(p: *u8): int { unsafe { return p[0]; } }
        unsafe {
            let p = alloc(1);
            p[0] = 4;
            print(first(p));
            free(p);
        }"#,
        "4",
    );
    // The address is a number. An empty text was what `--adesh-njit` printed.
    let source = r#"unsafe { let p = alloc(1); print(p); free(p); }"#;
    for (engine, output) in on_every_engine(source) {
        let printed = text(&output.stdout);
        assert!(
            output.status.success(),
            "{engine}: {:?}\n{}",
            output.status,
            text(&output.stderr)
        );
        assert!(
            printed.parse::<u64>().is_ok_and(|address| address != 0),
            "{engine} printed `{printed}` for a pointer"
        );
    }
}

/// Destructors of what a container holds run when it ends, the last one first.
/// The interpreter ran none of them, and executables the first one first.
#[test]
fn a_container_destroys_its_instances() {
    let program = |body: &str| {
        format!(
            r#"class D {{
                n: int;
                constructor(n: int) {{ this.n = n; }}
                fn drop() {{ print("drop", this.n); }}
            }}
            {body}
            print("end");"#
        )
    };
    let run = |body: &str, expected: &str| assert_prints(&program(body), expected);
    run(
        r#"fn f() { let a = [new D(1), new D(2), new D(3)]; print("in", a[0].n); } f();"#,
        "in 1\ndrop 3\ndrop 2\ndrop 1\nend",
    );
    // What something else still holds stays.
    run(
        r#"fn pick(): D { let a = [new D(1), new D(2)]; return a[0]; }
        fn f() { let kept = pick(); print("kept", kept.n); } f();"#,
        "drop 2\nkept 1\ndrop 1\nend",
    );
    run(
        r#"fn f() {
            let a = [new D(1)];
            for (i in 0..2) { let b = [a[0], new D(i + 5)]; print("in", b[0].n); }
            print("after", a[0].n);
        } f();"#,
        "in 1\ndrop 5\nin 1\ndrop 6\nafter 1\ndrop 1\nend",
    );
    run(
        r#"fn f() { let a = [new D(1)]; let x = a[0]; print(x.n); } f();"#,
        "1\ndrop 1\nend",
    );
    run(
        r#"fn f() { let a = [new D(1), new D(2)]; a.pop(); print("after"); let x = a.pop(); print(x.n); } f();"#,
        "drop 2\nafter\n1\ndrop 1\nend",
    );
    run(
        r#"fn f() { let a = [new D(1)]; let x = a[0]; a.pop(); print("held", x.n); } f();"#,
        "held 1\ndrop 1\nend",
    );
}

/// Float operations have an encoding on AArch64 and RISC-V.
#[test]
fn floats_compile_for_aarch64_and_riscv() {
    let source = include_str!("fixtures/phase14_aarch64/floats.adesh");
    compile_for_aarch64_and_riscv(source);
}

#[test]
fn stack_arguments_compile_for_aarch64_and_riscv() {
    let source = include_str!("fixtures/phase14_aarch64/stack_arguments.adesh");
    compile_for_aarch64_and_riscv(source);
}

fn compile_for_aarch64_and_riscv(source: &str) {
    let dir = tempfile::tempdir().expect("tempdir");
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, source).unwrap();
    for target in ["aarch64-unknown-linux-gnu", "riscv64gc-unknown-linux-gnu"] {
        for opt in ["-O0", "-O2", "-O3"] {
            let build = adesh()
                .args(["build", opt, "--emit=obj", "--target", target, "-o"])
                .arg(dir.path().join("program.o"))
                .arg(&program)
                .output()
                .unwrap();
            assert!(
                build.status.success(),
                "{target} {opt}: {}{}",
                text(&build.stdout),
                text(&build.stderr)
            );
        }
    }
}

#[test]
fn weak_observer_and_class_method_can_share_a_name() {
    assert_prints(
        r#"
        class N {
            fn init() { this.n = 3; }
            fn is_alive() { return 42; }
        }
        fn probe() {
            let n = new N();
            weak w = n;
            share x = 3;
            weak a = x;
            print(n.is_alive());
            print(w.is_alive());
            print(a.is_alive());
        }
        probe();
    "#,
        "42\ntrue\ntrue",
    );
}

#[test]
fn indirect_weak_observer_and_class_method_collisions() {
    assert_prints(
        r#"
        class N {
            fn init() { this.n = 3; }
            fn is_alive() { return 42; }
            fn upgrade() { return 99; }
        }
        fn check_alive(x) { return x.is_alive(); }
        fn check_upgrade(x) { return x.upgrade(); }
        fn probe() {
            let n = new N();
            weak w = n;
            let w2 = w;
            share s = 3;
            weak a = s;
            print(n.is_alive(), check_alive(n));
            print(w.is_alive(), check_alive(w), w2.is_alive(), (weak n).is_alive());
            print(a.is_alive(), check_alive(a));
            print(n.upgrade(), check_upgrade(n));
            print(w.upgrade().n, check_upgrade(w).n, w2.upgrade().n);
            print(a.upgrade() != null, check_upgrade(a) != null);
        }
        probe();
    "#,
        "42 42\ntrue true true true\ntrue true\n99 99\n3 3 3\ntrue true",
    );
}

#[test]
fn weak_references_to_instances_do_not_keep_them() {
    let program = |body: &str| {
        format!(
            r#"class N {{
            fn init(n) {{ this.n = n; this.next = null; this.back = null; }}
            fn me() {{ return weak this; }}
            fn drop() {{ print("drop", this.n); }}
        }}
        fn alive(w) {{ return w.is_alive(); }}
        {body}
        print("end");"#
        )
    };
    let run = |body: &str, expected: &str| assert_prints(&program(body), expected);
    run(
        r#"fn f() {
            let a = new N(1);
            let b = new N(2);
            a.next = b;
            b.back = weak a;
            print(b.back.is_alive(), alive(b.back));
            let up = b.back.upgrade();
            print(up.n, b.back.upgrade().n);
            weak w = b;
            print(w.is_alive(), w == (weak b));
        } f();"#,
        "true true\n1 1\ntrue true\ndrop 1\ndrop 2\nend",
    );
    run(
        r#"fn f() {
            let holder = new N(9);
            {
                let c = new N(3);
                holder.back = weak c;
                print(holder.back.is_alive());
            }
            print(holder.back.is_alive(), holder.back.upgrade());
        } f();"#,
        "true\ndrop 3\nfalse null\ndrop 9\nend",
    );
    run(
        r#"fn f() {
            let a = new N(1);
            let w = a.me();
            let ws = [weak a];
            print(w.upgrade().n, ws[0].is_alive(), ws[0].upgrade().n);
            w.upgrade();
            let u = w.upgrade();
            if (u != null) { print(u.n); }
        } f();
        fn g() {
            let list = [new N(2)];
            let v = weak list[0];
            print(v.is_alive());
        } g();"#,
        "1 true 1\n1\ndrop 1\ntrue\ndrop 2\nend",
    );
    run(
        r#"fn f() {
            try { print(weak 5); } catch (e) { print("not an instance"); }
            let a = new N(1);
            let w = weak a;
            try { print(w.strong_count()); } catch (e) { print("no count"); }
            let x = 3;
            try { print(x.is_alive()); } catch (e) { print("no reference"); }
            try { print(null.upgrade()); } catch (e) { print("null"); }
        } f();"#,
        "not an instance\nno count\nno reference\nnull\ndrop 1\nend",
    );
    run(
        r#"fn f() {
            let a = new N(1);
            let w = weak a;
            print(w);
            print(typeof w);
            print([w]);
        } f();"#,
        "<weak>\nweak\n[<weak>]\ndrop 1\nend",
    );
    run(
        r#"fn f() {
            let a = new N(1);
            let w = weak a;
            weak v = a;
            print(alive(w), alive(w), alive(v), alive(v));
            let u = w.upgrade();
            print(u.n);
        } f();"#,
        "true true true true\n1\ndrop 1\nend",
    );
    // Shared references keep their meaning in the same program.
    run(
        r#"fn f() {
            share s = 5;
            weak sw = s;
            print(sw.is_alive(), alive(sw));
            let up = sw.upgrade();
            print(up.strong_count());
            let a = new N(1);
            a.back = weak a;
            print(a.back.is_alive(), alive(a.back), a.back.upgrade().n);
        } f();"#,
        "true true\n2\ntrue true 1\ndrop 1\nend",
    );
    // What such an upgrade gives is released like any other.
    run(
        r#"fn count(w) { let u = w.upgrade(); return u.strong_count(); }
        fn observe(x) { let seen = weak x; return seen.is_alive(); }
        fn f() {
            share s = 5;
            weak sw = s;
            print(count(sw), s.strong_count());
            { let u = (weak s).upgrade(); print(u.strong_count()); }
            print(observe(sw), s.strong_count(), s.weak_count());
            let a = new N(1);
            let w = weak a;
            let b = w.upgrade();
            print(b.n, observe(a));
        } f();"#,
        "2 1\n2\ntrue 1 1\n1 true\ndrop 1\nend",
    );
}

/// A class field declared as a narrow integer refuses a number that does not
/// fit, whoever stores it.
#[test]
fn narrow_class_fields_check_their_range() {
    assert_prints(
        r#"
class Byte {
  v: u8 = 0;
  w: i16;
  constructor(x) { this.w = x; }
  fn set(n) { this.v = n; }
}
class Sub extends Byte { constructor(x) { super(x); } }
class Other { v: i64 = 0; }
class Pair { p: u8; q: i8; constructor(p, q) { this.p = p; this.q = q; } }
class Bad { z: u8 = id(256); }
fn id(x) { return x; }
fn put(o, n) { o.v = n; return o.v; }
fn main() {
  let b = new Byte(id(5));
  print(b.w);
  b.v = id(255);
  try { b.v = id(256); print("no"); } catch (e) { print("range", b.v); }
  try { b.v++; print("no"); } catch (e) { print("inc", b.v); }
  try { b.v += 1; print("no"); } catch (e) { print("add", b.v); }
  try { b.set(id(-1)); print("no"); } catch (e) { print("method", b.v); }
  try { b.v = id(1.5); print("no"); } catch (e) { print("fraction", b.v); }
  b.v = id(7.0); print(b.v);
  try { print(put(new Sub(1), id(300))); } catch (e) { print("sub"); }
  print(put(new Other(), id(300)));
  let o = {v: 1}; o.v = id(300); print(o.v);
  try { let p = new Pair(id(1), id(128)); print(p.q); } catch (e) { print("pair"); }
  let p = new Pair(id(9), id(-128)); print(p.p, p.q);
  try { let x = new Bad(); print(x.z); } catch (e) { print("default"); }
  let n: i64 = 40000;
  try { b.w = n; print("no"); } catch (e) { print("typed", b.w); }
}
main();
"#,
        "5\nrange 255\ninc 255\nadd 255\nmethod 255\nfraction 255\n7\nsub\n300\n300\n\
         pair\n9 -128\ndefault\ntyped 5",
    );
    let types: [(&str, i64, i64); 6] = [
        ("i8", -128, 127),
        ("i16", -32768, 32767),
        ("i32", -2147483648, 2147483647),
        ("u8", 0, 255),
        ("u16", 0, 65535),
        ("u32", 0, 4294967295),
    ];
    let mut source = String::from("fn id(x) { return x; }\n");
    let mut expected = Vec::new();
    for (ty, lo, hi) in types {
        source.push_str(&format!(
            "class F{ty} {{ f: {ty} = 0; }}\n\
             fn t{ty}() {{ let c = new F{ty}();\n\
             for (n in [{lo}, {hi}, {}, {}]) {{\n\
             try {{ c.f = id(n); print(c.f); }} catch (e) {{ print(\"error\", c.f); }} }} }}\n\
             t{ty}();\n",
            lo - 1,
            hi + 1
        ));
        expected.push(format!("{lo}\n{hi}\nerror {hi}\nerror {hi}"));
    }
    assert_prints(&source, &expected.join("\n"));
    assert_fails(
        "class C { a: u8 = 0; }\nfn id(x) { return x; }\nlet c = new C(); print(\"start\");\n\
         c.a = id(256); print(\"UNREACHABLE\");",
        "start",
        "out of range for u8",
    );
}

#[test]
fn dictionaries_keep_insertion_order() {
    assert_prints(
        r#"
        let o = {b: 1, a: 2, c: 3};
        println(o);
        println(o.keys());
        println(o.values());
        o.a = 9;
        println(o);
        o.d = 4;
        println(o.keys());
        println({a: 1, b: 2} == {b: 2, a: 1});
        "#,
        "{b: 1, a: 2, c: 3}\n[\"b\", \"a\", \"c\"]\n[1, 2, 3]\n{b: 1, a: 9, c: 3}\n[\"b\", \"a\", \"c\", \"d\"]\ntrue",
    );
}

#[test]
fn json_keeps_object_key_order() {
    let source = r#"
        let o = {b: 1, a: 2};
        println(JSON.stringify(o));
        let parsed = JSON.parse("{\"z\":1,\"y\":2,\"x\":3}");
        println(parsed.keys());
    "#;
    let expected = "{\"b\":1,\"a\":2}\n[\"z\", \"y\", \"x\"]";
    for args in [
        ["run", "--backend=interpreter", "--quiet"],
        ["run", "--njit", "--quiet"],
        ["run", "--adesh-njit", "--quiet"],
    ] {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("program.adesh");
        std::fs::write(&program, source).unwrap();
        let output = adesh().args(args).arg(&program).output().unwrap();
        assert_eq!(text(&output.stdout), expected, "{}", args[1]);
        assert!(output.status.success(), "{}", text(&output.stderr));
    }
}

/// `split`, `push` and `pop` of untyped arrays, keys of dictionaries and caught
/// short texts.
#[test]
fn split_untyped_containers_and_caught_texts() {
    assert_prints(
        r#"fn id(x) { return x; }
fn main() {
  print("a b  c".split(" "));
  print("a--b--".split("--"));
  print("é,ü".split(","));
  print("".split(","));
  let a = id([1, "two"]);
  a.push(3);
  print(a.push("four"));
  print(a.pop(), a.pop(), a);
  a[0] = 9;
  print(a[0]);
  let d = id({ x: 1 });
  d["x"] = 2;
  d["y"] = "z";
  print(d["x"], d["y"], d["q"]);
  try { throw "x"; } catch (e) { print(e, e.len()); }
  try { throw "é"; } catch (e) { print(e); }
  try { throw true; } catch (e) { print(e); }
  try { throw 5; } catch (e) { print(e + 1); }
  let none = id([]);
  try { none.pop(); } catch (e) { print(e); }
}
main();
"#,
        r#"["a", "b", "", "c"]
["a", "b", ""]
["é", "ü"]
[""]
[1, "two", 3, "four"]
four 3 [1, "two"]
9
2 z null
x 1
é
true
6
Cannot pop from empty array"#,
    );
}

#[test]
fn ordered_fields_survive_untyped_array_round_trip() {
    assert_prints(
        r#"
        let items = [];
        items.push({z: 7, a: 2});
        let item = items.pop();
        print(item.z, item.a);
        "#,
        "7 2",
    );
}

#[test]
fn weak_declarations_distinguish_instances_from_shared_values() {
    assert_prints(
        r#"class N {
            fn init(n) { this.n = n; }
            fn drop() { print("drop", this.n); }
        }
        fn other() {
            share a = 42;
            weak v = a;
            print(v.is_alive());
        }
        fn f() {
            share s = 5;
            weak sw = s;
            let a = new N(1);
            weak v = a;
            print(v.is_alive(), sw.is_alive(), v.upgrade().n);
        }
        other();
        f();
        print("end");"#,
        "true\ntrue true 1\ndrop 1\nend",
    );
}

#[test]
fn returned_weak_survives_intervening_call() {
    assert_prints(
        r#"fn observe() {
            share x = 5;
            weak w = x;
            print(w.is_alive());
            return w;
        }
        fn main() {
            weak dead = observe();
            print(dead.is_alive());
        }
        main();"#,
        "true\nfalse",
    );
}

#[test]
fn narrow_class_rejects_dynamic_strings_without_mutating() {
    assert_prints(
        r#"class B { v: u8 = 1; }
        fn id(n) { return n; }
        fn main() {
            let q = new B();
            try { q.v = id("bad"); print("accepted"); }
            catch(e) { print("rejected", q.v); }
            try { q.v = id(true); print("accepted"); }
            catch(e) { print("rejected", q.v); }
        }
        main();"#,
        "rejected 1\nrejected 1",
    );
}

#[test]
fn narrow_struct_rejects_dynamic_overflow_without_mutating() {
    assert_prints(
        r#"struct Q { a: i64; u: u8; };
        fn id(n) { return n; }
        fn main() {
            let q = Q { a: 7, u: 1 };
            try { q.u = id(300); print("accepted"); }
            catch(e) { print("rejected", q.u); }
        }
        main();"#,
        "rejected 1",
    );
}

#[test]
fn weak_return_is_transferred_on_each_branch() {
    assert_prints(
        r#"fn choose(flag) {
 if flag { share x = 1; weak w = x; return w; }
 share y = 2; weak v = y; return v;
}
fn main() {
 weak a = choose(true);
 weak b = choose(false);
 print(a.is_alive(), b.is_alive());
}
main();
 "#,
        "false false",
    );
}

#[test]
fn weak_only_capture_does_not_retain_the_owner() {
    assert_prints(
        r#"
    fn make() {
        share x = 42;
        weak w = x;
        return fn() { return w.is_alive(); };
    }
    fn main() {
        let check = make();
        print(check());
    }
    main();"#,
        "false",
    );
}

#[test]
fn strong_capture_survives_its_declaring_scope() {
    assert_prints(
        r#"
    fn make() {
        share x = 42;
        return fn() { return x.strong_count() > 0; };
    }
    fn main() {
        let check = make();
        print(check());
    }
    main();"#,
        "true",
    );
}

#[test]
fn inherited_narrow_field_checks_survive_moves() {
    assert_prints(
        r#"class Base { v: u8 = 1; }
class D extends Base {}
fn id(n) { return n; }
fn main() {
 let q = new D();
 let r = q;
 try { r.v=id(300); print("accepted",r.v); } catch(e) { print("range",r.v); }
 try { r.v=id(1.25); print("accepted",r.v); } catch(e) { print("fraction",r.v); }
 try { r.v=id(null); print("accepted",r.v); } catch(e) { print("null",r.v); }
 try { r.v+=id(255); print("accepted",r.v); } catch(e) { print("compound",r.v); }
}
main();
"#,
        "range 1\nfraction 1\nnull 1\ncompound 1",
    );
}

#[test]
fn wide_integer_fields_reject_dynamic_type_changes() {
    for ty in ["i64", "u64"] {
        assert_prints(
            &r#"class Base { v: i64 = 1; }
class D extends Base {}
fn id(n) { return n; }
fn main() {
 let q = new D();
 let r = q;
 try { r.v=id("bad"); print("accepted",r.v); } catch(e) { print("range",r.v); }
 try { r.v=id(1.25); print("accepted",r.v); } catch(e) { print("fraction",r.v); }
 try { r.v=id(null); print("accepted",r.v); } catch(e) { print("null",r.v); }
}
main();
"#
            .replace("i64", ty),
            "range 1\nfraction 1\nnull 1",
        );
    }
}

#[test]
fn i128_and_u128_fields_check_type_and_sign() {
    assert_prints(
        r#"
class Base { v: i128 = 1; u: u128 = 2; }
class D extends Base {}
fn id(n) { return n; }
fn main() {
  let r = new D();
  try { r.v = id("bad"); print("accepted_v", r.v); } catch (e) { print("str_v", r.v); }
  try { r.v = id(1.25); print("accepted_vf", r.v); } catch (e) { print("frac_v", r.v); }
  try { r.v = id(null); print("accepted_vn", r.v); } catch (e) { print("null_v", r.v); }
  try { r.u = id(-1); print("accepted_u", r.u); } catch (e) { print("neg_u", r.u); }
  try { r.u = id("bad"); print("accepted_us", r.u); } catch (e) { print("str_u", r.u); }
  try { r.u = id(2.5); print("accepted_uf", r.u); } catch (e) { print("frac_u", r.u); }
  try { r.u += id(-5); print("accepted_uc", r.u); } catch (e) { print("cmp_u", r.u); }
  r.v = id(-42);
  r.u = id(42);
  print(r.v, r.u);
}
main();
"#,
        "str_v 1\nfrac_v 1\nnull_v 1\nneg_u 2\nstr_u 2\nfrac_u 2\ncmp_u 2\n-42 42",
    );
}

#[test]
fn invalid_allocation_counts_throw_before_the_pointer_escapes() {
    assert_prints(
        r#"
    fn make(n: i64) {
        unsafe {
            try {
                let p = alloc<i64>(n);
                print("allocated");
                free(p);
            } catch (e) { print("rejected"); }
        }
    }
    fn bytes(n: i64) {
        unsafe {
            try {
                let p = alloc(n);
                print("bytes");
                free(p);
            } catch (e) { print("rejected"); }
        }
    }
    make(2305843009213693953);
    make(-1);
    make(0);
    make(2);
    bytes(-1);
    bytes(0);
    bytes(2);
    "#,
        "rejected\nrejected\nrejected\nallocated\nrejected\nrejected\nbytes",
    );
}

#[test]
fn weak_binding_restores_outer_instance_after_shadowing() {
    assert_prints(
        r#"class Item { fn drop() {print("drop");} }
fn main() {
 let x = new Item();
 { share x = 2; weak inner = x; print(inner.is_alive()); }
 weak outer = x;
 print(outer.is_alive());
}
main();
"#,
        "true\ntrue\ndrop",
    );
}

#[test]
fn weak_closure_observes_exactly_one_instance_drop() {
    assert_prints(
        r#"class Item {
 fn drop() {print("drop");}
}
fn make() {
 let x = new Item();
 weak w = x;
 let f = fn() {return w.is_alive();};
 print(f());
 return f;
}
fn main() {
 let check = make();
 print(check());
}
main();
"#,
        "true\ndrop\nfalse",
    );
}

#[test]
fn wide_closure_retains_all_shared_captures() {
    let mut source = String::from("fn make() {");
    for i in 0..66 {
        source.push_str(&format!("share x{i} = {i};"));
    }
    source.push_str("return fn() {");
    for i in 0..66 {
        source.push_str(&format!("if x{i}.strong_count() == 0 {{ return false; }}"));
    }
    source.push_str("return true; }; } fn main() { let check = make(); print(check()); } main();");
    assert_prints(&source, "true");
}

#[test]
fn nested_captures_outlive_intermediate_closures() {
    assert_prints(
        r#"fn make() {
    share x = 42;
    return fn() { return fn() { return x.strong_count() > 0; }; };
}
fn make_weak() {
    share x = 42;
    weak w = x;
    return fn() { return fn() { return w.is_alive(); }; };
}
fn relay() { let f = make(); return f(); }
fn relay_weak() { let f = make_weak(); return f(); }
fn main() {
    let g = relay();
    let w = relay_weak();
    print(g(), w());
}
main();
"#,
        "true false",
    );
}

#[test]
fn mutable_counter_with_strong_capture() {
    assert_prints(
        r#"fn make() {
    share x = 42;
    let n = 0;
    return fn() { n = n + 1; if x.strong_count() > 0 { return n; } return 0; };
}
fn main() {
    let f = make();
    print(f());
    print(f());
}
main();
"#,
        "1\n2",
    );
}

#[test]
fn uncaptured_arc_reassignment_transfers_ownership() {
    assert_prints(
        r#"fn main() {
share x = 42;
share y = 73;
weak w = x;
x = y;
print(w.is_alive(), x.strong_count(), y.strong_count());
}
main();
"#,
        "false 2 2",
    );
}

#[test]
fn escaping_arc_rebinding_releases_the_previous_owner() {
    assert_prints(
        r#"fn make() {
    share x = 42;
    share y = 73;
    weak w = x;
    return fn() { x = x; x = y; print(w.is_alive(), x.strong_count() > 0); };
}
fn main() {
    let f = make();
    f();
    f();
}
main();
"#,
        "false true\nfalse true",
    );
}

#[test]
fn sibling_closures_share_one_arc_binding() {
    assert_prints(
        r#"
fn main() {
    share x = 42;
    share y = 73;
    weak w = x;
    let read = fn() { return w.is_alive(); };
    let change = fn() { x = y; };
    print(read());
    change();
    print(read());
    print(x.strong_count() > 0);
}
main();"#,
        "true\nfalse\ntrue",
    );
}

#[test]
fn mutable_weak_capture_never_owns_the_replacement() {
    assert_prints(
        r#"
fn make() {
    share x = 1;
    share y = 2;
    weak a = x;
    weak b = y;
    return fn() { a = a; a = b; return a.is_alive(); };
}
fn main() { let f = make(); print(f()); print(f()); }
main();"#,
        "false\nfalse",
    );
}

#[test]
fn incompatible_arc_capture_rebinding_is_diagnosed() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("rebind.adesh");
    for declaration in ["share x = 42; weak y = x;", "share y = 42; weak x = y;"] {
        let source = format!(
            "fn make() {{ {declaration} return fn() {{ x = y; print(x); }}; }} fn main() {{ let f = make(); f(); }} main();"
        );
        std::fs::write(&program, source).unwrap();
        for args in [
            &["run", "--backend=interpreter"],
            &["run", "--wasm"],
            &["run", "--njit"],
            &["run", "--adesh-njit"],
            &["build", "-O2"],
        ] {
            let result = adesh()
                .args(args)
                .arg(&program)
                .current_dir(dir.path())
                .output()
                .unwrap();
            let stderr = text(&result.stderr);
            assert!(
                !result.status.success() && stderr.contains("mutable ARC capture"),
                "{args:?}: {stderr}"
            );
        }
    }
}

#[test]
fn mutable_arc_binding_counts_agree() {
    assert_prints(
        include_str!("fixtures/arc_rebinding.adesh"),
        "false true\nfalse true\ntrue\ntrue 0 2",
    );
}

#[test]
fn mutable_capture_drops_at_frame_exit() {
    assert_prints(include_str!("fixtures/arc_frame_exit.adesh"), "false");
}

#[test]
fn mutable_capture_change_survives_throw() {
    assert_prints(
        r#"
fn main() {
    share x = 1;
    share y = 2;
    weak w = x;
    let change = fn() { x = y; throw "caught"; };
    try { change(); } catch (e) { print(e, w.is_alive(), x.strong_count() > 0); }
}
main();"#,
        "caught false true",
    );
}

#[test]
fn mutable_arc_escaped() {
    assert_prints(include_str!("fixtures/arc_escaped.adesh"), "false");
}

#[test]
fn mutable_arc_table() {
    assert_prints(include_str!("fixtures/arc_table.adesh"), "false");
}

#[test]
fn mutable_arc_unwind() {
    assert_prints(
        include_str!("fixtures/arc_unwind.adesh"),
        "caught true\nfalse",
    );
}

#[test]
fn mutable_arc_reselect() {
    assert_prints(include_str!("fixtures/arc_reselect.adesh"), "false");
}

#[test]
fn mutable_arc_mixed() {
    assert_prints(include_str!("fixtures/arc_mixed.adesh"), "7\n2\nfalse");
}

#[test]
fn mutable_arc_parameter() {
    assert_prints(include_str!("fixtures/arc_parameter.adesh"), "true\nfalse");
}

#[test]
fn mutable_arc_repeat() {
    assert_prints(include_str!("fixtures/arc_repeat.adesh"), "false");
}

#[test]
fn mutable_arc_dispatch() {
    assert_prints(include_str!("fixtures/arc_dispatch.adesh"), "false\n2");
}

#[test]
fn mutable_arc_conditional_binding() {
    assert_prints(
        include_str!("fixtures/arc_conditional.adesh"),
        "true\nfalse\nfalse",
    );
}

#[test]
fn mutable_arc_nested_binding() {
    assert_prints(include_str!("fixtures/arc_nested.adesh"), "false");
}

#[test]
fn arc_capture_count_does_not_include_inspection_temporaries() {
    assert_prints(
        r#"fn make() {
    share x = 42;
    share y = 73;
    weak w = x;
    return fn() { x = y; print(w.is_alive(), x.strong_count(), y.strong_count()); };
}
fn main() {
    let f = make();
    f();
    f();
}
main();
"#,
        "false 2 2\nfalse 2 2",
    );
}

#[test]
fn mutable_arc_order() {
    assert_prints(include_str!("fixtures/arc_order.adesh"), "false\nfalse");
}

#[test]
fn mutable_arc_callback() {
    assert_prints(include_str!("fixtures/arc_callback.adesh"), "true\nfalse");
}

#[test]
fn weak_instance_field_is_ordinary_data() {
    assert_prints(
        r#"class Node { fn init() { this.value = 7; } }
fn main() {
    let obj = {"__weak_instance": "abc"};
    print(type(obj), obj.__weak_instance);
    try { let bad = weak obj; print(bad.is_alive()); } catch (e) { print("rejected"); }
    let n = new Node();
    let ref1 = weak n;
    print(type(ref1), ref1, ref1.is_alive(), ref1.upgrade().value);
}
main();
"#,
        r#"object abc
rejected
weak <weak> true 7"#,
    );
}

#[test]
fn empty_delimiter_preserves_unicode_boundaries() {
    assert_prints(
        r#"fn main() {
    print("aé🐱".split("").length, "".split("").length, "a,,b,".split(",").length);
    print("aé🐱".split(""));
}
main();
"#,
        r#"5 2 4
["", "a", "é", "🐱", ""]"#,
    );
}

#[test]
fn explicit_float_casts_saturate_before_narrowing() {
    assert_prints(
        r#"
        fn limits(x:f64) {
            print(x as i64, x as u64, x as i32, x as u32, x as i16, x as u16, x as i8, x as u8);
        }
        fn signed(x:f64) -> i64 { return x as i64; }
        fn main() {
            limits(300.75);
            limits(-300.75);
            limits(1.0e30);
            limits(-1.0e30);
            print(signed(1.0e30),signed(-1.0e30));
        }
        main();"#,
        "300 300 300 300 300 300 127 255\n\
        -300 0 -300 0 -300 0 -128 0\n\
        9223372036854775807 18446744073709551615 2147483647 4294967295 32767 65535 127 255\n\
        -9223372036854775808 0 -2147483648 0 -32768 0 -128 0\n\
        9223372036854775807 -9223372036854775808",
    );
}

#[test]
fn stored_string_patterns_preserve_unicode_and_aliases() {
    assert_prints(
        r#"
        fn main() {
            let p = "__delimiter__";
            let s = "alpha__delimiter__beta__delimiter__gamma";
            print(s.contains(p), s.split(p).length, s.indexOf(p));
            print(s.startsWith(s), s.endsWith(s), s.split(s).length);
            let unicode = "猫と犬と魚";
            print("abc猫と犬と魚xyz".split(unicode));
            let long = "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789extra";
            print(long.contains(long), long.split(long).length);
        }
        main();"#,
        "true 3 5\ntrue true 2\n[\"abc\", \"xyz\"]\ntrue 2",
    );
}

#[test]
fn mutable_arc_release_with_class_code() {
    assert_prints(
        r#"class Item { fn show() { print("item"); } }
fn make() {
    share x = 1;
    share y = 2;
    weak w = y;
    return fn() { x = y; return w; };
}
fn use_it() {
    let f = make();
    return f();
}
fn main() {
    let obj = new Item();
    obj.show();
    let w = use_it();
    print(w.is_alive());
}
main();
 "#,
        "item\nfalse",
    );
}

#[test]
fn mutable_arc_factory_release_between_class_calls() {
    assert_prints(
        r#"class Item { fn show() { print("item"); } }
fn make() {
    share x = 1;
    share y = 2;
    weak w = y;
    return fn() { x = y; return w; };
}
fn use_it() {
    let f = make();
    return f();
}
fn main() {
    let obj = new Item();
    obj.show();
    let w = use_it();
    print(w.is_alive()); obj.show();
}
main();
 "#,
        "item\nfalse\nitem",
    );
}

#[test]
fn interpreter_releases_displaced_and_discarded_containers() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("replacement.adesh");
    std::fs::write(
        &program,
        r#"class D { n; constructor(n) { this.n = n; } fn drop() { print("drop", this.n); } }
        class Boxed { contents; constructor(v) { this.contents = v; } }
        fn nested() {
            let holder = new Boxed([[new D(5)]]);
            holder.contents[0][0] = new D(6);
            print("nested", holder.contents[0][0].n);
        }
        fn g() {
            let a = [new D(1)];
            a[0] = new D(2);
            print("after", a[0].n);
            let keep = a[0];
            a[0] = new D(3);
            print("kept", keep.n);
            [[new D(4)]];
            print("end");
        }
        g(); nested();"#,
    )
    .unwrap();
    let output = adesh()
        .args(JIT_AND_INTERPRETER[0])
        .arg(program)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        "drop 1\nafter 2\nkept 2\ndrop 4\nend\ndrop 2\ndrop 3\ndrop 5\nnested 6\ndrop 6"
    );
}

#[test]
fn interpreter_drops_deep_field_chains() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("chain.adesh");
    std::fs::write(
        &program,
        r#"let count = 0;
        class Link { next; constructor(tail) { this.next = tail; } fn drop() { count += 1; } }
        fn build() {
            let head = new Link(null);
            for (i in 0..4096) { head = new Link(head); }
        }
        build();
        print(count);"#,
    )
    .unwrap();
    let output = adesh()
        .args(JIT_AND_INTERPRETER[0])
        .arg(program)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(text(&output.stdout), "4097");
}

#[test]
fn interpreter_keeps_caller_containers_and_releases_loop_temporaries() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("owners.adesh");
    std::fs::write(
        &program,
        r#"
        class D { n; constructor(n) { this.n = n; } fn drop() { print("drop", this.n); } }
        fn read(a) { print(a[0].n); }
        fn g() {
            let a = [new D(1)];
            read(&a);
            read([new D(2)]);
            for (item in [new D(3), new D(4)]) { print(item.n); }
            print("after", a[0].n, item.n);
        }
        g();"#,
    )
    .unwrap();
    let output = adesh()
        .args(JIT_AND_INTERPRETER[0])
        .arg(program)
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", text(&output.stderr));
    assert_eq!(
        text(&output.stdout),
        "1\n2\ndrop 2\n3\n4\ndrop 3\nafter 1 4\ndrop 4\ndrop 1"
    );
}

#[test]
fn callback_arrays_release_borrowed_instances_once() {
    assert_prints(
        r#"class D { n; constructor(n) { this.n = n; } fn drop() { print("drop", this.n); } }
        fn g() {
            let a = [new D(7)];
            let b = a.filter(fn(x) { return true; });
            let c = b.map(fn(x) { return x; });
            print(a[0].n, b[0].n, c[0].n);
        }
        g(); print("end");"#,
        "7 7 7\ndrop 7\nend",
    );
}

#[test]
fn failed_compound_stores_preserve_observed_fields() {
    assert_prints(
        r#"class D { small: u8 = 254; wide: u128 = 3; signed: i128 = -2; }
        fn id(v) { return v; }
        fn alive(w) { return w.is_alive(); }
        fn g() {
            let obj = new D();
            weak observer = obj;
            let alias = obj;
            try { alias.small += id(2); } catch(e) { print("small", alias.small); }
            try { alias.wide -= id(4); } catch(e) { print("wide", alias.wide); }
            try { alias.signed += id(0.5); } catch(e) { print("signed", alias.signed); }
            print(alive(observer));
        }
        g();"#,
        "small 254\nwide 3\nsigned -2\ntrue",
    );
}

#[test]
fn temporary_arrays_and_caught_results_release_their_instances() {
    assert_prints(
        r#"class D { n; constructor(n) { this.n = n; } fn drop() { print("drop", this.n); } }
        fn grab() { try { throw new D(4); } catch(e) { return e; } }
        fn g() {
            let a = [new D(1)];
            a[0] = new D(2);
            print("after", a[0].n);
            [[new D(3)]];
            let x = grab();
            print("caught", x.n);
        }
        g(); print("end");"#,
        "drop 1\nafter 2\ndrop 3\ncaught 4\ndrop 4\ndrop 2\nend",
    );
}

#[test]
fn parallel_foreach_and_c_style_continue_agree() {
    assert_prints(
        r#"import "Parallel" as Parallel;
        let total = 0;
        for (let i = 0; i < 4; i++) {
            if (i == 1) { continue; }
            total = total + i;
        }
        print(total);
        Parallel.forEach(0, 3, fn(idx) { print(idx); });"#,
        "5\n0\n1\n2",
    );
}

#[test]
fn nested_replacement_and_loop_items_release_once() {
    assert_prints(
        r#"class D { n; constructor(n) { this.n = n; } fn drop() { print("drop", this.n); } }
        fn nested() {
            let rows = [[new D(1)]];
            rows[0][0] = new D(2);
            print("after", rows[0][0].n);
        }
        fn visit() {
            for (v in [new D(3), new D(4)]) { print(v.n); }
            print("last", v.n);
        }
        nested(); visit(); print("end");"#,
        "drop 1\nafter 2\ndrop 2\n3\n4\ndrop 3\nlast 4\ndrop 4\nend",
    );
}

#[test]
fn failed_index_store_releases_temporary_and_preserves_owner() {
    assert_prints(
        r#"class D { n; constructor(n) { this.n = n; } fn drop() { print("drop", this.n); } }
        fn g() {
            let a = [new D(1)];
            try { a[3] = new D(2); } catch(e) { print("kept", a[0].n); }
        }
        g(); print("end");"#,
        "drop 2\nkept 1\ndrop 1\nend",
    );
}

/// A variable that takes values of its own type from others declared in the
/// loop is a word all along, and one that does not is a handle all along.
#[test]
fn loop_variables_keep_their_type_across_iterations() {
    assert_prints(
        r#"
fn half(x: f64): f64 { return x * 0.5; }
fn newton() { let x = 1.0; let y = 1.0; for (i in 0..20) { let nx = (x + 2.0 / x) * 0.5; if (nx > y) { y = nx; } x = nx; } print(x, y); }
fn scaled() { let x = 1.0; for (i in 0..3) { let nx = (x + 2.0) * 0.5; x = nx; } print(x); }
fn nested() { let s = 0; for (i in 0..5) { for (j in 0..i) { let d = i - j; s = s + d * j; } } print(s); }
fn called() { let s = 0.0; for (i in 0..5) { s = s + half(i as f64) * 2.0; } print(s); }
fn rotated() { let a = 0; let b = 1; for (i in 0..10) { let (x, y) = (b, a + b); a = x; b = y; } print(a, b); }
fn items() { let s = 0; let m = 0; for (v in [3, 9, 4]) { let w = v % 7; s = s + w; if (w > m) { m = w; } } print(s, m); }
fn texts() { let s = ""; for (i in 0..3) { let t = s + "ab"; s = t; } print(s); }
fn shadowed() { let t = 1; for (i in 0..3) { let t = 0.5; let u = t * 2.0; t = u; } print(t); }
fn flags() { let go = true; let k = 0; while (go) { let more = k < 4; k = k + 1; go = more; } print(k); }
fn reused() { let x = 0.5; for (v in [1, 2]) { x = x + (v as f64); } for (v in [1.5, 2.5]) { x = x + v; } print(x); }
newton(); scaled(); nested(); called(); rotated(); items(); texts(); shadowed(); flags(); reused();
"#,
        "1.414213562373095 1.5\n1.875\n15\n10.0\n55 89\n9 4\nababab\n1\n5\n7.5",
    );
}

/// An operation on a value without static type is a handle, also when its other
/// operand is a float.
#[test]
fn an_untyped_sum_with_a_float_is_not_read_as_a_number() {
    assert_prints(
        r#"
fn mean(a, b) { return (a + 2.0 + b) * 0.5; }
fn scale(x) { let y = (x + 2.0) * 0.5; return y * (x - 1.0); }
print(mean(1.0, 3.0), mean(1, 2), scale(3.0), scale(3));
"#,
        "3.0 2.5 5.0 5.0",
    );
}

/// Sums that are added up several elements at a time raise the same error at
/// the same element as one by one, and have the same value otherwise.
#[test]
fn packed_sums_overflow_where_the_sum_does() {
    // The Cranelift JIT ends such a sum with the largest number instead.
    assert_prints_except(
        WITHOUT_CRANELIFT_JIT,
        r#"
fn sum(a: [i64], start: i64, n: i64): i64 { let s: i64 = start; for (i in 0..n) { s = s + a[i]; } return s; }
fn less(a: [i64], b: [i64], start: i64, n: i64): i64 { let s: i64 = start; for (i in 0..n) { s = s - (a[i] ^ b[i]); } return s; }
fn ends(n: i64, at: i64, x: i64, start: i64) {
    let a: [i64] = []; let b: [i64] = [];
    for (i in 0..n) { a.push(i % 7 - 3); b.push(i % 5 - 2); }
    a[at] = x;
    try { print(n, sum(a, start, n)); } catch (e) { print(n, e); }
    try { print(n, less(a, b, start, n)); } catch (e) { print(n, e); }
}
let most: i64 = 9223372036854775807;
for (n in [1, 15, 16, 17, 1023, 1024, 1025, 1041]) { ends(n, n - 1, 4, 100); }
ends(2000, 1500, most, 0);
ends(2000, 1500, most, 9);
ends(2000, 3, 0 - most, 0 - 9);
ends(40, 39, 281474976710656, 0);
ends(40, 0, 0 - 281474976710657, 0);
ends(40, 1, 0, most - 2);
"#,
        "1 104\n\
         1 106\n\
         15 104\n\
         15 102\n\
         16 101\n\
         16 115\n\
         17 99\n\
         17 114\n\
         1023 104\n\
         1023 561\n\
         1024 101\n\
         1024 563\n\
         1025 99\n\
         1025 563\n\
         1041 98\n\
         1041 582\n\
         2000 integer overflow\n\
         2000 integer overflow\n\
         2000 integer overflow\n\
         2000 integer overflow\n\
         2000 integer overflow\n\
         2000 integer overflow\n\
         40 281474976710650\n\
         40 -281474976710646\n\
         40 -281474976710659\n\
         40 -281474976710645\n\
         40 9223372036854775802\n\
         40 integer overflow",
    );
}

/// `&&`, `||` and `!` in conditions branch without a value of their own, and a
/// comparison with NaN is false in each of them.
#[test]
fn conditions_evaluate_what_they_need_in_order() {
    assert_prints(
        r#"
fn say(name: string, value: bool): bool { print(name); return value; }
fn pick(a: bool, b: bool, c: bool) {
    if (say("a", a) && say("b", b) || !say("c", c)) { print("yes"); } else { print("no"); }
    if (!(say("a", a) || say("b", b)) && say("c", c)) { print("yes"); }
}
pick(true, true, true); pick(true, false, false); pick(false, false, true);
fn order(x: f64, y: f64): string {
    let s = "";
    if (x < y) { s = s + "<"; } if (x <= y) { s = s + "<="; }
    if (x > y) { s = s + ">"; } if (x >= y) { s = s + ">="; }
    if (!(x < y)) { s = s + "!<"; } if (!(x >= y)) { s = s + "!>="; }
    if (x < y || x >= y) { s = s + "|"; } if (x <= y && x >= y) { s = s + "&"; }
    return s;
}
let zero = 0.0; let nan = zero / zero;
print(order(1.0, 2.0), order(2.0, 1.0), order(2.0, 2.0), order(nan, 1.0), order(1.0, nan), order(0.0, -0.0));
fn steps(a: i64, limit: f64): i64 { let k: i64 = 0; let x = 1.0; while (k < a && x * x + x < limit || k < 2) { x = x + 0.5; k = k + 1; } return k; }
print(steps(10, 20.0), steps(3, 20.0), steps(9, 0.0), steps(9, nan), steps(0, 1.0) > 1 ? "two" : "none");
"#,
        "a\nb\nyes\na\na\nb\nc\nyes\na\na\nc\nno\na\nb\nc\nyes\n<<=!>=| >>=!<| <=>=!<|& !<!>= !<!>= <=>=!<|&\n6 3 2 2 two",
    );
}

/// Products that occur twice are computed once, also when the register of the
/// first is overwritten, and remainders that only decide keep their meaning.
#[test]
fn repeated_products_and_remainders_keep_their_values() {
    assert_prints(
        r#"
fn escape(cr: f64, ci: f64): i64 {
    let x = 0.0; let y = 0.0; let k: i64 = 0;
    while (k < 50 && x * x + y * y < 4.0) { let t = x * x - y * y + cr; y = 2.0 * x * y + ci; x = t; k = k + 1; }
    return k;
}
print(escape(0.3, 0.5), escape(0.4, 0.4), escape(1.0, 1.0), escape(-1.0, 0.0));
fn again(x: f64): f64 { let a = x * x; let b = a + 1.0; if (b > 5.0) { x = x + 1.0; } return x * x - a; }
print(again(1.0), again(3.0));
fn signs(n: i64): i64 {
    let s: i64 = 0;
    let low: i64 = 0 - n; for (i in low..n) { if (i % 2 == 0) { s = s + 1; } if (i % 8 != 0) { s = s + 10; } if (i % 1099511627776 == 0) { s = s + 1000; } if (i % 4 == 0 - 3) { s = s + 100000; } }
    return s;
}
print(signs(20));
"#,
        "50 9 2 50\n0.0 7.0\n501370",
    );
}
