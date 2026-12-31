//! AdeshLang language-level ARC (`share` / `strong` / `weak`).
//!
//! ## Lifecycle
//!
//! ```text
//! NEW ──share──> LIVE(strong >= 1)
//!                    │
//!                    │ final strong release
//!                    v
//!                 DYING (payload destroyed, strong = 0)
//!                    │
//!                    │ final weak release
//!                    v
//!                 FREED
//! ```
//!
//! - Strong references keep the payload alive.
//! - Weak references observe liveness without owning the payload.
//! - `upgrade()` atomically acquires a strong reference only while `strong_count > 0`.
//! - Payload destruction happens exactly once when the last strong reference is released.
//! - The control block survives while weak references remain.

use crate::parsing::ast::{UserClass, UserInstance, Value};
use rustc_hash::FxHashMap as HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// Maximum strong/weak count before overflow rejection.
const MAX_REFCOUNT: u64 = (1u64 << 62) - 1;

/// High bit of `weak_count` reserved for the implicit weak reference held
/// collectively by all live strong references (standard Arc protocol).
/// This guarantees that concurrent final-strong and final-weak releases have a
/// single atomic transition to zero, preventing double-free without locking.
const IMPLICIT_WEAK_BIT: u64 = 1u64 << 63;

/// ARC-managed heap object: control block + payload.
///
/// `control_block_alive` remains true until the control block is deallocated.
/// `payload_destroyed` becomes true after the last strong reference releases the payload.
pub struct SharedObject {
    pub strong_count: AtomicU64,
    pub weak_count: AtomicU64,
    control_block_alive: AtomicBool,
    payload_destroyed: AtomicBool,
    value: Mutex<Value>,
    /// The class instance that a weak reference made by [`weak_instance`]
    /// observes. Such a block has no strong owners.
    instance: Option<Box<WeakInstance>>,
    /// Per-object deallocation counter for tests. Lives outside the control
    /// block so it can be read after the block is freed; counting per object
    /// keeps parallel tests from corrupting each other's expectations.
    #[cfg(test)]
    pub(crate) test_tombstone: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// Strong owning reference into a [`SharedObject`].
#[derive(Debug)]
pub struct StrongRef {
    ptr: *mut SharedObject,
}

/// Non-owning weak reference into a [`SharedObject`].
#[derive(Debug)]
pub struct WeakRef {
    ptr: *mut SharedObject,
}

// SAFETY: `SharedObject` coordinates all reference counts, liveness flags,
// and final payload destruction via atomic operations with Acquire/Release
// synchronization, and `Value` itself is `Send + Sync`.
unsafe impl Send for StrongRef {}
unsafe impl Sync for StrongRef {}
unsafe impl Send for WeakRef {}
unsafe impl Sync for WeakRef {}

impl SharedObject {
    /// Create a new shared object with `strong_count = 1` and external `weak_count = 0`
    /// (with `IMPLICIT_WEAK_BIT` set while any strong reference is alive).
    pub fn new(value: Value) -> Self {
        Self {
            strong_count: AtomicU64::new(1),
            weak_count: AtomicU64::new(IMPLICIT_WEAK_BIT),
            control_block_alive: AtomicBool::new(true),
            payload_destroyed: AtomicBool::new(false),
            value: Mutex::new(value),
            instance: None,
            #[cfg(test)]
            test_tombstone: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        }
    }
}

#[inline]
fn ensure_control_block(ptr: *mut SharedObject) {
    // SAFETY: `ptr` originates from `Box::into_raw` and remains valid while
    // `control_block_alive` is true. WeakRef/StrongRef ownership keeps the block
    // alive until the last weak/strong release calls `deallocate_control_block`.
    if !unsafe { (*std::ptr::addr_of!((*ptr).control_block_alive)).load(Ordering::Acquire) } {
        panic!("ARC control block use after free");
    }
}

#[inline]
fn count_to_value(n: u64) -> Value {
    Value::U64(n)
}

fn deallocate_control_block(ptr: *mut SharedObject) {
    // SAFETY: Called only on the unique transition where both `IMPLICIT_WEAK_BIT`
    // and all external weak counts reach zero, so no StrongRef/WeakRef still owns
    // this pointer. Scope field accesses before `Box::from_raw` to avoid aliasing UB.
    unsafe {
        #[cfg(test)]
        (*std::ptr::addr_of!((*ptr).test_tombstone)).fetch_add(1, Ordering::Relaxed);
        (*std::ptr::addr_of!((*ptr).control_block_alive)).store(false, Ordering::Release);
    }
    std::sync::atomic::fence(Ordering::Acquire);
    let _ = unsafe { Box::from_raw(ptr) };
}

/// Allocate a `share` binding: one strong owner, no weak refs yet.
pub fn allocate_share(value: Value) -> StrongRef {
    let ptr = Box::into_raw(Box::new(SharedObject::new(value)));
    StrongRef { ptr }
}

/// Increment the strong count with a CAS loop (overflow-safe).
fn increment_strong(ptr: *mut SharedObject) {
    ensure_control_block(ptr);
    let strong_atomic = unsafe { &*std::ptr::addr_of!((*ptr).strong_count) };
    let mut count = strong_atomic.load(Ordering::Relaxed);
    loop {
        if count >= MAX_REFCOUNT {
            panic!("StrongRef reference count overflow");
        }
        match strong_atomic.compare_exchange_weak(
            count,
            count + 1,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return,
            Err(actual) => count = actual,
        }
    }
}

/// Increment the weak count with a CAS loop (overflow-safe), preserving `IMPLICIT_WEAK_BIT`.
fn increment_weak(ptr: *mut SharedObject) {
    ensure_control_block(ptr);
    let weak_atomic = unsafe { &*std::ptr::addr_of!((*ptr).weak_count) };
    let mut count = weak_atomic.load(Ordering::Relaxed);
    loop {
        if (count & !IMPLICIT_WEAK_BIT) >= MAX_REFCOUNT {
            panic!("WeakRef reference count overflow");
        }
        match weak_atomic.compare_exchange_weak(
            count,
            count + 1,
            Ordering::Relaxed,
            Ordering::Relaxed,
        ) {
            Ok(_) => return,
            Err(actual) => count = actual,
        }
    }
}

/// Release one strong reference; destroy payload and atomically release the
/// implicit weak reference held by strong owners.
fn release_strong(ptr: *mut SharedObject) {
    ensure_control_block(ptr);
    // SAFETY: Access individual fields via `addr_of!` / `addr_of_mut!` so no
    // `&SharedObject` reference overlaps the mutable payload destruction.
    let prev_strong =
        unsafe { (*std::ptr::addr_of!((*ptr).strong_count)).fetch_sub(1, Ordering::Release) };
    if prev_strong != 1 {
        return;
    }

    // Last strong reference: synchronize with all prior accesses and concurrent upgrades.
    std::sync::atomic::fence(Ordering::Acquire);

    // Keep the implicit weak reference until payload destruction completes,
    // including when a payload destructor panics.
    struct ReleaseImplicitWeak(*mut SharedObject);
    impl Drop for ReleaseImplicitWeak {
        fn drop(&mut self) {
            let ptr = self.0;
            let prev = unsafe {
                (*std::ptr::addr_of!((*ptr).weak_count))
                    .fetch_and(!IMPLICIT_WEAK_BIT, Ordering::Release)
            };
            if prev == IMPLICIT_WEAK_BIT {
                std::sync::atomic::fence(Ordering::Acquire);
                deallocate_control_block(ptr);
            }
        }
    }
    let _implicit_weak = ReleaseImplicitWeak(ptr);

    // Destroy payload exactly once.
    unsafe {
        (*std::ptr::addr_of!((*ptr).payload_destroyed)).store(true, Ordering::Release);
        let payload = &*std::ptr::addr_of!((*ptr).value);
        let old = {
            let mut guard = payload.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *guard, Value::Null)
        };
        drop(old);
    }
}

/// Release one weak reference; free control block iff this transitions `weak_count`
/// from `1` to `0` (meaning `IMPLICIT_WEAK_BIT` was already cleared by final strong release).
fn release_weak(ptr: *mut SharedObject) {
    ensure_control_block(ptr);
    let prev_weak =
        unsafe { (*std::ptr::addr_of!((*ptr).weak_count)).fetch_sub(1, Ordering::Release) };
    if prev_weak != 1 {
        return;
    }

    std::sync::atomic::fence(Ordering::Acquire);
    deallocate_control_block(ptr);
}

/// Atomically try to upgrade a weak reference to a strong one.
pub unsafe fn try_upgrade_weak(ptr: *mut SharedObject) -> Option<StrongRef> {
    ensure_control_block(ptr);
    // SAFETY: WeakRef ownership guarantees the control block is alive; CAS on
    // strong_count cannot resurrect once it reaches zero (no 0 → 1 transition).
    // A weak upgrade can race with destruction of the payload. Borrow only
    // the atomic field, never the entire control block.
    let strong = unsafe { &*std::ptr::addr_of!((*ptr).strong_count) };
    let mut count = strong.load(Ordering::Acquire);
    loop {
        if count == 0 {
            return None;
        }
        if count >= MAX_REFCOUNT {
            panic!("StrongRef reference count overflow");
        }
        match strong.compare_exchange_weak(count, count + 1, Ordering::Acquire, Ordering::Relaxed) {
            Ok(_) => return Some(StrongRef { ptr }),
            Err(actual) => count = actual,
        }
    }
}

/// Create a weak reference from a strong one (increments weak count).
pub fn create_weak_from_strong(strong: &StrongRef) -> WeakRef {
    increment_weak(strong.ptr);
    WeakRef { ptr: strong.ptr }
}

/// Create a weak reference from an existing weak reference (increments weak count).
pub fn clone_weak(weak: &WeakRef) -> WeakRef {
    weak.clone()
}

#[inline]
pub unsafe fn strong_count(ptr: *mut SharedObject) -> u64 {
    ensure_control_block(ptr);
    unsafe { (*ptr).strong_count.load(Ordering::Acquire) }
}

#[inline]
pub unsafe fn weak_count(ptr: *mut SharedObject) -> u64 {
    ensure_control_block(ptr);
    unsafe { (*ptr).weak_count.load(Ordering::Acquire) & !IMPLICIT_WEAK_BIT }
}

#[inline]
pub unsafe fn is_alive(ptr: *mut SharedObject) -> bool {
    unsafe { strong_count(ptr) > 0 }
}

impl Clone for StrongRef {
    fn clone(&self) -> Self {
        increment_strong(self.ptr);
        Self { ptr: self.ptr }
    }
}

impl Drop for StrongRef {
    fn drop(&mut self) {
        release_strong(self.ptr);
    }
}

impl Clone for WeakRef {
    fn clone(&self) -> Self {
        increment_weak(self.ptr);
        Self { ptr: self.ptr }
    }
}

impl Drop for WeakRef {
    fn drop(&mut self) {
        release_weak(self.ptr);
    }
}

impl StrongRef {
    pub fn ptr_eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }

    /// Obtain a consistent snapshot without exposing an aliased reference.
    pub fn snapshot(&self) -> Value {
        let payload = unsafe { &*std::ptr::addr_of!((*self.ptr).value) };
        payload.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Validate object writes against the exact snapshot being published.
    /// Only the plain object path can retry. Instances and nested shares
    /// mutate through their own synchronized storage, and a user setter must
    /// never be repeated or run with the payload locked.
    pub(crate) fn edit_property(
        &self,
        mut edit: impl FnMut(&mut Value) -> Result<(), String>,
    ) -> Result<(), String> {
        loop {
            let mut candidate = self.snapshot();
            let Value::Object(fields) = &candidate else {
                return edit(&mut candidate);
            };
            // Keep the allocation alive across validation to prevent ABA.
            let original = fields.clone();
            edit(&mut candidate)?;
            // SAFETY: this owning reference keeps the control block alive.
            let payload = unsafe { &*std::ptr::addr_of!((*self.ptr).value) };
            let mut current = payload.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(&*current, Value::Object(now) if Arc::ptr_eq(now, &original)) {
                std::mem::swap(&mut *current, &mut candidate);
                drop(current);
                return Ok(());
            }
        }
    }

    /// Replace the payload atomically. Drop the previous value outside the lock.
    pub fn replace(&self, value: Value) {
        let payload = unsafe { &*std::ptr::addr_of!((*self.ptr).value) };
        let old = {
            let mut guard = payload.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *guard, value)
        };
        drop(old);
    }

    pub fn strong_count(&self) -> u64 {
        unsafe { strong_count(self.ptr) }
    }

    pub fn weak_count(&self) -> u64 {
        unsafe { weak_count(self.ptr) }
    }

    pub fn is_alive(&self) -> bool {
        unsafe { is_alive(self.ptr) }
    }

    pub fn invoke_method(&self, method: &str) -> Result<Value, String> {
        match method {
            "strong_count" => Ok(count_to_value(self.strong_count())),
            "weak_count" => Ok(count_to_value(self.weak_count())),
            "is_alive" => Ok(Value::Bool(self.is_alive())),
            _ => Err(format!(
                "Method '{}' not supported on strong reference",
                method
            )),
        }
    }
}

impl WeakRef {
    pub fn ptr_eq(&self, other: &Self) -> bool {
        match (self.instance(), other.instance()) {
            (Some(a), Some(b)) => a.id == b.id,
            _ => self.ptr == other.ptr,
        }
    }

    /// Whether this is a weak reference to a class instance.
    pub fn is_of_instance(&self) -> bool {
        self.instance().is_some()
    }

    fn instance(&self) -> Option<&WeakInstance> {
        // SAFETY: this WeakRef keeps the control block alive, and `instance`
        // is never changed after the block is made.
        unsafe { (*std::ptr::addr_of!((*self.ptr).instance)).as_deref() }
    }

    pub fn strong_count(&self) -> u64 {
        unsafe { strong_count(self.ptr) }
    }

    pub fn weak_count(&self) -> u64 {
        unsafe { weak_count(self.ptr) }
    }

    pub fn is_alive(&self) -> bool {
        if let Some(instance) = self.instance() {
            return instance.is_alive();
        }
        unsafe { is_alive(self.ptr) }
    }

    pub fn upgrade(&self) -> Option<StrongRef> {
        unsafe { try_upgrade_weak(self.ptr) }
    }

    pub fn invoke_method(&self, method: &str) -> Result<Value, String> {
        if let Some(instance) = self.instance() {
            return match method {
                "is_alive" => Ok(Value::Bool(instance.is_alive())),
                "upgrade" => Ok(instance.upgrade().map_or(Value::Null, Value::Instance)),
                _ => Err(adesh_runtime::weak_instance::unsupported(method)),
            };
        }
        match method {
            "strong_count" => Ok(count_to_value(self.strong_count())),
            "weak_count" => Ok(count_to_value(self.weak_count())),
            "is_alive" => Ok(Value::Bool(self.is_alive())),
            "upgrade" => Ok(match self.upgrade() {
                Some(sr) => Value::Share(sr),
                None => Value::Null,
            }),
            _ => Err(format!(
                "Method '{}' not supported on weak reference",
                method
            )),
        }
    }
}

/// A class instance, held without keeping it alive.
struct WeakInstance {
    id: u64,
    class_name: String,
    fields: std::sync::Weak<RwLock<crate::utils::collections::ObjectMap<Value>>>,
    class: std::sync::Weak<UserClass>,
    prop_cache: std::sync::Weak<RwLock<HashMap<String, Value>>>,
    layout: Option<std::sync::Weak<crate::types::field_layout::FieldLayout>>,
    raw: Option<std::sync::Weak<RwLock<Vec<u8>>>>,
    lifetime: std::sync::Weak<crate::memory::object_lifetime::InstanceLifetime>,
}

impl WeakInstance {
    fn new(instance: &UserInstance) -> Self {
        if instance.layout.is_none() {
            // A layout added later would not be seen through this reference.
            instance.lifetime.keep_unpacked();
        }
        Self {
            id: instance.lifetime.id,
            class_name: instance.class_name.clone(),
            fields: Arc::downgrade(&instance.fields),
            class: Arc::downgrade(&instance.class),
            prop_cache: Arc::downgrade(&instance.prop_cache),
            layout: instance.layout.as_ref().map(Arc::downgrade),
            raw: instance.raw.as_ref().map(Arc::downgrade),
            lifetime: Arc::downgrade(&instance.lifetime),
        }
    }

    fn is_alive(&self) -> bool {
        self.fields.strong_count() > 0
            && self
                .lifetime
                .upgrade()
                .is_some_and(|lifetime| !lifetime.is_ending())
    }

    fn upgrade(&self) -> Option<UserInstance> {
        let lifetime = self.lifetime.upgrade()?;
        if lifetime.is_ending() {
            return None;
        }
        let layout = match &self.layout {
            Some(layout) => Some(layout.upgrade()?),
            None => None,
        };
        let raw = match &self.raw {
            Some(raw) => Some(raw.upgrade()?),
            None => None,
        };
        Some(UserInstance {
            class_name: self.class_name.clone(),
            fields: self.fields.upgrade()?,
            class: self.class.upgrade()?,
            prop_cache: self.prop_cache.upgrade()?,
            layout,
            raw,
            lifetime,
        })
    }
}

/// A weak reference to a class instance.
pub fn weak_instance(instance: &UserInstance) -> WeakRef {
    let mut block = SharedObject::new(Value::Null);
    block.strong_count = AtomicU64::new(0);
    block.weak_count = AtomicU64::new(1);
    block.payload_destroyed = AtomicBool::new(true);
    block.instance = Some(Box::new(WeakInstance::new(instance)));
    WeakRef {
        ptr: Box::into_raw(Box::new(block)),
    }
}

/// What `weak value` gives.
pub fn weak_of(value: Value) -> Result<Value, String> {
    match value {
        Value::Share(strong) => Ok(Value::Weak(create_weak_from_strong(&strong))),
        Value::Weak(weak) => Ok(Value::Weak(weak)),
        Value::Instance(instance) => Ok(Value::Weak(weak_instance(&instance))),
        Value::Ref(inner, _) => weak_of(*inner),
        _ => Err("Cannot create weak reference from non-shared value".to_string()),
    }
}

/// Dispatch ARC introspection / upgrade methods for `Value::Share` and `Value::Weak`.
pub fn invoke_arc_method(value: &Value, method: &str) -> Result<Value, String> {
    match value {
        Value::Share(sr) => sr.invoke_method(method),
        Value::Weak(wr) => wr.invoke_method(method),
        _ => Err(format!(
            "Method '{}' only available on shared objects",
            method
        )),
    }
}

/// Returns true when `method` is an ARC introspection / upgrade API.
#[inline]
pub fn is_arc_method(method: &str) -> bool {
    matches!(
        method,
        "strong_count" | "weak_count" | "is_alive" | "upgrade"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::sync::atomic::Ordering;

    /// Clone the per-object deallocation tombstone. It remains readable after
    /// the control block is freed, and it counts only this object — parallel
    /// tests no longer interfere with each other's drop accounting.
    fn tombstone_of(ptr: *mut SharedObject) -> std::sync::Arc<AtomicUsize> {
        unsafe { (*ptr).test_tombstone.clone() }
    }

    /// Payload destroyed exactly once (set under the final-release gate).
    unsafe fn payload_destroyed_once(ptr: *mut SharedObject) -> bool {
        unsafe { (*ptr).payload_destroyed.load(Ordering::Acquire) }
    }

    #[test]
    fn share_starts_with_count_one() {
        let sr = allocate_share(Value::Number(1.0));
        assert_eq!(sr.strong_count(), 1);
        assert_eq!(sr.weak_count(), 0);
    }

    #[test]
    fn strong_clone_increments_count() {
        let sr = allocate_share(Value::Number(1.0));
        let sr2 = sr.clone();
        assert_eq!(sr.strong_count(), 2);
        drop(sr2);
        assert_eq!(sr.strong_count(), 1);
    }

    #[test]
    fn weak_does_not_increment_strong() {
        let sr = allocate_share(Value::Number(1.0));
        let wr = create_weak_from_strong(&sr);
        assert_eq!(sr.strong_count(), 1);
        assert_eq!(wr.weak_count(), 1);
        drop(wr);
    }

    #[test]
    fn payload_destroyed_when_last_strong_drops_weak_survives() {
        let sr = allocate_share(Value::Number(42.0));
        let wr = create_weak_from_strong(&sr);
        drop(sr);
        assert!(!wr.is_alive());
        assert!(wr.upgrade().is_none());
        drop(wr);
    }

    #[test]
    fn upgrade_bumps_strong_temporarily() {
        let sr = allocate_share(Value::Number(1.0));
        let wr = create_weak_from_strong(&sr);
        let up = wr.upgrade().expect("upgrade while alive");
        assert_eq!(sr.strong_count(), 2);
        drop(up);
        assert_eq!(sr.strong_count(), 1);
        drop(wr);
    }

    #[test]
    fn control_block_freed_after_last_weak() {
        let sr = allocate_share(Value::Number(1.0));
        let tomb = tombstone_of(sr.ptr);
        let wr = create_weak_from_strong(&sr);
        drop(sr);
        assert!(unsafe { payload_destroyed_once(wr.ptr) });
        // Control block survives the weak reference.
        assert_eq!(tomb.load(Ordering::Acquire), 0);
        drop(wr);
        // ... and is freed exactly once by the final weak release.
        assert_eq!(tomb.load(Ordering::Acquire), 1);
    }

    #[test]
    fn panic_during_payload_drop_releases_implicit_weak() {
        use crate::parsing::ast::NativeFn;
        struct PanicOnDrop;
        impl Drop for PanicOnDrop {
            fn drop(&mut self) {
                panic!("injected payload destructor panic");
            }
        }
        let panic = PanicOnDrop;
        let strong = allocate_share(Value::Function(NativeFn(std::sync::Arc::new(
            move |_, _| {
                let _ = &panic;
                Ok(Value::Null)
            },
        ))));
        let tomb = tombstone_of(strong.ptr);
        let weak = create_weak_from_strong(&strong);
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(strong))).is_err());
        assert!(weak.upgrade().is_none());
        assert_eq!(tomb.load(Ordering::Acquire), 0);
        drop(weak);
        assert_eq!(tomb.load(Ordering::Acquire), 1);
    }

    #[test]
    fn concurrent_field_writes_preserve_both_updates() {
        let owner = allocate_share(Value::Object(Default::default()));
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for field in ["left", "right"] {
                let object = owner.clone();
                let start = &barrier;
                scope.spawn(move || {
                    let mut first = true;
                    object
                        .edit_property(|payload| {
                            if first {
                                first = false;
                                start.wait();
                            }
                            let Value::Object(fields) = payload else {
                                panic!("missing object")
                            };
                            Arc::make_mut(fields).insert(field.into(), Value::Bool(true));
                            Ok(())
                        })
                        .unwrap();
                });
            }
        });
        let Value::Object(fields) = owner.snapshot() else {
            panic!("missing object")
        };
        for key in ["left", "right"] {
            assert!(matches!(fields.get(key), Some(Value::Bool(true))));
        }
        let err = owner.edit_property(|payload| {
            *payload = Value::Null;
            Err("rejected".into())
        });
        assert!(err.is_err());
        assert!(matches!(owner.snapshot(), Value::Object(_)));
    }

    #[test]
    fn shared_payload_snapshots_and_replacement_are_thread_safe() {
        let owner = allocate_share(Value::Str("initial".into()));
        let writer = owner.clone();
        let thread = std::thread::spawn(move || {
            for i in 0..1000 {
                writer.replace(Value::Str(format!("value-{i}")));
            }
        });
        for _ in 0..1000 {
            assert!(matches!(owner.snapshot(), Value::Str(_)));
        }
        thread.join().unwrap();
        assert!(matches!(owner.snapshot(), Value::Str(s) if s == "value-999"));
    }

    #[test]
    fn concurrent_upgrade_race_with_final_drop() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::thread;

        for _ in 0..32 {
            let sr = allocate_share(Value::Number(1.0));
            let wr = create_weak_from_strong(&sr);
            let wr_for_thread = wr.clone();
            let done = Arc::new(AtomicBool::new(false));
            let done_for_thread = Arc::clone(&done);

            let t1 = thread::spawn(move || {
                while !done_for_thread.load(Ordering::Acquire) {
                    if let Some(up) = wr_for_thread.upgrade() {
                        drop(up);
                    }
                }
            });

            drop(sr);
            done.store(true, Ordering::Release);
            t1.join().unwrap();
            drop(wr);
        }
    }

    #[test]
    fn full_lifecycle_payload_dropped_once_control_block_survives_weak() {
        let marker = Value::Number(99.0);
        let sr = allocate_share(marker);
        let tomb = tombstone_of(sr.ptr);
        let wr = create_weak_from_strong(&sr);

        assert_eq!(sr.strong_count(), 1);
        assert_eq!(wr.weak_count(), 1);
        assert!(wr.is_alive());

        drop(sr);
        assert!(unsafe { payload_destroyed_once(wr.ptr) });
        assert_eq!(tomb.load(Ordering::Acquire), 0);
        assert!(!wr.is_alive());
        assert!(wr.upgrade().is_none());

        drop(wr);
        assert_eq!(tomb.load(Ordering::Acquire), 1);
    }

    #[test]
    fn upgrade_never_resurrects_after_payload_destroyed() {
        for _ in 0..10_000 {
            let sr = allocate_share(Value::Number(1.0));
            let wr = create_weak_from_strong(&sr);
            drop(sr);
            assert!(!wr.is_alive());
            for _ in 0..8 {
                assert!(wr.upgrade().is_none());
            }
            drop(wr);
        }
    }

    #[test]
    fn adversarial_upgrade_vs_final_strong_release() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::thread;

        for _ in 0..1_000 {
            let sr = allocate_share(Value::Number(1.0));
            let tomb = tombstone_of(sr.ptr);
            let wr = create_weak_from_strong(&sr);
            let wr_for_thread = wr.clone();
            let done = Arc::new(AtomicBool::new(false));
            let done_for_thread = Arc::clone(&done);

            let t1 = thread::spawn(move || {
                while !done_for_thread.load(Ordering::Acquire) {
                    if let Some(up) = wr_for_thread.upgrade() {
                        drop(up);
                    }
                }
            });

            drop(sr);
            done.store(true, Ordering::Release);
            t1.join().unwrap();

            // The payload drop happens exactly once, even under the upgrade
            // race: the final-release gate is the single writer of the flag.
            assert!(unsafe { payload_destroyed_once(wr.ptr) });
            assert!(!wr.is_alive());
            assert!(wr.upgrade().is_none());
            drop(wr);
            assert_eq!(tomb.load(Ordering::Acquire), 1);
        }
    }

    #[test]
    fn randomized_concurrent_arc_operations() {
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;
        use std::thread;

        for seed in 0..50 {
            let sr = allocate_share(Value::Number(seed as f64));
            let tomb = tombstone_of(sr.ptr);
            let wr = create_weak_from_strong(&sr);
            let done = Arc::new(AtomicBool::new(false));

            let mut handles = Vec::new();
            for worker in 0..4 {
                let strong = sr.clone();
                let weak = wr.clone();
                let done = Arc::clone(&done);

                handles.push(thread::spawn(move || {
                    let mut local_strongs: Vec<StrongRef> = Vec::new();
                    let mut local_weaks: Vec<WeakRef> = Vec::new();
                    let mut step: u32 = (seed + worker) as u32;

                    while !done.load(Ordering::Acquire) {
                        step = step.wrapping_mul(1_103_515_245).wrapping_add(12_345) & 0x7fffffff;
                        match step % 7 {
                            0 => local_strongs.push(strong.clone()),
                            1 => {
                                if let Some(up) = weak.upgrade() {
                                    local_strongs.push(up);
                                }
                            }
                            2 => local_weaks.push(weak.clone()),
                            3 => {
                                if !local_strongs.is_empty() {
                                    local_strongs.pop();
                                }
                            }
                            4 => {
                                if !local_weaks.is_empty() {
                                    local_weaks.pop();
                                }
                            }
                            5 => {
                                if !local_strongs.is_empty() {
                                    local_strongs.push(local_strongs[0].clone());
                                }
                            }
                            _ => {
                                if !local_weaks.is_empty() {
                                    local_weaks.push(local_weaks[0].clone());
                                }
                            }
                        }
                    }

                    local_strongs.clear();
                    local_weaks.clear();
                }));
            }

            drop(sr);
            done.store(true, Ordering::Release);
            for h in handles {
                h.join().unwrap();
            }

            assert!(unsafe { payload_destroyed_once(wr.ptr) });
            drop(wr);
            assert_eq!(tomb.load(Ordering::Acquire), 1);
        }
    }

    #[test]
    fn upgrade_never_transitions_zero_to_one() {
        let sr = allocate_share(Value::Number(1.0));
        let wr = create_weak_from_strong(&sr);
        drop(sr);
        assert_eq!(unsafe { strong_count(wr.ptr) }, 0);
        assert!(wr.upgrade().is_none());
        assert_eq!(unsafe { strong_count(wr.ptr) }, 0);
        drop(wr);
    }

    #[test]
    fn three_way_concurrent_upgrade_strong_drop_weak() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        use std::thread;

        for _ in 0..500 {
            let sr = allocate_share(Value::Number(1.0));
            let tomb = tombstone_of(sr.ptr);
            let wr = create_weak_from_strong(&sr);
            let wr_upgrade = wr.clone();
            let wr_shuffle = wr.clone();

            let strong_dropped = Arc::new(AtomicBool::new(false));
            let strong_dropped_for_a = Arc::clone(&strong_dropped);
            let post_drop_upgrades = Arc::new(AtomicUsize::new(0));
            let post_drop_upgrades_for_a = Arc::clone(&post_drop_upgrades);

            let upgrade_thread = thread::spawn(move || {
                while !strong_dropped_for_a.load(Ordering::Acquire) {
                    if let Some(up) = wr_upgrade.upgrade() {
                        drop(up);
                    }
                }
                for _ in 0..256 {
                    if wr_upgrade.upgrade().is_some() {
                        post_drop_upgrades_for_a.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });

            let weak_thread = thread::spawn(move || {
                let mut locals: Vec<WeakRef> = Vec::new();
                for _ in 0..512 {
                    locals.push(wr_shuffle.clone());
                    if locals.len() > 8 {
                        locals.pop();
                    }
                }
                locals.clear();
            });

            drop(sr);
            strong_dropped.store(true, Ordering::Release);

            upgrade_thread.join().unwrap();
            weak_thread.join().unwrap();

            assert_eq!(post_drop_upgrades.load(Ordering::Acquire), 0);
            assert!(unsafe { payload_destroyed_once(wr.ptr) });
            assert!(!wr.is_alive());
            drop(wr);
            assert_eq!(tomb.load(Ordering::Acquire), 1);
        }
    }

    #[test]
    fn concurrent_strong_clone_drop() {
        use std::thread;

        let sr = allocate_share(Value::Number(0.0));
        let handles: Vec<_> = (0..10)
            .map(|_| {
                let s = sr.clone();
                thread::spawn(move || {
                    for _ in 0..1000 {
                        let c = s.clone();
                        drop(c);
                    }
                })
            })
            .collect();

        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(sr.strong_count(), 1);
    }

    #[test]
    fn concurrent_final_strong_and_final_weak_drop_frees_once() {
        use std::sync::{Arc, Barrier};
        use std::thread;

        for _ in 0..500 {
            let sr = allocate_share(Value::Number(7.0));
            let tomb = tombstone_of(sr.ptr);
            let wr = create_weak_from_strong(&sr);
            let barrier = Arc::new(Barrier::new(2));
            let b2 = Arc::clone(&barrier);

            let t = thread::spawn(move || {
                b2.wait();
                drop(wr);
            });

            barrier.wait();
            drop(sr);
            t.join().unwrap();
            assert_eq!(tomb.load(Ordering::Acquire), 1);
        }
    }
}
