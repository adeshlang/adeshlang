//! Exact integer arithmetic for the interpreter.
//!
//! Integer values carry a width, but the width is not always a declared one:
//! `int(200)` and byte reads produce the smallest type that fits. A result
//! that leaves a narrow type is therefore widened here, and the declared type
//! is enforced where the value is stored, passed or returned. A result that
//! leaves 64 bits (128 for `i128` and `u128`) has no wider type to go to and
//! raises `integer overflow`. Nothing wraps.

use crate::parsing::ast::{TokenKind, Value};

pub const INTEGER_OVERFLOW: &str = "integer overflow";
const DIVISION_BY_ZERO: &str = "Division by zero";

/// Largest magnitude below which every integer is exact in an `f64`.
const EXACT_IN_F64: i128 = 1 << 53;

/// Value and kind of an integer operand. `u128` values above `i128::MAX` are
/// handled separately.
fn integer(value: &Value) -> Option<i128> {
    Some(match value {
        Value::I8(n) => i128::from(*n),
        Value::I16(n) => i128::from(*n),
        Value::I32(n) => i128::from(*n),
        Value::I64(n) => i128::from(*n),
        Value::I128(n) => *n,
        Value::U8(n) => i128::from(*n),
        Value::U16(n) => i128::from(*n),
        Value::U32(n) => i128::from(*n),
        Value::U64(n) => i128::from(*n),
        Value::U128(n) => i128::try_from(*n).ok()?,
        _ => return None,
    })
}

/// An untyped number that holds an exact integer.
fn exact_number(value: &Value) -> Option<i128> {
    match value {
        Value::Number(n) if n.fract() == 0.0 && n.abs() <= EXACT_IN_F64 as f64 => Some(*n as i128),
        _ => None,
    }
}

/// Whether every integer up to the size of `n` is exact in an `f64`.
pub fn is_exact(n: f64) -> bool {
    n.abs() < EXACT_IN_F64 as f64
}

/// `a op b` for two untyped integers whose result is too large to be exact as an
/// `f64`. `None` leaves the operands to the arithmetic on floats.
fn large_result(op: TokenKind, a: f64, b: f64) -> Option<Result<Value, String>> {
    let rounded = match op {
        TokenKind::Plus => a + b,
        TokenKind::Minus => a - b,
        TokenKind::Star => a * b,
        _ => return None,
    };
    if is_exact(rounded) {
        return None;
    }
    let exact = |n| exact_number(&Value::Number(n));
    let result = apply(op, exact(a)?, exact(b)?);
    Some(result.and_then(|n| {
        i64::try_from(n)
            .map(Value::I64)
            .map_err(|_| INTEGER_OVERFLOW.into())
    }))
}

/// `value` in the type of `like`, if it fits there.
fn same_type(like: &Value, value: i128) -> Option<Value> {
    Some(match like {
        Value::I8(_) => Value::I8(value.try_into().ok()?),
        Value::I16(_) => Value::I16(value.try_into().ok()?),
        Value::I32(_) => Value::I32(value.try_into().ok()?),
        Value::I64(_) => Value::I64(value.try_into().ok()?),
        Value::I128(_) => Value::I128(value),
        Value::U8(_) => Value::U8(value.try_into().ok()?),
        Value::U16(_) => Value::U16(value.try_into().ok()?),
        Value::U32(_) => Value::U32(value.try_into().ok()?),
        Value::U64(_) => Value::U64(value.try_into().ok()?),
        Value::U128(_) => Value::U128(value.try_into().ok()?),
        _ => return None,
    })
}

fn is_128(value: &Value) -> bool {
    matches!(value, Value::I128(_) | Value::U128(_))
}

fn apply(op: TokenKind, a: i128, b: i128) -> Result<i128, String> {
    let result = match op {
        TokenKind::Plus => a.checked_add(b),
        TokenKind::Minus => a.checked_sub(b),
        TokenKind::Star => a.checked_mul(b),
        TokenKind::Slash | TokenKind::Percent if b == 0 => return Err(DIVISION_BY_ZERO.into()),
        TokenKind::Slash => a.checked_div(b),
        _ => a.checked_rem(b),
    };
    result.ok_or_else(|| INTEGER_OVERFLOW.to_string())
}

/// `left op right` when at least one operand has an integer type and neither
/// is fractional, or when two untyped integers have a result above 2^53.
/// `None` leaves the operands to the other numeric paths.
///
/// Division is covered only for two operands of the same type.
pub fn checked_int_op(op: TokenKind, left: &Value, right: &Value) -> Option<Result<Value, String>> {
    if !matches!(
        op,
        TokenKind::Plus
            | TokenKind::Minus
            | TokenKind::Star
            | TokenKind::Slash
            | TokenKind::Percent
    ) {
        return None;
    }
    if let (Value::Number(a), Value::Number(b)) = (left, right) {
        return large_result(op, *a, *b);
    }
    let same = std::mem::discriminant(left) == std::mem::discriminant(right);
    if let (Value::U128(a), Value::U128(b)) = (left, right) {
        let result = match op {
            TokenKind::Plus => a.checked_add(*b),
            TokenKind::Minus => a.checked_sub(*b),
            TokenKind::Star => a.checked_mul(*b),
            _ if *b == 0 => return Some(Err(DIVISION_BY_ZERO.into())),
            TokenKind::Slash => Some(a / b),
            _ => Some(a % b),
        };
        return Some(
            result
                .map(Value::U128)
                .ok_or_else(|| INTEGER_OVERFLOW.into()),
        );
    }
    let divides = matches!(op, TokenKind::Slash | TokenKind::Percent);
    if divides && !same {
        return None;
    }
    let (l, r) = (integer(left), integer(right));
    let (a, b) = match (l, r) {
        (Some(a), Some(b)) => (a, b),
        (Some(a), None) => (a, exact_number(right)?),
        (None, Some(b)) => (exact_number(left)?, b),
        (None, None) => return None,
    };
    let result = match apply(op, a, b) {
        Ok(result) => result,
        Err(e) => return Some(Err(e)),
    };
    if same {
        if let Some(value) = same_type(left, result) {
            return Some(Ok(value));
        }
    }
    if is_128(left) || is_128(right) {
        let wide = if is_128(left) { left } else { right };
        return Some(same_type(wide, result).ok_or_else(|| INTEGER_OVERFLOW.into()));
    }
    if same && matches!(left, Value::U64(_)) {
        return Some(Err(INTEGER_OVERFLOW.into()));
    }
    if !same && result.abs() <= EXACT_IN_F64 {
        return Some(Ok(Value::Number(result as f64)));
    }
    if let Ok(n) = i64::try_from(result) {
        return Some(Ok(Value::I64(n)));
    }
    if matches!(left, Value::U64(_)) || matches!(right, Value::U64(_)) {
        if let Ok(n) = u64::try_from(result) {
            return Some(Ok(Value::U64(n)));
        }
    }
    // Floats have a type of their own, so an untyped operand is an integer.
    Some(Err(INTEGER_OVERFLOW.into()))
}

/// `x++` and `x--`.
pub fn checked_step(value: &Value, up: bool) -> Option<Result<Value, String>> {
    let op = if up {
        TokenKind::Plus
    } else {
        TokenKind::Minus
    };
    let current = integer(value)?;
    Some(
        apply(op, current, 1)
            .and_then(|n| same_type(value, n).ok_or_else(|| INTEGER_OVERFLOW.to_string())),
    )
}

/// `-value` for the signed integer types.
pub fn checked_int_neg(value: &Value) -> Option<Result<Value, String>> {
    let result = match value {
        Value::I8(n) => n.checked_neg().map(Value::I8),
        Value::I16(n) => n.checked_neg().map(Value::I16),
        Value::I32(n) => n.checked_neg().map(Value::I32),
        Value::I64(n) => n.checked_neg().map(Value::I64),
        Value::I128(n) => n.checked_neg().map(Value::I128),
        _ => return None,
    };
    Some(result.ok_or_else(|| INTEGER_OVERFLOW.into()))
}

/// The accumulator of a loop that runs `value = value op c` for each `c` in
/// `start..limit`, or `value = value op step` that many times.
///
/// `None` when the loop has to run normally: an operation would overflow or
/// fail, or `value` is not a 64-bit or narrower integer.
pub fn fold_int_loop(
    value: &Value,
    start: i64,
    limit: i64,
    step: Option<&Value>,
    op: TokenKind,
) -> Option<Value> {
    let step = match step {
        Some(literal) => {
            let same = std::mem::discriminant(literal) == std::mem::discriminant(value);
            let n = if same {
                integer(literal)?
            } else {
                exact_number(literal)?
            };
            Some(n)
        }
        None => None,
    };
    if is_128(value) {
        return None;
    }
    let mut current = integer(value)?;
    let count = i128::from(limit) - i128::from(start);
    if count <= 0 {
        return Some(value.clone());
    }
    match (step, op) {
        // Monotonic, so an in-range end means every step was in range.
        (Some(n), TokenKind::Plus) => {
            return same_type(value, n.checked_mul(count)?.checked_add(current)?);
        }
        (Some(n), TokenKind::Minus) => {
            return same_type(value, current.checked_sub(n.checked_mul(count)?)?);
        }
        _ => {}
    }
    for c in start..limit {
        let rhs = step.unwrap_or(i128::from(c));
        current = integer(&fold_int_step(value, current, rhs, op)?)?;
    }
    same_type(value, current)
}

/// One step of [`fold_int_loop`]: `current op rhs` in the type of `like`.
pub fn fold_int_step(like: &Value, current: i128, rhs: i128, op: TokenKind) -> Option<Value> {
    let result = match op {
        TokenKind::Plus
        | TokenKind::Minus
        | TokenKind::Star
        | TokenKind::Slash
        | TokenKind::Percent => apply(op, current, rhs).ok()?,
        // Both operands must fit the type for the bit pattern to be the same.
        TokenKind::Caret => current ^ integer(&same_type(like, rhs)?)?,
        TokenKind::Ampersand => current & integer(&same_type(like, rhs)?)?,
        TokenKind::Pipe => current | integer(&same_type(like, rhs)?)?,
        _ => return None,
    };
    same_type(like, result)
}

/// `obj.wrapping_add(n)`, `obj.saturating_mul(n)` and so on, in the type of
/// `obj`. An untyped integer counts as `i64`. `None` for any other method or
/// receiver.
pub fn explicit_int_method(
    obj: &Value,
    method: &str,
    args: &[Value],
) -> Option<Result<Value, String>> {
    use adesh_runtime::explicit_int::{ExplicitIntOp, IntOp};
    let ExplicitIntOp { op, saturating } = ExplicitIntOp::from_method(method)?;
    let untyped = exact_number(obj);
    if untyped.is_none() && integer(obj).is_none() && !matches!(obj, Value::U128(_)) {
        return None;
    }
    let [arg] = args else {
        return Some(Err(format!("{method} expects 1 argument")));
    };
    let Some(b) = integer(arg).or_else(|| exact_number(arg)) else {
        return Some(Err(format!("{method} expects an integer")));
    };
    macro_rules! in_type {
        ($variant:ident, $a:expr) => {{
            let a = $a;
            let Some(b) = num_traits::cast::<i128, _>(b) else {
                let ty = stringify!($variant).to_lowercase();
                return Some(Err(format!("{b} out of range for {ty}")));
            };
            Value::$variant(match (op, saturating) {
                (IntOp::Add, false) => a.wrapping_add(b),
                (IntOp::Sub, false) => a.wrapping_sub(b),
                (IntOp::Mul, false) => a.wrapping_mul(b),
                (IntOp::Add, true) => a.saturating_add(b),
                (IntOp::Sub, true) => a.saturating_sub(b),
                (IntOp::Mul, true) => a.saturating_mul(b),
            })
        }};
    }
    Some(Ok(match obj {
        Value::I8(a) => in_type!(I8, *a),
        Value::I16(a) => in_type!(I16, *a),
        Value::I32(a) => in_type!(I32, *a),
        Value::I64(a) => in_type!(I64, *a),
        Value::I128(a) => in_type!(I128, *a),
        Value::U8(a) => in_type!(U8, *a),
        Value::U16(a) => in_type!(U16, *a),
        Value::U32(a) => in_type!(U32, *a),
        Value::U64(a) => in_type!(U64, *a),
        Value::U128(a) => in_type!(U128, *a),
        _ => in_type!(I64, untyped? as i64),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Value` has no equality. Its debug form names the type and the value.
    fn shown<T: std::fmt::Debug>(value: T) -> String {
        format!("{value:?}")
    }

    fn op(op: TokenKind, a: Value, b: Value) -> Result<Value, String> {
        checked_int_op(op, &a, &b).expect("integer operands")
    }

    #[track_caller]
    fn assert_same<T: std::fmt::Debug, U: std::fmt::Debug>(actual: T, expected: U) {
        assert_eq!(shown(actual), shown(expected));
    }

    #[test]
    fn sixty_four_bit_results_never_wrap() {
        let overflow: Result<Value, String> = Err(INTEGER_OVERFLOW.to_string());
        use TokenKind::{Minus, Percent, Plus, Slash, Star};
        assert_same(op(Plus, Value::I64(i64::MAX), Value::I64(1)), &overflow);
        assert_same(op(Minus, Value::I64(i64::MIN), Value::I64(1)), &overflow);
        assert_same(op(Star, Value::I64(1 << 62), Value::I64(2)), &overflow);
        assert_same(op(Slash, Value::I64(i64::MIN), Value::I64(-1)), &overflow);
        assert_same(op(Plus, Value::U64(u64::MAX), Value::U64(1)), &overflow);
        assert_same(op(Minus, Value::U64(5), Value::U64(6)), &overflow);
        assert_same(op(Plus, Value::I128(i128::MAX), Value::I128(1)), &overflow);
        assert_same(op(Minus, Value::U128(0), Value::U128(1)), &overflow);
        assert_same(
            op(Percent, Value::I64(1), Value::I64(0)),
            Err::<Value, _>(DIVISION_BY_ZERO.to_string()),
        );
        assert_same(checked_int_neg(&Value::I64(i64::MIN)), Some(&overflow));
    }

    #[test]
    fn narrow_results_widen_and_wide_ones_stay_exact() {
        use TokenKind::{Minus, Plus, Star};
        assert_same(
            op(Star, Value::I32(65536), Value::I32(65536)),
            Ok::<_, String>(Value::I64(1 << 32)),
        );
        assert_same(
            op(Minus, Value::U8(5), Value::U8(6)),
            Ok::<_, String>(Value::I64(-1)),
        );
        // An f64 cannot represent this sum.
        assert_same(
            op(Plus, Value::I64(1 << 60), Value::Number(1.0)),
            Ok::<_, String>(Value::I64((1 << 60) + 1)),
        );
    }

    #[test]
    fn loop_folding_gives_up_when_a_step_would_overflow() {
        use TokenKind::{Plus, Slash, Star};
        let ten = Value::Number(10.0);
        assert_same(
            fold_int_loop(&Value::U8(5), 0, 25, Some(&ten), Plus),
            Some(Value::U8(255)),
        );
        assert_same(
            fold_int_loop(&Value::U8(5), 0, 26, Some(&ten), Plus),
            None::<Value>,
        );
        assert_same(
            fold_int_loop(&Value::I64(2), 0, 70, Some(&ten), Star),
            None::<Value>,
        );
        assert_same(
            fold_int_loop(&Value::I64(7), 0, 3, None, Slash),
            None::<Value>,
        );
        let half = Value::F64(0.5);
        assert_same(
            fold_int_loop(&Value::I64(7), 0, 3, Some(&half), Plus),
            None::<Value>,
        );
    }
}
