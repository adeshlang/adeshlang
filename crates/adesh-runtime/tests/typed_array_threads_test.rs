//! Typed storage ends before a second thread runs code of the program.

use adesh_runtime::typed_array::{ArrayHeader, adesh_rt_array_view};
use adesh_runtime::{RuntimeValue, aot_get_value, aot_store_value};

extern "C" fn thread_body(argument: u64) -> u64 {
    argument
}

#[test]
fn starting_a_thread_ends_typed_storage() {
    let items = vec![RuntimeValue::Int(1), RuntimeValue::Int(2)];
    let handle = aot_store_value(RuntimeValue::Array(items.into()));
    // SAFETY: headers are never freed.
    let header = |address: *const ArrayHeader| unsafe {
        std::ptr::read_volatile(&raw const (*address).handle)
    };
    let view = adesh_rt_array_view(handle, 0);
    assert_eq!(header(view), handle);
    let thread = adesh_runtime::threading::adesh_thread_spawn(thread_body as *const () as usize, 0);
    assert_ne!(thread, 0);
    assert_ne!(header(view), handle, "the cached header is retired");
    assert_ne!(header(adesh_rt_array_view(handle, 0)), handle);
    let Some(RuntimeValue::Array(items)) = aot_get_value(handle) else {
        panic!("an array");
    };
    assert_eq!(items.len(), 2);
}
