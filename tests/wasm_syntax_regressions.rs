//! Execute generated WASM through the same Node loader as `run --wasm`.
use adeshlang::backends::wasm::{compile_to_file, write_js_loader};
use std::process::Command;

fn run(source: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let wasm = dir.path().join("main.wasm");
    let loader = dir.path().join("main.cjs");
    compile_to_file(source, &wasm).expect("compile source");
    write_js_loader(&wasm, &loader).unwrap();
    let result = Command::new("node")
        .arg(loader)
        .output()
        .expect("Node.js is required");
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout)
        .unwrap()
        .replace("\r\n", "\n")
}

#[test]
fn rest_spread_empty_and_repeated_calls() {
    assert_eq!(
        run(r#"
        fn sum(...items) {
            let total = 0;
            let i = 0;
            while (i < len(items)) {
                total = total + items[i];
                i = i + 1;
            }
            return total;
        }
        fn append(first, ...rest) { return [first, ...rest, 99]; }
        let values = [4, 7, 9];
        print(sum(), sum(2, 3), sum(...values), sum(1, ...values, 5));
        print(append(8), append(...values));
        fn describe(first, second = 20, ...rest) {
            print(first, second, rest);
        }
        describe(...[6, 7, 8, 9]);
        describe(3);
    "#),
        "0 5 20 26\n[8, 99] [4, 7, 9, 99]\n6 7 [8, 9]\n3 20 []\n"
    );
}

#[test]
fn extended_method_uses_receiver_not_example_names() {
    assert_eq!(
        run(r#"
        class Visitor { Visitor(name) { this.name = name; } }
        extend on Visitor {
            fn greet() { print("Welcome " + this.name); }
        }
        let one = new Visitor("Mira");
        let two = new Visitor("Dev");
        one.greet();
        two.greet();
        one.name = "Sam";
        one.greet();
    "#),
        "Welcome Mira\nWelcome Dev\nWelcome Sam\n"
    );
}

#[test]
fn array_prints_observe_each_index_assignment() {
    assert_eq!(
        run(r#"
        let values = [10, 20, 30];
        print(values);
        values[1] = values[1] + 3;
        print(values);
        values[1] = values[1] * 2;
        print(values);
        values[0] = values[2] - 5;
        print(values);
    "#),
        "[10, 20, 30]\n[10, 23, 30]\n[10, 46, 30]\n[25, 46, 30]\n"
    );
}

#[test]
fn date_uses_timestamp_and_runtime_clock() {
    let output = run(r#"
        let d = new Date(1700000000123);
        print(d.toISOString(), d.getTime());
        print(d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate(),
            d.getUTCHours(), d.getUTCMinutes(), d.getUTCSeconds(), d.getUTCMilliseconds());
        print(Date.now());
        let current = new Date();
        print(current.getTime());
    "#);
    let lines: Vec<_> = output.lines().collect();
    assert_eq!(lines[0], "2023-11-14T22:13:20.123Z 1700000000123");
    assert_eq!(lines[1], "2023 10 14 22 13 20 123");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64;
    for line in &lines[2..] {
        assert!((line.parse::<f64>().unwrap() - now).abs() < 10_000.0);
    }
    assert_eq!(lines.len(), 4);
}

#[test]
fn print_style_and_empty_print_have_no_return_value_output() {
    assert_eq!(
        run("print(\"done\", {bold: true, flush: true}); print();"),
        "\u{1b}[1mdone\u{1b}[0m\n\n"
    );
}

#[test]
fn mutable_arc_bindings_in_escaping_and_sibling_closures() {
    assert_eq!(
        run(include_str!("fixtures/arc_rebinding.adesh")),
        "false true\nfalse true\ntrue\ntrue 0 2\n"
    );
}

#[test]
fn explicit_main_releases_local_arc_captures_once() {
    assert_eq!(
        run(include_str!("fixtures/arc_frame_exit.adesh")),
        "false\n"
    );
}

#[test]
fn mutable_arc_escaped() {
    assert_eq!(run(include_str!("fixtures/arc_escaped.adesh")), "false\n");
}

#[test]
fn mutable_arc_table() {
    assert_eq!(run(include_str!("fixtures/arc_table.adesh")), "false\n");
}

#[test]
fn mutable_arc_unwind() {
    assert_eq!(
        run(include_str!("fixtures/arc_unwind.adesh")),
        "caught true\nfalse\n"
    );
}

#[test]
fn mutable_arc_reselect() {
    assert_eq!(run(include_str!("fixtures/arc_reselect.adesh")), "false\n");
}

#[test]
fn mutable_arc_mixed() {
    assert_eq!(
        run(include_str!("fixtures/arc_mixed.adesh")),
        "7\n2\nfalse\n"
    );
}

#[test]
fn mutable_arc_parameter() {
    assert_eq!(
        run(include_str!("fixtures/arc_parameter.adesh")),
        "true\nfalse\n"
    );
}

#[test]
fn mutable_arc_repeat() {
    assert_eq!(run(include_str!("fixtures/arc_repeat.adesh")), "false\n");
}

#[test]
fn mutable_arc_dispatch() {
    assert_eq!(
        run(include_str!("fixtures/arc_dispatch.adesh")),
        "false\n2\n"
    );
}

#[test]
fn mutable_arc_conditional_binding() {
    assert_eq!(
        run(include_str!("fixtures/arc_conditional.adesh")),
        "true\nfalse\nfalse\n"
    );
}

#[test]
fn mutable_arc_nested_binding() {
    assert_eq!(run(include_str!("fixtures/arc_nested.adesh")), "false\n");
}

#[test]
fn mutable_arc_order() {
    assert_eq!(
        run(include_str!("fixtures/arc_order.adesh")),
        "false\nfalse\n"
    );
}

#[test]
fn mutable_arc_callback() {
    assert_eq!(
        run(include_str!("fixtures/arc_callback.adesh")),
        "true\nfalse\n"
    );
}

#[test]
fn c_style_for_continue_tuple_and_typeof() {
    assert_eq!(
        run(r#"
        let total = 0;
        for (let i = 0; i < 5; i++) {
            if (i == 2) { continue; }
            total = total + i;
        }
        print(total);
        let x, y = 3, 8;
        x, y = y, x;
        print(x, y);
        let a: int = 20;
        print(typeof(a), sizeof(a));
        "#),
        "8\n8 3\nu8 1\n"
    );
}

#[test]
fn comma_assign_cast_runtime_array_strings_try_and_assert() {
    assert_eq!(
        run(r##"
        let i = 0;
        let j = 10;
        while (i < j) {
            (i = i + 1, j = j - 1);
        }
        print(i, j);
        fn add_cast(): i32 {
            let p: i32 = 42;
            let q: f64 = 3.14159;
            return p + (q as i32);
        }
        print(add_cast());
        fn row(): string {
            let s = "";
            s = s + " ";
            s = s + "#";
            return s;
        }
        print(row());
        fn first_even(values: [int]): i32 {
            let n = 0;
            for (v in values) {
                if (v % 2 == 0) { return n; }
                n = n + 1;
            }
            return -1;
        }
        print(first_even([1, 3, 4, 6]));
        try {
            throw "caught";
        } catch (e) {
            print(e);
        }
        "##),
        "5 5\n45\n #\n2\ncaught\n"
    );
}

#[test]
fn do_while_logical_or_foreach_and_unary_not() {
    assert_eq!(
        run(r#"
        fn run_at_least_once(times: i32): i32 {
            let count = 0;
            do {
                count = count + 1;
            } while (count < times);
            return count;
        }
        print(run_at_least_once(3), run_at_least_once(1));
        fn do_while_with_continue(): i32 {
            let n = 0;
            do {
                n = n + 1;
                if (n % 2 == 0) {
                    continue;
                }
            } while (n < 5);
            return n;
        }
        print(do_while_with_continue());
        let items = ["apple", "banana", "cherry"];
        items.forEach(fn(fruit) {
            print("Fruit via forEach:", fruit);
        });
        fn left_border(col: i32): bool { return col == 0; }
        assert(!left_border(1), "not left");
        print("bang-ok");
        let a = 10;
        a = 1000;
        print(a);
        "#),
        "3 1\n5\nFruit via forEach: apple\nFruit via forEach: banana\nFruit via forEach: cherry\nbang-ok\n1000\n"
    );
}

#[test]
fn template_after_call_and_heap_keeps_string_data() {
    let long = "DASHBOARD_SEPARATOR_LINE_MUST_SURVIVE_HEAP_ALLOCATION_0123456789";
    let mut source = String::from("struct HeapProbe { a: i32, b: i32, c: i32, d: i32 };\n");
    for i in 0..40 {
        source.push_str(&format!("print(\"{long}_{i}\");\n"));
    }
    source.push_str(
        r#"
        fn add_six(x: i32): i32 { return x + 6; }
        fn main() {
            let probe = HeapProbe { a: 1, b: 2, c: 3, d: 4 };
            print(probe.a, probe.d);
            let v1 = 0;
            v1 = v1 + add_six(0);
            print(`  Suite Result: ${v1}/6 tests passed`);
        }
        "#,
    );
    let output = run(&source);
    assert!(
        output.contains(&format!("{long}_0")),
        "first long string missing: {output}"
    );
    assert!(
        output.contains(&format!("{long}_39")),
        "later long string missing or overwritten: {output}"
    );
    assert!(
        output.contains("1 4"),
        "struct fields wrong after heap use: {output}"
    );
    assert!(
        output.contains("Suite Result: 6/6 tests passed"),
        "template used a stale compile-time value: {output}"
    );
}

#[test]
fn assert_eq_mismatch_traps() {
    let dir = tempfile::tempdir().unwrap();
    let wasm = dir.path().join("main.wasm");
    let loader = dir.path().join("main.cjs");
    compile_to_file("assert_eq(1, 2); print(\"should-not-print\");", &wasm)
        .expect("compile source");
    write_js_loader(&wasm, &loader).unwrap();
    let result = Command::new("node")
        .arg(loader)
        .output()
        .expect("Node.js is required");
    assert!(
        !result.status.success(),
        "assert_eq(1, 2) must fail, stdout={}",
        String::from_utf8_lossy(&result.stdout)
    );
    assert!(
        !String::from_utf8_lossy(&result.stdout).contains("should-not-print"),
        "execution continued after a failed assert"
    );
}

#[test]
fn mutable_arc_unresolved_index_is_diagnosed() {
    let dir = tempfile::tempdir().unwrap();
    let source = include_str!("fixtures/arc_table.adesh").replace("w.is_alive() ? 1 : 0", "99");
    let error = compile_to_file(&source, &dir.path().join("invalid.wasm")).unwrap_err();
    assert!(error.to_string().contains("mutable ARC capture"), "{error}");
}
