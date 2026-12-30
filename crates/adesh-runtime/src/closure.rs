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
    wide_count: usize,
    owned: u64,
    strong: u64,
    weak: u64,
}

impl Drop for Environment {
    fn drop(&mut self) {
        native_abi::unregister_native_closure(self.address as u64);
        let Some(size) = crate::forget_tracked(self.address) else {
            return;
        };
        let words = self.address as *mut u64;
        let slots = (size / 8).saturating_sub(1);
        let wide = self.wide_count != 0;
        let count = if wide { self.wide_count } else { slots.min(64) };
        let groups = count.div_ceil(64);
        if !wide || (count <= slots && groups <= (slots - count) / 3) {
            for group in 0..groups {
                let [owned, strong, weak] = if wide {
                    // SAFETY: the compiler initializes the triples after the capture
                    // words before publishing. The entire tail fits in this allocation.
                    unsafe { words.add(1 + count + 3 * group).cast::<[u64; 3]>().read() }
                } else {
                    [self.owned, self.strong, self.weak]
                };
                let mut mask = owned | strong | weak;
                while mask != 0 {
                    let bit = mask.trailing_zeros() as usize;
                    let capture = 64 * group + bit;
                    if capture >= count {
                        break;
                    }
                    mask &= mask - 1;
                    // SAFETY: final owner, initialized slot within the checked prefix.
                    let word = unsafe { words.add(capture + 1).read() };
                    if strong >> bit & 1 != 0 {
                        crate::adesh_rt_arc_drop(word);
                    } else if weak >> bit & 1 != 0 {
                        crate::adesh_rt_weak_drop(word);
                    } else {
                        crate::release_value(word);
                    }
                }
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
    aot_own_arc_closure(address, owned, 0, 0)
}

/// Strong and weak ARC references have the same tag but distinct release
/// operations. The compiler supplies disjoint masks for the retained words.
#[unsafe(no_mangle)]
pub extern "C" fn aot_own_arc_closure(address: u64, owned: u64, strong: u64, weak: u64) -> u64 {
    aot_store_value(RuntimeValue::Closure(ClosureRef(Arc::new(Environment {
        address: address as usize,
        wide_count: 0,
        owned,
        strong,
        weak,
    }))))
}

/// Wide environments carry triples of ordinary, strong and weak masks
/// immediately after the captures. Small closures keep their existing ABI.
#[unsafe(no_mangle)]
pub extern "C" fn aot_own_wide_closure(address: u64, count: usize) -> u64 {
    aot_store_value(RuntimeValue::Closure(ClosureRef(Arc::new(Environment {
        address: address as usize,
        wide_count: count,
        owned: 0,
        strong: 0,
        weak: 0,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_environment_drops_across_word_boundary() {
        let owner = crate::adesh_rt_arc_new(42);
        let observer = crate::adesh_rt_weak_new(owner);
        let before = crate::adesh_rt_arc_weak_count(owner);
        let address = crate::adesh_rt_alloc_closure(72 * 8) as *mut u64;
        assert!(!address.is_null());
        // SAFETY: unpublished storage for code, 65 captures and two triples.
        unsafe {
            address.write_bytes(0, 72);
            address.add(64).write(crate::adesh_rt_arc_clone(owner));
            address.add(65).write(crate::adesh_rt_weak_clone(observer));
            address.add(67).write(1 << 63);
            address.add(71).write(1);
        }
        let closure = aot_own_wide_closure(address as u64, 65);
        crate::release_value(closure);
        assert_eq!(crate::adesh_rt_arc_strong_count(owner), 1);
        assert_eq!(crate::adesh_rt_arc_weak_count(owner), before);
        crate::adesh_rt_weak_drop(observer);
        crate::adesh_rt_arc_drop(owner);
    }

    #[test]
    fn final_environment_owner_releases_matching_arc_counts() {
        let owner = crate::adesh_rt_arc_new(42);
        let observer = crate::adesh_rt_weak_new(owner);
        let before = crate::adesh_rt_arc_weak_count(owner);
        let address = crate::adesh_rt_alloc_closure(24) as *mut u64;
        assert!(!address.is_null());
        // SAFETY: the three words were allocated above and are unpublished.
        unsafe {
            address.write(0);
            address.add(1).write(crate::adesh_rt_arc_clone(owner));
            address.add(2).write(crate::adesh_rt_weak_clone(observer));
        }
        let closure = aot_own_arc_closure(address as u64, 0, 1, 2);
        let alias = Callable::of(closure).unwrap();
        crate::release_value(closure);
        assert_eq!(crate::adesh_rt_arc_strong_count(owner), 2);
        assert_eq!(crate::adesh_rt_arc_weak_count(owner), before + 1);
        drop(alias);
        assert_eq!(crate::adesh_rt_arc_strong_count(owner), 1);
        assert_eq!(crate::adesh_rt_arc_weak_count(owner), before);
        crate::adesh_rt_arc_drop(owner);
        assert_eq!(crate::adesh_rt_weak_upgrade(observer), 0);
        crate::adesh_rt_weak_drop(observer);
    }
}
