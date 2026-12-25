//! Deep recursion works on every thread that runs code of the program, and
//! endless recursion in the interpreter is an error instead of a crash.

use std::process::{Command, Output};

fn run(name: &str, flags: &[&str], source: &str) -> (Output, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("{name}.adesh"));
    std::fs::write(&path, source).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_adesh"))
        .arg("run")
        .args(flags)
        .arg(&path)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    (output, text)
}

const DEPTH: &str = "fn depth(n: i64): i64 {
    if (n == 0) { return 0; }
    return 1 + depth(n - 1);
}\n";

#[test]
fn recursion_works_in_the_interpreter_and_the_jits() {
    let source = format!("{DEPTH}println(depth(600));");
    for flags in [&[][..], &["--njit"], &["--adesh-jit"]] {
        let (output, text) = run("deep", flags, &source);
        assert!(output.status.success(), "{flags:?}: {output:?}");
        assert!(text.contains("600"), "{flags:?}: {text}");
    }
}

#[test]
fn recursion_works_on_threads_and_in_async_functions() {
    let thread = format!(
        "import thread;\n{DEPTH}let t = thread.spawn(fn() {{ print(depth(150)); }});\nt.join();"
    );
    let (output, text) = run("thread", &[], &thread);
    assert!(output.status.success(), "{output:?}");
    assert!(text.contains("150"), "{text}");

    let future = format!(
        "{DEPTH}async fn work() {{ return depth(150); }}
async fn main() {{ println(await work()); }}"
    );
    for flags in [&[][..], &["--adesh-jit"]] {
        let (output, text) = run("future", flags, &future);
        assert!(output.status.success(), "{flags:?}: {output:?}");
        assert!(text.contains("150"), "{flags:?}: {text}");
    }
}

#[test]
fn endless_recursion_can_be_caught() {
    let calls = "fn forever(n: i64): i64 { return 1 + forever(n + 1); }
class C { again(n) { return 1 + this.again(n + 1); } }
let c = new C();
try { forever(0); } catch (e) { println(\"function\"); }
try { c.again(0); } catch (e) { println(\"method\"); }
println(\"after\");";
    let (output, text) = run("endless", &[], calls);
    assert!(output.status.success(), "{output:?}");
    for part in ["function", "method", "after"] {
        assert!(text.contains(part), "no {part:?} in {text}");
    }
}

#[test]
fn endless_recursion_on_a_thread_does_not_end_the_process() {
    let source = "import thread;
fn forever(n: i64): i64 { return 1 + forever(n + 1); }
let t = thread.spawn(fn() {
    try { forever(0); } catch (e) { print(\"caught\"); }
});
t.join();
print(\"after\");";
    let (output, text) = run("endless_thread", &[], source);
    assert!(output.status.success(), "{output:?}");
    assert!(text.contains("caught") && text.contains("after"), "{text}");
}

/// Functions on threads have an evaluator of their own.
#[test]
fn threads_run_the_same_statements_as_the_main_program() {
    let source = "import thread;
fn bad(n) { if (n > 1) { throw \"too big\"; } return n; }
let t = thread.spawn(fn() {
    try { bad(2); print(\"wrong\"); } catch (e) { print(\"caught\", e); }
    let i = 0;
    let up = i++;
    print(i, up, i > 0 ? \"yes\" : \"no\");
    let none = null;
    print(none?.x);
    try { try { bad(5); } catch (e) { throw \"again\"; } } catch (e) { print(e); }
});
t.join();";
    let (output, text) = run("thread_statements", &[], source);
    assert!(output.status.success(), "{output:?}");
    for part in ["caught too big", "1 0 yes", "null", "again"] {
        assert!(text.contains(part), "no {part:?} in {text}");
    }
    assert!(!text.contains("wrong"), "{text}");
}
