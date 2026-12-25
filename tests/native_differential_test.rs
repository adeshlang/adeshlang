//! Random programs give the same output on the interpreter and as compiled
//! executables at every optimization level.
//!
//! The seeds are fixed. When one fails, fix the cause and add the seed to
//! `REGRESSION_SEEDS`; `ADESH_DIFF_SEEDS=100..140` tries other ones.

use std::fmt::Write as _;
use std::path::Path;
use std::process::{Command, Output};

/// Seeds that once found a difference.
const REGRESSION_SEEDS: &[u64] = &[30];
const SEEDS: std::ops::Range<u64> = 1..4;

struct Generator {
    state: u64,
    /// The integer variables in scope.
    ints: Vec<String>,
    names: usize,
    loops: usize,
    /// Whether the statement being written is inside a loop.
    in_loop: bool,
    /// Whether an error in the statement being written is caught in the same
    /// function.
    in_try: bool,
    /// The number of the function being written, which can call earlier ones.
    function: usize,
}

impl Generator {
    /// SplitMix64.
    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }

    fn name(&mut self) -> String {
        self.names += 1;
        format!("v{}", self.names)
    }

    fn int(&mut self, depth: usize) -> String {
        if depth == 0 || self.below(4) == 0 {
            return if self.below(3) == 0 {
                let literal = self.pick(&[
                    "0", "1", "2", "3", "7", "(-1)", "(-5)", "8", "64", "100", "1000003",
                ]);
                // The interpreter widens `i64 op literal` when it overflows and
                // compiled code raises an error. [`agree`] cannot see that when
                // the error is caught, so these are `i64` too.
                if self.in_try {
                    format!("({literal} as i64)")
                } else {
                    literal.to_string()
                }
            } else {
                let i = self.below(self.ints.len());
                self.ints[i].clone()
            };
        }
        match self.below(17) {
            0..=6 => {
                let op = self.pick(&["+", "+", "-", "-", "*", "*", "&", "|", "^"]);
                self.binary(op, depth - 1)
            }
            7 | 8 => {
                let op = self.pick(&["/", "%"]);
                self.binary(op, depth - 1)
            }
            9 => {
                let condition = self.condition(depth - 1);
                // Both arms are `i64`, not literals of different types.
                let (a, b) = (self.int(depth - 1), self.int(depth - 1));
                format!("({condition} ? a + {a} : b - {b})")
            }
            10 => format!("xs[{} % 6]", self.int(depth - 1)),
            11 => {
                // Seven is outside the array until something is pushed twice.
                let mask = self.pick(&["3", "3", "5", "7"]);
                format!("xs[({} & {mask})]", self.int(depth - 1))
            }
            12 => format!(
                "grid[({} & 1)][({} & 1)]",
                self.int(depth - 1),
                self.int(depth - 1)
            ),
            13 => format!(
                "((a + {} & 65535) << ({} & 15))",
                self.pick(&["0", "1", "77"]),
                self.int(depth - 1)
            ),
            14 => format!("(({} + b) >> ({} & 15))", self.int(depth - 1), self.int(0)),
            15 if self.function > 0 => {
                let callee = self.below(self.function);
                format!("h{callee}({}, b, acc)", self.value(depth - 1))
            }
            _ => {
                let variable = self.below(self.ints.len());
                let (a, b) = (self.ints[variable].clone(), self.int(depth - 1));
                format!("({a} - {b})")
            }
        }
    }

    fn binary(&mut self, op: &str, depth: usize) -> String {
        let (mut a, b) = (self.int(depth), self.int(depth));
        // The interpreter computes on untyped numbers, which are inexact above
        // 2^53, when there are only literals.
        if !(a.clone() + &b).contains(char::is_alphabetic) {
            let variable = self.below(self.ints.len());
            a = self.ints[variable].clone();
        }
        format!("({a} {op} {b})")
    }

    /// An integer expression that is not a bare variable: the ownership check
    /// counts storing one of those as a move.
    fn value(&mut self, depth: usize) -> String {
        let value = self.int(depth);
        if self.ints.contains(&value) {
            format!("{value} + 0")
        } else {
            value
        }
    }

    fn condition(&mut self, depth: usize) -> String {
        let op = self.pick(&["<", "<=", ">", ">=", "==", "!="]);
        let simple = format!("{} {op} {}", self.int(depth), self.int(depth));
        match self.below(5) {
            0 if depth > 0 => {
                let join = self.pick(&["&&", "||"]);
                format!("({simple} {join} {})", self.condition(depth - 1))
            }
            1 => format!("!({simple})"),
            _ => format!("({simple})"),
        }
    }

    fn block(&mut self, out: &mut String, indent: usize, depth: usize) {
        let visible = self.ints.len();
        for _ in 0..1 + self.below(3) {
            self.statement(out, indent, depth);
        }
        self.ints.truncate(visible);
    }

    fn statement(&mut self, out: &mut String, indent: usize, depth: usize) {
        let pad = "    ".repeat(indent);
        match self.below(if depth == 0 { 9 } else { 14 }) {
            0 | 1 => {
                let (name, value) = (self.name(), self.value(2));
                writeln!(out, "{pad}let {name}: i64 = {value};").unwrap();
                self.ints.push(name);
            }
            2 => writeln!(out, "{pad}acc = acc ^ {};", self.int(2)).unwrap(),
            3 => {
                let (index, value) = (self.int(1), self.value(2));
                writeln!(out, "{pad}xs[({index} & 3)] = {value};").unwrap();
            }
            4 => {
                let value = self.int(2);
                writeln!(out, "{pad}f = f * 0.5 + {value};").unwrap();
            }
            5 => writeln!(out, "{pad}xs.push({});", self.value(1)).unwrap(),
            6 => {
                let (row, column) = (self.int(1), self.int(1));
                let value = self.value(1);
                writeln!(out, "{pad}grid[({row} & 1)][({column} & 1)] = {value};").unwrap();
            }
            7 if self.in_loop => {
                let leave = self.pick(&["break", "continue"]);
                writeln!(out, "{pad}if {} {{ {leave}; }}", self.condition(1)).unwrap();
            }
            8 if self.below(3) == 0 => {
                let condition = self.condition(1);
                writeln!(out, "{pad}if {condition} {{ throw \"stop\"; }}").unwrap();
            }
            7 | 8 => writeln!(out, "{pad}acc = acc + {};", self.int(1)).unwrap(),
            9 => {
                writeln!(out, "{pad}try {{").unwrap();
                let outer = std::mem::replace(&mut self.in_try, true);
                self.block(out, indent + 1, depth - 1);
                self.in_try = outer;
                writeln!(out, "{pad}}} catch (e) {{").unwrap();
                self.block(out, indent + 1, depth - 1);
                writeln!(out, "{pad}}}").unwrap();
            }
            10 => {
                // The handler and the code after it need values from before.
                self.loops += 1;
                let name = format!("i{}", self.loops);
                let (count, callee) = (2 + self.below(9), self.below(self.function));
                let step = self.pick(&["1", "1", "2"]);
                writeln!(
                    out,
                    "{pad}let {name}: i64 = 0;\n{pad}while {name} < {count} {{\n\
                     {pad}    try {{ acc = acc + h{callee}({name}, b, acc); }} \
                     catch (e) {{ acc = acc ^ ({name} + {count}); }}\n\
                     {pad}    {name} = {name} + {step};\n{pad}}}"
                )
                .unwrap();
            }
            11 => {
                writeln!(out, "{pad}if {} {{", self.condition(1)).unwrap();
                self.block(out, indent + 1, depth - 1);
                writeln!(out, "{pad}}} else {{").unwrap();
                self.block(out, indent + 1, depth - 1);
                writeln!(out, "{pad}}}").unwrap();
            }
            _ => {
                self.loops += 1;
                let name = format!("i{}", self.loops);
                let count = 1 + self.below(6);
                writeln!(out, "{pad}let {name}: i64 = 0;").unwrap();
                writeln!(out, "{pad}while {name} < {count} {{").unwrap();
                // Advanced first, so that every path makes progress.
                writeln!(out, "{pad}    {name} = {name} + 1;").unwrap();
                self.ints.push(name);
                let outer = std::mem::replace(&mut self.in_loop, true);
                self.block(out, indent + 1, depth - 1);
                self.in_loop = outer;
                self.ints.pop();
                writeln!(out, "{pad}}}").unwrap();
            }
        }
    }

    fn program(seed: u64) -> String {
        let mut g = Generator {
            state: seed,
            ints: Vec::new(),
            names: 0,
            loops: 0,
            in_loop: false,
            in_try: false,
            function: 0,
        };
        let mut out = String::new();
        for k in 0..20 {
            // A small function that throws for some arguments.
            writeln!(
                out,
                "fn h{k}(p: i64, q: i64, r: i64) -> i64 {{\n    if (p & 7) == {} {{ throw \"h\"; }}\n    \
                 return (p {} q) {} (r & {});\n}}",
                g.below(8),
                g.pick(&["+", "-", "^", "|"]),
                g.pick(&["+", "-", "&"]),
                g.below(100)
            )
            .unwrap();
            g.function = k + 1;
            g.ints = vec!["a".into(), "b".into(), "acc".into()];
            writeln!(out, "fn f{k}(a: i64, b: i64) -> i64 {{").unwrap();
            writeln!(out, "    let xs: [i64] = [a, b, 3, 4, 5, 6];").unwrap();
            writeln!(out, "    let acc: i64 = 1;\n    let f: f64 = 0.5;").unwrap();
            writeln!(out, "    let grid: [[i64]] = [[a, 1], [2, b]];").unwrap();
            // More values than registers, alive until the end of the function.
            let kept: Vec<String> = (0..g.below(18)).map(|_| g.name()).collect();
            for (i, name) in kept.iter().enumerate() {
                writeln!(out, "    let {name}: i64 = a - {i};").unwrap();
            }
            g.ints.extend(kept.iter().cloned());
            for _ in 0..5 {
                g.statement(&mut out, 1, 2);
            }
            for name in &kept {
                writeln!(out, "    acc = acc ^ {name};").unwrap();
            }
            writeln!(
                out,
                "    print(xs, f > 0.0);\n    print(grid);\n    print(f);\n    return acc;\n}}"
            )
            .unwrap();
            // The engines word some errors differently.
            for (a, b) in [
                ("3", "4"),
                ("-7", "2"),
                ("0", "0"),
                ("4611686018427387903", "-3"),
            ] {
                writeln!(
                    out,
                    "try {{ print({k}, f{k}({a}, {b})); }} catch (e) {{ print({k}, \"error\"); }}"
                )
                .unwrap();
            }
        }
        out
    }
}

fn adesh() -> Command {
    Command::new(env!("CARGO_BIN_EXE_adesh"))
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
    if !build.status.success() {
        return build;
    }
    Command::new(exe).output().unwrap()
}

/// Whether the outputs agree. Lines that hold just a float are compared as
/// numbers, because executables print whole ones as `4.0` and not as `4`.
fn agree(a: &str, b: &str) -> bool {
    let same_float = |a: &str, b: &str| matches!((a.parse::<f64>(), b.parse::<f64>()), (Ok(a), Ok(b)) if a == b || (a.is_nan() && b.is_nan()));
    let same = |a: &[&str], b: &[&str]| {
        a.len() == b.len() && a.iter().zip(b).all(|(a, b)| a == b || same_float(a, b))
    };
    let (a, b) = (calls(a), calls(b));
    a.len() == b.len()
        && a.iter().zip(&b).enumerate().all(|(i, (a, b))| {
            // The interpreter widens `i64 op literal` when it overflows, where
            // compiled code raises the error of the language reference. Only
            // the last call for each function has an argument that large.
            let overflowed = i % 4 == 3 && matches!(b[..], [line] if line.ends_with(" error"));
            same(a, b) || overflowed
        })
}

/// The lines that each call printed. The last one is the number of the function
/// with its result.
fn calls(output: &str) -> Vec<Vec<&str>> {
    let mut calls = vec![Vec::new()];
    for line in output.lines() {
        calls.last_mut().unwrap().push(line);
        if line.contains(' ') && !line.starts_with('[') {
            calls.push(Vec::new());
        }
    }
    calls
}

fn check(seed: u64) -> Result<(), String> {
    let source = Generator::program(seed);
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, &source).unwrap();
    let run = |mode: &str| {
        let output = match mode {
            "interpreter" => adesh()
                .args(["run", "--backend=interpreter", "--quiet"])
                .arg(&program)
                .output()
                .unwrap(),
            opt => build_and_run(&program, dir.path(), opt),
        };
        let clean = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_string();
        (
            output.status.success(),
            clean(&output.stdout),
            clean(&output.stderr),
        )
    };
    let modes = ["interpreter", "-O0", "-O1", "-O2", "-O3"];
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = modes
            .map(|mode| {
                scope.spawn({
                    let run = &run;
                    move || run(mode)
                })
            })
            .into();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    // A program that only fails, or never does, would compare little.
    let ends = |error: bool| {
        let calls = calls(&results[0].1);
        let last = calls.iter().filter_map(|call| call.last());
        last.filter(|line| line.ends_with(" error") == error)
            .count()
    };
    if ends(false) < 20 || ends(true) == 0 {
        return Err(format!(
            "seed {seed}: {} calls return and {} fail on the interpreter\n{source}\n{}",
            ends(false),
            ends(true),
            results[0].1
        ));
    }
    for (i, (mode, result)) in modes.iter().zip(&results).enumerate() {
        if !result.0 || !agree(&results[0].1, &result.1) || (i > 1 && result.1 != results[1].1) {
            return Err(format!(
                "seed {seed}: {mode} differs from the interpreter\n--- program\n{source}\n\
                 --- interpreter\n{}\n--- {mode}\n{}\n{}",
                results[0].1, result.1, result.2
            ));
        }
    }
    Ok(())
}

#[test]
fn random_programs_agree_with_the_interpreter() {
    let seeds = match std::env::var("ADESH_DIFF_SEEDS") {
        Ok(range) => {
            let (from, to) = range.split_once("..").expect("FROM..TO");
            from.parse().unwrap()..to.parse().unwrap()
        }
        Err(_) => SEEDS,
    };
    let failures: Vec<String> = REGRESSION_SEEDS
        .iter()
        .copied()
        .chain(seeds.filter(|seed| !REGRESSION_SEEDS.contains(seed)))
        .filter_map(|seed| check(seed).err())
        .collect();
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
