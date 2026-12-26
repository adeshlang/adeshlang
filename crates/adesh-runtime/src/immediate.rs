//! Small values held in the handle word itself.
//!
//! A handle is a word with top bits `01`. The two bits below choose who owns
//! it: `00` native JIT table, `01` this runtime's table, `10` AOT bridge table
//! and `11` nobody, because the word *is* the value. An immediate needs no
//! table entry, no lock and no release.
//!
//! ```text
//! 0111 mmmm mmmm mmmm mmmm kkkk pppp…p   marker, kind and 40-bit payload
//! ```
//!
//! Untyped code cannot always tell an integer word from a handle. A table
//! handle is only taken for one if its entry is live; here the fixed marker
//! has that part, so that `i64` extremes, hashes and masks stay integers.
//!
//! A value that does not fit keeps using the table, so every value still has
//! exactly one meaning. NaN never fits: two equal words mean equal values.

use crate::{HANDLE_TAG, RuntimeValue};

const DOMAIN: u64 = HANDLE_TAG | 0x3E2B_9000_0000_0000;
const DOMAIN_MASK: u64 = 0xFFFF_F000_0000_0000;
const KIND_SHIFT: u32 = 40;
const PAYLOAD_BITS: u32 = 40;
const PAYLOAD: u64 = (1 << PAYLOAD_BITS) - 1;

const KIND_SMALL: u64 = 0;
const KIND_INT: u64 = 1;
const KIND_I64: u64 = 2;
const KIND_U64: u64 = 3;
/// Text of up to five bytes, first byte lowest, padded with zeros. Text that
/// contains a zero has no word, so equal texts are equal words.
const KIND_STR: u64 = 4;
const MAX_STR: usize = 5;
/// A double whose low 24 bits are zero: whole numbers up to 2^29, halves, and
/// so on. The payload is the rest of it.
const KIND_F64: u64 = 5;
const F64_ZEROS: u32 = 64 - PAYLOAD_BITS;

/// Kinds of [`KIND_SMALL`], in bits 32..40 above a 32-bit payload.
#[repr(u8)]
#[derive(Clone, Copy)]
enum Small {
    Null = 1,
    Bool,
    Char,
    I8,
    I16,
    I32,
    U8,
    U16,
    U32,
    F32,
}

/// The word of null, which is never a reference.
pub const NULL_WORD: u64 = DOMAIN | (Small::Null as u64) << 32;

/// Whether `word` is a value rather than a reference to one.
#[inline]
pub const fn is_immediate(word: u64) -> bool {
    word & DOMAIN_MASK == DOMAIN
}

const fn tagged(kind: u64, payload: u64) -> u64 {
    DOMAIN | kind << KIND_SHIFT | payload
}

const fn small(kind: Small, payload: u32) -> u64 {
    tagged(KIND_SMALL, (kind as u64) << 32 | payload as u64)
}

fn string(text: &[u8]) -> Option<u64> {
    if text.len() > MAX_STR || text.contains(&0) {
        return None;
    }
    let mut bytes = [0; 8];
    bytes[..text.len()].copy_from_slice(text);
    Some(tagged(KIND_STR, u64::from_le_bytes(bytes)))
}

/// The word for a string, if it is short enough to have one.
#[inline]
pub fn encode_str(text: &str) -> Option<u64> {
    string(text.as_bytes())
}

/// The word of a string of one ASCII character other than NUL.
#[inline]
pub fn ascii_string(byte: u8) -> u64 {
    debug_assert!(byte.is_ascii() && byte != 0);
    tagged(KIND_STR, u64::from(byte))
}

fn signed(kind: u64, n: i64) -> Option<u64> {
    let unused = 64 - PAYLOAD_BITS;
    (n << unused >> unused == n).then(|| tagged(kind, n as u64 & PAYLOAD))
}

/// The word for `value`, if it has one.
#[inline]
pub fn encode(value: &RuntimeValue) -> Option<u64> {
    if let RuntimeValue::String(text) = value {
        return string(text.as_bytes());
    }
    Some(match *value {
        RuntimeValue::Int(n) => return signed(KIND_INT, n),
        RuntimeValue::F64(x) if !x.is_nan() && x.to_bits().trailing_zeros() >= F64_ZEROS => {
            tagged(KIND_F64, x.to_bits() >> F64_ZEROS)
        }
        RuntimeValue::Null => small(Small::Null, 0),
        RuntimeValue::Bool(b) => small(Small::Bool, b as u32),
        RuntimeValue::Char(c) => small(Small::Char, c as u32),
        RuntimeValue::I64(n) => return signed(KIND_I64, n),
        RuntimeValue::U64(n) if n <= PAYLOAD => tagged(KIND_U64, n),
        RuntimeValue::I8(n) => small(Small::I8, n as u8 as u32),
        RuntimeValue::I16(n) => small(Small::I16, n as u16 as u32),
        RuntimeValue::I32(n) => small(Small::I32, n as u32),
        RuntimeValue::U8(n) => small(Small::U8, n as u32),
        RuntimeValue::U16(n) => small(Small::U16, n as u32),
        RuntimeValue::U32(n) => small(Small::U32, n),
        RuntimeValue::F32(x) if !x.is_nan() => small(Small::F32, x.to_bits()),
        _ => return None,
    })
}

/// A number whose word says what it is.
#[derive(Clone, Copy)]
pub(crate) enum Number {
    Int(i64),
    Float(f64),
}

/// The number in an immediate, if it is one of the common kinds.
#[inline]
pub(crate) fn number(word: u64) -> Option<Number> {
    if !is_immediate(word) {
        return None;
    }
    let payload = word & PAYLOAD;
    let unused = 64 - PAYLOAD_BITS;
    match word >> KIND_SHIFT & 15 {
        KIND_INT | KIND_I64 => Some(Number::Int((payload as i64) << unused >> unused)),
        KIND_F64 => Some(Number::Float(f64::from_bits(payload << F64_ZEROS))),
        _ => None,
    }
}

/// The value of an immediate. `None` for any other word, including a word of
/// this domain that [`encode`] never produces.
#[inline]
pub fn decode(word: u64) -> Option<RuntimeValue> {
    if !is_immediate(word) {
        return None;
    }
    let payload = word & PAYLOAD;
    let unused = 64 - PAYLOAD_BITS;
    let signed = (payload as i64) << unused >> unused;
    Some(match word >> KIND_SHIFT & 15 {
        KIND_INT => RuntimeValue::Int(signed),
        KIND_I64 => RuntimeValue::I64(signed),
        KIND_U64 => RuntimeValue::U64(payload),
        KIND_STR => {
            let len = MAX_STR - (payload.leading_zeros() as usize - 24) / 8;
            let text = &payload.to_le_bytes()[..len];
            RuntimeValue::String(std::str::from_utf8(text).ok()?.to_owned())
        }
        KIND_F64 => RuntimeValue::F64(f64::from_bits(payload << F64_ZEROS)),
        KIND_SMALL => {
            let low = payload as u32;
            const NULL: u64 = Small::Null as u64;
            const BOOL: u64 = Small::Bool as u64;
            const CHAR: u64 = Small::Char as u64;
            const I8: u64 = Small::I8 as u64;
            const I16: u64 = Small::I16 as u64;
            const I32: u64 = Small::I32 as u64;
            const U8: u64 = Small::U8 as u64;
            const U16: u64 = Small::U16 as u64;
            const U32: u64 = Small::U32 as u64;
            const F32: u64 = Small::F32 as u64;
            match payload >> 32 {
                NULL => RuntimeValue::Null,
                BOOL => RuntimeValue::Bool(low != 0),
                CHAR => RuntimeValue::Char(char::from_u32(low)?),
                I8 => RuntimeValue::I8(low as i8),
                I16 => RuntimeValue::I16(low as i16),
                I32 => RuntimeValue::I32(low as i32),
                U8 => RuntimeValue::U8(low as u8),
                U16 => RuntimeValue::U16(low as u16),
                U32 => RuntimeValue::U32(low),
                F32 => RuntimeValue::F32(f32::from_bits(low)),
                _ => return None,
            }
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use RuntimeValue as V;

    fn same(a: &V, b: &V) -> bool {
        match (a, b) {
            (V::F64(a), V::F64(b)) => a.to_bits() == b.to_bits(),
            (V::F32(a), V::F32(b)) => a.to_bits() == b.to_bits(),
            _ => format!("{a:?}") == format!("{b:?}"),
        }
    }

    #[test]
    fn every_encoded_value_decodes_to_itself() {
        let limit = 1i64 << 39;
        assert_eq!(encode(&V::Null), Some(NULL_WORD));
        let mut values = vec![V::Null, V::Bool(false), V::Bool(true), V::Char('\0')];
        values.extend(['a', '\u{D7FF}', '\u{10FFFF}'].map(V::Char));
        for n in [0, 1, -1, limit - 1, -limit, i64::from(i32::MIN), 1 << 38] {
            values.push(V::Int(n));
            values.push(V::I64(n));
            values.push(V::U64(n as u64 & PAYLOAD));
            values.push(V::I8(n as i8));
            values.push(V::I16(n as i16));
            values.push(V::I32(n as i32));
            values.push(V::U8(n as u8));
            values.push(V::U16(n as u16));
            values.push(V::U32(n as u32));
        }
        for x in [
            0.0f64,
            -0.0,
            1.0,
            -1.0,
            1.5,
            -3.25,
            4e9,
            536_870_911.0,
            1e300,
        ] {
            // Keep the bits that fit.
            values.push(V::F64(f64::from_bits(x.to_bits() >> 24 << 24)));
            values.push(V::F32(x as f32));
        }
        values.push(V::F64(f64::NEG_INFINITY));
        values.push(V::F32(f32::INFINITY));
        for text in ["", "a", "é", "abcde", "日本".split_at(3).0] {
            values.push(V::String(text.into()));
        }
        assert_eq!(encode(&V::String("a".into())), Some(ascii_string(b'a')));
        for value in values {
            let word = encode(&value).unwrap_or_else(|| panic!("{value:?} has no word"));
            assert!(is_immediate(word) && crate::is_handle_tagged(word));
            let back = decode(word).unwrap();
            assert!(same(&value, &back), "{value:?} became {back:?}");
        }
    }

    #[test]
    fn values_that_do_not_fit_are_refused() {
        let limit = 1i64 << 39;
        for value in [
            V::Int(limit),
            V::Int(-limit - 1),
            V::Int(i64::MIN),
            V::I64(i64::MAX),
            V::U64(1 << 40),
            V::F64(f64::NAN),
            V::F64(0.1),
            V::F64(536_870_913.0),
            V::F32(f32::NAN),
            V::String("sixsix".into()),
            V::String("a\0".into()),
        ] {
            assert!(encode(&value).is_none(), "{value:?}");
        }
    }

    #[test]
    fn words_of_other_domains_are_not_values() {
        for word in [
            0,
            1,
            u64::MAX,
            HANDLE_TAG | 1,
            HANDLE_TAG | 1 << 60,
            HANDLE_TAG | 2 << 60,
        ] {
            assert!(decode(word).is_none(), "{word:#x}");
        }
        assert!(decode(DOMAIN).is_none(), "no kind");
        assert!(decode(DOMAIN | 9 << KIND_SHIFT).is_none(), "unknown kind");
        assert!(decode(small(Small::Char, 0xD800)).is_none(), "surrogate");
        assert!(decode(tagged(KIND_STR, 0xFF)).is_none(), "not UTF-8");
    }

    #[test]
    fn notable_integers_are_not_values() {
        let near = |n: i64| [n - 1, n, n + 1];
        for n in near(i64::MAX - 1)
            .into_iter()
            .chain((62..63).flat_map(|bit| near(1 << bit)))
            .chain([
                0x7FF0_0000_0000_0000,
                0x7070_7070_7070_7070,
                0x7E2B_8FFF_FFFF_FFFF,
            ])
            .chain((1..=9).map(|digit| digit * 1_000_000_000_000_000_000))
        {
            assert!(!is_immediate(n as u64), "{n:#x}");
            assert!(n >> 60 != 7 || !crate::is_handle_tagged(n as u64), "{n:#x}");
        }
    }
}
