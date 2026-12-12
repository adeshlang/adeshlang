//! Adesh Native JIT must match interpreter/Cranelift on `.len()` / `.length`
//! for strings and arrays (regression: method dispatch returned Float bits /
//! zero for DynArray receivers).

use std::process::Command;

fn adesh() -> Command {
    Command::new(env!("CARGO_BIN_EXE_adesh"))
}

fn write_temp(src: &str) -> tempfile::NamedTempFile {
    let mut f = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .expect("tempfile");
    use std::io::Write;
    f.write_all(src.as_bytes()).unwrap();
    f.flush().unwrap();
    f
}

fn run_backend(args: &[&str], path: &std::path::Path) -> String {
    let out = adesh().args(args).arg(path).output().expect("run adesh");
    assert!(
        out.status.success(),
        "backend {:?} failed: stderr={}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout)
        .replace("\r\n", "\n")
        .trim()
        .to_string()
}

#[test]
fn string_and_array_len_agree_across_engines() {
    let f = write_temp(
        r#"
fn main() {
    print("hi".len());
    print("hello".length());
    print([1, 2, 3].len());
    print([].len());
    print([9].join("-"));
    print([1, 2, 3].join(" - "));
}
"#,
    );

    let interp = run_backend(&["run", "--backend=interpreter", "--quiet"], f.path());
    let cranelift = run_backend(
        &["run", "--njit", "--jit-backend=cranelift", "--quiet"],
        f.path(),
    );
    let adesh_njit = run_backend(&["run", "--adesh-njit", "--quiet"], f.path());

    assert_eq!(interp, "2\n5\n3\n0\n9\n1 - 2 - 3");
    assert_eq!(cranelift, interp, "cranelift diverged from interpreter");
    assert_eq!(adesh_njit, interp, "adesh-njit diverged from interpreter");
}

#[test]
fn array_push_extend_mutate_receiver() {
    let f = write_temp(
        r#"
fn main() {
    let a = [1, 2];
    a.push(3);
    print(a.len());
    print(a);
    a.extend([4, 5]);
    print(a.len());
    print(a);
}
"#,
    );

    let interp = run_backend(&["run", "--backend=interpreter", "--quiet"], f.path());
    let cranelift = run_backend(
        &["run", "--njit", "--jit-backend=cranelift", "--quiet"],
        f.path(),
    );
    let adesh_njit = run_backend(&["run", "--adesh-njit", "--quiet"], f.path());
    assert_eq!(interp, "3\n[1, 2, 3]\n5\n[1, 2, 3, 4, 5]");
    assert_eq!(cranelift, interp, "cranelift push/extend diverged");
    assert_eq!(adesh_njit, interp, "adesh-njit push/extend diverged");
}

#[test]
fn array_index_assign_mutates_receiver() {
    let f = write_temp(
        r#"
fn main() {
    let a = [1, 2, 3, 4];
    a[1] = 99;
    print(a);
    let b:[i32;4] = [1, 2, 3, 4];
    b[1] = 99;
    print(b);
}
"#,
    );

    let interp = run_backend(&["run", "--backend=interpreter", "--quiet"], f.path());
    let cranelift = run_backend(
        &["run", "--njit", "--jit-backend=cranelift", "--quiet"],
        f.path(),
    );
    let adesh_njit = run_backend(&["run", "--adesh-njit", "--quiet"], f.path());
    assert_eq!(interp, "[1, 99, 3, 4]\n[1, 99, 3, 4]");
    assert_eq!(cranelift, interp, "cranelift index assign diverged");
    assert_eq!(adesh_njit, interp, "adesh-njit index assign diverged");
}

#[test]
fn array_filter_map_reduce_agree() {
    let f = write_temp(
        r#"
fn main() {
    let arr = [10, 20, 30, 40, 50];
    print(arr.filter(fn(x) { return x < 30; }));
    print(arr.map(fn(x) { return x * 2; }));
    print(arr.reduce(fn(acc, x) { return acc + x; }, 10));
}
"#,
    );
    let interp = run_backend(&["run", "--backend=interpreter", "--quiet"], f.path());
    let cranelift = run_backend(
        &["run", "--njit", "--jit-backend=cranelift", "--quiet"],
        f.path(),
    );
    let adesh_njit = run_backend(&["run", "--adesh-njit", "--quiet"], f.path());
    assert_eq!(interp, "[10, 20]\n[20, 40, 60, 80, 100]\n160");
    assert_eq!(cranelift, interp, "cranelift filter/map/reduce diverged");
    assert_eq!(adesh_njit, interp, "adesh-njit filter/map/reduce diverged");
}
