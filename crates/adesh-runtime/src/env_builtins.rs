//! C ABI environment helpers the shipped `Env.adesh` class library calls.

use crate::{RuntimeValue, aot_store_value};
use crate::stream_io::arg_to_string;

#[unsafe(no_mangle)]
pub extern "C" fn envGet(name: u64, default: u64) -> u64 {
    crate::ffi_guard(|| {
        let key = arg_to_string(name);
        if let Some(slot) = overlay()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .cloned()
        {
            return match slot {
                Some(value) => aot_store_value(RuntimeValue::String(value)),
                None => default,
            };
        }
        match std::env::var(&key) {
            Ok(value) => aot_store_value(RuntimeValue::String(value)),
            Err(_) => default,
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn envHas(name: u64) -> u64 {
    crate::ffi_guard(|| {
        let key = arg_to_string(name);
        if let Some(slot) = overlay()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
        {
            return aot_store_value(RuntimeValue::Bool(slot.is_some()));
        }
        aot_store_value(RuntimeValue::Bool(std::env::var(&key).is_ok()))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn envSet(name: u64, value: u64) -> u64 {
    crate::ffi_guard(|| {
        let key = arg_to_string(name);
        let val = arg_to_string(value);
        if !key.is_empty() {
            // Process-local overlay. `set_var` is avoided so a compiled
            // program matches the interpreter's runtime environment map.
            overlay()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(key, Some(val));
        }
        aot_store_value(RuntimeValue::Null)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn envRemove(name: u64) -> u64 {
    crate::ffi_guard(|| {
        let key = arg_to_string(name);
        overlay()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key, None);
        aot_store_value(RuntimeValue::Null)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn envUnset(name: u64) -> u64 {
    envRemove(name)
}

pub(crate) fn overlay_set(key: String, value: Option<String>) {
    overlay()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, value);
}

pub(crate) fn overlay_get(key: &str) -> Option<Option<String>> {
    overlay()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .cloned()
}

fn overlay() -> &'static std::sync::Mutex<std::collections::BTreeMap<String, Option<String>>> {
    static OVERLAY: std::sync::OnceLock<
        std::sync::Mutex<std::collections::BTreeMap<String, Option<String>>>,
    > = std::sync::OnceLock::new();
    OVERLAY.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()))
}
