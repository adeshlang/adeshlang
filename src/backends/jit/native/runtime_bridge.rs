//! Runtime Bridge for Native JIT
//!
//! This module provides C-callable functions that bridge JIT-compiled code
//! with the Rust runtime for complex operations like creating and printing
//! arrays, objects, and other composite data structures.
//!
//! # Safety
//!
//! Nearly every `extern "C"` export here is called only from JIT-generated
//! machine code (or from other bridge helpers). Callers must uphold:
//!
//! - **Handles:** Tagged `u64` values (`HANDLE_TAG`) refer to entries in the
//!   thread-local `RUNTIME_VALUES` map. Untagged words are treated as raw
//!   immediates / pointers only by APIs that document that ABI.
//! - **Pointers:** Any `*const c_char` / slice pointer argument must be null
//!   or point to a valid, readable region for the length the callee assumes.
//! - **Thread locality:** The handle store is thread-local; do not pass
//!   handles across threads without an explicit cross-thread protocol.
//! - **No double-free / use-after-free:** Freeing a handle invalidates it;
//!   subsequent use is undefined from the generated-code contract.
//!
//! SAFETY: These entry points are unsound if invoked with arbitrary
//! user-supplied pointers or recycled handles. They are safe only under the
//! invariants maintained by the native JIT codegen and its lowering.

use crate::backends::common::builtins::function_value::{function_value, function_word};
use crate::backends::common::builtins::instance_ref::{InstanceRef, InstanceTable, Owners};
use crate::backends::common::builtins::{CURRENT_EXCEPTION, RuntimeValue};
use crate::parsing::hir_lower::clean_type_name;
use crate::utils::collections::FastMap;
use adesh_runtime::native_abi::assertions;
use std::cell::RefCell;
use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicU64, Ordering};

// Thread-local generational slab for runtime values created by JIT.
// Handle layout (64 bits):
//   [63..62] HANDLE_TAG (0b01)
//   [61..60] 0b00 (keeps payload < 2^60, distinct from adesh_runtime handles)
//   [59..32] 28-bit non-zero generation (detects stale/forged handles)
//   [31..0]  32-bit slot index (O(1) Vec lookup, zero hashing)
const GEN_SHIFT: u32 = 32;
const GEN_MASK: u64 = 0x0FFF_FFFF;
const INDEX_MASK: u64 = 0xFFFF_FFFF;
// Local JIT handles occupy domain 00 in the two bits below HANDLE_TAG.
const HANDLE_DOMAIN_MASK: u64 = 0x3000_0000_0000_0000;
const HANDLE_DOMAIN: u64 = 0x0000_0000_0000_0000;

#[derive(Clone)]
struct HandleSlot {
    generation: u32,
    value: Option<RuntimeValue>,
}

#[derive(Clone)]
struct HandleSlab {
    slots: Vec<HandleSlot>,
    free_list: Vec<u32>,
}

impl HandleSlab {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            free_list: Vec::new(),
        }
    }

    #[inline]
    fn encode(index: u32, generation: u32) -> u64 {
        HANDLE_TAG | (((generation as u64) & GEN_MASK) << GEN_SHIFT) | (index as u64)
    }

    #[inline]
    fn decode(handle: u64) -> Option<(usize, u32)> {
        if !adesh_runtime::is_handle_tagged(handle)
            || (handle & HANDLE_DOMAIN_MASK) != HANDLE_DOMAIN
        {
            return None;
        }
        let generation = ((handle >> GEN_SHIFT) & GEN_MASK) as u32;
        if generation == 0 {
            return None;
        }
        let idx = (handle & INDEX_MASK) as usize;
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
            self.slots.push(HandleSlot {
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
                // Never wrap a generation: after its last representable value
                // this slot is retired permanently, so an ancient handle can
                // never become valid again. Retirement costs one slot only
                // after 2^28 lifetimes of that slot.
                if slot.generation < GEN_MASK as u32 && self.free_list.try_reserve(1).is_ok() {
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

#[cfg(test)]
mod handle_slab_tests {
    use super::{GEN_MASK, HandleSlab};
    use crate::backends::common::builtins::RuntimeValue;

    #[test]
    fn stale_handle_is_rejected_after_slot_reuse() {
        let mut slab = HandleSlab::new();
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
        let mut slab = HandleSlab::new();
        let handle = slab.insert(RuntimeValue::Int(7));
        let aot_domain_handle = handle | 0x2000_0000_0000_0000;

        assert!(slab.get_ref(aot_domain_handle).is_none());
        assert!(slab.remove(aot_domain_handle).is_none());
        assert!(matches!(slab.get_ref(handle), Some(RuntimeValue::Int(7))));
    }

    #[test]
    fn exhausted_generation_retires_slot_without_reviving_stale_handle() {
        let mut slab = HandleSlab::new();
        let old = slab.insert(RuntimeValue::Int(1));
        let index = (old & 0xFFFF_FFFF) as usize;
        slab.slots[index].generation = GEN_MASK as u32;
        let last_generation_handle = HandleSlab::encode(index as u32, GEN_MASK as u32);

        assert!(slab.remove(last_generation_handle).is_some());
        let fresh = slab.insert(RuntimeValue::Int(2));

        assert_ne!(fresh & 0xFFFF_FFFF, index as u64);
        assert!(slab.get_ref(last_generation_handle).is_none());
        assert!(slab.get_ref(old).is_none());
        assert_eq!(slab.free_list.len(), 0);
    }
}

thread_local! {
    static RUNTIME_VALUES: RefCell<HandleSlab> = RefCell::new(HandleSlab::new());
    static JIT_OWNERS: RefCell<Owners> = RefCell::new(Owners::default());
    static JIT_FUNCTIONS: RefCell<FastMap<String, JitFunction>> = RefCell::new(FastMap::default());
    /// The fields that each class or struct declares as floats, inherited ones
    /// included.
    static JIT_FLOAT_FIELDS: RefCell<FastMap<String, Vec<String>>> = RefCell::new(FastMap::default());
    /// The class fields that hold narrow integers.
    static JIT_NARROW_FIELDS: RefCell<crate::parsing::narrow_fields::NarrowFields> =
        RefCell::new(Default::default());
    /// The closures of functions that capture nothing, by name.
    static JIT_FUNCTION_VALUES: RefCell<FastMap<String, u64>> = RefCell::new(FastMap::default());
    static JIT_CLOSURES: RefCell<FastMap<u64, (String, JitCaptures)>> = RefCell::new(FastMap::default());
    /// Imported stdlib/native module objects (`Value::Object` containing `NativeFn`s)
    /// that cannot be losslessly converted to `RuntimeValue`.
    static JIT_NATIVE_MODULES: RefCell<FastMap<u64, crate::parsing::ast::Value>> = RefCell::new(FastMap::default());
}

pub fn store_native_module_value(val: crate::parsing::ast::Value) -> u64 {
    let rv = ast_value_to_runtime_value(&val);
    let handle = store_value(rv);
    JIT_NATIVE_MODULES.with(|mods| {
        mods.borrow_mut().insert(handle, val);
    });
    handle
}

fn value_contains_native_fn(val: &crate::parsing::ast::Value) -> bool {
    match val {
        crate::parsing::ast::Value::Function(_) => true,
        crate::parsing::ast::Value::Object(map) => map.values().any(value_contains_native_fn),
        _ => false,
    }
}

pub fn store_prebound_value(val: &crate::parsing::ast::Value) -> u64 {
    if value_contains_native_fn(val) {
        store_native_module_value(val.clone())
    } else {
        store_value(ast_value_to_runtime_value(val))
    }
}

thread_local! {
    static STDLIB_REGISTRY: std::cell::RefCell<Option<crate::stdlib::registry::BuiltinRegistry>> =
        const { std::cell::RefCell::new(None) };
    static STDLIB_MODULE_HANDLES: RefCell<FastMap<String, u64>> = RefCell::new(FastMap::default());
}

fn set_pending_exception(msg: String) {
    CURRENT_EXCEPTION.with(|exc| {
        *exc.borrow_mut() = Some(RuntimeValue::String(msg));
    });
}

fn with_stdlib_registry<R>(f: impl FnOnce(&crate::stdlib::registry::BuiltinRegistry) -> R) -> R {
    STDLIB_REGISTRY.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let reg = borrow.get_or_insert_with(crate::stdlib::create_stdlib);
        f(reg)
    })
}

fn build_stdlib_namespace_value(name: &str) -> Option<crate::parsing::ast::Value> {
    // Prefer the same module object builders the interpreter uses so
    // NativeFn identities stay shared across engines.
    if let Some(module) =
        crate::backends::common::builtins::stdlib_bridge::resolve_stdlib_namespace(name)
    {
        return Some(module);
    }

    match name {
        "std" | "Std" | "STD" => {
            // Bit-manipulation intrinsics (`std.bit_count`, `std.rotate_left`, …).
            return Some(crate::runtime::stdlib_src::core::operators::build_std_module_object());
        }
        "Encoding" | "encoding" => {
            return Some(crate::runtime::stdlib_src::encoding::api::build_encoding_module_object());
        }
        "Random" | "random" => {
            return Some(crate::runtime::stdlib_src::random::api::build_random_module_object());
        }
        "Crypto" | "crypto" => {
            return Some(crate::runtime::stdlib_src::crypto::api::build_crypto_module_object());
        }
        "Path" | "path" => {
            return Some(crate::runtime::stdlib_src::path::build_path_module_object());
        }
        "Env" | "env" => {
            return Some(crate::runtime::stdlib_src::system::args::build_env_module_object());
        }
        "Process" | "process" => {
            return Some(
                crate::runtime::stdlib_src::system::process::build_process_module_object(),
            );
        }
        "Time" => {
            return Some(crate::runtime::stdlib_src::system::time::build_time_module_object());
        }
        "Compression" | "compression" => {
            #[cfg(not(target_arch = "wasm32"))]
            {
                return Some(
                    crate::runtime::stdlib_src::compression::api::build_compression_module_object(),
                );
            }
            #[cfg(target_arch = "wasm32")]
            {
                return None;
            }
        }
        _ => {}
    }

    with_stdlib_registry(|registry| {
        let mut env = crate::parsing::ast::NoopEnv;
        if let Some(init) = registry.get(name)
            && let Ok(v) = init(&mut env, vec![])
        {
            return Some(v);
        }
        let prefix = format!("{name}.");
        let mut methods: crate::utils::collections::ObjectMap<crate::parsing::ast::Value> =
            crate::utils::collections::ObjectMap::default();
        for full in registry.all_names() {
            if let Some(method) = full.strip_prefix(&prefix)
                && let Some(func) = registry.get(full)
            {
                methods.insert(
                    method.to_string(),
                    crate::parsing::ast::Value::Function(crate::parsing::ast::NativeFn(func)),
                );
            }
        }
        if methods.is_empty() {
            None
        } else {
            Some(crate::parsing::ast::Value::Object(std::sync::Arc::new(
                methods,
            )))
        }
    })
}

/// Resolve a stdlib namespace module (e.g. `Encoding`, `Math`, `JSON`, `Path`,
/// `Random`, `Crypto`, `Process`) to a cached `JIT_NATIVE_MODULES` handle.
#[unsafe(no_mangle)]
pub extern "C" fn jit_get_stdlib_module(name_ptr: u64) -> u64 {
    let Some(name) = get_string_val(name_ptr) else {
        return 0;
    };
    if let Some(handle) = STDLIB_MODULE_HANDLES.with(|m| m.borrow().get(&name).copied()) {
        return handle;
    }
    let Some(obj) = build_stdlib_namespace_value(&name) else {
        return 0;
    };
    let handle = store_prebound_value(&obj);
    STDLIB_MODULE_HANDLES.with(|m| {
        m.borrow_mut().insert(name, handle);
    });
    handle
}

/// A compiled function that the runtime finds by its name.
#[derive(Clone, Copy)]
pub struct JitFunction {
    /// The function itself, whose parameters and result have their own types.
    pub code: usize,
    /// An entry of the type [`WordEntry`].
    pub words: usize,
}

/// Calls a function with the arguments at an address, of which there are so
/// many. Each argument and the result is an integer or a handle.
type WordEntry = unsafe extern "C" fn(*const u64, u64) -> u64;

impl JitFunction {
    fn call(self, args: &[u64]) -> u64 {
        // SAFETY: the compiler registers an entry of this type for each
        // function, and code of the JIT is never freed while it can run.
        let entry = unsafe { std::mem::transmute::<usize, WordEntry>(self.words) };
        // SAFETY: the entry reads the arguments of the slice at most.
        unsafe { entry(args.as_ptr(), args.len() as u64) }
    }
}

fn jit_function(name: &str) -> Option<JitFunction> {
    JIT_FUNCTIONS.with(|functions| functions.borrow().get(name).copied())
}

pub fn register_jit_function(name: String, function: JitFunction) {
    JIT_FUNCTIONS.with(|funcs| {
        funcs.borrow_mut().insert(name, function);
    });
}

pub fn register_jit_float_fields(class: String, fields: Vec<String>) {
    JIT_FLOAT_FIELDS.with(|classes| {
        let mut classes = classes.borrow_mut();
        if fields.is_empty() {
            classes.remove(&class);
        } else {
            classes.insert(class, fields);
        }
    });
}

pub fn register_jit_narrow_fields(fields: &crate::parsing::narrow_fields::NarrowFields) {
    JIT_NARROW_FIELDS.with(|known| *known.borrow_mut() = fields.clone());
}

/// `value` as the shared object `handle` holds it in `field`. `None` if it does
/// not fit the narrow integer that the field is declared as; the error is then
/// pending.
fn shared_field_value(handle: u64, field: &str, value: RuntimeValue) -> Option<RuntimeValue> {
    if !crate::execution::arc_bridge::is_arc_handle(handle)
        || !JIT_NARROW_FIELDS.with(|known| known.borrow().owners(field).is_some())
    {
        return Some(value);
    }
    let object = crate::execution::arc_bridge::arc_manager()
        .lock()
        .ok()
        .and_then(|manager| manager.get_value(handle).ok());
    match object.as_ref().map(ast_value_to_runtime_value) {
        Some(RuntimeValue::Object(object)) => narrow_value(&object, field, value),
        _ => Some(value),
    }
}

/// `value` as `object` holds it in `field` if that is declared as a narrow
/// integer. `None` if it does not fit; the error is then pending.
fn narrow_value(
    object: &crate::utils::collections::ObjectMap<RuntimeValue>,
    field: &str,
    value: RuntimeValue,
) -> Option<RuntimeValue> {
    let number = JIT_NARROW_FIELDS.with(|known| {
        let known = known.borrow();
        let owners = known.owners(field)?;
        if let Some(RuntimeValue::String(name)) = object.get("__struct") {
            return owners.get(&format!("struct:{name}")).copied();
        }
        let class = match object.get("__class").or_else(|| object.get("__class__"))? {
            RuntimeValue::String(class) => class,
            RuntimeValue::Object(class) => match class.get("name")? {
                RuntimeValue::String(class) => class,
                _ => return None,
            },
            _ => return None,
        };
        owners.get(class).copied()
    });
    let Some(number) = number else {
        return Some(value);
    };
    match crate::backends::aot::runtime_bridge::narrow_field_value(&value, number) {
        Ok(Some(integer)) if number == adesh_runtime::words::kind::U64 => Some(
            crate::backends::aot::runtime_bridge::unsigned_field(integer),
        ),
        Ok(Some(integer)) => Some(RuntimeValue::Int(integer as i64)),
        Ok(None) => Some(value),
        Err(message) => {
            set_pending_exception(format!("Type error for field '{field}': {message}"));
            None
        }
    }
}

/// `value` as `object` holds it in `field`: a field that is declared as a float
/// holds no integer. `None` if it does not fit a narrow integer field.
fn field_value(
    object: &crate::utils::collections::ObjectMap<RuntimeValue>,
    field: &str,
    value: RuntimeValue,
) -> Option<RuntimeValue> {
    let value = narrow_value(object, field, value)?;
    let is_declared_float = || {
        JIT_FLOAT_FIELDS.with(|classes| {
            let classes = classes.borrow();
            let name = object.get("__class").or_else(|| object.get("__struct"));
            let Some(RuntimeValue::String(class)) = name else {
                return false;
            };
            let fields = classes.get(class);
            fields.is_some_and(|fields| fields.iter().any(|f| f == field))
        })
    };
    let is_integer = matches!(
        value,
        RuntimeValue::Int(_) | RuntimeValue::I64(_) | RuntimeValue::BigInt(_)
    );
    Some(match value.as_float() {
        Some(number) if is_integer && is_declared_float() => RuntimeValue::Float(number),
        _ => value,
    })
}

pub const HANDLE_TAG: u64 = adesh_runtime::HANDLE_TAG;

#[inline]
pub fn store_value(value: RuntimeValue) -> u64 {
    if let RuntimeValue::Instance(instance) = value {
        // Whoever gets the handle is an owner now.
        return instance.into_handle();
    }
    if let Some(closure) = function_word(&value) {
        return closure;
    }
    RUNTIME_VALUES.with(|values| values.borrow_mut().insert(value))
}

#[inline]
fn with_value_ref<R>(handle: u64, f: impl FnOnce(&RuntimeValue) -> R) -> Option<R> {
    if !adesh_runtime::is_handle_tagged(handle) {
        return None;
    }
    RUNTIME_VALUES.with(|values| values.borrow().get_ref(handle).map(f))
}

#[inline]
fn with_value_mut<R>(handle: u64, f: impl FnOnce(&mut RuntimeValue) -> R) -> Option<R> {
    if !adesh_runtime::is_handle_tagged(handle) {
        return None;
    }
    RUNTIME_VALUES.with(|values| values.borrow_mut().get_mut(handle).map(f))
}

/// The instances of this thread's table.
struct JitInstances;

static JIT_INSTANCES: JitInstances = JitInstances;

impl InstanceTable for JitInstances {
    fn read(&self, handle: u64) -> Option<RuntimeValue> {
        get_value(handle)
    }

    fn with_owners(&self, action: &mut dyn FnMut(&mut Owners)) {
        // The table goes away with its thread, and so do all the instances.
        let _ = JIT_OWNERS.try_with(|owners| action(&mut owners.borrow_mut()));
    }
}

fn is_class_instance(value: &RuntimeValue) -> bool {
    matches!(value, RuntimeValue::Object(fields)
        if fields.contains_key("__class") || fields.contains_key("__class__"))
}

/// What a container holds for `word`: a reference to a class instance, else a
/// copy of the value.
fn element_word(word: u64) -> RuntimeValue {
    if with_value_ref(word, is_class_instance) == Some(true) {
        return RuntimeValue::Instance(InstanceRef::new(word, &JIT_INSTANCES));
    }
    unpack_jit_arg(word)
}

#[inline]
fn get_value(handle: u64) -> Option<RuntimeValue> {
    if let Some(value) = with_value_ref(handle, |v| v.clone()) {
        return Some(value);
    }
    let is_closure = adesh_runtime::is_handle_tagged(handle)
        && JIT_CLOSURES.with(|closures| closures.borrow().contains_key(&handle));
    is_closure.then(|| function_value(handle))
}

pub fn get_runtime_value(handle: u64) -> Option<RuntimeValue> {
    get_value(handle)
}

#[inline]
fn remove_value(handle: u64) -> Option<RuntimeValue> {
    if adesh_runtime::is_handle_tagged(handle) {
        RUNTIME_VALUES.with(|values| values.borrow_mut().remove(handle))
    } else {
        None
    }
}

#[inline]
fn update_value(handle: u64, value: RuntimeValue) {
    let _ = with_value_mut(handle, |slot| *slot = value);
}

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
        // Keep Bool/Null/String/Float as handles so `print` / `typeof` /
        // `vec[i] + vec[j]` stay correct. Unboxing floats to raw IEEE bits made
        // Cranelift treat `1.0` as the integer `4607182418800017408`.
        // Integer unboxing is what dict/array index arithmetic needs.
        other => store_value(other),
    }
}

/// Helper to get a string from either a handle (dynamic) or a pointer (const)
fn get_string_val(handle_or_ptr: u64) -> Option<String> {
    if adesh_runtime::is_handle_tagged(handle_or_ptr) {
        if let Some(RuntimeValue::String(s)) = get_value(handle_or_ptr) {
            return Some(s);
        }
        None
    } else {
        adesh_runtime::try_cstr_abi_string(handle_or_ptr)
    }
}

/// A function that the program passes to the runtime, with what it captured.
struct JitCallback {
    function: JitFunction,
    captures: JitCaptures,
}

impl JitCallback {
    fn call(&self, args: &[u64]) -> u64 {
        if self.captures.words.is_empty() {
            return self.function.call(args);
        }
        self.function.call(&[&self.captures.words, args].concat())
    }
}

/// The function that `raw` is: a closure, or the address of a function's name.
thread_local! {
    static JIT_CALLBACK_TABLE: RefCell<FastMap<u32, u64>> = RefCell::new(FastMap::default());
    static JIT_CALLBACK_NEXT: RefCell<u32> = const { RefCell::new(1) };
}

fn register_jit_callback(raw: u64) -> usize {
    adesh_runtime::jit_callbacks::set_handler(jit_callback_handler);
    let id = JIT_CALLBACK_NEXT.with(|next| {
        let mut next = next.borrow_mut();
        let id = *next;
        *next = next.saturating_add(1);
        id
    });
    JIT_CALLBACK_TABLE.with(|table| {
        table.borrow_mut().insert(id, raw);
    });
    adesh_runtime::jit_callbacks::encode(id)
}

fn jit_callback_handler(id: u32, args: &[i64]) -> u64 {
    let Some(raw) = JIT_CALLBACK_TABLE.with(|table| table.borrow().get(&id).copied()) else {
        return 0;
    };
    // Router dispatch stores request and response objects in the AOT handle
    // table. The compiled handler expects Cranelift runtime handles.
    let words: Vec<u64> = args
        .iter()
        .map(|arg| {
            let value = adesh_runtime::unpack_aot_arg(*arg as u64);
            let core = crate::backends::common::builtins::net_bridge::adesh_rv_to_core_rv(&value);
            store_value(core)
        })
        .collect();
    // SAFETY: `words` stays alive for the call, and each word is a handle
    // owned by this thread's Cranelift runtime table.
    let result = jit_call_closure(raw, words.as_ptr(), words.len());
    let core = unpack_jit_arg(result);
    let runtime = crate::backends::common::builtins::net_bridge::core_rv_to_adesh_rv(&core);
    adesh_runtime::aot_store_value(runtime)
}

fn jit_callback(raw: u64) -> Option<JitCallback> {
    let (name, captures) = if adesh_runtime::is_handle_tagged(raw) {
        JIT_CLOSURES.with(|closures| closures.borrow().get(&raw).cloned())?
    } else {
        (
            adesh_runtime::try_cstr_abi_string(raw)?,
            JitCaptures::default(),
        )
    };
    let function = jit_function(&name)?;
    Some(JitCallback { function, captures })
}

#[derive(Clone)]
struct JitCallbackState {
    values: HandleSlab,
    functions: FastMap<String, JitFunction>,
    closures: FastMap<u64, (String, JitCaptures)>,
    modules: FastMap<u64, crate::parsing::ast::Value>,
    module_handles: FastMap<String, u64>,
    exception: Option<RuntimeValue>,
}

impl JitCallbackState {
    fn capture() -> Self {
        Self {
            values: RUNTIME_VALUES.with(|v| v.borrow().clone()),
            functions: JIT_FUNCTIONS.with(|v| v.borrow().clone()),
            closures: JIT_CLOSURES.with(|v| v.borrow().clone()),
            modules: JIT_NATIVE_MODULES.with(|v| v.borrow().clone()),
            module_handles: STDLIB_MODULE_HANDLES.with(|v| v.borrow().clone()),
            exception: None,
        }
    }

    fn swap_with_thread(&mut self) {
        RUNTIME_VALUES.with(|v| std::mem::swap(&mut self.values, &mut v.borrow_mut()));
        JIT_FUNCTIONS.with(|v| std::mem::swap(&mut self.functions, &mut v.borrow_mut()));
        JIT_CLOSURES.with(|v| std::mem::swap(&mut self.closures, &mut v.borrow_mut()));
        JIT_NATIVE_MODULES.with(|v| std::mem::swap(&mut self.modules, &mut v.borrow_mut()));
        STDLIB_MODULE_HANDLES
            .with(|v| std::mem::swap(&mut self.module_handles, &mut v.borrow_mut()));
        CURRENT_EXCEPTION.with(|v| std::mem::swap(&mut self.exception, &mut v.borrow_mut()));
    }
}

struct JitCallbackGuard(JitCallbackState);

impl JitCallbackGuard {
    fn enter(state: &JitCallbackState) -> Self {
        let mut saved = state.clone();
        saved.swap_with_thread();
        Self(saved)
    }
}

impl Drop for JitCallbackGuard {
    fn drop(&mut self) {
        self.0.swap_with_thread();
    }
}

fn jit_handle_to_ast_arg(raw: u64) -> crate::parsing::ast::Value {
    use crate::parsing::ast::{NativeFn, Value};
    if jit_callback(raw).is_some() {
        let owner = std::thread::current().id();
        let state = JitCallbackState::capture();
        let function_name = get_string_val(raw).and_then(|name| std::ffi::CString::new(name).ok());
        return Value::Function(NativeFn(std::sync::Arc::new(move |_env, args| {
            // JIT handles and closure lookup tables are thread-local. Workers
            // need the originating handle domain, and must restore their own
            // state after converting the result back to an owned AST value.
            let _worker_state =
                (std::thread::current().id() != owner).then(|| JitCallbackGuard::enter(&state));
            let handles: Vec<_> = args
                .iter()
                .map(|arg| store_value(ast_value_to_runtime_value(arg)))
                .collect();
            let callee = function_name
                .as_ref()
                .map_or(raw, |name| name.as_ptr() as u64);
            let result = jit_call_closure(callee, handles.as_ptr(), handles.len());
            if let Some(error) = CURRENT_EXCEPTION.with(|v| v.borrow_mut().take()) {
                return Err(value_to_simple_string(&error));
            }
            Ok(runtime_value_to_ast_value(&unpack_jit_arg(result)))
        })));
    }
    match unpack_jit_arg(raw) {
        RuntimeValue::Int(i) | RuntimeValue::I64(i) => Value::I64(i),
        RuntimeValue::U64(u) => Value::U64(u),
        other => runtime_value_to_ast_value(&other),
    }
}

fn jit_as_i64(val: &RuntimeValue) -> Option<i64> {
    match val {
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => Some(*n),
        RuntimeValue::I32(n) => Some(*n as i64),
        RuntimeValue::I16(n) => Some(*n as i64),
        RuntimeValue::I8(n) => Some(*n as i64),
        RuntimeValue::U32(n) => Some(*n as i64),
        RuntimeValue::U16(n) => Some(*n as i64),
        RuntimeValue::U8(n) => Some(*n as i64),
        RuntimeValue::Float(n) | RuntimeValue::F64(n) if n.fract() == 0.0 => Some(*n as i64),
        RuntimeValue::F32(n) if (*n as f64).fract() == 0.0 => Some(*n as i64),
        _ => None,
    }
}

// ============================================================================
// C-callable runtime functions for JIT
// ============================================================================

/// Create a RuntimeValue handle from an i64
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_i64(value: i64) -> u64 {
    store_value(RuntimeValue::Int(value))
}

/// Box a word that the compiler knows only as "integer". Such a word can also
/// be a handle that went through an untyped call or enum payload.
#[unsafe(no_mangle)]
pub extern "C" fn jit_box_word(value: i64) -> u64 {
    let word = value as u64;
    if adesh_runtime::is_handle_tagged(word) && get_value(word).is_some() {
        word
    } else {
        store_value(RuntimeValue::Int(value))
    }
}

/// The value of a word that the compiler knows only as "handle". An integer
/// that went through an untyped call is its own word; null has a handle.
fn stored_word(word: u64) -> RuntimeValue {
    if with_value_ref(word, is_class_instance) == Some(true) {
        element_word(word)
    } else if let Some(value) = get_value(word) {
        value
    } else if let Some(text) = get_string_val(word) {
        RuntimeValue::String(text)
    } else if adesh_runtime::is_handle_tagged(word) {
        RuntimeValue::Null
    } else {
        RuntimeValue::Int(word as i64)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_fixed_i64(value: i64) -> u64 {
    store_value(RuntimeValue::I64(value))
}

/// Create a RuntimeValue handle from an i8
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_i8(value: i64) -> u64 {
    store_value(RuntimeValue::I8(value as i8))
}

/// Create a RuntimeValue handle from an i16
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_i16(value: i64) -> u64 {
    store_value(RuntimeValue::I16(value as i16))
}

/// Create a RuntimeValue handle from an i32
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_i32(value: i64) -> u64 {
    store_value(RuntimeValue::I32(value as i32))
}

/// Create a RuntimeValue handle from a u8
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_u8(value: i64) -> u64 {
    store_value(RuntimeValue::U8(value as u8))
}

/// Create a RuntimeValue handle from a u16
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_u16(value: i64) -> u64 {
    store_value(RuntimeValue::U16(value as u16))
}

/// Create a RuntimeValue handle from a u32
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_u32(value: i64) -> u64 {
    store_value(RuntimeValue::U32(value as u32))
}

/// Create a RuntimeValue handle from u64 bits (passed via i64 ABI)
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_u64(value: i64) -> u64 {
    store_value(RuntimeValue::U64(value as u64))
}

/// Create a RuntimeValue handle from the low word of a u128.
/// A value that is already a handle keeps both words.
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_u128(value: i64) -> u64 {
    let word = value as u64;
    if adesh_runtime::is_handle_tagged(word) && get_value(word).is_some() {
        return word;
    }
    store_value(RuntimeValue::U128(word as u128))
}

/// Create a RuntimeValue handle from the low word of an i128.
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_i128(value: i64) -> u64 {
    let word = value as u64;
    if adesh_runtime::is_handle_tagged(word) && get_value(word).is_some() {
        return word;
    }
    store_value(RuntimeValue::I128(value as i128))
}

/// Box a `u128` from its low and high words.
#[unsafe(no_mangle)]
pub extern "C" fn jit_make_u128(lo: u64, hi: u64) -> u64 {
    store_value(RuntimeValue::U128(((hi as u128) << 64) | lo as u128))
}

/// Box an `i128` from its low and high words.
#[unsafe(no_mangle)]
pub extern "C" fn jit_make_i128(lo: u64, hi: u64) -> u64 {
    let bits = ((hi as u128) << 64) | lo as u128;
    store_value(RuntimeValue::I128(bits as i128))
}

/// Create a RuntimeValue handle from an f32
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_f32(value: f64) -> u64 {
    store_value(RuntimeValue::F32(value as f32))
}

/// Create a RuntimeValue handle from an f64
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_f64(value: f64) -> u64 {
    store_value(RuntimeValue::Float(value))
}

/// Create a RuntimeValue handle from a bool (i64)
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_bool(value: i64) -> u64 {
    store_value(RuntimeValue::Bool(value != 0))
}

/// Create a RuntimeValue handle representing null
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_null() -> u64 {
    store_value(RuntimeValue::Null)
}

thread_local! {
    static INTERNED_STRINGS: RefCell<Vec<std::ffi::CString>> = RefCell::new(Vec::new());
}

fn intern_cstr(s: &str) -> *const c_char {
    let cstring = std::ffi::CString::new(s).unwrap_or_else(|_| std::ffi::CString::new("").unwrap());
    let ptr = cstring.as_ptr();
    INTERNED_STRINGS.with(|strings| {
        strings.borrow_mut().push(cstring);
    });
    ptr
}

/// Return type name for a runtime value handle or pointer
#[unsafe(no_mangle)]
pub extern "C" fn jit_typeof(handle_or_ptr: u64) -> *const c_char {
    if handle_or_ptr == 0 {
        return intern_cstr("null");
    }
    if handle_or_ptr >= HANDLE_TAG {
        if let Some(val) = get_value(handle_or_ptr) {
            let ty_val = crate::backends::common::builtins::conversion::runtime_type(&[val]);
            if let RuntimeValue::String(s) = ty_val {
                return intern_cstr(&s);
            }
        } else {
            // Not a valid handle — treat as raw i64 integer (e.g. from
            // `jit_get_index` fast path for typed array elements with negative
            // values, which appear as huge u64 but are actually negative i64).
            let ty_val =
                crate::backends::common::builtins::conversion::runtime_type(&[RuntimeValue::Int(
                    handle_or_ptr as i64,
                )]);
            if let RuntimeValue::String(s) = ty_val {
                return intern_cstr(&s);
            }
        }
    } else {
        let ty_val =
            crate::backends::common::builtins::conversion::runtime_type(&[RuntimeValue::Int(
                handle_or_ptr as i64,
            )]);
        if let RuntimeValue::String(s) = ty_val {
            return intern_cstr(&s);
        }
    }
    intern_cstr("object")
}

/// Compute deep sizeof for a RuntimeValue
fn runtime_bridge_sizeof_value(value: &RuntimeValue) -> usize {
    let res = crate::backends::common::builtins::conversion::runtime_sizeof(&[value.clone()]);
    if let RuntimeValue::Int(n) = res {
        n as usize
    } else {
        8
    }
}

/// Return compact integer type name (`u8`/`u16`/`u32`/`u64`/`i8`/`i16`/`i32`/`i64`) for `int`.
#[unsafe(no_mangle)]
pub extern "C" fn jit_int_typeof(val: i64) -> *const c_char {
    // Untyped parameters share the integer ABI with tagged values and string pointers.
    if let Some(value) = get_value(val as u64) {
        let ty = crate::backends::common::builtins::conversion::runtime_type(&[value]);
        if let RuntimeValue::String(s) = ty {
            return intern_cstr(&s);
        }
    }
    if get_string_val(val as u64).is_some() {
        return intern_cstr("string");
    }
    let ty_val =
        crate::backends::common::builtins::conversion::runtime_type(&[RuntimeValue::Int(val)]);
    if let RuntimeValue::String(s) = ty_val {
        return intern_cstr(&s);
    }
    intern_cstr("i64")
}

/// Return compact byte size (`1`/`2`/`4`/`8`) for `int` based on value range.
#[unsafe(no_mangle)]
pub extern "C" fn jit_int_sizeof(val: i64) -> i64 {
    if let Some(value) = get_value(val as u64) {
        return crate::backends::common::builtins::conversion::sizeof_value(&value) as i64;
    }
    crate::backends::common::builtins::conversion::sizeof_value(&RuntimeValue::Int(val)) as i64
}

/// Unbox a RuntimeValue handle (or convert an integer/float) to f64.
#[unsafe(no_mangle)]
pub extern "C" fn jit_unbox_f64(handle_or_int: i64) -> f64 {
    let raw = handle_or_int as u64;
    if adesh_runtime::is_handle_tagged(raw) {
        if let Some(val) = get_value(raw) {
            return val.as_float().unwrap_or(0.0);
        }
        return 0.0;
    }
    handle_or_int as f64
}

/// Compute deep sizeof for a RuntimeValue handle (objects, arrays, etc.)
#[unsafe(no_mangle)]
pub extern "C" fn jit_sizeof_handle(handle: u64) -> i64 {
    if let Some(val) = get_value(handle) {
        runtime_bridge_sizeof_value(&val) as i64
    } else if let Some(s) = adesh_runtime::try_cstr_abi_string(handle) {
        // Raw string pointer (e.g. from a ConstString literal) — return the
        // actual string length so sizeof("hello") returns 5, not 8.
        s.len() as i64
    } else {
        // Non-handle raw value (e.g. from `jit_get_index` fast path for typed
        // array elements). Compute size based on value range so
        // `sizeof(arr[i])` reports 1/2/4/8 instead of always 8.
        crate::backends::common::builtins::conversion::sizeof_value(&RuntimeValue::Int(
            handle as i64,
        )) as i64
    }
}

/// Returns seconds elapsed since program start (high-resolution timer)
#[unsafe(no_mangle)]
pub extern "C" fn jit_clock() -> f64 {
    use once_cell::sync::Lazy;
    use std::time::Instant;
    static START: Lazy<Instant> = Lazy::new(Instant::now);
    START.elapsed().as_secs_f64()
}

/// Returns current time in milliseconds since Unix epoch
#[unsafe(no_mangle)]
pub extern "C" fn jit_date_now() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Create a RuntimeValue handle from a Unicode scalar code point
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_char(value: i64) -> u64 {
    if let Some(held) = get_value(value as u64) {
        return store_value(crate::backends::common::builtins::conversion::runtime_char(
            &[held],
        ));
    }
    let ch = char::from_u32(value as u32).unwrap_or('\0');
    store_value(RuntimeValue::Char(ch))
}

/// Create a RuntimeValue handle from a string pointer
#[unsafe(no_mangle)]
pub extern "C" fn jit_wrap_str(ptr: i64) -> u64 {
    if ptr == 0 {
        return store_value(RuntimeValue::String(String::new()));
    }
    let u_ptr = ptr as u64;
    // A pointer to memory of the program is no text, and is shown as a number.
    if crate::backends::unsafe_heap::is_allocation(u_ptr) {
        return store_value(RuntimeValue::U64(u_ptr));
    }
    if u_ptr >= HANDLE_TAG {
        return u_ptr;
    }
    unsafe {
        let c_ptr = ptr as *const c_char;
        if let Ok(s) = std::ffi::CStr::from_ptr(c_ptr).to_str() {
            store_value(RuntimeValue::String(s.to_string()))
        } else {
            store_value(RuntimeValue::String(String::new()))
        }
    }
}

/// Low 64 bits of a BigInt, for an explicit cast that wraps.
pub extern "C" fn jit_bigint_low_word(handle: u64) -> u64 {
    let number = runtime_value_to_bigint(get_value(handle).unwrap_or(RuntimeValue::Null));
    use num_traits::ToPrimitive;
    number.to_i128().map(|n| n as u64).unwrap_or_else(|| {
        number.to_u128().map(|n| n as u64).unwrap_or_else(|| {
            let bytes = number.to_signed_bytes_le();
            let mut low = 0u64;
            for (i, byte) in bytes.iter().take(8).enumerate() {
                low |= u64::from(*byte) << (8 * i);
            }
            low
        })
    })
}

/// The word of a BigInt for a place declared as a number of `kind`.
pub extern "C" fn jit_bigint_word(handle: u64, kind: u64) -> u64 {
    let number = runtime_value_to_bigint(get_value(handle).unwrap_or(RuntimeValue::Null));
    crate::backends::aot::runtime_bridge::bigint_word(&number, kind).unwrap_or_else(|message| {
        set_bridge_error(message);
        0
    })
}

/// An argument of a method that is found at run time: a BigInt in the range of
/// `i64` as the word that every parameter takes for an integer.
fn bigint_argument(word: u64) -> u64 {
    use num_traits::ToPrimitive;
    if !adesh_runtime::is_handle_tagged(word) {
        return word;
    }
    match get_value(word) {
        Some(RuntimeValue::BigInt(number)) => number.to_i64().map_or(word, |n| n as u64),
        _ => word,
    }
}

/// Whether a BigInt has no word of `kind`.
pub extern "C" fn jit_bigint_misfits(handle: u64, kind: u64) -> u64 {
    let number = runtime_value_to_bigint(get_value(handle).unwrap_or(RuntimeValue::Null));
    crate::backends::aot::runtime_bridge::bigint_word(&number, kind)
        .is_err()
        .into()
}

fn runtime_value_to_bigint(val: RuntimeValue) -> num_bigint::BigInt {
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
        _ => BigInt::from(0i64),
    }
}

/// Construct an arbitrary-precision `RuntimeValue::BigInt` handle from a
/// NUL-terminated decimal string pointer (or existing string handle).
#[unsafe(no_mangle)]
pub extern "C" fn jit_bigint_from_str(ptr: i64) -> u64 {
    let s = if ptr == 0 {
        None
    } else {
        let u_ptr = ptr as u64;
        if u_ptr >= HANDLE_TAG {
            get_string_val(u_ptr)
        } else {
            unsafe {
                std::ffi::CStr::from_ptr(ptr as *const c_char)
                    .to_str()
                    .ok()
                    .map(|s| s.to_string())
            }
        }
    };
    let bi = s
        .and_then(|text| text.trim().parse::<num_bigint::BigInt>().ok())
        .unwrap_or_else(|| num_bigint::BigInt::from(0i64));
    store_value(RuntimeValue::BigInt(bi))
}

fn wide_operand(raw: u64) -> Option<(u128, bool)> {
    match unpack_jit_arg(raw) {
        RuntimeValue::U128(n) => Some((n, false)),
        RuntimeValue::I128(n) => Some((n as u128, true)),
        RuntimeValue::U64(n) => Some((u128::from(n), false)),
        RuntimeValue::U32(n) => Some((u128::from(n), false)),
        RuntimeValue::U16(n) => Some((u128::from(n), false)),
        RuntimeValue::U8(n) => Some((u128::from(n), false)),
        RuntimeValue::Int(n) | RuntimeValue::I64(n) if n >= 0 => Some((n as u128, false)),
        RuntimeValue::Int(n) | RuntimeValue::I64(n) => Some((n as u128, true)),
        RuntimeValue::I32(n) => Some((n as u128, true)),
        RuntimeValue::I16(n) => Some((n as u128, true)),
        RuntimeValue::I8(n) => Some((n as u128, true)),
        _ => None,
    }
}

fn wide_is_signed(lhs: u64, rhs: u64) -> bool {
    let unsigned = |raw: u64| matches!(unpack_jit_arg(raw), RuntimeValue::U128(_));
    if unsigned(lhs) || unsigned(rhs) {
        return false;
    }
    matches!(
        unpack_jit_arg(lhs),
        RuntimeValue::I128(_)
            | RuntimeValue::I64(_)
            | RuntimeValue::Int(_)
            | RuntimeValue::I32(_)
            | RuntimeValue::I16(_)
            | RuntimeValue::I8(_)
    ) || matches!(
        unpack_jit_arg(rhs),
        RuntimeValue::I128(_)
            | RuntimeValue::I64(_)
            | RuntimeValue::Int(_)
            | RuntimeValue::I32(_)
            | RuntimeValue::I16(_)
            | RuntimeValue::I8(_)
    )
}

fn jit_wide_arith(lhs: u64, rhs: u64, op: u64, signed: bool) -> u64 {
    let Some((left, left_signed)) = wide_operand(lhs) else {
        set_pending_exception("integer overflow".to_string());
        return 0;
    };
    let Some((right, right_signed)) = wide_operand(rhs) else {
        set_pending_exception("integer overflow".to_string());
        return 0;
    };
    let signed = signed || left_signed || right_signed;
    if signed {
        let left = left as i128;
        let right = right as i128;
        let result = match op {
            0 => left.checked_add(right),
            1 => left.checked_sub(right),
            _ => left.checked_mul(right),
        };
        match result {
            Some(n) => store_value(RuntimeValue::I128(n)),
            None => {
                set_pending_exception("integer overflow".to_string());
                0
            }
        }
    } else {
        let result = match op {
            0 => left.checked_add(right),
            1 => left.checked_sub(right),
            _ => left.checked_mul(right),
        };
        match result {
            Some(n) => store_value(RuntimeValue::U128(n)),
            None => {
                set_pending_exception("integer overflow".to_string());
                0
            }
        }
    }
}

/// Add two `u128` or `i128` values. Overflow raises `integer overflow`.
#[unsafe(no_mangle)]
pub extern "C" fn jit_wide_add(lhs: u64, rhs: u64) -> u64 {
    jit_wide_arith(lhs, rhs, 0, wide_is_signed(lhs, rhs))
}

/// Subtract two `u128` or `i128` values. Overflow raises `integer overflow`.
#[unsafe(no_mangle)]
pub extern "C" fn jit_wide_sub(lhs: u64, rhs: u64) -> u64 {
    jit_wide_arith(lhs, rhs, 1, wide_is_signed(lhs, rhs))
}

/// Multiply two `u128` or `i128` values. Overflow raises `integer overflow`.
#[unsafe(no_mangle)]
pub extern "C" fn jit_wide_mul(lhs: u64, rhs: u64) -> u64 {
    jit_wide_arith(lhs, rhs, 2, wide_is_signed(lhs, rhs))
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_bigint_add(lhs: u64, rhs: u64) -> u64 {
    let a = runtime_value_to_bigint(unpack_jit_arg(lhs));
    let b = runtime_value_to_bigint(unpack_jit_arg(rhs));
    store_value(RuntimeValue::BigInt(a + b))
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_bigint_sub(lhs: u64, rhs: u64) -> u64 {
    let a = runtime_value_to_bigint(unpack_jit_arg(lhs));
    let b = runtime_value_to_bigint(unpack_jit_arg(rhs));
    store_value(RuntimeValue::BigInt(a - b))
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_bigint_mul(lhs: u64, rhs: u64) -> u64 {
    let a = runtime_value_to_bigint(unpack_jit_arg(lhs));
    let b = runtime_value_to_bigint(unpack_jit_arg(rhs));
    store_value(RuntimeValue::BigInt(a * b))
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_bigint_div(lhs: u64, rhs: u64) -> u64 {
    use num_traits::Zero;
    let a = runtime_value_to_bigint(unpack_jit_arg(lhs));
    let b = runtime_value_to_bigint(unpack_jit_arg(rhs));
    if b.is_zero() {
        eprintln!("Runtime error: BigInt division by zero");
        std::process::exit(1);
    }
    store_value(RuntimeValue::BigInt(a / b))
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_bigint_mod(lhs: u64, rhs: u64) -> u64 {
    use num_traits::Zero;
    let a = runtime_value_to_bigint(unpack_jit_arg(lhs));
    let b = runtime_value_to_bigint(unpack_jit_arg(rhs));
    if b.is_zero() {
        eprintln!("Runtime error: BigInt modulo by zero");
        std::process::exit(1);
    }
    store_value(RuntimeValue::BigInt(a % b))
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_bigint_neg(val: u64) -> u64 {
    let a = runtime_value_to_bigint(unpack_jit_arg(val));
    store_value(RuntimeValue::BigInt(-a))
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_bigint_cmp(lhs: u64, rhs: u64) -> i64 {
    let a = runtime_value_to_bigint(unpack_jit_arg(lhs));
    let b = runtime_value_to_bigint(unpack_jit_arg(rhs));
    match a.cmp(&b) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

/// Convert a string handle/pointer to a RuntimeValue::Char (first character)
#[unsafe(no_mangle)]
pub extern "C" fn jit_char_from_str(handle_or_ptr: i64) -> u64 {
    let ch = get_string_val(handle_or_ptr as u64)
        .and_then(|s| s.chars().next())
        .unwrap_or('\0');
    store_value(RuntimeValue::Char(ch))
}

/// Create an empty array and return its handle
#[unsafe(no_mangle)]
pub extern "C" fn jit_make_array() -> u64 {
    store_value(RuntimeValue::DynArray {
        data: Vec::new(),
        element_type: "number".to_string(),
        concrete_type: String::new(),
        tracked_capacity: None,
    })
}

/// Forget the element type of the array that holds a shared variable, which can
/// take any value later.
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_to_cell(cell: u64) -> u64 {
    RUNTIME_VALUES.with(|values| {
        if let Some(value) = values.borrow_mut().get_mut(cell)
            && let RuntimeValue::DynArray { data, .. } = value
        {
            *value = RuntimeValue::Array(std::mem::take(data));
        }
    });
    cell
}

/// Create an array with a specific capacity
#[unsafe(no_mangle)]
pub extern "C" fn jit_make_array_capacity(capacity: u64) -> u64 {
    let arr = Vec::with_capacity(capacity as usize);
    store_value(RuntimeValue::DynArray {
        data: arr,
        element_type: "number".to_string(),
        concrete_type: String::new(),
        tracked_capacity: Some(capacity as usize),
    })
}

/// Create an array with spread support: args are pairs of (value, is_spread)
/// Supports up to 5 pairs (10 arguments). Unused pairs have an is_spread flag
/// greater than 1, keeping a literal zero with a false flag distinguishable.
#[unsafe(no_mangle)]
pub extern "C" fn jit_make_array_spread(
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
    a6: u64,
    a7: u64,
    a8: u64,
    a9: u64,
) -> u64 {
    let raw_args = [a0, a1, a2, a3, a4, a5, a6, a7, a8, a9];
    let mut result = Vec::new();

    let mut i = 0;
    while i + 1 < raw_args.len() {
        // The compiler pads unused slots with a reserved flag value.
        if raw_args[i + 1] > 1 {
            i += 2;
            continue;
        }
        let value = element_word(raw_args[i]);
        let is_spread = raw_args[i + 1] != 0;

        if is_spread {
            match &value {
                RuntimeValue::Array(arr) => result.extend(arr.iter().cloned()),
                RuntimeValue::DynArray { data, .. } => result.extend(data.iter().cloned()),
                RuntimeValue::RawArray(_, arr) => result.extend(arr.iter().cloned()),
                RuntimeValue::Tuple(tup) => result.extend(tup.iter().cloned()),
                _ => result.push(value),
            }
        } else {
            result.push(value);
        }
        i += 2;
    }

    let (element_type, concrete_type) =
        crate::backends::common::builtins::arrays::infer_array_type(&result);
    store_value(RuntimeValue::DynArray {
        data: result,
        element_type,
        concrete_type,
        tracked_capacity: None,
    })
}

fn push_elem_to_array(arr_handle: u64, elem: RuntimeValue) -> u64 {
    let pushed = RUNTIME_VALUES.with(|values| {
        let mut map = values.borrow_mut();
        if let Some(val) = map.get_mut(arr_handle) {
            match val {
                RuntimeValue::Array(arr) => {
                    arr.push(elem);
                    let (elem_ty, concrete_ty) =
                        crate::backends::common::builtins::arrays::infer_array_type(arr);
                    *val = RuntimeValue::DynArray {
                        data: std::mem::take(arr),
                        element_type: elem_ty,
                        concrete_type: concrete_ty,
                        tracked_capacity: None,
                    };
                }
                RuntimeValue::DynArray {
                    data,
                    element_type,
                    concrete_type,
                    ..
                } => {
                    data.push(elem);
                    let (e, c) = crate::backends::common::builtins::arrays::infer_array_type(data);
                    *element_type = e;
                    *concrete_type = c;
                }
                _ => return None,
            }
            Some(arr_handle)
        } else {
            None
        }
    });
    pushed.unwrap_or_else(|| {
        set_pending_exception("Unknown method: 'push'".to_string());
        0
    })
}

/// Push an integer value to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_int(arr_handle: u64, value: i64) -> u64 {
    let raw = value as u64;
    let elem = if raw >= HANDLE_TAG {
        get_value(raw).unwrap_or(RuntimeValue::Int(value))
    } else {
        RuntimeValue::Int(value)
    };
    push_elem_to_array(arr_handle, elem)
}

/// Push an i8 value to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_i8(arr_handle: u64, value: i64) -> u64 {
    push_elem_to_array(arr_handle, RuntimeValue::I8(value as i8))
}

/// Push an i16 value to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_i16(arr_handle: u64, value: i64) -> u64 {
    push_elem_to_array(arr_handle, RuntimeValue::I16(value as i16))
}

/// Push an i32 value to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_i32(arr_handle: u64, value: i64) -> u64 {
    push_elem_to_array(arr_handle, RuntimeValue::I32(value as i32))
}

/// Push an i64 value to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_i64(arr_handle: u64, value: i64) -> u64 {
    push_elem_to_array(arr_handle, RuntimeValue::I64(value))
}

/// Push a u8 value to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_u8(arr_handle: u64, value: i64) -> u64 {
    push_elem_to_array(arr_handle, RuntimeValue::U8(value as u8))
}

/// Push a u16 value to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_u16(arr_handle: u64, value: i64) -> u64 {
    push_elem_to_array(arr_handle, RuntimeValue::U16(value as u16))
}

/// Push a u32 value to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_u32(arr_handle: u64, value: i64) -> u64 {
    push_elem_to_array(arr_handle, RuntimeValue::U32(value as u32))
}

/// Push a u64 value to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_u64(arr_handle: u64, value: i64) -> u64 {
    push_elem_to_array(arr_handle, RuntimeValue::U64(value as u64))
}

/// Push a float value to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_float(arr_handle: u64, value: f64) -> u64 {
    push_elem_to_array(arr_handle, RuntimeValue::Float(value))
}

/// Push an f32 value to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_f32(arr_handle: u64, value: f64) -> u64 {
    push_elem_to_array(arr_handle, RuntimeValue::F32(value as f32))
}

/// Push a string value to an array (takes a C string pointer or handle)
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jit_array_push_str(arr_handle: u64, value: *const c_char) -> u64 {
    let s = get_string_val(value as usize as u64).unwrap_or_default();
    push_elem_to_array(arr_handle, RuntimeValue::String(s))
}

/// Push a boolean value to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_bool(arr_handle: u64, value: i64) -> u64 {
    push_elem_to_array(arr_handle, RuntimeValue::Bool(value != 0))
}

/// Push a char value to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_char(arr_handle: u64, value: i64) -> u64 {
    let ch = char::from_u32(value as u32).unwrap_or('\0');
    push_elem_to_array(arr_handle, RuntimeValue::Char(ch))
}

/// Push null to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_null(arr_handle: u64) -> u64 {
    push_elem_to_array(arr_handle, RuntimeValue::Null)
}

/// Push a nested value (another handle) to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_array_push_handle(arr_handle: u64, value_handle: u64) -> u64 {
    let nested_value = stored_word(value_handle);
    push_elem_to_array(arr_handle, nested_value)
}

/// Convert an array handle to a set handle (deduplicated, preserves insertion order)
#[unsafe(no_mangle)]
pub extern "C" fn jit_make_set_from_array(arr_handle: u64) -> u64 {
    fn unique(values: Vec<RuntimeValue>) -> Vec<RuntimeValue> {
        let mut result = Vec::new();
        for value in values {
            if !result.iter().any(|existing| existing == &value) {
                result.push(value);
            }
        }
        result
    }

    match get_value(arr_handle) {
        Some(RuntimeValue::Array(values))
        | Some(RuntimeValue::RawArray(_, values))
        | Some(RuntimeValue::Tuple(values))
        | Some(RuntimeValue::Set(values)) => store_value(RuntimeValue::Set(unique(values))),
        Some(RuntimeValue::DynArray { data, .. }) => store_value(RuntimeValue::Set(unique(data))),
        Some(other) => store_value(RuntimeValue::Set(vec![other])),
        None => 0,
    }
}

/// Create an empty object and return its handle
#[unsafe(no_mangle)]
pub extern "C" fn jit_make_object() -> u64 {
    store_value(RuntimeValue::Object(
        crate::utils::collections::ObjectMap::default(),
    ))
}

/// Create a shallow object merge, with properties from the spread source
/// overriding properties already present in the target.
#[unsafe(no_mangle)]
pub extern "C" fn jit_object_spread(target_handle: u64, source_handle: u64) -> u64 {
    let mut target = match get_value(target_handle) {
        Some(RuntimeValue::Object(object)) => object,
        _ => crate::utils::collections::ObjectMap::default(),
    };

    if let Some(RuntimeValue::Object(source)) = get_value(source_handle) {
        target.extend(source);
    }

    store_value(RuntimeValue::Object(target))
}

/// Create an empty tuple and return its handle
#[unsafe(no_mangle)]
pub extern "C" fn jit_make_tuple() -> u64 {
    store_value(RuntimeValue::Tuple(Vec::new()))
}

/// Push a value to a tuple (similar to array push functions)
#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_int(tuple_handle: u64, value: i64) -> u64 {
    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::Int(value));
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_u8(tuple_handle: u64, value: i64) -> u64 {
    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::U8(value as u8));
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_u16(tuple_handle: u64, value: i64) -> u64 {
    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::U16(value as u16));
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_u32(tuple_handle: u64, value: i64) -> u64 {
    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::U32(value as u32));
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_u64(tuple_handle: u64, value: i64) -> u64 {
    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::U64(value as u64));
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_i8(tuple_handle: u64, value: i64) -> u64 {
    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::I8(value as i8));
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_i16(tuple_handle: u64, value: i64) -> u64 {
    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::I16(value as i16));
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_i32(tuple_handle: u64, value: i64) -> u64 {
    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::I32(value as i32));
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_i64(tuple_handle: u64, value: i64) -> u64 {
    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::I64(value));
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_f32(tuple_handle: u64, value: f32) -> u64 {
    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::F32(value));
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_float(tuple_handle: u64, value: f64) -> u64 {
    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::Float(value));
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn jit_tuple_push_str(tuple_handle: u64, value: *const c_char) -> u64 {
    let s = get_string_val(value as usize as u64).unwrap_or_default();

    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::String(s));
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_bool(tuple_handle: u64, value: i64) -> u64 {
    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::Bool(value != 0));
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_null(tuple_handle: u64) -> u64 {
    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(RuntimeValue::Null);
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_tuple_push_handle(tuple_handle: u64, value_handle: u64) -> u64 {
    let nested_value = stored_word(value_handle);

    if let Some(RuntimeValue::Tuple(mut tup)) = remove_value(tuple_handle) {
        tup.push(nested_value);
        store_value(RuntimeValue::Tuple(tup))
    } else {
        0
    }
}

/// Set a field on an object (string value)
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jit_object_set_str(
    obj_handle: u64,
    field: *const c_char,
    value: *const c_char,
) -> u64 {
    let field_name = get_string_val(field as usize as u64).unwrap_or_default();
    let field_value = get_string_val(value as usize as u64).unwrap_or_default();

    set_nonnumeric_field(obj_handle, field_name, RuntimeValue::String(field_value))
}

/// Set a field on an object (int value)
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jit_object_set_int(
    obj_handle: u64,
    field: *const c_char,
    value: i64,
) -> u64 {
    let field_name = get_string_val(field as usize as u64).unwrap_or_default();

    let Some(value) = shared_field_value(obj_handle, &field_name, RuntimeValue::Int(value)) else {
        return obj_handle;
    };
    if crate::execution::arc_bridge::arc_set_object_field(obj_handle, &field_name, &value) {
        return obj_handle;
    }

    let ok = with_value_mut(obj_handle, |slot| {
        if let RuntimeValue::Object(obj) = slot {
            if let Some(value) = field_value(obj, &field_name, value) {
                obj.insert(field_name, value);
            }
            true
        } else {
            false
        }
    })
    .unwrap_or(false);
    if ok { obj_handle } else { 0 }
}

/// Set a field on an object (float value)
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jit_object_set_float(
    obj_handle: u64,
    field: *const c_char,
    value: f64,
) -> u64 {
    let field_name = get_string_val(field as usize as u64).unwrap_or_default();

    let Some(value) = shared_field_value(obj_handle, &field_name, RuntimeValue::Float(value))
    else {
        return obj_handle;
    };
    if crate::execution::arc_bridge::arc_set_object_field(obj_handle, &field_name, &value) {
        return obj_handle;
    }

    let ok = with_value_mut(obj_handle, |slot| {
        if let RuntimeValue::Object(obj) = slot {
            if let Some(value) = narrow_value(obj, &field_name, value) {
                obj.insert(field_name, value);
            }
            true
        } else {
            false
        }
    })
    .unwrap_or(false);
    if ok { obj_handle } else { 0 }
}

/// Set a field on an object (bool value)
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jit_object_set_bool(
    obj_handle: u64,
    field: *const c_char,
    value: i64,
) -> u64 {
    let field_name = get_string_val(field as usize as u64).unwrap_or_default();

    set_nonnumeric_field(obj_handle, field_name, RuntimeValue::Bool(value != 0))
}

fn set_nonnumeric_field(handle: u64, name: String, value: RuntimeValue) -> u64 {
    let Some(value) = shared_field_value(handle, &name, value) else {
        return handle;
    };
    if crate::execution::arc_bridge::arc_set_object_field(handle, &name, &value) {
        return handle;
    }
    with_value_mut(handle, |slot| {
        let RuntimeValue::Object(fields) = slot else {
            return 0;
        };
        if let Some(value) = narrow_value(fields, &name, value) {
            fields.insert(name, value);
        }
        handle
    })
    .unwrap_or(0)
}

/// Set a field on an object (nested handle value)
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jit_object_set_handle(
    obj_handle: u64,
    field: *const c_char,
    value_handle: u64,
) -> u64 {
    let field_name = get_string_val(field as usize as u64).unwrap_or_default();

    let Some(nested_value) = shared_field_value(obj_handle, &field_name, stored_word(value_handle))
    else {
        return obj_handle;
    };

    if crate::execution::arc_bridge::arc_set_object_field(obj_handle, &field_name, &nested_value) {
        return obj_handle;
    }

    let ok = with_value_mut(obj_handle, |slot| {
        if let RuntimeValue::Object(obj) = slot {
            if let Some(value) = field_value(obj, &field_name, nested_value) {
                obj.insert(field_name.clone(), value);
                return Some(true);
            }
            Some(false)
        } else {
            None
        }
    })
    .flatten();
    if ok == Some(true) {
        note_jit_field(obj_handle, &field_name, value_handle);
        obj_handle
    } else if ok.is_some() {
        obj_handle
    } else {
        0
    }
}

/// Free a runtime value by its handle
#[unsafe(no_mangle)]
pub extern "C" fn jit_free_handle(handle: u64) {
    remove_value(handle);
}

// ============================================================================
// Pretty print functions
// ============================================================================

/// Pretty print a RuntimeValue with colors and formatting
/// mode: 0 = normal (no pretty), 1 = full (colors + types), 2 = compact (inline, no colors), 3 = simple (basic colors)
fn pretty_format(value: &RuntimeValue, mode: i64, depth: usize) -> String {
    use std::fmt::Write;

    // Color codes based on mode
    let (
        key_color,
        str_color,
        num_color,
        bool_color,
        null_color,
        bracket_color,
        type_hint_color,
        reset,
    ) = if mode == 3 {
        // Simple colors
        (
            "\x1b[36m", "\x1b[33m", "\x1b[32m", "\x1b[35m", "\x1b[90m", "\x1b[37m", "\x1b[96m",
            "\x1b[0m",
        )
    } else if mode == 2 {
        // Compact - no colors
        ("", "", "", "", "", "", "", "")
    } else {
        // Full colors (default for mode 1)
        (
            "\x1b[38;2;156;220;254m",
            "\x1b[38;2;206;145;120m",
            "\x1b[38;2;181;206;168m",
            "\x1b[38;2;86;156;214m",
            "\x1b[38;2;128;128;128m",
            "\x1b[38;2;212;212;212m",
            "\x1b[38;2;78;201;176m",
            "\x1b[0m",
        )
    };

    let show_types = mode == 1; // Full mode shows types
    let is_compact = mode == 2; // Compact mode is inline (no newlines/indentation)
    let indent_str = "  ";
    let max_depth = 10;

    if depth >= max_depth {
        return format!("{}<max depth>{}", null_color, reset);
    }

    match value {
        RuntimeValue::WeakInstance(_) => "<weak>".into(),
        RuntimeValue::Instance(instance) => pretty_format(&instance.read(), mode, depth + 1),
        RuntimeValue::Null => format!("{}null{}", null_color, reset),
        RuntimeValue::Bool(b) => {
            let mut s = format!("{}{}{}", bool_color, b, reset);
            if show_types {
                write!(s, " {}⟨bool⟩{}", type_hint_color, reset).unwrap();
            }
            s
        }
        RuntimeValue::Char(c) => {
            let mut s = format!("{}'{}'{}", str_color, c, reset);
            if show_types {
                write!(s, " {}⟨char⟩{}", type_hint_color, reset).unwrap();
            }
            s
        }
        RuntimeValue::Int(n) => {
            let mut s = format!("{}{}{}", num_color, n, reset);
            if show_types {
                write!(s, " {}⟨int⟩{}", type_hint_color, reset).unwrap();
            }
            s
        }
        RuntimeValue::Float(n) => {
            let mut s = format!("{}{}{}", num_color, n, reset);
            if show_types {
                write!(s, " {}⟨number⟩{}", type_hint_color, reset).unwrap();
            }
            s
        }
        RuntimeValue::String(st) => {
            let mut s = format!("{}\"{}\"{}", str_color, st, reset);
            if show_types {
                write!(s, " {}⟨string⟩{}", type_hint_color, reset).unwrap();
            }
            s
        }
        RuntimeValue::Array(arr) | RuntimeValue::RawArray(_, arr) => format_array(
            arr,
            mode,
            depth,
            is_compact,
            indent_str,
            bracket_color,
            reset,
            show_types,
            type_hint_color,
        ),
        RuntimeValue::Set(set_vals) => {
            if set_vals.is_empty() {
                let mut s = format!("{}{{}}{}", bracket_color, reset);
                if show_types {
                    write!(s, " {}⟨set⟩{}", type_hint_color, reset).unwrap();
                }
                s
            } else if is_compact {
                let items: Vec<String> = set_vals
                    .iter()
                    .map(|v| pretty_format(v, mode, depth + 1))
                    .collect();
                format!("{}{{{}}}{}", bracket_color, items.join(", "), reset)
            } else {
                let new_indent = indent_str.repeat(depth + 1);
                let close_indent = indent_str.repeat(depth);
                let items: Vec<String> = set_vals
                    .iter()
                    .map(|v| format!("{}{}", new_indent, pretty_format(v, mode, depth + 1)))
                    .collect();
                let mut s = format!(
                    "{}{{{}\n{}\n{}}}{}",
                    bracket_color,
                    reset,
                    items.join(",\n"),
                    close_indent,
                    reset
                );
                if show_types {
                    write!(s, " {}⟨set[{}]⟩{}", type_hint_color, set_vals.len(), reset).unwrap();
                }
                s
            }
        }
        RuntimeValue::DynArray { data, .. } => format_array(
            data,
            mode,
            depth,
            is_compact,
            indent_str,
            bracket_color,
            reset,
            show_types,
            type_hint_color,
        ),
        RuntimeValue::Tuple(tup) => {
            if tup.is_empty() {
                let mut s = format!("{}(){}", bracket_color, reset);
                if show_types {
                    write!(s, " {}⟨tuple⟩{}", type_hint_color, reset).unwrap();
                }
                return s;
            }
            if is_compact {
                // Inline format for compact mode
                let items: Vec<String> = tup
                    .iter()
                    .map(|v| pretty_format(v, mode, depth + 1))
                    .collect();
                format!("{}({}){}", bracket_color, items.join(", "), reset)
            } else {
                let new_indent = indent_str.repeat(depth + 1);
                let close_indent = indent_str.repeat(depth);
                let items: Vec<String> = tup
                    .iter()
                    .map(|v| format!("{}{}", new_indent, pretty_format(v, mode, depth + 1)))
                    .collect();
                let mut s = format!(
                    "{}({}\n{}\n{}){}",
                    bracket_color,
                    reset,
                    items.join(",\n"),
                    close_indent,
                    reset
                );
                if show_types {
                    write!(s, " {}⟨tuple[{}]⟩{}", type_hint_color, tup.len(), reset).unwrap();
                }
                s
            }
        }
        RuntimeValue::Object(obj) => format_object(
            obj,
            mode,
            depth,
            is_compact,
            indent_str,
            key_color,
            bracket_color,
            reset,
            show_types,
            type_hint_color,
        ),
        // Fixed-width types with type hints
        RuntimeValue::I8(n) => {
            format_fixed_int(n, "i8", num_color, reset, show_types, type_hint_color)
        }
        RuntimeValue::I16(n) => {
            format_fixed_int(n, "i16", num_color, reset, show_types, type_hint_color)
        }
        RuntimeValue::I32(n) => {
            format_fixed_int(n, "i32", num_color, reset, show_types, type_hint_color)
        }
        RuntimeValue::I64(n) => {
            format_fixed_int(n, "i64", num_color, reset, show_types, type_hint_color)
        }
        RuntimeValue::I128(n) => {
            format_fixed_int(n, "i128", num_color, reset, show_types, type_hint_color)
        }
        RuntimeValue::U8(n) => {
            format_fixed_int(n, "u8", num_color, reset, show_types, type_hint_color)
        }
        RuntimeValue::U16(n) => {
            format_fixed_int(n, "u16", num_color, reset, show_types, type_hint_color)
        }
        RuntimeValue::U32(n) => {
            format_fixed_int(n, "u32", num_color, reset, show_types, type_hint_color)
        }
        RuntimeValue::U64(n) => {
            format_fixed_int(n, "u64", num_color, reset, show_types, type_hint_color)
        }
        RuntimeValue::U128(n) => {
            format_fixed_int(n, "u128", num_color, reset, show_types, type_hint_color)
        }
        RuntimeValue::F32(n) => {
            format_fixed_int(n, "f32", num_color, reset, show_types, type_hint_color)
        }
        RuntimeValue::F64(n) => {
            format_fixed_int(n, "f64", num_color, reset, show_types, type_hint_color)
        }
        RuntimeValue::BigInt(bi) => {
            let mut s = format!("{}{}{}", num_color, bi, reset);
            if show_types {
                use std::fmt::Write;
                write!(s, " {}⟨bigint⟩{}", type_hint_color, reset).unwrap();
            }
            s
        }
        RuntimeValue::Promise(id) => format!("{}Promise({}){}", type_hint_color, id, reset),
        RuntimeValue::Function(_) => "<fn>".to_string(),
    }
}

fn format_fixed_int<T: std::fmt::Display>(
    value: &T,
    type_name: &str,
    num_color: &str,
    reset: &str,
    show_types: bool,
    type_hint_color: &str,
) -> String {
    use std::fmt::Write;
    let mut s = format!("{}{}{}", num_color, value, reset);
    if show_types {
        write!(s, " {}⟨{}⟩{}", type_hint_color, type_name, reset).unwrap();
    }
    s
}

fn format_array(
    arr: &[RuntimeValue],
    mode: i64,
    depth: usize,
    is_compact: bool,
    indent_str: &str,
    bracket_color: &str,
    reset: &str,
    show_types: bool,
    type_hint_color: &str,
) -> String {
    use std::fmt::Write;
    if arr.is_empty() {
        let mut s = format!("{}[]{}", bracket_color, reset);
        if show_types {
            write!(s, " {}⟨array⟩{}", type_hint_color, reset).unwrap();
        }
        return s;
    }

    if is_compact {
        // Inline format for compact mode
        let items: Vec<String> = arr
            .iter()
            .map(|v| pretty_format(v, mode, depth + 1))
            .collect();
        format!("{}[{}]{}", bracket_color, items.join(", "), reset)
    } else {
        let new_indent = indent_str.repeat(depth + 1);
        let close_indent = indent_str.repeat(depth);
        let items: Vec<String> = arr
            .iter()
            .map(|v| format!("{}{}", new_indent, pretty_format(v, mode, depth + 1)))
            .collect();
        let mut s = format!(
            "{}[{}\n{}\n{}]{}",
            bracket_color,
            reset,
            items.join(",\n"),
            close_indent,
            reset
        );
        if show_types {
            write!(s, " {}⟨array[{}]⟩{}", type_hint_color, arr.len(), reset).unwrap();
        }
        s
    }
}

fn format_object(
    obj: &crate::utils::collections::ObjectMap<RuntimeValue>,
    mode: i64,
    depth: usize,
    is_compact: bool,
    indent_str: &str,
    key_color: &str,
    bracket_color: &str,
    reset: &str,
    show_types: bool,
    type_hint_color: &str,
) -> String {
    use std::fmt::Write;
    if let Some(text) = crate::backends::common::builtins::instance_text(obj) {
        return text;
    }
    if obj.is_empty() {
        let mut s = format!("{}{{}}{}", bracket_color, reset);
        if show_types {
            write!(s, " {}⟨object⟩{}", type_hint_color, reset).unwrap();
        }
        return s;
    }

    let fields = adesh_runtime::fields::in_print_order(obj.iter());
    if is_compact {
        // Inline format for compact mode
        let items: Vec<String> = fields
            .iter()
            .map(|(k, v)| format!("{}: {}", k, pretty_format(v, mode, depth + 1)))
            .collect();
        format!("{}{{{}}}{}", bracket_color, items.join(", "), reset)
    } else {
        let new_indent = indent_str.repeat(depth + 1);
        let close_indent = indent_str.repeat(depth);
        let items: Vec<String> = fields
            .iter()
            .map(|(k, v)| {
                format!(
                    "{}{}{}{}: {}",
                    new_indent,
                    key_color,
                    k,
                    reset,
                    pretty_format(v, mode, depth + 1)
                )
            })
            .collect();
        let mut s = format!(
            "{}{{{}\n{}\n{}}}{}",
            bracket_color,
            reset,
            items.join(",\n"),
            close_indent,
            reset
        );
        if show_types {
            write!(s, " {}⟨object⟩{}", type_hint_color, reset).unwrap();
        }
        s
    }
}

fn infer_int_value_type(n: i64) -> crate::parsing::ast::Value {
    use crate::parsing::ast::Value;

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

/// Print a value by handle
/// mode: 0 = no formatting, 1 = full pretty print, 2 = compact, 3 = simple colors
#[unsafe(no_mangle)]
pub extern "C" fn jit_print_value(handle: u64, mode: i64) -> u64 {
    use crate::execution::runtime::pretty_print::{PrettyPrintOptions, pretty_print};
    use crate::parsing::ast::{ArrayElementType, DynamicArray, Value};
    use std::io::Write;
    use std::sync::Arc;

    // Helper to convert RuntimeValue to Value for pretty printing
    fn runtime_value_to_value(v: &RuntimeValue, expand: bool) -> Value {
        let runtime_value_to_value = |v: &RuntimeValue| runtime_value_to_value(v, expand);
        match v {
            RuntimeValue::WeakInstance(h) => Value::WeakInstance(*h),
            RuntimeValue::Instance(instance) => instance.convert(runtime_value_to_value),
            RuntimeValue::Int(n) => infer_int_value_type(*n),
            RuntimeValue::Float(n) => Value::F64(*n),
            RuntimeValue::Bool(b) => Value::Bool(*b),
            RuntimeValue::Char(c) => Value::Char(*c),
            RuntimeValue::String(s) => Value::Str(s.clone()),
            RuntimeValue::BigInt(bi) => Value::BigInt(bi.clone()),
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
            RuntimeValue::Array(arr) => {
                Value::Array(arr.iter().map(runtime_value_to_value).collect())
            }
            RuntimeValue::Set(set_vals) => {
                Value::Set(set_vals.iter().map(runtime_value_to_value).collect())
            }
            RuntimeValue::Tuple(tup) => {
                Value::Tuple(tup.iter().map(runtime_value_to_value).collect())
            }
            RuntimeValue::Object(obj) => {
                let text = crate::backends::common::builtins::instance_text(obj);
                if let Some(text) = text.filter(|_| !expand) {
                    return shown_instance(text);
                }
                let mut map: crate::utils::collections::ObjectMap<Value> =
                    crate::utils::collections::ObjectMap::default();
                for (k, v) in obj.iter() {
                    map.insert(k.clone(), runtime_value_to_value(v));
                }
                Value::Object(Arc::new(map))
            }
            RuntimeValue::Promise(id) => Value::Promise(*id),
            RuntimeValue::Function(_) => {
                crate::backends::common::builtins::function_value::shown_function()
            }
            RuntimeValue::RawArray(elem_ty, values) => Value::RawArray(
                elem_ty.clone(),
                values.iter().map(runtime_value_to_value).collect(),
            ),
            RuntimeValue::DynArray {
                data,
                element_type,
                concrete_type,
                tracked_capacity,
            } => {
                let converted: Vec<Value> = data.iter().map(runtime_value_to_value).collect();
                Value::DynArray(Box::new(DynamicArray {
                    data: converted,
                    element_type: ArrayElementType::from_type_name(element_type),
                    concrete_type: concrete_type.clone(),
                    tracked_capacity: tracked_capacity.unwrap_or(data.len()),
                }))
            }
            RuntimeValue::Null => Value::Null,
        }
    }

    let value = if let Some(value) = get_value(handle) {
        value
    } else if let Some(str_val) = get_string_val(handle) {
        RuntimeValue::String(str_val)
    } else {
        RuntimeValue::Int(handle as i64)
    };

    // Use pretty print if mode > 0
    let output = if mode > 0 {
        let pretty_opts = match mode {
            2 => PrettyPrintOptions::compact(),
            3 => PrettyPrintOptions::simple_color(),
            _ => PrettyPrintOptions::default(), // 1 = full
        };
        let ast_value = runtime_value_to_value(&value, true);
        pretty_print(&ast_value, &pretty_opts)
    } else {
        // mode 0 = standard runtime formatting to match interpreter output shape
        let ast_value = runtime_value_to_value(&value, false);
        crate::execution::runtime_core::format::fmt(&ast_value)
    };

    print!("{}", output);
    let _ = std::io::stdout().flush();
    0
}

/// Print a value by handle using an options object handle (supports dynamic pretty mode)
#[unsafe(no_mangle)]
pub extern "C" fn jit_print_with_options(handle: u64, options_handle: u64) -> u64 {
    use std::io::Write;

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

    let (mode, end, style_prefix, style_reset) = match get_value(options_handle) {
        Some(RuntimeValue::Object(opts))
            if opts.keys().any(|k| {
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
            }) =>
        {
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
            let get_bool = |name: &str| -> Option<bool> {
                opts.iter().find_map(|(k, v)| {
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
            let get_int = |name: &str| -> Option<i64> {
                opts.iter().find_map(|(k, v)| {
                    if normalize_key(k) == name {
                        if let RuntimeValue::Int(n) = v {
                            Some(*n)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                })
            };

            let mode = match get_str("pretty") {
                Some(s) => match s.as_str() {
                    "compact" => 2,
                    "simple" => 3,
                    "full" | "true" => 1,
                    "none" | "false" => 0,
                    _ => 1,
                },
                None => get_bool("pretty")
                    .map(|b| if b { 1 } else { 0 })
                    .unwrap_or_else(|| {
                        get_int("pretty")
                            .map(|n| if n == 0 { 0 } else { 1 })
                            .unwrap_or(0)
                    }),
            };

            let end = get_str("end").unwrap_or_else(|| "\n".to_string());

            let style_prefix = build_style_prefix(&opts);
            let style_reset = if style_prefix.is_empty() {
                String::new()
            } else {
                "\x1b[0m".to_string()
            };

            (mode, end, style_prefix, style_reset)
        }
        _ => (0, "\n".to_string(), String::new(), String::new()),
    };

    if !style_prefix.is_empty() {
        print!("{}", style_prefix);
    }
    let _ = jit_print_value(handle, mode);
    if !style_reset.is_empty() {
        print!("{}", style_reset);
    }
    if !end.is_empty() {
        print!("{}", end);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print multiple value handles with options object (pretty/sep/end).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jit_print_values_with_options(
    values_ptr: *const u64,
    values_count: i64,
    options_handle: u64,
) -> u64 {
    use std::io::Write;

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

    let count = values_count as usize;
    let values: &[u64] = if count == 0 {
        &[]
    } else {
        if values_ptr.is_null() {
            return 0;
        }
        unsafe { std::slice::from_raw_parts(values_ptr, count) }
    };

    let (has_options, mode, sep, end, style_prefix, style_reset, file_opt) =
        match get_value(options_handle) {
            Some(RuntimeValue::Object(opts))
                if opts.keys().any(|k| {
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
                }) =>
            {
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
                let get_bool = |name: &str| -> Option<bool> {
                    opts.iter().find_map(|(k, v)| {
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
                let get_int = |name: &str| -> Option<i64> {
                    opts.iter().find_map(|(k, v)| {
                        if normalize_key(k) == name {
                            if let RuntimeValue::Int(n) = v {
                                Some(*n)
                            } else {
                                None
                            }
                        } else {
                            None
                        }
                    })
                };

                let mode = match get_str("pretty") {
                    Some(s) => match s.as_str() {
                        "compact" => 2,
                        "simple" => 3,
                        "full" | "true" => 1,
                        "none" | "false" => 0,
                        _ => 1,
                    },
                    None => get_bool("pretty")
                        .map(|b| if b { 1 } else { 0 })
                        .unwrap_or_else(|| {
                            get_int("pretty")
                                .map(|n| if n == 0 { 0 } else { 1 })
                                .unwrap_or(0)
                        }),
                };

                let sep = get_str("sep").unwrap_or_else(|| " ".to_string());
                let end = get_str("end").unwrap_or_else(|| "\n".to_string());
                let file_opt = get_str("file");

                let style_prefix = build_style_prefix(&opts);
                let style_reset = if style_prefix.is_empty() {
                    String::new()
                } else {
                    "\x1b[0m".to_string()
                };

                (true, mode, sep, end, style_prefix, style_reset, file_opt)
            }
            _ => (
                false,
                0,
                " ".to_string(),
                "\n".to_string(),
                String::new(),
                String::new(),
                None,
            ),
        };

    let effective_values: &[u64] = if has_options && values.last() == Some(&options_handle) {
        &values[..values.len().saturating_sub(1)]
    } else {
        values
    };

    if let Some(file_path) = file_opt {
        use std::fs::OpenOptions;
        use std::io::Write;
        let mut file_content = String::new();
        for (i, handle) in effective_values.iter().enumerate() {
            if i > 0 {
                file_content.push_str(&sep);
            }
            if !style_prefix.is_empty() {
                file_content.push_str(&style_prefix);
            }
            if let Some(v) = get_value(*handle) {
                let ast_value = runtime_value_to_ast_value(&v);
                if mode > 0 {
                    use crate::execution::runtime_core::pretty_print::{
                        PrettyPrintOptions, pretty_print,
                    };
                    let pretty_opts = match mode {
                        2 => PrettyPrintOptions::compact(),
                        3 => PrettyPrintOptions::simple_color(),
                        _ => PrettyPrintOptions::default(),
                    };
                    file_content.push_str(&pretty_print(&ast_value, &pretty_opts));
                } else {
                    file_content.push_str(&crate::execution::runtime_core::format::fmt(&ast_value));
                }
            }
            if !style_reset.is_empty() {
                file_content.push_str(&style_reset);
            }
        }
        if !end.is_empty() {
            file_content.push_str(&end);
        }
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&file_path)
        {
            let _ = f.write_all(file_content.as_bytes());
            let _ = f.flush();
        }
        return 0;
    }

    for (i, handle) in effective_values.iter().enumerate() {
        if i > 0 {
            print!("{}", sep);
        }
        if !style_prefix.is_empty() {
            print!("{}", style_prefix);
        }
        let _ = jit_print_value(*handle, mode);
    }

    if !end.is_empty() {
        if !style_reset.is_empty() {
            // Write ANSI reset + end as a single atomic write so the
            // Windows terminal processes the reset before the newline,
            // preventing background color from bleeding onto the next line.
            let mut styled_end = Vec::with_capacity(5 + end.len());
            styled_end.extend_from_slice(style_reset.as_bytes());
            styled_end.extend_from_slice(end.as_bytes());
            print!("{}", String::from_utf8_lossy(&styled_end));
        } else {
            print!("{}", end);
        }
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print a newline to stdout - used after multi-arg print calls
#[unsafe(no_mangle)]
pub extern "C" fn jit_print_newline() -> u64 {
    use std::io::Write;
    println!();
    let _ = std::io::stdout().flush();
    0
}

/// Print a space to stdout - used between multi-arg print values
#[unsafe(no_mangle)]
pub extern "C" fn jit_print_space() -> u64 {
    use std::io::Write;
    print!(" ");
    let _ = std::io::stdout().flush();
    0
}

/// Print an i64 integer with optional newline
#[unsafe(no_mangle)]
pub extern "C" fn jit_print_i64(value: i64, newline: i64) -> u64 {
    use std::io::Write;
    let unsigned = value as u64;
    if unsigned >= HANDLE_TAG && get_value(unsigned).is_some() {
        jit_print_value(unsigned, 0);
        if newline != 0 {
            println!();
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

/// Print a u64 integer with optional newline (value passed via i64 ABI bits)
#[unsafe(no_mangle)]
pub extern "C" fn jit_print_u64(value: i64, newline: i64) -> u64 {
    use std::io::Write;
    let unsigned = value as u64;
    if unsigned >= HANDLE_TAG && get_value(unsigned).is_some() {
        jit_print_value(unsigned, 0);
        if newline != 0 {
            println!();
        }
        let _ = std::io::stdout().flush();
        return 0;
    }
    if newline != 0 {
        println!("{}", unsigned);
    } else {
        print!("{}", unsigned);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print a boolean with optional newline
#[unsafe(no_mangle)]
pub extern "C" fn jit_print_bool(value: i64, newline: i64) -> u64 {
    use std::io::Write;
    let bool_str = if value != 0 { "true" } else { "false" };
    if newline != 0 {
        println!("{}", bool_str);
    } else {
        print!("{}", bool_str);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print an f64 float with optional newline
#[unsafe(no_mangle)]
pub extern "C" fn jit_print_f64(value: f64, newline: i64) -> u64 {
    use std::io::Write;
    if newline != 0 {
        println!("{}", adesh_runtime::ShownFloat(value));
    } else {
        print!("{}", adesh_runtime::ShownFloat(value));
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print a string pointer with optional newline
#[unsafe(no_mangle)]
pub extern "C" fn jit_print_str_raw(string_ptr: i64, newline: i64) -> u64 {
    use std::io::Write;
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

/// Print an object by handle with optional newline
/// handle: handle to a RuntimeValue::Object
/// newline: 0 = no newline, 1 = with newline
#[unsafe(no_mangle)]
pub extern "C" fn jit_print_object(handle: u64, newline: i64) -> u64 {
    use std::io::Write;

    // Use the standard as_string() which handles nested objects with depth limiting (max 20)
    let formatted = if let Some(value) = get_value(handle) {
        value.as_string()
    } else {
        format!("{}", handle as i64)
    };

    if newline != 0 {
        println!("{}", formatted);
    } else {
        print!("{}", formatted);
    }
    let _ = std::io::stdout().flush();
    0
}

/// Print a value by handle to a string and return pointer (caller must free)
#[unsafe(no_mangle)]
pub extern "C" fn jit_value_to_string(handle: u64) -> *const c_char {
    if let Some(value) = get_value(handle) {
        let s = value.as_string();
        let c_string = std::ffi::CString::new(s).unwrap_or_default();
        c_string.into_raw()
    } else {
        std::ptr::null()
    }
}

/// Pretty print a value by handle to a string and return pointer (caller must free)
#[unsafe(no_mangle)]
pub extern "C" fn jit_value_pretty_string(handle: u64, mode: i64) -> *const c_char {
    if let Some(value) = get_value(handle) {
        let s = if mode == 0 {
            value.as_string()
        } else {
            pretty_format(&value, mode, 0)
        };
        let c_string = std::ffi::CString::new(s).unwrap_or_default();
        c_string.into_raw()
    } else {
        std::ptr::null()
    }
}

/// Pretty print a value using the unified pretty_print module
/// handle: RuntimeValue handle
/// mode_str: mode string ("full", "compact", "simple", or "none")  
/// Returns: 0 on success
#[unsafe(no_mangle)]
pub extern "C" fn jit_print_value_pretty(handle: u64, mode_ptr: i64) -> u64 {
    use crate::execution::runtime::pretty_print::{PrettyPrintOptions, pretty_print};
    use crate::parsing::ast::{ArrayElementType, DynamicArray, Value};
    use std::io::Write;
    use std::sync::Arc;

    // Helper to convert RuntimeValue to Value
    fn runtime_value_to_value(v: &RuntimeValue) -> Value {
        match v {
            RuntimeValue::WeakInstance(h) => Value::WeakInstance(*h),
            RuntimeValue::Instance(instance) => instance.convert(runtime_value_to_value),
            RuntimeValue::Int(n) => infer_int_value_type(*n),
            RuntimeValue::Float(n) => Value::F64(*n),
            RuntimeValue::Bool(b) => Value::Bool(*b),
            RuntimeValue::Char(c) => Value::Char(*c),
            RuntimeValue::String(s) => Value::Str(s.clone()),
            RuntimeValue::BigInt(bi) => Value::BigInt(bi.clone()),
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
            RuntimeValue::Array(arr) => {
                Value::Array(arr.iter().map(runtime_value_to_value).collect())
            }
            RuntimeValue::Set(set_vals) => {
                Value::Set(set_vals.iter().map(runtime_value_to_value).collect())
            }
            RuntimeValue::Tuple(tup) => {
                Value::Tuple(tup.iter().map(runtime_value_to_value).collect())
            }
            RuntimeValue::Object(obj) => {
                if let Some(text) = crate::backends::common::builtins::instance_text(obj) {
                    return shown_instance(text);
                }
                let mut map: crate::utils::collections::ObjectMap<Value> =
                    crate::utils::collections::ObjectMap::default();
                for (k, v) in obj.iter() {
                    map.insert(k.clone(), runtime_value_to_value(v));
                }
                Value::Object(Arc::new(map))
            }
            RuntimeValue::Promise(id) => Value::Promise(*id),
            RuntimeValue::Function(_) => {
                crate::backends::common::builtins::function_value::shown_function()
            }
            RuntimeValue::RawArray(elem_ty, values) => Value::RawArray(
                elem_ty.clone(),
                values.iter().map(runtime_value_to_value).collect(),
            ),
            RuntimeValue::DynArray {
                data,
                element_type,
                concrete_type,
                tracked_capacity,
            } => {
                let converted: Vec<Value> = data.iter().map(runtime_value_to_value).collect();
                Value::DynArray(Box::new(DynamicArray {
                    data: converted,
                    element_type: ArrayElementType::from_type_name(element_type),
                    concrete_type: concrete_type.clone(),
                    tracked_capacity: tracked_capacity.unwrap_or(data.len()),
                }))
            }
            RuntimeValue::Null => Value::Null,
        }
    }

    let value = match get_value(handle) {
        Some(v) => v,
        None => return 1, // Error
    };

    // Get mode string
    let mode = if mode_ptr == 0 {
        "none"
    } else {
        unsafe {
            let ptr = mode_ptr as *const c_char;
            std::ffi::CStr::from_ptr(ptr).to_str().unwrap_or("none")
        }
    };

    // Determine pretty print options based on mode
    let pretty_opts = match mode {
        "compact" => PrettyPrintOptions::compact(),
        "simple" => PrettyPrintOptions::simple_color(),
        "full" => PrettyPrintOptions::default(),
        _ => return 1, // No pretty printing
    };

    // Convert to Value and pretty print
    let ast_value = runtime_value_to_value(&value);
    let output = pretty_print(&ast_value, &pretty_opts);

    // Print to stdout
    print!("{}", output);
    let _ = std::io::stdout().flush();

    0
}

/// Free a string returned by jit_value_to_string or jit_value_pretty_string
#[unsafe(no_mangle)]
pub unsafe extern "C" fn jit_free_string(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe {
            drop(std::ffi::CString::from_raw(ptr));
        }
    }
}

/// Create a class object (alias for make_object)
#[unsafe(no_mangle)]
pub extern "C" fn jit_make_class_object() -> u64 {
    jit_make_object()
}

/// Set class name
#[unsafe(no_mangle)]
pub extern "C" fn jit_set_class_name(class_handle: u64, name_handle: u64) -> u64 {
    let name = get_string_val(name_handle).unwrap_or_default();

    if let Some(RuntimeValue::Object(mut obj)) = remove_value(class_handle) {
        obj.insert("name".to_string(), RuntimeValue::String(name));
        store_value(RuntimeValue::Object(obj))
    } else {
        0
    }
}

/// Set a field on an object with handle keys/values
#[unsafe(no_mangle)]
pub extern "C" fn jit_set_field(obj_handle: u64, field_handle: u64, val_handle: u64) -> u64 {
    let field = if let Some(s) = get_string_val(field_handle) {
        s
    } else {
        return 0;
    };
    let val = get_value(val_handle).unwrap_or_else(|| unpack_jit_arg(val_handle));
    let Some(val) = shared_field_value(obj_handle, &field, val) else {
        return obj_handle;
    };

    if crate::execution::arc_bridge::arc_set_object_field(obj_handle, &field, &val) {
        return obj_handle;
    }

    let updated = with_value_mut(obj_handle, |v| {
        if let RuntimeValue::Object(obj) = v {
            if let Some(val) = field_value(obj, &field, val.clone()) {
                obj.insert(field.clone(), val);
                return Some(true);
            }
            Some(false)
        } else {
            None
        }
    })
    .flatten();
    if updated == Some(true) {
        note_jit_field(obj_handle, &field, val_handle);
        obj_handle
    } else if updated.is_some() {
        obj_handle
    } else {
        0
    }
}

/// What a field gets when code stores the word of a value whose type it does
/// not know. The value is copied, as it is into a container, because the scope
/// that made it releases its handle. An instance is a reference.
fn field_word(word: i64) -> RuntimeValue {
    let copy = with_value_ref(word as u64, |value| match value {
        RuntimeValue::Object(fields)
            if fields.contains_key("__class") || fields.contains_key("__class__") =>
        {
            None
        }
        // The word of another value.
        RuntimeValue::U64(_) => None,
        _ => Some(value.clone()),
    });
    copy.flatten().unwrap_or(RuntimeValue::Int(word))
}

// The compiler passes only a module-owned ConstString here. Avoid the
// dynamic ABI's pointer lookup and reuse the object's existing key.
unsafe extern "C" fn jit_set_literal_int(
    obj: u64,
    ptr: *const std::ffi::c_char,
    value: i64,
) -> u64 {
    let field = unsafe { std::ffi::CStr::from_ptr(ptr) };
    let Ok(name) = field.to_str() else { return 0 };
    let Some(val) = shared_field_value(obj, name, field_word(value)) else {
        return obj;
    };
    if crate::execution::arc_bridge::arc_set_object_field(obj, name, &val) {
        return obj;
    }
    with_value_mut(obj, |v| {
        let RuntimeValue::Object(fields) = v else {
            return 0;
        };
        let Some(val) = field_value(fields, name, val) else {
            return obj;
        };
        if let Some(slot) = fields.get_mut(name) {
            *slot = val;
        } else {
            fields.insert(name.to_owned(), val);
        }
        obj
    })
    .unwrap_or(0)
}

// Only emitted for a ConstString owned by the JIT module. Dynamic names
// must continue through the checked handle/pointer resolver.
unsafe extern "C" fn jit_get_literal_field(obj: u64, ptr: *const std::ffi::c_char) -> u64 {
    if !JIT_NATIVE_MODULES.with(|m| m.borrow().contains_key(&obj)) {
        let field = unsafe { std::ffi::CStr::from_ptr(ptr) };
        if let Ok(name) = field.to_str() {
            if let Some(Some(value)) = with_value_ref(obj, |v| match v {
                RuntimeValue::Object(fields) => {
                    Some(fields.get(name).cloned().unwrap_or(RuntimeValue::Null))
                }
                _ => None,
            }) {
                return runtime_value_to_raw_or_handle(value);
            }
        }
    }
    jit_get_field(obj, ptr as u64)
}

/// Get a field from an object and return it as a new runtime handle.
#[unsafe(no_mangle)]
pub extern "C" fn jit_get_field(obj_handle: u64, field_handle: u64) -> u64 {
    let field = if let Some(s) = get_string_val(field_handle) {
        s
    } else {
        return store_value(RuntimeValue::Null);
    };

    if let Some(crate::parsing::ast::Value::Object(map)) =
        JIT_NATIVE_MODULES.with(|mods| mods.borrow().get(&obj_handle).cloned())
        && let Some(val) = map.get(&field)
    {
        return store_prebound_value(val);
    }

    // Fast path: check thread-local HandleSlab in-place BEFORE touching the global arc_manager mutex.
    if adesh_runtime::is_handle_tagged(obj_handle) {
        enum FastField {
            Found(RuntimeValue),
            Redirect(u64),
            Fallback,
        }
        if let Some(res) = with_value_ref(obj_handle, |v| match v {
            RuntimeValue::U64(h) => FastField::Redirect(*h),
            RuntimeValue::Object(obj) => {
                FastField::Found(obj.get(&field).cloned().unwrap_or(RuntimeValue::Null))
            }
            RuntimeValue::Array(arr) => {
                if let Ok(idx) = field.parse::<usize>() {
                    FastField::Found(arr.get(idx).cloned().unwrap_or(RuntimeValue::Null))
                } else {
                    match field.as_str() {
                        "len" | "length" => FastField::Found(RuntimeValue::Int(arr.len() as i64)),
                        "capacity" => FastField::Found(RuntimeValue::Int(arr.capacity() as i64)),
                        _ => FastField::Fallback,
                    }
                }
            }
            RuntimeValue::String(s) => match field.as_str() {
                "len" | "length" => FastField::Found(RuntimeValue::Int(s.chars().count() as i64)),
                _ => FastField::Fallback,
            },
            _ => FastField::Fallback,
        }) {
            match res {
                FastField::Found(val) => return runtime_value_to_raw_or_handle(val),
                FastField::Redirect(h) => return jit_get_field(h, field_handle),
                FastField::Fallback => {}
            }
        }
    }

    // Fallback: check if obj_handle is a global ARC handle itself (raw u64 ARC ID)
    if let Ok(guard) = crate::execution::runtime_core::arc_bridge::arc_manager().lock() {
        if let Ok(val) = guard.get_value(obj_handle) {
            let convert_val = |v: &crate::parsing::ast::Value| -> RuntimeValue {
                match v {
                    crate::parsing::ast::Value::Number(n) => RuntimeValue::Float(*n),
                    crate::parsing::ast::Value::I64(n) => RuntimeValue::Int(*n),
                    crate::parsing::ast::Value::U64(n) => RuntimeValue::Int(*n as i64),
                    crate::parsing::ast::Value::Str(s) => RuntimeValue::String(s.clone()),
                    crate::parsing::ast::Value::Bool(b) => RuntimeValue::Bool(*b),
                    crate::parsing::ast::Value::WeakInstance(h) => RuntimeValue::WeakInstance(*h),
                    crate::parsing::ast::Value::Object(m) => {
                        let mut map = crate::utils::collections::ObjectMap::default();
                        for (k, val_inner) in m.iter() {
                            let v_rv = match val_inner {
                                crate::parsing::ast::Value::Number(n) => RuntimeValue::Float(*n),
                                crate::parsing::ast::Value::I64(n) => RuntimeValue::Int(*n),
                                crate::parsing::ast::Value::U64(n) => RuntimeValue::Int(*n as i64),
                                crate::parsing::ast::Value::Str(s) => {
                                    RuntimeValue::String(s.clone())
                                }
                                crate::parsing::ast::Value::Bool(b) => RuntimeValue::Bool(*b),
                                _ => RuntimeValue::Null,
                            };
                            map.insert(k.clone(), v_rv);
                        }
                        RuntimeValue::Object(map)
                    }
                    _ => RuntimeValue::Null,
                }
            };
            let rv = convert_val(&val);
            match rv {
                RuntimeValue::Object(obj) => {
                    let value = obj.get(&field).cloned().unwrap_or(RuntimeValue::Null);
                    return runtime_value_to_raw_or_handle(value);
                }
                _ => return store_value(RuntimeValue::Null),
            }
        }
    }

    match get_value(obj_handle) {
        Some(RuntimeValue::U64(handle)) => jit_get_field(handle, field_handle),
        Some(RuntimeValue::Object(obj)) => {
            let value = obj.get(&field).cloned().unwrap_or(RuntimeValue::Null);
            runtime_value_to_raw_or_handle(value)
        }
        Some(RuntimeValue::Array(arr)) => {
            if let Ok(idx) = field.parse::<usize>() {
                return store_value(arr.get(idx).cloned().unwrap_or(RuntimeValue::Null));
            }
            let value = match field.as_str() {
                "len" | "length" => RuntimeValue::Int(arr.len() as i64),
                "capacity" => RuntimeValue::Int(arr.capacity() as i64),
                "metadata_size" => {
                    crate::backends::common::builtins::arrays::runtime_metadata_size(&[
                        RuntimeValue::Array(arr.clone()),
                    ])
                }
                _ => RuntimeValue::Null,
            };
            store_value(value)
        }
        Some(RuntimeValue::DynArray {
            data,
            element_type,
            concrete_type,
            tracked_capacity,
        }) => {
            if let Ok(idx) = field.parse::<usize>() {
                let elem = data.get(idx).cloned().unwrap_or(RuntimeValue::Null);
                let ty_str = if !concrete_type.is_empty() {
                    concrete_type.as_str()
                } else {
                    element_type.as_str()
                };
                let typed_elem =
                    crate::backends::common::builtins::arrays::coerce_to_typed_val(elem, ty_str);
                return store_value(typed_elem);
            }
            let ty_str = if !concrete_type.is_empty() {
                concrete_type.as_str()
            } else {
                element_type.as_str()
            };
            let value = match field.as_str() {
                "len" | "length" => RuntimeValue::Int(data.len() as i64),
                "capacity" => {
                    RuntimeValue::Int(tracked_capacity.unwrap_or_else(|| data.capacity()) as i64)
                }
                "metadata_size" => {
                    let clean = ty_str.trim_start_matches('[').trim_end_matches(']');
                    let metadata = if clean.starts_with("u8")
                        || clean.starts_with("i8")
                        || clean.starts_with("u16")
                        || clean.starts_with("i16")
                        || clean.starts_with("u32")
                        || clean.starts_with("i32")
                        || clean.starts_with("f32")
                        || clean.starts_with("bool")
                        || clean.starts_with("char")
                    {
                        16
                    } else {
                        24
                    };
                    RuntimeValue::Int(metadata as i64)
                }
                _ => RuntimeValue::Null,
            };
            store_value(value)
        }
        Some(RuntimeValue::RawArray(elem_ty, arr)) => {
            if let Ok(idx) = field.parse::<usize>() {
                let elem = arr.get(idx).cloned().unwrap_or(RuntimeValue::Null);
                let typed_elem = crate::backends::common::builtins::arrays::coerce_to_typed_val(
                    elem,
                    elem_ty.as_str(),
                );
                return store_value(typed_elem);
            }
            let value = match field.as_str() {
                "len" | "length" => RuntimeValue::Int(arr.len() as i64),
                "capacity" => RuntimeValue::Int(arr.len() as i64),
                "metadata_size" => RuntimeValue::Int(0),
                _ => RuntimeValue::Null,
            };
            store_value(value)
        }
        Some(RuntimeValue::Tuple(tup)) => {
            if let Ok(idx) = field.parse::<usize>() {
                let elem = tup.get(idx).cloned().unwrap_or(RuntimeValue::Null);
                return store_value(elem);
            }
            let value = match field.as_str() {
                "len" | "length" => RuntimeValue::Int(tup.len() as i64),
                "capacity" => RuntimeValue::Int(tup.len() as i64),
                "metadata_size" => RuntimeValue::Int(0),
                _ => RuntimeValue::Null,
            };
            store_value(value)
        }
        Some(RuntimeValue::String(s)) => {
            let value = match field.as_str() {
                "len" | "length" => RuntimeValue::Int(s.chars().count() as i64),
                _ => RuntimeValue::Null,
            };
            store_value(value)
        }
        _ => store_value(RuntimeValue::Null),
    }
}

/// Check whether an object contains a field.
#[unsafe(no_mangle)]
pub extern "C" fn jit_object_has_key(obj_handle: u64, field_handle: u64) -> i64 {
    let field = if let Some(s) = get_string_val(field_handle) {
        s
    } else {
        return 0;
    };

    match get_value(obj_handle) {
        Some(RuntimeValue::Object(obj)) => {
            if obj.contains_key(&field) {
                1
            } else {
                0
            }
        }
        _ => 0,
    }
}

thread_local! {
    static JIT_CLASS_STATE: RefCell<FastMap<u64, (bool, bool)>> = RefCell::new(FastMap::default());
    static JIT_CLASS_FIELDS: RefCell<FastMap<u64, Vec<String>>> = RefCell::new(FastMap::default());
    static JIT_FIELD_HANDLES: RefCell<FastMap<(u64, String), u64>> = RefCell::new(FastMap::default());
    static JIT_DESTROYING: RefCell<std::collections::HashSet<u64>> =
        RefCell::new(std::collections::HashSet::new());
}

fn jit_class_name(handle: u64) -> Option<String> {
    let value = get_value(handle)?;
    let RuntimeValue::Object(map) = value else {
        return None;
    };
    if let Some(RuntimeValue::String(name)) = map.get("__class") {
        return Some(name.clone());
    }
    match map.get("__class__") {
        Some(RuntimeValue::String(name)) => Some(name.clone()),
        Some(RuntimeValue::Object(class)) => match class.get("name") {
            Some(RuntimeValue::String(name)) => Some(name.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn jit_parent_name(handle: u64) -> Option<String> {
    let RuntimeValue::Object(map) = get_value(handle)? else {
        return None;
    };
    let class = map.get("__class__")?;
    let RuntimeValue::Object(class) = class else {
        return None;
    };
    match class.get("__parent__") {
        Some(RuntimeValue::Object(parent)) => match parent.get("name") {
            Some(RuntimeValue::String(name)) => Some(name.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn note_jit_field(handle: u64, field: &str, value_handle: u64) {
    if matches!(field, "__class" | "__class__" | "__parent__") {
        return;
    }
    if jit_class_name(handle).is_none() {
        return;
    }
    JIT_CLASS_FIELDS.with(|fields| {
        let mut fields = fields.borrow_mut();
        let order = fields.entry(handle).or_default();
        if !order.iter().any(|name| name == field) {
            order.push(field.to_string());
        }
    });
    if jit_class_name(value_handle).is_some() {
        JIT_FIELD_HANDLES.with(|handles| {
            handles
                .borrow_mut()
                .insert((handle, field.to_string()), value_handle);
        });
    }
}

fn invoke_jit_drop(handle: u64, class_name: &str) {
    let mangled = format!("{class_name}_drop");
    if let Some(destructor) = jit_function(&mangled) {
        destructor.call(&[handle]);
    }
}

fn class_object_named(handle: u64, class_name: &str) -> Option<RuntimeValue> {
    let RuntimeValue::Object(map) = get_value(handle)? else {
        return None;
    };
    let mut current = map.get("__class__").cloned();
    let mut guard = 0;
    while let Some(RuntimeValue::Object(class)) = current {
        if matches!(class.get("name"), Some(RuntimeValue::String(name)) if name == class_name) {
            return Some(RuntimeValue::Object(class));
        }
        current = class.get("__parent__").cloned();
        guard += 1;
        if guard > 256 {
            break;
        }
    }
    None
}

fn parent_of_class_object(class: &RuntimeValue) -> Option<String> {
    let RuntimeValue::Object(class) = class else {
        return None;
    };
    match class.get("__parent__") {
        Some(RuntimeValue::Object(parent)) => match parent.get("name") {
            Some(RuntimeValue::String(name)) => Some(name.clone()),
            _ => None,
        },
        _ => None,
    }
}

fn run_jit_drop_chain(handle: u64, start: &str) {
    let mut current_name = Some(start.to_string());
    let mut current_class = class_object_named(handle, start);
    let mut guard = 0;
    while let Some(name) = current_name {
        invoke_jit_drop(handle, &name);
        current_name = current_class.as_ref().and_then(parent_of_class_object);
        current_class = current_name
            .as_ref()
            .and_then(|parent| class_object_named(handle, parent));
        guard += 1;
        if guard > 256 {
            break;
        }
    }
}

/// Create a new instance of a class
#[unsafe(no_mangle)]
pub extern "C" fn jit_new_class(class_handle: u64) -> u64 {
    let class_val = if let Some(v) = get_value(class_handle) {
        v
    } else if let Some(s) = get_string_val(class_handle) {
        RuntimeValue::String(s)
    } else {
        return 0;
    };

    let class_name = match &class_val {
        RuntimeValue::Object(class) => match class.get("name") {
            Some(RuntimeValue::String(name)) => Some(name.clone()),
            _ => None,
        },
        RuntimeValue::String(name) => Some(name.clone()),
        _ => None,
    };
    let has_parent = matches!(
        &class_val,
        RuntimeValue::Object(class) if class.contains_key("__parent__")
    );

    // Create new object with __class__ pointing to class_val
    let mut map = crate::utils::collections::ObjectMap::default();
    map.insert("__class__".to_string(), class_val);
    if let Some(name) = &class_name {
        map.insert("__class".to_string(), RuntimeValue::String(name.clone()));
    }
    let handle = store_value(RuntimeValue::Object(map));
    if class_name.is_some() {
        JIT_CLASS_STATE.with(|state| {
            state.borrow_mut().insert(handle, (false, !has_parent));
        });
    }
    handle
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_finish_class(handle: u64) -> u64 {
    JIT_CLASS_STATE.with(|state| {
        state.borrow_mut().insert(handle, (true, true));
    });
    handle
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_mark_parent_complete(handle: u64) -> u64 {
    JIT_CLASS_STATE.with(|state| {
        let mut state = state.borrow_mut();
        let entry = state.entry(handle).or_insert((false, false));
        entry.1 = true;
    });
    handle
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_abort_class_if_exception(handle: u64) -> u64 {
    let pending = CURRENT_EXCEPTION.with(|exc| exc.borrow().is_some());
    if pending {
        jit_release_handle(handle);
    } else {
        jit_finish_class(handle);
    }
    handle
}

fn destroy_jit_class(handle: u64) {
    let already = JIT_DESTROYING.with(|set| !set.borrow_mut().insert(handle));
    if already {
        return;
    }
    if let Some(class_name) = jit_class_name(handle) {
        let (complete, parent_complete) = JIT_CLASS_STATE
            .with(|state| state.borrow().get(&handle).copied())
            .unwrap_or((true, true));
        if complete {
            run_jit_drop_chain(handle, &class_name);
        } else if parent_complete {
            if let Some(parent) = jit_parent_name(handle) {
                run_jit_drop_chain(handle, &parent);
            }
        }
        let order = JIT_CLASS_FIELDS.with(|fields| fields.borrow_mut().remove(&handle));
        if let Some(names) = order {
            for name in names.into_iter().rev() {
                let child =
                    JIT_FIELD_HANDLES.with(|handles| handles.borrow_mut().remove(&(handle, name)));
                if let Some(child) = child
                    && child != handle
                {
                    jit_release_handle(child);
                }
            }
        }
        JIT_CLASS_STATE.with(|state| {
            state.borrow_mut().remove(&handle);
        });
    }
    JIT_DESTROYING.with(|set| {
        set.borrow_mut().remove(&handle);
    });
}

/// Destroy the instances whose last owner was a container that is gone.
fn destroy_unowned() {
    while let Some(handle) = JIT_OWNERS.with(|owners| owners.borrow_mut().next_unowned()) {
        destroy_jit_class(handle);
        remove_value(handle);
    }
}

/// Release a Cranelift JIT handle, running class destructors first.
#[unsafe(no_mangle)]
pub extern "C" fn jit_release_handle(handle: u64) -> u64 {
    if handle == 0 {
        return 0;
    }
    if with_value_ref(handle, |_| ()).is_some() {
        if JIT_OWNERS.with(|owners| owners.borrow_mut().release(handle)) {
            destroy_jit_class(handle);
            remove_value(handle);
            destroy_unowned();
        }
        return 0;
    }
    crate::backends::aot::runtime_bridge::aot_free_handle(handle);
    0
}

/// Release what [`adesh_runtime::weak_instance::UPGRADE_OR_ARC`] gave.
pub extern "C" fn jit_release_upgraded(value: u64) -> u64 {
    use crate::execution::arc_bridge;
    if arc_bridge::is_arc_handle(value) {
        arc_bridge::adesh_rt_arc_drop(value)
    } else {
        jit_release_handle(value)
    }
}

/// Release what [`adesh_runtime::weak_instance::NEW_OR_ARC`] gave.
pub extern "C" fn jit_release_weak(value: u64) -> u64 {
    use crate::execution::arc_bridge;
    if arc_bridge::is_arc_handle(value) {
        arc_bridge::adesh_rt_weak_drop(value)
    } else {
        jit_release_handle(value)
    }
}

/// Make the caller an owner of `value` if it is a class instance.
#[unsafe(no_mangle)]
pub extern "C" fn jit_retain_instance(value: u64) -> u64 {
    if with_value_ref(value, is_class_instance) == Some(true) {
        JIT_OWNERS.with(|owners| owners.borrow_mut().retain(value));
    }
    0
}

/// Undo [`jit_retain_instance`].
#[unsafe(no_mangle)]
pub extern "C" fn jit_release_instance(value: u64) -> u64 {
    if with_value_ref(value, is_class_instance) == Some(true) {
        jit_release_handle(value);
    }
    0
}

/// A copy of `value` if it is a struct, else `value` itself.
#[unsafe(no_mangle)]
pub extern "C" fn jit_struct_copy(value: u64) -> u64 {
    match get_value(value) {
        Some(RuntimeValue::Object(fields)) if fields.contains_key("__struct") => {
            store_value(RuntimeValue::Object(fields.clone()))
        }
        _ => value,
    }
}

/// Set constructor argument on a newly instantiated class
#[unsafe(no_mangle)]
pub extern "C" fn jit_new_class_arg(inst_handle: u64, idx: i64, val: u64, tag: i64) -> u64 {
    let arg_rv = match tag {
        1 => RuntimeValue::Float(f64::from_bits(val)),
        2 => {
            let s = get_string_val(val).unwrap_or_default();
            RuntimeValue::String(s)
        }
        3 => RuntimeValue::Bool(val != 0),
        4 => {
            if let Some(rv) = get_value(val) {
                rv
            } else {
                RuntimeValue::Int(val as i64)
            }
        }
        _ => RuntimeValue::Int(val as i64),
    };

    if let Some(RuntimeValue::Object(mut map)) = remove_value(inst_handle) {
        map.insert(format!("arg{}", idx), arg_rv.clone());
        if idx == 0 {
            map.insert("message".to_string(), arg_rv);
        }
        store_value(RuntimeValue::Object(map))
    } else {
        inst_handle
    }
}

/// Look up a method address for an object
#[unsafe(no_mangle)]
pub extern "C" fn jit_get_method(obj_handle: u64, method_name_handle: u64) -> u64 {
    let method_name = if let Some(s) = get_string_val(method_name_handle) {
        s
    } else {
        return 0;
    };

    let obj_val = if let Some(v) = get_value(obj_handle) {
        v
    } else {
        return 0;
    };

    // Helper to look up in object or chain (`__class__` then `__parent__`).
    // Struct instances carry `__struct: "Person"` (a string tag) instead of a
    // `__class__` object, so resolve their extended methods via the same
    // `{struct}_{method}` mangling `HirStmt::Extend` uses.
    fn find_method_name(val: &RuntimeValue, name: &str) -> Option<String> {
        if let RuntimeValue::Object(map) = val {
            if let Some(field) = map.get(name) {
                if let RuntimeValue::String(mangled) = field {
                    return Some(mangled.clone());
                }
            }
            // Instance → class object (class instances)
            if let Some(proto) = map.get("__class__") {
                if let Some(m) = find_method_name(proto, name) {
                    return Some(m);
                }
            }
            // Class object fallback for post-instantiation `extend on Class`
            if let Some(RuntimeValue::String(cls_name)) = map.get("name") {
                let mangled = format!("{}_{}", clean_type_name(cls_name), name);
                if JIT_FUNCTIONS.with(|funcs| funcs.borrow().contains_key(&mangled)) {
                    return Some(mangled);
                }
            }
            // Instance → struct/enum tag (`__struct: "Person"`, `__enum: "Color"`)
            if let Some(RuntimeValue::String(type_name)) =
                map.get("__struct").or_else(|| map.get("__enum"))
            {
                // Try both the (possibly mangled) type name and the clean
                // name, since link_ast mangles imported type names to
                // __module_{id}_{name} but HirStmt::Extend may register
                // methods under either name.
                let mangled = format!("{}_{}", type_name, name);
                let clean = format!("{}_{}", clean_type_name(type_name), name);
                if mangled != clean {
                    return Some(mangled);
                }
                return Some(clean);
            }
            // Subclass → parent class object
            if let Some(parent) = map.get("__parent__") {
                return find_method_name(parent, name);
            }
        }
        None
    }

    if let Some(mangled) = find_method_name(&obj_val, &method_name) {
        // Look up address
        jit_function(&mangled).map_or(0, |function| function.code as u64)
    } else {
        0
    }
}

// ============================================================================
// Command-line argument functions
// ============================================================================

/// jit_argc() - Returns the number of command-line arguments
#[unsafe(no_mangle)]
pub extern "C" fn jit_argc() -> i64 {
    let args = crate::execution::runtime::get_program_args();
    args.len() as i64
}

/// jit_argv() - Returns all command-line arguments as a handle to an array
#[unsafe(no_mangle)]
pub extern "C" fn jit_argv() -> u64 {
    let args = crate::execution::runtime::get_program_args();
    let arr: Vec<RuntimeValue> = args.into_iter().map(RuntimeValue::String).collect();
    store_value(RuntimeValue::Array(arr))
}

/// jit_arg(index) - Returns a specific argument by index as a string handle
#[unsafe(no_mangle)]
pub extern "C" fn jit_arg(index: i64) -> u64 {
    let program_args = crate::execution::runtime::get_program_args();
    if index >= 0 && (index as usize) < program_args.len() {
        let s = program_args[index as usize].clone();
        store_value(RuntimeValue::String(s))
    } else {
        store_value(RuntimeValue::Null)
    }
}

/// jit_exec_name() - Returns the executable/script name as a string handle
#[unsafe(no_mangle)]
pub extern "C" fn jit_exec_name() -> u64 {
    let name = crate::execution::runtime::get_program_name();
    store_value(RuntimeValue::String(name))
}

/// jit_args_count() - Returns the number of arguments (alias for jit_argc)
#[unsafe(no_mangle)]
pub extern "C" fn jit_args_count() -> i64 {
    jit_argc()
}

// ============================================================================
// Initialization
// ============================================================================

// Helper for reading .env file
fn read_dotenv_file(path: &str) -> Option<crate::utils::collections::ObjectMap<String>> {
    let s = std::fs::read_to_string(path).ok()?;
    let mut out: crate::utils::collections::ObjectMap<String> =
        crate::utils::collections::ObjectMap::default();

    for raw_line in s.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = if line.starts_with("export ") {
            &line[7..]
        } else {
            line
        };
        if let Some(eq) = line.find('=') {
            let key = line[..eq].trim();
            if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                continue;
            }
            let mut val = line[eq + 1..].trim().to_string();
            // Handle quotes
            if val.starts_with('"') && val.ends_with('"') && val.len() >= 2 {
                val = val[1..val.len() - 1].to_string();
                val = val
                    .replace("\\n", "\n")
                    .replace("\\t", "\t")
                    .replace("\\r", "\r");
            } else if val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2 {
                val = val[1..val.len() - 1].to_string();
            } else if let Some(hash) = val.find('#') {
                let before = &val[..hash];
                if before.ends_with(' ') {
                    val = before.trim_end().to_string();
                }
            }
            out.insert(key.to_string(), val);
        }
    }
    Some(out)
}

// ============================================================================
// Environment variable functions
// ============================================================================

/// jit_env(name) - Get environment variable
#[unsafe(no_mangle)]
pub extern "C" fn jit_env(name_handle: u64) -> u64 {
    let name = if let Some(s) = get_string_val(name_handle) {
        s
    } else {
        return 0; // Null
    };

    // Check runtime env first
    if let Some(v) = crate::execution::runtime::runtime_env_get(&name) {
        return store_value(RuntimeValue::String(v));
    }

    // Then check system environment
    match std::env::var(&name) {
        Ok(v) => store_value(RuntimeValue::String(v)),
        Err(_) => 0, // Null
    }
}

/// jit_env_has(name) - Check if environment variable exists
#[unsafe(no_mangle)]
pub extern "C" fn jit_env_has(name_handle: u64) -> i64 {
    let name = if let Some(s) = get_string_val(name_handle) {
        s
    } else {
        return 0;
    };

    if crate::execution::runtime::runtime_env_has(&name) || std::env::var(&name).is_ok() {
        1
    } else {
        0
    }
}

/// jit_env_all() - Get all environment variables as object
#[unsafe(no_mangle)]
pub extern "C" fn jit_env_all() -> u64 {
    let mut m: crate::utils::collections::ObjectMap<RuntimeValue> =
        crate::utils::collections::ObjectMap::default();

    // Runtime env first
    for (k, v) in crate::execution::runtime::runtime_env_all() {
        m.insert(k, RuntimeValue::String(v));
    }

    // System env (don't overwrite runtime env)
    for (k, v) in std::env::vars() {
        if !m.contains_key(&k) {
            m.insert(k, RuntimeValue::String(v));
        }
    }

    store_value(RuntimeValue::Object(m))
}

/// jit_env_from_file(path) - Read .env file into object
#[unsafe(no_mangle)]
pub extern "C" fn jit_env_from_file(path_handle: u64) -> u64 {
    let path = get_string_val(path_handle).unwrap_or_else(|| ".env".to_string());

    if let Some(map) = read_dotenv_file(&path) {
        let mut obj: crate::utils::collections::ObjectMap<RuntimeValue> =
            crate::utils::collections::ObjectMap::default();
        for (k, v) in map {
            obj.insert(k, RuntimeValue::String(v));
        }
        store_value(RuntimeValue::Object(obj))
    } else {
        0 // Null
    }
}

/// jit_env_runtime_get(name) - Get runtime environment variable
#[unsafe(no_mangle)]
pub extern "C" fn jit_env_runtime_get(name_handle: u64) -> u64 {
    let name = if let Some(s) = get_string_val(name_handle) {
        s
    } else {
        return 0;
    };

    if let Some(v) = crate::execution::runtime::runtime_env_get(&name) {
        store_value(RuntimeValue::String(v))
    } else {
        0 // Null
    }
}

/// jit_env_runtime_has(name) - Check runtime environment variable presence
#[unsafe(no_mangle)]
pub extern "C" fn jit_env_runtime_has(name_handle: u64) -> i64 {
    let name = if let Some(s) = get_string_val(name_handle) {
        s
    } else {
        return 0;
    };

    if crate::execution::runtime::runtime_env_has(&name) {
        1
    } else {
        0
    }
}

/// jit_env_runtime_all() - Get all runtime environment variables
#[unsafe(no_mangle)]
pub extern "C" fn jit_env_runtime_all() -> u64 {
    let mut m: crate::utils::collections::ObjectMap<RuntimeValue> =
        crate::utils::collections::ObjectMap::default();
    for (k, v) in crate::execution::runtime::runtime_env_all() {
        m.insert(k, RuntimeValue::String(v));
    }
    store_value(RuntimeValue::Object(m))
}

/// jit_env_runtime_load(handle, overwrite) - Load runtime env from object or file
#[unsafe(no_mangle)]
pub extern "C" fn jit_env_runtime_load(handle: u64, overwrite: i64) -> i64 {
    let overwrite = overwrite != 0;
    let mut map = crate::utils::collections::ObjectMap::default();

    // Check if it's a string (path) - could be pointer or handle to string
    if let Some(path) = get_string_val(handle) {
        if let Some(file_map) = read_dotenv_file(&path) {
            for (k, v) in file_map {
                map.insert(k, v);
            }
        }
    } else if let Some(RuntimeValue::Object(obj)) = get_value(handle) {
        // It's an object handle
        for (k, v) in obj {
            if let RuntimeValue::String(s) = v {
                map.insert(k, s);
            }
        }
    } else {
        return 0;
    }

    crate::execution::runtime::runtime_env_load(map.into_iter().collect(), overwrite) as i64
}

// ============================================================================
// Extended Argument Parsing
// ============================================================================

/// jit_parse_args() - Parse arguments into flags and positionals
#[unsafe(no_mangle)]
pub extern "C" fn jit_parse_args() -> u64 {
    let src = crate::execution::runtime::get_program_args();
    let mut flags: crate::utils::collections::ObjectMap<RuntimeValue> =
        crate::utils::collections::ObjectMap::default();
    let mut positionals: Vec<RuntimeValue> = Vec::new();
    let mut i = 0usize;

    while i < src.len() {
        let s = &src[i];
        if s.starts_with("--") {
            let rest = &s[2..];
            if let Some(eq) = rest.find('=') {
                flags.insert(
                    rest[..eq].to_string(),
                    RuntimeValue::String(rest[eq + 1..].to_string()),
                );
            } else if i + 1 < src.len() && !src[i + 1].starts_with('-') {
                flags.insert(rest.to_string(), RuntimeValue::String(src[i + 1].clone()));
                i += 1;
            } else {
                flags.insert(rest.to_string(), RuntimeValue::Bool(true));
            }
        } else if s.starts_with('-') && s.len() > 1 {
            let rest = &s[1..];
            if rest.len() > 1 && rest.chars().all(|c: char| c.is_ascii_alphabetic()) {
                for ch in rest.chars() {
                    let key: String = ch.to_string();
                    flags.insert(key, RuntimeValue::Bool(true));
                }
            } else {
                let ch: char = rest.chars().next().unwrap();
                let tail: String = rest.chars().skip(1).collect();
                if !tail.is_empty() {
                    let key: String = ch.to_string();
                    flags.insert(key, RuntimeValue::String(tail));
                } else if i + 1 < src.len() && !src[i + 1].starts_with('-') {
                    let key: String = ch.to_string();
                    flags.insert(key, RuntimeValue::String(src[i + 1].clone()));
                    i += 1;
                } else {
                    let key: String = ch.to_string();
                    flags.insert(key, RuntimeValue::Bool(true));
                }
            }
        } else {
            positionals.push(RuntimeValue::String(s.clone()));
        }
        i += 1;
    }

    let mut out: crate::utils::collections::ObjectMap<RuntimeValue> =
        crate::utils::collections::ObjectMap::default();
    out.insert("flags".into(), RuntimeValue::Object(flags));
    out.insert("positionals".into(), RuntimeValue::Array(positionals));
    store_value(RuntimeValue::Object(out))
}

/// jit_arg_get(name_handle)
#[unsafe(no_mangle)]
pub extern "C" fn jit_arg_get(name_handle: u64) -> u64 {
    let name = if let Some(s) = get_string_val(name_handle) {
        s
    } else {
        return 0;
    };

    let src = crate::execution::runtime::get_program_args();
    let mut flags: crate::utils::collections::ObjectMap<RuntimeValue> =
        crate::utils::collections::ObjectMap::default();
    let mut i = 0usize;

    while i < src.len() {
        let s = &src[i];
        if s.starts_with("--") {
            let rest = &s[2..];
            if let Some(eq) = rest.find('=') {
                flags.insert(
                    rest[..eq].to_string(),
                    RuntimeValue::String(rest[eq + 1..].to_string()),
                );
            } else if i + 1 < src.len() && !src[i + 1].starts_with('-') {
                flags.insert(rest.to_string(), RuntimeValue::String(src[i + 1].clone()));
                i += 1;
            } else {
                flags.insert(rest.to_string(), RuntimeValue::Bool(true));
            }
        } else if s.starts_with('-') && s.len() > 1 {
            let rest = &s[1..];
            if rest.len() > 1 && rest.chars().all(|c: char| c.is_ascii_alphabetic()) {
                for ch in rest.chars() {
                    let key: String = ch.to_string();
                    flags.insert(key, RuntimeValue::Bool(true));
                }
            } else {
                let ch: char = rest.chars().next().unwrap();
                let tail: String = rest.chars().skip(1).collect();
                if !tail.is_empty() {
                    let key: String = ch.to_string();
                    flags.insert(key, RuntimeValue::String(tail));
                } else if i + 1 < src.len() && !src[i + 1].starts_with('-') {
                    let key: String = ch.to_string();
                    flags.insert(key, RuntimeValue::String(src[i + 1].clone()));
                    i += 1;
                } else {
                    let key: String = ch.to_string();
                    flags.insert(key, RuntimeValue::Bool(true));
                }
            }
        }
        i += 1;
    }

    if let Some(v) = flags.get(&name) {
        store_value(v.clone())
    } else {
        0
    }
}

/// jit_arg_has(name_handle)
#[unsafe(no_mangle)]
pub extern "C" fn jit_arg_has(name_handle: u64) -> i64 {
    let name = if let Some(s) = get_string_val(name_handle) {
        s
    } else {
        return 0;
    };
    let name_ref: &str = name.as_str();

    let src = crate::execution::runtime::get_program_args();
    for s in src.iter() {
        if s == &format!("--{}", name_ref)
            || s.starts_with(&format!("--{}=", name_ref))
            || s == &format!("-{}", name_ref)
        {
            return 1;
        }
        // Handle grouped short flags like -abc
        if s.starts_with('-') && !s.starts_with("--") && s.len() > 2 {
            if name.len() == 1 && s[1..].contains(name_ref) {
                return 1;
            }
        }
    }
    0
}

/// jit_args_slice(start)
#[unsafe(no_mangle)]
pub extern "C" fn jit_args_slice(start: i64) -> u64 {
    let start = start.max(0) as usize;
    let args = crate::execution::runtime::get_program_args();
    let arr: Vec<RuntimeValue> = args
        .into_iter()
        .skip(start)
        .map(RuntimeValue::String)
        .collect();
    store_value(RuntimeValue::Array(arr))
}

/// jit_args_join(sep_handle)
#[unsafe(no_mangle)]
pub extern "C" fn jit_args_join(sep_handle: u64) -> u64 {
    let sep = get_string_val(sep_handle).unwrap_or_else(|| " ".to_string());
    let args = crate::execution::runtime::get_program_args();
    let s = args.join(&sep);
    store_value(RuntimeValue::String(s))
}

/// jit_args_index_of(val_handle)
#[unsafe(no_mangle)]
pub extern "C" fn jit_args_index_of(val_handle: u64) -> i64 {
    let val = if let Some(s) = get_string_val(val_handle) {
        s
    } else {
        return -1;
    };
    let args = crate::execution::runtime::get_program_args();
    for (i, s) in args.iter().enumerate() {
        if s == &val {
            return i as i64;
        }
    }
    -1
}

fn is_arrayish_runtime_value(v: &RuntimeValue) -> bool {
    matches!(
        v,
        RuntimeValue::Array(_)
            | RuntimeValue::DynArray { .. }
            | RuntimeValue::RawArray(_, _)
            | RuntimeValue::Tuple(_)
    )
}

/// jit_str_concat_typed(a, a_type, b, b_type) - Concatenate two values as strings with type info
/// Type tags: 0=int, 1=float, 2=string/ptr, 3=bool, 4=handle
#[unsafe(no_mangle)]
pub extern "C" fn jit_str_concat_typed(a: u64, a_type: i64, b: u64, b_type: i64) -> u64 {
    // LIR routes untyped/`Ptr` `+` through str_concat; arrays must still concat
    // like the interpreter (`[] + [x]` → `[x]`), not stringify.
    let left = unpack_jit_arg(a);
    let right = unpack_jit_arg(b);
    if is_arrayish_runtime_value(&left) && is_arrayish_runtime_value(&right) {
        return store_value(
            crate::backends::common::builtins::arrays::runtime_array_concat(&[left, right]),
        );
    }

    let str_a = get_string_val_typed(a, a_type);
    let str_b = get_string_val_typed(b, b_type);

    // Concatenate and store result
    let mut result = String::with_capacity(str_a.len() + str_b.len());
    result.push_str(&str_a);
    result.push_str(&str_b);

    store_value(RuntimeValue::String(result))
}

/// Helper to get string value based on type tag
fn get_string_val_typed(val: u64, type_tag: i64) -> String {
    match type_tag {
        1 => {
            // Float (passed as IEEE-754 f64 bits)
            adesh_runtime::float_text(f64::from_bits(val))
        }
        2 => {
            // String/Ptr
            get_string_val(val).unwrap_or_default()
        }
        3 => {
            // Bool
            if val != 0 {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        4 => {
            // Handle
            if let Some(v) = get_value(val) {
                value_to_simple_string(&v)
            } else if let Some(s) = get_string_val(val) {
                s
            } else if val < HANDLE_TAG {
                format!("{}", val as i64)
            } else {
                format!("<handle:{}>", val)
            }
        }
        _ => {
            // Int (0) or untagged default
            if val >= HANDLE_TAG {
                if let Some(v) = get_value(val) {
                    return value_to_simple_string(&v);
                }
            }
            format!("{}", val as i64)
        }
    }
}

/// jit_to_string_typed(val, type_tag) - Convert a value with type tag to string handle
#[unsafe(no_mangle)]
pub extern "C" fn jit_to_string_typed(val: u64, type_tag: i64) -> u64 {
    let s = get_string_val_typed(val, type_tag);
    store_value(RuntimeValue::String(s))
}

/// jit_format_value(value, spec) - Format a value with a format specifier (for template literals with format specs)
#[unsafe(no_mangle)]
pub extern "C" fn jit_format_value(value: u64, spec: u64) -> u64 {
    jit_format_value_typed(value, 0, spec)
}

/// jit_format_value_typed(value, val_type, spec) - Format a value with type tag
#[unsafe(no_mangle)]
pub extern "C" fn jit_format_value_typed(value: u64, val_type: i64, spec: u64) -> u64 {
    use crate::execution::runtime_core::format::apply_format_spec;
    use crate::parsing::ast::Value;

    // Get the format spec string
    let spec_str = if let Some(s) = get_string_val(spec) {
        s
    } else {
        String::new()
    };

    let val = match val_type {
        1 => Value::Number(f64::from_bits(value)),
        2 => {
            if let Some(s) = get_string_val(value) {
                Value::Str(s)
            } else {
                Value::Str(String::new())
            }
        }
        3 => Value::Bool(value != 0),
        4 => {
            if let Some(rv) = get_value(value) {
                runtime_value_to_ast_value(&rv)
            } else {
                Value::Number(value as f64)
            }
        }
        _ => {
            if let Some(rv) = get_value(value) {
                runtime_value_to_ast_value(&rv)
            } else {
                Value::I64(value as i64)
            }
        }
    };

    // Apply format spec
    let formatted = apply_format_spec(&val, &spec_str);
    store_value(RuntimeValue::String(formatted))
}

/// The value whose text is `text`, without quotes in a container too.
pub(crate) fn shown_instance(text: String) -> crate::parsing::ast::Value {
    use crate::parsing::error::{ErrorKind, LangError};
    crate::parsing::ast::Value::Error(LangError::new(ErrorKind::User, text, 0, 0, String::new()))
}

/// Helper to convert RuntimeValue to AST Value for formatting
fn runtime_value_to_ast_value(rv: &RuntimeValue) -> crate::parsing::ast::Value {
    use crate::parsing::ast::Value;

    match rv {
        RuntimeValue::WeakInstance(h) => Value::WeakInstance(*h),
        RuntimeValue::Instance(instance) => instance.convert(runtime_value_to_ast_value),
        RuntimeValue::Int(i) => infer_int_value_type(*i),
        RuntimeValue::Float(f) => Value::F64(*f),
        RuntimeValue::String(s) => Value::Str(s.clone()),
        RuntimeValue::Bool(b) => Value::Bool(*b),
        RuntimeValue::Char(c) => Value::Char(*c),
        RuntimeValue::Null => Value::Null,
        RuntimeValue::Array(arr) => {
            let values: Vec<Value> = arr.iter().map(runtime_value_to_ast_value).collect();
            Value::Array(values)
        }
        RuntimeValue::Set(set_vals) => {
            let values: Vec<Value> = set_vals.iter().map(runtime_value_to_ast_value).collect();
            Value::Set(values)
        }
        RuntimeValue::Object(obj) => {
            if let Some(text) = crate::backends::common::builtins::instance_text(obj) {
                return shown_instance(text);
            }

            let mut map = crate::utils::collections::ObjectMap::default();
            for (k, v) in obj.iter() {
                map.insert(k.clone(), runtime_value_to_ast_value(v));
            }
            Value::Object(std::sync::Arc::new(map))
        }
        RuntimeValue::Tuple(tuple) => {
            let values: Vec<Value> = tuple.iter().map(runtime_value_to_ast_value).collect();
            Value::Tuple(values)
        }
        // For other types, convert to string representation
        RuntimeValue::BigInt(bi) => Value::Str(bi.to_string()),
        RuntimeValue::Promise(id) => Value::Str(format!("Promise({})", id)),
        RuntimeValue::Function(_) => {
            crate::backends::common::builtins::function_value::shown_function()
        }
        RuntimeValue::RawArray(_, values) | RuntimeValue::DynArray { data: values, .. } => {
            let converted: Vec<Value> = values.iter().map(runtime_value_to_ast_value).collect();
            Value::Array(converted)
        }
        // Fixed-width types
        RuntimeValue::U8(n) => Value::Number(*n as f64),
        RuntimeValue::U16(n) => Value::Number(*n as f64),
        RuntimeValue::U32(n) => Value::Number(*n as f64),
        RuntimeValue::U64(n) => Value::Number(*n as f64),
        RuntimeValue::U128(n) => Value::Number(*n as f64),
        RuntimeValue::I8(n) => Value::Number(*n as f64),
        RuntimeValue::I16(n) => Value::Number(*n as f64),
        RuntimeValue::I32(n) => Value::Number(*n as f64),
        RuntimeValue::I64(n) => Value::Number(*n as f64),
        RuntimeValue::I128(n) => Value::Number(*n as f64),
        RuntimeValue::F32(n) => Value::F32(*n),
        RuntimeValue::F64(n) => Value::F64(*n),
    }
}

/// Helper to convert RuntimeValue to simple string representation using unified formatting authority
fn value_to_simple_string(rv: &RuntimeValue) -> String {
    let ast_val = runtime_value_to_ast_value(rv);
    crate::execution::runtime_core::format::fmt(&ast_val)
}

/// Assert that condition is true, setting CURRENT_EXCEPTION on failure
#[unsafe(no_mangle)]
pub extern "C" fn jit_assert(cond_val: u64, cond_tag: i64, msg_val: u64, msg_tag: i64) -> u64 {
    let passed = match cond_tag {
        3 => cond_val != 0,
        0 => (cond_val as i64) != 0,
        1 => f64::from_bits(cond_val) != 0.0,
        _ => {
            let s = get_string_val_typed(cond_val, cond_tag);
            !s.is_empty() && s != "false"
        }
    };
    if !passed {
        let msg = (msg_val != 0).then(|| get_string_val_typed(msg_val, msg_tag));
        let err_msg = assertions::failed(msg.as_deref());
        CURRENT_EXCEPTION.with(|exc| {
            *exc.borrow_mut() = Some(RuntimeValue::String(err_msg));
        });
    }
    store_value(RuntimeValue::Null)
}

/// A compared value as the text of a failed assertion shows it.
fn compared(value: u64, tag: i64) -> String {
    let text = get_string_val_typed(value, tag);
    let is_text = tag == 2 || matches!(get_value(value), Some(RuntimeValue::String(_)));
    if is_text { format!("\"{text}\"") } else { text }
}

/// Assert that left == right, setting CURRENT_EXCEPTION on failure
#[unsafe(no_mangle)]
pub extern "C" fn jit_assert_eq(l_val: u64, l_tag: i64, r_val: u64, r_tag: i64) -> u64 {
    let eq = match (l_tag, r_tag) {
        (1, 1) => {
            let lf = f64::from_bits(l_val);
            let rf = f64::from_bits(r_val);
            (lf - rf).abs() < f64::EPSILON
        }
        (1, 0) => {
            let lf = f64::from_bits(l_val);
            (lf - (r_val as i64 as f64)).abs() < f64::EPSILON
        }
        (0, 1) => {
            let rf = f64::from_bits(r_val);
            ((l_val as i64 as f64) - rf).abs() < f64::EPSILON
        }
        (2, 2) => {
            let ls = get_string_val(l_val).unwrap_or_default();
            let rs = get_string_val(r_val).unwrap_or_default();
            ls == rs
        }
        (3, 3) => (l_val != 0) == (r_val != 0),
        (0, 0) => {
            let lv = if l_val >= HANDLE_TAG {
                get_value(l_val)
                    .and_then(|v| v.as_int())
                    .unwrap_or(l_val as i64)
            } else {
                l_val as i64
            };
            let rv = if r_val >= HANDLE_TAG {
                get_value(r_val)
                    .and_then(|v| v.as_int())
                    .unwrap_or(r_val as i64)
            } else {
                r_val as i64
            };
            lv == rv
        }
        (4, 0) => {
            if let Some(v) = get_value(l_val) {
                v.as_int() == Some(r_val as i64)
                    || v.as_float()
                        .is_some_and(|f| (f - (r_val as i64 as f64)).abs() < f64::EPSILON)
            } else {
                (l_val as i64) == (r_val as i64)
            }
        }
        (0, 4) => {
            if let Some(v) = get_value(r_val) {
                v.as_int() == Some(l_val as i64)
                    || v.as_float()
                        .is_some_and(|f| (f - (l_val as i64 as f64)).abs() < f64::EPSILON)
            } else {
                (l_val as i64) == (r_val as i64)
            }
        }
        (4, 2) => {
            if r_val == 0 {
                // r_val is null pointer (tag 2 Ptr/String)
                jit_is_null(l_val) != 0
            } else if let Some(s) = get_string_val(r_val) {
                if let Some(lv) = get_value(l_val) {
                    value_to_simple_string(&lv) == s
                } else {
                    get_string_val(l_val).is_some_and(|left| left == s)
                }
            } else {
                false
            }
        }
        (2, 4) => {
            if l_val == 0 {
                // l_val is null pointer (tag 2 Ptr/String)
                jit_is_null(r_val) != 0
            } else if let Some(s) = get_string_val(l_val) {
                if let Some(rv) = get_value(r_val) {
                    value_to_simple_string(&rv) == s
                } else {
                    get_string_val(r_val).is_some_and(|right| right == s)
                }
            } else {
                false
            }
        }
        (0, 2) => {
            if let Some(rs) = get_string_val(r_val) {
                if adesh_runtime::is_handle_tagged(l_val) {
                    get_value(l_val).is_some_and(|lv| value_to_simple_string(&lv) == rs)
                } else if let Some(ls) = get_string_val(l_val) {
                    ls == rs
                } else {
                    (l_val as i64).to_string() == rs
                }
            } else {
                false
            }
        }
        (2, 0) => {
            if let Some(ls) = get_string_val(l_val) {
                if adesh_runtime::is_handle_tagged(r_val) {
                    get_value(r_val).is_some_and(|rv| value_to_simple_string(&rv) == ls)
                } else if let Some(rs) = get_string_val(r_val) {
                    ls == rs
                } else {
                    (r_val as i64).to_string() == ls
                }
            } else {
                false
            }
        }
        _ => {
            let ls = get_string_val_typed(l_val, l_tag);
            let rs = get_string_val_typed(r_val, r_tag);
            ls == rs
        }
    };
    if !eq {
        let msg = assertions::not_equal(None, &compared(l_val, l_tag), &compared(r_val, r_tag));
        CURRENT_EXCEPTION.with(|exc| {
            *exc.borrow_mut() = Some(RuntimeValue::String(msg));
        });
    }
    store_value(RuntimeValue::Null)
}

/// Check if a value is null (0 or Null handle)
#[unsafe(no_mangle)]
pub extern "C" fn jit_is_null(val: u64) -> i64 {
    if val == 0 {
        return 1;
    }
    if val >= HANDLE_TAG {
        if let Some(RuntimeValue::Null) = get_value(val) {
            return 1;
        }
    }
    0
}

/// Assert that left != right, setting CURRENT_EXCEPTION on failure
#[unsafe(no_mangle)]
pub extern "C" fn jit_assert_ne(l_val: u64, l_tag: i64, r_val: u64, r_tag: i64) -> u64 {
    let eq = match (l_tag, r_tag) {
        (1, 1) => {
            let lf = f64::from_bits(l_val);
            let rf = f64::from_bits(r_val);
            (lf - rf).abs() < f64::EPSILON
        }
        (1, 0) => {
            let lf = f64::from_bits(l_val);
            (lf - (r_val as i64 as f64)).abs() < f64::EPSILON
        }
        (0, 1) => {
            let rf = f64::from_bits(r_val);
            ((l_val as i64 as f64) - rf).abs() < f64::EPSILON
        }
        (2, 2) => {
            let ls = get_string_val(l_val).unwrap_or_default();
            let rs = get_string_val(r_val).unwrap_or_default();
            ls == rs
        }
        (3, 3) => (l_val != 0) == (r_val != 0),
        (0, 0) => {
            let lv = if l_val >= HANDLE_TAG {
                get_value(l_val)
                    .and_then(|v| v.as_int())
                    .unwrap_or(l_val as i64)
            } else {
                l_val as i64
            };
            let rv = if r_val >= HANDLE_TAG {
                get_value(r_val)
                    .and_then(|v| v.as_int())
                    .unwrap_or(r_val as i64)
            } else {
                r_val as i64
            };
            lv == rv
        }
        (4, 0) => {
            if let Some(v) = get_value(l_val) {
                v.as_int() == Some(r_val as i64)
                    || v.as_float()
                        .is_some_and(|f| (f - (r_val as i64 as f64)).abs() < f64::EPSILON)
            } else {
                (l_val as i64) == (r_val as i64)
            }
        }
        (0, 4) => {
            if let Some(v) = get_value(r_val) {
                v.as_int() == Some(l_val as i64)
                    || v.as_float()
                        .is_some_and(|f| (f - (l_val as i64 as f64)).abs() < f64::EPSILON)
            } else {
                (l_val as i64) == (r_val as i64)
            }
        }
        (4, 2) => {
            if r_val == 0 {
                // r_val is null pointer (tag 2 Ptr/String)
                jit_is_null(l_val) != 0
            } else if let Some(s) = get_string_val(r_val) {
                if let Some(lv) = get_value(l_val) {
                    value_to_simple_string(&lv) == s
                } else {
                    false
                }
            } else {
                false
            }
        }
        (2, 4) => {
            if l_val == 0 {
                // l_val is null pointer (tag 2 Ptr/String)
                jit_is_null(r_val) != 0
            } else if let Some(s) = get_string_val(l_val) {
                if let Some(rv) = get_value(r_val) {
                    value_to_simple_string(&rv) == s
                } else {
                    false
                }
            } else {
                false
            }
        }
        (0, 2) => {
            if let Some(rs) = get_string_val(r_val) {
                if adesh_runtime::is_handle_tagged(l_val) {
                    get_value(l_val).is_some_and(|lv| value_to_simple_string(&lv) == rs)
                } else if let Some(ls) = get_string_val(l_val) {
                    ls == rs
                } else {
                    (l_val as i64).to_string() == rs
                }
            } else {
                false
            }
        }
        (2, 0) => {
            if let Some(ls) = get_string_val(l_val) {
                if adesh_runtime::is_handle_tagged(r_val) {
                    get_value(r_val).is_some_and(|rv| value_to_simple_string(&rv) == ls)
                } else if let Some(rs) = get_string_val(r_val) {
                    ls == rs
                } else {
                    (r_val as i64).to_string() == ls
                }
            } else {
                false
            }
        }
        _ => {
            let ls = get_string_val_typed(l_val, l_tag);
            let rs = get_string_val_typed(r_val, r_tag);
            ls == rs
        }
    };
    if eq {
        let msg = assertions::equal(None, &compared(l_val, l_tag));
        CURRENT_EXCEPTION.with(|exc| {
            *exc.borrow_mut() = Some(RuntimeValue::String(msg));
        });
    }
    store_value(RuntimeValue::Null)
}

/// jit_value_eq(a, b) - Dynamic `==` for operands where at least one side is
/// a runtime handle (optional chaining, indexing); scalars arrive pre-wrapped.
#[unsafe(no_mangle)]
pub extern "C" fn jit_value_eq(a: u64, b: u64) -> i64 {
    let va = unpack_jit_arg(a);
    let vb = unpack_jit_arg(b);
    crate::backends::common::builtins::comparison::runtime_values_equal(&va, &vb) as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_value_strict_eq(a: u64, b: u64) -> i64 {
    use crate::backends::common::builtins::comparison::{
        is_identity_value, runtime_values_strict_equal,
    };
    let va = unpack_jit_arg(a);
    let vb = unpack_jit_arg(b);
    if is_identity_value(&va) || is_identity_value(&vb) {
        (a == b) as i64
    } else {
        runtime_values_strict_equal(&va, &vb) as i64
    }
}

/// jit_str_eq(a, b) - Check string equality (handles vs pointers)
#[unsafe(no_mangle)]
pub extern "C" fn jit_str_eq(a: u64, b: u64) -> i64 {
    let sa = get_string_val(a);
    let sb = get_string_val(b);
    match (sa, sb) {
        (Some(sa), Some(sb)) => {
            if sa == sb {
                1
            } else {
                0
            }
        }
        (None, None) => {
            if a == b {
                1
            } else {
                0
            }
        }
        _ => {
            if a == b {
                1
            } else {
                0
            }
        }
    }
}

/// JIT C-ABI wrapper for input()
#[unsafe(no_mangle)]
pub extern "C" fn jit_runtime_input(prompt_handle_or_ptr: u64, opts_handle: u64) -> u64 {
    let prompt = get_string_val(prompt_handle_or_ptr).unwrap_or_default();
    let opts = get_value(opts_handle);
    let mut args = vec![RuntimeValue::String(prompt)];
    if let Some(opt_val) = opts {
        args.push(opt_val);
    }
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get("input") {
        func(&args)
    } else {
        RuntimeValue::Null
    };
    store_value(res)
}

/// JIT C-ABI wrapper for generic typed input<T>()
#[unsafe(no_mangle)]
pub extern "C" fn jit_runtime_input_generic(
    prompt_handle_or_ptr: u64,
    opts_handle: u64,
    type_name_ptr: *const c_char,
) -> u64 {
    let prompt = get_string_val(prompt_handle_or_ptr).unwrap_or_default();
    let opts = get_value(opts_handle);
    let mut args = vec![RuntimeValue::String(prompt)];
    if let Some(opt_val) = opts {
        args.push(opt_val);
    }
    if !type_name_ptr.is_null() {
        if let Ok(type_name) = unsafe { CStr::from_ptr(type_name_ptr).to_str() } {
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
    store_value(res)
}

pub fn ast_value_to_runtime_value(v: &crate::parsing::ast::Value) -> RuntimeValue {
    use crate::parsing::ast::Value;
    match v {
        Value::Number(n) if n.fract() == 0.0 && n.abs() <= i64::MAX as f64 => {
            // Prefer Int for integral Numbers so print/unbox match interpreter.
            RuntimeValue::Int(*n as i64)
        }
        Value::Number(n) => RuntimeValue::Float(*n),
        Value::I64(n) => RuntimeValue::Int(*n),
        Value::U64(n) => RuntimeValue::U64(*n),
        Value::U8(n) => RuntimeValue::Int(*n as i64),
        Value::U16(n) => RuntimeValue::Int(*n as i64),
        Value::U32(n) => RuntimeValue::Int(*n as i64),
        Value::U128(n) => RuntimeValue::U128(*n),
        Value::I8(n) => RuntimeValue::Int(*n as i64),
        Value::I16(n) => RuntimeValue::Int(*n as i64),
        Value::I32(n) => RuntimeValue::Int(*n as i64),
        Value::I128(n) => RuntimeValue::I128(*n),
        Value::F32(n) => RuntimeValue::F32(*n),
        Value::F64(n) => RuntimeValue::F64(*n),
        Value::Bool(b) => RuntimeValue::Bool(*b),
        Value::Char(c) => RuntimeValue::Char(*c),
        Value::Str(s) => RuntimeValue::String(s.clone()),
        Value::Null => RuntimeValue::Null,
        Value::BigInt(bi) => RuntimeValue::BigInt(bi.clone()),
        Value::Tuple(t) => RuntimeValue::Tuple(t.iter().map(ast_value_to_runtime_value).collect()),
        Value::Set(s) => RuntimeValue::Set(s.iter().map(ast_value_to_runtime_value).collect()),
        Value::WeakInstance(h) => RuntimeValue::WeakInstance(*h),
        Value::Object(m) => {
            let mut map: crate::utils::collections::ObjectMap<RuntimeValue> =
                crate::utils::collections::ObjectMap::default();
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
        Value::DynArray(da) => RuntimeValue::DynArray {
            data: da.data.iter().map(ast_value_to_runtime_value).collect(),
            element_type: da.concrete_type.clone(),
            concrete_type: da.concrete_type.clone(),
            tracked_capacity: Some(da.tracked_capacity),
        },
        Value::RawArray(ty, a) => RuntimeValue::RawArray(
            ty.clone(),
            a.iter().map(ast_value_to_runtime_value).collect(),
        ),
        Value::Promise(id) => RuntimeValue::Promise(*id),
        // Functions/closures/enums stay Null at the RV layer; callers that need
        // NativeFn identity must use store_prebound_value / JIT_NATIVE_MODULES.
        _ => RuntimeValue::Null,
    }
}

fn unpack_jit_arg(raw: u64) -> RuntimeValue {
    if raw >= HANDLE_TAG {
        if let Some(val) = get_value(raw) {
            return val;
        }
    }
    if raw > 0x10000 {
        if let Some(s) = get_string_val(raw) {
            return RuntimeValue::String(s);
        }
    }
    if crate::execution::arc_bridge::is_arc_handle(raw) {
        if let Ok(guard) = crate::execution::arc_bridge::arc_manager().lock() {
            if let Ok(v) = guard.get_value(raw) {
                return ast_value_to_runtime_value(&v);
            }
        }
    }
    RuntimeValue::Int(raw as i64)
}

/// JIT C-ABI wrapper for input.* methods
#[unsafe(no_mangle)]
pub extern "C" fn jit_runtime_call_input_builtin(
    method_name_ptr: *const c_char,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    argc: u64,
) -> u64 {
    if method_name_ptr.is_null() {
        return store_value(RuntimeValue::Null);
    }
    let method_name = match unsafe { CStr::from_ptr(method_name_ptr).to_str() } {
        Ok(s) => s,
        Err(_) => return store_value(RuntimeValue::Null),
    };

    let raw_args = [a0, a1, a2, a3, a4];
    let count = (argc as usize).min(5);
    let mut args = Vec::with_capacity(count);
    for i in 0..count {
        args.push(unpack_jit_arg(raw_args[i]));
    }

    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get(method_name) {
        func(&args)
    } else {
        let prefixed = if method_name.starts_with("input.") {
            method_name.to_string()
        } else {
            format!("input.{}", method_name)
        };
        if let Some(func) = registry.get(&prefixed) {
            func(&args)
        } else {
            RuntimeValue::Null
        }
    };
    store_value(res)
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_runtime_input_method(
    method_name_ptr: *const c_char,
    arg0: u64,
    arg1: u64,
    arg2: u64,
) -> u64 {
    jit_runtime_call_input_builtin(method_name_ptr, arg0, arg1, arg2, 0, 0, 3)
}

// ============================================================================
// Exception Handling Bridge
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn jit_has_exception() -> i64 {
    crate::backends::common::builtins::CURRENT_EXCEPTION
        .with(|exc| if exc.borrow().is_some() { 1 } else { 0 })
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_get_exception() -> u64 {
    crate::backends::common::builtins::CURRENT_EXCEPTION.with(|exc| {
        if let Some(val) = exc.borrow().clone() {
            store_value(val)
        } else {
            store_value(RuntimeValue::Null)
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_clear_exception() -> i64 {
    // Dropping it can run a destructor.
    let _before =
        crate::backends::common::builtins::CURRENT_EXCEPTION.with(|exc| exc.borrow_mut().take());
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_throw(val_handle: u64) -> i64 {
    let val = element_word(val_handle);
    // The caller gave its owner of an instance away.
    jit_release_instance(val_handle);
    let _before = crate::backends::common::builtins::CURRENT_EXCEPTION
        .with(|exc| exc.borrow_mut().replace(val));
    0
}

// ============================================================================
// Array and Collection Builtins
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn jit_array_to_dynamic(arr_handle: u64, type_handle_or_ptr: u64, cap: i64) -> u64 {
    let arr = unpack_jit_arg(arr_handle);
    let type_str = get_string_val(type_handle_or_ptr).unwrap_or_default();
    let res = crate::backends::common::builtins::objects::runtime_array_to_dynamic(&[
        arr,
        RuntimeValue::String(type_str),
        RuntimeValue::Int(cap),
    ]);
    update_value(arr_handle, res);
    arr_handle
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_array_to_fixed(arr_handle: u64, type_handle_or_ptr: u64, cap: i64) -> u64 {
    let arr = unpack_jit_arg(arr_handle);
    let type_str = get_string_val(type_handle_or_ptr).unwrap_or_default();
    let res = crate::backends::common::builtins::objects::runtime_array_to_fixed(&[
        arr,
        RuntimeValue::String(type_str),
        RuntimeValue::Int(cap),
    ]);
    update_value(arr_handle, res);
    arr_handle
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_array_to_fixed_raw(
    arr_handle: u64,
    type_handle_or_ptr: u64,
    cap: i64,
) -> u64 {
    let arr = unpack_jit_arg(arr_handle);
    let type_str = get_string_val(type_handle_or_ptr).unwrap_or_default();
    let res = crate::backends::common::builtins::objects::runtime_array_to_fixed_raw(&[
        arr,
        RuntimeValue::String(type_str),
        RuntimeValue::Int(cap),
    ]);
    update_value(arr_handle, res);
    arr_handle
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_array_to_raw(arr_handle: u64, type_handle_or_ptr: u64) -> u64 {
    let arr = unpack_jit_arg(arr_handle);
    let type_str = get_string_val(type_handle_or_ptr).unwrap_or_default();
    let res = crate::backends::common::builtins::objects::runtime_array_to_raw(&[
        arr,
        RuntimeValue::String(type_str),
    ]);
    update_value(arr_handle, res);
    arr_handle
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_set_index(arr_handle: u64, idx: i64, val_handle: u64) -> u64 {
    let idx_u = idx as u64;
    // Object / map keys arrive as string handles (same as `jit_get_index`).
    // Treating them as raw i64 indices made `obj["k"] = v` wipe the object.
    let index_val = if adesh_runtime::is_handle_tagged(idx_u) {
        unpack_jit_arg(idx_u)
    } else if let Some(s) = get_string_val(idx_u) {
        RuntimeValue::String(s)
    } else {
        RuntimeValue::Int(idx)
    };

    use crate::backends::common::builtins::arrays::{set_array_error, try_set_index};
    let val = element_word(val_handle);
    // In place when the container is a live handle, so its identity is stable.
    let in_place = adesh_runtime::is_handle_tagged(arr_handle)
        .then(|| with_value_mut(arr_handle, |c| try_set_index(c, &index_val, val.clone())))
        .flatten();
    let (result, handle) = match in_place {
        Some(result) => (result, arr_handle),
        None if is_raw_block(arr_handle) => {
            return jit_ptr_set_index(arr_handle, idx, val_handle);
        }
        None => {
            let mut container = unpack_jit_arg(arr_handle);
            let result = try_set_index(&mut container, &index_val, val);
            (result, store_value(container))
        }
    };
    if let Err(message) = result {
        set_array_error(&message);
    } else {
        // A displaced element can run user code. Leave the table first.
        destroy_unowned();
    }
    handle
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_get_index(arr_handle: u64, idx: i64) -> u64 {
    let idx_u = idx as u64;
    // Object / map keys arrive as string handles (or const C-string pointers),
    // not raw i64 indices. Preserve them so `obj["k"]` matches the interpreter.
    let index_val = if adesh_runtime::is_handle_tagged(idx_u) {
        unpack_jit_arg(idx_u)
    } else if let Some(s) = get_string_val(idx_u) {
        RuntimeValue::String(s)
    } else {
        RuntimeValue::Int(idx)
    };

    // O(1) in-place borrow fast path for non-negative array indices (zero Vec clone).
    if adesh_runtime::is_handle_tagged(arr_handle)
        && let RuntimeValue::Int(i) = &index_val
        && *i >= 0
    {
        if let Some(Some(elem)) = with_value_ref(arr_handle, |arr_val| {
            if let RuntimeValue::Array(items) = arr_val {
                items.get(*i as usize).cloned()
            } else {
                None
            }
        }) {
            // Return a handle (not a raw integer) so that `typeof arr[i]`,
            // `sizeof(arr[i])`, etc. see the proper RuntimeValue type instead
            // of inferring from the raw value range. Arithmetic/comparison
            // unwraps handles via `jit_unwrap_i64` in the compiler.
            return store_value(elem);
        }
    }
    if is_raw_block(arr_handle) {
        return jit_ptr_get_index(arr_handle, idx);
    }
    let arr = unpack_jit_arg(arr_handle);
    let res = crate::backends::common::builtins::arrays::runtime_get_index(&[arr, index_val]);
    store_value(res)
}

// ============================================================================
// Raw pointer bridge (validated shared heap)
//
// Raw pointers in this JIT live on the same validated shared heap the
// interpreter and the other JIT paths use (`backends::unsafe_heap`):
// allocations are handles with size/elem_size/owner metadata, loads and
// stores are bounds-checked element accesses, and `free` detects
// double-free and use-after-free. Pointer indexing must never silently
// read or write the wrong memory, so every violation raises a pending
// exception that the next `__has_exception` check turns into a loud trap.
// ============================================================================

/// Set a pending runtime exception consumed by the next `__has_exception`
/// check. This is the loud-failure channel for bridge-level violations.
fn set_bridge_error(msg: String) {
    crate::backends::common::builtins::CURRENT_EXCEPTION.with(|exc| {
        *exc.borrow_mut() = Some(RuntimeValue::String(msg));
    });
}

/// Allocate raw memory on the validated shared heap (byte elements),
/// mirroring the interpreter's `alloc`. Returns the heap handle; on
/// failure raises a pending exception and returns 0.
#[unsafe(no_mangle)]
pub extern "C" fn jit_alloc(size: i64) -> u64 {
    if size < 0 {
        set_bridge_error("alloc size must be non-negative".to_string());
        return 0;
    }
    match crate::backends::unsafe_heap::alloc_typed(size as usize, 1) {
        Ok(ptr) => ptr,
        Err(e) => {
            set_bridge_error(format!("alloc failed: {}", e));
            0
        }
    }
}

/// Allocate raw memory with element-size metadata, mirroring the
/// interpreter's typed allocations. `size` is total bytes.
#[unsafe(no_mangle)]
pub extern "C" fn jit_alloc_typed(size: i64, elem_size: i64) -> u64 {
    if size < 0 {
        set_bridge_error("alloc size must be non-negative".to_string());
        return 0;
    }
    if elem_size <= 0 {
        set_bridge_error("alloc element size must be positive".to_string());
        return 0;
    }
    match crate::backends::unsafe_heap::alloc_typed(size as usize, elem_size as usize) {
        Ok(ptr) => ptr,
        Err(e) => {
            set_bridge_error(format!("alloc failed: {}", e));
            0
        }
    }
}

/// Free a validated-heap pointer. Loudly rejects double-free,
/// use-after-free and foreign pointers via a pending exception.
#[unsafe(no_mangle)]
pub extern "C" fn jit_free(ptr: u64) -> i64 {
    match crate::backends::unsafe_heap::free(ptr) {
        Ok(()) => 0,
        Err(e) => {
            set_bridge_error(format!("free failed: {}", e));
            -1
        }
    }
}

/// Element-based typed load for `PtrLoad`: reads `elem_size` bytes at
/// element `index` (address = base + index * elem_size) and returns them
/// as a little-endian i64. Mirrors the interpreter's validated semantics.
#[unsafe(no_mangle)]
pub extern "C" fn jit_load_typed(ptr: u64, index: i64) -> i64 {
    match pointer_load_typed(ptr, index) {
        Ok(v) => v,
        Err(e) => {
            set_bridge_error(format!("pointer load failed: {}", e));
            0
        }
    }
}

/// Element-based typed store for `PtrStore`: stores the low `elem_size`
/// bytes of `value` (little-endian) at element `index`. Mirrors the
/// interpreter's validated semantics.
#[unsafe(no_mangle)]
pub extern "C" fn jit_store_typed(ptr: u64, index: i64, value: i64) -> i64 {
    match pointer_store_typed(ptr, index, value) {
        Ok(()) => 0,
        Err(e) => {
            set_bridge_error(format!("pointer store failed: {}", e));
            -1
        }
    }
}

/// `get_index` fast path for raw pointers: returns a handle wrapping the
/// loaded element so downstream builtins (print, arithmetic via unwrap)
/// keep operating in the managed-value world.
#[unsafe(no_mangle)]
pub extern "C" fn jit_ptr_get_index(ptr: u64, index: i64) -> u64 {
    match pointer_load_typed(ptr, index) {
        Ok(v) => store_value(RuntimeValue::Int(v)),
        Err(e) => {
            set_bridge_error(format!("pointer load failed: {}", e));
            store_value(RuntimeValue::Null)
        }
    }
}

/// `set_index` fast path for raw pointers: `value` may be a managed handle
/// or a raw integer. Element size comes from pointer metadata, exactly
/// like the interpreter (byte elements demand 0..255). Returns the pointer
/// so expression results keep referring to the buffer.
#[unsafe(no_mangle)]
pub extern "C" fn jit_ptr_set_index(ptr: u64, index: i64, value: u64) -> u64 {
    let val = if value >= HANDLE_TAG {
        unpack_jit_arg(value)
    } else {
        RuntimeValue::Int(value as i64)
    };
    let val_i64 = match runtime_value_as_i64(&val) {
        Some(v) => v,
        None => {
            set_bridge_error(format!(
                "pointer store requires a numeric value, got {}",
                runtime_value_type_name(&val)
            ));
            return ptr;
        }
    };
    match pointer_store_typed(ptr, index, val_i64) {
        Ok(()) => ptr,
        Err(e) => {
            set_bridge_error(format!("pointer store failed: {}", e));
            ptr
        }
    }
}

/// Unwrap a managed handle into a raw i64 for the shared raw-number
/// lowering (arithmetic, comparisons, conversions). Numeric values and
/// booleans convert; anything else raises a loud pending exception.
#[unsafe(no_mangle)]
pub extern "C" fn jit_unwrap_i64(handle: u64) -> i64 {
    if !adesh_runtime::is_handle_tagged(handle) {
        return handle as i64;
    }
    let val = get_value(handle).unwrap_or(RuntimeValue::Null);
    match runtime_value_as_i64(&val) {
        Some(v) => v,
        None => {
            set_bridge_error(format!(
                "operation requires a numeric value, got {}",
                runtime_value_type_name(&val)
            ));
            0
        }
    }
}

/// Low 64 bits of a boxed integer. A cast such as `1u128 as u8` wraps these
/// bits; the handle itself is not the number.
#[unsafe(no_mangle)]
pub extern "C" fn jit_unwrap_low64(handle: u64) -> i64 {
    if !adesh_runtime::is_handle_tagged(handle) {
        return handle as i64;
    }
    match get_value(handle).unwrap_or(RuntimeValue::Null) {
        RuntimeValue::U128(n) => n as u64 as i64,
        RuntimeValue::I128(n) => n as u64 as i64,
        RuntimeValue::BigInt(n) => {
            use num_traits::ToPrimitive;
            n.to_i64()
                .or_else(|| n.to_u64().map(|word| word as i64))
                .unwrap_or_else(|| {
                    let mask = num_bigint::BigInt::from(u64::MAX);
                    (&n & mask).to_u64().unwrap_or(0) as i64
                })
        }
        other => runtime_value_as_i64(&other).unwrap_or(0),
    }
}

/// Unwrap a managed handle to raw `i64` bits ONLY if it holds an integer
/// `RuntimeValue`; otherwise return `handle` unchanged (preserving String,
/// Object, Array, Float, Bool, etc. handles).
#[unsafe(no_mangle)]
pub extern "C" fn jit_unwrap_if_int(handle: u64) -> u64 {
    if !adesh_runtime::is_handle_tagged(handle) {
        return handle;
    }
    if let Some(val) = get_value(handle) {
        match val {
            RuntimeValue::Int(n) | RuntimeValue::I64(n) => return n as u64,
            RuntimeValue::U64(n) => return n,
            RuntimeValue::I32(n) => return (n as i64) as u64,
            RuntimeValue::I16(n) => return (n as i64) as u64,
            RuntimeValue::I8(n) => return (n as i64) as u64,
            RuntimeValue::U32(n) => return n as u64,
            RuntimeValue::U16(n) => return n as u64,
            RuntimeValue::U8(n) => return n as u64,
            _ => {}
        }
    }
    handle
}

/// What a parameter without a type gets for an object or text: an integer goes
/// without its handle, and a text with one, because the callee would take the
/// address of a literal for an integer.
#[unsafe(no_mangle)]
pub extern "C" fn jit_untyped_argument(word: u64) -> u64 {
    if adesh_runtime::is_handle_tagged(word) {
        return jit_unwrap_if_int(word);
    }
    match get_string_val(word) {
        Some(text) => store_value(RuntimeValue::String(text)),
        None => word,
    }
}

/// A word passed to, or returned from, a place without a static type.
/// Handles keep the type they already carry. A raw integer is boxed with the
/// narrowest type that holds its value, which is what `typeof` reports for an
/// unannotated integer.
#[unsafe(no_mangle)]
pub extern "C" fn jit_box_untyped_word(word: u64) -> u64 {
    if get_value(word).is_some() || adesh_runtime::is_handle_tagged(word) {
        return word;
    }
    if let Some(text) = get_string_val(word) {
        return store_value(RuntimeValue::String(text));
    }
    let n = word as i64;
    let boxed = if n >= 0 {
        if n <= u8::MAX as i64 {
            RuntimeValue::U8(n as u8)
        } else if n <= u16::MAX as i64 {
            RuntimeValue::U16(n as u16)
        } else if n <= u32::MAX as i64 {
            RuntimeValue::U32(n as u32)
        } else {
            RuntimeValue::U64(word)
        }
    } else if n >= i8::MIN as i64 {
        RuntimeValue::I8(n as i8)
    } else if n >= i16::MIN as i64 {
        RuntimeValue::I16(n as i16)
    } else if n >= i32::MIN as i64 {
        RuntimeValue::I32(n as i32)
    } else {
        RuntimeValue::I64(n)
    };
    store_value(boxed)
}

/// Unwrap a managed handle into a raw f64 for float lowering.
#[unsafe(no_mangle)]
pub extern "C" fn jit_unwrap_f64(handle: u64) -> f64 {
    if !adesh_runtime::is_handle_tagged(handle) {
        return handle as f64;
    }
    let val = get_value(handle).unwrap_or(RuntimeValue::Null);
    match val.as_float() {
        Some(f) => f,
        None => {
            set_bridge_error(format!(
                "operation requires a numeric value, got {}",
                runtime_value_type_name(&val)
            ));
            0.0
        }
    }
}

/// Best-effort integer view of a runtime value: numeric ints and booleans
/// convert, everything else is None.
/// `/` or `%` on two numbers. Two integers give an integer and reject a zero
/// divisor; with a float operand IEEE rules apply.
use crate::backends::common::builtins::{comparison, math};

/// The word for the result of an operator on two values of any type.
fn untyped_number(
    left: u64,
    right: u64,
    operation: impl FnOnce(&[RuntimeValue; 2]) -> Result<RuntimeValue, String>,
) -> u64 {
    let operands = [unpack_jit_arg(left), unpack_jit_arg(right)];
    // A character is a text, and no number to compute with.
    let is_joined = (operands.iter()).any(|v| matches!(v, RuntimeValue::String(_)));
    let character = operands.iter().find(|v| matches!(v, RuntimeValue::Char(_)));
    if let (false, Some(character)) = (is_joined, character) {
        set_pending_exception(format!("Expected number, got: '{}'", character.as_string()));
        return store_value(RuntimeValue::Null);
    }
    match operation(&operands) {
        // An integer is its own word, unless it looks like a handle.
        Ok(RuntimeValue::Int(number)) if (number as u64) >> 62 != 1 => number as u64,
        // No operator gives null for operands it can compute with.
        Ok(RuntimeValue::Null) => {
            let is_no_number = |v: &&RuntimeValue| match v {
                RuntimeValue::Null | RuntimeValue::String(_) => true,
                v => v.as_float().is_none(),
            };
            let operand = operands.iter().find(is_no_number).unwrap_or(&operands[1]);
            let shown = match operand {
                RuntimeValue::String(text) => format!("\"{text}\""),
                other => other.as_string(),
            };
            set_pending_exception(format!("Expected number, got: {shown}"));
            store_value(RuntimeValue::Null)
        }
        Ok(value) => store_value(value),
        Err(error) => {
            set_pending_exception(error);
            store_value(RuntimeValue::Null)
        }
    }
}

/// 1 if the comparison of two values of any type holds, else 0.
fn untyped_comparison(
    left: u64,
    right: u64,
    comparison: fn(&[RuntimeValue]) -> RuntimeValue,
) -> u64 {
    let holds = comparison(&[unpack_jit_arg(left), unpack_jit_arg(right)]);
    matches!(holds, RuntimeValue::Bool(true)) as u64
}

/// [`untyped_comparison`] for `<`, `<=`, `>` and `>=`, which need two numbers
/// or two texts.
fn untyped_order(left: u64, right: u64, comparison: fn(&[RuntimeValue]) -> RuntimeValue) -> u64 {
    let values = [unpack_jit_arg(left), unpack_jit_arg(right)];
    let is_text = |v: &RuntimeValue| matches!(v, RuntimeValue::String(_) | RuntimeValue::Char(_));
    let is_number = |v: &RuntimeValue| {
        !matches!(v, RuntimeValue::Null) && !is_text(v) && v.as_float().is_some()
    };
    if !values.iter().all(is_text) && !values.iter().all(is_number) {
        let [left, right] = values.each_ref().map(runtime_value_type_name);
        set_pending_exception(format!("cannot order {left} and {right}"));
        return 0;
    }
    matches!(comparison(&values), RuntimeValue::Bool(true)) as u64
}

fn wide_untyped(left: u64, right: u64) -> bool {
    matches!(
        unpack_jit_arg(left),
        RuntimeValue::U128(_) | RuntimeValue::I128(_)
    ) || matches!(
        unpack_jit_arg(right),
        RuntimeValue::U128(_) | RuntimeValue::I128(_)
    )
}

pub extern "C" fn jit_untyped_add(left: u64, right: u64) -> u64 {
    if wide_untyped(left, right) {
        return jit_wide_add(left, right);
    }
    untyped_number(left, right, |args| Ok(math::runtime_add(args)))
}

pub extern "C" fn jit_untyped_sub(left: u64, right: u64) -> u64 {
    if wide_untyped(left, right) {
        return jit_wide_sub(left, right);
    }
    untyped_number(left, right, |args| Ok(math::runtime_sub(args)))
}

pub extern "C" fn jit_untyped_mul(left: u64, right: u64) -> u64 {
    if wide_untyped(left, right) {
        return jit_wide_mul(left, right);
    }
    untyped_number(left, right, |args| Ok(math::runtime_mul(args)))
}

pub extern "C" fn jit_untyped_div(left: u64, right: u64) -> u64 {
    untyped_number(left, right, |[left, right]| {
        divide_dynamic(left, right, false)
    })
}

pub extern "C" fn jit_untyped_mod(left: u64, right: u64) -> u64 {
    untyped_number(left, right, |[left, right]| {
        divide_dynamic(left, right, true)
    })
}

pub extern "C" fn jit_untyped_lt(left: u64, right: u64) -> u64 {
    untyped_order(left, right, comparison::runtime_lt)
}

pub extern "C" fn jit_untyped_le(left: u64, right: u64) -> u64 {
    untyped_order(left, right, comparison::runtime_le)
}

pub extern "C" fn jit_untyped_gt(left: u64, right: u64) -> u64 {
    untyped_order(left, right, comparison::runtime_gt)
}

pub extern "C" fn jit_untyped_ge(left: u64, right: u64) -> u64 {
    untyped_order(left, right, comparison::runtime_ge)
}

pub extern "C" fn jit_untyped_eq(left: u64, right: u64) -> u64 {
    untyped_comparison(left, right, comparison::runtime_eq)
}

pub extern "C" fn jit_untyped_ne(left: u64, right: u64) -> u64 {
    untyped_comparison(left, right, comparison::runtime_ne)
}

fn divide_dynamic(
    left: &RuntimeValue,
    right: &RuntimeValue,
    remainder: bool,
) -> Result<RuntimeValue, String> {
    use num_bigint::BigInt;
    let integer = |value: &RuntimeValue| match value {
        RuntimeValue::BigInt(n) => Some(n.clone()),
        RuntimeValue::U64(n) => Some(BigInt::from(*n)),
        RuntimeValue::U128(n) => Some(BigInt::from(*n)),
        RuntimeValue::I128(n) => Some(BigInt::from(*n)),
        RuntimeValue::Float(_) | RuntimeValue::F32(_) | RuntimeValue::F64(_) => None,
        other => runtime_value_as_i64(other).map(BigInt::from),
    };
    if let (Some(a), Some(b)) = (integer(left), integer(right)) {
        if b == BigInt::from(0) {
            return Err("Division by zero".to_string());
        }
        let result = if remainder { a % b } else { a / b };
        return Ok(match i64::try_from(&result) {
            Ok(n) => RuntimeValue::Int(n),
            Err(_) => RuntimeValue::BigInt(result),
        });
    }
    match (left.as_float(), right.as_float()) {
        (Some(a), Some(b)) => Ok(RuntimeValue::Float(if remainder { a % b } else { a / b })),
        _ => Err(format!(
            "operation requires a numeric value, got {} and {}",
            runtime_value_type_name(left),
            runtime_value_type_name(right)
        )),
    }
}

fn runtime_value_as_i64(v: &RuntimeValue) -> Option<i64> {
    match v {
        RuntimeValue::Int(n) => Some(*n),
        RuntimeValue::I8(n) => Some(*n as i64),
        RuntimeValue::I16(n) => Some(*n as i64),
        RuntimeValue::I32(n) => Some(*n as i64),
        RuntimeValue::I64(n) => Some(*n),
        RuntimeValue::U8(n) => Some(*n as i64),
        RuntimeValue::U16(n) => Some(*n as i64),
        RuntimeValue::U32(n) => Some(*n as i64),
        RuntimeValue::U64(n) => Some(*n as i64),
        RuntimeValue::U128(n) => {
            if *n <= i64::MAX as u128 {
                Some(*n as i64)
            } else {
                None
            }
        }
        RuntimeValue::I128(n) => i64::try_from(*n).ok(),
        RuntimeValue::BigInt(n) => {
            use num_traits::ToPrimitive;
            n.to_i64().or_else(|| n.to_u64().map(|word| word as i64))
        }
        RuntimeValue::Bool(b) => Some(if *b { 1 } else { 0 }),
        RuntimeValue::Float(f) if f.fract() == 0.0 && f.is_finite() => Some(*f as i64),
        RuntimeValue::F32(f) if f.fract() == 0.0 && f.is_finite() => Some(*f as i64),
        _ => None,
    }
}

/// Human-readable type name used in loud error messages.
fn runtime_value_type_name(v: &RuntimeValue) -> &'static str {
    match v {
        RuntimeValue::Int(_)
        | RuntimeValue::I8(_)
        | RuntimeValue::I16(_)
        | RuntimeValue::I32(_)
        | RuntimeValue::I64(_) => "integer",
        RuntimeValue::U8(_)
        | RuntimeValue::U16(_)
        | RuntimeValue::U32(_)
        | RuntimeValue::U64(_)
        | RuntimeValue::U128(_) => "unsigned integer",
        RuntimeValue::Float(_) | RuntimeValue::F32(_) => "float",
        RuntimeValue::Bool(_) => "boolean",
        RuntimeValue::String(_) => "string",
        RuntimeValue::Array(_) | RuntimeValue::RawArray(..) | RuntimeValue::DynArray { .. } => {
            "array"
        }
        RuntimeValue::Object(_) => "object",
        RuntimeValue::Tuple(_) => "tuple",
        RuntimeValue::Null => "null",
        _ => "value",
    }
}

/// Whether `word` is a pointer that `alloc` returned and `free` did not end.
/// The compiler loses its type where it goes through a call.
fn is_raw_block(word: u64) -> bool {
    crate::backends::unsafe_heap::elem_size_of_ptr(word).is_ok()
}

/// An index that a variable without a static type holds comes as a handle. As a
/// number, a handle is far outside of any block.
fn pointer_index(index: i64) -> Result<usize, String> {
    let index = match index as u64 {
        word if adesh_runtime::is_handle_tagged(word) => {
            runtime_value_as_i64(&unpack_jit_arg(word))
                .ok_or_else(|| "pointer index must be a number".to_string())?
        }
        _ => index,
    };
    usize::try_from(index).map_err(|_| "index must be non-negative".to_string())
}

/// Validated element load shared by `jit_load_typed` and `jit_ptr_get_index`.
fn pointer_load_typed(ptr: u64, index: i64) -> Result<i64, String> {
    let bytes = crate::backends::unsafe_heap::load_typed(ptr, pointer_index(index)?)?;
    Ok(crate::backends::unsafe_heap::unpack_typed_bytes(&bytes))
}

/// Validated element store shared by `jit_store_typed` and `jit_ptr_set_index`.
/// Byte elements demand 0..255, wider elements take the bytes using the target endianness.
fn pointer_store_typed(ptr: u64, index: i64, value: i64) -> Result<(), String> {
    let idx = pointer_index(index)?;
    let elem_size = crate::backends::unsafe_heap::elem_size_of_ptr(ptr)?;
    if elem_size == 1 {
        if !(0..=255).contains(&value) {
            return Err(format!("value {} out of range for byte element", value));
        }
        crate::backends::unsafe_heap::store_u8(ptr, idx, value as u8)
    } else {
        let buf = crate::backends::unsafe_heap::pack_typed_val(value, elem_size);
        crate::backends::unsafe_heap::store_typed(ptr, idx, &buf)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_first(arr_handle: u64) -> u64 {
    let arr = unpack_jit_arg(arr_handle);
    let res = crate::backends::common::builtins::arrays::runtime_first(&[arr]);
    store_value(res)
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_last(arr_handle: u64) -> u64 {
    let arr = unpack_jit_arg(arr_handle);
    let res = crate::backends::common::builtins::arrays::runtime_last(&[arr]);
    store_value(res)
}

#[unsafe(no_mangle)]
/// `value.len()` and `value.length`: characters for a string.
pub extern "C" fn jit_length(handle: u64) -> i64 {
    let characters = |value: &RuntimeValue| match value {
        RuntimeValue::String(text) => Some(text.chars().count() as i64),
        _ => None,
    };
    if let Some(length) = with_value_ref(handle, characters).flatten() {
        length
    } else if adesh_runtime::is_handle_tagged(handle)
        || crate::execution::arc_bridge::is_arc_handle(handle)
    {
        jit_len(handle)
    } else {
        adesh_runtime::text_length(handle).unwrap_or_else(|| jit_len(handle))
    }
}

/// What [`adesh_runtime::native_abi::aot_to_number`] is to executables.
pub extern "C" fn jit_to_number(value: u64, how: u64) -> u64 {
    use adesh_runtime::RuntimeValue as Value;
    let held = unpack_jit_arg(value);
    let kind = how & !adesh_runtime::native_abi::RANGE_BOUND;
    // A float cast uses the whole integer. Reducing to 64 bits first turned
    // `9007199254740993n as f64` into the handle bits, and lost values past u64.
    if matches!(
        kind,
        adesh_runtime::words::kind::F64 | adesh_runtime::words::kind::F32
    ) && let Some(number) = held.as_float()
    {
        let bits = if kind == adesh_runtime::words::kind::F32 {
            f64::from(number as f32).to_bits()
        } else {
            number.to_bits()
        };
        return bits;
    }
    let number = match &held {
        RuntimeValue::Float(n) | RuntimeValue::F64(n) => Value::F64(*n),
        RuntimeValue::F32(n) => Value::F32(*n),
        RuntimeValue::Bool(b) => Value::Bool(*b),
        RuntimeValue::U64(n) => Value::U64(*n),
        // What does not fit in a word stays an error.
        RuntimeValue::BigInt(n) => match (i64::try_from(n), u64::try_from(n)) {
            (Ok(n), _) => Value::Int(n),
            (_, Ok(n)) => Value::U64(n),
            _ => Value::Null,
        },
        other => match runtime_value_as_i64(other) {
            Some(n) if !matches!(other, RuntimeValue::Char(_)) => Value::Int(n),
            _ => Value::Null,
        },
    };
    let converted = adesh_runtime::native_abi::converted_number(&number, how);
    // Singles are kept as doubles here.
    let converted = converted.map(|word| match how {
        adesh_runtime::words::kind::F32 => f64::from(f32::from_bits(word as u32)).to_bits(),
        _ => word,
    });
    converted.unwrap_or_else(|| {
        let shown = match &held {
            RuntimeValue::String(text) => format!("{text:?}"),
            other => other.as_string(),
        };
        set_pending_exception(format!("Expected number, got: {shown}"));
        0
    })
}

/// `target.name` where the name is the count of a container or a field, which
/// the value decides. `query` is one of [`adesh_runtime::native_abi::count`].
pub extern "C" fn jit_count_or_field(target: u64, name: u64, query: u64) -> u64 {
    use adesh_runtime::native_abi::count;
    let has_field = |held: &RuntimeValue| {
        !matches!(
            held,
            RuntimeValue::String(_)
                | RuntimeValue::Array(_)
                | RuntimeValue::RawArray(..)
                | RuntimeValue::DynArray { .. }
                | RuntimeValue::Tuple(_)
                | RuntimeValue::Set(_)
        )
    };
    let has_field = if adesh_runtime::is_handle_tagged(target) {
        with_value_ref(target, has_field)
            .unwrap_or(!crate::execution::arc_bridge::is_arc_handle(target))
    } else {
        has_field(&unpack_jit_arg(target))
    };
    let is_library_object =
        || JIT_NATIVE_MODULES.with(|modules| modules.borrow().contains_key(&target));
    if has_field && !is_library_object() {
        return jit_get_field(target, name);
    }
    (match query {
        count::CAPACITY => jit_capacity(target),
        count::METADATA_SIZE => jit_metadata_size(target),
        _ => jit_length(target),
    }) as u64
}

/// `len(value)`: bytes for a string.
pub extern "C" fn jit_len(arr_handle: u64) -> i64 {
    if let Some(len) = with_value_ref(arr_handle, |v| match v {
        RuntimeValue::Array(arr) => Some(arr.len() as i64),
        RuntimeValue::Tuple(tup) => Some(tup.len() as i64),
        RuntimeValue::Set(set) => Some(set.len() as i64),
        RuntimeValue::RawArray(_, arr) => Some(arr.len() as i64),
        RuntimeValue::DynArray { data, .. } => Some(data.len() as i64),
        RuntimeValue::String(s) => Some(s.len() as i64),
        _ => None,
    })
    .flatten()
    {
        return len;
    }
    // Literal string words need no owned RuntimeValue or UTF-8 copy.
    if arr_handle > 0x10000
        && !adesh_runtime::is_handle_tagged(arr_handle)
        && !crate::execution::arc_bridge::is_arc_handle(arr_handle)
    {
        if let Some(len) = adesh_runtime::try_cstr_abi_len(arr_handle) {
            return len as i64;
        }
    }
    // Library collections are objects whose members are their methods.
    let is_collection = JIT_NATIVE_MODULES.with(|mods| {
        matches!(
            mods.borrow().get(&arr_handle),
            Some(crate::parsing::ast::Value::Object(methods)) if methods.contains_key("len")
        )
    });
    if is_collection {
        let name = store_value(RuntimeValue::String("len".to_string()));
        let len = jit_unwrap_i64(jit_call_method(arr_handle, name, 0, 0, 0, 0, 0));
        remove_value(name);
        return len;
    }
    let arr = unpack_jit_arg(arr_handle);
    let res = crate::backends::common::builtins::arrays::runtime_len(&[arr]);
    match res {
        RuntimeValue::Int(n) => n,
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_capacity(arr_handle: u64) -> i64 {
    let arr = unpack_jit_arg(arr_handle);
    let res = crate::backends::common::builtins::arrays::runtime_capacity(&[arr]);
    match res {
        RuntimeValue::Int(n) => n,
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_metadata_size(arr_handle: u64) -> i64 {
    let arr = unpack_jit_arg(arr_handle);
    let res = crate::backends::common::builtins::arrays::runtime_metadata_size(&[arr]);
    match res {
        RuntimeValue::Int(n) => n,
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_push(arr_handle: u64, val_handle: u64) -> u64 {
    let arr = unpack_jit_arg(arr_handle);
    let val = element_word(val_handle);
    let res = crate::backends::common::builtins::arrays::runtime_push(&[arr, val]);
    update_value(arr_handle, res.clone());
    store_value(res)
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_pop(arr_handle: u64) -> u64 {
    let arr = unpack_jit_arg(arr_handle);
    let popped = match &arr {
        RuntimeValue::Array(items) | RuntimeValue::DynArray { data: items, .. } => {
            items.last().cloned().unwrap_or(RuntimeValue::Null)
        }
        _ => RuntimeValue::Null,
    };
    let res = crate::backends::common::builtins::arrays::runtime_pop(&[arr]);
    update_value(arr_handle, res);
    runtime_value_to_raw_or_handle(popped)
}

// ============================================================================
// Method and Builtin Dispatch
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn jit_call_method(
    obj_handle: u64,
    method_name_ptr_or_handle: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    argc: u64,
) -> u64 {
    let args = [a0, a1, a2, a3];
    let count = (argc as usize).min(args.len());
    call_method(obj_handle, method_name_ptr_or_handle, &args[..count])
}

/// [`jit_call_method`] with the `argc` arguments in memory at `args`.
///
/// # Safety
/// `args` must be valid for reads of `argc` words.
pub unsafe extern "C" fn jit_call_method_args(
    obj_handle: u64,
    method_name: u64,
    args: *const u64,
    argc: u64,
) -> u64 {
    // SAFETY: guaranteed by the caller.
    let args = unsafe { std::slice::from_raw_parts(args, argc as usize) };
    call_method(obj_handle, method_name, args)
}

fn call_method(obj_handle: u64, method_name_ptr_or_handle: u64, args: &[u64]) -> u64 {
    let argc = args.len();
    let argument = |at: usize| args.get(at).copied().unwrap_or(0);
    let [a0, a1] = [argument(0), argument(1)];
    let method_name = if let Some(s) = get_string_val(method_name_ptr_or_handle) {
        s
    } else {
        return store_value(RuntimeValue::Null);
    };

    let weak_op = if adesh_runtime::weak_instance::is_operation(&method_name) {
        Some(method_name.as_str())
    } else if argc == 0 {
        adesh_runtime::weak_instance::operation_for(&method_name).filter(|_| {
            crate::backends::common::builtins::weak_instance::is_observer(
                obj_handle,
                &JIT_INSTANCES,
            )
        })
    } else {
        None
    };
    if let Some(weak_op) = weak_op {
        use crate::backends::common::builtins::weak_instance::{Outcome, call};
        let is_live = |handle: u64| {
            with_value_ref(handle, is_class_instance) == Some(true)
                && !JIT_DESTROYING.with(|set| set.borrow().contains(&handle))
                && !JIT_OWNERS.with(|owners| owners.borrow().is_unowned(handle))
        };
        return match call(obj_handle, weak_op, &JIT_INSTANCES, is_live) {
            Outcome::Value(value) => store_value(value),
            Outcome::Word(word) => word,
            Outcome::Error(message) => {
                set_pending_exception(message);
                store_value(RuntimeValue::Null)
            }
        };
    }

    if let Some(crate::parsing::ast::Value::Object(methods)) =
        JIT_NATIVE_MODULES.with(|mods| mods.borrow().get(&obj_handle).cloned())
        && let Some(crate::parsing::ast::Value::Function(crate::parsing::ast::NativeFn(f))) =
            methods.get(&method_name)
    {
        let mut ast_args = Vec::with_capacity(argc);
        for &arg_handle in args {
            // Match `aot_std_call`: untyped Int must stay width-64 (I64/Number),
            // not shrink via `infer_int_value_type` (204 → U8 breaks rotate /
            // leading_zeros / bit_test on the `std` bit-intrinsic module).
            ast_args.push(jit_handle_to_ast_arg(arg_handle));
        }
        let mut env = crate::parsing::ast::NoopEnv;
        match f(&mut env, ast_args) {
            Ok(ret_val) => {
                // Prefer Int/Bool over tight U8/U16 so print stays stable
                // (same policy as aot_std_call).
                if !value_contains_native_fn(&ret_val) {
                    let rv = match &ret_val {
                        crate::parsing::ast::Value::Number(n)
                            if n.fract() == 0.0 && n.abs() <= i64::MAX as f64 =>
                        {
                            RuntimeValue::Int(*n as i64)
                        }
                        crate::parsing::ast::Value::I64(n) => RuntimeValue::Int(*n),
                        crate::parsing::ast::Value::U8(n) => RuntimeValue::Int(*n as i64),
                        crate::parsing::ast::Value::U16(n) => RuntimeValue::Int(*n as i64),
                        crate::parsing::ast::Value::U32(n) => RuntimeValue::Int(*n as i64),
                        crate::parsing::ast::Value::I8(n) => RuntimeValue::Int(*n as i64),
                        crate::parsing::ast::Value::I16(n) => RuntimeValue::Int(*n as i64),
                        crate::parsing::ast::Value::I32(n) => RuntimeValue::Int(*n as i64),
                        crate::parsing::ast::Value::Bool(b) => RuntimeValue::Bool(*b),
                        other => ast_value_to_runtime_value(other),
                    };
                    return store_value(rv);
                }
                return store_prebound_value(&ret_val);
            }
            Err(e) => {
                set_pending_exception(e);
                return store_value(RuntimeValue::Null);
            }
        }
    }

    let obj = unpack_jit_arg(obj_handle);

    // Check if it is a user class object method with a JIT function pointer
    if let RuntimeValue::Object(ref _map) = obj {
        fn find_method_name(val: &RuntimeValue, name: &str) -> Option<String> {
            if let RuntimeValue::Object(m) = val {
                if let Some(field) = m.get(name) {
                    if let RuntimeValue::String(mangled) = field {
                        return Some(mangled.clone());
                    }
                }
                if let Some(proto) = m.get("__class__") {
                    if let Some(found) = find_method_name(proto, name) {
                        return Some(found);
                    }
                }
                if let Some(RuntimeValue::String(cls_name)) = m.get("name") {
                    let mangled = format!("{}_{}", clean_type_name(cls_name), name);
                    if JIT_FUNCTIONS.with(|funcs| funcs.borrow().contains_key(&mangled)) {
                        return Some(mangled);
                    }
                }
                // Struct/Enum instances carry `__struct` / `__enum` instead of
                // a `__class__` object; resolve via `{type}_{method}` mangling.
                if let Some(RuntimeValue::String(type_name)) =
                    m.get("__struct").or_else(|| m.get("__enum"))
                {
                    let mangled = format!("{}_{}", type_name, name);
                    return Some(mangled);
                }
                if let Some(parent) = m.get("__parent__") {
                    return find_method_name(parent, name);
                }
            }
            None
        }

        if let Some(mangled) = find_method_name(&obj, &method_name) {
            if let Some(function) = jit_function(&mangled) {
                let mut words = Vec::with_capacity(1 + argc);
                words.push(obj_handle);
                words.extend(args.iter().copied().map(bigint_argument));
                let result = function.call(&words);
                if with_value_ref(result, is_class_instance) == Some(true) {
                    return result;
                }
                // The result can be the address of a text or an integer.
                return store_value(unpack_jit_arg(result));
            }
        }
    }

    // `object.f(x)` calls the function that the object holds as `f`.
    if let RuntimeValue::Object(fields) = &obj
        && let Some(closure) = fields.get(&method_name).and_then(function_word)
    {
        return jit_call_closure(closure, args.as_ptr(), args.len());
    }

    // Native JIT lambdas are represented by their function-name string
    // pointer (or a `jit_make_closure` handle). Execute common array
    // callbacks here so elements convert back to the JIT's raw ABI.
    if matches!(
        method_name.as_str(),
        "map" | "filter" | "reduce" | "forEach" | "some" | "every" | "find" | "findIndex"
    ) {
        let callback = jit_callback(a0);
        let items = match &obj {
            RuntimeValue::Array(values)
            | RuntimeValue::Set(values)
            | RuntimeValue::Tuple(values)
            | RuntimeValue::RawArray(_, values) => Some(values.clone()),
            RuntimeValue::DynArray { data, .. } => Some(data.clone()),
            _ => None,
        };
        if let (Some(callback), Some(items)) = (callback, items) {
            if method_name == "reduce" {
                let (mut acc, start_idx) = if argc >= 2 {
                    (a1, 0usize)
                } else if let Some(first) = items.first() {
                    (runtime_value_to_raw_or_handle(first.clone()), 1usize)
                } else {
                    return store_value(RuntimeValue::Null);
                };
                for item in items.into_iter().skip(start_idx) {
                    let elem = runtime_value_to_raw_or_handle(item);
                    acc = callback.call(&[acc, elem]);
                    if jit_has_exception() != 0 {
                        return store_value(RuntimeValue::Null);
                    }
                }
                return if let Some(v) = get_value(acc) {
                    let _ = v;
                    acc
                } else {
                    store_value(RuntimeValue::Int(acc as i64))
                };
            }
            if method_name == "forEach" {
                for item in items {
                    let raw = runtime_value_to_raw_or_handle(item);
                    callback.call(&[raw]);
                    if jit_has_exception() != 0 {
                        break;
                    }
                }
                return store_value(RuntimeValue::Null);
            }
            if matches!(
                method_name.as_str(),
                "some" | "every" | "find" | "findIndex"
            ) {
                let every = method_name == "every";
                let mut found = None;
                for (index, item) in items.into_iter().enumerate() {
                    let raw = match &item {
                        RuntimeValue::Instance(instance) => instance.borrowed_handle(),
                        _ => runtime_value_to_raw_or_handle(item.clone()),
                    };
                    let result = callback.call(&[raw]);
                    if jit_has_exception() != 0 {
                        return store_value(RuntimeValue::Null);
                    }
                    if (jit_is_truthy(result) != 0) != every {
                        found = Some((index, item));
                        break;
                    }
                }
                return store_value(match method_name.as_str() {
                    "find" => found.map_or(RuntimeValue::Null, |(_, item)| item),
                    "findIndex" => RuntimeValue::Int(found.map_or(-1, |(index, _)| index as i64)),
                    _ => RuntimeValue::Bool(found.is_some() != every),
                });
            }
            let mut results = Vec::with_capacity(items.len());
            for item in items {
                let raw = match &item {
                    RuntimeValue::Instance(instance) => instance.borrowed_handle(),
                    _ => runtime_value_to_raw_or_handle(item.clone()),
                };
                let result = callback.call(&[raw]);
                if jit_has_exception() != 0 {
                    return store_value(RuntimeValue::Null);
                }
                if method_name == "map" {
                    results.push(match get_value(result) {
                        Some(value) if is_class_instance(&value) => element_word(result),
                        Some(value) => value,
                        None => RuntimeValue::Int(result as i64),
                    });
                } else if jit_is_truthy(result) != 0 {
                    results.push(item);
                }
            }
            return store_value(RuntimeValue::Array(results));
        }
    }

    // Build args list for runtime_call_method: [obj, method_name, arg0, arg1, ...]
    let raw_args = args;
    let count = argc;

    // Zero-arg method call on a plain data field (e.g. CommandResult.success /
    // stdoutText from Process.run) → return the field value. CallBuiltin stdlib
    // returns cannot carry NativeFn callables through the RuntimeValue bridge.
    if count == 0
        && let RuntimeValue::Object(ref map) = obj
        && let Some(field) = map.get(&method_name)
        && !matches!(field, RuntimeValue::Function(_) | RuntimeValue::Null)
    {
        return store_value(field.clone());
    }

    let mut obj = obj;
    if crate::backends::common::builtins::objects::lacks_method(&obj, &method_name) {
        set_pending_exception(format!("Unknown method: '{method_name}'"));
        return store_value(RuntimeValue::Null);
    }
    let index = (count > 0).then(|| unpack_jit_arg(raw_args[0]));
    if let Some(result) = crate::backends::common::builtins::arrays::pop_method(
        &mut obj,
        &method_name,
        index.as_ref(),
    ) {
        return match result {
            Ok(element) => {
                update_value(obj_handle, obj);
                store_value(element)
            }
            Err(message) => {
                set_pending_exception(message.to_string());
                store_value(RuntimeValue::Null)
            }
        };
    }

    let mut method_args = Vec::with_capacity(2 + count);
    method_args.push(obj);
    method_args.push(RuntimeValue::String(method_name.clone()));
    for i in 0..count {
        let raw = raw_args[i];
        if jit_callback(raw).is_some() {
            method_args.push(RuntimeValue::Int(register_jit_callback(raw) as i64));
        } else {
            method_args.push(element_word(raw));
        }
    }

    let res = crate::backends::common::builtins::objects::runtime_call_method(&method_args);
    if matches!(
        method_name.as_str(),
        "push"
            | "append"
            | "pop"
            | "shift"
            | "unshift"
            | "insert"
            | "remove"
            | "clear"
            | "extend"
            | "sort"
            | "reverse"
            | "array_to_dynamic"
            | "array_to_fixed"
            | "array_to_fixed_raw"
            | "array_to_raw"
    ) {
        update_value(obj_handle, res.clone());
    }
    // `__call_method` results are tracked as handles by the LIR compiler.
    // Keep that ABI consistent for scalar and null results too, otherwise a
    // large raw integer can be mistaken for a string pointer by handle-based
    // consumers such as `jit_print_value`.
    store_value(res)
}

/// Evaluate truthiness of a Cranelift JIT value or handle (`Bool(false)`,
/// `Null`, `Int(0)` handles must be falsy rather than non-zero handle IDs).
#[unsafe(no_mangle)]
pub extern "C" fn jit_is_truthy(val: u64) -> i64 {
    if let Some(rv) = get_value(val) {
        i64::from(rv.is_truthy())
    } else if val != 0 {
        1
    } else {
        0
    }
}

/// Look up a JIT-compiled function pointer by name. Used by call_indirect.
#[unsafe(no_mangle)]
pub extern "C" fn jit_lookup_func(name_ptr: *const c_char) -> *mut u8 {
    if name_ptr.is_null() {
        return std::ptr::null_mut();
    }
    let name = match adesh_runtime::try_cstr_abi_string(name_ptr as u64) {
        Some(s) => s,
        None => return std::ptr::null_mut(),
    };
    jit_function(&name).map_or(std::ptr::null_mut(), |function| function.code as *mut u8)
}

// Callback snapshots may outlive the registering thread. Each ARC
// capture is retained once, then released with its final snapshot.
#[derive(Clone, Default)]
struct JitCaptures {
    words: Vec<u64>,
    owners: Vec<std::sync::Arc<CapturedArc>>,
}

use crate::backends::common::lir::ArcCapture;

struct CapturedArc {
    handle: u64,
    kind: ArcCapture,
}

impl Drop for CapturedArc {
    fn drop(&mut self) {
        use crate::execution::arc_bridge;
        match self.kind {
            ArcCapture::Cell => adesh_runtime::aot_release_handle(self.handle),
            ArcCapture::Weak => {
                arc_bridge::adesh_rt_weak_drop(self.handle);
            }
            ArcCapture::Strong => {
                arc_bridge::adesh_rt_arc_drop(self.handle);
            }
        }
    }
}

extern "C" fn jit_own_capture(closure: u64, index: u64, kind: u64) -> u64 {
    use crate::execution::arc_bridge;
    JIT_CLOSURES.with(|closures| {
        let mut closures = closures.borrow_mut();
        let Some((_, captures)) = closures.get_mut(&closure) else {
            return 0;
        };
        let Some(&handle) = captures.words.get(index as usize) else {
            return 0;
        };
        let kind = if kind == ArcCapture::Cell as u64 {
            adesh_runtime::aot_retain_handle(handle);
            ArcCapture::Cell
        } else {
            if !arc_bridge::is_arc_handle(handle) {
                return 0;
            }
            let weak = kind == ArcCapture::Weak as u64;
            let owned = if weak {
                arc_bridge::adesh_rt_weak_clone(handle)
            } else {
                arc_bridge::adesh_rt_arc_clone(handle)
            };
            if owned == 0 {
                set_bridge_error("invalid ARC closure capture".to_owned());
                return 0;
            }
            if weak {
                ArcCapture::Weak
            } else {
                ArcCapture::Strong
            }
        };
        captures
            .owners
            .push(std::sync::Arc::new(CapturedArc { handle, kind }));
        handle
    })
}

thread_local! {
    // A separate set for each nested run. Local drops remove their entry.
    // Adesh JIT closures that escape keep their cell until the run ends.
    static ARC_CELLS: RefCell<Vec<FastMap<u64,bool>>> = const { RefCell::new(Vec::new()) };
}

pub(super) extern "C" fn jit_arc_cell_drop(handle: u64) -> u64 {
    let release = ARC_CELLS.with(|runs| {
        let mut runs = runs.borrow_mut();
        let Some(run) = runs.last_mut() else {
            return false;
        };
        if run.get(&handle) != Some(&false) {
            return false;
        }
        run.remove(&handle);
        true
    });
    if release {
        adesh_runtime::aot_release_handle(handle);
    }
    0
}

pub(super) extern "C" fn jit_arc_cell_keep(handle: u64) -> u64 {
    ARC_CELLS.with(|runs| {
        if let Some(kept) = runs
            .borrow_mut()
            .last_mut()
            .and_then(|run| run.get_mut(&handle))
        {
            *kept = true;
        }
    });
    handle
}

pub(super) extern "C" fn jit_arc_cell_new(word: u64, weak: u64) -> u64 {
    use crate::execution::arc_bridge::*;
    use adesh_runtime::arc_cell::ArcCell;
    let cell = if weak == 0 {
        ArcCell::new(word, false, adesh_rt_arc_clone, adesh_rt_arc_drop)
    } else {
        ArcCell::new(word, true, adesh_rt_weak_clone, adesh_rt_weak_drop)
    };
    let handle = adesh_runtime::aot_store_value(adesh_runtime::RuntimeValue::ArcCell(
        std::sync::Arc::new(cell),
    ));
    ARC_CELLS.with(|runs| {
        if let Some(run) = runs.borrow_mut().last_mut() {
            run.insert(handle, false);
        }
    });
    handle
}

static CLOSURE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Track the current execution's closure records, including nested runs.
/// Retained callback snapshots keep their own references.
pub(super) struct CaptureScope(u64);

impl CaptureScope {
    pub(super) fn enter() -> Self {
        ARC_CELLS.with(|runs| runs.borrow_mut().push(FastMap::default()));
        Self(CLOSURE_COUNTER.load(Ordering::Relaxed))
    }
}

impl Drop for CaptureScope {
    fn drop(&mut self) {
        JIT_CLOSURES.with(|closures| {
            let removed = closures
                .borrow_mut()
                .extract_if(|handle, (_, captures)| {
                    !captures.owners.is_empty() && (*handle & 0x0FFF_FFFF_FFFF_FFFF) >= self.0
                })
                .collect::<Vec<_>>();
            drop(removed);
        });
        let cells = ARC_CELLS.with(|runs| runs.borrow_mut().pop().unwrap_or_default());
        for handle in cells.into_keys() {
            adesh_runtime::aot_release_handle(handle);
        }
    }
}

/// Allocate a runtime closure handle holding a function name and captured values.
#[unsafe(no_mangle)]
pub extern "C" fn jit_make_closure(
    name_ptr: *const c_char,
    caps_ptr: *const u64,
    cap_count: usize,
) -> u64 {
    let name = match adesh_runtime::try_cstr_abi_string(name_ptr as u64) {
        Some(s) => s,
        None => {
            set_bridge_error("jit_make_closure received invalid function name pointer".to_string());
            return 0;
        }
    };
    let captures = if cap_count == 0 || caps_ptr.is_null() {
        Vec::new()
    } else {
        let bytes = cap_count.saturating_mul(std::mem::size_of::<u64>());
        if !adesh_runtime::is_readable_ptr_range(caps_ptr as *const u8, bytes) {
            set_bridge_error("jit_make_closure received unreadable capture array".to_string());
            return 0;
        }
        unsafe { std::slice::from_raw_parts(caps_ptr, cap_count) }.to_vec()
    };

    let id = CLOSURE_COUNTER.fetch_add(1, Ordering::Relaxed) & 0x0FFF_FFFF_FFFF_FFFF;
    let handle = HANDLE_TAG | (if id == 0 { 1 } else { id });
    JIT_CLOSURES.with(|closures| {
        closures.borrow_mut().insert(
            handle,
            (
                name,
                JitCaptures {
                    words: captures,
                    owners: Vec::new(),
                },
            ),
        );
    });
    handle
}

/// The closure of the function `name`, which captures nothing.
#[unsafe(no_mangle)]
pub extern "C" fn jit_function_value(name_ptr: *const c_char) -> u64 {
    let known = adesh_runtime::try_cstr_abi_string(name_ptr as u64)
        .and_then(|name| JIT_FUNCTION_VALUES.with(|values| values.borrow().get(&name).copied()));
    if let Some(closure) = known {
        return closure;
    }
    let closure = jit_make_closure(name_ptr, std::ptr::null(), 0);
    if let Some(name) = adesh_runtime::try_cstr_abi_string(name_ptr as u64) {
        JIT_FUNCTION_VALUES.with(|values| values.borrow_mut().insert(name, closure));
    }
    closure
}

/// Only typed captures are owned. Scalar words may look like handles.
#[unsafe(no_mangle)]
pub extern "C" fn jit_drop_closure(handle: u64) -> u64 {
    let removed = JIT_CLOSURES.with(|closures| closures.borrow_mut().remove(&handle));
    u64::from(removed.is_some())
}

/// Invoke either a closure handle (prepending captured values) or a plain function name pointer.
#[unsafe(no_mangle)]
pub extern "C" fn jit_call_closure(callee_val: u64, args_ptr: *const u64, arg_count: usize) -> u64 {
    let raw_call_args: &[u64] = if arg_count == 0 || args_ptr.is_null() {
        &[]
    } else {
        let bytes = arg_count.saturating_mul(std::mem::size_of::<u64>());
        if !adesh_runtime::is_readable_ptr_range(args_ptr as *const u8, bytes) {
            set_bridge_error("jit_call_closure received unreadable argument array".to_string());
            return 0;
        }
        unsafe { std::slice::from_raw_parts(args_ptr, arg_count) }
    };

    // Promise resolve/reject callbacks are `RuntimeValue::Function` handles
    // (`__resolve` / `__reject`), not JIT_CLOSURES entries. Route them through
    // `runtime_call_indirect` so `resolve(42)` settles the promise.
    if adesh_runtime::is_handle_tagged(callee_val)
        && with_value_ref(callee_val, |v| matches!(v, RuntimeValue::Function(_))) == Some(true)
    {
        let mut call_vals = Vec::with_capacity(1 + raw_call_args.len());
        call_vals.push(unpack_jit_arg(callee_val));
        for &raw in raw_call_args.iter() {
            call_vals.push(unpack_jit_arg(raw));
        }
        let registry = crate::backends::common::builtins::BuiltinRegistry::new();
        let res = if let Some(func) = registry.get("call_indirect") {
            func(&call_vals)
        } else {
            RuntimeValue::Null
        };
        return store_value(res);
    }

    let (func_name, captures) = if adesh_runtime::is_handle_tagged(callee_val) {
        match JIT_CLOSURES.with(|closures| closures.borrow().get(&callee_val).cloned()) {
            Some(entry) => entry,
            None => {
                set_bridge_error(format!(
                    "jit_call_closure called on unknown or non-closure handle {:#x}",
                    callee_val
                ));
                return 0;
            }
        }
    } else {
        match adesh_runtime::try_cstr_abi_string(callee_val) {
            Some(name) => (name, JitCaptures::default()),
            None => {
                set_bridge_error(
                    "jit_call_closure called on invalid function reference".to_string(),
                );
                return 0;
            }
        }
    };

    let Some(function) = jit_function(&func_name) else {
        set_bridge_error(format!("jit_call_closure could not resolve `{func_name}`"));
        return 0;
    };
    JitCallback { function, captures }.call(raw_call_args)
}

#[unsafe(no_mangle)]
pub extern "C" fn jit_call_builtin(
    name_ptr_or_handle: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    argc: u64,
) -> u64 {
    let name = if let Some(s) = get_string_val(name_ptr_or_handle) {
        s
    } else {
        return store_value(RuntimeValue::Null);
    };

    let raw_args = [a0, a1, a2, a3, a4];
    let count = (argc as usize).min(5);
    let mut args = Vec::with_capacity(count);
    for i in 0..count {
        args.push(unpack_jit_arg(raw_args[i]));
    }

    if let ("__dynamic_div" | "__dynamic_mod", [left, right]) = (name.as_str(), args.as_slice()) {
        return store_value(
            divide_dynamic(left, right, name == "__dynamic_mod").unwrap_or_else(|error| {
                set_pending_exception(error);
                RuntimeValue::Null
            }),
        );
    }
    let registry = crate::backends::common::builtins::BuiltinRegistry::new();
    let res = if let Some(func) = registry.get(&name) {
        func(&args)
    } else {
        match name.as_str() {
            "metadata_size" => {
                crate::backends::common::builtins::arrays::runtime_metadata_size(&args)
            }
            "capacity" => crate::backends::common::builtins::arrays::runtime_capacity(&args),
            "first" => crate::backends::common::builtins::arrays::runtime_first(&args),
            "last" => crate::backends::common::builtins::arrays::runtime_last(&args),
            "get_index" | "array_get" => {
                crate::backends::common::builtins::arrays::runtime_get_index(&args)
            }
            "set_index" => crate::backends::common::builtins::arrays::runtime_set_index(&args),
            "push" | "append" => crate::backends::common::builtins::arrays::runtime_push(&args),
            "pop" => crate::backends::common::builtins::arrays::runtime_pop(&args),
            "array_to_dynamic" => {
                crate::backends::common::builtins::objects::runtime_array_to_dynamic(&args)
            }
            "array_to_fixed" => {
                crate::backends::common::builtins::objects::runtime_array_to_fixed(&args)
            }
            "array_to_fixed_raw" => {
                crate::backends::common::builtins::objects::runtime_array_to_fixed_raw(&args)
            }
            "array_to_raw" => {
                crate::backends::common::builtins::objects::runtime_array_to_raw(&args)
            }
            _ => {
                // Check JIT_FUNCTIONS for user-defined functions (used by call_indirect).
                if let Some(function) = jit_function(&name) {
                    let result = function.call(&raw_args[..count]);
                    return store_value(unpack_jit_arg(result));
                }
                if let Some(stdlib_fn) = with_stdlib_registry(|reg| reg.get(&name)) {
                    let ast_args: Vec<crate::parsing::ast::Value> = raw_args[..count]
                        .iter()
                        .copied()
                        .map(jit_handle_to_ast_arg)
                        .collect();
                    let mut env = crate::parsing::ast::NoopEnv;
                    match stdlib_fn(&mut env, ast_args) {
                        Ok(ret_val) => return store_prebound_value(&ret_val),
                        Err(e) => {
                            set_pending_exception(e);
                            return store_value(RuntimeValue::Null);
                        }
                    }
                }
                // Parallel.forEach(start, end, lambda): ConstFunc args are
                // name pointers / closure handles — invoke via JIT ABI, not
                // the interpreter stdlib bridge (which sees them as strings).
                if name == "Parallel.forEach" {
                    if count >= 3 {
                        if let (Some(start), Some(end), Some(callback)) = (
                            jit_as_i64(&args[0]),
                            jit_as_i64(&args[1]),
                            jit_callback(raw_args[2]),
                        ) {
                            if start < end {
                                for i in start..end {
                                    callback.call(&[i as u64]);
                                }
                            }
                            return store_value(RuntimeValue::Null);
                        }
                    } else if count == 2 {
                        // Parallel.forEach(array, fn)
                        let items = match &args[0] {
                            RuntimeValue::Array(v)
                            | RuntimeValue::Set(v)
                            | RuntimeValue::Tuple(v)
                            | RuntimeValue::RawArray(_, v) => Some(v.clone()),
                            RuntimeValue::DynArray { data, .. } => Some(data.clone()),
                            _ => None,
                        };
                        if let (Some(items), Some(callback)) = (items, jit_callback(raw_args[1])) {
                            for item in items {
                                let raw = runtime_value_to_raw_or_handle(item);
                                callback.call(&[raw]);
                            }
                            return store_value(RuntimeValue::Null);
                        }
                    }
                }
                // Factory namespaces (Collections.*, …) are not flat registry
                // entries — route through the shared stdlib dispatcher.
                // Use `store_prebound_value` (not `store_value`) so the
                // original `ast::Value` (with `NativeFn` methods like
                // `pushBack`) is retained in `JIT_NATIVE_MODULES` for later
                // `jit_call_method` lookup.
                if name.contains('.') {
                    let (ns, method) = name.rsplit_once('.').unwrap_or((name.as_str(), ""));
                    let mut env = crate::parsing::ast::NoopEnv;
                    let factory = with_stdlib_registry(|reg| reg.get(ns));
                    if let Some(init) = factory {
                        match init(&mut env, vec![]) {
                            Ok(crate::parsing::ast::Value::Object(map)) => {
                                if let Some(crate::parsing::ast::Value::Function(
                                    crate::parsing::ast::NativeFn(native),
                                )) = map.get(method)
                                {
                                    let ast_args: Vec<crate::parsing::ast::Value> = raw_args
                                        [..count]
                                        .iter()
                                        .copied()
                                        .map(jit_handle_to_ast_arg)
                                        .collect();
                                    match native(&mut env, ast_args) {
                                        Ok(ret_val) => return store_prebound_value(&ret_val),
                                        Err(e) => {
                                            set_pending_exception(e);
                                            return store_value(RuntimeValue::Null);
                                        }
                                    }
                                }
                            }
                            Ok(_) | Err(_) => {}
                        }
                    }
                    if let Some(result) =
                        crate::backends::common::builtins::stdlib_bridge::call_stdlib_namespace_method(
                            ns, method, &args,
                        )
                    {
                        return match result {
                            Ok(ret_val) => store_prebound_value(&ret_val),
                            Err(e) => {
                                set_pending_exception(e);
                                store_value(RuntimeValue::Null)
                            }
                        };
                    }
                    set_pending_exception(format!("unsupported stdlib builtin '{name}'"));
                    return store_value(RuntimeValue::Null);
                }
                set_pending_exception(format!(
                    "unsupported runtime builtin '{}' in Cranelift JIT",
                    name
                ));
                RuntimeValue::Null
            }
        }
    };
    if matches!(
        name.as_str(),
        "push"
            | "append"
            | "pop"
            | "shift"
            | "unshift"
            | "insert"
            | "remove"
            | "clear"
            | "extend"
            | "set_index"
            | "array_to_dynamic"
            | "array_to_fixed"
            | "array_to_fixed_raw"
            | "array_to_raw"
    ) {
        update_value(a0, res.clone());
    }
    store_value(res)
}

/// Get all runtime bridge function pointers for registration with JIT
pub fn get_runtime_symbols() -> Vec<(&'static str, *const u8)> {
    vec![
        (
            "aot_float_mod_bits",
            adesh_runtime::native_abi::aot_float_mod_bits as *const u8,
        ),
        ("jit_runtime_input", jit_runtime_input as *const u8),
        (
            "jit_runtime_input_generic",
            jit_runtime_input_generic as *const u8,
        ),
        (
            "jit_runtime_input_method",
            jit_runtime_input_method as *const u8,
        ),
        (
            "jit_runtime_call_input_builtin",
            jit_runtime_call_input_builtin as *const u8,
        ),
        ("jit_clock", jit_clock as *const u8),
        ("jit_date_now", jit_date_now as *const u8),
        ("jit_lookup_func", jit_lookup_func as *const u8),
        ("jit_arc_cell_drop", jit_arc_cell_drop as *const u8),
        ("aot_arc_cell_new", jit_arc_cell_new as *const u8),
        (
            "aot_arc_cell_load",
            adesh_runtime::arc_cell::aot_arc_cell_load as *const u8,
        ),
        (
            "aot_arc_cell_copy",
            adesh_runtime::arc_cell::aot_arc_cell_copy as *const u8,
        ),
        (
            "aot_arc_cell_store",
            adesh_runtime::arc_cell::aot_arc_cell_store as *const u8,
        ),
        ("jit_own_capture", jit_own_capture as *const u8),
        ("jit_make_closure", jit_make_closure as *const u8),
        ("jit_drop_closure", jit_drop_closure as *const u8),
        ("jit_function_value", jit_function_value as *const u8),
        ("jit_call_closure", jit_call_closure as *const u8),
        ("jit_typeof", jit_typeof as *const u8),
        ("jit_sizeof_handle", jit_sizeof_handle as *const u8),
        ("jit_int_typeof", jit_int_typeof as *const u8),
        ("jit_int_sizeof", jit_int_sizeof as *const u8),
        ("jit_unbox_f64", jit_unbox_f64 as *const u8),
        ("jit_wrap_i64", jit_wrap_i64 as *const u8),
        ("jit_wrap_fixed_i64", jit_wrap_fixed_i64 as *const u8),
        ("jit_box_word", jit_box_word as *const u8),
        ("jit_wrap_i8", jit_wrap_i8 as *const u8),
        ("jit_wrap_i16", jit_wrap_i16 as *const u8),
        ("jit_wrap_i32", jit_wrap_i32 as *const u8),
        ("jit_wrap_u8", jit_wrap_u8 as *const u8),
        ("jit_wrap_u16", jit_wrap_u16 as *const u8),
        ("jit_wrap_u32", jit_wrap_u32 as *const u8),
        ("jit_wrap_u64", jit_wrap_u64 as *const u8),
        ("jit_wrap_u128", jit_wrap_u128 as *const u8),
        ("jit_wrap_i128", jit_wrap_i128 as *const u8),
        ("jit_make_u128", jit_make_u128 as *const u8),
        ("jit_make_i128", jit_make_i128 as *const u8),
        ("jit_wrap_f32", jit_wrap_f32 as *const u8),
        ("jit_wrap_f64", jit_wrap_f64 as *const u8),
        ("jit_wrap_bool", jit_wrap_bool as *const u8),
        ("jit_wrap_null", jit_wrap_null as *const u8),
        ("jit_wrap_char", jit_wrap_char as *const u8),
        ("jit_wrap_str", jit_wrap_str as *const u8),
        ("jit_char_from_str", jit_char_from_str as *const u8),
        ("jit_make_array", jit_make_array as *const u8),
        ("jit_array_to_cell", jit_array_to_cell as *const u8),
        (
            "jit_make_array_capacity",
            jit_make_array_capacity as *const u8,
        ),
        ("jit_make_array_spread", jit_make_array_spread as *const u8),
        ("jit_array_push_int", jit_array_push_int as *const u8),
        ("jit_array_push_i8", jit_array_push_i8 as *const u8),
        ("jit_array_push_i16", jit_array_push_i16 as *const u8),
        ("jit_array_push_i32", jit_array_push_i32 as *const u8),
        ("jit_array_push_i64", jit_array_push_i64 as *const u8),
        ("jit_array_push_u8", jit_array_push_u8 as *const u8),
        ("jit_array_push_u16", jit_array_push_u16 as *const u8),
        ("jit_array_push_u32", jit_array_push_u32 as *const u8),
        ("jit_array_push_u64", jit_array_push_u64 as *const u8),
        ("jit_array_push_float", jit_array_push_float as *const u8),
        ("jit_array_push_f32", jit_array_push_f32 as *const u8),
        ("jit_array_push_str", jit_array_push_str as *const u8),
        ("jit_array_push_bool", jit_array_push_bool as *const u8),
        ("jit_array_push_char", jit_array_push_char as *const u8),
        ("jit_array_push_null", jit_array_push_null as *const u8),
        ("jit_array_push_handle", jit_array_push_handle as *const u8),
        (
            "jit_make_set_from_array",
            jit_make_set_from_array as *const u8,
        ),
        ("jit_make_object", jit_make_object as *const u8),
        ("jit_object_spread", jit_object_spread as *const u8),
        ("jit_object_set_str", jit_object_set_str as *const u8),
        ("jit_object_set_int", jit_object_set_int as *const u8),
        ("jit_object_set_float", jit_object_set_float as *const u8),
        ("jit_object_set_bool", jit_object_set_bool as *const u8),
        ("jit_object_set_handle", jit_object_set_handle as *const u8),
        ("jit_object_has_key", jit_object_has_key as *const u8),
        ("jit_make_tuple", jit_make_tuple as *const u8),
        ("jit_tuple_push_int", jit_tuple_push_int as *const u8),
        ("jit_tuple_push_u8", jit_tuple_push_u8 as *const u8),
        ("jit_tuple_push_u16", jit_tuple_push_u16 as *const u8),
        ("jit_tuple_push_u32", jit_tuple_push_u32 as *const u8),
        ("jit_tuple_push_u64", jit_tuple_push_u64 as *const u8),
        ("jit_tuple_push_i8", jit_tuple_push_i8 as *const u8),
        ("jit_tuple_push_i16", jit_tuple_push_i16 as *const u8),
        ("jit_tuple_push_i32", jit_tuple_push_i32 as *const u8),
        ("jit_tuple_push_i64", jit_tuple_push_i64 as *const u8),
        ("jit_tuple_push_f32", jit_tuple_push_f32 as *const u8),
        ("jit_tuple_push_float", jit_tuple_push_float as *const u8),
        ("jit_tuple_push_str", jit_tuple_push_str as *const u8),
        ("jit_tuple_push_bool", jit_tuple_push_bool as *const u8),
        ("jit_tuple_push_null", jit_tuple_push_null as *const u8),
        ("jit_tuple_push_handle", jit_tuple_push_handle as *const u8),
        ("jit_free_handle", jit_free_handle as *const u8),
        ("jit_print_value", jit_print_value as *const u8),
        (
            "jit_print_with_options",
            jit_print_with_options as *const u8,
        ),
        (
            "jit_print_values_with_options",
            jit_print_values_with_options as *const u8,
        ),
        ("jit_print_i64", jit_print_i64 as *const u8),
        ("jit_print_u64", jit_print_u64 as *const u8),
        ("jit_print_bool", jit_print_bool as *const u8),
        ("jit_print_f64", jit_print_f64 as *const u8),
        ("jit_print_str_raw", jit_print_str_raw as *const u8),
        ("jit_print_object", jit_print_object as *const u8),
        ("jit_print_newline", jit_print_newline as *const u8),
        ("jit_print_space", jit_print_space as *const u8),
        (
            "jit_print_value_pretty",
            jit_print_value_pretty as *const u8,
        ),
        ("jit_value_to_string", jit_value_to_string as *const u8),
        (
            "jit_value_pretty_string",
            jit_value_pretty_string as *const u8,
        ),
        ("jit_free_string", jit_free_string as *const u8),
        ("jit_make_class_object", jit_make_class_object as *const u8),
        ("jit_set_class_name", jit_set_class_name as *const u8),
        ("jit_set_field", jit_set_field as *const u8),
        ("jit_set_literal_int", jit_set_literal_int as *const u8),
        ("jit_get_literal_field", jit_get_literal_field as *const u8),
        ("jit_get_field", jit_get_field as *const u8),
        ("jit_new_class", jit_new_class as *const u8),
        ("jit_finish_class", jit_finish_class as *const u8),
        (
            "jit_mark_parent_complete",
            jit_mark_parent_complete as *const u8,
        ),
        (
            "jit_abort_class_if_exception",
            jit_abort_class_if_exception as *const u8,
        ),
        ("jit_release_handle", jit_release_handle as *const u8),
        ("jit_release_upgraded", jit_release_upgraded as *const u8),
        ("jit_release_weak", jit_release_weak as *const u8),
        (
            "adesh_rt_stack_is_low",
            adesh_runtime::stack::adesh_rt_stack_is_low as *const u8,
        ),
        ("jit_retain_instance", jit_retain_instance as *const u8),
        ("jit_release_instance", jit_release_instance as *const u8),
        ("jit_struct_copy", jit_struct_copy as *const u8),
        ("jit_untyped_add", jit_untyped_add as *const u8),
        ("jit_untyped_sub", jit_untyped_sub as *const u8),
        ("jit_untyped_mul", jit_untyped_mul as *const u8),
        ("jit_untyped_div", jit_untyped_div as *const u8),
        ("jit_untyped_mod", jit_untyped_mod as *const u8),
        ("jit_untyped_lt", jit_untyped_lt as *const u8),
        ("jit_untyped_le", jit_untyped_le as *const u8),
        ("jit_untyped_gt", jit_untyped_gt as *const u8),
        ("jit_untyped_ge", jit_untyped_ge as *const u8),
        ("jit_untyped_eq", jit_untyped_eq as *const u8),
        ("jit_untyped_ne", jit_untyped_ne as *const u8),
        ("jit_new_class_arg", jit_new_class_arg as *const u8),
        ("jit_get_method", jit_get_method as *const u8),
        ("jit_parse_args", jit_parse_args as *const u8),
        ("jit_arg_get", jit_arg_get as *const u8),
        ("jit_arg_has", jit_arg_has as *const u8),
        ("jit_args_slice", jit_args_slice as *const u8),
        ("jit_args_join", jit_args_join as *const u8),
        ("jit_args_index_of", jit_args_index_of as *const u8),
        ("jit_str_eq", jit_str_eq as *const u8),
        ("jit_value_eq", jit_value_eq as *const u8),
        ("jit_value_strict_eq", jit_value_strict_eq as *const u8),
        ("jit_str_concat_typed", jit_str_concat_typed as *const u8),
        ("jit_to_string_typed", jit_to_string_typed as *const u8),
        ("jit_format_value", jit_format_value as *const u8),
        (
            "jit_format_value_typed",
            jit_format_value_typed as *const u8,
        ),
        ("jit_assert", jit_assert as *const u8),
        ("jit_assert_eq", jit_assert_eq as *const u8),
        ("jit_assert_ne", jit_assert_ne as *const u8),
        // Command-line argument functions
        ("jit_argc", jit_argc as *const u8),
        ("jit_argv", jit_argv as *const u8),
        ("jit_arg", jit_arg as *const u8),
        ("jit_exec_name", jit_exec_name as *const u8),
        ("jit_args_count", jit_args_count as *const u8),
        // Environment variable functions
        ("jit_env", jit_env as *const u8),
        ("jit_env_has", jit_env_has as *const u8),
        ("jit_env_all", jit_env_all as *const u8),
        ("jit_env_from_file", jit_env_from_file as *const u8),
        ("jit_env_runtime_get", jit_env_runtime_get as *const u8),
        ("jit_env_runtime_has", jit_env_runtime_has as *const u8),
        ("jit_env_runtime_all", jit_env_runtime_all as *const u8),
        ("jit_env_runtime_load", jit_env_runtime_load as *const u8),
        // Exception handling
        ("jit_has_exception", jit_has_exception as *const u8),
        ("jit_get_exception", jit_get_exception as *const u8),
        ("jit_clear_exception", jit_clear_exception as *const u8),
        ("jit_throw", jit_throw as *const u8),
        // Array & composite builtins
        ("jit_array_to_dynamic", jit_array_to_dynamic as *const u8),
        ("jit_array_to_fixed", jit_array_to_fixed as *const u8),
        (
            "jit_array_to_fixed_raw",
            jit_array_to_fixed_raw as *const u8,
        ),
        ("jit_array_to_raw", jit_array_to_raw as *const u8),
        ("jit_set_index", jit_set_index as *const u8),
        ("jit_get_index", jit_get_index as *const u8),
        // Validated raw-pointer bridge (shared unsafe heap)
        ("jit_alloc", jit_alloc as *const u8),
        ("jit_alloc_typed", jit_alloc_typed as *const u8),
        ("jit_free", jit_free as *const u8),
        ("jit_load_typed", jit_load_typed as *const u8),
        ("jit_store_typed", jit_store_typed as *const u8),
        ("jit_ptr_get_index", jit_ptr_get_index as *const u8),
        ("jit_ptr_set_index", jit_ptr_set_index as *const u8),
        ("jit_unwrap_i64", jit_unwrap_i64 as *const u8),
        ("jit_unwrap_low64", jit_unwrap_low64 as *const u8),
        ("jit_to_number", jit_to_number as *const u8),
        ("jit_count_or_field", jit_count_or_field as *const u8),
        ("jit_unwrap_if_int", jit_unwrap_if_int as *const u8),
        ("jit_untyped_argument", jit_untyped_argument as *const u8),
        ("jit_box_untyped_word", jit_box_untyped_word as *const u8),
        ("jit_bigint_low_word", jit_bigint_low_word as *const u8),
        ("jit_bigint_word", jit_bigint_word as *const u8),
        ("jit_bigint_misfits", jit_bigint_misfits as *const u8),
        (
            "aot_explicit_int_op",
            adesh_runtime::explicit_int::aot_explicit_int_op as *const u8,
        ),
        ("jit_unwrap_f64", jit_unwrap_f64 as *const u8),
        ("jit_bigint_from_str", jit_bigint_from_str as *const u8),
        ("jit_wide_add", jit_wide_add as *const u8),
        ("jit_wide_sub", jit_wide_sub as *const u8),
        ("jit_wide_mul", jit_wide_mul as *const u8),
        ("jit_bigint_add", jit_bigint_add as *const u8),
        ("jit_bigint_sub", jit_bigint_sub as *const u8),
        ("jit_bigint_mul", jit_bigint_mul as *const u8),
        ("jit_bigint_div", jit_bigint_div as *const u8),
        ("jit_bigint_mod", jit_bigint_mod as *const u8),
        ("jit_bigint_neg", jit_bigint_neg as *const u8),
        ("jit_bigint_cmp", jit_bigint_cmp as *const u8),
        ("jit_first", jit_first as *const u8),
        ("jit_last", jit_last as *const u8),
        ("jit_len", jit_len as *const u8),
        ("jit_length", jit_length as *const u8),
        ("jit_capacity", jit_capacity as *const u8),
        ("jit_metadata_size", jit_metadata_size as *const u8),
        ("jit_push", jit_push as *const u8),
        ("jit_pop", jit_pop as *const u8),
        // Unified method & builtin dispatch
        ("jit_call_method", jit_call_method as *const u8),
        ("jit_call_method_args", jit_call_method_args as *const u8),
        ("jit_is_truthy", jit_is_truthy as *const u8),
        ("jit_is_null", jit_is_null as *const u8),
        ("jit_call_builtin", jit_call_builtin as *const u8),
        ("jit_get_stdlib_module", jit_get_stdlib_module as *const u8),
        // LIR owned-Object drops emit `aot_release_handle`; Cranelift NJIT
        // resolves imports from this table (Adesh NJIT uses SymbolResolver).
        // Point at the in-process AOT handle-table free so ObjectResourceOwner
        // side-effects run with the same table as boxing helpers above.
        ("aot_release_handle", jit_release_handle as *const u8),
        (
            "aot_free_handle",
            crate::backends::aot::runtime_bridge::aot_free_handle as *const u8,
        ),
    ]
}

/// Native JIT and AOT share the same v2 value adapters.
pub use crate::backends::aot::runtime_bridge::{decode_v2, encode_v2};
