use std::io::Write;
use std::path::Path;
use std::process::Command;

fn run_backend(path: &Path, backend: &str) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_adesh"))
        .args(["run", "--quiet", backend])
        .arg(path)
        .output()
        .expect("run adesh");
    assert!(
        out.status.success(),
        "{backend} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn assert_jit_parity(path: &Path, interpreter: &str) {
    for backend in ["--njit", "--adesh-njit"] {
        assert_eq!(
            run_backend(path, backend),
            interpreter,
            "{backend} diverged"
        );
    }
}

#[test]
fn variable_range_example_matches_interpreter() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/ranges/range_variables.adesh");
    let interpreter = run_backend(&path, "--backend=interpreter");
    assert!(interpreter.contains("sumRange(10, 20) = 145"));
    assert!(interpreter.contains("arr = [[0, 1, 2, 3, 4]]"));
    assert!(interpreter.contains("ERROR: Range bounds cannot be null\nsafeSum(null, 5) = -1"));
    assert_jit_parity(&path, &interpreter);
}

#[test]
fn null_range_guards_distinguish_zero_and_handle_repeated_calls() {
    let mut file = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .unwrap();
    file.write_all(
        br#"
fn safeSum(start, end) {
    if (start == null || end == null) { return -1; }
    let sum = 0;
    for (i in start..end) { sum = sum + i; }
    return sum;
}

fn checkNull(value) {
    print(value == null, null == value, value != null, null != value);
}
fn getNull() { return null; }
print(safeSum(0, 5));
print(safeSum(null, 5));
print(safeSum(1, null));
print(safeSum(null, null));
print(safeSum(0, 0));
print(safeSum(5, 1));
print(safeSum(1, 5));
let bound = null;
print(safeSum(bound, 5));
print(safeSum(getNull(), 5));
print(safeSum(0, 5));
checkNull(null);
checkNull(0);
checkNull(1);
checkNull(-1);
"#,
    )
    .unwrap();
    file.flush().unwrap();
    let interpreter = run_backend(file.path(), "--backend=interpreter");
    assert_eq!(
        interpreter,
        "10\n-1\n-1\n-1\n0\n0\n10\n-1\n-1\n10\ntrue true false false\nfalse false true true\nfalse false true true\nfalse false true true"
    );
    assert_jit_parity(file.path(), &interpreter);
}

#[test]
fn interpreter_reports_range_types_from_all_values() {
    let mut file = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .unwrap();
    file.write_all(
        br#"
fn check(value) { print(type(value), typeof(value)); }
check(1..5);
check(255..256);
check(255...256);
check(65535...65536);
check(4294967295...4294967296);
check(-5..-1);
check(-129..-126);
check(-32769..-32766);
check(-2147483649..-2147483646);
check(-2..257);
check(0.5..3.5);
check(0.1..2.1);
check(5..5);
check(5..1);
let start = 2;
let end = 7;
check(start..end);
let range = 1..5;
print(range, range[0], range.length);
let sum = 0;
for (i in range) { sum = sum + i; }
print(sum);
check([1, "two"]);
"#,
    )
    .unwrap();
    file.flush().unwrap();
    assert_eq!(
        run_backend(file.path(), "--backend=interpreter"),
        "[u8] [u8]\n[u8] [u8]\n[u16] [u16]\n[u32] [u32]\n[u64] [u64]\n[i8] [i8]\n[i16] [i16]\n[i32] [i32]\n[i64] [i64]\n[i16] [i16]\n[f32] [f32]\n[f64] [f64]\narray array\narray array\n[u8] [u8]\n[1, 2, 3, 4] 1 4\n10\n[number] [number]"
    );
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/ranges/ranges_combined.adesh");
    let output = run_backend(&path, "--backend=interpreter");
    assert!(output.contains("Range type: [u8]"));
    assert!(output.ends_with("Comprehensive ranges demo complete."));
}

#[test]
fn descending_range_accumulators_match_interpreter() {
    let mut file = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .unwrap();
    file.write_all(
        br#"
fn accumulate(start, end) {
    let count = 7;
    let total = 9;
    for (i in start..end) { count = count + 2; }
    for (i in start..end) { total = total + i; }
    print(count, total);
    for (i in start...end) { count = count - 2; }
    for (i in start...end) { total = total - i; }
    print(count, total);
}
accumulate(5, 1);
accumulate(5, 5);
accumulate(1, 5);
"#,
    )
    .unwrap();
    file.flush().unwrap();
    let interpreter = run_backend(file.path(), "--backend=interpreter");
    assert_eq!(interpreter, "7 9\n7 9\n7 9\n5 4\n15 19\n5 4");
    assert_jit_parity(file.path(), &interpreter);
}

#[test]
fn constant_step_range_loop_does_not_sum_the_index() {
    let mut file = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .unwrap();
    file.write_all(
        br#"
fn main() {
    let n = 0;
    for i in 0..100 {
        n = n + 1;
    }
    print(n);
}
main();
"#,
    )
    .unwrap();
    file.flush().unwrap();
    let interpreter = run_backend(file.path(), "--backend=interpreter");
    assert_eq!(interpreter, "100");
    assert_jit_parity(file.path(), &interpreter);
}

#[test]
fn induction_bitwise_range_loops_match_jit() {
    let mut file = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .unwrap();
    file.write_all(
        br#"
fn main() {
    let y = 0;
    for i in 0..5 {
        y = y ^ i;
    }
    print(y);

    let z = 7;
    for i in 0..5 {
        z = z & i;
    }
    print(z);

    let w = 0;
    for i in 0..5 {
        w = w | i;
    }
    print(w);

    let h = 0;
    for i in 0..4 {
        h = h ^ 1;
    }
    print(h);
}
main();
"#,
    )
    .unwrap();
    file.flush().unwrap();
    let interpreter = run_backend(file.path(), "--backend=interpreter");
    // 0^1^2^3^4 = 4; 7&0&1&2&3&4 = 0; 0|1|2|3|4 = 7; four XOR-1 steps return 0.
    assert_eq!(interpreter, "4\n0\n7\n0");
    assert_jit_parity(file.path(), &interpreter);
}
