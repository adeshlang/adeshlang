//! Contiguous storage for arrays whose elements are all numbers or booleans of
//! one type.
//!
//! # Layout
//! The table entry of such an array owns an [`ArrayHeader`]: the `AdeshArray`
//! of `docs/RUNTIME_ABI.md` (pointer, length, capacity, stride) followed
//! by the handle of the array. Compiled code keeps the address of the header
//! next to the variable and reads elements without a call:
//!
//! 1. `header.handle == variable`, or ask [`adesh_rt_array_view`] for the header;
//! 2. `index < header.len` (unsigned), or take the general path, which knows
//!    about negative indexes and raises the error;
//! 3. load or store `header.data[index]`.
//!
//! An array of such arrays has the addresses of the headers of its rows as
//! elements, so `a[i][j]` repeats steps 2 and 3. Only the outer array has a
//! handle; the rows belong to it.
//!
//! # Text
//! A string of ASCII characters is stored the same way, with a byte for each
//! character, if compiled code reads or appends to it one by one. Copies of a
//! string do not follow its changes, unlike those of an array, so only a string
//! with one owner says that it has room ([`TypedArray::share`]).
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
//! therefore always points to a header, and step 1 rejects it. A header is only
//! reused for elements of the same kind, so one that matches the variable also
//! has the stride that the code was compiled for.
//!
//! # Threads
//! Compiled code reads headers without a lock. Typed storage exists only while
//! the program has one thread that runs its code: [`enter_threads`] must be
//! called before another one starts, and [`exit_threads`] once that one has
//! ended. [`leave_single_thread`] ends it for good.

use crate::abi::AdeshArray;
use crate::words::kind;
use crate::{RuntimeMutex, RuntimeValue};
use core::mem::MaybeUninit;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, Ordering};

/// The handle in a header that belongs to no array.
const NO_HANDLE: u64 = u64::MAX;

/// The kinds of elements that compiled code asks for: 0 for 64-bit integers, 1
/// for doubles, and the number of [`kind`] for the others.
const INTEGERS: u64 = 0;
const DOUBLES: u64 = 1;
/// Added for each level of nesting: `ROWS + DOUBLES` is an array of arrays of
/// doubles.
const ROWS: u64 = 16;
/// Room for up to four levels.
const CODES: usize = 64;
/// The characters of a string. No array has elements of this kind.
pub const TEXT: u64 = kind::LITERAL;
/// How often a string is asked for its storage before it gets it. Most are too
/// short to gain anything.
const TEXT_PRICE: u32 = 8;

/// Which values the elements of an array stand for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Element {
    Int,
    I64,
    Float,
    F64,
    /// Literals store floats as `f32` if every element is exact in it. The
    /// buffer holds doubles; the width is chosen again on the way back.
    Narrowest,
    U64,
    I32,
    I16,
    I8,
    U32,
    U16,
    U8,
    F32,
    Bool,
    /// An ASCII character other than NUL.
    Text,
    /// Arrays; the number is the kind of this one.
    Rows(u8),
}

impl Element {
    /// The kind of elements it is stored as.
    fn code(self) -> u64 {
        match self {
            Element::Int | Element::I64 => INTEGERS,
            Element::Float | Element::F64 | Element::Narrowest => DOUBLES,
            Element::U64 => kind::U64,
            Element::I32 => kind::I32,
            Element::I16 => kind::I16,
            Element::I8 => kind::I8,
            Element::U32 => kind::U32,
            Element::U16 => kind::U16,
            Element::U8 => kind::U8,
            Element::F32 => kind::F32,
            Element::Bool => kind::BOOL,
            Element::Text => TEXT,
            Element::Rows(code) => u64::from(code),
        }
    }

    /// The elements of an empty array.
    fn default_of(code: u64) -> Option<Self> {
        Some(match code {
            INTEGERS => Element::Int,
            DOUBLES => Element::F64,
            kind::U64 => Element::U64,
            kind::I32 => Element::I32,
            kind::I16 => Element::I16,
            kind::I8 => Element::I8,
            kind::U32 => Element::U32,
            kind::U16 => Element::U16,
            kind::U8 => Element::U8,
            kind::F32 => Element::F32,
            kind::BOOL => Element::Bool,
            code if (ROWS..CODES as u64).contains(&code) => Element::Rows(code as u8),
            _ => return None,
        })
    }

    /// What a word of this [`kind`] is, if it is a number of a known type.
    fn of_kind(word: u64) -> Option<Self> {
        Some(match word {
            kind::INT => Element::Int,
            kind::I64 => Element::I64,
            kind::I32 => Element::I32,
            kind::I16 => Element::I16,
            kind::I8 => Element::I8,
            kind::U64 => Element::U64,
            kind::U32 => Element::U32,
            kind::U16 => Element::U16,
            kind::U8 => Element::U8,
            kind::F64 | kind::DECLARED_F64 => Element::F64,
            kind::BOOL => Element::Bool,
            _ => return None,
        })
    }

    /// Bytes from one element to the next.
    fn stride(self) -> usize {
        match self {
            Element::U8 | Element::I8 | Element::Bool | Element::Text => 1,
            Element::U16 | Element::I16 => 2,
            Element::U32 | Element::I32 | Element::F32 => 4,
            _ => 8,
        }
    }

    /// Elements in 8 bytes, the unit of the buffer.
    fn per_unit(self) -> usize {
        size_of::<Unit>() / self.stride()
    }

    fn of(value: &RuntimeValue, code: u64) -> Option<Self> {
        let element = match value {
            RuntimeValue::Int(_) => Element::Int,
            RuntimeValue::I64(_) => Element::I64,
            RuntimeValue::Float(_) => Element::Float,
            RuntimeValue::F64(_) => Element::F64,
            RuntimeValue::F32(_) if code == DOUBLES => Element::Narrowest,
            RuntimeValue::F32(_) => Element::F32,
            RuntimeValue::U64(_) => Element::U64,
            RuntimeValue::I32(_) => Element::I32,
            RuntimeValue::I16(_) => Element::I16,
            RuntimeValue::I8(_) => Element::I8,
            RuntimeValue::U32(_) => Element::U32,
            RuntimeValue::U16(_) => Element::U16,
            RuntimeValue::U8(_) => Element::U8,
            RuntimeValue::Bool(_) => Element::Bool,
            _ => return None,
        };
        (element.code() == code).then_some(element)
    }

    /// The bits of `value`. Only the lowest [`Self::stride`] bytes are stored.
    fn word(self, value: &RuntimeValue) -> u64 {
        match value {
            RuntimeValue::Int(n) | RuntimeValue::I64(n) => *n as u64,
            RuntimeValue::Float(x) | RuntimeValue::F64(x) => x.to_bits(),
            RuntimeValue::F32(x) if self == Element::Narrowest => f64::from(*x).to_bits(),
            RuntimeValue::F32(x) => u64::from(x.to_bits()),
            RuntimeValue::U64(n) => *n,
            RuntimeValue::I32(n) => *n as u64,
            RuntimeValue::I16(n) => *n as u64,
            RuntimeValue::I8(n) => *n as u64,
            RuntimeValue::U32(n) => u64::from(*n),
            RuntimeValue::U16(n) => u64::from(*n),
            RuntimeValue::U8(n) => u64::from(*n),
            RuntimeValue::Bool(b) => u64::from(*b),
            _ => 0,
        }
    }

    /// The value of a number. Rows have to be converted: see `take_values`.
    fn value(self, word: u64) -> RuntimeValue {
        match self {
            Element::Rows(_) => RuntimeValue::Null,
            Element::Int => RuntimeValue::Int(word as i64),
            Element::I64 => RuntimeValue::I64(word as i64),
            Element::Float => RuntimeValue::Float(f64::from_bits(word)),
            Element::F64 | Element::Narrowest => RuntimeValue::F64(f64::from_bits(word)),
            Element::U64 => RuntimeValue::U64(word),
            Element::I32 => RuntimeValue::I32(word as i32),
            Element::I16 => RuntimeValue::I16(word as i16),
            Element::I8 => RuntimeValue::I8(word as i8),
            Element::U32 => RuntimeValue::U32(word as u32),
            Element::U16 => RuntimeValue::U16(word as u16),
            Element::U8 => RuntimeValue::U8(word as u8),
            Element::F32 => RuntimeValue::F32(f32::from_bits(word as u32)),
            Element::Bool => RuntimeValue::Bool(word as u8 != 0),
            Element::Text => RuntimeValue::String(char::from(word as u8).to_string()),
        }
    }

    /// Read the element at `position` of `data`.
    ///
    /// # Safety
    /// That element must be inside the buffer and written.
    unsafe fn read(self, data: *const u8, position: usize) -> u64 {
        // SAFETY: guaranteed by the caller; the buffer is aligned to 8 bytes.
        unsafe {
            match self.stride() {
                1 => u64::from(data.add(position).read()),
                2 => u64::from(data.cast::<u16>().add(position).read()),
                4 => u64::from(data.cast::<u32>().add(position).read()),
                _ => data.cast::<u64>().add(position).read(),
            }
        }
    }

    /// Write the element at `position` of `data`.
    ///
    /// # Safety
    /// That element must be inside the buffer.
    unsafe fn write(self, data: *mut u8, position: usize, word: u64) {
        // SAFETY: as in `read`.
        unsafe {
            match self.stride() {
                1 => data.add(position).write(word as u8),
                2 => data.cast::<u16>().add(position).write(word as u16),
                4 => data.cast::<u32>().add(position).write(word as u32),
                _ => data.cast::<u64>().add(position).write(word),
            }
        }
    }
}

/// What buffers are allocated in. The bytes after the last element of a narrow
/// type are not written.
type Unit = MaybeUninit<u64>;

/// What compiled code reads. The offsets of `array` and `handle` are fixed.
#[repr(C)]
pub struct ArrayHeader {
    pub array: AdeshArray,
    /// The array it belongs to.
    pub handle: u64,
    element: Element,
    /// How many elements the buffer has room for. `array.cap` is 0 while only
    /// the runtime may append.
    room: usize,
    shared: bool,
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
    room: 0,
    shared: false,
};

struct Retired(ArrayHeader);
// SAFETY: this header is never written: only headers of live arrays are.
unsafe impl Sync for Retired {}
static NO_ARRAY: Retired = Retired(RETIRED);

/// Headers without an array, by the kind of elements they are for.
struct Pool([Vec<NonNull<ArrayHeader>>; CODES]);
// SAFETY: the pool is the only owner of the headers in it.
unsafe impl Send for Pool {}
static POOL: RuntimeMutex<Pool> = RuntimeMutex::new(Pool([const { Vec::new() }; CODES]));

/// Typed storage of one table entry; owns its header and buffer.
pub(crate) struct TypedArray(NonNull<ArrayHeader>);

// SAFETY: the storage is reached only under the lock of its shard, or by the
// single thread that runs compiled code; see the module documentation.
unsafe impl Send for TypedArray {}

impl TypedArray {
    /// Storage for the elements with these words.
    fn new(handle: u64, words: impl ExactSizeIterator<Item = u64>, element: Element) -> Self {
        let header = POOL.lock().0[element.code() as usize]
            .pop()
            .unwrap_or_else(|| {
                // Not freed on purpose: compiled code may keep the address.
                NonNull::from(Box::leak(Box::new(RETIRED)))
            });
        let len = words.len();
        let units = len.div_ceil(element.per_unit());
        let mut buffer = vec![Unit::uninit(); units];
        let data = buffer.as_mut_ptr().cast::<u8>();
        for (position, word) in words.enumerate().take(len) {
            // SAFETY: the buffer has room for `len` elements.
            unsafe { element.write(data, position, word) };
        }
        let mut typed = Self(header);
        // SAFETY: the header left the pool, so this is its only owner.
        unsafe {
            let header = &mut *header.as_ptr();
            header.element = element;
            header.array.elem_size = element.stride();
            header.array.elem_align = element.stride();
            header.shared = false;
        }
        typed.put(buffer, len);
        // SAFETY: as above. Compiled code may use the header from here on.
        unsafe { (*header.as_ptr()).handle = handle };
        typed
    }

    /// Typed storage for `items`, if they are all of the kind `code`.
    pub(crate) fn from_values(handle: u64, items: &[RuntimeValue], code: u64) -> Option<Self> {
        if let Some(element @ Element::Rows(_)) = Element::default_of(code) {
            let row = |item: &RuntimeValue| match item {
                RuntimeValue::Array(row) => Self::from_values(NO_HANDLE, row, code - ROWS),
                _ => None,
            };
            let rows: Vec<Self> = items.iter().map(row).collect::<Option<_>>()?;
            return Some(Self::new(
                handle,
                rows.into_iter().map(Self::into_word),
                element,
            ));
        }
        let element = match items.first() {
            Some(first) => Element::of(first, code)?,
            None => Element::default_of(code)?,
        };
        items
            .iter()
            .all(|item| Element::of(item, code) == Some(element))
            .then(|| Self::new(handle, items.iter().map(|item| element.word(item)), element))
    }

    /// Storage for a new array of words of this [`kind`]. The elements are what
    /// [`crate::words::take`] and `unify_float_array_elements` make of them.
    pub(crate) fn from_words(
        handle: u64,
        words: impl ExactSizeIterator<Item = u64> + Clone,
        word_kind: u64,
    ) -> Self {
        let element = Element::of_kind(word_kind).unwrap_or(Element::Int);
        if word_kind != kind::F64 {
            return Self::new(handle, words, element);
        }
        let mut numbers = words.clone().map(f64::from_bits);
        let has_fraction = numbers.clone().any(|x| x.fract() != 0.0);
        let is_narrow = has_fraction && numbers.all(|x| f64::from(x as f32) == x);
        let element = if is_narrow {
            Element::Narrowest
        } else {
            Element::F64
        };
        Self::new(handle, words, element)
    }

    /// The address of the header, as an element of the outer array.
    fn into_word(self) -> u64 {
        let row = core::mem::ManuallyDrop::new(self);
        row.0.as_ptr().expose_provenance() as u64
    }

    /// The row that an outer array gives up.
    ///
    /// # Safety
    /// `word` must be from [`Self::into_word`], and used only once.
    unsafe fn from_word(word: u64) -> Self {
        let header = core::ptr::with_exposed_provenance_mut(word as usize);
        // SAFETY: the address of a header is not null.
        Self(unsafe { NonNull::new_unchecked(header) })
    }

    /// Take the rows out of an array of arrays. None for other arrays.
    fn take_rows(&mut self) -> Vec<Self> {
        let element = self.header().element;
        if !matches!(element, Element::Rows(_)) {
            return Vec::new();
        }
        let (buffer, len) = self.take();
        let data = buffer.as_ptr().cast::<u8>();
        (0..len)
            // SAFETY: `len` rows are in the buffer, which is not used again.
            .map(|position| unsafe { Self::from_word(element.read(data, position)) })
            .collect()
    }

    fn header(&self) -> &ArrayHeader {
        // SAFETY: headers stay allocated, and `self` owns this one.
        unsafe { self.0.as_ref() }
    }

    fn put(&mut self, buffer: Vec<Unit>, len: usize) {
        let mut buffer = core::mem::ManuallyDrop::new(buffer);
        let per_unit = self.header().element.per_unit();
        let room = buffer.capacity() * per_unit;
        // SAFETY: as in `header`.
        let header = unsafe { self.0.as_mut() };
        header.array.data = buffer.as_mut_ptr().cast();
        header.array.len = len;
        header.array.cap = if header.shared { 0 } else { room };
        header.room = room;
    }

    /// Take the buffer and the number of elements in it.
    fn take(&mut self) -> (Vec<Unit>, usize) {
        let per_unit = self.header().element.per_unit();
        // SAFETY: as in `header`.
        let header = unsafe { self.0.as_mut() };
        let array = &mut header.array;
        let (data, len, room) = (array.data, array.len, header.room);
        (array.data, array.len, array.cap) = (core::ptr::null_mut(), 0, 0);
        header.room = 0;
        if data.is_null() {
            return (Vec::new(), 0);
        }
        // SAFETY: `put` took these from a `Vec<Unit>`. Compiled code changes only
        // `len`, up to `cap`, after writing the elements before it.
        let buffer =
            unsafe { Vec::from_raw_parts(data.cast(), len.div_ceil(per_unit), room / per_unit) };
        (buffer, len)
    }

    pub(crate) fn len(&self) -> usize {
        self.header().array.len
    }

    /// The number at `position`. `None` for rows too.
    pub(crate) fn get(&self, position: usize) -> Option<RuntimeValue> {
        let ArrayHeader { array, element, .. } = self.header();
        if position >= array.len || matches!(element, Element::Rows(_)) {
            return None;
        }
        // SAFETY: the position was checked; see `take` for the elements.
        Some(element.value(unsafe { element.read(array.data.cast(), position) }))
    }

    /// Take the last number out. `None`, and nothing happened, for rows, for
    /// characters, and if there is none.
    pub(crate) fn pop(&mut self) -> Option<RuntimeValue> {
        if self.is_text() {
            return None;
        }
        let last = self.len().checked_sub(1)?;
        let value = self.get(last)?;
        // SAFETY: as in `header`. Numbers need no destructor.
        unsafe { self.0.as_mut().array.len = last };
        Some(value)
    }

    /// Whether the elements are of the kind `code`.
    pub(crate) fn holds(&self, code: u64) -> bool {
        self.header().element.code() == code
    }

    /// Give the elements the type `name`. False if that would change a word.
    pub(crate) fn retype(&mut self, name: &str) -> bool {
        let element = match (name, self.header().element) {
            ("i64", Element::Int | Element::I64) => Element::I64,
            ("f64", Element::Float | Element::F64 | Element::Narrowest) => Element::F64,
            ("u64", element @ Element::U64)
            | ("i32", element @ Element::I32)
            | ("i16", element @ Element::I16)
            | ("i8", element @ Element::I8)
            | ("u32", element @ Element::U32)
            | ("u16", element @ Element::U16)
            | ("u8", element @ Element::U8)
            | ("f32", element @ Element::F32)
            | ("bool", element @ Element::Bool) => element,
            _ => return false,
        };
        // SAFETY: as in `header`.
        unsafe { self.0.as_mut().element = element };
        true
    }

    /// Make room for one more element.
    pub(crate) fn grow(&mut self) {
        self.reserve(1);
    }

    fn reserve(&mut self, more: usize) {
        let header = self.header();
        if more <= header.room - header.array.len {
            return;
        }
        let units = more.div_ceil(header.element.per_unit());
        let (mut buffer, len) = self.take();
        buffer.reserve(units);
        self.put(buffer, len);
    }

    /// Storage for the characters of `text`, if each is one byte.
    pub(crate) fn from_text(handle: u64, text: &str) -> Option<Self> {
        let bytes = text.bytes().map(u64::from);
        is_plain(text).then(|| Self::new(handle, bytes, Element::Text))
    }

    pub(crate) fn is_text(&self) -> bool {
        self.header().element == Element::Text
    }

    /// The character at `position` of a text, other than NUL.
    pub(crate) fn text_byte(&self, position: usize) -> Option<u8> {
        let array = &self.header().array;
        // SAFETY: the position was checked; see `take` for the elements.
        (self.is_text() && position < array.len)
            .then(|| unsafe { Element::Text.read(array.data.cast(), position) as u8 })
    }

    /// Append to a text. False if `more` has other characters than it can
    /// store.
    pub(crate) fn push_text(&mut self, more: &str) -> bool {
        if !self.is_text() || !is_plain(more) {
            return false;
        }
        self.reserve(more.len());
        // SAFETY: as in `header`; `reserve` made room for the bytes, which are
        // not in this buffer: only its owner changes a text.
        unsafe {
            let array = &mut self.0.as_mut().array;
            let end = array.data.cast::<u8>().add(array.len);
            core::ptr::copy_nonoverlapping(more.as_ptr(), end, more.len());
            array.len += more.len();
        }
        true
    }

    /// The text. The storage is empty afterwards.
    pub(crate) fn take_text(&mut self) -> String {
        let (buffer, len) = self.take();
        // SAFETY: the first `len` bytes are written; see `take`.
        let bytes = unsafe { core::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), len) };
        bytes.iter().copied().map(char::from).collect()
    }

    /// Tell a text whether it has several owners. Compiled code may append to
    /// it only if it has not.
    pub(crate) fn share(&mut self, shared: bool) {
        if self.is_text() {
            // SAFETY: as in `header`.
            let header = unsafe { self.0.as_mut() };
            header.shared = shared;
            header.array.cap = if shared { 0 } else { header.room };
        }
    }

    fn can_append(&self) -> bool {
        !self.header().shared
    }

    pub(crate) fn address(&self) -> *const ArrayHeader {
        self.0.as_ptr()
    }

    /// The elements as values. The storage is empty afterwards.
    pub(crate) fn take_values(&mut self) -> Vec<RuntimeValue> {
        let element = self.header().element;
        if matches!(element, Element::Rows(_)) {
            let rows = self.take_rows().into_iter();
            return rows
                .map(|mut row| RuntimeValue::Array(row.take_values().into()))
                .collect();
        }
        let (buffer, len) = self.take();
        let data = buffer.as_ptr().cast::<u8>();
        // SAFETY: `len` elements are in the buffer.
        let words = (0..len).map(|position| unsafe { element.read(data, position) });
        let exact = |word: u64| {
            let value = f64::from_bits(word);
            f64::from(value as f32).to_bits() == word
        };
        if element == Element::Narrowest && words.clone().all(exact) {
            return words
                .map(|word| RuntimeValue::F32(f64::from_bits(word) as f32))
                .collect();
        }
        words.map(|word| element.value(word)).collect()
    }
}

impl Drop for TypedArray {
    fn drop(&mut self) {
        drop(self.take_rows());
        drop(self.take());
        let code = self.header().element.code();
        // SAFETY: as in `header`. From here on no variable matches the header.
        unsafe { self.0.as_mut().handle = NO_HANDLE };
        POOL.lock().0[code as usize].push(self.0);
    }
}

/// Whether every character is one byte that has a word of its own.
fn is_plain(text: &str) -> bool {
    text.bytes().all(|byte| matches!(byte, 1..=127))
}

pub(crate) fn text_price(text: &str) -> u32 {
    let price = u32::try_from(text.len() / 8).unwrap_or(AT_ONCE);
    price.clamp(TEXT_PRICE, AT_ONCE - 1)
}

/// Requests that a new array does not have to wait for.
pub(crate) const AT_ONCE: u32 = u32::MAX;

/// How often an array has to be asked for its storage, after it was converted
/// back, to pay for the conversion.
pub(crate) fn price(items: &[RuntimeValue], code: u64) -> u32 {
    fn weight(items: &[RuntimeValue], code: u64) -> usize {
        if code < ROWS {
            return items.len();
        }
        let rows = items.iter().map(|item| match item {
            RuntimeValue::Array(row) => weight(row, code - ROWS),
            _ => 0,
        });
        rows.fold(items.len(), usize::saturating_add)
    }
    u32::try_from(weight(items, code) / 8).map_or(AT_ONCE - 1, |price| price.min(AT_ONCE - 1))
}

/// Whether [`TypedArray::from_words`] knows what words of this [`kind`] are.
pub(crate) fn is_number_kind(word: u64) -> bool {
    Element::of_kind(word).is_some()
}

static MANY_THREADS: AtomicBool = AtomicBool::new(false);

/// How many other threads may run code of the program.
static OTHER_THREADS: RuntimeMutex<usize> = RuntimeMutex::new(0);

pub(crate) fn is_single_threaded() -> bool {
    !MANY_THREADS.load(Ordering::Acquire)
}

/// Give up typed storage for good, because other threads are about to run code
/// of the program.
pub fn leave_single_thread() {
    enter_threads();
}

/// Give up typed storage while another thread runs code of the program. Call
/// this before that thread starts.
pub(crate) fn enter_threads() {
    let mut others = OTHER_THREADS.lock();
    *others += 1;
    if *others == 1 {
        MANY_THREADS.store(true, Ordering::Release);
        crate::retire_typed_arrays();
        crate::instance_slots::end_inline_access();
    }
}

/// Undo one [`enter_threads`] after its thread has ended. Once none is left,
/// the caller is the only thread that runs code of the program, and typed
/// storage and inline access to slots come back.
pub(crate) fn exit_threads() {
    let mut others = OTHER_THREADS.lock();
    *others -= 1;
    if *others == 0 {
        MANY_THREADS.store(false, Ordering::Release);
        crate::instance_slots::resume_inline_access();
    }
}

/// One [`enter_threads`] that [`exit_threads`] undoes when this value is dropped,
/// including when the work panics.
pub(crate) struct OtherThreads;

impl OtherThreads {
    pub(crate) fn enter() -> Self {
        enter_threads();
        Self
    }
}

impl Drop for OtherThreads {
    fn drop(&mut self) {
        exit_threads();
    }
}

/// The header of an array with elements of the kind `code`. If the array cannot
/// have one, the result matches no handle and is empty.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_array_view(handle: u64, code: u64) -> *const ArrayHeader {
    crate::with_typed_array(handle, code, |typed| typed.address()).unwrap_or(&NO_ARRAY.0)
}

/// As [`adesh_rt_array_view`], with room for one more element. The result also
/// matches no handle if the caller must not append.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_array_grow(handle: u64, code: u64) -> *const ArrayHeader {
    crate::with_typed_array(handle, code, |typed| {
        typed.grow();
        typed.can_append().then(|| typed.address())
    })
    .flatten()
    .unwrap_or(&NO_ARRAY.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_elements_come_back_as_they_were() {
        use RuntimeValue as V;
        let arrays: [(u64, Vec<V>); 7] = [
            (kind::U8, vec![V::U8(0), V::U8(255), V::U8(7)]),
            (kind::I8, vec![V::I8(-128), V::I8(-1), V::I8(127)]),
            (kind::U16, vec![V::U16(65535), V::U16(1)]),
            (kind::I32, vec![V::I32(i32::MIN), V::I32(-1), V::I32(3)]),
            (kind::U64, vec![V::U64(u64::MAX)]),
            (kind::F32, vec![V::F32(0.1), V::F32(-2.5), V::F32(1e30)]),
            (kind::BOOL, vec![V::Bool(true); 9]),
        ];
        for (code, items) in arrays {
            let mut typed = TypedArray::from_values(1, &items, code).expect("one type");
            assert_eq!(typed.len(), items.len());
            assert_eq!(typed.get(items.len()), None);
            for _ in 0..20 {
                // What compiled code does for a push.
                typed.grow();
                let last = items.last().expect("an item");
                let element = typed.header().element;
                // SAFETY: `grow` made room, and this is the only owner.
                unsafe {
                    let array = &mut typed.0.as_mut().array;
                    element.write(array.data.cast(), array.len, element.word(last));
                    array.len += 1;
                }
            }
            for (position, item) in items.iter().enumerate() {
                assert_eq!(typed.get(position).as_ref(), Some(item));
            }
            let values = typed.take_values();
            assert_eq!(values.len(), items.len() + 20);
            assert_eq!(values.first(), items.first());
            assert_eq!(values.last(), items.last());
        }
        let mixed = [V::U8(1), V::Int(2)];
        assert!(TypedArray::from_values(1, &mixed, kind::U8).is_none());
        assert!(TypedArray::from_values(1, &[V::Int(2)], kind::U8).is_none());
    }

    #[test]
    fn a_text_grows_in_place_until_it_is_shared() {
        assert!(TypedArray::from_text(1, "h\u{e9}llo").is_none());
        assert!(TypedArray::from_text(1, "a\0").is_none());
        let mut typed = TypedArray::from_text(1, "hello").expect("ASCII");
        assert_eq!((typed.text_byte(4), typed.text_byte(5)), (Some(b'o'), None));
        assert!(typed.push_text(&" world".repeat(20)));
        assert!(!typed.push_text("\u{e9}") && !typed.push_text("\0"));
        typed.share(true);
        assert_eq!(typed.header().array.cap, 0);
        assert!(!typed.can_append());
        // The runtime may, once it knows that the other owners are gone.
        assert!(typed.push_text(&"!".repeat(50)));
        assert_eq!(typed.header().array.cap, 0);
        typed.share(false);
        assert!(typed.can_append() && typed.header().array.cap >= typed.len());
        let whole = format!("hello{}{}", " world".repeat(20), "!".repeat(50));
        assert_eq!(typed.take_text(), whole);
        assert_eq!(typed.len(), 0);
        // The next text to get the header is not shared.
        typed.share(true);
        drop(typed);
        assert!(TypedArray::from_text(2, "x").expect("ASCII").can_append());
    }

    #[test]
    fn rows_come_back_as_they_were() {
        use RuntimeValue as V;
        let rows = vec![
            V::Array(vec![V::F64(1.5), V::F64(-2.0)].into()),
            V::Array(Vec::new().into()),
            V::Array(vec![V::F64(0.1)].into()),
        ];
        for _ in 0..3 {
            let mut typed = TypedArray::from_values(1, &rows, ROWS + DOUBLES).expect("rows");
            assert!(typed.holds(ROWS + DOUBLES) && !typed.holds(DOUBLES));
            assert_eq!((typed.len(), typed.get(0)), (3, None));
            typed.grow();
            assert_eq!(typed.take_values(), rows);
            drop(TypedArray::from_values(1, &rows, ROWS + DOUBLES));
        }
        assert!(TypedArray::from_values(1, &rows, ROWS).is_none());
        assert!(TypedArray::from_values(1, &rows, 2 * ROWS + DOUBLES).is_none());
        let deep = [V::Array(rows.into())];
        let mut typed = TypedArray::from_values(1, &deep, 2 * ROWS + DOUBLES).expect("rows");
        assert_eq!(typed.take_values(), deep);
    }

    #[test]
    fn a_header_is_reused_only_for_the_same_kind() {
        let bytes = [RuntimeValue::U8(1)];
        let narrow = TypedArray::from_values(1, &bytes, kind::U8).expect("bytes");
        let address = narrow.address();
        drop(narrow);
        let wide = TypedArray::from_values(1, &[RuntimeValue::Int(1)], INTEGERS).expect("ints");
        assert_ne!(wide.address(), address);
    }
}
