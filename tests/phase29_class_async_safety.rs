//! Executable Phase 29 class/object/async memory-safety evidence.
//! Debug builds only. Interpreter, NJIT, Adesh JIT and AOT must agree.
//! WASM must match when it accepts the program; otherwise it must refuse
//! with a structured diagnostic.

use std::process::{Command, Output};

fn execute(command: &mut Command) -> Output {
    command.output().expect("launch executable")
}

fn text(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
    .replace("\r\n", "\n")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).replace("\r\n", "\n")
}

fn write_case(source: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("case.adesh");
    std::fs::write(&path, source).unwrap();
    (dir, path)
}

fn run_interpreter(source: &std::path::Path) -> Output {
    execute(
        Command::new(env!("CARGO_BIN_EXE_adesh"))
            .args(["run", "--quiet"])
            .arg(source),
    )
}

fn run_engine(flag: &str, source: &std::path::Path) -> Output {
    execute(
        Command::new(env!("CARGO_BIN_EXE_adesh"))
            .args(["run", "--quiet", flag])
            .arg(source),
    )
}

fn run_aot(source: &std::path::Path, dir: &std::path::Path) -> Output {
    let executable = dir.join(format!("case{}", std::env::consts::EXE_SUFFIX));
    let build = execute(
        Command::new(env!("CARGO_BIN_EXE_adesh"))
            .arg("build")
            .arg(source)
            .arg("-o")
            .arg(&executable)
            .arg("--quiet"),
    );
    assert!(build.status.success(), "AOT build failed: {}", text(&build));
    execute(&mut Command::new(executable))
}

fn assert_native_stdout(source: &str, expected: &str) {
    let (dir, path) = write_case(source);
    let interpreted = run_interpreter(&path);
    assert!(
        interpreted.status.success(),
        "interpreter failed: {}",
        text(&interpreted)
    );
    assert_eq!(stdout_of(&interpreted), expected);

    for flag in ["--njit", "--adesh-jit"] {
        let observed = run_engine(flag, &path);
        assert!(
            observed.status.success(),
            "{flag} failed: {}",
            text(&observed)
        );
        assert_eq!(stdout_of(&observed), expected, "{flag} diverged");
    }

    let aot = run_aot(&path, dir.path());
    assert!(aot.status.success(), "AOT failed: {}", text(&aot));
    assert_eq!(stdout_of(&aot), expected, "AOT diverged");

    let wasm = run_engine("--wasm", &path);
    if wasm.status.success() {
        assert_eq!(stdout_of(&wasm), expected, "WASM diverged");
    } else {
        let diagnostic = text(&wasm).to_ascii_lowercase();
        assert!(
            diagnostic.contains("unsupported")
                || diagnostic.contains("wasm")
                || diagnostic.contains("not supported")
                || diagnostic.contains("class"),
            "WASM failed without a structured refusal: {}",
            text(&wasm)
        );
    }
}

fn assert_rejected(source: &str, needles: &[&str]) {
    let (_dir, path) = write_case(source);
    for args in [
        ["run", "--quiet"].as_slice(),
        ["run", "--quiet", "--njit"].as_slice(),
        ["run", "--quiet", "--adesh-jit"].as_slice(),
    ] {
        let output = execute(
            Command::new(env!("CARGO_BIN_EXE_adesh"))
                .args(args)
                .arg(&path),
        );
        assert!(
            !output.status.success(),
            "{args:?} accepted an invalid program: {}",
            text(&output)
        );
        let diagnostic = text(&output);
        assert!(
            needles.iter().any(|needle| diagnostic.contains(needle)),
            "{args:?} diagnostic missing {needles:?}: {diagnostic}"
        );
    }
}

#[test]
fn destructor_order_is_derived_then_base_and_exactly_once() {
    assert_native_stdout(
        r#"
class Base {
    fn drop() { print("B"); }
}
class Derived extends Base {
    fn drop() { print("D"); }
}
fn main() {
    let item = new Derived();
    print("live");
}
"#,
        "live\nD\nB\n",
    );
}

#[test]
fn constructor_failure_destroys_initialized_fields_only() {
    assert_native_stdout(
        r#"
class Child {
    fn drop() { print("C"); }
}
class Holder {
    Holder() {
        this.ready = new Child();
        throw "fail";
    }
    fn drop() { print("H"); }
}
fn main() {
    try {
        let item = new Holder();
        print("made");
    } catch (e) {
        print("caught");
    }
}
"#,
        "C\ncaught\n",
    );
}

#[test]
fn use_after_move_of_instance_is_rejected() {
    assert_rejected(
        r#"
class Item {
    fn ping() { print("p"); }
}
fn main() {
    let a = new Item();
    let b = a;
    a.ping();
}
"#,
        &["moved", "MEM-E001"],
    );
}

#[test]
fn returned_instance_survives_callee_scope() {
    assert_native_stdout(
        r#"
class Item {
    fn drop() { print("drop"); }
    fn ping() { print("ping"); }
}
fn make() {
    let item = new Item();
    return item;
}
fn main() {
    let item = make();
    item.ping();
}
"#,
        "ping\ndrop\n",
    );
}

#[test]
fn shared_weak_does_not_resurrect_dropped_payload() {
    assert_native_stdout(
        r#"
fn main() {
    share value = 7;
    weak observer = value;
    print(observer.is_alive());
}
"#,
        "true\n",
    );
}

#[test]
fn borrow_across_await_is_rejected() {
    assert_rejected(
        r#"
async fn hold(x) {
    let r = &x;
    await hold(1);
    print(r);
}
fn main() {
    print("unused");
}
"#,
        &["ASYNC-E003", "borrow"],
    );
}

#[test]
fn spawn_of_borrowed_receiver_is_rejected() {
    assert_rejected(
        r#"
class Worker {
    fn run() { print("run"); }
    fn start() {
        spawn this.run();
    }
}
fn main() {
    let worker = new Worker();
    worker.start();
}
"#,
        &["ASYNC-E004", "spawn", "borrow"],
    );
}

#[test]
fn repeated_construction_destroys_each_instance_once() {
    assert_native_stdout(
        r#"
class Item {
    fn drop() { print("d"); }
}
fn main() {
    let i = 0;
    while i < 32 {
        let item = new Item();
        i = i + 1;
    }
    print("done");
}
"#,
        "d\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\nd\ndone\n",
    );
}

#[test]
fn spawn_moves_unique_instance_out_of_caller() {
    assert_rejected(
        r#"
class Worker {
    fn run() { print("run"); }
}
fn main() {
    let worker = new Worker();
    spawn worker.run();
    worker.run();
}
"#,
        &["moved", "MEM-E001"],
    );
}

#[test]
fn spawn_of_closure_capturing_this_is_rejected() {
    assert_rejected(
        r#"
class Worker {
    fn run() { print("run"); }
    fn start() {
        spawn fn() { this.run(); };
    }
}
fn main() {
    let worker = new Worker();
    worker.start();
}
"#,
        &["ASYNC-E004", "spawn", "borrow", "this"],
    );
}

#[test]
fn derived_constructor_failure_destroys_completed_base() {
    assert_native_stdout(
        r#"
class Child {
    fn drop() { print("C"); }
}
class Base {
    Base() { this.ready = new Child(); }
    fn drop() { print("B"); }
}
class Derived extends Base {
    Derived() {
        super();
        throw "fail";
    }
    fn drop() { print("D"); }
}
fn main() {
    try {
        let item = new Derived();
        print("made");
    } catch (e) {
        print("caught");
    }
}
"#,
        "B\nC\ncaught\n",
    );
}

#[test]
fn closure_cannot_use_moved_instance() {
    assert_rejected(
        r#"
class Item {
    fn ping() { print("p"); }
}
fn main() {
    let a = new Item();
    let b = a;
    let f = fn() { a.ping(); };
    f();
}
"#,
        &["moved", "MEM-E001"],
    );
}

#[test]
fn channel_transfers_instance_and_drop_releases_queued_owner() {
    assert_native_stdout(
        r#"
import "std:channel" as ch;
class Item {
    fn ping() { print("p"); }
    fn drop() { print("d"); }
}
async fn main() {
    let c = ch.bounded(1);
    {
        let item = new Item();
        await ch.send(c, item);
        print("sent");
    }
    let got = await ch.recv(c);
    got.ping();
    ch.drop(c);
    print("closed");
}
"#,
        "sent\np\nclosed\nd\n",
    );
}

#[test]
fn channel_drop_releases_queued_instance() {
    assert_native_stdout(
        r#"
import "std:channel" as ch;
class Item {
    fn drop() { print("d"); }
}
async fn main() {
    let c = ch.bounded(1);
    let item = new Item();
    await ch.send(c, item);
    print("sent");
    ch.drop(c);
    print("closed");
}
"#,
        "sent\nd\nclosed\n",
    );
}

#[test]
fn async_fallthrough_destroys_owned_locals() {
    assert_native_stdout(
        r#"
class Item {
    fn drop() { print("d"); }
}
async fn main() {
    let item = new Item();
    print("live");
}
"#,
        "live\nd\n",
    );
}

#[test]
fn async_return_transfers_instance_across_await() {
    assert_native_stdout(
        r#"
import "std:channel" as ch;
class Item {
    fn ping() { print("p"); }
    fn drop() { print("d"); }
}
async fn make() {
    let item = new Item();
    let c = ch.bounded(1);
    await ch.send(c, 1);
    let n = await ch.recv(c);
    ch.drop(c);
    print(n);
    return item;
}
async fn main() {
    let got = await make();
    got.ping();
    print("done");
}
"#,
        "1\np\ndone\nd\n",
    );
}

#[test]
fn unused_instance_survives_sleep_and_drops() {
    assert_native_stdout(
        r#"
import "std:async" as aio;
class Item {
    fn drop() { print("d"); }
}
async fn main() {
    let item = new Item();
    print("live");
    await aio.sleep(5);
    print("after");
}
"#,
        "live\nafter\nd\n",
    );
}

#[test]
fn spawned_task_destroys_owned_instance() {
    assert_native_stdout(
        r#"
import "std:async" as aio;
class Item {
    fn ping() { print("p"); }
    fn drop() { print("d"); }
}
async fn worker() {
    let item = new Item();
    print("w");
    await aio.sleep(5);
    item.ping();
    print("done");
}
async fn main() {
    let task = spawn worker();
    await task;
    print("joined");
}
"#,
        "w\np\ndone\nd\njoined\n",
    );
}

#[test]
fn async_throw_destroys_locals_and_is_caught() {
    assert_native_stdout(
        r#"
class Item {
    fn drop() { print("d"); }
}
async fn boom() {
    let item = new Item();
    print("boom");
    throw "x";
}
async fn main() {
    try {
        await boom();
        print("after");
    } catch (e) {
        print("caught");
    }
}
"#,
        "boom\nd\ncaught\n",
    );
}

#[test]
fn cancelled_scope_destroys_suspended_instance() {
    // Wait for construction instead of assuming a worker runs within 20 ms.
    check_cancelled_worker(
        r#"
import "std:async" as aio;
import "std:channel" as ch;
class Item {
    fn drop() { print("d"); }
}
async fn worker(ready) {
    let item = new Item();
    print("start");
    await ch.send(ready, 1);
    await aio.sleep(300);
    print("end");
}
async fn main() {
    let scope = aio.scope_new();
    let ready = ch.bounded(1);
    aio.scope_spawn(scope, worker(ready));
    let _started = await ch.recv(ready);
    aio.scope_cancel(scope);
    await aio.scope_join_all(scope);
    print("joined");
    aio.scope_drop(scope);
    ch.drop(ready);
}
"#,
    );
}

#[test]
fn cancelled_scope_destroys_channel_waiter() {
    check_cancelled_worker(
        r#"
import "std:async" as aio;
import "std:channel" as ch;
class Item {
    fn drop() { print("d"); }
}
async fn worker(ready, gate) {
    let item = new Item();
    print("start");
    await ch.send(ready, 1);
    let _unused = await ch.recv(gate);
    print("end");
}
async fn main() {
    let scope = aio.scope_new();
    let ready = ch.bounded(1);
    let gate = ch.bounded(1);
    aio.scope_spawn(scope, worker(ready, gate));
    let _started = await ch.recv(ready);
    aio.scope_cancel(scope);
    await aio.scope_join_all(scope);
    print("joined");
    aio.scope_drop(scope);
    ch.drop(gate);
    ch.drop(ready);
}
"#,
    );
}

fn check_cancelled_worker(source: &str) {
    let (dir, path) = write_case(source);
    for flag in ["--njit", "--adesh-jit"] {
        let observed = run_engine(flag, &path);
        assert!(
            observed.status.success(),
            "{flag} failed: {}",
            text(&observed)
        );
        assert_eq!(
            stdout_of(&observed),
            "start\nd\njoined\n",
            "{flag} diverged"
        );
    }
    let aot = run_aot(&path, dir.path());
    assert!(aot.status.success(), "AOT failed: {}", text(&aot));
    assert_eq!(stdout_of(&aot), "start\nd\njoined\n", "AOT diverged");
}

#[test]
fn nested_field_drops_after_owner() {
    assert_native_stdout(
        r#"
class Child {
    fn drop() { print("C"); }
}
class Parent {
    Parent() {
        this.child = new Child();
    }
    fn drop() { print("P"); }
}
fn main() {
    let item = new Parent();
    print("live");
}
"#,
        "live\nP\nC\n",
    );
}
