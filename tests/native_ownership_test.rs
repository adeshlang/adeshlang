//! Compiled code owns the values it makes: each is released once, also when an
//! exception, `return`, `break` or `continue` leaves the code that made it, and
//! never while a variable still holds it.

use std::path::Path;
use std::process::{Command, Output};

fn adesh() -> Command {
    Command::new(env!("CARGO_BIN_EXE_adesh"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .replace("\r\n", "\n")
        .trim()
        .to_string()
}

fn build_and_run(source: &str, opt: &str, dir: &Path) -> Output {
    let program = dir.join(format!("program{opt}.adesh"));
    let exe = dir.join(format!("program{opt}{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&program, source).unwrap();
    let build = adesh()
        .arg("build")
        .arg(&program)
        .arg(opt)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "build {opt} failed:\n{}\n{}",
        text(&build.stdout),
        text(&build.stderr)
    );
    Command::new(&exe).output().unwrap()
}

/// The interpreter and executables must print `expected`.
#[track_caller]
fn assert_prints(source: &str, expected: &str) {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("program.adesh");
    std::fs::write(&program, source).unwrap();
    let run = adesh()
        .args(["run", "--backend=interpreter", "--quiet"])
        .arg(&program)
        .output()
        .unwrap();
    assert_eq!(text(&run.stdout), expected, "interpreter");
    for opt in ["-O0", "-O2"] {
        let run = build_and_run(source, opt, dir.path());
        assert_eq!(text(&run.stdout), expected, "{opt}: {}", text(&run.stderr));
        assert!(run.status.success(), "{opt}: {:?}", run.status);
    }
}

const DECLARATIONS: &str = r#"
extern "C" fn aot_live_handles() -> i64;
class P {
    let name: string = "";
    let items = [];
    constructor(n: string) { this.name = n; this.items = [1, 2]; }
    fn add(v: int) { this.items.push(v); return this.items.len(); }
    fn label() -> string { return this.name + ":" + str(this.items.len()); }
}
fn build(i: int) -> string {
    let s = "item number long " + str(i);
    if i % 3 == 0 { return s; }
    s = s + " (not a multiple of three)";
    return s;
}
fn pick(a, b, c) { if c { return a; } return b; }
fn risky(i: int) {
    let big = "some longer text " + str(i);
    if i % 2 == 0 { throw "failure text number " + str(i); }
    return big;
}
fn use(a: string, b: int) -> int { return a.len() + b; }
"#;

/// Repeating each body, which may use `i`, must not add live handles.
#[track_caller]
fn assert_flat(bodies: &[&str]) {
    assert_flat_with("", bodies);
}

/// [`assert_flat`] with more declarations.
#[track_caller]
fn assert_flat_with(declarations: &str, bodies: &[&str]) {
    let mut source = format!("{DECLARATIONS}{declarations}\nlet before = 0; let after = 0;\n");
    let mut expected = String::new();
    for (n, body) in bodies.iter().enumerate() {
        source.push_str(&format!(
            "fn work{n}(i: int) {{ {body} }}\n\
             for i in 0..10 {{ work{n}(i); }}\n\
             unsafe {{ before = aot_live_handles(); }}\n\
             for i in 0..300 {{ work{n}(i); }}\n\
             unsafe {{ after = aot_live_handles(); }}\n\
             print({n}, after - before);\n"
        ));
        expected.push_str(&format!("{n} 0\n"));
    }
    let dir = tempfile::tempdir().unwrap();
    for opt in ["-O0", "-O2"] {
        let run = build_and_run(&source, opt, dir.path());
        assert_eq!(
            text(&run.stdout),
            expected.trim(),
            "{opt}: {}",
            text(&run.stderr)
        );
    }
}

#[test]
fn a_returned_value_outlives_its_scope() {
    assert_prints(
        r#"
fn id(x: [i64]): [i64] { return x; }
fn pick(c: bool): [i64] { let a = [1, 2]; let b = [3, 4]; return c ? a : b; }
fn mk() { let a = [5, 6]; return () => { return a.len(); }; }
fn main() {
    let s = "hello world";
    let c = s[1];
    if (true) { let t = c; print(t); }
    let q = "abcdefgh";
    q = q + "ijklmnop";
    if (true) { let t = q; print(t); }
    print(pick(true));
    print(pick(false));
    print(id([9, 9]));
    let f = mk();
    print(f());
    let w = [1];
    if (true) { let v = id(w); print(v); }
    print(w);
}
main();"#,
        "e\nabcdefghijklmnop\n[1, 2]\n[3, 4]\n[9, 9]\n2\n[1]\n[1]",
    );
}

#[test]
fn elements_can_be_assigned_from_their_own_array() {
    assert_prints(
        r#"
let a = [[1, 2], [3, 4], [5, 6]];
a[0] = a[1];
a[1][0] = 9;
print(a);
let w = ["abcdefghijk", "lmnopqrstuv"];
w[0] = w[1];
w[1] = w[0] + "!";
print(w);
let n: [int] = [1, 2, 3];
n[0] = n[2];
n[n[1]] = n[0] * 10;
print(n);
let m = [["long string one", "x"], ["long string two", "y"]];
let t = m[0];
m[0][0] = "changed string";
print(t, m);
fn self_store() { let s = [[0], [1]]; s[0] = [len(s), s[1][0]]; s[1] = s[0]; s[0][0] = 7; print(s); }
self_store();"#,
        "[[3, 4], [9, 4], [5, 6]]\n[\"lmnopqrstuv\", \"lmnopqrstuv!\"]\n[3, 2, 30]\n\
         [\"long string one\", \"x\"] [[\"changed string\", \"x\"], [\"long string two\", \"y\"]]\n\
         [[7, 1], [2, 1]]",
    );
}

#[test]
fn an_assigned_parameter_does_not_release_the_value_of_its_caller() {
    assert_prints(
        r#"
fn change(s: string, a: [i64]) {
    s = s + " changed in the callee";
    a = [7, 8];
    a.push(9);
    print(s, a);
}
fn main() {
    for i in 0..3 {
        let s = "a string of the caller " + str(i);
        let a = [i, 2];
        change(s, a);
    }
}
main();"#,
        "a string of the caller 0 changed in the callee [7, 8, 9]\n\
         a string of the caller 1 changed in the callee [7, 8, 9]\n\
         a string of the caller 2 changed in the callee [7, 8, 9]",
    );
}

#[test]
fn values_and_strings_do_not_accumulate() {
    assert_flat(&[
        "let s = build(i); let t = s + \"abc\"; let u = t == s; let c = t[3];",
        "let s = \"\"; for j in 0..10 { s = s + \"abc\" + str(j); } let p = s.split(\"c\");",
        "let z = i % 2 == 0 ? build(2) : build(3); let y = 0.1 * i; let x = [y, 0.3];",
        "let o = { a: build(i), b: [1, 2, i] }; let d = {\"k\": build(i)}; let e = d[\"k\"];",
    ]);
}

#[test]
fn containers_do_not_accumulate() {
    assert_flat(&[
        "let xs = [build(i), \"second long word\"]; let q = pick(xs, [build(1)], i % 2 == 0);",
        "let g = [[1, 2], [3, 4]]; g[0][1] = i; g[1].push(3); let r = g[1].pop();",
        "let xs = [\"first long word\"]; let ys = xs.map((s) => s + \" and more text\");",
        "use(build(i), use(build(i), 2)); build(i); [build(i)];",
    ]);
}

#[test]
fn objects_and_closures_do_not_accumulate() {
    assert_flat(&[
        "let p = new P(build(i)); p.add(i); let l = p.label();",
        r#"let p = new P(build(i)); let n = 0; if p.name == null { n = 1; } if null != p.name { n = 2; }"#,
        r#"let c = new P(build(i)); let p = new P(c); p.items = c; let q = new P(p);"#,
        r#"let p = new P(new P(build(i))); if p.name == null { return; } let q = p.name.name; p.name = null;"#,
        "let k = [1, 2, 3]; let f = (a: int) => a + k[0]; let r = 0; r = r + f(1);",
    ]);
}

#[test]
fn shared_instances_do_not_accumulate() {
    assert_flat(&[
        r#"let xs = [new P(build(i)), new P("b")]; let q = xs.slice(0, 1); q[0].name = build(1); for p in xs { p.name = "c"; }"#,
        r#"let o = { k: new P(new P(build(i))) }; let p = o.k.name; p.name = "d"; let d = {"k": p}; let q = d["k"];"#,
        r#"let xs = [new P("a")]; let at = xs.indexOf(new P("a")); let same = xs[0] == xs[0]; xs[0] = new P("b"); xs.clear();"#,
        r#"let h = new P(new P([1])); h.name.name.push(3); let c = h.name; c.name.push(4); let n = h.name.name.len();"#,
        r#"let s = build(i); let t = s.repeat(2).padStart(200, "*").trimEnd(); let u = t.chars(); let v = t.reverse();"#,
        r#"try { let xs = [new P(build(i))]; xs.nosuch(); } catch (e) { let m = e; }"#,
    ]);
}

#[test]
fn enum_values_release_what_they_carry() {
    assert_flat(&[
        r#"let s = Some(build(i)); let t = s.value; let u = s.tag; s = None(); let e = Some(build(1)) == s;"#,
        r#"let n = match Some(build(i)) { Some(t) => t.len(), None => 0 };"#,
        r#"let t = match Some(Ok(build(i))) { Some(Ok("a")) => "x", Some(Ok(t)) => t, Some(Err(t)) => t + "!", _ => "" };"#,
        r#"let xs = [Some([build(i)]), None()]; for x in xs { let y = match x { Some(v) => v[0], None => build(2) }; }"#,
        r#"let o = { k: Err(new P(build(i))) }; let p = o.k; let q = p.value.name; p.value = build(3);"#,
        r#"try { let r = match Some(build(i)) { Some(t) => risky(i) + t, None => "" }; } catch (e) { }"#,
        r#"let s = build(i); let t = match s { "a" => 1, x => x.len() }; let u = match i % 9 { 1 => s, 2 => "b", 3 => build(3), 4 => "d", _ => s };"#,
    ]);
}

#[test]
fn leaving_early_releases_what_was_made() {
    assert_flat(&[
        "for j in 0..5 { let s = build(j); if j == 1 { continue; } let t = build(j); \
         if j == 3 { break; } }",
        "let xs = [\"first long word\", \"second long word\"]; \
         for x in xs { let y = x + \"!\"; if y.len() > 3 { return; } }",
        "try { let r = use(build(i), use(risky(i), 1)); } catch (e) { let m = e; }",
        "try { let r = [build(i), risky(i), build(i)]; } catch (e) { }",
    ]);
}

#[test]
fn builtin_methods_do_not_accumulate() {
    assert_flat(&[
        r#"let s = build(i); let n = len(build(i)) + build(i).len(); let q = s.toUpperCase().slice(0, 4);"#,
        r#"let a = [3, 1, 2]; a.sort(); a.reverse(); let b = a.slice(0, 2); let c = a.concat(b); a.insert(1, 5); a.remove(0); a.clear();"#,
        r#"let a = [build(1), build(2)]; let j = a.join(","); let k = a.indexOf(build(1)); let h = a.includes(build(2));"#,
        r#"let a = [[build(1)], [build(2)]]; for r in a { for v in r { let w = v; } } a[0] = a[1]; let z = a[0][0];"#,
        r#"let d = {"a": 1}; d["b"] = build(i); let k = d.keys(); let v = d["b"];"#,
        r#"let t = (build(i), [1, 2]); let (x, y) = t; let w = y[0];"#,
        r#"let p = new P("x"); p.name = build(i); p.name = p.name + "!"; let q = p.name; p.items = [build(1)];"#,
    ]);
}

#[test]
fn nested_values_do_not_accumulate() {
    assert_flat(&[
        r#"let m = match i % 3 { 0 => build(1), 1 => "abc def ghi", _ => build(2) }; let q = m;"#,
        r#"let k = 0; let f = () => { k = k + 1; return build(k); }; f(); let z = f();"#,
        r#"let x: [f64] = [1.5, 2.5]; let y = x.map((v) => v * 2.0); let s = 0.0; for v in y { s = s + v; } let r = x.reduce((a, b) => a + b, 0.0);"#,
        r#"let s = `value ${build(i)} and ${i}`; let r = s.replace("value", "text"); let t = r.trim();"#,
        r#"let f = (s: string) => { let g = () => s + "!"; return g(); }; let u = f(build(i));"#,
        r#"let a = "ab"; a = a + build(i); a = build(2); let c = a ?? "none"; c = "x";"#,
        r#"let o = { n: { m: build(i) } }; let v = o.n.m; o.n.m = build(2); let w = { ...o, z: 1 };"#,
    ]);
}

/// An element access must not depend on the length of the array: with a copy
/// per access this program takes minutes.
#[test]
fn large_containers_are_changed_in_place() {
    // The interpreter does copy here, so it does not run this one.
    let dir = tempfile::tempdir().unwrap();
    let run = build_and_run(
        r#"
class Box { let items: [i64] = []; }
let a: [i64] = [];
for i in 0..200000 { a.push(i); }
for i in 0..200000 { a[i] = a[i] * 2; }
let sum = 0;
for i in 0..200000 { sum = sum + a[i]; }
print(sum);
let b = new Box();
for i in 0..100000 { b.items.push(i); }
for i in 0..100000 { b.items[i] = b.items[i] + 1; }
print(b.items[99999], b.items.len());
"#,
        "-O2",
        dir.path(),
    );
    assert_eq!(text(&run.stdout), "39999800000\n100000 100000");
}

/// The elements of these arrays and objects have no static type.
#[test]
fn untyped_elements_become_words_where_a_type_is_declared() {
    assert_prints(
        r#"
class P { let v: int = 0; constructor(x: int) { this.v = x; } fn get(): int { return this.v; } fn set(x: int) { this.v = x; } }
fn id(x: int): int { return x + 1; }
fn half(x: f64): f64 { return x / 2.0; }
fn yes(b: bool): int { if b { return 1; } return 0; }
fn cond(n: int, k: bool): int { let xs = [n, 20, 30]; return k ? xs[1] : xs[2]; }
fn flag(n: int): bool { let xs = [n > 0, false]; return xs[0]; }
fn fl(n: int): f64 { let xs = [n * 1.5, 2.5]; return xs[0]; }
fn w(n: int) {
    let xs = [n, 20, 30];
    print(id(xs[1]));
    let t: int = 5; t = xs[2]; print(t + 1);
    t += xs[1]; print(t);
    let p = new P(xs[1]); print(p.get()); p.set(xs[2]); print(p.get() + 1);
    let ys: [int] = [1, 2]; ys[0] = xs[2]; ys.push(xs[1]); print(ys, ys[0] + ys[2]);
    let s = 0; for v in xs { s = s + v; } print(s);
    for i in 0..xs[0] { print("i", i); if i > 3 { break; } }
    if xs[0] == 1 && xs[1] > 5 { print("ok"); }
    let k = xs[1]; print(k * 2, xs[k - 19]);
    print(yes(xs[0] == 1), xs[1] % 3, -xs[1], xs[1] & 6);
    let fs = [n * 1.5, 2.5]; print(half(fs[0]), fs[0] + 1);
    let bs = [n > 0, n > 5]; print(yes(bs[0]), yes(bs[1])); if bs[1] { print("bad"); }
    let g = (q: int) => { let zs = [q, 7]; return zs[1]; }; print(g(1) + 1);
    let m = match n { 1 => xs[1], _ => xs[2] }; print(m + 1);
    print(cond(1, true) + 1, cond(1, false), flag(1), fl(2));
    let o = { a: n }; let r: int = o.a; print(r + 1, id(o.a));
}
fn fo(n: int): int { let o = { a: n, b: 20 }; return o.b; }
fn mm(n: int): int { let xs = [n, 2, 3]; return xs.pop(); }
fn dd(n: int): int { let d = {"k": n}; return d["k"]; }
fn an(n: int): int { let f = () => n + 1; return f(); }
w(1); print(fo(1) + 1, mm(1) + 1, dd(4) + 1, an(1));
"#,
        "21\n\
         31\n\
         50\n\
         20\n\
         31\n\
         [30, 2, 20] 50\n\
         51\n\
         i 0\n\
         ok\n\
         40 20\n\
         1 2 -20 4\n\
         0.75 2.5\n\
         1 0\n\
         8\n\
         21\n\
         21 30 true 3.0\n\
         2 2\n\
         21 4 5 2",
    );
}

/// Leaving by an exception runs the defers before it releases the variables
/// they use.
#[test]
fn a_deferred_statement_can_use_the_variables_of_its_function() {
    assert_prints(
        r#"
fn work(n: int): int {
    let xs = [n, 20, 30];
    let name = "a longer name " + str(n);
    defer { print("defer", xs[0] + xs[1], name); }
    if n > 1 { throw "failed"; }
    return xs[2];
}
try { print(work(1)); print(work(2)); } catch (e) { print("caught", e); }
"#,
        "defer 21 a longer name 1\n30\ndefer 22 a longer name 2\ncaught failed",
    );
}

/// A borrow is the address of a variable, not the handle in it.
#[test]
fn a_borrowed_array_is_read_through_its_variable() {
    assert_prints(
        r#"
fn third(): int {
    let data = [10, 20, 30];
    let r = &data;
    return r[2] + r[0];
}
fn main() {
    let data = [10, 20, 30];
    println(third());
    let names = ["a", "b"];
    let q = &names;
    println(q[1]);
    let fl = [1.5, 2.5];
    let g = &fl;
    println(g[1]);
    let grid = [[1, 2], [3, 4]];
    let h = &grid;
    println(h[1][0]);
    println(data[2]);
}
main();
"#,
        "40\nb\n2.5\n3\n30",
    );
}

/// The interpreter does not run this program.
#[test]
fn executables_change_and_measure_an_array_through_its_borrow() {
    let source = r#"
fn main() {
    let data = [10, 20, 30];
    let i = 1;
    {
        let m = &mut data;
        m[i] = 99;
        m.push(5);
    }
    let shared = &data;
    println(shared.len());
    println(data[1]);
    println(data.len());
    let grid = [[1, 2], [3, 4]];
    {
        let g = &mut grid;
        g[1][0] = 8;
    }
    println(grid[1][0]);
}
main();
"#;
    let dir = tempfile::tempdir().unwrap();
    for opt in ["-O0", "-O2"] {
        let run = build_and_run(source, opt, dir.path());
        assert_eq!(text(&run.stdout), "4\n99\n4\n8", "{opt}");
        assert!(run.status.success(), "{opt}: {:?}", run.status);
    }
}

/// Constants moved out of the loop, and the loop's variables, have their
/// values in the handler and after it.
#[test]
fn a_loop_keeps_its_values_when_a_call_in_it_throws() {
    let source = r#"
fn leaf(n: int): int {
    if n % 2 == 0 { throw n + 100; }
    return n + 1;
}
fn middle(n: int): int {
    try { return leaf(n); } catch (e) { throw e; }
}
fn main() {
    let sum = 0;
    let i = 0;
    while i < 20 {
        try { sum = sum + middle(i); } catch (e) { sum = sum + i + 100; }
        i = i + 1;
    }
    println(i);
    println(sum);
}
main();
"#;
    assert_prints(source, "20\n1200");
    let dir = tempfile::tempdir().unwrap();
    for opt in ["-O1", "-O3"] {
        let run = build_and_run(source, opt, dir.path());
        assert_eq!(text(&run.stdout), "20\n1200", "{opt}");
    }
}

/// The Cranelift engine has no addresses of variables. It used to write to a
/// copy and print the old value.
#[test]
fn the_cranelift_jit_rejects_a_mutable_borrow() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("borrow.adesh");
    let source = "fn main() { let n = 1; { let r = &mut n; *r = 5; } println(n); }\nmain();\n";
    std::fs::write(&program, source).unwrap();
    let run = Command::new(env!("CARGO_BIN_EXE_adesh"))
        .args(["run", "--njit", "--quiet"])
        .arg(&program)
        .output()
        .unwrap();
    let message = String::from_utf8_lossy(&run.stderr);
    assert!(!run.status.success(), "{message}");
    assert!(
        message.contains("mutable borrows are not supported"),
        "{message}"
    );
}

/// A container that a closure changes is read out of a shared cell, and a
/// change used to stay in the copy.
#[test]
fn a_change_of_an_array_that_a_closure_shares_is_kept() {
    assert_prints(
        r#"
fn main() {
    let a: [i64] = [3, 1, 2];
    a[1] = 55;
    println(a[1]);
    a.sort();
    println(a[0]);
    a = [7, 8];
    let change = () => { a[0] = 1; return a[0]; };
    println(change());
    println(a.len());
}
main();
"#,
        "55\n2\n1\n2",
    );
}

const TYPED_ARRAYS: &str = r#"
fn fill(n: i64): [i64] {
    let a: [i64] = [];
    for (i in 0..n) { a.push(i * 2); }
    return a;
}
fn bump(a: [i64]): [i64] { a[0] = a[0] + 100; a.push(7); return a; }
fn total(xs: [f64]): f64 {
    let s = 0.0;
    for (i in 0..xs.len()) { s = s + xs[i]; }
    return s;
}
fn main() {
    let first = fill(5);
    println(first, first[-1]);
    let a = bump(first);
    println(a, a.len());
    for (i in [6, 99, -7]) {
        try { println(a[i]); } catch (e) { println("no read"); }
    }
    for (i in [6, -1]) {
        try { a[i] = 1; } catch (e) { println("no write"); }
    }
    let f: [f64] = [1.5, 2.5];
    f.push(0.1);
    println(f);
    f[0] = 3.25;
    println(total(f));
    let empty = fill(0);
    println(empty.len(), empty.length);
    try { println(empty[0]); } catch (e) { println("empty"); }
    a.sort();
    println(a, a[0]);
    a[0] = 5;
    println(a);
    for (k in 0..3) { let t: [i64] = [k]; t.push(k); println(t[1]); }
    a = fill(2);
    println(a[1], a.len());
}
main();
"#;

/// Inline access, the runtime's general functions and errors on one array.
#[test]
fn typed_arrays_change_storage_without_changing_values() {
    assert_prints(
        TYPED_ARRAYS,
        "[0, 2, 4, 6, 8] 8\n[100, 2, 4, 6, 8, 7] 6\nno read\nno read\nno read\n\
         no write\nno write\n[1.5, 2.5, 0.1]\n5.85\n0 0\nempty\n[2, 4, 6, 7, 8, 100] 2\n\
         [5, 4, 6, 7, 8, 100]\n0\n1\n2\n2 2",
    );
}

#[test]
fn structs_that_leave_their_function_are_released() {
    let source = "struct Q { x: f64, n: i64 }
struct L { a: Q, s: string }
fn make(i: i64): Q { return Q { x: 1.5, n: i }; }
fn bad(i: i64): i64 { if (i % 2 == 0) { throw \"even\"; } return i; }
fn odd(i: i64): Q { return Q { x: 0.5, n: bad(i) }; }
fn part(i: i64): L { return L { s: \"text number \" + i, a: odd(i) }; }
";
    let bodies = [
        "let q = make(i); q.n = q.n + 1; return q.n;",
        "let l = L { a: make(i), s: \"some longer text \" + i }; l.a.n = 4; return l.a.n;",
        "let xs = [make(i), make(2)]; xs[0].n = 8; xs.push(make(3)); return xs[2].n;",
        "try { let l = part(i); l.s = \"other text\"; } catch (e) { return 1; }",
        "if (make(i) == make(3)) { return 1; }",
        "let q = make(i); let f = fn() { return q.n; }; return f();",
    ];
    assert_flat_with(source, &bodies);
}

#[test]
fn joined_and_compared_text_is_released() {
    assert_flat(&[
        "let t = \"n\" + i + 9223372036854775807; return t.length;",
        "let t = 9223372036854775807 + \" and more text \" + 0.1 + i; return t.length;",
        "let w = [\"a word that is longer\", \"b\" + i]; \
         if (w[0] == \"a word that is longer\" && w[1] != w[0]) { return w[1].length; }",
    ]);
}

#[test]
fn shared_parameters_and_texts_are_released() {
    assert_flat(&[
        "let g = fn(s: string) { let h = fn() { s = s + \"longer text\"; return 0; }; h(); h(); return s.length; }; return g(\"some text \" + i);",
        "let v = \"a literal that is long\"; let s = fn(x) { v = x; return 0; }; s(\"another long text \" + i); return v.length;",
        "let n = i; let s = fn(x) { n = x; return 0; }; s(9223372036854775807); return n;",
        "let n = i; let s = fn(x) { n = x; return 0; }; s(i); return n;",
        "let g = fn(s: string) { let h = fn() { s = s + \"longer text\"; return 0; }; h(); return s; }; return g(\"some text \" + i).length;",
    ]);
}

#[test]
fn a_shared_number_takes_no_text() {
    // The type checker reads the variable as a number everywhere. The
    // interpreter does not need that and lets it change.
    let source = r#"
fn put(value): i64 {
    let v = 0;
    let set = fn(x) { v = x; return 0; };
    set(value);
    return v + 1;
}
try { print(put(4)); print(put("text")); } catch (e) { print("caught"); }
"#;
    let dir = tempfile::tempdir().unwrap();
    for opt in ["-O0", "-O2"] {
        let run = build_and_run(source, opt, dir.path());
        assert_eq!(text(&run.stdout), "5\ncaught", "{opt}");
    }
}

#[test]
fn big_integers_are_released() {
    assert_flat_with(
        "fn same(x) { return x; }",
        &[
            "let s = fn(x) { return 0; }; s(9223372036854775807); return 1;",
            "return same(9223372036854775807) == 1;",
            "let b = 9223372036854775807; let c = b + 1; b = c * 2; return 1;",
            "let b = 9223372036854775807; let a = [b + 1, -b]; return (\"\" + (b + 1 + 2)).length;",
        ],
    );
}

#[test]
fn payloads_of_enum_values_are_released() {
    assert_flat_with(
        "class Box { v; constructor(v) { this.v = v; } }",
        &[
            "let o = Some([i, 2]); let t = 0; match o { Some(v) => { t = v.length; let w = [v]; }, None => { t = 1; } } return t;",
            "let t = \"a\"; match Some(\"text \" + i) { Some(v) => { t = t + v; }, None => {} } return t.length;",
            "match Some(Some(\"abcdefgh\" + i)) { Some(Some(v)) => { let q = v + \"x\"; }, _ => {} } return 1;",
            "let b = new Box([i]); let o = Some(b); match o { Some(v) => { v.v.push(1); }, None => {} } return b.v.length;",
            "let r = 0; try { match Some(\"abcdefg\" + i) { Some(v) => { let z = [v, v]; throw \"bad\" + v; }, None => {} } } catch (e) { r = 1; } return r;",
        ],
    );
}

#[test]
fn generic_functions_release_what_they_hold() {
    assert_flat_with(
        r#"
fn same<T>(x: T): T { return x; }
fn wrap<T>(x: T): [T] { return [x]; }
fn again<T>(x: T, n: i64): T { if (n == 0) { return x; } return again(x, n - 1); }
fn largest<T>(a: [T]): T {
    let m: T = a[0];
    for (let i = 1; i < a.length; i++) { if (a[i] > m) { m = a[i]; } }
    return m;
}
fn second<A, B>(a: A, b: B): B { return b; }
"#,
        &[
            r#"let s = same("some longer text " + str(i));"#,
            r#"let a = wrap("some longer text " + str(i)); let n = a[0].len();"#,
            r#"let s = again("some longer text " + str(i), 3);"#,
            r#"let s = largest(["a longer text", "b longer text", "a third text"]);"#,
            r#"let s = second("a longer text " + str(i), [i, 2]);"#,
            r#"same(new P("some longer name"));"#,
            r#"try { same([1])[4]; } catch (e) { let m = e; }"#,
        ],
    );
}

#[test]
fn ordering_values_releases_them() {
    assert_flat_with(
        r#"
fn first(a: [string]) { return a[0] < a[1]; }
fn untyped(a) { return a[0] < a[1]; }
fn id(x) { return x; }
"#,
        &[
            r#"first(["a longer text", "b longer text"]);"#,
            r#"untyped(["a longer text", "b longer text"]); untyped([1, 2]);"#,
            r#"let b = "a longer text " + str(i) >= "b longer text " + str(i);"#,
            r#"let a = ["a longer text", 1.5]; id(a[0]) <= id("some other text");"#,
            r#"try { untyped(["some longer text", 1]); } catch (e) { let m = e; }"#,
        ],
    );
}

/// Compiled code counts the owners of what it reads from a field itself.
#[test]
fn fields_release_what_they_hold() {
    assert_flat_with(
        r#"
class A { x: i64; next; constructor(x) { this.x = x; this.next = null; } fn child() { return this.next; } }
class V { v; constructor(v) { this.v = v; } }
"#,
        &[
            "let a = new A(i); a.next = new A(1); let b = a.next; b.x = 4; let c = a.child(); if (a.next.next == null) { a.next = null; }",
            r#"let a = new V("a long text " + i); let t = a.v; a.v = new V(new A(2)); let z = a.v.v.x; a.v.v.next = a.v.v.next;"#,
            "let v = new V(new V(1)); v.v = v.v.v; let w = v.v; v.v = new V(null); let q = v.v == null;",
        ],
    );
}

/// An integer that does not fit in its handle needs memory, which was lost when
/// the loop took the number out.
#[test]
fn loops_release_large_integers() {
    assert_flat(&[
        "for (w in [9223372036854775807, true]) { let q = w; }",
        "for (w in [9223372036854775807 - i, 4]) { if (i == 3) { continue; } }",
    ]);
}

/// A function that changes a struct argument owns the copy it works on.
#[test]
fn copies_of_struct_arguments_are_released() {
    assert_flat_with(
        r#"
class Item { a; b; constructor(a, b) { this.a = a; this.b = b; } }
struct Holder { x: i64; item: Item; }
fn change(s: Holder) { s.x = 5; s.item = null; return s; }
fn untyped(s) { s.x++; let t = s; return t.x; }
fn fails(s: Holder) { s.x = 1; throw "x"; }
"#,
        &[
            "let q = new Item(i, i); let s = Holder { x: i, item: q }; \
             let t = change(s); let u = change(t).x;",
            "let q = new Item(i, i); let s = Holder { x: i, item: q }; \
             let r = untyped(s); untyped(s);",
            "let q = new Item(i, i); let s = Holder { x: i, item: q }; \
             try { fails(s); } catch (e) { }",
            "let q = new Item(i, 1.5); q.a++; q.b--; let y = q.a++; let z = q.b++;",
        ],
    );
}

/// Operands and results without static type.
#[test]
fn untyped_operators_release_their_operands() {
    assert_flat_with(
        "fn id(x) { return x; }",
        &[
            r#"let b = id("abcdefghi") || id("abcdefghi"); let c = id(0) && id("abcdefghi"); let e = id("abcdefghi") && id("abcdefghij");"#,
            r#"let f = 0.1 * i; let u = id("abcdefghi"); let a = u || f; let b = f && u; let c = i > 5 ? f : u; if (id("abcdefghi") && f) { let k = 1; } id(f) || u;"#,
            r#"let b = !id("abcdefghi"); let c = id("abcdefghi") ? 1 : 2; while (id("abcdefghi") && i > 1000) { }"#,
            r#"let q = id(8070450532247928839) + 0.0; let r = id(0.1) * 2.5; let s = id(0.3) < 1.5; let t = 0.1 + id(0.2); let v = id(0.1) == 0.1;"#,
            r#"let u = id("abcdefghi"); try { let k = u * 2.5; } catch (e) {} try { let k = id("abcdefghi") - 2.5; } catch (e) {}"#,
            r#"let a = id(0.1) + id(0.2); let k = -id(0.1); -id(0.2); let m = -(id(0.3) + 1);"#,
            r#"let d: i64 = 5764607523034234885; let x = id(d) & id(d); let y = id(d) | 1; let z = ~id(d); let q = id(d) & 255; let r = id(i) + id(2305843009213693952);"#,
            r#"try { let m = id("abcdefgh") & 3; } catch (e) {} try { let m = id("abcdefgh") | 3; } catch (e) {} try { let m = 1 << id("abcdefgh"); } catch (e) {}"#,
        ],
    );
}

#[test]
fn typed_storage_is_freed_with_its_array() {
    assert_flat(&[
        "let a: [u8] = [1, 2, 3]; for (let k = 0; k < 20; k++) { a.push(k as u8); a[k] = 7; }",
        "let b: [bool] = []; b.push(true); b[0] = !b[0]; let f: [f32] = [1.5]; f.push(f[0]);",
        "let m: [[f64]] = [[1.5], [2.5, 3.5]]; let t = 0.0; for (let k = 0; k < 9; k++) { t = t + m[k % 2][0]; m[1][k % 2] = t * 1.0; t = t + (m[k % 2].length as f64); } m.push([1.0]); m[0].push(t * 2.0); let r = m[1];",
        "let c: [[[i32]]] = [[[1], []], []]; let t = 0; for (let k = 0; k < 9; k++) { t = t + c[0][0][0] + c[1].length; } c[1] = [[5]]; t = t + c[1][0][0];",
    ]);
}

/// Closures that a conditional, an operator or an index expression passes on
/// were freed with the scope that made them.
#[test]
fn closures_live_as_long_as_what_holds_them() {
    assert_prints(
        r#"
fn pick(k: i64) {
    let f = fn(x) { return x + k; };
    let h = fn(x) { return x - k; };
    let g = k > 3 ? f : h;
    return g;
}
fn either(k: i64) {
    let f = fn(x) { return x * k; };
    let g = f ?? null;
    return g;
}
fn matched(k: i64) {
    let f = fn(x) { return x * 100 + k; };
    let g = match (k) { 1 => f, _ => f };
    return g;
}
let kept = [];
fn keep(f): i64 { kept.push(f); return 0; }
fn index(k: i64): i64 {
    let f = fn(x) { return x * 10 + k; };
    let a = [7, 8];
    return a[keep(f)];
}
fn pass(f) { return f; }
fn main() {
    let a = pick(5);
    let b = pick(2);
    let c = either(6);
    let d = matched(1);
    println(index(3));
    let k = 4;
    let e = pass(fn(x) { return x - k; });
    let junk = [];
    for (let i = 0; i < 50; i++) { junk.push("text " + i); }
    let f = kept[0];
    println(a(10));
    println(b(10));
    println(c(10));
    println(d(10));
    println(e(10));
    println(f(4));
}
"#,
        "7\n15\n8\n60\n1001\n6\n43",
    );
}

/// A function that captures nothing has one closure, and an argument that the
/// callee does not keep is freed with the scope of the call.
#[test]
fn functions_passed_as_arguments_leave_nothing() {
    let source = r#"
extern "C" fn adesh_rt_tracked_count() -> i64;
fn inc(x: i64): i64 { return x + 1; }
fn apply(f, x: i64): i64 { return f(x); }
fn twice(f, x: i64): i64 { return apply(f, apply(f, x)); }
fn fails(f, x: i64): i64 { if (x > 2) { throw "large"; } return f(x); }
fn main() {
    let before = 0;
    let after = 0;
    unsafe { before = adesh_rt_tracked_count(); }
    let total = 0;
    for (let i = 0; i < 100; i++) {
        let named = fn(x) { return x + i; };
        total = total + apply(inc, i) + apply(fn(x) { return x * 2; }, i);
        total = total + apply(named, 1) + twice(named, 1) + twice(fn(x) { return x - i; }, 1);
        try { total = total + fails(fn(x) { return x * i; }, i % 4); } catch (e) { total = total + 1; }
    }
    unsafe { after = adesh_rt_tracked_count(); }
    println(total);
    println(after - before);
}
"#;
    // The interpreter cannot call the C function.
    let dir = tempfile::tempdir().unwrap();
    for opt in ["-O0", "-O2"] {
        let run = build_and_run(source, opt, dir.path());
        assert_eq!(
            text(&run.stdout),
            "23950\n0",
            "{opt}: {}",
            text(&run.stderr)
        );
        assert!(run.status.success(), "{opt}: {:?}", run.status);
    }
}

/// Functions that keep, return and combine closures.
const CLOSURES: &str = r#"
class Btn {
    let cb = null;
    let label: string = "";
    constructor(f, l: string) { this.cb = f; this.label = l; }
    fn click(x: i64) { let c = this.cb; return c(x); }
}
struct Op { name: string, run: fn(i64) -> i64 }
fn typed(k: i64): fn(i64) -> i64 { return fn(x: i64): i64 { return x * k; }; }
fn compose(f, g) { return fn(x) { return g(f(x)); }; }
fn five(k: i64) { return fn(a, b, c, d, e) { return a + b + c + d + e + k; }; }
let slot = null;
fn replace_self(n: i64) {
    let text = "captured " + n;
    slot = fn(x) { slot = null; let junk = "x" + x; return text + junk; };
}
fn thrower(k: i64) { let t = "failed " + k; return fn(x) { if (x > 1) { throw t; } return x; }; }
"#;

/// A closure that is returned or stored lives as long as its last owner.
#[test]
fn returned_and_stored_closures_keep_what_they_captured() {
    let source = format!(
        "{CLOSURES}{}",
        r#"
fn round(i: i64) {
    let out = "";
    let b = new Btn(typed(i), "b" + i);
    out = out + b.click(3) + " ";
    let t: fn(i64) -> i64 = typed(5);
    out = out + t(i) + " ";
    let both = compose(typed(2), compose(fn(x) { return x + 1; }, typed(3)));
    out = out + both(i) + " ";
    let f = five(i);
    out = out + f(1, 2, 3, 4, 5) + " ";
    replace_self(i);
    let s = slot;
    out = out + slot(7) + " ";
    let d = { "a": typed(7), "b": compose(typed(2), typed(2)) };
    let da = d["a"];
    let db = d["b"];
    out = out + da(2) + " " + db(i) + " ";
    let m = [1, 2, 3].map(typed(i));
    out = out + m[2] + " ";
    let list = [typed(4), typed(6)];
    let r = [1, 2, 3].map(list[1]);
    out = out + r[1] + " ";
    let h = thrower(i);
    try { h(1); out = out + h(2); } catch (e) { out = out + e + " "; }
    try { thrower(i)(9); } catch (e) { out = out + e + " "; }
    let cond = i % 2 == 0 ? typed(1) : compose(typed(1), typed(10));
    out = out + cond(i) + " ";
    cond = typed(100);
    out = out + cond(1) + " ";
    out = out + (fn(x) { return x + i; })(1);
    return out;
}
fn main() {
    println(round(0)); println(round(3));
    let n = 0;
    for (let i = 0; i < 300; i++) { n = n + round(i).length; }
    println(n);
}
"#
    );
    assert_prints(
        &source,
        "0 0 3 15 captured 0x7 14 0 0 12 failed 0 failed 0 0 100 1\n\
         9 15 21 18 captured 3x7 14 12 9 12 failed 3 failed 3 30 100 4\n\
         23055",
    );
}

#[test]
fn returned_and_stored_closures_are_freed() {
    assert_flat_with(
        &CLOSURES.replace(
            "struct Op",
            "fn hold(f) { return fn(x) { return f; }; }\nstruct Op",
        ),
        &[
            r#"let b = new Btn(typed(i), "button number " + i); b.click(3);"#,
            "let t: fn(i64) -> i64 = typed(5); t(i);",
            "let both = compose(typed(2), compose(typed(4), typed(3))); both(i);",
            "let f = five(i); f(1, 2, 3, 4, 5);",
            r#"let d = { "a": typed(7) }; let da = d["a"]; da(2);"#,
            "let list = [typed(4), typed(6)]; let r = [1, 2, 3].map(list[1]);",
            "let r = [1, 2, 3].map(typed(i));",
            "let h = thrower(i); try { h(2); } catch (e) { }",
            "try { thrower(i)(9); } catch (e) { }",
            "let c = i % 2 == 0 ? typed(1) : typed(2); c(i); c = typed(100); c(1);",
            r#"let r = hold("a text that is long " + i);"#,
            "let k = 0; let inc = fn() { k = k + 1; return k; }; let l = [inc]; let g = l[0]; g();",
        ],
    );
}

const MODULE_VARIABLES: &str = r#"
class Box { let v = 0; constructor(v) { this.v = v; } fn get() { return this.v; } }
let gs = "";
let ga = [0];
let gu = null;
let gp = new Box(0);
let gd = {"k": 0};
let gf = null;
fn setu(v) { gu = v; }
fn swap(a, i) { ga = [i, i]; return a.length + a[0]; }
fn give() { return ga; }
fn fresh(i) { ga = [i]; return i; }
"#;

#[test]
fn a_module_variable_releases_what_it_held() {
    assert_flat_with(
        MODULE_VARIABLES,
        &[
            r#"gs = "a long text " + i; gs = gs + i; gs = gs + "x"; let c = gs[0];"#,
            "ga = [i, 2]; ga.push(3); ga[0] = 5; let x = ga[1];",
            r#"setu([i]); setu("s" + i); setu(1.5); setu(true); setu(new Box(i)); setu(null);"#,
            "setu(fn(x) { return x + i; });",
            "gp = new Box(i); let r = gp.v + gp.get(); gp.v = 3;",
            r#"gd = {"k": i}; gd["z"] = i; let r = gd["k"]; let c = gd; c["y"] = "v" + i;"#,
            "gf = fn(x) { return x + i; }; let r = gf(3);",
            "let r = swap(ga, i);",
            "let a = give(); a.push(1); let b = ga; b.push(2);",
            "for (v in ga) { ga = [i]; }",
            "ga[0] = fresh(i); ga.push(fresh(i));",
            "setu(1); gu++; ++gu; let z = gu++; setu(1.5); gu++;",
            r#"try { gs = "e" + i; throw gs; } catch (e) { setu(e); }"#,
            "setu(ga); ga = [i]; setu(gu);",
        ],
    );
}

#[test]
fn values_found_by_a_key_or_an_untyped_receiver_are_released() {
    assert_flat_with(
        "fn list(i) { return [i]; }\nfn dict(i) { return {\"k\": \"text \" + i}; }\n",
        &[
            "let a = list(i); a.push(1); let r = a.pop();",
            r#"let d = {"k": "text " + i}; let r = d["k"]; let key = "k"; let q = d[key];"#,
            r#"let r = dict(i)["k"]; let q = {"n1": 1.5}["n" + 1];"#,
        ],
    );
}

/// A function keeps the value it was given, and an expression the value it has
/// read, when a call gives the module variable another one.
#[test]
fn a_replaced_module_variable_stays_valid_where_it_is_in_use() {
    let source = r#"class P { let v = 0; constructor(v) { this.v = v; } fn get() { return this.v; } fn swap(i) { gp = new P(i); return this.v; } }
let gs = "first text that is long";
let ga = [1, 2, 3];
let gn = [[1], [2, 3]];
let gp = new P(1);
let gd = {"k": 5};
let gx = null;
let gf = 1.5;
let gi = 0;
let gc = null;
fn setx(v) { gx = v; }
fn news(i: int) { gs = "text number " + i; return i; }
fn newa(i: int): i64 { ga = [i, i + 1]; return i; }
fn newn(i: int): i64 { gn = [[i], [i]]; return i; }
fn swap(a, i: int) { newa(i); return a.length + a[0]; }
fn swaps(s, i: int) { news(i); return s + "/" + gs; }
fn hold(s: string, n: int) { return s.length + n; }
fn thrower(a, i: int) { newa(i); throw "t" + a[0]; }
fn main() {
    print(swap(ga, 7), ga);
    print(swaps(gs, 3), hold(gs, news(4)), gs);
    print(gs + news(5) + gs);
    ga[1] = newa(20); print(ga);
    ga.push(newa(30)); print(ga);
    gn[0][0] = newn(4); print(gn);
    gn[1].push(newn(6)); print(gn);
    gn[1].push(9); gn[0][0] = 8; print(gn, gn[1][1]);
    for (v in ga) { newa(v + 1); print(v); }
    print(ga);
    print(gp.swap(5), gp.v, gp.get());
    gp.v = 11; print(gp.v);
    gd = {"k": 6}; gd["z"] = 7; print(gd["k"], gd["z"]);
    setx("abc"); print(gx); setx(2.5); print(gx); setx(7); print(gx); setx(true); print(gx);
    setx([1, 2]); print(gx); setx(null); print(gx); setx(5000000000000000000); print(gx);
    try { thrower(ga, 50); } catch (e) { print(e, ga); }
    gs = "a"; for (let i = 0; i < 5; i++) { gs = gs + i; gs = gs + "-"; } print(gs, gs.length);
    let keep = gs; gs = gs + "x"; print(keep, gs);
    gf = 2; print(gf); gf = gf + 0.5; print(gf);
    gi = gi + 3; gi++; print(gi);
    let k = 4; gc = fn(x: int): int { return x + k; }; let c = gc; gc = fn(x: int): int { return x * k; }; print(c(3), gc(3));
    let b = ga; newa(60); print(b, ga);
}
main();
"#;
    let expected = r#"4 [7, 8]
first text that is long/text number 3 17 text number 4
text number 45text number 5
[20, 21]
[30, 31]
[[4], [4]]
[[6], [6]]
[[8], [6, 9]] 9
30
31
[32, 33]
1 5 5
11
6 7
abc
2.5
7
true
[1, 2]
null
5000000000000000000
t32 [50, 51]
a0-1-2-3-4- 11
a0-1-2-3-4- a0-1-2-3-4-x
2.0
2.5
4
7 12
[50, 51] [60, 61]"#;
    let dir = tempfile::tempdir().unwrap();
    for opt in ["-O0", "-O2"] {
        let run = build_and_run(source, opt, dir.path());
        assert_eq!(text(&run.stdout), expected, "{opt}: {}", text(&run.stderr));
        assert!(run.status.success(), "{opt}: {:?}", run.status);
    }
}

/// Results of `super.method()` and of methods whose class is known only at run
/// time, and instances that fill several slots.
#[test]
fn results_of_methods_and_large_instances_are_released() {
    assert_flat_with(
        r#"class A { let q = 1; fn f(): f64 { return 2.5; } fn h(): string { return "a text that is long"; } fn m() { return [1]; } fn g(): i64 { return 4611686018427387905; } }
class B { let q = 1; fn f(): i64 { return 4611686018427387905; } fn h() { return new A(); } fn m() { return null; } fn g(): bool { return true; } }
class C extends A { fn f(): f64 { return super.f(); } fn h(): string { super.h(); let t = super.h(); return super.h() + t; } fn m() { let l = super.m(); return super.m(); } }
class Big { let a = [1]; let b = "a text that is long"; let c = {}; let d1 = 1.5; let e = new A(); let f = null; let g = "another long text here"; let h = [2]; let i = -1; let j = null;
  constructor(i: int) { this.f = "text " + i; this.j = new C(); this.k = [i]; this.l = "more " + i; } }
struct Wide { a: string, b: int, c: string, d: f64, e: int, f: int, g: string, h: string }
fn wide(i: int): Wide { return Wide { a: "text " + i, b: i, c: "c", d: 1.5, e: 1, f: 2, g: "text g " + i, h: "text h " + i }; }
fn call(o) { let r = o.f(); o.h(); let s = o.h(); o.m(); let t = o.m(); return o.g(); }
"#,
        &[
            "call(new A()); call(new B()); call(new C());",
            "let c = new C(); let t = c.h(); c.h(); let l = c.m();",
            "let b = new Big(i); b.b = \"other text \" + i; b.l = [i]; b.a.push(i); b.j = b.e;",
            "let l = [new Big(i), new Big(i)]; l[0].f = l[1]; let k = l[0].f.k;",
            "let w = wide(i); w.h = \"changed \" + i; let v = w; let t = v.g + v.h;",
        ],
    );
}

/// The class of a receiver, or whether it is a container, may be known only at
/// run time, and fields can be read from what has no static type.
#[test]
fn untyped_receivers_and_parts_are_released() {
    assert_flat_with(
        r#"class A { let q = 1; fn f(): f64 { return 2.5; } fn h(): string { return "a text that is long"; } fn m() { return [1]; } fn g(): i64 { return 4611686018427387905; } fn n(): bool { return true; } }
class B { let q = 1; fn f(): i64 { return 4611686018427387905; } fn h() { return new A(); } fn m() { return null; } fn g(): bool { return true; } fn n() { return 1; } }
class Big { let a = [1]; let f = null; let k = null; constructor(i: int) { this.k = [i]; } }
fn f(o) { let r = o.f(); }
fn h(o) { let r = o.h(); }
fn m(o) { let r = o.m(); }
fn n(o) { let r = o.n(); }
fn h2(o) { o.h(); }
fn m2(o) { o.m(); }
fn g(o) { return o.g(); }
fn mb(): Big { return new Big(3); }
class G { let q = 1; fn get(k): f64 { return 1.5; } fn push(k) { return "x" + k; } fn slice(a, b) { return "x"; } fn length(): i64 { return 1; } }
class F { let q = 1; fn h() { return "x"; } fn sum(): f64 { return 1.0; } }
fn gt(o, k) { let r = o.get(k); return r; }
fn ps(o, k) { let r = o.push(k); return 1; }
fn sl(o) { let r = o.slice(0, 1); return r; }
fn sm(o) { let r = o.sum(); return r; }
fn un(x) { return x; }
"#,
        &[
            r#"f(new A());"#,
            r#"f(new B());"#,
            r#"h(new A());"#,
            r#"h(new B());"#,
            r#"m(new A());"#,
            r#"m(new B());"#,
            r#"n(new A());"#,
            r#"h2(new A());"#,
            r#"h2(new B());"#,
            r#"m2(new A());"#,
            r#"g(new A());"#,
            r#"g(new B());"#,
            r#"let r = g(new A());"#,
            r#"let l = [new Big(i), new Big(i)]; let k = l[0].k;"#,
            r#"let l = [new Big(i), new Big(i)]; l[0].f = l[1];"#,
            r#"let l = [new Big(i), new Big(i)]; l[0].f = l[1]; let k = l[0].f.k;"#,
            r#"let b = new Big(i); b.f = [i]; let k = b.f;"#,
            r#"let b = new Big(i); b.f = new Big(i); let k = b.f.k;"#,
            r#"let b = new Big(i); let c = new Big(i); b.f = c; let k = b.f; let m = k.k;"#,
            r#"let k = mb().k;"#,
            r#"let k = new Big(i).k;"#,
            r#"let r = gt({"k": 2.5}, "k"); let q = gt(new G(), "k");"#,
            r#"ps([1], i); ps([1], "a longer text " + i); ps(["a longer text"], [i]); ps(new G(), "text text " + i);"#,
            r#"sl([1, 2, i]); sl("a text that is long" + i); sl(new G());"#,
            r#"sm([1.5, 2.5]); sm(new F());"#,
            r#"ps([1.5], i * 1.5); ps([1], 4611686018427387904 + i);"#,
            r#"let d = {"k": [1]}; d.k.push(i); let l = [[1]]; l[0].push(i);"#,
            r#"let l = [new A(), new B()]; for (o in l) { let t = o.h(); } let z = l[1].h(); l[0].h();"#,
            r#"let l = [new Big(i), new Big(i)]; let k = l[0].f;"#,
            r#"let l = [new Big(i), new Big(i)]; let k = l[0].k.length;"#,
            r#"let l = [new Big(i)]; l[0].f = [i]; let k = l[0].f;"#,
            r#"let l = [new Big(i)]; l[0].f = new Big(i); let k = l[0].f;"#,
            r#"let l = [new Big(i)]; l[0].f = new Big(i); let k = l[0].f.a;"#,
            r#"let l = [new Big(i)]; let b = l[0]; b.f = new Big(i); let k = b.f.a;"#,
            r#"let l = [i]; let d = {"b": new Big(i)}; let k = d["b"].k; let m = d.b.k; let n = d["b"].f;"#,
            r#"let l = [[new Big(i)]]; let k = l[0][0].k; l[0][0].k = [2]; let j = l[0][0].k[0];"#,
            r#"let l = [new Big(i)]; l[0].f = new Big(i); l[0].f.f = new Big(i); let k = l[0].f.f.k; let j = l[0].f.f.k[0];"#,
            r#"let k = un(new Big(i)).k; let j = un(new Big(i)).a[0]; let d = {"b": new Big(i)}; let m = un(d).b.k; let q = d["b"].a;"#,
            r#"let d = {"b": {"c": [i, "text " + i]}}; let k = d["b"].c; let j = d.b.c[1]; let m = un(d)["b"].c;"#,
            r#"let b = new Big(i); b.f = new Big(i); b.f.f = [i]; let k = un(b).f.f; let j = b.f.f[0]; let q = b.f.k.length;"#,
        ],
    );
}

/// Payloads that are no small values, and variables of loops that change type.
#[test]
fn options_and_loop_variables_release_what_they_hold() {
    assert_flat_with(
        r#"
fn opt(i: i64): Option<i64> { if (i % 2 == 0) { return Some(i * 5000000000); } return None; }
fn res(i: i64): Result<f64, string> {
    if (i % 3 == 0) { return Err("no small text " + str(i)); }
    if (i % 3 == 1) { return Err("a literal"); }
    return Ok(0.1 * i);
}
"#,
        &[
            "match opt(i) { Some(v) => { return v; }, None => { return 0; } }",
            "match res(i) { Ok(v) => { return v; }, Err(e) => { return e + \"!\"; } }",
            "let l = [Some(\"text number \" + str(i)), None, Some([i])]; for (o in l) { match o { Some(v) => { l = []; }, None => {} } }",
            "let d = 0.5 + i; for (d in [\"text number \" + str(i), \"y\"]) { let e = d + \"!\"; } for (d in [0.1, 0.2]) { let e = d * 2.0; }",
            "let d = 0.5; let f = fn() { return d; }; for (d in [0.1, 0.7]) { f(); }",
        ],
    );
}

#[test]
fn changes_inside_other_values_release_what_they_replace() {
    assert_flat_with(
        r#"
class Box1 { items; d; s; constructor() { this.items = []; this.d = {}; this.s = ""; } fn push(x) { this.items.push(x); } fn put(k, v) { this.d[k] = v; } }
"#,
        &[
            r#"let m = new Map(); m.set(i, [i]); m.set(i, "x" + i); let r = m.get(i); m.has(i);"#,
            r#"let o = { a: { b: [] }, t: "" }; o.a.b.push([i]); o.t += "ab" + i; o.a["k" + i] = [i]; o.a["k" + i] = "new"; let c = o.a; c.b.push(1);"#,
            r#"let s = new Box1(); s.push([i]); s.put("k", [i]); s.put("k", "v" + i); s.s += "text" + i; let c = s.items; s.push(new Box1()); s.items[1].push("in" + i);"#,
            r#"let o = { a: 5 }; try { o.a.push([i]); } catch (e) { } let d = {}; let k = "k" + i; d[k] = []; d[k].push("e" + i); d[k][0] += "more";"#,
        ],
    );
}

/// Destructors run once, when the last owner goes, and see the instance whole.
#[test]
fn destructors_run_in_order() {
    assert_prints(
        r#"
class D { n; constructor(n) { this.n = n; } fn drop() { print("d", this.n); } }
class P { a; b; constructor(a, b) { this.a = a; this.b = b; } fn drop() { print("p", this.a.n); } }
class B { constructor() { this.x = 1; } fn drop() { print("B", this.x); } }
class C extends B {
    constructor(f) { super(); if (f) { throw "bad"; } this.y = 2; }
    fn drop() { print("C", this.y); }
}
class T { n; constructor(n) { this.n = n; } fn drop() { let all = [this.n, "in a table"]; print(this.n, all); } }
fn nested() { let p = new P(new D(1), new D(2)); print("made"); }
fn failing(f) { try { let c = new C(f); print(c.y); } catch (e) { print(e); } }
fn shared() { let a = new D(3); let b = new P(a, a); print(b.b.n); }
fn moves() { let t = new T(4); }
nested(); failing(false); failing(true); shared(); moves();
print("end");
"#,
        "made\np 1\nd 2\nd 1\n2\nC 2\nB 1\nB 1\nbad\n3\np 3\nd 3\n\
         4 [4, \"in a table\"]\nend",
    );
}

/// The interpreter does not destroy an instance that loses its last owner to an
/// assignment to a field, so this is about executables only.
#[test]
fn replacing_a_field_destroys_what_it_held() {
    let source = r#"
class D { n; constructor(n) { this.n = n; } fn drop() { print("d", this.n); } }
class H { d; constructor() { this.d = new D(10); } fn swap(k) { this.d = new D(k); print("swapped"); } }
fn swaps() { let h = new H(); h.swap(11); h.swap(12); }
swaps();
"#;
    let dir = tempfile::tempdir().unwrap();
    for opt in ["-O0", "-O2"] {
        let output = build_and_run(source, opt, dir.path());
        assert_eq!(
            text(&output.stdout),
            "d 10\nswapped\nd 11\nswapped\nd 12",
            "{opt}"
        );
    }
}

#[test]
fn instances_with_destructors_do_not_accumulate() {
    assert_flat_with(
        r#"
let drops = [0];
class D { n; next; constructor(n, next) { this.n = n; this.next = next; } fn drop() { let k = this.n; } }
class E extends D { constructor(n) { super(n, null); if (n % 2 == 1) { throw "odd" + n; } } fn drop() { let k = [this.n]; } }
"#,
        &[
            "let d = new D(i, new D([i], null)); d.next = new D(\"text number \" + i, null);",
            "try { let e = new E(i); } catch (e) { }",
            "let all = [new D(i, null), new D(i, new E(2))]; all[0].next = all[1]; let o = { a: all[0] };",
        ],
    );
}
