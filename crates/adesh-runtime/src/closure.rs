//! Closures that outlive the scope that made them.
//!
//! The environment of a closure is `[code, captures..]`. One that stays in its
//! scope is freed with that scope, and its word is the address. Any other is
//! the value of a handle, like text or an array, and is freed with the last
//! [`ClosureRef`].
//!
//! Dropping a `ClosureRef` releases captured values and can therefore run code
//! of the program; the rule of [`crate::instance`] about locks applies.

use crate::{RuntimeValue, aot_store_value, is_handle_tagged, native_abi, with_value};
use std::sync::Arc;

/// The environment, and which captures it owns: bit `i` for capture `i`.
struct Environment {
    address: usize,
    owned: u64,
}

impl Drop for Environment {
    fn drop(&mut self) {
        native_abi::unregister_native_closure(self.address as u64);
        let Some(size) = crate::forget_tracked(self.address) else {
            return;
        };
        let words = self.address as *mut u64;
        for capture in 0..(size / 8 - 1).min(63) {
            if self.owned >> capture & 1 == 1 {
                // SAFETY: the environment has `size` bytes, and this was its
                // last reference.
                crate::release_value(unsafe { words.add(capture + 1).read() });
            }
        }
        // SAFETY: made by `raw_malloc`, and no longer tracked by anyone else.
        unsafe { crate::wasm_alloc::raw_free(words.cast()) };
    }
}

#[derive(Clone)]
pub struct ClosureRef(Arc<Environment>);

impl ClosureRef {
    pub fn address(&self) -> usize {
        self.0.address
    }

    /// The address for someone who keeps it for an unknown time. The closure is
    /// never freed.
    pub(crate) fn leak(&self) -> usize {
        std::mem::forget(self.0.clone());
        self.0.address
    }
}

impl PartialEq for ClosureRef {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for ClosureRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<fn>")
    }
}

/// Make the closure at `address`, from `adesh_rt_alloc_closure`, a value that
/// owns the captures in `owned`. The caller owns the handle.
#[unsafe(no_mangle)]
pub extern "C" fn aot_own_closure(address: u64, owned: u64) -> u64 {
    aot_store_value(RuntimeValue::Closure(ClosureRef(Arc::new(Environment {
        address: address as usize,
        owned,
    }))))
}

/// Something to call. A closure stays alive as long as this does, also if the
/// call gives up its last other owner.
#[derive(Clone)]
pub struct Callable {
    address: usize,
    /// Whether `address` is that of a closure and not of code.
    is_closure: bool,
    /// Only keeps the closure.
    _closure: Option<ClosureRef>,
}

impl Callable {
    /// The function that `value` is. Numbers can be addresses.
    pub(crate) fn from_value(value: &RuntimeValue) -> Option<Self> {
        match value {
            RuntimeValue::Closure(closure) => Some(Self {
                address: closure.address(),
                is_closure: true,
                _closure: Some(closure.clone()),
            }),
            _ => value.as_fn_ptr().map(Self::at),
        }
    }

    fn at(address: usize) -> Self {
        Self {
            address,
            is_closure: native_abi::is_native_closure(address as u64),
            _closure: None,
        }
    }

    /// The function that the word `callee` is, if it can be one: a handle, a
    /// closure or the address of a function.
    pub fn of(callee: u64) -> Option<Self> {
        let known = with_value(callee, |value| match value {
            RuntimeValue::Closure(_) | RuntimeValue::Function(_) => Self::from_value(value),
            _ => None,
        });
        // Nothing is mapped at the lowest addresses.
        let is_address = callee >= 0x10000 && !is_handle_tagged(callee);
        known.unwrap_or_else(|| is_address.then(|| Self::at(callee as usize)))
    }

    pub fn call(&self, args: &[i64]) -> u64 {
        native_abi::call_known(self.address, self.is_closure, args)
    }

    /// [`Self::call`], or `None` if the function threw.
    pub fn try_call(&self, args: &[i64]) -> Option<u64> {
        let result = self.call(args);
        (crate::aot_has_exception() == 0).then_some(result)
    }
}
