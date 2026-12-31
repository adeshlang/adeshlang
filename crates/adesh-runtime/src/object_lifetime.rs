//! Deterministic class-object destruction for native handles.
//!
//! Class instances are tagged runtime objects. Destruction walks initialized
//! fields in reverse declaration order, releases nested owned handles exactly
//! once, and never destroys a field that was never written.

use crate::fields::Name;
use crate::instance::InstanceRef;
use crate::{CLASS_TAG_KEY, RuntimeValue, is_handle_tagged, with_object_record};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// Kept in the handle table next to the value of an object.
#[derive(Debug, Default)]
pub(crate) struct ObjectRecord {
    /// For class instances.
    lifetime: Option<ObjectLifetime>,
}

#[derive(Debug)]
struct ObjectLifetime {
    class_name: Name,
    /// The fields written so far, in the order of the first write.
    initialized: NameList,
    construction_complete: bool,
    parent_complete: bool,
    destroyed: bool,
}

/// How many names a [`NameList`] holds without an allocation.
const FEW_NAMES: usize = 4;

/// Field names in the order they were added.
#[derive(Debug)]
pub(crate) struct NameList {
    few: [Name; FEW_NAMES],
    /// How many of `few` are used.
    used: usize,
    /// The names after those in `few`.
    more: Vec<Name>,
}

impl Default for NameList {
    fn default() -> Self {
        Self {
            few: [const { Name::Static("") }; FEW_NAMES],
            used: 0,
            more: Vec::new(),
        }
    }
}

impl NameList {
    pub(crate) fn iter(&self) -> impl DoubleEndedIterator<Item = &Name> {
        self.few[..self.used].iter().chain(&self.more)
    }

    fn push(&mut self, name: Name) {
        if self.used < FEW_NAMES {
            self.few[self.used] = name;
            self.used += 1;
        } else {
            self.more.push(name);
        }
    }

    fn contains(&self, name: &Name) -> bool {
        self.iter().any(|known| known == name)
    }
}

/// More than any chain of classes: a class can be its own ancestor.
const MOST_PARENTS: usize = 256;

/// Set before the first entry of [`DROPS`]: many programs have no destructor.
static ANY_DROPS: AtomicBool = AtomicBool::new(false);
static DROPS: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);

/// A new owner of the class instance `handle`, or `None` for anything else.
pub(crate) fn share(handle: u64) -> Option<InstanceRef> {
    if let Some(class) = crate::instance_slots::share(handle) {
        return Some(InstanceRef::from_owned(handle, class.into()));
    }
    let class_name = crate::share_instance(handle, |record| {
        let life = record.lifetime.as_ref().filter(|life| !life.destroyed)?;
        Some(life.class_name.clone())
    })?;
    Some(InstanceRef::from_owned(handle, class_name))
}

/// The class instance `handle`, whose owner gives it up to the reference.
pub(crate) fn adopt(handle: u64) -> Option<InstanceRef> {
    if let Some(class) = crate::instance_slots::class_of(handle) {
        return Some(InstanceRef::from_owned(handle, class.into()));
    }
    let class_name = with_lifetime(handle, |life| {
        (!life.destroyed).then(|| life.class_name.clone())
    })??;
    Some(InstanceRef::from_owned(handle, class_name))
}

pub(crate) type DropFn = extern "C" fn(u64);

/// Register the compiled destructor for `class_name`. A null pointer clears it.
pub fn register_class_drop(class_name: String, drop_fn: usize) {
    let mut guard = DROPS.lock().unwrap_or_else(|e| e.into_inner());
    let map = guard.get_or_insert_with(HashMap::new);
    if drop_fn == 0 {
        map.remove(&class_name);
    } else {
        ANY_DROPS.store(true, Ordering::Release);
        map.insert(class_name, drop_fn);
        crate::instance_slots::begin_epoch();
    }
}

/// Whether any class of the program has a destructor. While this is false,
/// destroying an instance runs no code of the program.
pub(crate) fn program_has_destructors() -> bool {
    ANY_DROPS.load(Ordering::Acquire)
}

/// The destructors of an instance of `class`, in the order in which they run.
pub(crate) fn destructors_of(class: &str) -> Vec<DropFn> {
    let mut found = Vec::new();
    let mut current = Some(class.to_string());
    for _ in 0..MOST_PARENTS {
        let Some(name) = current else { break };
        found.extend(drop_fn_of(&name));
        current = crate::native_abi::class_parent_of(&name);
    }
    found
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
    for destructor in destructors_of(start) {
        destructor(handle);
    }
}

fn with_lifetime<R>(handle: u64, f: impl FnOnce(&mut ObjectLifetime) -> R) -> Option<R> {
    with_object_record(handle, |record| record.as_mut()?.lifetime.as_mut().map(f)).flatten()
}

/// Record a newly tagged class instance. Fields start uninitialized.
pub fn begin_class_object(handle: u64, class_name: impl Into<Name>) {
    let lifetime = ObjectLifetime::new(class_name.into());
    let previous = with_object_record(handle, |record| {
        record.get_or_insert_default().lifetime.replace(lifetime)
    });
    drop(previous);
}

/// Make the object `handle` a new instance of `class_name`.
pub(crate) fn begin_instance(handle: u64, class_name: &'static str) {
    let lifetime = Some(ObjectLifetime::new(class_name.into()));
    crate::tag_instance(handle, class_name, Box::new(ObjectRecord { lifetime }));
}

impl ObjectLifetime {
    fn new(class_name: Name) -> Self {
        let parent_complete = crate::native_abi::class_parent_of(&class_name).is_none();
        Self {
            class_name,
            initialized: NameList::default(),
            construction_complete: false,
            parent_complete,
            destroyed: false,
        }
    }
}

impl ObjectRecord {
    /// The record of an instance whose fields are still to be noted.
    pub(crate) fn new(
        class: &'static str,
        construction_complete: bool,
        parent_complete: bool,
    ) -> Self {
        Self {
            lifetime: Some(ObjectLifetime {
                class_name: class.into(),
                initialized: NameList::default(),
                construction_complete,
                parent_complete,
                destroyed: false,
            }),
        }
    }

    /// Mark a class instance as destroyed. The fields to destroy, last one
    /// first, or `None` if this is no instance or it is being destroyed.
    pub(crate) fn begin_teardown(&mut self) -> Option<NameList> {
        let life = self.lifetime.as_mut().filter(|life| !life.destroyed)?;
        life.destroyed = true;
        Some(std::mem::take(&mut life.initialized))
    }

    /// The destructors of the instance are running, or ran.
    pub(crate) fn note_teardown(&mut self) {
        if let Some(life) = &mut self.lifetime {
            life.destroyed = true;
        }
    }

    /// Mark a field initialized by a store.
    pub(crate) fn note_field(&mut self, field: &Name) {
        if let Some(life) = &mut self.lifetime
            && !life.destroyed
            && *field != CLASS_TAG_KEY
            && !life.initialized.contains(field)
        {
            life.initialized.push(field.clone());
        }
    }
}

pub fn finish_class_object(handle: u64) {
    if crate::instance_slots::complete(handle, true) {
        return;
    }
    with_lifetime(handle, |life| {
        life.construction_complete = true;
        life.parent_complete = true;
    });
}

pub fn mark_parent_complete(handle: u64) {
    if crate::instance_slots::complete(handle, false) {
        return;
    }
    with_lifetime(handle, |life| life.parent_complete = true);
}

pub fn is_class_object(handle: u64) -> bool {
    crate::instance_slots::contains(handle) || with_lifetime(handle, |_| ()).is_some()
}

/// Tear down a class object: run the language destructor chain, destroy
/// initialized fields LIFO, then forget it. Incomplete construction skips the
/// failing class destructor and runs base destructors only after `super`.
/// Returns the residual object value after nested owned fields have been released.
pub fn destroy_class_object(handle: u64, value: RuntimeValue) -> RuntimeValue {
    /// What is left to do for an object.
    struct Teardown {
        /// The class whose destructor chain runs.
        class_name: Name,
        construction_complete: bool,
        parent_complete: bool,
        initialized: NameList,
    }
    let life = with_lifetime(handle, |life| {
        if life.destroyed {
            return None;
        }
        life.destroyed = true;
        Some(Teardown {
            class_name: life.class_name.clone(),
            construction_complete: life.construction_complete,
            parent_complete: life.parent_complete,
            initialized: std::mem::take(&mut life.initialized),
        })
    })
    .flatten();
    // Without a record this is a copy of the fields, not the instance.
    let Some(life) = life else {
        return value;
    };
    if life.construction_complete {
        run_drop_chain(handle, &life.class_name);
    } else if life.parent_complete
        && let Some(parent) = crate::native_abi::class_parent_of(&life.class_name)
    {
        run_drop_chain(handle, &parent);
    }
    // The destructors may have changed the fields and what they own.
    drop(value);
    destroy_fields(handle, life.initialized)
}

/// Destroy what is left of an instance after its destructors: the fields in
/// `initialized` and those noted since, last one first.
pub(crate) fn destroy_fields(handle: u64, initialized: NameList) -> RuntimeValue {
    let value = crate::with_value_mut(handle, |slot| match slot {
        RuntimeValue::Object(map) => RuntimeValue::Object(std::mem::take(map)),
        other => other.clone(),
    })
    .unwrap_or(RuntimeValue::Null);
    let record = with_object_record(handle, Option::take).flatten();
    let RuntimeValue::Object(mut map) = value else {
        return value;
    };
    // The destructors may have written more fields.
    let written = record
        .and_then(|record| record.lifetime)
        .map(|life| life.initialized)
        .unwrap_or_default();
    for name in initialized.iter().chain(written.iter()).rev() {
        // Releases the instance that the field refers to.
        drop(map.remove(name));
    }
    RuntimeValue::Object(map)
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
    if let Some(class) = crate::instance_slots::class_of(handle) {
        return Some(class.to_string());
    }
    with_lifetime(handle, |life| life.class_name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exception_instance() -> u64 {
        let h = crate::aot_store_value(RuntimeValue::Object(Default::default()));
        begin_class_object(h, "Thrown");
        finish_class_object(h);
        h
    }

    #[test]
    fn cooperative_throw_preserves_identity_until_catch_releases_it() {
        let h = exception_instance();
        crate::aot_throw_exception(h);
        crate::aot_release_handle(h);
        assert!(is_class_object(h), "temporary died before catch");
        let caught = crate::aot_get_exception();
        assert_eq!(caught, h);
        assert_eq!(crate::aot_has_exception(), 0);
        crate::aot_throw_exception(caught);
        crate::aot_release_handle(caught);
        assert!(is_class_object(h));
        crate::aot_clear_exception();
        assert!(!is_class_object(h));
    }

    #[test]
    fn cooperative_throw_replacement_releases_only_the_previous_owner() {
        let first = exception_instance();
        let second = exception_instance();
        crate::aot_throw_exception(first);
        crate::aot_release_handle(first);
        crate::aot_throw_exception(second);
        crate::aot_release_handle(second);
        assert!(!is_class_object(first));
        assert!(is_class_object(second));
        crate::aot_clear_exception();
        assert!(!is_class_object(second));
    }

    #[test]
    fn uninitialized_fields_are_not_destroyed() {
        let mut map = std::collections::BTreeMap::new();
        map.insert(CLASS_TAG_KEY.to_string(), RuntimeValue::String("C".into()));
        map.insert("a".into(), RuntimeValue::Int(1));
        map.insert("b".into(), RuntimeValue::Int(2));
        let value = RuntimeValue::Object(map.into());
        let handle = crate::aot_store_value(value.clone());
        begin_class_object(handle, "C");
        with_object_record(handle, |record| {
            record.as_mut().unwrap().note_field(&"a".into())
        });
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
