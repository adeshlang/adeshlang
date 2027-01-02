//! Container operations for compiled code that knows the static type of its
//! operands.
//!
//! Such an operand is passed as a machine word and its [`kind`], instead of as
//! a handle made for the call. Element and field places are named by a path
//! from the variable that holds them, so a write reaches the element where it
//! is rather than through a copy of every container around it.

use crate::instance_slots::Inside;
use crate::typed_array;
use crate::{
    ERR_INDEX_OUT_OF_BOUNDS, ERR_NOT_INDEX_ASSIGNABLE, InstanceRef, MethodResult, RuntimeValue,
    aot_store_value, fail_invalid_index, ffi_guard, immediate, is_handle_tagged, method_in_place,
    read_position, stored_value, unpack_aot_arg, with_arg, with_value, with_value_mut, write_index,
};
use std::ffi::c_char;
use std::sync::atomic::{AtomicU64, Ordering};

/// What the word of an operand holds.
pub mod kind {
    /// Any value word. The caller keeps what it owns.
    pub const BORROWED: u64 = 0;
    /// A handle the caller owns and gives up.
    pub const OWNED: u64 = 1;
    /// The address of a NUL-terminated UTF-8 literal in the program image.
    pub const LITERAL: u64 = 2;
    pub const INT: u64 = 3;
    pub const I64: u64 = 4;
    pub const I32: u64 = 5;
    pub const I16: u64 = 6;
    pub const I8: u64 = 7;
    pub const U64: u64 = 8;
    pub const U32: u64 = 9;
    pub const U16: u64 = 10;
    pub const U8: u64 = 11;
    /// The bits of a double.
    pub const F64: u64 = 12;
    /// The bits of a single.
    pub const F32: u64 = 13;
    pub const BOOL: u64 = 14;
    pub const CHAR: u64 = 15;
    /// As [`F64`], for the elements of a new array that is declared to have
    /// doubles. Without a declaration, their width depends on the numbers.
    pub const DECLARED_F64: u64 = 16;
    pub const I128: u64 = 17;
    pub const U128: u64 = 18;
}

/// One step of a path: a word and what it is.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Step {
    pub word: u64,
    /// [`kind::INT`] for an element, [`kind::LITERAL`] for a field name.
    pub kind: u64,
}

/// The text of a literal.
///
/// # Safety
/// `address` must be null or the address of a NUL-terminated string that lives
/// as long as the program, as every string the compiler emits does.
pub(crate) unsafe fn literal(address: u64) -> &'static str {
    if address == 0 {
        return "";
    }
    // SAFETY: guaranteed by the caller. The compiler has its strings as `str`.
    unsafe {
        let bytes = std::ffi::CStr::from_ptr(address as *const c_char).to_bytes();
        std::str::from_utf8_unchecked(bytes)
    }
}

/// # Safety
/// A word of kind [`kind::LITERAL`] must satisfy [`literal`].
pub(crate) unsafe fn take(word: u64, kind: u64) -> RuntimeValue {
    match kind {
        // SAFETY: guaranteed by the caller.
        kind::LITERAL => RuntimeValue::String(unsafe { literal(word) }.to_owned()),
        kind::OWNED => take_owned(word),
        kind::INT => RuntimeValue::Int(word as i64),
        kind::I64 => RuntimeValue::I64(word as i64),
        kind::I32 => RuntimeValue::I32(word as i32),
        kind::I16 => RuntimeValue::I16(word as i16),
        kind::I8 => RuntimeValue::I8(word as i8),
        kind::U64 => RuntimeValue::U64(word),
        kind::U32 => RuntimeValue::U32(word as u32),
        kind::U16 => RuntimeValue::U16(word as u16),
        kind::U8 => RuntimeValue::U8(word as u8),
        kind::F64 | kind::DECLARED_F64 => RuntimeValue::F64(f64::from_bits(word)),
        kind::F32 => RuntimeValue::F32(f32::from_bits(word as u32)),
        kind::BOOL => RuntimeValue::Bool(word != 0),
        kind::CHAR => RuntimeValue::Char(char::from_u32(word as u32).unwrap_or('\0')),
        // Null has a word of its own, so this is a number without static type.
        _ if word == 0 => RuntimeValue::Int(0),
        _ => stored_value(word),
    }
}

/// The value of a handle whose owner gives it up. The last owner moves it out.
pub(crate) fn take_owned(handle: u64) -> RuntimeValue {
    if handle == 0 {
        return RuntimeValue::Int(0);
    }
    if immediate::is_immediate(handle)
        && let Some(value) = immediate::decode(handle)
    {
        return value;
    }
    if let Some(value) = crate::take_if_last_owner(handle) {
        return value;
    }
    if let Some(instance) = crate::object_lifetime::adopt(handle) {
        return RuntimeValue::Instance(instance);
    }
    let value = unpack_aot_arg(handle);
    crate::native_abi::aot_release_handle(handle);
    value
}

/// Where a path leads.
enum Place<'a, 'p> {
    /// The element or field that the path names.
    Found(&'a mut RuntimeValue),
    /// An instance on the way or at the end, and the rest of the path. It is
    /// another entry of the table.
    Instance(InstanceRef, &'p [Step]),
}

/// Follow `path` from `value` to the element or field it names.
///
/// # Safety
/// Every step of kind [`kind::LITERAL`] must satisfy [`literal`], and one of
/// kind [`kind::BORROWED`] must be the position of its text in `keys`.
unsafe fn place<'a, 'p>(
    mut value: &'a mut RuntimeValue,
    path: &'p [Step],
    keys: &[String],
) -> Result<Place<'a, 'p>, &'static str> {
    for (at, step) in path.iter().enumerate() {
        value = match value {
            RuntimeValue::Instance(instance) => {
                return Ok(Place::Instance(instance.clone(), &path[at..]));
            }
            RuntimeValue::Array(items) if step.kind == kind::INT => {
                let index = RuntimeValue::Int(step.word as i64);
                let position = read_position(&index, items.len())?;
                items.get_mut(position).ok_or(ERR_INDEX_OUT_OF_BOUNDS)?
            }
            RuntimeValue::Object(fields) => {
                let number;
                let name = if step.kind == kind::LITERAL {
                    // SAFETY: guaranteed by the caller.
                    unsafe { literal(step.word) }
                } else if step.kind == kind::BORROWED {
                    &keys[step.word as usize]
                } else {
                    number = (step.word as i64).to_string();
                    &number
                };
                fields.get_mut(name).ok_or(ERR_NOT_INDEX_ASSIGNABLE)?
            }
            _ => return Err(ERR_NOT_INDEX_ASSIGNABLE),
        };
    }
    Ok(match value {
        RuntimeValue::Instance(instance) => Place::Instance(instance.clone(), &[]),
        value => Place::Found(value),
    })
}

/// `path` with the values of the keys that are variables. This has to happen
/// before the table is locked.
#[cold]
fn look_up_keys(path: &[Step], keys: &mut Vec<String>) -> Vec<Step> {
    let known = path.iter().map(|step| {
        if step.kind != kind::BORROWED {
            return *step;
        }
        // SAFETY: a borrowed word is no literal.
        match unsafe { take(step.word, step.kind) } {
            RuntimeValue::Int(index) | RuntimeValue::I64(index) => Step {
                word: index as u64,
                kind: kind::INT,
            },
            key => {
                keys.push(key.key_text());
                Step {
                    word: keys.len() as u64 - 1,
                    kind: kind::BORROWED,
                }
            }
        }
    });
    known.collect()
}

/// Run `change` on what `path` names from the variable `root`. `None` if there
/// is no such variable.
///
/// # Safety
/// As for [`place`].
unsafe fn with_place<R>(
    root: u64,
    path: &[Step],
    change: impl FnOnce(&mut RuntimeValue) -> R,
) -> Option<Result<R, &'static str>> {
    enum Next<'p, R> {
        Done(R),
        Go(InstanceRef, &'p [Step]),
    }
    let mut change = Some(change);
    if path.is_empty() {
        let done = with_root(root, |value| {
            if matches!(value, RuntimeValue::Instance(_)) {
                return None;
            }
            change.take().map(|change| change(value))
        })?;
        if let Some(result) = done {
            return Some(Ok(result));
        }
    }
    let mut keys = Vec::new();
    let known;
    let mut path = path;
    if path.iter().any(|step| step.kind == kind::BORROWED) {
        known = look_up_keys(path, &mut keys);
        path = &known;
    }
    let mut root = root;
    // Keeps the entry behind `root` alive; dropped without a lock.
    let mut _instance = None;
    loop {
        let mut follow = |root: &mut RuntimeValue, path| {
            // SAFETY: guaranteed by the caller.
            Ok(match unsafe { place(root, path, &keys) }? {
                Place::Found(value) => {
                    let change = change.take().ok_or(ERR_NOT_INDEX_ASSIGNABLE)?;
                    Next::Done(change(value))
                }
                Place::Instance(instance, rest) => Next::Go(instance, rest),
            })
        };
        // SAFETY: as above.
        let next = match unsafe { in_slot(root, path, |value, rest| follow(value, rest)) } {
            Some(Inside::Done(next)) => next,
            Some(Inside::Instance(instance)) => Ok(Next::Go(instance, &path[1..])),
            None => with_root(root, |root| follow(root, path))?,
        };
        match next {
            Ok(Next::Done(result)) => return Some(Ok(result)),
            Ok(Next::Go(instance, rest)) => {
                (root, path) = (instance.handle(), rest);
                _instance = Some(instance);
            }
            Err(message) => return Some(Err(message)),
        }
    }
}

/// Run `f` on the field that the first step of `path` names, and the rest of
/// the path, if `root` is an instance in a slot, where it can then stay.
///
/// # Safety
/// As for [`place`].
unsafe fn in_slot<'p, R>(
    root: u64,
    path: &'p [Step],
    f: impl FnOnce(&mut RuntimeValue, &'p [Step]) -> R,
) -> Option<Inside<R>> {
    let (first, rest) = path.split_first()?;
    if first.kind != kind::LITERAL || !crate::instance_slots::may_be_in_slot(root) {
        return None;
    }
    // SAFETY: guaranteed by the caller.
    let name = unsafe { literal(first.word) };
    crate::instance_slots::with_field(root, name, |value| f(value, rest))
}

/// Run `change` on the value a variable holds, in the handle table or shared.
fn with_root<R>(root: u64, change: impl FnOnce(&mut RuntimeValue) -> R) -> Option<R> {
    if is_handle_tagged(root) {
        with_value_mut(root, change)
    } else {
        crate::arc_with_value_mut(root, change)
    }
}

/// # Safety
/// `path` must be null or point to `len` readable steps.
unsafe fn steps<'a>(path: *const Step, len: u64) -> &'a [Step] {
    if path.is_null() || len == 0 {
        return &[];
    }
    // SAFETY: guaranteed by the caller.
    unsafe { std::slice::from_raw_parts(path, len as usize) }
}

/// `root.path[index] = word`. Returns 0, or [`crate::INDEX_ERROR_WORD`] with
/// the exception pending.
///
/// # Safety
/// `path` must point to `len` steps; literals must satisfy the compiler's
/// contract for string data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_place_store(
    root: u64,
    path: *const Step,
    len: u64,
    index: i64,
    word: u64,
    kind: u64,
) -> u64 {
    ffi_guard(|| {
        // SAFETY: guaranteed by the caller.
        let (path, value) = unsafe { (steps(path, len), take(word, kind)) };
        // Dropped after the lock if it is not stored.
        let mut value = Some(value);
        let store = |container: &mut RuntimeValue| {
            write_index(container, &RuntimeValue::Int(index), &mut value)
        };
        // SAFETY: as above.
        match unsafe { with_place(root, path, store) } {
            // The replaced element is dropped here, after the lock.
            Some(Ok(Ok(_replaced))) => 0,
            Some(Ok(Err(message))) => fail_invalid_index(&message),
            Some(Err(message)) => fail_invalid_index(message),
            None => fail_invalid_index(ERR_NOT_INDEX_ASSIGNABLE),
        }
    })
}

/// `root.path[key] = word`, where `kinds` is the kind of the key and, eight bits
/// higher, that of the word. As [`aot_place_store`] otherwise.
///
/// # Safety
/// As for [`aot_place_store`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_place_store_key(
    root: u64,
    path: *const Step,
    len: u64,
    key: u64,
    word: u64,
    kinds: u64,
) -> u64 {
    ffi_guard(|| {
        let key_kind = kinds & 0xff;
        // SAFETY: guaranteed by the caller.
        let (path, name, value) = unsafe {
            let name = (key_kind == kind::LITERAL).then(|| literal(key));
            (steps(path, len), name, take(word, kinds >> 8))
        };
        let mut value = Some(value);
        let mut key = match name {
            Some(_) => None,
            // SAFETY: not a literal.
            None => Some(unsafe { take(key, key_kind) }),
        };
        let store = |container: &mut RuntimeValue| match (container, name) {
            (RuntimeValue::Object(fields), Some(name)) => {
                Ok(fields.insert(name, value.take().unwrap_or(RuntimeValue::Null)))
            }
            (container, _) => {
                let text = || RuntimeValue::String(name.unwrap_or_default().to_owned());
                write_index(container, key.get_or_insert_with(text), &mut value)
            }
        };
        // SAFETY: as above.
        match unsafe { with_place(root, path, store) } {
            // The replaced element is dropped here, after the lock.
            Some(Ok(Ok(_replaced))) => 0,
            Some(Ok(Err(message))) => fail_invalid_index(&message),
            Some(Err(message)) => fail_invalid_index(message),
            None => fail_invalid_index(ERR_NOT_INDEX_ASSIGNABLE),
        }
    })
}

/// How a loaded value is returned.
pub mod form {
    /// Integers, booleans and characters as their word, the rest as a handle.
    pub const WORD: u64 = 0;
    pub const F64_BITS: u64 = 1;
    pub const F32_BITS: u64 = 2;
    pub const HANDLE: u64 = 3;
    /// [`WORD`] for a place without a static type: integers that look like a
    /// handle are boxed.
    pub const UNTYPED: u64 = 4;
    /// The word of an integer. Anything else, which untyped code may have put
    /// where the program declares integers, raises an error.
    pub const INT: u64 = 5;
    /// Zero or one, for a place that holds booleans.
    pub const BOOL: u64 = 6;
}

/// The operations of [`aot_words_arith`].
pub mod arith {
    pub const ADD: u64 = 0;
    pub const SUB: u64 = 1;
    pub const MUL: u64 = 2;
    pub const DIV: u64 = 3;
    pub const MOD: u64 = 4;
    pub const AND: u64 = 5;
    pub const OR: u64 = 6;
    pub const XOR: u64 = 7;
    pub const SHL: u64 = 8;
    pub const SHR: u64 = 9;
    /// All bits of the left operand flipped.
    pub const NOT: u64 = 10;

    /// The last argument: the operation and the kinds of the operands.
    pub const fn encode(op: u64, left_kind: u64, right_kind: u64) -> u64 {
        op | left_kind << 8 | right_kind << 16
    }
}

/// What [`read_place`] came to.
enum Read<'p> {
    Value(RuntimeValue),
    /// An instance on the way, and the rest of the path.
    Instance(InstanceRef, &'p [Step]),
}

/// The value at the end of `path`, which has at least one step.
///
/// # Safety
/// Every step of kind [`kind::LITERAL`] must satisfy [`literal`].
unsafe fn read_place<'p>(root: &RuntimeValue, path: &'p [Step]) -> Result<Read<'p>, &'static str> {
    let last = path.len().checked_sub(1).ok_or(ERR_INDEX_OUT_OF_BOUNDS)?;
    let missing = RuntimeValue::Null;
    let mut value = root;
    for (at, step) in path.iter().enumerate() {
        if let RuntimeValue::Instance(instance) = value {
            return Ok(Read::Instance(instance.clone(), &path[at..]));
        }
        if at == last {
            break;
        }
        value = match value {
            RuntimeValue::Array(items) | RuntimeValue::Tuple(items) if step.kind == kind::INT => {
                let index = RuntimeValue::Int(step.word as i64);
                &items[read_position(&index, items.len())?]
            }
            RuntimeValue::Object(fields) if step.kind == kind::LITERAL => {
                // SAFETY: guaranteed by the caller.
                fields
                    .get(unsafe { literal(step.word) })
                    .unwrap_or(&missing)
            }
            RuntimeValue::Object(fields) => fields
                .get(&(step.word as i64).to_string())
                .unwrap_or(&missing),
            _ => return Err(crate::ERR_NOT_INDEXABLE),
        };
    }
    crate::read_index(value, &RuntimeValue::Int(path[last].word as i64)).map(Read::Value)
}

/// Read the element that the last step of `path` names, without copying the
/// containers on the way.
///
/// # Safety
/// As for [`aot_place_store`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_place_load(root: u64, path: *const Step, len: u64, form: u64) -> u64 {
    // SAFETY: guaranteed by the caller.
    match unsafe { steps(path, len) } {
        [step] if step.kind == kind::INT => aot_index_load(root, step.word as i64, form),
        // SAFETY: guaranteed by the caller.
        path => unsafe { load_place(root, path, form) },
    }
}

/// [`aot_place_load`] in general.
///
/// # Safety
/// As for [`aot_place_store`].
unsafe fn load_place(root: u64, mut path: &[Step], form: u64) -> u64 {
    ffi_guard(|| {
        let mut root = root;
        // Keeps the entry behind `root` alive.
        let mut _instance = None;
        let element = loop {
            // SAFETY: as above.
            let inside = unsafe { in_slot(root, path, |value, rest| read_place(value, rest)) };
            let read = match inside {
                Some(Inside::Done(read)) => read,
                Some(Inside::Instance(instance)) => Ok(Read::Instance(instance, &path[1..])),
                // SAFETY: as above.
                None => with_arg(root, |root| unsafe { read_place(root, path) }),
            };
            match read {
                Ok(Read::Value(element)) => break Ok(element),
                Ok(Read::Instance(instance, rest)) => {
                    (root, path) = (instance.handle(), rest);
                    _instance = Some(instance);
                }
                Err(message) => break Err(message),
            }
        };
        match element {
            Ok(element) => loaded(element, form),
            Err(message) => fail_invalid_index(message),
        }
    })
}

/// `container[key]` for a key that is no integer word. An owned key moves into
/// the call.
///
/// # Safety
/// A key of kind [`kind::LITERAL`] must satisfy the compiler's contract for
/// string data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_key_load(container: u64, key: u64, kind: u64, form: u64) -> u64 {
    ffi_guard(|| {
        let mut bytes = [0; 8];
        let name = match kind {
            // SAFETY: guaranteed by the caller.
            kind::LITERAL => Some(unsafe { literal(key) }),
            kind::BORROWED | kind::OWNED => immediate::text(key, &mut bytes),
            _ => None,
        };
        let known = match (name, kind) {
            (Some(name), _) => {
                let found = crate::with_named_element(container, name, |element| {
                    loaded_word(element, form).ok_or_else(|| element.clone())
                });
                match found {
                    // A short text needs no release.
                    Some(Ok(word)) => return word,
                    Some(Err(element)) => Some(element),
                    None => None,
                }
            }
            (None, kind::BORROWED | kind::OWNED) => crate::keyed_element(container, key),
            _ => None,
        };
        if let Some(element) = known {
            if kind == kind::OWNED {
                crate::native_abi::aot_release_handle(key);
            }
            return loaded(element, form);
        }
        // SAFETY: guaranteed by the caller.
        let key = unsafe { take(key, kind) };
        if let RuntimeValue::Int(index) = key {
            return aot_index_load(container, index, form);
        }
        match crate::element_at(container, &key) {
            Ok(element) => loaded(element, form),
            Err(message) => fail_invalid_index(message),
        }
    })
}

/// `root[index]` of any container; [`aot_place_load`] with one step.
#[unsafe(no_mangle)]
pub extern "C" fn aot_index_load(root: u64, index: i64, form: u64) -> u64 {
    match crate::quick_element(root, index) {
        Some(crate::QuickElement::Word(word))
            if matches!(form, form::WORD | form::HANDLE | form::UNTYPED) =>
        {
            return word;
        }
        Some(crate::QuickElement::Value(element)) => return loaded(element, form),
        _ => {}
    }
    // Out-of-range reads and unsupported element types use the general path.
    let typed = crate::if_typed(root, |array| {
        let position = read_position(&RuntimeValue::Int(index), array.len()).ok()?;
        array.get(position)
    });
    if let Some(Some(element)) = typed {
        return loaded(element, form);
    }
    let step = Step {
        word: index as u64,
        kind: kind::INT,
    };
    // SAFETY: the step has no text.
    unsafe { load_place(root, &[step], form) }
}

/// What [`loaded`] gives for a number, a boolean, a character, null or a short
/// text, if that needs no table entry and raises no error.
#[inline]
fn loaded_word(element: &RuntimeValue, form: u64) -> Option<u64> {
    if matches!(element, RuntimeValue::Enum(_)) {
        return None;
    }
    match form {
        form::WORD => match *element {
            RuntimeValue::Float(f) | RuntimeValue::F64(f) => Some(f.to_bits()),
            RuntimeValue::F32(f) => Some(u64::from(f.to_bits())),
            _ => crate::scalar_word(element).or_else(|| immediate::encode(element)),
        },
        form::HANDLE => immediate::encode(element),
        form::UNTYPED => match element {
            RuntimeValue::Bool(_)
            | RuntimeValue::Char(_)
            | RuntimeValue::Float(_)
            | RuntimeValue::F64(_)
            | RuntimeValue::F32(_) => immediate::encode(element),
            _ if crate::has_no_untyped_word(element) => immediate::encode(element),
            _ => crate::scalar_word(element).or_else(|| immediate::encode(element)),
        },
        form::INT => crate::scalar_word(element).filter(|_| whole_number(element).is_some()),
        _ => element.as_f64().map(|value| {
            if form == form::F32_BITS {
                u64::from((value as f32).to_bits())
            } else {
                value.to_bits()
            }
        }),
    }
}

fn loaded(element: RuntimeValue, form: u64) -> u64 {
    match form {
        form::WORD => crate::runtime_value_to_raw_or_handle(element),
        form::HANDLE => aot_store_value(element),
        form::UNTYPED => crate::untyped_word(element),
        form::INT => integer(&element),
        _ => match element.as_f64() {
            Some(value) if form == form::F32_BITS => u64::from((value as f32).to_bits()),
            Some(value) => value.to_bits(),
            None => fail_invalid_index(crate::ERR_ELEMENT_NOT_NUMERIC),
        },
    }
}

/// `root[index]` of an array that is declared to hold integers.
#[unsafe(no_mangle)]
pub extern "C" fn aot_get_index_int(root: u64, index: i64) -> u64 {
    aot_index_load(root, index, form::INT)
}

fn integer(element: &RuntimeValue) -> u64 {
    match integer_word(element) {
        Ok(word) => word,
        Err(message) => fail_invalid_index(&message),
    }
}

/// The word of an element that is declared as an integer, or a message.
pub fn integer_word(element: &RuntimeValue) -> Result<u64, String> {
    match crate::scalar_word(element) {
        Some(word) if whole_number(element).is_some() => Ok(word),
        // A whole float, or an integer of 128 bits that may fit.
        _ => to_declared(element, kind::I64),
    }
}

/// `root[index] = word`; [`aot_place_store`] with an empty path.
///
/// # Safety
/// As for [`aot_place_store`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_index_store(root: u64, index: i64, word: u64, kind: u64) -> u64 {
    // SAFETY: an empty path needs no steps.
    unsafe { aot_place_store(root, std::ptr::null(), 0, index, word, kind) }
}

/// `root.path.push(word)`, whose result the program does not use.
///
/// # Safety
/// As for [`aot_place_store`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_place_push(
    root: u64,
    path: *const Step,
    len: u64,
    word: u64,
    kind: u64,
) -> u64 {
    ffi_guard(|| {
        // SAFETY: guaranteed by the caller.
        let (path, value) = unsafe { (steps(path, len), take(word, kind)) };
        // Dropped after the lock.
        let mut dropped = Vec::new();
        let push = |container: &mut RuntimeValue| match container {
            RuntimeValue::Array(items) => {
                items.push(value);
                None
            }
            other if other.as_f64().is_some() || crate::scalar_word(other).is_some() => {
                dropped.push(value);
                Some(MethodResult::Fail("'push' is not a method of this value"))
            }
            other => {
                let values = vec![value];
                let result = method_in_place(other, "push", &values, &mut dropped);
                dropped.extend(values);
                result
            }
        };
        // SAFETY: as above.
        match unsafe { with_place(root, path, push) } {
            Some(Ok(Some(MethodResult::Fail(message)))) => fail_invalid_index(message),
            Some(Err(message)) => fail_invalid_index(message),
            None if len != 0 => fail_invalid_index(ERR_NOT_INDEX_ASSIGNABLE),
            Some(Ok(_)) | None => 0,
        }
    })
}

/// `root.push(word)`; [`aot_place_push`] with an empty path.
///
/// # Safety
/// As for [`aot_place_store`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_array_push(root: u64, word: u64, kind: u64) -> u64 {
    if crate::is_adesh_runtime_handle(root) && !crate::instance_slots::may_be_in_slot(root) {
        // SAFETY: guaranteed by the caller.
        let value = unsafe { take(word, kind) };
        let Err(value) = push_to_array(root, value) else {
            return 0;
        };
        // The word's owner has given it up, so the value goes on by a new one.
        let word = aot_store_value(value);
        // SAFETY: an empty path needs no steps, and the word is owned.
        return unsafe { aot_place_push(root, std::ptr::null(), 0, word, kind::OWNED) };
    }
    // SAFETY: an empty path needs no steps.
    unsafe { aot_place_push(root, std::ptr::null(), 0, word, kind) }
}

/// `root.pop()` of an array, in the form that [`aot_index_load`] gives.
#[unsafe(no_mangle)]
pub extern "C" fn aot_array_pop(root: u64, form: u64) -> u64 {
    if let Some(Some(last)) = crate::if_typed(root, typed_array::TypedArray::pop) {
        return loaded(last, form);
    }
    ffi_guard(|| {
        let last = with_value_mut(root, |value| match value {
            RuntimeValue::Array(items) => Some(items.pop()),
            _ => None,
        });
        match last.flatten() {
            Some(Some(last)) => loaded(last, form),
            Some(None) => fail_invalid_index(crate::ERR_POP_FROM_EMPTY),
            None => fail_invalid_index("'pop' is not a method of this value"),
        }
    })
}

/// Append `value` if `root` is an array of any values, else give it back.
fn push_to_array(root: u64, value: RuntimeValue) -> Result<(), RuntimeValue> {
    match crate::lock_shard(root).get_mut(&root) {
        Some(RuntimeValue::Array(items)) => {
            items.push(value);
            Ok(())
        }
        _ => Err(value),
    }
}

/// A new array, if all elements are numbers of one type. Most arrays are used
/// by compiled code next, so it gets typed storage at once.
fn store_numbers(elements: &[Step]) -> Option<u64> {
    let kind = elements.first()?.kind;
    if !typed_array::is_number_kind(kind)
        || elements.iter().any(|element| element.kind != kind)
        || !typed_array::is_single_threaded()
    {
        return None;
    }
    let words = elements.iter().map(|element| match kind {
        kind::BOOL => u64::from(element.word != 0),
        _ => element.word,
    });
    Some(crate::store_typed(|handle| {
        typed_array::TypedArray::from_words(handle, words, kind)
    }))
}

/// An array literal of `len` typed operands. Owned operands move into it.
///
/// # Safety
/// `elements` must point to `len` operands, and literals must satisfy the
/// compiler's contract for string data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_make_array_of(elements: *const Step, len: u64) -> u64 {
    ffi_guard(|| {
        // SAFETY: guaranteed by the caller.
        let elements = unsafe { steps(elements, len) };
        if let Some(array) = store_numbers(elements) {
            return array;
        }
        let mut items: Vec<RuntimeValue> = elements
            .iter()
            // SAFETY: as above.
            .map(|element| unsafe { take(element.word, element.kind) })
            .collect();
        crate::unify_float_array_elements(&mut items);
        aot_store_value(RuntimeValue::Array(items.into()))
    })
}

/// State of a native for-in loop over split. A zero separator means the
/// receiver was dynamic and the ordinary method produced the iterable.
#[repr(C)]
#[derive(Default)]
pub struct SplitCursor {
    separator: u64,
    count: u64,
    next: u64,
    offset: u64,
}

/// Take one snapshot, so reassignment inside the loop cannot change later
/// fields. An object with a callable field named split still uses dispatch.
///
/// # Safety
/// `cursor` must point to four writable, aligned words in the loop frame.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_split_source(
    target: u64,
    separator: u64,
    cursor: *mut SplitCursor,
) -> u64 {
    // SAFETY: the caller reserves the entire cursor until loop exit.
    unsafe { cursor.write(SplitCursor::default()) };
    ffi_guard(|| {
        let sep = separator as u8;
        if sep != 0
            && sep.is_ascii()
            && let Some(Some(text)) = with_value(target, |v| match v {
                RuntimeValue::String(s) => Some(s.clone()),
                _ => None,
            })
        {
            let count = text.as_bytes().iter().filter(|&&b| b == sep).count() + 1;
            // SAFETY: as above. No references into the input survive the call.
            unsafe {
                cursor.write(SplitCursor {
                    separator,
                    count: count as u64,
                    next: 0,
                    offset: 0,
                })
            };
            return aot_store_value(RuntimeValue::String(text));
        }
        let pattern = aot_store_value(RuntimeValue::String(char::from(sep).to_string()));
        let result = crate::call_named_method::<false>(target, "split", &[pattern], true);
        crate::native_abi::aot_release_handle(pattern);
        result
    })
}

/// # Safety
/// `cursor` is the loop's live, initialized split cursor.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_split_count(items: u64, cursor: *const SplitCursor) -> i64 {
    // SAFETY: the caller retains the loop frame.
    let state = unsafe { &*cursor };
    if state.separator == 0 {
        crate::aot_length(items)
    } else {
        state.count as i64
    }
}

/// # Safety
/// `cursor` is the loop's live, exclusively accessible split cursor.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_split_item(items: u64, index: i64, cursor: *mut SplitCursor) -> u64 {
    // SAFETY: only the loop reads or writes its own frame.
    let state = unsafe { &mut *cursor };
    if state.separator == 0 {
        return aot_index_load(items, index, form::UNTYPED);
    }
    ffi_guard(|| {
        let mut read = |text: &str| {
            let index = if index < 0 {
                (state.count as i64).checked_add(index)?
            } else {
                index
            };
            let position = u64::try_from(index).ok()?;
            if position >= state.count {
                return None;
            }
            // jump can seek backwards. Sequential loops scan every byte once.
            let (start, skip) = if position >= state.next {
                (state.offset as usize, position - state.next)
            } else {
                (0, position)
            };
            let tail = text.get(start..)?;
            let field = tail
                .split(char::from(state.separator as u8))
                .nth(skip as usize)?;
            state.offset =
                (field.as_ptr() as usize - text.as_ptr() as usize + field.len() + 1) as u64;
            state.next = position + 1;
            // Pack short fields before leaving the borrow. Only longer
            // strings and strings containing NUL need owned storage.
            Some(immediate::encode_str(field).ok_or_else(|| field.to_owned()))
        };
        let part = if let Some(text) = immediate::text(items, &mut [0; 8]) {
            read(text)
        } else {
            with_value(items, |value| match value {
                RuntimeValue::String(text) => read(text),
                _ => None,
            })
            .flatten()
        };
        // Allocate the result handle only after releasing the source shard.
        match part {
            Some(Ok(word)) => word,
            Some(Err(part)) => loaded(RuntimeValue::String(part), form::UNTYPED),
            None => fail_invalid_index(ERR_INDEX_OUT_OF_BOUNDS),
        }
    })
}

/// Call a method of a runtime value by its name in the program image. The
/// arguments are handles, and stay with the caller.
///
/// # Safety
/// `name` must satisfy the compiler's contract for string data, and `args`
/// must point to `count` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_call_named(
    target: u64,
    name: u64,
    args: *const u64,
    count: u64,
    want_result: u64,
) -> u64 {
    // SAFETY: forward the compiler-provided literal and argument slice.
    unsafe { dispatch_named::<true>(target, name, args, count, want_result) }
}

/// Dispatch a sequence method whose name is not a network or URL operation.
///
/// # Safety
/// Same pointer requirements as [`aot_call_named`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_call_sequence(
    target: u64,
    name: u64,
    args: *const u64,
    count: u64,
    want_result: u64,
) -> u64 {
    // SAFETY: forward the compiler-provided literal and argument slice.
    unsafe { dispatch_named::<false>(target, name, args, count, want_result) }
}

unsafe fn dispatch_named<const FULL: bool>(
    target: u64,
    name: u64,
    args: *const u64,
    count: u64,
    want_result: u64,
) -> u64 {
    ffi_guard(|| {
        let args = if args.is_null() || count == 0 {
            &[]
        } else {
            // SAFETY: guaranteed by the caller.
            unsafe { std::slice::from_raw_parts(args, count as usize) }
        };
        // SAFETY: as above.
        crate::call_named_method::<FULL>(target, unsafe { literal(name) }, args, want_result != 0)
    })
}

/// `root.name = word`.
///
/// # Safety
/// `name` must satisfy the compiler's contract for string data, as must a
/// word of kind [`kind::LITERAL`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_field_store(root: u64, name: u64, word: u64, kind: u64) -> u64 {
    if crate::instance_slots::store_word(root, name, word, kind) {
        return root;
    }
    ffi_guard(|| {
        if kind <= kind::OWNED {
            let owned = kind == kind::OWNED;
            if let Some(name) = crate::field_name(name as *const c_char)
                && let Some(old) = crate::instance_slots::store_instance(root, name, word, owned)
            {
                drop(old);
                return root;
            }
            let written = crate::aot_set_field_str(root, name as *const c_char, word);
            if kind == kind::OWNED {
                crate::native_abi::aot_release_handle(word);
            }
            return written;
        }
        // SAFETY: guaranteed by the caller.
        let (name, value) = unsafe { (literal(name), take(word, kind)) };
        crate::write_field(root, name, value)
    })
}

/// `root.name` in the given [`form`].
///
/// # Safety
/// `name` must satisfy the compiler's contract for string data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_field_load(root: u64, name: u64, form: u64) -> u64 {
    if form != form::F64_BITS
        && form != form::F32_BITS
        && let Some(word) = crate::instance_slots::load_word(root, name, form)
    {
        return word;
    }
    if form == form::F64_BITS
        && let Some(bits) = crate::instance_slots::load_float(root, name)
    {
        return bits;
    }
    if form == form::UNTYPED {
        return crate::read_field(root, name as *const c_char, crate::untyped_word);
    }
    let word = crate::aot_get_field_str(root, name as *const c_char);
    match form {
        form::F64_BITS => crate::aot_unbox_f64_bits(word),
        form::F32_BITS => crate::aot_unbox_f32_bits(word),
        // SAFETY: a word of the runtime.
        form::BOOL => unsafe { crate::aot_unbox(word) },
        _ => word,
    }
}

/// [`aot_field_load`] for an access that compiled code tried itself. Writes
/// down in `cache` where to look the next time.
///
/// # Safety
/// As for [`aot_field_load`], and `cache` must be the memory of this access.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_field_load_at(
    root: u64,
    name: u64,
    form: u64,
    cache: *mut crate::instance_slots::FieldCache,
) -> u64 {
    // SAFETY: guaranteed by the caller.
    unsafe {
        crate::instance_slots::remember(root, name, cache);
        aot_field_load(root, name, form)
    }
}

/// [`aot_field_store`], like [`aot_field_load_at`].
///
/// # Safety
/// As for [`aot_field_store`] and [`aot_field_load_at`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_field_store_at(
    root: u64,
    name: u64,
    word: u64,
    kind: u64,
    cache: *mut crate::instance_slots::FieldCache,
) -> u64 {
    // SAFETY: guaranteed by the caller.
    unsafe {
        let root = aot_field_store(root, name, word, kind);
        crate::instance_slots::remember(root, name, cache);
        root
    }
}

/// Note that a constructor wrote the field `name` of `root` as number `number`
/// of `count`, which it expects at `start` and after it. If they are there, it
/// can write them all at once.
///
/// # Safety
/// `name` must be a literal of the program, and `cache` the memory of this
/// access.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_remember_run(
    root: u64,
    name: u64,
    number: u64,
    count: u64,
    start: u64,
    cache: *mut crate::instance_slots::RunCache,
) {
    // SAFETY: guaranteed by the caller.
    unsafe {
        crate::instance_slots::remember_run(
            root,
            name,
            number as u32,
            count as u32,
            start as u32,
            cache,
        );
    }
}

/// [`aot_call_named`] on a container inside another one, changed where it is.
/// Only for methods that run no code of the program: while the method runs,
/// the place is empty.
///
/// # Safety
/// As for [`aot_place_store`] and [`aot_call_named`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_place_call(
    root: u64,
    path: *const Step,
    len: u64,
    name: u64,
    args: *const u64,
    count: u64,
) -> u64 {
    ffi_guard(|| {
        // SAFETY: guaranteed by the caller.
        let path = unsafe { steps(path, len) };
        let take = |place: &mut RuntimeValue| std::mem::replace(place, RuntimeValue::Null);
        // SAFETY: as above.
        let taken = unsafe { with_place(root, path, take) };
        let target = match taken {
            Some(Ok(value)) => aot_store_value(value),
            Some(Err(message)) => return fail_invalid_index(message),
            None => aot_store_value(RuntimeValue::Null),
        };
        // SAFETY: guaranteed by the caller.
        let result = unsafe { aot_call_named(target, name, args, count, 1) };
        let changed = take_owned(target);
        // SAFETY: as above.
        unsafe { with_place(root, path, |place| *place = changed) };
        result
    })
}

/// The text of an operand, as a new handle.
///
/// # Safety
/// Literals must satisfy the compiler's contract for string data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_word_to_string(word: u64, kind: u64) -> u64 {
    ffi_guard(|| {
        let mut text = String::new();
        // SAFETY: guaranteed by the caller.
        unsafe { push_text(&mut text, word, kind) };
        aot_store_value(RuntimeValue::String(text))
    })
}

/// The word of the integer that `value` holds, where the program declares one of
/// `kind`. For [`kind::BOOL`] and [`kind::CHAR`] also that of a boolean or
/// character. Any other value stays as it is. For [`kind::BORROWED`], a place
/// without a static type, so does an integer that looks like a handle.
#[unsafe(no_mangle)]
pub extern "C" fn aot_word_of_kind(value: u64, kind: u64) -> u64 {
    // What is in a slot is no number.
    if !is_handle_tagged(value) || crate::instance_slots::exists(value) {
        return value;
    }
    ffi_guard(|| {
        let takes_word = with_arg(value, |held| match held {
            RuntimeValue::Bool(_) | RuntimeValue::Char(_) => {
                matches!(kind, self::kind::BOOL | self::kind::CHAR)
            }
            RuntimeValue::Int(_)
            | RuntimeValue::I64(_)
            | RuntimeValue::I32(_)
            | RuntimeValue::I16(_)
            | RuntimeValue::I8(_)
            | RuntimeValue::U64(_)
            | RuntimeValue::U32(_)
            | RuntimeValue::U16(_)
            | RuntimeValue::U8(_)
            | RuntimeValue::I128(_)
            | RuntimeValue::U128(_)
            | RuntimeValue::BigInt(_) => true,
            _ => false,
        });
        let is_untyped = kind == self::kind::BORROWED;
        if takes_word && !(is_untyped && with_arg(value, crate::has_no_untyped_word)) {
            // SAFETY: a live handle, whatever it holds.
            unsafe { crate::aot_unbox(value) }
        } else {
            value
        }
    })
}

/// The integer that `value` holds: a whole number, as in the interpreter.
fn whole_number(value: &RuntimeValue) -> Option<i128> {
    Some(match value {
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => i128::from(*n),
        RuntimeValue::I32(n) => i128::from(*n),
        RuntimeValue::I16(n) => i128::from(*n),
        RuntimeValue::I8(n) => i128::from(*n),
        RuntimeValue::U64(n) => i128::from(*n),
        RuntimeValue::U32(n) => i128::from(*n),
        RuntimeValue::U16(n) => i128::from(*n),
        RuntimeValue::U8(n) => i128::from(*n),
        RuntimeValue::I128(n) | RuntimeValue::BigInt(n) => *n,
        RuntimeValue::U128(n) => i128::try_from(*n).ok()?,
        RuntimeValue::WideBigInt(_) => return None,
        RuntimeValue::Float(_) | RuntimeValue::F64(_) | RuntimeValue::F32(_) => {
            let n = value.as_f64()?;
            // Beyond this, the cast below would saturate.
            if n.fract() != 0.0 || n.abs() > 2f64.powi(100) {
                return None;
            }
            n as i128
        }
        _ => return None,
    })
}

fn is_float_kind(kind: u64) -> bool {
    matches!(kind, kind::F64 | kind::F32)
}

fn integer_range(kind: u64) -> (&'static str, i128, i128) {
    match kind {
        kind::I32 => ("i32", i32::MIN.into(), i32::MAX.into()),
        kind::I16 => ("i16", i16::MIN.into(), i16::MAX.into()),
        kind::I8 => ("i8", i8::MIN.into(), i8::MAX.into()),
        kind::U64 => ("u64", 0, u64::MAX.into()),
        kind::U32 => ("u32", 0, u32::MAX.into()),
        kind::U16 => ("u16", 0, u16::MAX.into()),
        kind::U8 => ("u8", 0, u8::MAX.into()),
        kind::I128 => ("i128", i128::MIN, i128::MAX),
        kind::U128 => ("u128", 0, i128::MAX),
        _ => ("i64", i64::MIN.into(), i64::MAX.into()),
    }
}

/// The word that a place declared as `kind` holds for `value`, or a message.
pub fn to_declared(value: &RuntimeValue, kind: u64) -> Result<u64, String> {
    if is_float_kind(kind) {
        let number = value
            .as_f64()
            .or_else(|| whole_number(value).map(|n| n as f64))
            .ok_or_else(|| format!("expected a number, got {}", value.type_name()))?;
        return Ok(if kind == kind::F32 {
            (number as f32).to_bits().into()
        } else {
            number.to_bits()
        });
    }
    let (name, low, high) = integer_range(kind);
    let Some(number) = whole_number(value) else {
        return Err(match value.as_f64() {
            Some(number) => format!("{name} requires an integer, got {number}"),
            None => format!("{name} requires an integer, got {}", value.type_name()),
        });
    };
    if !(low..=high).contains(&number) {
        return Err(format!("Value {number} out of range for {name}"));
    }
    // Two's complement, sign-extended for the signed types.
    Ok(number as u64)
}

/// The word of a value without a static type, for a place that the program
/// declares to hold a number of `kind`. Raises an error, by returning
/// [`crate::INDEX_ERROR_WORD`], if it holds anything else. A nonzero `owned`
/// gives up the handle either way.
#[unsafe(no_mangle)]
pub extern "C" fn aot_declared_word(value: u64, kind: u64, owned: u64) -> u64 {
    ffi_guard(|| {
        let converted = if is_handle_tagged(value) {
            let converted = with_arg(value, |held| to_declared(held, kind));
            if owned != 0 {
                crate::native_abi::aot_release_handle(value);
            }
            converted
        } else if kind == kind::U64 {
            // The word of an untyped integer does not say whether it was one
            // of the `u64` values above `i64::MAX`.
            Ok(value)
        } else {
            to_declared(&RuntimeValue::Int(value as i64), kind)
        };
        converted.unwrap_or_else(|message| fail_invalid_index(&message))
    })
}

/// Store a value without a static type in the cell of a shared variable. The
/// word 0 is the number: null has a handle.
#[unsafe(no_mangle)]
pub extern "C" fn aot_cell_store(cell: u64, value: u64) {
    ffi_guard(|| {
        let mut value = Some(match value {
            0 => RuntimeValue::Int(0),
            _ => crate::stored_value(value),
        });
        let store = |held: &mut RuntimeValue| match (held, value.take()) {
            (RuntimeValue::Array(items), Some(value)) if !items.is_empty() => {
                Some(std::mem::replace(&mut items[0], value))
            }
            (_, value) => value,
        };
        // The previous value is dropped here, after the lock.
        drop(with_value_mut(cell, store));
    })
}

/// Give the field `name` of a new struct the type it is declared with. Raises
/// an error as [`aot_declared_word`] does, and then releases the struct.
///
/// # Safety
/// `name` must satisfy [`literal`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_declare_field(object: u64, name: u64, kind: u64) -> u64 {
    ffi_guard(|| {
        // SAFETY: guaranteed by the caller.
        let name = unsafe { literal(name) };
        let converted = with_value(object, |held| match held {
            RuntimeValue::Object(fields) => fields.get(name).map(|v| to_declared(v, kind)),
            _ => None,
        });
        match converted.flatten() {
            Some(Ok(word)) => {
                // SAFETY: a word of a number.
                crate::write_field(object, name, unsafe { take(word, kind) });
                0
            }
            Some(Err(message)) => {
                crate::native_abi::aot_release_handle(object);
                fail_invalid_index(&message)
            }
            None => 0,
        }
    })
}

/// Diagnostic shared by the runtime and JIT bridges.
pub fn narrow_type_error(kind: u64) -> String {
    let (name, _, _) = integer_range(kind);
    format!("expected {name}, found another type")
}

/// What a class field declared as the narrow integer `kind` holds for `value`.
/// Reject type mismatches before replacing the old field value.
pub fn narrow_field_value(value: &RuntimeValue, kind: u64) -> Result<Option<u64>, String> {
    if matches!(kind, kind::I128 | kind::U128) {
        let name = if kind == kind::U128 { "u128" } else { "i128" };
        return match value {
            RuntimeValue::U128(n) => {
                if kind == kind::I128 && i128::try_from(*n).is_err() {
                    Err(format!("Value {n} out of range for i128"))
                } else {
                    Ok(None)
                }
            }
            RuntimeValue::U64(_)
            | RuntimeValue::U32(_)
            | RuntimeValue::U16(_)
            | RuntimeValue::U8(_) => Ok(None),
            RuntimeValue::Int(_)
            | RuntimeValue::I64(_)
            | RuntimeValue::I32(_)
            | RuntimeValue::I16(_)
            | RuntimeValue::I8(_)
            | RuntimeValue::I128(_)
            | RuntimeValue::BigInt(_) => {
                let n = whole_number(value).expect("integer variant");
                if kind == kind::U128 && n < 0 {
                    Err(format!("Value {n} out of range for u128"))
                } else {
                    Ok(None)
                }
            }
            RuntimeValue::Float(_) | RuntimeValue::F64(_) | RuntimeValue::F32(_) => {
                let Some(n) = whole_number(value) else {
                    return Err(match value.as_f64() {
                        Some(number) => format!("{name} requires an integer, got {number}"),
                        None => narrow_type_error(kind),
                    });
                };
                if kind == kind::U128 && n < 0 {
                    Err(format!("Value {n} out of range for u128"))
                } else {
                    Ok(None)
                }
            }
            _ => Err(narrow_type_error(kind)),
        };
    }
    match value {
        RuntimeValue::U128(n) => {
            let (name, _, _) = integer_range(kind);
            match i128::try_from(*n) {
                Ok(n) => to_declared(&RuntimeValue::I128(n), kind).map(Some),
                Err(_) => Err(format!("Value {n} out of range for {name}")),
            }
        }
        RuntimeValue::Int(_)
        | RuntimeValue::I64(_)
        | RuntimeValue::I32(_)
        | RuntimeValue::I16(_)
        | RuntimeValue::I8(_)
        | RuntimeValue::U64(_)
        | RuntimeValue::U32(_)
        | RuntimeValue::U16(_)
        | RuntimeValue::U8(_)
        | RuntimeValue::I128(_)
        | RuntimeValue::BigInt(_)
        | RuntimeValue::Float(_)
        | RuntimeValue::F64(_)
        | RuntimeValue::F32(_) => to_declared(value, kind).map(Some),
        _ => Err(narrow_type_error(kind)),
    }
}

/// The table that compiled code gives [`aot_store_narrow_field`]: a line with
/// a class and a line with its [`kind`] for each class, an empty line, and the
/// name of the field.
pub fn narrow_field_table<'a>(
    field: &str,
    owners: impl IntoIterator<Item = (&'a str, u64)>,
) -> String {
    let mut table = String::new();
    for (class, number) in owners {
        table.push_str(&format!("{class}\n{number}\n"));
    }
    table.push('\n');
    table.push_str(field);
    table
}

/// The classes with their kinds and the name of the field in such a table.
pub fn read_narrow_field_table(table: &str) -> (&str, &str) {
    match table.find("\n\n") {
        Some(end) => (&table[..=end], &table[end + 2..]),
        None => ("", table.trim_start_matches('\n')),
    }
}

/// The kind that `class` declares in the classes of a table.
pub fn narrow_kind_of(classes: &str, class: &str) -> Option<u64> {
    let mut lines = classes.lines();
    while let (Some(name), Some(number)) = (lines.next(), lines.next()) {
        if name == class {
            return number.parse().ok();
        }
    }
    None
}

fn narrow_kind_in(object: u64, classes: &str) -> Option<u64> {
    if let Some(class) = crate::instance_slots::class_of(object) {
        return narrow_kind_of(classes, class);
    }
    let of_object = |held: &RuntimeValue| match held {
        RuntimeValue::Object(fields) => match fields.get(crate::CLASS_TAG_KEY) {
            Some(RuntimeValue::String(class)) => narrow_kind_of(classes, class),
            _ => None,
        },
        _ => None,
    };
    crate::peek_value(object, of_object)
        .unwrap_or_else(|| crate::arc_get_runtime_value(object).and_then(|v| of_object(&v)))
}

/// Store `word` of `kind` in a field of `object` that some classes declare as a
/// narrow integer. If the class of `object` is one of them and `word` is a
/// number that does not fit, raises an error as [`aot_declared_word`] does and
/// leaves the field as it was. A whole float is stored as an integer.
///
/// # Safety
/// `table` must be a literal made by [`narrow_field_table`]. Literals in `word`
/// must satisfy the compiler's contract for string data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_store_narrow_field(
    object: u64,
    table: u64,
    word: u64,
    kind: u64,
) -> u64 {
    ffi_guard(|| {
        // SAFETY: guaranteed by the caller.
        let (classes, field) = read_narrow_field_table(unsafe { literal(table) });
        let name = field.as_ptr() as u64;
        let Some(number) = narrow_kind_in(object, classes) else {
            // SAFETY: `name` is the end of the literal `table`.
            return unsafe { aot_field_store(object, name, word, kind) };
        };
        let checked = match kind {
            kind::BORROWED | kind::OWNED if is_handle_tagged(word) => {
                crate::peek_value(word, |held| narrow_field_value(held, number))
                    .unwrap_or_else(|| Err(narrow_type_error(number)))
            }
            kind::BORROWED | kind::OWNED => narrow_field_value(&stored_value(word), number),
            kind::LITERAL | kind::BOOL | kind::CHAR => Err(narrow_type_error(number)),
            // SAFETY: a word of a number.
            _ => narrow_field_value(&unsafe { take(word, kind) }, number),
        };
        match checked {
            // SAFETY: `name` is the end of the literal `table`.
            Ok(None) => unsafe { aot_field_store(object, name, word, kind) },
            Ok(Some(integer)) => {
                if kind == kind::OWNED {
                    crate::native_abi::aot_release_handle(word);
                }
                // SAFETY: `name` is the end of the literal `table`.
                unsafe {
                    aot_field_store(
                        object,
                        name,
                        integer,
                        if number == kind::U64 {
                            kind::U64
                        } else {
                            kind::INT
                        },
                    )
                }
            }
            Err(message) => {
                if kind == kind::OWNED {
                    crate::native_abi::aot_release_handle(word);
                }
                fail_invalid_index(&format!("Type error for field '{field}': {message}"))
            }
        }
    })
}

/// Release `old` unless a conversion returned it unchanged.
#[unsafe(no_mangle)]
pub extern "C" fn aot_release_replaced(old: u64, new: u64) {
    if old != new {
        crate::native_abi::aot_release_handle(old);
    }
}

/// A string for a literal, without the checks an unknown word needs.
///
/// # Safety
/// `text` must satisfy the compiler's contract for string data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_make_string_literal(text: u64) -> u64 {
    // SAFETY: guaranteed by the caller.
    aot_store_value(unsafe { take(text, kind::LITERAL) })
}

/// `left == right`. Operands of kind [`kind::OWNED`] are released.
///
/// # Safety
/// Literals must satisfy the compiler's contract for string data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_words_equal(
    left: u64,
    left_kind: u64,
    right: u64,
    right_kind: u64,
) -> i64 {
    ffi_guard(|| {
        let equals_literal = |text: u64, other: u64| {
            // SAFETY: guaranteed by the caller.
            let text = unsafe { literal(text) };
            if let Some(word) = immediate::encode_str(text)
                && immediate::is_immediate(other)
            {
                return word == other;
            }
            with_arg(other, |v| matches!(v, RuntimeValue::String(s) if s == text))
        };
        let is_handle = |kind| kind <= kind::OWNED;
        let equal = if right_kind == kind::LITERAL && is_handle(left_kind) {
            equals_literal(right, left)
        } else if left_kind == kind::LITERAL && is_handle(right_kind) {
            equals_literal(left, right)
        } else if [(left, left_kind), (right, right_kind)]
            .iter()
            .all(|&(word, kind)| is_handle(kind) && is_handle_tagged(word))
        {
            // Instances are compared by identity.
            crate::native_abi::aot_value_eq(left, right) != 0
        } else {
            // SAFETY: guaranteed by the caller.
            let (left, right) = unsafe { (take(left, left_kind), take(right, right_kind)) };
            return i64::from(crate::native_abi::values_equal(&left, &right));
        };
        for (word, kind) in [(left, left_kind), (right, right_kind)] {
            if kind == kind::OWNED {
                crate::native_abi::aot_release_handle(word);
            }
        }
        i64::from(equal)
    })
}

/// The order of two numbers or two strings, as [`aot_value_compare`] gives it.
/// Operands of kind [`kind::OWNED`] are released.
///
/// [`aot_value_compare`]: crate::native_abi::aot_value_compare
///
/// # Safety
/// Literals must satisfy the compiler's contract for string data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_words_compare(
    left: u64,
    left_kind: u64,
    right: u64,
    right_kind: u64,
) -> i64 {
    ffi_guard(|| {
        // An immediate has no owners.
        let plain = |word, kind| match kind {
            kind::BORROWED | kind::OWNED => match immediate::number(word)? {
                immediate::Number::Int(n) => Some(n),
                immediate::Number::Float(_) => None,
            },
            kind::INT => Some(word as i64),
            _ => None,
        };
        if let (Some(a), Some(b)) = (plain(left, left_kind), plain(right, right_kind)) {
            return a.cmp(&b) as i64;
        }
        // SAFETY: guaranteed by the caller.
        let (left, right) = unsafe { (take(left, left_kind), take(right, right_kind)) };
        crate::native_abi::order_values(&left, &right)
    })
}

/// `left op right` as the word of a value without static type, which the caller
/// owns. Operands of kind [`kind::OWNED`] are released, also when this raises an
/// exception. `how` is what [`arith::encode`] gives.
///
/// # Safety
/// Literals must satisfy the compiler's contract for string data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_words_arith(left: u64, right: u64, how: u64) -> u64 {
    let (op, left_kind, right_kind) = (how & 0xff, how >> 8 & 0xff, how >> 16 & 0xff);
    // Neither of these has owners.
    let number = |word, kind| match kind {
        kind::INT | kind::I64 => Some(immediate::Number::Int(word as i64)),
        kind::F64 => Some(immediate::Number::Float(f64::from_bits(word))),
        kind::BORROWED | kind::OWNED => crate::native_abi::plain_number(word),
        _ => None,
    };
    if let (Some(a), Some(b)) = (number(left, left_kind), number(right, right_kind)) {
        use immediate::Number::{Float, Int};
        let as_float = |number| match number {
            Int(n) => n as f64,
            Float(n) => n,
        };
        let result = match (a, b) {
            // Rare, or an error.
            (Int(_), Int(_)) => None,
            _ if op > arith::MOD => None,
            (a, b) => {
                let (a, b) = (as_float(a), as_float(b));
                Some(match op {
                    arith::ADD => a + b,
                    arith::SUB => a - b,
                    arith::MUL => a * b,
                    arith::DIV => a / b,
                    _ => a % b,
                })
            }
        };
        if let Some(result) = result {
            return aot_store_value(RuntimeValue::F64(result));
        }
    }
    ffi_guard(|| {
        // SAFETY: guaranteed by the caller.
        let (left, right) = unsafe { (take(left, left_kind), take(right, right_kind)) };
        crate::native_abi::arithmetic(op, &left, &right)
            .map_or(crate::INDEX_ERROR_WORD, crate::untyped_word)
    })
}

/// Append `number` in decimal.
fn push_digits(out: &mut String, mut number: u64) {
    // The largest number has 20 digits.
    let mut digits = [0u8; 20];
    let mut start = digits.len();
    loop {
        start -= 1;
        digits[start] = b'0' + (number % 10) as u8;
        number /= 10;
        if number == 0 {
            break;
        }
    }
    // SAFETY: only ASCII digits were written.
    out.push_str(unsafe { std::str::from_utf8_unchecked(&digits[start..]) });
}

/// Append the text of an operand to `out`. Releases an owned operand.
///
/// # Safety
/// A literal must satisfy [`literal`].
unsafe fn push_text(out: &mut String, word: u64, kind: u64) {
    match kind {
        // SAFETY: guaranteed by the caller.
        kind::LITERAL => out.push_str(unsafe { literal(word) }),
        kind::BORROWED | kind::OWNED => {
            let is_string = with_value(word, |value| match value {
                RuntimeValue::String(text) => {
                    out.push_str(text);
                    true
                }
                _ => false,
            });
            if word == 0 {
                out.push('0');
            } else if is_string != Some(true) {
                out.push_str(&crate::native_abi::value_as_string(word));
            }
            if kind == kind::OWNED {
                crate::native_abi::aot_release_handle(word);
            }
        }
        kind::INT | kind::I64 => {
            let number = word as i64;
            if number < 0 {
                out.push('-');
            }
            push_digits(out, number.unsigned_abs());
        }
        kind::U64 => push_digits(out, word),
        // SAFETY: not a literal, and a number needs no table entry.
        _ => out.push_str(&unsafe { take(word, kind) }.as_string()),
    }
}

/// `left + right` on strings, as a new handle.
///
/// # Safety
/// Literals must satisfy the compiler's contract for string data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_words_concat(
    left: u64,
    left_kind: u64,
    right: u64,
    right_kind: u64,
) -> u64 {
    ffi_guard(|| {
        // Most results are short, and growing from nothing costs more.
        let mut text = String::with_capacity(24);
        // SAFETY: guaranteed by the caller.
        unsafe {
            if left_kind == kind::OWNED {
                match take_owned(left) {
                    RuntimeValue::String(left) => text = left,
                    other => push_text(&mut text, aot_store_value(other), kind::OWNED),
                }
            } else {
                push_text(&mut text, left, left_kind);
            }
            push_text(&mut text, right, right_kind);
        }
        aot_store_value(RuntimeValue::String(text))
    })
}

/// The texts of `len` operands, one after the other, as a new handle.
///
/// # Safety
/// As for [`aot_make_array_of`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_words_join(parts: *const Step, len: u64) -> u64 {
    ffi_guard(|| {
        // SAFETY: guaranteed by the caller.
        let mut parts = unsafe { steps(parts, len) };
        let mut text = String::new();
        if let Some((first, rest)) = parts.split_first()
            && first.kind == kind::OWNED
        {
            match take_owned(first.word) {
                RuntimeValue::String(first) => text = first,
                other => text.push_str(&other.as_string()),
            }
            parts = rest;
        }
        // The usual length of a number, or what the program image tells.
        let expected = |part: &Step| match part.kind {
            // SAFETY: guaranteed by the caller.
            kind::LITERAL => unsafe { literal(part.word) }.len(),
            _ => 12,
        };
        text.reserve(parts.iter().map(expected).sum());
        for part in parts {
            // SAFETY: guaranteed by the caller.
            unsafe { push_text(&mut text, part.word, part.kind) };
        }
        aot_store_value(RuntimeValue::String(text))
    })
}

/// `target = target + word` for a variable that owns `target`. The text grows
/// in place unless someone else owns it as well.
///
/// # Safety
/// Literals must satisfy the compiler's contract for string data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_string_append(target: u64, word: u64, kind: u64) -> u64 {
    ffi_guard(|| {
        // Read first: `word` may be `target`, and only one lock is held.
        let copy;
        let addition = if kind == kind::LITERAL {
            // SAFETY: guaranteed by the caller.
            unsafe { literal(word) }
        } else {
            let mut text = String::new();
            // SAFETY: not a literal.
            unsafe { push_text(&mut text, word, kind) };
            copy = text;
            &copy
        };
        if crate::append_if_only_owner(target, addition) {
            return target;
        }
        let mut text = String::new();
        // SAFETY: a target is never a literal kind. A raw literal address is
        // checked like any unknown word.
        unsafe { push_text(&mut text, target, kind::OWNED) };
        text.push_str(addition);
        aot_store_value(RuntimeValue::String(text))
    })
}

/// `root.path = root.path + word` where a text is there now: 1. Otherwise 0,
/// and nothing happened. An operand of kind [`kind::OWNED`] stays with the
/// caller.
///
/// # Safety
/// As for [`aot_place_store`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_place_append(
    root: u64,
    path: *const Step,
    len: u64,
    word: u64,
    kind: u64,
) -> u64 {
    ffi_guard(|| {
        let copy;
        let addition = if kind == kind::LITERAL {
            // SAFETY: guaranteed by the caller.
            unsafe { literal(word) }
        } else {
            let kind = if kind == kind::OWNED {
                kind::BORROWED
            } else {
                kind
            };
            let mut text = String::new();
            // SAFETY: not a literal.
            unsafe { push_text(&mut text, word, kind) };
            copy = text;
            &copy
        };
        let append = |place: &mut RuntimeValue| match place {
            RuntimeValue::String(text) => {
                text.push_str(addition);
                true
            }
            _ => false,
        };
        // SAFETY: guaranteed by the caller.
        let done = unsafe { with_place(root, steps(path, len), append) };
        u64::from(matches!(done, Some(Ok(true))))
    })
}

/// Store `value` in a module variable and release what it held. The variable
/// becomes the owner that the caller was.
///
/// Once other threads run, one of them may be about to use the old value
/// without owning it yet, so it is kept.
///
/// # Safety
/// `variable` must be the address of a module variable of the program.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_replace_global(variable: *mut u64, value: u64) {
    ffi_guard(|| {
        // SAFETY: the variable is an aligned word that lives as long as the
        // program, and threads only access it whole.
        let variable = unsafe { AtomicU64::from_ptr(variable) };
        // Stored first: a destructor must not see the old value in it.
        let old = variable.swap(value, Ordering::AcqRel);
        if crate::typed_array::is_single_threaded() {
            crate::release_value(old);
        }
    })
}

/// [`aot_string_append`] for the text in a module variable.
///
/// # Safety
/// As for [`aot_string_append`] and [`aot_replace_global`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_append_to_global(variable: *mut u64, word: u64, kind: u64) {
    ffi_guard(|| {
        // SAFETY: as in `aot_replace_global`.
        let variable = unsafe { AtomicU64::from_ptr(variable) };
        let old = variable.load(Ordering::Acquire);
        if !crate::typed_array::is_single_threaded() {
            // Another thread may read the old text, which has to stay as it is.
            crate::retain_value(old);
        }
        // SAFETY: guaranteed by the caller.
        let text = unsafe { aot_string_append(old, word, kind) };
        variable.store(text, Ordering::Release);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_abi::{aot_release_handle, aot_retain_handle};
    use crate::{aot_get_value, aot_len, aot_value_as_string};
    use std::ffi::CStr;

    #[test]
    fn loaded_word_is_what_loaded_gives() {
        use RuntimeValue as V;
        let values = [
            V::Null,
            V::Bool(true),
            V::Char('é'),
            V::Int(-3),
            V::Int(1 << 62),
            V::I64(7),
            V::U64(u64::MAX),
            V::U8(9),
            V::I32(-2),
            V::Float(1.5),
            V::F64(2.5),
            V::F64(0.1),
            V::F32(0.5),
            V::String("ab".into()),
            V::String("a longer text".into()),
            V::Array(Vec::new().into()),
        ];
        for value in values {
            for form in [
                form::WORD,
                form::F64_BITS,
                form::F32_BITS,
                form::HANDLE,
                form::UNTYPED,
                form::INT,
                form::BOOL,
            ] {
                if let Some(word) = loaded_word(&value, form) {
                    assert_eq!(word, loaded(value.clone(), form), "{value:?} {form}");
                }
            }
        }
    }

    fn array(items: &[RuntimeValue]) -> RuntimeValue {
        RuntimeValue::Array(items.to_vec().into())
    }

    #[test]
    fn joined_numbers_read_like_printed_ones() {
        for number in [0, 1, -1, 9, 10, -10, 12345, i64::MAX, i64::MIN] {
            let mut text = String::from("n");
            // SAFETY: the operand is a number.
            unsafe { push_text(&mut text, number as u64, kind::INT) };
            assert_eq!(text, format!("n{number}"));
        }
        let mut text = String::new();
        // SAFETY: as above.
        unsafe { push_text(&mut text, u64::MAX, kind::U64) };
        assert_eq!(text, u64::MAX.to_string());
    }

    #[test]
    fn dynamic_arithmetic_gives_up_its_operands() {
        crate::test_process::alone(|| {
            let store = |text: &str| aot_store_value(RuntimeValue::String(text.into()));
            let run = |op, left, right, left_kind| {
                // SAFETY: neither operand is a literal.
                unsafe { aot_words_arith(left, right, arith::encode(op, left_kind, kind::INT)) }
            };
            let before = crate::aot_live_handles();
            let joined = run(arith::ADD, store("n"), 5, kind::OWNED);
            assert!(matches!(aot_get_value(joined), Some(RuntimeValue::String(s)) if s == "n5"));
            aot_release_handle(joined);
            // Also if it fails.
            run(arith::SUB, store("n"), 5, kind::OWNED);
            crate::aot_clear_exception();
            assert_eq!(crate::aot_live_handles(), before);
            // A word that looks like a handle stays boxed.
            let large = run(arith::ADD, 1 << 61, 1 << 61, kind::INT);
            assert!(matches!(aot_get_value(large), Some(RuntimeValue::Int(n)) if n == 1 << 62));
            assert_eq!(aot_word_of_kind(large, kind::BORROWED), large);
            assert_eq!(aot_word_of_kind(large, kind::INT), 1 << 62);
            aot_release_handle(large);
        });
    }

    #[test]
    fn quick_reads_agree_with_general_ones() {
        let items = [
            RuntimeValue::Int(1),
            RuntimeValue::String("short".into()),
            RuntimeValue::String("longer than a word".into()),
            RuntimeValue::F64(0.1),
            RuntimeValue::Null,
            array(&[RuntimeValue::Int(4)]),
        ];
        let list = aot_store_value(array(&items));
        for (at, item) in items.iter().enumerate() {
            for index in [at as i64, at as i64 - items.len() as i64] {
                let read = aot_index_load(list, index, form::HANDLE);
                assert_eq!(aot_get_value(read).as_ref(), Some(item), "{index}");
                aot_release_handle(read);
            }
        }
        aot_release_handle(list);
    }

    #[test]
    fn a_path_reaches_a_nested_element() {
        let ones = array(&[RuntimeValue::Int(1), RuntimeValue::Int(1)]);
        let grid = aot_store_value(array(&[ones.clone(), ones.clone()]));
        let path = [Step {
            word: 1,
            kind: kind::INT,
        }];
        // SAFETY: `path` outlives the calls and has one step.
        unsafe {
            assert_eq!(aot_place_store(grid, path.as_ptr(), 1, 0, 7, kind::INT), 0);
            assert_eq!(aot_place_push(grid, path.as_ptr(), 1, 8, kind::INT), 0);
        }
        let changed = array(&[7, 1, 8].map(RuntimeValue::Int));
        // The rows shared their elements before the write.
        assert_eq!(aot_get_value(grid), Some(array(&[ones, changed])));
        aot_release_handle(grid);
    }

    #[test]
    fn an_owned_operand_is_consumed_and_a_borrowed_one_is_not() {
        let list = aot_store_value(array(&[]));
        let item = aot_store_value(array(&[RuntimeValue::Int(1)]));
        // SAFETY: no literals and no paths.
        unsafe {
            aot_array_push(list, item, kind::BORROWED);
            assert_eq!(aot_len(item), 1);
            aot_array_push(list, item, kind::OWNED);
        }
        assert_eq!(aot_get_value(item), None);
        assert_eq!(aot_len(list), 2);
        aot_release_handle(list);
    }

    #[test]
    fn append_changes_only_the_text_of_its_owner() {
        let text = aot_store_value(RuntimeValue::String("long enough".into()));
        // SAFETY: the literals are static and NUL-terminated.
        unsafe {
            let same = aot_string_append(text, c"!".as_ptr() as u64, kind::LITERAL);
            assert_eq!(same, text, "the only owner appends in place");
            aot_retain_handle(text);
            let other = aot_string_append(text, c"?".as_ptr() as u64, kind::LITERAL);
            assert_ne!(other, text);
            assert_eq!(aot_value_as_string(text).as_deref(), Some("long enough!"));
            assert_eq!(aot_value_as_string(other).as_deref(), Some("long enough!?"));
            let twice = aot_string_append(other, other, kind::BORROWED);
            assert_eq!(
                aot_value_as_string(twice).as_deref(),
                Some("long enough!?long enough!?")
            );
            aot_release_handle(text);
            aot_release_handle(twice);
        }
        assert_eq!(aot_get_value(text), None);
    }

    #[test]
    fn words_compare_like_the_values_they_hold() {
        let long = aot_store_value(RuntimeValue::String("a longer text".into()));
        let short = aot_store_value(RuntimeValue::String("a".into()));
        let lit = |text: &'static CStr| text.as_ptr() as u64;
        // SAFETY: the literals are static and NUL-terminated.
        let equal = |a, ak, b, bk| unsafe { aot_words_equal(a, ak, b, bk) } == 1;
        use kind::{BORROWED, F64, INT, LITERAL};
        assert!(equal(long, BORROWED, lit(c"a longer text"), LITERAL));
        assert!(!equal(long, BORROWED, lit(c"a longer texT"), LITERAL));
        assert!(equal(lit(c"a"), LITERAL, short, BORROWED));
        assert!(!equal(lit(c""), LITERAL, short, BORROWED));
        assert!(equal(2, INT, 2.0f64.to_bits(), F64));
        assert!(!equal(f64::NAN.to_bits(), F64, f64::NAN.to_bits(), F64));
        aot_release_handle(long);
    }
}
