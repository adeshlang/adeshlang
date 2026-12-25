//! Phase 28 certification suite — production-depth checks for remaining gaps.
//! Debug builds; skipped engines are not counted as pass.

use adesh_runtime::sys_io::{
    fileOpen, fileRelease, process_handle_is_authentic, processRelease, processWait, socketOwned,
    sys_close, sys_socket,
};
use adesh_runtime::{
    RuntimeValue, adesh_rt_arc_break_cycle, adesh_rt_arc_detect_cycle, adesh_rt_arc_drop,
    adesh_rt_arc_new, adesh_rt_arc_set, adesh_rt_arc_strong_count, aot_free_handle, aot_get_value,
    aot_store_value,
};
use adeshlang::parsing::drop_insertion::{DropPlanner, DropReason};
use adeshlang::parsing::hir::{HirExpr, HirFunction, HirLiteral, HirStmt, HirType};
use std::collections::HashMap;
use std::sync::Mutex;

static GATE: Mutex<()> = Mutex::new(());

#[test]
fn typed_residual_field_drops_use_struct_layout() {
    let mut layouts = HashMap::new();
    layouts.insert("Point".into(), vec!["x".into(), "y".into()]);
    let body = vec![
        HirStmt::Let {
            name: "p".into(),
            ty: Some(HirType::Instance("Point".into())),
            init: Some(HirExpr::Literal(HirLiteral::Null)),
            is_const: false,
            is_borrowed: None,
            is_atomic: false,
        },
        HirStmt::Assign {
            target: HirExpr::LoadVar("x".into()),
            value: HirExpr::MemberAccess(Box::new(HirExpr::LoadVar("p".into())), "x".into()),
            is_move: true,
        },
        HirStmt::Return(None),
    ];
    let f = HirFunction {
        name: "typed".into(),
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
    let plan = DropPlanner::new().with_struct_layouts(layouts).plan(&f);
    assert!(
        plan.events
            .iter()
            .any(|e| e.var == "p.x" && matches!(e.reason, DropReason::MovedOut))
    );
    assert!(
        plan.events
            .iter()
            .any(|e| e.var == "p.y" && matches!(e.reason, DropReason::Return)),
        "typed residual must drop remaining fields; plan={:?}",
        plan.events
    );
    assert!(
        !plan
            .events
            .iter()
            .any(|e| e.var == "p" && matches!(e.reason, DropReason::Return)),
        "whole aggregate must not double-drop when layout is known; plan={:?}",
        plan.events
    );
}

#[test]
fn shared_cycle_detect_and_break_allows_collection() {
    let a = adesh_rt_arc_new(aot_store_value(RuntimeValue::Object(Default::default())));
    let b = adesh_rt_arc_new(aot_store_value(RuntimeValue::Object(Default::default())));
    // A.other = B, B.other = A (strong cycle via nested Shared handle ints).
    let mut b_obj = std::collections::BTreeMap::new();
    b_obj.insert("other".into(), RuntimeValue::U64(a));
    let b_payload = aot_store_value(RuntimeValue::Object(b_obj.into()));
    assert_eq!(adesh_rt_arc_set(b, b_payload), 0);
    aot_free_handle(b_payload);

    let mut a_obj = std::collections::BTreeMap::new();
    a_obj.insert("other".into(), RuntimeValue::U64(b));
    let a_payload = aot_store_value(RuntimeValue::Object(a_obj.into()));
    assert_eq!(adesh_rt_arc_set(a, a_payload), 0);
    aot_free_handle(a_payload);

    assert_eq!(adesh_rt_arc_detect_cycle(a), 1);
    assert!(adesh_rt_arc_break_cycle(a) >= 1);
    // After break, dropping both strong refs should reach 0.
    assert_eq!(adesh_rt_arc_drop(a), 0);
    assert_eq!(adesh_rt_arc_drop(b), 0);
    assert_eq!(adesh_rt_arc_strong_count(a), 0);
    assert_eq!(adesh_rt_arc_strong_count(b), 0);
}

#[test]
fn process_capability_rejects_id_only_forgery() {
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(windows)]
    let child = std::process::Command::new("cmd.exe")
        .args(["/C", "exit", "0"])
        .spawn()
        .expect("spawn");
    #[cfg(not(windows))]
    let child = std::process::Command::new("sh")
        .args(["-c", "exit 0"])
        .spawn()
        .expect("spawn");

    // Use ABI spawn path via process table helpers indirectly: wait/release matrix.
    let path = aot_store_value(RuntimeValue::String(
        #[cfg(windows)]
        "cmd.exe".into(),
        #[cfg(not(windows))]
        "sh".into(),
    ));
    let args = aot_store_value(RuntimeValue::Array(
        vec![
            #[cfg(windows)]
            RuntimeValue::String("/C".into()),
            #[cfg(windows)]
            RuntimeValue::String("exit 0".into()),
            #[cfg(not(windows))]
            RuntimeValue::String("-c".into()),
            #[cfg(not(windows))]
            RuntimeValue::String("exit 0".into()),
        ]
        .into(),
    ));
    let cwd = aot_store_value(RuntimeValue::String(String::new()));
    let spawned = adesh_runtime::sys_io::processSpawn(path, args, cwd, 0, 0);
    assert_ne!(spawned, 0);
    let process = aot_get_value(spawned).expect("obj");
    let RuntimeValue::Object(process) = process else {
        panic!("object");
    };
    let handle = match process.get("handle") {
        Some(RuntimeValue::Int(id)) if *id > 0 => *id as u64,
        other => panic!("handle {other:?}"),
    };
    assert!(process_handle_is_authentic(handle));
    let forged = handle & 0xFFFF_FFFF; // id-only
    assert!(
        !process_handle_is_authentic(forged) || forged == handle,
        "id-only forgery must not authenticate unless cap bits are zero (impossible for minted)"
    );
    if forged != handle {
        assert_eq!(processRelease(forged), 0);
    }
    let status = processWait(handle);
    assert_ne!(status, 0);
    assert_eq!(processRelease(handle), 1);
    assert!(!process_handle_is_authentic(handle));
    aot_free_handle(path);
    aot_free_handle(args);
    aot_free_handle(cwd);
    aot_free_handle(spawned);
    aot_free_handle(status);
    let _ = child;
}

#[test]
fn socket_owned_object_closes_on_handle_drop() {
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let fd = sys_socket(2, 1, 0);
    assert!(fd > 0, "socket fd");
    let obj = socketOwned(fd);
    assert_ne!(obj, 0);
    aot_free_handle(obj);
    // Second close is idempotent / stale.
    assert_eq!(sys_close(fd), -1);
}

#[test]
fn file_open_object_owner_exactly_once() {
    let _g = GATE.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().expect("tmp");
    let path = dir.path().join("cert.txt");
    std::fs::write(&path, b"ok").unwrap();
    let path_h = aot_store_value(RuntimeValue::String(
        path.to_str().unwrap().replace('\\', "/"),
    ));
    let obj = fileOpen(path_h, 0, 0);
    assert_ne!(obj, 0);
    let fd = match aot_get_value(obj) {
        Some(RuntimeValue::Object(m)) => match m.get("fd") {
            Some(RuntimeValue::Int(n)) => *n,
            other => panic!("fd {other:?}"),
        },
        other => panic!("obj {other:?}"),
    };
    aot_free_handle(obj);
    assert_eq!(fileRelease(fd), 0);
    aot_free_handle(path_h);
}
