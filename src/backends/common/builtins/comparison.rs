//! Comparison and equality operations for runtime values.
//!
//! This module provides builtin functions for comparing and checking equality of runtime values.
//! It includes both loose equality (with type coercion) and strict equality (type-sensitive),
//! as well as membership testing and type checking operations.

use super::RuntimeValue;
use super::parent_class;

/// The order of two texts, each a string or a character.
pub(crate) fn text_order(left: &RuntimeValue, right: &RuntimeValue) -> Option<std::cmp::Ordering> {
    let (mut left_char, mut right_char) = ([0; 4], [0; 4]);
    fn text<'a>(value: &'a RuntimeValue, buffer: &'a mut [u8; 4]) -> Option<&'a str> {
        match value {
            RuntimeValue::String(text) => Some(text),
            RuntimeValue::Char(c) => Some(c.encode_utf8(buffer)),
            _ => None,
        }
    }
    Some(text(left, &mut left_char)?.cmp(text(right, &mut right_char)?))
}

fn numeric_cmp(
    args: &[RuntimeValue],
    int_cmp: fn(i64, i64) -> bool,
    float_cmp: fn(f64, f64) -> bool,
    text_cmp: fn(std::cmp::Ordering) -> bool,
) -> RuntimeValue {
    if args.len() < 2 {
        return RuntimeValue::Bool(false);
    }
    if let Some(order) = text_order(&args[0], &args[1]) {
        return RuntimeValue::Bool(text_cmp(order));
    }
    let res = match (&args[0], &args[1]) {
        (RuntimeValue::Int(a), RuntimeValue::Int(b)) => int_cmp(*a, *b),
        _ => match (args[0].as_float(), args[1].as_float()) {
            (Some(a), Some(b)) => float_cmp(a, b),
            _ => match (args[0].as_int(), args[1].as_int()) {
                (Some(a), Some(b)) => int_cmp(a, b),
                _ => false,
            },
        },
    };
    RuntimeValue::Bool(res)
}

pub(crate) fn runtime_lt(args: &[RuntimeValue]) -> RuntimeValue {
    numeric_cmp(args, |a, b| a < b, |a, b| a < b, |o| o.is_lt())
}

pub(crate) fn runtime_le(args: &[RuntimeValue]) -> RuntimeValue {
    numeric_cmp(args, |a, b| a <= b, |a, b| a <= b, |o| o.is_le())
}

pub(crate) fn runtime_gt(args: &[RuntimeValue]) -> RuntimeValue {
    numeric_cmp(args, |a, b| a > b, |a, b| a > b, |o| o.is_gt())
}

pub(crate) fn runtime_ge(args: &[RuntimeValue]) -> RuntimeValue {
    numeric_cmp(args, |a, b| a >= b, |a, b| a >= b, |o| o.is_ge())
}

/// Loose equality operator (==).
///
/// Compares two values with type coercion where reasonable.
/// Numeric types are compared as floats for maximum compatibility.
pub(crate) fn runtime_eq(args: &[RuntimeValue]) -> RuntimeValue {
    if args.len() < 2 {
        return RuntimeValue::Bool(false);
    }
    let result = runtime_values_equal(&args[0], &args[1]);
    RuntimeValue::Bool(result)
}

/// Loose inequality operator (!=).
///
/// Returns true if values are not equal with type coercion.
pub(crate) fn runtime_ne(args: &[RuntimeValue]) -> RuntimeValue {
    if args.len() < 2 {
        return RuntimeValue::Bool(true);
    }
    let result = !runtime_values_equal(&args[0], &args[1]);
    RuntimeValue::Bool(result)
}

/// Strict equality operator (===).
///
/// Compares both type and value - no type coercion is performed.
pub(crate) fn runtime_strict_eq(args: &[RuntimeValue]) -> RuntimeValue {
    if args.len() < 2 {
        return RuntimeValue::Bool(false);
    }
    let result = runtime_values_strict_equal(&args[0], &args[1]);
    RuntimeValue::Bool(result)
}

/// Strict inequality operator (!==).
///
/// Returns true if type or value differs - no type coercion is performed.
pub(crate) fn runtime_strict_ne(args: &[RuntimeValue]) -> RuntimeValue {
    if args.len() < 2 {
        return RuntimeValue::Bool(true);
    }
    let result = !runtime_values_strict_equal(&args[0], &args[1]);
    RuntimeValue::Bool(result)
}

/// Null coalescing operator (??).
///
/// Returns left value if not null, otherwise returns right value.
pub(crate) fn runtime_null_coalesce(args: &[RuntimeValue]) -> RuntimeValue {
    if args.is_empty() {
        return RuntimeValue::Null;
    }
    // Return left value if not null, otherwise right value
    match &args[0] {
        RuntimeValue::Null => args.get(1).cloned().unwrap_or(RuntimeValue::Null),
        other => other.clone(),
    }
}

/// Membership test operator (in).
///
/// Tests if a value exists in an array, object, or string.
/// - For arrays: checks if needle equals any element
/// - For objects: checks if key exists as a property name
/// - For strings: checks if substring is contained
pub(crate) fn runtime_in(args: &[RuntimeValue]) -> RuntimeValue {
    if args.len() < 2 {
        return RuntimeValue::Bool(false);
    }
    let needle = &args[0];
    let haystack = &args[1];

    let result = match haystack {
        RuntimeValue::Array(arr) | RuntimeValue::Set(arr) | RuntimeValue::RawArray(_, arr) => {
            arr.iter().any(|item| runtime_values_equal(needle, item))
        }
        RuntimeValue::DynArray { data, .. } => {
            data.iter().any(|item| runtime_values_equal(needle, item))
        }
        RuntimeValue::Object(obj) => {
            if let RuntimeValue::String(key) = needle {
                obj.contains_key(key)
            } else {
                false
            }
        }
        RuntimeValue::String(s) => {
            if let RuntimeValue::String(substr) = needle {
                s.contains(substr.as_str())
            } else {
                false
            }
        }
        _ => false,
    };
    RuntimeValue::Bool(result)
}

/// Helper function to check if two runtime values are equal.
///
/// Used by `runtime_in` for array membership testing.
/// Handles cross-type numeric comparisons (Int and Float).
pub(crate) fn runtime_values_equal(a: &RuntimeValue, b: &RuntimeValue) -> bool {
    // Whole numbers must not go through f64, which merges neighbours above 2^53.
    if let (Some(x), Some(y)) = (whole_number(a), whole_number(b)) {
        return x == y;
    }
    if let (Some(x), Some(y)) = (numeric_f64(a), numeric_f64(b)) {
        return x == y;
    }
    if let Some(order) = text_order(a, b) {
        return order.is_eq();
    }
    match (a, b) {
        (RuntimeValue::Int(x), RuntimeValue::Int(y)) => x == y,
        (RuntimeValue::Float(x), RuntimeValue::Float(y)) => x == y,
        (RuntimeValue::Int(x), RuntimeValue::Float(y)) => (*x as f64) == *y,
        (RuntimeValue::Float(x), RuntimeValue::Int(y)) => *x == (*y as f64),
        (RuntimeValue::Bool(x), RuntimeValue::Bool(y)) => x == y,
        (RuntimeValue::String(x), RuntimeValue::String(y)) => x == y,
        (RuntimeValue::Null, RuntimeValue::Null) => true,
        (RuntimeValue::WeakInstance(x), RuntimeValue::WeakInstance(y)) => x == y,
        (RuntimeValue::Instance(x), RuntimeValue::Instance(y)) => x == y,
        (RuntimeValue::Char(x), RuntimeValue::Char(y)) => x == y,
        (RuntimeValue::BigInt(x), RuntimeValue::BigInt(y)) => x == y,
        (RuntimeValue::Array(x), RuntimeValue::Array(y))
        | (RuntimeValue::Tuple(x), RuntimeValue::Tuple(y))
        | (RuntimeValue::RawArray(_, x), RuntimeValue::RawArray(_, y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| runtime_values_equal(a, b))
        }
        (RuntimeValue::DynArray { data: x, .. }, RuntimeValue::DynArray { data: y, .. }) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| runtime_values_equal(a, b))
        }
        (RuntimeValue::Object(x), RuntimeValue::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|b| runtime_values_equal(v, b)))
        }
        (RuntimeValue::Set(x), RuntimeValue::Set(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|a| y.iter().any(|b| runtime_values_equal(a, b)))
        }
        _ => false,
    }
}

pub(crate) fn whole_number(v: &RuntimeValue) -> Option<i128> {
    Some(match v {
        RuntimeValue::Bool(b) => i128::from(*b),
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => i128::from(*n),
        RuntimeValue::I8(n) => i128::from(*n),
        RuntimeValue::I16(n) => i128::from(*n),
        RuntimeValue::I32(n) => i128::from(*n),
        RuntimeValue::I128(n) => *n,
        RuntimeValue::U8(n) => i128::from(*n),
        RuntimeValue::U16(n) => i128::from(*n),
        RuntimeValue::U32(n) => i128::from(*n),
        RuntimeValue::U64(n) => i128::from(*n),
        RuntimeValue::U128(n) => i128::try_from(*n).ok()?,
        RuntimeValue::BigInt(n) => n.try_into().ok()?,
        _ => return None,
    })
}

pub(crate) fn numeric_f64(v: &RuntimeValue) -> Option<f64> {
    Some(match v {
        RuntimeValue::Bool(b) => u8::from(*b) as f64,
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => *n as f64,
        RuntimeValue::Float(n) | RuntimeValue::F64(n) => *n,
        RuntimeValue::F32(n) => *n as f64,
        RuntimeValue::I8(n) => *n as f64,
        RuntimeValue::I16(n) => *n as f64,
        RuntimeValue::I32(n) => *n as f64,
        RuntimeValue::I128(n) => *n as f64,
        RuntimeValue::U8(n) => *n as f64,
        RuntimeValue::U16(n) => *n as f64,
        RuntimeValue::U32(n) => *n as f64,
        RuntimeValue::U64(n) => *n as f64,
        RuntimeValue::U128(n) => *n as f64,
        RuntimeValue::BigInt(n) => {
            use num_traits::ToPrimitive;
            n.to_f64()?
        }
        _ => return None,
    })
}

pub(crate) fn is_identity_value(v: &RuntimeValue) -> bool {
    matches!(
        v,
        RuntimeValue::Array(_)
            | RuntimeValue::DynArray { .. }
            | RuntimeValue::RawArray(_, _)
            | RuntimeValue::Tuple(_)
            | RuntimeValue::Set(_)
            | RuntimeValue::Object(_)
            | RuntimeValue::Instance(_)
            | RuntimeValue::Function(_)
    )
}

pub(crate) fn runtime_values_strict_equal(a: &RuntimeValue, b: &RuntimeValue) -> bool {
    fn inferred(value: &RuntimeValue) -> Option<RuntimeValue> {
        match value {
            RuntimeValue::Int(n) => Some(if *n >= 0 {
                if *n <= u8::MAX as i64 {
                    RuntimeValue::U8(*n as u8)
                } else if *n <= u16::MAX as i64 {
                    RuntimeValue::U16(*n as u16)
                } else if *n <= u32::MAX as i64 {
                    RuntimeValue::U32(*n as u32)
                } else {
                    RuntimeValue::U64(*n as u64)
                }
            } else if *n >= i8::MIN as i64 {
                RuntimeValue::I8(*n as i8)
            } else if *n >= i16::MIN as i64 {
                RuntimeValue::I16(*n as i16)
            } else if *n >= i32::MIN as i64 {
                RuntimeValue::I32(*n as i32)
            } else {
                RuntimeValue::I64(*n)
            }),
            RuntimeValue::Float(n) => Some(RuntimeValue::F64(*n)),
            _ => None,
        }
    }
    // Int uses full-width registers for arithmetic but exposes an inferred type.
    let inferred_a = inferred(a);
    let inferred_b = inferred(b);
    let a = inferred_a.as_ref().unwrap_or(a);
    let b = inferred_b.as_ref().unwrap_or(b);
    // Containers require their original handle identity, not cloned payloads.
    if is_identity_value(a) || is_identity_value(b) {
        return std::ptr::eq(a, b);
    }
    std::mem::discriminant(a) == std::mem::discriminant(b) && a == b
}

thread_local! {
    static EXTEND_INTERFACES: std::cell::RefCell<std::collections::HashMap<String, Vec<String>>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

pub(crate) fn runtime_register_interface(args: &[RuntimeValue]) -> RuntimeValue {
    if args.len() >= 2 {
        if let (RuntimeValue::String(target), RuntimeValue::String(iface)) = (&args[0], &args[1]) {
            EXTEND_INTERFACES.with(|map| {
                let mut m = map.borrow_mut();
                let entry = m.entry(target.clone()).or_default();
                if !entry.contains(iface) {
                    entry.push(iface.clone());
                }
            });
        }
    }
    RuntimeValue::Null
}

fn implements_interface(type_name: &str, iface_name: &str) -> bool {
    EXTEND_INTERFACES.with(|map| {
        map.borrow()
            .get(type_name)
            .map_or(false, |list| list.iter().any(|i| i == iface_name))
    })
}

/// Type checking operator (instanceof).
///
/// Tests if an instance is of a specific type or class.
/// Supports checking:
/// - Class instances (via __class__ property)
/// - Primitive type names (number, string, boolean, etc.)
/// - Constructor functions
/// - Classes that the class of the instance extends
pub(crate) fn runtime_instanceof(args: &[RuntimeValue]) -> RuntimeValue {
    if args.len() < 2 {
        return RuntimeValue::Bool(false);
    }
    let instance = &*args[0].resolved();
    let type_check = &args[1];

    // For class instances (Object with __class__), compare the constructor
    // object or function. A string on the right is not a class constructor.
    if let RuntimeValue::Object(obj) = instance {
        if let Some(class_value) = obj
            .get("__class__")
            .or_else(|| obj.get("__class"))
            .or_else(|| obj.get("__struct"))
            .or_else(|| obj.get("__enum"))
        {
            let class_name = match class_value {
                RuntimeValue::String(name) => Some(name.as_str()),
                RuntimeValue::Object(class_obj) => class_obj.get("name").and_then(|value| {
                    if let RuntimeValue::String(name) = value {
                        Some(name.as_str())
                    } else {
                        None
                    }
                }),
                _ => None,
            };
            if let Some(class_name) = class_name {
                let extends = |target: &str| {
                    let RuntimeValue::Object(class) = class_value else {
                        return false;
                    };
                    let parents = std::iter::successors(parent_class(class), |c| parent_class(c));
                    parents.take(256).any(|class| {
                        matches!(class.get("name"), Some(RuntimeValue::String(name)) if name == target)
                    })
                };
                if let RuntimeValue::Object(type_obj) = type_check {
                    if let Some(RuntimeValue::String(type_name)) = type_obj.get("name") {
                        return RuntimeValue::Bool(
                            class_name == type_name
                                || implements_interface(class_name, type_name)
                                || extends(type_name),
                        );
                    }
                }
                if let RuntimeValue::Function(func_info) = type_check {
                    return RuntimeValue::Bool(
                        func_info.name == class_name
                            || implements_interface(class_name, &func_info.name)
                            || extends(&func_info.name),
                    );
                }
                // Matches the interpreter: `obj instanceof "ClassName"` compares by name.
                if let RuntimeValue::String(type_name) = type_check {
                    return RuntimeValue::Bool(
                        class_name == type_name.as_str()
                            || implements_interface(class_name, type_name.as_str())
                            || extends(type_name.as_str()),
                    );
                }
            }
        }
    }

    // Check against type name string for primitive types
    if let RuntimeValue::String(type_name) = type_check {
        let instance_type = match instance {
            RuntimeValue::Int(_) | RuntimeValue::Float(_) => "number",
            RuntimeValue::Bool(_) => "boolean",
            RuntimeValue::Char(_) => "char",
            RuntimeValue::String(_) => "string",
            RuntimeValue::Array(_) => "array",
            RuntimeValue::Set(_) => "set",
            RuntimeValue::Tuple(_) => "tuple",
            RuntimeValue::WeakInstance(_) => "weak",
            RuntimeValue::Object(_) | RuntimeValue::Instance(_) => "object",
            RuntimeValue::Promise(_) => "promise",
            RuntimeValue::Function(_) => "function",
            RuntimeValue::BigInt(_) => "bigint",
            RuntimeValue::Null => "null",
            // Fixed-width integer types (unsigned)
            RuntimeValue::U8(_) => "u8",
            RuntimeValue::U16(_) => "u16",
            RuntimeValue::U32(_) => "u32",
            RuntimeValue::U64(_) => "u64",
            RuntimeValue::U128(_) => "u128",
            // Fixed-width integer types (signed)
            RuntimeValue::I8(_) => "i8",
            RuntimeValue::I16(_) => "i16",
            RuntimeValue::I32(_) => "i32",
            RuntimeValue::I64(_) => "i64",
            RuntimeValue::I128(_) => "i128",
            // Fixed-width float types
            RuntimeValue::F32(_) => "f32",
            RuntimeValue::F64(_) => "f64",
            RuntimeValue::RawArray(_, _) => "array",
            RuntimeValue::DynArray { .. } => "array",
        };
        return RuntimeValue::Bool(instance_type == type_name.as_str() || type_name == "Object");
    }

    RuntimeValue::Bool(false)
}
