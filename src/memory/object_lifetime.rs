//! Class/object lifetime tracking for AdeshLang's explicit ownership model.
//!
//! Each instance carries field-initialization flags equivalent to MIR
//! [`crate::ir::mir::DropFlags`]. Destruction consumes only initialized fields,
//! exactly once, in reverse declaration order. Incomplete construction never
//! runs the failing class destructor; completed bases are destroyed after
//! derived destructors.

use crate::ir::mir::DropFlags;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static NEXT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

/// Construction and destruction state for one class instance or object.
#[derive(Debug)]
pub struct InstanceLifetime {
    pub id: u64,
    flags: Mutex<DropFlags>,
    field_names: Mutex<Vec<String>>,
    construction_complete: AtomicBool,
    parent_complete: AtomicBool,
    destroyed: AtomicBool,
    destructor_started: AtomicBool,
    unpacked: AtomicBool,
}

impl InstanceLifetime {
    pub fn new(field_names: Vec<String>) -> Arc<Self> {
        let count = field_names.len();
        Arc::new(Self {
            id: NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed),
            flags: Mutex::new(DropFlags::new(count)),
            field_names: Mutex::new(field_names),
            construction_complete: AtomicBool::new(false),
            parent_complete: AtomicBool::new(false),
            destroyed: AtomicBool::new(false),
            destructor_started: AtomicBool::new(false),
            unpacked: AtomicBool::new(false),
        })
    }

    pub fn dummy() -> Arc<Self> {
        Self::new(Vec::new())
    }

    pub fn field_names(&self) -> Vec<String> {
        self.field_names
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn ensure_field(&self, name: &str) -> usize {
        let mut names = self.field_names.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(idx) = names.iter().position(|n| n == name) {
            return idx;
        }
        names.push(name.to_string());
        let idx = names.len() - 1;
        drop(names);
        let mut flags = self.flags.lock().unwrap_or_else(|e| e.into_inner());
        if flags.len() <= idx {
            let mut next = DropFlags::new(idx + 1);
            for i in flags.initialized_fields() {
                next.initialize(i);
            }
            *flags = next;
        }
        idx
    }

    pub fn initialize_field(&self, name: &str) {
        if self.destroyed.load(Ordering::Acquire) {
            return;
        }
        let idx = self.ensure_field(name);
        self.flags
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .initialize(idx);
    }

    pub fn move_out_field(&self, name: &str) -> bool {
        let Some(idx) = self.field_index(name) else {
            return false;
        };
        self.flags
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .move_out(idx)
    }

    pub fn is_field_initialized(&self, name: &str) -> bool {
        let Some(idx) = self.field_index(name) else {
            return false;
        };
        self.flags
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_initialized(idx)
    }

    fn field_index(&self, name: &str) -> Option<usize> {
        self.field_names.lock().ok()?.iter().position(|n| n == name)
    }

    pub fn mark_parent_complete(&self) {
        self.parent_complete.store(true, Ordering::Release);
    }

    pub fn parent_complete(&self) -> bool {
        self.parent_complete.load(Ordering::Acquire)
    }

    pub fn mark_construction_complete(&self) {
        self.construction_complete.store(true, Ordering::Release);
    }

    pub fn construction_complete(&self) -> bool {
        self.construction_complete.load(Ordering::Acquire)
    }

    pub fn is_destroyed(&self) -> bool {
        self.destroyed.load(Ordering::Acquire)
    }

    /// Whether destruction has begun or is over.
    pub fn is_ending(&self) -> bool {
        self.destructor_started.load(Ordering::Acquire) || self.is_destroyed()
    }

    /// Leave the fields in the map, so that every alias sees the same ones.
    pub fn keep_unpacked(&self) {
        self.unpacked.store(true, Ordering::Release);
    }

    pub fn is_unpacked(&self) -> bool {
        self.unpacked.load(Ordering::Acquire)
    }

    /// Begin unique destruction. Returns false if destruction already started.
    pub fn begin_destroy(&self) -> bool {
        self.destructor_started
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// Consume initialized fields in reverse declaration order.
    pub fn take_initialized_lifo_names(&self) -> Vec<String> {
        let names = self.field_names();
        let indices = self
            .flags
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_initialized_lifo();
        indices
            .into_iter()
            .filter_map(|i| names.get(i).cloned())
            .collect()
    }

    pub fn finish_destroy(&self) {
        self.destroyed.store(true, Ordering::Release);
        if let Ok(mut flags) = self.flags.lock() {
            flags.clear();
        }
    }

    /// Snapshot of currently initialized field indices, declaration order.
    pub fn initialized_fields(&self) -> Vec<usize> {
        self.flags
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .initialized_fields()
            .collect()
    }
}

/// Native handle-side lifetime used by JIT/AOT object tables.
#[derive(Debug, Default)]
pub struct NativeObjectLifetime {
    pub class_name: String,
    pub field_order: Vec<String>,
    pub flags: DropFlags,
    pub construction_complete: bool,
    pub destroyed: bool,
}

impl NativeObjectLifetime {
    pub fn new(class_name: String, field_order: Vec<String>) -> Self {
        let flags = DropFlags::new(field_order.len());
        Self {
            class_name,
            field_order,
            flags,
            construction_complete: false,
            destroyed: false,
        }
    }

    pub fn initialize_named(&mut self, field: &str) {
        if let Some(idx) = self.field_order.iter().position(|n| n == field) {
            self.flags.initialize(idx);
        } else {
            self.field_order.push(field.to_string());
            let mut next = DropFlags::new(self.field_order.len());
            for i in self.flags.initialized_fields() {
                next.initialize(i);
            }
            next.initialize(self.field_order.len() - 1);
            self.flags = next;
        }
    }

    pub fn take_initialized_lifo_names(&mut self) -> Vec<String> {
        self.flags
            .take_initialized_lifo()
            .into_iter()
            .filter_map(|i| self.field_order.get(i).cloned())
            .collect()
    }
}

/// Destructor names from most-derived class to the root base.
pub fn destructor_chain(
    class_name: &str,
    parent_of: impl Fn(&str) -> Option<String>,
) -> Vec<String> {
    let mut chain = Vec::new();
    let mut current = Some(class_name.to_string());
    let mut guard = 0;
    while let Some(name) = current {
        chain.push(name.clone());
        current = parent_of(&name);
        guard += 1;
        if guard > 256 {
            break;
        }
    }
    chain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructor_failure_destroys_only_initialized_prefix() {
        let life = InstanceLifetime::new(vec!["a".into(), "b".into(), "c".into()]);
        life.initialize_field("a");
        life.initialize_field("b");
        assert_eq!(
            life.take_initialized_lifo_names(),
            vec!["b".to_string(), "a".to_string()]
        );
        assert!(life.take_initialized_lifo_names().is_empty());
        assert!(life.begin_destroy());
        assert!(!life.begin_destroy());
        life.finish_destroy();
        assert!(life.is_destroyed());
    }

    #[test]
    fn destructor_chain_is_derived_then_base() {
        let chain = destructor_chain("C", |name| match name {
            "C" => Some("B".into()),
            "B" => Some("A".into()),
            _ => None,
        });
        assert_eq!(chain, vec!["C", "B", "A"]);
    }

    #[test]
    fn drop_flags_reject_uninitialized_and_double_destroy() {
        let mut flags = DropFlags::new(2);
        flags.initialize(1);
        assert!(!flags.destroy(0));
        assert!(flags.destroy(1));
        assert!(!flags.destroy(1));
    }
}
