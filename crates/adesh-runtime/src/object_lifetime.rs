//! Deterministic class-object destruction for native handles.
//!
//! Class instances are tagged runtime objects. Destruction walks initialized
//! fields in reverse declaration order, releases nested owned handles exactly
//! once, and never destroys a field that was never written.

use crate::{AllHandles, CLASS_TAG_KEY, HandleSet, RuntimeValue, is_handle_tagged};
use std::collections::HashMap;
use std::sync::Mutex;

#[derive(Debug, Clone)]
struct ObjectLifetime {
    class_name: String,
    field_order: Vec<String>,
    initialized: Vec<bool>,
    construction_complete: bool,
    parent_complete: bool,
    destroyed: bool,
}

/// Name and handle of the fields of each object that own a value.
type FieldHandles = AllHandles<Vec<(String, u64)>>;

static OBJECTS: Mutex<Option<AllHandles<ObjectLifetime>>> = Mutex::new(None);
static DROPS: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);
/// Handles owned by the fields of an object.
static FIELD_HANDLES: Mutex<Option<FieldHandles>> = Mutex::new(None);

/// Make `owner.field` an owner of `child`, and give up the handle it owned
/// before. The field itself holds a value: the handle is kept only for class
/// instances, whose destructor must run once, when the last owner is gone.
pub fn set_owned_field(owner: u64, field: &str, child: u64) {
    if field == CLASS_TAG_KEY || child == owner {
        return;
    }
    let is_instance = crate::with_value(
        child,
        |value| matches!(value, RuntimeValue::Object(fields) if fields.contains_key(CLASS_TAG_KEY)),
    ) == Some(true);
    if !is_instance && !crate::owns_fields(owner) {
        return;
    }
    let previous = take_owned_field(owner, field);
    if is_instance {
        crate::retain_value(child);
        // The object behind a `shared` handle has no table entry to note this
        // in. Its child is then never released, rather than too early.
        if crate::mark_owns_fields(owner) {
            let mut guard = FIELD_HANDLES.lock().unwrap_or_else(|e| e.into_inner());
            guard
                .get_or_insert_with(FieldHandles::default)
                .entry(owner)
                .or_default()
                .push((field.to_string(), child));
        }
    }
    if let Some(previous) = previous {
        crate::release_value(previous);
    }
}

fn take_owned_field(owner: u64, field: &str) -> Option<u64> {
    let mut guard = FIELD_HANDLES.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.as_mut()?;
    let fields = map.get_mut(&owner)?;
    let position = fields.iter().position(|(name, _)| name == field)?;
    let (_, child) = fields.swap_remove(position);
    if fields.is_empty() {
        map.remove(&owner);
    }
    Some(child)
}

/// Every handle still owned by a field of `owner`.
pub(crate) fn take_owned_fields(owner: u64) -> Vec<u64> {
    let mut guard = FIELD_HANDLES.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_mut()
        .and_then(|map| map.remove(&owner))
        .map(|fields| fields.into_iter().map(|(_, child)| child).collect())
        .unwrap_or_default()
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

fn table() -> std::sync::MutexGuard<'static, Option<AllHandles<ObjectLifetime>>> {
    OBJECTS.lock().unwrap_or_else(|e| e.into_inner())
}

fn with_table<R>(f: impl FnOnce(&mut AllHandles<ObjectLifetime>) -> R) -> R {
    let mut guard = table();
    let map = guard.get_or_insert_with(AllHandles::default);
    f(map)
}

/// Record a newly tagged class instance. Fields start uninitialized.
pub fn begin_class_object(handle: u64, class_name: String) {
    if handle == 0 {
        return;
    }
    let parent_complete = crate::native_abi::class_parent_of(&class_name).is_none();
    with_table(|map| {
        map.insert(
            handle,
            ObjectLifetime {
                class_name,
                field_order: Vec::new(),
                initialized: Vec::new(),
                construction_complete: false,
                parent_complete,
                destroyed: false,
            },
        );
    });
}

/// Mark a field initialized after a successful store.
pub fn note_field_init(handle: u64, field: &str) {
    if field == CLASS_TAG_KEY {
        return;
    }
    with_table(|map| {
        let Some(life) = map.get_mut(&handle) else {
            return;
        };
        if life.destroyed {
            return;
        }
        if let Some(idx) = life.field_order.iter().position(|name| name == field) {
            if idx < life.initialized.len() {
                life.initialized[idx] = true;
            }
        } else {
            life.field_order.push(field.to_string());
            life.initialized.push(true);
        }
    });
}

pub fn finish_class_object(handle: u64) {
    with_table(|map| {
        if let Some(life) = map.get_mut(&handle) {
            life.construction_complete = true;
            life.parent_complete = true;
        }
    });
}

pub fn mark_parent_complete(handle: u64) {
    with_table(|map| {
        if let Some(life) = map.get_mut(&handle) {
            life.parent_complete = true;
        }
    });
}

/// Forget an instance whose value moved out of its handle.
pub(crate) fn forget_class_object(handle: u64) {
    with_table(|map| map.remove(&handle));
}

pub fn is_class_object(handle: u64) -> bool {
    with_table(|map| map.contains_key(&handle))
}

/// Tear down a class object: run the language destructor chain, destroy
/// initialized fields LIFO, then forget it. Incomplete construction skips the
/// failing class destructor and runs base destructors only after `super`.
/// Returns the residual object value after nested owned fields have been released.
pub fn destroy_class_object(handle: u64, value: RuntimeValue) -> RuntimeValue {
    let life = with_table(|map| {
        let life = map.get_mut(&handle)?;
        if life.destroyed {
            return None;
        }
        life.destroyed = true;
        Some(life.clone())
    });
    // Without a record this is a copy, made by reading a field or an element.
    // The original owns what the fields refer to.
    if life.is_none() && !crate::owns_fields(handle) {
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
    with_table(|map| {
        map.remove(&handle);
    });
    let RuntimeValue::Object(mut map) = value else {
        return value;
    };
    let mut names = if let Some(life) = life.as_ref() {
        life.field_order
            .iter()
            .enumerate()
            .rev()
            .filter(|(idx, _)| life.initialized.get(*idx).copied().unwrap_or(false))
            .map(|(_, name)| name.clone())
            .collect::<Vec<_>>()
    } else {
        let mut keys: Vec<_> = map
            .keys()
            .filter(|k| k.as_str() != CLASS_TAG_KEY)
            .cloned()
            .collect();
        keys.sort();
        keys.reverse();
        keys
    };
    let mut visiting = HandleSet::default();
    visiting.insert(handle);
    for name in names.drain(..) {
        let field = map.remove(&name);
        if let Some(child) = take_owned_field(handle, &name) {
            if visiting.insert(child) {
                crate::aot_release_handle(child);
            }
        } else if let Some(field) = field {
            destroy_owned_value(field, &mut visiting);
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
    with_table(|map| map.get(&handle).map(|life| life.class_name.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uninitialized_fields_are_not_destroyed() {
        begin_class_object(1, "C".into());
        note_field_init(1, "a");
        let mut map = std::collections::BTreeMap::new();
        map.insert(CLASS_TAG_KEY.to_string(), RuntimeValue::String("C".into()));
        map.insert("a".into(), RuntimeValue::Int(1));
        map.insert("b".into(), RuntimeValue::Int(2));
        let residual = destroy_class_object(1, RuntimeValue::Object(map.into()));
        match residual {
            RuntimeValue::Object(left) => {
                assert!(!left.contains_key("a"));
                assert!(left.contains_key("b"));
            }
            other => panic!("expected object, got {other:?}"),
        }
    }
}
