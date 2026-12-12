//! Comprehensive Three-Engine Parity, Stdlib Compatibility, and Seeded
//! Differential Fuzzing Suite.
//!
//! Independently executes every test program on:
//! 1. Interpreter (`--backend=interpreter`)
//! 2. Cranelift Native JIT (`--njit --jit-backend=cranelift`)
//! 3. Adesh Native JIT (`--adesh-njit`)
//!
//! Verifies `[engine]` identity markers on stderr for JIT backends so no test
//! can silently pass via fallback.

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

struct EngineRun {
    exit_code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run_engine(args: &[&str], path: &std::path::Path, expected_marker: Option<&str>) -> EngineRun {
    let out = adesh()
        .args(args)
        .arg(path)
        .env("ADESH_REPORT_ENGINE", "1")
        .output()
        .expect("run adesh");
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if let Some(marker) = expected_marker {
        assert!(
            stderr.contains(marker),
            "missing engine marker `{marker}` for {:?}; stderr={stderr}",
            args
        );
    }
    EngineRun {
        exit_code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout)
            .replace("\r\n", "\n")
            .trim()
            .to_string(),
        stderr,
    }
}

fn assert_three_engine_parity(name: &str, src: &str, expected_stdout: &str) {
    let f = write_temp(src);
    let interp = run_engine(&["run", "--backend=interpreter", "--quiet"], f.path(), None);
    let cranelift = run_engine(
        &["run", "--njit", "--jit-backend=cranelift", "--quiet"],
        f.path(),
        Some("[engine] Cranelift Native JIT"),
    );
    let adesh_njit = run_engine(
        &["run", "--adesh-njit", "--quiet"],
        f.path(),
        Some("[engine] Adesh Native JIT"),
    );

    assert_eq!(
        interp.exit_code,
        Some(0),
        "[{name}] interpreter failed: stderr={}",
        interp.stderr
    );
    assert_eq!(
        cranelift.exit_code,
        Some(0),
        "[{name}] cranelift failed: stderr={}",
        cranelift.stderr
    );
    assert_eq!(
        adesh_njit.exit_code,
        Some(0),
        "[{name}] adesh-njit failed: stderr={}",
        adesh_njit.stderr
    );

    assert_eq!(
        interp.stdout, expected_stdout,
        "[{name}] interpreter stdout"
    );
    assert_eq!(
        cranelift.stdout, interp.stdout,
        "[{name}] cranelift diverged from interpreter"
    );
    assert_eq!(
        adesh_njit.stdout, interp.stdout,
        "[{name}] adesh-njit diverged from interpreter"
    );
}

#[test]
fn parity_language_fundamentals_and_short_circuit() {
    assert_three_engine_parity(
        "fundamentals",
        r#"
let side = 0;
fn bump(v: int): bool {
    side = side + 1;
    return v > 0;
}

fn main() {
    let a = 15;
    let b = 4;
    print(a + b, a - b, a * b, a / b, a % b);
    let x: int = 10;
    x = x + 5;
    x = x - 3;
    x = x * 2;
    print(x);

    let f1 = false && bump(1);
    let f2 = true || bump(1);
    print(f1, f2, side);

    let n = null;
    print(n == null, n != null);
}
"#,
        "19 11 60 3 3\n24\nfalse true 0\ntrue false",
    );
}

#[test]
fn parity_control_flow_loops_and_early_return() {
    assert_three_engine_parity(
        "control_flow",
        r#"
fn classify(n: int): string {
    if n < 0 {
        return "neg";
    } else if n == 0 {
        return "zero";
    } else if n == 1 {
        return "one";
    }
    return "many";
}

fn main() {
    print(classify(-5), classify(0), classify(1), classify(42));
    let sum = 0;
    for i in 0..10 {
        if i % 2 == 0 {
            continue;
        }
        if i > 7 {
            break;
        }
        sum = sum + i;
    }
    print(sum);
}
"#,
        "neg zero one many\n16",
    );
}

#[test]
fn parity_functions_recursion_and_closures() {
    assert_three_engine_parity(
        "functions_closures",
        r#"
fn fib(n: int): int {
    if n <= 1 { return n; }
    return fib(n - 1) + fib(n - 2);
}

fn apply(x: int, f) {
    return f(x);
}

fn main() {
    print(fib(10));
    let factor = 3;
    let mul = fn(v) { return v * factor; };
    print(apply(7, mul));
    let arr = [1, 2, 3, 4, 5];
    let evens = arr.filter(fn(v) { return v % 2 == 0; });
    let doubled = evens.map(fn(v) { return v * 10; });
    let total = doubled.reduce(fn(acc, v) { return acc + v; }, 0);
    print(arr.len(), evens, doubled, total);
}
"#,
        "55\n21\n5 [2, 4] [20, 40] 60",
    );
}

#[test]
fn parity_collections_sets_tuples_and_nested_mutation() {
    assert_three_engine_parity(
        "collections",
        r#"
fn main() {
    let a = [1, 2];
    a.push(3);
    let b = a.concat([4]);
    print(a, b);

    let t = (10, 20, 30);
    print(t.0, t.1, t.2);

    let s: set = {};
    s.insert(10);
    s.insert(20);
    print(s.contains(10), s.contains(99));
}
"#,
        "[1, 2, 3] [1, 2, 3, 4]\n10 20 30\ntrue false",
    );
}

#[test]
fn parity_match_value_arms_all_pattern_categories() {
    assert_three_engine_parity(
        "match_value_arms",
        r#"
enum Shape { Circle(r), Square(s), Empty }
enum Color { Red, Green, Blue }

fn int_arm(n: int): int {
    let r = match n { 0 => 100, 1 => 200, 2 => 300, _ => -1 };
    return r;
}
fn int_dense(n: int): int {
    return match n { 0 => 10, 1 => 11, 2 => 12, 3 => 13, 4 => 14, 5 => 15, _ => -5 };
}
fn many(n: int): string {
    return match n { 0 => "a", 1 => "b", 2 => "c", 3 => "d", 4 => "e", _ => "z" };
}
fn str_arm(s: string): int {
    return match s { "x" => 1, "yy" => 2, _ => 0 };
}
fn bool_arm(b: bool): string {
    return match b { true => "T", false => "F" };
}
fn enum_arm(c: Color): int {
    return match c { Color.Red => 1, Color.Green => 2, Color.Blue => 3 };
}
fn payload(s: Shape): int {
    return match s {
        Shape.Circle(r) => 3 * r * r,
        Shape.Square(side) => side * side,
        Shape.Empty => 0
    };
}
fn bind(n: int): int {
    return match n { 0 => 0, other => other * 2 };
}
fn nested(a: int, b: int): string {
    return match a {
        0 => match b { 0 => "00", _ => "0x" },
        _ => match b { 0 => "x0", _ => "xx" }
    };
}
fn early(n: int): int {
    let r = match n { 1 => 10, _ => 20 };
    if r == 10 { return r + 1; }
    return r;
}

fn main() {
    print(int_arm(0), int_arm(1), int_arm(2), int_arm(9));
    print(int_dense(0), int_dense(3), int_dense(5), int_dense(6));
    print(many(0), many(3), many(4), many(77));
    print(str_arm("x"), str_arm("yy"), str_arm("q"));
    print(bool_arm(true), bool_arm(false));
    print(enum_arm(Color.Red), enum_arm(Color.Green), enum_arm(Color.Blue));
    print(payload(Shape.Circle(4)), payload(Shape.Square(5)), payload(Shape.Empty));
    print(bind(0), bind(21));
    print(nested(0, 0), nested(0, 1), nested(1, 0), nested(1, 1));
    print(early(1), early(2));
}
"#,
        "100 200 300 -1\n10 13 15 -5\na d e z\n1 2 0\nT F\n1 2 3\n48 25 0\n0 42\n00 0x x0 xx\n11 20",
    );
}

#[test]
fn parity_match_expressions_and_enum_patterns() {
    assert_three_engine_parity(
        "match_enums",
        r#"
enum Shape {
    Circle(r),
    Square(s),
    Empty
}

fn classify(n: int): string {
    let out = "many";
    match n {
        0 => { out = "zero"; },
        1 => { out = "one"; },
        _ => { out = "many"; },
    }
    return out;
}

fn area_approx(s: Shape): int {
    let out = 0;
    match s {
        Shape.Circle(r) => { out = 3 * r * r; },
        Shape.Square(side) => { out = side * side; },
        Shape.Empty => { out = 0; },
    }
    return out;
}

fn main() {
    print(classify(0), classify(1), classify(42));
    print(area_approx(Shape.Circle(4)), area_approx(Shape.Square(5)), area_approx(Shape.Empty));
}
"#,
        "zero one many\n48 25 0",
    );
}

#[test]
fn parity_try_catch_and_defer_lifo() {
    assert_three_engine_parity(
        "try_catch_defer",
        r#"
fn risky(flag: bool): int {
    defer { print("d1"); }
    defer { print("d2"); }
    if flag {
        throw "boom";
    }
    return 99;
}

fn main() {
    try {
        let v = risky(true);
        print(v);
    } catch (e) {
        print("caught:", e);
    }
    print(risky(false));
}
"#,
        "d2\nd1\ncaught: boom\nd2\nd1\n99",
    );
}

#[test]
fn parity_defer_unwinding_scopes_rethrow_and_exactly_once() {
    assert_three_engine_parity(
        "defer_unwinding",
        r#"
fn inner(): int {
    defer { print("inner-d1"); }
    defer { print("inner-d2"); }
    let t = 1;
    if t == 1 { throw "E1"; }
    return 0;
}
fn outer(): int {
    defer { print("outer-d1"); }
    try {
        inner();
    } catch (e) {
        print("outer caught", e);
    }
    print("outer continues");
    return 7;
}
fn rethrow(): int {
    defer { print("rt-d"); }
    try {
        let x = inner();
        return x;
    } catch (e) {
        print("rt caught", e);
        throw "E2";
    }
    return 0;
}
fn early(flag: bool): int {
    defer { print("early-d1"); }
    if flag {
        defer { print("early-d-inner"); }
        return 1;
    }
    defer { print("early-d2"); }
    return 2;
}
fn nested_scopes(): int {
    defer { print("ns-outer"); }
    {
        defer { print("ns-a"); }
        {
            defer { print("ns-b"); }
            throw "E3";
        }
    }
    return 0;
}
fn calls(): int {
    defer { print("calls-d"); }
    let a = early(true);
    let b = early(false);
    return a + b;
}

fn main() {
    print(outer());
    try { rethrow(); } catch (e) { print("main caught", e); }
    print(early(true), early(false));
    try { nested_scopes(); } catch (e) { print("main caught", e); }
    print(calls());
}
"#,
        "inner-d2\ninner-d1\nouter caught E1\nouter continues\nouter-d1\n7\n\
         inner-d2\ninner-d1\nrt caught E1\nrt-d\nmain caught E2\n\
         early-d-inner\nearly-d1\nearly-d2\nearly-d1\n1 2\n\
         ns-b\nns-a\nns-outer\nmain caught E3\n\
         early-d-inner\nearly-d1\nearly-d2\nearly-d1\ncalls-d\n3",
    );
}

#[test]
fn parity_stdlib_json_and_path_and_math_constants() {
    assert_three_engine_parity(
        "stdlib_json_math",
        r#"
import Math;
fn main() {
    let obj = JSON.parse("{\"k\":42,\"ok\":true}");
    print(obj["k"], obj["ok"]);
    print(Math.PI > 3.14, Math.sqrt(16.0));
}
"#,
        "42 true\ntrue 4",
    );
}

#[test]
fn parity_stdlib_path_env_process_time() {
    // Flat NativeFn / Spec / .adesh-static APIs shared across Interpreter,
    // Cranelift Native JIT, and Adesh Native JIT.
    assert_three_engine_parity(
        "stdlib_path_env_process_time",
        r#"
import Path;
import Env;
import Process;
import Time;
fn main() {
    print(Path.basename("/tmp/note.txt"));
    print(Path.dirname("/tmp/note.txt"));
    print(Env.has("PATH"));
    print(Process.processId() > 0);
    print(Time.now_ms() > 0);
}
"#,
        "note.txt\n/tmp\ntrue\ntrue\ntrue",
    );
}

#[test]
fn parity_process_run_forwards_argv() {
    // Regression: DynArray/RawArray argv used to be dropped by extract_string_array,
    // and Cranelift CallBuiltin stripped CommandResult method callables.
    assert_three_engine_parity(
        "process_run_forwards_argv",
        r#"
import Process;
fn main() {
    let result = Process.run("/bin/echo", ["parity-argv"]);
    print(result.success());
    print(result.stdoutText().trim());
}
"#,
        "true\nparity-argv",
    );
}

#[test]
fn parity_json_stringify_ints_and_arrays() {
    // Interpreter Number whole-ints stringify as JSON ints; typed array
    // literals stringify as JSON arrays on Cranelift (RawArray/DynArray).
    assert_three_engine_parity(
        "json_stringify_ints_and_arrays",
        r#"
fn main() {
    print(JSON.stringify({a: 1}));
    print(JSON.stringify({a: 1.5}));
    print(JSON.stringify([1, 2, 3]));
}
"#,
        "{\"a\":1}\n{\"a\":1.5}\n[1,2,3]",
    );
}

#[test]
fn parity_stdlib_encoding_crypto_random_native_modules() {
    // NativeFn-backed stdlib namespaces that previously resolved to Null on
    // Cranelift because BuiltinRegistry wrappers looked up lowercase names
    // (`encoding.base64Encode`) while create_stdlib registers PascalCase.
    assert_three_engine_parity(
        "stdlib_encoding_crypto_random",
        r#"
import Encoding;
import Crypto;
import Random;
fn main() {
    print(Encoding.base64Encode("hi"));
    print(Encoding.hexEncode("ab"));
    print(Crypto.sha256("a"));
    print(Random.int(5, 6));
}
"#,
        "aGk=\n6162\nca978112ca1bbdcafac231b39a23dc4da786eff8147c4e72b9807785afee48bb\n5",
    );
}

#[test]
fn parity_std_bit_intrinsics_width64() {
    // Cranelift previously failed: `std` was not seeded via jit_get_stdlib_module,
    // and NativeFn Int args shrank via infer_int_value_type (204 → U8).
    // Adesh previously printed garbage for bit_mask because U64 returns were
    // unboxed as tagged handles.
    assert_three_engine_parity(
        "std_bit_intrinsics",
        r#"
fn main() {
    let folded = 0b1010_1010 ^ 0x5A ^ 0x3C;
    let hashed = std.rotate_left(folded, 3);
    print(folded);
    print(hashed);
    print(std.bit_count(hashed));
    print(std.leading_zeros(0x80));
    print(std.bit_mask(4));
    print(std.bit_test(hashed, 5));
    print(std.bit_test(hashed, 9));
    print(std.bit_extract(0xABCD, 4, 8));
}
"#,
        "204\n1632\n4\n56\n15\ntrue\ntrue\n188",
    );
}

#[test]
fn parity_nested_array_object_index_no_refcell_ice() {
    // aot_get_index_i64_unboxed used to call aot_store_value while
    // AOT_RUNTIME_VALUES was borrowed → RefCell re-entrancy ICE on Adesh NJIT.
    assert_three_engine_parity(
        "nested_array_object_index",
        r#"
fn main() {
    let rows = [{a: 1}, {a: 2}, {a: 3}];
    print(rows[0].a);
    print(rows[1].a);
    print(rows[2].a);
}
"#,
        "1\n2\n3",
    );
}

#[test]
fn parity_input_mock_chain() {
    // Adesh previously aborted on undefined `input`, and did not desugar
    // `expr.mock(v)` to seed playback before evaluating `expr`.
    assert_three_engine_parity(
        "input_mock_chain",
        r#"
fn main() {
    let name = input("name:").mock(["Ada"]);
    let lang = input.select("lang:", ["Rust", "Adesh"]).mock(["Adesh"]);
    let idx = input.selectEnum("n:", ["one", "two", "three"]).mock(["two"]);
    let key = input.selectKey("k:", {a: "Alpha", b: "Beta"}).mock(["Beta"]);
    print(name);
    print(lang);
    print(idx);
    print(key);
}
"#,
        "Ada\nAdesh\n2\nb",
    );
}

#[test]
fn parity_raw_pointer_byte_index() {
    // Adesh treated `*u8` (HirType::Class("*u8")) as a runtime array handle,
    // so `p[i]` used aot_get_index and printed null.
    assert_three_engine_parity(
        "raw_pointer_byte_index",
        r#"
fn main() {
    unsafe {
        let p: *u8 = alloc(4);
        p[0] = 65;
        p[1] = 66;
        print(p[0]);
        print(p[1]);
        free(p);
    }
}
"#,
        "65\n66",
    );
}

#[test]
fn parity_untyped_shift_width64() {
    // ConstI64 used to shrink `1` to U8 so `1 << 8` hit trap_shift_overflow (SIGILL).
    assert_three_engine_parity(
        "untyped_shift_width64",
        r#"
fn main() {
    print(1 << 8);
    print(1 << 31);
    print(std.rotate_right(1, 1) == (1 << 63));
}
"#,
        "256\n2147483648\ntrue",
    );
}

#[test]
fn parity_runtime_decorators_log_cache_validate() {
    // Decorator defs were dropped in HIR (empty Block), so Cranelift called
    // jit_call_closure on 0 and Adesh silently skipped wrappers. Rewrite now
    // binds Runtime phases as functions and expands `@dec` into top-level lets.
    assert_three_engine_parity(
        "runtime_decorators",
        r#"
decorator log(target, meta) {
    return fn(a, b) {
        print("calling", meta.name);
        return target(a, b);
    };
}

decorator validate(target, meta) {
    return fn(x) {
        if (x < 0) {
            return null;
        }
        return target(x);
    };
}

@log
fn add(x, y) {
    return x + y;
}

@validate
fn double(n) {
    return n * 2;
}

fn main() {
    print(add(2, 3));
    print(double(4));
    print(double(-1));
}
"#,
        "calling add\n5\n8\nnull",
    );
}

#[test]
fn parity_oop_super_ctor_and_inherited_methods() {
    // Cranelift previously failed to resolve `super`, skipped constructors in
    // `__new_class`, and could not walk subclass→parent method links.
    assert_three_engine_parity(
        "oop_super_and_inheritance",
        r#"
class Person {
    Person(name, age) {
        this.name = name;
        this.age = age;
    }
    fn greet() {
        print("Hello", this.name);
    }
    fn getAge() {
        return this.age;
    }
    fn toString() {
        return this.name + " (" + this.age + ")";
    }
}

class Employee extends Person {
    Employee(name, age, department) {
        super(name, age);
        this.department = department;
    }
    fn greet() {
        print("Hello", this.name, "from", this.department);
    }
    fn getInfo() {
        return this.toString() + " - " + this.department;
    }
}

fn main() {
    let p = new Person("Alice", 30);
    p.greet();
    print(p.toString());
    let e = new Employee("Bob", 25, "Engineering");
    e.greet();
    print(e.getInfo());
    print(e.getAge());
}
"#,
        "Hello Alice\nAlice (30)\nHello Bob from Engineering\nBob (25) - Engineering\n25",
    );
}

#[test]
fn parity_dict_index_set_ctor_and_keys() {
    // Cranelift previously: Set() unresolved, obj["k"]= wiped via i64 index,
    // typed `let d: dict` unbound, and dict get returned handles so `>` broke.
    assert_three_engine_parity(
        "dict_set_keys",
        r#"
fn main() {
    let freq: dict;
    freq["apple"] = 1;
    freq["apple"] = freq["apple"] + 2;
    freq["banana"] = 1;
    print(freq["apple"]);
    print(freq.keys().len());
    let s = Set(["a", "b", "a"]);
    print(s.size());
    print(s.contains("a"));
    print(s.contains("z"));
}
"#,
        "3\n2\n2\ntrue\nfalse",
    );
}

#[test]
fn parity_float_array_index_and_arithmetic() {
    // Adesh previously left float Index bits in GPRs (denormals / wrong ALU)
    // and boxed dotted literals as Float so typeof(1.0) collapsed to u8.
    // (Array-element typeof still differs: interp f32 / Cranelift u8 / Adesh f64.)
    assert_three_engine_parity(
        "float_array_index",
        r#"
fn main() {
    print(typeof(1.0), typeof(1.5));
    let v = [1.0, 2.0, 3.0];
    print(v[0], v[1]);
    print(v[0] + v[1]);
    print(1.0 + v[1]);
    print(v[0] * 2.0);
}
"#,
        "f64 f64\n1 2\n3\n3\n2",
    );
}

#[test]
fn parity_parallel_and_array_foreach() {
    assert_three_engine_parity(
        "parallel_foreach",
        r#"
import Parallel;
fn main() {
    print(Parallel.sum([1, 2, 3, 4]));
    print(Parallel.workers() > 0);
    let items = ["a", "b"];
    items.forEach(fn(x) { print(x); });
    Parallel.forEach(0, 3, fn(i) { print(i); });
}
"#,
        "10\ntrue\na\nb\n0\n1\n2",
    );
}

fn fuzz_assert_three_engines(family: &str, case_idx: usize, start_seed: u64, src: &str) {
    let f = write_temp(src);
    let interp = run_engine(&["run", "--backend=interpreter", "--quiet"], f.path(), None);
    let cranelift = run_engine(
        &["run", "--njit", "--jit-backend=cranelift", "--quiet"],
        f.path(),
        Some("[engine] Cranelift Native JIT"),
    );
    let adesh_njit = run_engine(
        &["run", "--adesh-njit", "--quiet"],
        f.path(),
        Some("[engine] Adesh Native JIT"),
    );
    assert_eq!(
        interp.exit_code,
        Some(0),
        "{family}/{case_idx} start=0x{start_seed:x} interp failed: {}",
        interp.stderr
    );
    assert_eq!(
        cranelift.exit_code,
        Some(0),
        "{family}/{case_idx} start=0x{start_seed:x} cranelift failed: {}",
        cranelift.stderr
    );
    assert_eq!(
        adesh_njit.exit_code,
        Some(0),
        "{family}/{case_idx} start=0x{start_seed:x} adesh-njit failed: {}",
        adesh_njit.stderr
    );
    assert_eq!(
        cranelift.stdout, interp.stdout,
        "{family}/{case_idx} start=0x{start_seed:x} cranelift diverged:\nsrc:\n{src}"
    );
    assert_eq!(
        adesh_njit.stdout, interp.stdout,
        "{family}/{case_idx} start=0x{start_seed:x} adesh-njit diverged:\nsrc:\n{src}"
    );
}

#[test]
fn seeded_differential_fuzzing_three_engines() {
    // Deterministic LCG covering mixed smoke + short-circuit, loops,
    // recursion, closures, collections, enums/match, exceptions/defer, stdlib.
    use std::cell::Cell;
    let seed = Cell::new(0x5EED_2026_1208_u64);
    let next_u64 = || -> u64 {
        let next = seed
            .get()
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        seed.set(next);
        next
    };

    // Family: mixed_legacy (kept for reproducibility of historical seeds).
    for case_idx in 0..15 {
        let start = seed.get();
        let a = ((next_u64() % 40) as i64) - 20;
        let b = ((next_u64() % 19) as i64) + 1;
        let c = ((next_u64() % 30) as i64) - 10;
        let limit = ((next_u64() % 8) as i64) + 2;
        let thresh = ((next_u64() % 20) as i64) - 5;
        let src = format!(
            r#"
fn step(x: int, y: int): int {{
    if x > {thresh} {{
        return x * 2 - y;
    }} else {{
        return x + y * 3;
    }}
}}
fn main() {{
    let acc: int = {a};
    let arr = [{a}, {b}, {c}];
    arr.push(acc + {b});
    let i: int = 0;
    while i < {limit} {{
        acc = step(acc, {b} + i);
        if acc % 3 == 0 {{
            acc = acc + 7;
        }}
        i = i + 1;
    }}
    let mapped = arr.map(fn(v) {{ return v + {c}; }});
    print(acc, arr.len(), mapped, acc > {c}, acc == {a});
}}
"#
        );
        fuzz_assert_three_engines("mixed_legacy", case_idx, start, &src);
    }

    for case_idx in 0..6 {
        let start = seed.get();
        let a = ((next_u64() % 7) as i64) + 1;
        let b = ((next_u64() % 7) as i64) + 1;
        let src = format!(
            r#"
fn bump(c: int): boolean {{
    print("b", c);
    return c > 0;
}}
fn main() {{
    let x = bump({a}) && bump({b});
    let y = bump(0) || bump({a});
    print(x, y);
}}
"#
        );
        fuzz_assert_three_engines("short_circuit", case_idx, start, &src);
    }

    for case_idx in 0..4 {
        let start = seed.get();
        let n = ((next_u64() % 8) as i64) + 1;
        let src = format!(
            r#"
fn sum(k: int): int {{
    if k <= 0 {{
        return 0;
    }}
    return k + sum(k - 1);
}}
fn main() {{
    print(sum({n}));
}}
"#
        );
        fuzz_assert_three_engines("recursion", case_idx, start, &src);
    }

    for case_idx in 0..6 {
        let start = seed.get();
        let a = ((next_u64() % 9) as i64) - 4;
        let b = ((next_u64() % 9) as i64) - 4;
        let src = format!(
            r#"
enum Choice {{ A, B(int) }}
fn main() {{
    let c = Choice.B({a});
    let r = match c {{
        Choice.A => 0,
        Choice.B(v) => v + {b},
        _ => -1,
    }};
    print(r);
}}
"#
        );
        fuzz_assert_three_engines("enums_match", case_idx, start, &src);
    }

    for case_idx in 0..4 {
        let start = seed.get();
        let tag = ((next_u64() % 3) as i64) + 1;
        let src = format!(
            r#"
fn main() {{
    defer {{ print("d1"); }}
    defer {{ print("d2"); }}
    try {{
        if {tag} == 1 {{
            throw "E1";
        }}
        print("ok");
    }} catch (e) {{
        print("caught", e);
    }}
    print("done");
}}
"#
        );
        fuzz_assert_three_engines("exceptions_defer", case_idx, start, &src);
    }

    for case_idx in 0..4 {
        let start = seed.get();
        let n = ((next_u64() % 5) as i64) + 2;
        let src = format!(
            r#"
import Math;
import Path;
fn main() {{
    print(Math.sqrt({n}.0 * {n}.0) == {n}.0);
    print(Path.basename("/x/y{n}.txt"));
}}
"#
        );
        fuzz_assert_three_engines("stdlib_native", case_idx, start, &src);
    }

    for case_idx in 0..5 {
        let start = seed.get();
        let a = ((next_u64() % 6) as i64) + 1;
        let b = ((next_u64() % 6) as i64) + 1;
        let c = ((next_u64() % 6) as i64) + 1;
        let src = format!(
            r#"
fn main() {{
    let arr = [{a}, {b}, {c}];
    let tup = ({a}, {b});
    let s: set = {{}};
    s.insert({a});
    s.insert({b});
    print(len(arr), arr[0] + arr[1] + arr[2]);
    print(tup.0 + tup.1);
    print(s.contains({a}));
    print(JSON.stringify(arr));
}}
"#
        );
        fuzz_assert_three_engines("collections_json", case_idx, start, &src);
    }

    for case_idx in 0..4 {
        let start = seed.get();
        let n = ((next_u64() % 5) as i64) + 1;
        let src = format!(
            r#"
fn add(x: int): int {{
    return x + {n};
}}
fn mul2(x: int): int {{
    return x * 2;
}}
fn main() {{
    print(add(10));
    print(mul2({n}) + add(1));
}}
"#
        );
        fuzz_assert_three_engines("closures_fn_values", case_idx, start, &src);
    }
}
