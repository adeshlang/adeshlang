//! Phase 22.2 — Canonical WIT ABI, WIT resolution, ResourceTable & Component instantiation tests.

use adeshlang::backends::wasm::component::{
    default_wit_dir, is_component_binary, wrap_core_as_component,
};
use adeshlang::backends::wasm::wit_abi::{
    AbiLayout, CanonicalMemory, FlatType, ResourceTable, WitBundle, adesh_to_wit_type,
    canonical_signature, check_version_compatible, discover_wit_packages, type_layout,
    wit_to_adesh_type,
};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};
use tempfile::tempdir;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn adesh_bin() -> PathBuf {
    let exe = if cfg!(windows) { "adesh.exe" } else { "adesh" };
    let dbg = repo_root().join("target/debug").join(exe);
    if dbg.exists() {
        return dbg;
    }
    repo_root().join("target/release").join(exe)
}

#[test]
fn wit_discovery_and_version_checks() {
    let found = discover_wit_packages(&repo_root().join("examples/phase-21x-wasi"));
    assert!(
        found.iter().any(|p| p.ends_with("world.wit")),
        "expected world.wit in discovered WIT files: {found:?}"
    );

    assert!(check_version_compatible("0.1.0", "0.1.0").is_ok());
    assert!(check_version_compatible("0.1.0", "0.1.2").is_ok());
    assert!(check_version_compatible("1.2.0", "1.5.0").is_ok());

    let err_major = check_version_compatible("1.0.0", "2.0.0").unwrap_err();
    assert!(err_major.contains("WIT-VER-E002"), "{err_major}");

    let err_minor = check_version_compatible("0.1.0", "0.2.0").unwrap_err();
    assert!(err_minor.contains("WIT-VER-E002"), "{err_minor}");

    let err_older = check_version_compatible("1.5.0", "1.2.0").unwrap_err();
    assert!(err_older.contains("WIT-VER-E003"), "{err_older}");
}

#[test]
fn wit_canonical_abi_layouts_and_flattening() {
    let wit_src = r#"
        package test:abi@0.1.0;

        interface types {
            enum color { red, green, blue }
            flags perms { read, write, exec }
            record point { x: u8, y: u32, label: string }
            variant msg {
                empty,
                code(s32),
                text(string),
            }
            resource byte-stream {
                constructor(size: u32);
                read: func(max: u32) -> result<list<u8>, string>;
            }
            process: func(p: point, f: perms, c: color, m: option<msg>) -> tuple<u32, string>;
        }

        world w {
            import types;
            export run: func();
        }
    "#;

    let bundle = WitBundle::from_str("test.wit", wit_src, Some("w")).expect("parse wit");
    let (_, iface_id) = bundle
        .imported_interfaces()
        .into_iter()
        .find(|(n, _)| n.contains("types"))
        .expect("types interface");
    let iface = &bundle.resolve.interfaces[iface_id];

    // Check record layout: u8 (off 0, size 1) -> align 4 -> u32 (off 4, size 4) -> string (off 8, size 8) => 16, align 4
    let point_ty = wit_parser::Type::Id(*iface.types.get("point").unwrap());
    assert_eq!(
        type_layout(&bundle.resolve, &point_ty),
        AbiLayout::new(16, 4)
    );

    // Check enum layout: 3 cases -> 1 byte, align 1
    let color_ty = wit_parser::Type::Id(*iface.types.get("color").unwrap());
    assert_eq!(
        type_layout(&bundle.resolve, &color_ty),
        AbiLayout::new(1, 1)
    );

    // Check flags layout: 3 flags -> 1 byte, align 1
    let perms_ty = wit_parser::Type::Id(*iface.types.get("perms").unwrap());
    assert_eq!(
        type_layout(&bundle.resolve, &perms_ty),
        AbiLayout::new(1, 1)
    );

    // Check variant layout: disc(1) + align 4 -> string(8) => 12, align 4
    let msg_ty = wit_parser::Type::Id(*iface.types.get("msg").unwrap());
    assert_eq!(type_layout(&bundle.resolve, &msg_ty), AbiLayout::new(12, 4));

    // Check resource detection
    let resources = bundle.resources();
    assert_eq!(
        resources,
        vec![("types".to_string(), "byte-stream".to_string())]
    );

    // Check canonical signature flattening (tuple<u32, string> has >1 flat result -> spilled)
    let proc_fn = iface.functions.get("process").unwrap();
    let sig_imp = canonical_signature(&bundle.resolve, proc_fn, true);
    assert!(sig_imp.results_spilled_to_memory);
    assert!(sig_imp.results.is_empty());
    assert_eq!(sig_imp.params.last(), Some(&FlatType::I32)); // retptr

    let sig_exp = canonical_signature(&bundle.resolve, proc_fn, false);
    assert!(sig_exp.results_spilled_to_memory);
    assert_eq!(sig_exp.results, vec![FlatType::I32]);

    // Type mapping checks
    assert_eq!(
        wit_to_adesh_type(&bundle.resolve, &wit_parser::Type::String),
        "string"
    );
    assert_eq!(adesh_to_wit_type("string").unwrap(), "string");
    assert_eq!(adesh_to_wit_type("i32").unwrap(), "s32");
    assert_eq!(adesh_to_wit_type("bytes").unwrap(), "list<u8>");
}

#[test]
fn canonical_memory_and_resource_ownership() {
    let mut buf = vec![0u8; 64];
    let mut mem = CanonicalMemory { bytes: &mut buf };
    let (ptr, len) = mem.write_str(16, "adesh-wit").unwrap();
    assert_eq!((ptr, len), (16, 9));
    assert_eq!(
        mem.read_str(ptr as usize, len as usize).unwrap(),
        "adesh-wit"
    );

    mem.write_option_u32(0, Some(42)).unwrap();
    assert_eq!(mem.read_option_u32(0).unwrap(), Some(42));
    mem.write_option_u32(0, None).unwrap();
    assert_eq!(mem.read_option_u32(0).unwrap(), None);

    mem.write_result_u32_u32(8, Err(99)).unwrap();
    assert_eq!(mem.read_result_u32_u32(8).unwrap(), Err(99));

    // ResourceTable ownership & borrow safety
    let mut tbl = ResourceTable::new();
    let h = tbl.insert("socket-1");
    assert_eq!(*tbl.borrow(h).unwrap(), "socket-1");
    let drop_while_borrowed = tbl.drop_owned(h).unwrap_err();
    assert!(drop_while_borrowed.contains("WIT-RES-E003"));
    tbl.end_borrow(h).unwrap();
    assert_eq!(tbl.drop_owned(h).unwrap(), "socket-1");
    let double_drop = tbl.drop_owned(h).unwrap_err();
    assert!(double_drop.contains("WIT-RES-E001"));
}

#[test]
fn invalid_wit_produces_actionable_diagnostics() {
    let dir = tempdir().unwrap();
    let bad = dir.path().join("bad.wit");
    std::fs::write(&bad, "package broken:wit;\nworld { !!! }\n").unwrap();
    let err = WitBundle::load(&bad, None)
        .err()
        .expect("expected WIT-E001 error");
    assert!(err.contains("WIT-E001"), "{err}");

    let err_wrap = wrap_core_as_component(b"not-wasm", None).unwrap_err();
    assert!(err_wrap.contains("core wasm module"), "{err_wrap}");
}

#[test]
fn component_instantiates_and_runs_via_wasmtime_component_linker() {
    let adesh = adesh_bin();
    assert!(
        adesh.exists(),
        "adesh binary not found at {}; run `cargo build --bin adesh`",
        adesh.display()
    );

    let dir = tempdir().unwrap();
    let src = dir.path().join("hello_p2.adesh");
    std::fs::write(
        &src,
        r#"fn main() {
  print("hello-component-run");
}
"#,
    )
    .unwrap();
    let out = dir.path().join("hello_p2.wasm");
    let compiled = Command::new(&adesh)
        .args([
            "build",
            "--target",
            "wasm32-wasi-preview2",
            src.to_str().unwrap(),
            "-o",
            out.to_str().unwrap(),
        ])
        .output()
        .expect("adesh build");
    assert!(
        compiled.status.success(),
        "build failed:\n{}{}",
        String::from_utf8_lossy(&compiled.stdout),
        String::from_utf8_lossy(&compiled.stderr)
    );

    let bytes = std::fs::read(&out).unwrap();
    assert!(is_component_binary(&bytes));
    let wit_dir = default_wit_dir();
    assert!(wit_dir.is_some());

    let mut config = wasmtime::Config::new();
    config.wasm_component_model(true);
    let engine = wasmtime::Engine::new(&config).unwrap();
    let component = wasmtime::component::Component::from_binary(&engine, &bytes)
        .expect("wasmtime parses generated component");

    // Verify component exports `run: func()` and can be instantiated by Component Linker!
    let mut linker = wasmtime::component::Linker::<()>::new(&engine);
    let stdout_buf = Arc::new(Mutex::new(Vec::<u8>::new()));
    let _stdout_clone = stdout_buf.clone();

    // Provide `wasi-snapshot-preview1` instance import for `fd_write`
    let mut inst = linker.instance("wasi-snapshot-preview1").unwrap();
    inst.func_wrap(
        "fd-write",
        move |_ctx: wasmtime::StoreContextMut<'_, ()>,
              (fd, _iovs, _iovs_len, _nwritten): (i32, i32, i32, i32)|
              -> wasmtime::Result<(i32,)> {
            let _ = fd;
            Ok((0,))
        },
    )
    .unwrap();

    let mut store = wasmtime::Store::new(&engine, ());
    let instance = linker
        .instantiate(&mut store, &component)
        .expect("Component Linker instantiates AdeshLang WASI P2 component");
    let run_func = instance
        .get_typed_func::<(), ()>(&mut store, "run")
        .expect("Component exports `run: func()`");
    run_func
        .call(&mut store, ())
        .expect("Calling component `run` succeeds");
}
