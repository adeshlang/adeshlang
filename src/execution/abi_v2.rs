//! Opt-in adapters between interpreter values and the v2 wire contract.
//! Unsupported interpreter values retain their existing execution path.
use crate::parsing::ast::Value;
use adesh_runtime::{
    RuntimeValue as R,
    abi_v2::{self, Status, Value as Wire},
};

const MAX_DEPTH: usize = 128;

fn to_runtime(value: &Value, depth: usize) -> Result<R, Status> {
    if depth > MAX_DEPTH {
        return Err(Status::Unsupported);
    }
    Ok(match value {
        Value::Null => R::Null,
        Value::Bool(v) => R::Bool(*v),
        Value::Number(v) | Value::F64(v) => R::Float(*v),
        Value::I64(v) => R::Int(*v),
        Value::Str(v) => R::String(v.clone()),
        Value::Array(v) => R::Array(
            v.iter()
                .map(|x| to_runtime(x, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        Value::Tuple(v) => R::Tuple(
            v.iter()
                .map(|x| to_runtime(x, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(v) => R::Object(
            v.iter()
                .map(|(k, x)| Ok((k.clone(), to_runtime(x, depth + 1)?)))
                .collect::<Result<_, Status>>()?,
        ),
        _ => return Err(Status::Unsupported),
    })
}

fn from_runtime(value: R, depth: usize) -> Result<Value, Status> {
    if depth > MAX_DEPTH {
        return Err(Status::Unsupported);
    }
    Ok(match value {
        R::Null => Value::Null,
        R::Bool(v) => Value::Bool(v),
        R::Int(v) | R::I64(v) => Value::I64(v),
        R::Float(v) | R::F64(v) => Value::Number(v),
        R::String(v) => Value::Str(v),
        R::Array(v) => Value::Array(
            v.into_iter()
                .map(|x| from_runtime(x, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        R::Tuple(v) => Value::Tuple(
            v.into_iter()
                .map(|x| from_runtime(x, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        R::Object(v) => Value::Object(std::sync::Arc::new(
            v.into_iter()
                .map(|(k, x)| Ok((k.into_string(), from_runtime(x, depth + 1)?)))
                .collect::<Result<_, Status>>()?,
        )),
        _ => return Err(Status::Unsupported),
    })
}

/// Returns an owned wire value. The caller releases reference values.
pub fn encode(value: &Value) -> Result<Wire, Status> {
    abi_v2::encode(to_runtime(value, 0)?)
}

/// Borrows the wire value and creates an interpreter-owned copy.
pub fn decode(value: Wire) -> Result<Value, Status> {
    from_runtime(abi_v2::decode(value)?, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interpreter_and_native_share_array_contract() {
        let source = Value::Array(vec![Value::Str("hello".into()), Value::I64(42)]);
        let wire = encode(&source).unwrap();
        let item = abi_v2::adesh_v2_index(wire, 1);
        assert_eq!(item.status, 0);
        assert!(matches!(decode(item.value), Ok(Value::I64(42))));
        let native = abi_v2::decode(wire).unwrap();
        assert!(matches!(native, R::Array(ref a) if a.len() == 2));
        assert!(matches!(decode(wire), Ok(Value::Array(a)) if a.len() == 2));
        assert_eq!(abi_v2::adesh_v2_release(wire), 0);
    }
    #[test]
    fn unsupported_is_explicit() {
        assert!(matches!(
            encode(&Value::Char('x')),
            Err(Status::Unsupported)
        ));
    }
}

#[cfg(test)]
mod native_adapter_tests {
    use super::*;
    use crate::backends::common::builtins::RuntimeValue as Native;
    #[test]
    fn interpreter_jit_aot_adapter_roundtrip() {
        let input = Value::Array(vec![Value::Str("hello".into()), Value::I64(42)]);
        let wire = encode(&input).unwrap();
        let native = crate::backends::jit::native::runtime_bridge::decode_v2(wire).unwrap();
        assert!(matches!(native, Native::Array(ref v) if v.len() == 2));
        let back = crate::backends::aot::runtime_bridge::encode_v2(&native).unwrap();
        assert!(matches!(decode(back), Ok(Value::Array(v)) if matches!(&v[1], Value::I64(42))));
        assert_eq!(abi_v2::adesh_v2_release(wire), 0);
        assert_eq!(abi_v2::adesh_v2_release(back), 0);
    }
}
