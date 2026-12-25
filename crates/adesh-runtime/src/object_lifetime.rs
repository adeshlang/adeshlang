//! Deterministic class-object destruction for native handles.
//!
//! Class instances are tagged runtime objects. Destruction walks initialized
//! fields in reverse declaration order, releases nested owned handles exactly
//! once, and never destroys a field that was never written.

use crate::{CLASS_TAG_KEY, HandleSet, RuntimeValue, is_handle_tagged, with_object_record};
use std::collections::HashMap;
use std::sync::Mutex;

/// Kept in the handle table next to the value of an object.
#[derive(Debug, Default)]
pub(crate) struct ObjectRecord {
    /// For class instances.
    lifetime: Option<ObjectLifetime>,
    /// Name and handle of the fields that own a class instance. The field
    /// itself holds a value: the handle is kept because the destructor of the
    /// instance must run once, when the last owner is gone.
    pub(crate) owned: Vec<(Box<str>, u64)>,
    /// Whether `owned` ever had an entry.
    owns_fields: bool,
}

#[derive(Debug)]
struct ObjectLifetime {
    class_name: String,
    /// The fields written so far, in the order of the first write.
    initialized: Vec<Box<str>>,
    construction_complete: bool,
    parent_complete: bool,
    destroyed: bool,
}

static DROPS: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);

/// Make `owner.field` an owner of `child` if that is a class instance, and give
/// up the handle the field owned before.
pub fn set_owned_field(owner: u64, field: &str, child: u64) {
    if field == CLASS_TAG_KEY || child == owner {
        return;
    }
    let is_instance = crate::with_value(
        child,
        |value| matches!(value, RuntimeValue::Object(fields) if fields.contains_key(CLASS_TAG_KEY)),
    ) == Some(true);
    if is_instance {
        crate::retain_value(child);
    }
    let previous = with_object_record(owner, |record| {
        if !is_instance && !record.as_ref().is_some_and(|r| r.owns_fields) {
            return None;
        }
        let record = record.get_or_insert_default();
        let position = record.owned.iter().position(|(name, _)| **name == *field);
        let previous = position.map(|at| record.owned.swap_remove(at).1);
        if is_instance {
            record.owns_fields = true;
            record.owned.push((field.into(), child));
        }
        previous
    });
    // The object behind a `shared` handle has no table entry to note this in.
    // Its child is then never released, rather than too early.
    if let Some(Some(previous)) = previous {
        crate::release_value(previous);
    }
}

type DropFn = extern "C" fn(u64);

/// Register the compiled destructor for `class_name`. A null pointer clears it.
pub fn register_class_drop(class_name: String, drop_fn: usize) {
    let mut guard = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if drop_fn == 0 {
        map.remove(&class_name);
    } else {
        map.insert(class_name, drop_fn);
    }
}

fn drop_fn_of(class_name: &str) -> Option<DropFn> {
    let guard = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    let ptr = guard.as_ref()?.get(class_name).copied()?;
    if ptr == 0 {
        None
    } else {
        Some(unsafe { std::mem::transmute::<usize, DropFn>(ptr) })
    }
}

fn run_drop_chain(handle: u64, start: &str) {
    let mut current = Some(start.to_string());
    let mut guard = 0;
    while let Some(name) = current {
        if let Some(drop_fn) = drop_fn_of(&name) {
            drop_fn(handle);
        }
        current = crate::native_abi::class_parent_of(&name);
        guard += 1;
        if guard > 256 {
            break;
        }
    }
}

fn with_lifetime<R>(handle: u64, f: impl FnOnce(&mut ObjectLifetime) -> R) -> Option<R> {
    with_object_record(handle, |record| record.as_mut()?.lifetime.as_mut().map(f)).flatten()
}

/// Record a newly tagged class instance. Fields start uninitialized.
pub fn begin_class_object(handle: u64, class_name: String) {
    let parent_complete = crate::native_abi::class_parent_of(&class_name).is_none();
    let previous = with_object_record(handle, |record| {
        record
            .get_or_insert_default()
            .lifetime
            .replace(ObjectLifetime {
                class_name,
                initialized: Vec::new(),
                construction_complete: false,
                parent_complete,
                destroyed: false,
            })
    });
    drop(previous);
}

/// Mark a field initialized after a successful store.
pub fn note_field_init(handle: u64, field: &str) {
    if field == CLASS_TAG_KEY {
        return;
    }
    with_lifetime(handle, |life| {
        if !life.destroyed && !life.initialized.iter().any(|name| **name == *field) {
            life.initialized.push(field.into());
        }
    });
}

pub fn finish_class_object(handle: u64) {
    with_lifetime(handle, |life| {
        life.construction_complete = true;
        life.parent_complete = true;
    });
}

pub fn mark_parent_complete(handle: u64) {
    with_lifetime(handle, |life| life.parent_complete = true);
}

pub fn is_class_object(handle: u64) -> bool {
    with_lifetime(handle, |_| ()).is_some()
}

/// Tear down a class object: run the language destructor chain, destroy
/// initialized fields LIFO, then forget it. Incomplete construction skips the
/// failing class destructor and runs base destructors only after `super`.
/// Returns the residual object value after nested owned fields have been released.
pub fn destroy_class_object(handle: u64, value: RuntimeValue) -> RuntimeValue {
    /// What is left to do for an object.
    struct Teardown {
        /// The class whose destructor chain runs.
        class_name: String,
        construction_complete: bool,
        parent_complete: bool,
        initialized: Vec<Box<str>>,
    }
    let life = with_lifetime(handle, |life| {
        if life.destroyed {
            return None;
        }
        life.destroyed = true;
        Some(Teardown {
            class_name: std::mem::take(&mut life.class_name),
            construction_complete: life.construction_complete,
            parent_complete: life.parent_complete,
            initialized: std::mem::take(&mut life.initialized),
        })
    })
    .flatten();
    let owns_fields = with_object_record(handle, |record| {
        record.as_ref().is_some_and(|record| record.owns_fields)
    }) == Some(true);
    // Without a record this is a copy, made by reading a field or an element.
    // The original owns what the fields refer to.
    if life.is_none() && !owns_fields {
        return value;
    }
    if let Some(life) = life.as_ref() {
        if life.construction_complete {
            run_drop_chain(handle, &life.class_name);
        } else if life.parent_complete
            && let Some(parent) = crate::native_abi::class_parent_of(&life.class_name)
        {
            run_drop_chain(handle, &parent);
        }
    }
    // The destructors may have changed the fields and what they own.
    drop(value);
    let value = crate::with_value_mut(handle, |slot| match slot {
        RuntimeValue::Object(map) => RuntimeValue::Object(std::mem::take(map)),
        other => other.clone(),
    })
    .unwrap_or(RuntimeValue::Null);
    let record = with_object_record(handle, Option::take).flatten();
    let mut owned = record.map(|record| record.owned).unwrap_or_default();
    let RuntimeValue::Object(mut map) = value else {
        return value;
    };
    let mut names = match life {
        Some(life) => life.initialized,
        // Sorted by name.
        None => map
            .keys()
            .filter(|k| k.as_str() != CLASS_TAG_KEY)
            .map(|k| k.as_str().into())
            .collect(),
    };
    let mut visiting = HandleSet::default();
    visiting.insert(handle);
    while let Some(name) = names.pop() {
        let field = map.remove(&*name);
        if let Some(at) = owned.iter().position(|(field, _)| *field == name) {
            let (_, child) = owned.swap_remove(at);
            if visiting.insert(child) {
                crate::aot_release_handle(child);
            }
        } else if let Some(field) = field {
            destroy_owned_value(field, &mut visiting);
        }
    }
    // Fields that were deleted.
    for (_, child) in owned {
        if visiting.insert(child) {
            crate::aot_release_handle(child);
        }
    }
    RuntimeValue::Object(map)
}

fn destroy_owned_value(value: RuntimeValue, visiting: &mut HandleSet) {
    match value {
        RuntimeValue::Object(map) => {
            let mut keys: Vec<_> = map
                .keys()
                .filter(|k| k.as_str() != CLASS_TAG_KEY)
                .cloned()
                .collect();
            keys.sort();
            for key in keys.into_iter().rev() {
                if let Some(field) = map.get(&key).cloned() {
                    destroy_owned_value(field, visiting);
                }
            }
        }
        RuntimeValue::Array(items) | RuntimeValue::Tuple(items) | RuntimeValue::Set(items) => {
            for item in items.into_iter().rev() {
                destroy_owned_value(item, visiting);
            }
        }
        RuntimeValue::Int(raw) | RuntimeValue::I64(raw) => {
            let handle = raw as u64;
            if is_handle_tagged(handle) && visiting.insert(handle) {
                crate::aot_release_handle(handle);
            }
        }
        RuntimeValue::U64(raw) if is_handle_tagged(raw) && visiting.insert(raw) => {
            crate::aot_release_handle(raw);
        }
        _ => {}
    }
}

/// Release a tagged ABI word if it still names a live handle.
pub fn release_owned_word(word: i64) {
    let handle = word as u64;
    if !is_handle_tagged(handle) {
        return;
    }
    if crate::aot_value_exists(handle) {
        crate::aot_release_handle(handle);
        return;
    }
    crate::release_external_handle(handle);
}

/// ABI word whose destructor releases a tagged handle exactly once.
#[derive(Debug)]
pub struct OwnedAbiWord {
    word: i64,
}

impl OwnedAbiWord {
    pub fn new(word: i64) -> Self {
        Self { word }
    }

    pub fn into_inner(mut self) -> i64 {
        let word = self.word;
        self.word = 0;
        word
    }
}

impl Drop for OwnedAbiWord {
    fn drop(&mut self) {
        if self.word != 0 {
            release_owned_word(self.word);
            self.word = 0;
        }
    }
}

pub fn class_name_of(handle: u64) -> Option<String> {
    with_lifetime(handle, |life| life.class_name.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninitialized_fields_are_not_destroyed() {
        let mut map = std::collections::BTreeMap::new();
        map.insert(CLASS_TAG_KEY.to_string(), RuntimeValue::String("C".into()));
        map.insert("a".into(), RuntimeValue::Int(1));
        map.insert("b".into(), RuntimeValue::Int(2));
        let value = RuntimeValue::Object(map.into());
        let handle = crate::aot_store_value(value.clone());
        begin_class_object(handle, "C".into());
        note_field_init(handle, "a");
        let residual = destroy_class_object(handle, value);
        crate::aot_remove_value(handle);
        match residual {
            RuntimeValue::Object(left) => {
                assert!(!left.contains_key("a"));
                assert!(left.contains_key("b"));
            }
            other => panic!("expected object, got {other:?}"),
        }
    }
}
