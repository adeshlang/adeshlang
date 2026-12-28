//! Integer methods that opt out of overflow errors: `a.wrapping_add(b)`,
//! `a.saturating_mul(b)` and so on. Every engine takes the meaning from here.

/// Integer types of at most 64 bits, as (name, bits, signed).
const KINDS: [(&str, u32, bool); 8] = [
    ("i8", 8, true),
    ("i16", 16, true),
    ("i32", 32, true),
    ("i64", 64, true),
    ("u8", 8, false),
    ("u16", 16, false),
    ("u32", 32, false),
    ("u64", 64, false),
];

/// An operation and what it does with a result that does not fit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExplicitIntOp {
    pub op: IntOp,
    pub saturating: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IntOp {
    Add,
    Sub,
    Mul,
}

impl ExplicitIntOp {
    pub fn from_method(name: &str) -> Option<Self> {
        let (saturating, op) = match name.strip_prefix("wrapping_") {
            Some(op) => (false, op),
            None => (true, name.strip_prefix("saturating_")?),
        };
        let op = match op {
            "add" => IntOp::Add,
            "sub" => IntOp::Sub,
            "mul" => IntOp::Mul,
            _ => return None,
        };
        Some(Self { op, saturating })
    }

    /// Argument of [`aot_explicit_int_op`] for operands of the type `ty`.
    pub fn code(self, ty: &str) -> Option<i64> {
        let kind = KINDS.iter().position(|(name, ..)| *name == ty)?;
        Some(kind as i64 * 6 + self.op as i64 * 2 + i64::from(self.saturating))
    }
}

/// Apply the operation that [`ExplicitIntOp::code`] describes to two words of
/// its type. The result is a word of the same type.
#[unsafe(no_mangle)]
pub extern "C" fn aot_explicit_int_op(a: i64, b: i64, code: i64) -> i64 {
    let Some(&(_, bits, signed)) = usize::try_from(code / 6).ok().and_then(|i| KINDS.get(i)) else {
        return 0;
    };
    let widen = |word: i64| match signed {
        true => i128::from(word),
        false => i128::from(word as u64),
    };
    let (a, b) = (widen(a), widen(b));
    // Only a product of two `u64` values can leave `i128`. Its low bits are
    // still right, and it is above every limit.
    let (exact, too_big) = match code % 6 / 2 {
        0 => (a + b, false),
        1 => (a - b, false),
        _ => a.overflowing_mul(b),
    };
    let (lo, hi) = match signed {
        true => (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1),
        false => (0, (1i128 << bits) - 1),
    };
    if code % 2 == 1 {
        return if too_big { hi } else { exact.clamp(lo, hi) } as i64;
    }
    let shift = 64 - bits;
    match signed {
        true => (exact as i64) << shift >> shift,
        false => ((exact as u64) << shift >> shift) as i64,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(method: &str, ty: &str, a: i64, b: i64) -> i64 {
        let code = ExplicitIntOp::from_method(method).unwrap().code(ty);
        aot_explicit_int_op(a, b, code.unwrap())
    }

    #[test]
    fn matches_the_standard_library_at_the_limits() {
        macro_rules! check {
            ($($ty:ident)*) => {$(
                let edge: [$ty; 6] = [<$ty>::MIN, <$ty>::MIN + 1, 0, 1, <$ty>::MAX - 1, <$ty>::MAX];
                for a in edge {
                    for b in edge {
                        for (method, want) in [
                            ("wrapping_add", a.wrapping_add(b)),
                            ("wrapping_sub", a.wrapping_sub(b)),
                            ("wrapping_mul", a.wrapping_mul(b)),
                            ("saturating_add", a.saturating_add(b)),
                            ("saturating_sub", a.saturating_sub(b)),
                            ("saturating_mul", a.saturating_mul(b)),
                        ] {
                            let got = run(method, stringify!($ty), a as i64, b as i64);
                            assert_eq!(got, want as i64, "{a}.{method}({b}): {}", stringify!($ty));
                        }
                    }
                }
            )*};
        }
        check!(i8 i16 i32 i64 u8 u16 u32 u64);
    }

    #[test]
    fn other_names_are_not_integer_operations() {
        for name in ["add", "wrapping_div", "saturating_", "wrapping"] {
            assert_eq!(ExplicitIntOp::from_method(name), None);
        }
    }
}
