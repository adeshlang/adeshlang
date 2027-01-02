//! Values without a static type in compiled programs: what a variable, an
//! argument or a field holds is what the program stored, and a place that is
//! declared as a number never holds anything else.

use std::process::{Command, Output};

fn adesh() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_adesh"));
    command.env("NO_COLOR", "1");
    command
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace("\r\n", "\n")
}

fn build(source: &str, opt: &str, dir: &std::path::Path) -> (Output, std::path::PathBuf) {
    let program = dir.join("program.adesh");
    std::fs::write(&program, source).unwrap();
    let executable = dir.join(format!("program{opt}{}", std::env::consts::EXE_SUFFIX));
    let build = adesh()
        .args(["build", opt, "-o"])
        .args([&executable, &program])
        .output()
        .unwrap();
    (build, executable)
}

/// The interpreter and compiled code print the same, and it contains `sample`.
fn engines_agree(source: &str, sample: &str) {
    let dir = tempfile::tempdir().unwrap();
    let mut expected = None;
    for opt in ["-O0", "-O2"] {
        let (build, executable) = build(source, opt, dir.path());
        assert!(build.status.success(), "{opt}: {}", text(&build.stderr));
        let expected = expected.get_or_insert_with(|| {
            let run = adesh()
                .args(["run", "--backend=interpreter", "--quiet"])
                .arg(dir.path().join("program.adesh"))
                .output()
                .unwrap();
            assert!(run.status.success(), "{}", text(&run.stderr));
            text(&run.stdout)
        });
        assert!(expected.contains(sample), "interpreter: {expected}");
        let run = Command::new(&executable).output().unwrap();
        assert_eq!(&text(&run.stdout), expected, "{opt}: {}", text(&run.stderr));
        assert!(run.status.success(), "{opt}: {:?}", run.status);
    }
}

/// Structs that become one variable per field, and ones that must not.
#[test]
fn local_structs() {
    engines_agree(
        r#"
struct P { x: i64; y: i64; };
struct M { a: u8; f: f64; ok: bool; };
struct N { p: P; k: i64; };
fn say(n: i64): i64 { println("say", n); return n; }
fn id(x) { return x; }
fn sum(p: P): i64 { return p.x + p.y; }
fn make(n: i64): P { let r = P { x: n, y: n + 1 }; r.x = r.x * 2; return r; }
fn local(n: i64): i64 {
  let p = P { y: say(2), x: say(1) };
  let i = 0;
  while (i < n) { p.x = p.x + i; p.y = p.y - p.x; i = i + 1; }
  return p.x * 1000 + p.y;
}
fn shadow(): i64 {
  let p = P { x: 1, y: 2 };
  { let p = P { x: 10, y: 20 }; p.x = 11; println(p.x); }
  return p.x;
}
fn loops(): i64 {
  let t = 0;
  for (i in 0..4) { let q = P { x: i, y: 1 }; q.x = q.x + q.y; t = t + q.x; }
  return t;
}
fn cap(): i64 { let c = P { x: 1, y: 2 }; let g = () => { return c.x + 1; }; c.x = 5; return g() + c.y; }
fn small() {
  let m = M { a: 250, f: 1.5, ok: true };
  try { for (i in 0..10) { m.a = m.a + 1; } } catch (e) { println("range", m.a); }
  m.f = m.f / 2.0; m.ok = m.f > 1.0;
  if (m.ok) { println("yes"); } else { println("no", m.f); }
  m.f = 3; println(m.f / 2.0);
  try { m.f = id("z"); } catch (e) { println("kept", m.f); }
  try { let z = M { a: id(256), f: 1.0, ok: false }; println(z.a); } catch (e) { println("literal"); }
  try { let z = M { a: id(256), f: 1.0, ok: false }; println(z); } catch (e) { println("literal"); }
}
fn aliasing() {
  let a = P { x: 1, y: 2 }; let b = a; b.x = 9; println(b.x);
  let np = P { x: 3, y: 4 }; let n = N { p: np, k: 5 }; n.p.x = 7; println(n.p.x + n.k);
  let e0 = P { x: 1, y: 1 }; let arr = [e0]; let e = P { x: 6, y: 6 }; arr.push(e); println(arr[1].x);
  let d = P { x: 1, y: 1 }; defer { println("defer", d.x); } d.x = 4;
  let s = P { x: 1, y: 2 }; println(sum(s)); println(s);
  const c = P { x: 8, y: 9 }; println(c.x + c.y);
}
println(local(5)); println(shadow()); println(loops()); println(cap()); small(); aliasing();
let m = make(4); println(m.x, m.y);
"#,
        "say 2\nsay 1\n10977\n11",
    );
}

/// A variable without a type keeps what each assignment stored.
#[test]
fn untyped_variables() {
    engines_agree(
        r#"
fn id(x) { return x; }
fn pick(c: bool) {
  let v = null;
  if (c) { v = 2.5; }
  println(v);
  let w = null;
  if (c) { w = 7; } else { w = "s"; }
  println(w);
  let u = id(1);
  if (c) { u = 1.5; } else { u = 'c'; }
  println(u);
  let z = null; for (i in 0..3) { println(z ?? "none"); if (i == 0) { z = "s"; } }
}
fn set(p, c: bool) { if (c) { p = 2.5; } println(p); p = true; println(p); return p; }
pick(true); pick(false);
println(set(1, true)); println(set("k", false));
let g = id(4); g = 0.5; println(g);
"#,
        "2.5\n7\n1.5\nnone",
    );
}

/// Booleans and characters stay what they are in untyped parameters.
#[test]
fn untyped_arguments() {
    engines_agree(
        r#"
fn id(x) { return x; }
fn show(x) { println(x); if (x) { println("T"); } else { println("F"); } return !x; }
println(id(false)); println(show(true)); println(show(false)); println(id(1 < 2) == true); println(id('c')); println([id(true), id(false)]);
let f = (x) => { return x; }; println(f(1.5));
fn both(a, b) { return a && b; } println(both(true, false)); println(both(1, true));
fn cnt(flag, n) { if (flag == false) { return n; } return n + 1; } println(cnt(false, 1), cnt(true, 1));
"#,
        "false\ntrue\nT\nfalse",
    );
}

/// A place declared as a number takes a value without a static type only if it
/// holds such a number.
#[test]
fn typed_variables_check_untyped_values() {
    engines_agree(
        r#"
fn id(x) { return x; }
fn takes(n: i64) { println(n); }
fn narrow(x: u8) { println(x); }
fn main() {
  for (k in 0..5) {
    let v = id(null);
    if (k == 1) { v = 2.0; }
    if (k == 2) { v = true; }
    if (k == 3) { v = "7"; }
    if (k == 4) { v = 1.5; }
    try { let a: i64 = v; println(k, a); } catch (e) { println(k, "let"); }
    try { takes(v); } catch (e) { println(k, "arg"); }
  }
  try { narrow(id(300)); } catch (e) { println("arg range"); }
  try { let f: f64 = id("x"); println(f); } catch (e) { println("float"); }
}
main();
"#,
        "0 let\n0 arg\n1 2\n2",
    );
}

/// The same for array elements and struct fields.
#[test]
fn typed_parts_check_untyped_values() {
    engines_agree(
        r#"
struct Q { a: i64; f: f64; };
fn id(x) { return x; }
fn main() {
  let a: [i64] = [1, 2];
  try { a.push(id("x")); println(a[2]); } catch (e) { println("push"); }
  try { a[0] = id(1.5); println(a[0]); } catch (e) { println("store"); }
  let q = Q { a: 1, f: 2.5 };
  try { q.a = id("s"); println(q.a); } catch (e) { println("field"); }
  try { q.f = id("s"); println(q.f); } catch (e) { println("ffield"); }
  try { let r = Q { a: id("s"), f: 1.5 }; println(r.a); } catch (e) { println("literal"); }
  let u: u64 = 18446744073709551615;
  let w: u64 = id(u);
  println(w);
  let v = id(null); v = true; println(v);
}
main();
"#,
        "push\nstore\nfield\nffield",
    );
}

/// `??` tests for null, not for zero.
#[test]
fn null_coalescing() {
    engines_agree(
        r#"
fn id(x) { return x; }
fn say(s: string): string { println("eval", s); return s; }
println(id(0) ?? 5); println(id(null) ?? 5); println(id(false) ?? 5); println(id("") ?? 5);
println(id("a") ?? say("b")); println(id(null) ?? say("c"));
let n: i64 = 3; println(n ?? 4); println(null ?? 1.5); println(id(null) ?? 2.5); println(id(1.5) ?? 2.5);
let o = {a: 1, z: null}; println(o.a ?? 9); println(o.z ?? 9); println(o["q"] ?? "no");
let h = null; h ??= 4; println(h); h ??= 5; println(h);
"#,
        "0\n5\nfalse\n",
    );
}

#[test]
fn a_field_refuses_a_value_of_another_type() {
    let dir = tempfile::tempdir().unwrap();
    for store in ["q.a = 1.5", "q.a += 1.5", "q.a = \"x\"", "q.u = 300"] {
        let source = format!(
            "struct Q {{ a: i64; u: u8; }};\nfn main() {{ let q = Q {{ a: 7, u: 1 }}; {store}; println(q.a); }}\nmain();\n"
        );
        let (build, _) = build(&source, "-O0", dir.path());
        let output = text(&build.stdout) + &text(&build.stderr);
        assert!(!build.status.success(), "{store}: {output}");
        assert!(output.contains("assigning to field"), "{store}: {output}");
    }
}

/// Conversions release the handles they read, also when they fail.
#[test]
fn conversions_leave_no_handles() {
    let work = [
        r#"let v = null; v = 0.3;"#,
        r#"let v = id(0.1); v = 0.3; v = 0.7;"#,
        r#"let a: f64 = id(0.1); a = id(0.7);"#,
        r#"n = id(9000000000000); n = id(n);"#,
        r#"let t = takes(id(i), id(0.1)) + give(0.1);"#,
        r#"let a = local(0.1);"#,
        r#"let s = id(null) ?? "longer than five";"#,
        r#"let s = id("longer than five") ?? id("longer than six");"#,
        r#"let s = id(null) ?? 0.1;"#,
        r#"let u = id("zz long text here");"#,
        r#"let p = P { x: id(3), f: id(0.1) }; println(p.x);"#,
        r#"let p = P { x: 3, f: 0.1 }; p.f = id(0.2); println(p.f);"#,
        r#"let p = P { x: id(3), f: id(0.1) }; println(p);"#,
        r#"let arr: [f64] = [0.5]; arr.push(id(0.1)); arr[0] = id(0.9);"#,
        r#"try { let bad: i64 = id("long text again"); println(bad); } catch (e) { n = 1; }"#,
        r#"try { let r = P { x: id("long text again"), f: 0.1 }; println(r); } catch (e) { n = 3; }"#,
        r#"try { throw "long enough text"; } catch (e) { n = 3; }"#,
        r#"println(id(0.1), id(true));"#,
        r#"id(0.1);"#,
        r#"let arr: [i64] = [1]; try { println(arr[9]); } catch (e) { n = 1; }"#,
        r#"try { let bad: i64 = id(1.5); println(bad); } catch (e) { n = 1; }"#,
        r#"try { n = n / (i - i); } catch (e) { n = 1; }"#,
        r#"let c = new C(0.1); println(c.m(0.3));"#,
        r#"let c = new C("a longer text"); println(c.m("another longer one"));"#,
        r#"let s = add(id("a longer text"), "another one"); let t = add(0.1, 0.7); println(s, t);"#,
        r#"try { add(id("a longer text"), id(null)); sub("some longer text", 1); } catch (e) { n = 2; }"#,
        r#"let c = 0; for (k in 0..id(2.5)) { c += id(k); } println(c, id(2.75) as i64);"#,
        r#"let a = [0.1, "a longer text", 3]; for (x in a) { println(x); } println(a.length);"#,
        r#"let s = "a long start " + i; s = s + id("more text") + 0.1 + "x"; println(s);"#,
        r#"let d = {"a": 0.1}; d["a"] = "a longer text"; d["a longer key"] = d["a"]; println(d["a longer key"], d["b"]);"#,
        r#"let d = {}; let k = id("a longer key"); d[k] = 0.1; d[k + i] = id(0.7); println(d[k], d[k + i]);"#,
        r#"let a = [0.1, 0.7].map(fn(x) { return x + 1; }); let b = ["longer than this"].filter(fn(x) { return true; }); println(a, b);"#,
        r#"let o = {length: "a longer text"}; println(size(o), size([0.1, 0.2]));"#,
    ];
    let mut source = String::from(
        r#"
extern "C" fn aot_live_handles() -> i64;
struct P { x: i64; f: f64; };
class C { let v = 0; constructor(v) { this.v = v; } fn m(a) { return a; } }
fn id(x) { return x; }
fn add(a, b) { return a + b; }
fn sub(a, b) { return a - b; }
fn size(x) { return x.length; }
fn give(x): f64 { return x; }
fn local(x): f64 { let y = x; return y; }
fn takes(n: i64, f: f64): f64 { return f + n; }
"#,
    );
    let mut main = String::new();
    for (k, body) in work.iter().enumerate() {
        source += &format!("fn work{k}(i: i64) {{ let n: i64 = 0; {body} }}\n");
        main += &format!(
            "work{k}(1); before = aot_live_handles(); for (i in 0..20) {{ work{k}(i); }}\n\
             println(\"left\", {k}, aot_live_handles() - before);\n"
        );
    }
    source += &format!("fn main() {{ let before: i64 = 0;\n{main} }}\nmain();\n");
    let dir = tempfile::tempdir().unwrap();
    let (build, executable) = build(&source, "-O2", dir.path());
    assert!(build.status.success(), "{}", text(&build.stderr));
    let run = Command::new(&executable).output().unwrap();
    assert!(run.status.success(), "{}", text(&run.stderr));
    let left: Vec<_> = text(&run.stdout)
        .lines()
        .filter(|line| line.starts_with("left "))
        .map(str::to_string)
        .collect();
    let none: Vec<_> = (0..work.len()).map(|k| format!("left {k} 0")).collect();
    assert_eq!(left, none);
}

/// The instructions of one round of the first loop of `function`, as long as no
/// check fails: conditional branches fall through, others are taken.
#[cfg(target_arch = "x86_64")]
fn loop_round<'a>(assembly: &'a str, function: &str) -> Vec<&'a str> {
    let mut lines: Vec<_> = assembly.lines().map(str::trim).collect();
    let start = lines
        .iter()
        .position(|line| *line == format!("{function}:"));
    lines.drain(..=start.unwrap());
    // Labels are only unique in a function.
    if let Some(end) = lines
        .iter()
        .position(|line| line.ends_with(':') && !line.starts_with(".L"))
    {
        lines.truncate(end);
    }
    let find = |label: &str| lines.iter().position(|line| *line == format!("{label}:"));
    // The first label that this path comes back to starts the loop.
    let round_from = |head: usize| {
        let label = lines[head].strip_suffix(':')?;
        let mut round = Vec::new();
        let mut at = head + 1;
        while at < lines.len() && round.len() < 500 {
            let line = lines[at];
            if line == "ret" {
                return None;
            }
            round.push(line);
            if line.rsplit(' ').next() == Some(label) {
                return Some(round);
            }
            at = match line.strip_prefix("jmp ") {
                Some(target) => find(target)?,
                None => at + 1,
            };
        }
        None
    };
    let round = (0..lines.len()).find_map(round_from);
    round.unwrap_or_else(|| panic!("no loop in {function}"))
}

/// Every instruction of a typed array access has an encoding on each target.
#[test]
fn typed_arrays_compile_for_other_targets() {
    let source = r#"
fn bump(a: [i64], n: i64): i64 {
    a.push(n);
    for (i in 0..n) { a[i] = a[i] + 1; }
    return a[0] + a.len();
}
fn main() { let a: [i64] = [1, 2]; println(bump(a, 3)); }
main();
"#;
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, source).unwrap();
    for target in [
        "aarch64-unknown-linux-gnu",
        "riscv64gc-unknown-linux-gnu",
        "aarch64-apple-darwin",
        "x86_64-apple-darwin",
        "x86_64-pc-windows-msvc",
    ] {
        for opt in ["-O0", "-O2"] {
            let build = adesh()
                .args(["build", opt, "--emit=obj", "--target", target, "-o"])
                .args([&dir.path().join("program.o"), &program])
                .output()
                .unwrap();
            let output = text(&build.stdout) + &text(&build.stderr);
            assert!(build.status.success(), "{target} {opt}: {output}");
        }
    }
}

/// Loops over typed arrays and local structs stay out of the runtime.
#[cfg(target_arch = "x86_64")]
#[test]
fn hot_loops_call_no_runtime_function() {
    let source = r#"
struct P { x: i64; y: i64; };
fn fill(n: i64): [i64] {
    let a: [i64] = [];
    for (i in 0..n) { a.push(i); }
    return a;
}
fn sum(a: [i64], n: i64): i64 {
    let s: i64 = 0;
    for (i in 0..n) { s = s + a[i]; }
    return s;
}
fn scale(a: [f64], n: i64): f64 {
    for (i in 0..n) { a[i] = a[i] * 0.5; }
    return a[0];
}
fn update(n: i64): i64 {
    let p = P { x: 1, y: 2 };
    for (i in 0..n) { p.x = p.x + i; p.y = p.y ^ p.x; }
    return p.y;
}
fn largest<T>(a: [T]): T {
    let m: T = a[0];
    for (let i = 1; i < a.length; i++) { if (a[i] > m) { m = a[i]; } }
    return m;
}
fn mask(a: [u8], n: i64): i64 {
    let s: i64 = 0;
    for (i in 0..n) { a[i] = a[i] ^ 85; s = s + (a[i] as i64); }
    return s;
}
fn cross_out(a: [bool], n: i64): bool {
    for (i in 0..n) { a[i] = !a[i]; }
    return a[0];
}
fn total(a: [i32], n: i64): i64 {
    let s: i64 = 0;
    for (i in 0..n) { s = s + (a[i] as i64); }
    return s;
}
fn dot(a: [[f64]], b: [[f64]], i: i64, n: i64): f64 {
    let s = 0.0;
    for (k in 0..n) { s = s + a[i][k] * b[k][i]; }
    return s;
}
fn clamp(x: i64, low: i64, high: i64): i64 {
    if (x < low) { return low; }
    if (x > high) { return high; }
    return x + 1;
}
fn helped(n: i64): i64 {
    let s: i64 = 0;
    for (i in 0..n) { s = s + clamp(i, 2, 5) * clamp(s, 0, 9); }
    return s;
}
fn letters(s: string, n: i64): i64 {
    let k: i64 = 0;
    for (i in 0..n) { if (s[i] == "a") { k = k + 1; } }
    return k;
}
fn items(a: [i64]): i64 {
    let s: i64 = 0;
    for (x in a) { if (x > 2) { s = s + x; } }
    return s;
}
fn characters(t: string): i64 {
    let k: i64 = 0;
    for (c in t) { if (c == "a" || c == "e") { k = k + 1; } }
    return k;
}
fn text(n: i64): string {
    let s = "";
    for (i in 0..n) { s = s + "a"; }
    return s;
}
fn smooth(a: [[i64]], i: i64): i64 {
    for (let k = 1; k < a[i].length; k++) { a[i][k] = a[i - 1][k] + a[i][k - 1]; }
    return a[i][1];
}
fn main() {
    let a = fill(10);
    let f: [f64] = [1.0, 2.0];
    println(sum(a, 10), scale(f, 2), update(5), largest(a), largest(f));
    let b: [u8] = [1, 2]; let c: [bool] = [true, false]; let d: [i32] = [-1, 5];
    let m: [[f64]] = [[1.0, 2.0], [3.0, 4.0]]; let g: [[i64]] = [[1, 2], [3, 4]];
    println(dot(m, m, 0, 2), smooth(g, 1), helped(9));
    println(letters(text(9), 9));
    println(items(a), characters(text(9)));
    println(mask(b, 2), cross_out(c, 2), total(d, 2));
}
main();
"#;
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    let output = dir.path().join("program.s");
    std::fs::write(&program, source).unwrap();
    let build = adesh()
        .args(["build", "-O2", "--emit=asm", "-o"])
        .args([&output, &program])
        .output()
        .unwrap();
    assert!(build.status.success(), "{}", text(&build.stderr));
    let assembly = std::fs::read_to_string(&output).unwrap();
    let functions = [
        "fill",
        "sum",
        "scale",
        "update",
        "mask",
        "cross_out",
        "total",
        "dot",
        "smooth",
        "helped",
        "letters",
        "items",
        "characters",
        "text",
    ];
    let instances = ["largest__of_i64", "largest__of_f64"];
    for function in functions.into_iter().chain(instances) {
        let round = loop_round(&assembly, function);
        assert!(
            !round.iter().any(|line| line.starts_with("call")),
            "{function}: {round:#?}"
        );
    }
}

#[test]
fn the_boxing_report_names_what_leaves_registers() {
    let source = r#"
fn sum(n: i64): i64 { let s: i64 = 0; for (i in 0..n) { s = s + i; } return s; }
fn join(n: i64): string { let t = ""; for (i in 0..n) { t = t + "x"; } return t; }
enum E { A(v), B }
fn once(e) { return match e { E.A(v) => v, _ => 0 }; }
print(sum(4), join(3), once(E.A(1)));
"#;
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, source).unwrap();
    let build = adesh()
        .args(["build", "-O2", "--emit-boxing-report", "-o"])
        .args([&dir.path().join("program"), &program])
        .output()
        .unwrap();
    assert!(build.status.success(), "{}", text(&build.stderr));
    let report = text(&build.stdout).to_string();
    // The lines about a function, up to the next one.
    let about = |function: &str| -> Vec<String> {
        report
            .lines()
            .skip_while(|line| *line != format!("{function}:"))
            .skip(1)
            .take_while(|line| line.starts_with(' '))
            .map(str::to_string)
            .collect()
    };
    assert!(about("sum").is_empty(), "{report}");
    let in_loop = |line: &String| line.contains("in a loop: a string");
    assert!(about("join").iter().any(in_loop), "{report}");
    let once = about("once");
    assert!(once.iter().any(|line| line.contains("an enum value")));
    assert!(
        !once.iter().any(|line| line.contains("in a loop")),
        "{report}"
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn direct_declared_integer_calls_return_words() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("calls.adesh");
    let output = dir.path().join("calls.s");
    std::fs::write(
        &program,
        r#"
        fn step(n: i64): i64 { return n + 1; }
        fn twice(n: i64): i64 { return step(step(n)); }
        fn main() { print(twice(40)); }
    "#,
    )
    .unwrap();
    let build = adesh()
        .args(["build", "-O0", "--emit=asm", "-o"])
        .args([&output, &program])
        .output()
        .unwrap();
    assert!(build.status.success(), "{}", text(&build.stderr));
    let assembly = std::fs::read_to_string(output).unwrap();
    assert!(assembly.contains("step"));
    assert!(!assembly.contains("aot_unbox"), "{assembly}");
}

/// Loops over typed numbers keep them out of the heap.
#[test]
fn loop_temporaries_are_not_boxed() {
    for (name, body) in [
        (
            "float",
            "let x = 1.0; for (i in 0..9) { let y = (x + 2.0 / x) * 0.5; x = y; } print(x);",
        ),
        (
            "nested",
            "let s = 0; for (i in 0..9) { for (j in 0..9) { let d = i - j; s = s + d * d; } } print(s);",
        ),
        (
            "largest",
            "let m = 0; for (i in 0..9) { let r = (i * 5) % 7; if (r > m) { m = r; } } print(m);",
        ),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("program.adesh");
        std::fs::write(&program, format!("fn main() {{ {body} }}")).unwrap();
        let build = adesh()
            .args(["build", "-O2", "--emit-boxing-report", "-o"])
            .args([&dir.path().join("program"), &program])
            .output()
            .unwrap();
        assert!(build.status.success(), "{}", text(&build.stderr));
        let report = text(&build.stdout);
        assert!(!report.contains("in a loop"), "{name}:\n{report}");
    }
}
