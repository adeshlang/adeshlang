//! Runtime Bridge for AOT Compilation
//!
//! This module provides C-callable functions that bridge AOT-compiled code
//! with the Rust runtime for complex operations like creating and printing
//! arrays, objects, and other composite data structures.
//!
//! This ensures unified behavior across all backends through VIR.
//!
//! # Safety
//!
//! Nearly every `extern "C"` export here is called only from AOT-generated
//! machine code (or from other bridge helpers). Callers must uphold:
//!
//! - **Handles:** Tagged `u64` values (`HANDLE_TAG`) refer to entries in the
//!   thread-local AOT value / collection maps. Untagged words are treated as
//!   raw immediates / pointers only by APIs that document that ABI.
//! - **Pointers:** Any `*const c_char` / `*const u64` / slice pointer must be
//!   null or point to a valid, readable region for the length the callee
//!   assumes (`arg_count`, C-string NUL terminator, etc.).
//! - **Shared handle stores:** Handle stores are process-wide so a spawned
//!   task can resume on another worker and still destroy the values it owns.
//! - **No double-free / use-after-free:** Freeing a handle invalidates it;
//!   subsequent use is undefined from the generated-code contract.
//!
//! SAFETY: These entry points are unsound if invoked with arbitrary
//! user-supplied pointers or recycled handles. They are safe only under the
//! invariants maintained by AOT codegen and its lowering.

use crate::backends::common::builtins::RuntimeValue;
use crate::backends::common::builtins::function_value::{function_value, function_word};
use crate::backends::common::builtins::instance_ref::{InstanceRef, InstanceTable, Owners};
use crate::parsing::ast::Value;
use crate::utils::collections::FastMap;
use rustc_hash::FxHashMap;
use std::io::Write;
use std::os::raw::c_char;
use std::sync::Arc;
use std::sync::{Mutex, MutexGuard, OnceLock};

const AOT_GEN_SHIFT: u32 = 32;
const AOT_GEN_MASK: u64 = 0x0FFF_FFFF;
const AOT_INDEX_MASK: u64 = 0xFFFF_FFFF;
// AOT uses domain 10 in the two bits below HANDLE_TAG. The runtime uses 01
// and the native JIT uses 00, so handles cannot alias across those tables.
const AOT_HANDLE_DOMAIN_MASK: u64 = 0x3000_0000_0000_0000;
const AOT_HANDLE_DOMAIN: u64 = 0x2000_0000_0000_0000;

struct AotHandleSlot {
    generation: u32,
    value: Option<RuntimeValue>,
}

struct AotHandleSlab {
    slots: Vec<AotHandleSlot>,
    free_list: Vec<u32>,
}

impl AotHandleSlab {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            free_list: Vec::new(),
        }
    }

    #[inline]
    fn encode(index: u32, generation: u32) -> u64 {
        HANDLE_TAG
            | AOT_HANDLE_DOMAIN
            | (((generation as u64) & AOT_GEN_MASK) << AOT_GEN_SHIFT)
            | (index as u64)
    }

    #[inline]
    fn decode(handle: u64) -> Option<(usize, u32)> {
        if !adesh_runtime::is_handle_tagged(handle)
            || (handle & AOT_HANDLE_DOMAIN_MASK) != AOT_HANDLE_DOMAIN
        {
            return None;
        }
        let generation = ((handle >> AOT_GEN_SHIFT) & AOT_GEN_MASK) as u32;
        if generation == 0 {
            return None;
        }
        let idx = (handle & AOT_INDEX_MASK) as usize;
        Some((idx, generation))
    }

    #[inline]
    fn insert(&mut self, value: RuntimeValue) -> u64 {
        if let Some(idx) = self.free_list.pop() {
            let slot = &mut self.slots[idx as usize];
            slot.value = Some(value);
            Self::encode(idx, slot.generation)
        } else {
            let Ok(idx) = u32::try_from(self.slots.len()) else {
                return 0;
            };
            if self.slots.try_reserve(1).is_err() {
                return 0;
            }
            let generation = 1u32;
            self.slots.push(AotHandleSlot {
                generation,
                value: Some(value),
            });
            Self::encode(idx, generation)
        }
    }

    #[inline]
    fn get_ref(&self, handle: u64) -> Option<&RuntimeValue> {
        let (idx, generation) = Self::decode(handle)?;
        let slot = self.slots.get(idx)?;
        if slot.generation == generation {
            slot.value.as_ref()
        } else {
            None
        }
    }

    #[inline]
    fn get_mut(&mut self, handle: u64) -> Option<&mut RuntimeValue> {
        let (idx, generation) = Self::decode(handle)?;
        let slot = self.slots.get_mut(idx)?;
        if slot.generation == generation {
            slot.value.as_mut()
        } else {
            None
        }
    }

    #[inline]
    fn remove(&mut self, handle: u64) -> Option<RuntimeValue> {
        let (idx, generation) = Self::decode(handle)?;
        let slot = self.slots.get_mut(idx)?;
        if slot.generation == generation {
            let val = slot.value.take();
            if val.is_some() {
                // Retire the slot at generation exhaustion instead of
                // wrapping and potentially making a stale handle valid again.
                if slot.generation < AOT_GEN_MASK as u32 && self.free_list.try_reserve(1).is_ok() {
                    slot.generation += 1;
                    self.free_list.push(idx as u32);
                }
            }
            val
        } else {
            None
        }
    }
}

fn lock_store<T>(
    slot: &'static OnceLock<Mutex<T>>,
    init: impl FnOnce() -> T,
) -> MutexGuard<'static, T> {
    slot.get_or_init(|| Mutex::new(init()))
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

fn with_aot_runtime_values<R>(f: impl FnOnce(&mut AotHandleSlab) -> R) -> R {
    static STORE: OnceLock<Mutex<AotHandleSlab>> = OnceLock::new();
    let mut guard = lock_store(&STORE, AotHandleSlab::new);
    f(&mut guard)
}

fn with_aot_collection_instances<R>(f: impl FnOnce(&mut FastMap<u64, Value>) -> R) -> R {
    static STORE: OnceLock<Mutex<FastMap<u64, Value>>> = OnceLock::new();
    let mut guard = lock_store(&STORE, FastMap::default);
    f(&mut guard)
}

fn with_aot_field_handles<R>(f: impl FnOnce(&mut FastMap<(u64, String), u64>) -> R) -> R {
    static STORE: OnceLock<Mutex<FastMap<(u64, String), u64>>> = OnceLock::new();
    let mut guard = lock_store(&STORE, FastMap::default);
    f(&mut guard)
}

fn with_aot_handle_field_owners<R>(f: impl FnOnce(&mut FastMap<u64, (u64, String)>) -> R) -> R {
    static STORE: OnceLock<Mutex<FastMap<u64, (u64, String)>>> = OnceLock::new();
    let mut guard = lock_store(&STORE, FastMap::default);
    f(&mut guard)
}

fn with_bridge_object_fields<R>(f: impl FnOnce(&mut FxHashMap<u64, Vec<String>>) -> R) -> R {
    static STORE: OnceLock<Mutex<FxHashMap<u64, Vec<String>>>> = OnceLock::new();
    let mut guard = lock_store(&STORE, FxHashMap::default);
    f(&mut guard)
}

fn with_bridge_destroying<R>(f: impl FnOnce(&mut std::collections::HashSet<u64>) -> R) -> R {
    static STORE: OnceLock<Mutex<std::collections::HashSet<u64>>> = OnceLock::new();
    let mut guard = lock_store(&STORE, std::collections::HashSet::new);
    f(&mut guard)
}

fn with_bridge_class_state<R>(f: impl FnOnce(&mut FxHashMap<u64, (bool, bool)>) -> R) -> R {
    static STORE: OnceLock<Mutex<FxHashMap<u64, (bool, bool)>>> = OnceLock::new();
    let mut guard = lock_store(&STORE, FxHashMap::default);
    f(&mut guard)
}

fn with_bridge_class_drops<R>(f: impl FnOnce(&mut FxHashMap<String, usize>) -> R) -> R {
    static STORE: OnceLock<Mutex<FxHashMap<String, usize>>> = OnceLock::new();
    let mut guard = lock_store(&STORE, FxHashMap::default);
    f(&mut guard)
}

fn with_aot_extend_interfaces<R>(
    f: impl FnOnce(&mut std::collections::HashMap<String, Vec<String>>) -> R,
) -> R {
    static STORE: OnceLock<Mutex<std::collections::HashMap<String, Vec<String>>>> = OnceLock::new();
    let mut guard = lock_store(&STORE, std::collections::HashMap::new);
    f(&mut guard)
}

fn is_container_runtime_value(v: &RuntimeValue) -> bool {
    matches!(
        v,
        RuntimeValue::Array(_)
            | RuntimeValue::DynArray { .. }
            | RuntimeValue::RawArray(_, _)
            | RuntimeValue::Set(_)
            | RuntimeValue::Object(_)
            | RuntimeValue::Tuple(_)
    )
}

fn field_container_handle(obj_handle: u64, field_name: &str, value: RuntimeValue) -> u64 {
    let key = (obj_handle, field_name.to_string());
    with_aot_field_handles(|fh| {
        if let Some(&existing) = fh.get(&key) {
            // The stable handle is the source of truth for nested containers
            // (`bw._writer` aliases the live MemoryWriter). Never clobber it
            // with the possibly-stale clone stored in the object field map —
            // that wiped `mw._bytes` on every `self._writer.write(...)`.
            // Sync the object map FROM the live handle so print stays coherent.
            if let Some(live) = aot_get_value(existing) {
                with_aot_runtime_values(|values| {
                    if let Some(RuntimeValue::Object(obj)) = values.get_mut(obj_handle) {
                        obj.insert(field_name.to_string(), live);
                    }
                });
            }
            let _ = value; // object-map snapshot intentionally ignored
            existing
        } else {
            let h = aot_store_value(value);
            fh.insert(key, h);
            with_aot_handle_field_owners(|owners| {
                owners.insert(h, (obj_handle, field_name.to_string()));
            });
            h
        }
    })
}

/// Let the handle that [`field_container_handle`] gave out for `field` follow
/// a write that did not go through it.
fn refresh_field_handle(owner: u64, field: &str, value: RuntimeValue) {
    let key = (owner, field.to_string());
    let Some(handle) = with_aot_field_handles(|handles| handles.get(&key).copied()) else {
        return;
    };
    if is_container_runtime_value(&value) {
        if let RuntimeValue::Object(fields) = &value {
            for (inner, value) in fields.iter() {
                if is_container_runtime_value(value) {
                    refresh_field_handle(handle, inner, value.clone());
                }
            }
        }
        aot_with_value_mut(handle, |slot| *slot = value);
    } else {
        with_aot_field_handles(|handles| handles.remove(&key));
        with_aot_handle_field_owners(|owners| owners.remove(&handle));
    }
}

fn aot_update_value_raw(handle: u64, value: RuntimeValue) -> bool {
    if !adesh_runtime::is_handle_tagged(handle) {
        return false;
    }
    let ok = with_aot_runtime_values(|values| {
        if let Some(slot) = values.get_mut(handle) {
            *slot = value.clone();
            true
        } else {
            false
        }
    });
    if ok {
        // Write mutating-method results back into the owning object field.
        with_aot_handle_field_owners(|owners| {
            if let Some((obj_h, field)) = owners.get(&handle).cloned() {
                with_aot_runtime_values(|values| {
                    if let Some(RuntimeValue::Object(obj)) = values.get_mut(obj_h) {
                        obj.insert(field, value);
                    }
                });
            }
        });
    }
    ok
}

// Handle tag to prevent pointer collisions
pub const HANDLE_TAG: u64 = adesh_runtime::HANDLE_TAG;

#[inline]
pub fn aot_store_value(value: RuntimeValue) -> u64 {
    // Compiled code compares with the word of null.
    if matches!(value, RuntimeValue::Null) {
        return adesh_runtime::immediate::NULL_WORD;
    }
    if let RuntimeValue::Instance(instance) = value {
        // Whoever gets the handle is an owner now.
        return instance.into_handle();
    }
    with_aot_runtime_values(|values| values.insert(value))
}

/// The instances of the table of this JIT.
struct BridgeInstances;

static BRIDGE_INSTANCES: BridgeInstances = BridgeInstances;

impl InstanceTable for BridgeInstances {
    fn read(&self, handle: u64) -> Option<RuntimeValue> {
        aot_get_value(handle)
    }

    fn with_owners(&self, action: &mut dyn FnMut(&mut Owners)) {
        static OWNERS: OnceLock<Mutex<Owners>> = OnceLock::new();
        action(&mut lock_store(&OWNERS, Owners::default));
    }
}

/// Take one owner of `handle` away. True if it was the last one.
fn release_owner(handle: u64) -> bool {
    let mut was_last = false;
    BRIDGE_INSTANCES.with_owners(&mut |owners| was_last = owners.release(handle));
    was_last
}

/// Destroy the instances whose last owner was a container that is gone.
fn destroy_unowned() {
    loop {
        let mut next = None;
        BRIDGE_INSTANCES.with_owners(&mut |owners| next = owners.next_unowned());
        let Some(handle) = next else {
            return;
        };
        aot_remove_value(handle);
    }
}

fn is_class_instance(value: &RuntimeValue) -> bool {
    matches!(value, RuntimeValue::Object(fields)
        if fields.contains_key("__class") || fields.contains_key("__class__"))
}

/// What a container holds for `word`: a reference to a class instance, else a
/// copy of the value.
fn element_word(word: u64) -> RuntimeValue {
    if aot_with_value_ref(word, is_class_instance) == Some(true) {
        return RuntimeValue::Instance(InstanceRef::new(word, &BRIDGE_INSTANCES));
    }
    unpack_aot_arg(word)
}

#[inline]
fn aot_with_value_ref<R>(handle: u64, f: impl FnOnce(&RuntimeValue) -> R) -> Option<R> {
    if !adesh_runtime::is_handle_tagged(handle) || adesh_runtime::is_adesh_runtime_handle(handle) {
        return None;
    }
    with_aot_runtime_values(|values| values.get_ref(handle).map(f))
}

#[inline]
fn aot_with_value_mut<R>(handle: u64, f: impl FnOnce(&mut RuntimeValue) -> R) -> Option<R> {
    if !adesh_runtime::is_handle_tagged(handle) || adesh_runtime::is_adesh_runtime_handle(handle) {
        return None;
    }
    with_aot_runtime_values(|values| values.get_mut(handle).map(f))
}

/// Replace the value stored at an existing handle. Used so mutating methods
/// (`push`/`extend`/…) update the receiver the caller still holds, matching
/// interpreter write-back and Cranelift's in-place array helpers.
fn aot_update_value(handle: u64, value: RuntimeValue) -> bool {
    aot_update_value_raw(handle, value)
}

fn is_receiver_replacing_method(method: &str) -> bool {
    // Mutating methods that replace the receiver handle in place.
    // `concat` / `union` / `intersection` return NEW collections and must not
    // overwrite the original (breaks `let c = a.concat(b); assert_eq(a, …)`).
    matches!(
        method,
        "push"
            | "append"
            | "extend"
            | "insert"
            | "pop"
            | "remove"
            | "clear"
            | "sort"
            | "reverse"
            | "shift"
            | "unshift"
            | "add"
            | "delete"
    )
}

pub(crate) fn adesh_rv_to_bridge_rv(v: &adesh_runtime::RuntimeValue) -> RuntimeValue {
    match v {
        adesh_runtime::RuntimeValue::Int(n) => RuntimeValue::Int(*n),
        adesh_runtime::RuntimeValue::Float(f) => RuntimeValue::Float(*f),
        adesh_runtime::RuntimeValue::Bool(b) => RuntimeValue::Bool(*b),
        adesh_runtime::RuntimeValue::Char(c) => RuntimeValue::Char(*c),
        adesh_runtime::RuntimeValue::String(s) => RuntimeValue::String(s.clone()),
        adesh_runtime::RuntimeValue::Array(arr) => {
            RuntimeValue::Array(arr.iter().map(adesh_rv_to_bridge_rv).collect())
        }
        adesh_runtime::RuntimeValue::Set(arr) => {
            RuntimeValue::Set(arr.iter().map(adesh_rv_to_bridge_rv).collect())
        }
        adesh_runtime::RuntimeValue::Tuple(arr) => {
            RuntimeValue::Tuple(arr.iter().map(adesh_rv_to_bridge_rv).collect())
        }
        adesh_runtime::RuntimeValue::WeakInstance(h) => RuntimeValue::WeakInstance(*h),
        adesh_runtime::RuntimeValue::Instance(instance) => {
            adesh_rv_to_bridge_rv(&instance.fields())
        }
        adesh_runtime::RuntimeValue::Enum(value) => adesh_rv_to_bridge_rv(&value.to_object()),
        adesh_runtime::RuntimeValue::Object(map) => {
            let mut out = crate::utils::collections::ObjectMap::default();
            for (k, val) in map {
                out.insert(k.to_string(), adesh_rv_to_bridge_rv(val));
            }
            RuntimeValue::Object(out)
        }
        // Preserve native JIT closures as a tagged object so thread.spawn /
        // callbacks can rehydrate them into Value::Function(NativeFn).
        adesh_runtime::RuntimeValue::Function(fp) => function_value(*fp as u64),
        adesh_runtime::RuntimeValue::U8(n) => RuntimeValue::U8(*n),
        adesh_runtime::RuntimeValue::U16(n) => RuntimeValue::U16(*n),
        adesh_runtime::RuntimeValue::U32(n) => RuntimeValue::U32(*n),
        adesh_runtime::RuntimeValue::U64(n) => RuntimeValue::U64(*n),
        adesh_runtime::RuntimeValue::I8(n) => RuntimeValue::I8(*n),
        adesh_runtime::RuntimeValue::I16(n) => RuntimeValue::I16(*n),
        adesh_runtime::RuntimeValue::I32(n) => RuntimeValue::I32(*n),
        adesh_runtime::RuntimeValue::I64(n) => RuntimeValue::I64(*n),
        adesh_runtime::RuntimeValue::F32(n) => RuntimeValue::F32(*n),
        adesh_runtime::RuntimeValue::F64(n) => RuntimeValue::F64(*n),
        _ => RuntimeValue::Null,
    }
}

pub(crate) fn bridge_rv_to_adesh_rv(v: &RuntimeValue) -> adesh_runtime::RuntimeValue {
    match v {
        RuntimeValue::WeakInstance(h) => adesh_runtime::RuntimeValue::WeakInstance(*h),
        RuntimeValue::Instance(instance) => instance.convert(bridge_rv_to_adesh_rv),
        RuntimeValue::Int(n) => adesh_runtime::RuntimeValue::Int(*n),
        RuntimeValue::Float(f) => adesh_runtime::RuntimeValue::Float(*f),
        RuntimeValue::Bool(b) => adesh_runtime::RuntimeValue::Bool(*b),
        RuntimeValue::Char(c) => adesh_runtime::RuntimeValue::Char(*c),
        RuntimeValue::String(s) => adesh_runtime::RuntimeValue::String(s.clone()),
        RuntimeValue::Array(arr)
        | RuntimeValue::RawArray(_, arr)
        | RuntimeValue::DynArray { data: arr, .. } => {
            adesh_runtime::RuntimeValue::Array(arr.iter().map(bridge_rv_to_adesh_rv).collect())
        }
        RuntimeValue::Set(arr) => {
            adesh_runtime::RuntimeValue::Set(arr.iter().map(bridge_rv_to_adesh_rv).collect())
        }
        RuntimeValue::Tuple(arr) => {
            adesh_runtime::RuntimeValue::Tuple(arr.iter().map(bridge_rv_to_adesh_rv).collect())
        }
        RuntimeValue::Object(map) => {
            let mut out = std::collections::BTreeMap::new();
            for (k, val) in map {
                out.insert(k.clone(), bridge_rv_to_adesh_rv(val));
            }
            adesh_runtime::RuntimeValue::Object(out.into())
        }
        RuntimeValue::U8(n) => adesh_runtime::RuntimeValue::U8(*n),
        RuntimeValue::U16(n) => adesh_runtime::RuntimeValue::U16(*n),
        RuntimeValue::U32(n) => adesh_runtime::RuntimeValue::U32(*n),
        RuntimeValue::U64(n) => adesh_runtime::RuntimeValue::U64(*n),
        RuntimeValue::I8(n) => adesh_runtime::RuntimeValue::I8(*n),
        RuntimeValue::I16(n) => adesh_runtime::RuntimeValue::I16(*n),
        RuntimeValue::I32(n) => adesh_runtime::RuntimeValue::I32(*n),
        RuntimeValue::I64(n) => adesh_runtime::RuntimeValue::I64(*n),
        RuntimeValue::F32(n) => adesh_runtime::RuntimeValue::F32(*n),
        RuntimeValue::F64(n) => adesh_runtime::RuntimeValue::F64(*n),
        _ => adesh_runtime::RuntimeValue::Null,
    }
}

pub fn aot_get_value(handle: u64) -> Option<RuntimeValue> {
    if !adesh_runtime::is_handle_tagged(handle) {
        return None;
    }
    if adesh_runtime::is_adesh_runtime_handle(handle) {
        return adesh_runtime::aot_get_value(handle).map(|v| adesh_rv_to_bridge_rv(&v));
    }
    if let Some(v) = aot_with_value_ref(handle, |v| v.clone()) {
        return Some(v);
    }
    adesh_runtime::aot_value_as_string(handle).map(RuntimeValue::String)
}

pub(super) fn ast_value_to_runtime_value(v: &Value) -> RuntimeValue {
    match v {
        // Collections NativeFns return `Number` for lengths/indices. Prefer Int
        // so NJIT unbox/print/arithmetic match the interpreter (Float(2.0)
        // unboxes to f64 bit-patterns like 0x4000_0000_0000_0000).
        Value::Number(n) if n.fract() == 0.0 && *n >= i64::MIN as f64 && *n <= i64::MAX as f64 => {
            RuntimeValue::Int(*n as i64)
        }
        Value::Number(n) => RuntimeValue::Float(*n),
        Value::I64(n) => RuntimeValue::Int(*n),
        Value::U64(n) => RuntimeValue::U64(*n),
        Value::Bool(b) => RuntimeValue::Bool(*b),
        Value::Char(c) => RuntimeValue::Char(*c),
        Value::Str(s) => RuntimeValue::String(s.clone()),
        // Widen fixed-width ints to Int so aot_unbox/print stay stable under NJIT
        // (infer_int_value_type often shrinks push args to U8).
        Value::U8(n) => RuntimeValue::Int(*n as i64),
        Value::U16(n) => RuntimeValue::Int(*n as i64),
        Value::U32(n) => RuntimeValue::Int(*n as i64),
        Value::I8(n) => RuntimeValue::Int(*n as i64),
        Value::I16(n) => RuntimeValue::Int(*n as i64),
        Value::I32(n) => RuntimeValue::Int(*n as i64),
        Value::F32(n) => RuntimeValue::F32(*n),
        Value::F64(n) => RuntimeValue::F64(*n),
        Value::WeakInstance(h) => RuntimeValue::WeakInstance(*h),
        Value::Object(m) => {
            // NativeFn method tables must not be flattened to empty Objects —
            // callers that need dispatch use `store_nativefn_namespace` instead.
            if m.values().any(|v| matches!(v, Value::Function(_))) {
                return RuntimeValue::Object(crate::utils::collections::ObjectMap::default());
            }
            let mut map = crate::utils::collections::ObjectMap::default();
            for (k, val) in m.iter() {
                map.insert(k.clone(), ast_value_to_runtime_value(val));
            }
            RuntimeValue::Object(map)
        }
        Value::Array(a) => {
            let mut arr = Vec::new();
            for val in a {
                arr.push(ast_value_to_runtime_value(val));
            }
            RuntimeValue::Array(arr)
        }
        Value::RawArray(ty, a) => {
            let mut arr = Vec::new();
            for val in a {
                arr.push(ast_value_to_runtime_value(val));
            }
            RuntimeValue::RawArray(ty.clone(), arr)
        }
        Value::DynArray(da) => {
            let mut arr = Vec::new();
            for val in &da.data {
                arr.push(ast_value_to_runtime_value(val));
            }
            RuntimeValue::DynArray {
                data: arr,
                element_type: da.concrete_type.clone(),
                concrete_type: da.concrete_type.clone(),
                tracked_capacity: Some(da.tracked_capacity),
            }
        }
        _ => RuntimeValue::Null,
    }
}

pub fn aot_resolve_value(handle: u64) -> RuntimeValue {
    // First check if handle is a global ARC handle (raw u64 ARC ID)
    if let Ok(guard) = crate::execution::arc_bridge::arc_manager().lock() {
        if let Ok(v) = guard.get_value(handle) {
            return ast_value_to_runtime_value(&v);
        }
    }

    // Fall back to thread-local AOT values
    if let Some(v) = aot_get_value(handle) {
        v
    } else {
        RuntimeValue::Null
    }
}

pub fn get_string_val(ptr_or_handle: u64) -> Option<String> {
    if ptr_or_handle == 0 {
        return None;
    }
    if let Some(v) = aot_get_value(ptr_or_handle) {
        return match v {
            RuntimeValue::String(s) => Some(s),
            _ => None,
        };
    }
    // Provenance-safe CStr probe (never AV on raw small-integer words).
    adesh_runtime::try_cstr_abi_string(ptr_or_handle)
}

fn try_unpack_packed_enum(raw: u64) -> Option<RuntimeValue> {
    let enum_h = adesh_runtime::packed_enum_field(raw, "__enum")?;
    let tag_h = adesh_runtime::packed_enum_field(raw, "tag")?;
    let enum_name = adesh_runtime::get_string_val(enum_h).or_else(|| get_string_value(enum_h))?;
    let tag_name = adesh_runtime::get_string_val(tag_h).or_else(|| get_string_value(tag_h))?;
    let mut map = crate::utils::collections::ObjectMap::default();
    map.insert("tag".to_string(), RuntimeValue::String(tag_name));
    map.insert("__enum".to_string(), RuntimeValue::String(enum_name));
    if let Some(val_raw) = adesh_runtime::packed_enum_field(raw, "value") {
        if val_raw != 0 {
            map.insert("value".to_string(), unpack_aot_arg(val_raw));
        }
    }
    Some(RuntimeValue::Object(map))
}

/// A copy of `value` if it is a struct, else `value` itself.
pub extern "C" fn aot_struct_copy(value: u64) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(value) {
        return adesh_runtime::native_abi::aot_struct_copy(value);
    }
    let copy = aot_with_value_ref(value, |value| match value {
        RuntimeValue::Object(fields) if fields.contains_key("__struct") => Some(value.clone()),
        _ => None,
    });
    copy.flatten().map_or(value, aot_store_value)
}

pub fn unpack_aot_arg(raw: u64) -> RuntimeValue {
    // Real `null` is a tagged handle from `aot_make_null()`, not the raw word 0.
    // Treating 0 as Null broke `fn f(off) { … }` / `MemoryWriter.write(buf, 0, n)`
    // because the integer zero argument never survived as Int(0).
    if let Some(v) = aot_get_value(raw) {
        return v;
    }
    if raw == 0 {
        return RuntimeValue::Int(0);
    }
    // A pointer to memory of the program is no text, and is shown as a number.
    // A closure is allocated in a tracked block, so it is recognised first.
    if crate::backends::unsafe_heap::is_allocation(raw) {
        return RuntimeValue::U64(raw);
    }
    if adesh_runtime::is_handle_tagged(raw) {
        return RuntimeValue::Null;
    }
    if adesh_runtime::native_abi::is_native_closure(raw) {
        return function_value(raw);
    }
    if adesh_runtime::raw_memory::is_tracked_pointer(raw) {
        return RuntimeValue::U64(raw);
    }
    if let Some(enum_obj) = try_unpack_packed_enum(raw) {
        return enum_obj;
    }
    if crate::execution::arc_bridge::is_arc_handle(raw) {
        if let Ok(guard) = crate::execution::arc_bridge::arc_manager().lock() {
            if let Ok(v) = guard.get_value(raw) {
                return ast_value_to_runtime_value(&v);
            }
        }
    }
    if let Some(s) = get_string_val(raw) {
        return RuntimeValue::String(s);
    }
    RuntimeValue::Int(raw as i64)
}

fn note_bridge_field(handle: u64, field: &str) {
    if field == "__class" || field == "__class__" {
        return;
    }
    with_bridge_object_fields(|fields| {
        let order = fields.entry(handle).or_default();
        if !order.iter().any(|name| name == field) {
            order.push(field.to_string());
        }
    });
}

fn destroy_bridge_object(handle: u64, value: &RuntimeValue) {
    let order = with_bridge_object_fields(|fields| fields.remove(&handle));
    let RuntimeValue::Object(obj) = value else {
        return;
    };
    let names = order.unwrap_or_else(|| {
        let mut keys: Vec<_> = obj
            .keys()
            .filter(|k| k.as_str() != "__class" && k.as_str() != "__class__")
            .cloned()
            .collect();
        keys.sort();
        keys
    });
    for name in names.into_iter().rev() {
        let owned = with_aot_field_handles(|fields| fields.remove(&(handle, name.clone())));
        if let Some(nested) = owned {
            if nested != handle {
                aot_free_handle(nested);
            }
        }
    }
}

fn bridge_class_name(handle: u64) -> Option<String> {
    aot_with_value_ref(handle, |value| match value {
        RuntimeValue::Object(obj) => obj
            .get("__class")
            .or_else(|| obj.get("__class__"))
            .and_then(|v| match v {
                RuntimeValue::String(s) => Some(s.clone()),
                _ => None,
            }),
        _ => None,
    })
    .flatten()
}

fn run_bridge_drop_chain(handle: u64, start: &str) {
    let mut current = Some(start.to_string());
    let mut guard = 0;
    while let Some(name) = current {
        let drop_fn = with_bridge_class_drops(|drops| drops.get(&name).copied());
        if let Some(ptr) = drop_fn
            && ptr != 0
        {
            let drop_fn: extern "C" fn(u64) = unsafe { std::mem::transmute(ptr) };
            drop_fn(handle);
        }
        current = adesh_runtime::native_abi::class_parent_of(&name);
        guard += 1;
        if guard > 256 {
            break;
        }
    }
}

fn aot_remove_value(handle: u64) -> Option<RuntimeValue> {
    if !adesh_runtime::is_handle_tagged(handle) {
        return None;
    }
    let already = with_bridge_destroying(|set| !set.insert(handle));
    if already {
        return None;
    }
    // Destructors read fields through the live handle.
    if let Some(class_name) = bridge_class_name(handle) {
        let (construction_complete, parent_complete) =
            with_bridge_class_state(|state| state.get(&handle).copied()).unwrap_or((true, true));
        if construction_complete {
            run_bridge_drop_chain(handle, &class_name);
        } else if parent_complete {
            if let Some(parent) = adesh_runtime::native_abi::class_parent_of(&class_name) {
                run_bridge_drop_chain(handle, &parent);
            }
        }
        if let Some(value) = aot_get_value(handle) {
            destroy_bridge_object(handle, &value);
        }
        with_bridge_class_state(|state| {
            state.remove(&handle);
        });
    }
    let removed = with_aot_runtime_values(|values| values.remove(handle));
    with_bridge_destroying(|set| {
        set.remove(&handle);
    });
    removed
}

fn infer_int_value_type(n: i64) -> Value {
    if n >= 0 {
        let un = n as u64;
        if un <= u8::MAX as u64 {
            Value::U8(un as u8)
        } else if un <= u16::MAX as u64 {
            Value::U16(un as u16)
        } else if un <= u32::MAX as u64 {
            Value::U32(un as u32)
        } else {
            Value::U64(un)
        }
    } else if n >= i8::MIN as i64 {
        Value::I8(n as i8)
    } else if n >= i16::MIN as i64 {
        Value::I16(n as i16)
    } else if n >= i32::MIN as i64 {
        Value::I32(n as i32)
    } else {
        Value::I64(n)
    }
}

/// Convert RuntimeValue to ast::Value for pretty printing with depth limiting
pub fn runtime_value_to_ast_value(rv: &RuntimeValue) -> Value {
    runtime_value_to_ast_value_impl(rv, 0, 10)
}

/// Convert an AOT argument handle into an AST `Value`, rehydrating native JIT
/// closures (`aot_make_function`) into callable `Value::Function` wrappers so
/// `thread.spawn(fn() { ... })` works under `--adesh-njit`.
fn handle_to_ast_arg(arg_handle: u64) -> Value {
    if adesh_runtime::is_adesh_runtime_handle(arg_handle) {
        if let Some(adesh_runtime::RuntimeValue::Function(fp)) =
            adesh_runtime::aot_get_value(arg_handle)
        {
            return native_closure_ast_value(fp as u64);
        }
    }
    // Preserve Collections/Vec/Map instances across NativeFn args so
    // `outer.insert(k, innerVec); outer.get(k).len()` keeps method dispatch.
    if let Some(col) = with_aot_collection_instances(|map| map.get(&arg_handle).cloned()) {
        return col;
    }
    let rv = unpack_aot_arg(arg_handle);
    if let Some(closure) = function_word(&rv) {
        return native_closure_ast_value(closure);
    }
    // NativeFn stdlib calls need the instance fields. The display conversion
    // turns a class object into an error value, and `fs` then rejects a Path.
    if let Some(fields) = class_instance_fields(&rv) {
        return class_fields_to_ast_object(&fields);
    }
    runtime_value_to_ast_value(&rv)
}

fn class_instance_fields(
    rv: &RuntimeValue,
) -> Option<crate::utils::collections::ObjectMap<RuntimeValue>> {
    match rv {
        RuntimeValue::Object(fields)
            if crate::backends::common::builtins::class_of(fields).is_some() =>
        {
            Some(fields.clone())
        }
        RuntimeValue::Instance(instance) => match instance.read() {
            RuntimeValue::Object(fields)
                if crate::backends::common::builtins::class_of(&fields).is_some() =>
            {
                Some(fields)
            }
            _ => None,
        },
        _ => None,
    }
}

fn class_fields_to_ast_object(
    fields: &crate::utils::collections::ObjectMap<RuntimeValue>,
) -> Value {
    let mut map = crate::utils::collections::ObjectMap::default();
    for (key, value) in fields.iter() {
        map.insert(key.clone(), runtime_value_to_ast_value(value));
    }
    Value::Object(std::sync::Arc::new(map))
}

fn native_closure_ast_value(closure_ptr: u64) -> Value {
    use crate::parsing::ast::NativeFn;
    use std::sync::Arc;
    Value::Function(NativeFn(Arc::new(move |_env, args| {
        let mut handles = Vec::with_capacity(args.len());
        for a in &args {
            handles.push(aot_store_value(ast_value_to_runtime_value(a)));
        }
        let ret = match handles.len() {
            0 => unsafe { invoke_closure_0(closure_ptr) },
            1 => unsafe { invoke_closure_1(closure_ptr, handles[0]) },
            _ => unsafe { invoke_closure_2(closure_ptr, handles[0], handles[1]) },
        };
        let out = aot_get_value(ret).unwrap_or_else(|| unpack_aot_arg(ret));
        Ok(runtime_value_to_ast_value(&out))
    })))
}

fn normalize_runtime_string(s: &str) -> String {
    if s.len() >= 2 {
        let bytes = s.as_bytes();
        let first = bytes[0] as char;
        let last = bytes[s.len() - 1] as char;
        if (first == '"' && last == '"') || (first == '\'' && last == '\'') {
            return s[1..s.len() - 1].to_string();
        }
    }
    s.to_string()
}

/// Internal implementation with depth tracking to prevent stack overflow
fn runtime_value_to_ast_value_impl(rv: &RuntimeValue, depth: usize, max_depth: usize) -> Value {
    if depth >= max_depth {
        // Prevent stack overflow by stopping at max depth
        return Value::Str("<max depth reached>".to_string());
    }

    match rv {
        RuntimeValue::WeakInstance(h) => Value::WeakInstance(*h),
        RuntimeValue::Instance(instance) => {
            instance.convert(|value| runtime_value_to_ast_value_impl(value, depth, max_depth))
        }
        RuntimeValue::Int(i) => infer_int_value_type(*i),
        RuntimeValue::Float(f) => Value::F64(*f),
        RuntimeValue::Bool(b) => Value::Bool(*b),
        RuntimeValue::Char(c) => Value::Char(*c),
        RuntimeValue::String(s) => Value::Str(normalize_runtime_string(s)),
        RuntimeValue::U8(n) => Value::U8(*n),
        RuntimeValue::U16(n) => Value::U16(*n),
        RuntimeValue::U32(n) => Value::U32(*n),
        RuntimeValue::U64(n) => Value::U64(*n),
        RuntimeValue::U128(n) => Value::U128(*n),
        RuntimeValue::I8(n) => Value::I8(*n),
        RuntimeValue::I16(n) => Value::I16(*n),
        RuntimeValue::I32(n) => Value::I32(*n),
        RuntimeValue::I64(n) => Value::I64(*n),
        RuntimeValue::I128(n) => Value::I128(*n),
        RuntimeValue::F32(n) => Value::F32(*n),
        RuntimeValue::F64(n) => Value::F64(*n),
        RuntimeValue::BigInt(bi) => Value::BigInt(bi.clone()),
        RuntimeValue::Null => Value::Null,
        RuntimeValue::Array(arr)
        | RuntimeValue::RawArray(_, arr)
        | RuntimeValue::DynArray { data: arr, .. } => Value::Array(
            arr.iter()
                .map(|v| runtime_value_to_ast_value_impl(v, depth + 1, max_depth))
                .collect(),
        ),
        RuntimeValue::Tuple(arr) => Value::Tuple(
            arr.iter()
                .map(|v| runtime_value_to_ast_value_impl(v, depth + 1, max_depth))
                .collect(),
        ),
        RuntimeValue::Set(set_vals) => Value::Set(
            set_vals
                .iter()
                .map(|v| runtime_value_to_ast_value_impl(v, depth + 1, max_depth))
                .collect(),
        ),
        RuntimeValue::Object(obj) => {
            if let Some(text) = crate::backends::common::builtins::instance_text(obj) {
                return crate::backends::jit::native::runtime_bridge::shown_instance(text);
            }

            let mut map = crate::utils::collections::ObjectMap::default();
            for (k, v) in obj.iter() {
                map.insert(
                    k.clone(),
                    runtime_value_to_ast_value_impl(v, depth + 1, max_depth),
                );
            }
            Value::Object(Arc::new(map))
        }
        RuntimeValue::Function(_) => {
            crate::backends::common::builtins::function_value::shown_function()
        }
        _ => Value::Null,
    }
}

/// Create an object with key-value pairs
/// args: [key1_handle, value1_handle, key2_handle, value2_handle, ...]
/// Returns handle to the created object
pub unsafe extern "C" fn aot_make_object(args_ptr: *const u64, arg_count: usize) -> u64 {
    if arg_count == 0 {
        return aot_store_value(RuntimeValue::Object(
            crate::utils::collections::ObjectMap::default(),
        ));
    }

    if args_ptr.is_null() || arg_count % 2 != 0 {
        return 0;
    }

    let args = unsafe { std::slice::from_raw_parts(args_ptr, arg_count) };

    let mut obj = crate::utils::collections::ObjectMap::default();

    // Process key-value pairs
    for chunk in args.chunks(2) {
        if chunk.len() == 2 {
            let key_handle = chunk[0];
            let val_handle = chunk[1];

            // Get key string
            let key = match get_string_val(key_handle) {
                Some(k) => k,
                None => match aot_get_value(key_handle) {
                    Some(RuntimeValue::String(k)) => k,
                    _ => continue,
                },
            };
            // Get value
            obj.insert(key, element_word(val_handle));
        }
    }

    aot_store_value(RuntimeValue::Object(obj))
}

/// Merge all properties from `source_handle` into `target_handle` (overwriting
/// existing keys on collision) and return the resulting object handle.
pub extern "C" fn aot_object_spread(target_handle: u64, source_handle: u64) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(target_handle) {
        return unsafe { adesh_runtime::aot_object_spread(target_handle, source_handle) };
    }

    let source_map = match aot_get_value(source_handle) {
        Some(RuntimeValue::Object(obj)) => obj,
        _ => crate::utils::collections::ObjectMap::default(),
    };

    let mut updated_in_place = false;
    with_aot_runtime_values(|values| {
        if let Some(RuntimeValue::Object(target_obj)) = values.get_mut(target_handle) {
            target_obj.extend(source_map.clone());
            updated_in_place = true;
        }
    });
    if updated_in_place {
        return target_handle;
    }

    let mut target_map = match aot_get_value(target_handle) {
        Some(RuntimeValue::Object(obj)) => obj,
        _ => crate::utils::collections::ObjectMap::default(),
    };
    target_map.extend(source_map);
    aot_store_value(RuntimeValue::Object(target_map))
}

/// Set an object field and return a new object handle.
pub fn runtime_value_to_raw_or_handle(val: RuntimeValue) -> u64 {
    match val {
        RuntimeValue::Int(i) | RuntimeValue::I64(i) => i as u64,
        RuntimeValue::I32(i) => i as i64 as u64,
        RuntimeValue::I16(i) => i as i64 as u64,
        RuntimeValue::I8(i) => i as i64 as u64,
        RuntimeValue::U64(u) => u,
        RuntimeValue::U32(u) => u as u64,
        RuntimeValue::U16(u) => u as u64,
        RuntimeValue::U8(u) => u as u64,
        // Keep Bool/Float boxed so field loads print correctly (raw 0 looks
        // like null; float bit-patterns are not valid decimal prints).
        RuntimeValue::Bool(_) => aot_store_value(val),
        RuntimeValue::Float(_) | RuntimeValue::F64(_) | RuntimeValue::F32(_) => {
            aot_store_value(val)
        }
        _ => aot_store_value(val),
    }
}

pub extern "C" fn aot_set_field_str(
    obj_handle: u64,
    field_ptr: *const std::ffi::c_char,
    val_handle: u64,
) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(obj_handle) {
        return adesh_runtime::set_field_word(obj_handle, field_ptr, val_handle);
    }
    if field_ptr.is_null() {
        return 0;
    }
    let field_name = match unsafe { std::ffi::CStr::from_ptr(field_ptr).to_str() } {
        Ok(s) => s.to_string(),
        Err(_) => return 0,
    };
    let value = aot_get_value(val_handle).unwrap_or_else(|| unpack_aot_arg(val_handle));

    if crate::execution::arc_bridge::arc_set_object_field(obj_handle, &field_name, &value) {
        return obj_handle;
    }

    with_aot_runtime_values(|values| {
        if let Some(RuntimeValue::Object(obj)) = values.get_mut(obj_handle) {
            obj.insert(field_name.clone(), value.clone());
        }
    });
    note_bridge_field(obj_handle, &field_name);
    if is_container_runtime_value(&value) {
        // An object has containers of its own; only class instances are shared.
        let key = (obj_handle, field_name.clone());
        let is_held = with_aot_field_handles(|handles| handles.get(&key) == Some(&val_handle));
        let val_handle = if is_held || is_class_instance(&value) {
            val_handle
        } else {
            aot_store_value(value.clone())
        };
        if adesh_runtime::is_handle_tagged(val_handle) && aot_get_value(val_handle).is_some() {
            let key = (obj_handle, field_name.clone());
            with_aot_field_handles(|fh| {
                if let Some(old) = fh.insert(key, val_handle) {
                    if old != val_handle {
                        with_aot_handle_field_owners(|owners| {
                            owners.remove(&old);
                        });
                    }
                }
            });
            with_aot_handle_field_owners(|owners| {
                owners.insert(val_handle, (obj_handle, field_name));
            });
        } else {
            let _ = field_container_handle(obj_handle, &field_name, value);
        }
    } else {
        with_aot_field_handles(|fh| {
            fh.remove(&(obj_handle, field_name));
        });
    }
    obj_handle
}

/// What a variable gets that is declared with the value of a field: a copy of a
/// container, and anything else as it is.
pub extern "C" fn aot_copy_of_field(value: u64) -> u64 {
    let copy = aot_with_value_ref(value, |held| {
        let is_copied = is_container_runtime_value(held) && !is_class_instance(held);
        is_copied.then(|| held.clone())
    });
    copy.flatten().map_or(value, aot_store_value)
}

/// Store a container back into the field it was read from, after compiled code
/// changed it. Fields that already have a stable handle are up to date.
pub extern "C" fn aot_write_back_field(
    owner: u64,
    field: *const std::ffi::c_char,
    child: u64,
) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(owner) {
        return adesh_runtime::aot_write_back_field(owner, field, child);
    }
    if field.is_null() {
        return 0;
    }
    // SAFETY: the compiler passes a NUL-terminated name in read-only data.
    let Ok(name) = (unsafe { std::ffi::CStr::from_ptr(field) }).to_str() else {
        return 0;
    };
    let key = (owner, name.to_string());
    if with_aot_field_handles(|handles| handles.get(&key) == Some(&child)) {
        return owner;
    }
    let Some(value) = aot_get_value(child) else {
        return 0;
    };
    if !crate::execution::arc_bridge::arc_set_object_field(owner, name, &value) {
        aot_with_value_mut(owner, |object| {
            if let RuntimeValue::Object(fields) = object
                && let Some(slot) = fields.get_mut(name)
            {
                *slot = value;
            }
        });
    }
    owner
}

pub extern "C" fn aot_set_field_i64(obj: u64, ptr: *const std::ffi::c_char, value: i64) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(obj) {
        return adesh_runtime::set_field_int(obj, ptr, value);
    }
    if ptr.is_null() {
        return 0;
    }
    let Ok(name) = (unsafe { std::ffi::CStr::from_ptr(ptr) }).to_str() else {
        return 0;
    };
    let val = RuntimeValue::I64(value);
    if crate::execution::arc_bridge::arc_set_object_field(obj, name, &val) {
        return obj;
    }
    aot_with_value_mut(obj, |v| {
        if let RuntimeValue::Object(fields) = v {
            if let Some(slot) = fields.get_mut(name) {
                *slot = val;
            } else {
                fields.insert(name.to_owned(), val);
            }
        }
    });
    note_bridge_field(obj, name);
    with_aot_field_handles(|fh| {
        if !fh.is_empty() {
            fh.remove(&(obj, name.to_owned()));
        }
    });
    obj
}

pub extern "C" fn aot_get_field_str(obj_handle: u64, field_ptr: *const std::ffi::c_char) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(obj_handle) {
        return adesh_runtime::aot_get_field_str(obj_handle, field_ptr);
    }
    if field_ptr.is_null() {
        return aot_store_value(RuntimeValue::Null);
    }
    let field_name = match unsafe { std::ffi::CStr::from_ptr(field_ptr).to_str() } {
        Ok(s) => s,
        Err(_) => return aot_store_value(RuntimeValue::Null),
    };

    if let Some(value) = adesh_runtime::packed_enum_field(obj_handle, field_name) {
        return value;
    }

    // Avoid interning a field-name handle and cloning the entire object.
    if !with_aot_collection_instances(|m| m.contains_key(&obj_handle)) {
        if let Some(Some(value)) = aot_with_value_ref(obj_handle, |v| match v {
            RuntimeValue::Object(fields) => Some(
                fields
                    .get(field_name)
                    .cloned()
                    .unwrap_or(RuntimeValue::Null),
            ),
            _ => None,
        }) {
            return if is_container_runtime_value(&value) {
                field_container_handle(obj_handle, field_name, value)
            } else {
                runtime_value_to_raw_or_handle(value)
            };
        }
    }

    // Delegate to the handle-based getter so string/array/tuple `.len`/`.length`
    // field access matches method-call semantics (previously only Object fields
    // were resolved here, so `"hi".length` returned null on Adesh Native JIT).
    let field_handle = aot_store_value(RuntimeValue::String(field_name.to_string()));
    aot_get_field(obj_handle, field_handle)
}

pub extern "C" fn aot_set_class_tag(obj_handle: u64, cls_val: u64) -> u64 {
    let cls_name = match get_string_value(cls_val) {
        Some(s) => s,
        None => return obj_handle,
    };
    with_aot_runtime_values(|values| {
        if let Some(RuntimeValue::Object(obj)) = values.get_mut(obj_handle) {
            obj.insert(
                "__class".to_string(),
                RuntimeValue::String(cls_name.clone()),
            );
        }
    });
    with_bridge_object_fields(|fields| {
        fields.entry(obj_handle).or_default();
    });
    let parent_complete = adesh_runtime::native_abi::class_parent_of(&cls_name).is_none();
    with_bridge_class_state(|state| {
        state.insert(obj_handle, (false, parent_complete));
    });
    obj_handle
}

pub extern "C" fn aot_finish_class_object(obj_handle: u64) {
    with_bridge_class_state(|state| {
        state.insert(obj_handle, (true, true));
    });
}

pub extern "C" fn aot_mark_parent_complete(obj_handle: u64) {
    with_bridge_class_state(|state| {
        let entry = state.entry(obj_handle).or_insert((false, false));
        entry.1 = true;
    });
}

pub extern "C" fn aot_register_class_drop(name: *const std::ffi::c_char, drop_fn: u64) {
    if name.is_null() {
        return;
    }
    let Ok(class_name) = (unsafe { std::ffi::CStr::from_ptr(name) }).to_str() else {
        return;
    };
    with_bridge_class_drops(|drops| {
        drops.insert(class_name.to_string(), drop_fn as usize);
    });
}

pub extern "C" fn aot_abort_class_if_exception(obj_handle: u64) {
    if aot_has_exception() != 0 {
        aot_free_handle(obj_handle);
    } else {
        aot_finish_class_object(obj_handle);
    }
}

pub extern "C" fn aot_register_interface(target_val: u64, iface_val: u64) -> u64 {
    if let (Some(target), Some(iface)) = (get_string_value(target_val), get_string_value(iface_val))
    {
        with_aot_extend_interfaces(|map| {
            let entry = map.entry(target).or_default();
            if !entry.contains(&iface) {
                entry.push(iface);
            }
        });
    }
    0
}

fn aot_implements_interface(type_name: &str, iface_name: &str) -> bool {
    with_aot_extend_interfaces(|map| {
        map.get(type_name)
            .map_or(false, |list| list.iter().any(|i| i == iface_name))
    })
}

pub extern "C" fn aot_instanceof(target: u64, class_val: u64) -> i64 {
    let class_name = match get_string_value(class_val) {
        Some(s) => s,
        None => {
            if let Some(RuntimeValue::Object(obj)) = aot_get_value(class_val) {
                if let Some(RuntimeValue::String(s)) = obj
                    .get("name")
                    .or_else(|| obj.get("__class"))
                    .or_else(|| obj.get("__struct"))
                {
                    s.clone()
                } else {
                    return 0;
                }
            } else {
                return 0;
            }
        }
    };
    if let Some(enum_name_handle) = adesh_runtime::packed_enum_field(target, "__enum") {
        if let Some(enum_name) = adesh_runtime::get_string_val(enum_name_handle)
            .or_else(|| get_string_value(enum_name_handle))
        {
            if enum_name == class_name || aot_implements_interface(&enum_name, &class_name) {
                return 1;
            }
        }
    }
    let target_val = match aot_get_value(target) {
        Some(v) => v,
        None => unpack_aot_arg(target),
    };
    match target_val {
        RuntimeValue::Object(obj) => {
            let mut current = obj
                .get("__class")
                .or_else(|| obj.get("__struct"))
                .or_else(|| obj.get("__enum"))
                .and_then(|v| match v {
                    RuntimeValue::String(s) => Some(s.clone()),
                    _ => None,
                });
            // Walk the inheritance registry filled by `aot_register_class`.
            let mut depth = 0;
            while let Some(name) = current {
                if name == class_name || aot_implements_interface(&name, &class_name) {
                    return 1;
                }
                depth += 1;
                if depth > 256 {
                    break;
                }
                current = adesh_runtime::native_abi::class_parent_of(&name);
            }
            0
        }
        _ => 0,
    }
}

pub extern "C" fn aot_iter_items(iter_handle: u64) -> u64 {
    if let Some(rv) = aot_get_value(iter_handle) {
        match rv {
            RuntimeValue::Object(obj) => {
                let keys: Vec<RuntimeValue> = obj
                    .keys()
                    .filter(|k| !k.starts_with("__"))
                    .cloned()
                    .map(RuntimeValue::String)
                    .collect();
                return aot_store_value(RuntimeValue::Array(keys));
            }
            RuntimeValue::Set(set) => {
                let vals: Vec<RuntimeValue> = set.into_iter().collect();
                return aot_store_value(RuntimeValue::Array(vals));
            }
            _ => {}
        }
    }
    iter_handle
}

pub extern "C" fn aot_spread(handle: u64) -> u64 {
    let value = aot_get_value(handle).unwrap_or_else(|| unpack_aot_arg(handle));
    aot_store_value(crate::backends::common::builtins::arrays::runtime_spread(
        &[value],
    ))
}

pub extern "C" fn aot_value_strict_eq(h1: u64, h2: u64) -> i64 {
    use crate::backends::common::builtins::comparison::{
        is_identity_value, runtime_values_strict_equal,
    };
    let v1 = aot_get_value(h1).unwrap_or_else(|| unpack_aot_arg(h1));
    let v2 = aot_get_value(h2).unwrap_or_else(|| unpack_aot_arg(h2));
    if is_identity_value(&v1) || is_identity_value(&v2) {
        (h1 == h2) as i64
    } else {
        runtime_values_strict_equal(&v1, &v2) as i64
    }
}

pub extern "C" fn aot_value_eq(h1: u64, h2: u64) -> i64 {
    // Prefer handle-table lookups, but also accept raw/C-string forms so
    // `obj.tag == other.tag` works when fields were re-boxed as distinct handles.
    // Use `runtime_values_equal` so compact `Int(16)` equals typed `I32(16)` —
    // PartialEq on RuntimeValue is discriminant-strict and broke find_index.
    let v1 = aot_get_value(h1).unwrap_or_else(|| unpack_aot_arg(h1));
    let v2 = aot_get_value(h2).unwrap_or_else(|| unpack_aot_arg(h2));
    if crate::backends::common::builtins::comparison::runtime_values_equal(&v1, &v2) {
        1
    } else {
        0
    }
}

/// Null coalescing: return left if not null, otherwise right.
/// Expects two handles: left, right. Returns a handle to the result.
pub extern "C" fn aot_null_coalesce(left: u64, right: u64) -> u64 {
    let v = aot_get_value(left).unwrap_or(RuntimeValue::Null);
    match v {
        RuntimeValue::Null => aot_store_value(aot_get_value(right).unwrap_or(RuntimeValue::Null)),
        _ => left,
    }
}

/// Expects handles: object, field-name string, value.
pub extern "C" fn aot_set_field(obj_handle: u64, field_handle: u64, val_handle: u64) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(obj_handle) {
        return adesh_runtime::aot_set_field(obj_handle, field_handle, val_handle);
    }
    let field_name = match get_string_value(field_handle) {
        Some(s) => s,
        None => return 0,
    };

    let value = aot_get_value(val_handle).unwrap_or_else(|| unpack_aot_arg(val_handle));

    if crate::execution::arc_bridge::arc_set_object_field(obj_handle, &field_name, &value) {
        return obj_handle;
    }

    with_aot_runtime_values(|values| {
        if let Some(RuntimeValue::Object(obj)) = values.get_mut(obj_handle) {
            obj.insert(field_name.clone(), value.clone());
        }
    });
    note_bridge_field(obj_handle, &field_name);
    // Keep the stable field-handle cache coherent for container fields.
    // Prefer the caller's handle when tagged so `let a=[]; o.x=a; a.push(1)`
    // and `o.x.push(1)` share identity.
    if is_container_runtime_value(&value) {
        if adesh_runtime::is_handle_tagged(val_handle) && aot_get_value(val_handle).is_some() {
            let key = (obj_handle, field_name.clone());
            with_aot_field_handles(|fh| {
                if let Some(old) = fh.insert(key, val_handle) {
                    if old != val_handle {
                        with_aot_handle_field_owners(|owners| {
                            owners.remove(&old);
                        });
                    }
                }
            });
            with_aot_handle_field_owners(|owners| {
                owners.insert(val_handle, (obj_handle, field_name));
            });
        } else {
            let _ = field_container_handle(obj_handle, &field_name, value);
        }
    } else {
        with_aot_field_handles(|fh| {
            fh.remove(&(obj_handle, field_name));
        });
    }
    obj_handle
}

/// Get an object field and return it as a value handle.
pub extern "C" fn aot_get_field(obj_handle: u64, field_handle: u64) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(obj_handle) {
        return adesh_runtime::aot_get_field(obj_handle, field_handle);
    }
    let field_name = match get_string_val(field_handle) {
        Some(s) => s,
        None => return aot_store_value(RuntimeValue::Null),
    };

    // NativeFn namespace objects (Math/JSON/…) live in AOT_COLLECTION_INSTANCES.
    // Resolve constants like `Math.PI` from that map before the empty placeholder
    // RuntimeValue::Object stored alongside the handle.
    let col_field = with_aot_collection_instances(|map| {
        map.get(&obj_handle).and_then(|v| match v {
            Value::Object(methods) => methods.get(&field_name).cloned(),
            _ => None,
        })
    });
    if let Some(val) = col_field {
        match val {
            Value::Function(_) => {
                // Method references stay on the namespace; callers use aot_call_method.
                return aot_store_value(RuntimeValue::Null);
            }
            other => return aot_store_value(ast_value_to_runtime_value(&other)),
        }
    }

    let resolved_obj = Some(unpack_aot_arg(obj_handle));

    match resolved_obj {
        Some(RuntimeValue::Object(obj)) => {
            let value = obj.get(&field_name).cloned().unwrap_or(RuntimeValue::Null);
            if is_container_runtime_value(&value) {
                field_container_handle(obj_handle, &field_name, value)
            } else {
                runtime_value_to_raw_or_handle(value)
            }
        }
        Some(RuntimeValue::Array(arr)) => {
            let value = match field_name.as_str() {
                "len" | "length" => RuntimeValue::Int(arr.len() as i64),
                "capacity" => RuntimeValue::Int(arr.capacity() as i64),
                "metadata_size" => {
                    let first_elem_size = arr
                        .first()
                        .map(|v| match v {
                            RuntimeValue::U8(_) | RuntimeValue::I8(_) | RuntimeValue::Bool(_) => 1,
                            RuntimeValue::U16(_) | RuntimeValue::I16(_) => 2,
                            RuntimeValue::U32(_)
                            | RuntimeValue::I32(_)
                            | RuntimeValue::F32(_)
                            | RuntimeValue::Char(_) => 4,
                            _ => 8,
                        })
                        .unwrap_or(8);
                    if first_elem_size <= 4 {
                        RuntimeValue::Int(16)
                    } else {
                        RuntimeValue::Int(24)
                    }
                }
                _ => RuntimeValue::Null,
            };
            aot_store_value(value)
        }
        Some(RuntimeValue::DynArray {
            data,
            element_type,
            tracked_capacity,
            ..
        }) => {
            let value = match field_name.as_str() {
                "len" | "length" => RuntimeValue::Int(data.len() as i64),
                "capacity" => {
                    RuntimeValue::Int(tracked_capacity.unwrap_or_else(|| data.capacity()) as i64)
                }
                "metadata_size" => {
                    let metadata = if element_type.starts_with("u8")
                        || element_type.starts_with("i8")
                        || element_type.starts_with("u16")
                        || element_type.starts_with("i16")
                        || element_type.starts_with("u32")
                        || element_type.starts_with("i32")
                        || element_type.starts_with("f32")
                    {
                        16
                    } else {
                        24
                    };
                    RuntimeValue::Int(metadata as i64)
                }
                _ => RuntimeValue::Null,
            };
            aot_store_value(value)
        }
        Some(RuntimeValue::RawArray(_, arr)) => {
            let value = match field_name.as_str() {
                "len" | "length" => RuntimeValue::Int(arr.len() as i64),
                "capacity" => RuntimeValue::Int(arr.len() as i64),
                "metadata_size" => RuntimeValue::Int(0),
                _ => RuntimeValue::Null,
            };
            aot_store_value(value)
        }
        Some(RuntimeValue::Tuple(tup)) => {
            let value = match field_name.as_str() {
                "len" | "length" => RuntimeValue::Int(tup.len() as i64),
                "capacity" => RuntimeValue::Int(tup.len() as i64),
                "metadata_size" => RuntimeValue::Int(0),
                _ => RuntimeValue::Null,
            };
            aot_store_value(value)
        }
        Some(RuntimeValue::String(s)) => {
            let value = match field_name.as_str() {
                "len" | "length" => RuntimeValue::Int(s.chars().count() as i64),
                _ => RuntimeValue::Null,
            };
            aot_store_value(value)
        }
        _ => aot_store_value(RuntimeValue::Null),
    }
}

// Exception Handling Bridge
pub extern "C" fn aot_has_exception() -> i64 {
    crate::backends::common::builtins::CURRENT_EXCEPTION
        .with(|exc| if exc.borrow().is_some() { 1 } else { 0 })
}

pub extern "C" fn aot_get_exception() -> u64 {
    crate::backends::common::builtins::CURRENT_EXCEPTION.with(|exc| {
        if let Some(val) = exc.borrow_mut().take() {
            aot_store_value(val)
        } else {
            aot_store_value(RuntimeValue::Null)
        }
    })
}

pub extern "C" fn aot_clear_exception() -> i64 {
    let _before =
        crate::backends::common::builtins::CURRENT_EXCEPTION.with(|exc| exc.borrow_mut().take());
    0
}

/// `adesh_thread_spawn` for the JIT, whose exceptions are kept here.
pub extern "C" fn aot_thread_spawn(callee: usize, arg: u64) -> u64 {
    adesh_runtime::threading::start_thread(move || {
        let result = adesh_runtime::native_abi::call_callable(callee, &[arg as i64]);
        let failure = crate::backends::common::builtins::CURRENT_EXCEPTION
            .with(|exc| exc.borrow_mut().take());
        let Some(value) = failure else {
            return result;
        };
        let id = std::thread::current().id();
        eprintln!("[thread {id:?} error]: {}", value.as_string());
        0
    })
}

pub extern "C" fn aot_throw_exception(val_handle: u64) -> i64 {
    let val = element_word(val_handle);
    // The caller gave its owner of an instance away.
    aot_release_instance(val_handle);
    // Dropping the exception from before can run a destructor.
    let _before = crate::backends::common::builtins::CURRENT_EXCEPTION
        .with(|exc| exc.borrow_mut().replace(val));
    0
}

// Array type conversions
pub unsafe extern "C" fn aot_array_to_fixed(
    arr_handle: u64,
    type_handle_or_ptr: u64,
    cap: i64,
) -> u64 {
    let arr = unpack_aot_arg(arr_handle);
    let type_str = get_string_val(type_handle_or_ptr).unwrap_or_else(|| "any".to_string());
    let res = crate::backends::common::builtins::objects::runtime_array_to_fixed(&[
        arr,
        RuntimeValue::String(type_str),
        RuntimeValue::Int(cap),
    ]);
    aot_store_value(res)
}

pub unsafe extern "C" fn aot_array_to_fixed_raw(
    arr_handle: u64,
    type_handle_or_ptr: u64,
    size: i64,
) -> u64 {
    let arr = unpack_aot_arg(arr_handle);
    let type_str = get_string_val(type_handle_or_ptr).unwrap_or_else(|| "any".to_string());
    let res = crate::backends::common::builtins::objects::runtime_array_to_fixed_raw(&[
        arr,
        RuntimeValue::String(type_str),
        RuntimeValue::Int(size),
    ]);
    aot_store_value(res)
}

pub unsafe extern "C" fn aot_array_to_raw(arr_handle: u64, type_handle_or_ptr: u64) -> u64 {
    let arr = unpack_aot_arg(arr_handle);
    let type_str = get_string_val(type_handle_or_ptr).unwrap_or_else(|| "any".to_string());
    let res = crate::backends::common::builtins::objects::runtime_array_to_raw(&[
        arr,
        RuntimeValue::String(type_str),
    ]);
    aot_store_value(res)
}

pub unsafe extern "C" fn aot_array_to_dynamic(arr_handle: u64, type_handle_or_ptr: u64) -> u64 {
    let arr = unpack_aot_arg(arr_handle);
    let type_str = get_string_val(type_handle_or_ptr).unwrap_or_else(|| "any".to_string());
    if !crate::backends::common::builtins::objects::elements_fit(&arr, &type_str) {
        crate::backends::common::builtins::arrays::set_array_error(&format!(
            "value is out of range for {type_str}"
        ));
        return adesh_runtime::INDEX_ERROR_WORD;
    }
    let res = crate::backends::common::builtins::objects::runtime_array_to_dynamic(&[
        arr,
        RuntimeValue::String(type_str),
    ]);
    aot_store_value(res)
}

// Method calls and array operations
pub unsafe extern "C" fn aot_call_method(
    obj_handle: u64,
    method_name_ptr_or_handle: u64,
    args_ptr: *const u64,
    arg_count: usize,
) -> u64 {
    let named = get_string_val(method_name_ptr_or_handle);
    let weak_op = named.as_deref().and_then(|method_name| {
        if adesh_runtime::weak_instance::is_operation(method_name) {
            Some(method_name)
        } else if arg_count == 0 {
            adesh_runtime::weak_instance::operation_for(method_name).filter(|_| {
                crate::backends::common::builtins::weak_instance::is_observer(
                    obj_handle,
                    &BRIDGE_INSTANCES,
                )
            })
        } else {
            None
        }
    });
    if let Some(method_name) = weak_op {
        use crate::backends::common::builtins::weak_instance::{Outcome, call};
        let is_live = |handle: u64| {
            let mut is_unowned = false;
            BRIDGE_INSTANCES.with_owners(&mut |owners| is_unowned = owners.is_unowned(handle));
            !is_unowned
                && aot_with_value_ref(handle, is_class_instance) == Some(true)
                && !with_bridge_destroying(|set| set.contains(&handle))
        };
        return match call(obj_handle, method_name, &BRIDGE_INSTANCES, is_live) {
            Outcome::Value(value) => aot_store_value(value),
            Outcome::Word(word) => word,
            Outcome::Error(message) => raise_index_error(&message),
        };
    }
    if obj_handle == adesh_runtime::immediate::NULL_WORD
        && let Some(method) = named.as_deref()
        && method != "toString"
    {
        return raise_index_error(&format!("Unknown method: '{method}'"));
    }
    if adesh_runtime::is_adesh_runtime_handle(obj_handle) {
        return unsafe {
            adesh_runtime::aot_call_method(
                obj_handle,
                method_name_ptr_or_handle,
                args_ptr,
                arg_count,
            )
        };
    }
    let method_name = if let Some(s) = named {
        s
    } else {
        return aot_store_value(RuntimeValue::Null);
    };

    // Handle `__new_date` — Date() constructor: create a date object with
    // `__date_ts` set to the current UTC milliseconds (matches the
    // interpreter's `Date` builtin and Cranelift JIT's `__new_Date`).
    if method_name == "__new_date" {
        let ts_ms: i128 = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i128)
            .unwrap_or(0);
        let mut m = crate::utils::collections::ObjectMap::default();
        m.insert(
            "__date_ts".into(),
            RuntimeValue::BigInt(num_bigint::BigInt::from(ts_ms)),
        );
        return aot_store_value(RuntimeValue::Object(m.into()));
    }

    let raw_args = if args_ptr.is_null() || arg_count == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(args_ptr, arg_count) }
    };

    // Check if this object is a Collection instance
    let col_opt = with_aot_collection_instances(|map| map.get(&obj_handle).cloned());
    if let Some(Value::Object(methods)) = col_opt {
        if let Some(Value::Function(crate::parsing::ast::NativeFn(f))) = methods.get(&method_name) {
            let mut ast_args = Vec::with_capacity(raw_args.len());
            for &arg_handle in raw_args {
                ast_args.push(handle_to_ast_arg(arg_handle));
            }
            let mut env = crate::parsing::ast::NoopEnv;
            match f(&mut env, ast_args) {
                Ok(ret_val) => {
                    // `Collections.Vec()` / similar constructors return an
                    // Object of NativeFn methods — keep them in
                    // AOT_COLLECTION_INSTANCES (ast_value_to_runtime_value
                    // would turn Functions into Null).
                    if let Value::Object(ref map) = ret_val {
                        if map.values().any(|v| matches!(v, Value::Function(_))) {
                            return store_nativefn_namespace(ret_val);
                        }
                    }
                    let rv = ast_value_to_runtime_value(&ret_val);
                    return aot_store_value(rv);
                }
                Err(e) => {
                    // Surface callback/thread errors instead of silent null
                    // (matches interpreter stderr for spawn failures).
                    eprintln!("{e}");
                    return aot_store_value(RuntimeValue::Null);
                }
            }
        }
    }

    let mut obj = unpack_aot_arg(obj_handle);
    // `object.f(x)` calls the function that the object holds as `f`.
    if let RuntimeValue::Object(fields) = &obj
        && let Some(closure) = fields.get(&method_name).and_then(function_word)
    {
        if raw_args.len() > 3 {
            return raise_index_error("a function in an object takes three arguments at most");
        }
        // Closures take integers as words.
        let argument = |at: usize| {
            let &word = raw_args.get(at)?;
            match aot_get_value(word) {
                Some(RuntimeValue::Int(number) | RuntimeValue::I64(number)) => Some(number as u64),
                _ => Some(word),
            }
        };
        let words = std::array::from_fn(|at| argument(at).unwrap_or(0));
        // SAFETY: only closures of the program become function values.
        return unsafe { invoke_closure(closure, words) };
    }
    // A thread is an integer.
    if method_name == "join"
        && raw_args.is_empty()
        && let RuntimeValue::Int(id) | RuntimeValue::I64(id) = obj
    {
        let result = adesh_runtime::adesh_thread_join(id as u64);
        return aot_store_value(unpack_aot_arg(result));
    }
    if crate::backends::common::builtins::objects::lacks_method(&obj, &method_name) {
        return raise_index_error(&format!("Unknown method: '{method_name}'"));
    }
    let index = raw_args.first().map(|&arg| unpack_aot_arg(arg));
    if let Some(result) = crate::backends::common::builtins::arrays::pop_method(
        &mut obj,
        &method_name,
        index.as_ref(),
    ) {
        return match result {
            Ok(element) => {
                aot_update_value(obj_handle, obj);
                aot_store_value(element)
            }
            Err(message) => raise_index_error(message),
        };
    }
    let mut method_args = Vec::with_capacity(2 + raw_args.len());
    method_args.push(obj);
    method_args.push(RuntimeValue::String(method_name.clone()));
    for &arg_handle in raw_args {
        method_args.push(element_word(arg_handle));
    }

    let res = crate::backends::common::builtins::objects::runtime_call_method(&method_args);
    // Mutating container methods return a replacement receiver. Store it back
    // into the original handle so `let a = [1]; a.push(2);` sees the update.
    if is_receiver_replacing_method(&method_name)
        && matches!(
            res,
            RuntimeValue::Array(_)
                | RuntimeValue::DynArray { .. }
                | RuntimeValue::RawArray(_, _)
                | RuntimeValue::Set(_)
                | RuntimeValue::Object(_)
                | RuntimeValue::Tuple(_)
        )
    {
        aot_update_value(obj_handle, res.clone());
    }
    aot_store_value(res)
}

pub unsafe extern "C" fn aot_collections_new(
    type_handle: u64,
    args_ptr: *const u64,
    arg_count: usize,
) -> u64 {
    let type_name = match get_string_val(type_handle) {
        Some(s) => s,
        None => return aot_store_value(RuntimeValue::Null),
    };

    let raw_args = if args_ptr.is_null() || arg_count == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(args_ptr, arg_count) }
    };

    let mut ast_args = Vec::with_capacity(raw_args.len());
    for &arg_handle in raw_args {
        let rv = unpack_aot_arg(arg_handle);
        ast_args.push(runtime_value_to_ast_value(&rv));
    }

    let registry = crate::stdlib::create_stdlib();
    if let Some(col_init) = registry.get("Collections") {
        let mut env = crate::parsing::ast::NoopEnv;
        if let Ok(Value::Object(constructors)) = col_init(&mut env, vec![]) {
            if let Some(Value::Function(crate::parsing::ast::NativeFn(ctor))) =
                constructors.get(&type_name)
            {
                if let Ok(inst) = ctor(&mut env, ast_args) {
                    let handle = aot_store_value(RuntimeValue::Object(
                        crate::utils::collections::ObjectMap::default(),
                    ));
                    with_aot_collection_instances(|map| {
                        map.insert(handle, inst);
                    });
                    return handle;
                }
            }
        }
    }

    aot_store_value(RuntimeValue::Null)
}

/// Store a `Value::Object` of NativeFn methods (and constants) in
/// `AOT_COLLECTION_INSTANCES` so `aot_call_method` / `aot_get_field` can
/// dispatch like Collections instances.
fn store_nativefn_namespace(obj: Value) -> u64 {
    // Placeholder RuntimeValue so handle tagging / wrap_ptr identity works.
    // Field reads prefer the NativeFn map below.
    let handle = aot_store_value(RuntimeValue::Object(
        crate::utils::collections::ObjectMap::default(),
    ));
    with_aot_collection_instances(|map| {
        map.insert(handle, obj);
    });
    handle
}

fn build_stdlib_namespace_object(name: &str) -> Option<Value> {
    let registry = crate::stdlib::create_stdlib();
    let mut env = crate::parsing::ast::NoopEnv;
    if let Some(init) = registry.get(name) {
        if let Ok(v) = init(&mut env, vec![]) {
            return Some(v);
        }
    }
    // Fall back: assemble `{ method: NativeFn }` from `Name.method` registry entries
    // (used for JSON, which is registered as `JSON.parse` etc., not as a factory).
    let prefix = format!("{name}.");
    let mut methods: crate::utils::collections::ObjectMap<Value> =
        crate::utils::collections::ObjectMap::default();
    for full in registry.all_names() {
        if let Some(method) = full.strip_prefix(&prefix) {
            if let Some(func) = registry.get(full) {
                methods.insert(
                    method.to_string(),
                    Value::Function(crate::parsing::ast::NativeFn(func)),
                );
            }
        }
    }
    if methods.is_empty() {
        None
    } else {
        Some(Value::Object(std::sync::Arc::new(methods)))
    }
}

fn aot_stdlib_ns_module(name: &str) -> u64 {
    match build_stdlib_namespace_object(name) {
        Some(obj) => store_nativefn_namespace(obj),
        None => aot_store_value(RuntimeValue::Null),
    }
}

pub extern "C" fn adesh_std_math_module() -> u64 {
    aot_stdlib_ns_module("Math")
}

pub extern "C" fn adesh_std_simd_module() -> u64 {
    aot_stdlib_ns_module("Simd")
}

pub extern "C" fn adesh_std_cmath_module() -> u64 {
    aot_stdlib_ns_module("cmath")
}

pub extern "C" fn adesh_std_json_module() -> u64 {
    aot_stdlib_ns_module("JSON")
}

pub extern "C" fn adesh_std_regex_module() -> u64 {
    aot_stdlib_ns_module("Regex")
}

pub extern "C" fn adesh_std_random_module() -> u64 {
    aot_stdlib_ns_module("Random")
}

pub extern "C" fn adesh_std_encoding_module() -> u64 {
    aot_stdlib_ns_module("Encoding")
}

pub extern "C" fn adesh_std_compression_module() -> u64 {
    aot_stdlib_ns_module("Compression")
}

pub extern "C" fn adesh_std_crypto_module() -> u64 {
    aot_stdlib_ns_module("Crypto")
}

pub extern "C" fn adesh_std_fs_module() -> u64 {
    // Factory is registered as lowercase `fs`.
    aot_stdlib_ns_module("fs")
}

pub extern "C" fn adesh_std_thread_module() -> u64 {
    // Registry factories are `thread` / `Thread`.
    aot_stdlib_ns_module("thread")
}

pub extern "C" fn adesh_std_collections_module() -> u64 {
    aot_stdlib_ns_module("Collections")
}

pub extern "C" fn adesh_std_io_module() -> u64 {
    // Prefer NativeFn `IO` namespace when not using the inlined IO.adesh class API.
    aot_stdlib_ns_module("IO")
}

pub extern "C" fn adesh_std_path_module() -> u64 {
    aot_stdlib_ns_module("Path")
}

pub extern "C" fn adesh_std_env_module() -> u64 {
    aot_stdlib_ns_module("Env")
}

pub extern "C" fn adesh_std_process_module() -> u64 {
    aot_stdlib_ns_module("Process")
}

pub extern "C" fn adesh_std_time_module() -> u64 {
    aot_stdlib_ns_module("Time")
}

pub extern "C" fn adesh_std_parallel_module() -> u64 {
    aot_stdlib_ns_module("Parallel")
}

/// Call a free function from `create_stdlib()` by name (path_sep, envGet, …).
pub unsafe extern "C" fn aot_stdlib_builtin_call(
    name_handle: u64,
    args_ptr: *const u64,
    arg_count: usize,
) -> u64 {
    let name = match get_string_val(name_handle) {
        Some(s) => s,
        None => return aot_store_value(RuntimeValue::Null),
    };
    let registry = crate::stdlib::create_stdlib();
    let Some(func) = registry.get(&name) else {
        return aot_store_value(RuntimeValue::Null);
    };
    let raw_args = if args_ptr.is_null() || arg_count == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(args_ptr, arg_count) }
    };
    let mut ast_args = Vec::with_capacity(raw_args.len());
    for &h in raw_args {
        let rv = unpack_aot_arg(h);
        ast_args.push(runtime_value_to_ast_value(&rv));
    }
    let mut env = crate::parsing::ast::NoopEnv;
    match func(&mut env, ast_args) {
        Ok(v) => aot_store_value(ast_value_to_runtime_value(&v)),
        Err(_) => aot_store_value(RuntimeValue::Null),
    }
}

/// `fileOpen` for JIT code. `adesh_runtime::fileOpen` cannot serve it: the JIT
/// keeps its values in this module's table, not in the runtime's. The file
/// stays open until `fileRelease` or the end of the process.
pub extern "C" fn jit_file_open(path: u64, flags: i64, mode: i64) -> u64 {
    let Some(path) = get_string_val(path).and_then(|p| std::ffi::CString::new(p).ok()) else {
        return 0;
    };
    let fd = adesh_runtime::sys_open(path.as_ptr() as u64, flags, mode);
    if fd < 0 {
        return 0;
    }
    let mut fields = crate::utils::collections::ObjectMap::default();
    fields.insert("fd".to_string(), RuntimeValue::Int(fd));
    aot_store_value(RuntimeValue::Object(fields))
}

/// Call a closure cell of JIT code. A function ignores the arguments it does
/// not take.
///
/// # Safety
/// `cb_ptr` must be zero or a live cell that starts with the address of a
/// function of integer arguments in the platform C ABI.
unsafe fn invoke_closure(cb_ptr: u64, [arg0, arg1, arg2]: [u64; 3]) -> u64 {
    if cb_ptr == 0 {
        return 0;
    }
    // SAFETY: guaranteed by the caller.
    let code_ptr = unsafe { *(cb_ptr as *const usize) };
    if code_ptr == 0 {
        return 0;
    }
    // The closure is in r10. RSP must be a multiple of 16 at the `call`: the
    // callee uses `movaps` on its frame.
    #[cfg(all(target_arch = "x86_64", target_os = "windows"))]
    {
        // Win64 callees may use the 32-byte shadow space above the return address.
        let ret: u64;
        // SAFETY: guaranteed by the caller; r15 and the stack are restored.
        unsafe {
            std::arch::asm!(
                "push r15",
                "mov r15, rsp",
                "and rsp, -16",
                "sub rsp, 32",
                "call rax",
                "mov rsp, r15",
                "pop r15",
                in("rax") code_ptr,
                in("rcx") arg0,
                in("rdx") arg1,
                in("r8") arg2,
                in("r10") cb_ptr,
                lateout("rax") ret,
                clobber_abi("C"),
            );
        }
        ret
    }
    #[cfg(all(target_arch = "x86_64", not(target_os = "windows")))]
    {
        let ret: u64;
        // SAFETY: guaranteed by the caller; r15 and the stack are restored.
        unsafe {
            std::arch::asm!(
                "push r15",
                "mov r15, rsp",
                "and rsp, -16",
                "call rax",
                "mov rsp, r15",
                "pop r15",
                in("rax") code_ptr,
                in("rdi") arg0,
                in("rsi") arg1,
                in("rdx") arg2,
                in("r10") cb_ptr,
                lateout("rax") ret,
                clobber_abi("C"),
            );
        }
        ret
    }
    #[cfg(any(target_arch = "aarch64", target_arch = "riscv64"))]
    {
        // SAFETY: the checked cell remains live throughout this call.
        unsafe { adesh_runtime::native_abi::call_native_closure(cb_ptr, [arg0, arg1, arg2, 0]) }
    }
    #[cfg(not(any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )))]
    {
        // SAFETY: guaranteed by the caller.
        let func: extern "C" fn(u64, u64, u64) -> u64 = unsafe { std::mem::transmute(code_ptr) };
        func(arg0, arg1, arg2)
    }
}

unsafe fn invoke_closure_0(cb_ptr: u64) -> u64 {
    // SAFETY: the contract is the same.
    unsafe { invoke_closure(cb_ptr, [0; 3]) }
}

unsafe fn invoke_closure_1(cb_ptr: u64, arg: u64) -> u64 {
    // SAFETY: the contract is the same.
    unsafe { invoke_closure(cb_ptr, [arg, 0, 0]) }
}

unsafe fn invoke_closure_2(cb_ptr: u64, arg0: u64, arg1: u64) -> u64 {
    // SAFETY: the contract is the same.
    unsafe { invoke_closure(cb_ptr, [arg0, arg1, 0]) }
}

/// The closure cell that `callee` is: its address, or the handle of a closure
/// that was stored in a container.
fn closure_cell(callee: u64) -> Option<u64> {
    if !adesh_runtime::is_handle_tagged(callee) {
        // Nothing is mapped at the lowest addresses.
        return (callee >= 0x10000).then_some(callee);
    }
    function_word(&aot_get_value(callee)?)
}

/// The closure that `callee` is, for compiled code that calls it directly. An
/// exception is pending if it is none.
pub extern "C" fn aot_closure_of(callee: u64) -> u64 {
    closure_cell(callee).unwrap_or_else(|| raise_index_error("type 'value' is not callable"))
}

fn array_elements_raw(val: RuntimeValue) -> Vec<(u64, RuntimeValue)> {
    let data = match val {
        RuntimeValue::Array(arr) => arr,
        RuntimeValue::DynArray { data, .. } => data,
        RuntimeValue::RawArray(_, arr) => arr,
        _ => return Vec::new(),
    };
    data.into_iter()
        .map(|v| {
            let raw = match &v {
                RuntimeValue::Instance(instance) => instance.borrowed_handle(),
                _ => runtime_value_to_raw_or_handle(v.clone()),
            };
            (raw, v)
        })
        .collect()
}

pub unsafe extern "C" fn aot_parallel_for_each(start: i64, end: i64, cb_ptr: u64) -> u64 {
    if cb_ptr == 0 || start >= end {
        return 0;
    }
    for i in start..end {
        let handle = aot_store_value(RuntimeValue::Int(i));
        unsafe { invoke_closure_1(cb_ptr, handle) };
        if aot_has_exception() != 0 {
            return adesh_runtime::INDEX_ERROR_WORD;
        }
    }
    0
}

pub unsafe extern "C" fn aot_array_for_each(target_handle: u64, cb_ptr: u64) -> u64 {
    if cb_ptr == 0 {
        return 0;
    }
    let val = unpack_aot_arg(target_handle);
    // Pass raw scalars (not boxed handles) so lambda params typed as Int/Bool
    // print and compare correctly.
    for (raw, _owner) in array_elements_raw(val) {
        unsafe { invoke_closure_1(cb_ptr, raw) };
        if aot_has_exception() != 0 {
            return adesh_runtime::INDEX_ERROR_WORD;
        }
    }
    0
}

/// `arr.some(cb)`, `arr.every(cb)`, `arr.find(cb)` and `arr.findIndex(cb)`,
/// which `query` numbers from 0 in this order. The result is a handle.
pub extern "C" fn aot_array_query(array: u64, callback: u64, query: i64) -> u64 {
    let every = query == 1;
    let mut found = None;
    let items = array_elements_raw(unpack_aot_arg(array));
    for (index, (raw, item)) in items.into_iter().enumerate() {
        // SAFETY: the type checker only accepts a function here, and function
        // values in compiled code are closure pointers.
        let result = unsafe { invoke_closure_1(callback, raw) };
        if aot_has_exception() != 0 {
            return adesh_runtime::INDEX_ERROR_WORD;
        }
        if (aot_to_bool(result) != 0) != every {
            found = Some((index, item));
            break;
        }
    }
    aot_store_value(match (query, found) {
        (0 | 1, found) => RuntimeValue::Bool(found.is_some() != every),
        (2, found) => found.map_or(RuntimeValue::Null, |(_, item)| item),
        (_, found) => RuntimeValue::Int(found.map_or(-1, |(index, _)| index as i64)),
    })
}

/// `arr.filter(cb)` — keep elements where `cb(elem)` is truthy. Returns a new
/// DynArray handle. `cb_ptr` is a native closure pointer (code at offset 0).
pub unsafe extern "C" fn aot_array_filter(target_handle: u64, cb_ptr: u64) -> u64 {
    if cb_ptr == 0 {
        return target_handle;
    }
    let val = unpack_aot_arg(target_handle);
    let mut out = Vec::new();
    for (raw, original) in array_elements_raw(val) {
        let pred = unsafe { invoke_closure_1(cb_ptr, raw) };
        if aot_has_exception() != 0 {
            return adesh_runtime::INDEX_ERROR_WORD;
        }
        if aot_to_bool(pred) != 0 {
            out.push(original);
        }
    }
    let (element_type, concrete_type) =
        crate::backends::common::builtins::arrays::infer_array_type(&out);
    aot_store_value(RuntimeValue::DynArray {
        data: out,
        element_type,
        concrete_type,
        tracked_capacity: None,
    })
}

/// `arr.map(cb)` — transform each element via `cb(elem)`.
pub unsafe extern "C" fn aot_array_map(target_handle: u64, cb_ptr: u64) -> u64 {
    if cb_ptr == 0 {
        return target_handle;
    }
    let val = unpack_aot_arg(target_handle);
    let mut out = Vec::new();
    for (raw, _owner) in array_elements_raw(val) {
        let mapped = unsafe { invoke_closure_1(cb_ptr, raw) };
        if aot_has_exception() != 0 {
            return adesh_runtime::INDEX_ERROR_WORD;
        }
        // Prefer bridge lookup; otherwise treat as raw int word.
        out.push(element_word(mapped));
    }
    let (element_type, concrete_type) =
        crate::backends::common::builtins::arrays::infer_array_type(&out);
    aot_store_value(RuntimeValue::DynArray {
        data: out,
        element_type,
        concrete_type,
        tracked_capacity: None,
    })
}

/// `arr.reduce(cb, init)` — fold with `cb(acc, elem)`.
pub unsafe extern "C" fn aot_array_reduce(
    target_handle: u64,
    cb_ptr: u64,
    init_handle: u64,
) -> u64 {
    if cb_ptr == 0 {
        return init_handle;
    }
    let val = unpack_aot_arg(target_handle);
    let mut acc = runtime_value_to_raw_or_handle(unpack_aot_arg(init_handle));
    for (raw, _owner) in array_elements_raw(val) {
        acc = unsafe { invoke_closure_2(cb_ptr, acc, raw) };
        if aot_has_exception() != 0 {
            return adesh_runtime::INDEX_ERROR_WORD;
        }
    }
    aot_store_value(unpack_aot_arg(acc))
}

pub extern "C" fn aot_register_closure(closure_ptr: u64) -> u64 {
    adesh_runtime::native_abi::aot_register_closure(closure_ptr)
}

/// Leave `message` as the pending exception and return the word that makes
/// compiled code look for it.
fn raise_index_error(message: &str) -> u64 {
    crate::backends::common::builtins::arrays::set_array_error(message);
    adesh_runtime::INDEX_ERROR_WORD
}

/// Pass on the result of a runtime-crate index helper. That crate keeps its own
/// pending exception, which JIT code never looks at, so move it over.
fn adopt_runtime_index_error(word: u64) -> u64 {
    if word == adesh_runtime::INDEX_ERROR_WORD && adesh_runtime::aot_has_exception() != 0 {
        let error = unpack_aot_arg(adesh_runtime::aot_get_exception());
        crate::backends::common::builtins::CURRENT_EXCEPTION
            .with(|exc| *exc.borrow_mut() = Some(error));
    }
    word
}

/// The value of an index word. Null is always a handle, so the word 0 is the
/// integer 0.
fn unpack_index(word: u64) -> RuntimeValue {
    if word == 0 {
        return RuntimeValue::Int(0);
    }
    unpack_aot_arg(word)
}

pub unsafe extern "C" fn aot_set_index(
    container_handle: u64,
    index_handle: u64,
    val_handle: u64,
) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(container_handle) {
        return adopt_runtime_index_error(unsafe {
            adesh_runtime::aot_set_index(container_handle, index_handle, val_handle)
        });
    }
    set_index_value(
        container_handle,
        &unpack_index(index_handle),
        element_word(val_handle),
    )
}

/// Write one element, in place when the container is a live handle.
fn set_index_value(container_handle: u64, index: &RuntimeValue, val: RuntimeValue) -> u64 {
    use crate::backends::common::builtins::arrays::try_set_index;
    match aot_with_value_mut(container_handle, |c| try_set_index(c, index, val.clone())) {
        Some(Ok(())) => {
            if let RuntimeValue::String(field) = index {
                refresh_field_handle(container_handle, field, val);
            }
            // The write is visible and the table lock has been released.
            destroy_unowned();
            container_handle
        }
        Some(Err(message)) => raise_index_error(&message),
        None => {
            let mut container = unpack_aot_arg(container_handle);
            match try_set_index(&mut container, index, val) {
                Ok(()) => aot_store_value(container),
                Err(message) => raise_index_error(&message),
            }
        }
    }
}

/// Read one element without copying the container.
fn get_index_value(container_handle: u64, index: &RuntimeValue) -> Result<RuntimeValue, u64> {
    use crate::backends::common::builtins::arrays::try_get_index;
    aot_with_value_ref(container_handle, |c| try_get_index(c, index))
        .unwrap_or_else(|| try_get_index(&unpack_aot_arg(container_handle), index))
        .map_err(raise_index_error)
}

pub unsafe extern "C" fn aot_get_index(container_handle: u64, index_handle: u64) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(container_handle) {
        return adopt_runtime_index_error(unsafe {
            adesh_runtime::aot_get_index(container_handle, index_handle)
        });
    }
    // Objects are indexed by string keys, which may arrive as bare literals.
    let index = unpack_index(index_handle);
    match get_index_value(container_handle, &index) {
        Ok(element) => aot_store_value(element),
        Err(word) => word,
    }
}

#[inline]
fn unbox_or_store(val: RuntimeValue) -> u64 {
    match val {
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => n as u64,
        RuntimeValue::U8(n) => n as u64,
        RuntimeValue::U16(n) => n as u64,
        RuntimeValue::U32(n) => n as u64,
        RuntimeValue::I8(n) => n as u64,
        RuntimeValue::I16(n) => n as u64,
        RuntimeValue::I32(n) => n as u64,
        RuntimeValue::U64(n) => n,
        RuntimeValue::Float(f) | RuntimeValue::F64(f) => f.to_bits(),
        RuntimeValue::F32(f) => f.to_bits() as u64,
        other => aot_store_value(other),
    }
}

/// Fast-path raw `i64` index read + unbox for Adesh Native JIT: avoids boxing the
/// index, avoids cloning the container, and avoids boxing scalar integer results.
pub unsafe extern "C" fn aot_get_index_i64_unboxed(container_handle: u64, idx: i64) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(container_handle) {
        // Prefer the runtime export (same symbol AOT-linked binaries resolve)
        // so float Index payloads stay IEEE bits, not handle tags.
        return adopt_runtime_index_error(unsafe {
            adesh_runtime::aot_get_index_i64_unboxed(container_handle, idx)
        });
    }
    // The element is cloned out first: `aot_store_value` must not run while the
    // value table is borrowed.
    match get_index_value(container_handle, &RuntimeValue::Int(idx)) {
        Ok(element) => unbox_or_store(element),
        Err(word) => word,
    }
}

/// See the runtime crate, which leaves its errors where JIT code does not look.
pub extern "C" fn aot_pointer_load(pointer: u64, index: i64) -> u64 {
    adopt_runtime_index_error(adesh_runtime::raw_memory::aot_pointer_load(pointer, index))
}

/// See [`aot_pointer_load`].
pub extern "C" fn aot_pointer_store(pointer: u64, index: i64, value: i64) -> u64 {
    adopt_runtime_index_error(adesh_runtime::raw_memory::aot_pointer_store(
        pointer, index, value,
    ))
}

/// Element read for elements that are declared as integers; see the runtime
/// crate.
pub extern "C" fn aot_get_index_int(container_handle: u64, idx: i64) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(container_handle) {
        return adopt_runtime_index_error(adesh_runtime::words::aot_get_index_int(
            container_handle,
            idx,
        ));
    }
    match get_index_value(container_handle, &RuntimeValue::Int(idx)) {
        Ok(element) => {
            if matches!(element, RuntimeValue::Bool(_)) {
                raise_index_error("expected an integer element")
            } else {
                match crate::backends::common::builtins::comparison::whole_number(&element) {
                    Some(n) if n >= i128::from(i64::MIN) && n <= i128::from(u64::MAX) => n as u64,
                    _ => raise_index_error("expected an integer element"),
                }
            }
        }
        Err(word) => word,
    }
}

/// Element read for statically known `f64` elements; see the runtime crate.
pub extern "C" fn aot_get_index_f64_bits(container_handle: u64, idx: i64) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(container_handle) {
        return adopt_runtime_index_error(adesh_runtime::aot_get_index_f64_bits(
            container_handle,
            idx,
        ));
    }
    get_index_float(container_handle, idx, f64::to_bits)
}

/// Element read for statically known `f32` elements; see the runtime crate.
pub extern "C" fn aot_get_index_f32_bits(container_handle: u64, idx: i64) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(container_handle) {
        return adopt_runtime_index_error(adesh_runtime::aot_get_index_f32_bits(
            container_handle,
            idx,
        ));
    }
    get_index_float(container_handle, idx, |v| u64::from((v as f32).to_bits()))
}

fn get_index_float(container_handle: u64, idx: i64, bits: fn(f64) -> u64) -> u64 {
    match get_index_value(container_handle, &RuntimeValue::Int(idx)) {
        Ok(element) => match element_as_f64(&element) {
            Some(value) => bits(value),
            None => raise_index_error(adesh_runtime::ERR_ELEMENT_NOT_NUMERIC),
        },
        Err(word) => word,
    }
}

/// Fast-path raw `i64` index write for Adesh Native JIT: avoids boxing `idx`.
pub unsafe extern "C" fn aot_set_index_i64(
    container_handle: u64,
    idx: i64,
    val_handle: u64,
) -> u64 {
    if adesh_runtime::is_adesh_runtime_handle(container_handle) {
        return adopt_runtime_index_error(unsafe {
            adesh_runtime::aot_set_index_i64(container_handle, idx, val_handle)
        });
    }
    set_index_value(
        container_handle,
        &RuntimeValue::Int(idx),
        element_word(val_handle),
    )
}

/// `value.len()` and `value.length`: characters for a string.
pub extern "C" fn aot_length(handle: u64) -> i64 {
    let characters = |value: &RuntimeValue| match value {
        RuntimeValue::String(text) => Some(text.chars().count() as i64),
        _ => None,
    };
    if adesh_runtime::is_adesh_runtime_handle(handle) {
        adesh_runtime::aot_length(handle)
    } else if let Some(length) = aot_with_value_ref(handle, characters).flatten() {
        length
    } else if adesh_runtime::is_handle_tagged(handle)
        || crate::execution::arc_bridge::is_arc_handle(handle)
    {
        aot_len(handle)
    } else {
        adesh_runtime::text_length(handle).unwrap_or_else(|| aot_len(handle))
    }
}

/// `len(value)`: bytes for a string.
pub extern "C" fn aot_len(handle: u64) -> i64 {
    if adesh_runtime::is_adesh_runtime_handle(handle) {
        return adesh_runtime::aot_len(handle);
    }
    // Collections instances store NativeFn methods in AOT_COLLECTION_INSTANCES
    // with an empty RuntimeValue::Object placeholder — call `.len()` there.
    let col_len = with_aot_collection_instances(|map| {
        map.get(&handle).and_then(|v| match v {
            Value::Object(methods) => {
                if let Some(Value::Function(crate::parsing::ast::NativeFn(f))) = methods.get("len")
                {
                    let mut env = crate::parsing::ast::NoopEnv;
                    match f(&mut env, vec![]) {
                        Ok(Value::Number(n)) => Some(n as i64),
                        Ok(Value::I64(n)) => Some(n),
                        Ok(Value::U64(n)) => Some(n as i64),
                        Ok(Value::U8(n)) => Some(n as i64),
                        Ok(Value::U16(n)) => Some(n as i64),
                        Ok(Value::U32(n)) => Some(n as i64),
                        Ok(Value::I8(n)) => Some(n as i64),
                        Ok(Value::I16(n)) => Some(n as i64),
                        Ok(Value::I32(n)) => Some(n as i64),
                        Ok(other) => ast_value_to_runtime_value(&other).as_int(),
                        Err(_) => None,
                    }
                } else {
                    None
                }
            }
            _ => None,
        })
    });
    if let Some(n) = col_len {
        return n;
    }
    if let Some(len) = aot_with_value_ref(handle, |val| match val {
        RuntimeValue::Array(v) => v.len() as i64,
        RuntimeValue::Tuple(v) => v.len() as i64,
        RuntimeValue::Set(v) => v.len() as i64,
        RuntimeValue::RawArray(_, v) => v.len() as i64,
        RuntimeValue::DynArray { data, .. } => data.len() as i64,
        RuntimeValue::String(s) => s.len() as i64,
        RuntimeValue::Object(obj) => obj.len() as i64,
        _ => 0,
    }) {
        return len;
    }
    // Literal string words need no owned RuntimeValue or UTF-8 copy.
    if handle > 0x10000
        && !adesh_runtime::is_handle_tagged(handle)
        && !crate::execution::arc_bridge::is_arc_handle(handle)
    {
        if let Some(len) = adesh_runtime::try_cstr_abi_len(handle) {
            return len as i64;
        }
    }
    let val = unpack_aot_arg(handle);
    match val {
        RuntimeValue::Array(v) => v.len() as i64,
        RuntimeValue::Tuple(v) => v.len() as i64,
        RuntimeValue::Set(v) => v.len() as i64,
        RuntimeValue::RawArray(_, v) => v.len() as i64,
        RuntimeValue::DynArray { data, .. } => data.len() as i64,
        RuntimeValue::String(s) => s.len() as i64,
        RuntimeValue::Object(obj) => obj.len() as i64,
        _ => 0,
    }
}

pub extern "C" fn aot_capacity(arr_handle: u64) -> i64 {
    let col_cap = with_aot_collection_instances(|map| {
        map.get(&arr_handle).and_then(|v| match v {
            Value::Object(methods) => {
                if let Some(Value::Function(crate::parsing::ast::NativeFn(f))) =
                    methods.get("capacity")
                {
                    let mut env = crate::parsing::ast::NoopEnv;
                    match f(&mut env, vec![]) {
                        Ok(val) => ast_value_to_runtime_value(&val).as_int(),
                        Err(_) => None,
                    }
                } else {
                    None
                }
            }
            _ => None,
        })
    });
    if let Some(n) = col_cap {
        return n;
    }
    let arr = unpack_aot_arg(arr_handle);
    let res = crate::backends::common::builtins::arrays::runtime_capacity(&[arr]);
    match res {
        RuntimeValue::Int(n) => n,
        _ => 0,
    }
}

pub extern "C" fn aot_metadata_size(arr_handle: u64) -> i64 {
    let arr = unpack_aot_arg(arr_handle);
    let res = crate::backends::common::builtins::arrays::runtime_metadata_size(&[arr]);
    match res {
        RuntimeValue::Int(n) => n,
        _ => 0,
    }
}

pub extern "C" fn aot_first(arr_handle: u64) -> u64 {
    let arr = unpack_aot_arg(arr_handle);
    let res = crate::backends::common::builtins::arrays::runtime_first(&[arr]);
    aot_store_value(res)
}

pub extern "C" fn aot_last(arr_handle: u64) -> u64 {
    let arr = unpack_aot_arg(arr_handle);
    let res = crate::backends::common::builtins::arrays::runtime_last(&[arr]);
    aot_store_value(res)
}

/// Free-function `push(arr, val)` — returns a new array handle without mutating
/// `arr` (method form `arr.push(val)` still updates in place via aot_call_method).
pub extern "C" fn aot_push(arr_handle: u64, val_handle: u64) -> u64 {
    let arr = unpack_aot_arg(arr_handle);
    let val = element_word(val_handle);
    let res = crate::backends::common::builtins::arrays::runtime_push(&[arr, val]);
    aot_store_value(res)
}

/// Free-function `pop(arr)` — mutates `arr_handle` in place and returns the popped element.
pub extern "C" fn aot_pop(arr_handle: u64) -> u64 {
    let arr = unpack_aot_arg(arr_handle);
    let popped = match &arr {
        RuntimeValue::Array(items) | RuntimeValue::DynArray { data: items, .. } => {
            items.last().cloned().unwrap_or(RuntimeValue::Null)
        }
        _ => RuntimeValue::Null,
    };
    let res = crate::backends::common::builtins::arrays::runtime_pop(&[arr]);
    aot_update_value(arr_handle, res);
    aot_store_value(popped)
}

/// Free-function `insert(arr, idx, val)` — returns a new array handle.
pub extern "C" fn aot_insert(arr_handle: u64, idx_handle: u64, val_handle: u64) -> u64 {
    let arr = unpack_aot_arg(arr_handle);
    let idx = unpack_aot_arg(idx_handle);
    let val = element_word(val_handle);
    let res = crate::backends::common::builtins::arrays::runtime_insert(&[arr, idx, val]);
    aot_store_value(res)
}

/// Free-function `remove(arr, idx)` — returns `(removed_element, new_array)` tuple handle.
pub extern "C" fn aot_remove(arr_handle: u64, idx_handle: u64) -> u64 {
    let arr = unpack_aot_arg(arr_handle);
    let idx = unpack_aot_arg(idx_handle);
    let res = crate::backends::common::builtins::arrays::runtime_remove(&[arr, idx]);
    aot_store_value(res)
}

/// Free-function `reverse(val)` — returns reversed array or string handle.
pub extern "C" fn aot_reverse(val_handle: u64) -> u64 {
    let val = element_word(val_handle);
    let res = crate::backends::common::builtins::arrays::runtime_reverse(&[val]);
    aot_store_value(res)
}

/// Free-function `extend(arr, other)` — returns a new concatenated array handle.
pub extern "C" fn aot_extend(arr_handle: u64, other_handle: u64) -> u64 {
    let arr = unpack_aot_arg(arr_handle);
    let other = unpack_aot_arg(other_handle);
    let res = crate::backends::common::builtins::arrays::runtime_array_concat(&[arr, other]);
    aot_store_value(res)
}

/// Create an array from handles
/// args_ptr: pointer to array of value handles
/// arg_count: number of elements
/// Returns handle to the created array
pub unsafe extern "C" fn aot_make_array(args_ptr: *const u64, arg_count: usize) -> u64 {
    if args_ptr.is_null() {
        return aot_store_value(RuntimeValue::DynArray {
            data: Vec::new(),
            element_type: "number".to_string(),
            concrete_type: "number".to_string(),
            tracked_capacity: None,
        });
    }

    let args = unsafe { std::slice::from_raw_parts(args_ptr, arg_count) };

    let mut arr = Vec::new();
    for &handle in args {
        arr.push(element_word(handle));
    }

    let (elem_ty, concrete_ty) = crate::backends::common::builtins::arrays::infer_array_type(&arr);
    aot_store_value(RuntimeValue::DynArray {
        data: arr,
        element_type: elem_ty,
        concrete_type: concrete_ty,
        tracked_capacity: None,
    })
}

/// Build a plain `Array` (interpreter-shaped) from handles — used for
/// multi-argument enum payloads so `typeof` reports `"array"`.
pub unsafe extern "C" fn aot_make_plain_array(args_ptr: *const u64, arg_count: usize) -> u64 {
    if args_ptr.is_null() || arg_count == 0 {
        return aot_store_value(RuntimeValue::Array(Vec::new()));
    }
    let args = unsafe { std::slice::from_raw_parts(args_ptr, arg_count) };
    let mut arr = Vec::with_capacity(args.len());
    for &handle in args {
        arr.push(element_word(handle));
    }
    aot_store_value(RuntimeValue::Array(arr))
}

/// Create a string from a C string
pub unsafe extern "C" fn aot_make_string(string_ptr: *const c_char) -> u64 {
    if string_ptr.is_null() {
        return aot_store_value(RuntimeValue::String(String::new()));
    }

    let handle = string_ptr as u64;
    if aot_get_value(handle).is_some() || adesh_runtime::is_handle_tagged(handle) {
        return handle;
    }

    unsafe {
        if let Ok(s) = std::ffi::CStr::from_ptr(string_ptr).to_str() {
            aot_store_value(RuntimeValue::String(s.to_string()))
        } else {
            aot_store_value(RuntimeValue::String(String::new()))
        }
    }
}

/// Wrap a raw pointer-like value into a runtime handle.
/// - Returns existing handle as-is if already known to runtime store.
/// - Small immediates (including 0) and small negative i64 words become
///   `RuntimeValue::Int` — never `Null` and never C-string dereferences.
/// - Otherwise tries the CStr ABI heuristic; on failure keeps the word as Int.
pub extern "C" fn aot_wrap_ptr(value: u64) -> u64 {
    if aot_get_value(value).is_some() {
        return value;
    }

    // Small immediates (including 0) are integers — never Null. Treating 0 as
    // Null made `assert_eq(t.0, 0)` and `print(0)` report null after unbox.
    // Negative i64 words (e.g. -1000 as u64) have the high bits set and must
    // NOT be treated as C-string pointers — that SEGV'd `a + b` after tuple
    // index loads when type inference fell back to wrap_ptr.
    let as_i = value as i64;
    if value < 0x10000 || (-0x10000..0).contains(&as_i) {
        return aot_store_value(RuntimeValue::Int(as_i));
    }
    // Canonical userspace pointers on x86_64/aarch64 sit well above 64KiB and
    // below the kernel half; reject other bit patterns as integers too.
    if as_i < 0 || value < 0x1000 {
        return aot_store_value(RuntimeValue::Int(as_i));
    }

    if adesh_runtime::is_native_closure(value) {
        return adesh_runtime::aot_make_function(value as usize);
    }
    if let Some(enum_obj) = try_unpack_packed_enum(value) {
        return aot_store_value(enum_obj);
    }
    // Ambiguous ABI word: only box as a string when the CStr heuristic
    // accepts the pointer; otherwise keep it as an integer (no AV).
    if let Some(s) = adesh_runtime::try_cstr_abi_string(value) {
        return aot_store_value(RuntimeValue::String(s));
    }
    aot_store_value(RuntimeValue::Int(as_i))
}

/// Create an unsigned 8-bit integer value (u8)
pub extern "C" fn aot_make_u8(value: u64) -> u64 {
    aot_store_value(RuntimeValue::U8(value as u8))
}

/// Create an unsigned 16-bit integer value (u16)
pub extern "C" fn aot_make_u16(value: u64) -> u64 {
    aot_store_value(RuntimeValue::U16(value as u16))
}

/// Create an unsigned 32-bit integer value (u32)
pub extern "C" fn aot_make_u32(value: u64) -> u64 {
    aot_store_value(RuntimeValue::U32(value as u32))
}

/// Create an unsigned 64-bit integer value (u64)
pub extern "C" fn aot_make_u64(value: u64) -> u64 {
    aot_store_value(RuntimeValue::U64(value))
}

/// Create an unsigned 128-bit integer from its low and high words.
pub extern "C" fn aot_make_u128(lo: u64, hi: u64) -> u64 {
    aot_store_value(RuntimeValue::U128(((hi as u128) << 64) | lo as u128))
}

/// Create a signed 128-bit integer from its low and high words.
pub extern "C" fn aot_make_i128(lo: u64, hi: u64) -> u64 {
    let bits = ((hi as u128) << 64) | lo as u128;
    aot_store_value(RuntimeValue::I128(bits as i128))
}

/// Create a signed 8-bit integer value (i8)
pub extern "C" fn aot_make_i8(value: i64) -> u64 {
    aot_store_value(RuntimeValue::I8(value as i8))
}

/// Create a signed 16-bit integer value (i16)
pub extern "C" fn aot_make_i16(value: i64) -> u64 {
    aot_store_value(RuntimeValue::I16(value as i16))
}

/// Create a signed 32-bit integer value (i32)
pub extern "C" fn aot_make_i32(value: i64) -> u64 {
    aot_store_value(RuntimeValue::I32(value as i32))
}

/// Create an integer value (i64)
pub extern "C" fn aot_make_i64(value: i64) -> u64 {
    aot_store_value(RuntimeValue::I64(value))
}

/// Create an arbitrary integer value (int)
pub extern "C" fn aot_make_int(value: i64) -> u64 {
    aot_store_value(RuntimeValue::Int(value))
}

/// Create a 32-bit float value (f32)
pub extern "C" fn aot_make_f32(value: f64) -> u64 {
    aot_store_value(RuntimeValue::F32(value as f32))
}

/// Create a float value (f64).
///
/// Box as `F64`, not `Float`: interpreter/`typeof` treat dotted literals as
/// `f64`, while `Float` (legacy `Number`) collapses integer-valued floats to
/// `u8`/`u16`/… and breaks three-engine typeof parity (`1.0` → `u8`).
pub extern "C" fn aot_make_f64(value: f64) -> u64 {
    aot_store_value(RuntimeValue::F64(value))
}

/// Create a boolean value
pub extern "C" fn aot_make_bool(value: i64) -> u64 {
    // `wrap_vreg_to_handle` may pass an already-boxed Bool handle (method
    // results keep Bool boxed). Re-boxing via `value != 0` made every handle
    // look true — break conditions like `if (set.isEmpty())`.
    let raw = value as u64;
    if let Some(RuntimeValue::Bool(_)) = aot_get_value(raw) {
        return raw;
    }
    aot_store_value(RuntimeValue::Bool(value != 0))
}

/// Create a character value
pub extern "C" fn aot_make_char(value: u64) -> u64 {
    let ch = char::from_u32(value as u32).unwrap_or('\0');
    aot_store_value(RuntimeValue::Char(ch))
}

/// Create a tuple from element handles
pub unsafe extern "C" fn aot_make_tuple(args_ptr: *const u64, arg_count: usize) -> u64 {
    if args_ptr.is_null() {
        return aot_store_value(RuntimeValue::Tuple(Vec::new()));
    }
    let args = unsafe { std::slice::from_raw_parts(args_ptr, arg_count) };
    let mut arr = Vec::with_capacity(arg_count);
    // Match `aot_make_array`: untyped/raw integer params arrive as immediates,
    // not store handles. `aot_resolve_value` mapped those to Null and broke
    // `return (first, second)` for generic helpers.
    for &handle in args {
        arr.push(element_word(handle));
    }
    aot_store_value(RuntimeValue::Tuple(arr))
}

/// Create a set from element handles
pub unsafe extern "C" fn aot_make_set(args_ptr: *const u64, arg_count: usize) -> u64 {
    if args_ptr.is_null() {
        return aot_store_value(RuntimeValue::Set(Vec::new()));
    }
    let args = unsafe { std::slice::from_raw_parts(args_ptr, arg_count) };
    let mut arr = Vec::with_capacity(arg_count);
    for &handle in args {
        arr.push(element_word(handle));
    }
    aot_store_value(RuntimeValue::Set(arr))
}

/// Create a null value
pub extern "C" fn aot_make_null() -> u64 {
    aot_store_value(RuntimeValue::Null)
}

/// Pretty print a value by handle
/// handle: handle to a RuntimeValue
/// mode_ptr: pointer to mode string ("none", "compact", "simple", "full")
/// Pretty print a value with the specified mode
/// mode: 0 = no pretty, 1 = full (colors + types), 2 = compact (inline, no colors), 3 = simple (basic colors)
/// Returns 0 on success
pub extern "C" fn aot_print_value_pretty(handle: u64, mode: i64) -> u64 {
    use crate::execution::runtime_core::pretty_print::{PrettyPrintOptions, pretty_print};

    // Get the value
    let value = aot_resolve_value(handle);
    let ast_value = runtime_value_to_ast_value(&value);

    // Select pretty print options based on mode
    let pretty_opts = match mode {
        2 => PrettyPrintOptions::compact(),
        3 => PrettyPrintOptions::simple_color(),
        1 => PrettyPrintOptions::default(), // full mode
        _ => {
            // mode 0 or any other value: use as_string()
            print!("{}", value.as_string());
            let _ = std::io::stdout().flush();
            return 0;
        }
    };

    // Pretty print the value
    let output = pretty_print(&ast_value, &pretty_opts);
    print!("{}", output);
    let _ = std::io::stdout().flush();

    0
}

/// Print a newline to stdout
pub extern "C" fn aot_print_newline() -> u64 {
    println!();
    let _ = std::io::stdout().flush();
    0
}

/// Print a space to stdout
pub extern "C" fn aot_print_space() -> u64 {
    print!(" ");
    let _ = std::io::stdout().flush();
    0
}

/// Print an i8 integer with optional newline
pub extern "C" fn aot_print_i8(value: i8, newline: i64) -> u64 {
    if newline != 0 {
        println!("{}", value);
    } else {
        print!("{}", value);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print an i16 integer with optional newline
pub extern "C" fn aot_print_i16(value: i16, newline: i64) -> u64 {
    if newline != 0 {
        println!("{}", value);
    } else {
        print!("{}", value);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print an i32 integer with optional newline
pub extern "C" fn aot_print_i32(value: i32, newline: i64) -> u64 {
    if newline != 0 {
        println!("{}", value);
    } else {
        print!("{}", value);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print an i64 integer with optional newline
pub extern "C" fn aot_print_i64(value: i64, newline: i64) -> u64 {
    if adesh_runtime::is_handle_tagged(value as u64)
        && let Some(rv) = aot_get_value(value as u64)
    {
        let s = rv.as_string();
        if newline != 0 {
            println!("{}", s);
        } else {
            print!("{}", s);
        }
        let _ = std::io::stdout().flush();
        return 0;
    }
    if newline != 0 {
        println!("{}", value);
    } else {
        print!("{}", value);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print a u8 integer with optional newline
pub extern "C" fn aot_print_u8(value: u8, newline: i64) -> u64 {
    if newline != 0 {
        println!("{}", value);
    } else {
        print!("{}", value);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print a u16 integer with optional newline
pub extern "C" fn aot_print_u16(value: u16, newline: i64) -> u64 {
    if newline != 0 {
        println!("{}", value);
    } else {
        print!("{}", value);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print a u32 integer with optional newline
pub extern "C" fn aot_print_u32(value: u32, newline: i64) -> u64 {
    if newline != 0 {
        println!("{}", value);
    } else {
        print!("{}", value);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print a u64 integer with optional newline
pub extern "C" fn aot_print_u64(value: u64, newline: i64) -> u64 {
    if newline != 0 {
        println!("{}", value);
    } else {
        print!("{}", value);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print an f32 float with optional newline
pub extern "C" fn aot_print_f32(value: f32, newline: i64) -> u64 {
    if newline != 0 {
        println!("{}", adesh_runtime::ShownFloat(value));
    } else {
        print!("{}", adesh_runtime::ShownFloat(value));
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print an f64 float with optional newline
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

pub extern "C" fn aot_math_gcd(a: i64, b: i64) -> i64 {
    math_gcd_i64(a, b)
}

pub extern "C" fn aot_math_lcm(a: i64, b: i64) -> i64 {
    if a == 0 || b == 0 {
        return 0;
    }
    let gcd = math_gcd_u128(a, b);
    let lcm = ((a as i128).unsigned_abs() / gcd) * (b as i128).unsigned_abs();
    lcm.min(i64::MAX as u128) as i64
}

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

pub extern "C" fn aot_math_isqrt(n: i64) -> i64 {
    if n <= 0 {
        return 0;
    }
    (n as f64).sqrt() as i64
}

pub extern "C" fn aot_print_f64(value: f64, newline: i64) -> u64 {
    if newline != 0 {
        println!("{}", adesh_runtime::ShownFloat(value));
    } else {
        print!("{}", adesh_runtime::ShownFloat(value));
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print a string with optional newline
pub extern "C" fn aot_print_str(string_ptr: i64, newline: i64) -> u64 {
    if string_ptr == 0 {
        return 0;
    }

    unsafe {
        let ptr = string_ptr as *const std::os::raw::c_char;
        if let Ok(s) = std::ffi::CStr::from_ptr(ptr).to_str() {
            if newline != 0 {
                println!("{}", s);
            } else {
                print!("{}", s);
            }
        }
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print a boolean with optional newline
pub extern "C" fn aot_print_bool(value: i64, newline: i64) -> u64 {
    // Typed Bool lowers may still pass a boxed Bool handle (aot_unbox keeps
    // Bool boxed so untyped `insert` prints true/false). Resolve handles
    // before the raw `!= 0` check — otherwise every handle looks true.
    let bool_val = match aot_get_value(value as u64) {
        Some(RuntimeValue::Bool(b)) => b,
        Some(other) => other.as_bool().unwrap_or(false),
        None => value != 0,
    };
    if newline != 0 {
        println!("{}", bool_val);
    } else {
        print!("{}", bool_val);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print null with optional newline
pub extern "C" fn aot_print_null(newline: i64) -> u64 {
    if newline != 0 {
        println!("null");
    } else {
        print!("null");
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print values with optional options object (for dynamic print calls)
/// values_ptr: pointer to array of value handles
/// values_count: number of values
/// options_handle: handle to options object, or 0 for no options
/// Returns 0 on success
pub unsafe extern "C" fn aot_print_with_options(
    values_ptr: *const u64,
    values_count: i64,
    options_handle: u64,
) -> u64 {
    fn normalize_key(key: &str) -> String {
        let k = key.trim();
        if k.len() >= 2 {
            let bytes = k.as_bytes();
            let first = bytes[0] as char;
            let last = bytes[k.len() - 1] as char;
            if (first == '"' && last == '"') || (first == '\'' && last == '\'') {
                return k[1..k.len() - 1].to_string();
            }
        }
        k.to_string()
    }

    fn parse_hex_color(hex: &str) -> Option<(u8, u8, u8)> {
        let mut norm = hex.trim();
        if norm.len() >= 2 {
            let bytes = norm.as_bytes();
            let first = bytes[0] as char;
            let last = bytes[norm.len() - 1] as char;
            if (first == '"' && last == '"') || (first == '\'' && last == '\'') {
                norm = &norm[1..norm.len() - 1];
            }
        }
        let h = norm.strip_prefix('#').unwrap_or(norm);
        if h.len() != 6 {
            return None;
        }
        let r = u8::from_str_radix(&h[0..2], 16).ok()?;
        let g = u8::from_str_radix(&h[2..4], 16).ok()?;
        let b = u8::from_str_radix(&h[4..6], 16).ok()?;
        Some((r, g, b))
    }

    fn build_style_prefix(opts: &crate::utils::collections::ObjectMap<RuntimeValue>) -> String {
        let mut codes: Vec<String> = Vec::new();
        let get_bool = |name: &str| -> bool {
            opts.iter()
                .any(|(k, v)| normalize_key(k) == name && matches!(v, RuntimeValue::Bool(true)))
        };
        let get_str = |name: &str| -> Option<String> {
            opts.iter().find_map(|(k, v)| {
                if normalize_key(k) == name {
                    if let RuntimeValue::String(s) = v {
                        Some(s.clone())
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
        };

        if get_bool("bold") {
            codes.push("1".to_string());
        }
        if get_bool("italic") {
            codes.push("3".to_string());
        }
        if get_bool("underline") {
            codes.push("4".to_string());
        }
        if get_bool("strikethrough") {
            codes.push("9".to_string());
        }

        if let Some(color) = get_str("color") {
            if let Some((r, g, b)) = parse_hex_color(&color) {
                codes.push(format!("38;2;{};{};{}", r, g, b));
            }
        }
        if let Some(bg) = get_str("background") {
            if let Some((r, g, b)) = parse_hex_color(&bg) {
                codes.push(format!("48;2;{};{};{}", r, g, b));
            }
        }

        if codes.is_empty() {
            String::new()
        } else {
            format!("\x1b[{}m", codes.join(";"))
        }
    }

    if values_count < 0 {
        return 0;
    }

    let values_count = values_count as usize;
    let values_array: &[u64] = if values_count == 0 {
        &[]
    } else {
        if values_ptr.is_null() {
            return 0;
        }
        unsafe { std::slice::from_raw_parts(values_ptr, values_count) }
    };

    // Convert handles to RuntimeValues. Collection NativeFn instances live in
    // AOT_COLLECTION_INSTANCES with an empty Object placeholder — print their
    // AST Display (`<Collection Instance>`) instead of `{}`.
    let runtime_values: Vec<RuntimeValue> = values_array
        .iter()
        .map(|&handle| {
            if let Some(col) = with_aot_collection_instances(|map| map.get(&handle).cloned()) {
                RuntimeValue::String(crate::execution::runtime_core::format::fmt(&col))
            } else {
                aot_get_value(handle).unwrap_or_else(|| unpack_aot_arg(handle))
            }
        })
        .collect();

    // Get options from handle
    let mut pretty_mode = 0i64; // default: no pretty
    let mut sep = " ".to_string();
    let mut end = "\n".to_string();
    let mut style_prefix = String::new();
    let mut style_reset = String::new();
    let mut file_opt: Option<String> = None;
    let mut has_options = false;
    if let Some(RuntimeValue::Object(opts_obj)) = aot_get_value(options_handle) {
        has_options = opts_obj.keys().any(|k| {
            let key = normalize_key(k);
            matches!(
                key.as_str(),
                "pretty"
                    | "sep"
                    | "end"
                    | "file"
                    | "color"
                    | "background"
                    | "bold"
                    | "italic"
                    | "underline"
                    | "strikethrough"
                    | "flush"
            )
        });

        if !has_options {
            // Not a recognized options object; keep defaults and treat all values as print args.
            style_prefix.clear();
            style_reset.clear();
        } else {
            let get_str = |name: &str| -> Option<String> {
                opts_obj.iter().find_map(|(k, v)| {
                    if normalize_key(k) == name {
                        if let RuntimeValue::String(s) = v {
                            Some(s.clone())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                })
            };
            let get_bool = |name: &str| -> Option<bool> {
                opts_obj.iter().find_map(|(k, v)| {
                    if normalize_key(k) == name {
                        if let RuntimeValue::Bool(b) = v {
                            Some(*b)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                })
            };

            if let Some(pretty_val) = get_str("pretty") {
                pretty_mode = match pretty_val {
                    s => match s.as_str() {
                        "compact" => 2,
                        "simple" => 3,
                        "full" | "true" => 1,
                        _ => 0,
                    },
                };
            } else if let Some(pretty_bool) = get_bool("pretty") {
                pretty_mode = if pretty_bool { 1 } else { 0 };
            }
            if let Some(s) = get_str("sep") {
                sep = s.clone();
            }
            if let Some(s) = get_str("end") {
                end = s.clone();
            }
            if let Some(s) = get_str("file") {
                file_opt = Some(s.clone());
            }

            style_prefix = build_style_prefix(&opts_obj);
            if !style_prefix.is_empty() {
                style_reset = "\x1b[0m".to_string();
            }
        }
    }

    // Direct printing with appropriate formatting
    use crate::execution::runtime_core::pretty_print::{PrettyPrintOptions, pretty_print};

    let with_pretty = pretty_mode > 0;
    let pretty_opts = if with_pretty {
        match pretty_mode {
            2 => PrettyPrintOptions::compact(),
            3 => PrettyPrintOptions::simple_color(),
            _ => PrettyPrintOptions::default(),
        }
    } else {
        // Don't use pretty print options
        PrettyPrintOptions::no_color()
    };

    let effective_len = if has_options
        && !runtime_values.is_empty()
        && values_array.last() == Some(&options_handle)
    {
        runtime_values.len().saturating_sub(1)
    } else {
        runtime_values.len()
    };

    if let Some(file_path) = file_opt {
        use std::fs::OpenOptions;
        use std::io::Write;
        let mut file_output = String::new();
        if !style_prefix.is_empty() {
            file_output.push_str(&style_prefix);
        }
        for (i, value) in runtime_values.iter().take(effective_len).enumerate() {
            if i > 0 {
                file_output.push_str(&sep);
            }
            let ast_value = runtime_value_to_ast_value(value);
            if with_pretty {
                let output = pretty_print(&ast_value, &pretty_opts);
                file_output.push_str(&output);
            } else {
                file_output.push_str(&crate::execution::runtime_core::format::fmt(&ast_value));
            }
        }
        if !end.is_empty() {
            file_output.push_str(&end);
        }
        if !style_reset.is_empty() {
            file_output.push_str(&style_reset);
        }
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file_path)
        {
            let _ = f.write_all(file_output.as_bytes());
            let _ = f.flush();
        }
        return 0;
    }

    if !style_prefix.is_empty() {
        print!("{}", style_prefix);
    }
    for (i, value) in runtime_values.iter().take(effective_len).enumerate() {
        if i > 0 {
            print!("{}", sep);
        }
        let ast_value = runtime_value_to_ast_value(value);
        if with_pretty {
            let output = pretty_print(&ast_value, &pretty_opts);
            print!("{}", output);
        } else {
            print!(
                "{}",
                crate::execution::runtime_core::format::fmt(&ast_value)
            );
        }
    }
    if !end.is_empty() {
        print!("{}", end);
    }
    if !style_reset.is_empty() {
        print!("{}", style_reset);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Free a runtime value by its handle
/// Make the caller an owner of `value` if it is a class instance.
pub extern "C" fn aot_retain_instance(value: u64) {
    if aot_with_value_ref(value, is_class_instance) == Some(true) {
        BRIDGE_INSTANCES.with_owners(&mut |owners| owners.retain(value));
    }
}

/// Undo [`aot_retain_instance`].
pub extern "C" fn aot_release_instance(value: u64) {
    if aot_with_value_ref(value, is_class_instance) == Some(true) {
        aot_free_handle(value);
    }
}

/// Release what [`adesh_runtime::weak_instance::UPGRADE_OR_ARC`] gave.
pub extern "C" fn aot_release_upgraded(value: u64) {
    use crate::execution::arc_bridge;
    if arc_bridge::is_arc_handle(value) {
        arc_bridge::adesh_rt_arc_drop(value);
    } else {
        aot_free_handle(value);
    }
}

/// Release what [`adesh_runtime::weak_instance::NEW_OR_ARC`] gave.
pub extern "C" fn aot_release_weak(value: u64) {
    use crate::execution::arc_bridge;
    if arc_bridge::is_arc_handle(value) {
        arc_bridge::adesh_rt_weak_drop(value);
    } else {
        aot_free_handle(value);
    }
}

pub extern "C" fn aot_free_handle(handle: u64) {
    if release_owner(handle) {
        aot_remove_value(handle);
        destroy_unowned();
    }
}

// ============================================================================
// Filesystem Support for AOT Compiled Code
// ============================================================================

fn get_string_value(val: u64) -> Option<String> {
    if let Some(rv) = aot_get_value(val) {
        match rv {
            RuntimeValue::String(s) => Some(s),
            _ => None,
        }
    } else if !adesh_runtime::is_handle_tagged(val) {
        adesh_runtime::try_cstr_abi_string(val)
    } else {
        None
    }
}

fn get_fs_path(val: u64) -> Option<String> {
    adesh_runtime::fs_path_arg(val).or_else(|| get_string_value(val))
}

pub extern "C" fn aot_fs_read(path_val: u64) -> u64 {
    let path = match get_fs_path(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Null),
    };
    match std::fs::read_to_string(&path) {
        Ok(s) => aot_store_value(RuntimeValue::String(s)),
        Err(_) => aot_store_value(RuntimeValue::Null),
    }
}

pub extern "C" fn aot_fs_write(path_val: u64, content_val: u64) -> u64 {
    let path = match get_fs_path(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    let content = match get_string_value(content_val) {
        Some(c) => c,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    match std::fs::write(&path, content) {
        Ok(_) => aot_store_value(RuntimeValue::Bool(true)),
        Err(_) => aot_store_value(RuntimeValue::Bool(false)),
    }
}

pub extern "C" fn aot_fs_exists(path_val: u64) -> u64 {
    let path = match get_fs_path(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    let exists = std::path::Path::new(&path).exists();
    aot_store_value(RuntimeValue::Bool(exists))
}

pub extern "C" fn aot_fs_is_file(path_val: u64) -> u64 {
    let path = match get_fs_path(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    let is_file = std::path::Path::new(&path).is_file();
    aot_store_value(RuntimeValue::Bool(is_file))
}

pub extern "C" fn aot_fs_is_dir(path_val: u64) -> u64 {
    let path = match get_fs_path(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    let is_dir = std::path::Path::new(&path).is_dir();
    aot_store_value(RuntimeValue::Bool(is_dir))
}

pub extern "C" fn aot_fs_mkdir(path_val: u64) -> u64 {
    let path = match get_fs_path(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    match std::fs::create_dir_all(&path) {
        Ok(_) => aot_store_value(RuntimeValue::Bool(true)),
        Err(_) => aot_store_value(RuntimeValue::Bool(false)),
    }
}

pub extern "C" fn aot_fs_copy(src_val: u64, dst_val: u64) -> u64 {
    let src = match get_fs_path(src_val) {
        Some(s) => s,
        None => return aot_store_value(RuntimeValue::Null),
    };
    let dst = match get_fs_path(dst_val) {
        Some(d) => d,
        None => return aot_store_value(RuntimeValue::Null),
    };
    match std::fs::copy(&src, &dst) {
        Ok(n) => aot_store_value(RuntimeValue::Float(n as f64)),
        Err(_) => aot_store_value(RuntimeValue::Null),
    }
}

pub extern "C" fn aot_fs_move(src_val: u64, dst_val: u64) -> u64 {
    let src = match get_fs_path(src_val) {
        Some(s) => s,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    let dst = match get_fs_path(dst_val) {
        Some(d) => d,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    match std::fs::rename(&src, &dst) {
        Ok(_) => aot_store_value(RuntimeValue::Bool(true)),
        Err(_) => aot_store_value(RuntimeValue::Bool(false)),
    }
}

pub extern "C" fn aot_fs_delete(path_val: u64) -> u64 {
    let path = match get_fs_path(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    let p = std::path::Path::new(&path);
    let res = if p.is_dir() {
        std::fs::remove_dir_all(&path).is_ok()
    } else {
        std::fs::remove_file(&path).is_ok()
    };
    aot_store_value(RuntimeValue::Bool(res))
}

pub unsafe extern "C" fn aot_fs_path_join(args_ptr: *const u64, arg_count: usize) -> u64 {
    if args_ptr.is_null() || arg_count == 0 {
        return aot_store_value(RuntimeValue::String(String::new()));
    }
    let args = unsafe { std::slice::from_raw_parts(args_ptr, arg_count) };
    let mut path = std::path::PathBuf::new();
    for &arg in args {
        if let Some(s) = get_fs_path(arg) {
            path.push(s);
        }
    }
    aot_store_value(RuntimeValue::String(path.to_string_lossy().into_owned()))
}

pub extern "C" fn aot_fs_path_basename(path_val: u64) -> u64 {
    let path_str = match get_fs_path(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::String(String::new())),
    };
    let p = std::path::Path::new(&path_str);
    let base = p
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(String::new);
    aot_store_value(RuntimeValue::String(base))
}

pub extern "C" fn aot_fs_path_dirname(path_val: u64) -> u64 {
    let path_str = match get_fs_path(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::String(String::new())),
    };
    let p = std::path::Path::new(&path_str);
    let dir = p
        .parent()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(String::new);
    // Keep this backend aligned with Path.adesh's Windows separator policy.
    #[cfg(windows)]
    let dir = dir.replace('/', "\\");
    aot_store_value(RuntimeValue::String(dir))
}

pub extern "C" fn aot_fs_path_extname(path_val: u64) -> u64 {
    let path_str = match get_fs_path(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::String(String::new())),
    };
    let p = std::path::Path::new(&path_str);
    let ext = p
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_else(String::new);
    aot_store_value(RuntimeValue::String(ext))
}

pub extern "C" fn adesh_value_to_string(value: u64) -> *mut std::os::raw::c_char {
    let s = if let Some(rv) = aot_get_value(value) {
        match rv {
            RuntimeValue::String(s) => s,
            _ => {
                let ast = runtime_value_to_ast_value(&rv);
                crate::execution::runtime_core::format::fmt(&ast)
            }
        }
    } else if let Some(s) = adesh_runtime::try_cstr_abi_string(value) {
        // Provenance-safe CStr probe (never AV on raw small-integer words).
        s
    } else {
        value.to_string()
    };

    // Embedded NUL bytes cannot go through CString; escape instead of
    // panicking (an ABI entry point must never panic).
    let c_str = match std::ffi::CString::new(s.clone()) {
        Ok(c) => c,
        Err(_) => std::ffi::CString::new(s.replace('\0', "\\0"))
            .unwrap_or_else(|_| std::ffi::CString::new("").unwrap()),
    };
    let bytes = c_str.as_bytes_with_nul();
    unsafe {
        let ptr = libc::malloc(bytes.len()) as *mut std::os::raw::c_char;
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr() as *const std::os::raw::c_char,
                ptr,
                bytes.len(),
            );
        }
        ptr
    }
}

/// AOT C-ABI bridge for input()
pub extern "C" fn aot_input(prompt_val: u64, opts_val: u64) -> u64 {
    let prompt = get_string_value(prompt_val).unwrap_or_default();
    let opts = aot_get_value(opts_val);
    let mut args = vec![RuntimeValue::String(prompt)];
    if let Some(opt) = opts {
        args.push(opt);
    }
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

/// AOT C-ABI bridge for generic typed input<T>()
pub extern "C" fn aot_input_generic(
    prompt_val: u64,
    opts_val: u64,
    type_name_ptr: *const std::os::raw::c_char,
) -> u64 {
    let prompt = get_string_value(prompt_val).unwrap_or_default();
    let opts = aot_get_value(opts_val);
    let mut args = vec![RuntimeValue::String(prompt)];
    if let Some(opt) = opts {
        args.push(opt);
    }
    if !type_name_ptr.is_null() {
        if let Ok(type_name) = unsafe { std::ffi::CStr::from_ptr(type_name_ptr).to_str() } {
            crate::backends::common::builtins::set_jit_generic_type(type_name.to_string());
        }
    }
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    crate::backends::common::builtins::clear_jit_generic_type();
    aot_store_value(res)
}

pub extern "C" fn aot_input_mock(arg0: u64) -> u64 {
    let args = vec![unpack_aot_arg(arg0)];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.mock") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_confirm(arg0: u64, arg1: u64) -> u64 {
    let args = vec![unpack_aot_arg(arg0), unpack_aot_arg(arg1)];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.confirm") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_password(arg0: u64, arg1: u64) -> u64 {
    let args = vec![unpack_aot_arg(arg0), unpack_aot_arg(arg1)];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.password") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_select(arg0: u64, arg1: u64, arg2: u64) -> u64 {
    let args = vec![
        unpack_aot_arg(arg0),
        unpack_aot_arg(arg1),
        unpack_aot_arg(arg2),
    ];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.select") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_select_enum(arg0: u64, arg1: u64) -> u64 {
    let args = vec![unpack_aot_arg(arg0), unpack_aot_arg(arg1)];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.selectEnum") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_select_key(arg0: u64, arg1: u64) -> u64 {
    let args = vec![unpack_aot_arg(arg0), unpack_aot_arg(arg1)];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.selectKey") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_checkbox(arg0: u64, arg1: u64, arg2: u64) -> u64 {
    let args = vec![
        unpack_aot_arg(arg0),
        unpack_aot_arg(arg1),
        unpack_aot_arg(arg2),
    ];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.checkbox") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_radio(arg0: u64, arg1: u64, arg2: u64) -> u64 {
    let args = vec![
        unpack_aot_arg(arg0),
        unpack_aot_arg(arg1),
        unpack_aot_arg(arg2),
    ];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.radio") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_fuzzy(arg0: u64, arg1: u64) -> u64 {
    let args = vec![unpack_aot_arg(arg0), unpack_aot_arg(arg1)];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.fuzzy") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_slider(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64) -> u64 {
    let args = vec![
        unpack_aot_arg(arg0),
        unpack_aot_arg(arg1),
        unpack_aot_arg(arg2),
        unpack_aot_arg(arg3),
        unpack_aot_arg(arg4),
    ];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.slider") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_tree(arg0: u64, arg1: u64, arg2: u64) -> u64 {
    let args = vec![
        unpack_aot_arg(arg0),
        unpack_aot_arg(arg1),
        unpack_aot_arg(arg2),
    ];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.tree") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_table(arg0: u64, arg1: u64, arg2: u64, arg3: u64) -> u64 {
    let args = vec![
        unpack_aot_arg(arg0),
        unpack_aot_arg(arg1),
        unpack_aot_arg(arg2),
        unpack_aot_arg(arg3),
    ];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.table") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_datepicker(arg0: u64, arg1: u64) -> u64 {
    let args = vec![unpack_aot_arg(arg0), unpack_aot_arg(arg1)];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.datepicker") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_datetime(arg0: u64, arg1: u64) -> u64 {
    let args = vec![unpack_aot_arg(arg0), unpack_aot_arg(arg1)];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.datetime") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_timepicker(arg0: u64, arg1: u64) -> u64 {
    let args = vec![unpack_aot_arg(arg0), unpack_aot_arg(arg1)];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.timepicker") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_color(arg0: u64, arg1: u64) -> u64 {
    let args = vec![unpack_aot_arg(arg0), unpack_aot_arg(arg1)];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.color") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_pin(arg0: u64, arg1: u64, arg2: u64) -> u64 {
    let args = vec![
        unpack_aot_arg(arg0),
        unpack_aot_arg(arg1),
        unpack_aot_arg(arg2),
    ];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.pin") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_diff(arg0: u64, arg1: u64, arg2: u64) -> u64 {
    let args = vec![
        unpack_aot_arg(arg0),
        unpack_aot_arg(arg1),
        unpack_aot_arg(arg2),
    ];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.diff") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_hotkey(arg0: u64, arg1: u64) -> u64 {
    let args = vec![unpack_aot_arg(arg0), unpack_aot_arg(arg1)];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.hotkey") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

pub extern "C" fn aot_input_form(arg0: u64, arg1: u64) -> u64 {
    let args = vec![unpack_aot_arg(arg0), unpack_aot_arg(arg1)];
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input.form") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    aot_store_value(res)
}

/// AOT C-ABI wrapper for input.* methods
pub extern "C" fn aot_input_method(
    method_name_ptr: *const std::os::raw::c_char,
    arg0: u64,
    arg1: u64,
    arg2: u64,
) -> u64 {
    if method_name_ptr.is_null() {
        return aot_store_value(RuntimeValue::Null);
    }
    let method_name = match unsafe { std::ffi::CStr::from_ptr(method_name_ptr).to_str() } {
        Ok(s) => s,
        Err(_) => return aot_store_value(RuntimeValue::Null),
    };

    let args = vec![
        unpack_aot_arg(arg0),
        unpack_aot_arg(arg1),
        unpack_aot_arg(arg2),
    ];

    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get(method_name) {
        func(&args)
    } else {
        let prefixed = format!("input.{}", method_name);
        if let Some(func) = registry.get(&prefixed) {
            func(&args)
        } else {
            RuntimeValue::Null
        }
    };
    aot_store_value(res)
}

fn aot_value_to_bigint(val: RuntimeValue) -> num_bigint::BigInt {
    use num_bigint::BigInt;
    match val {
        RuntimeValue::BigInt(bi) => bi,
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => BigInt::from(n),
        RuntimeValue::I8(n) => BigInt::from(n),
        RuntimeValue::I16(n) => BigInt::from(n),
        RuntimeValue::I32(n) => BigInt::from(n),
        RuntimeValue::I128(n) => BigInt::from(n),
        RuntimeValue::U8(n) => BigInt::from(n),
        RuntimeValue::U16(n) => BigInt::from(n),
        RuntimeValue::U32(n) => BigInt::from(n),
        RuntimeValue::U64(n) => BigInt::from(n),
        RuntimeValue::U128(n) => BigInt::from(n),
        RuntimeValue::Bool(b) => BigInt::from(if b { 1i64 } else { 0i64 }),
        // An integral float mixes with BigInt the way the interpreter does.
        RuntimeValue::Float(n) | RuntimeValue::F64(n) if n.fract() == 0.0 => {
            BigInt::from(n as i128)
        }
        RuntimeValue::F32(n) if n.fract() == 0.0 => BigInt::from(n as i64),
        _ => BigInt::from(0i64),
    }
}

/// The word of a BigInt for a place declared as a number of `kind`, one of
/// [`adesh_runtime::words::kind`], or a message.
pub(crate) fn bigint_word(number: &num_bigint::BigInt, kind: u64) -> Result<u64, String> {
    use num_traits::ToPrimitive;
    if matches!(
        kind,
        adesh_runtime::words::kind::F64 | adesh_runtime::words::kind::F32
    ) {
        // Float conversion uses the whole BigInt, including values past i128.
        let converted = number.to_f64().unwrap_or(f64::INFINITY);
        return Ok(if kind == adesh_runtime::words::kind::F32 {
            u64::from((converted as f32).to_bits())
        } else {
            converted.to_bits()
        });
    }
    match number.to_i128() {
        Some(n) => adesh_runtime::words::to_declared(&adesh_runtime::RuntimeValue::I128(n), kind),
        None => Err(format!("Value {number} is out of range")),
    }
}

/// Untyped JIT field loads interpret raw integers as signed words.
/// Keep the upper half of u64 boxed so it cannot alias a negative word.
pub(crate) fn unsigned_field(value: u64) -> RuntimeValue {
    if value > i64::MAX as u64 {
        RuntimeValue::BigInt(value.into())
    } else {
        RuntimeValue::U64(value)
    }
}

/// What [`adesh_runtime::words::narrow_field_value`] is to executables, for the
/// values of the JITs.
pub(crate) fn narrow_field_value(value: &RuntimeValue, kind: u64) -> Result<Option<u64>, String> {
    use adesh_runtime::RuntimeValue as Value;
    let number = match value {
        RuntimeValue::Float(n) | RuntimeValue::F64(n) => Value::F64(*n),
        RuntimeValue::F32(n) => Value::F32(*n),
        RuntimeValue::U128(n) => Value::U128(*n),
        RuntimeValue::BigInt(n) if kind == adesh_runtime::words::kind::I128 => {
            use num_traits::ToPrimitive;
            return if n.to_i128().is_some() {
                Ok(None)
            } else {
                Err(format!("Value {n} out of range for i128"))
            };
        }
        RuntimeValue::BigInt(n) if kind == adesh_runtime::words::kind::U128 => {
            use num_traits::ToPrimitive;
            return if n.to_u128().is_some() {
                Ok(None)
            } else {
                Err(format!("Value {n} out of range for u128"))
            };
        }
        RuntimeValue::BigInt(n) => return bigint_word(n, kind).map(Some),
        RuntimeValue::Bool(_) => return Err(adesh_runtime::words::narrow_type_error(kind)),
        other => match crate::backends::common::builtins::comparison::whole_number(other) {
            Some(n) => Value::I128(n),
            None => return Err(adesh_runtime::words::narrow_type_error(kind)),
        },
    };
    adesh_runtime::words::narrow_field_value(&number, kind)
}

/// What [`adesh_runtime::words::aot_store_narrow_field`] is to executables, for
/// the values of the Adesh JIT.
pub extern "C" fn aot_store_narrow_field(object: u64, table: u64, word: u64, kind: u64) -> u64 {
    use adesh_runtime::words::{self, kind as kinds};
    if table == 0 {
        return 0;
    }
    // SAFETY: the compiler passes a NUL-terminated table in read-only data.
    let Ok(table) = (unsafe { std::ffi::CStr::from_ptr(table as *const c_char) }).to_str() else {
        return 0;
    };
    let (classes, field) = words::read_narrow_field_table(table);
    let name = field.as_ptr() as *const c_char;
    let class = if crate::execution::arc_bridge::is_arc_handle(object)
        || adesh_runtime::is_adesh_runtime_handle(object)
    {
        match unpack_aot_arg(object) {
            RuntimeValue::Object(fields) => {
                match fields.get("__class").or_else(|| fields.get("__class__")) {
                    Some(RuntimeValue::String(class)) => Some(class.clone()),
                    _ => None,
                }
            }
            _ => None,
        }
    } else {
        bridge_class_name(object)
    };
    let number = class.and_then(|class| words::narrow_kind_of(classes, &class));
    let value = match kind {
        kinds::U64 => RuntimeValue::U64(word),
        kinds::F64 => RuntimeValue::F64(f64::from_bits(word)),
        kinds::F32 => RuntimeValue::F32(f32::from_bits(word as u32)),
        kinds::INT..=kinds::U8 => RuntimeValue::I64(word as i64),
        _ => unpack_aot_arg(word),
    };
    let checked = match number {
        Some(number) => narrow_field_value(&value, number),
        None => Ok(None),
    };
    match checked {
        Ok(Some(integer)) if number == Some(kinds::U64) => {
            aot_set_field_str(object, name, aot_store_value(unsigned_field(integer)))
        }
        Ok(Some(integer)) => aot_set_field_i64(object, name, integer as i64),
        Ok(None) if kind <= kinds::OWNED => aot_set_field_str(object, name, word),
        Ok(None) => match value {
            RuntimeValue::I64(n) => aot_set_field_i64(object, name, n),
            value => aot_set_field_str(object, name, aot_store_value(value)),
        },
        Err(message) => raise_index_error(&format!("Type error for field '{field}': {message}")),
    }
}

/// What [`adesh_runtime::aot_keep_typed_word`] is to the Adesh JIT.
pub extern "C" fn aot_keep_typed_word(value: u64) -> u64 {
    let Some(held) = aot_get_value(value) else {
        return value;
    };
    match held {
        RuntimeValue::Int(n) if !adesh_runtime::looks_like_handle(n as u64) => n as u64,
        _ => value,
    }
}

/// What [`adesh_runtime::words::aot_word_of_kind`] is to executables, for
/// booleans and characters.
pub extern "C" fn aot_word_of_kind(value: u64, _kind: u64) -> u64 {
    if !adesh_runtime::is_handle_tagged(value) {
        return value;
    }
    match aot_get_value(value) {
        Some(RuntimeValue::Bool(b)) => u64::from(b),
        Some(RuntimeValue::Char(c)) => u64::from(c),
        _ => value,
    }
}

/// What [`adesh_runtime::native_abi::aot_operand_to_float`] is to executables.
pub extern "C" fn aot_operand_to_float(value: u64, _owned: u64) -> u64 {
    let held = unpack_aot_arg(value);
    match element_as_f64(&held) {
        Some(number) if !matches!(held, RuntimeValue::Bool(_) | RuntimeValue::Char(_)) => {
            number.to_bits()
        }
        _ => expected_number(&held),
    }
}

/// `value` for the integer operations of the runtime library, which take null
/// for anything that is no integer of up to 64 bits.
fn integer_for_runtime(value: &RuntimeValue) -> adesh_runtime::RuntimeValue {
    use adesh_runtime::RuntimeValue as Value;
    match value {
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => Value::Int(*n),
        RuntimeValue::I32(n) => Value::I32(*n),
        RuntimeValue::I16(n) => Value::I16(*n),
        RuntimeValue::I8(n) => Value::I8(*n),
        RuntimeValue::U64(n) => Value::U64(*n),
        RuntimeValue::U32(n) => Value::U32(*n),
        RuntimeValue::U16(n) => Value::U16(*n),
        RuntimeValue::U8(n) => Value::U8(*n),
        RuntimeValue::I128(n) => Value::I128(*n),
        RuntimeValue::U128(n) => Value::U128(*n),
        RuntimeValue::BigInt(n) => {
            use num_traits::ToPrimitive;
            match n.to_i128() {
                Some(n) => Value::BigInt(n),
                None => Value::WideBigInt(n.to_string()),
            }
        }
        _ => Value::Null,
    }
}

fn integer_from_runtime(value: adesh_runtime::RuntimeValue) -> RuntimeValue {
    use adesh_runtime::RuntimeValue as Value;
    match value {
        Value::Int(n) => RuntimeValue::Int(n),
        Value::I32(n) => RuntimeValue::I32(n),
        Value::I16(n) => RuntimeValue::I16(n),
        Value::I8(n) => RuntimeValue::I8(n),
        Value::U64(n) => RuntimeValue::U64(n),
        Value::U32(n) => RuntimeValue::U32(n),
        Value::U16(n) => RuntimeValue::U16(n),
        Value::U8(n) => RuntimeValue::U8(n),
        _ => RuntimeValue::Null,
    }
}

/// What [`adesh_runtime::native_abi::aot_to_number`] is to executables.
pub extern "C" fn aot_to_number(value: u64, how: u64, _owned: u64) -> u64 {
    let held = unpack_aot_arg(value);
    let number = match &held {
        RuntimeValue::Float(n) | RuntimeValue::F64(n) => adesh_runtime::RuntimeValue::F64(*n),
        RuntimeValue::F32(n) => adesh_runtime::RuntimeValue::F32(*n),
        RuntimeValue::Bool(b) => adesh_runtime::RuntimeValue::Bool(*b),
        other => integer_for_runtime(other),
    };
    adesh_runtime::native_abi::converted_number(&number, how)
        .unwrap_or_else(|| expected_number(&held))
}

/// What [`adesh_runtime::native_abi::aot_count_of`] is to executables.
pub extern "C" fn aot_count_of(value: u64, query: u64) -> i64 {
    use adesh_runtime::native_abi::count;
    let is_plain = |held: &RuntimeValue| match held {
        RuntimeValue::Object(_) => {
            !with_aot_collection_instances(|instances| instances.contains_key(&value))
        }
        RuntimeValue::String(_)
        | RuntimeValue::Array(_)
        | RuntimeValue::RawArray(..)
        | RuntimeValue::DynArray { .. }
        | RuntimeValue::Tuple(_)
        | RuntimeValue::Set(_) => false,
        _ => true,
    };
    let is_plain = if adesh_runtime::is_adesh_runtime_handle(value) {
        return adesh_runtime::native_abi::aot_count_of(value, query);
    } else if adesh_runtime::is_handle_tagged(value)
        || crate::execution::arc_bridge::is_arc_handle(value)
    {
        is_plain(&unpack_aot_arg(value))
    } else {
        adesh_runtime::try_cstr_abi_len(value).is_none()
    };
    match query {
        _ if is_plain => -1,
        count::CAPACITY => aot_capacity(value),
        count::METADATA_SIZE => aot_metadata_size(value),
        _ => aot_length(value),
    }
}

/// What [`adesh_runtime::native_abi::aot_operand_to_int`] is to executables.
pub extern "C" fn aot_operand_to_int(value: u64, kind: u64, _owned: u64) -> u64 {
    adesh_runtime::native_abi::integer_operand(&integer_for_runtime(&unpack_aot_arg(value)), kind)
        .unwrap_or_else(raise_index_error)
}

/// A bit operation of [`adesh_runtime::words::arith`] on handles.
pub extern "C" fn aot_value_bitwise(left: u64, right: u64, op: u64) -> u64 {
    let (left, right) = (unpack_aot_arg(left), unpack_aot_arg(right));
    adesh_runtime::native_abi::bitwise(
        op,
        &integer_for_runtime(&left),
        &integer_for_runtime(&right),
    )
    .map_or_else(raise_index_error, |value| {
        aot_store_value(integer_from_runtime(value))
    })
}

/// What [`adesh_runtime::words::aot_declared_word`] is to executables, for the
/// values of the Adesh JIT.
pub extern "C" fn aot_declared_word(value: u64, kind: u64, _owned: u64) -> u64 {
    let word = match unpack_aot_arg(value) {
        RuntimeValue::Float(n) | RuntimeValue::F64(n) => {
            adesh_runtime::words::to_declared(&adesh_runtime::RuntimeValue::F64(n), kind)
        }
        RuntimeValue::F32(n) => {
            adesh_runtime::words::to_declared(&adesh_runtime::RuntimeValue::F32(n), kind)
        }
        // The word of an untyped integer does not say whether it was one of
        // the `u64` values above `i64::MAX`.
        _ if kind == adesh_runtime::words::kind::U64 && !adesh_runtime::is_handle_tagged(value) => {
            Ok(value)
        }
        other
            if !matches!(other, RuntimeValue::BigInt(_))
                && crate::backends::common::builtins::comparison::whole_number(&other)
                    .is_none() =>
        {
            Err("expected a number".to_string())
        }
        number => bigint_word(&aot_value_to_bigint(number), kind),
    };
    word.unwrap_or_else(|message| raise_index_error(&message))
}

/// Fields and elements without a static type are read as 64-bit integers, so
/// only a number beyond them stays a BigInt.
fn store_bigint(number: num_bigint::BigInt) -> u64 {
    aot_store_value(RuntimeValue::BigInt(number))
}

/// Construct an arbitrary-precision `RuntimeValue::BigInt` handle from a
/// NUL-terminated decimal string pointer.
pub extern "C" fn aot_bigint_from_str(ptr: *const c_char) -> u64 {
    let bi = if ptr.is_null() {
        num_bigint::BigInt::from(0i64)
    } else {
        unsafe { std::ffi::CStr::from_ptr(ptr) }
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<num_bigint::BigInt>().ok())
            .unwrap_or_else(|| num_bigint::BigInt::from(0i64))
    };
    store_bigint(bi)
}

pub extern "C" fn aot_bigint_add(lhs: u64, rhs: u64) -> u64 {
    let a = aot_value_to_bigint(unpack_aot_arg(lhs));
    let b = aot_value_to_bigint(unpack_aot_arg(rhs));
    store_bigint(a + b)
}

pub extern "C" fn aot_bigint_sub(lhs: u64, rhs: u64) -> u64 {
    let a = aot_value_to_bigint(unpack_aot_arg(lhs));
    let b = aot_value_to_bigint(unpack_aot_arg(rhs));
    store_bigint(a - b)
}

pub extern "C" fn aot_bigint_mul(lhs: u64, rhs: u64) -> u64 {
    let a = aot_value_to_bigint(unpack_aot_arg(lhs));
    let b = aot_value_to_bigint(unpack_aot_arg(rhs));
    store_bigint(a * b)
}

pub extern "C" fn aot_bigint_div(lhs: u64, rhs: u64) -> u64 {
    use num_traits::Zero;
    let a = aot_value_to_bigint(unpack_aot_arg(lhs));
    let b = aot_value_to_bigint(unpack_aot_arg(rhs));
    if b.is_zero() {
        eprintln!("Runtime error: BigInt division by zero");
        std::process::exit(1);
    }
    store_bigint(a / b)
}

pub extern "C" fn aot_bigint_mod(lhs: u64, rhs: u64) -> u64 {
    use num_traits::Zero;
    let a = aot_value_to_bigint(unpack_aot_arg(lhs));
    let b = aot_value_to_bigint(unpack_aot_arg(rhs));
    if b.is_zero() {
        eprintln!("Runtime error: BigInt modulo by zero");
        std::process::exit(1);
    }
    store_bigint(a % b)
}

pub extern "C" fn aot_bigint_neg(val: u64) -> u64 {
    let a = aot_value_to_bigint(unpack_aot_arg(val));
    store_bigint(-a)
}

pub extern "C" fn aot_bigint_cmp(lhs: u64, rhs: u64) -> i64 {
    let a = aot_value_to_bigint(unpack_aot_arg(lhs));
    let b = aot_value_to_bigint(unpack_aot_arg(rhs));
    match a.cmp(&b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// Dynamic `+`: numeric add or string concat (matches interpreter `runtime_add`).
pub extern "C" fn aot_value_add(left_handle: u64, right_handle: u64) -> u64 {
    let left = unpack_aot_arg(left_handle);
    let right = unpack_aot_arg(right_handle);
    let is_arrayish = |v: &RuntimeValue| {
        matches!(
            v,
            RuntimeValue::Array(_)
                | RuntimeValue::DynArray { .. }
                | RuntimeValue::RawArray(_, _)
                | RuntimeValue::Tuple(_)
        )
    };
    let val_to_str = |rv: &RuntimeValue| -> String {
        match rv {
            RuntimeValue::String(s) => s.clone(),
            RuntimeValue::Int(n) => n.to_string(),
            RuntimeValue::Float(f) | RuntimeValue::F64(f) => adesh_runtime::float_text(*f),
            RuntimeValue::Bool(b) => b.to_string(),
            other => {
                let ast = runtime_value_to_ast_value(other);
                crate::execution::runtime_core::format::fmt(&ast)
            }
        }
    };
    let res = match (&left, &right) {
        // Interpreter parity: `arr + arr` concatenates, it does not stringify.
        _ if is_arrayish(&left) && is_arrayish(&right) => {
            crate::backends::common::builtins::arrays::runtime_array_concat(&[left, right])
        }
        (RuntimeValue::String(a), _) => {
            RuntimeValue::String(format!("{}{}", a, val_to_str(&right)))
        }
        (_, RuntimeValue::String(b)) => RuntimeValue::String(format!("{}{}", val_to_str(&left), b)),
        _ => return numeric_binop(&left, &right, i128::checked_add, |a, b| a + b),
    };
    aot_store_value(res)
}

/// Arithmetic on two dynamic numbers. Integers are computed exactly; a result
/// beyond 64 bits raises an error, because a word cannot hold it.
fn numeric_binop(
    left: &RuntimeValue,
    right: &RuntimeValue,
    int_op: fn(i128, i128) -> Option<i128>,
    float_op: fn(f64, f64) -> f64,
) -> u64 {
    use crate::backends::common::builtins::comparison::whole_number;
    for value in [left, right] {
        let is_word = matches!(value, RuntimeValue::Bool(_) | RuntimeValue::Char(_));
        if is_word || element_as_f64(value).is_none() {
            return expected_number(value);
        }
    }
    let result = match (whole_number(left), whole_number(right)) {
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
            _ => return raise_index_error("integer overflow"),
        },
        _ => match (element_as_f64(left), element_as_f64(right)) {
            (Some(a), Some(b)) => RuntimeValue::F64(float_op(a, b)),
            _ => RuntimeValue::Null,
        },
    };
    aot_store_value(result)
}

fn aot_value_numeric_binop(
    left_handle: u64,
    right_handle: u64,
    int_op: fn(i128, i128) -> Option<i128>,
    float_op: fn(f64, f64) -> f64,
) -> u64 {
    let left = unpack_aot_arg(left_handle);
    let right = unpack_aot_arg(right_handle);
    numeric_binop(&left, &right, int_op, float_op)
}

/// Raise the error for `value`, which is not a number.
fn expected_number(value: &RuntimeValue) -> u64 {
    let shown = runtime_value_to_ast_value(value);
    raise_index_error(&format!("Expected number, got: {shown:?}"))
}

/// Order two dynamic numbers or two strings: -1, 0 or 1, or 2 if they are
/// unordered (NaN). Anything else is an error, as in the interpreter.
pub extern "C" fn aot_value_compare(left_handle: u64, right_handle: u64) -> i64 {
    use crate::backends::common::builtins::comparison::{numeric_f64, text_order, whole_number};
    let left = unpack_aot_arg(left_handle);
    let right = unpack_aot_arg(right_handle);
    if let Some(order) = text_order(&left, &right) {
        return order as i64;
    }
    for value in [&left, &right] {
        if numeric_f64(value).is_none() {
            return expected_number(value) as i64;
        }
    }
    let order = match (whole_number(&left), whole_number(&right)) {
        (Some(a), Some(b)) => Some(a.cmp(&b)),
        _ => numeric_f64(&left).partial_cmp(&numeric_f64(&right)),
    };
    order.map_or(2, |o| o as i64)
}

pub extern "C" fn aot_value_sub(left_handle: u64, right_handle: u64) -> u64 {
    aot_value_numeric_binop(left_handle, right_handle, i128::checked_sub, |a, b| a - b)
}

pub extern "C" fn aot_value_mul(left_handle: u64, right_handle: u64) -> u64 {
    aot_value_numeric_binop(left_handle, right_handle, i128::checked_mul, |a, b| a * b)
}

/// `/` or `%` on dynamic numbers. Two integers give an integer and reject a
/// zero divisor; with a float operand IEEE rules apply.
fn divide_dynamic(
    left_handle: u64,
    right_handle: u64,
    int_op: fn(i128, i128) -> Option<i128>,
    float_op: fn(f64, f64) -> f64,
) -> u64 {
    use crate::backends::common::builtins::comparison::whole_number;
    let left = unpack_aot_arg(left_handle);
    let right = unpack_aot_arg(right_handle);
    if whole_number(&left).is_some() && whole_number(&right) == Some(0) {
        return raise_index_error(adesh_runtime::ERR_DIVISION_BY_ZERO);
    }
    numeric_binop(&left, &right, int_op, float_op)
}

pub extern "C" fn aot_value_div(left_handle: u64, right_handle: u64) -> u64 {
    divide_dynamic(left_handle, right_handle, i128::checked_div, |a, b| a / b)
}

pub extern "C" fn aot_value_mod(left_handle: u64, right_handle: u64) -> u64 {
    divide_dynamic(left_handle, right_handle, i128::checked_rem, |a, b| a % b)
}

/// AOT string concatenation bridge
pub extern "C" fn aot_string_concat(left_handle: u64, right_handle: u64) -> u64 {
    let left_val = unpack_aot_arg(left_handle);
    let right_val = unpack_aot_arg(right_handle);
    let is_arrayish = |v: &RuntimeValue| {
        matches!(
            v,
            RuntimeValue::Array(_)
                | RuntimeValue::DynArray { .. }
                | RuntimeValue::RawArray(_, _)
                | RuntimeValue::Tuple(_)
        )
    };
    if is_arrayish(&left_val) || is_arrayish(&right_val) {
        return aot_store_value(
            crate::backends::common::builtins::arrays::runtime_array_concat(&[left_val, right_val]),
        );
    }

    let val_to_str = |rv: &RuntimeValue| -> String {
        match rv {
            RuntimeValue::String(s) => s.clone(),
            RuntimeValue::Int(n) => n.to_string(),
            RuntimeValue::Float(f) => adesh_runtime::float_text(*f),
            RuntimeValue::Bool(b) => b.to_string(),
            RuntimeValue::Char(c) => c.to_string(),
            RuntimeValue::I8(n) => n.to_string(),
            RuntimeValue::I16(n) => n.to_string(),
            RuntimeValue::I32(n) => n.to_string(),
            RuntimeValue::I64(n) => n.to_string(),
            RuntimeValue::U8(n) => n.to_string(),
            RuntimeValue::U16(n) => n.to_string(),
            RuntimeValue::U32(n) => n.to_string(),
            RuntimeValue::U64(n) => n.to_string(),
            RuntimeValue::F32(f) => adesh_runtime::float_text(*f),
            RuntimeValue::F64(f) => adesh_runtime::float_text(*f),
            _ => {
                let ast = runtime_value_to_ast_value(rv);
                crate::execution::runtime_core::format::fmt(&ast)
            }
        }
    };

    let l_str = val_to_str(&left_val);
    let r_str = val_to_str(&right_val);

    aot_store_value(RuntimeValue::String(format!("{}{}", l_str, r_str)))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_int_to_string(n: i64) -> *mut std::os::raw::c_char {
    let s = n.to_string();
    let c_str = std::ffi::CString::new(s).unwrap();
    let bytes = c_str.as_bytes_with_nul();
    unsafe {
        let ptr = libc::malloc(bytes.len()) as *mut std::os::raw::c_char;
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr() as *const std::os::raw::c_char,
                ptr,
                bytes.len(),
            );
        }
        ptr
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_double_to_string(f: f64) -> *mut std::os::raw::c_char {
    let s = adesh_runtime::float_text(f);
    let c_str = std::ffi::CString::new(s).unwrap();
    let bytes = c_str.as_bytes_with_nul();
    unsafe {
        let ptr = libc::malloc(bytes.len()) as *mut std::os::raw::c_char;
        if !ptr.is_null() {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr() as *const std::os::raw::c_char,
                ptr,
                bytes.len(),
            );
        }
        ptr
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn adesh_array_to_string(
    ptr: *const u8,
    len: i64,
    elem_size: i64,
    is_float: u8,
) -> *mut std::os::raw::c_char {
    let mut parts = Vec::new();
    if !ptr.is_null() && len > 0 && elem_size > 0 {
        for i in 0..len {
            unsafe {
                let elem_ptr = ptr.offset((i * elem_size) as isize);
                if is_float != 0 {
                    if elem_size == 4 {
                        let val = *(elem_ptr as *const f32);
                        parts.push(val.to_string());
                    } else {
                        let val = *(elem_ptr as *const f64);
                        parts.push(val.to_string());
                    }
                } else {
                    match elem_size {
                        1 => parts.push((*(elem_ptr as *const i8)).to_string()),
                        2 => parts.push((*(elem_ptr as *const i16)).to_string()),
                        4 => parts.push((*(elem_ptr as *const i32)).to_string()),
                        8 => parts.push((*(elem_ptr as *const i64)).to_string()),
                        _ => parts.push("?".to_string()),
                    }
                }
            }
        }
    }
    let res = format!("[{}]", parts.join(", "));
    let c_str = std::ffi::CString::new(res).unwrap();
    let bytes = c_str.as_bytes_with_nul();
    unsafe {
        let out = libc::malloc(bytes.len()) as *mut std::os::raw::c_char;
        if !out.is_null() {
            std::ptr::copy_nonoverlapping(
                bytes.as_ptr() as *const std::os::raw::c_char,
                out,
                bytes.len(),
            );
        }
        out
    }
}

/// AOT range creation bridge (start..end or start...end)
pub extern "C" fn aot_make_range(start_handle: u64, end_handle: u64, inclusive: i64) -> u64 {
    let s_val = match unpack_aot_arg(start_handle) {
        RuntimeValue::Int(n) => n,
        RuntimeValue::I64(n) => n,
        RuntimeValue::I32(n) => n as i64,
        _ => 0,
    };
    let e_val = match unpack_aot_arg(end_handle) {
        RuntimeValue::Int(n) => n,
        RuntimeValue::I64(n) => n,
        RuntimeValue::I32(n) => n as i64,
        _ => 0,
    };

    let mut arr = Vec::new();
    if inclusive != 0 {
        for i in s_val..=e_val {
            arr.push(RuntimeValue::Int(i));
        }
    } else {
        for i in s_val..e_val {
            arr.push(RuntimeValue::Int(i));
        }
    }

    aot_store_value(RuntimeValue::Array(arr))
}

/// AOT variant / tag pattern match bridge
pub extern "C" fn aot_matches_variant(val_handle: u64, tag_handle: u64) -> i64 {
    let tag = match get_string_val(tag_handle) {
        Some(s) => s,
        None => return 0,
    };
    let val = unpack_aot_arg(val_handle);
    match val {
        RuntimeValue::Object(map) => {
            if let Some(RuntimeValue::String(variant_name)) = map
                .get("tag")
                .or_else(|| map.get("__tag"))
                .or_else(|| map.get("__struct"))
                .or_else(|| map.get("__class"))
            {
                if variant_name == &tag { 1 } else { 0 }
            } else {
                0
            }
        }
        RuntimeValue::String(s) => {
            if s == tag {
                1
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// AOT container `in` check bridge
pub extern "C" fn aot_contains(container_handle: u64, elem_handle: u64) -> i64 {
    let container = unpack_aot_arg(container_handle);
    let elem = element_word(elem_handle);

    match container {
        RuntimeValue::Array(arr)
        | RuntimeValue::RawArray(_, arr)
        | RuntimeValue::DynArray { data: arr, .. }
        | RuntimeValue::Tuple(arr) => {
            if arr.contains(&elem) {
                1
            } else {
                0
            }
        }
        RuntimeValue::Set(set) => {
            if set.contains(&elem) {
                1
            } else {
                0
            }
        }
        RuntimeValue::Object(map) => {
            if let RuntimeValue::String(key) = elem {
                if map.contains_key(&key) { 1 } else { 0 }
            } else {
                0
            }
        }
        RuntimeValue::String(s) => {
            if let RuntimeValue::String(sub) = elem {
                if s.contains(&sub) { 1 } else { 0 }
            } else {
                0
            }
        }
        _ => 0,
    }
}

/// Create a dictionary with key-value pairs
pub unsafe extern "C" fn aot_make_dict(args_ptr: *const u64, arg_count: usize) -> u64 {
    unsafe { aot_make_object(args_ptr, arg_count) }
}

/// Unbox a runtime value handle to a raw word (for ints, bools, floats, etc.)
pub extern "C" fn aot_unbox(handle: u64) -> u64 {
    if let Some(val) = aot_get_value(handle) {
        match val {
            RuntimeValue::Int(n) | RuntimeValue::I64(n) => n as u64,
            RuntimeValue::U8(n) => n as u64,
            RuntimeValue::U16(n) => n as u64,
            RuntimeValue::U32(n) => n as u64,
            RuntimeValue::I8(n) => n as u64,
            RuntimeValue::I16(n) => n as u64,
            RuntimeValue::I32(n) => n as u64,
            RuntimeValue::U64(n) => n,
            // Explicit casts wrap. Leaving the handle in place made
            // `300n as u8` mask the handle bits instead of the number.
            RuntimeValue::U128(n) => n as u64,
            RuntimeValue::I128(n) => n as u64,
            RuntimeValue::BigInt(n) => {
                use num_traits::ToPrimitive;
                n.to_i128()
                    .map(|v| v as u64)
                    .or_else(|| n.to_u128().map(|v| v as u64))
                    .unwrap_or_else(|| {
                        let bytes = n.to_signed_bytes_le();
                        let mut low = 0u64;
                        for (i, byte) in bytes.iter().take(8).enumerate() {
                            low |= u64::from(*byte) << (8 * i);
                        }
                        low
                    })
            }
            // Keep Bool boxed for untyped print (`insert` → true/false text).
            // Typed Bool paths use `aot_print_bool` (handle-aware) and
            // `aot_to_bool` for conditions / `!`. Float/Null stay boxed too.
            RuntimeValue::Bool(_) => handle,
            RuntimeValue::Float(_) | RuntimeValue::F64(_) | RuntimeValue::F32(_) => handle,
            RuntimeValue::Null => handle,
            _ => handle,
        }
    } else if adesh_runtime::is_handle_tagged(handle) {
        0
    } else {
        handle
    }
}

fn unbox_float(handle: u64) -> f64 {
    aot_get_value(handle)
        .and_then(|v| element_as_f64(&v))
        .unwrap_or(0.0)
}

fn wide_halves(word: u64, signed: bool) -> (u64, u64) {
    if let Some(value) = aot_get_value(word) {
        return match value {
            RuntimeValue::U128(n) => (n as u64, (n >> 64) as u64),
            RuntimeValue::I128(n) => {
                let bits = n as u128;
                (bits as u64, (bits >> 64) as u64)
            }
            RuntimeValue::BigInt(n) => {
                let bits = num_traits::ToPrimitive::to_i128(&n).unwrap_or(0) as u128;
                (bits as u64, (bits >> 64) as u64)
            }
            other => {
                let lo = other.as_int().unwrap_or(0) as u64;
                let hi = if signed {
                    ((lo as i64) >> 63) as u64
                } else {
                    0
                };
                (lo, hi)
            }
        };
    }
    let hi = if signed {
        ((word as i64) >> 63) as u64
    } else {
        0
    };
    (word, hi)
}

/// Raise `integer overflow` when a 128-bit add or subtract leaves its type.
/// `op` is 0 for add and 1 for subtract. `signed` is nonzero for `i128`.
pub extern "C" fn aot_check_wide_arith(
    llo: u64,
    lhi: u64,
    rlo: u64,
    rhi: u64,
    op: u64,
    signed: u64,
) -> u64 {
    let left = ((lhi as u128) << 64) | llo as u128;
    let right = ((rhi as u128) << 64) | rlo as u128;
    let overflow = if signed != 0 {
        let left = left as i128;
        let right = right as i128;
        if op == 0 {
            left.checked_add(right).is_none()
        } else {
            left.checked_sub(right).is_none()
        }
    } else if op == 0 {
        left.checked_add(right).is_none()
    } else {
        left.checked_sub(right).is_none()
    };
    if overflow {
        raise_index_error("integer overflow")
    } else {
        0
    }
}

/// Low 64 bits of a 128-bit integer, including one read back from an array.
pub extern "C" fn aot_wide_lo(word: u64) -> u64 {
    wide_halves(word, false).0
}

/// High 64 bits of a 128-bit integer. `signed` is nonzero for `i128`.
pub extern "C" fn aot_wide_hi(word: u64, signed: u64) -> u64 {
    wide_halves(word, signed != 0).1
}

/// Unbox a number whose static type is `f64`, whatever width it is stored in.
pub extern "C" fn aot_unbox_f64_bits(handle: u64) -> u64 {
    unbox_float(handle).to_bits()
}

/// Unbox a number whose static type is `f32`.
pub extern "C" fn aot_unbox_f32_bits(handle: u64) -> u64 {
    u64::from((unbox_float(handle) as f32).to_bits())
}

fn element_as_f64(value: &RuntimeValue) -> Option<f64> {
    match value {
        RuntimeValue::F32(f) => Some(f64::from(*f)),
        RuntimeValue::U64(n) => Some(*n as f64),
        RuntimeValue::Bool(_) => None,
        _ => value
            .as_float()
            .or_else(|| value.as_int().map(|n| n as f64)),
    }
}

/// Unbox only integer payloads; leave Float/Bool/Object handles intact.
/// Used for Math/JSON/Collections NativeFn results so `Math.floor(x) + 1`
/// works while `Math.sin(x)` / `containsKey` stay printable.
pub extern "C" fn aot_unbox_int(handle: u64) -> u64 {
    if let Some(val) = aot_get_value(handle) {
        match val {
            RuntimeValue::Int(n) | RuntimeValue::I64(n) => n as u64,
            RuntimeValue::U8(n) => n as u64,
            RuntimeValue::U16(n) => n as u64,
            RuntimeValue::U32(n) => n as u64,
            RuntimeValue::U64(n) => n,
            RuntimeValue::I8(n) => n as u64,
            RuntimeValue::I16(n) => n as u64,
            RuntimeValue::I32(n) => n as u64,
            _ => handle,
        }
    } else if adesh_runtime::is_handle_tagged(handle) {
        0
    } else {
        handle
    }
}

/// Construct an Error object with a `message` property
pub extern "C" fn aot_make_error(msg_handle: u64) -> u64 {
    let msg_val = unpack_aot_arg(msg_handle);
    let mut map = crate::utils::collections::ObjectMap::default();
    map.insert("message".to_string(), msg_val);
    map.insert(
        "name".to_string(),
        RuntimeValue::String("Error".to_string()),
    );
    aot_store_value(RuntimeValue::Object(map))
}

/// Make the enum value `{ __enum, tag, value? }`, as the interpreter has it.
/// The names are string data of the program; `payload` is a boxed value and
/// only read if there is one.
pub extern "C" fn aot_make_enum_object(
    enum_name: u64,
    variant: u64,
    payload: u64,
    has_payload: u64,
) -> u64 {
    let (Some(enum_name), Some(variant)) = (get_string_val(enum_name), get_string_val(variant))
    else {
        return aot_store_value(RuntimeValue::Null);
    };
    let mut map = crate::utils::collections::ObjectMap::default();
    map.insert("__enum".to_string(), RuntimeValue::String(enum_name));
    map.insert("tag".to_string(), RuntimeValue::String(variant));
    if has_payload != 0 {
        map.insert("value".to_string(), element_word(payload));
    }
    aot_store_value(RuntimeValue::Object(map))
}

/// Ask `check` about the fields of the enum value `word`; false for anything
/// that is none.
fn with_enum_fields<T: Default>(
    word: u64,
    ask: impl Fn(&crate::utils::collections::ObjectMap<RuntimeValue>) -> T,
) -> T {
    let ask = |value: &RuntimeValue| match value {
        RuntimeValue::Object(fields) => ask(fields),
        _ => T::default(),
    };
    if !adesh_runtime::is_handle_tagged(word) {
        return ask(&unpack_aot_arg(word));
    }
    aot_with_value_ref(word, &ask)
        .unwrap_or_else(|| aot_get_value(word).as_ref().map(&ask).unwrap_or_default())
}

/// Whether the variant of an enum value has this name, as 0 or 1.
pub extern "C" fn aot_enum_tag_eq(value: u64, variant: u64) -> i64 {
    let Some(variant) = get_string_val(variant) else {
        return 0;
    };
    i64::from(with_enum_fields(value, |fields| {
        matches!(fields.get("tag").or_else(|| fields.get("__tag")),
            Some(RuntimeValue::String(tag)) if *tag == variant)
    }))
}

/// What the enum value carries, as the word of a value without static type.
/// Null if there is nothing.
pub extern "C" fn aot_enum_payload(value: u64) -> u64 {
    let payload = with_enum_fields(value, |fields| fields.get("value").cloned());
    runtime_value_to_raw_or_handle(payload.unwrap_or(RuntimeValue::Null))
}

/// Evaluate `std.<intrinsic>(...)` bit-manipulation helpers without requiring
/// a seeded `std` global object (matches interpreter `build_std_module_object`).
pub unsafe extern "C" fn aot_std_call(
    method_name_handle: u64,
    args_ptr: *const u64,
    arg_count: usize,
) -> u64 {
    let method = match get_string_val(method_name_handle) {
        Some(s) => s,
        None => return aot_store_value(RuntimeValue::Null),
    };
    let intrinsic = match crate::runtime::abi::bitwise::BitIntrinsic::ALL
        .iter()
        .find(|(name, _)| *name == method)
    {
        Some((_, intrinsic)) => *intrinsic,
        None => return aot_store_value(RuntimeValue::Null),
    };
    let raw_args = if args_ptr.is_null() || arg_count == 0 {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(args_ptr, arg_count) }
    };
    // Untyped NJIT ints must use I64 (width 64), not `infer_int_value_type`
    // (which shrinks 204 → U8) and not Number/f64 (which loses precision
    // above 2^53 and breaks byte_swap/reverse round-trips).
    let mut ast_args = Vec::with_capacity(raw_args.len());
    for &h in raw_args {
        let rv = unpack_aot_arg(h);
        let ast = match rv {
            RuntimeValue::Int(i) | RuntimeValue::I64(i) => Value::I64(i),
            RuntimeValue::U64(u) => Value::U64(u),
            other => runtime_value_to_ast_value(&other),
        };
        ast_args.push(ast);
    }
    match intrinsic.eval(&ast_args) {
        Ok(v) => {
            // Prefer Int/Bool over tight U8/U16/U64 so print/unbox stay stable.
            // `bit_mask` returns Value::U64; leaving it as RuntimeValue::U64 made
            // Adesh NJIT's post-call `aot_unbox` emit a tagged handle word that
            // `aot_print_u64` then printed as garbage (e.g. bit_mask(4) → huge).
            let rv = match v {
                Value::Number(n) if n.fract() == 0.0 && n.abs() <= i64::MAX as f64 => {
                    RuntimeValue::Int(n as i64)
                }
                Value::I64(n) => RuntimeValue::Int(n),
                Value::U64(n) if n <= i64::MAX as u64 => RuntimeValue::Int(n as i64),
                Value::U64(n) => RuntimeValue::U64(n),
                Value::U8(n) => RuntimeValue::Int(n as i64),
                Value::U16(n) => RuntimeValue::Int(n as i64),
                Value::U32(n) => RuntimeValue::Int(n as i64),
                Value::I8(n) => RuntimeValue::Int(n as i64),
                Value::I16(n) => RuntimeValue::Int(n as i64),
                Value::I32(n) => RuntimeValue::Int(n as i64),
                Value::Bool(b) => RuntimeValue::Bool(b),
                other => ast_value_to_runtime_value(&other),
            };
            aot_store_value(rv)
        }
        Err(_) => aot_store_value(RuntimeValue::Null),
    }
}

/// Construct a Set from an array or iterable handle
pub extern "C" fn aot_make_set_from(arr_handle: u64) -> u64 {
    let val = unpack_aot_arg(arr_handle);
    let items = match val {
        RuntimeValue::Array(items)
        | RuntimeValue::RawArray(_, items)
        | RuntimeValue::Tuple(items)
        | RuntimeValue::Set(items) => items,
        RuntimeValue::DynArray { data, .. } => data,
        other => vec![other],
    };
    let mut unique = Vec::new();
    for item in items {
        if !unique.contains(&item) {
            unique.push(item);
        }
    }
    aot_store_value(RuntimeValue::Set(unique))
}

/// Construct an array supporting spread elements
pub unsafe extern "C" fn aot_make_array_spread(
    values_ptr: *const u64,
    flags_ptr: *const u8,
    count: i64,
) -> u64 {
    if count <= 0 || values_ptr.is_null() {
        return aot_store_value(RuntimeValue::DynArray {
            data: Vec::new(),
            element_type: "number".to_string(),
            concrete_type: "number".to_string(),
            tracked_capacity: None,
        });
    }
    let count = count as usize;
    let values = unsafe { std::slice::from_raw_parts(values_ptr, count) };
    let flags = if flags_ptr.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(flags_ptr, count) }
    };
    let mut result = Vec::new();
    for (i, &v) in values.iter().enumerate() {
        let is_spread = flags.get(i).copied().unwrap_or(0) != 0;
        let val = element_word(v);
        if is_spread {
            match val {
                RuntimeValue::Array(items)
                | RuntimeValue::RawArray(_, items)
                | RuntimeValue::Tuple(items)
                | RuntimeValue::Set(items) => result.extend(items),
                RuntimeValue::DynArray { data, .. } => result.extend(data),
                other => result.push(other),
            }
        } else {
            result.push(val);
        }
    }
    let (elem_ty, concrete_ty) =
        crate::backends::common::builtins::arrays::infer_array_type(&result);
    aot_store_value(RuntimeValue::DynArray {
        data: result,
        element_type: elem_ty,
        concrete_type: concrete_ty,
        tracked_capacity: None,
    })
}

/// Slice an array from start to end
pub extern "C" fn aot_slice_array(arr_handle: u64, start: i64, end: i64) -> u64 {
    let val = unpack_aot_arg(arr_handle);
    let items = match val {
        RuntimeValue::Array(items)
        | RuntimeValue::RawArray(_, items)
        | RuntimeValue::Tuple(items)
        | RuntimeValue::Set(items) => items,
        RuntimeValue::DynArray { data, .. } => data,
        _ => Vec::new(),
    };
    let len = items.len() as i64;
    let s = start.max(0).min(len) as usize;
    let e = end.max(0).min(len) as usize;
    let slice = if s < e {
        items[s..e].to_vec()
    } else {
        Vec::new()
    };
    aot_store_value(RuntimeValue::Array(slice))
}

/// Initialize an array with `count` copies of `elem_handle`
pub extern "C" fn aot_array_init(elem_handle: u64, count: i64) -> u64 {
    let elem = element_word(elem_handle);
    let count = count.max(0) as usize;
    let arr = vec![elem; count];
    aot_store_value(RuntimeValue::Array(arr))
}

/// Convert a value handle to an integer
pub extern "C" fn aot_to_int(h: u64) -> i64 {
    let val = unpack_aot_arg(h);
    if let Some(n) = val.as_int() {
        n
    } else {
        match val {
            RuntimeValue::String(s) => s.trim().parse::<i64>().unwrap_or(0),
            RuntimeValue::Bool(b) => {
                if b {
                    1
                } else {
                    0
                }
            }
            _ => 0,
        }
    }
}

/// Convert a value handle to a float
pub extern "C" fn aot_to_float(h: u64) -> f64 {
    let val = unpack_aot_arg(h);
    if let Some(f) = val.as_float() {
        f
    } else {
        match val {
            RuntimeValue::String(s) => s.trim().parse::<f64>().unwrap_or(0.0),
            RuntimeValue::Bool(b) => {
                if b {
                    1.0
                } else {
                    0.0
                }
            }
            _ => 0.0,
        }
    }
}

/// Convert a value handle to a boolean
pub extern "C" fn aot_to_bool(h: u64) -> i64 {
    let val = unpack_aot_arg(h);
    i64::from(val.is_truthy())
}

/// Convert a value handle to a string handle
pub extern "C" fn aot_to_string(h: u64) -> u64 {
    let val = unpack_aot_arg(h);
    aot_store_value(RuntimeValue::String(val.as_string()))
}

/// Call a first-class callable: `RuntimeValue::Function` (Promise resolve/
/// reject) via the promise runtime, otherwise a native closure fat pointer.
pub unsafe extern "C" fn aot_call_indirect(
    callee: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    argc: u64,
) -> u64 {
    let count = (argc as usize).min(3);
    let value = aot_get_value(callee);
    if matches!(&value, Some(RuntimeValue::Function(_)))
        && value.as_ref().and_then(function_word).is_none()
    {
        let mut args = Vec::with_capacity(1 + count);
        args.push(unpack_aot_arg(callee));
        let raw = [a0, a1, a2];
        for i in 0..count {
            args.push(unpack_aot_arg(raw[i]));
        }
        let registry = crate::backends::common::builtins::BuiltinRegistry::new();
        let res = registry
            .get("call_indirect")
            .map(|f| f(&args))
            .unwrap_or(RuntimeValue::Null);
        return aot_store_value(res);
    }
    match closure_cell(callee) {
        // SAFETY: the cell is registered, or compiled code calls one of its own.
        Some(cell) => unsafe { invoke_closure(cell, [a0, a1, a2]) },
        None => raise_index_error("type 'value' is not callable"),
    }
}

/// `Promise(executor)` for Adesh Native JIT: run the executor with
/// resolve/reject callbacks, await settlement, and return an immediately
/// ready async-future handle (i64 ABI) so coroutine `await` can take the
/// result via `adesh_async_future_take_result`.
pub unsafe extern "C" fn aot_promise_from_executor(cb_ptr: u64) -> u64 {
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let promise = registry
        .get("Promise.new")
        .map(|f| f(&[]))
        .unwrap_or(RuntimeValue::Null);
    let resolve = registry
        .get("__make_resolve")
        .map(|f| f(std::slice::from_ref(&promise)))
        .unwrap_or(RuntimeValue::Null);
    let reject = registry
        .get("__make_reject")
        .map(|f| f(std::slice::from_ref(&promise)))
        .unwrap_or(RuntimeValue::Null);
    let resolve_h = aot_store_value(resolve);
    let reject_h = aot_store_value(reject);
    unsafe { invoke_closure_2(cb_ptr, resolve_h, reject_h) };
    let settled = registry
        .get("await")
        .map(|f| f(&[promise]))
        .unwrap_or(RuntimeValue::Null);
    let bits = match settled {
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => n,
        other => aot_store_value(other) as i64,
    };
    adesh_runtime::adesh_async_future_ready(bits) as u64
}

/// Convert a supported native bridge value into an owned v2 wire value.
/// Unsupported values are rejected before the legacy conversion can erase them.
pub fn encode_v2(
    value: &RuntimeValue,
) -> Result<adesh_runtime::abi_v2::Value, adesh_runtime::abi_v2::Status> {
    use adesh_runtime::abi_v2::Status;
    fn check(value: &RuntimeValue, depth: usize) -> Result<(), Status> {
        if depth > 128 {
            return Err(Status::Unsupported);
        }
        match value {
            RuntimeValue::Null
            | RuntimeValue::Bool(_)
            | RuntimeValue::Int(_)
            | RuntimeValue::Float(_)
            | RuntimeValue::String(_) => Ok(()),
            RuntimeValue::Array(v) | RuntimeValue::Tuple(v) => {
                for item in v {
                    check(item, depth + 1)?;
                }
                Ok(())
            }
            RuntimeValue::Object(v) => {
                for item in v.values() {
                    check(item, depth + 1)?;
                }
                Ok(())
            }
            _ => Err(Status::Unsupported),
        }
    }
    check(value, 0)?;
    adesh_runtime::abi_v2::encode(bridge_rv_to_adesh_rv(value))
}

/// Borrow a v2 wire value and copy it into the native bridge representation.
pub fn decode_v2(
    value: adesh_runtime::abi_v2::Value,
) -> Result<RuntimeValue, adesh_runtime::abi_v2::Status> {
    use adesh_runtime::RuntimeValue as R;
    use adesh_runtime::abi_v2::Status;
    fn check(value: &R, depth: usize) -> Result<(), Status> {
        if depth > 128 {
            return Err(Status::Unsupported);
        }
        match value {
            R::Null
            | R::Bool(_)
            | R::Int(_)
            | R::I64(_)
            | R::Float(_)
            | R::F64(_)
            | R::String(_) => Ok(()),
            R::Array(v) | R::Tuple(v) => {
                for item in v {
                    check(item, depth + 1)?;
                }
                Ok(())
            }
            R::Object(v) => {
                for item in v.values() {
                    check(item, depth + 1)?;
                }
                Ok(())
            }
            _ => Err(Status::Unsupported),
        }
    }
    let value = adesh_runtime::abi_v2::decode(value)?;
    check(&value, 0)?;
    Ok(adesh_rv_to_bridge_rv(&value))
}

#[cfg(test)]
mod handle_slab_tests {
    use super::{AOT_GEN_MASK, AotHandleSlab};
    use crate::backends::common::builtins::RuntimeValue;

    #[test]
    fn stale_handle_is_rejected_after_slot_reuse() {
        let mut slab = AotHandleSlab::new();
        let stale = slab.insert(RuntimeValue::Int(1));
        assert!(slab.remove(stale).is_some());
        let current = slab.insert(RuntimeValue::Int(2));

        assert_eq!(stale & 0xFFFF_FFFF, current & 0xFFFF_FFFF);
        assert_ne!(stale, current);
        assert!(slab.get_ref(stale).is_none());
        assert!(matches!(slab.get_ref(current), Some(RuntimeValue::Int(2))));
        assert!(slab.remove(stale).is_none());
    }

    #[test]
    fn rejects_handles_from_other_handle_domains() {
        let mut slab = AotHandleSlab::new();
        let handle = slab.insert(RuntimeValue::Int(7));
        let native_jit_domain_handle = handle & !0x3000_0000_0000_0000;

        assert!(slab.get_ref(native_jit_domain_handle).is_none());
        assert!(slab.remove(native_jit_domain_handle).is_none());
        assert!(matches!(slab.get_ref(handle), Some(RuntimeValue::Int(7))));
    }

    #[test]
    fn exhausted_generation_retires_slot_without_reviving_stale_handle() {
        let mut slab = AotHandleSlab::new();
        let old = slab.insert(RuntimeValue::Int(1));
        let index = (old & 0xFFFF_FFFF) as usize;
        slab.slots[index].generation = AOT_GEN_MASK as u32;
        let last_generation_handle = AotHandleSlab::encode(index as u32, AOT_GEN_MASK as u32);

        assert!(slab.remove(last_generation_handle).is_some());
        let fresh = slab.insert(RuntimeValue::Int(2));

        assert_ne!(fresh & 0xFFFF_FFFF, index as u64);
        assert!(slab.get_ref(last_generation_handle).is_none());
        assert!(slab.get_ref(old).is_none());
        assert_eq!(slab.free_list.len(), 0);
    }
}
