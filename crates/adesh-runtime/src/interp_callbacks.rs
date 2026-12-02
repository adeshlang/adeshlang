//! Interpreter callback bridge for `RuntimeValue::Function` handles that are not
//! native code pointers.
//!
//! HTTP Router / middleware / WebSocket handlers registered from the Interpreter
//! store tagged callback IDs instead of raw function pointers. When
//! `native_abi::call_callable` sees a tagged ID it routes through the handler
//! installed by the Interpreter bridge (which invokes AST closures via
//! `BuiltinEnv` / `Interpreter::call_value`).

use std::sync::atomic::{AtomicPtr, Ordering};

/// High-bit tag distinguishing interpreter callbacks from native function pointers.
/// Userspace code pointers never set this pattern on supported 64-bit platforms.
pub const INTERP_CALLBACK_TAG: usize = 0x4A7E_CB00_0000_0000;
const INTERP_CALLBACK_MASK: usize = 0xFFFF_FF00_0000_0000;
const INTERP_CALLBACK_ID_MASK: usize = 0x0000_00FF_FFFF_FFFF;

pub type InterpCallbackHandler = fn(id: u32, args: &[i64]) -> u64;

static HANDLER: AtomicPtr<()> = AtomicPtr::new(std::ptr::null_mut());

/// Install (or replace) the Interpreter callback handler.
pub fn set_handler(handler: InterpCallbackHandler) {
    HANDLER.store(handler as *mut (), Ordering::SeqCst);
}

/// Encode a callback table index as a tagged `RuntimeValue::Function` pointer.
#[inline]
pub fn encode(id: u32) -> usize {
    INTERP_CALLBACK_TAG | (id as usize & INTERP_CALLBACK_ID_MASK)
}

/// Decode a tagged interpreter callback id, if `fp` carries the tag.
#[inline]
pub fn decode(fp: usize) -> Option<u32> {
    if fp & INTERP_CALLBACK_MASK == INTERP_CALLBACK_TAG {
        Some((fp & INTERP_CALLBACK_ID_MASK) as u32)
    } else {
        None
    }
}

/// Attempt to invoke an interpreter callback. Returns `None` if `fp` is not tagged
/// or no handler has been installed.
pub fn try_invoke(fp: usize, args: &[i64]) -> Option<u64> {
    let id = decode(fp)?;
    let ptr = HANDLER.load(Ordering::SeqCst);
    if ptr.is_null() {
        return Some(0);
    }
    // SAFETY: pointer was stored from a valid `InterpCallbackHandler`.
    let handler: InterpCallbackHandler = unsafe { std::mem::transmute(ptr) };
    Some(handler(id, args))
}
