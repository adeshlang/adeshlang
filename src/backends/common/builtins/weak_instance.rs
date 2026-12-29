//! Weak references to class instances in the JITs, see
//! [`adesh_runtime::weak_instance`].

use super::RuntimeValue;
use super::instance_ref::{InstanceRef, InstanceTable};
use crate::execution::arc_bridge;
use crate::utils::collections::ObjectMap;
use adesh_runtime::weak_instance::{
    IS_ALIVE, KEY, NEW, NOT_AN_INSTANCE, STRONG_COUNT, UPGRADE, decode, encode, method_of,
    not_a_reference, unsupported,
};

/// The instance that `value` observes, if it is a weak reference.
pub fn observed(value: &RuntimeValue) -> Option<u64> {
    match value {
        RuntimeValue::Object(fields) if fields.len() == 1 => match fields.get(KEY) {
            Some(RuntimeValue::String(text)) => decode(text),
            _ => None,
        },
        _ => None,
    }
}

fn reference(handle: u64) -> RuntimeValue {
    let mut fields = ObjectMap::default();
    fields.insert(KEY.to_string(), RuntimeValue::String(encode(handle)));
    RuntimeValue::Object(fields)
}

/// What an operation gives.
pub enum Outcome {
    Value(RuntimeValue),
    /// A word of the compiled code, as it is.
    Word(u64),
    Error(String),
}

/// Run `operation` on `receiver`. `is_live` says whether a handle is a class
/// instance that can still get an owner.
pub fn call(
    receiver: u64,
    operation: &str,
    table: &'static dyn InstanceTable,
    is_live: impl Fn(u64) -> bool,
) -> Outcome {
    let operation = adesh_runtime::weak_instance::plain(operation);
    let held = table.read(receiver).as_ref().and_then(observed);
    if operation == NEW {
        if is_live(receiver) {
            return Outcome::Value(reference(receiver));
        }
        if let Some(handle) = held {
            return Outcome::Value(reference(handle));
        }
        if arc_bridge::is_arc_handle(receiver) {
            return Outcome::Word(arc_bridge::adesh_rt_weak_new(receiver));
        }
        return Outcome::Error(NOT_AN_INSTANCE.to_string());
    }
    if let Some(handle) = held {
        return match operation {
            IS_ALIVE => Outcome::Value(RuntimeValue::Bool(is_live(handle))),
            UPGRADE if is_live(handle) => {
                Outcome::Value(RuntimeValue::Instance(InstanceRef::new(handle, table)))
            }
            UPGRADE => Outcome::Value(RuntimeValue::Null),
            _ => Outcome::Error(unsupported(method_of(operation))),
        };
    }
    if arc_bridge::is_arc_handle(receiver) {
        let strong = arc_bridge::adesh_rt_arc_strong_count(receiver);
        return match operation {
            IS_ALIVE => Outcome::Value(RuntimeValue::Bool(strong > 0)),
            UPGRADE if strong > 0 => Outcome::Word(arc_bridge::adesh_rt_arc_clone(receiver)),
            UPGRADE => Outcome::Value(RuntimeValue::Null),
            STRONG_COUNT => Outcome::Value(RuntimeValue::Int(strong)),
            _ => Outcome::Value(RuntimeValue::Int(arc_bridge::adesh_rt_arc_weak_count(
                receiver,
            ))),
        };
    }
    Outcome::Error(not_a_reference(method_of(operation)))
}
