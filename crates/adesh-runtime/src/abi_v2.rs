//! Version 2 ABI. See docs/runtime-abi-v2 for the wire contract.
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};

pub const VERSION: u32 = 2;
pub const FEATURE_HANDLES: u64 = 1;
pub const FEATURE_TAGGED_VALUES: u64 = 2;
pub const FEATURES: u64 = FEATURE_HANDLES | FEATURE_TAGGED_VALUES;

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Ok = 0,
    VersionMismatch = 1,
    Unsupported = 2,
    InvalidHandle = 3,
    InvalidPointer = 4,
    AllocationFailure = 5,
    TypeMismatch = 6,
    RuntimeFailure = 7,
    Ownership = 8,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Descriptor {
    pub version: u32,
    pub size: u32,
    pub features: u64,
}

pub fn negotiate(version: u32, required: u64) -> Result<Descriptor, Status> {
    if version != VERSION {
        return Err(Status::VersionMismatch);
    }
    if required & !FEATURES != 0 {
        return Err(Status::Unsupported);
    }
    Ok(Descriptor {
        version: VERSION,
        size: std::mem::size_of::<Descriptor>() as u32,
        features: FEATURES,
    })
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Handle {
    pub runtime: u64,
    pub token: u64,
}

// Integers at the boundary are validated before conversion to internal enums.
pub const NULL: u32 = 0;
pub const BOOL: u32 = 1;
pub const I64: u32 = 2;
pub const F64: u32 = 3;
pub const REF: u32 = 4;
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Value {
    pub tag: u32,
    pub reserved: u32,
    pub payload: u64,
    pub runtime: u64,
}
impl Value {
    pub fn validate(self) -> Result<Self, Status> {
        if self.reserved != 0 {
            return Err(Status::TypeMismatch);
        }
        match self.tag {
            NULL if self.payload == 0 && self.runtime == 0 => Ok(self),
            BOOL if self.payload <= 1 && self.runtime == 0 => Ok(self),
            I64 | F64 if self.runtime == 0 => Ok(self),
            REF if self.runtime != 0 && self.payload != 0 => Ok(self),
            _ => Err(Status::TypeMismatch),
        }
    }
}

struct Slot<T> {
    generation: u32,
    value: Option<T>,
}
struct Table<T> {
    slots: Vec<Slot<T>>,
    free: Vec<u32>,
}
static NEXT_RUNTIME: AtomicU64 = AtomicU64::new(1);

/// Each instance owns its handles. Operations are serialized; references never
/// escape the lock. Transfer consumes the old token and issues a fresh one.
pub struct HandleTable<T> {
    id: u64,
    table: Mutex<Table<T>>,
}
impl<T> HandleTable<T> {
    pub fn new() -> Result<Self, Status> {
        let id = NEXT_RUNTIME
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| Status::RuntimeFailure)?;
        Ok(Self {
            id,
            table: Mutex::new(Table {
                slots: Vec::new(),
                free: Vec::new(),
            }),
        })
    }
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Table<T>>, Status> {
        self.table.lock().map_err(|_| Status::RuntimeFailure)
    }
    fn index(&self, table: &Table<T>, h: Handle) -> Result<usize, Status> {
        if h.runtime != self.id {
            return Err(Status::InvalidHandle);
        }
        let index = h.token as u32 as usize;
        let generation = (h.token >> 32) as u32;
        let slot = table.slots.get(index).ok_or(Status::InvalidHandle)?;
        if generation == 0 || slot.generation != generation || slot.value.is_none() {
            return Err(Status::InvalidHandle);
        }
        Ok(index)
    }
    fn insert_locked(&self, table: &mut Table<T>, value: T) -> Result<Handle, Status> {
        let index = if let Some(i) = table.free.pop() {
            table.slots[i as usize].value = Some(value);
            i
        } else {
            let i = u32::try_from(table.slots.len()).map_err(|_| Status::AllocationFailure)?;
            table
                .slots
                .try_reserve(1)
                .map_err(|_| Status::AllocationFailure)?;
            table.slots.push(Slot {
                generation: 1,
                value: Some(value),
            });
            i
        };
        Ok(Handle {
            runtime: self.id,
            token: ((table.slots[index as usize].generation as u64) << 32) | index as u64,
        })
    }
    pub fn insert(&self, value: T) -> Result<Handle, Status> {
        self.insert_locked(&mut *self.lock()?, value)
    }
    pub fn with<R>(&self, h: Handle, f: impl FnOnce(&T) -> Result<R, Status>) -> Result<R, Status> {
        let table = self.lock()?;
        let i = self.index(&table, h)?;
        f(table.slots[i].value.as_ref().ok_or(Status::InvalidHandle)?)
    }
    fn take_locked(&self, table: &mut Table<T>, h: Handle) -> Result<T, Status> {
        let i = self.index(table, h)?;
        let slot = &mut table.slots[i];
        let value = slot.value.take().ok_or(Status::InvalidHandle)?;
        // Retire instead of wrapping. Failure to reserve also retires the slot.
        if slot.generation < u32::MAX {
            slot.generation += 1;
            if table.free.try_reserve(1).is_ok() {
                table.free.push(i as u32);
            }
        }
        Ok(value)
    }
    pub fn remove(&self, h: Handle) -> Result<T, Status> {
        self.take_locked(&mut *self.lock()?, h)
    }
    pub fn transfer(&self, h: Handle) -> Result<Handle, Status> {
        let mut table = self.lock()?;
        // Reserve capacity before consuming ownership, including the retirement case.
        table
            .slots
            .try_reserve(1)
            .map_err(|_| Status::AllocationFailure)?;
        let value = self.take_locked(&mut table, h)?;
        self.insert_locked(&mut table, value)
    }
}

/// Contain unwinding panics. A hostile panic payload may panic on drop, so
/// deliberately leak it on this exceptional path. Abort-mode panics cannot be caught.
pub fn boundary<T>(f: impl FnOnce() -> Result<T, Status>) -> Result<T, Status> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(result) => result,
        Err(payload) => {
            std::mem::forget(payload);
            Err(Status::RuntimeFailure)
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Negotiation {
    pub status: u32,
    pub reserved: u32,
    pub descriptor: Descriptor,
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_v2_negotiate(version: u32, required: u64) -> Negotiation {
    match boundary(|| negotiate(version, required)) {
        Ok(descriptor) => Negotiation {
            status: Status::Ok as u32,
            reserved: 0,
            descriptor,
        },
        Err(status) => Negotiation {
            status: status as u32,
            reserved: 0,
            descriptor: Descriptor::default(),
        },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    String,
    Array,
    Tuple,
    Object,
}

/// Internal representation. No Rust layout is exposed to foreign callers.
pub struct Entry {
    pub kind: Kind,
    pub value: crate::RuntimeValue,
}

static VALUES: std::sync::OnceLock<Result<HandleTable<Entry>, Status>> = std::sync::OnceLock::new();
fn values() -> Result<&'static HandleTable<Entry>, Status> {
    VALUES
        .get_or_init(HandleTable::new)
        .as_ref()
        .map_err(|s| *s)
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Reply {
    pub status: u32,
    pub reserved: u32,
    pub value: Value,
}

fn reply(result: Result<Value, Status>) -> Reply {
    match result {
        Ok(value) => Reply {
            status: Status::Ok as u32,
            reserved: 0,
            value,
        },
        Err(status) => Reply {
            status: status as u32,
            reserved: 0,
            value: Value::default(),
        },
    }
}
fn handle(value: Value) -> Result<Handle, Status> {
    value.validate()?;
    if value.tag != REF {
        return Err(Status::TypeMismatch);
    }
    Ok(Handle {
        runtime: value.runtime,
        token: value.payload,
    })
}
fn reference(h: Handle) -> Value {
    Value {
        tag: REF,
        reserved: 0,
        payload: h.token,
        runtime: h.runtime,
    }
}

/// Adapter for engine-owned values. The returned reference owns one table entry.
pub fn store(kind: Kind, value: crate::RuntimeValue) -> Result<Value, Status> {
    let valid = matches!(
        (&kind, &value),
        (Kind::String, crate::RuntimeValue::String(_))
            | (Kind::Array, crate::RuntimeValue::Array(_))
            | (Kind::Tuple, crate::RuntimeValue::Tuple(_))
            | (Kind::Object, crate::RuntimeValue::Object(_))
    );
    if !valid {
        return Err(Status::TypeMismatch);
    }
    values()?.insert(Entry { kind, value }).map(reference)
}
pub fn load(value: Value, expected: Kind) -> Result<crate::RuntimeValue, Status> {
    values()?.with(handle(value)?, |entry| {
        if entry.kind != expected {
            return Err(Status::TypeMismatch);
        }
        Ok(entry.value.clone())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_v2_validate(value: Value) -> u32 {
    match boundary(|| {
        value.validate()?;
        if value.tag == REF {
            values()?.with(handle(value)?, |_| Ok(()))?;
        }
        Ok(())
    }) {
        Ok(()) => Status::Ok as u32,
        Err(s) => s as u32,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_v2_release(value: Value) -> u32 {
    match boundary(|| {
        drop(values()?.remove(handle(value)?)?);
        Ok(())
    }) {
        Ok(()) => Status::Ok as u32,
        Err(s) => s as u32,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_v2_transfer(value: Value) -> Reply {
    reply(boundary(|| {
        values()?.transfer(handle(value)?).map(reference)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn layout_and_negotiation() {
        assert_eq!(std::mem::size_of::<Descriptor>(), 16);
        assert_eq!(std::mem::size_of::<Value>(), 24);
        assert_eq!(std::mem::size_of::<Handle>(), 16);
        assert_eq!(std::mem::size_of::<Reply>(), 32);
        assert_eq!(negotiate(1, 0), Err(Status::VersionMismatch));
        assert_eq!(negotiate(2, 1 << 63), Err(Status::Unsupported));
        assert!(negotiate(2, FEATURES).is_ok());
    }
    #[test]
    fn lifecycle_and_transfer() {
        let a = HandleTable::new().unwrap();
        let b = HandleTable::<i32>::new().unwrap();
        let h = a.insert(42).unwrap();
        assert_eq!(b.remove(h), Err(Status::InvalidHandle));
        let moved = a.transfer(h).unwrap();
        assert_eq!(a.remove(h), Err(Status::InvalidHandle));
        assert_eq!(a.remove(moved), Ok(42));
        assert_eq!(a.remove(moved), Err(Status::InvalidHandle));
        assert_eq!(
            a.remove(Handle {
                runtime: h.runtime,
                token: u64::MAX
            }),
            Err(Status::InvalidHandle)
        );
    }
    #[test]
    fn retire_on_generation_exhaustion() {
        let table = HandleTable::new().unwrap();
        let h = table.insert(1).unwrap();
        table.table.lock().unwrap().slots[0].generation = u32::MAX;
        let last = Handle {
            runtime: h.runtime,
            token: (u32::MAX as u64) << 32,
        };
        assert_eq!(table.remove(last), Ok(1));
        assert_eq!(table.insert(2).unwrap().token as u32, 1);
    }
    #[test]
    fn concurrent_release() {
        let table = std::sync::Arc::new(HandleTable::new().unwrap());
        let h = table.insert(7).unwrap();
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let table = table.clone();
                std::thread::spawn(move || table.remove(h).is_ok())
            })
            .collect();
        assert_eq!(
            threads
                .into_iter()
                .map(|t| t.join().unwrap() as usize)
                .sum::<usize>(),
            1
        );
    }
    #[test]
    fn panic_payload_drop_is_not_run() {
        struct Bomb;
        impl Drop for Bomb {
            fn drop(&mut self) {
                panic!("payload dropped");
            }
        }
        let r = boundary::<()>(|| std::panic::panic_any(Bomb));
        assert_eq!(r, Err(Status::RuntimeFailure));
    }
    #[test]
    fn ffi_values_and_forgery() {
        let v = store(Kind::String, crate::RuntimeValue::String("hello".into())).unwrap();
        assert!(matches!(load(v, Kind::Array), Err(Status::TypeMismatch)));
        let moved = adesh_v2_transfer(v);
        assert_eq!(moved.status, Status::Ok as u32);
        assert_eq!(adesh_v2_validate(v), Status::InvalidHandle as u32);
        assert_eq!(adesh_v2_release(moved.value), Status::Ok as u32);
        assert_eq!(adesh_v2_release(moved.value), Status::InvalidHandle as u32);
        for tag in 0..256 {
            let v = Value {
                tag,
                reserved: u32::MAX,
                payload: u64::MAX,
                runtime: u64::MAX,
            };
            assert_eq!(adesh_v2_validate(v), Status::TypeMismatch as u32);
        }
    }
}

/// Convert supported runtime values to the wire representation. Composite
/// references own a fresh entry; callers must release or transfer it.
pub fn encode(value: crate::RuntimeValue) -> Result<Value, Status> {
    use crate::RuntimeValue as R;
    let primitive = |tag, payload| Value {
        tag,
        reserved: 0,
        payload,
        runtime: 0,
    };
    match value {
        R::Null => Ok(Value::default()),
        R::Bool(v) => Ok(primitive(BOOL, v as u64)),
        R::Int(v) | R::I64(v) => Ok(primitive(I64, v as u64)),
        R::Float(v) | R::F64(v) => Ok(primitive(F64, v.to_bits())),
        v @ R::String(_) => store(Kind::String, v),
        v @ R::Array(_) => store(Kind::Array, v),
        v @ R::Tuple(_) => store(Kind::Tuple, v),
        v @ R::Object(_) => store(Kind::Object, v),
        _ => Err(Status::Unsupported),
    }
}

/// Copy a wire value into engine-owned storage. The caller retains ownership
/// of the wire reference. Unsupported entry kinds fail explicitly.
pub fn decode(value: Value) -> Result<crate::RuntimeValue, Status> {
    use crate::RuntimeValue as R;
    value.validate()?;
    match value.tag {
        NULL => Ok(R::Null),
        BOOL => Ok(R::Bool(value.payload != 0)),
        I64 => Ok(R::Int(value.payload as i64)),
        F64 => Ok(R::Float(f64::from_bits(value.payload))),
        REF => values()?.with(handle(value)?, |entry| Ok(entry.value.clone())),
        _ => Err(Status::TypeMismatch),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_v2_index(value: Value, index: u64) -> Reply {
    reply(boundary(|| {
        let i = usize::try_from(index).map_err(|_| Status::InvalidHandle)?;
        let item = values()?.with(handle(value)?, |entry| match &entry.value {
            crate::RuntimeValue::Array(items) | crate::RuntimeValue::Tuple(items) => {
                items.get(i).cloned().ok_or(Status::InvalidHandle)
            }
            _ => Err(Status::TypeMismatch),
        })?;
        encode(item)
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_v2_append(array: Value, item: Value) -> Reply {
    reply(boundary(|| {
        let mut array = match load(array, Kind::Array)? {
            crate::RuntimeValue::Array(items) => items,
            _ => return Err(Status::TypeMismatch),
        };
        let item = decode(item)?;
        array
            .try_reserve(1)
            .map_err(|_| Status::AllocationFailure)?;
        array.push(item);
        encode(crate::RuntimeValue::Array(array))
    }))
}

/// Construct an owned UTF-8 string from a borrowed byte range.
///
/// # Safety
/// For nonzero length, the caller must provide a readable allocation of
/// `len` bytes, valid and immutable for the duration of this call. A null
/// pointer is accepted only for an empty range. Pointer validity cannot be
/// established by this function.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adesh_v2_string_new(ptr: *const u8, len: usize) -> Reply {
    reply(boundary(|| {
        if len > isize::MAX as usize || (len != 0 && ptr.is_null()) {
            return Err(Status::InvalidPointer);
        }
        let bytes = if len == 0 {
            &[]
        } else {
            // SAFETY: caller guarantees the borrowed allocation and lifetime.
            unsafe { std::slice::from_raw_parts(ptr, len) }
        };
        let text = std::str::from_utf8(bytes).map_err(|_| Status::TypeMismatch)?;
        let mut owned = String::new();
        owned
            .try_reserve_exact(len)
            .map_err(|_| Status::AllocationFailure)?;
        owned.push_str(text);
        encode(crate::RuntimeValue::String(owned))
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_v2_array_new() -> Reply {
    reply(boundary(|| {
        encode(crate::RuntimeValue::Array(Vec::new().into()))
    }))
}

#[cfg(test)]
mod operation_tests {
    use super::*;
    #[test]
    fn string_and_array_operations() {
        let input = b"hello";
        let s = unsafe { adesh_v2_string_new(input.as_ptr(), input.len()) };
        assert_eq!(s.status, 0);
        let a = adesh_v2_array_new();
        let b = adesh_v2_append(a.value, s.value);
        assert_eq!(b.status, 0);
        let item = adesh_v2_index(b.value, 0);
        assert!(matches!(decode(item.value), Ok(crate::RuntimeValue::String(t)) if t == "hello"));
        for v in [s.value, a.value, b.value, item.value] {
            assert_eq!(adesh_v2_release(v), 0);
        }
        assert_eq!(
            unsafe { adesh_v2_string_new(std::ptr::null(), 1) }.status,
            Status::InvalidPointer as u32
        );
        assert_eq!(
            unsafe { adesh_v2_string_new([255u8].as_ptr(), 1) }.status,
            Status::TypeMismatch as u32
        );
    }
}

#[cfg(test)]
mod boundary_fuzz_tests {
    use super::*;

    #[test]
    fn arbitrary_wire_words_are_rejected_or_validated_without_dereferencing() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        fn next(s: &mut u64) -> u64 {
            *s ^= *s << 13;
            *s ^= *s >> 7;
            *s ^= *s << 17;
            *s
        }
        for i in 0..100_000 {
            let tag = if i % 2 == 0 {
                (next(&mut state) % 8) as u32
            } else {
                next(&mut state) as u32
            };
            let value = Value {
                tag,
                reserved: if i % 3 == 0 {
                    next(&mut state) as u32
                } else {
                    0
                },
                payload: next(&mut state),
                runtime: if i % 4 == 0 { 0 } else { next(&mut state) },
            };
            let status = adesh_v2_validate(value);
            assert!(
                status == Status::Ok as u32
                    || status == Status::TypeMismatch as u32
                    || status == Status::InvalidHandle as u32
            );
        }
    }
}
