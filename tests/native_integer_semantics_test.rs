//! Every integer operator on the boundary values of every type gives the result
//! the language reference defines, on every engine. The expected results are
//! computed here with wider integers.

use std::fmt::Write as _;
use std::process::Command;

struct IntType {
    name: &'static str,
    min: i128,
    max: i128,
}

const OPERATORS: &[(&str, &str)] = &[
    ("add", "+"),
    ("sub", "-"),
    ("mul", "*"),
    ("div", "/"),
    ("rem", "%"),
    ("band", "&"),
    ("bor", "|"),
    ("bxor", "^"),
    ("lt", "<"),
    ("le", "<="),
    ("gt", ">"),
    ("ge", ">="),
    ("eq", "=="),
    ("ne", "!="),
];

const METHODS: &[&str] = &["add", "sub", "mul"];

/// `a op b` in `ty`; `None` is an error.
fn expected(ty: &IntType, op: &str, a: i128, b: i128) -> Option<String> {
    let exact = match op {
        "add" => a + b,
        "sub" => a - b,
        // Only a product of two large `u64` does not fit.
        "mul" => a.checked_mul(b)?,
        "div" => a.checked_div(b)?,
        "rem" => a.checked_rem(b)?,
        "band" => a & b,
        "bor" => a | b,
        "bxor" => a ^ b,
        "lt" => return Some((a < b).to_string()),
        "le" => return Some((a <= b).to_string()),
        "gt" => return Some((a > b).to_string()),
        "ge" => return Some((a >= b).to_string()),
        "eq" => return Some((a == b).to_string()),
        "ne" => return Some((a != b).to_string()),
        _ => unreachable!("{op}"),
    };
    (ty.min..=ty.max)
        .contains(&exact)
        .then(|| exact.to_string())
}

/// A program and its output.
fn program(ty: &IntType) -> (String, String) {
    let (t, min, max) = (ty.name, ty.min, ty.max);
    let (mut source, mut output) = (String::new(), String::new());
    for (name, op) in OPERATORS {
        let result = match *name {
            "lt" | "le" | "gt" | "ge" | "eq" | "ne" => "bool",
            _ => t,
        };
        writeln!(
            source,
            "fn {name}(a: {t}, b: {t}): {result} {{ return a {op} b; }}\n\
             fn t_{name}(a: {t}, b: {t}) {{\n\
             try {{ let r: {result} = {name}(a, b); println(\"{name}\", a, b, r); }}\n\
             catch (e) {{ println(\"{name}\", a, b, \"error\"); }} }}"
        )
        .unwrap();
    }
    for method in METHODS {
        writeln!(
            source,
            "fn t_explicit_{method}(a: {t}, b: {t}) {{\n\
             let w: {t} = a.wrapping_{method}(b); let s: {t} = a.saturating_{method}(b);\n\
             println(\"{method}\", a, b, w, s); }}"
        )
        .unwrap();
    }
    let mut values = vec![min, min + 1, 0, 1, 2, 7, max - 1, max];
    if min < 0 {
        values.extend([-1, -2]);
    }
    let mut calls = String::new();
    // One function for each pair, as programs have.
    for (n, (a, b)) in values
        .iter()
        .flat_map(|a| values.iter().map(move |b| (*a, *b)))
        .enumerate()
    {
        write!(source, "fn p{n}() {{").unwrap();
        write!(calls, "p{n}(); ").unwrap();
        for (name, _) in OPERATORS {
            let result = expected(ty, name, a, b).unwrap_or("error".to_string());
            write!(source, " t_{name}({a}, {b});").unwrap();
            writeln!(output, "{name} {a} {b} {result}").unwrap();
        }
        for method in METHODS {
            let exact = match *method {
                "add" => a + b,
                "sub" => a - b,
                // The low 64 bits stay right.
                _ => a.wrapping_mul(b),
            };
            let wrapped = (exact - min).rem_euclid(max - min + 1) + min;
            let saturated = match *method {
                "mul" => a.checked_mul(b).unwrap_or(max).clamp(min, max),
                _ => exact.clamp(min, max),
            };
            write!(source, " t_explicit_{method}({a}, {b});").unwrap();
            writeln!(output, "{method} {a} {b} {wrapped} {saturated}").unwrap();
        }
        source.push_str(" }\n");
    }
    writeln!(source, "fn main() {{ {calls}}}\nmain();").unwrap();
    (source, output)
}

fn check(name: &'static str, min: i128, max: i128) {
    let (source, output) = program(&IntType { name, min, max });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("program.adesh");
    std::fs::write(&path, source).unwrap();
    let adesh = || Command::new(env!("CARGO_BIN_EXE_adesh"));
    let mut runs = Vec::new();
    for engine in ["--backend=interpreter", "--njit", "--adesh-njit"] {
        let mut run = adesh();
        run.args(["run", engine, "--quiet"]).arg(&path);
        runs.push((engine, run));
    }
    for opt in ["-O0", "-O2"] {
        let executable = dir.path().join(format!("program{opt}.exe"));
        let build = adesh()
            .args(["build", opt, "-o"])
            .args([&executable, &path])
            .output()
            .unwrap();
        assert!(
            build.status.success(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        runs.push((opt, Command::new(executable)));
    }
    for (engine, mut run) in runs {
        let result = run.output().unwrap();
        let printed = String::from_utf8_lossy(&result.stdout);
        let lines = |text: &str| -> Vec<String> {
            let lines = text.lines().map(str::trim_end);
            lines.filter(|l| !l.is_empty()).map(String::from).collect()
        };
        let (printed, output) = (lines(&printed), lines(&output));
        let wrong: Vec<_> = printed
            .iter()
            .zip(&output)
            .filter(|(p, o)| p != o)
            .collect();
        assert!(
            wrong.is_empty() && printed.len() == output.len(),
            "{name} {engine}: {} of {} lines, (printed, expected): {:#?}",
            printed.len(),
            output.len(),
            &wrong[..wrong.len().min(10)]
        );
        assert!(result.status.success(), "{name} {engine}");
    }
}

macro_rules! integer_types {
    ($($name:ident)*) => {
        $(#[test]
        fn $name() {
            check(stringify!($name), $name::MIN.into(), $name::MAX.into());
        })*
    };
}

integer_types!(i8 i16 i32 i64 u8 u16 u32 u64);
