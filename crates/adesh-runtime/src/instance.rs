//! References to class instances.
//!
//! A class is a reference type: a field, an element and a variable that were
//! given the same instance all see its changes. The instance itself is an entry
//! of the handle table. A value that refers to it, such as an array element,
//! holds a [`InstanceRef`], which counts as one owner of that entry. The last
//! owner runs the destructor.
//!
//! Dropping an `InstanceRef` can therefore run code of the program. Never drop
//! a value that may hold one while a shard of the table is locked: move it out
//! and drop it after the lock. Cloning, comparing and printing are safe.

use crate::fields::Name;
use crate::{RuntimeValue, with_value};
use std::sync::Arc;

/// One owner in the table, however often the reference is cloned.
struct Owner {
    handle: u64,
    class_name: Name,
}

impl Drop for Owner {
    fn drop(&mut self) {
        crate::release_value(self.handle);
    }
}

#[derive(Clone)]
pub struct InstanceRef(Arc<Owner>);

impl InstanceRef {
    /// A reference that takes over one owner of `handle`.
    pub(crate) fn from_owned(handle: u64, class_name: Name) -> Self {
        Self(Arc::new(Owner { handle, class_name }))
    }

    pub fn handle(&self) -> u64 {
        self.0.handle
    }

    pub fn class_name(&self) -> &str {
        &self.0.class_name
    }

    /// The handle, with one owner for the caller.
    pub(crate) fn into_handle(self) -> u64 {
        match Arc::try_unwrap(self.0) {
            Ok(owner) => {
                let mut owner = std::mem::ManuallyDrop::new(owner);
                // SAFETY: `owner` is never used or dropped after this.
                unsafe { std::ptr::drop_in_place(&mut owner.class_name) };
                owner.handle
            }
            Err(shared) => {
                crate::retain_value(shared.handle);
                shared.handle
            }
        }
    }

    /// The fields as they are now, or null if the instance was destroyed.
    /// Locks the table.
    pub fn fields(&self) -> RuntimeValue {
        with_value(self.0.handle, RuntimeValue::clone).unwrap_or(RuntimeValue::Null)
    }
}

impl PartialEq for InstanceRef {
    fn eq(&self, other: &Self) -> bool {
        self.0.handle == other.0.handle
    }
}

impl std::fmt::Debug for InstanceRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<{} instance>", self.0.class_name)
    }
}

/// The value to store in a container for the word `raw`: a reference if it is
/// a class instance, else a copy as [`crate::unpack_aot_arg`] gives.
pub fn stored_value(raw: u64) -> RuntimeValue {
    match crate::object_lifetime::share(raw) {
        Some(instance) => RuntimeValue::Instance(instance),
        // Null has a handle in programs whose words are values.
        None if raw == 0 && crate::words_are_values() => RuntimeValue::Int(0),
        None => crate::unpack_aot_arg(raw),
    }
}
