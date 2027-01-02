//! Native-pipeline ABI surface (`ADESH_RUNTIME_NATIVE_V1`).
//!
//! Symbols required by `src/backends/native/lower.rs` that previously did not
//! exist at all (every program touching them failed at link time):
//! string concat, range construction, `in` membership, dict construction,
//! raw allocation, wall-clock time, the f64 math dispatcher, and the
//! abort-with-message helper.
//!
//! The print-only native entry points live in `native_output.c`, a separate
//! archive member so simple programs do not extract this broader Rust runtime.

use std::collections::BTreeMap;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::{
    RuntimeMutex, RuntimeValue, aot_store_value, aot_value_as_string, get_string_val,
    immediate::Number, is_handle_tagged, unpack_aot_arg,
};

static RAW_AOT_ALLOCATIONS: RuntimeMutex<BTreeMap<usize, usize>> =
    RuntimeMutex::new(BTreeMap::new());

pub(crate) fn lookup_raw_aot_alloc_bounds(addr: usize) -> Option<(usize, usize)> {
    let map = RAW_AOT_ALLOCATIONS.lock();
    let (&base, &size) = map.range(..=addr).next_back()?;
    let end = base.checked_add(size)?;
    if addr < end { Some((base, size)) } else { None }
}

/// Length of a NUL-terminated byte string used by native runtime metadata.
unsafe fn cstr_bytes(ptr: *const c_char) -> &'static [u8] {
    if ptr.is_null() {
        return &[];
    }
    let start = ptr.cast::<u8>();
    let mut end = start;
    unsafe {
        while *end != 0 {
            end = end.add(1);
        }
    }
    unsafe { core::slice::from_raw_parts(start, end.offset_from(start) as usize) }
}

// ============================================================================
// Time
// ============================================================================

/// Wall-clock time in seconds since the Unix epoch, returned as f64 in XMM0.
/// Raw OS calls: no `std::time` machinery gets linked.
#[unsafe(no_mangle)]
pub extern "C" fn aot_clock() -> f64 {
    #[cfg(windows)]
    {
        #[repr(C)]
        #[derive(Default)]
        struct FileTime {
            lo: u32,
            hi: u32,
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetSystemTimeAsFileTime(lpSystemTimeAsFileTime: *mut FileTime) -> ();
        }
        let mut ft = FileTime::default();
        unsafe { GetSystemTimeAsFileTime(&mut ft) };
        let ticks = ((ft.hi as u64) << 32) | ft.lo as u64;
        // 100ns intervals since 1601-01-01 → seconds since 1970-01-01.
        ((ticks as i64 - 11_644_473_600_000_000) as f64) / 1e7
    }
    #[cfg(not(windows))]
    {
        #[repr(C)]
        struct TimeVal {
            sec: i64,
            usec: i64,
        }
        #[link(name = "c")]
        unsafe extern "C" {
            fn gettimeofday(tv: *mut TimeVal, tz: *mut core::ffi::c_void) -> i32;
        }
        let mut tv = TimeVal { sec: 0, usec: 0 };
        unsafe { gettimeofday(&mut tv, core::ptr::null_mut()) };
        tv.sec as f64 + (tv.usec as f64) / 1e6
    }
}

// ============================================================================
// f64 math dispatcher
// ============================================================================

/// Dispatcher for float builtins: `aot_math_f64(op, x, y) -> f64` (XMM0).
/// Opcodes match `src/backends/native/lower.rs`:
/// 1 sin, 2 cos, 3 tan, 4 asin, 5 acos, 6 atan, 7 sqrt, 8 exp, 9 log,
/// 10 log10, 11 fabs, 12 floor, 13 ceil, 14 round, 15 atan2, 16 pow(x, y),
/// 19 log2, 20 sinh, 21 cosh, 22 tanh, 23 asinh, 24 acosh, 25 atanh,
/// 26 cbrt, 27 hypot, 28 trunc, 29 fmod.
#[unsafe(no_mangle)]
pub extern "C" fn aot_math_f64(op: i64, x: f64, y: f64) -> f64 {
    match op {
        1 => x.sin(),
        2 => x.cos(),
        3 => x.tan(),
        4 => x.asin(),
        5 => x.acos(),
        6 => x.atan(),
        7 => x.sqrt(),
        8 => x.exp(),
        9 => x.ln(),
        10 => x.log10(),
        11 => x.abs(),
        12 => x.floor(),
        13 => x.ceil(),
        14 => x.round(),
        15 => x.atan2(y),
        16 => x.powf(y),
        17 => x.min(y),
        18 => x.max(y),
        19 => x.log2(),
        20 => x.sinh(),
        21 => x.cosh(),
        22 => x.tanh(),
        23 => x.asinh(),
        24 => x.acosh(),
        25 => x.atanh(),
        26 => x.cbrt(),
        27 => x.hypot(y),
        28 => x.trunc(),
        29 => x % y,
        _ => f64::NAN,
    }
}

fn math_gcd_u128(a: i64, b: i64) -> u128 {
    let mut a = (a as i128).unsigned_abs();
    let mut b = (b as i128).unsigned_abs();
    while b != 0 {
        let t = b;
        b = a % b;
        a = t;
    }
    a
}

fn math_gcd_i64(a: i64, b: i64) -> i64 {
    math_gcd_u128(a, b).min(i64::MAX as u128) as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_math_gcd(a: i64, b: i64) -> i64 {
    math_gcd_i64(a, b)
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_math_lcm(a: i64, b: i64) -> i64 {
    if a == 0 || b == 0 {
        return 0;
    }
    let gcd = math_gcd_u128(a, b);
    let lcm = ((a as i128).unsigned_abs() / gcd) * (b as i128).unsigned_abs();
    lcm.min(i64::MAX as u128) as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_math_factorial(n: i64) -> i64 {
    if n < 0 {
        return 0;
    }
    let mut res = 1i64;
    let mut i = 1i64;
    while i <= n {
        res = res.saturating_mul(i);
        if res == i64::MAX {
            return res;
        }
        i += 1;
    }
    res
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_math_isqrt(n: i64) -> i64 {
    if n <= 0 {
        return 0;
    }
    (n as f64).sqrt() as i64
}

// ============================================================================
// Strings / ranges / dicts / membership
// ============================================================================

/// The key of an object or a map that a value names.
fn map_key(handle: u64) -> String {
    match crate::stored_value(handle) {
        value @ (RuntimeValue::Float(_) | RuntimeValue::F32(_) | RuntimeValue::F64(_)) => {
            value.key_text()
        }
        _ => value_as_string(handle),
    }
}

fn fs_path_text(handle: u64) -> Option<String> {
    crate::fs_path_arg(handle)
}

pub(crate) fn value_as_string(handle: u64) -> String {
    if let Some(text) = aot_value_as_string(handle) {
        return text;
    }
    if is_handle_tagged(handle) {
        return "null".to_string();
    }
    if let Some(text) = crate::guess_string(handle) {
        return text;
    }
    if handle == 0 {
        "null".to_string()
    } else {
        (handle as i64).to_string()
    }
}

fn allocate_c_string(text: &str) -> *mut c_char {
    let mut bytes = Vec::with_capacity(text.len().saturating_add(1));
    for byte in text.bytes() {
        if byte == 0 {
            bytes.extend_from_slice(b"\\0");
        } else {
            bytes.push(byte);
        }
    }
    bytes.push(0);
    unsafe {
        let ptr = crate::wasm_alloc::raw_malloc(bytes.len()) as *mut c_char;
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<c_char>(), ptr, bytes.len());
        }
        ptr
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_value_to_string_cstr(value: u64) -> *mut c_char {
    crate::ffi_guard(|| allocate_c_string(&value_as_string(value)))
}

/// Concatenate two values as strings (the `+` operator on strings).
#[unsafe(no_mangle)]
pub extern "C" fn aot_string_concat(a_handle: u64, b_handle: u64) -> u64 {
    crate::ffi_guard(|| {
        let a = value_as_string(a_handle);
        let b = value_as_string(b_handle);
        let mut combined = String::with_capacity(a.len().saturating_add(b.len()));
        combined.push_str(&a);
        combined.push_str(&b);
        aot_store_value(RuntimeValue::String(combined))
    })
}

/// Dynamic `+` operator for untyped AOT values (numeric addition or string concatenation).
#[unsafe(no_mangle)]
pub extern "C" fn aot_value_add(left_handle: u64, right_handle: u64) -> u64 {
    crate::ffi_guard(|| {
        let sum = plain_binop(left_handle, right_handle, i128::checked_add, |a, b| a + b);
        if let Some(sum) = sum {
            return sum;
        }
        // Raw 0 is unboxed integer 0 (e.g. `fib(0)`), whereas `aot_get_value(0)`
        // returns `Some(Null)` for null-pointer safety. Boxed `null` always
        // carries `HANDLE_TAG`.
        let unpack_add_operand = |raw: u64| -> RuntimeValue {
            if raw == 0 {
                RuntimeValue::Int(0)
            } else {
                unpack_aot_arg(raw)
            }
        };
        let left = unpack_add_operand(left_handle);
        let right = unpack_add_operand(right_handle);
        let res = match (&left, &right) {
            (RuntimeValue::String(a), _) => {
                let b = value_as_string(right_handle);
                RuntimeValue::String(format!("{a}{b}"))
            }
            (_, RuntimeValue::String(b)) => {
                let a = value_as_string(left_handle);
                RuntimeValue::String(format!("{a}{b}"))
            }
            _ if runtime_as_f64(&left).is_some() && runtime_as_f64(&right).is_some() => {
                return numeric_binop(&left, &right, i128::checked_add, |a, b| a + b);
            }
            _ => {
                let a = value_as_string(left_handle);
                let b = value_as_string(right_handle);
                RuntimeValue::String(format!("{a}{b}"))
            }
        };
        aot_store_value(res)
    })
}

/// Raw `0` is unboxed integer 0. Boxed `null` carries `HANDLE_TAG`.
fn unpack_numeric_operand(raw: u64) -> RuntimeValue {
    if raw == 0 {
        RuntimeValue::Int(0)
    } else {
        unpack_aot_arg(raw)
    }
}

fn runtime_as_f64(value: &RuntimeValue) -> Option<f64> {
    match value {
        RuntimeValue::Float(f) | RuntimeValue::F64(f) => Some(*f),
        RuntimeValue::F32(f) => Some(*f as f64),
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => Some(*n as f64),
        RuntimeValue::I32(n) => Some(*n as f64),
        RuntimeValue::I16(n) => Some(*n as f64),
        RuntimeValue::I8(n) => Some(*n as f64),
        RuntimeValue::U64(n) => Some(*n as f64),
        RuntimeValue::U32(n) => Some(*n as f64),
        RuntimeValue::U16(n) => Some(*n as f64),
        RuntimeValue::U8(n) => Some(*n as f64),
        RuntimeValue::I128(n) | RuntimeValue::BigInt(n) => Some(*n as f64),
        RuntimeValue::U128(n) => Some(*n as f64),
        RuntimeValue::WideBigInt(n) => n.parse::<f64>().ok(),
        _ => None,
    }
}

/// The number that an untyped word is, without looking anywhere else. `None`
/// leaves it to the general code.
#[inline]
pub(crate) fn plain_number(word: u64) -> Option<Number> {
    if is_handle_tagged(word) {
        crate::immediate::number(word)
    } else if word == 0
        // Larger ones can be the address of a function.
        || word.wrapping_add(0x10_0000) < 0x20_0000 && crate::words_are_values()
    {
        Some(Number::Int(word as i64))
    } else {
        None
    }
}

/// Arithmetic on two words that are plain numbers.
#[inline]
fn plain_binop(
    left: u64,
    right: u64,
    int_op: impl Fn(i128, i128) -> Option<i128>,
    float_op: impl Fn(f64, f64) -> f64,
) -> Option<u64> {
    let float = |number| match number {
        Number::Int(n) => n as f64,
        Number::Float(n) => n,
    };
    let result = match (plain_number(left)?, plain_number(right)?) {
        (Number::Int(a), Number::Int(b)) => {
            // The general code knows what to do with any other result.
            RuntimeValue::Int(i64::try_from(int_op(a.into(), b.into())?).ok()?)
        }
        (a, b) => RuntimeValue::F64(float_op(float(a), float(b))),
    };
    Some(aot_store_value(result))
}

/// Arithmetic on two dynamic numbers. Integers are computed exactly; a result
/// beyond 64 bits raises an error, because a word cannot hold it.
fn numeric_binop(
    left: &RuntimeValue,
    right: &RuntimeValue,
    int_op: fn(i128, i128) -> Option<i128>,
    float_op: fn(f64, f64) -> f64,
) -> u64 {
    numeric_result(left, right, int_op, float_op).map_or(crate::INDEX_ERROR_WORD, aot_store_value)
}

/// The value of [`numeric_binop`], or `None` with a pending exception.
fn numeric_result(
    left: &RuntimeValue,
    right: &RuntimeValue,
    int_op: fn(i128, i128) -> Option<i128>,
    float_op: fn(f64, f64) -> f64,
) -> Option<RuntimeValue> {
    for value in [left, right] {
        if runtime_as_f64(value).is_none() {
            expected_number(value);
            return None;
        }
    }
    Some(match (whole_number(left), whole_number(right)) {
        (Some(a), Some(b)) => match int_op(a, b) {
            Some(n) if i64::try_from(n).is_ok() => RuntimeValue::Int(n as i64),
            // Only a value of an unsigned type may leave the signed range.
            Some(n)
                if u64::try_from(n).is_ok()
                    && [left, right]
                        .iter()
                        .any(|v| matches!(v, RuntimeValue::U64(_))) =>
            {
                RuntimeValue::U64(n as u64)
            }
            _ => {
                crate::fail_invalid_index("integer overflow");
                return None;
            }
        },
        _ => match (runtime_as_f64(left), runtime_as_f64(right)) {
            (Some(a), Some(b)) => RuntimeValue::F64(float_op(a, b)),
            _ => RuntimeValue::Null,
        },
    })
}

/// `left op right` for an [`crate::words::arith`] operation. `None` leaves an
/// exception pending.
/// An integer and the type that decides about its bits.
#[derive(Clone, Copy)]
struct Bits {
    value: i128,
    kind: u64,
}

impl Bits {
    fn read(value: &RuntimeValue) -> Result<Self, &'static str> {
        use crate::words::kind;
        let kind = match value {
            RuntimeValue::Int(_) | RuntimeValue::I64(_) => kind::INT,
            RuntimeValue::I32(_) => kind::I32,
            RuntimeValue::I16(_) => kind::I16,
            RuntimeValue::I8(_) => kind::I8,
            RuntimeValue::U64(_) => kind::U64,
            RuntimeValue::U32(_) => kind::U32,
            RuntimeValue::U16(_) => kind::U16,
            RuntimeValue::U8(_) => kind::U8,
            // A plain big integer takes the other operand's type if it fits.
            RuntimeValue::BigInt(_) | RuntimeValue::I128(_) => kind::INT,
            RuntimeValue::U128(n) if i128::try_from(*n).is_ok() => kind::INT,
            _ => return Err(ERR_BITS_OF_NO_INTEGER),
        };
        let value = whole_number(value).ok_or(ERR_BITS_OF_NO_INTEGER)?;
        Ok(Self { value, kind })
    }

    fn width(kind: u64) -> u32 {
        use crate::words::kind;
        match kind {
            kind::I8 | kind::U8 => 8,
            kind::I16 | kind::U16 => 16,
            kind::I32 | kind::U32 => 32,
            _ => 64,
        }
    }

    /// The low bits of `value` as an integer of type `kind`.
    fn wrap(value: i128, kind: u64) -> Self {
        use crate::words::kind;
        let value = match kind {
            kind::I8 => i128::from(value as i8),
            kind::I16 => i128::from(value as i16),
            kind::I32 => i128::from(value as i32),
            kind::U8 => i128::from(value as u8),
            kind::U16 => i128::from(value as u16),
            kind::U32 => i128::from(value as u32),
            kind::U64 => i128::from(value as u64),
            _ => i128::from(value as i64),
        };
        Self { value, kind }
    }

    /// This integer as one of type `kind`, which has to hold it.
    fn fit(self, kind: u64) -> Result<Self, &'static str> {
        let fitted = Self::wrap(self.value, kind);
        if fitted.value == self.value {
            Ok(fitted)
        } else {
            Err(ERR_BITS_DIFFER)
        }
    }

    fn into_value(self) -> RuntimeValue {
        use crate::words::kind;
        let value = self.value;
        match self.kind {
            kind::I8 => RuntimeValue::I8(value as i8),
            kind::I16 => RuntimeValue::I16(value as i16),
            kind::I32 => RuntimeValue::I32(value as i32),
            kind::U8 => RuntimeValue::U8(value as u8),
            kind::U16 => RuntimeValue::U16(value as u16),
            kind::U32 => RuntimeValue::U32(value as u32),
            kind::U64 => RuntimeValue::U64(value as u64),
            _ => RuntimeValue::Int(value as i64),
        }
    }
}

const ERR_BITS_OF_NO_INTEGER: &str = "bitwise operation requires an integer operand (use a typed integer for values beyond the exact number range)";
const ERR_BITS_DIFFER: &str = "bitwise operands must have compatible integer types";

/// The error for a shift of an integer with `width` bits.
pub const fn shift_error(width: u32) -> &'static str {
    match width {
        8 => "invalid shift amount: expected 0 <= count < 8",
        16 => "invalid shift amount: expected 0 <= count < 16",
        32 => "invalid shift amount: expected 0 <= count < 32",
        _ => "invalid shift amount: expected 0 <= count < 64",
    }
}

/// A bit operation of [`crate::words::arith`]. A plain integer takes the type of
/// the other operand if it fits.
pub fn bitwise(
    op: u64,
    left: &RuntimeValue,
    right: &RuntimeValue,
) -> Result<RuntimeValue, &'static str> {
    use crate::words::{arith, kind};
    let left = Bits::read(left)?;
    if op == arith::NOT {
        return Ok(Bits::wrap(!left.value, left.kind).into_value());
    }
    let right = Bits::read(right)?;
    if matches!(op, arith::SHL | arith::SHR) {
        let width = Bits::width(left.kind);
        if !(0..i128::from(width)).contains(&right.value) {
            return Err(shift_error(width));
        }
        let shifted = if op == arith::SHL {
            left.value << right.value
        } else {
            left.value >> right.value
        };
        return Ok(Bits::wrap(shifted, left.kind).into_value());
    }
    let kind = if left.kind == kind::INT {
        right.kind
    } else {
        left.kind
    };
    if right.kind != kind && right.kind != kind::INT {
        return Err(ERR_BITS_DIFFER);
    }
    let (a, b) = (left.fit(kind)?.value, right.fit(kind)?.value);
    let value = match op {
        arith::AND => a & b,
        arith::OR => a | b,
        _ => a ^ b,
    };
    Ok(Bits::wrap(value, kind).into_value())
}

/// The word of the integer `value` as one of type `kind`, or of whatever type
/// it has for [`crate::words::kind::BORROWED`].
pub fn integer_operand(value: &RuntimeValue, kind: u64) -> Result<u64, &'static str> {
    if kind == crate::words::kind::BORROWED {
        return Ok(Bits::read(value)?.value as u64);
    }
    Ok(Bits::read(value)?.fit(kind)?.value as u64)
}

/// The word of an operand without static type in a bit operation on integers of
/// type `kind`. Raises an exception if it is no such integer. A nonzero `owned`
/// gives up the handle.
#[unsafe(no_mangle)]
pub extern "C" fn aot_operand_to_int(value: u64, kind: u64, owned: u64) -> u64 {
    crate::ffi_guard(|| {
        let held = unpack_numeric_operand(value);
        if owned != 0 {
            aot_release_handle(value);
        }
        integer_operand(&held, kind).unwrap_or_else(crate::fail_invalid_index)
    })
}

pub(crate) fn arithmetic(
    op: u64,
    left: &RuntimeValue,
    right: &RuntimeValue,
) -> Option<RuntimeValue> {
    use crate::words::arith;
    let is_text = |value: &RuntimeValue| matches!(value, RuntimeValue::String(_));
    match op {
        arith::AND..=arith::NOT => match bitwise(op, left, right) {
            Ok(value) => Some(value),
            Err(message) => {
                crate::fail_invalid_index(message);
                None
            }
        },
        arith::ADD => match (left, right) {
            _ if is_text(left) || is_text(right) => {
                Some(RuntimeValue::String(left.as_string() + &right.as_string()))
            }
            (RuntimeValue::Array(a), RuntimeValue::Array(b)) => {
                let joined: Vec<_> = a.iter().chain(b.iter()).cloned().collect();
                Some(RuntimeValue::Array(joined.into()))
            }
            _ => numeric_result(left, right, i128::checked_add, |a, b| a + b),
        },
        arith::SUB => numeric_result(left, right, i128::checked_sub, |a, b| a - b),
        arith::MUL => numeric_result(left, right, i128::checked_mul, |a, b| a * b),
        _ if whole_number(left).is_some() && whole_number(right) == Some(0) => {
            crate::fail_invalid_index(crate::ERR_DIVISION_BY_ZERO);
            None
        }
        arith::DIV => numeric_result(left, right, i128::checked_div, |a, b| a / b),
        _ => numeric_result(left, right, i128::checked_rem, |a, b| a % b),
    }
}

fn aot_value_numeric_binop(
    left_handle: u64,
    right_handle: u64,
    int_op: fn(i128, i128) -> Option<i128>,
    float_op: fn(f64, f64) -> f64,
) -> u64 {
    if let Some(result) = plain_binop(left_handle, right_handle, int_op, float_op) {
        return result;
    }
    let left = unpack_numeric_operand(left_handle);
    let right = unpack_numeric_operand(right_handle);
    numeric_binop(&left, &right, int_op, float_op)
}

/// The bits of the double that an operand without static type is in a float
/// operation. Raises an exception if it is no number. A nonzero `owned` gives up
/// the handle.
#[unsafe(no_mangle)]
pub extern "C" fn aot_operand_to_float(value: u64, owned: u64) -> u64 {
    if let Some(number) = plain_number(value) {
        return match number {
            Number::Int(n) => (n as f64).to_bits(),
            Number::Float(n) => n.to_bits(),
        };
    }
    crate::ffi_guard(|| {
        let held = unpack_numeric_operand(value);
        if owned != 0 {
            aot_release_handle(value);
        }
        runtime_as_f64(&held).map_or_else(|| expected_number(&held), f64::to_bits)
    })
}

/// Added to the kind in [`aot_to_number`] for the bound of a range, for which a
/// boolean is no number.
pub const RANGE_BOUND: u64 = 1 << 8;

fn wide_low64(text: &str) -> u64 {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let mut acc = 0u64;
    for byte in digits.bytes() {
        if byte.is_ascii_digit() {
            acc = acc.wrapping_mul(10).wrapping_add(u64::from(byte - b'0'));
        }
    }
    if negative { acc.wrapping_neg() } else { acc }
}

/// The word of the number `value` after a conversion to `how`, one of
/// [`crate::words::kind`]. Integers wrap, and floats lose their fraction and
/// stop at the ends of the type, as `as` does for values of a known type.
pub fn converted_number(value: &RuntimeValue, how: u64) -> Option<u64> {
    use crate::words::kind;
    let is_bound = how & RANGE_BOUND != 0;
    let kind = how & !RANGE_BOUND;
    let from_float = |n: f64| match kind {
        kind::F64 => n.to_bits(),
        kind::F32 => u64::from((n as f32).to_bits()),
        kind::U64 => n as u64,
        kind::U32 => u64::from(n as u32),
        kind::U16 => u64::from(n as u16),
        kind::U8 => u64::from(n as u8),
        kind::I32 => i64::from(n as i32) as u64,
        kind::I16 => i64::from(n as i16) as u64,
        kind::I8 => i64::from(n as i8) as u64,
        _ => n as i64 as u64,
    };
    let wrap_low = |bits: u64| {
        Some(match kind {
            kind::F64 | kind::F32 => from_float(bits as i64 as f64),
            kind::U32 => u64::from(bits as u32),
            kind::U16 => u64::from(bits as u16),
            kind::U8 => u64::from(bits as u8),
            kind::I32 => i64::from(bits as i32) as u64,
            kind::I16 => i64::from(bits as i16) as u64,
            kind::I8 => i64::from(bits as i8) as u64,
            _ => bits,
        })
    };
    let number: i128 = match value {
        RuntimeValue::Float(n) | RuntimeValue::F64(n) => return Some(from_float(*n)),
        RuntimeValue::F32(n) => return Some(from_float(f64::from(*n))),
        RuntimeValue::Bool(b) if !is_bound => i128::from(*b),
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => i128::from(*n),
        RuntimeValue::I32(n) => i128::from(*n),
        RuntimeValue::I16(n) => i128::from(*n),
        RuntimeValue::I8(n) => i128::from(*n),
        RuntimeValue::U64(n) => i128::from(*n),
        RuntimeValue::U32(n) => i128::from(*n),
        RuntimeValue::U16(n) => i128::from(*n),
        RuntimeValue::U8(n) => i128::from(*n),
        RuntimeValue::I128(n) | RuntimeValue::BigInt(n) => *n,
        RuntimeValue::U128(n) => match i128::try_from(*n) {
            Ok(n) => n,
            Err(_) => return wrap_low(*n as u64),
        },
        RuntimeValue::WideBigInt(text) => {
            if matches!(kind, kind::F64 | kind::F32) {
                return Some(from_float(text.parse::<f64>().unwrap_or(f64::INFINITY)));
            }
            return wrap_low(wide_low64(text));
        }
        _ => return None,
    };
    Some(match kind {
        kind::F64 | kind::F32 => from_float(number as f64),
        kind::U32 => u64::from(number as u32),
        kind::U16 => u64::from(number as u16),
        kind::U8 => u64::from(number as u8),
        kind::I32 => i64::from(number as i32) as u64,
        kind::I16 => i64::from(number as i16) as u64,
        kind::I8 => i64::from(number as i8) as u64,
        _ if is_bound => number.min(i128::from(i64::MAX)) as u64,
        _ => number as u64,
    })
}

/// [`converted_number`] of a value without static type. Raises an exception if
/// it is no number. A nonzero `owned` gives up the handle.
#[unsafe(no_mangle)]
pub extern "C" fn aot_to_number(value: u64, how: u64, owned: u64) -> u64 {
    crate::ffi_guard(|| {
        let held = unpack_numeric_operand(value);
        if owned != 0 {
            aot_release_handle(value);
        }
        converted_number(&held, how).unwrap_or_else(|| expected_number(&held))
    })
}

/// What [`aot_count_of`] asks for.
pub mod count {
    pub const LENGTH: u64 = 0;
    pub const CAPACITY: u64 = 1;
    pub const METADATA_SIZE: u64 = 2;
}

/// `value.length` and the like for a string or container, which count what they
/// hold. -1 for any other value, where the name is that of a field.
#[unsafe(no_mangle)]
pub extern "C" fn aot_count_of(value: u64, query: u64) -> i64 {
    if crate::instance_slots::may_be_in_slot(value) {
        return -1;
    }
    crate::ffi_guard(|| {
        let has_count = if crate::is_handle_tagged(value) {
            crate::if_typed(value, |_| ()).is_some()
                || crate::with_arg(value, |held| {
                    matches!(
                        held,
                        RuntimeValue::String(_)
                            | RuntimeValue::Array(_)
                            | RuntimeValue::Tuple(_)
                            | RuntimeValue::Set(_)
                            | RuntimeValue::BTreeMap(_)
                            | RuntimeValue::HashSet(_)
                    )
                })
        } else {
            crate::try_cstr_abi_len(value).is_some()
        };
        match query {
            _ if !has_count => -1,
            count::CAPACITY => crate::aot_capacity(value),
            count::METADATA_SIZE => crate::aot_metadata_size(value),
            _ => crate::aot_length(value),
        }
    })
}

/// Raise the error for `value`, which is not a number.
fn expected_number(value: &RuntimeValue) -> u64 {
    let shown = match value {
        RuntimeValue::String(s) => format!("{s:?}"),
        _ => value.as_string(),
    };
    crate::fail_invalid_index(&format!("Expected number, got: {shown}"))
}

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

/// Order two dynamic numbers or two strings: -1, 0 or 1, or 2 if they are
/// unordered (NaN). Anything else is an error, as in the interpreter.
#[unsafe(no_mangle)]
pub extern "C" fn aot_value_compare(left_handle: u64, right_handle: u64) -> i64 {
    crate::ffi_guard(|| {
        if let (Some(Number::Int(a)), Some(Number::Int(b))) =
            (plain_number(left_handle), plain_number(right_handle))
        {
            return a.cmp(&b) as i64;
        }
        let left = unpack_numeric_operand(left_handle);
        let right = unpack_numeric_operand(right_handle);
        order_values(&left, &right)
    })
}

/// [`aot_value_compare`] for the values themselves.
pub(crate) fn order_values(left: &RuntimeValue, right: &RuntimeValue) -> i64 {
    if let Some(order) = text_order(left, right) {
        return order as i64;
    }
    for value in [left, right] {
        if number(value).is_none() {
            return expected_number(value) as i64;
        }
    }
    let order = match (whole_number(left), whole_number(right)) {
        (Some(a), Some(b)) => Some(a.cmp(&b)),
        _ => number(left).partial_cmp(&number(right)),
    };
    order.map_or(2, |o| o as i64)
}

/// Dynamic `-` for untyped AOT values.
#[unsafe(no_mangle)]
pub extern "C" fn aot_value_sub(left_handle: u64, right_handle: u64) -> u64 {
    crate::ffi_guard(|| {
        aot_value_numeric_binop(left_handle, right_handle, i128::checked_sub, |a, b| a - b)
    })
}

/// Dynamic `*` for untyped AOT values.
#[unsafe(no_mangle)]
pub extern "C" fn aot_value_mul(left_handle: u64, right_handle: u64) -> u64 {
    crate::ffi_guard(|| {
        aot_value_numeric_binop(left_handle, right_handle, i128::checked_mul, |a, b| a * b)
    })
}

/// `/` or `%` on dynamic numbers. Two integers give an integer and reject a
/// zero divisor; with a float operand IEEE rules apply.
fn divide_dynamic(
    left_handle: u64,
    right_handle: u64,
    int_op: fn(i128, i128) -> Option<i128>,
    float_op: fn(f64, f64) -> f64,
) -> u64 {
    // `int_op` gives nothing for a zero divisor.
    if let Some(result) = plain_binop(left_handle, right_handle, int_op, float_op) {
        return result;
    }
    let left = unpack_numeric_operand(left_handle);
    let right = unpack_numeric_operand(right_handle);
    if whole_number(&left).is_some() && whole_number(&right) == Some(0) {
        return crate::fail_invalid_index(crate::ERR_DIVISION_BY_ZERO);
    }
    numeric_binop(&left, &right, int_op, float_op)
}

/// Dynamic `/` for untyped AOT values.
#[unsafe(no_mangle)]
pub extern "C" fn aot_value_div(left_handle: u64, right_handle: u64) -> u64 {
    crate::ffi_guard(|| divide_dynamic(left_handle, right_handle, i128::checked_div, |a, b| a / b))
}

/// `a % b` for two `f64` given and returned as their bits.
#[unsafe(no_mangle)]
pub extern "C" fn aot_float_mod_bits(a: u64, b: u64) -> u64 {
    (f64::from_bits(a) % f64::from_bits(b)).to_bits()
}

/// Dynamic `%` for untyped AOT values.
#[unsafe(no_mangle)]
pub extern "C" fn aot_value_mod(left_handle: u64, right_handle: u64) -> u64 {
    crate::ffi_guard(|| divide_dynamic(left_handle, right_handle, i128::checked_rem, |a, b| a % b))
}

/// Concatenate two string pointers / handles and return a null-terminated C string pointer.
#[unsafe(no_mangle)]
pub extern "C" fn aot_string_concat_cstr(left: u64, right: u64) -> *mut std::os::raw::c_char {
    crate::ffi_guard(|| {
        let left_str = value_as_string(left);
        let right_str = value_as_string(right);
        let mut combined = String::with_capacity(
            left_str
                .len()
                .saturating_add(right_str.len())
                .saturating_add(1),
        );
        combined.push_str(&left_str);
        combined.push_str(&right_str);
        allocate_c_string(&combined)
    })
}

fn runtime_value_to_format_value(v: &RuntimeValue) -> adesh_format::FormatValue {
    match v {
        RuntimeValue::Null => adesh_format::FormatValue::Null,
        RuntimeValue::Bool(b) => adesh_format::FormatValue::Bool(*b),
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => adesh_format::FormatValue::Int(*n as i128),
        RuntimeValue::I32(n) => adesh_format::FormatValue::Int(*n as i128),
        RuntimeValue::I16(n) => adesh_format::FormatValue::Int(*n as i128),
        RuntimeValue::I8(n) => adesh_format::FormatValue::Int(*n as i128),
        RuntimeValue::I128(n) | RuntimeValue::BigInt(n) => adesh_format::FormatValue::Int(*n),
        RuntimeValue::WideBigInt(n) => adesh_format::FormatValue::Other(n.clone()),
        RuntimeValue::U64(n) => adesh_format::FormatValue::UInt(*n as u128),
        RuntimeValue::U32(n) => adesh_format::FormatValue::UInt(*n as u128),
        RuntimeValue::U16(n) => adesh_format::FormatValue::UInt(*n as u128),
        RuntimeValue::U8(n) => adesh_format::FormatValue::UInt(*n as u128),
        RuntimeValue::U128(n) => adesh_format::FormatValue::UInt(*n),
        RuntimeValue::Float(f) | RuntimeValue::F64(f) => adesh_format::FormatValue::Number(*f),
        RuntimeValue::F32(f) => adesh_format::FormatValue::Number(*f as f64),
        RuntimeValue::Char(c) => adesh_format::FormatValue::Char(*c),
        RuntimeValue::String(s) => adesh_format::FormatValue::Str(s.clone()),
        RuntimeValue::Array(arr) => adesh_format::FormatValue::Array(
            arr.iter().map(runtime_value_to_format_value).collect(),
        ),
        RuntimeValue::Tuple(tup) => adesh_format::FormatValue::Tuple(
            tup.iter().map(runtime_value_to_format_value).collect(),
        ),
        RuntimeValue::Object(map) => adesh_format::FormatValue::Object(
            map.iter()
                .map(|(k, val)| (k.to_string(), runtime_value_to_format_value(val)))
                .collect(),
        ),
        other => adesh_format::FormatValue::Other(other.as_string()),
    }
}

fn get_runtime_value_or_cstr(handle: u64) -> RuntimeValue {
    // Delegate to `unpack_aot_arg`: handle lookup first, then the provenance-safe
    // CStr heuristic (never dereference raw small-integer words).
    unpack_aot_arg(handle)
}

fn apply_runtime_format_aot(v: &RuntimeValue, spec: &str) -> String {
    if spec.is_empty() {
        return v.as_string();
    }
    let fv = runtime_value_to_format_value(v);
    adesh_format::format_value(&fv, spec).unwrap_or_else(|_| {
        adesh_format::FormatSpec::parse(spec)
            .ok()
            .and_then(|parsed| fv.render(&parsed).ok())
            .unwrap_or_else(|| v.as_string())
    })
}

/// Format a value with a format specifier for AOT native code.
#[unsafe(no_mangle)]
pub extern "C" fn aot_format_value(handle: u64, spec_ptr: *const core::ffi::c_char) -> u64 {
    let spec = if spec_ptr.is_null() {
        ""
    } else {
        unsafe { core::ffi::CStr::from_ptr(spec_ptr) }
            .to_str()
            .unwrap_or("")
    };
    let val = get_runtime_value_or_cstr(handle);
    let formatted = apply_runtime_format_aot(&val, spec);
    aot_store_value(RuntimeValue::String(formatted))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_format_value_str(
    handle: u64,
    spec_ptr: *const core::ffi::c_char,
) -> *mut core::ffi::c_char {
    let spec = if spec_ptr.is_null() {
        ""
    } else {
        unsafe { core::ffi::CStr::from_ptr(spec_ptr) }
            .to_str()
            .unwrap_or("")
    };
    let val = get_runtime_value_or_cstr(handle);
    let formatted = apply_runtime_format_aot(&val, spec);
    let c_str = match std::ffi::CString::new(formatted.clone()) {
        Ok(c) => c,
        Err(_) => std::ffi::CString::new(formatted.replace('\0', "\\0"))
            .unwrap_or_else(|_| std::ffi::CString::new("").unwrap()),
    };
    let bytes = c_str.as_bytes_with_nul();
    unsafe {
        let ptr = crate::wasm_alloc::raw_malloc(bytes.len()) as *mut core::ffi::c_char;
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr() as *const core::ffi::c_char,
                ptr,
                bytes.len(),
            );
        }
        ptr
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_error(msg_handle_or_ptr: u64) -> u64 {
    crate::ffi_guard(|| {
        let msg = get_string_val(msg_handle_or_ptr)
            .or_else(|| {
                if let Some(RuntimeValue::String(s)) = crate::aot_get_value(msg_handle_or_ptr) {
                    Some(s)
                } else {
                    crate::try_cstr_abi_string(msg_handle_or_ptr)
                }
            })
            .unwrap_or_else(|| "Error".to_string());
        let mut map = std::collections::BTreeMap::new();
        map.insert(
            crate::CLASS_TAG_KEY.to_string(),
            RuntimeValue::String("Error".to_string()),
        );
        map.insert("message".to_string(), RuntimeValue::String(msg));
        aot_store_value(RuntimeValue::Object(map.into()))
    })
}

// ============================================================================
// Native closures
// ============================================================================

// Native-backend function values are heap closures `[fn_ptr, captures...]`
// invoked with the closure pointer in R10. Generated code registers each one
// so the runtime can tell them apart from raw function pointers (and from C
// strings when boxing an untyped word).
static NATIVE_CLOSURES: crate::RuntimeMutex<std::collections::BTreeSet<u64>> =
    crate::RuntimeMutex::new(std::collections::BTreeSet::new());

#[unsafe(no_mangle)]
pub extern "C" fn aot_register_closure(closure: u64) -> u64 {
    if closure != 0 {
        NATIVE_CLOSURES.lock().insert(closure);
    }
    closure
}

pub fn unregister_native_closure(closure: u64) {
    if closure != 0 {
        NATIVE_CLOSURES.lock().remove(&closure);
    }
}

pub fn is_native_closure(ptr: u64) -> bool {
    ptr != 0 && NATIVE_CLOSURES.lock().contains(&ptr)
}

/// Call a function value (native closure or raw function pointer) with up
/// to four integer-register arguments. If the function throws, the exception
/// becomes the pending one and the result is `INDEX_ERROR_WORD`.
pub fn call_callable(fp: usize, args: &[i64]) -> u64 {
    call_known(fp, is_native_closure(fp as u64), args)
}

/// [`call_callable`] for a caller that knows whether `fp` is a closure.
pub(crate) fn call_known(fp: usize, is_closure: bool, args: &[i64]) -> u64 {
    if let Some(ret) = crate::interp_callbacks::try_invoke(fp, args) {
        return ret;
    }
    if let Some(ret) = crate::jit_callbacks::try_invoke(fp, args) {
        return ret;
    }
    let mut a = [0u64; 4];
    for (slot, v) in a.iter_mut().zip(args) {
        *slot = *v as u64;
    }
    if is_closure {
        // SAFETY: registered closures start with the address of a generated
        // function using the platform C ABI plus the target static-chain register.
        return unsafe { call_native_closure(fp as u64, a) };
    }
    // SAFETY: a raw function value is the address of a C-ABI function taking
    // integer arguments; extra argument registers are ignored by the callee.
    unsafe { call_code(fp, a) }
}

/// [`call_callable`], or `None` if the function threw.
pub fn try_call_callable(fp: usize, args: &[i64]) -> Option<u64> {
    let result = call_callable(fp, args);
    (crate::aot_has_exception() == 0).then_some(result)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
unsafe extern "C" {
    /// Call `code(args[0], .., args[3])` with `closure` in R10. An exception
    /// thrown by the callee ends here: [`adesh_rt_callback_threw`] makes it the
    /// pending exception and provides the result.
    ///
    /// Native unwinding must not reach a Rust frame, which aborts the process,
    /// so this frame is written in assembly and uses the personality routine
    /// and the exception table format of compiled Adesh code.
    fn adesh_rt_call_catching(code: usize, closure: u64, args: *const u64) -> u64;
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
core::arch::global_asm!(
    ".pushsection .text.adesh_rt_call_catching,\"ax\",@progbits",
    ".globl adesh_rt_call_catching",
    ".hidden adesh_rt_call_catching",
    ".type adesh_rt_call_catching,@function",
    "adesh_rt_call_catching:",
    ".cfi_startproc",
    ".cfi_personality 0x9b, .Ladesh_rt_personality_ref",
    ".cfi_lsda 0x1b, .Ladesh_rt_call_table",
    "push rbp",
    ".cfi_def_cfa_offset 16",
    ".cfi_offset rbp, -16",
    "mov rbp, rsp",
    ".cfi_def_cfa_register rbp",
    "mov rax, rdi",
    "mov r10, rsi",
    "mov r11, rdx",
    "mov rdi, [r11]",
    "mov rsi, [r11 + 8]",
    "mov rdx, [r11 + 16]",
    "mov rcx, [r11 + 24]",
    ".Ladesh_rt_call_start:",
    "call rax",
    ".Ladesh_rt_call_end:",
    ".cfi_remember_state",
    "pop rbp",
    ".cfi_def_cfa rsp, 8",
    "ret",
    ".cfi_restore_state",
    ".Ladesh_rt_call_landing:",
    "mov rdi, rax",
    "call {threw}",
    "pop rbp",
    ".cfi_def_cfa rsp, 8",
    "ret",
    ".cfi_endproc",
    ".size adesh_rt_call_catching, .-adesh_rt_call_catching",
    ".popsection",
    // One `ALSD` v1 entry, see `unwind_abi::parse_alsd_entries`.
    ".pushsection .gcc_except_table.adesh_rt_call_catching,\"a\",@progbits",
    ".balign 4",
    ".Ladesh_rt_call_table:",
    ".ascii \"ALSD\"",
    ".long 1",
    ".long 1",
    ".long .Ladesh_rt_call_start - adesh_rt_call_catching",
    ".long .Ladesh_rt_call_end - .Ladesh_rt_call_start",
    ".long .Ladesh_rt_call_landing - adesh_rt_call_catching",
    ".byte {catch}, 0, 0, 0",
    ".popsection",
    // Indirect, because a shared library may not refer to an exported symbol
    // by its distance.
    ".pushsection .data.rel.ro.adesh_rt_personality_ref,\"aw\",@progbits",
    ".balign 8",
    ".Ladesh_rt_personality_ref:",
    ".quad __adesh_personality_v0",
    ".popsection",
    threw = sym adesh_rt_callback_threw,
    catch = const crate::unwind_abi::ADESH_EH_KIND_CATCH,
);

/// Landing pad of `adesh_rt_call_catching`.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
extern "C" fn adesh_rt_callback_threw(exception: u64) -> u64 {
    let value = crate::unwind_abi::adesh_rt_unwind_catch_enter(exception);
    // The pending exception has a copy.
    crate::aot_throw_exception(value);
    crate::release_value(value);
    crate::INDEX_ERROR_WORD
}

/// # Safety
/// `code` must be the address of a C-ABI function taking at most four integer
/// arguments.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
unsafe fn call_code(code: usize, args: [u64; 4]) -> u64 {
    // SAFETY: the caller vouches for `code`, and `args` has four words.
    unsafe { adesh_rt_call_catching(code, 0, args.as_ptr()) }
}

/// # Safety
/// `closure` must be a registered closure: a pointer to its code address.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
unsafe fn call_native_closure(closure: u64, args: [u64; 4]) -> u64 {
    // SAFETY: as above, and the closure's first word is its code address.
    unsafe { adesh_rt_call_catching(*(closure as *const usize), closure, args.as_ptr()) }
}

/// # Safety
/// `code` must be the address of a C-ABI function taking at most four integer
/// arguments.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
unsafe fn call_code(code: usize, a: [u64; 4]) -> u64 {
    // SAFETY: the caller vouches for the type of `code`.
    let f = unsafe { std::mem::transmute::<usize, extern "C" fn(u64, u64, u64, u64) -> u64>(code) };
    f(a[0], a[1], a[2], a[3])
}

#[cfg(all(target_arch = "x86_64", windows))]
unsafe fn call_native_closure(closure: u64, a: [u64; 4]) -> u64 {
    let f = unsafe { *(closure as *const u64) };
    let ret: u64;
    // R12 (callee-saved) keeps the caller's RSP across the aligned call with
    // its 32-byte shadow space.
    unsafe {
        core::arch::asm!(
            "mov r12, rsp",
            "and rsp, -16",
            "sub rsp, 32",
            "call {f}",
            "mov rsp, r12",
            f = in(reg) f,
            in("r10") closure,
            in("rcx") a[0],
            in("rdx") a[1],
            in("r8") a[2],
            in("r9") a[3],
            out("r12") _,
            lateout("rax") ret,
            clobber_abi("win64"),
        );
    }
    ret
}

#[cfg(all(target_arch = "x86_64", not(any(windows, target_os = "linux"))))]
unsafe fn call_native_closure(closure: u64, a: [u64; 4]) -> u64 {
    let f = unsafe { *(closure as *const u64) };
    let ret: u64;
    unsafe {
        core::arch::asm!(
            "mov r12, rsp",
            "and rsp, -16",
            "call {f}",
            "mov rsp, r12",
            f = in(reg) f,
            in("r10") closure,
            in("rdi") a[0],
            in("rsi") a[1],
            in("rdx") a[2],
            in("rcx") a[3],
            out("r12") _,
            lateout("rax") ret,
            clobber_abi("sysv64"),
        );
    }
    ret
}

/// Invoke a generated closure with its static chain in X10 or t3, as
/// selected by native lowering. The JIT and linked runtime share this ABI.
///
/// # Safety
/// The caller must keep the cell and its generated entry point live for
/// the call. Its first word must be code accepting the supplied ABI words.
#[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
pub unsafe fn call_native_closure(closure: u64, a: [u64; 4]) -> u64 {
    // SAFETY: the cell layout and lifetime are guaranteed by the caller.
    let code = unsafe { *(closure as *const usize) };
    let result;
    // SAFETY: supply the environment alongside the normal C arguments.
    // The call clobbers the platform's volatile registers and link register.
    unsafe {
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!(
            "blr x16",
            in("x16") code, in("x10") closure,
            inlateout("x0") a[0] => result,
            in("x1") a[1], in("x2") a[2], in("x3") a[3],
            clobber_abi("C"),
        );
        #[cfg(target_arch = "riscv64")]
        core::arch::asm!(
            "jalr ra, 0(t0)",
            in("t0") code, in("t3") closure,
            inlateout("a0") a[0] => result,
            in("a1") a[1], in("a2") a[2], in("a3") a[3],
            clobber_abi("C"),
        );
    }
    result
}

#[cfg(not(any(
    target_arch = "x86_64",
    target_arch = "aarch64",
    target_arch = "riscv64"
)))]
unsafe fn call_native_closure(closure: u64, a: [u64; 4]) -> u64 {
    // Without a closure-register trampoline only capture-free closures work.
    // Read the code pointer as `usize` so this compiles on 32-bit targets
    // where function pointers are 4 bytes (transmuting from `u64` is E0512).
    let code = unsafe { *(closure as *const usize) };
    let f = unsafe { std::mem::transmute::<usize, extern "C" fn(u64, u64, u64, u64) -> u64>(code) };
    f(a[0], a[1], a[2], a[3])
}

// ============================================================================
// Class tags (instanceof)
// ============================================================================

static CLASS_PARENTS: crate::RuntimeMutex<std::collections::BTreeMap<String, String>> =
    crate::RuntimeMutex::new(std::collections::BTreeMap::new());

/// Set before the first entry of [`CLASS_PARENTS`]: most programs have none.
static ANY_CLASS_PARENTS: AtomicBool = AtomicBool::new(false);

fn cstr_to_string(ptr: *const c_char) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let bytes = unsafe { cstr_bytes(ptr) };
    core::str::from_utf8(bytes).ok().map(str::to_string)
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_register_class(name: *const c_char, parent: *const c_char) -> i64 {
    if let (Some(name), Some(parent)) = (cstr_to_string(name), cstr_to_string(parent)) {
        ANY_CLASS_PARENTS.store(true, Ordering::Release);
        CLASS_PARENTS.lock().insert(name, parent);
        crate::instance_slots::begin_epoch();
    }
    0
}

/// Look up the registered parent of `class_name` (for bridge-side instanceof).
#[inline]
pub fn class_parent_of(class_name: &str) -> Option<String> {
    if !ANY_CLASS_PARENTS.load(Ordering::Acquire) {
        return None;
    }
    CLASS_PARENTS.lock().get(class_name).cloned()
}

/// Whether the instances of `class` are errors.
pub fn is_error_class(class: &str) -> bool {
    if class == "Error" || !ANY_CLASS_PARENTS.load(Ordering::Acquire) {
        return class == "Error";
    }
    let parents = CLASS_PARENTS.lock();
    let mut classes =
        std::iter::successors(parents.get(class), |class| parents.get(class.as_str()));
    // A class cannot extend itself, but do not rely on it here.
    classes.by_ref().take(256).any(|class| class == "Error")
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_set_class_tag(obj: u64, name: *const c_char) -> u64 {
    if let Some(name) = crate::field_name(name) {
        crate::object_lifetime::begin_instance(obj, name);
    }
    obj
}

/// A new instance of the class `name`, without fields. It will mostly get
/// `fields` of them. The caller owns it.
#[unsafe(no_mangle)]
pub extern "C" fn aot_new_instance(name: *const c_char, fields: u64) -> u64 {
    if let Some(handle) = crate::instance_slots::create(name, fields as usize) {
        return handle;
    }
    let object =
        crate::aot_store_value(RuntimeValue::Object(crate::fields::FieldMap::new().into()));
    aot_set_class_tag(object, name)
}

/// [`aot_new_instance`] for a `new` that compiled code tried itself. Writes down
/// in `cache` how to do it the next time.
///
/// # Safety
/// `cache` must be the memory of this `new`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_new_instance_at(
    name: *const c_char,
    fields: u64,
    cache: *mut crate::instance_slots::NewCache,
) -> u64 {
    let object = aot_new_instance(name, fields);
    // SAFETY: guaranteed by the caller.
    unsafe { crate::instance_slots::remember_new(object, cache) };
    object
}

/// [`aot_new_struct`], like [`aot_new_instance_at`].
///
/// # Safety
/// As for [`aot_new_instance_at`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_new_struct_at(
    name: *const c_char,
    fields: u64,
    cache: *mut crate::instance_slots::NewCache,
) -> u64 {
    let object = aot_new_struct(name, fields);
    // SAFETY: guaranteed by the caller.
    unsafe { crate::instance_slots::remember_new(object, cache) };
    object
}

/// A new struct without fields, which will get `fields` of them. `name` is a
/// literal. The caller owns it.
#[unsafe(no_mangle)]
pub extern "C" fn aot_new_struct(name: *const c_char, fields: u64) -> u64 {
    if let Some(handle) = crate::instance_slots::create_struct(name, fields as usize) {
        return handle;
    }
    let mut fields = crate::fields::FieldMap::new();
    if let Some(name) = crate::field_name(name) {
        fields.insert(crate::STRUCT_TAG_KEY, RuntimeValue::String(name.into()));
    }
    crate::aot_store_value(RuntimeValue::Object(fields.into()))
}

/// Put `__struct` after the fields, so a heap struct prints like the interpreter.
#[unsafe(no_mangle)]
pub extern "C" fn aot_finish_struct(object: u64) -> u64 {
    if crate::instance_slots::contains(object) {
        return object;
    }
    crate::with_value_mut(object, |value| {
        let RuntimeValue::Object(fields) = value else {
            return;
        };
        let Some(tag) = fields.remove(crate::STRUCT_TAG_KEY) else {
            return;
        };
        fields.insert(crate::STRUCT_TAG_KEY, tag);
    });
    object
}

/// `obj instanceof class`: `class` is a class-name C string or string handle.
#[unsafe(no_mangle)]
pub extern "C" fn aot_instanceof(obj: u64, class: u64) -> i64 {
    let Some(target) = crate::text_argument(class) else {
        return 0;
    };
    let in_slot = crate::instance_slots::class_of(obj).map(str::to_string);
    let mut current = match in_slot
        .is_none()
        .then(|| crate::aot_get_value(obj).or_else(|| crate::arc_get_runtime_value(obj)))
        .flatten()
    {
        Some(RuntimeValue::Object(map)) => match map.get(crate::CLASS_TAG_KEY) {
            Some(RuntimeValue::String(tag)) => Some(tag.clone()),
            _ => None,
        },
        Some(RuntimeValue::Enum(value)) => return i64::from(value.enum_name() == target),
        None => in_slot,
        _ => None,
    };
    let parents = CLASS_PARENTS.lock();
    let mut depth = 0;
    while let Some(name) = current {
        if name == target {
            return 1;
        }
        depth += 1;
        if depth > 256 {
            break;
        }
        current = parents.get(&name).cloned();
    }
    0
}

/// [`aot_instanceof`], and note the shape of `obj` in `cache` if it is one and
/// lies in a slot. A shape belongs to one class for ever.
///
/// # Safety
/// `cache` must be the memory of this place in the code.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_instanceof_at(obj: u64, class: u64, cache: *mut u64) -> i64 {
    let found = aot_instanceof(obj, class);
    if found != 0
        && crate::typed_array::is_single_threaded()
        && let Some(shape) = crate::instance_slots::shape_of(obj)
    {
        // SAFETY: guaranteed by the caller.
        unsafe { cache.write(shape.into()) };
    }
    found
}

fn aot_rt_val_to_bool(rv: &RuntimeValue) -> bool {
    match rv {
        RuntimeValue::Bool(b) => *b,
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => *n != 0,
        RuntimeValue::I32(n) => *n != 0,
        RuntimeValue::I16(n) => *n != 0,
        RuntimeValue::I8(n) => *n != 0,
        RuntimeValue::U64(n) => *n != 0,
        RuntimeValue::U32(n) => *n != 0,
        RuntimeValue::U16(n) => *n != 0,
        RuntimeValue::U8(n) => *n != 0,
        RuntimeValue::Float(f) | RuntimeValue::F64(f) => *f != 0.0,
        RuntimeValue::F32(f) => *f != 0.0,
        RuntimeValue::String(s) => !s.is_empty(),
        RuntimeValue::Null => false,
        _ => true,
    }
}

/// Texts of assertions that failed, which are the same on every engine.
pub mod assertions {
    pub fn failed(message: Option<&str>) -> String {
        let message = message.unwrap_or("Assertion failed: condition is false");
        format!("Test failed: {message}")
    }

    /// `assert_eq`, with the message after a colon if there is one.
    pub fn not_equal(message: Option<&str>, left: &str, right: &str) -> String {
        let message = suffix(message);
        format!(
            "Test failed: Assertion failed: left != right{message}\n  left: {left}\n right: {right}"
        )
    }

    /// `assert_ne`, with the message after a colon if there is one.
    pub fn equal(message: Option<&str>, both: &str) -> String {
        let message = suffix(message);
        format!(
            "Test failed: Assertion failed: left == right (expected not equal){message}\n  both values: {both}"
        )
    }

    fn suffix(message: Option<&str>) -> String {
        message.map(|m| format!(": {m}")).unwrap_or_default()
    }
}

/// A compared value as the text of a failed assertion shows it.
fn compared(value: &RuntimeValue) -> String {
    match value {
        RuntimeValue::String(text) => format!("\"{text}\""),
        _ => value.as_string(),
    }
}

fn argument(handle: u64) -> RuntimeValue {
    crate::aot_get_value(handle).unwrap_or_else(|| unpack_aot_arg(handle))
}

/// The assertion with the message of `message_handle` failed. Returns the word
/// that makes the caller look for the exception.
fn fail_assertion(message_handle: u64, text: impl FnOnce(Option<&str>) -> String) -> i64 {
    let message = (message_handle != 0).then(|| argument(message_handle).as_string());
    let text = text(message.as_deref());
    crate::replace_current_exception(Some(RuntimeValue::String(text)));
    crate::INDEX_ERROR_WORD as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_assert(cond_handle: u64, msg_handle: u64) -> i64 {
    if aot_rt_val_to_bool(&argument(cond_handle)) {
        return 0;
    }
    fail_assertion(msg_handle, assertions::failed)
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_assert_eq(left_handle: u64, right_handle: u64, msg_handle: u64) -> i64 {
    let (left, right) = (argument(left_handle), argument(right_handle));
    if left == right {
        return 0;
    }
    fail_assertion(msg_handle, |message| {
        assertions::not_equal(message, &compared(&left), &compared(&right))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_assert_ne(left_handle: u64, right_handle: u64, msg_handle: u64) -> i64 {
    let left = argument(left_handle);
    if left != argument(right_handle) {
        return 0;
    }
    fail_assertion(msg_handle, |message| {
        assertions::equal(message, &compared(&left))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_value_eq(left_handle: u64, right_handle: u64) -> i64 {
    if left_handle == right_handle {
        return 1;
    }
    // An instance equals neither another one nor a plain value.
    let plain =
        |word| crate::immediate::is_immediate(word) || crate::instance_slots::contains(word);
    if (crate::instance_slots::contains(left_handle) && plain(right_handle))
        || (crate::instance_slots::contains(right_handle) && plain(left_handle))
    {
        return 0;
    }
    let left = crate::aot_get_value(left_handle).unwrap_or_else(|| unpack_aot_arg(left_handle));
    let right = crate::aot_get_value(right_handle).unwrap_or_else(|| unpack_aot_arg(right_handle));
    // An instance has one handle, and is equal to itself only.
    if matches!(
        (&left, &right),
        (RuntimeValue::Object(_), RuntimeValue::Object(_))
    ) && crate::object_lifetime::is_class_object(left_handle)
        && crate::object_lifetime::is_class_object(right_handle)
    {
        return 0;
    }
    i64::from(values_equal(&left, &right))
}

/// Language `==`: numbers compare by value across storage widths, and
/// containers element by element.
pub(crate) fn values_equal(a: &RuntimeValue, b: &RuntimeValue) -> bool {
    use RuntimeValue as V;
    match (a, b) {
        (V::Array(x), V::Array(y)) | (V::Tuple(x), V::Tuple(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(a, b)| values_equal(a, b))
        }
        (V::Object(x), V::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .all(|(k, v)| y.get(k).is_some_and(|w| values_equal(v, w)))
        }
        (V::Enum(x), V::Enum(y)) => x.equals(y, values_equal),
        // A character equals the string of that character.
        (V::Char(_), V::String(_)) | (V::String(_), V::Char(_)) => {
            text_order(a, b).is_some_and(|order| order.is_eq())
        }
        _ => match (whole_number(a), whole_number(b)) {
            // Not through f64, which merges neighbours above 2^53.
            (Some(x), Some(y)) => x == y,
            _ => match (number(a), number(b)) {
                (Some(x), Some(y)) => x == y,
                _ => a == b,
            },
        },
    }
}

fn whole_number(v: &RuntimeValue) -> Option<i128> {
    match v {
        RuntimeValue::Bool(b) => Some(i128::from(*b)),
        RuntimeValue::U64(n) => Some(i128::from(*n)),
        RuntimeValue::I128(n) | RuntimeValue::BigInt(n) => Some(*n),
        RuntimeValue::Float(_) | RuntimeValue::F64(_) | RuntimeValue::F32(_) => None,
        _ => v.as_i64().map(i128::from),
    }
}

fn number(v: &RuntimeValue) -> Option<f64> {
    v.as_f64().or_else(|| whole_number(v).map(|n| n as f64))
}

const MAX_MATERIALIZED_COLLECTION_LEN: usize = 16_777_216;

/// Materialize `start..end` (inclusive == 0) or `start..=end` (inclusive
/// != 0) as an array of integers, matching the interpreter/Cranelift backend
/// range semantics. Descending ranges count down.
#[unsafe(no_mangle)]
pub extern "C" fn aot_make_range(start: i64, end: i64, inclusive: i64) -> u64 {
    crate::ffi_guard(|| {
        let mut items = Vec::new();
        let is_inc = inclusive != 0;
        let count_u128: u128 = if start <= end {
            let diff = (end as i128 - start as i128) as u128;
            if is_inc { diff + 1 } else { diff }
        } else {
            let diff = (start as i128 - end as i128) as u128;
            if is_inc { diff + 1 } else { diff }
        };
        let count = count_u128.min(MAX_MATERIALIZED_COLLECTION_LEN as u128) as usize;
        items.reserve(count);
        if start <= end {
            for offset in 0..count {
                items.push(RuntimeValue::Int(start.wrapping_add(offset as i64)));
            }
        } else {
            for offset in 0..count {
                items.push(RuntimeValue::Int(start.wrapping_sub(offset as i64)));
            }
        }
        aot_store_value(RuntimeValue::Array(items.into()))
    })
}

/// Create an empty dict; entries are added via `aot_set_index`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_make_dict() -> u64 {
    crate::ffi_guard(|| {
        aot_store_value(RuntimeValue::Object(
            std::collections::BTreeMap::new().into(),
        ))
    })
}

/// `item in container` membership test. Returns a raw 0/1 (never a handle).
/// Arrays/tuples/sets test element membership, strings test substring
/// containment, objects/dicts test key presence.
#[unsafe(no_mangle)]
pub extern "C" fn aot_contains(container_handle: u64, item_handle: u64) -> i64 {
    crate::ffi_guard(|| {
        let container = crate::aot_get_value(container_handle)
            .unwrap_or_else(|| unpack_aot_arg(container_handle));
        let item = crate::stored_value(item_handle);
        match container {
            RuntimeValue::Array(v) => v.contains(&item) as i64,
            RuntimeValue::Tuple(v) => v.contains(&item) as i64,
            RuntimeValue::Set(v) => v.contains(&item) as i64,
            RuntimeValue::String(s) => s.contains(&item.as_string()) as i64,
            RuntimeValue::Object(obj) => obj.contains_key(&item.key_text()) as i64,
            RuntimeValue::BTreeMap(map) => map.contains_key(&item.key_text()) as i64,
            RuntimeValue::HashSet(set) => set.contains(&item.key_text()) as i64,
            _ => 0,
        }
    })
}

// ============================================================================
// Dynamic array initialisation  (`let a: [u8; n]` / `[elem; count]`)
// ============================================================================

/// Create a new `RuntimeValue::Array` containing `count` copies of the value
/// referenced by `elem_handle`.  Used by the `__array_init` / `__array_repeat`
/// builtins in the AOT backend.
///
/// * `elem_handle` – a handle returned by `aot_store_value`, or a raw inline
///   integer (passed through `unpack_aot_arg`).
/// * `count`       – number of elements to produce; clamped to 0 if negative.
///
/// Returns a fresh handle to the new array.
#[unsafe(no_mangle)]
pub extern "C" fn aot_array_init(elem_handle: u64, count: i64) -> u64 {
    crate::ffi_guard(|| {
        let elem = crate::stored_value(elem_handle);
        let count_usize = if count <= 0 {
            0
        } else {
            (count as usize).min(MAX_MATERIALIZED_COLLECTION_LEN)
        };
        let data = vec![elem; count_usize];
        crate::aot_store_value(RuntimeValue::Array(data.into()))
    })
}

/// Alias for `aot_array_init` used by the `__array_repeat` builtin.
#[unsafe(no_mangle)]
pub extern "C" fn aot_array_repeat(elem_handle: u64, count: i64) -> u64 {
    aot_array_init(elem_handle, count)
}

// ============================================================================
// Raw allocation
// ============================================================================

/// Raw byte allocation for `alloc<T>(size)`. Returns a heap pointer.
#[unsafe(no_mangle)]
pub extern "C" fn aot_alloc(size: i64) -> *mut core::ffi::c_void {
    crate::ffi_guard(|| {
        if size <= 0 {
            return core::ptr::null_mut();
        }
        let Ok(byte_len) = usize::try_from(size) else {
            return core::ptr::null_mut();
        };
        if byte_len > isize::MAX as usize {
            return core::ptr::null_mut();
        }
        let ptr = unsafe { crate::wasm_alloc::raw_malloc(byte_len) };
        if !ptr.is_null() {
            RAW_AOT_ALLOCATIONS.lock().insert(ptr as usize, byte_len);
        }
        ptr
    })
}

/// Free a pointer previously returned by `aot_alloc` or tracked allocation APIs.
/// Safely ignores null, already-freed, forged, or cross-allocator pointers
/// without triggering heap corruption or double-free UB.
#[unsafe(no_mangle)]
pub extern "C" fn aot_free(ptr: *mut core::ffi::c_void) {
    crate::ffi_guard(|| {
        if ptr.is_null() {
            return;
        }
        if crate::adesh_rt_validate_ptr(ptr as i64, 0) == 1 {
            let _ = crate::adesh_rt_free_tracked(ptr as i64, 0);
            return;
        }
        if RAW_AOT_ALLOCATIONS.lock().remove(&(ptr as usize)).is_some() {
            unsafe { crate::wasm_alloc::raw_free(ptr) };
        }
    })
}

/// Release a runtime handle from the global handle table.
#[unsafe(no_mangle)]
pub extern "C" fn aot_release_handle(handle: u64) {
    crate::release_value(handle);
}

/// Add an owner to a handle. Any other word is ignored.
#[unsafe(no_mangle)]
pub extern "C" fn aot_retain_handle(handle: u64) {
    crate::retain_value(handle);
}

/// What a function that changes its parameter works on: a copy if the argument
/// is a struct, else the argument itself. The caller owns the result.
#[unsafe(no_mangle)]
pub extern "C" fn aot_struct_copy(value: u64) -> u64 {
    if let Some(copy) = crate::instance_slots::copy_struct(value) {
        return copy;
    }
    let copy = crate::with_value(value, |value| match value {
        RuntimeValue::Object(fields) if fields.contains_key(crate::STRUCT_TAG_KEY) => {
            Some(value.clone())
        }
        _ => None,
    });
    match copy.flatten() {
        Some(copy) => crate::aot_store_value(copy),
        None => {
            crate::retain_value(value);
            value
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_finish_class_object(handle: u64) {
    crate::object_lifetime::finish_class_object(handle);
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_mark_parent_complete(handle: u64) {
    crate::object_lifetime::mark_parent_complete(handle);
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_register_class_drop(name: *const c_char, drop_fn: u64) {
    if let Some(name) = cstr_to_string(name) {
        crate::object_lifetime::register_class_drop(name, drop_fn as usize);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_abort_class_if_exception(handle: u64) {
    if crate::aot_has_exception() != 0 {
        aot_release_handle(handle);
    } else {
        aot_finish_class_object(handle);
    }
}

// ============================================================================
// Phase 19.7 Native Standard Library Runtime Primitives (`ADESH_STD_ABI_V1`)
// ============================================================================

/// Returns the runtime's native stdlib ABI version (1).
#[unsafe(no_mangle)]
pub extern "C" fn aot_std_abi_version() -> i64 {
    1
}

/// Write a string handle or C-string pointer to stderr (with optional newline)
/// and flush stderr. Returns 0 on success, -1 on write/flush failure.
#[unsafe(no_mangle)]
pub extern "C" fn aot_eprint_string(value: u64, newline: i64) -> i64 {
    use std::io::Write;
    crate::ffi_guard(|| {
        let text = if value == 0 {
            if newline != 0 {
                String::new()
            } else {
                "null".to_string()
            }
        } else {
            value_as_string(value)
        };
        let mut err = std::io::stderr().lock();
        let res = if newline != 0 {
            writeln!(err, "{}", text)
        } else {
            write!(err, "{}", text)
        };
        if res.is_err() || err.flush().is_err() {
            -1
        } else {
            0
        }
    })
}

/// Explicitly flush stdout (stream=1) or stderr (stream=2). Returns 0 on success, -1 on error.
#[unsafe(no_mangle)]
pub extern "C" fn aot_io_flush(stream: i64) -> i64 {
    use std::io::Write;
    crate::ffi_guard(|| match stream {
        2 => {
            if std::io::stderr().flush().is_ok() {
                0
            } else {
                -1
            }
        }
        _ => {
            if std::io::stdout().flush().is_ok() {
                0
            } else {
                -1
            }
        }
    })
}

/// UTF-8 boundary-checked and bounds-checked string slice `s[start..end]`.
/// Records an exception on `CURRENT_EXCEPTIONS` and returns `Null` handle if
/// `start`/`end` are out of bounds or do not fall on UTF-8 char boundaries.
#[unsafe(no_mangle)]
pub extern "C" fn aot_str_slice_utf8(s_handle: u64, start: i64, end: i64) -> u64 {
    crate::ffi_guard(|| {
        let s = value_as_string(s_handle);
        if start < 0 || end < start {
            crate::replace_current_exception(Some(RuntimeValue::String(format!(
                "string slice bounds error: invalid range {}..{} for len {}",
                start,
                end,
                s.len()
            ))));
            return aot_store_value(RuntimeValue::Null);
        }
        let start_u = start as usize;
        let end_u = end as usize;
        if end_u > s.len() || !s.is_char_boundary(start_u) || !s.is_char_boundary(end_u) {
            crate::replace_current_exception(Some(RuntimeValue::String(format!(
                "string slice UTF-8 boundary error: range {}..{} is not a valid UTF-8 boundary in string of {} bytes",
                start_u,
                end_u,
                s.len()
            ))));
            return aot_store_value(RuntimeValue::Null);
        }
        aot_store_value(RuntimeValue::String(s[start_u..end_u].to_string()))
    })
}

/// Bounds-checked Unicode scalar character access at index `idx`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_str_char_at(s_handle: u64, idx: i64) -> u64 {
    crate::ffi_guard(|| {
        let s = value_as_string(s_handle);
        if idx < 0 {
            crate::replace_current_exception(Some(RuntimeValue::String(format!(
                "string index out of bounds: {}",
                idx
            ))));
            return aot_store_value(RuntimeValue::Null);
        }
        match s.chars().nth(idx as usize) {
            Some(ch) => aot_store_value(RuntimeValue::String(ch.to_string())),
            None => {
                crate::replace_current_exception(Some(RuntimeValue::String(format!(
                    "string index {} out of bounds for {} chars",
                    idx,
                    s.chars().count()
                ))));
                aot_store_value(RuntimeValue::Null)
            }
        }
    })
}

/// Byte length of a string value as `i64`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_str_len(s_handle: u64) -> i64 {
    crate::ffi_guard(|| value_as_string(s_handle).len() as i64)
}

/// Lexicographical comparison of two strings: returns -1, 0, or 1.
#[unsafe(no_mangle)]
pub extern "C" fn aot_str_compare(a_handle: u64, b_handle: u64) -> i64 {
    crate::ffi_guard(|| {
        let a = value_as_string(a_handle);
        let b = value_as_string(b_handle);
        match a.cmp(&b) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }
    })
}

/// Byte offset of first occurrence of `needle` in `haystack`, or -1 if absent.
#[unsafe(no_mangle)]
pub extern "C" fn aot_str_index_of(haystack: u64, needle: u64) -> i64 {
    crate::ffi_guard(|| {
        let h = value_as_string(haystack);
        let n = value_as_string(needle);
        h.find(&n).map(|idx| idx as i64).unwrap_or(-1)
    })
}

/// Create an empty vector (`RuntimeValue::Array(Vec::new())`).
#[unsafe(no_mangle)]
pub extern "C" fn aot_col_vec_new() -> u64 {
    crate::ffi_guard(|| aot_store_value(RuntimeValue::Array(Vec::new().into())))
}

/// Push `val_handle` onto vector `vec_handle`; returns new length or -1 on error.
#[unsafe(no_mangle)]
pub extern "C" fn aot_col_vec_push(vec_handle: u64, val_handle: u64) -> i64 {
    crate::ffi_guard(|| {
        let elem = crate::stored_value(val_handle);
        let mut guard = crate::lock_shard(vec_handle);
        match guard.get_mut(&vec_handle) {
            Some(RuntimeValue::Array(items)) => {
                items.push(elem);
                items.len() as i64
            }
            _ => -1,
        }
    })
}

/// Pop the last element from vector `vec_handle`, or return `Null` handle if empty.
#[unsafe(no_mangle)]
pub extern "C" fn aot_col_vec_pop(vec_handle: u64) -> u64 {
    crate::ffi_guard(|| {
        let popped = {
            let mut guard = crate::lock_shard(vec_handle);
            match guard.get_mut(&vec_handle) {
                Some(RuntimeValue::Array(items)) => items.pop(),
                _ => None,
            }
        };
        match popped {
            Some(v) => aot_store_value(v),
            None => aot_store_value(RuntimeValue::Null),
        }
    })
}

/// Bounds-checked vector element get.
#[unsafe(no_mangle)]
pub extern "C" fn aot_col_vec_get(vec_handle: u64, index: i64) -> u64 {
    crate::ffi_guard(|| {
        if index < 0 {
            return aot_store_value(RuntimeValue::Null);
        }
        let item = {
            let mut guard = crate::lock_shard(vec_handle);
            match guard.get(&vec_handle) {
                Some(RuntimeValue::Array(items)) => items.get(index as usize).cloned(),
                _ => None,
            }
        };
        match item {
            Some(v) => aot_store_value(v),
            None => aot_store_value(RuntimeValue::Null),
        }
    })
}

/// Bounds-checked vector element set; returns 1 on success, 0 on out-of-bounds.
#[unsafe(no_mangle)]
pub extern "C" fn aot_col_vec_set(vec_handle: u64, index: i64, val_handle: u64) -> i64 {
    crate::ffi_guard(|| {
        if index < 0 {
            return 0;
        }
        let elem = crate::stored_value(val_handle);
        let replaced = crate::with_value_mut(vec_handle, |held| match held {
            RuntimeValue::Array(items) => items
                .get_mut(index as usize)
                .map(|slot| core::mem::replace(slot, elem.clone())),
            _ => None,
        });
        // The replaced element is dropped after the lock.
        i64::from(matches!(replaced, Some(Some(_))))
    })
}

/// Insert `(key, val)` into a dict/map handle; returns 1 if inserted/updated, 0 on error.
#[unsafe(no_mangle)]
pub extern "C" fn aot_col_map_set(map_handle: u64, key_handle: u64, val_handle: u64) -> i64 {
    crate::ffi_guard(|| {
        let key = map_key(key_handle);
        let val = crate::stored_value(val_handle);
        let mut replaced = None;
        let stored = crate::with_value_mut(map_handle, |held| match held {
            RuntimeValue::Object(m) | RuntimeValue::BTreeMap(m) => {
                replaced = m.insert(key, val.clone());
                true
            }
            _ => false,
        });
        drop(replaced);
        i64::from(stored == Some(true))
    })
}

/// Get value for `key` from dict/map handle, or `Null` handle if missing.
#[unsafe(no_mangle)]
pub extern "C" fn aot_col_map_get(map_handle: u64, key_handle: u64) -> u64 {
    crate::ffi_guard(|| {
        let key = map_key(key_handle);
        let val = {
            let mut guard = crate::lock_shard(map_handle);
            match guard.get(&map_handle) {
                Some(RuntimeValue::Object(m)) | Some(RuntimeValue::BTreeMap(m)) => {
                    m.get(&key).cloned()
                }
                _ => None,
            }
        };
        match val {
            Some(v) => aot_store_value(v),
            None => aot_store_value(RuntimeValue::Null),
        }
    })
}

/// Remove `key` from dict/map handle; returns 1 if present, 0 otherwise.
#[unsafe(no_mangle)]
pub extern "C" fn aot_col_map_remove(map_handle: u64, key_handle: u64) -> i64 {
    crate::ffi_guard(|| {
        let key = map_key(key_handle);
        let removed = crate::with_value_mut(map_handle, |held| match held {
            RuntimeValue::Object(m) | RuntimeValue::BTreeMap(m) => m.remove(&key),
            _ => None,
        });
        // The removed value is dropped after the lock.
        i64::from(matches!(removed, Some(Some(_))))
    })
}

/// Create an empty set (`RuntimeValue::Set(Vec::new())`).
#[unsafe(no_mangle)]
pub extern "C" fn aot_col_set_new() -> u64 {
    crate::ffi_guard(|| aot_store_value(RuntimeValue::Set(Vec::new().into())))
}

/// Add `item_handle` to set `set_handle`; returns 1 if newly inserted, 0 if already present.
#[unsafe(no_mangle)]
pub extern "C" fn aot_col_set_add(set_handle: u64, item_handle: u64) -> i64 {
    crate::ffi_guard(|| {
        let item = crate::stored_value(item_handle);
        let mut guard = crate::lock_shard(set_handle);
        match guard.get_mut(&set_handle) {
            Some(RuntimeValue::Set(items)) => {
                if items.contains(&item) {
                    0
                } else {
                    items.push(item);
                    1
                }
            }
            Some(RuntimeValue::HashSet(items)) => {
                if items.insert(item.key_text()) {
                    1
                } else {
                    0
                }
            }
            _ => 0,
        }
    })
}

/// Remove `item_handle` from set `set_handle`; returns 1 if removed, 0 otherwise.
#[unsafe(no_mangle)]
pub extern "C" fn aot_col_set_remove(set_handle: u64, item_handle: u64) -> i64 {
    crate::ffi_guard(|| {
        let item = crate::stored_value(item_handle);
        // Dropped after the lock.
        let _removed;
        let mut guard = crate::lock_shard(set_handle);
        match guard.get_mut(&set_handle) {
            Some(RuntimeValue::Set(items)) => {
                if let Some(pos) = items.iter().position(|x| x == &item) {
                    _removed = items.remove(pos);
                    1
                } else {
                    0
                }
            }
            Some(RuntimeValue::HashSet(items)) => {
                if items.remove(&item.key_text()) {
                    1
                } else {
                    0
                }
            }
            _ => 0,
        }
    })
}

/// Join two path segments cleanly into a string handle.
#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_path_join2(a_val: u64, b_val: u64) -> u64 {
    crate::ffi_guard(|| {
        let a = fs_path_text(a_val).unwrap_or_default();
        let b = fs_path_text(b_val).unwrap_or_default();
        let mut p = std::path::PathBuf::from(a);
        p.push(b);
        aot_store_value(RuntimeValue::String(p.to_string_lossy().into_owned()))
    })
}

/// Lexically normalize a filesystem path (resolving `.` and `..` components).
#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_path_normalize(path_val: u64) -> u64 {
    crate::ffi_guard(|| {
        let raw = fs_path_text(path_val).unwrap_or_default();
        let mut out = std::path::PathBuf::new();
        for comp in std::path::Path::new(&raw).components() {
            match comp {
                std::path::Component::CurDir => {}
                std::path::Component::ParentDir => {
                    if !out.pop() {
                        out.push("..");
                    }
                }
                other => out.push(other.as_os_str()),
            }
        }
        let normalized = if out.as_os_str().is_empty() {
            ".".to_string()
        } else {
            out.to_string_lossy().into_owned()
        };
        aot_store_value(RuntimeValue::String(normalized))
    })
}

/// Read directory entries (sorted names), returning an `Array` handle or `Null` on error.
#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_readdir(path_val: u64) -> u64 {
    crate::ffi_guard(|| {
        let Some(path) = fs_path_text(path_val) else {
            return aot_store_value(RuntimeValue::Null);
        };
        match std::fs::read_dir(&path) {
            Ok(rd) => {
                let mut names: Vec<String> = rd
                    .filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                let vals = names.into_iter().map(RuntimeValue::String).collect();
                aot_store_value(RuntimeValue::Array(vals))
            }
            Err(_) => aot_store_value(RuntimeValue::Null),
        }
    })
}

/// Return file size in bytes as `i64`, or `-1` on error.
#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_metadata_size(path_val: u64) -> i64 {
    crate::ffi_guard(|| {
        let Some(path) = fs_path_text(path_val) else {
            return -1;
        };
        match std::fs::metadata(&path) {
            Ok(meta) => i64::try_from(meta.len()).unwrap_or(i64::MAX),
            Err(_) => -1,
        }
    })
}

/// Raw boolean (`0` / `1`) filesystem predicates & mutations for native lowering.
#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_write_bool(path_val: u64, content_val: u64) -> i64 {
    crate::ffi_guard(|| {
        let Some(path) = fs_path_text(path_val) else {
            return 0;
        };
        let content = value_as_string(content_val);
        if std::fs::write(&path, content).is_ok() {
            1
        } else {
            0
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_exists_bool(path_val: u64) -> i64 {
    crate::ffi_guard(|| {
        let Some(path) = fs_path_text(path_val) else {
            return 0;
        };
        if std::path::Path::new(&path).exists() {
            1
        } else {
            0
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_is_file_bool(path_val: u64) -> i64 {
    crate::ffi_guard(|| {
        let Some(path) = fs_path_text(path_val) else {
            return 0;
        };
        if std::path::Path::new(&path).is_file() {
            1
        } else {
            0
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_is_dir_bool(path_val: u64) -> i64 {
    crate::ffi_guard(|| {
        let Some(path) = fs_path_text(path_val) else {
            return 0;
        };
        if std::path::Path::new(&path).is_dir() {
            1
        } else {
            0
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_mkdir_bool(path_val: u64) -> i64 {
    crate::ffi_guard(|| {
        let Some(path) = fs_path_text(path_val) else {
            return 0;
        };
        if std::fs::create_dir_all(&path).is_ok() {
            1
        } else {
            0
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_delete_bool(path_val: u64) -> i64 {
    crate::ffi_guard(|| {
        let Some(path) = fs_path_text(path_val) else {
            return 0;
        };
        let p = std::path::Path::new(&path);
        let ok = if p.is_dir() {
            std::fs::remove_dir_all(p).is_ok()
        } else {
            std::fs::remove_file(p).is_ok()
        };
        if ok { 1 } else { 0 }
    })
}

// ============================================================================
// PGO profile dump (Phase 4, `--pgo=generate`)
// ============================================================================

/// One `__pgo_table` entry: `{name_rva, counter_rva}` image RVAs. The table
/// is zero-terminated and emitted by the backend's `emit_object` whenever
/// `pgo_inc` instrumentation is present.
#[repr(C)]
pub struct PgoTableEntry {
    name_rva: u32,
    counter_rva: u32,
}

/// Per-function counters aggregated from the table: the entry-block count
/// (`entry_count`) and per-block execution counts keyed by block id.
#[derive(Default)]
struct PgoFnProfile {
    entry_count: u64,
    blocks: std::collections::BTreeMap<u32, u64>,
}

/// Called by the `__adesh_windows_start` stub after `main` returns, before
/// `ExitProcess`: walks the `__pgo_table` and writes
/// `adesh_pgo_profile.json` (in the process working directory) in exactly
/// the `ProfileData` JSON shape the compiler consumes via
/// `--pgo=use=<path>`.
///
/// Best-effort and panic-isolated (unwinding through the FFI boundary from
/// the synthesized startup stub would be undefined behaviour); failures go
/// to stderr and never alter the program's exit code.
#[unsafe(no_mangle)]
pub extern "C" fn aot_pgo_dump(table_ptr: *const PgoTableEntry) {
    let result =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pgo_dump_impl(table_ptr)));
    if result.is_err() {
        eprintln!("adesh pgo: profile dump failed (instrumented process panicked while dumping)");
    }
}

fn pgo_dump_impl(table_ptr: *const PgoTableEntry) {
    if table_ptr.is_null() {
        return;
    }
    let base = match image_base() {
        Some(b) => b,
        None => {
            eprintln!("adesh pgo: image base unavailable; profile not dumped");
            return;
        }
    };

    let mut funcs: std::collections::BTreeMap<String, PgoFnProfile> =
        std::collections::BTreeMap::new();
    // Sanity bound: a corrupt table must never walk off the mapping.
    const MAX_ENTRIES: usize = 1 << 20;
    unsafe {
        for i in 0..MAX_ENTRIES {
            let entry = &*table_ptr.add(i);
            if entry.name_rva == 0 && entry.counter_rva == 0 {
                break;
            }
            let name = cstr_bytes((base + entry.name_rva as usize) as *const c_char);
            let count = ((base + entry.counter_rva as usize) as *const u64).read_unaligned();
            pgo_record(&mut funcs, name, count);
        }
    }
    pgo_write_profile(&funcs);
}

/// Map one counter observation onto the aggregate. Counter names follow the
/// instrumentation pass grammar: `__pgo_entry_<fn>_<block_id>` (the entry
/// block) and `__pgo_counter_<fn>_<block_id>`; the block id is the last
/// `_`-separated component so function names may contain underscores.
fn pgo_record(
    funcs: &mut std::collections::BTreeMap<String, PgoFnProfile>,
    name: &[u8],
    count: u64,
) {
    let (is_entry, rest) = if let Some(r) = name.strip_prefix(b"__pgo_entry_") {
        (true, r)
    } else if let Some(r) = name.strip_prefix(b"__pgo_counter_") {
        (false, r)
    } else {
        eprintln!(
            "adesh pgo: unrecognized counter name `{}`, skipping",
            String::from_utf8_lossy(name)
        );
        return;
    };
    let rest = String::from_utf8_lossy(rest);
    let Some((fn_name, id_str)) = rest.rsplit_once('_') else {
        eprintln!("adesh pgo: malformed counter name `{}`, skipping", rest);
        return;
    };
    let Ok(block_id) = id_str.parse::<u32>() else {
        eprintln!(
            "adesh pgo: counter `{}` has a non-numeric block id, skipping",
            rest
        );
        return;
    };
    let prof = funcs.entry(fn_name.to_string()).or_default();
    if is_entry {
        prof.entry_count = prof.entry_count.saturating_add(count);
    }
    prof.blocks.insert(block_id, count);
}

/// Minimal JSON string escaping (identifiers only need `"` and `\`).
fn pgo_json_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn pgo_write_profile(funcs: &std::collections::BTreeMap<String, PgoFnProfile>) {
    if funcs.is_empty() {
        return;
    }
    // Hand-rolled JSON in the exact `ProfileData` serde shape (all fields
    // are required on deserialize); keeps serde_json out of every linked
    // program's binary.
    let mut json = String::from("{\n  \"functions\": {");
    for (i, (fname, prof)) in funcs.iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        let esc = pgo_json_escape(fname);
        json.push_str(&format!(
            "\n    \"{esc}\": {{\n      \"name\": \"{esc}\",\n      \"entry_count\": {},\n      \"block_profiles\": {{",
            prof.entry_count
        ));
        for (j, (block_id, count)) in prof.blocks.iter().enumerate() {
            if j > 0 {
                json.push(',');
            }
            json.push_str(&format!(
                "\n        \"{block_id}\": {{\"execution_count\": {count}}}"
            ));
        }
        json.push_str("\n      },\n      \"edge_profiles\": {}\n    }");
    }
    json.push_str("\n  }\n}");

    if let Err(e) = std::fs::write("adesh_pgo_profile.json", json) {
        eprintln!("adesh pgo: failed to write adesh_pgo_profile.json: {e}");
    }
}

/// Image base of the main module (needed to turn table RVAs into VAs).
#[cfg(windows)]
fn image_base() -> Option<usize> {
    unsafe {
        let handle = windows_sys::Win32::System::LibraryLoader::GetModuleHandleW(core::ptr::null());
        if handle == 0 {
            None
        } else {
            Some(handle as usize)
        }
    }
}

/// Non-Windows hosts never link an instrumented PE (the backend rejects
/// `--pgo=generate` for non-PE targets loudly), so there is no image base
/// to query.
#[cfg(not(windows))]
fn image_base() -> Option<usize> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    #[test]
    fn closure_static_chain_preserves_all_four_words() {
        #[unsafe(naked)]
        unsafe extern "C" fn probe() -> u64 {
            #[cfg(target_arch = "aarch64")]
            core::arch::naked_asm!(
                "add x0,x0,x10",
                "add x0,x0,x1",
                "add x0,x0,x2",
                "add x0,x0,x3",
                "ret"
            );
            #[cfg(target_arch = "riscv64")]
            core::arch::naked_asm!(
                "add a0,a0,t3",
                "add a0,a0,a1",
                "add a0,a0,a2",
                "add a0,a0,a3",
                "ret"
            );
        }

        let cell = [probe as *const () as usize];
        let address = cell.as_ptr() as u64;
        // SAFETY: probe reads the static chain and all four input registers.
        let result = unsafe { call_native_closure(address, [1, 2, 4, 8]) };
        assert_eq!(result, address + 15);
    }

    #[test]
    fn alloc_free_roundtrip_across_sizes() {
        for size in [1i64, 8, 24, 256, 4096, 1 << 20] {
            let p = aot_alloc(size) as *mut u8;
            assert!(!p.is_null(), "size {size}");
            unsafe {
                p.write(0xAB);
                p.add(size as usize - 1).write(0xCD);
            }
            aot_free(p as *mut core::ffi::c_void);
        }
        assert!(aot_alloc(0).is_null());
        assert!(aot_alloc(-5).is_null());
        aot_free(core::ptr::null_mut());
    }
    #[test]
    fn bit_operations_follow_the_type_of_their_operands() {
        use crate::words::arith::{AND, NOT, OR, SHL, SHR, XOR};
        let int = RuntimeValue::Int;
        let word = |op, a: &RuntimeValue, b: &RuntimeValue| {
            bitwise(op, a, b).map(|value| {
                (
                    Bits::read(&value).unwrap().kind,
                    whole_number(&value).unwrap(),
                )
            })
        };
        let (byte, large) = (RuntimeValue::U8(200), RuntimeValue::U64(u64::MAX));
        let kind_of = |value: &RuntimeValue| Bits::read(value).unwrap().kind;
        assert_eq!(word(SHL, &byte, &int(1)), Ok((kind_of(&byte), 144)));
        assert_eq!(word(NOT, &byte, &int(-1)), Ok((kind_of(&byte), 55)));
        assert_eq!(word(XOR, &int(255), &byte), Ok((kind_of(&byte), 55)));
        assert_eq!(word(SHR, &large, &int(60)), Ok((kind_of(&large), 15)));
        assert_eq!(
            word(OR, &large, &int(0)),
            Ok((kind_of(&large), u64::MAX.into()))
        );
        assert_eq!(
            word(SHL, &int(1), &int(63)),
            Ok((kind_of(&int(0)), i64::MIN.into()))
        );
        assert_eq!(word(AND, &byte, &int(300)), Err(ERR_BITS_DIFFER));
        assert_eq!(word(AND, &byte, &large), Err(ERR_BITS_DIFFER));
        for count in [-1, 8, i64::MAX] {
            assert_eq!(word(SHL, &byte, &int(count)), Err(shift_error(8)));
        }
        for other in [
            RuntimeValue::F64(4.0),
            RuntimeValue::Null,
            RuntimeValue::Bool(true),
        ] {
            assert_eq!(word(AND, &other, &int(1)), Err(ERR_BITS_OF_NO_INTEGER));
            assert_eq!(word(AND, &int(1), &other), Err(ERR_BITS_OF_NO_INTEGER));
        }
    }
}
