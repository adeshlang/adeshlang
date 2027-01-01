//! `import { sqrt } from "Math"` means `Math.sqrt` on every engine, in the program
//! and in the files that it imports.

use std::path::Path;
use std::process::{Command, Output};

fn adesh(args: &[&str], file: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_adesh"))
        .args(args)
        .arg(file)
        .output()
        .expect("run adesh")
}

/// The last line that `program` prints, on the engine that `args` select.
fn last_line(args: &[&str], file: &Path) -> String {
    let output = adesh(args, file);
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(
        output.status.success(),
        "{args:?}: {text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    lines.next_back().unwrap_or_default().to_string()
}

const ENGINES: [&[&str]; 3] = [
    &["run", "--interpreter"],
    &["run", "--njit"],
    &["run", "--adesh-njit"],
];

#[track_caller]
fn prints(files: &[(&str, &str)], expected: &str) {
    let dir = tempfile::tempdir().unwrap();
    for (name, source) in files {
        std::fs::write(dir.path().join(name), source).unwrap();
    }
    let main = dir.path().join(files[0].0);
    for engine in ENGINES {
        assert_eq!(last_line(engine, &main), expected, "{engine:?}");
    }
}

#[test]
fn names_follow_their_scope() {
    prints(
        &[(
            "main.adesh",
            r#"
import { sqrt, max, PI } from "Math";
import "Math" as M;
fn local(): int { let sqrt = 5; return sqrt; }
fn param(max: int): int { return max + 1; }
fn hidden(): int { let M = 7; return M; }
fn nested(x: f64): f64 { let f = fn(y: f64) { return sqrt(y); }; return f(x); }
fn whole(x: f64): f64 { return M.sqrt(x); }
print(local(), param(1), hidden(), nested(9.0), whole(25.0), sqrt(4.0), max(3, 4), PI);
"#,
        )],
        "5 2 7 3.0 5.0 2.0 4 3.141592653589793",
    );
}

#[test]
fn modules_that_were_only_imported_whole() {
    prints(
        &[(
            "main.adesh",
            r#"
import { add } from "Simd";
import { map } from "Parallel";
import { pid } from "Process";
import { base64Encode } from "Encoding";
import { stringify } from "JSON";
import "JSON" as J;
print(add([1.0, 2.0], [3.0, 4.0]), map([1, 2], fn(x) { return x * 2; }), pid() > 0);
print(base64Encode("hi"), stringify([1, 2]), J.stringify([3]));
"#,
        )],
        "aGk= [1,2] [3]",
    );
}

#[test]
fn an_imported_file_can_use_standard_modules() {
    prints(
        &[
            (
                "main.adesh",
                "import { root, top } from \"./lib\";\nprint(root(16.0), top(3, 4));\n",
            ),
            (
                "lib.adesh",
                r#"
import "Math" as M;
import { max } from "Math";
export fn root(x: f64): f64 { return M.sqrt(x); }
export fn top(a: int, b: int): int { return max(a, b); }
"#,
            ),
        ],
        "4.0 4",
    );
}

#[test]
fn a_name_that_the_module_lacks_is_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join("main.adesh");
    std::fs::write(
        &main,
        "import { sqroot } from \"Math\";\nprint(sqroot(4));\n",
    )
    .unwrap();
    for engine in ENGINES {
        let output = adesh(engine, &main);
        let text = [output.stdout, output.stderr].concat();
        let text = String::from_utf8_lossy(&text);
        assert!(!output.status.success(), "{engine:?}: {text}");
        assert!(
            text.contains("module 'Math' has no export named 'sqroot'"),
            "{engine:?}: {text}"
        );
    }
}
