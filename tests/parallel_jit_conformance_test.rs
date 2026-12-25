use std::io::Write;
use std::path::Path;
use std::process::Command;

fn run(path: &Path, backend: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_adesh"))
        .args(["run", "--quiet", backend])
        .arg(path)
        .output()
        .expect("run adesh");
    assert!(
        output.status.success(),
        "{backend} failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string()
}

fn assert_jits_match(path: &Path, expected: &str) {
    for backend in ["--njit", "--adesh-njit"] {
        assert_eq!(run(path, backend), expected, "{backend} diverged");
    }
}

#[test]
fn matrix_parallel_example_matches_interpreter() {
    let path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/parallel/matrix_parallel.adesh");
    let expected = run(&path, "--backend=interpreter");
    assert!(expected.contains("Parallel Row Sums of Matrix C:  [30.0, 78.0, 126.0, 174.0]"));
    assert!(expected.contains("Parallel Batch Item Sums:  [24.0, 21.0, 18.0, 46.0]"));
    assert!(expected.contains("Tensor Parallel Sum:  1360.0"));
    assert!(expected.contains(
        "Tensor Parallel Map (/10):  [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0]"
    ));
    assert_jits_match(&path, &expected);
}

#[test]
fn parallel_float_callbacks_preserve_captures_and_worker_state() {
    let mut file = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .unwrap();
    file.write_all(
        br#"
import Parallel;
import Simd;
print(Parallel.map([], fn(x) { return x / 2.0; }));
print(Parallel.map([1.0, 2.0, 3.0], fn(x) { return x / 2.0; }));
let offset = 0.5;
let mapped = Parallel.map(0..64, fn(x) { return (x + offset) / 2.0; });
print(len(mapped), mapped[0], mapped[63], Parallel.sum(mapped));
let rows = [];
for (i in 0..64) { rows.push([i, 0.5]); }
let totals = Parallel.map(rows, fn(row) { return Simd.sum(row); });
print(len(totals), totals[0], totals[63], Parallel.sum(totals));
print(Parallel.map([5.0], fn(x) { return x / 2.0; }));
let f = fn(x) { return x / 2.0; };
print(f(3.0));
"#,
    )
    .unwrap();
    file.flush().unwrap();
    let expected = run(file.path(), "--backend=interpreter");
    assert_eq!(
        expected,
        "[]\n[0.5, 1.0, 1.5]\n64 0.25 31.75 1024.0\n64 0.5 63.5 2048.0\n[2.5]\n1.5"
    );
    assert_jits_match(file.path(), &expected);
}

#[test]
fn closures_return_captured_values_for_every_arity() {
    let mut file = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .unwrap();
    file.write_all(
        br#"
let offset = 0.5;
let t = 3;
let zero = fn() { return 7; };
let float_capture = fn() { return offset; };
let float_math = fn() { return offset + 0.25; };
let int_capture = fn() { return t; };
let unary = fn(x) { return x + offset; };
print(zero(), float_capture(), float_math(), int_capture(), unary(1));
fn nested() {
    let local = 0.25;
    let k = fn() { return local; };
    print(k());
}
nested();
"#,
    )
    .unwrap();
    file.flush().unwrap();
    let expected = run(file.path(), "--backend=interpreter");
    assert_eq!(expected, "7 0.5 0.75 3 1.5\n0.25");
    assert_jits_match(file.path(), &expected);
}

#[test]
fn nested_array_assignments_write_back_all_parents() {
    let mut file = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .unwrap();
    file.write_all(
        br#"
let matrix: [f64;2;2] = [[0.0, 0.0], [0.0, 0.0]];
matrix[0][1] = 3.0;
matrix[1][0] = 9.5;
matrix[0][0] = matrix[1][0] / 2.0;
print(matrix);
let batch: [f64;2;2;2] = [[[0.0, 0.0], [0.0, 0.0]], [[0.0, 0.0], [0.0, 0.0]]];
batch[1][0][1] = 7.5;
batch[0][1][0] = 2.5;
print(batch);
let arrays = [[1, 2], [3, 4]];
arrays[0][1] = 8;
arrays[1][0] = 9;
print(arrays);
"#,
    )
    .unwrap();
    file.flush().unwrap();
    let expected = run(file.path(), "--backend=interpreter");
    assert_eq!(
        expected,
        "[[4.75, 3.0], [9.5, 0.0]]\n[[[0.0, 0.0], [2.5, 0.0]], [[0.0, 7.5], [0.0, 0.0]]]\n[[1, 8], [9, 4]]"
    );
    assert_jits_match(file.path(), &expected);
}

#[test]
fn parallel_and_simd_results_are_floats_if_an_input_is() {
    let mut file = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .unwrap();
    file.write_all(
        br#"
import Parallel;
import Simd;
let f = [1.0, 2.0, 3.0];
let i = [1, 2, 3];
print(Parallel.sum(f), Parallel.product(f), Parallel.min(f), Parallel.max(f));
print(Parallel.mean(f), Parallel.dot(f, f));
print(Parallel.sum(i), Parallel.product(i), Parallel.min(i), Parallel.max(i));
print(Parallel.mean(i), Parallel.dot(i, i));
print(Simd.sum(f), Simd.min(f), Simd.max(f), Simd.mean(f), Simd.dot(f, f));
print(Simd.sum(i), Simd.min(i), Simd.max(i), Simd.mean(i), Simd.dot(i, i));
print(Simd.add(f, i), Simd.sub(f, f), Simd.mul(f, 2), Simd.div(f, f), Simd.abs(f));
print(Simd.add(i, i), Simd.sub(i, i), Simd.mul(i, 2), Simd.div(i, i), Simd.abs(i));
print(Simd.sqrt([4, 9]), Simd.fusedMulAdd(f, f, f), Simd.fusedMulAdd(i, i, i));
"#,
    )
    .unwrap();
    file.flush().unwrap();
    let expected = [
        "6.0 6.0 1.0 3.0",
        "2.0 14.0",
        "6 6 1 3",
        "2 14",
        "6.0 1.0 3.0 2.0 14.0",
        "6 1 3 2 14",
        "[2.0, 4.0, 6.0] [0.0, 0.0, 0.0] [2.0, 4.0, 6.0] [1.0, 1.0, 1.0] [1.0, 2.0, 3.0]",
        "[2, 4, 6] [0, 0, 0] [2, 4, 6] [1, 1, 1] [1, 2, 3]",
        "[2.0, 3.0] [2.0, 6.0, 12.0] [2, 6, 12]",
    ]
    .join("\n");
    assert_eq!(run(file.path(), "--backend=interpreter"), expected);
    assert_jits_match(file.path(), &expected);
}

#[test]
fn arithmetic_on_library_results_follows_their_type() {
    let mut file = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .unwrap();
    file.write_all(
        br#"
import Simd;
let s = Simd.sum([0.5, 1.0]);
let i = Simd.sum([1, 2]);
print(s + 1, s * 2, s - 1, s / 2, s % 1, -s, s < 2, s == 1.5, s + s);
print(i + 1, i * i, i + 0.5, -i, i / 2, i % 2, ~i);
print(s / (i - 3));
let z: f64 = Simd.sum([7]) / 2;
print(z);
let whole: i64 = Simd.sum([1, 2]);
print(whole * 2);
let q = 0.0;
for (_k in 0..3) { q = q + s; }
print(q);
try { print(i / (i - 3)); } catch (_e) { print("caught"); }
try { print(i % (i - 3)); } catch (_e) { print("caught"); }
"#,
    )
    .unwrap();
    file.flush().unwrap();
    let expected = [
        "2.5 3.0 0.5 0.75 0.5 -1.5 true true 3.0",
        "4 9 3.5 -3 1 1 -4",
        "inf",
        "3.0",
        "6",
        "4.5",
        "caught",
        "caught",
    ]
    .join("\n");
    assert_eq!(run(file.path(), "--backend=interpreter"), expected);
    assert_jits_match(file.path(), &expected);
}
