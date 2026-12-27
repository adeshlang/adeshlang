//! Runtime entry points for language built-ins that are free functions
//! (`push(a, x)`), `===`, `for`-`in` over containers, and enum matching.
//!
//! Arguments and results are value handles unless stated otherwise.

use crate::immediate;
use crate::{
    RuntimeValue, aot_store_value, aot_update_value, ffi_guard, stored_value, unpack_aot_arg,
};

/// The elements of an array-like value.
fn elements_mut(value: &mut RuntimeValue) -> Option<&mut Vec<RuntimeValue>> {
    match value {
        RuntimeValue::Array(items) => Some(items),
        _ => None,
    }
}

/// Element position for `index`, which counts from the end if negative.
fn position(index: &RuntimeValue, len: usize) -> Option<usize> {
    let index = index.as_i64().unwrap_or(0);
    let index = if index < 0 { index + len as i64 } else { index };
    usize::try_from(index).ok().filter(|&i| i < len)
}

/// `push(array, value)`: a new array with `value` at the end.
#[unsafe(no_mangle)]
pub extern "C" fn aot_push(array: u64, value: u64) -> u64 {
    ffi_guard(|| {
        let mut array = unpack_aot_arg(array);
        if let Some(items) = elements_mut(&mut array) {
            items.push(stored_value(value));
        }
        aot_store_value(array)
    })
}

/// `pop(array)`: remove and return the last element, null if there is none.
#[unsafe(no_mangle)]
pub extern "C" fn aot_pop(handle: u64) -> u64 {
    ffi_guard(|| {
        let mut array = unpack_aot_arg(handle);
        let popped = elements_mut(&mut array).and_then(Vec::pop);
        if popped.is_some() {
            aot_update_value(handle, array);
        }
        aot_store_value(popped.unwrap_or(RuntimeValue::Null))
    })
}

/// `insert(array, index, value)`: a new array with `value` before `index`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_insert(array: u64, index: u64, value: u64) -> u64 {
    ffi_guard(|| {
        let mut array = unpack_aot_arg(array);
        if let Some(items) = elements_mut(&mut array) {
            let index = crate::unpack_index(index).as_i64().unwrap_or(0);
            let len = items.len();
            let at = if index < 0 {
                (len as i64 + index).max(0) as usize
            } else {
                (index as usize).min(len)
            };
            items.insert(at, stored_value(value));
        }
        aot_store_value(array)
    })
}

/// `remove(array, index)`: a new array without the element at `index`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_remove(array: u64, index: u64) -> u64 {
    ffi_guard(|| {
        let mut array = unpack_aot_arg(array);
        let Some(items) = elements_mut(&mut array) else {
            return aot_store_value(RuntimeValue::Null);
        };
        if let Some(at) = position(&crate::unpack_index(index), items.len()) {
            items.remove(at);
        }
        aot_store_value(array)
    })
}

/// `reverse(value)`: a reversed copy of an array or string.
#[unsafe(no_mangle)]
pub extern "C" fn aot_reverse(value: u64) -> u64 {
    ffi_guard(|| {
        aot_store_value(match unpack_aot_arg(value) {
            RuntimeValue::Array(mut items) => {
                items.reverse();
                RuntimeValue::Array(items)
            }
            RuntimeValue::String(s) => RuntimeValue::String(s.chars().rev().collect()),
            _ => RuntimeValue::Null,
        })
    })
}

/// `extend(array, other)`: a new array with the elements of both.
#[unsafe(no_mangle)]
pub extern "C" fn aot_extend(array: u64, other: u64) -> u64 {
    ffi_guard(|| {
        let items = |handle| match unpack_aot_arg(handle) {
            RuntimeValue::Array(items) | RuntimeValue::Tuple(items) => items,
            _ => vec![stored_value(handle)].into(),
        };
        let mut all = items(array);
        all.extend(items(other));
        aot_store_value(RuntimeValue::Array(all))
    })
}

/// What `for x in value` visits: the keys of an object, the elements of
/// anything else.
#[unsafe(no_mangle)]
pub extern "C" fn aot_iter_items(handle: u64) -> u64 {
    let is_other =
        |value: &RuntimeValue| !matches!(value, RuntimeValue::Object(_) | RuntimeValue::Set(_));
    // An array is iterated as it is, without a copy.
    if !crate::instance_slots::may_be_in_slot(handle)
        && crate::with_value(handle, is_other) == Some(true)
    {
        return handle;
    }
    ffi_guard(|| match unpack_aot_arg(handle) {
        RuntimeValue::Object(fields) => aot_store_value(RuntimeValue::Array(
            fields
                .into_inner()
                .into_keys()
                .filter(|key| !key.starts_with("__"))
                .map(RuntimeValue::String)
                .collect(),
        )),
        RuntimeValue::Set(items) => aot_store_value(RuntimeValue::Array(items)),
        _ => handle,
    })
}

/// A copy of a value whose elements are spread into a call or literal.
#[unsafe(no_mangle)]
pub extern "C" fn aot_spread(handle: u64) -> u64 {
    ffi_guard(|| aot_store_value(stored_value(handle)))
}

/// Turn an integer handle into its word; every other value stays a handle.
#[unsafe(no_mangle)]
pub extern "C" fn aot_unbox_int(handle: u64) -> u64 {
    if !crate::is_handle_tagged(handle) {
        return handle;
    }
    if immediate::is_immediate(handle) {
        return immediate::integer(handle).map_or(handle, |n| n as u64);
    }
    let number = if crate::is_adesh_runtime_handle(handle) {
        crate::table_integer(handle)
    } else {
        ffi_guard(|| immediate::integer_of(&unpack_aot_arg(handle)))
    };
    number.map_or(handle, |n| n as u64)
}

/// An array of the given values, which keep their own types.
///
/// # Safety
/// `values` points to `count` handles, or `count` is 0.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_make_plain_array(values: *const u64, count: usize) -> u64 {
    ffi_guard(|| {
        let values = if values.is_null() || count == 0 {
            &[]
        } else {
            // SAFETY: the caller passes `count` readable words.
            unsafe { std::slice::from_raw_parts(values, count) }
        };
        aot_store_value(RuntimeValue::Array(
            values.iter().map(|&v| stored_value(v)).collect(),
        ))
    })
}

/// The type an untyped number shows to the program: the narrowest one.
fn with_visible_type(value: RuntimeValue) -> RuntimeValue {
    use RuntimeValue as V;
    match value {
        V::Int(n) if n >= 0 => match n as u64 {
            n if n <= u8::MAX.into() => V::U8(n as u8),
            n if n <= u16::MAX.into() => V::U16(n as u16),
            n if n <= u32::MAX.into() => V::U32(n as u32),
            n => V::U64(n),
        },
        V::Int(n) if n >= i8::MIN.into() => V::I8(n as i8),
        V::Int(n) if n >= i16::MIN.into() => V::I16(n as i16),
        V::Int(n) if n >= i32::MIN.into() => V::I32(n as i32),
        V::Int(n) => V::I64(n),
        V::Float(n) => V::F64(n),
        other => other,
    }
}

/// `a === b` as 0 or 1: the same type and value; for containers and
/// functions, the same object.
#[unsafe(no_mangle)]
pub extern "C" fn aot_value_strict_eq(a: u64, b: u64) -> i64 {
    use RuntimeValue as V;
    ffi_guard(|| {
        let (left, right) = (unpack_aot_arg(a), unpack_aot_arg(b));
        let has_identity = |v: &V| {
            matches!(
                v,
                V::Array(_)
                    | V::Tuple(_)
                    | V::Set(_)
                    | V::Object(_)
                    | V::Function(_)
                    | V::Closure(_)
            )
        };
        if has_identity(&left) || has_identity(&right) {
            return i64::from(a == b);
        }
        let (left, right) = (with_visible_type(left), with_visible_type(right));
        i64::from(std::mem::discriminant(&left) == std::mem::discriminant(&right) && left == right)
    })
}

/// Whether an enum value has the variant called `name` (a string handle), as
/// 0 or 1.
#[unsafe(no_mangle)]
pub extern "C" fn aot_enum_tag_eq(value: u64, name: u64) -> i64 {
    ffi_guard(|| {
        let Some(name) = crate::text_argument(name) else {
            return 0;
        };
        i64::from(match unpack_aot_arg(value) {
            RuntimeValue::Object(fields) => matches!(
                fields.get("tag").or_else(|| fields.get("__tag")),
                Some(RuntimeValue::String(tag)) if *tag == name
            ),
            RuntimeValue::String(tag) => tag == name,
            _ => false,
        })
    })
}

/// The payload of an enum value, or null.
#[unsafe(no_mangle)]
pub extern "C" fn aot_enum_payload(value: u64) -> u64 {
    ffi_guard(|| {
        let payload = match unpack_aot_arg(value) {
            RuntimeValue::Object(mut fields) => fields.remove("value"),
            _ => None,
        };
        aot_store_value(payload.unwrap_or(RuntimeValue::Null))
    })
}
