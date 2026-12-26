//! Host execution evidence. Build the runtime archive before running this test.
//! Missing AOT support is a failure, so a passing run includes all three engines.
use std::process::{Command, Output};

#[test]
fn native_cycle_break_only_severs_edges_reaching_root() {
    use adesh_runtime::{
        RuntimeValue, adesh_rt_arc_break_cycle, adesh_rt_arc_detect_cycle, adesh_rt_arc_drop,
        adesh_rt_arc_new, adesh_rt_arc_set, aot_free_handle, aot_store_value,
    };
    fn new_owner() -> u64 {
        let payload = aot_store_value(RuntimeValue::Array(vec![].into()));
        let owner = adesh_rt_arc_new(payload);
        aot_free_handle(payload);
        owner
    }
    fn link(owner: u64, edges: &[u64]) {
        let payload = aot_store_value(RuntimeValue::Array(
            edges
                .iter()
                .map(|id| RuntimeValue::U64(*id))
                .collect::<Vec<_>>()
                .into(),
        ));
        adesh_rt_arc_set(owner, payload);
        aot_free_handle(payload);
    }
    let a = new_owner();
    let b = new_owner();
    let c = new_owner();
    link(a, &[b, c]);
    link(b, &[a]);
    link(c, &[c]);
    assert_eq!(adesh_rt_arc_detect_cycle(a), 1);
    assert_eq!(adesh_rt_arc_break_cycle(a), 1);
    assert_eq!(adesh_rt_arc_detect_cycle(a), 0);
    assert_eq!(adesh_rt_arc_detect_cycle(c), 1);
    assert_eq!(adesh_rt_arc_break_cycle(c), 1);
    for owner in [a, b, c] {
        adesh_rt_arc_drop(owner);
    }
}

fn execute(command: &mut Command) -> Output {
    command.output().expect("launch executable")
}

fn observation(output: &Output) -> (String, Option<i32>) {
    (
        String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n"),
        output.status.code(),
    )
}

#[test]
fn use_after_move_diagnostic_matches_primary_engines() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("invalid.adesh");
    std::fs::write(&source, "fn main() {\n    let original = \"owned\";\n    let moved = original;\n    print(original);\n}\n").unwrap();
    let binary = env!("CARGO_BIN_EXE_adesh");
    let interpreter = execute(Command::new(binary).args(["run", "--quiet"]).arg(&source));
    let jit = execute(
        Command::new(binary)
            .args(["run", "--quiet", "--adesh-jit"])
            .arg(&source),
    );
    let executable = dir
        .path()
        .join(format!("invalid{}", std::env::consts::EXE_SUFFIX));
    let aot = execute(
        Command::new(binary)
            .arg("build")
            .arg(&source)
            .arg("-o")
            .arg(&executable)
            .arg("--quiet"),
    );
    for output in [interpreter, jit, aot] {
        assert_eq!(output.status.code(), Some(1));
        let diagnostic = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(diagnostic.contains("MEM-E001"), "{diagnostic}");
        assert!(diagnostic.contains("invalid.adesh:4:11"), "{diagnostic}");
        assert!(diagnostic.contains("invalid.adesh:3:17"), "{diagnostic}");
    }
    assert!(!executable.exists());
}

#[test]
fn host_engines_execute_cleanup_paths() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("ownership.adesh");
    std::fs::write(
        &source,
        r#"
fn early(flag) {
    defer { print("E"); }
    if flag { return 1; }
    return 2;
}
fn fail() {
    defer { print("F"); }
    throw 7;
}
fn main() {
    print(early(1));
    print(early(0));
    share value = 42;
    weak observer = value;
    print(value.strong_count());
    print(observer.is_alive());
    try {
        defer { print("T"); }
        fail();
    } catch (e) { print(e); }
    try {
        share inner = 5;
        defer { print("D"); }
        throw 8;
    } catch (e) { print(e); }
    print(value.strong_count());
    let i = 0;
    while i < 3 {
        defer { print("L"); }
        i = i + 1;
        if i == 2 { break; }
        continue;
    }
    print(i);
}
"#,
    )
    .unwrap();
    let binary = env!("CARGO_BIN_EXE_adesh");
    let interpreted = execute(Command::new(binary).args(["run", "--quiet"]).arg(&source));
    assert!(
        interpreted.status.success(),
        "interpreter: {}",
        String::from_utf8_lossy(&interpreted.stderr)
    );
    let expected = observation(&interpreted);
    assert_eq!(
        expected.0,
        "E\n1\nE\n2\n1\ntrue\nF\nT\n7\nD\n8\n1\nL\nL\n2\n"
    );
    let jit = execute(
        Command::new(binary)
            .args(["run", "--quiet", "--adesh-jit"])
            .arg(&source),
    );
    assert!(
        jit.status.success(),
        "native JIT: {}",
        String::from_utf8_lossy(&jit.stderr)
    );
    assert_eq!(observation(&jit), expected);
    let executable = dir
        .path()
        .join(format!("ownership{}", std::env::consts::EXE_SUFFIX));
    let build = execute(
        Command::new(binary)
            .arg("build")
            .arg(&source)
            .arg("-o")
            .arg(&executable)
            .arg("--quiet"),
    );
    assert!(
        build.status.success(),
        "AOT build: {}",
        String::from_utf8_lossy(&build.stderr)
    );
    let aot = execute(&mut Command::new(executable));
    assert!(
        aot.status.success(),
        "AOT: {}",
        String::from_utf8_lossy(&aot.stderr)
    );
    assert_eq!(observation(&aot), expected);
}
