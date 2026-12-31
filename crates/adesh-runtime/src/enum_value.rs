//! Values of the enums of a program: a variant and what it carries.
//!
//! They live in the handle table and in containers like any other value, so
//! ownership, printing and comparison need no special cases in compiled code.
//! For the program a value is the object `{tag, value, __enum}`.

use crate::immediate::{is_immediate, variant as words};
use crate::words::{literal, take};
use crate::{RuntimeValue, aot_store_value, ffi_guard, instance_slots, untyped_word, with_arg};
use std::ffi::{CStr, c_char};
use std::sync::Arc;

/// The address of a literal of the program, which is never freed.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Name(u64);

impl Name {
    /// # Safety
    /// `address` must satisfy [`literal`].
    pub(crate) unsafe fn new(address: u64) -> Self {
        Self(address)
    }

    pub(crate) fn address(self) -> u64 {
        self.0
    }

    pub(crate) fn text(self) -> &'static str {
        // SAFETY: guaranteed by the caller of `new`.
        unsafe { literal(self.0) }
    }
}

impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        // A program has one copy of each literal, unless it is linked from
        // several modules.
        if self.0 == other.0 {
            return true;
        }
        if self.0 == 0 || other.0 == 0 {
            return false;
        }
        // SAFETY: guaranteed by the caller of `new`; neither is null.
        let text = |name: &Self| unsafe { CStr::from_ptr(name.0 as *const c_char) };
        text(self) == text(other)
    }
}

#[derive(Debug, Clone)]
pub struct EnumValue {
    enum_name: Name,
    variant: Name,
    /// Several arguments of a constructor are an array.
    payload: Option<RuntimeValue>,
}

impl EnumValue {
    pub(crate) fn new(enum_name: Name, variant: Name, payload: Option<RuntimeValue>) -> Self {
        Self {
            enum_name,
            variant,
            payload,
        }
    }

    /// The value that is the word of a variant itself.
    pub(crate) fn from_word(word: u64) -> Option<Self> {
        let (index, payload) = words::decode(word)?;
        let (enum_name, variant) = words::NAMES[index as usize];
        // The names are static.
        let name = |text: &CStr| Name(text.as_ptr() as u64);
        Some(Self::new(name(enum_name), name(variant), payload))
    }

    /// The word that is this value, if it is small.
    pub(crate) fn word(&self) -> Option<u64> {
        words::encode(self.known_variant()?, self.payload.as_ref())
    }

    /// The number of the variant if this is an `Option` or `Result`.
    fn known_variant(&self) -> Option<u64> {
        let index = words::named(self.variant.text())?;
        let (enum_name, _) = words::NAMES[index as usize];
        (self.enum_name.text().as_bytes() == enum_name.to_bytes()).then_some(index)
    }

    pub fn enum_name(&self) -> &str {
        self.enum_name.text()
    }

    /// Whether a pattern for `variant` accepts this value. The payload is
    /// `needed` by a pattern that looks at it.
    fn is_variant(&self, variant: Name, needed: bool) -> bool {
        self.variant == variant && (!needed || self.payload.is_some())
    }

    /// `value.name`; null if there is no such field.
    pub fn field(&self, name: &str) -> RuntimeValue {
        match name {
            "tag" | "__tag" => RuntimeValue::String(self.variant.text().to_string()),
            "__enum" => RuntimeValue::String(self.enum_name.text().to_string()),
            "value" => self.payload.clone().unwrap_or(RuntimeValue::Null),
            _ => RuntimeValue::Null,
        }
    }

    /// The object that this value is for the program.
    pub fn to_object(&self) -> RuntimeValue {
        let names: &[&str] = match self.payload {
            Some(_) => &["tag", "value", "__enum"],
            None => &["tag", "__enum"],
        };
        let fields = names
            .iter()
            .map(|name| (name.to_string(), self.field(name)));
        RuntimeValue::Object(fields.collect::<std::collections::BTreeMap<_, _>>().into())
    }

    pub(crate) fn equals(
        &self,
        other: &Self,
        same: impl Fn(&RuntimeValue, &RuntimeValue) -> bool,
    ) -> bool {
        self.enum_name == other.enum_name
            && self.variant == other.variant
            && match (&self.payload, &other.payload) {
                (Some(a), Some(b)) => same(a, b),
                (None, None) => true,
                _ => false,
            }
    }

    pub(crate) fn payload(&self) -> Option<&RuntimeValue> {
        self.payload.as_ref()
    }

    pub(crate) fn payload_mut(this: &mut Arc<Self>) -> Option<&mut RuntimeValue> {
        Arc::make_mut(this).payload.as_mut()
    }

    pub(crate) fn set_payload(this: &mut Arc<Self>, value: RuntimeValue) -> Option<RuntimeValue> {
        Arc::make_mut(this).payload.replace(value)
    }

    pub(crate) fn payload_size(&self) -> usize {
        8 + self.payload.as_ref().map_or(0, RuntimeValue::size_of_value)
    }
}

impl std::fmt::Display for EnumValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{{tag: \"{}\"", self.variant.text())?;
        match &self.payload {
            Some(RuntimeValue::String(text)) => write!(f, ", value: \"{text}\"")?,
            Some(value) => write!(f, ", value: {}", value.as_string())?,
            None => {}
        }
        write!(f, ", __enum: \"{}\"}}", self.enum_name.text())
    }
}

/// A value of the variant `variant` with the payload `word`, or without one if
/// `kind` is [`NO_PAYLOAD`].
///
/// # Safety
/// The names must be string data of the program that is never freed, and `word`
/// must be what `kind` says.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_make_enum(
    enum_name: u64,
    variant: u64,
    word: u64,
    payload_kind: u64,
) -> u64 {
    ffi_guard(|| {
        // SAFETY: guaranteed by the caller.
        let (enum_name, variant, payload) = unsafe {
            let payload = match payload_kind {
                NO_PAYLOAD => None,
                kind => Some(take(word, kind)),
            };
            (Name::new(enum_name), Name::new(variant), payload)
        };
        let value = EnumValue::new(enum_name, variant, payload);
        if payload_kind == crate::words::kind::LITERAL
            && words::are_values()
            && let Some(index) = value.known_variant()
            // SAFETY: a word of this kind is the address of a literal.
            && let Some(word) = unsafe { words::of_literal(index, word) }
        {
            return word;
        }
        if words::are_values()
            && let Some(word) = value.word()
        {
            return word;
        }
        let payload = value.payload;
        instance_slots::create_variant(enum_name, variant, payload).unwrap_or_else(|payload| {
            let value = EnumValue::new(enum_name, variant, payload);
            aot_store_value(RuntimeValue::Enum(Arc::new(value)))
        })
    })
}

/// The kind of the word of a variant without payload.
pub const NO_PAYLOAD: u64 = u64::MAX;

fn object_variant(fields: &crate::SharedMap) -> Option<&str> {
    match (fields.get("__enum"), fields.get("tag")) {
        (Some(RuntimeValue::String(_)), Some(RuntimeValue::String(tag))) => Some(tag),
        _ => None,
    }
}

/// Whether `value` is the variant called `variant`, as 0 or 1. Anything that is
/// no enum value is not. With `needs_payload`, it must also carry something.
///
/// # Safety
/// `variant` must be string data of the program.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_enum_is(value: u64, variant: u64, needs_payload: u64) -> u64 {
    // SAFETY: guaranteed by the caller.
    let variant = unsafe { Name::new(variant) };
    let needed = needs_payload != 0;
    if is_immediate(value) {
        let is = |(index, payload): (u64, Option<RuntimeValue>)| {
            words::NAMES[index as usize].1.to_bytes() == variant.text().as_bytes()
                && (!needed || payload.is_some())
        };
        return u64::from(words::decode(value).is_some_and(is));
    }
    if let Some(is) = instance_slots::is_variant(value, variant, needed) {
        return u64::from(is);
    }
    let check = |value: &RuntimeValue| match value {
        RuntimeValue::Enum(value) => value.is_variant(variant, needed),
        RuntimeValue::Object(fields) => {
            object_variant(fields) == Some(variant.text())
                && (!needed || fields.contains_key("value"))
        }
        _ => false,
    };
    ffi_guard(|| u64::from(with_arg(value, check)))
}

/// What the enum value carries, as the word of a value without static type
/// that the caller owns.
#[unsafe(no_mangle)]
pub extern "C" fn aot_enum_load(value: u64) -> u64 {
    if let Some((_, payload)) = words::decode(value) {
        return ffi_guard(|| untyped_word(payload.unwrap_or(RuntimeValue::Null)));
    }
    if let Some(payload) = instance_slots::payload(value) {
        return ffi_guard(|| untyped_word(payload));
    }
    ffi_guard(|| {
        untyped_word(with_arg(value, |value| match value {
            RuntimeValue::Enum(value) => value.field("value"),
            RuntimeValue::Object(fields) => {
                fields.get("value").cloned().unwrap_or(RuntimeValue::Null)
            }
            _ => RuntimeValue::Null,
        }))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_abi::{aot_release_handle, aot_value_eq};
    use crate::words::kind;

    fn make(variant: &'static std::ffi::CStr, word: u64, kind: u64) -> u64 {
        // SAFETY: literals are static, and the callers pass matching kinds.
        unsafe {
            aot_make_enum(
                c"Shape".as_ptr() as u64,
                variant.as_ptr() as u64,
                word,
                kind,
            )
        }
    }

    fn is(value: u64, variant: &'static std::ffi::CStr, needs_payload: u64) -> u64 {
        // SAFETY: as above.
        unsafe { aot_enum_is(value, variant.as_ptr() as u64, needs_payload) }
    }

    #[test]
    fn a_value_has_one_variant_and_keeps_its_payload() {
        let side = make(c"Side", 7, kind::INT);
        let empty = make(c"Empty", 0, NO_PAYLOAD);
        assert_eq!((is(side, c"Side", 1), is(side, c"Empty", 0)), (1, 0));
        assert_eq!((is(empty, c"Empty", 0), is(empty, c"Empty", 1)), (1, 0));
        assert_eq!(aot_enum_load(side), 7);
        assert_eq!(aot_value_eq(side, make(c"Side", 7, kind::INT)), 1);
        assert_eq!(aot_value_eq(side, make(c"Side", 8, kind::INT)), 0);
        assert_eq!(aot_value_eq(side, empty), 0);
        assert_eq!(
            crate::aot_get_value(side).unwrap().as_string(),
            r#"{tag: "Side", value: 7, __enum: "Shape"}"#
        );
        aot_release_handle(side);
        assert_eq!(is(side, c"Side", 0), 0);
    }

    #[test]
    fn a_word_that_is_no_enum_value_matches_no_variant() {
        for word in [
            0,
            5,
            0x1000,
            u64::MAX,
            aot_store_value(RuntimeValue::Int(3)),
        ] {
            assert_eq!(is(word, c"Side", 0), 0);
            let _ = aot_enum_load(word);
        }
    }
}
