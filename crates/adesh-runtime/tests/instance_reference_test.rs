//! Fields and elements refer to a class instance; they do not copy it.

use adesh_runtime::words::{self, Step, kind};
use adesh_runtime::*;
use std::sync::Mutex;

static LOG: Mutex<Vec<u64>> = Mutex::new(Vec::new());
/// The log and the count of live handles belong to the whole process.
static SERIAL: Mutex<()> = Mutex::new(());

extern "C" fn log_drop(handle: u64) {
    LOG.lock()
        .unwrap()
        .push(aot_get_field_str(handle, c"id".as_ptr()));
}

fn instance(id: i64) -> u64 {
    object_lifetime::register_class_drop("Logged".into(), log_drop as *const () as usize);
    let object = aot_make_dict();
    aot_set_class_tag(object, c"Logged".as_ptr());
    aot_set_field_i64(object, c"id".as_ptr(), id);
    aot_finish_class_object(object);
    object
}

fn id(object: u64) -> u64 {
    aot_get_field_str(object, c"id".as_ptr())
}

fn drops() -> Vec<u64> {
    std::mem::take(&mut LOG.lock().unwrap())
}

fn array(items: &[u64]) -> u64 {
    // SAFETY: `items` is readable for its length.
    unsafe { aot_make_array(items.as_ptr(), items.len()) }
}

fn call(target: u64, method: &str, args: &[u64]) -> u64 {
    let name = std::ffi::CString::new(method).unwrap();
    // SAFETY: `name` and `args` outlive the call.
    unsafe {
        words::aot_call_named(
            target,
            name.as_ptr() as u64,
            args.as_ptr(),
            args.len() as u64,
            0,
        )
    }
}

#[test]
fn an_element_is_the_instance() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    drops();
    let object = instance(1);
    let items = array(&[object, object]);
    aot_release_handle(object);
    assert!(drops().is_empty(), "the array still refers to it");

    let first = words::aot_index_load(items, 0, words::form::HANDLE);
    aot_set_field_i64(first, c"id".as_ptr(), 7);
    let second = words::aot_index_load(items, 1, words::form::HANDLE);
    assert_eq!((id(second), first), (7, second));
    aot_release_handle(first);
    aot_release_handle(items);
    assert!(drops().is_empty(), "a variable still refers to it");
    aot_release_handle(second);
    assert_eq!(drops(), [7]);
}

#[test]
fn replaced_and_removed_elements_are_dropped_once() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    drops();
    let items = array(&[]);
    // More entries than the table has shards, so that some instance shares the
    // shard of the array: its destructor must not run under that lock.
    for n in 0..40 {
        // SAFETY: a handle this test owns.
        unsafe { words::aot_array_push(items, instance(n), kind::OWNED) };
    }
    for n in 0..20 {
        // SAFETY: as above.
        unsafe { words::aot_index_store(items, n, instance(100 + n), kind::OWNED) };
    }
    assert_eq!(drops(), (0..20).collect::<Vec<_>>());
    for _ in 0..10 {
        call(items, "shift", &[]);
    }
    assert_eq!(drops(), (100..110).collect::<Vec<_>>());
    call(items, "clear", &[]);
    assert_eq!(drops().len(), 30);
    aot_release_handle(items);
    assert!(drops().is_empty());
}

#[test]
fn an_error_leaves_the_operand_to_be_dropped_outside_the_lock() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    drops();
    for n in 0..40 {
        let items = array(&[]);
        // SAFETY: a handle this test owns.
        let word = unsafe { words::aot_index_store(items, 5, instance(n), kind::OWNED) };
        assert_eq!(word, INDEX_ERROR_WORD);
        aot_clear_exception();
        aot_release_handle(items);
    }
    assert_eq!(drops(), (0..40).collect::<Vec<_>>());
}

#[test]
fn a_path_leads_through_instances() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    drops();
    let (outer, inner) = (instance(1), instance(2));
    let numbers = array(&[10, 11]);
    aot_set_field_str(inner, c"numbers".as_ptr(), numbers);
    aot_set_field_str(outer, c"inner".as_ptr(), inner);
    aot_release_handle(numbers);
    let step = |name: &'static std::ffi::CStr| Step {
        word: name.as_ptr() as u64,
        kind: kind::LITERAL,
    };
    let mut path = vec![step(c"inner"), step(c"numbers")];
    // SAFETY: the steps are literals and outlive the calls.
    unsafe {
        assert_eq!(
            words::aot_place_store(outer, path.as_ptr(), 2, 1, 42, kind::INT),
            0
        );
        assert_eq!(
            words::aot_place_push(outer, path.as_ptr(), 2, 43, kind::INT),
            0
        );
        path.push(Step {
            word: 1,
            kind: kind::INT,
        });
        assert_eq!(
            words::aot_place_load(outer, path.as_ptr(), 3, words::form::WORD),
            42
        );
    }
    let seen = aot_get_field_str(inner, c"numbers".as_ptr());
    assert_eq!(aot_len(seen), 3);
    aot_release_handle(seen);
    aot_release_handle(outer);
    assert_eq!(drops(), [1]);
    aot_release_handle(inner);
    assert_eq!(drops(), [2]);
}

#[test]
fn instances_that_refer_to_each_other_can_be_shown() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (a, b) = (instance(1), instance(2));
    aot_set_field_str(a, c"other".as_ptr(), b);
    aot_set_field_str(b, c"other".as_ptr(), a);
    let text = aot_get_value(array(&[a])).unwrap().as_string();
    assert_eq!(text, "[<Logged instance>]");
    // End the cycle, or both stay.
    aot_set_field_i64(a, c"other".as_ptr(), 0);
    aot_release_handle(b);
    aot_release_handle(a);
}
