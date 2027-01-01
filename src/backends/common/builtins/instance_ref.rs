//! Class instances inside the containers of a JIT.
//!
//! An instance is a reference: a container that holds one shares it with the
//! variables of the program. The value of an instance stays in the handle table
//! of its JIT, and a container holds an [`InstanceRef`], which counts as an
//! owner of it.
//!
//! A table counts the owners of a handle after the first one. The last owner can
//! go while the table is locked, where no destructor may run, so such a handle
//! waits in `unowned` until the JIT next releases something.

use super::RuntimeValue;
use crate::utils::collections::FastMap;
use std::cell::Cell;

/// Who owns the instances of a handle table.
#[derive(Default)]
pub struct Owners {
    /// Owners after the first one. Absent for a handle with one owner.
    more: FastMap<u64, u32>,
    /// Handles whose last owner was a container that is gone.
    unowned: Vec<u64>,
}

impl Owners {
    pub fn retain(&mut self, handle: u64) {
        *self.more.entry(handle).or_insert(0) += 1;
    }

    /// Take one owner away. True if it was the last one, so that the caller has
    /// to destroy the instance.
    pub fn release(&mut self, handle: u64) -> bool {
        let Some(more) = self.more.get_mut(&handle) else {
            return true;
        };
        *more -= 1;
        if *more == 0 {
            self.more.remove(&handle);
        }
        false
    }

    /// Whether containers or readers own the handle besides its first owner.
    pub fn is_shared(&self, handle: u64) -> bool {
        self.more.contains_key(&handle)
    }

    /// Whether the handle waits to be destroyed.
    pub fn is_unowned(&self, handle: u64) -> bool {
        self.unowned.contains(&handle)
    }

    /// The next instance to destroy.
    pub fn next_unowned(&mut self) -> Option<u64> {
        self.unowned.pop()
    }
}

/// The handle table of a JIT.
pub trait InstanceTable: Sync {
    /// The fields of an instance, unless it was destroyed.
    fn read(&self, handle: u64) -> Option<RuntimeValue>;
    /// Calls `action` with the owners. `action` does not use the table.
    fn with_owners(&self, action: &mut dyn FnMut(&mut Owners));
}

/// A reference to a class instance. It is one of the owners of the instance.
pub struct InstanceRef {
    handle: u64,
    table: &'static dyn InstanceTable,
}

impl InstanceRef {
    /// A new owner of the instance `handle`.
    pub fn new(handle: u64, table: &'static dyn InstanceTable) -> Self {
        table.with_owners(&mut |owners| owners.retain(handle));
        Self { handle, table }
    }

    /// Borrow the handle for a callback while its argument remains alive.
    pub(crate) fn borrowed_handle(&self) -> u64 {
        self.handle
    }

    /// The handle, which the caller owns now.
    pub fn into_handle(self) -> u64 {
        let handle = self.handle;
        std::mem::forget(self);
        handle
    }

    /// The fields of the instance; null if it was destroyed.
    pub fn read(&self) -> RuntimeValue {
        self.table.read(self.handle).unwrap_or(RuntimeValue::Null)
    }

    /// Calls `action`, which converts the value, with the fields. An instance
    /// can be part of itself, so a conversion does not follow references
    /// without end.
    pub fn convert<T>(&self, action: impl FnOnce(&RuntimeValue) -> T) -> T {
        const MOST_NESTED: usize = 10;
        thread_local! {
            static NESTED: Cell<usize> = const { Cell::new(0) };
        }
        struct Leave;
        impl Drop for Leave {
            fn drop(&mut self) {
                NESTED.set(NESTED.get() - 1);
            }
        }
        NESTED.set(NESTED.get() + 1);
        let _leave = Leave;
        if NESTED.get() > MOST_NESTED {
            return action(&RuntimeValue::String("<max depth reached>".to_string()));
        }
        action(&self.read())
    }
}

impl Clone for InstanceRef {
    fn clone(&self) -> Self {
        Self::new(self.handle, self.table)
    }
}

impl Drop for InstanceRef {
    fn drop(&mut self) {
        let handle = self.handle;
        self.table.with_owners(&mut |owners| {
            if owners.release(handle) {
                owners.unowned.push(handle);
            }
        });
    }
}

/// Two references are equal if they refer to the same instance.
impl PartialEq for InstanceRef {
    fn eq(&self, other: &Self) -> bool {
        self.handle == other.handle
    }
}

impl std::fmt::Debug for InstanceRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "InstanceRef({:#x})", self.handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    struct Table(Mutex<Option<Owners>>);

    impl InstanceTable for Table {
        fn read(&self, handle: u64) -> Option<RuntimeValue> {
            (handle == 7).then_some(RuntimeValue::Int(1))
        }
        fn with_owners(&self, action: &mut dyn FnMut(&mut Owners)) {
            action(self.0.lock().unwrap().get_or_insert_default());
        }
    }

    fn unowned(table: &'static Table) -> Option<u64> {
        table.0.lock().unwrap().as_mut().unwrap().next_unowned()
    }

    #[test]
    fn the_last_owner_gives_an_instance_up() {
        static TABLE: Table = Table(Mutex::new(None));
        // The variable that made it is the first owner.
        let list = vec![RuntimeValue::Instance(InstanceRef::new(7, &TABLE))];
        let copy = list.clone();
        assert_eq!(list, copy);
        drop(list);
        assert_eq!(unowned(&TABLE), None);
        assert!(!TABLE.0.lock().unwrap().as_mut().unwrap().release(7));
        assert_eq!(unowned(&TABLE), None);
        drop(copy);
        assert_eq!(unowned(&TABLE), Some(7));
        assert_eq!(unowned(&TABLE), None);
    }

    #[test]
    fn a_reader_becomes_an_owner() {
        static TABLE: Table = Table(Mutex::new(None));
        let reference = InstanceRef::new(7, &TABLE);
        assert_eq!(reference.read(), RuntimeValue::Int(1));
        assert_eq!(reference.into_handle(), 7);
        let mut owners = TABLE.0.lock().unwrap();
        let owners = owners.as_mut().unwrap();
        assert!(owners.is_shared(7));
        assert!(!owners.release(7));
        assert!(owners.release(7));
    }
}
