//! Typed storage of arrays. A process of its own: storage is given up when a
//! second thread of the program starts.

use adesh_runtime::typed_array::{ArrayHeader, adesh_rt_array_grow, adesh_rt_array_view};
use adesh_runtime::{
    RuntimeValue, aot_get_value, aot_len, aot_remove_value, aot_store_value, with_value,
};
use std::ptr::NonNull;

const NO_HANDLE: u64 = u64::MAX;

fn array(items: Vec<RuntimeValue>) -> u64 {
    aot_store_value(RuntimeValue::Array(items.into()))
}

fn header(address: *const ArrayHeader) -> &'static ArrayHeader {
    // SAFETY: headers are never freed.
    unsafe { &*address }
}

#[test]
fn storage_goes_back_to_the_same_values() {
    let cases = [
        (vec![RuntimeValue::Int(1), RuntimeValue::Int(-2)], 0),
        (vec![RuntimeValue::I64(i64::MIN)], 0),
        (vec![RuntimeValue::F64(0.1), RuntimeValue::F64(-0.0)], 1),
        (vec![RuntimeValue::Float(2.0)], 1),
        (vec![RuntimeValue::F32(1.5), RuntimeValue::F32(0.25)], 1),
    ];
    for (items, floats) in cases {
        let handle = array(items.clone());
        let view = header(adesh_rt_array_view(handle, floats));
        assert_eq!(view.handle, handle, "{items:?}");
        assert_eq!(view.array.len, items.len());
        let back = aot_get_value(handle).unwrap();
        assert_eq!(format!("{back:?}"), {
            format!("{:?}", RuntimeValue::Array(items.into()))
        });
        assert_ne!(view.handle, handle, "the header is retired");
        aot_remove_value(handle);
    }
}

#[test]
fn other_arrays_have_no_storage() {
    for (items, floats) in [
        (vec![RuntimeValue::Int(1), RuntimeValue::F64(2.0)], 0),
        (vec![RuntimeValue::Int(1)], 1),
        (vec![RuntimeValue::F64(1.0)], 0),
        (vec![RuntimeValue::Null], 0),
    ] {
        let handle = array(items);
        assert_eq!(
            header(adesh_rt_array_view(handle, floats)).handle,
            NO_HANDLE
        );
        aot_remove_value(handle);
    }
    for word in [0, 5, NO_HANDLE] {
        assert_eq!(header(adesh_rt_array_view(word, 0)).handle, NO_HANDLE);
    }
}

#[test]
fn a_removed_array_retires_its_header() {
    let handle = array(vec![RuntimeValue::Int(7); 3]);
    let view = header(adesh_rt_array_view(handle, 0));
    assert_eq!(view.handle, handle);
    let Some(RuntimeValue::Array(items)) = aot_remove_value(handle) else {
        panic!("an array");
    };
    assert_eq!(items.len(), 3);
    assert_ne!(view.handle, handle);
    assert_eq!(header(adesh_rt_array_view(handle, 0)).handle, NO_HANDLE);
}

#[test]
fn growing_keeps_the_elements() {
    let handle = array(Vec::new());
    for i in 0..100_u64 {
        let mut view = NonNull::new(adesh_rt_array_grow(handle, 0).cast_mut()).unwrap();
        // SAFETY: what compiled code does for `push`.
        unsafe {
            let array = &mut view.as_mut().array;
            assert!(array.len < array.cap);
            array.data.cast::<u64>().add(array.len).write(i);
            array.len += 1;
        }
    }
    assert_eq!(aot_len(handle), 100);
    with_value(handle, |value| {
        let RuntimeValue::Array(items) = value else {
            panic!("an array");
        };
        assert!((0..100).all(|i| matches!(items[i], RuntimeValue::Int(n) if n == i as i64)));
    });
    aot_remove_value(handle);
}

#[test]
fn conversions_are_paid_for_by_accesses() {
    let handle = array(vec![RuntimeValue::Int(1); 800]);
    assert_eq!(header(adesh_rt_array_view(handle, 0)).handle, handle);
    with_value(handle, |_| ());
    let mut requests = 0;
    while header(adesh_rt_array_view(handle, 0)).handle != handle {
        requests += 1;
    }
    assert_eq!(requests, 99);
    aot_remove_value(handle);
}
