use std::io::Write;
use std::process::Command;

fn run_test_source(source: &str, runtimes: &str) {
    let mut file = tempfile::Builder::new()
        .suffix(".adesh")
        .tempfile()
        .unwrap();
    file.write_all(source.as_bytes()).unwrap();
    file.flush().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_adesh"))
        .args(["test", "--runtimes", runtimes])
        .arg(file.path())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn original_types_suite_passes_on_native_backends() {
    let output = Command::new(env!("CARGO_BIN_EXE_adesh"))
        .args(["test", "--runtimes", "njit,adesh-njit"])
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/examples/types/tests/main.adesh"
        ))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn dynamic_types_and_string_returns() {
    run_test_source(
        r#"
fn kind(v): string { return type(v); }
fn describe(v): string {
    if (type(v) == "null") { return "nothing"; }
    if (type(v) == "string") { return v; }
    return "other";
}
test fn dynamic_values() {
    assert_eq(kind(null), "null");
    assert_eq(kind(0), type(0));
    assert_eq(kind(-1), type(-1));
    assert_eq(kind(""), "string");
    assert_eq(kind("hi"), "string");
    assert_eq(describe(null), "nothing");
    assert_eq("nothing", describe(null));
    assert_eq(describe("hi"), "hi");
    assert_eq("hi", describe("hi"));
    assert_ne(describe("hi"), "bye");
    assert_eq(describe(0), "other");
}
"#,
        "njit,adesh-njit",
    );
}

#[test]
fn enum_fields_and_packed_pattern_matching() {
    run_test_source(
        r#"
fn value_or(opt, fallback) {
    if (opt.tag == "Some") { return opt.value; }
    return fallback;
}
fn matched(opt): int {
    return match opt { Some(x) => x, None => -1 };
}
test fn enum_fields() {
    let some = Some("hi");
    let none = None();
    assert_eq(some.tag, "Some");
    assert_eq(none.tag, "None");
    assert_eq(some.__enum, "Option");
    assert_eq(value_or(some, "guest"), "hi");
    assert_eq(value_or(none, "guest"), "guest");
    assert_eq(Ok("ok").tag, "Ok");
    assert_eq(Err("bad").tag, "Err");
    assert_eq(matched(Some(42)), 42);
    assert_eq(matched(None()), -1);
}
"#,
        "njit,adesh-njit",
    );
}

#[test]
fn enum_fields_require_live_registered_allocations() {
    use adesh_runtime::{
        adesh_rt_alloc_enum, adesh_rt_free_tracked, adesh_rt_register_enum, packed_enum_field,
    };
    let ptr = adesh_rt_alloc_enum(16) as u64;
    assert_ne!(ptr, 0);
    assert_eq!(packed_enum_field(ptr, "tag"), None);
    let enum_name = std::ffi::CString::new("Option").unwrap();
    let variant_name = std::ffi::CString::new("Some").unwrap();
    adesh_rt_register_enum(ptr, enum_name.as_ptr() as u64, variant_name.as_ptr() as u64);
    unsafe {
        (ptr as *mut u64).add(1).write(42);
    }
    assert_eq!(
        packed_enum_field(ptr, "tag"),
        Some(variant_name.as_ptr() as u64)
    );
    assert_eq!(packed_enum_field(ptr, "value"), Some(42));
    assert_eq!(packed_enum_field(ptr, "missing"), None);
    adesh_rt_free_tracked(ptr as i64, 0);
    assert_eq!(packed_enum_field(ptr, "value"), None);
    assert_eq!(packed_enum_field(1, "value"), None);
}
