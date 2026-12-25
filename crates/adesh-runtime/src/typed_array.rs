//! Contiguous storage for arrays whose elements are all 64-bit numbers.
//!
//! # Layout
//! The table entry of such an array owns an [`ArrayHeader`]: the `AdeshArray`
//! of `docs/RUNTIME_ABI.md` (pointer, length, capacity, 8-byte stride) followed
//! by the handle of the array. Compiled code keeps the address of the header
//! next to the variable and reads elements without a call:
//!
//! 1. `header.handle == variable`, or ask [`adesh_rt_array_view`] for the header;
//! 2. `index < header.len` (unsigned), or take the general path, which knows
//!    about negative indexes and raises the error;
//! 3. load or store `header.data[index]`.
//!
//! # Fallback
//! The storage is private to the table entry. A runtime operation that asks the
//! table for the `RuntimeValue` turns the elements back into values first
//! (`HandleTable::get`), so no other code has to know about it. The array gets
//! typed storage again once enough elements were accessed one by one to pay for
//! the conversion ([`earned`]).
//!
//! # Safety of cached headers
//! Headers are never returned to the allocator, only reused for other arrays,
//! and a retired header has a handle that no variable can hold. A stale address
//! therefore always points to a header, and step 1 rejects it.
//!
//! # Threads
//! Compiled code reads headers without a lock. Typed storage exists only while
//! the program has one thread that runs its code: [`leave_single_thread`] must
//! be called before another one starts.

use crate::abi::AdeshArray;
use crate::{RuntimeMutex, RuntimeValue};
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};

/// The handle in a header that belongs to no array.
const NO_HANDLE: u64 = u64::MAX;

/// Which values the words of an array stand for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Element {
    Int,
    I64,
    Float,
    F64,
    /// Literals store floats as `f32` if every element is exact in it. The
    /// buffer holds doubles; the width is chosen again on the way back.
    Narrowest,
}

impl Element {
    fn is_float(self) -> bool {
        !matches!(self, Element::Int | Element::I64)
    }

    fn of(value: &RuntimeValue) -> Option<Self> {
        Some(match value {
            RuntimeValue::Int(_) => Element::Int,
            RuntimeValue::I64(_) => Element::I64,
            RuntimeValue::Float(_) => Element::Float,
            RuntimeValue::F64(_) => Element::F64,
            RuntimeValue::F32(_) => Element::Narrowest,
            _ => return None,
        })
    }

    fn word(value: &RuntimeValue) -> u64 {
        match value {
            RuntimeValue::Int(n) | RuntimeValue::I64(n) => *n as u64,
            RuntimeValue::Float(x) | RuntimeValue::F64(x) => x.to_bits(),
            RuntimeValue::F32(x) => f64::from(*x).to_bits(),
            _ => 0,
        }
    }

    fn value(self, word: u64) -> RuntimeValue {
        match self {
            Element::Int => RuntimeValue::Int(word as i64),
            Element::I64 => RuntimeValue::I64(word as i64),
            Element::Float => RuntimeValue::Float(f64::from_bits(word)),
            Element::F64 | Element::Narrowest => RuntimeValue::F64(f64::from_bits(word)),
        }
    }
}

/// What compiled code reads. The offsets of `array` and `handle` are fixed.
#[repr(C)]
pub struct ArrayHeader {
    pub array: AdeshArray,
    /// The array it belongs to.
    pub handle: u64,
    element: Element,
}

const _: () = {
    assert!(core::mem::offset_of!(ArrayHeader, array) == 0);
    assert!(core::mem::offset_of!(AdeshArray, data) == 0);
    assert!(core::mem::size_of::<usize>() != 8 || core::mem::offset_of!(AdeshArray, len) == 8);
    assert!(core::mem::size_of::<usize>() != 8 || core::mem::offset_of!(AdeshArray, cap) == 16);
    assert!(core::mem::size_of::<usize>() != 8 || core::mem::offset_of!(ArrayHeader, handle) == 48);
};

const RETIRED: ArrayHeader = ArrayHeader {
    array: AdeshArray {
        data: core::ptr::null_mut(),
        len: 0,
        cap: 0,
        elem_size: 8,
        elem_align: 8,
        elem_drop: None,
    },
    handle: NO_HANDLE,
    element: Element::Int,
};

struct Retired(ArrayHeader);
// SAFETY: this header is never written: only headers of live arrays are.
unsafe impl Sync for Retired {}
static NO_ARRAY: Retired = Retired(RETIRED);

/// Headers without an array.
struct Pool(Vec<NonNull<ArrayHeader>>);
// SAFETY: the pool is the only owner of the headers in it.
unsafe impl Send for Pool {}
static POOL: RuntimeMutex<Pool> = RuntimeMutex::new(Pool(Vec::new()));

/// Typed storage of one table entry; owns its header and buffer.
pub(crate) struct TypedArray(NonNull<ArrayHeader>);

// SAFETY: the storage is reached only under the lock of its shard, or by the
// single thread that runs compiled code; see the module documentation.
unsafe impl Send for TypedArray {}

impl TypedArray {
    fn new(handle: u64, words: Vec<u64>, element: Element) -> Self {
        let header = POOL.lock().0.pop().unwrap_or_else(|| {
            // Not freed on purpose: compiled code may keep the address.
            NonNull::from(Box::leak(Box::new(RETIRED)))
        });
        let mut typed = Self(header);
        typed.put(words);
        // SAFETY: the header left the pool, so this is its only owner.
        unsafe {
            (*header.as_ptr()).element = element;
            (*header.as_ptr()).handle = handle;
        }
        typed
    }

    /// Typed storage for `items`, if they are all of one kind.
    pub(crate) fn from_values(handle: u64, items: &[RuntimeValue], floats: bool) -> Option<Self> {
        let element = match items.first() {
            Some(first) => Element::of(first)?,
            None if floats => Element::F64,
            None => Element::Int,
        };
        if element.is_float() != floats
            || !items.iter().all(|item| Element::of(item) == Some(element))
        {
            return None;
        }
        let words = items.iter().map(Element::word).collect();
        Some(Self::new(handle, words, element))
    }

    fn header(&self) -> &ArrayHeader {
        // SAFETY: headers stay allocated, and `self` owns this one.
        unsafe { self.0.as_ref() }
    }

    fn put(&mut self, words: Vec<u64>) {
        let mut words = core::mem::ManuallyDrop::new(words);
        // SAFETY: as in `header`.
        let array = unsafe { &mut self.0.as_mut().array };
        array.data = words.as_mut_ptr().cast();
        array.len = words.len();
        array.cap = words.capacity();
    }

    fn take(&mut self) -> Vec<u64> {
        // SAFETY: as in `header`.
        let array = unsafe { &mut self.0.as_mut().array };
        let (data, len, cap) = (array.data, array.len, array.cap);
        (array.data, array.len, array.cap) = (core::ptr::null_mut(), 0, 0);
        if data.is_null() {
            return Vec::new();
        }
        // SAFETY: `put` took these from a `Vec<u64>`. Compiled code changes only
        // `len`, up to `cap`, after writing the elements before it.
        unsafe { Vec::from_raw_parts(data.cast(), len, cap) }
    }

    fn words(&self) -> &[u64] {
        let array = &self.header().array;
        if array.data.is_null() {
            return &[];
        }
        // SAFETY: see `take`.
        unsafe { core::slice::from_raw_parts(array.data.cast(), array.len) }
    }

    pub(crate) fn len(&self) -> usize {
        self.header().array.len
    }

    pub(crate) fn get(&self, position: usize) -> Option<RuntimeValue> {
        let word = *self.words().get(position)?;
        Some(self.header().element.value(word))
    }

    pub(crate) fn is_float(&self) -> bool {
        self.header().element.is_float()
    }

    /// Give the elements the type `name`. False if that would change a word.
    pub(crate) fn retype(&mut self, name: &str) -> bool {
        let element = match (name, self.is_float()) {
            ("i64", false) => Element::I64,
            ("f64", true) => Element::F64,
            _ => return false,
        };
        // SAFETY: as in `header`.
        unsafe { self.0.as_mut().element = element };
        true
    }

    /// Make room for one more element.
    pub(crate) fn grow(&mut self) {
        let mut words = self.take();
        words.reserve(1);
        self.put(words);
    }

    pub(crate) fn address(&self) -> *const ArrayHeader {
        self.0.as_ptr()
    }

    /// The elements as values. The storage is empty afterwards.
    pub(crate) fn take_values(&mut self) -> Vec<RuntimeValue> {
        let element = self.header().element;
        let words = self.take();
        let exact = |word: &u64| {
            let value = f64::from_bits(*word);
            f64::from(value as f32).to_bits() == *word
        };
        if element == Element::Narrowest && words.iter().all(exact) {
            return words
                .iter()
                .map(|word| RuntimeValue::F32(f64::from_bits(*word) as f32))
                .collect();
        }
        words.iter().map(|word| element.value(*word)).collect()
    }
}

impl Drop for TypedArray {
    fn drop(&mut self) {
        drop(self.take());
        // SAFETY: as in `header`. From here on no variable matches the header.
        unsafe { self.0.as_mut().handle = NO_HANDLE };
        POOL.lock().0.push(self.0);
    }
}

/// Whether an array of `len` values has been asked for its storage often enough
/// since it was last converted.
pub(crate) fn earned(requests: u32, len: usize) -> bool {
    requests as usize >= len / 8
}

static MANY_THREADS: AtomicBool = AtomicBool::new(false);

pub(crate) fn is_single_threaded() -> bool {
    !MANY_THREADS.load(Ordering::Acquire)
}

/// Give up typed storage for good, because another thread is about to run code
/// of the program. The caller must still be the only thread that does.
pub fn leave_single_thread() {
    if !MANY_THREADS.swap(true, Ordering::AcqRel) {
        crate::retire_typed_arrays();
        crate::instance_slots::end_inline_access();
    }
}

/// The header of an array of 64-bit integers or, if `floats` is not 0, doubles.
/// If the array cannot have one, the result matches no handle and is empty.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_array_view(handle: u64, floats: u64) -> *const ArrayHeader {
    crate::with_typed_array(handle, floats != 0, |typed| typed.address()).unwrap_or(&NO_ARRAY.0)
}

/// As [`adesh_rt_array_view`], with room for one more element.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_array_grow(handle: u64, floats: u64) -> *const ArrayHeader {
    crate::with_typed_array(handle, floats != 0, |typed| {
        typed.grow();
        typed.address()
    })
    .unwrap_or(&NO_ARRAY.0)
}
