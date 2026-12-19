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
    assert!(expected.contains("Parallel Row Sums of Matrix C:  [30, 78, 126, 174]"));
    assert!(expected.contains("Parallel Batch Item Sums:  [24, 21, 18, 46]"));
    assert!(expected.contains("Tensor Parallel Sum:  1360"));
    assert!(expected.contains(
        "Tensor Parallel Map (/10):  [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]"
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
        "[]\n[0.5, 1, 1.5]\n64 0.25 31.75 1024\n64 0.5 63.5 2048\n[2.5]\n1.5"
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
        "[[4.75, 3], [9.5, 0]]\n[[[0, 0], [2.5, 0]], [[0, 7.5], [0, 0]]]\n[[1, 8], [9, 4]]"
    );
    assert_jits_match(file.path(), &expected);
}
