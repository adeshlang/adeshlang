//! The methods of numbers, with the results of the interpreter: a float gives a
//! float, integers give an integer.

use crate::RuntimeValue;

/// The most digits that `toFixed` gives.
const MAX_DIGITS: i64 = 100;

fn float_of(value: &RuntimeValue) -> Option<f64> {
    match value {
        RuntimeValue::Bool(_) | RuntimeValue::Char(_) => None,
        value => value.as_f64(),
    }
}

fn int_of(value: &RuntimeValue) -> Option<i128> {
    Some(match value {
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => i128::from(*n),
        RuntimeValue::I32(n) => i128::from(*n),
        RuntimeValue::I16(n) => i128::from(*n),
        RuntimeValue::I8(n) => i128::from(*n),
        RuntimeValue::U64(n) => i128::from(*n),
        RuntimeValue::U32(n) => i128::from(*n),
        RuntimeValue::U16(n) => i128::from(*n),
        RuntimeValue::U8(n) => i128::from(*n),
        _ => return None,
    })
}

fn int_result(value: Option<i128>) -> Result<RuntimeValue, String> {
    let value = value.ok_or("integer overflow")?;
    if let Ok(value) = i64::try_from(value) {
        Ok(RuntimeValue::Int(value))
    } else {
        let value = u64::try_from(value).map_err(|_| "integer overflow")?;
        Ok(RuntimeValue::U64(value))
    }
}

fn argument<'a>(
    args: &'a [RuntimeValue],
    index: usize,
    usage: &str,
) -> Result<&'a RuntimeValue, String> {
    let value = args.get(index).ok_or(usage)?;
    match float_of(value) {
        Some(_) => Ok(value),
        None => Err(format!("{usage}: arguments must be numeric")),
    }
}

/// Whether a method that only numbers have gives a boolean.
pub fn is_question(method: &str) -> bool {
    matches!(
        method,
        "isFinite"
            | "isfinite"
            | "isInfinite"
            | "isinf"
            | "isNaN"
            | "isnan"
            | "isInteger"
            | "is_integer"
            | "isEven"
            | "is_even"
            | "isOdd"
            | "is_odd"
    )
}

/// `receiver.method(args)`. `None` if the receiver is no number or has no such
/// method.
pub fn call(
    receiver: &RuntimeValue,
    method: &str,
    args: &[RuntimeValue],
) -> Option<Result<RuntimeValue, String>> {
    let number = float_of(receiver)?;
    let int = int_of(receiver);
    let round = |rounded: f64| match int {
        Some(_) => receiver.clone(),
        None => RuntimeValue::F64(rounded),
    };
    Some(Ok(match method {
        "abs" => match int {
            Some(n) => return Some(int_result(Some(n.abs()))),
            None => RuntimeValue::F64(number.abs()),
        },
        "floor" => round(number.floor()),
        "ceil" => round(number.ceil()),
        "round" => round(number.round()),
        "trunc" => round(number.trunc()),
        "fract" => RuntimeValue::F64(number.fract()),
        "sqrt" => RuntimeValue::F64(number.sqrt()),
        "cbrt" => RuntimeValue::F64(number.cbrt()),
        "sign" => match int {
            Some(n) => RuntimeValue::Int(if n < 0 { -1 } else { 1 }),
            None => RuntimeValue::F64(number.signum()),
        },
        "isFinite" | "isfinite" => RuntimeValue::Bool(number.is_finite()),
        "isInfinite" | "isinf" => RuntimeValue::Bool(number.is_infinite()),
        "isNaN" | "isnan" => RuntimeValue::Bool(number.is_nan()),
        "isInteger" | "is_integer" => {
            RuntimeValue::Bool(number.is_finite() && number.fract() == 0.0)
        }
        "isEven" | "is_even" | "isOdd" | "is_odd" => {
            let is_whole = number.fract() == 0.0;
            let is_even = int.unwrap_or(number as i128) % 2 == 0;
            let wants_even = matches!(method, "isEven" | "is_even");
            RuntimeValue::Bool(is_whole && is_even == wants_even)
        }
        "pow" => return Some(pow(receiver, args)),
        "clamp" => return Some(clamp(receiver, args)),
        "toFixed" => {
            let digits = args.first().and_then(int_of).unwrap_or(0);
            if !(0..=i128::from(MAX_DIGITS)).contains(&digits) {
                let message = format!("toFixed(digits): expected 0 to {MAX_DIGITS} digits");
                return Some(Err(message));
            }
            RuntimeValue::String(format!("{number:.*}", digits as usize))
        }
        "toString" => RuntimeValue::String(receiver.as_string()),
        _ => return None,
    }))
}

fn pow(base: &RuntimeValue, args: &[RuntimeValue]) -> Result<RuntimeValue, String> {
    let exponent = argument(args, 0, "pow(exponent)")?;
    if let (Some(base), Some(exponent)) = (int_of(base), int_of(exponent))
        && exponent >= 0
    {
        let power = match base {
            0 | 1 => Some(if exponent == 0 { 1 } else { base }),
            -1 => Some(if exponent % 2 == 0 { 1 } else { -1 }),
            base => u32::try_from(exponent)
                .ok()
                .and_then(|exponent| base.checked_pow(exponent)),
        };
        return int_result(power);
    }
    let (base, exponent) = (float_of(base), float_of(exponent));
    let power = base.unwrap_or(f64::NAN).powf(exponent.unwrap_or(f64::NAN));
    Ok(RuntimeValue::F64(power))
}

fn clamp(value: &RuntimeValue, args: &[RuntimeValue]) -> Result<RuntimeValue, String> {
    const USAGE: &str = "clamp(min, max)";
    let (low, high) = (argument(args, 0, USAGE)?, argument(args, 1, USAGE)?);
    let reversed = || "clamp(min, max): min must be less than or equal to max".to_string();
    if let (Some(value), Some(low), Some(high)) = (int_of(value), int_of(low), int_of(high)) {
        if low > high {
            return Err(reversed());
        }
        return int_result(Some(value.clamp(low, high)));
    }
    let number = |value| float_of(value).unwrap_or(f64::NAN);
    let (value, low, high) = (number(value), number(low), number(high));
    if low.is_nan() || high.is_nan() || low > high {
        return Err(reversed());
    }
    Ok(RuntimeValue::F64(value.clamp(low, high)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_have_the_type_of_the_number() {
        let show = |receiver: RuntimeValue, method, args: &[RuntimeValue]| match call(
            &receiver, method, args,
        ) {
            Some(Ok(value)) => value.as_string(),
            Some(Err(message)) => message,
            None => "no method".to_string(),
        };
        let (int, float) = (RuntimeValue::Int, RuntimeValue::F64);
        assert_eq!(show(float(-1.5), "abs", &[]), "1.5");
        assert_eq!(show(int(-3), "abs", &[]), "3");
        assert_eq!(show(int(i64::MIN), "abs", &[]), "9223372036854775808");
        assert_eq!(show(float(1.5), "floor", &[]), "1.0");
        assert_eq!(show(int(7), "floor", &[]), "7");
        assert_eq!(show(int(4), "sqrt", &[]), "2.0");
        assert_eq!(show(int(3), "pow", &[int(4)]), "81");
        assert_eq!(show(int(2), "pow", &[int(-1)]), "0.5");
        assert_eq!(show(int(2), "pow", &[int(64)]), "integer overflow");
        assert_eq!(show(int(-1), "pow", &[int(i64::MAX)]), "-1");
        assert_eq!(show(int(7), "clamp", &[int(1), int(5)]), "5");
        assert_eq!(show(float(1.5), "clamp", &[float(0.0), int(1)]), "1.0");
        assert!(show(int(7), "clamp", &[int(5), int(1)]).starts_with("clamp"));
        assert_eq!(show(float(1.25), "toFixed", &[int(1)]), "1.2");
        assert!(show(float(1.25), "toFixed", &[int(-1)]).starts_with("toFixed"));
        assert_eq!(show(int(4), "isEven", &[]), "true");
        assert_eq!(show(float(1.5), "isOdd", &[]), "false");
        assert_eq!(show(int(1), "foo", &[]), "no method");
        assert_eq!(show(RuntimeValue::Bool(true), "abs", &[]), "no method");
    }
}
