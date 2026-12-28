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

use crate::enum_value::EnumValue;
use crate::{HANDLE_TAG, RuntimeValue};

/// The bits of a word that tell a value from a reference, and what they are for
/// a value.
pub const TEST: (u64, u64) = (DOMAIN_MASK, DOMAIN);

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
/// `None`, or `Some`, `Ok` or `Err` of a small value, see [`variant`].
const KIND_VARIANT: u64 = 6;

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

/// What the word of a string of one ASCII character has besides the character.
pub const ONE_CHARACTER: u64 = tagged(KIND_STR, 0);

/// What is left of the word of a short string after a shift by this.
pub const SHORT_TEXT_SHIFT: u32 = KIND_SHIFT;
pub const SHORT_TEXT: u64 = ONE_CHARACTER >> SHORT_TEXT_SHIFT;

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
        RuntimeValue::Enum(ref value) if variant::are_values() => return value.word(),
        _ => return None,
    })
}

/// Words of the variants of `Option` and `Result`:
///
/// ```text
/// vv pppp n…n   variant, kind and 34 bits of what it carries
/// ```
///
/// Compiled code makes and takes them apart itself.
pub mod variant {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    pub const NONE: u64 = 0;
    pub const SOME: u64 = 1;
    pub const OK: u64 = 2;
    pub const ERR: u64 = 3;

    /// The variant and everything above it is `word >> VARIANT_SHIFT`.
    pub const VARIANT_SHIFT: u32 = 38;
    /// Also with the kind of the payload.
    pub const KIND_SHIFT: u32 = VALUE_BITS;
    pub const VALUE_BITS: u32 = 34;
    const VALUE: u64 = (1 << VALUE_BITS) - 1;
    /// A double has this many zeros at the end, which are left out.
    pub const F64_ZEROS: u32 = 64 - VALUE_BITS;

    pub mod kind {
        pub const NOTHING: u64 = 0;
        /// The address of a string literal, in variants that carry a value.
        pub const LITERAL: u64 = 0;
        pub const NULL: u64 = 1;
        /// These two differ in the last bit only.
        pub const INT: u64 = 2;
        pub const I64: u64 = 3;
        pub const BOOL: u64 = 4;
        pub const CHAR: u64 = 5;
        pub const I8: u64 = 6;
        pub const I16: u64 = 7;
        pub const I32: u64 = 8;
        pub const U8: u64 = 9;
        pub const U16: u64 = 10;
        pub const U32: u64 = 11;
        pub const U64: u64 = 12;
        pub const F32: u64 = 13;
        pub const F64: u64 = 14;
        /// Up to four bytes, as in a string word.
        pub const STR: u64 = 15;
    }

    /// The word of `variant` that carries `value`, 34 bits of the kind `kind`.
    pub const fn word(variant: u64, kind: u64, value: u64) -> u64 {
        tagged(
            KIND_VARIANT,
            variant << (VARIANT_SHIFT) | kind << KIND_SHIFT | value & VALUE,
        )
    }

    /// The word of `variant` that carries the string literal at `address`.
    ///
    /// # Safety
    /// `address` must be as [`crate::words::literal`] requires.
    pub(crate) unsafe fn of_literal(variant: u64, address: u64) -> Option<u64> {
        let fits = variant != NONE && address != 0 && address <= VALUE;
        fits.then(|| word(variant, kind::LITERAL, address))
    }

    /// The name of the enum and of the variant.
    pub(crate) const NAMES: [(&std::ffi::CStr, &std::ffi::CStr); 4] = [
        (c"Option", c"None"),
        (c"Option", c"Some"),
        (c"Result", c"Ok"),
        (c"Result", c"Err"),
    ];

    /// The variant called `name`, whatever the enum is.
    pub fn named(name: &str) -> Option<u64> {
        let position = NAMES
            .iter()
            .position(|(_, variant)| variant.to_bytes() == name.as_bytes());
        position.map(|index| index as u64)
    }

    static ARE_VALUES: AtomicBool = AtomicBool::new(false);

    /// Whether values made here may be words. A program that changes the
    /// payload of an enum value in place needs a place for it.
    pub(crate) fn are_values() -> bool {
        ARE_VALUES.load(Ordering::Relaxed)
    }

    /// Called at the start of a program that never changes an enum value.
    #[unsafe(no_mangle)]
    pub extern "C" fn aot_enum_values_are_words() {
        ARE_VALUES.store(true, Ordering::Relaxed);
    }

    /// The word of this variant with this payload, if there is one.
    pub(crate) fn encode(variant: u64, payload: Option<&RuntimeValue>) -> Option<u64> {
        let Some(payload) = payload else {
            return (variant == NONE).then(|| word(variant, kind::NOTHING, 0));
        };
        if variant == NONE {
            return None;
        }
        let unused = 64 - VALUE_BITS;
        let signed = |kind, n: i64| (n << unused >> unused == n).then_some((kind, n as u64));
        let (kind, value) = match *payload {
            RuntimeValue::Null => (kind::NULL, 0),
            RuntimeValue::Int(n) => signed(kind::INT, n)?,
            RuntimeValue::I64(n) => signed(kind::I64, n)?,
            RuntimeValue::Bool(b) => (kind::BOOL, b.into()),
            RuntimeValue::Char(c) => (kind::CHAR, u64::from(u32::from(c))),
            RuntimeValue::I8(n) => (kind::I8, n as u8 as u64),
            RuntimeValue::I16(n) => (kind::I16, n as u16 as u64),
            RuntimeValue::I32(n) => (kind::I32, n as u32 as u64),
            RuntimeValue::U8(n) => (kind::U8, n.into()),
            RuntimeValue::U16(n) => (kind::U16, n.into()),
            RuntimeValue::U32(n) => (kind::U32, n.into()),
            RuntimeValue::U64(n) if n <= VALUE => (kind::U64, n),
            RuntimeValue::F32(x) if !x.is_nan() => (kind::F32, x.to_bits().into()),
            RuntimeValue::F64(x) if !x.is_nan() && x.to_bits().trailing_zeros() >= F64_ZEROS => {
                (kind::F64, x.to_bits() >> F64_ZEROS)
            }
            RuntimeValue::String(ref text) if text.len() <= 4 && !text.contains('\0') => {
                let mut bytes = [0; 8];
                bytes[..text.len()].copy_from_slice(text.as_bytes());
                (kind::STR, u64::from_le_bytes(bytes))
            }
            _ => return None,
        };
        Some(word(variant, kind, value))
    }

    /// The variant and payload of a word.
    pub(crate) fn decode(word: u64) -> Option<(u64, Option<RuntimeValue>)> {
        if word >> super::KIND_SHIFT != tagged(KIND_VARIANT, 0) >> super::KIND_SHIFT {
            return None;
        }
        let value = word & VALUE;
        let unused = 64 - VALUE_BITS;
        let signed = (value as i64) << unused >> unused;
        let payload = match word >> KIND_SHIFT & 15 {
            kind::NOTHING if word >> VARIANT_SHIFT & 3 == NONE => None,
            // SAFETY: only `of_literal` and compiled code make such words, from
            // the address of a literal.
            kind::LITERAL if value != 0 => {
                let text = unsafe { crate::words::literal(value) };
                Some(RuntimeValue::String(text.to_owned()))
            }
            kind::LITERAL => return None,
            kind::NULL => Some(RuntimeValue::Null),
            kind::INT => Some(RuntimeValue::Int(signed)),
            kind::I64 => Some(RuntimeValue::I64(signed)),
            kind::BOOL => Some(RuntimeValue::Bool(value != 0)),
            kind::CHAR => Some(RuntimeValue::Char(char::from_u32(value as u32)?)),
            kind::I8 => Some(RuntimeValue::I8(value as i8)),
            kind::I16 => Some(RuntimeValue::I16(value as i16)),
            kind::I32 => Some(RuntimeValue::I32(value as i32)),
            kind::U8 => Some(RuntimeValue::U8(value as u8)),
            kind::U16 => Some(RuntimeValue::U16(value as u16)),
            kind::U32 => Some(RuntimeValue::U32(value as u32)),
            kind::U64 => Some(RuntimeValue::U64(value)),
            kind::F32 => Some(RuntimeValue::F32(f32::from_bits(value as u32))),
            kind::F64 => Some(RuntimeValue::F64(f64::from_bits(value << F64_ZEROS))),
            _ => {
                let bytes = (value as u32).to_le_bytes();
                let len = 4 - (value as u32).leading_zeros() as usize / 8;
                let text = std::str::from_utf8(&bytes[..len]).ok()?;
                Some(RuntimeValue::String(text.to_owned()))
            }
        };
        Some((word >> VARIANT_SHIFT & 3, payload))
    }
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
            let bytes = payload.to_le_bytes();
            let text = &bytes[..len];
            let text = if payload & NOT_ASCII == 0 {
                // SAFETY: every byte is ASCII.
                unsafe { std::str::from_utf8_unchecked(text) }
            } else {
                std::str::from_utf8(text).ok()?
            };
            RuntimeValue::String(text.to_owned())
        }
        KIND_F64 => RuntimeValue::F64(f64::from_bits(payload << F64_ZEROS)),
        KIND_VARIANT => RuntimeValue::Enum(std::sync::Arc::new(EnumValue::from_word(word)?)),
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

/// The text of `word` if it is a short string. `bytes` is where it goes.
#[inline]
pub fn text(word: u64, bytes: &mut [u8; 8]) -> Option<&str> {
    if word >> KIND_SHIFT != SHORT_TEXT {
        return None;
    }
    *bytes = (word & PAYLOAD).to_le_bytes();
    let len = bytes.iter().position(|&byte| byte == 0)?;
    if (word & PAYLOAD) & NOT_ASCII == 0 {
        // SAFETY: every byte is ASCII.
        return Some(unsafe { std::str::from_utf8_unchecked(&bytes[..len]) });
    }
    std::str::from_utf8(&bytes[..len]).ok()
}

/// Whether [`decode`] gives a string for `word`.
#[inline]
pub fn is_text(word: u64) -> bool {
    if word >> KIND_SHIFT != SHORT_TEXT {
        return false;
    }
    let payload = word & PAYLOAD;
    if payload & NOT_ASCII == 0 {
        return true;
    }
    let len = MAX_STR - (payload.leading_zeros() as usize - 24) / 8;
    std::str::from_utf8(&payload.to_le_bytes()[..len]).is_ok()
}

/// Whether `word` is a short string that [`encode`] would give back unchanged.
#[inline]
pub fn is_canonical_text(word: u64) -> bool {
    let mut bytes = [0; 8];
    text(word, &mut bytes).is_some_and(|text| string(text.as_bytes()) == Some(word))
}

const NOT_ASCII: u64 = 0x8080_8080_8080_8080;

/// How many characters the text of `word` has, if it is a short string.
#[inline]
pub fn text_length(word: u64) -> Option<usize> {
    if word >> KIND_SHIFT == SHORT_TEXT && word & PAYLOAD & NOT_ASCII == 0 {
        // One character for each byte that is not zero.
        let payload = word & PAYLOAD;
        return Some((8 - payload.leading_zeros() as usize / 8).min(MAX_STR));
    }
    Some(text(word, &mut [0; 8])?.chars().count())
}

/// The number that `word` is, for all types of integers. Text is common and
/// takes memory to [`decode`].
#[inline]
pub fn integer(word: u64) -> Option<i64> {
    if word >> KIND_SHIFT == SHORT_TEXT {
        return None;
    }
    integer_of(&decode(word)?)
}

/// The word of an integer of up to 64 bits.
#[inline]
pub fn integer_of(value: &RuntimeValue) -> Option<i64> {
    Some(match *value {
        RuntimeValue::U64(n) => n as i64,
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => n,
        RuntimeValue::I32(n) => n.into(),
        RuntimeValue::I16(n) => n.into(),
        RuntimeValue::I8(n) => n.into(),
        RuntimeValue::U32(n) => n.into(),
        RuntimeValue::U16(n) => n.into(),
        RuntimeValue::U8(n) => n.into(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use RuntimeValue as V;

    #[test]
    fn short_text_and_integers_need_no_value() {
        for s in ["", "a", "é", "abcde", "日x"] {
            let word = encode_str(s).unwrap();
            assert_eq!(text(word, &mut [0; 8]), Some(s));
            assert_eq!(integer(word), None);
        }
        for (value, expected) in [
            (V::Int(-5), Some(-5)),
            (V::U8(200), Some(200)),
            (V::I8(-1), Some(-1)),
            (V::U64(7), Some(7)),
            (V::Bool(true), None),
            (V::F64(2.0), None),
            (V::Null, None),
        ] {
            let word = encode(&value).unwrap();
            assert_eq!(integer(word), expected);
            assert_eq!(text(word, &mut [0; 8]), None);
        }
    }

    #[test]
    fn short_text_is_known_without_a_value() {
        let mut words: Vec<u64> = ["", "a", "é", "abcde", "日x"]
            .iter()
            .map(|s| encode_str(s).unwrap())
            .collect();
        words.extend([0xFF, 0xC3, 0x61_00_62, 0xE6_97].map(|p| tagged(KIND_STR, p)));
        words.extend([0, 7, NULL_WORD, encode(&V::Int(3)).unwrap()]);
        for word in words {
            let decoded = decode(word);
            assert_eq!(
                is_text(word),
                matches!(decoded, Some(V::String(_))),
                "{word:x}"
            );
            let again = decoded.as_ref().and_then(encode);
            assert_eq!(
                is_canonical_text(word),
                is_text(word) && again == Some(word),
                "{word:x}"
            );
        }
    }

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
    fn small_variants_decode_to_themselves() {
        let limit = 1i64 << 33;
        let values = [
            V::Null,
            V::Int(limit - 1),
            V::Int(-limit),
            V::I64(-1),
            V::Bool(true),
            V::Char('\u{10FFFF}'),
            V::I8(-128),
            V::I16(-1),
            V::I32(i32::MIN),
            V::U8(255),
            V::U16(u16::MAX),
            V::U32(u32::MAX),
            V::U64(VARIANT_VALUE),
            V::F32(-0.5),
            V::F64(-1.5),
            V::F64(0.0),
            V::String(String::new()),
            V::String("four".into()),
        ];
        const VARIANT_VALUE: u64 = (1 << variant::VALUE_BITS) - 1;
        for value in &values {
            for name in [variant::SOME, variant::OK, variant::ERR] {
                let word = variant::encode(name, Some(value)).expect("a word");
                let (back, payload) = variant::decode(word).unwrap();
                assert!(is_immediate(word) && back == name, "{value:?}");
                assert!(same(&payload.unwrap(), value), "{value:?}");
                assert!(matches!(decode(word), Some(V::Enum(_))), "{value:?}");
            }
            assert!(variant::encode(variant::NONE, Some(value)).is_none());
        }
        let none = variant::encode(variant::NONE, None).unwrap();
        assert!(matches!(variant::decode(none), Some((variant::NONE, None))));
        assert!(variant::encode(variant::OK, None).is_none());
        for value in [
            V::Int(limit),
            V::I64(-limit - 1),
            V::U64(VARIANT_VALUE + 1),
            V::F64(0.1),
            V::F64(f64::NAN),
            V::String("fives".into()),
        ] {
            assert!(
                variant::encode(variant::SOME, Some(&value)).is_none(),
                "{value:?}"
            );
        }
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
