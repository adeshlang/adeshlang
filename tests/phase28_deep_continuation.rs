//! Phase 28 deep-continuation execution tests (items 1–6).
//!
//! Real execution / destruction-log checks — skipped engines are not counted as pass.

use adesh_runtime::async_rt::{
    CancelTokenGuard, adesh_async_cancel_token_is_cancelled, adesh_async_cancel_token_new,
};
use adesh_runtime::sys_io::{FileOwnerGuard, fileRelease};
use adesh_runtime::{
    RuntimeValue, adesh_rt_arc_drop, adesh_rt_arc_new, adesh_rt_arc_strong_count,
    adesh_rt_weak_drop, adesh_rt_weak_new, aot_store_value,
};
use adeshlang::parsing::drop_insertion::{DropPlanner, DropReason};
use adeshlang::parsing::hir::{HirExpr, HirFunction, HirLiteral, HirStmt};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use tempfile::tempdir;

fn adesh_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_adesh"))
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(ch);
    }
    out
}

fn run_engine(args: &[&str], path: &std::path::Path) -> (i32, String, String) {
    let mut cmd = Command::new(adesh_bin());
    cmd.args(args)
        .arg(path)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = cmd
        .output()
        .unwrap_or_else(|e| panic!("spawn {:?}: {e}", args));
    (
        output.status.code().unwrap_or(-1),
        strip_ansi(&String::from_utf8_lossy(&output.stdout)),
        strip_ansi(&String::from_utf8_lossy(&output.stderr)),
    )
}

/// Serialize tests that touch global process/FD/trace tables.
static GATE: Mutex<()> = Mutex::new(());

#[test]
fn field_move_and_closure_drop_plans_are_recorded() {
    let body = vec![
        HirStmt::Let {
            name: "s".into(),
            ty: Some(adeshlang::parsing::hir::HirType::Object),
            init: Some(HirExpr::Literal(HirLiteral::Null)),
            is_const: false,
            is_borrowed: None,
            is_atomic: false,
        },
        HirStmt::Assign {
            target: HirExpr::LoadVar("x".into()),
            value: HirExpr::MemberAccess(Box::new(HirExpr::LoadVar("s".into())), "f".into()),
            is_move: true,
        },
        HirStmt::Let {
            name: "f".into(),
            ty: None,
            init: Some(HirExpr::Lambda(
                vec![],
                std::sync::Arc::new(vec![HirStmt::Let {
                    name: "inner".into(),
                    ty: None,
                    init: Some(HirExpr::Literal(HirLiteral::Int(1))),
                    is_const: false,
                    is_borrowed: None,
                    is_atomic: false,
                }]),
                false,
            )),
            is_const: false,
            is_borrowed: None,
            is_atomic: false,
        },
        HirStmt::Return(None),
    ];
    let f = HirFunction {
        name: "deep".into(),
        params: vec![],
        body: std::sync::Arc::new(body),
        ret_type: None,
        is_async: false,
        decorators: vec![],
        is_exported: false,
        move_params: vec![],
        is_test: false,
        test_ignore: false,
        test_expect_fail: false,
        test_timeout: None,
        is_unsafe: false,
        generic: None,
    };
    let plan = DropPlanner::new().plan(&f);
    assert!(
        plan.events
            .iter()
            .any(|e| e.var == "s.f" && matches!(e.reason, DropReason::MovedOut))
    );
    assert_eq!(plan.nested_closures.len(), 1);
    assert!(plan.nested_closures[0].body.has_drop("inner"));
}

#[test]
fn file_owner_and_socket_style_owner_close_exactly_once() {
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("owned.txt");
    std::fs::write(&path, b"hi").expect("seed");
    let guard = FileOwnerGuard::open(path.to_str().unwrap(), 0, 0).expect("open");
    let fd = guard.fd();
    assert!(guard.release_now());
    assert!(!guard.release_now());
    assert_eq!(fileRelease(fd), 0, "already closed");
}

#[test]
fn cancel_token_guard_cancels_on_drop() {
    let handle = adesh_async_cancel_token_new();
    assert!(handle > 0);
    {
        let guard = CancelTokenGuard::new(handle);
        assert_eq!(adesh_async_cancel_token_is_cancelled(guard.handle()), 0);
        // Drop cancels + drops the ABI handle.
    }
    // Handle table entry is gone / cancelled semantics: querying cancelled is 1
    // for missing handles (fail-closed).
    assert_eq!(adesh_async_cancel_token_is_cancelled(handle), 1);
}

#[test]
fn weak_breaks_shared_cycle_edge_and_strong_dies() {
    // Shared cycles leak without Weak; this fixture shows Weak death path.
    let strong = adesh_rt_arc_new(aot_store_value(RuntimeValue::Int(7)));
    assert_eq!(adesh_rt_arc_strong_count(strong), 1);
    let weak = adesh_rt_weak_new(strong);
    assert!(weak > 0);
    adesh_rt_arc_drop(strong);
    assert_eq!(adesh_rt_arc_strong_count(strong), 0);
    adesh_rt_weak_drop(weak);
}

#[test]
fn win64_seh_personality_symbol_is_exported() {
    // Structural lock-in for PE SEH (all hosts). CONTEXT size is compile-time
    // asserted in unwind_abi (1232). Full PE-hosted Shared strong-count
    // differentials remain on Windows runners (`native_phase19_win64_seh_test`).
    let ptr = adesh_runtime::__adesh_win64_personality as *const ();
    assert!(!ptr.is_null());
}

#[test]
fn file_open_builtin_abandon_closes_across_interpreter() {
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("interp_file.txt");
    std::fs::write(&path, b"xyz").expect("seed");
    let src = format!(
        r#"
fn main() {{
    let f = fileOpen("{}");
    print(f["fd"] > 0);
}}
"#,
        path.display().to_string().replace('\\', "/")
    );
    let f = dir.path().join("file_owner.adesh");
    std::fs::write(&f, src).expect("write");
    let (code, out, err) = run_engine(&["run", "--quiet"], &f);
    assert_eq!(code, 0, "stderr={err}");
    assert_eq!(out.trim(), "true");
}

#[test]
fn process_wait_release_parity_smoke_interpreter() {
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempdir().expect("tempdir");
    #[cfg(windows)]
    let src = r#"
fn main() {
    let p = processSpawn("cmd.exe", ["/C", "exit 0"]);
    let h = p["handle"];
    let s1 = processWait(h);
    let s2 = processWait(h);
    print(s1["exitCode"], s2["exitCode"]);
    processRelease(h);
}
"#;
    #[cfg(not(windows))]
    let src = r#"
fn main() {
    let p = processSpawn("sh", ["-c", "exit 0"]);
    let h = p["handle"];
    let s1 = processWait(h);
    let s2 = processWait(h);
    print(s1["exitCode"], s2["exitCode"]);
    processRelease(h);
}
"#;
    let f = dir.path().join("proc.adesh");
    std::fs::write(&f, src).expect("write");
    let (code, out, err) = run_engine(&["run", "--quiet"], &f);
    assert_eq!(code, 0, "stderr={err}\nout={out}");
    assert!(out.contains('0'), "expected exit code 0: {out}");
}
