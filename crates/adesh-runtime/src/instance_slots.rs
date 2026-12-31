//! Class instances and structs with a few fields, kept outside the handle table.
//!
//! An instance here is one [`Slot`]: its owners, its class and its fields next
//! to each other. A class has a [`Shape`] that gives each field name a fixed
//! position, so instances hold no names. Creating or destroying one allocates
//! nothing: slots are used again.
//!
//! An instance with more fields than a slot has gets several slots in a row.
//! The first one is the instance. The others only have fields, and are free as
//! far as their handle and owners go.
//!
//! The handle of an instance is the number of its slot and the generation of
//! that slot, which changes when the instance leaves. An old handle, or an
//! integer that looks like a handle, therefore matches nothing.
//!
//! Only the operations here know about slots. Everything else goes through
//! [`crate::lock_shard`], which moves the instance to the handle table first.
//! It keeps its handle and stays there. So an instance is in one place at any
//! time, and the general code works on it unchanged.
//!
//! A struct is a value: a container copies it, and two with equal fields are
//! equal. So the functions that are about the identity of an instance do not
//! know structs, and the general code does those things in the table.
//!
//! An enum value is a value too. Its shape is its variant, which has no names,
//! and its payload is the first field. So whatever asks for a field by name
//! leaves it to the general code.
//!
//! Compiled code reads and writes numbers in slots itself, see [`layout`]. It
//! takes no lock, so that ends when the program starts a thread.
//!
//! Locks: a shard may be locked before the slots, never after them. No value
//! is dropped while the slots are locked, because that can release others.

use crate::aligned_rows::AlignedRows;
use crate::enum_value::{EnumValue, Name as EnumName};
use crate::fields::{FieldMap, Name};
use crate::instance::InstanceRef;
use crate::object_lifetime::{DropFn, ObjectRecord};
use std::borrow::Cow;
use std::sync::atomic::{AtomicPtr, AtomicU64, Ordering};

use crate::{CLASS_TAG_KEY, HANDLE_TAG, RuntimeMutex, RuntimeValue, STRUCT_TAG_KEY};

/// Set in the handles of slots. Handles of the table count up from zero and
/// never get here.
const IN_SLOT: u64 = HANDLE_TAG | 0x1800_0000_0000_0000;
const _: () = assert!(IN_SLOT >> 60 == crate::OWNER_TAG >> 60);
const IN_SLOT_MASK: u64 = 0xF800_0000_0000_0000;
const GENERATION_BITS: u32 = 27;
/// How many slots are added at a time.
const MORE_SLOTS: usize = 64;
const _: () = assert!(MORE_SLOTS >= MAX_SPAN);
/// The fields in one slot.
// A slot is a line of the cache. Most of a tree or a list is links, so what
// counts is how many of its nodes are in the cache.
const SLOT_FIELDS: usize = 2;
/// An instance has at most this many slots.
const MAX_SPAN: usize = 24;
/// How many more slots the instances of a class get that needed more.
const MORE_SPAN: usize = 3;

/// Instances with more fields are in the handle table.
pub const MAX_FIELDS: usize = MAX_SPAN * SLOT_FIELDS;

/// The slots that an instance with `fields` fields needs.
const fn span_for(fields: usize) -> usize {
    let span = fields.div_ceil(SLOT_FIELDS);
    // Fields that no declaration tells about.
    if span == 0 { MORE_SPAN } else { span }
}

/// Whether `handle` can be the handle of a slot.
#[inline]
pub(crate) const fn may_be_in_slot(handle: u64) -> bool {
    handle & IN_SLOT_MASK == IN_SLOT
}

/// What compiled code knows about slots.
pub mod layout {
    use super::{Field, Slot, SlotTable};
    use std::mem::{offset_of, size_of};

    /// The symbol of the [`SlotTable`] of the program.
    pub const TABLE: &str = "adesh_rt_slots";
    pub const TABLE_BASE: i32 = offset_of!(SlotTable, base) as i32;
    pub const TABLE_BYTES: i32 = offset_of!(SlotTable, bytes) as i32;
    /// Eight bytes that change whenever a [`super::NewCache`] is out of date.
    pub const TABLE_EPOCH: i32 = offset_of!(SlotTable, epoch) as i32;

    pub const SLOT_SHIFT: u32 = size_of::<Slot>().trailing_zeros();
    pub const HANDLE: i32 = offset_of!(Slot, handle) as i32;
    pub const SHAPE: i32 = offset_of!(Slot, shape) as i32;
    pub const OWNERS: i32 = offset_of!(Slot, owners) as i32;
    /// A byte: how many fields were written.
    pub const WRITTEN: i32 = offset_of!(Slot, written) as i32;
    /// A byte: one for a class instance, zero for a value.
    pub const IS_CLASS: i32 = offset_of!(Slot, is_class) as i32;
    /// Two bytes, which are [`WHOLE`] when the constructor is done.
    pub const COMPLETE: i32 = offset_of!(Slot, complete) as i32;
    pub const WHOLE: i64 = 0x0101;
    /// Four bytes that are different each time the slot is used.
    pub const GENERATION: i32 = offset_of!(Slot, generation) as i32;
    /// The upper bits of each handle of a slot. The generation goes in the
    /// upper half too, and the number of the slot in the lower one.
    pub const IN_SLOT: u64 = super::IN_SLOT;
    /// In a free slot, [`SHAPE`] has the number of the next free one.
    pub const NEXT: i32 = SHAPE;
    // Compiled code writes the shape and the owners at once, and what follows
    // the generation too.
    const _: () = assert!(SHAPE % 8 == 0 && OWNERS == SHAPE + 4);
    const _: () = assert!(WRITTEN % 4 == 0 && IS_CLASS == WRITTEN + 1 && COMPLETE == WRITTEN + 2);
    pub(super) const FIELDS: usize = offset_of!(Slot, fields);
    const _: () = assert!(size_of::<Slot>().is_power_of_two());

    /// Where the field at a position is, from the start of the slot.
    pub const fn offset_of_field(at: usize) -> i32 {
        let (slot, in_slot) = (at / super::SLOT_FIELDS, at % super::SLOT_FIELDS);
        ((slot << SLOT_SHIFT) + FIELDS + in_slot * size_of::<Field>()) as i32
    }

    /// In a field, a tag of four bytes and a word.
    pub const TAG: i32 = 0;
    pub const WORD: i32 = 8;
    /// The tag of a field that was never written.
    pub const ABSENT: i64 = 0;
    /// Fields with a tag up to this one own nothing.
    pub const LAST_PLAIN: i64 = F64;
    pub const NULL: i64 = 1;
    pub const BOOL: i64 = 2;
    pub const INT: i64 = 4;
    pub const I64: i64 = 5;
    pub const F64: i64 = 6;
    /// The four bytes after this tag are the shape of the instance.
    pub const INSTANCE: i64 = 7;
    const _: () = assert!(size_of::<Field>() == 16);

    /// In a [`super::FieldCache`] that knows nothing yet.
    pub const NO_SHAPE: u64 = u64::MAX;
    pub const CACHE_SHAPE: i32 = offset_of!(super::FieldCache, shape) as i32;
    pub const CACHE_OFFSET: i32 = offset_of!(super::FieldCache, offset) as i32;
    pub const CACHE_AT: i32 = offset_of!(super::FieldCache, at) as i32;
    pub const CACHE_BYTES: usize = size_of::<super::FieldCache>();

    pub const NEW_EPOCH: i32 = offset_of!(super::NewCache, epoch) as i32;
    pub const NEW_UNUSED: i32 = offset_of!(super::NewCache, unused) as i32;
    pub const NEW_START: i32 = offset_of!(super::NewCache, start) as i32;
    pub const NEW_STATE: i32 = offset_of!(super::NewCache, state) as i32;
    pub const NEW_BYTES: usize = size_of::<super::NewCache>();

    pub const RUN_SHAPE: i32 = offset_of!(super::RunCache, shape) as i32;
    pub const RUN_SPARE: i32 = offset_of!(super::RunCache, spare) as i32;
    pub const RUN_BYTES: usize = size_of::<super::RunCache>();
}

/// The value of a field. The common ones need no allocation.
// Every variant starts with the tag, and has its word at `layout::WORD`.
#[repr(u32)]
#[derive(Default)]
enum Field {
    /// Never written.
    #[default]
    Absent = 0,
    Null = layout::NULL as u32,
    /// Zero or one, in a word like the others.
    Bool(u64) = layout::BOOL as u32,
    Int(i64) = layout::INT as u32,
    I64(i64) = layout::I64 as u32,
    F64(f64) = layout::F64 as u32,
    /// One owner of an instance that was in a slot when it was stored, after
    /// the shape of its class.
    Instance {
        shape: u32,
        handle: u64,
    } = layout::INSTANCE as u32,
    Other(Box<RuntimeValue>) = 8,
}

/// Where the slots are. Compiled code reads this symbol.
#[repr(C)]
pub struct SlotTable {
    base: AtomicPtr<Slot>,
    /// Zero as long as compiled code has to leave the slots alone.
    bytes: AtomicU64,
    epoch: AtomicU64,
    /// The number of the first free slot of each span, less one, or [`NONE`].
    unused: [AtomicU64; MAX_SPAN],
}

/// The number of no slot: it would lie behind the end of any table.
const NONE: u32 = u32::MAX;

#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static adesh_rt_slots: SlotTable = SlotTable {
    base: AtomicPtr::new(std::ptr::null_mut()),
    bytes: AtomicU64::new(0),
    epoch: AtomicU64::new(1),
    unused: [const { AtomicU64::new(NONE as u64) }; MAX_SPAN],
};

/// Something changed that [`NewCache`]s depend on.
pub(crate) fn begin_epoch() {
    adesh_rt_slots.epoch.fetch_add(1, Ordering::AcqRel);
}

/// How one `new` in compiled code starts an instance.
#[repr(C)]
pub struct NewCache {
    /// The epoch this belongs to, or zero.
    epoch: u64,
    /// Where the number of the next free slot is.
    unused: *const AtomicU64,
    /// The shape, and one owner in the upper half.
    start: u64,
    /// No written fields, whether it is a class, and how complete it is.
    state: u32,
}

/// What a constructor knows that writes several fields at once.
#[repr(C)]
pub struct RunCache {
    /// The shape that has the names where the constructor expects them.
    shape: u64,
    /// How many of them were there so far.
    found: u32,
    /// How often the names were looked up.
    tries: u32,
    /// Compiled code counts the owners of null here.
    spare: u32,
}

/// Where one access in compiled code found its field the last time.
#[repr(C)]
pub struct FieldCache {
    shape: u64,
    /// From the start of the slot, in bytes.
    offset: u64,
    /// The position of the field in the shape.
    at: u64,
}

impl Field {
    fn new(value: RuntimeValue) -> Self {
        match value {
            RuntimeValue::Null => Field::Null,
            RuntimeValue::Bool(value) => Field::Bool(value.into()),
            RuntimeValue::Int(value) => Field::Int(value),
            RuntimeValue::I64(value) => Field::I64(value),
            RuntimeValue::F64(value) => Field::F64(value),
            value => Field::Other(Box::new(value)),
        }
    }
}

/// What a field held before a write, or a field of a dead instance.
/// Drop it only after the slots are unlocked.
#[must_use]
pub(crate) struct Dropped(Field);

impl Drop for Dropped {
    fn drop(&mut self) {
        match &mut self.0 {
            Field::Instance { handle, .. } => crate::release_value(*handle),
            Field::Other(value) => {
                crate::drop_last_first(std::mem::replace(value, RuntimeValue::Null));
            }
            _ => {}
        }
    }
}

/// What the contents of a slot are.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Class,
    Struct,
    /// A value of an enum: the names of the enum and of the variant.
    Variant(EnumName, EnumName),
}

/// The class of an instance and the positions of its fields.
struct Shape {
    /// The class, struct or variant.
    class: &'static str,
    kind: Kind,
    fields: Vec<&'static str>,
    /// How many slots each of its instances has. This never changes: compiled
    /// code relies on the shape alone when it reaches for a field. A class that
    /// turns out to need more gets another shape.
    span: usize,
    /// The epoch in which `destructors` was right.
    epoch: u64,
    destructors: &'static [DropFn],
}

#[repr(C, align(64))]
pub struct Slot {
    /// The handle of what is here, or zero if the slot is free.
    handle: u64,
    shape: u32,
    /// Zero if the slot is free.
    owners: u32,
    generation: u32,
    /// How many fields were written. They were written in the order of the
    /// shape: an instance that does it differently goes to the table.
    written: u8,
    /// Not a struct or an enum value.
    is_class: bool,
    complete: Complete,
    /// One less than the slots in this row. This never changes.
    more: u8,
    /// The destructors run. They count as an owner.
    is_dying: bool,
    fields: [Field; SLOT_FIELDS],
}

/// How far the constructors of an instance got.
#[repr(C, align(2))]
#[derive(Clone, Copy, Default)]
struct Complete {
    construction: bool,
    parent: bool,
}

struct Slots {
    slots: AlignedRows<Slot>,
    shapes: Vec<Shape>,
}

static SLOTS: RuntimeMutex<Slots> = RuntimeMutex::new(Slots {
    slots: AlignedRows::new(),
    shapes: Vec::new(),
});

/// Whether two names are the same. Equal names mostly have equal addresses.
#[inline]
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && (std::ptr::eq(a.as_ptr(), b.as_ptr()) || a == b)
}

/// Contents of a slot that is free again.
struct Taken {
    fields: Vec<Field>,
}

impl Slots {
    fn index(&self, handle: u64) -> Option<usize> {
        if !may_be_in_slot(handle) {
            return None;
        }
        let index = handle as u32 as usize;
        let slot = self.slots.get(index)?;
        (slot.handle == handle).then_some(index)
    }

    fn get(&mut self, handle: u64) -> Option<&mut Slot> {
        let index = self.index(handle)?;
        self.slots.get_mut(index)
    }

    /// The slot of `handle` if it is a class instance.
    fn instance(&self, handle: u64) -> Option<usize> {
        let index = self.index(handle)?;
        self.slots[index].is_class.then_some(index)
    }

    fn field(&self, index: usize, at: usize) -> &Field {
        &self.slots[index + at / SLOT_FIELDS].fields[at % SLOT_FIELDS]
    }

    fn field_mut(&mut self, index: usize, at: usize) -> &mut Field {
        &mut self.slots[index + at / SLOT_FIELDS].fields[at % SLOT_FIELDS]
    }

    /// The number of the shape, which is new if nothing had it before. Its
    /// instances mostly have `fields` fields.
    fn shape(&mut self, class: &'static str, kind: Kind, fields: usize) -> Option<u32> {
        let known = self
            .shapes
            .iter()
            .rposition(|shape| shape.kind == kind && same(shape.class, class));
        let shape = known.unwrap_or_else(|| {
            begin_epoch();
            self.shapes.push(Shape {
                class,
                kind,
                fields: Vec::new(),
                span: span_for(fields).min(MAX_SPAN),
                epoch: 0,
                destructors: &[],
            });
            self.shapes.len() - 1
        });
        u32::try_from(shape).ok()
    }

    /// Make some more free slots, each the first of `span` in a row.
    #[cold]
    #[inline(never)]
    fn add_slots(&mut self, span: usize) -> Option<()> {
        let index = u32::try_from(self.slots.len()).ok()?;
        let rows = MORE_SLOTS / span;
        // The numbers of all of them have to fit in a handle.
        index.checked_add((rows * span) as u32)?;
        let added = self.slots.extend(rows * span, || Slot {
            handle: 0,
            generation: 0,
            owners: 0,
            shape: 0,
            written: 0,
            is_class: false,
            complete: Complete::default(),
            more: (span - 1) as u8,
            is_dying: false,
            fields: Default::default(),
        });
        // The slots may have moved, but not if there was no memory.
        if !added {
            return None;
        }
        self.publish();
        for row in (0..rows).rev() {
            self.put_unused(index as usize + row * span);
        }
        Some(())
    }

    /// Put a free slot first in the list of its span.
    #[inline(always)]
    fn put_unused(&mut self, index: usize) {
        let slot = &mut self.slots[index];
        let first = &adesh_rt_slots.unused[usize::from(slot.more) % MAX_SPAN];
        slot.shape = first.load(Ordering::Relaxed) as u32;
        first.store(index as u64, Ordering::Relaxed);
    }

    /// Take the first free slot of this span.
    #[inline(always)]
    fn take_unused(&mut self, span: usize) -> Option<u32> {
        let first = &adesh_rt_slots.unused[span - 1];
        if first.load(Ordering::Relaxed) == u64::from(NONE) {
            self.add_slots(span)?;
        }
        let index = first.load(Ordering::Relaxed) as u32;
        first.store(self.slots[index as usize].shape.into(), Ordering::Relaxed);
        Some(index)
    }

    /// The handle of a slot with one owner and without fields.
    #[inline(always)]
    fn allocate(&mut self, shape: u32, parent_complete: bool) -> Option<(u64, &mut Slot)> {
        let known = self.shapes.get(shape as usize)?;
        let (is_class, span) = (known.kind == Kind::Class, known.span);
        let index = self.take_unused(span)?;
        let slot = &mut self.slots[index as usize];
        slot.owners = 1;
        slot.shape = shape;
        slot.written = 0;
        slot.is_class = is_class;
        slot.complete = Complete {
            construction: false,
            parent: parent_complete,
        };
        let handle = IN_SLOT | u64::from(slot.generation) << 32 | u64::from(index);
        slot.handle = handle;
        Some((handle, slot))
    }

    /// Tell compiled code where the slots are now.
    fn publish(&mut self) {
        if crate::typed_array::is_single_threaded() {
            let bytes = std::mem::size_of_val(&self.slots[..]) as u64;
            let base = self.slots.as_mut_ptr();
            adesh_rt_slots.base.store(base, Ordering::Release);
            adesh_rt_slots.bytes.store(bytes, Ordering::Release);
        }
    }

    /// Move the fields out and free the slot. The handle dies.
    fn take(&mut self, index: usize) -> Taken {
        let written = usize::from(self.slots[index].written);
        let fields = (0..written).map(|at| std::mem::take(self.field_mut(index, at)));
        let taken = Taken {
            fields: fields.collect(),
        };
        self.free(index);
        taken
    }

    /// Make the slot available again. Its fields were taken before.
    #[inline(always)]
    fn free(&mut self, index: usize) {
        let slot = &mut self.slots[index];
        slot.handle = 0;
        slot.owners = 0;
        slot.is_dying = false;
        slot.generation += 1;
        // A slot whose generations are used up stays free for ever, so that no
        // handle is given out twice.
        if slot.generation < 1 << GENERATION_BITS {
            self.put_unused(index);
        }
    }

    #[inline(always)]
    fn retire_field(&mut self, field: Field, next: &mut u32, rest: &mut Vec<Dropped>) {
        match field {
            Field::Instance { handle, .. } => {
                let Some(child) = self.index(handle) else {
                    // It moved to the table since it was stored.
                    rest.push(Dropped(field));
                    return;
                };
                let slot = &mut self.slots[child];
                if slot.owners > 1 {
                    // A count that reached the limit stays there.
                    if slot.owners != u32::MAX {
                        slot.owners -= 1;
                    }
                } else {
                    slot.handle = 0;
                    slot.shape = *next;
                    *next = child as u32;
                }
            }
            Field::Other(_) => rest.push(Dropped(field)),
            _ => {}
        }
    }

    /// Free the slot, whose last owner is gone, and all instances that only it
    /// owned. What else the fields had goes to `rest`.
    fn destroy(&mut self, index: usize, rest: &mut Vec<Dropped>) {
        // The dead form a list through their shapes, which nobody needs any
        // more. So a long chain of instances takes no memory and no stack.
        self.slots[index].handle = 0;
        self.slots[index].shape = NONE;
        let mut dead = index;
        loop {
            let at = dead;
            let mut next = self.slots[at].shape;
            let written = usize::from(self.slots[at].written);
            if written == SLOT_FIELDS {
                // A full row can be detached at once. Both child handles
                // still go through the ordinary generation and owner checks.
                let [first, second] = std::mem::take(&mut self.slots[at].fields);
                self.retire_field(first, &mut next, rest);
                self.retire_field(second, &mut next, rest);
            } else {
                for field in 0..written {
                    let value = std::mem::take(self.field_mut(at, field));
                    self.retire_field(value, &mut next, rest);
                }
            }
            self.free(at);
            if next == NONE {
                return;
            }
            dead = next as usize;
        }
    }

    /// Give up one owner, and with the last one the slot. What the fields had
    /// goes to the end of `fields`. The destructors, if there are any, have to
    /// run first: then this returns them, and the instance stays until the next
    /// call. The outer `None` means that `handle` is not in a slot.
    fn release_in_order(
        &mut self,
        handle: u64,
        fields: &mut Vec<Dropped>,
    ) -> Option<Option<Cow<'static, [DropFn]>>> {
        let index = self.index(handle)?;
        let slot = &mut self.slots[index];
        if slot.owners > 1 {
            // A count that reached the limit stays there.
            if slot.owners != u32::MAX {
                slot.owners -= 1;
            }
            return Some(None);
        }
        if slot.is_class && !slot.is_dying {
            let destructors = self.destructors(index);
            if !destructors.is_empty() {
                self.slots[index].is_dying = true;
                self.slots[index].owners = 2;
                return Some(Some(destructors));
            }
        }
        for at in 0..usize::from(self.slots[index].written) {
            // Compiled code takes what is not absent for written.
            let field = std::mem::replace(self.field_mut(index, at), Field::Absent);
            if matches!(field, Field::Instance { .. } | Field::Other(_)) {
                fields.push(Dropped(field));
            }
        }
        self.free(index);
        Some(None)
    }

    /// What has to run for the instance. If its constructor failed, that is what
    /// the parent needs, provided its constructor is done.
    fn destructors(&mut self, index: usize) -> Cow<'static, [DropFn]> {
        use crate::object_lifetime::destructors_of;
        let (shape, complete) = (self.slots[index].shape, self.slots[index].complete);
        let shape = &mut self.shapes[shape as usize];
        if !complete.construction {
            let parent = complete
                .parent
                .then(|| crate::native_abi::class_parent_of(shape.class))
                .flatten();
            return parent.map_or(Cow::Borrowed(&[]), |parent| destructors_of(&parent).into());
        }
        let epoch = adesh_rt_slots.epoch.load(Ordering::Acquire);
        if shape.epoch != epoch {
            shape.epoch = epoch;
            let now = destructors_of(shape.class);
            if !shape.destructors.iter().copied().eq(now.iter().copied()) {
                // Happens when a destructor is registered, so not often.
                shape.destructors = Vec::leak(now);
            }
        }
        shape.destructors.into()
    }

    fn add_owner(&mut self, handle: u64) -> bool {
        match self.get(handle) {
            Some(slot) => {
                slot.owners = slot.owners.saturating_add(1);
                true
            }
            None => false,
        }
    }
}

/// A new instance of the class whose name is the literal at `class`, without
/// fields, or `None` if it has to be in the table.
/// `fields` is how many it will mostly get.
pub(crate) fn create(class: *const std::ffi::c_char, fields: usize) -> Option<u64> {
    create_as(class, Kind::Class, fields)
}

/// [`create`] for a struct.
pub(crate) fn create_struct(name: *const std::ffi::c_char, fields: usize) -> Option<u64> {
    create_as(name, Kind::Struct, fields)
}

#[inline]
fn create_as(class: *const std::ffi::c_char, kind: Kind, fields: usize) -> Option<u64> {
    if fields > MAX_FIELDS || !may_use_slots() {
        return None;
    }
    let mut slots = SLOTS.lock();
    // A literal of the program has one address, so no text is compared. The last
    // shape of a class has the most room.
    let known = slots
        .shapes
        .iter()
        .rposition(|shape| std::ptr::eq(shape.class.as_ptr(), class.cast()) && shape.kind == kind);
    let shape = match known {
        Some(shape) => u32::try_from(shape).ok()?,
        None => slots.shape(crate::field_name(class)?, kind, fields)?,
    };
    let class = slots.shapes[shape as usize].class;
    // The table of parents has a lock of its own, and takes no other.
    let parent_complete =
        kind == Kind::Struct || crate::native_abi::class_parent_of(class).is_none();
    Some(slots.allocate(shape, parent_complete)?.0)
}

/// Note in `cache` how `new` made `handle`, for compiled code to do the same.
///
/// # Safety
/// `cache` must be valid for reads and writes.
#[cold]
pub(crate) unsafe fn remember_new(handle: u64, cache: *mut NewCache) {
    // With several threads, compiled code asks each time, and does not look.
    if !may_be_in_slot(handle) || !may_use_slots() {
        return;
    }
    let slots = SLOTS.lock();
    let Some(index) = slots.index(handle) else {
        return;
    };
    let slot = &slots.slots[index];
    let state = [0, slot.is_class.into(), 0, slot.complete.parent.into()];
    let new = NewCache {
        epoch: adesh_rt_slots.epoch.load(Ordering::Acquire),
        unused: &adesh_rt_slots.unused[usize::from(slot.more) % MAX_SPAN],
        start: 1 << 32 | u64::from(slot.shape),
        state: u32::from_le_bytes(state),
    };
    // SAFETY: guaranteed by the caller.
    unsafe { cache.write(new) };
}

/// Check that `name` is at `start + number` in the shape of `handle`. After all
/// `count` numbers, `cache` has the shape if each of them was in its place.
///
/// # Safety
/// As for [`remember`].
#[cold]
pub(crate) unsafe fn remember_run(
    handle: u64,
    name: u64,
    number: u32,
    count: u32,
    start: u32,
    cache: *mut RunCache,
) {
    const TRIES: u32 = 8;
    if !may_be_in_slot(handle) || !crate::typed_array::is_single_threaded() {
        return;
    }
    // SAFETY: guaranteed by the caller. Only one thread runs.
    let cache = unsafe { &mut *cache };
    if number == 0 {
        if cache.tries == TRIES {
            return;
        }
        cache.tries += 1;
        cache.found = 0;
        cache.shape = layout::NO_SHAPE;
    }
    if cache.found != number {
        return;
    }
    let mut here = FieldCache {
        shape: layout::NO_SHAPE,
        offset: 0,
        at: 0,
    };
    // SAFETY: guaranteed by the caller.
    unsafe { remember(handle, name, &mut here) };
    if here.shape == layout::NO_SHAPE || here.at != u64::from(start) + u64::from(number) {
        return;
    }
    cache.found += 1;
    if cache.found == count {
        cache.shape = here.shape;
    }
}

/// A copy of the struct `handle`. `None` if there is no struct in a slot.
pub(crate) fn copy_struct(handle: u64) -> Option<u64> {
    if !may_be_in_slot(handle) || !may_use_slots() {
        return None;
    }
    let mut slots = SLOTS.lock();
    let index = slots.index(handle)?;
    let shape = slots.slots[index].shape;
    if slots.shapes[shape as usize].kind != Kind::Struct {
        return None;
    }
    let written = slots.slots[index].written;
    let (copy, slot) = slots.allocate(shape, true)?;
    slot.written = written;
    let to = slots.index(copy)?;
    for at in 0..usize::from(written) {
        let field = match slots.field(index, at) {
            Field::Absent => Field::Absent,
            Field::Null => Field::Null,
            Field::Bool(value) => Field::Bool(*value),
            Field::Int(value) => Field::Int(*value),
            Field::I64(value) => Field::I64(*value),
            Field::F64(value) => Field::F64(*value),
            // Shares the contents, which are copied when one of them changes.
            Field::Other(value) => Field::Other(value.clone()),
            &Field::Instance { shape, handle } => {
                slots.add_owner(handle);
                Field::Instance { shape, handle }
            }
        };
        *slots.field_mut(to, at) = field;
    }
    Some(copy)
}

/// Resources bound to objects are the business of the general code.
#[inline]
fn may_use_slots() -> bool {
    crate::typed_array::is_single_threaded() && !crate::sys_io::any_object_owners()
}

/// A new enum value, or its payload back if it has to be in the table.
pub(crate) fn create_variant(
    enum_name: EnumName,
    variant: EnumName,
    payload: Option<RuntimeValue>,
) -> Result<u64, Option<RuntimeValue>> {
    if !may_use_slots() {
        return Err(payload);
    }
    let kind = Kind::Variant(enum_name, variant);
    let mut slots = SLOTS.lock();
    let known = slots.shapes.iter().position(|shape| {
        matches!(shape.kind, Kind::Variant(of, name)
            if name.address() == variant.address() && of.address() == enum_name.address())
    });
    let shape = match known {
        Some(shape) => u32::try_from(shape).ok(),
        None => slots.shape(variant.text(), kind, 1),
    };
    let Some((handle, slot)) = shape.and_then(|shape| slots.allocate(shape, true)) else {
        return Err(payload);
    };
    if let Some(payload) = payload {
        slot.fields[0] = Field::new(payload);
        slot.written = 1;
    }
    Ok(handle)
}

/// Whether the enum value is of this variant, and has a payload if one is
/// `needed`. `None` if `handle` is no enum value in a slot.
pub(crate) fn is_variant(handle: u64, variant: EnumName, needed: bool) -> Option<bool> {
    if !may_be_in_slot(handle) {
        return None;
    }
    let slots = SLOTS.lock();
    let slot = &slots.slots[slots.index(handle)?];
    match slots.shapes[slot.shape as usize].kind {
        Kind::Variant(_, name) => Some(name == variant && (!needed || slot.written != 0)),
        _ => None,
    }
}

/// The payload of an enum value. `None` if `handle` is not one in a slot.
pub(crate) fn payload(handle: u64) -> Option<RuntimeValue> {
    if !may_be_in_slot(handle) {
        return None;
    }
    let slots = SLOTS.lock();
    let slot = &slots.slots[slots.index(handle)?];
    if !matches!(slots.shapes[slot.shape as usize].kind, Kind::Variant(..)) {
        return None;
    }
    Some(match &slot.fields[0] {
        Field::Absent | Field::Null => RuntimeValue::Null,
        Field::Bool(value) => RuntimeValue::Bool(*value != 0),
        Field::Int(value) => RuntimeValue::Int(*value),
        Field::I64(value) => RuntimeValue::I64(*value),
        Field::F64(value) => RuntimeValue::F64(*value),
        Field::Other(value) => RuntimeValue::clone(value),
        Field::Instance { .. } => return None,
    })
}

/// What the table needs to continue with the contents of a slot.
pub(crate) enum Moved {
    Object(MovedObject),
    Variant { value: EnumValue, owners: u32 },
}

pub(crate) struct MovedObject {
    pub(crate) fields: FieldMap,
    /// `None` for a struct.
    pub(crate) record: Option<ObjectRecord>,
    pub(crate) owners: u32,
}

/// Take `handle` out of its slot for good. The caller holds the lock of its
/// shard and puts the result there, so nobody sees it missing.
#[cold]
pub(crate) fn move_out(handle: u64) -> Option<Moved> {
    let mut slots = SLOTS.lock();
    let index = slots.index(handle)?;
    let slot = &slots.slots[index];
    let (owners, shape) = (slot.owners, slot.shape as usize);
    let (complete, is_dying) = (slot.complete, slot.is_dying);
    let mut taken = slots.take(index);
    let class = slots.shapes[shape].class;
    let kind = slots.shapes[shape].kind;
    if let Kind::Variant(enum_name, variant) = kind {
        let payload = taken.fields.pop().map(|payload| slots.value(payload));
        let value = EnumValue::new(enum_name, variant, payload);
        return Some(Moved::Variant { value, owners });
    }
    let mut fields = FieldMap::new();
    let is_struct = kind == Kind::Struct;
    let tag = if is_struct {
        STRUCT_TAG_KEY
    } else {
        CLASS_TAG_KEY
    };
    // A class tag is hidden. A struct tag is printed, after the fields, the
    // same way the interpreter builds the value.
    if !is_struct {
        fields.insert(tag, RuntimeValue::String(class.to_string()));
    }
    let mut record =
        (!is_struct).then(|| ObjectRecord::new(class, complete.construction, complete.parent));
    for (at, field) in taken.fields.into_iter().enumerate() {
        let name = slots.shapes[shape].fields[at];
        let value = slots.value(field);
        if let Some(record) = &mut record {
            record.note_field(&Name::Static(name));
        }
        fields.insert(name, value);
    }
    if is_struct {
        fields.insert(tag, RuntimeValue::String(class.to_string()));
    }
    if let Some(record) = &mut record
        && is_dying
    {
        record.note_teardown();
    }
    Some(Moved::Object(MovedObject {
        fields,
        record,
        owners,
    }))
}

/// Whether `handle` is a class instance in a slot.
pub(crate) fn contains(handle: u64) -> bool {
    may_be_in_slot(handle) && SLOTS.lock().instance(handle).is_some()
}

/// Whether anything is in the slot of `handle`.
pub(crate) fn exists(handle: u64) -> bool {
    may_be_in_slot(handle) && SLOTS.lock().index(handle).is_some()
}

pub(crate) fn count() -> u64 {
    let slots = SLOTS.lock();
    slots.slots.iter().filter(|slot| slot.handle != 0).count() as u64
}

pub(crate) fn class_of(handle: u64) -> Option<&'static str> {
    if !may_be_in_slot(handle) {
        return None;
    }
    let slots = SLOTS.lock();
    let shape = slots.slots[slots.instance(handle)?].shape as usize;
    Some(slots.shapes[shape].class)
}

/// The shape of a class instance.
pub(crate) fn shape_of(handle: u64) -> Option<u32> {
    if !may_be_in_slot(handle) {
        return None;
    }
    let slots = SLOTS.lock();
    Some(slots.slots[slots.instance(handle)?].shape)
}

/// Add an owner. False if `handle` is not in a slot.
#[inline]
pub(crate) fn retain(handle: u64) -> bool {
    may_be_in_slot(handle) && SLOTS.lock().add_owner(handle)
}

/// Add an owner of a class instance and return the class.
pub(crate) fn share(handle: u64) -> Option<&'static str> {
    if !may_be_in_slot(handle) {
        return None;
    }
    let mut slots = SLOTS.lock();
    let index = slots.instance(handle)?;
    let slot = &mut slots.slots[index];
    // It cannot be kept any more. The general code knows that, too.
    if slot.is_dying {
        return None;
    }
    slot.owners = slot.owners.saturating_add(1);
    let shape = slot.shape as usize;
    Some(slots.shapes[shape].class)
}

/// Give up an owner. The last one destroys the instance.
/// False if `handle` is not in a slot.
pub(crate) fn release(handle: u64) -> bool {
    if !may_be_in_slot(handle) {
        return false;
    }
    if crate::sys_io::any_object_owners() {
        return false;
    }
    if crate::object_lifetime::program_has_destructors() {
        return release_in_order(handle);
    }
    // No code of the program runs, so it cannot tell in which order instances go.
    let mut slots = SLOTS.lock();
    let Some(index) = slots.index(handle) else {
        return false;
    };
    let slot = &mut slots.slots[index];
    if slot.owners > 1 {
        // A count that reached the limit stays there.
        if slot.owners != u32::MAX {
            slot.owners -= 1;
        }
        return true;
    }
    let mut rest = Vec::new();
    slots.destroy(index, &mut rest);
    drop(slots);
    drop(rest);
    true
}

/// [`release`] for a program with destructors, which can tell the order: the
/// destructors of an instance, then all of its last field, and so on.
fn release_in_order(handle: u64) -> bool {
    // The next one to go is the last one. So a long chain needs no stack.
    let mut fields = Vec::new();
    if !release_one(handle, &mut fields) {
        return false;
    }
    while let Some(field) = fields.pop() {
        if let Field::Instance { handle, .. } = field.0
            && release_one(handle, &mut fields)
        {
            std::mem::forget(field);
        }
    }
    true
}

/// Give up one owner of `handle`. False if it is not in a slot.
fn release_one(handle: u64, fields: &mut Vec<Dropped>) -> bool {
    let Some(destructors) = SLOTS.lock().release_in_order(handle, fields) else {
        return false;
    };
    let Some(destructors) = destructors else {
        return true;
    };
    for destructor in destructors.iter() {
        destructor(handle);
    }
    let mut slots = SLOTS.lock();
    if let Some(index) = slots.index(handle) {
        // A destructor cannot keep the instance.
        slots.slots[index].owners = 1;
        slots.release_in_order(handle, fields);
        return true;
    }
    drop(slots);
    // The destructors did something that only the general code can do.
    drop(crate::object_lifetime::destroy_fields(
        handle,
        Default::default(),
    ));
    drop(crate::lock_shard(handle).remove(&handle));
    true
}

/// Note the progress of a constructor. False if `handle` is not in a slot.
pub(crate) fn complete(handle: u64, whole: bool) -> bool {
    if !may_be_in_slot(handle) {
        return false;
    }
    let mut slots = SLOTS.lock();
    match slots.instance(handle) {
        Some(index) => {
            let slot = &mut slots.slots[index];
            slot.complete.construction |= whole;
            slot.complete.parent = true;
            true
        }
        None => false,
    }
}

/// What [`with_field`] found.
pub(crate) enum Inside<R> {
    Done(R),
    Instance(InstanceRef),
}

/// Run `f` on what the field `name` holds, without copying it.
/// `None` if the general code has to do it. `f` must not run compiled code.
///
/// The field is empty meanwhile, so that `f` may lock the slots: copying an
/// array of instances does. Nobody can notice while there is one thread.
pub(crate) fn with_field<R>(
    handle: u64,
    name: &str,
    f: impl FnOnce(&mut RuntimeValue) -> R,
) -> Option<Inside<R>> {
    if !may_be_in_slot(handle) || !crate::typed_array::is_single_threaded() {
        return None;
    }
    let mut slots = SLOTS.lock();
    let index = slots.index(handle)?;
    let slot = &slots.slots[index];
    let written = usize::from(slot.written);
    let shape = &slots.shapes[slot.shape as usize];
    if matches!(shape.kind, Kind::Variant(..)) {
        return None;
    }
    let names = &shape.fields;
    let at = names[..written.min(names.len())]
        .iter()
        .position(|field| same(field, name))?;
    match slots.field(index, at) {
        Field::Absent => return None,
        Field::Instance { shape, handle } => {
            let (class, child) = (slots.shapes[*shape as usize].class, *handle);
            let is_owner = slots.add_owner(child);
            return is_owner
                .then(|| Inside::Instance(InstanceRef::from_owned(child, class.into())));
        }
        _ => {}
    }
    let field = std::mem::replace(slots.field_mut(index, at), Field::Null);
    let mut value = slots.value(field);
    drop(slots);
    let result = f(&mut value);
    // The caller owns the instance, so it is still there.
    let mut slots = SLOTS.lock();
    if let Some(index) = slots.index(handle) {
        *slots.field_mut(index, at) = Field::new(value);
    }
    Some(Inside::Done(result))
}

/// The result of reading a field.
pub(crate) enum Loaded {
    Value(RuntimeValue),
    /// An instance, with one owner for the caller.
    Instance(u64),
}

/// The field `name`, or `None` if the general code has to read it.
pub(crate) fn load(handle: u64, name: &str) -> Option<Loaded> {
    if !may_be_in_slot(handle) {
        return None;
    }
    let mut slots = SLOTS.lock();
    let index = slots.index(handle)?;
    let slot = &slots.slots[index];
    let written = usize::from(slot.written);
    let names = &slots.shapes[slot.shape as usize].fields;
    // A name that was never written, or the hidden name of the class.
    let at = names[..written.min(names.len())]
        .iter()
        .position(|field| same(field, name))?;
    let value = match slots.field(index, at) {
        Field::Absent => return None,
        Field::Null => RuntimeValue::Null,
        Field::Bool(value) => RuntimeValue::Bool(*value != 0),
        Field::Int(value) => RuntimeValue::Int(*value),
        Field::I64(value) => RuntimeValue::I64(*value),
        Field::F64(value) => RuntimeValue::F64(*value),
        Field::Other(value) => RuntimeValue::clone(value),
        Field::Instance { handle: child, .. } => {
            let child = *child;
            // If it moved to the table, this instance follows it: the slots
            // must be unlocked to reach the child, and it could die meanwhile.
            return slots.add_owner(child).then_some(Loaded::Instance(child));
        }
    };
    Some(Loaded::Value(value))
}

impl Slots {
    /// What `field` is outside of a slot.
    fn value(&self, field: Field) -> RuntimeValue {
        match field {
            Field::Absent | Field::Null => RuntimeValue::Null,
            Field::Bool(value) => RuntimeValue::Bool(value != 0),
            Field::Int(value) => RuntimeValue::Int(value),
            Field::I64(value) => RuntimeValue::I64(value),
            Field::F64(value) => RuntimeValue::F64(value),
            Field::Other(value) => *value,
            Field::Instance { shape, handle } => {
                let class = self.shapes[shape as usize].class;
                RuntimeValue::Instance(InstanceRef::from_owned(handle, class.into()))
            }
        }
    }

    /// Give the next instances more room than those of this shape.
    #[cold]
    fn grow(&mut self, shape: usize) {
        let Shape {
            class, kind, span, ..
        } = self.shapes[shape];
        let mut later = self.shapes[shape + 1..].iter();
        let has_grown = later.any(|later| later.kind == kind && same(later.class, class));
        if span < MAX_SPAN && !has_grown {
            let fields = self.shapes[shape].fields.clone();
            begin_epoch();
            self.shapes.push(Shape {
                class,
                kind,
                fields,
                span: (span + MORE_SPAN).min(MAX_SPAN),
                epoch: 0,
                destructors: &[],
            });
        }
    }

    /// The position to write `name` at, or `None` if it does not fit.
    fn position(&mut self, index: usize, name: &'static str) -> Option<usize> {
        let slot = &mut self.slots[index];
        let written = usize::from(slot.written);
        let shape = &mut self.shapes[slot.shape as usize];
        if matches!(shape.kind, Kind::Variant(..)) {
            return None;
        }
        let names = &mut shape.fields;
        if let Some(at) = names.iter().position(|field| same(field, name)) {
            if at > written {
                return None;
            }
            if at == written {
                slot.written += 1;
            }
            return Some(at);
        }
        if written != names.len() || name == CLASS_TAG_KEY {
            return None;
        }
        if written == shape.span * SLOT_FIELDS {
            self.grow(self.slots[index].shape as usize);
            return None;
        }
        names.push(name);
        slot.written += 1;
        Some(written)
    }
}

/// Write a field. Gives `value` back if the general code has to do it.
pub(crate) fn store(
    handle: u64,
    name: &'static str,
    value: RuntimeValue,
) -> Result<Dropped, RuntimeValue> {
    if !may_be_in_slot(handle) {
        return Err(value);
    }
    let mut slots = SLOTS.lock();
    let Some(index) = slots.index(handle) else {
        return Err(value);
    };
    let Some(at) = slots.position(index, name) else {
        return Err(value);
    };
    let field = slots.field_mut(index, at);
    Ok(Dropped(std::mem::replace(field, Field::new(value))))
}

/// Store the instance `child` in a field. If `owned`, the caller gives its
/// owner up. `None`, and nothing happened, if the general code has to do it.
pub(crate) fn store_instance(
    handle: u64,
    name: &'static str,
    child: u64,
    owned: bool,
) -> Option<Dropped> {
    if !may_be_in_slot(handle) || !may_be_in_slot(child) {
        return None;
    }
    let mut slots = SLOTS.lock();
    let shape = slots.slots[slots.instance(child)?].shape;
    let index = slots.index(handle)?;
    let at = slots.position(index, name)?;
    if !owned {
        slots.add_owner(child);
    }
    let field = slots.field_mut(index, at);
    Some(Dropped(std::mem::replace(
        field,
        Field::Instance {
            shape,
            handle: child,
        },
    )))
}

/// The field whose name is the literal at `name`, as a word: what
/// [`crate::aot_get_field_str`] gives. `None` if the general code has to read
/// it. A literal of the program has one address, so no text is compared.
#[inline]
pub(crate) fn load_word(handle: u64, name: u64, form: u64) -> Option<u64> {
    if !may_be_in_slot(handle) {
        return None;
    }
    let mut slots = SLOTS.lock();
    let index = slots.index(handle)?;
    let slot = &slots.slots[index];
    let names = &slots.shapes[slot.shape as usize].fields;
    let at = names
        .iter()
        .take(usize::from(slot.written))
        .position(|field| field.as_ptr() as u64 == name)?;
    match *slots.field(index, at) {
        Field::Null => Some(crate::immediate::NULL_WORD),
        Field::Bool(value) if form == crate::words::form::BOOL => Some(value),
        Field::Int(value) | Field::I64(value) => {
            let word = value as u64;
            // The general code boxes it.
            (form != crate::words::form::UNTYPED || !crate::looks_like_handle(word)).then_some(word)
        }
        Field::Instance { handle: child, .. } => slots.add_owner(child).then_some(child),
        _ => None,
    }
}

/// Like [`load_word`], the bits of a float.
#[inline]
pub(crate) fn load_float(handle: u64, name: u64) -> Option<u64> {
    if !may_be_in_slot(handle) {
        return None;
    }
    let slots = SLOTS.lock();
    let index = slots.index(handle)?;
    let slot = &slots.slots[index];
    let names = &slots.shapes[slot.shape as usize].fields;
    let at = names
        .iter()
        .take(usize::from(slot.written))
        .position(|field| field.as_ptr() as u64 == name)?;
    match *slots.field(index, at) {
        Field::F64(value) => Some(value.to_bits()),
        _ => None,
    }
}

/// Note in `cache` where the slot of `handle` has the field `name`.
///
/// # Safety
/// `name` must be the address of a literal of the program, and `cache` valid
/// for reads and writes.
#[cold]
pub(crate) unsafe fn remember(handle: u64, name: u64, cache: *mut FieldCache) {
    // Compiled code does not look at `cache` while there are other threads.
    if !may_be_in_slot(handle) || !crate::typed_array::is_single_threaded() {
        return;
    }
    let slots = SLOTS.lock();
    let Some(index) = slots.index(handle) else {
        return;
    };
    let shape = slots.slots[index].shape;
    // SAFETY: guaranteed by the caller.
    if unsafe { (*cache).shape } == u64::from(shape) {
        return;
    }
    let kind = slots.shapes[shape as usize].kind;
    let names = &slots.shapes[shape as usize].fields;
    // A variant has no names.
    let known = names.iter().position(|field| field.as_ptr() as u64 == name);
    if let Some(at) = known.filter(|_| !matches!(kind, Kind::Variant(..))) {
        let offset = layout::offset_of_field(at);
        // SAFETY: guaranteed by the caller. A position in a shape never changes.
        unsafe {
            cache.write(FieldCache {
                shape: shape.into(),
                offset: offset as u64,
                at: at as u64,
            });
        }
    }
}

/// Another thread is about to run code of the program.
pub(crate) fn end_inline_access() {
    let _slots = SLOTS.lock();
    adesh_rt_slots.bytes.store(0, Ordering::Release);
}

#[cfg(test)]
pub(crate) fn has_inline_access() -> bool {
    adesh_rt_slots.bytes.load(Ordering::Acquire) != 0
}

/// The other threads have ended, and compiled code may use the slots again.
pub(crate) fn resume_inline_access() {
    SLOTS.lock().publish();
}

/// Store a word of one of the kinds in [`crate::words::kind`] in the field
/// whose name is the literal at `name`. False, and nothing happened, if the
/// general code has to do it.
#[inline]
pub(crate) fn store_word(handle: u64, name: u64, word: u64, kind: u64) -> bool {
    use crate::words::kind;
    if !may_be_in_slot(handle) {
        return false;
    }
    let mut slots = SLOTS.lock();
    let new = match kind {
        kind::INT => Field::Int(word as i64),
        kind::I64 => Field::I64(word as i64),
        kind::F64 => Field::F64(f64::from_bits(word)),
        kind::BOOL => Field::Bool(u64::from(word != 0)),
        kind::BORROWED | kind::OWNED if word == crate::immediate::NULL_WORD => Field::Null,
        kind::BORROWED | kind::OWNED => match slots.instance(word) {
            Some(child) => Field::Instance {
                shape: slots.slots[child].shape,
                handle: word,
            },
            None => return false,
        },
        _ => return false,
    };
    let Some(index) = slots.index(handle) else {
        return false;
    };
    let slot = &slots.slots[index];
    let written = usize::from(slot.written);
    let names = &slots.shapes[slot.shape as usize].fields;
    let known = names
        .iter()
        .take(written + 1)
        .position(|field| field.as_ptr() as u64 == name);
    let Some(at) = known else {
        return false;
    };
    if kind == kind::BORROWED && matches!(new, Field::Instance { .. }) {
        slots.add_owner(word);
    }
    let slot = &mut slots.slots[index];
    slot.written = slot.written.max(at as u8 + 1);
    let old = Dropped(std::mem::replace(slots.field_mut(index, at), new));
    drop(slots);
    drop(old);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_process::alone;

    /// Slots are off once the process has a destructor or a second thread, so
    /// each test has a process of its own.
    fn instance(class: &'static str) -> u64 {
        instance_for(class, 2)
    }

    fn instance_for(class: &'static str, fields: usize) -> u64 {
        let class = literal(class).as_ptr();
        create(class, fields).expect("a new process uses slots")
    }

    #[test]
    fn a_handle_dies_with_its_instance() {
        alone(|| {
            let first = instance("SlotsA");
            assert!(contains(first));
            assert!(retain(first));
            assert!(release(first));
            assert!(contains(first));
            assert!(release(first));
            assert!(!contains(first) && !retain(first) && !release(first));
            assert!(load(first, "x").is_none());
            let second = instance("SlotsA");
            assert_ne!(first, second);
            assert!(!contains(first));
            assert!(release(second));
        });
    }

    fn literal(text: &str) -> &'static std::ffi::CStr {
        Box::leak(std::ffi::CString::new(text).unwrap().into_boxed_c_str())
    }

    fn put(object: u64, name: &'static std::ffi::CStr, number: i64) {
        let name = name.as_ptr() as u64;
        // SAFETY: a literal, and a store of a word that is a number.
        unsafe {
            crate::words::aot_field_store(object, name, number as u64, crate::words::kind::INT)
        };
    }

    fn number(object: u64, name: &str) -> Option<i64> {
        match load(object, name) {
            Some(Loaded::Value(RuntimeValue::Int(value))) => Some(value),
            _ => None,
        }
    }

    #[test]
    fn an_instance_with_many_fields_has_slots_in_a_row() {
        alone(|| {
            let names: Vec<_> = (0..20).map(|i| literal(&format!("f{i}"))).collect();
            let create = || create(c"SlotsLarge".as_ptr(), names.len()).unwrap();
            let (first, neighbor) = (create(), create());
            for (i, name) in names.iter().enumerate() {
                put(first, name, i as i64);
                put(neighbor, name, 100 + i as i64);
            }
            for (i, name) in names.iter().enumerate() {
                let name = name.to_str().unwrap();
                assert_eq!(number(first, name), Some(i as i64));
                assert_eq!(number(neighbor, name), Some(100 + i as i64));
            }
            assert_eq!(count(), 2);
            // No other slot of an instance is one.
            let slots = SLOTS.lock().slots.len() as u64;
            for index in 0..slots {
                let handle = IN_SLOT | index;
                assert_eq!(exists(handle), handle == first || handle == neighbor);
            }
            assert!(release(first));
            let again = create();
            assert_eq!(again as u32, first as u32, "the slots are used again");
            assert_eq!(number(again, "f0"), None);
            assert_eq!(number(neighbor, "f19"), Some(119));
            assert!(release(again) && release(neighbor));
            assert_eq!(count(), 0);
        });
    }

    /// An access that knows the larger shape must not reach past the end of an
    /// instance of the smaller one.
    #[test]
    fn a_class_that_needs_more_room_gets_another_shape() {
        alone(|| {
            let names: Vec<_> = (0..8).map(|i| literal(&format!("g{i}"))).collect();
            let small = instance("SlotsGrow");
            for name in &names[..SLOT_FIELDS] {
                put(small, name, 1);
            }
            let first = instance("SlotsGrow");
            for name in &names {
                put(first, name, 2);
            }
            assert!(!contains(first), "it did not fit and moved to the table");
            let large = instance("SlotsGrow");
            for name in &names {
                put(large, name, 3);
            }
            assert!(contains(large) && contains(small));
            assert_eq!(number(large, "g7"), Some(3));
            let slots = SLOTS.lock();
            let shape = |handle| slots.slots[slots.index(handle).unwrap()].shape;
            assert_ne!(shape(small), shape(large));
        });
    }

    /// Compiled code relies on all of this.
    #[test]
    fn a_slot_looks_as_compiled_code_expects() {
        alone(|| {
            let object = instance("SlotsLayout");
            let name = c"y".as_ptr() as u64;
            // SAFETY: a literal, and a store of a word that is a number.
            unsafe {
                crate::words::aot_field_store(
                    object,
                    name,
                    2.5f64.to_bits(),
                    crate::words::kind::F64,
                )
            };
            let mut cache = FieldCache {
                shape: layout::NO_SHAPE,
                offset: 0,
                at: 0,
            };
            // SAFETY: a literal and a cache of our own.
            unsafe { remember(object, name, &mut cache) };
            assert_ne!(cache.shape, layout::NO_SHAPE);

            let slots = SLOTS.lock();
            let index = (object & 0xffff_ffff) as usize;
            let slot = &slots.slots[index];
            let base = std::ptr::from_ref(slot).cast::<u8>();
            assert_eq!(
                base as usize,
                slots.slots.as_ptr() as usize + (index << layout::SLOT_SHIFT)
            );
            // SAFETY: all of it lies in the slot, whose lock is held.
            let read = |at: i32| unsafe { base.offset(at as isize).cast::<u64>().read() };
            let read_half = |at: i32| unsafe { base.offset(at as isize).cast::<u32>().read() };
            assert_eq!(read(layout::HANDLE), object);
            assert_eq!(u64::from(read_half(layout::SHAPE)), cache.shape);
            assert_eq!(read_half(layout::OWNERS), 1);
            let field = cache.offset as i32;
            assert_eq!(i64::from(read_half(field + layout::TAG)), layout::F64);
            assert_eq!(read(field + layout::WORD), 2.5f64.to_bits());
            let read_byte = |at: i32| unsafe { base.offset(at as isize).read() };
            assert_eq!(cache.at + 1, u64::from(read_byte(layout::WRITTEN)));
            assert_eq!(read_byte(layout::IS_CLASS), 1);
            assert_eq!(read(field + 16) as u32, layout::ABSENT as u32);
            drop(slots);
            let child = instance("SlotsLayoutChild");
            drop(store_instance(object, "z", child, true).unwrap());
            assert!(complete(object, true));
            let slots = SLOTS.lock();
            let shape = slots.slots[(child & 0xffff_ffff) as usize].shape;
            let field = field + 16;
            assert_eq!(i64::from(read_half(field)), layout::INSTANCE);
            assert_eq!(read_half(field + 4), shape);
            assert_eq!(read(field + layout::WORD), child);
            assert_eq!(read_byte(layout::COMPLETE), 1);
            assert_eq!(read_byte(layout::COMPLETE + 1), 1);
            drop(slots);

            assert!(release(object));
            // Another test may have the slot by now, but under another handle.
            assert_ne!(SLOTS.lock().slots[index].handle, object);
            // A handle that is gone teaches nothing.
            cache.shape = layout::NO_SHAPE;
            // SAFETY: as above.
            unsafe { remember(object, name, &mut cache) };
            assert_eq!(cache.shape, layout::NO_SHAPE);
        });
    }

    /// Compiled code starts instances from what `remember_new` wrote.
    #[test]
    fn what_new_remembers_ends_with_its_epoch() {
        alone(|| {
            let nothing = || NewCache {
                epoch: 0,
                unused: std::ptr::null(),
                start: 0,
                state: 0,
            };
            let object = instance("SlotsNew");
            let mut cache = nothing();
            // SAFETY: a cache of our own.
            unsafe { remember_new(object, &mut cache) };
            let is_current =
                |cache: &NewCache| cache.epoch == adesh_rt_slots.epoch.load(Ordering::Acquire);
            assert!(is_current(&cache));
            assert_eq!(cache.start >> 32, 1);
            assert_eq!(cache.state.to_le_bytes(), [0, 1, 0, 1]);
            // The slot is the next one to be used, and says which one follows.
            let index = object & 0xffff_ffff;
            // SAFETY: it points into the table, which is static.
            let next = || unsafe { (*cache.unused).load(Ordering::Relaxed) };
            let after = next();
            assert!(release(object));
            assert_eq!(next(), index);
            let shape = SLOTS.lock().slots[index as usize].shape;
            assert_eq!(u64::from(shape), after);

            let another = instance("SlotsNewer");
            assert!(!is_current(&cache), "a class can have got more room");
            // SAFETY: as above.
            unsafe { remember_new(another, &mut cache) };
            assert!(is_current(&cache));
            crate::object_lifetime::register_class_drop("SlotsNew".into(), 1);
            assert!(!is_current(&cache));
            // SAFETY: as above.
            unsafe { remember_new(another, &mut cache) };
            assert!(is_current(&cache), "destructors keep nothing out of a slot");
        });
    }

    #[test]
    fn the_general_code_finds_the_same_instance() {
        alone(|| {
            let child = instance("SlotsChild");
            let parent = instance("SlotsParent");
            drop(store(parent, "n", RuntimeValue::Int(7)));
            drop(store_instance(parent, "child", child, true).unwrap());
            // Reads through the table, which moves the parent there.
            let fields = crate::aot_get_value(parent).unwrap();
            assert!(!contains(parent) && contains(child));
            let RuntimeValue::Object(fields) = &fields else {
                panic!("expected an object, got {fields:?}");
            };
            assert_eq!(fields.get("n"), Some(&RuntimeValue::Int(7)));
            let Some(RuntimeValue::Instance(found)) = fields.get("child") else {
                panic!("expected an instance");
            };
            assert_eq!(found.handle(), child);
            assert_eq!(found.class_name(), "SlotsChild");
            assert!(crate::object_lifetime::is_class_object(parent));
            let _ = fields;
        });
    }

    #[test]
    fn destructors_run_once_and_in_order() {
        static SEEN: crate::RuntimeMutex<Vec<i64>> = crate::RuntimeMutex::new(Vec::new());
        extern "C" fn note(handle: u64) {
            assert!(retain(handle) && release(handle));
            assert!(share(handle).is_none(), "nothing keeps a dying instance");
            SEEN.lock().push(number(handle, "n").unwrap());
        }
        /// Leaves its slot meanwhile.
        extern "C" fn note_in_table(handle: u64) {
            note(handle);
            assert!(crate::aot_get_value(handle).is_some());
            assert!(!contains(handle));
        }
        alone(|| {
            crate::object_lifetime::register_class_drop(
                "SlotsDrop".into(),
                note as *const () as usize,
            );
            crate::object_lifetime::register_class_drop(
                "SlotsOut".into(),
                note_in_table as *const () as usize,
            );
            let mut head = None;
            for i in 0..100_000 {
                let link = instance(if i == 2 { "SlotsOut" } else { "SlotsDrop" });
                drop(store(link, "n", RuntimeValue::Int(i)));
                if let Some(head) = head {
                    drop(store_instance(link, "next", head, true).unwrap());
                }
                assert!(complete(link, true));
                head = Some(link);
            }
            let unfinished = instance("SlotsDrop");
            assert!(release(unfinished) && SEEN.lock().is_empty());
            assert!(release(head.unwrap()));
            assert!(SEEN.lock().iter().rev().copied().eq(0..100_000));
            assert_eq!(count(), 0);
        });
    }

    #[test]
    fn releasing_full_slots_preserves_shared_children_and_generation() {
        alone(|| {
            let child = instance("SharedLeaf");
            for _ in 0..512 {
                let parent = instance("TwoOwners");
                drop(store_instance(parent, "left", child, false).unwrap());
                drop(store_instance(parent, "right", child, false).unwrap());
                assert!(release(parent));
                assert!(!contains(parent));
                assert!(contains(child));
            }
            assert!(release(child));
            assert_eq!(count(), 0);

            let leaf = instance("Leaf");
            let root = instance("TwoOwners");
            drop(store_instance(root, "left", leaf, false).unwrap());
            drop(store_instance(root, "right", leaf, true).unwrap());
            assert!(release(root));
            assert_eq!(count(), 0);
            let next = instance("Leaf");
            assert!(!contains(leaf) && !contains(root));
            assert!(release(next));
        });
    }

    #[test]
    fn a_long_chain_does_not_use_the_stack() {
        alone(|| {
            let mut head = instance("SlotsLink");
            let first = head;
            for _ in 0..200_000 {
                let link = instance("SlotsLink");
                drop(store_instance(link, "next", head, true).unwrap());
                head = link;
            }
            assert!(contains(first));
            assert!(release(head));
            assert!(!contains(first) && !contains(head));
        });
    }

    #[test]
    fn fields_out_of_order_or_too_many_go_to_the_table() {
        alone(|| {
            let one = instance_for("SlotsOrder", 6);
            assert!(store(one, "a", RuntimeValue::Int(1)).is_ok());
            assert!(store(one, "b", RuntimeValue::Int(2)).is_ok());
            assert!(store(one, "a", RuntimeValue::Int(3)).is_ok());
            let two = instance("SlotsOrder");
            assert!(store(two, "b", RuntimeValue::Int(1)).is_err());
            assert!(load(two, "b").is_none());
            for name in ["c", "d", "e", "f"] {
                assert!(store(one, name, RuntimeValue::Null).is_ok());
            }
            assert!(store(one, "g", RuntimeValue::Null).is_err());
            assert!(release(one) && release(two));
        });
    }

    #[test]
    fn structs_are_values() {
        alone(|| {
            let Some(object) = create_struct(c"SlotsPoint".as_ptr(), 2) else {
                return;
            };
            let other = create_struct(c"SlotsPoint".as_ptr(), 2).unwrap();
            for handle in [object, other] {
                assert!(store(handle, "x", RuntimeValue::F64(1.5)).is_ok());
                assert!(!contains(handle) && class_of(handle).is_none() && share(handle).is_none());
            }
            let copy = copy_struct(object).unwrap();
            assert!(store(copy, "x", RuntimeValue::F64(2.5)).is_ok());
            assert_eq!(crate::native_abi::aot_value_eq(object, copy), 0);
            assert_eq!(crate::native_abi::aot_value_eq(object, other), 1);
            crate::release_value(copy);

            // A field copies a struct, so it does not keep the handle.
            let holder = instance("SlotsHolder");
            assert!(store_instance(holder, "point", object, false).is_none());
            assert!(release(holder));

            assert_eq!(crate::native_abi::aot_value_eq(object, other), 1);
            let Some(RuntimeValue::Object(fields)) = crate::aot_get_value(object) else {
                panic!("no object");
            };
            let tag = RuntimeValue::String("SlotsPoint".into());
            assert_eq!(fields.get(STRUCT_TAG_KEY), Some(&tag));
            assert!(fields.get(CLASS_TAG_KEY).is_none());
            crate::release_value(object);
            crate::release_value(other);
            assert!(crate::aot_get_value(object).is_none());
        });
    }

    #[test]
    fn enum_values_are_values() {
        alone(|| {
            // SAFETY: literals are static.
            let name =
                |text: &'static std::ffi::CStr| unsafe { EnumName::new(text.as_ptr() as u64) };
            let (tree, leaf, node) = (name(c"SlotsTree"), name(c"Leaf"), name(c"Node"));
            let Ok(one) = create_variant(tree, node, Some(RuntimeValue::Int(4))) else {
                return;
            };
            let two = create_variant(tree, leaf, None).unwrap();
            assert_eq!(is_variant(one, node, true), Some(true));
            assert_eq!(is_variant(one, leaf, false), Some(false));
            assert_eq!(is_variant(two, leaf, false), Some(true));
            assert_eq!(is_variant(two, leaf, true), Some(false));
            assert_eq!(payload(one), Some(RuntimeValue::Int(4)));
            // It is no instance, and has no fields that slots know.
            assert!(!contains(one) && share(one).is_none() && load(one, "value").is_none());
            assert!(store(one, "value", RuntimeValue::Null).is_err());
            assert!(!store_word(one, node.address(), 1, crate::words::kind::INT));
            assert!(retain(one));
            assert_eq!(
                crate::aot_get_value(one).unwrap().as_string(),
                r#"{tag: "Node", value: 4, __enum: "SlotsTree"}"#
            );
            // It moved with both of its owners.
            assert_eq!(is_variant(one, node, true), None);
            crate::release_value(one);
            assert!(crate::aot_get_value(one).is_some());
            crate::release_value(one);
            assert!(crate::aot_get_value(one).is_none());

            let object = instance("SlotsNode");
            let value = crate::stored_value(object);
            let holder = create_variant(tree, node, Some(value)).unwrap();
            assert!(release(object) && contains(object));
            assert!(matches!(payload(holder), Some(RuntimeValue::Instance(_))));
            assert!(release(holder) && !contains(object));
            assert!(release(two) && !release(two));
        });
    }

    #[test]
    fn words_and_values_agree() {
        alone(|| {
            use crate::words::kind;
            let object = instance("SlotsWords");
            let name = |text: &'static std::ffi::CStr| text.as_ptr() as u64;
            let text = |text: &'static std::ffi::CStr| text.to_str().unwrap();
            // The first write of a name goes through the general code.
            assert!(!store_word(object, name(c"a"), 5, kind::INT));
            assert!(store(object, text(c"a"), RuntimeValue::Int(1)).is_ok());
            assert_eq!(load_word(object, name(c"a"), 0), Some(1));
            assert!(store_word(object, name(c"a"), 5, kind::INT));
            assert_eq!(load_word(object, name(c"a"), 0), Some(5));
            assert_eq!(load_word(object, name(c"b"), 0), None);

            let child = instance("SlotsWordsChild");
            assert!(store_word(object, name(c"a"), child, kind::BORROWED));
            assert!(release(child) && contains(child));
            // Overwriting the field gives up the last owner.
            let null = crate::immediate::NULL_WORD;
            assert!(store_word(object, name(c"a"), null, kind::BORROWED));
            assert!(!contains(child));
            assert_eq!(load_word(object, name(c"a"), 0), Some(null));
            assert!(!store_word(object, name(c"a"), child, kind::OWNED));
            assert!(release(object));
            assert!(!store_word(object, name(c"a"), 1, kind::INT));
        });
    }
}
