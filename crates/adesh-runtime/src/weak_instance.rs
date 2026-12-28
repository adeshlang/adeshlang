//! Weak references to class instances.
//!
//! `weak instance` gives a value that observes a class instance without being
//! one of its owners. In compiled code that value is an object with one hidden
//! field, which holds the handle of the instance. Handles are not used again,
//! so an instance that is gone is found gone.
//!
//! The compiler calls these operations as methods of the names below.

use crate::fields::FieldMap;
use crate::{RuntimeValue, aot_store_value, fail_invalid_index, object_lifetime, with_value};

/// `weak receiver`.
pub const NEW: &str = "__weak_instance_new";
/// `receiver.is_alive()`.
pub const IS_ALIVE: &str = "__weak_instance_is_alive";
/// `receiver.upgrade()`.
pub const UPGRADE: &str = "__weak_instance_upgrade";
/// `receiver.strong_count()`.
pub const STRONG_COUNT: &str = "__weak_instance_strong_count";
/// `receiver.weak_count()`.
pub const WEAK_COUNT: &str = "__weak_instance_weak_count";

/// [`NEW`] in a program with `share`: the result may be an ARC weak reference.
pub const NEW_OR_ARC: &str = "__weak_instance_new_or_arc";
/// [`UPGRADE`] in a program with `share`: the result may be an ARC reference.
pub const UPGRADE_OR_ARC: &str = "__weak_instance_upgrade_or_arc";

/// The hidden field of a weak reference.
pub const KEY: &str = "__weak_instance";

/// The error for `weak value` when `value` is no class instance.
pub const NOT_AN_INSTANCE: &str = "Cannot create weak reference from non-shared value";

/// Whether `method` is one of these operations.
#[inline]
pub fn is_operation(method: &str) -> bool {
    method.starts_with("__weak_instance_")
}

/// Whether `operation` makes a weak reference.
pub fn is_new(operation: &str) -> bool {
    matches!(operation, NEW | NEW_OR_ARC)
}

/// Whether `operation` upgrades a reference.
pub fn is_upgrade(operation: &str) -> bool {
    matches!(operation, UPGRADE | UPGRADE_OR_ARC)
}

/// Whether the result of `operation` is a handle as it is.
pub fn gives_handle(operation: &str) -> bool {
    is_new(operation) || is_upgrade(operation)
}

/// The functions that release and retain the result of `operation` if it may
/// be an ARC reference.
pub fn mixed_ownership(operation: &str) -> Option<(&'static str, &'static str)> {
    match operation {
        NEW_OR_ARC => Some(("aot_release_weak", "aot_retain_weak")),
        UPGRADE_OR_ARC => Some(("aot_release_upgraded", "aot_retain_upgraded")),
        _ => None,
    }
}

/// Release the result of [`UPGRADE_OR_ARC`].
#[unsafe(no_mangle)]
pub extern "C" fn aot_release_upgraded(value: u64) {
    if crate::is_arc_handle(value) {
        crate::adesh_rt_arc_drop(value);
    } else {
        crate::release_value(value);
    }
}

/// Add an owner to the result of [`UPGRADE_OR_ARC`].
#[unsafe(no_mangle)]
pub extern "C" fn aot_retain_upgraded(value: u64) {
    if crate::is_arc_handle(value) {
        crate::adesh_rt_arc_clone(value);
    } else {
        crate::retain_value(value);
    }
}

/// Release the result of [`NEW_OR_ARC`].
#[unsafe(no_mangle)]
pub extern "C" fn aot_release_weak(value: u64) {
    if crate::is_arc_handle(value) {
        crate::adesh_rt_weak_drop(value);
    } else {
        crate::release_value(value);
    }
}

/// Add an owner to the result of [`NEW_OR_ARC`].
#[unsafe(no_mangle)]
pub extern "C" fn aot_retain_weak(value: u64) {
    if crate::is_arc_handle(value) {
        crate::adesh_rt_weak_clone(value);
    } else {
        crate::retain_value(value);
    }
}

/// `operation` without the distinction of programs with `share`.
pub fn plain(operation: &str) -> &str {
    match operation {
        NEW_OR_ARC => NEW,
        UPGRADE_OR_ARC => UPGRADE,
        other => other,
    }
}

/// The operation for a method of a reference.
pub fn operation_for(method: &str) -> Option<&'static str> {
    match method {
        "is_alive" => Some(IS_ALIVE),
        "upgrade" => Some(UPGRADE),
        "strong_count" => Some(STRONG_COUNT),
        "weak_count" => Some(WEAK_COUNT),
        _ => None,
    }
}

/// The method that an operation stands for.
pub fn method_of(operation: &str) -> &'static str {
    match operation {
        IS_ALIVE => "is_alive",
        UPGRADE | UPGRADE_OR_ARC => "upgrade",
        STRONG_COUNT => "strong_count",
        WEAK_COUNT => "weak_count",
        _ => "weak",
    }
}

pub fn unsupported(method: &str) -> String {
    format!("Method '{method}' not supported on weak reference to an instance")
}

pub fn not_a_reference(method: &str) -> String {
    format!("Method '{method}' only available on shared objects")
}

/// The text kept in [`KEY`].
pub fn encode(handle: u64) -> String {
    format!("{handle:x}")
}

pub fn decode(text: &str) -> Option<u64> {
    u64::from_str_radix(text, 16).ok()
}

/// The instance that `value` observes, if it is a weak reference.
pub(crate) fn observed(value: &RuntimeValue) -> Option<u64> {
    match value {
        RuntimeValue::Object(fields) if fields.len() == 1 => match fields.get(KEY) {
            Some(RuntimeValue::String(text)) => decode(text),
            _ => None,
        },
        _ => None,
    }
}

fn reference(handle: u64) -> u64 {
    let mut fields = FieldMap::new();
    fields.insert(KEY, RuntimeValue::String(encode(handle)));
    aot_store_value(RuntimeValue::Object(fields.into()))
}

/// Run the operation `operation` on `receiver`. The caller owns the result.
pub(crate) fn call(receiver: u64, operation: &str) -> u64 {
    let operation = plain(operation);
    if operation == NEW {
        if object_lifetime::share(receiver).is_some() {
            return reference(receiver);
        }
        if let Some(Some(handle)) = with_value(receiver, observed) {
            return reference(handle);
        }
        if crate::is_arc_handle(receiver) {
            return crate::adesh_rt_weak_new(receiver);
        }
        return fail_invalid_index(NOT_AN_INSTANCE);
    }
    if let Some(Some(handle)) = with_value(receiver, observed) {
        return match operation {
            IS_ALIVE => {
                aot_store_value(RuntimeValue::Bool(object_lifetime::share(handle).is_some()))
            }
            UPGRADE => aot_store_value(
                object_lifetime::share(handle).map_or(RuntimeValue::Null, RuntimeValue::Instance),
            ),
            _ => fail_invalid_index(&unsupported(method_of(operation))),
        };
    }
    if crate::is_arc_handle(receiver) {
        return match operation {
            IS_ALIVE => aot_store_value(RuntimeValue::Bool(
                crate::adesh_rt_arc_strong_count(receiver) > 0,
            )),
            UPGRADE => match crate::adesh_rt_weak_upgrade(receiver) {
                0 => aot_store_value(RuntimeValue::Null),
                strong => strong,
            },
            STRONG_COUNT => aot_store_value(RuntimeValue::Int(crate::adesh_rt_arc_strong_count(
                receiver,
            ))),
            _ => aot_store_value(RuntimeValue::Int(crate::adesh_rt_arc_weak_count(receiver))),
        };
    }
    fail_invalid_index(&not_a_reference(method_of(operation)))
}
