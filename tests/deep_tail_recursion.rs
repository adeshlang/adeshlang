use std::process::Command;

#[test]
fn deep_tail_calls_preserve_argument_order() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("recursion.adesh");
    std::fs::write(
        &src,
        r#"
fn rotate(n: i64, a: i64, b: i64): i64 {
    if (n <= 0) { return a; }
    return rotate(n - 1, b, a);
}
fn sum(n: i64, acc: i64): i64 {
    if (n <= 0) { return acc; }
    return sum(n - 1, acc + n);
}
fn factorial(n: i64): i64 {
    if (n <= 1) { return 1; }
    return n * factorial(n - 1);
}
fn sequence(n: i64): i64 {
    if n <= 1 { return n; }
    return sequence(n - 1) + sequence(n - 2);
}
fn dynamic(n) {
    if n <= 1 { return n; }
    return dynamic(n - 1) + dynamic(n - 2);
}
fn left(n: i64): i64 {
    if n <= 0 { return 1; }
    return right(n - 1);
}
fn right(n: i64): i64 {
    if n <= 0 { return 0; }
    return left(n - 1);
}

fn weighted(n: i64): i64 {
    if n <= 2 { return n + 1; }
    return weighted(n - 1) + weighted(n - 3) + n;
}
fn mixed(n) {
    if n <= 2 { return n + 1; }
    return mixed(n - 1) + mixed(n - 3) + n;
}
fn red(n: i64): i64 {
    if n <= 0 { return 3; }
    return green(n - 1) + 2;
}
fn green(n: i64): i64 {
    if n <= 0 { return 5; }
    return blue(n - 1) + 4;
}
fn blue(n: i64): i64 {
    if n <= 0 { return 7; }
    return red(n - 1) + 6;
}

fn branch(n: i64): i64 {
    if n < 3 { return n + 1; } else { return leaf(n - 2) + branch(n - 1); }
}
fn leaf(n: i64): i64 {
    if n < 3 { return 2; }
    return branch(n - 3) + leaf(n - 1);
}
fn bounce_a(n: i64, v: i64): i64 {
    if n <= 0 { return v; }
    return bounce_b(n - 1, v + 2);
}
fn bounce_b(k: i64, x: i64): i64 {
    if k <= 0 { return x; }
    return bounce_a(k - 1, x + 3);
}

class Counter {
    value: i64;
    constructor() { this.value = 0; }
}
fn walk(n: i64, c: Counter): i64 {
    if n <= 0 { return c.value; }
    c.value = c.value + n;
    return walk(n - 1, c);
}
fn hop(n, acc) {
    if n <= 0 { return acc; }
    if n % 3 == 0 { return hop(n - 2, acc + n); }
    return hop(n - 1, acc + 1);
}
fn carry(n: i64, item) { if n <= 0 { return len(item); } return carry(n - 1, item); }
let counter: i64 = 0;
fn side(n: i64): i64 {
 if n <= 0 { return counter; }
 counter = counter + 1;
 return side(n - 1) + counter;
}

fn forward(n: i64, item) {
    if n <= 0 { return item; }
    return forward(n - 1, item);
}
fn choose_word(n, a, b) {
    if n > 0 { return a; }
    return b;
}
fn main() {
    print(forward(10, "hello"));
    print(choose_word(0, "left", "right"));
    print(choose_word(1, 42, 73));
    let c = new Counter();
    print(walk(10, c));
    print(walk(3, c));
    print(c.value);
    print(hop(64, 0));
    print(carry(16, "hello"));
    let title = "café";
    print(carry(12, title));
    print(side(10));
    print(counter);
    print(side(3));
    print(counter);
    print(rotate(100001, 7, 19));
    print(sum(100000, 0));
    print(factorial(6));
    print(sequence(35));
    print(dynamic(24));
    print(left(100001));
    print(right(100001));
    print(left(0));
    print(dynamic(1));
    print(weighted(23));
    print(mixed(23));
    print(red(96));
    print(red(97));
    print(red(98));
    print(branch(10));
    print(leaf(10));
    print(bounce_a(10001, 0));
}
"#,
    )
    .unwrap();

    let check = |cmd: &mut Command| {
        let output = cmd.output().unwrap();
        assert!(output.status.success(), "{cmd:?} failed {output:?}");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout)
                .replace("\r\n", "\n")
                .trim(),
            "hello\nright\n42\n55\n61\n61\n715\n5\n5\n110\n10\n52\n13\n19\n5000050000\n720\n9227465\n46368\n0\n1\n1\n1\n29324\n29324\n387\n391\n397\n86\n68\n25002",
            "{cmd:?}"
        );
    };
    let compiler = env!("CARGO_BIN_EXE_adesh");
    for mode in ["--backend=interpreter", "--njit", "--adesh-njit"] {
        check(
            Command::new(compiler)
                .args(["run", mode, "--quiet"])
                .arg(&src),
        );
    }
    let exe = dir
        .path()
        .join(format!("recursion{}", std::env::consts::EXE_SUFFIX));
    let build = Command::new(compiler)
        .args(["build", "-O0", "--debug"])
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(build.status.success(), "{build:?}");
    check(&mut Command::new(exe));
}
