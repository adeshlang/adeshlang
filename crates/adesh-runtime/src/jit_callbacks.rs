//! Cranelift JIT callback bridge for HTTP Router and similar handlers.
//!
//! JIT closures are thread-local handles, not native code pointers. Router
//! dispatch calls `native_abi::call_callable`, which invokes the handler
//! installed here. The tag is distinct from interpreter callbacks so both
//! engines can run in one process.

use std::sync::atomic::{AtomicPtr, Ordering};

/// High-bit tag distinct from [`crate::interp_callbacks::INTERP_CALLBACK_TAG`].
pub const JIT_CALLBACK_TAG: u64 = 0x4A7E_C100_0000_0000;
const JIT_CALLBACK_MASK: u64 = 0xFFFF_FF00_0000_0000;
const JIT_CALLBACK_ID_MASK: u64 = 0x0000_00FF_FFFF_FFFF;

pub type JitCallbackHandler = fn(id: u32, args: &[i64]) -> u64;

static HANDLER: AtomicPtr<()> = AtomicPtr::new(std::ptr::null_mut());

/// Install (or replace) the Cranelift callback handler.
pub fn set_handler(handler: JitCallbackHandler) {
    HANDLER.store(handler as *mut (), Ordering::SeqCst);
}

/// Encode a callback table index as a tagged function pointer.
#[inline]
pub fn encode(id: u32) -> usize {
    let tagged = JIT_CALLBACK_TAG | (u64::from(id) & JIT_CALLBACK_ID_MASK);
    tagged as usize
}

/// Decode a tagged JIT callback id, if `fp` carries the tag.
#[inline]
pub fn decode(fp: usize) -> Option<u32> {
    let fp = fp as u64;
    if fp & JIT_CALLBACK_MASK == JIT_CALLBACK_TAG {
        Some((fp & JIT_CALLBACK_ID_MASK) as u32)
    } else {
        None
    }
}

/// Attempt to invoke a JIT callback. Returns `None` if `fp` is not tagged.
pub fn try_invoke(fp: usize, args: &[i64]) -> Option<u64> {
    let id = decode(fp)?;
    let ptr = HANDLER.load(Ordering::SeqCst);
    if ptr.is_null() {
        return Some(0);
    }
    // SAFETY: pointer was stored from a valid `JitCallbackHandler`.
    let handler: JitCallbackHandler = unsafe { std::mem::transmute(ptr) };
    Some(handler(id, args))
}
