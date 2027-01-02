//! Exercise sequential reads, jump and snapshot lifetime via the generated-code ABI.
use adesh_runtime::native_abi::aot_release_handle;
use adesh_runtime::words::{SplitCursor, aot_split_count, aot_split_item, aot_split_source};
use adesh_runtime::{RuntimeValue, aot_live_handles, aot_store_value, aot_value_as_string};

#[test]
fn native_split_matches_string_split_after_seeks_and_source_release() {
    let start = aot_live_handles();
    for input in [
        "",
        ",",
        "é,,日本,",
        "several longer words,short,🦀",
        "x|y|z",
        "é,🦀",
        "1234567,12345678,a\0b,,",
    ] {
        for sep in *b",|\n" {
            let fields: Vec<_> = input.split(char::from(sep)).collect();
            let target = aot_store_value(RuntimeValue::String(input.into()));
            let mut cursor = SplitCursor::default();
            // SAFETY: the cursor is local and remains live until the final read.
            let items = unsafe { aot_split_source(target, sep.into(), &mut cursor) };
            aot_release_handle(target);
            // SAFETY: source initialized the cursor above.
            assert_eq!(
                unsafe { aot_split_count(items, &cursor) },
                fields.len() as i64
            );
            for index in (0..fields.len() as i64).chain([-1, 0, -1, 0]) {
                // SAFETY: this loop exclusively owns the initialized cursor.
                let part = unsafe { aot_split_item(items, index, &mut cursor) };
                let expected = fields[index.rem_euclid(fields.len() as i64) as usize];
                assert_eq!(aot_value_as_string(part).as_deref(), Some(expected));
                aot_release_handle(part);
            }
            aot_release_handle(items);
        }
    }
    assert_eq!(aot_live_handles(), start);
}
