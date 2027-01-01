//! typeof, sizeof, inferred integer widths, and explicit casts agree on every engine.

use std::process::Command;

fn adesh() -> Command {
    Command::new(env!("CARGO_BIN_EXE_adesh"))
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes)
        .replace("\r\n", "\n")
        .lines()
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty()
                && !trimmed.contains("adeshlink:")
                && !trimmed.starts_with("engine")
                && trimmed != "ready"
        })
        .collect::<Vec<_>>()
        .join("\n")
}

const SOURCE: &str = r#"
print(typeof(0), sizeof(0), typeof(255), sizeof(255), typeof(256), sizeof(256));
print(typeof(-1), sizeof(-1), typeof(-129), sizeof(-129));
print(typeof(1u8), sizeof(1u8), typeof(1u16), sizeof(1u16), typeof(1u32), sizeof(1u32));
print(typeof(1u64), sizeof(1u64), typeof(1u128), sizeof(1u128));
print(typeof(1i8), sizeof(1i8), typeof(1i16), sizeof(1i16), typeof(1i32), sizeof(1i32));
print(typeof(1i64), sizeof(1i64), typeof(1i128), sizeof(1i128));
print(typeof(42n), sizeof(42n), typeof(true), sizeof(true), typeof(1.5f32), sizeof(1.5f32));
print(typeof(2.5), sizeof(2.5));
let z: u8 = 0;
let n: i32 = 0;
let w: u32 = 1;
let s: i64 = 1;
print(typeof(z), sizeof(z), typeof(n), sizeof(n), typeof(w), sizeof(w), typeof(s), sizeof(s));
print(typeof(300 as u8), 300 as u8, typeof(-1 as u8), -1 as u8, typeof(1000 as i8), 1000 as i8);
print(typeof(255u8 as u16), sizeof(255u8 as u16), typeof(7u8 as i32), sizeof(7u8 as i32), 7u8 as i32);
print(typeof(true as i32), sizeof(true as i32), true as i32, typeof(3.9 as i32), 3.9 as i32);
print(typeof(300.75 as u8), 300.75 as u8, typeof(300.0 as i8), 300.0 as i8);
fn id(v) { return v; }
print(typeof(id(1u32)), sizeof(id(1u32)), typeof(id(1i64)), sizeof(id(1i64)));
print(typeof(id(1u128)), sizeof(id(1u128)), typeof(id(id(1u32))), sizeof(id(id(1u32))));
fn typed(x: u32) { print("param", typeof(x), sizeof(x), x); return x; }
print("pret", typeof(typed(7)), sizeof(typed(7)));
let loose = 42;
print(typeof(loose), sizeof(loose));
loose = 300;
print(typeof(loose), sizeof(loose), loose);
loose = -1;
print(typeof(loose), sizeof(loose), loose);
print(1n as u8, 300n as u8, -1i128 as u8);
print(1u128 as u8, -1i128 as u8, 9007199254740993n as f64);
let wide = 200;
print(typeof(wide + 100), sizeof(wide + 100), wide + 100);
print(typeof(1u32 + 2u32), 1u32 + 2u32);
print(340282366920938463463374607431768211456n as f64);
let wide_arr = [-1, 340282366920938463463374607431768211455u128];
print(sizeof(wide_arr), wide_arr[0], wide_arr[1]);
"#;

const EXPECTED: &str = "\
u8 1 u8 1 u16 2
i8 1 i16 2
u8 1 u16 2 u32 4
u64 8 u128 16
i8 1 i16 2 i32 4
i64 8 i128 16
bigint 16 boolean 1 f32 4
f64 8
u8 1 i32 4 u32 4 i64 8
u8 44 u8 255 i8 -24
u16 2 i32 4 7
i32 4 1 i32 3
u8 255 i8 127
u32 4 i64 8
u128 16 u32 4
param u32 4 7
param u32 4 7
pret u32 4
u8 1
u16 2 300
i8 1 -1
1 44 255
1 255 9007199254740992.0
u16 2 300
u32 3
340282366920938500000000000000000000000.0
40 -1 340282366920938463463374607431768211455";

fn run_args(args: &[&str], program: &std::path::Path) -> String {
    let output = adesh().args(args).arg(program).output().expect("run adesh");
    assert!(
        output.status.success(),
        "{args:?} failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    text(&output.stdout)
}

#[test]
fn typeof_sizeof_and_casts_agree_on_every_engine() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("types.adesh");
    std::fs::write(&program, SOURCE).unwrap();

    let engines: &[(&str, &[&str])] = &[
        ("interpreter", &["run", "--backend=interpreter", "--quiet"]),
        ("njit", &["run", "--njit", "--quiet"]),
        ("adesh-njit", &["run", "--adesh-njit", "--quiet"]),
        ("wasm", &["run", "--wasm", "--quiet"]),
    ];
    let mut failures = Vec::new();
    for (name, args) in engines {
        let got = run_args(args, &program);
        if got != EXPECTED {
            failures.push(format!("{name}:\n{got}"));
        }
    }

    let exe = dir.path().join("types_aot");
    let build = adesh()
        .args(["build", "-O0"])
        .arg(&program)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(
        build.status.success(),
        "aot build failed:\n{}",
        String::from_utf8_lossy(&build.stderr)
    );
    let output = Command::new(&exe).output().unwrap();
    assert!(output.status.success(), "aot run failed");
    let got = text(&output.stdout);
    if got != EXPECTED {
        failures.push(format!("aot:\n{got}"));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}
