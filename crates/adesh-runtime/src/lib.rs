//! Standalone Native Runtime for Adesh Programming Language
//!
//! Provides self-contained C ABI exports for AOT compiled binaries.
//! Includes rich pretty printing, composite structures (objects, arrays, tuples, sets),
//! ARC reference counting, tracked allocations, and standard builtins.

// The native runtime is a C ABI surface: exported `extern "C"` entry points
// take raw pointers from AOT code. Clippy 1.100 treats
// `not_unsafe_ptr_arg_deref` as a correctness denial under `-D clippy::correctness`
// (Light checks). Marking every ABI export `unsafe` would churn the symbol
// surface without changing the contract callers already treat as unsafe FFI.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

// The standard print macros panic when the stream cannot be written, such as a
// closed pipe or a full disk. In this crate that would take down the program
// (or the host of the JIT), so they are replaced by macros that carry on.
macro_rules! write_or_ignore {
    ($stream:expr, $write:ident, $($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = $write!($stream, $($arg)*);
    }};
}
macro_rules! print {
    ($($arg:tt)*) => { write_or_ignore!(std::io::stdout(), write, $($arg)*) };
}
macro_rules! println {
    ($($arg:tt)*) => { write_or_ignore!(std::io::stdout(), writeln, $($arg)*) };
}
macro_rules! eprintln {
    ($($arg:tt)*) => { write_or_ignore!(std::io::stderr(), writeln, $($arg)*) };
}

pub mod abi;
pub mod abi_v1;
pub mod abi_v2;
mod aligned_rows;
pub mod allocator;
pub mod allocator_v2;
pub mod arc_cell;
pub mod async_rt;
pub mod backtrace;
pub mod closure;
pub mod concurrency_v2;
pub mod enum_value;
pub mod env_builtins;
pub mod explicit_int;
pub mod fields;
pub mod free_functions;
mod handle_map;
pub mod immediate;
pub mod instance;
pub mod instance_slots;
pub mod interp_callbacks;
pub mod jit_callbacks;
pub mod native_abi;
pub mod native_output;
pub mod net;
pub mod number_methods;
pub mod object_lifetime;
pub mod panic;
pub mod path_builtins;
pub mod platform;
pub mod plugin;
pub mod raw_memory;
pub mod resource_trace;
pub mod sanitizer_rt;
pub(crate) mod sequence_methods;
pub mod shared;
pub mod stack;
pub mod stdlib_call;
pub mod stream_io;
pub mod sys_io;
pub mod threading;
pub mod typed_array;
pub mod unwind_abi;
pub mod url;
pub mod wasm_alloc;
pub mod weak_instance;
pub mod words;

pub use abi::*;
pub use abi_v1::*;
pub use adesh_format as formatting;
pub use allocator::*;
pub use allocator_v2::{AlignedAllocator, AllocStats, Allocator, BumpAllocator};
pub use async_rt::*;
pub use backtrace::*;
pub use concurrency_v2::*;
pub use env_builtins::*;
pub use instance::{InstanceRef, stored_value};
pub use native_abi::*;
pub use native_output::*;
pub use panic::*;
pub use path_builtins::*;
pub use platform::*;
pub use plugin::*;
pub use resource_trace::*;
pub use sanitizer_rt::*;
pub use stdlib_call::*;
pub use stream_io::*;
pub use sys_io::*;
pub use threading::*;
pub use unwind_abi::*;

use closure::Callable;
use fields::{FieldMap, Name};
use std::collections::BTreeMap;
use std::ffi::{CStr, CString};
use std::fmt::Write as FmtWrite;
use std::io::Write;
use std::os::raw::c_char;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};

// ============================================================================
// Lightweight Standalone Mutex
// ============================================================================
//
// Standalone AOT binaries linked with `adesh-linker` do not link against the
// Rust toolchain's `libstd.rlib`. Rust's `std::sync::Mutex` uses internal
// panic-count tracking (`GLOBAL_PANIC_COUNT`) for lock poisoning which references
// unexported toolchain symbols on Windows/MSVC. `RuntimeMutex` is a self-contained,
// poison-free atomic spinlock that relies solely on hardware atomics and works
// in freestanding and AOT environments.

pub struct RuntimeMutex<T> {
    locked: AtomicBool,
    data: std::cell::UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for RuntimeMutex<T> {}
unsafe impl<T: Send> Send for RuntimeMutex<T> {}

impl<T> RuntimeMutex<T> {
    pub const fn new(data: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            data: std::cell::UnsafeCell::new(data),
        }
    }

    pub fn lock(&self) -> RuntimeMutexGuard<'_, T> {
        // Pure atomics + `spin_loop` only. Do not call `std::thread::yield_now`
        // / `sleep`: freestanding Mach-O AOT images have no working Rust TLS,
        // and those std paths touch it (Phase 13 SIGABRT under dyld).
        let mut pauses = 1;
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            // Wait on a shared copy of the cache line, and longer each time.
            // The bound keeps the lock from standing free for long.
            while self.locked.load(Ordering::Relaxed) {
                for _ in 0..pauses {
                    std::hint::spin_loop();
                }
                pauses = (pauses * 2).min(64);
            }
        }
        RuntimeMutexGuard { mutex: self }
    }

    pub fn try_lock(&self) -> Option<RuntimeMutexGuard<'_, T>> {
        if self
            .locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            Some(RuntimeMutexGuard { mutex: self })
        } else {
            None
        }
    }
}

pub struct RuntimeMutexGuard<'a, T> {
    mutex: &'a RuntimeMutex<T>,
}

impl<'a, T> std::ops::Deref for RuntimeMutexGuard<'a, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.mutex.data.get() }
    }
}

impl<'a, T> std::ops::DerefMut for RuntimeMutexGuard<'a, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.mutex.data.get() }
    }
}

impl<'a, T> Drop for RuntimeMutexGuard<'a, T> {
    fn drop(&mut self) {
        self.mutex.locked.store(false, Ordering::Release);
    }
}

// ============================================================================
// Runtime Value Definition
// ============================================================================

/// Elements of an array, tuple or set. Cloning is O(1); see [`shared`].
pub type SharedVec = shared::Shared<Vec<RuntimeValue>>;
/// Fields of an object. Cloning is O(1); see [`shared`].
pub type SharedMap = shared::Shared<FieldMap>;

#[derive(Debug, Clone)]
pub enum RuntimeValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Char(char),
    String(String),
    U8(u8),
    U16(u16),
    U32(u32),
    U64(u64),
    U128(u128),
    I8(i8),
    I16(i16),
    I32(i32),
    I64(i64),
    I128(i128),
    /// Integer written with an `n` suffix that fits in 128 bits.
    BigInt(i128),
    /// The same suffix when the literal needs more than 128 bits. Print and
    /// float conversion use the decimal text. Integer arithmetic still stops.
    WideBigInt(String),
    F32(f32),
    F64(f64),
    Array(SharedVec),
    Tuple(SharedVec),
    Set(SharedVec),
    Object(SharedMap),
    /// A class instance that is a field, an element or part of another value.
    Instance(instance::InstanceRef),
    /// Non-owning instance handle. Copying it never retains the referent.
    WeakInstance(u64),
    Enum(std::sync::Arc<enum_value::EnumValue>),
    Ref(Box<RuntimeValue>),
    Function(usize),
    /// A closure that outlives the scope that made it.
    Closure(closure::ClosureRef),
    ArcCell(std::sync::Arc<arc_cell::ArcCell>),
    VecDeque(std::collections::VecDeque<RuntimeValue>),
    HashSet(std::collections::HashSet<String>),
    BTreeMap(SharedMap),
    BinaryHeap(std::collections::BinaryHeap<OrderedValue>),
    PriorityQueue(std::collections::BinaryHeap<PriorityItem>),
    BitSet(RuntimeBitSet),
    RingBuffer {
        buffer: Vec<RuntimeValue>,
        head: usize,
        tail: usize,
        count: usize,
        cap: usize,
    },
}

/// Byte size of an array using the same inferred layout as the interpreter:
/// metadata plus `len * element_size` for the narrowest type that holds every element.
fn dynamic_array_sizeof(arr: &[RuntimeValue]) -> usize {
    let (elem_size, metadata) = infer_array_layout(arr);
    metadata + arr.len() * elem_size
}

fn infer_array_layout(values: &[RuntimeValue]) -> (usize, usize) {
    if values.is_empty() {
        return (8, 24);
    }
    let mut any_non_number = false;
    let mut any_float = false;
    let mut all_f32 = true;
    let mut min_signed: Option<i128> = None;
    let mut max_signed: Option<i128> = None;
    let mut max_unsigned: Option<u128> = None;
    for value in values {
        match value {
            RuntimeValue::Float(n) | RuntimeValue::F64(n) => {
                any_float = true;
                if (*n as f32 as f64) != *n {
                    all_f32 = false;
                }
            }
            RuntimeValue::F32(n) => {
                any_float = true;
                let n64 = *n as f64;
                if (n64 as f32 as f64) != n64 {
                    all_f32 = false;
                }
            }
            RuntimeValue::Int(n) => note_int(
                *n as i128,
                &mut min_signed,
                &mut max_signed,
                &mut max_unsigned,
            ),
            RuntimeValue::I8(n) => note_int(
                *n as i128,
                &mut min_signed,
                &mut max_signed,
                &mut max_unsigned,
            ),
            RuntimeValue::I16(n) => note_int(
                *n as i128,
                &mut min_signed,
                &mut max_signed,
                &mut max_unsigned,
            ),
            RuntimeValue::I32(n) => note_int(
                *n as i128,
                &mut min_signed,
                &mut max_signed,
                &mut max_unsigned,
            ),
            RuntimeValue::I64(n) => note_int(
                *n as i128,
                &mut min_signed,
                &mut max_signed,
                &mut max_unsigned,
            ),
            RuntimeValue::U8(n) => note_uint(*n as u128, &mut max_unsigned),
            RuntimeValue::U16(n) => note_uint(*n as u128, &mut max_unsigned),
            RuntimeValue::U32(n) => note_uint(*n as u128, &mut max_unsigned),
            RuntimeValue::U64(n) => note_uint(*n as u128, &mut max_unsigned),
            RuntimeValue::I128(n) => {
                note_int(*n, &mut min_signed, &mut max_signed, &mut max_unsigned)
            }
            RuntimeValue::U128(n) => note_uint(*n, &mut max_unsigned),
            _ => any_non_number = true,
        }
    }
    if any_non_number {
        return (8, 24);
    }
    if any_float {
        return if all_f32 { (4, 16) } else { (8, 24) };
    }
    // A `u128` above `i128::MAX` cannot share a signed layout. Casting it to
    // `i128` wraps to a negative maximum and picks a one-byte slot. A mixed
    // array is dynamic (8-byte slots). An unsigned array of those values uses
    // 16-byte slots, the same layout the interpreter reports.
    if min_signed.is_some() && max_unsigned.is_some_and(|max_u| max_u > i128::MAX as u128) {
        return (8, 24);
    }
    if min_signed.is_some() {
        let min_v = min_signed.unwrap_or(0);
        let max_v = max_signed
            .unwrap_or(min_v)
            .max(max_unsigned.unwrap_or(0) as i128);
        if min_v >= i8::MIN as i128 && max_v <= i8::MAX as i128 {
            (1, 16)
        } else if min_v >= i16::MIN as i128 && max_v <= i16::MAX as i128 {
            (2, 16)
        } else if min_v >= i32::MIN as i128 && max_v <= i32::MAX as i128 {
            (4, 16)
        } else if min_v >= i64::MIN as i128 && max_v <= i64::MAX as i128 {
            (8, 24)
        } else {
            (16, 24)
        }
    } else {
        let max_u = max_unsigned.unwrap_or(0);
        if max_u <= u8::MAX as u128 {
            (1, 16)
        } else if max_u <= u16::MAX as u128 {
            (2, 16)
        } else if max_u <= u32::MAX as u128 {
            (4, 16)
        } else if max_u <= u64::MAX as u128 {
            (8, 24)
        } else {
            (16, 24)
        }
    }
}

fn note_int(
    i: i128,
    min_signed: &mut Option<i128>,
    max_signed: &mut Option<i128>,
    max_unsigned: &mut Option<u128>,
) {
    if i < 0 {
        *min_signed = Some(min_signed.map_or(i, |m| m.min(i)));
        *max_signed = Some(max_signed.map_or(i, |m| m.max(i)));
    } else {
        note_uint(i as u128, max_unsigned);
    }
}

fn note_uint(u: u128, max_unsigned: &mut Option<u128>) {
    *max_unsigned = Some(max_unsigned.map_or(u, |m| m.max(u)));
}

/// Compact word-packed bitset representation.
/// Reduces memory usage by 87.5% compared to `Vec<bool>` (1 bit per entry vs 1 byte),
/// and utilizes hardware `POPCNT` for single-cycle population count.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuntimeBitSet {
    pub words: Vec<u64>,
    pub len: usize,
}

impl RuntimeBitSet {
    pub fn new(len: usize) -> Self {
        let num_words = len.div_ceil(64);
        Self {
            words: vec![0u64; num_words],
            len,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, idx: usize) -> bool {
        if idx >= self.len {
            return false;
        }
        let word_idx = idx / 64;
        let bit_idx = idx % 64;
        (self.words[word_idx] & (1u64 << bit_idx)) != 0
    }

    pub fn set(&mut self, idx: usize) {
        if idx >= self.len {
            self.resize(idx + 1);
        }
        let word_idx = idx / 64;
        let bit_idx = idx % 64;
        self.words[word_idx] |= 1u64 << bit_idx;
    }

    pub fn clear_bit(&mut self, idx: usize) {
        if idx < self.len {
            let word_idx = idx / 64;
            let bit_idx = idx % 64;
            self.words[word_idx] &= !(1u64 << bit_idx);
        }
    }

    pub fn clear_all(&mut self) {
        self.words.fill(0);
    }

    pub fn toggle(&mut self, idx: usize) {
        if idx >= self.len {
            self.resize(idx + 1);
        }
        let word_idx = idx / 64;
        let bit_idx = idx % 64;
        self.words[word_idx] ^= 1u64 << bit_idx;
    }

    pub fn count_ones(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    pub fn resize(&mut self, new_len: usize) {
        let num_words = new_len.div_ceil(64);
        self.words.resize(num_words, 0);
        if new_len < self.len && !new_len.is_multiple_of(64) {
            let rem = new_len % 64;
            let mask = (1u64 << rem) - 1;
            if let Some(last) = self.words.last_mut() {
                *last &= mask;
            }
        }
        self.len = new_len;
    }
}

impl PartialEq for RuntimeValue {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (RuntimeValue::Null, RuntimeValue::Null) => true,
            (RuntimeValue::Bool(a), RuntimeValue::Bool(b)) => a == b,
            (RuntimeValue::Int(a), RuntimeValue::Int(b)) => a == b,
            (RuntimeValue::Float(a), RuntimeValue::Float(b)) => a == b,
            (RuntimeValue::Char(a), RuntimeValue::Char(b)) => a == b,
            (RuntimeValue::String(a), RuntimeValue::String(b)) => a == b,
            (RuntimeValue::Array(a), RuntimeValue::Array(b)) => a == b,
            (RuntimeValue::Tuple(a), RuntimeValue::Tuple(b)) => a == b,
            (RuntimeValue::Set(a), RuntimeValue::Set(b)) => a == b,
            (RuntimeValue::Object(a), RuntimeValue::Object(b)) => a == b,
            (RuntimeValue::WeakInstance(a), RuntimeValue::WeakInstance(b)) => a == b,
            (RuntimeValue::Instance(a), RuntimeValue::Instance(b)) => a == b,
            (RuntimeValue::Enum(a), RuntimeValue::Enum(b)) => a.equals(b, |a, b| a == b),
            (RuntimeValue::Function(a), RuntimeValue::Function(b)) => a == b,
            (RuntimeValue::ArcCell(a), RuntimeValue::ArcCell(b)) => std::sync::Arc::ptr_eq(a, b),
            (RuntimeValue::Closure(a), RuntimeValue::Closure(b)) => a == b,
            (RuntimeValue::VecDeque(a), RuntimeValue::VecDeque(b)) => a == b,
            (RuntimeValue::HashSet(a), RuntimeValue::HashSet(b)) => a == b,
            (RuntimeValue::BTreeMap(a), RuntimeValue::BTreeMap(b)) => a == b,
            (RuntimeValue::BitSet(a), RuntimeValue::BitSet(b)) => a == b,
            (RuntimeValue::WideBigInt(a), RuntimeValue::WideBigInt(b)) => a == b,
            (RuntimeValue::BigInt(a), RuntimeValue::WideBigInt(b))
            | (RuntimeValue::WideBigInt(b), RuntimeValue::BigInt(a)) => a.to_string() == *b,
            _ => {
                if let (Some(a), Some(b)) = (self.as_i64(), other.as_i64()) {
                    a == b
                } else {
                    false
                }
            }
        }
    }
}

/// Zero-allocation structural total comparison between two runtime values.
/// Eliminates string conversion fallback and cloning.
pub fn cmp_runtime_value(a: &RuntimeValue, b: &RuntimeValue) -> std::cmp::Ordering {
    match (a, b) {
        (RuntimeValue::Null, RuntimeValue::Null) => std::cmp::Ordering::Equal,
        (RuntimeValue::Bool(x), RuntimeValue::Bool(y)) => x.cmp(y),
        (RuntimeValue::Int(x), RuntimeValue::Int(y)) => x.cmp(y),
        (RuntimeValue::Float(x), RuntimeValue::Float(y)) => x.total_cmp(y),
        (RuntimeValue::Char(x), RuntimeValue::Char(y)) => x.cmp(y),
        (RuntimeValue::String(x), RuntimeValue::String(y)) => x.cmp(y),
        (RuntimeValue::U8(x), RuntimeValue::U8(y)) => x.cmp(y),
        (RuntimeValue::U16(x), RuntimeValue::U16(y)) => x.cmp(y),
        (RuntimeValue::U32(x), RuntimeValue::U32(y)) => x.cmp(y),
        (RuntimeValue::U64(x), RuntimeValue::U64(y)) => x.cmp(y),
        (RuntimeValue::U128(x), RuntimeValue::U128(y)) => x.cmp(y),
        (RuntimeValue::I8(x), RuntimeValue::I8(y)) => x.cmp(y),
        (RuntimeValue::I16(x), RuntimeValue::I16(y)) => x.cmp(y),
        (RuntimeValue::I32(x), RuntimeValue::I32(y)) => x.cmp(y),
        (RuntimeValue::I64(x), RuntimeValue::I64(y)) => x.cmp(y),
        (RuntimeValue::I128(x), RuntimeValue::I128(y)) => x.cmp(y),
        (RuntimeValue::F32(x), RuntimeValue::F32(y)) => x.total_cmp(y),
        (RuntimeValue::F64(x), RuntimeValue::F64(y)) => x.total_cmp(y),
        (RuntimeValue::Ref(x), RuntimeValue::Ref(y)) => cmp_runtime_value(x, y),
        (RuntimeValue::Array(x), RuntimeValue::Array(y))
        | (RuntimeValue::Tuple(x), RuntimeValue::Tuple(y)) => {
            for (xi, yi) in x.iter().zip(y.iter()) {
                let c = cmp_runtime_value(xi, yi);
                if c != std::cmp::Ordering::Equal {
                    return c;
                }
            }
            x.len().cmp(&y.len())
        }
        _ => {
            if let (Some(x), Some(y)) = (a.as_i64(), b.as_i64()) {
                return x.cmp(&y);
            }
            if let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) {
                return x.total_cmp(&y);
            }
            variant_index(a).cmp(&variant_index(b))
        }
    }
}

#[inline(always)]
fn variant_index(v: &RuntimeValue) -> u8 {
    match v {
        RuntimeValue::Null => 0,
        RuntimeValue::Bool(_) => 1,
        RuntimeValue::Int(_) => 2,
        RuntimeValue::Float(_) => 3,
        RuntimeValue::Char(_) => 4,
        RuntimeValue::String(_) => 5,
        RuntimeValue::U8(_) => 6,
        RuntimeValue::U16(_) => 7,
        RuntimeValue::U32(_) => 8,
        RuntimeValue::U64(_) => 9,
        RuntimeValue::U128(_) => 10,
        RuntimeValue::I8(_) => 11,
        RuntimeValue::I16(_) => 12,
        RuntimeValue::I32(_) => 13,
        RuntimeValue::I64(_) => 14,
        RuntimeValue::I128(_) => 15,
        RuntimeValue::BigInt(_) | RuntimeValue::WideBigInt(_) => 35,
        RuntimeValue::F32(_) => 16,
        RuntimeValue::F64(_) => 17,
        RuntimeValue::Array(_) => 18,
        RuntimeValue::Tuple(_) => 19,
        RuntimeValue::Set(_) => 20,
        RuntimeValue::Object(_) => 21,
        RuntimeValue::Function(_) | RuntimeValue::Closure(_) => 22,
        RuntimeValue::VecDeque(_) => 23,
        RuntimeValue::HashSet(_) => 24,
        RuntimeValue::BTreeMap(_) => 25,
        RuntimeValue::BinaryHeap(_) => 26,
        RuntimeValue::PriorityQueue(_) => 27,
        RuntimeValue::BitSet(_) => 28,
        RuntimeValue::RingBuffer { .. } => 29,
        RuntimeValue::Ref(_) => 30,
        RuntimeValue::Instance(_) => 31,
        RuntimeValue::Enum(_) => 32,
        RuntimeValue::ArcCell(_) => 33,
        RuntimeValue::WeakInstance(_) => 34,
    }
}

#[derive(Debug, Clone)]
pub struct OrderedValue(pub RuntimeValue);

impl PartialEq for OrderedValue {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for OrderedValue {}

impl PartialOrd for OrderedValue {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrderedValue {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        cmp_runtime_value(&self.0, &other.0)
    }
}

#[derive(Debug, Clone)]
pub struct PriorityItem {
    pub item: RuntimeValue,
    pub priority: i64,
}

impl PartialEq for PriorityItem {
    fn eq(&self, other: &Self) -> bool {
        self.priority == other.priority
    }
}

impl Eq for PriorityItem {}

impl PartialOrd for PriorityItem {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PriorityItem {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.priority.cmp(&other.priority)
    }
}

/// A floating-point number the way the language prints it on every engine: the
/// shortest text that reads back as the same number, and `3.0` rather than `3`,
/// so that it does not look like an integer.
pub struct ShownFloat<T>(pub T);

impl<T: std::fmt::Display + Copy + Into<f64>> std::fmt::Display for ShownFloat<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)?;
        let value: f64 = self.0.into();
        if value.is_finite() && value.fract() == 0.0 {
            f.write_str(".0")?;
        }
        Ok(())
    }
}

/// The text of [`ShownFloat`].
pub fn float_text<T: std::fmt::Display + Copy + Into<f64>>(value: T) -> String {
    ShownFloat(value).to_string()
}

/// The message of an error, whose fields are given. It is also its text.
fn error_message(fields: &RuntimeValue) -> Option<&str> {
    let RuntimeValue::Object(fields) = fields else {
        return None;
    };
    match fields.get("message") {
        Some(RuntimeValue::String(message)) => Some(message),
        _ => None,
    }
}

impl RuntimeValue {
    /// The text that names this value as the key of an object or a map. A whole
    /// float is the same key as the integer, so `m[3.0]` is `m[3]`.
    pub fn key_text(&self) -> String {
        match self {
            RuntimeValue::Float(n) | RuntimeValue::F64(n) => n.to_string(),
            RuntimeValue::F32(n) => n.to_string(),
            other => other.as_string(),
        }
    }

    /// The text of an element: strings and characters are in quotes.
    fn text_in_container(&self) -> String {
        match self {
            RuntimeValue::String(s) => format!("\"{s}\""),
            RuntimeValue::Char(c) => format!("'{c}'"),
            other => other.as_string(),
        }
    }

    pub fn as_string(&self) -> String {
        match self {
            RuntimeValue::Null => "null".to_string(),
            RuntimeValue::Bool(b) => b.to_string(),
            RuntimeValue::Int(i) => i.to_string(),
            RuntimeValue::Float(f) => float_text(*f),
            RuntimeValue::Char(c) => c.to_string(),
            RuntimeValue::String(s) => s.clone(),
            RuntimeValue::U8(n) => n.to_string(),
            RuntimeValue::U16(n) => n.to_string(),
            RuntimeValue::U32(n) => n.to_string(),
            RuntimeValue::U64(n) => n.to_string(),
            RuntimeValue::U128(n) => n.to_string(),
            RuntimeValue::I8(n) => n.to_string(),
            RuntimeValue::I16(n) => n.to_string(),
            RuntimeValue::I32(n) => n.to_string(),
            RuntimeValue::I64(n) => n.to_string(),
            RuntimeValue::I128(n) => n.to_string(),
            RuntimeValue::BigInt(n) => n.to_string(),
            RuntimeValue::WideBigInt(n) => n.clone(),
            RuntimeValue::F32(n) => float_text(*n),
            RuntimeValue::F64(n) => float_text(*n),
            RuntimeValue::Array(arr) => {
                // Built up with push_str instead of `join`: the generic
                // `join_generic_copy` helper is not always present in the
                // static archive the AOT image links against, and an
                // unresolved reference gets routed to a trap stub.
                let mut out = String::from("[");
                for (i, v) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&v.text_in_container());
                }
                out.push(']');
                out
            }
            RuntimeValue::Tuple(tup) => {
                let mut out = String::from("(");
                for (i, v) in tup.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&v.text_in_container());
                }
                out.push(')');
                out
            }
            RuntimeValue::Set(set) => {
                let mut out = String::from("{");
                for (i, v) in set.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&v.text_in_container());
                }
                out.push('}');
                out
            }
            RuntimeValue::Instance(instance) => {
                let class = instance.class_name();
                let message = native_abi::is_error_class(class).then(|| instance.fields());
                match message.as_ref().and_then(error_message) {
                    Some(message) => message.to_string(),
                    None => format!("<{class} instance>"),
                }
            }
            RuntimeValue::Enum(value) => value.to_string(),
            RuntimeValue::Object(obj) => {
                if let Some(RuntimeValue::String(class_name)) = obj.get(CLASS_TAG_KEY) {
                    let message = native_abi::is_error_class(class_name)
                        .then(|| error_message(self))
                        .flatten();
                    return match message {
                        Some(message) => message.to_string(),
                        None => format!("<{class_name} instance>"),
                    };
                }
                let mut out = String::from("{");
                for (i, (k, v)) in obj
                    .iter()
                    .filter(|(k, _)| k.as_str() != CLASS_TAG_KEY)
                    .enumerate()
                {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&format!("{}: {}", k, v.text_in_container()));
                }
                out.push('}');
                out
            }
            RuntimeValue::Ref(inner) => inner.as_string(),
            RuntimeValue::Function(_) => "<fn>".to_string(),
            RuntimeValue::WeakInstance(_) => "<weak>".into(),
            RuntimeValue::ArcCell(_) => "<arc binding>".into(),
            RuntimeValue::Closure(closure) => format!("{closure:?}"),
            RuntimeValue::VecDeque(d) => {
                let mut out = String::from("VecDeque([");
                for (i, v) in d.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&v.as_string());
                }
                out.push_str("])");
                out
            }
            RuntimeValue::HashSet(s) => {
                let mut out = String::from("HashSet({");
                for (i, v) in s.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(v);
                }
                out.push_str("})");
                out
            }
            RuntimeValue::BTreeMap(m) => {
                let mut out = String::from("BTreeMap({");
                for (i, (k, v)) in m.sorted().into_iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&format!("{}: {}", k, v.as_string()));
                }
                out.push_str("})");
                out
            }
            RuntimeValue::BinaryHeap(_) => "BinaryHeap".to_string(),
            RuntimeValue::PriorityQueue(_) => "PriorityQueue".to_string(),
            RuntimeValue::BitSet(_) => "BitSet".to_string(),
            RuntimeValue::RingBuffer {
                buffer: _,
                count,
                cap,
                ..
            } => format!("RingBuffer(count={}, cap={})", count, cap),
        }
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            RuntimeValue::Null => "null",
            RuntimeValue::Bool(_) => "bool",
            RuntimeValue::Int(n) => {
                if *n >= 0 {
                    if *n <= u8::MAX as i64 {
                        "u8"
                    } else if *n <= u16::MAX as i64 {
                        "u16"
                    } else if *n <= u32::MAX as i64 {
                        "u32"
                    } else {
                        "u64"
                    }
                } else if *n >= i8::MIN as i64 {
                    "i8"
                } else if *n >= i16::MIN as i64 {
                    "i16"
                } else if *n >= i32::MIN as i64 {
                    "i32"
                } else {
                    "i64"
                }
            }
            RuntimeValue::I64(_) => "i64",
            RuntimeValue::I32(_) => "i32",
            RuntimeValue::I16(_) => "i16",
            RuntimeValue::I8(_) => "i8",
            RuntimeValue::I128(_) => "i128",
            RuntimeValue::BigInt(_) | RuntimeValue::WideBigInt(_) => "bigint",
            RuntimeValue::U64(_) => "u64",
            RuntimeValue::U32(_) => "u32",
            RuntimeValue::U16(_) => "u16",
            RuntimeValue::U8(_) => "u8",
            RuntimeValue::U128(_) => "u128",
            RuntimeValue::Float(_) | RuntimeValue::F64(_) => "f64",
            RuntimeValue::F32(_) => "f32",
            RuntimeValue::Char(_) => "char",
            RuntimeValue::String(_) => "string",
            RuntimeValue::Array(_) => "array",
            RuntimeValue::Tuple(_) => "tuple",
            RuntimeValue::Set(_) => "set",
            RuntimeValue::Object(_) | RuntimeValue::Instance(_) | RuntimeValue::Enum(_) => "object",
            RuntimeValue::Ref(inner) => inner.type_name(),
            RuntimeValue::ArcCell(_) => "arc binding",
            RuntimeValue::WeakInstance(_) => "weak",
            RuntimeValue::Function(_) | RuntimeValue::Closure(_) => "function",
            RuntimeValue::VecDeque(_) => "VecDeque",
            RuntimeValue::HashSet(_) => "HashSet",
            RuntimeValue::BTreeMap(_) => "BTreeMap",
            RuntimeValue::BinaryHeap(_) => "BinaryHeap",
            RuntimeValue::PriorityQueue(_) => "PriorityQueue",
            RuntimeValue::BitSet(_) => "BitSet",
            RuntimeValue::RingBuffer { .. } => "RingBuffer",
        }
    }

    pub fn size_of_value(&self) -> usize {
        self.size_of_value_inner()
    }

    fn size_of_value_inner(&self) -> usize {
        match self {
            RuntimeValue::Null => 0,
            RuntimeValue::Bool(_) | RuntimeValue::U8(_) | RuntimeValue::I8(_) => 1,
            RuntimeValue::U16(_) | RuntimeValue::I16(_) => 2,
            RuntimeValue::U32(_)
            | RuntimeValue::I32(_)
            | RuntimeValue::F32(_)
            | RuntimeValue::Char(_) => 4,
            RuntimeValue::Int(n) => {
                if *n >= 0 {
                    if *n <= u8::MAX as i64 {
                        1
                    } else if *n <= u16::MAX as i64 {
                        2
                    } else if *n <= u32::MAX as i64 {
                        4
                    } else {
                        8
                    }
                } else if *n >= i8::MIN as i64 {
                    1
                } else if *n >= i16::MIN as i64 {
                    2
                } else if *n >= i32::MIN as i64 {
                    4
                } else {
                    8
                }
            }
            RuntimeValue::Float(_)
            | RuntimeValue::U64(_)
            | RuntimeValue::I64(_)
            | RuntimeValue::F64(_)
            | RuntimeValue::Function(_)
            | RuntimeValue::ArcCell(_)
            | RuntimeValue::Closure(_) => 8,
            RuntimeValue::U128(_)
            | RuntimeValue::I128(_)
            | RuntimeValue::BigInt(_)
            | RuntimeValue::WideBigInt(_) => 16,
            RuntimeValue::String(s) => s.len(),
            RuntimeValue::Array(arr) => dynamic_array_sizeof(arr),
            RuntimeValue::Tuple(tup) => 24 + tup.iter().map(|v| v.size_of_value()).sum::<usize>(),
            RuntimeValue::Set(set) => 24 + set.iter().map(|v| v.size_of_value()).sum::<usize>(),
            RuntimeValue::Object(obj) => {
                48 + obj
                    .iter()
                    .map(|(k, v)| k.len() + v.size_of_value())
                    .sum::<usize>()
            }
            RuntimeValue::Ref(inner) => 8 + inner.size_of_value(),
            RuntimeValue::Instance(_) | RuntimeValue::WeakInstance(_) => 8,
            RuntimeValue::Enum(value) => value.payload_size(),
            RuntimeValue::VecDeque(d) => 24 + d.iter().map(|v| v.size_of_value()).sum::<usize>(),
            RuntimeValue::HashSet(s) => 32 + s.iter().map(|k| k.len()).sum::<usize>(),
            RuntimeValue::BTreeMap(m) => {
                32 + m
                    .iter()
                    .map(|(k, v)| k.len() + v.size_of_value())
                    .sum::<usize>()
            }
            RuntimeValue::BinaryHeap(h) => 24 + h.len() * 8,
            RuntimeValue::PriorityQueue(pq) => 24 + pq.len() * 16,
            RuntimeValue::BitSet(bs) => 24 + bs.words.len() * 8,
            RuntimeValue::RingBuffer { cap, .. } => 32 + cap * 8,
        }
    }

    pub fn as_usize(&self) -> Option<usize> {
        match self {
            RuntimeValue::Int(i) | RuntimeValue::I64(i) => Some(*i as usize),
            RuntimeValue::I32(i) => Some(*i as usize),
            RuntimeValue::I16(i) => Some(*i as usize),
            RuntimeValue::I8(i) => Some(*i as usize),
            RuntimeValue::U64(u) => Some(*u as usize),
            RuntimeValue::U32(u) => Some(*u as usize),
            RuntimeValue::U16(u) => Some(*u as usize),
            RuntimeValue::U8(u) => Some(*u as usize),
            RuntimeValue::Float(f) | RuntimeValue::F64(f) => Some(*f as usize),
            RuntimeValue::F32(f) => Some(*f as usize),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            RuntimeValue::Int(i) | RuntimeValue::I64(i) => Some(*i),
            RuntimeValue::I32(i) => Some(*i as i64),
            RuntimeValue::I16(i) => Some(*i as i64),
            RuntimeValue::I8(i) => Some(*i as i64),
            RuntimeValue::U64(u) => Some(*u as i64),
            RuntimeValue::U32(u) => Some(*u as i64),
            RuntimeValue::U16(u) => Some(*u as i64),
            RuntimeValue::U8(u) => Some(*u as i64),
            RuntimeValue::I128(n) | RuntimeValue::BigInt(n) => i64::try_from(*n).ok(),
            RuntimeValue::U128(n) => i64::try_from(*n).ok(),
            RuntimeValue::Float(f) | RuntimeValue::F64(f) => Some(*f as i64),
            RuntimeValue::F32(f) => Some(*f as i64),
            RuntimeValue::Bool(b) => Some(if *b { 1 } else { 0 }),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            RuntimeValue::Float(f) | RuntimeValue::F64(f) => Some(*f),
            RuntimeValue::F32(f) => Some(*f as f64),
            RuntimeValue::Int(i) | RuntimeValue::I64(i) => Some(*i as f64),
            RuntimeValue::I32(i) => Some(*i as f64),
            RuntimeValue::I16(i) => Some(*i as f64),
            RuntimeValue::I8(i) => Some(*i as f64),
            RuntimeValue::U64(u) => Some(*u as f64),
            RuntimeValue::U32(u) => Some(*u as f64),
            RuntimeValue::U16(u) => Some(*u as f64),
            RuntimeValue::U8(u) => Some(*u as f64),
            RuntimeValue::I128(n) | RuntimeValue::BigInt(n) => Some(*n as f64),
            RuntimeValue::WideBigInt(n) => n.parse::<f64>().ok(),
            RuntimeValue::U128(n) => Some(*n as f64),
            _ => None,
        }
    }

    /// An address that stays valid: a closure is never freed after this. Use
    /// [`closure::Callable`] for a call that is over soon.
    pub fn as_fn_ptr(&self) -> Option<usize> {
        match self {
            RuntimeValue::Function(ptr) => Some(*ptr),
            RuntimeValue::Closure(closure) => Some(closure.leak()),
            RuntimeValue::Int(ptr) | RuntimeValue::I64(ptr) => {
                if *ptr != 0 {
                    Some(*ptr as usize)
                } else {
                    None
                }
            }
            RuntimeValue::U64(ptr) => {
                if *ptr != 0 {
                    Some(*ptr as usize)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    /// Truth value in a condition: null, zero and empty values are false.
    pub fn is_truthy(&self) -> bool {
        match self {
            RuntimeValue::Null => false,
            RuntimeValue::Bool(b) => *b,
            RuntimeValue::Int(_)
            | RuntimeValue::I64(_)
            | RuntimeValue::I32(_)
            | RuntimeValue::I16(_)
            | RuntimeValue::I8(_)
            | RuntimeValue::U64(_)
            | RuntimeValue::U32(_)
            | RuntimeValue::U16(_)
            | RuntimeValue::U8(_)
            | RuntimeValue::Float(_)
            | RuntimeValue::F64(_)
            // As in JavaScript, NaN is false.
            | RuntimeValue::F32(_) => self.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
            RuntimeValue::BigInt(n) => *n != 0,
            RuntimeValue::WideBigInt(n) => n != "0" && n != "-0",
            RuntimeValue::String(s) => !s.is_empty(),
            RuntimeValue::Array(a) | RuntimeValue::Tuple(a) => !a.is_empty(),
            RuntimeValue::Set(a) => !a.is_empty(),
            _ => true,
        }
    }
}

// ============================================================================
// Handle Storage Management
// ============================================================================

// Audit fix (global-lock contention): the store used to be one global
// `Mutex<Option<BTreeMap>>` hit by every runtime call on every thread. It is
// now split into N_SHARDS independent shards, each behind its own Mutex; a
// handle is routed to shard `handle % N_SHARDS`. The handle counter stays a
// single atomic (it is never a lock), and consecutive handles cycle through
// all shards, so handle values — and therefore id/LIFO semantics — are
// identical to the old single-store scheme; only lock contention changed.

const N_SHARDS: usize = 16;

pub const HANDLE_TAG: u64 = 0x4000_0000_0000_0000;
/// Top-two-bit tag mask distinguishing runtime handles (`01`) from normal
/// user-space pointers (`00`) and negative `i64` / kernel words (`11`).
/// The top four bits of every handle that has something to release. The other
/// tagged words are values themselves.
pub const OWNER_TAG: u64 = HANDLE_TAG | 0x1000_0000_0000_0000;
pub const HANDLE_TAG_MASK: u64 = 0xC000_0000_0000_0000;

/// Returns `true` iff `raw` carries the dedicated runtime handle tag and a
/// non-zero handle payload id.
#[inline]
pub const fn is_handle_tagged(raw: u64) -> bool {
    match raw >> 60 {
        0b0100 => raw & !HANDLE_TAG_MASK != 0,
        0b0101 | 0b0110 => true,
        0b0111 => immediate::is_immediate(raw),
        _ => false,
    }
}

/// Returns `true` iff `raw` is a handle that `adesh_runtime` resolves: an entry
/// of its own table, or an [`immediate`]. The in-process JIT tables use the
/// other two handle domains.
#[inline]
pub const fn is_adesh_runtime_handle(raw: u64) -> bool {
    raw >> 60 == 0b0101 || immediate::is_immediate(raw)
}

/// Hidden object key naming an instance's class. It travels with the value
/// (into arrays, fields, copies) and is skipped by printing and key iteration.
pub const CLASS_TAG_KEY: &str = "__class__";

/// Field with the name of the type of a struct.
pub(crate) const STRUCT_TAG_KEY: &str = "__struct";
/// A stored value and who keeps it alive.
struct Entry {
    value: RuntimeValue,
    /// Variables, closures and class fields that hold the handle. A new handle
    /// belongs to whoever made it.
    owners: u32,
    /// What only class instances and objects that hold them need.
    object: Option<Box<object_lifetime::ObjectRecord>>,
    /// How many requests for typed storage are missing until the array is
    /// converted; 0 if none was made since it was converted back.
    requests: u32,
    /// The elements or characters, if they are not in `value`. `value` is then
    /// an empty array.
    typed: Option<typed_array::TypedArray>,
}

impl Entry {
    /// Put the elements of a typed array back into `value`.
    fn settle(&mut self) {
        if let Some(mut typed) = self.typed.take() {
            self.value = if typed.is_text() {
                RuntimeValue::String(typed.take_text())
            } else {
                RuntimeValue::Array(typed.take_values().into())
            };
            self.requests = 0;
        }
    }

    /// The typed storage of an array, converted now if that pays off.
    fn typed(&mut self, handle: u64, code: u64) -> Option<&mut typed_array::TypedArray> {
        if self.typed.is_none() {
            let missing = match &self.value {
                RuntimeValue::Array(items) => match self.requests {
                    0 => typed_array::price(items, code),
                    missing => missing,
                },
                RuntimeValue::String(text) if code == typed_array::TEXT => match self.requests {
                    0 | typed_array::AT_ONCE => typed_array::text_price(text),
                    missing => missing,
                },
                _ => return None,
            };
            if missing > 1 && missing != typed_array::AT_ONCE {
                self.requests = missing - 1;
                return None;
            }
            self.requests = 0;
            let mut typed = match &self.value {
                RuntimeValue::Array(items) => {
                    typed_array::TypedArray::from_values(handle, items, code)?
                }
                RuntimeValue::String(text) => typed_array::TypedArray::from_text(handle, text)?,
                _ => return None,
            };
            typed.share(self.owners > 1);
            self.typed = Some(typed);
            // Other holders of the same values keep them.
            self.value = RuntimeValue::Array(Vec::new().into());
        }
        self.typed.as_mut().filter(|typed| typed.holds(code))
    }
}

/// Facts about the text of `handle`. All are about a prefix of it, so they stay
/// true when something is appended.
#[derive(Clone, Copy)]
struct TextFacts {
    handle: u64,
    /// This many leading bytes are ASCII. There the position of a character is
    /// the position of its byte.
    ascii: usize,
    /// The first `measured.0` bytes are `measured.1` characters.
    measured: (usize, usize),
    /// The character number `cursor.1` starts at the byte `cursor.0`.
    cursor: (usize, usize),
}

impl TextFacts {
    const NONE: Self = Self {
        handle: 0,
        ascii: 0,
        measured: (0, 0),
        cursor: (0, 0),
    };
}

/// One shard of the handle store.
pub(crate) struct HandleTable {
    values: handle_map::HandleMap<Entry>,
    /// What is known about the string that was indexed or measured last.
    text: TextFacts,
}

impl HandleTable {
    const fn new() -> Self {
        Self {
            values: handle_map::HandleMap::new(),
            text: TextFacts::NONE,
        }
    }

    pub(crate) fn get(&mut self, handle: &u64) -> Option<&RuntimeValue> {
        self.values.get_mut(handle).map(|entry| {
            entry.settle();
            &entry.value
        })
    }

    pub(crate) fn get_mut(&mut self, handle: &u64) -> Option<&mut RuntimeValue> {
        if self.text.handle == *handle {
            self.text = TextFacts::NONE;
        }
        self.values.get_mut(handle).map(|entry| {
            entry.settle();
            &mut entry.value
        })
    }

    /// Take over an instance that is still in a slot.
    fn adopt_instance(&mut self, handle: u64) {
        if let Some(moved) = instance_slots::move_out(handle) {
            let (value, owners, object) = match moved {
                instance_slots::Moved::Object(moved) => (
                    RuntimeValue::Object(moved.fields.into()),
                    moved.owners,
                    moved.record.map(Box::new),
                ),
                instance_slots::Moved::Variant { value, owners } => {
                    (RuntimeValue::Enum(value.into()), owners, None)
                }
            };
            let entry = Entry {
                value,
                owners,
                object,
                requests: 0,
                typed: None,
            };
            self.values.insert(handle, entry);
        }
    }

    /// The value to change, and what is known about it as an object.
    fn get_with_record(
        &mut self,
        handle: u64,
    ) -> Option<(
        &mut RuntimeValue,
        Option<&mut object_lifetime::ObjectRecord>,
    )> {
        if self.text.handle == handle {
            self.text = TextFacts::NONE;
        }
        let entry = self.values.get_mut(&handle)?;
        entry.settle();
        Some((&mut entry.value, entry.object.as_deref_mut()))
    }

    /// Handles are never reused, so a new entry cannot match `text`.
    fn insert(&mut self, handle: u64, value: RuntimeValue) {
        let entry = Entry {
            value,
            owners: 1,
            object: None,
            requests: typed_array::AT_ONCE,
            typed: None,
        };
        self.values.insert(handle, entry);
    }

    fn remove(&mut self, handle: &u64) -> Option<RuntimeValue> {
        self.take(handle).map(|entry| entry.value)
    }

    fn take(&mut self, handle: &u64) -> Option<Entry> {
        let mut entry = self.values.remove(handle)?;
        entry.settle();
        Some(entry)
    }

    /// The string `handle` and what is known about it. Asked for before every
    /// indexed read, so it must not convert an array.
    fn text(&mut self, handle: u64) -> Option<(&str, &mut TextFacts)> {
        let RuntimeValue::String(text) = &self.values.get(&handle)?.value else {
            return None;
        };
        if self.text.handle != handle {
            self.text = TextFacts {
                handle,
                ..TextFacts::NONE
            };
        }
        Some((text, &mut self.text))
    }

    /// The character at `index` of a string, or `None` if `handle` is not a
    /// string or shorter. Reading a string from its start to its end looks at
    /// every byte once.
    fn char_at(&mut self, handle: u64, index: usize) -> Option<char> {
        if let Some(typed) = &self.values.get(&handle)?.typed {
            return typed.text_byte(index).map(char::from);
        }
        let (text, facts) = self.text(handle)?;
        let bytes = text.as_bytes();
        if index < facts.ascii {
            return Some(char::from(bytes[index]));
        }
        // The prefix ends at the end of the text or before the first other byte,
        // unless the rest was not looked at yet.
        if bytes.get(facts.ascii).is_some_and(u8::is_ascii) {
            // Check ahead, so that a forward scan does not come back each time.
            let end = bytes.len().min(index.saturating_add(256));
            let ahead = &bytes[facts.ascii..end];
            let found = ahead.iter().position(|byte| !byte.is_ascii());
            facts.ascii += found.unwrap_or(ahead.len());
            if index < facts.ascii {
                return Some(char::from(bytes[index]));
            }
        }
        let mut from = facts.cursor;
        if index < from.1 || from.0 < facts.ascii {
            from = (facts.ascii, facts.ascii);
        }
        let (offset, found) = text.get(from.0..)?.char_indices().nth(index - from.1)?;
        facts.cursor = (from.0 + offset, index);
        Some(found)
    }

    /// The number of characters of a string. Only what was appended since the
    /// last time is counted.
    fn text_length(&mut self, handle: u64) -> Option<usize> {
        if let Some(typed) = &self.values.get(&handle)?.typed {
            return typed.is_text().then(|| typed.len());
        }
        let (text, facts) = self.text(handle)?;
        let (bytes, chars) = facts.measured;
        if bytes != text.len() {
            facts.measured = (text.len(), chars + text.get(bytes..)?.chars().count());
        }
        Some(facts.measured.1)
    }
}

static HANDLE_SHARDS: [RuntimeMutex<HandleTable>; N_SHARDS] =
    [const { RuntimeMutex::new(HandleTable::new()) }; N_SHARDS];
static HANDLE_COUNTER: AtomicU64 = AtomicU64::new(0x1000_0000_0000_0000);

fn shard_index(handle: u64) -> usize {
    ((handle ^ HANDLE_TAG) % N_SHARDS as u64) as usize
}

/// Lock the shard owning `handle`. Never lock two shards at once, and never
/// call back into the runtime while holding one: the lock is not reentrant.
pub(crate) fn lock_shard(handle: u64) -> RuntimeMutexGuard<'static, HandleTable> {
    let mut shard = HANDLE_SHARDS[shard_index(handle)].lock();
    if instance_slots::may_be_in_slot(handle) {
        shard.adopt_instance(handle);
    }
    shard
}

/// A word for `value`: the value itself if it is small, else a table handle
/// that the caller owns.
#[inline]
pub fn aot_store_value(value: RuntimeValue) -> u64 {
    if let Some(word) = immediate::encode(&value) {
        return word;
    }
    if let RuntimeValue::Instance(instance) = value {
        return instance.into_handle();
    }
    let handle = new_handle();
    lock_shard(handle).insert(handle, value);
    handle
}

/// A handle that nothing had before.
fn new_handle() -> u64 {
    let id = HANDLE_COUNTER.fetch_add(1, Ordering::Relaxed);
    // 2^60 handles would take centuries, but a counter that ran into the
    // immediates would turn references into numbers.
    OWNER_TAG | (id & 0x0FFF_FFFF_FFFF_FFFF)
}

/// Store an array that has typed storage from the start. The caller made sure
/// that only one thread runs.
pub(crate) fn store_typed(make: impl FnOnce(u64) -> typed_array::TypedArray) -> u64 {
    let handle = new_handle();
    let entry = Entry {
        value: RuntimeValue::Array(Vec::new().into()),
        owners: 1,
        object: None,
        requests: 0,
        typed: Some(make(handle)),
    };
    lock_shard(handle).values.insert(handle, entry);
    handle
}

/// Look at the value of a handle without copying it.
///
/// `f` runs with the shard locked. It must not store, release or look up a
/// handle, and it must not call compiled code: take out what is needed and
/// continue after this returns.
#[inline]
pub fn with_value<R>(handle: u64, f: impl FnOnce(&RuntimeValue) -> R) -> Option<R> {
    if !is_handle_tagged(handle) {
        return None;
    }
    if let Some(value) = immediate::decode(handle) {
        return Some(f(&value));
    }
    lock_shard(handle).get(&handle).map(f)
}

/// Look at the value of a table handle without changing how it is stored. A
/// typed array is seen as an empty array. Instances in slots are not seen.
pub(crate) fn peek_value<R>(handle: u64, f: impl FnOnce(&RuntimeValue) -> R) -> Option<R> {
    if !is_handle_tagged(handle) {
        return None;
    }
    if let Some(value) = immediate::decode(handle) {
        return Some(f(&value));
    }
    let shard = HANDLE_SHARDS[shard_index(handle)].lock();
    shard.values.get(&handle).map(|entry| f(&entry.value))
}

/// The integer that a table handle stands for. Instances and typed arrays are
/// none and stay where they are.
pub(crate) fn table_integer(handle: u64) -> Option<i64> {
    if instance_slots::may_be_in_slot(handle) {
        return None;
    }
    let shard = lock_shard(handle);
    immediate::integer_of(&shard.values.get(&handle)?.value)
}

/// Change the value of a table handle in place. The rules of [`with_value`]
/// apply. Values that `f` replaces should be returned from it, so that they are
/// dropped after the lock is released.
#[inline]
pub fn with_value_mut<R>(handle: u64, f: impl FnOnce(&mut RuntimeValue) -> R) -> Option<R> {
    if !is_handle_tagged(handle) || immediate::is_immediate(handle) {
        return None;
    }
    lock_shard(handle).get_mut(&handle).map(f)
}

/// Run `f` on the typed storage of an array with elements of the kind `code`.
/// The rules of [`with_value`] apply.
pub(crate) fn with_typed_array<R>(
    handle: u64,
    code: u64,
    f: impl FnOnce(&mut typed_array::TypedArray) -> R,
) -> Option<R> {
    if !is_handle_tagged(handle) || immediate::is_immediate(handle) {
        return None;
    }
    let mut shard = lock_shard(handle);
    // Read under the lock: `retire_typed_arrays` takes it after the change.
    if !typed_array::is_single_threaded() {
        return None;
    }
    let entry = shard.values.get_mut(&handle)?;
    entry.typed(handle, code).map(f)
}

/// Run `f` on the typed storage an array has now.
pub(crate) fn if_typed<R>(
    handle: u64,
    f: impl FnOnce(&mut typed_array::TypedArray) -> R,
) -> Option<R> {
    if !is_handle_tagged(handle) || immediate::is_immediate(handle) {
        return None;
    }
    let mut shard = lock_shard(handle);
    shard.values.get_mut(&handle)?.typed.as_mut().map(f)
}

/// Convert every typed array back.
pub(crate) fn retire_typed_arrays() {
    for shard in &HANDLE_SHARDS {
        for entry in shard.lock().values.values_mut() {
            entry.settle();
        }
    }
}

/// Update an existing live handle's stored value. Never resurrects freed or
/// forged handles.
pub fn aot_update_value(handle: u64, value: RuntimeValue) {
    let _ = aot_try_update_value(handle, value);
}

/// Update an existing live handle's stored value, returning `true` iff the
/// handle was present and updated.
pub fn aot_try_update_value(handle: u64, value: RuntimeValue) -> bool {
    with_value_mut(handle, |slot| core::mem::replace(slot, value)).is_some()
}

/// A copy of the value of a handle. Containers copy in O(1), strings do not:
/// prefer [`with_value`] where the value is only looked at.
pub fn aot_get_value(handle: u64) -> Option<RuntimeValue> {
    if handle == 0 {
        return Some(RuntimeValue::Null);
    }
    with_value(handle, RuntimeValue::clone)
}

pub fn aot_value_exists(handle: u64) -> bool {
    instance_slots::exists(handle) || with_value(handle, |_| ()).is_some()
}

/// Run `f` on the text of the value of `handle`. Only a string is read where it
/// is: the text of an error is in an entry of its own, so the table cannot stay
/// locked while other values are written.
pub(crate) fn with_text<R>(handle: u64, f: impl FnOnce(&str) -> R) -> Option<R> {
    let mut f = Some(f);
    let done = with_value(handle, |value| match value {
        RuntimeValue::String(text) => f.take().map(|f| f(text)).ok_or(RuntimeValue::Null),
        other => Err(other.clone()),
    })?;
    done.map_or_else(|value| f.map(|f| f(&value.as_string())), Some)
}

/// The text of a stored runtime value.
pub fn aot_value_as_string(handle: u64) -> Option<String> {
    with_text(handle, str::to_string)
}

/// Add an owner to a live handle. Each owner releases it once. False if the
/// word is not a handle of this table.
pub(crate) fn retain_value(handle: u64) -> bool {
    if !is_handle_tagged(handle) || immediate::is_immediate(handle) {
        return false;
    }
    if instance_slots::retain(handle) {
        return true;
    }
    match lock_shard(handle).values.get_mut(&handle) {
        Some(entry) => {
            // A count that reached the limit stays there, and the value is
            // never released: a leak instead of a dangling handle.
            entry.owners = entry.owners.saturating_add(1);
            if let Some(typed) = &mut entry.typed {
                typed.share(true);
            }
            true
        }
        None => false,
    }
}

/// Give up one ownership of a handle, and destroy the value with the last.
pub(crate) fn release_value(handle: u64) {
    if !is_handle_tagged(handle) || immediate::is_immediate(handle) {
        return;
    }
    if instance_slots::release(handle) {
        return;
    }
    let mut shard = lock_shard(handle);
    if let Some(entry) = shard.values.get_mut(&handle) {
        if entry.owners > 1 {
            if entry.owners != u32::MAX {
                entry.owners -= 1;
            }
            if let (1, Some(typed)) = (entry.owners, &mut entry.typed) {
                typed.share(false);
            }
            return;
        }
        if entry.typed.is_some() {
            // Numbers need no destructor: do not turn them into values first.
            let dead = shard.values.remove(&handle);
            drop(shard);
            drop(dead);
            return;
        }
    }
    drop(shard);
    if let Some(value) = aot_remove_value(handle) {
        drop_last_first(value);
    }
}

/// Drop a value. A program with destructors can tell in which order: what is
/// last in a container goes first, like the variables of a scope.
pub(crate) fn drop_last_first(value: RuntimeValue) {
    if !object_lifetime::program_has_destructors() {
        return;
    }
    // The next one to go is the last one, so a deep value needs no stack.
    let mut rest = vec![value];
    while let Some(value) = rest.pop() {
        match value {
            RuntimeValue::Array(items) | RuntimeValue::Tuple(items) | RuntimeValue::Set(items) => {
                rest.extend(items.into_last().into_iter().flatten());
            }
            RuntimeValue::Object(fields) => {
                rest.extend(
                    fields
                        .into_last()
                        .into_iter()
                        .flatten()
                        .map(|field| field.1),
                );
            }
            other => drop(other),
        }
    }
}

/// Move a value out of the table if its only owner gives it up.
///
/// The value lives on where it is moved to, so no destructor runs. The same
/// goes for the class instances in its fields: the value holds them.
pub(crate) fn take_if_last_owner(handle: u64) -> Option<RuntimeValue> {
    if !is_handle_tagged(handle) || immediate::is_immediate(handle) {
        return None;
    }
    if instance_slots::contains(handle) {
        return None;
    }
    let entry = {
        let mut shard = lock_shard(handle);
        let entry = shard.values.get(&handle)?;
        // An instance stays in the table: others refer to it by its handle.
        if entry.owners > 1 || entry.object.is_some() {
            return None;
        }
        shard.take(&handle)?
    };
    Some(entry.value)
}

/// Append to a string that has one owner. Returns false if nothing was done.
pub(crate) fn append_if_only_owner(handle: u64, addition: &str) -> bool {
    if !is_handle_tagged(handle) || immediate::is_immediate(handle) {
        return false;
    }
    let mut shard = lock_shard(handle);
    let shard = &mut *shard;
    let Some(entry) = shard.values.get_mut(&handle) else {
        return false;
    };
    if let Some(typed) = &mut entry.typed {
        if entry.owners != 1 || !typed.is_text() {
            return false;
        }
        if typed.push_text(addition) {
            return true;
        }
        entry.settle();
    }
    match entry {
        // Appending leaves true what is known about the text so far.
        Entry {
            value: RuntimeValue::String(text),
            owners: 1,
            ..
        } => {
            text.push_str(addition);
            true
        }
        _ => false,
    }
}

/// Run `f` on what the table keeps about an object besides its value.
/// The rules of [`with_value`] apply.
pub(crate) fn with_object_record<R>(
    handle: u64,
    f: impl FnOnce(&mut Option<Box<object_lifetime::ObjectRecord>>) -> R,
) -> Option<R> {
    if !is_handle_tagged(handle) || immediate::is_immediate(handle) {
        return None;
    }
    let mut shard = lock_shard(handle);
    shard
        .values
        .get_mut(&handle)
        .map(|entry| f(&mut entry.object))
}

/// Make the object `handle` an instance of the class `name`. False if it is no
/// object.
pub(crate) fn tag_instance(
    handle: u64,
    name: &str,
    record: Box<object_lifetime::ObjectRecord>,
) -> bool {
    if !is_handle_tagged(handle) || immediate::is_immediate(handle) {
        return false;
    }
    let tag = RuntimeValue::String(name.to_string());
    let mut shard = lock_shard(handle);
    let Some(entry) = shard.values.get_mut(&handle) else {
        return false;
    };
    let RuntimeValue::Object(fields) = &mut entry.value else {
        return false;
    };
    let previous = (
        fields.insert(CLASS_TAG_KEY, tag),
        entry.object.replace(record),
    );
    drop(shard);
    // Dropped after the lock.
    drop(previous);
    true
}

/// Add an owner to an object if `f` finds what it needs in its record.
pub(crate) fn share_instance<R>(
    handle: u64,
    f: impl FnOnce(&object_lifetime::ObjectRecord) -> Option<R>,
) -> Option<R> {
    if !is_handle_tagged(handle) || immediate::is_immediate(handle) {
        return None;
    }
    let mut shard = lock_shard(handle);
    let entry = shard.values.get_mut(&handle)?;
    let found = f(entry.object.as_deref()?)?;
    entry.owners = entry.owners.saturating_add(1);
    Some(found)
}

/// Remove a handle no matter how many owners it has.
pub fn aot_remove_value(handle: u64) -> Option<RuntimeValue> {
    if !is_handle_tagged(handle) || immediate::is_immediate(handle) {
        return None;
    }
    // Anything but an object leaves the table under this one lock.
    let fields = {
        let mut shard = lock_shard(handle);
        if !object_lifetime::program_has_destructors()
            && let Some(entry) = shard.values.get_mut(&handle)
            && let Some(names) = entry
                .object
                .as_deref_mut()
                .and_then(object_lifetime::ObjectRecord::begin_teardown)
        {
            // Nothing can ask for the instance while it goes away, so it can
            // leave the table first.
            let dead = shard.values.remove(&handle);
            drop(shard);
            let mut residual = dead.map_or(RuntimeValue::Null, |entry| entry.value);
            if let RuntimeValue::Object(fields) = &mut residual {
                for name in names.iter().rev() {
                    drop(fields.remove(name));
                }
            }
            sys_io::release_object_resource_owner(handle);
            return Some(residual);
        }
        match shard.get(&handle)? {
            RuntimeValue::Object(fields) => fields.clone(),
            _ => {
                let removed = shard.remove(&handle);
                drop(shard);
                return removed;
            }
        }
    };
    // Language destructors read fields through the live handle, so class
    // teardown runs before the handle is removed from the table.
    if object_lifetime::is_class_object(handle) || fields.contains_key(CLASS_TAG_KEY) {
        let residual = object_lifetime::destroy_class_object(handle, RuntimeValue::Object(fields));
        let dead = lock_shard(handle).remove(&handle);
        drop(dead);
        sys_io::release_object_resource_owner(handle);
        return Some(residual);
    }
    drop(fields);
    // The shard is unlocked before resource owners run: they may call
    // processRelease/sys_close, which touch other runtime tables.
    let removed = lock_shard(handle).remove(&handle);
    if removed.is_some() {
        sys_io::release_object_resource_owner(handle);
    }
    removed
}

/// Resolve a runtime string handle. Raw C strings must go through APIs that
/// explicitly accept `*const c_char`; guessing that an arbitrary integer is a
/// pointer can dereference invalid addresses.
pub fn get_string_val(handle: u64) -> Option<String> {
    with_value(handle, |value| match value {
        RuntimeValue::String(value) => Some(value.clone()),
        _ => None,
    })
    .flatten()
}

fn path_text_from_value(value: &RuntimeValue) -> Option<String> {
    match value {
        RuntimeValue::String(text) => Some(text.clone()),
        RuntimeValue::Ref(inner) => path_text_from_value(inner),
        RuntimeValue::Instance(instance) => path_text_from_value(&instance.fields()),
        RuntimeValue::Object(fields) => {
            for key in ["_raw", "_path"] {
                if let Some(RuntimeValue::String(text)) = fields.get(key) {
                    return Some(text.clone());
                }
            }
            None
        }
        _ => None,
    }
}

/// A filesystem path from a string or from a `Path` object (`_raw` / `_path`).
/// The interpreter `fs` helpers already accept both.
pub fn fs_path_arg(handle: u64) -> Option<String> {
    path_text_from_value(&unpack_aot_arg(handle)).or_else(|| get_string_val(handle))
}

/// Addresses below this are treated as plain integer ABI words, never as C
/// strings. Real AOT `.rodata` / heap `CString` pointers sit well above 1 MiB
/// on desktop OS loaders; values such as `0x20000` must not be dereferenced
/// (Windows AV `0xc0000005`).
const MIN_PLAUSIBLE_CSTR_ADDR: u64 = 0x10_0000; // 1 MiB

/// Cap on how far we will scan for a NUL when probing a candidate C string.
const MAX_CSTR_PROBE_BYTES: usize = 64 * 1024;

/// Check whether `[ptr, ptr + len)` lies in mapped readable pages of this process.
/// Rejects null, low non-pointer integers, and handle-tagged words.
pub fn is_readable_ptr_range(ptr: *const u8, len: usize) -> bool {
    if ptr.is_null() || len == 0 {
        return false;
    }
    let addr = ptr as usize;
    if (addr as u64) < 0x1000 || is_handle_tagged(addr as u64) {
        return false;
    }
    let Some(end_addr) = addr.checked_add(len) else {
        return false;
    };

    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_GUARD, PAGE_NOACCESS,
            VirtualQuery,
        };
        let mut cur = addr;
        while cur < end_addr {
            let mut mbi = core::mem::MaybeUninit::<MEMORY_BASIC_INFORMATION>::uninit();
            let got = unsafe {
                VirtualQuery(
                    cur as *const core::ffi::c_void,
                    mbi.as_mut_ptr(),
                    core::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            if got == 0 {
                return false;
            }
            let mbi = unsafe { mbi.assume_init() };
            if mbi.State != MEM_COMMIT {
                return false;
            }
            let prot = mbi.Protect;
            if prot & PAGE_GUARD != 0 || prot & PAGE_NOACCESS != 0 || prot == PAGE_EXECUTE {
                return false;
            }
            let readable =
                prot & (0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800) != 0;
            if !readable {
                return false;
            }
            let region_end = (mbi.BaseAddress as usize).saturating_add(mbi.RegionSize);
            if region_end <= cur {
                return false;
            }
            cur = region_end;
        }
        true
    }

    #[cfg(unix)]
    {
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page_size = if page_size > 0 {
            page_size as usize
        } else {
            4096
        };
        let mut page = addr & !(page_size - 1);
        while page < end_addr {
            let rc = unsafe { libc::msync(page as *mut libc::c_void, page_size, libc::MS_ASYNC) };
            if rc != 0 {
                return false;
            }
            let Some(next) = page.checked_add(page_size) else {
                break;
            };
            page = next;
        }
        true
    }

    #[cfg(not(any(windows, unix)))]
    {
        let _ = end_addr;
        false
    }
}

/// Return how many bytes starting at `ptr` are safe to read as a potential
/// C string prefix, or `None` if the address should not be dereferenced.
///
/// # Safety / heuristic
/// Raw ABI words share one `u64` channel for integers and C string pointers.
/// This helper NEVER treats a word as a CStr unless:
/// 1. `aot_get_value` already missed (caller responsibility),
/// 2. the address is `>= MIN_PLAUSIBLE_CSTR_ADDR` and not handle-tagged,
/// 3. the pointed-to page(s) are readable (platform probe; see below),
/// 4. a NUL terminator exists within the readable / capped prefix, and
/// 5. the bytes are UTF-8 without unexpected control characters.
///
/// Success-path handles resolve via `aot_get_value` and never enter this probe.
/// Real generated-code string pointers (`.rodata`, `CString::into_raw`) pass
/// the checks; small integer words such as `0x20000` do not, so they stay
/// `Int` with no access violation.
fn readable_cstr_prefix_len(ptr: *const u8) -> Option<usize> {
    let addr = ptr as usize as u64;
    if ptr.is_null() || addr < MIN_PLAUSIBLE_CSTR_ADDR || is_handle_tagged(addr) {
        return None;
    }

    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Memory::{
            MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE, PAGE_GUARD, PAGE_NOACCESS,
            VirtualQuery,
        };

        let mut mbi = core::mem::MaybeUninit::<MEMORY_BASIC_INFORMATION>::uninit();
        let got = unsafe {
            VirtualQuery(
                ptr as *const core::ffi::c_void,
                mbi.as_mut_ptr(),
                core::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0 {
            return None;
        }
        let mbi = unsafe { mbi.assume_init() };
        if mbi.State != MEM_COMMIT {
            return None;
        }
        let prot = mbi.Protect;
        if prot & PAGE_GUARD != 0 || prot & PAGE_NOACCESS != 0 || prot == PAGE_EXECUTE {
            return None;
        }
        // Readable if any read bit is set (PAGE_READONLY, PAGE_READWRITE, …).
        let readable =
            prot & (0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800) != 0;
        if !readable {
            return None;
        }
        let offset = (ptr as usize).saturating_sub(mbi.BaseAddress as usize);
        let avail = mbi.RegionSize.saturating_sub(offset);
        Some(avail.min(MAX_CSTR_PROBE_BYTES))
    }

    #[cfg(unix)]
    {
        // Probe contiguous readable pages starting at `ptr` via `msync(..., MS_ASYNC)`
        // without faulting. Stops at the first NUL terminator, an unmapped page, or
        // `MAX_CSTR_PROBE_BYTES`. Probing across page boundaries ensures C strings
        // in `.rodata` or heap allocations that straddle a 4 KiB boundary (or span
        // multiple pages) are never truncated before their NUL terminator.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page_size = if page_size > 0 {
            page_size as usize
        } else {
            4096
        };
        let addr_usize = ptr as usize;
        let mut total_avail = 0usize;
        let mut cur_page = addr_usize & !(page_size - 1);
        let first_offset = addr_usize - cur_page;

        while total_avail < MAX_CSTR_PROBE_BYTES {
            let rc =
                unsafe { libc::msync(cur_page as *mut libc::c_void, page_size, libc::MS_ASYNC) };
            if rc != 0 {
                break;
            }
            let chunk_start = if total_avail == 0 {
                addr_usize
            } else {
                cur_page
            };
            let chunk_len = if total_avail == 0 {
                page_size - first_offset
            } else {
                page_size
            }
            .min(MAX_CSTR_PROBE_BYTES - total_avail);

            // SAFETY: `msync` confirmed `cur_page..cur_page+page_size` is mapped.
            let slice = unsafe { std::slice::from_raw_parts(chunk_start as *const u8, chunk_len) };
            if let Some(nul_pos) = slice.iter().position(|&b| b == 0) {
                return Some(total_avail + nul_pos + 1);
            }
            total_avail += chunk_len;
            cur_page = match cur_page.checked_add(page_size) {
                Some(next) => next,
                None => break,
            };
        }

        if total_avail == 0 {
            None
        } else {
            Some(total_avail)
        }
    }

    #[cfg(not(any(windows, unix)))]
    {
        let _ = ptr;
        None
    }
}

/// Try to interpret `raw` as a NUL-terminated UTF-8 C string pointer.
/// Returns `None` without dereferencing when provenance is not plausible.
///
/// See [`readable_cstr_prefix_len`] for the full `# Safety` / heuristic contract.
pub fn try_cstr_abi_string(raw: u64) -> Option<String> {
    with_checked_string(raw, str::to_owned)
}

/// Set by programs that never pass the address of a text where a value without
/// static type is expected.
static WORDS_ARE_VALUES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// From now on a word without static type is a handle or a number. Without
/// this, a number that is also a readable address may be taken for text.
#[unsafe(no_mangle)]
pub extern "C" fn aot_words_are_values() {
    WORDS_ARE_VALUES.store(true, Ordering::Relaxed);
}

pub(crate) fn words_are_values() -> bool {
    WORDS_ARE_VALUES.load(Ordering::Relaxed)
}

/// [`try_cstr_abi_string`] for a word of which the program did not say that it
/// is text.
pub(crate) fn guess_string(raw: u64) -> Option<String> {
    if words_are_values() {
        return None;
    }
    try_cstr_abi_string(raw)
}

/// The text of a parameter that is always a text: a handle, or the address of
/// a literal.
pub(crate) fn text_argument(raw: u64) -> Option<String> {
    if is_handle_tagged(raw) {
        return match unpack_aot_arg(raw) {
            RuntimeValue::String(text) => Some(text),
            _ => None,
        };
    }
    try_cstr_abi_string(raw)
}

/// The value that a program throws. The messages of checks are literals, and
/// anything else is a handle.
pub(crate) fn thrown_value(raw: u64) -> RuntimeValue {
    let message = (!is_handle_tagged(raw))
        .then(|| try_cstr_abi_string(raw))
        .flatten();
    message.map_or_else(|| unpack_aot_arg(raw), RuntimeValue::String)
}

/// Apply the same ABI checks as string conversion without allocating a copy.
pub fn try_cstr_abi_len(raw: u64) -> Option<usize> {
    with_checked_string(raw, str::len)
}

fn with_checked_string<T>(raw: u64, project: impl FnOnce(&str) -> T) -> Option<T> {
    let len = readable_cstr_prefix_len(raw as *const u8)?;
    if len == 0 {
        return None;
    }
    // SAFETY: `readable_cstr_prefix_len` confirmed `len` bytes are in a
    // committed readable mapping (Windows) or within the conservative cap.
    let bytes = unsafe { std::slice::from_raw_parts(raw as *const u8, len) };
    let nul_at = bytes.iter().position(|&b| b == 0)?;
    let s = std::str::from_utf8(&bytes[..nul_at]).ok()?;
    if s.chars()
        .all(|c| !c.is_control() || c == '\n' || c == '\r' || c == '\t')
    {
        Some(project(s))
    } else {
        None
    }
}

/// Resolve a raw ABI word to a `RuntimeValue`.
///
/// Prefer this over `unpack_aot_arg(h)`:
/// that pattern double-looks-up on misses because this helper already calls
/// `aot_get_value` first. Success-path semantics are identical either way.
///
/// After the handle lookup misses, raw integer words are **never** dereferenced
/// as C strings unless [`try_cstr_abi_string`] accepts them (see its `# Safety`
/// heuristic). Otherwise the word is returned as `Int`.
#[inline]
pub fn unpack_aot_arg(raw: u64) -> RuntimeValue {
    /// Nothing is mapped at the lowest addresses, and programs of the targets
    /// with 64 bits have none that needs more than 57.
    fn is_no_address(word: u64) -> bool {
        word < 0x1000 || word >> 57 != 0
    }

    if is_handle_tagged(raw) {
        // Most words are handles, and no closure or `shared` handle is one.
        if let Some(value) = with_value(raw, RuntimeValue::clone) {
            return value;
        }
        if !is_adesh_runtime_handle(raw) {
            let ext = EXTERNAL_VALUE_RESOLVER.load(Ordering::Acquire);
            if !ext.is_null() {
                let resolver: ExternalValueResolverFn = unsafe { std::mem::transmute(ext) };
                if let Some(v) = resolver(raw) {
                    return v;
                }
            }
        }
        return RuntimeValue::Null;
    }
    if raw == 0 {
        return RuntimeValue::Null;
    }
    if is_no_address(raw) {
        return RuntimeValue::Int(raw as i64);
    }
    if crate::native_abi::is_native_closure(raw) {
        return RuntimeValue::Function(raw as usize);
    }
    if let Some(v) = arc_get_runtime_value(raw) {
        return v;
    }
    // A block from `alloc` is an address, even when its bytes look like text.
    if raw_memory::is_tracked_pointer(raw) {
        return RuntimeValue::U64(raw);
    }
    if let Some(s) = guess_string(raw) {
        return RuntimeValue::String(s);
    }
    RuntimeValue::Int(raw as i64)
}

/// Look at the value of any ABI word. A live handle is not copied; the rules of
/// [`with_value`] apply to `f`.
#[inline]
pub fn with_arg<R>(raw: u64, f: impl FnOnce(&RuntimeValue) -> R) -> R {
    // `f` runs at most once, but the borrow checker cannot see that the table
    // lookup did not consume it.
    let mut f = Some(f);
    let mut run = |value: &RuntimeValue| f.take().map(|f| f(value));
    if let Some(Some(result)) = with_value(raw, &mut run) {
        return result;
    }
    match run(&unpack_aot_arg(raw)) {
        Some(result) => result,
        None => unreachable!("with_value reported no value after visiting one"),
    }
}

#[inline]
fn valid_aot_arg_count(count: usize) -> bool {
    count <= isize::MAX as usize / std::mem::size_of::<u64>()
}

// ============================================================================
// FFI Panic Containment
// ============================================================================
//
// A Rust panic must not unwind out of an `extern "C"` function. A panic here is
// always a bug in the runtime, never a runtime error of the program: those are
// reported by an error word or a pending exception, which works the same under
// every panic strategy. So a caught panic ends the process with a message. The
// release profiles use `panic = "abort"` and end it at the panic itself.

/// Run `body` and stop the process if it panics.
#[inline]
fn ffi_guard<T>(body: impl FnOnce() -> T) -> T {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(value) => value,
        // The panic hook has already printed the message and location.
        Err(_) => internal_error(),
    }
}

#[cold]
#[inline(never)]
fn internal_error() -> ! {
    eprintln!("adesh runtime: internal error, stopping");
    std::process::abort()
}

// ============================================================================
// Pretty Printing Engine
// ============================================================================

#[derive(Clone, Copy)]
pub struct ColorScheme {
    pub key: &'static str,
    pub string: &'static str,
    pub number: &'static str,
    pub boolean: &'static str,
    pub null: &'static str,
    pub bracket: &'static str,
    pub colon: &'static str,
    pub comma: &'static str,
    pub reset: &'static str,
    pub type_hint: &'static str,
}

impl ColorScheme {
    pub const fn default() -> Self {
        ColorScheme {
            key: "\x1b[38;2;156;220;254m",      // Light blue for keys
            string: "\x1b[38;2;206;145;120m",   // Peach/orange for strings
            number: "\x1b[38;2;181;206;168m",   // Light green for numbers
            boolean: "\x1b[38;2;86;156;214m",   // Blue for booleans
            null: "\x1b[38;2;128;128;128m",     // Gray for null
            bracket: "\x1b[38;2;212;212;212m",  // Light gray for brackets
            colon: "\x1b[38;2;212;212;212m",    // Light gray for colons
            comma: "\x1b[38;2;212;212;212m",    // Light gray for commas
            type_hint: "\x1b[38;2;78;201;176m", // Teal for type hints
            reset: "\x1b[0m",
        }
    }

    pub const fn simple() -> Self {
        ColorScheme {
            key: "\x1b[36m",
            string: "\x1b[33m",
            number: "\x1b[32m",
            boolean: "\x1b[35m",
            null: "\x1b[90m",
            bracket: "\x1b[37m",
            colon: "\x1b[37m",
            comma: "\x1b[37m",
            type_hint: "\x1b[96m",
            reset: "\x1b[0m",
        }
    }

    pub const fn none() -> Self {
        ColorScheme {
            key: "",
            string: "",
            number: "",
            boolean: "",
            null: "",
            bracket: "",
            colon: "",
            comma: "",
            type_hint: "",
            reset: "",
        }
    }
}

#[derive(Clone)]
pub struct PrettyPrintOptions {
    pub indent_str: String,
    pub max_depth: usize,
    pub colors: ColorScheme,
    pub show_types: bool,
    pub expand_objects: bool,
    pub show_indices: bool,
    pub align_values: bool,
}

impl Default for PrettyPrintOptions {
    fn default() -> Self {
        PrettyPrintOptions {
            indent_str: "  ".to_string(),
            max_depth: 10,
            colors: ColorScheme::default(),
            show_types: true,
            expand_objects: true,
            show_indices: false,
            align_values: true,
        }
    }
}

impl PrettyPrintOptions {
    pub fn no_color() -> Self {
        PrettyPrintOptions {
            colors: ColorScheme::none(),
            ..Default::default()
        }
    }

    pub fn simple_color() -> Self {
        PrettyPrintOptions {
            colors: ColorScheme::simple(),
            ..Default::default()
        }
    }

    pub fn compact() -> Self {
        PrettyPrintOptions {
            show_types: false,
            expand_objects: true,
            show_indices: false,
            align_values: false,
            ..Default::default()
        }
    }
}

#[allow(dead_code)]
fn infer_integer_hint_from_number(n: f64) -> Option<&'static str> {
    if !n.is_finite() {
        return None;
    }
    if n.fract() != 0.0 {
        let f32_val = n as f32 as f64;
        if (f32_val - n).abs() < 1e-6 && n.abs() <= 1e7 {
            Some("f32")
        } else {
            Some("f64")
        }
    } else if n >= 0.0 {
        if n <= u8::MAX as f64 {
            Some("u8")
        } else if n <= u16::MAX as f64 {
            Some("u16")
        } else if n <= u32::MAX as f64 {
            Some("u32")
        } else {
            Some("u64")
        }
    } else if n >= i8::MIN as f64 {
        Some("i8")
    } else if n >= i16::MIN as f64 {
        Some("i16")
    } else if n >= i32::MIN as f64 {
        Some("i32")
    } else {
        Some("i64")
    }
}

fn pretty_print(value: &RuntimeValue, options: &PrettyPrintOptions) -> String {
    let mut output = String::new();
    pretty_print_inner(value, options, &mut output, 0, 0);
    output
}

fn pretty_print_inner(
    value: &RuntimeValue,
    options: &PrettyPrintOptions,
    output: &mut String,
    depth: usize,
    current_indent: usize,
) {
    if depth >= options.max_depth {
        let _ = write!(
            output,
            "{}<max depth>{}",
            options.colors.null, options.colors.reset
        );
        return;
    }

    match value {
        RuntimeValue::Null => {
            let _ = write!(
                output,
                "{}null{}",
                options.colors.null, options.colors.reset
            );
        }
        RuntimeValue::Bool(b) => {
            let _ = write!(
                output,
                "{}{}{}",
                options.colors.boolean, b, options.colors.reset
            );
            if options.show_types {
                let _ = write!(
                    output,
                    " {}⟨bool⟩{}",
                    options.colors.type_hint, options.colors.reset
                );
            }
        }
        RuntimeValue::Int(n) => {
            let _ = write!(
                output,
                "{}{}{}",
                options.colors.number, n, options.colors.reset
            );
            if options.show_types {
                let _ = write!(
                    output,
                    " {}⟨i64⟩{}",
                    options.colors.type_hint, options.colors.reset
                );
            }
        }
        RuntimeValue::Float(n) => {
            let _ = write!(
                output,
                "{}{}{}",
                options.colors.number, n, options.colors.reset
            );
            if options.show_types {
                let _ = write!(
                    output,
                    " {}⟨f64⟩{}",
                    options.colors.type_hint, options.colors.reset
                );
            }
        }
        RuntimeValue::Char(c) => {
            let _ = write!(
                output,
                "{}'{}'{}",
                options.colors.string, c, options.colors.reset
            );
            if options.show_types {
                let _ = write!(
                    output,
                    " {}⟨char⟩{}",
                    options.colors.type_hint, options.colors.reset
                );
            }
        }
        RuntimeValue::String(s) => {
            let _ = write!(
                output,
                "{}\"{}\"{}",
                options.colors.string, s, options.colors.reset
            );
            if options.show_types {
                let _ = write!(
                    output,
                    " {}⟨string⟩{}",
                    options.colors.type_hint, options.colors.reset
                );
            }
        }
        RuntimeValue::U8(n) => print_typed_num(output, n, "u8", options),
        RuntimeValue::U16(n) => print_typed_num(output, n, "u16", options),
        RuntimeValue::U32(n) => print_typed_num(output, n, "u32", options),
        RuntimeValue::U64(n) => print_typed_num(output, n, "u64", options),
        RuntimeValue::U128(n) => print_typed_num(output, n, "u128", options),
        RuntimeValue::I8(n) => print_typed_num(output, n, "i8", options),
        RuntimeValue::I16(n) => print_typed_num(output, n, "i16", options),
        RuntimeValue::I32(n) => print_typed_num(output, n, "i32", options),
        RuntimeValue::I64(n) => print_typed_num(output, n, "i64", options),
        RuntimeValue::I128(n) => print_typed_num(output, n, "i128", options),
        RuntimeValue::BigInt(n) => {
            let _ = write!(output, "{n}");
        }
        RuntimeValue::WideBigInt(n) => {
            let _ = write!(output, "{n}");
        }
        RuntimeValue::F32(n) => print_typed_num(output, &ShownFloat(*n), "f32", options),
        RuntimeValue::F64(n) => print_typed_num(output, &ShownFloat(*n), "f64", options),
        RuntimeValue::Array(arr) => {
            if arr.is_empty() {
                let _ = write!(
                    output,
                    "{}[]{}",
                    options.colors.bracket, options.colors.reset
                );
                if options.show_types {
                    let _ = write!(
                        output,
                        " {}⟨array⟩{}",
                        options.colors.type_hint, options.colors.reset
                    );
                }
            } else {
                print_array_impl(arr, options, output, depth, current_indent);
            }
        }
        RuntimeValue::Tuple(tup) => {
            let _ = writeln!(
                output,
                "{}({}",
                options.colors.bracket, options.colors.reset
            );
            let new_indent = current_indent + 1;
            for (i, item) in tup.iter().enumerate() {
                for _ in 0..new_indent {
                    output.push_str(&options.indent_str);
                }
                pretty_print_inner(item, options, output, depth + 1, new_indent);
                if i < tup.len() - 1 {
                    let _ = write!(output, "{},{}", options.colors.comma, options.colors.reset);
                }
                output.push('\n');
            }
            for _ in 0..current_indent {
                output.push_str(&options.indent_str);
            }
            let _ = write!(
                output,
                "{}){}",
                options.colors.bracket, options.colors.reset
            );
            if options.show_types {
                let _ = write!(
                    output,
                    " {}⟨tuple[{}]⟩{}",
                    options.colors.type_hint,
                    tup.len(),
                    options.colors.reset
                );
            }
        }
        RuntimeValue::Set(set) => {
            let _ = writeln!(
                output,
                "{}{{{}",
                options.colors.bracket, options.colors.reset
            );
            let new_indent = current_indent + 1;
            for (i, item) in set.iter().enumerate() {
                for _ in 0..new_indent {
                    output.push_str(&options.indent_str);
                }
                pretty_print_inner(item, options, output, depth + 1, new_indent);
                if i < set.len() - 1 {
                    let _ = write!(output, "{},{}", options.colors.comma, options.colors.reset);
                }
                output.push('\n');
            }
            for _ in 0..current_indent {
                output.push_str(&options.indent_str);
            }
            let _ = write!(
                output,
                "{}}}{}",
                options.colors.bracket, options.colors.reset
            );
            if options.show_types {
                let _ = write!(
                    output,
                    " {}⟨set[{}]⟩{}",
                    options.colors.type_hint,
                    set.len(),
                    options.colors.reset
                );
            }
        }
        RuntimeValue::WeakInstance(_) => {
            output.push_str("<weak>");
        }
        RuntimeValue::Object(obj) => {
            if obj.keys().all(|k| k == CLASS_TAG_KEY) {
                let _ = write!(
                    output,
                    "{}{{}}{}",
                    options.colors.bracket, options.colors.reset
                );
                if options.show_types {
                    let _ = write!(
                        output,
                        " {}⟨object⟩{}",
                        options.colors.type_hint, options.colors.reset
                    );
                }
            } else {
                print_object_impl(obj, options, output, depth, current_indent);
            }
        }
        RuntimeValue::Ref(inner) => {
            pretty_print_inner(inner, options, output, depth, current_indent);
        }
        RuntimeValue::Enum(value) => {
            pretty_print_inner(&value.to_object(), options, output, depth, current_indent);
        }
        // Instances that refer to each other end at the depth limit.
        RuntimeValue::Instance(instance) => {
            pretty_print_inner(
                &instance.fields(),
                options,
                output,
                depth + 1,
                current_indent,
            );
        }
        RuntimeValue::ArcCell(_) | RuntimeValue::Function(_) | RuntimeValue::Closure(_) => {
            let _ = write!(
                output,
                "{}{}{}",
                options.colors.type_hint,
                value.as_string(),
                options.colors.reset
            );
        }
        RuntimeValue::VecDeque(d) => {
            let items: Vec<RuntimeValue> = d.iter().cloned().collect();
            print_array_impl(&items, options, output, depth, current_indent);
        }
        RuntimeValue::HashSet(s) => {
            let items: Vec<RuntimeValue> =
                s.iter().map(|k| RuntimeValue::String(k.clone())).collect();
            print_array_impl(&items, options, output, depth, current_indent);
        }
        RuntimeValue::BTreeMap(m) => {
            let mut ordered = crate::fields::FieldMap::new();
            for (name, value) in m.sorted() {
                ordered.insert(name.clone(), value.clone());
            }
            print_object_impl(&ordered, options, output, depth, current_indent);
        }
        RuntimeValue::BinaryHeap(_) => {
            let _ = write!(
                output,
                "{}BinaryHeap{}",
                options.colors.type_hint, options.colors.reset
            );
        }
        RuntimeValue::PriorityQueue(_) => {
            let _ = write!(
                output,
                "{}PriorityQueue{}",
                options.colors.type_hint, options.colors.reset
            );
        }
        RuntimeValue::BitSet(bs) => {
            let _ = write!(
                output,
                "{}BitSet({:?}){}",
                options.colors.type_hint, bs, options.colors.reset
            );
        }
        RuntimeValue::RingBuffer { buffer, .. } => {
            print_array_impl(buffer, options, output, depth, current_indent);
        }
    }
}

fn print_typed_num<T: std::fmt::Display>(
    output: &mut String,
    val: &T,
    type_name: &str,
    options: &PrettyPrintOptions,
) {
    let _ = write!(
        output,
        "{}{}{}",
        options.colors.number, val, options.colors.reset
    );
    if options.show_types {
        let _ = write!(
            output,
            " {}⟨{}⟩{}",
            options.colors.type_hint, type_name, options.colors.reset
        );
    }
}

fn print_array_impl(
    arr: &[RuntimeValue],
    options: &PrettyPrintOptions,
    output: &mut String,
    depth: usize,
    current_indent: usize,
) {
    let _ = writeln!(
        output,
        "{}[{}",
        options.colors.bracket, options.colors.reset
    );

    let new_indent = current_indent + 1;
    for (i, item) in arr.iter().enumerate() {
        for _ in 0..new_indent {
            output.push_str(&options.indent_str);
        }
        if options.show_indices {
            let _ = write!(
                output,
                "{}{}:{} ",
                options.colors.type_hint, i, options.colors.reset
            );
        }
        pretty_print_inner(item, options, output, depth + 1, new_indent);
        if i < arr.len() - 1 {
            let _ = write!(output, "{},{}", options.colors.comma, options.colors.reset);
        }
        output.push('\n');
    }

    for _ in 0..current_indent {
        output.push_str(&options.indent_str);
    }
    let _ = write!(
        output,
        "{}]{}",
        options.colors.bracket, options.colors.reset
    );

    if options.show_types {
        let _ = write!(
            output,
            " {}⟨array[{}]⟩{}",
            options.colors.type_hint,
            arr.len(),
            options.colors.reset
        );
    }
}

fn print_object_impl(
    obj: &crate::fields::FieldMap,
    options: &PrettyPrintOptions,
    output: &mut String,
    depth: usize,
    current_indent: usize,
) {
    let _ = writeln!(
        output,
        "{}{{{}",
        options.colors.bracket, options.colors.reset
    );

    let new_indent = current_indent + 1;
    let keys: Vec<_> = obj.keys().filter(|k| k.as_str() != CLASS_TAG_KEY).collect();

    let max_key_len = if options.align_values {
        keys.iter().map(|k| k.len()).max().unwrap_or(0)
    } else {
        0
    };

    for (i, key) in keys.iter().enumerate() {
        for _ in 0..new_indent {
            output.push_str(&options.indent_str);
        }

        let _ = write!(output, "{}", options.colors.key);
        if options.align_values {
            let _ = write!(output, "{:<width$}", key, width = max_key_len);
        } else {
            let _ = write!(output, "{}", key);
        }
        let _ = write!(output, "{}", options.colors.reset);

        let _ = write!(output, "{}: {}", options.colors.colon, options.colors.reset);

        if let Some(value) = obj.get(*key) {
            pretty_print_inner(value, options, output, depth + 1, new_indent);
        }

        if i < keys.len() - 1 {
            let _ = write!(output, "{},{}", options.colors.comma, options.colors.reset);
        }
        output.push('\n');
    }

    for _ in 0..current_indent {
        output.push_str(&options.indent_str);
    }
    let _ = write!(
        output,
        "{}}}{}",
        options.colors.bracket, options.colors.reset
    );

    if options.show_types {
        let _ = write!(
            output,
            " {}⟨object⟩{}",
            options.colors.type_hint, options.colors.reset
        );
    }
}

// ============================================================================
// C-ABI Exports for Object, Array, Value Construction
// ============================================================================

/// # Safety
/// `args_ptr` must be null or point to at least `arg_count` readable `u64`
/// words. Only generated code calls this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_make_object(args_ptr: *const u64, arg_count: usize) -> u64 {
    // FFI trap: raw slice construction below can panic on malformed inputs;
    // never let that unwind across the C ABI.
    ffi_guard(move || {
        if arg_count == 0 {
            return aot_store_value(RuntimeValue::Object(FieldMap::new().into()));
        }
        if args_ptr.is_null() || !arg_count.is_multiple_of(2) || !valid_aot_arg_count(arg_count) {
            return 0;
        }

        let args = unsafe { std::slice::from_raw_parts(args_ptr, arg_count) };
        let mut obj = FieldMap::new();
        let mut replaced = Vec::new();

        for chunk in args.chunks(2) {
            if chunk.len() == 2 {
                let key_handle = chunk[0];
                let val_handle = chunk[1];

                let key_str = if let Some(s) = get_string_val(key_handle) {
                    s
                } else if let Some(RuntimeValue::String(s)) = aot_get_value(key_handle) {
                    s
                } else {
                    continue;
                };

                let val = stored_value(val_handle);
                replaced.extend(obj.insert(key_str, val));
            }
        }

        aot_store_value(RuntimeValue::Object(obj.into()))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_set_field(obj_handle: u64, field_handle: u64, val_handle: u64) -> u64 {
    ffi_guard(|| {
        let Some(field_name) = text_argument(field_handle) else {
            return 0;
        };
        write_field(obj_handle, field_name, stored_value(val_handle))
    })
}

/// The name of a field, which the compiler places in read-only data.
///
/// The address is not probed with a system call, unlike an arbitrary word:
/// that cost more than the access. Only words that cannot be such an address
/// are refused.
fn field_name(name: *const c_char) -> Option<&'static str> {
    let address = name as u64;
    if address < 0x1000 || is_handle_tagged(address) {
        return None;
    }
    // SAFETY: generated code passes only addresses of its own string data,
    // which is NUL-terminated and lives as long as the program.
    unsafe { static_text(name) }
}

/// The text of a string in the data of the program, if it is UTF-8. Names are
/// short and almost always ASCII, which one pass over the bytes shows.
///
/// # Safety
/// `text` must be the address of a NUL-terminated string that lives as long as
/// the program.
pub(crate) unsafe fn static_text(text: *const c_char) -> Option<&'static str> {
    let start = text.cast::<u8>();
    let mut len = 0;
    let mut seen = 0;
    loop {
        // SAFETY: the bytes up to the NUL can be read, and the loop ends there.
        let byte = unsafe { *start.add(len) };
        if byte == 0 {
            break;
        }
        seen |= byte;
        len += 1;
    }
    // SAFETY: these are the bytes just read, and they live as long as the program.
    let bytes = unsafe { std::slice::from_raw_parts(start, len) };
    if seen.is_ascii() {
        // SAFETY: ASCII is UTF-8.
        return Some(unsafe { std::str::from_utf8_unchecked(bytes) });
    }
    std::str::from_utf8(bytes).ok()
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_set_field_str(
    obj_handle: u64,
    field_ptr: *const c_char,
    val_handle: u64,
) -> u64 {
    ffi_guard(|| {
        let Some(field) = field_name(field_ptr) else {
            return 0;
        };
        if let Some(old) = instance_slots::store_instance(obj_handle, field, val_handle, false) {
            drop(old);
            return obj_handle;
        }
        write_field(obj_handle, field, stored_value(val_handle))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_set_field_i64(obj: u64, ptr: *const c_char, value: i64) -> u64 {
    ffi_guard(|| {
        let Some(field) = field_name(ptr) else {
            return 0;
        };
        write_field(obj, field, RuntimeValue::Int(value))
    })
}

/// Store a container back into the field it was read from, after compiled code
/// changed the copy in `child`. A class instance is no copy: the field refers
/// to it already.
#[unsafe(no_mangle)]
pub extern "C" fn aot_write_back_field(owner: u64, field: *const c_char, child: u64) -> u64 {
    ffi_guard(|| {
        let Some(field) = field_name(field) else {
            return 0;
        };
        if object_lifetime::is_class_object(child) {
            return owner;
        }
        let Some(value) = aot_get_value(child) else {
            return 0;
        };
        let Err(value) = arc_set_object_field(owner, field, value) else {
            return owner;
        };
        if !is_handle_tagged(owner) {
            return 0;
        }
        let replaced = match lock_shard(owner).get_mut(&owner) {
            Some(RuntimeValue::Object(fields)) => fields
                .get_mut(field)
                .map(|slot| core::mem::replace(slot, value)),
            _ => None,
        };
        // Dropped after the shard lock is released.
        drop(replaced);
        owner
    })
}

/// [`aot_set_field_str`] for programs that do not live as long as this process,
/// as those of the JIT: the object gets its own copy of the name.
pub fn set_field_word(handle: u64, field: *const c_char, word: u64) -> u64 {
    match field_name(field) {
        Some(field) => write_field(handle, field.to_string(), stored_value(word)),
        None => 0,
    }
}

/// [`aot_set_field_i64`] for the callers of [`set_field_word`].
pub fn set_field_int(handle: u64, field: *const c_char, value: i64) -> u64 {
    match field_name(field) {
        Some(field) => write_field(handle, field.to_string(), RuntimeValue::Int(value)),
        None => 0,
    }
}

fn write_field(handle: u64, field: impl Into<Name>, value: RuntimeValue) -> u64 {
    let field = field.into();
    let value = match &field {
        Name::Static(name) => match instance_slots::store(handle, name, value) {
            Ok(old) => {
                drop(old);
                return handle;
            }
            Err(value) => value,
        },
        Name::Owned(_) => value,
    };
    let Err(value) = arc_set_object_field(handle, &field, value) else {
        return handle;
    };
    if !is_handle_tagged(handle) {
        return 0;
    }
    let mut shard = lock_shard(handle);
    let Some((slot, record)) = shard.get_with_record(handle) else {
        return 0;
    };
    let obj = match slot {
        RuntimeValue::Object(obj) => obj,
        RuntimeValue::Enum(target) if field == "value" => {
            let old = enum_value::EnumValue::set_payload(target, value);
            drop(shard);
            drop(old);
            return handle;
        }
        RuntimeValue::Enum(_) => {
            drop(shard);
            return fail_invalid_index("only the value of an enum value can be assigned");
        }
        _ => return 0,
    };
    if let Some(record) = record {
        record.note_field(&field);
    }
    let old = obj.insert(field, value);
    drop(shard);
    // Dropped after the lock. What the field owned is in the object record: a
    // number is never a reference, whatever its bits are.
    drop(old);
    handle
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_get_field_str(obj_handle: u64, field_ptr: *const c_char) -> u64 {
    read_field(obj_handle, field_ptr, field_word)
}

/// The field, whose value `to_word` turns into a word.
pub(crate) fn read_field(
    obj_handle: u64,
    field_ptr: *const c_char,
    to_word: fn(RuntimeValue) -> u64,
) -> u64 {
    ffi_guard(|| {
        let Some(field_name) = field_name(field_ptr) else {
            return aot_store_value(RuntimeValue::Null);
        };

        match instance_slots::load(obj_handle, field_name) {
            Some(instance_slots::Loaded::Instance(handle)) => return handle,
            Some(instance_slots::Loaded::Value(value)) => return to_word(value),
            None => {}
        }

        // Project while borrowed. Release the lock before allocating a result handle.
        let project = |v: &RuntimeValue| match v {
            RuntimeValue::Object(obj) => obj.get(field_name).cloned().unwrap_or(RuntimeValue::Null),
            RuntimeValue::Enum(value) => value.field(field_name),
            RuntimeValue::Array(a) => match field_name {
                "len" | "length" => RuntimeValue::Int(a.len() as i64),
                "capacity" => RuntimeValue::Int(a.capacity() as i64),
                _ => RuntimeValue::Null,
            },
            RuntimeValue::String(s) if matches!(field_name, "len" | "length") => {
                RuntimeValue::Int(s.chars().count() as i64)
            }
            _ => RuntimeValue::Null,
        };
        let value = if is_handle_tagged(obj_handle) {
            with_value(obj_handle, project)
        } else if is_arc_handle(obj_handle) {
            let map = get_arc_map();
            map.get(&obj_handle)
                .and_then(|b| b.value.lock().as_ref().map(project))
        } else {
            None
        }
        .unwrap_or(RuntimeValue::Null);
        to_word(value)
    })
}

/// Word for a field that is read without a static type, or for an argument of a
/// callback. Booleans, characters and floats stay boxed: their bits would be
/// taken for an integer.
fn field_word(value: RuntimeValue) -> u64 {
    match value {
        RuntimeValue::Bool(_)
        | RuntimeValue::Char(_)
        | RuntimeValue::Float(_)
        | RuntimeValue::F64(_)
        | RuntimeValue::F32(_) => aot_store_value(value),
        value => runtime_value_to_raw_or_handle(value),
    }
}

/// Whether the word of an integer looks like a handle. Code without static
/// types takes every such word for one.
pub const fn looks_like_handle(word: u64) -> bool {
    word >> 62 == HANDLE_TAG >> 62
}

/// Whether an integer has no word in a place without a static type: the word
/// [`looks_like_handle`], or stands for a negative number there.
pub(crate) fn has_no_untyped_word(value: &RuntimeValue) -> bool {
    match value {
        // One machine word cannot hold these. The low 64 bits of `u128::MAX`
        // are `u64::MAX`, which an untyped place would print as -1.
        // A BigInt keeps the older rule: a declared `i64` field takes its word.
        RuntimeValue::U128(_) | RuntimeValue::I128(_) => true,
        RuntimeValue::U64(n) => *n > i64::MAX as u64 || looks_like_handle(*n),
        value => scalar_word(value).is_some_and(looks_like_handle),
    }
}

/// [`field_word`] for a place without a static type, where an integer that
/// [`has_no_untyped_word`] stays boxed.
pub(crate) fn untyped_word(value: RuntimeValue) -> u64 {
    if has_no_untyped_word(&value) {
        aot_store_value(value)
    } else {
        field_word(value)
    }
}

pub fn runtime_value_to_raw_or_handle(val: RuntimeValue) -> u64 {
    match val {
        RuntimeValue::Float(f) | RuntimeValue::F64(f) => f.to_bits(),
        RuntimeValue::F32(f) => f.to_bits() as u64,
        val => scalar_word(&val).unwrap_or_else(|| aot_store_value(val)),
    }
}

/// Unbox a runtime value handle into its raw representation (ints, bools,
/// chars pass through as raw words; strings/arrays/dicts stay handles).
/// Intended for lowering paths that consumed `aot_call_method` results,
/// which always return a handle even for `len()`/`contains()` style methods.
///
/// # Safety
/// `handle` may be any `u64`; unknown handles unbox to `null`. The `unsafe`
/// marker reflects the raw machine-code ABI, not a pointer contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_unbox(handle: u64) -> u64 {
    // Callers use this for untyped values. The bits of a float, or a zero for
    // null, would be indistinguishable from an integer, and a container stays
    // the handle it is.
    if immediate::is_text(handle) {
        return handle;
    }
    match with_value(handle, scalar_word) {
        Some(Some(word)) => word,
        Some(None) => handle,
        None if is_handle_tagged(handle) => 0,
        None => handle, // already raw
    }
}

/// [`aot_unbox_untyped`] for the value of a caught exception. The word of a
/// boolean or character would be a number to code that does not know the type.
#[unsafe(no_mangle)]
pub extern "C" fn aot_unbox_caught(handle: u64) -> u64 {
    let is_other =
        |value: &RuntimeValue| matches!(value, RuntimeValue::Bool(_) | RuntimeValue::Char(_));
    if immediate::is_text(handle) {
        return handle;
    }
    if immediate::is_immediate(handle) && with_arg(handle, is_other) {
        handle
    } else {
        aot_unbox_untyped(handle)
    }
}

/// [`aot_unbox`] for a place without a static type; see [`untyped_word`].
#[unsafe(no_mangle)]
pub extern "C" fn aot_unbox_untyped(handle: u64) -> u64 {
    // SAFETY: any word is allowed.
    let word = unsafe { aot_unbox(handle) };
    let is_large =
        |value: &RuntimeValue| matches!(value, RuntimeValue::U64(n) if *n > i64::MAX as u64);
    if looks_like_handle(word) || word >> 63 != 0 && with_arg(handle, is_large) {
        handle
    } else {
        word
    }
}

/// The word an untyped function returns. A plain `Int` can travel as its
/// number. A fixed-width integer keeps its handle so `typeof` still sees the
/// declared width.
#[unsafe(no_mangle)]
pub extern "C" fn aot_keep_typed_word(value: u64) -> u64 {
    if !is_handle_tagged(value) {
        return value;
    }
    ffi_guard(|| match aot_get_value(value) {
        Some(RuntimeValue::Int(n)) if !looks_like_handle(n as u64) => n as u64,
        _ => value,
    })
}

/// The machine word of an integer, boolean or character.
pub fn scalar_word(value: &RuntimeValue) -> Option<u64> {
    Some(match *value {
        RuntimeValue::Int(i) | RuntimeValue::I64(i) => i as u64,
        RuntimeValue::I32(i) => i as i64 as u64,
        RuntimeValue::I16(i) => i as i64 as u64,
        RuntimeValue::I8(i) => i as i64 as u64,
        RuntimeValue::U64(u) => u,
        RuntimeValue::U32(u) => u64::from(u),
        RuntimeValue::U16(u) => u64::from(u),
        RuntimeValue::U8(u) => u64::from(u),
        // Explicit integer casts wrap. The low 64 bits are the word a later
        // mask uses; `300n as u8` is 44, not a range error.
        RuntimeValue::U128(n) => n as u64,
        RuntimeValue::I128(n) | RuntimeValue::BigInt(n) => n as u64,
        RuntimeValue::WideBigInt(_) => match value {
            RuntimeValue::WideBigInt(text) => wide_bigint_low64(text),
            _ => return None,
        },
        RuntimeValue::Bool(b) => u64::from(b),
        RuntimeValue::Char(c) => c as u64,
        _ => return None,
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_get_field(obj_handle: u64, field_handle: u64) -> u64 {
    ffi_guard(|| {
        let Some(field_name) = text_argument(field_handle) else {
            return aot_store_value(RuntimeValue::Null);
        };

        let resolved = aot_get_value(obj_handle)
            .or_else(|| arc_get_runtime_value(obj_handle))
            .unwrap_or(RuntimeValue::Null);
        match resolved {
            RuntimeValue::Object(obj) => {
                let val = obj.get(&field_name).cloned().unwrap_or(RuntimeValue::Null);
                field_word(val)
            }
            RuntimeValue::Enum(value) => field_word(value.field(&field_name)),
            RuntimeValue::Array(arr) => {
                let val = match field_name.as_str() {
                    "len" | "length" => RuntimeValue::Int(arr.len() as i64),
                    "capacity" => RuntimeValue::Int(arr.capacity() as i64),
                    _ => RuntimeValue::Null,
                };
                field_word(val)
            }
            RuntimeValue::String(s) => {
                let val = match field_name.as_str() {
                    "len" | "length" => RuntimeValue::Int(s.chars().count() as i64),
                    _ => RuntimeValue::Null,
                };
                field_word(val)
            }
            _ => aot_store_value(RuntimeValue::Null),
        }
    })
}

/// # Safety
/// `args_ptr` must be null or point to at least `arg_count` readable `u64`
/// words. Only generated code calls this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_make_array(args_ptr: *const u64, arg_count: usize) -> u64 {
    ffi_guard(move || {
        // Match aot_make_array_spread: empty request → empty array; nonzero
        // count with a null buffer is an ABI error → 0 (not a fake empty).
        if arg_count == 0 {
            return aot_store_value(RuntimeValue::Array(Vec::new().into()));
        }
        if args_ptr.is_null() {
            return 0;
        }
        if !valid_aot_arg_count(arg_count) {
            return 0;
        }

        let args = unsafe { std::slice::from_raw_parts(args_ptr, arg_count) };
        let mut arr = Vec::with_capacity(arg_count);

        for &handle in args {
            arr.push(stored_value(handle));
        }
        unify_float_array_elements(&mut arr);

        aot_store_value(RuntimeValue::Array(arr.into()))
    })
}

/// # Safety
/// `values_ptr`/`flags_ptr` must be null or point to at least `arg_count`
/// readable `u64` words. Only generated code calls this entry point.
/// `values[i]` is a handle; `flags[i] != 0` means "spread this element into
/// the result" (array/tuple/set contents are flattened, anything else is
/// kept as a single element).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_make_array_spread(
    values_ptr: *const u64,
    flags_ptr: *const u64,
    arg_count: usize,
) -> u64 {
    ffi_guard(move || {
        if !valid_aot_arg_count(arg_count) {
            return 0;
        }
        if arg_count > 0 && (values_ptr.is_null() || flags_ptr.is_null()) {
            return 0;
        }
        let values = if arg_count > 0 && !values_ptr.is_null() {
            unsafe { std::slice::from_raw_parts(values_ptr, arg_count) }
        } else {
            &[]
        };
        let flags = if arg_count > 0 && !flags_ptr.is_null() {
            unsafe { std::slice::from_raw_parts(flags_ptr, arg_count) }
        } else {
            &[]
        };

        let mut out: Vec<RuntimeValue> = Vec::with_capacity(arg_count);
        for i in 0..arg_count {
            let val = stored_value(values[i]);
            if flags[i] != 0 {
                match val {
                    RuntimeValue::Array(inner) => out.extend(inner),
                    RuntimeValue::Tuple(inner) => out.extend(inner),
                    RuntimeValue::Set(inner) => out.extend(inner),
                    RuntimeValue::VecDeque(inner) => out.extend(inner),
                    other => out.push(other),
                }
            } else {
                out.push(val);
            }
        }
        unify_float_array_elements(&mut out);

        aot_store_value(RuntimeValue::Array(out.into()))
    })
}

/// Copy `array_handle[start..end]` into a new array. Used by rest-parameter
/// call sites: after flattening spread arguments into one array, fixed
/// parameters read elements via `aot_get_index` and the rest parameter takes
/// the tail slice. Out-of-range bounds clamp like `slice()`.
///
/// # Safety
/// `array_handle` must be a valid runtime value handle or primitive integer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_slice_array(array_handle: u64, start: u64, end: u64) -> u64 {
    ffi_guard(move || {
        let val = unpack_aot_arg(array_handle);
        let len = match &val {
            RuntimeValue::Array(inner) => inner.len(),
            RuntimeValue::Tuple(inner) => inner.len(),
            RuntimeValue::VecDeque(inner) => inner.len(),
            RuntimeValue::Set(inner) => inner.len(),
            _ => 0,
        };
        let start = (start as usize).min(len);
        let end = (end as usize).min(len).max(start);
        let slice: Vec<RuntimeValue> = match val {
            RuntimeValue::Array(inner) => inner[start..end].to_vec(),
            RuntimeValue::Tuple(inner) => inner[start..end].to_vec(),
            RuntimeValue::VecDeque(inner) => inner
                .iter()
                .skip(start)
                .take(end - start)
                .cloned()
                .collect(),
            RuntimeValue::Set(inner) => inner
                .iter()
                .skip(start)
                .take(end - start)
                .cloned()
                .collect(),
            other => vec![other],
        };
        aot_store_value(RuntimeValue::Array(slice.into()))
    })
}

/// Shallow object merge for `{ ...source }` object-literal spread: copy
/// `target`'s entries, then `source`'s (source values override target on key
/// collision, new source keys are appended). Non-object operands are treated
/// as empty. Returns the merged object handle.
///
/// # Safety
/// `target_handle` and `source_handle` must be valid runtime handles or integers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_object_spread(target_handle: u64, source_handle: u64) -> u64 {
    ffi_guard(move || {
        let get_obj = |handle: u64| -> crate::fields::FieldMap {
            match unpack_aot_arg(handle) {
                RuntimeValue::Object(map) => map.into_inner(),
                _ => FieldMap::new(),
            }
        };
        let mut merged = get_obj(target_handle);
        for (key, value) in get_obj(source_handle) {
            merged.insert(key, value);
        }
        aot_store_value(RuntimeValue::Object(merged.into()))
    })
}
#[unsafe(no_mangle)]
/// Box a NUL-terminated UTF-8 string, or pass through a string handle.
///
/// # Safety
/// If `string_ptr` is not already a live runtime string handle, it should point
/// to readable memory containing a NUL terminator. Unreadable / implausible
/// addresses yield an empty string instead of faulting (same soft empty as a
/// failed UTF-8 decode historically did).
pub unsafe extern "C" fn aot_make_string(string_ptr: *const c_char) -> u64 {
    ffi_guard(move || {
        if string_ptr.is_null() {
            return aot_store_value(RuntimeValue::String(String::new()));
        }
        // Native locals may already hold a runtime string handle (for example,
        // the result of `a + b`), while string literals and string parameters
        // still arrive as raw C-string pointers. Make boxing idempotent for
        // handles so typed `String` locals are safe to pass through this helper.
        let raw = string_ptr as usize as u64;
        if aot_value_exists(raw) {
            return raw;
        }
        // Prefer the provenance-safe probe (never AV on raw integer words).
        // Real `.rodata` / heap C strings still resolve to `Some(s)`.
        let s = try_cstr_abi_string(raw).unwrap_or_default();
        aot_store_value(RuntimeValue::String(s))
    })
}

type ExternalStringResolverFn = fn(u64) -> Option<Vec<u8>>;
type ExternalStringAllocatorFn = fn(String) -> u64;
pub type ExternalValueResolverFn = fn(u64) -> Option<RuntimeValue>;

static EXTERNAL_STRING_RESOLVER: std::sync::atomic::AtomicPtr<()> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static EXTERNAL_STRING_ALLOCATOR: std::sync::atomic::AtomicPtr<()> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static EXTERNAL_VALUE_RESOLVER: std::sync::atomic::AtomicPtr<()> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// Register an optional host value resolver so in-process hosts (NJIT) can
/// pass `RuntimeValue` objects/arrays/strings into `adesh_runtime` C-ABI calls.
pub fn register_external_value_resolver(resolver: ExternalValueResolverFn) {
    EXTERNAL_VALUE_RESOLVER.store(resolver as *mut (), Ordering::Release);
}

type ExternalHandleReleaserFn = fn(u64);

static EXTERNAL_HANDLE_RELEASER: std::sync::atomic::AtomicPtr<()> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// Register the host handle releaser used when a channel or future drops a
/// handle that lives in an in-process JIT table rather than this runtime.
pub fn register_external_handle_releaser(releaser: ExternalHandleReleaserFn) {
    EXTERNAL_HANDLE_RELEASER.store(releaser as *mut (), Ordering::Release);
}

pub(crate) fn release_external_handle(handle: u64) {
    let ptr = EXTERNAL_HANDLE_RELEASER.load(Ordering::Acquire);
    if ptr.is_null() {
        return;
    }
    let releaser: ExternalHandleReleaserFn = unsafe { std::mem::transmute(ptr) };
    releaser(handle);
}

/// Register optional host callbacks so in-process hosts (such as NJIT) can
/// seamlessly share string handles with `adesh_runtime` C-ABI functions.
pub fn register_external_string_hooks(
    resolver: ExternalStringResolverFn,
    allocator: ExternalStringAllocatorFn,
) {
    EXTERNAL_STRING_RESOLVER.store(resolver as *mut (), Ordering::Release);
    EXTERNAL_STRING_ALLOCATOR.store(allocator as *mut (), Ordering::Release);
}

/// Register only the external string resolver hook (used by in-process NJIT so
/// `adesh_runtime` can read string handles allocated by `runtime_bridge` while
/// newly allocated runtime strings remain visible to both `adesh_runtime` and
/// `runtime_bridge::aot_get_value`).
pub fn register_external_string_resolver(resolver: ExternalStringResolverFn) {
    EXTERNAL_STRING_RESOLVER.store(resolver as *mut (), Ordering::Release);
}

/// Allocate a Rust `String` in the `adesh_runtime` handle table and return its
/// tagged handle. Used by the Interpreter to pass strings into C-ABI functions.
pub fn aot_store_string(s: String) -> u64 {
    aot_store_value(RuntimeValue::String(s))
}

/// Extract UTF-8 bytes from either a runtime string handle, an optional host
/// string handle table, or a raw C-string pointer.
pub(crate) fn runtime_handle_to_bytes(handle: u64) -> Vec<u8> {
    if handle == 0 {
        return Vec::new();
    }
    if handle >= HANDLE_TAG {
        let bytes = with_text(handle, |text| text.as_bytes().to_vec());
        if let Some(bytes) = bytes {
            return bytes;
        }
    }
    let ext = EXTERNAL_STRING_RESOLVER.load(Ordering::Acquire);
    if !ext.is_null() {
        // SAFETY: `EXTERNAL_STRING_RESOLVER` is only populated via
        // `register_external_string_hooks` with a valid `ExternalStringResolverFn`.
        let resolver: ExternalStringResolverFn = unsafe { std::mem::transmute(ext) };
        if let Some(bytes) = resolver(handle) {
            return bytes;
        }
    }
    try_cstr_abi_string(handle)
        .map(String::into_bytes)
        .unwrap_or_default()
}

/// Store a Rust `String` as a tracked Adesh runtime string handle.
pub(crate) fn runtime_string_to_handle(s: String) -> u64 {
    let ext = EXTERNAL_STRING_ALLOCATOR.load(Ordering::Acquire);
    if !ext.is_null() {
        // SAFETY: `EXTERNAL_STRING_ALLOCATOR` is only populated via
        // `register_external_string_hooks` with a valid `ExternalStringAllocatorFn`.
        let allocator: ExternalStringAllocatorFn = unsafe { std::mem::transmute(ext) };
        return allocator(s);
    }
    aot_store_value(RuntimeValue::String(s))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_wrap_ptr(value: u64) -> u64 {
    ffi_guard(|| {
        if is_handle_tagged(value) {
            return value;
        }
        // Small immediates (including 0) and small negative i64 words are
        // integers — never Null or C-string pointers.
        let as_i = value as i64;
        if value < 0x10000 || (-0x10000..0).contains(&as_i) {
            return aot_store_value(RuntimeValue::Int(as_i));
        }
        if native_abi::is_native_closure(value) {
            return aot_store_value(RuntimeValue::Function(value as usize));
        }
        if as_i < 0 {
            return aot_store_value(RuntimeValue::Int(as_i));
        }
        // Ambiguous ABI word: only box as a string when the CStr heuristic
        // accepts the pointer; otherwise keep it as an integer (no AV).
        if let Some(s) = guess_string(value) {
            return aot_store_value(RuntimeValue::String(s));
        }
        aot_store_value(RuntimeValue::Int(as_i))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_u8(value: u64) -> u64 {
    aot_store_value(RuntimeValue::U8(value as u8))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_u16(value: u64) -> u64 {
    aot_store_value(RuntimeValue::U16(value as u16))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_u32(value: u64) -> u64 {
    aot_store_value(RuntimeValue::U32(value as u32))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_u64(value: u64) -> u64 {
    aot_store_value(RuntimeValue::U64(value))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_i8(value: i64) -> u64 {
    aot_store_value(RuntimeValue::I8(value as i8))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_i16(value: i64) -> u64 {
    aot_store_value(RuntimeValue::I16(value as i16))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_i32(value: i64) -> u64 {
    aot_store_value(RuntimeValue::I32(value as i32))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_i64(value: i64) -> u64 {
    aot_store_value(RuntimeValue::I64(value))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_u128(lo: u64, hi: u64) -> u64 {
    aot_store_value(RuntimeValue::U128(((hi as u128) << 64) | lo as u128))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_i128(lo: u64, hi: u64) -> u64 {
    let bits = ((hi as u128) << 64) | lo as u128;
    aot_store_value(RuntimeValue::I128(bits as i128))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_int(value: i64) -> u64 {
    aot_store_value(RuntimeValue::Int(value))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_f32(value: f64) -> u64 {
    aot_store_value(RuntimeValue::F32(value as f32))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_f64(value: f64) -> u64 {
    // Match interpreter dotted-literal tagging (`Value::F64` → typeof "f64").
    // `RuntimeValue::Float` collapses integer-valued floats in `runtime_type`.
    aot_store_value(RuntimeValue::F64(value))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_bool(value: i64) -> u64 {
    aot_store_value(RuntimeValue::Bool(value != 0))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_char(value: u64) -> u64 {
    let ch = char::from_u32(value as u32).unwrap_or('\0');
    aot_store_value(RuntimeValue::Char(ch))
}

/// # Safety
/// `args_ptr` must be null or point to at least `arg_count` readable `u64`
/// words. Only generated code calls this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_make_tuple(args_ptr: *const u64, arg_count: usize) -> u64 {
    ffi_guard(move || {
        if args_ptr.is_null() || arg_count == 0 {
            return aot_store_value(RuntimeValue::Tuple(Vec::new().into()));
        }
        if !valid_aot_arg_count(arg_count) {
            return 0;
        }
        let args = unsafe { std::slice::from_raw_parts(args_ptr, arg_count) };
        let mut arr = Vec::with_capacity(arg_count);
        for &handle in args {
            arr.push(stored_value(handle));
        }
        aot_store_value(RuntimeValue::Tuple(arr.into()))
    })
}

/// # Safety
/// `args_ptr` must be null or point to at least `arg_count` readable `u64`
/// words. Only generated code calls this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_make_set(args_ptr: *const u64, arg_count: usize) -> u64 {
    ffi_guard(move || {
        if args_ptr.is_null() || arg_count == 0 {
            return aot_store_value(RuntimeValue::Set(Vec::new().into()));
        }
        if !valid_aot_arg_count(arg_count) {
            return 0;
        }
        let args = unsafe { std::slice::from_raw_parts(args_ptr, arg_count) };
        let mut arr = Vec::with_capacity(arg_count);
        for &handle in args {
            arr.push(stored_value(handle));
        }
        aot_store_value(RuntimeValue::Set(arr.into()))
    })
}

/// `makeSet(collection)`: a set of the collection's distinct elements in
/// first-seen order.
#[unsafe(no_mangle)]
pub extern "C" fn aot_make_set_from(handle: u64) -> u64 {
    let items = match unpack_aot_arg(handle) {
        RuntimeValue::Array(items) | RuntimeValue::Tuple(items) | RuntimeValue::Set(items) => items,
        _ => Vec::new().into(),
    };
    let mut out: Vec<RuntimeValue> = Vec::with_capacity(items.len());
    for item in items {
        if !out.contains(&item) {
            out.push(item);
        }
    }
    aot_store_value(RuntimeValue::Set(out.into()))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_null() -> u64 {
    aot_store_value(RuntimeValue::Null)
}

// ============================================================================
// Pretty Printing & Console Output Exports
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn aot_print_value_pretty(handle: u64, mode: i64) -> u64 {
    // FFI trap: `print!` panics when writing to stdout fails (broken pipe).
    ffi_guard(|| {
        let val = unpack_aot_arg(handle);
        let opts = match mode {
            2 => PrettyPrintOptions::compact(),
            3 => PrettyPrintOptions::simple_color(),
            1 => PrettyPrintOptions::default(),
            _ => {
                print!("{}", val.as_string());
                let _ = std::io::stdout().flush();
                return 0;
            }
        };
        let output = pretty_print(&val, &opts);
        print!("{}", output);
        let _ = std::io::stdout().flush();
        0
    })
}

/// Print any Display value, optionally with a trailing newline, then flush
/// stdout.
fn print_line<T: std::fmt::Display>(value: T, newline: bool) {
    if newline {
        println!("{}", value);
    } else {
        print!("{}", value);
    }
    let _ = std::io::stdout().flush();
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_print_i8(value: i8, newline: i64) -> u64 {
    ffi_guard(|| {
        print_line(value, newline != 0);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_print_i16(value: i16, newline: i64) -> u64 {
    ffi_guard(|| {
        print_line(value, newline != 0);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_print_i32(value: i32, newline: i64) -> u64 {
    ffi_guard(|| {
        print_line(value, newline != 0);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_print_u8(value: u8, newline: i64) -> u64 {
    ffi_guard(|| {
        print_line(value, newline != 0);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_print_u16(value: u16, newline: i64) -> u64 {
    ffi_guard(|| {
        print_line(value, newline != 0);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_print_u32(value: u32, newline: i64) -> u64 {
    ffi_guard(|| {
        print_line(value, newline != 0);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_print_f32(value: f32, newline: i64) -> u64 {
    ffi_guard(|| {
        print_line(ShownFloat(value), newline != 0);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_print_f64(value: f64, newline: i64) -> u64 {
    ffi_guard(|| {
        print_line(ShownFloat(value), newline != 0);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_print_str(string_ptr: i64, newline: i64) -> u64 {
    ffi_guard(|| {
        if string_ptr == 0 || !is_readable_ptr_range(string_ptr as *const u8, 1) {
            return 0;
        }
        unsafe {
            let ptr = string_ptr as *const c_char;
            if let Ok(s) = CStr::from_ptr(ptr).to_str() {
                print_line(s, newline != 0);
            }
        }
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_print_null(newline: i64) -> u64 {
    ffi_guard(|| {
        print_line("null", newline != 0);
        0
    })
}

fn parse_hex_color(hex: &str) -> Option<(u8, u8, u8)> {
    // Audit fix: slicing `&hex[0..2]` panics when the string contains
    // multi-byte UTF-8 (char boundary error). Work on raw bytes instead so
    // this is total; non-hex input simply yields None.
    let hex = hex.trim_start_matches('#').as_bytes();
    if hex.len() == 6 {
        let byte = |pair: &[u8]| -> Option<u8> {
            let hi = (pair[0] as char).to_digit(16)?;
            let lo = (pair[1] as char).to_digit(16)?;
            Some((hi * 16 + lo) as u8)
        };
        Some((byte(&hex[0..2])?, byte(&hex[2..4])?, byte(&hex[4..6])?))
    } else if hex.len() == 3 {
        let expand = |digit: u8| -> Option<u8> {
            let d = (digit as char).to_digit(16)?;
            Some((d * 17) as u8)
        };
        Some((expand(hex[0])?, expand(hex[1])?, expand(hex[2])?))
    } else {
        None
    }
}

/// # Safety
/// `values_ptr` must be null or point to at least `values_count` readable
/// `u64` words; a negative count is treated as zero. Only generated code calls
/// this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_print_with_options(
    values_ptr: *const u64,
    values_count: i64,
    options_handle: u64,
) -> u64 {
    // FFI trap: option parsing (hex colors), raw slices, and printing below
    // all have panic paths; keep them off the C ABI.
    ffi_guard(|| aot_print_with_options_impl(values_ptr, values_count, options_handle))
}

/// Print a string value passed by native AOT code. Strings may be raw C-string
/// pointers (literals and simple coalescing results) or runtime handles
/// (dynamically-created values); handle values are formatted while borrowed so
/// printing does not depend on `RuntimeValue::clone` in the generated image.
#[unsafe(no_mangle)]
pub extern "C" fn aot_print_string(value: u64, newline: i64) -> u64 {
    ffi_guard(|| {
        if value >= HANDLE_TAG {
            let c_text = with_text(value, |text| {
                let mut bytes = Vec::new();
                append_c_string_bytes(&mut bytes, text);
                bytes.push(0);
                bytes
            });
            let Some(c_text) = c_text else {
                return 0;
            };
            crate::native_output::aot_print_cstr(c_text.as_ptr().cast(), newline);
            return 0;
        }

        if raw_memory::is_tracked_pointer(value) {
            return crate::native_output::aot_print_u64(value, newline);
        }
        if value >= 0x10000 {
            crate::native_output::aot_print_cstr(value as *const c_char, newline);
        } else if newline != 0 {
            println!();
        }
        0
    })
}

fn append_c_string_bytes(output: &mut Vec<u8>, text: &str) {
    output.reserve(text.len());
    for byte in text.bytes() {
        if byte == 0 {
            output.extend_from_slice(b"\\0");
        } else {
            output.push(byte);
        }
    }
}

/// A printed word without a static type. Null is always a handle here, so a
/// zero word is the number.
fn printed_value(word: u64) -> RuntimeValue {
    if word == 0 {
        RuntimeValue::Int(0)
    } else {
        unpack_aot_arg(word)
    }
}

fn aot_print_with_options_impl(
    values_ptr: *const u64,
    values_count: i64,
    options_handle: u64,
) -> u64 {
    if values_count <= 0 && options_handle == 0 {
        return 0;
    }
    let count = values_count.max(0) as usize;
    if !valid_aot_arg_count(count) {
        return 0;
    }
    let handles = if !values_ptr.is_null() && count > 0 {
        unsafe { std::slice::from_raw_parts(values_ptr, count) }
    } else {
        &[]
    };

    // Check options object (passed explicitly or as the last argument in handles).
    // An object counts as print options only when ALL of its keys are option
    // keys (matching the interpreter's `parse_print_options`); a user data
    // object that happens to carry a `color` field must still print.
    let mut pretty_mode = 0i64;
    let mut sep = " ".to_string();
    let mut end = "\n".to_string();
    let mut file_path: Option<String> = None;
    let mut color: Option<String> = None;
    let mut background: Option<String> = None;
    let mut bold = false;
    let mut italic = false;
    let mut underline = false;
    let mut strikethrough = false;
    let mut flush = false;
    let mut has_options = false;
    let is_print_options_obj = |obj: &RuntimeValue| -> bool {
        matches!(obj, RuntimeValue::Object(map) if !map.is_empty() && map.keys().all(|key| matches!(key.as_str(), "sep" | "end" | "file" | "color" | "background" | "underline" | "bold" | "italic" | "strikethrough" | "pretty" | "flush")))
    };

    let mut check_opts_handle = options_handle;
    if (check_opts_handle == 0 || aot_get_value(check_opts_handle).is_none())
        && let Some(&last_h) = handles.last()
        && let Some(last_val) = aot_get_value(last_h)
        && is_print_options_obj(&last_val)
    {
        check_opts_handle = last_h;
    }

    if let Some(opts_val) = aot_get_value(check_opts_handle)
        && is_print_options_obj(&opts_val)
        && let RuntimeValue::Object(ref opts_obj) = opts_val
    {
        has_options = true;

        if let Some(pv) = opts_obj.get("pretty") {
            pretty_mode = match pv {
                RuntimeValue::Bool(true) => 1,
                RuntimeValue::Int(1) => 1,
                RuntimeValue::String(s) => match s.as_str() {
                    "compact" => 2,
                    "simple" => 3,
                    "full" | "true" => 1,
                    _ => 0,
                },
                _ => 0,
            };
        }
        if let Some(RuntimeValue::String(s)) = opts_obj.get("sep") {
            sep = s.clone();
        }
        if let Some(RuntimeValue::String(s)) = opts_obj.get("end") {
            end = s.clone();
        }
        if let Some(RuntimeValue::String(s)) = opts_obj.get("file") {
            file_path = Some(s.clone());
        }
        if let Some(RuntimeValue::String(s)) = opts_obj.get("color") {
            color = Some(s.clone());
        }
        if let Some(RuntimeValue::String(s)) = opts_obj.get("background") {
            background = Some(s.clone());
        }
        if let Some(RuntimeValue::Bool(b)) = opts_obj.get("bold") {
            bold = *b;
        }
        if let Some(RuntimeValue::Bool(b)) = opts_obj.get("italic") {
            italic = *b;
        }
        if let Some(RuntimeValue::Bool(b)) = opts_obj.get("underline") {
            underline = *b;
        }
        if let Some(RuntimeValue::Bool(b)) = opts_obj.get("strikethrough") {
            strikethrough = *b;
        }
        if let Some(RuntimeValue::Bool(b)) = opts_obj.get("flush") {
            flush = *b;
        }
    }

    let effective_len = if has_options
        && (handles.last() == Some(&check_opts_handle) || handles.last() == Some(&options_handle))
    {
        count.saturating_sub(1)
    } else {
        count
    };

    let pretty_opts = match pretty_mode {
        2 => PrettyPrintOptions::compact(),
        3 => PrettyPrintOptions::simple_color(),
        1 => PrettyPrintOptions::default(),
        _ => PrettyPrintOptions::no_color(),
    };

    // If file output is specified, write to file directly
    if let Some(ref path) = file_path {
        let mut out_str = String::new();
        for (i, &handle) in handles.iter().take(effective_len).enumerate() {
            if i > 0 {
                out_str.push_str(&sep);
            }
            let val = printed_value(handle);
            if pretty_mode > 0 {
                out_str.push_str(&pretty_print(&val, &pretty_opts));
            } else {
                out_str.push_str(&val.as_string());
            }
        }
        out_str.push_str(&end);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = f.write_all(out_str.as_bytes());
        }
        return 0;
    }

    // Build ANSI codes
    let mut codes = Vec::new();
    if bold {
        codes.push("1".to_string());
    }
    if italic {
        codes.push("3".to_string());
    }
    if underline {
        codes.push("4".to_string());
    }
    if strikethrough {
        codes.push("9".to_string());
    }
    if let Some(ref hex) = color
        && let Some((r, g, b)) = parse_hex_color(hex)
    {
        codes.push(format!("38;2;{};{};{}", r, g, b));
    }
    if let Some(ref hex) = background
        && let Some((r, g, b)) = parse_hex_color(hex)
    {
        codes.push(format!("48;2;{};{};{}", r, g, b));
    }

    if !codes.is_empty() {
        // Manual concat: avoid `join` (see note in `as_string`).
        let mut ansi = String::new();
        for (i, code) in codes.iter().enumerate() {
            if i > 0 {
                ansi.push(';');
            }
            ansi.push_str(code);
        }
        print!("\x1b[{}m", ansi);
    }

    for (i, &handle) in handles.iter().take(effective_len).enumerate() {
        if i > 0 {
            print!("{}", sep);
        }
        let val = printed_value(handle);
        if pretty_mode > 0 {
            let formatted = pretty_print(&val, &pretty_opts);
            print!("{}", formatted);
        } else {
            print!("{}", val.as_string());
        }
    }

    if !codes.is_empty() {
        print!("\x1b[0m");
    }

    if !end.is_empty() {
        print!("{}", end);
    }

    if flush || !end.is_empty() {
        let _ = std::io::stdout().flush();
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_free_handle(handle: u64) {
    // Double frees are safe: removing an absent handle is a no-op and the
    // sharded store cannot panic (poisoned locks are recovered).
    aot_remove_value(handle);
}

/// Remove every live handle in `[start, end)`. Returns how many values were
/// actually removed. Bulk counterpart of `aot_free_handle` for backends that
/// release whole allocation regions; unknown ids are silently ignored (no
/// double-free hazard). Deliberately no automatic GC: the backend keeps
/// ownership of handle lifetimes.
///
/// # Safety
/// `start` and `end` are opaque handle ids; any pair is accepted and unknown
/// ids are ignored. Only generated code calls this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_free_range(start: u64, end: u64) -> u64 {
    ffi_guard(|| {
        if end <= start {
            return 0;
        }
        let mut freed = 0u64;
        // One shard lock at a time (never two at once), so this cannot
        // deadlock against the sharded store.
        for shard in HANDLE_SHARDS.iter() {
            let mut map = shard.lock();
            let doomed: Vec<u64> = map
                .values
                .handles()
                .filter(|handle| (start..end).contains(handle))
                .collect();
            let values: Vec<_> = doomed.iter().map(|handle| map.remove(handle)).collect();
            drop(map);
            freed += values.len() as u64;
        }
        freed
    })
}

/// Number of values currently held by the handle store (leak debugging aid).
#[unsafe(no_mangle)]
pub extern "C" fn aot_live_handles() -> u64 {
    HANDLE_SHARDS
        .iter()
        .map(|shard| shard.lock().values.len() as u64)
        .sum::<u64>()
        + instance_slots::count()
}

// ============================================================================
// Sequence / Collection Operations
// ============================================================================

/// The characters of the text that `handle` is, or `None` if it is no string.
pub fn text_length(handle: u64) -> Option<i64> {
    if is_handle_tagged(handle) {
        if immediate::is_immediate(handle) {
            return immediate::text_length(handle).map(|len| len as i64);
        }
        return Some(lock_shard(handle).text_length(handle)? as i64);
    }
    with_checked_string(handle, |text| text.chars().count() as i64)
}

/// `value.len()` and `value.length`. The length of a string is the number of
/// its characters, which are also what an index counts.
#[unsafe(no_mangle)]
pub extern "C" fn aot_length(handle: u64) -> i64 {
    ffi_guard(|| text_length(handle).unwrap_or_else(|| aot_len(handle)))
}

/// `len(value)`. The length of a string is the number of its bytes.
#[unsafe(no_mangle)]
pub extern "C" fn aot_len(handle: u64) -> i64 {
    ffi_guard(|| {
        // Fast path: check runtime handle table first so real handles never
        // trigger raw-pointer probing.
        if handle == 0 {
            return 0;
        }
        if let Some(len) = if_typed(handle, |array| array.len()) {
            return len as i64;
        }
        if is_handle_tagged(handle) {
            return with_value(handle, |val| match val {
                RuntimeValue::Array(v) => v.len() as i64,
                RuntimeValue::Tuple(v) => v.len() as i64,
                RuntimeValue::Set(v) => v.len() as i64,
                RuntimeValue::String(s) => s.len() as i64,
                RuntimeValue::Object(m) => m.len() as i64,
                RuntimeValue::BTreeMap(m) => m.len() as i64,
                RuntimeValue::HashSet(s) => s.len() as i64,
                _ => 0,
            })
            .unwrap_or(0);
        }
        // Raw C-string literal pointer check (safe page-mapped probe).
        if let Some(len) = try_cstr_abi_len(handle) {
            return len as i64;
        }
        // Anything else has no length. The layout of an unknown pointer is never
        // guessed: typed arrays always arrive as handles.
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn len(handle: u64) -> i64 {
    aot_len(handle)
}

#[unsafe(no_mangle)]
pub extern "C" fn length(handle: u64) -> i64 {
    aot_len(handle)
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_capacity(handle: u64) -> i64 {
    with_arg(handle, |val| match val {
        RuntimeValue::Array(v) => v.capacity() as i64,
        RuntimeValue::String(s) => s.capacity() as i64,
        _ => 0,
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_metadata_size(_handle: u64) -> i64 {
    24
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_first(handle: u64) -> u64 {
    aot_store_value(with_arg(handle, |val| match val {
        RuntimeValue::Array(v) => v.first().cloned().unwrap_or(RuntimeValue::Null),
        _ => RuntimeValue::Null,
    }))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_last(handle: u64) -> u64 {
    aot_store_value(with_arg(handle, |val| match val {
        RuntimeValue::Array(v) => v.last().cloned().unwrap_or(RuntimeValue::Null),
        _ => RuntimeValue::Null,
    }))
}

/// # Safety
/// Both arguments are opaque handle ids; out-of-range indexes yield `null`.
/// Only generated code calls this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_get_index(container_handle: u64, index_handle: u64) -> u64 {
    ffi_guard(|| aot_get_index_impl(container_handle, index_handle))
}

/// Error-path helper: invalid index/handle already failed type conversion.
/// Sets the pending exception and returns [`INDEX_ERROR_WORD`].
/// Valid programs that already supply a numeric index never take this path.
#[inline]
pub(crate) fn fail_invalid_index(message: &str) -> u64 {
    replace_current_exception(Some(RuntimeValue::String(message.to_string())));
    INDEX_ERROR_WORD
}

/// Word returned by the index helpers when they fail. The pending exception is
/// the error itself; this word only tells compiled code to look for it.
///
/// An element may legitimately hold the same word, so a caller that sees it
/// must confirm with `aot_has_exception`. The value fits a sign-extended
/// 32-bit immediate, which keeps the check on the hot path to one compare.
pub const INDEX_ERROR_WORD: u64 = -0x5AD0_1DE1_i64 as u64;

/// Error texts shared with the interpreter.
pub const ERR_DIVISION_BY_ZERO: &str = "Division by zero";
pub const ERR_INDEX_OUT_OF_BOUNDS: &str = "index out of bounds";
pub(crate) const ERR_POP_FROM_EMPTY: &str = "Cannot pop from empty array";
pub const ERR_INDEX_NOT_INTEGER: &str = "index must be integer";
pub const ERR_NEGATIVE_INDEX_WRITE: &str = "negative index not supported";
pub const ERR_ELEMENT_NOT_NUMERIC: &str = "array element is not a number";
pub const ERR_NOT_INDEXABLE: &str = "indexing supports array[number], string[number], tuple[number], object[string], instance[string]";
pub const ERR_NOT_INDEX_ASSIGNABLE: &str = "unsupported index set";

/// Read position for `index` in a sequence of `len` elements. Negative indexes
/// count from the end.
fn read_position(index: &RuntimeValue, len: usize) -> Result<usize, &'static str> {
    let index = integer_index(index)?;
    let from_start = if index < 0 {
        index + len as i128
    } else {
        index
    };
    if (0..len as i128).contains(&from_start) {
        Ok(from_start as usize)
    } else {
        Err(ERR_INDEX_OUT_OF_BOUNDS)
    }
}

/// Write position for `index`. Writes neither count from the end nor append.
fn write_position(index: &RuntimeValue, len: usize) -> Result<usize, &'static str> {
    let index = integer_index(index)?;
    if index < 0 {
        Err(ERR_NEGATIVE_INDEX_WRITE)
    } else if index < len as i128 {
        Ok(index as usize)
    } else {
        Err(ERR_INDEX_OUT_OF_BOUNDS)
    }
}

/// The exact integer value of an index. `i128` holds every index type, so no
/// value wraps into range. Integral floats are how untyped numbers arrive.
fn integer_index(index: &RuntimeValue) -> Result<i128, &'static str> {
    match index {
        RuntimeValue::U64(u) => Ok(i128::from(*u)),
        RuntimeValue::Float(_) | RuntimeValue::F64(_) | RuntimeValue::F32(_) => {
            let f = index.as_f64().unwrap_or(f64::NAN);
            if f.fract() == 0.0 {
                // Saturates for huge values, which stay out of bounds.
                Ok(f as i128)
            } else {
                Err(ERR_INDEX_NOT_INTEGER)
            }
        }
        RuntimeValue::Bool(_) => Err(ERR_INDEX_NOT_INTEGER),
        RuntimeValue::I128(n) | RuntimeValue::BigInt(n) => Ok(*n),
        RuntimeValue::U128(n) => Ok(i128::try_from(*n).unwrap_or(i128::MAX)),
        _ => index.as_i64().map(i128::from).ok_or(ERR_INDEX_NOT_INTEGER),
    }
}

/// Read one element. A missing object key reads as null; everything else that
/// has no element is an error.
fn read_index(
    container: &RuntimeValue,
    index: &RuntimeValue,
) -> Result<RuntimeValue, &'static str> {
    match container {
        RuntimeValue::Array(items) | RuntimeValue::Tuple(items) => {
            Ok(items[read_position(index, items.len())?].clone())
        }
        RuntimeValue::String(s) => {
            let len = if s.is_ascii() {
                s.len()
            } else {
                s.chars().count()
            };
            let position = read_position(index, len)?;
            let c = if len == s.len() {
                s.as_bytes().get(position).map(|b| char::from(*b))
            } else {
                s.chars().nth(position)
            };
            // A one-character string: compiled code types `s[i]` as a string.
            c.map(|c| RuntimeValue::String(c.to_string()))
                .ok_or(ERR_INDEX_OUT_OF_BOUNDS)
        }
        RuntimeValue::Object(fields) => Ok(fields
            .get(&index.key_text())
            .cloned()
            .unwrap_or(RuntimeValue::Null)),
        _ => Err(ERR_NOT_INDEXABLE),
    }
}

/// The value of an index word. Null is always a handle, so the word 0 is the
/// integer 0.
pub fn unpack_index(word: u64) -> RuntimeValue {
    if word == 0 {
        return RuntimeValue::Int(0);
    }
    unpack_aot_arg(word)
}

/// An element that was read without the general code.
pub(crate) enum QuickElement {
    /// Text that fits in its handle word.
    Word(u64),
    Value(RuntimeValue),
}

/// `container[index]` for the containers and elements that are read most, with
/// the table locked once. `None` leaves the case to [`read_index`].
pub(crate) fn quick_element(container: u64, index: i64) -> Option<QuickElement> {
    if !is_handle_tagged(container) || immediate::is_immediate(container) {
        return None;
    }
    // Resolve negative indices against the same snapshot used for the read.
    fn position(index: i64, len: usize) -> Option<usize> {
        if index < 0 {
            len.checked_sub(usize::try_from(index.unsigned_abs()).ok()?)
        } else {
            usize::try_from(index).ok()
        }
    }
    let mut shard = lock_shard(container);
    let shard = &mut *shard;
    let entry = shard.values.get_mut(&container)?;
    if let Some(typed) = &mut entry.typed {
        let index = position(index, typed.len())?;
        if let Some(byte) = typed.text_byte(index) {
            return Some(QuickElement::Word(immediate::ascii_string(byte)));
        }
        return typed.get(index).map(QuickElement::Value);
    }
    let element = match &entry.value {
        RuntimeValue::Array(items) | RuntimeValue::Tuple(items) => {
            items.get(position(index, items.len())?)?
        }
        RuntimeValue::String(text) => {
            if index < 0 {
                let index = position(index, shard.text_length(container)?)?;
                let found = shard.char_at(container, index)?;
                return Some(match u8::try_from(found) {
                    Ok(byte @ 1..=127) => QuickElement::Word(immediate::ascii_string(byte)),
                    _ => QuickElement::Value(RuntimeValue::String(found.to_string())),
                });
            }
            let index = usize::try_from(index).ok()?;
            // Known from the last read, without looking for the text again.
            if shard.text.handle == container
                && index < shard.text.ascii
                && let Some(byte @ 1..=127) = text.as_bytes().get(index)
            {
                return Some(QuickElement::Word(immediate::ascii_string(*byte)));
            }
            let found = shard.char_at(container, index)?;
            return Some(match u8::try_from(found) {
                Ok(byte @ 1..=127) => QuickElement::Word(immediate::ascii_string(byte)),
                _ => QuickElement::Value(RuntimeValue::String(found.to_string())),
            });
        }
        _ => return None,
    };
    match element {
        RuntimeValue::String(text) => Some(match immediate::encode_str(text) {
            Some(word) => QuickElement::Word(word),
            None => QuickElement::Value(RuntimeValue::String(text.clone())),
        }),
        RuntimeValue::Null
        | RuntimeValue::Bool(_)
        | RuntimeValue::Char(_)
        | RuntimeValue::Int(_)
        | RuntimeValue::I64(_)
        | RuntimeValue::F64(_)
        // These only count one more owner of the same value.
        | RuntimeValue::Instance(_)
        | RuntimeValue::Array(_) => Some(QuickElement::Value(element.clone())),
        _ => None,
    }
}

/// Whether `handle` is one of the table that names no instance in a slot.
fn is_plain(handle: u64) -> bool {
    is_adesh_runtime_handle(handle)
        && !immediate::is_immediate(handle)
        && !instance_slots::may_be_in_slot(handle)
}

/// `container[key]` of an object, null if there is no such key. `None` if the
/// container is something else.
pub(crate) fn named_element(container: u64, key: &str) -> Option<RuntimeValue> {
    if !is_plain(container) {
        return None;
    }
    let shard = lock_shard(container);
    match &shard.values.get(&container)?.value {
        RuntimeValue::Object(fields) => {
            Some(fields.get(key).cloned().unwrap_or(RuntimeValue::Null))
        }
        _ => None,
    }
}

/// Run `f` on `container[key]` of an object, null if there is no such key. The
/// rules of [`with_value`] apply.
pub(crate) fn with_named_element<R>(
    container: u64,
    key: &str,
    f: impl FnOnce(&RuntimeValue) -> R,
) -> Option<R> {
    if !is_plain(container) {
        return None;
    }
    let shard = lock_shard(container);
    match &shard.values.get(&container)?.value {
        RuntimeValue::Object(fields) => Some(f(fields.get(key).unwrap_or(&RuntimeValue::Null))),
        _ => None,
    }
}

/// `container[key]` of an object, without a copy of either.
pub(crate) fn keyed_element(container: u64, key: u64) -> Option<RuntimeValue> {
    if !is_plain(container) {
        return None;
    }
    let find = |key: &str| named_element(container, key);
    if let Some(key) = immediate::text(key, &mut [0; 8]) {
        return find(key);
    }
    if !is_plain(key) {
        return None;
    }
    // The two may be behind the same lock.
    let key = with_value(key, |key| match key {
        RuntimeValue::String(key) => Some(key.clone()),
        _ => None,
    });
    find(&key??)
}

/// `container[index]` for any container and index.
pub(crate) fn element_at(
    container: u64,
    index: &RuntimeValue,
) -> Result<RuntimeValue, &'static str> {
    with_arg(container, |container| read_index(container, index))
}

fn aot_get_index_impl(container_handle: u64, index_handle: u64) -> u64 {
    if raw_memory::is_tracked_pointer(container_handle) {
        let index = match unpack_index(index_handle) {
            RuntimeValue::Int(index) => index,
            other => other.as_i64().unwrap_or(i64::MIN),
        };
        let loaded = raw_memory::aot_pointer_load(container_handle, index);
        if loaded == INDEX_ERROR_WORD {
            return loaded;
        }
        return aot_store_value(RuntimeValue::Int(loaded as i64));
    }
    if let Some(element) = keyed_element(container_handle, index_handle) {
        return aot_store_value(element);
    }
    let index = unpack_index(index_handle);
    if let RuntimeValue::Int(index) = index
        && let Some(item) = quick_element(container_handle, index)
    {
        return match item {
            QuickElement::Word(word) => word,
            QuickElement::Value(value) => aot_store_value(value),
        };
    }
    match with_arg(container_handle, |container| read_index(container, &index)) {
        Ok(element) => aot_store_value(element),
        Err(message) => fail_invalid_index(message),
    }
}

/// Mirror the interpreter's array-literal element unification: a numeric-only
/// array containing fractional values stores every element as the chosen
/// float width, so `typeof(arr[i])` agrees across backends.
fn unify_float_array_elements(items: &mut [RuntimeValue]) {
    match array_numeric_type(items) {
        "f32" => {
            for v in items.iter_mut() {
                if let Some(n) = v.as_f64() {
                    *v = RuntimeValue::F32(n as f32);
                }
            }
        }
        "f64" => {
            for v in items.iter_mut() {
                if !matches!(v, RuntimeValue::Float(_) | RuntimeValue::F64(_))
                    && let Some(n) = v.as_f64()
                {
                    *v = RuntimeValue::Float(n);
                }
            }
        }
        _ => {}
    }
}

/// Same as [`aot_get_index`]; kept for generated code that names it.
///
/// # Safety
/// The arguments are opaque handle ids. Only generated code calls this.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_get_index_handle(container_handle: u64, index_handle: u64) -> u64 {
    ffi_guard(|| aot_get_index_impl(container_handle, index_handle))
}

/// # Safety
/// The arguments are opaque handle ids; non-container targets are a no-op.
/// Only generated code calls this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_set_index(
    container_handle: u64,
    index_handle: u64,
    val_handle: u64,
) -> u64 {
    ffi_guard(|| aot_set_index_impl(container_handle, index_handle, val_handle))
}

fn aot_set_index_impl(container_handle: u64, index_handle: u64, val_handle: u64) -> u64 {
    if raw_memory::is_tracked_pointer(container_handle) {
        let index = match unpack_index(index_handle) {
            RuntimeValue::Int(index) => index,
            other => other.as_i64().unwrap_or(i64::MIN),
        };
        let value = stored_value(val_handle);
        let Some(value) = value.as_i64() else {
            return fail_invalid_index("pointer store requires a number");
        };
        let stored = raw_memory::aot_pointer_store(container_handle, index, value);
        if stored == INDEX_ERROR_WORD {
            return stored;
        }
        return container_handle;
    }
    set_index_value(
        container_handle,
        &unpack_index(index_handle),
        stored_value(val_handle),
    )
}

fn set_index_value(container_handle: u64, index: &RuntimeValue, val: RuntimeValue) -> u64 {
    let mut val = Some(val);
    let mut write = |container: &mut RuntimeValue| write_index(container, index, &mut val);
    if let Some(outcome) = with_value_mut(container_handle, &mut write) {
        // The replaced element is dropped here, after the lock.
        return match outcome {
            Ok(_replaced) => container_handle,
            Err(message) => fail_invalid_index(&message),
        };
    }
    let mut container = unpack_aot_arg(container_handle);
    match write(&mut container) {
        Ok(_) => aot_store_value(container),
        Err(message) => fail_invalid_index(&message),
    }
}

/// Store one element and return the one it replaced. After an error `val`
/// still holds the element.
fn write_index(
    container: &mut RuntimeValue,
    index: &RuntimeValue,
    val: &mut Option<RuntimeValue>,
) -> Result<Option<RuntimeValue>, std::borrow::Cow<'static, str>> {
    match container {
        RuntimeValue::Array(items) => {
            let position = write_position(index, items.len())?;
            if let Some(held) = val.as_ref()
                && let Some(ty) = violated_element_type(items, position, held)
            {
                return Err(format!("{} out of range for {ty}", held.as_string()).into());
            }
            let val = val.take().unwrap_or(RuntimeValue::Null);
            Ok(Some(core::mem::replace(&mut items[position], val)))
        }
        RuntimeValue::Object(fields) => {
            let val = val.take().unwrap_or(RuntimeValue::Null);
            // Most writes go to a key that is there already.
            if let RuntimeValue::String(key) = index
                && let Some(field) = fields.get_mut(key)
            {
                return Ok(Some(core::mem::replace(field, val)));
            }
            Ok(fields.insert(index.key_text(), val))
        }
        _ => Err(ERR_NOT_INDEX_ASSIGNABLE.into()),
    }
}

/// Fast-path raw `i64` index read that returns unboxed scalar payloads
/// (ints / bools / float IEEE bits) for Adesh Native / AOT lowering.
///
/// # Safety
/// `container_handle` is an opaque runtime handle or raw buffer pointer.
/// Only generated code calls this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_get_index_i64_unboxed(container_handle: u64, idx: i64) -> u64 {
    ffi_guard(|| {
        if let Some(item) = quick_element(container_handle, idx) {
            return match item {
                QuickElement::Word(word) => word,
                QuickElement::Value(value) => runtime_value_to_raw_or_handle(value),
            };
        }
        // Bounds and sign are decided in one place; see `read_index`.
        match with_arg(container_handle, |container| {
            read_index(container, &RuntimeValue::Int(idx))
        }) {
            Ok(element) => runtime_value_to_raw_or_handle(element),
            Err(message) => fail_invalid_index(message),
        }
    })
}

/// Element read for a container of statically known `f64` elements. Returns
/// `f64` bits whatever width the element is stored in: `[1.5, 2.5]` keeps its
/// elements as `f32` because they are exact at that width.
#[unsafe(no_mangle)]
pub extern "C" fn aot_get_index_f64_bits(container_handle: u64, idx: i64) -> u64 {
    get_index_float(container_handle, idx, f64::to_bits)
}

/// As [`aot_get_index_f64_bits`], for statically known `f32` elements.
#[unsafe(no_mangle)]
pub extern "C" fn aot_get_index_f32_bits(container_handle: u64, idx: i64) -> u64 {
    get_index_float(container_handle, idx, |v| u64::from((v as f32).to_bits()))
}

fn get_index_float(container_handle: u64, idx: i64, bits: fn(f64) -> u64) -> u64 {
    let element = with_arg(container_handle, |container| {
        read_index(container, &RuntimeValue::Int(idx)).map(|element| element.as_f64())
    });
    match element {
        Ok(Some(value)) => bits(value),
        Ok(None) => fail_invalid_index(ERR_ELEMENT_NOT_NUMERIC),
        Err(message) => fail_invalid_index(message),
    }
}

/// Low and high words of a 128-bit integer. A raw word that is not a handle
/// is the low half already; the high half is then zero or a sign extension.
fn wide_halves(word: u64, signed: bool) -> (u64, u64) {
    if !is_handle_tagged(word) && !immediate::is_immediate(word) {
        let hi = if signed {
            ((word as i64) >> 63) as u64
        } else {
            0
        };
        return (word, hi);
    }
    with_arg(word, |value| match value {
        RuntimeValue::U128(n) => (*n as u64, (*n >> 64) as u64),
        RuntimeValue::I128(n) | RuntimeValue::BigInt(n) => {
            let bits = *n as u128;
            (bits as u64, (bits >> 64) as u64)
        }
        other => {
            let lo = other.as_i64().unwrap_or(0) as u64;
            let hi = if signed {
                ((lo as i64) >> 63) as u64
            } else {
                0
            };
            (lo, hi)
        }
    })
}

/// Raise `integer overflow` when a 128-bit add or subtract leaves its type.
/// `op` is 0 for add and 1 for subtract. `signed` is nonzero for `i128`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_check_wide_arith(
    llo: u64,
    lhi: u64,
    rlo: u64,
    rhi: u64,
    op: u64,
    signed: u64,
) -> u64 {
    let left = ((lhi as u128) << 64) | llo as u128;
    let right = ((rhi as u128) << 64) | rlo as u128;
    let overflow = if signed != 0 {
        let left = left as i128;
        let right = right as i128;
        if op == 0 {
            left.checked_add(right).is_none()
        } else {
            left.checked_sub(right).is_none()
        }
    } else if op == 0 {
        left.checked_add(right).is_none()
    } else {
        left.checked_sub(right).is_none()
    };
    if overflow {
        fail_invalid_index("integer overflow")
    } else {
        0
    }
}

/// Low 64 bits of a 128-bit integer, including one read back from an array.
#[unsafe(no_mangle)]
pub extern "C" fn aot_wide_lo(word: u64) -> u64 {
    wide_halves(word, false).0
}

/// High 64 bits of a 128-bit integer. `signed` is nonzero for `i128`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_wide_hi(word: u64, signed: u64) -> u64 {
    wide_halves(word, signed != 0).1
}

/// Unbox a number whose static type is `f64`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_unbox_f64_bits(handle: u64) -> u64 {
    with_arg(handle, RuntimeValue::as_f64)
        .unwrap_or(0.0)
        .to_bits()
}

/// Unbox a number whose static type is `f32`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_unbox_f32_bits(handle: u64) -> u64 {
    let value = with_arg(handle, RuntimeValue::as_f64).unwrap_or(0.0);
    u64::from((value as f32).to_bits())
}

/// Give an array literal the element type of its declaration (`let a: [u8]`).
///
/// An element that does not fit raises an exception, as in the interpreter,
/// and yields [`INDEX_ERROR_WORD`].
///
/// # Safety
/// `type_name` must be null, a runtime handle or a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_array_to_dynamic(array: u64, type_name: u64) -> u64 {
    let element_type = text_argument(type_name).unwrap_or_default();
    if if_typed(array, |typed| typed.retype(&element_type)) == Some(true) {
        return array;
    }
    let is_converted = with_value(array, |value| match value {
        RuntimeValue::Array(items) => items.iter().all(|item| has_type(item, &element_type)),
        _ => false,
    });
    if is_converted == Some(true) {
        return array;
    }
    let RuntimeValue::Array(mut items) = unpack_aot_arg(array) else {
        return array;
    };
    for item in &mut items {
        match coerce_element(item, &element_type) {
            Some(value) => *item = value,
            None => {
                return fail_invalid_index(&format!("value is out of range for {element_type}"));
            }
        }
    }
    aot_store_value(RuntimeValue::Array(items))
}

/// Name of a fixed-width integer type narrower than 64 bits.
fn narrow_int_type(value: &RuntimeValue) -> Option<&'static str> {
    Some(match value {
        RuntimeValue::U8(_) => "u8",
        RuntimeValue::U16(_) => "u16",
        RuntimeValue::U32(_) => "u32",
        RuntimeValue::I8(_) => "i8",
        RuntimeValue::I16(_) => "i16",
        RuntimeValue::I32(_) => "i32",
        _ => return None,
    })
}

/// The element type of `items` when storing `val` at `position` breaks it.
///
/// An array has no type of its own here, so a narrow element type is one that
/// every element has. Typed code reads such elements at that width and would
/// see a different number.
fn violated_element_type(
    items: &[RuntimeValue],
    position: usize,
    val: &RuntimeValue,
) -> Option<&'static str> {
    let ty = narrow_int_type(&items[position])?;
    let is_integer = !matches!(val, RuntimeValue::Bool(_)) && integer_index(val).is_ok();
    (is_integer
        && coerce_element(val, ty).is_none()
        && items.iter().all(|item| narrow_int_type(item) == Some(ty)))
    .then_some(ty)
}

/// Whether `coerce_element` would return `value` as it is.
fn has_type(value: &RuntimeValue, ty: &str) -> bool {
    match ty {
        "u8" => matches!(value, RuntimeValue::U8(_)),
        "u16" => matches!(value, RuntimeValue::U16(_)),
        "u32" => matches!(value, RuntimeValue::U32(_)),
        "u64" => matches!(value, RuntimeValue::U64(_)),
        "i8" => matches!(value, RuntimeValue::I8(_)),
        "i16" => matches!(value, RuntimeValue::I16(_)),
        "i32" => matches!(value, RuntimeValue::I32(_)),
        "i64" => matches!(value, RuntimeValue::I64(_)),
        "f32" => matches!(value, RuntimeValue::F32(_)),
        "f64" => matches!(value, RuntimeValue::F64(_)),
        _ => true,
    }
}

/// `value` as element type `ty`, or `None` when it cannot be represented.
fn coerce_element(value: &RuntimeValue, ty: &str) -> Option<RuntimeValue> {
    let int = || match value {
        RuntimeValue::Float(_) | RuntimeValue::F64(_) | RuntimeValue::F32(_) => None,
        _ => integer_index(value).ok(),
    };
    Some(match ty {
        "u8" => RuntimeValue::U8(int()?.try_into().ok()?),
        "u16" => RuntimeValue::U16(int()?.try_into().ok()?),
        "u32" => RuntimeValue::U32(int()?.try_into().ok()?),
        "u64" => RuntimeValue::U64(int()?.try_into().ok()?),
        "i8" => RuntimeValue::I8(int()?.try_into().ok()?),
        "i16" => RuntimeValue::I16(int()?.try_into().ok()?),
        "i32" => RuntimeValue::I32(int()?.try_into().ok()?),
        "i64" => RuntimeValue::I64(int()?.try_into().ok()?),
        "f32" => RuntimeValue::F32(value.as_f64()? as f32),
        "f64" => RuntimeValue::F64(value.as_f64()?),
        // The type checker has already accepted every other element.
        _ => value.clone(),
    })
}

/// Integers beyond 64 bits. AOT executables hold them in 128 bits and stop with
/// a message when a value needs more, instead of continuing with a wrong one.
fn wide_int_limit() -> ! {
    eprintln!("panic: integer exceeds the 128-bit range of compiled programs");
    std::process::exit(101);
}

/// Low 64 bits of a decimal integer, including values past `i128`.
fn wide_bigint_low64(text: &str) -> u64 {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let mut acc = 0u64;
    for byte in digits.bytes() {
        if byte.is_ascii_digit() {
            acc = acc.wrapping_mul(10).wrapping_add(u64::from(byte - b'0'));
        }
    }
    if negative { acc.wrapping_neg() } else { acc }
}

fn decimal_integer(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

fn wide_int(handle: u64) -> i128 {
    match unpack_aot_arg(handle) {
        RuntimeValue::WideBigInt(_) => wide_int_limit(),
        RuntimeValue::Bool(b) => i128::from(b),
        // Truncates like the JIT's conversion.
        value => match value.as_f64() {
            Some(f)
                if matches!(
                    value,
                    RuntimeValue::Float(_) | RuntimeValue::F64(_) | RuntimeValue::F32(_)
                ) =>
            {
                f as i128
            }
            _ => integer_index(&value).unwrap_or(0),
        },
    }
}

fn wide_int_result(value: Option<i128>) -> u64 {
    let value = value.unwrap_or_else(|| wide_int_limit());
    aot_store_value(RuntimeValue::BigInt(value))
}

/// # Safety
/// `digits` must be null or point to a NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_bigint_from_str(digits: *const c_char) -> u64 {
    if digits.is_null() {
        return aot_store_value(RuntimeValue::BigInt(0));
    }
    // SAFETY: the caller passes a NUL-terminated literal.
    let text = unsafe { std::ffi::CStr::from_ptr(digits) };
    let text = text.to_str().unwrap_or("").trim();
    if let Ok(parsed) = text.parse::<i128>() {
        return aot_store_value(RuntimeValue::BigInt(parsed));
    }
    // Keep the digits so `2^128 n as f64` can convert. Arithmetic past 128
    // bits still stops in `wide_int`.
    if decimal_integer(text) {
        return aot_store_value(RuntimeValue::WideBigInt(text.to_string()));
    }
    wide_int_limit()
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_bigint_add(lhs: u64, rhs: u64) -> u64 {
    wide_int_result(wide_int(lhs).checked_add(wide_int(rhs)))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_bigint_sub(lhs: u64, rhs: u64) -> u64 {
    wide_int_result(wide_int(lhs).checked_sub(wide_int(rhs)))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_bigint_mul(lhs: u64, rhs: u64) -> u64 {
    wide_int_result(wide_int(lhs).checked_mul(wide_int(rhs)))
}

fn wide_int_divisor(handle: u64, operation: &str) -> i128 {
    let divisor = wide_int(handle);
    if divisor == 0 {
        eprintln!("Runtime error: BigInt {operation} by zero");
        std::process::exit(1);
    }
    divisor
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_bigint_div(lhs: u64, rhs: u64) -> u64 {
    wide_int_result(wide_int(lhs).checked_div(wide_int_divisor(rhs, "division")))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_bigint_mod(lhs: u64, rhs: u64) -> u64 {
    wide_int_result(wide_int(lhs).checked_rem(wide_int_divisor(rhs, "modulo")))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_bigint_neg(value: u64) -> u64 {
    wide_int_result(wide_int(value).checked_neg())
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_bigint_cmp(lhs: u64, rhs: u64) -> i64 {
    wide_int(lhs).cmp(&wide_int(rhs)) as i64
}

/// Fast-path raw `i64` index write for Adesh Native / AOT lowering.
///
/// # Safety
/// Handles are opaque ids owned by the runtime slab. Only generated code
/// calls this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_set_index_i64(
    container_handle: u64,
    idx: i64,
    val_handle: u64,
) -> u64 {
    ffi_guard(|| {
        set_index_value(
            container_handle,
            &RuntimeValue::Int(idx),
            stored_value(val_handle),
        )
    })
}

// ============================================================================
// ARC / Reference Counting Runtime
// ============================================================================

// Weak-ref protocol (audit fix):
// * `adesh_rt_weak_new`     — increments the weak count of an existing block.
// * `adesh_rt_weak_upgrade` — CAS-increments `strong` ONLY while it is still
//   positive; returns 0 for dead blocks, so a dangling weak ref can never
//   resurrect a freed value.
// * `adesh_rt_arc_drop`     — on the last strong ref, moves the payload out
//   (running its destructor) and marks the block dead. The block itself
//   stays in the map while weak refs remain, then
// * `adesh_rt_weak_drop`    — on the last weak ref of a dead block, removes
//   the block from the map.

struct ArcControlBlock {
    strong: AtomicI64,
    weak: AtomicI64,
    // RuntimeMutex<Option<..>> lets the last strong drop move the payload out while
    // weak refs still point at the block; a dead block reads back as None.
    value: RuntimeMutex<Option<RuntimeValue>>,
}

static ARC_MAP: RuntimeMutex<BTreeMap<u64, Arc<ArcControlBlock>>> =
    RuntimeMutex::new(BTreeMap::new());
static ARC_COUNTER: AtomicU64 = AtomicU64::new(0x8000_0000_0000_0001);

#[inline]
fn is_arc_handle(handle: u64) -> bool {
    (handle & HANDLE_TAG_MASK) == 0x8000_0000_0000_0000
}

/// Public predicate for backends that release closure captures.
#[inline]
pub fn is_arc_handle_public(handle: u64) -> bool {
    is_arc_handle(handle)
}

pub(crate) fn arc_get_runtime_value(handle: u64) -> Option<RuntimeValue> {
    if !is_arc_handle(handle) {
        return None;
    }
    let block = get_arc_map().get(&handle).cloned()?;
    let guard = block.value.lock();
    guard.clone()
}

/// Change the value of a shared handle in place.
pub(crate) fn arc_with_value_mut<R>(
    handle: u64,
    change: impl FnOnce(&mut RuntimeValue) -> R,
) -> Option<R> {
    if !is_arc_handle(handle) {
        return None;
    }
    let block = get_arc_map().get(&handle).cloned()?;
    let mut value = block.value.lock();
    value.as_mut().map(change)
}

fn arc_set_object_field(handle: u64, field: &str, value: RuntimeValue) -> Result<(), RuntimeValue> {
    if !is_arc_handle(handle) {
        return Err(value);
    }
    let map = get_arc_map();
    let Some(block) = map.get(&handle) else {
        return Err(value);
    };
    let mut guard = block.value.lock();
    if let Some(RuntimeValue::Object(obj)) = guard.as_mut() {
        let old = if let Some(slot) = obj.get_mut(field) {
            Some(core::mem::replace(slot, value))
        } else {
            obj.insert(field.to_string(), value)
        };
        drop(guard);
        drop(map);
        drop(old);
        Ok(())
    } else {
        Err(value)
    }
}

fn get_arc_map() -> RuntimeMutexGuard<'static, BTreeMap<u64, Arc<ArcControlBlock>>> {
    ARC_MAP.lock()
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_arc_new(val_handle: u64) -> u64 {
    ffi_guard(|| {
        let val = unpack_aot_arg(val_handle);
        let block = Arc::new(ArcControlBlock {
            strong: AtomicI64::new(1),
            weak: AtomicI64::new(0),
            value: RuntimeMutex::new(Some(val)),
        });
        let Ok(id) = ARC_COUNTER.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| {
            is_arc_handle(id).then(|| id + 1)
        }) else {
            return 0;
        };
        get_arc_map().insert(id, block);
        id
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_arc_clone(handle: u64) -> u64 {
    ffi_guard(|| {
        let map = get_arc_map();
        if let Some(block) = map.get(&handle) {
            // Never revive a dead block (strong == 0): its payload is gone.
            let mut cur = block.strong.load(Ordering::SeqCst);
            while cur > 0 {
                let Some(next) = cur.checked_add(1) else {
                    // Refuse silent saturation at i64::MAX (would lose a count).
                    return 0;
                };
                match block.strong.compare_exchange_weak(
                    cur,
                    next,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(_) => return handle,
                    Err(actual) => cur = actual,
                }
            }
        }
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_arc_drop(handle: u64) -> u64 {
    ffi_guard(|| {
        let dropped_value: Option<RuntimeValue> = {
            let mut map = get_arc_map();
            let block = match map.get(&handle) {
                Some(block) => Arc::clone(block),
                None => return 0,
            };
            let mut cur = block.strong.load(Ordering::SeqCst);
            let prev = loop {
                if cur <= 0 {
                    // Double drop of a dead block: leave count at 0 without ever going negative.
                    return 0;
                }
                match block.strong.compare_exchange_weak(
                    cur,
                    cur - 1,
                    Ordering::SeqCst,
                    Ordering::SeqCst,
                ) {
                    Ok(p) => break p,
                    Err(actual) => cur = actual,
                }
            };
            if prev > 1 {
                return 0; // at least one strong reference remains
            }
            // prev == 1: the last strong reference is gone. Move the payload out so
            // weak holders can never observe or resurrect it...
            let taken = block.value.lock().take();
            // ...but keep the (now dead) block in the map while weak refs remain, so
            // they can distinguish "dead, upgrade fails" from "unknown id".
            if block.weak.load(Ordering::SeqCst) <= 0 {
                map.remove(&handle);
            }
            taken
        };
        // Drop any payload outside `ARC_MAP` lock to prevent reentrancy deadlocks.
        drop(dropped_value);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_arc_get(handle: u64) -> u64 {
    ffi_guard(|| {
        let block = {
            let map = get_arc_map();
            map.get(&handle).cloned()
        };
        let value = block.and_then(|b| b.value.lock().clone());
        match value {
            Some(v) => aot_store_value(v),
            None => aot_store_value(RuntimeValue::Null),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_arc_set(handle: u64, val_handle: u64) -> u64 {
    ffi_guard(|| {
        let value = unpack_aot_arg(val_handle);
        let map = get_arc_map();
        let Some(block) = map.get(&handle) else {
            return 0;
        };
        if block.strong.load(Ordering::SeqCst) <= 0 {
            return 0;
        }
        let mut guard = block.value.lock();
        let old = guard.replace(value);
        drop(guard);
        drop(map);
        drop(old);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_arc_strong_count(handle: u64) -> i64 {
    ffi_guard(|| {
        let map = get_arc_map();
        map.get(&handle)
            .map(|block| block.strong.load(Ordering::SeqCst))
            .unwrap_or(0)
    })
}

/// Entries are contiguous until the first wrap, then split at capacity.
/// Ignore stale storage outside the logical ring, including after a pop.
fn live_ring_slots(len: usize, head: usize, count: usize) -> impl Iterator<Item = usize> {
    (head..len).chain(0..head.min(len)).take(count)
}

fn runtime_value_nested_arc_handles(value: &RuntimeValue, out: &mut Vec<u64>) {
    match value {
        RuntimeValue::Object(map) | RuntimeValue::BTreeMap(map) => {
            for v in map.values() {
                runtime_value_nested_arc_handles(v, out);
            }
        }
        RuntimeValue::Array(items) | RuntimeValue::Tuple(items) | RuntimeValue::Set(items) => {
            for v in items {
                runtime_value_nested_arc_handles(v, out);
            }
        }
        RuntimeValue::VecDeque(items) => {
            for v in items {
                runtime_value_nested_arc_handles(v, out);
            }
        }
        RuntimeValue::RingBuffer {
            buffer,
            head,
            count,
            ..
        } => {
            for i in live_ring_slots(buffer.len(), *head, *count) {
                runtime_value_nested_arc_handles(&buffer[i], out);
            }
        }
        RuntimeValue::BinaryHeap(heap) => {
            for entry in heap {
                runtime_value_nested_arc_handles(&entry.0, out);
            }
        }
        RuntimeValue::PriorityQueue(queue) => {
            for entry in queue {
                runtime_value_nested_arc_handles(&entry.item, out);
            }
        }
        RuntimeValue::Enum(variant) => {
            if let Some(payload) = variant.payload() {
                runtime_value_nested_arc_handles(payload, out);
            }
        }
        RuntimeValue::ArcCell(cell) => {
            if let Some(edge) = cell.strong_edge() {
                out.push(edge);
            }
        }
        RuntimeValue::Ref(inner) => runtime_value_nested_arc_handles(inner, out),
        RuntimeValue::Int(n) if *n > 0 && is_arc_handle(*n as u64) => out.push(*n as u64),
        RuntimeValue::U64(n) if is_arc_handle(*n) => out.push(*n),
        RuntimeValue::I64(n) if *n > 0 && is_arc_handle(*n as u64) => out.push(*n as u64),
        _ => {}
    }
}

fn arc_edges(map: &BTreeMap<u64, Arc<ArcControlBlock>>, handle: u64) -> Vec<u64> {
    let mut edges = Vec::new();
    let Some(block) = map.get(&handle) else {
        return edges;
    };
    if block.strong.load(Ordering::SeqCst) > 0
        && let Some(value) = block.value.lock().as_ref()
    {
        runtime_value_nested_arc_handles(value, &mut edges);
    }
    edges
}

fn arc_detect_cycle_inner(handle: u64) -> bool {
    arc_reaches(&get_arc_map(), handle, handle)
}

/// Test reachability along at least one edge, using a visited set to bound cycles.
fn arc_reaches(map: &BTreeMap<u64, Arc<ArcControlBlock>>, start: u64, target: u64) -> bool {
    if !is_arc_handle(start) || !is_arc_handle(target) {
        return false;
    }
    let mut stack = vec![start];
    let mut visited = std::collections::BTreeSet::new();
    while let Some(cur) = stack.pop() {
        if !visited.insert(cur) {
            continue;
        }
        for n in arc_edges(map, cur) {
            if n == target {
                return true;
            }
            if !visited.contains(&n) {
                stack.push(n);
            }
        }
    }
    false
}

/// Returns 1 if `handle` can reach itself through nested Shared handle edges
/// stored inside Object/Array payloads (strong reference cycle).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_arc_detect_cycle(handle: u64) -> i64 {
    ffi_guard(|| i64::from(arc_detect_cycle_inner(handle)))
}

/// Break strong cycle edges reachable from `handle` by nulling nested
/// Shared-handle fields that point at `handle` (back-edges). Returns edges cleared.
/// Does not invent a GC — only severs explicit handle edges in payloads.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_arc_break_cycle(handle: u64) -> i64 {
    ffi_guard(|| {
        // An ARC cell can be the last owner. Its destructor re-enters the
        // registry, so queue it before taking either lock (also on unwind).
        let mut retired = Vec::new();
        let map = get_arc_map();
        let Some(block) = map.get(&handle) else {
            return 0;
        };
        let cyclic_edges: std::collections::BTreeSet<_> = arc_edges(&map, handle)
            .into_iter()
            .filter(|edge| *edge == handle || arc_reaches(&map, *edge, handle))
            .collect();
        if cyclic_edges.is_empty() {
            return 0;
        }
        let mut broken = 0i64;
        fn edge_handle(v: &RuntimeValue) -> Option<u64> {
            match v {
                RuntimeValue::ArcCell(cell) => cell.strong_edge(),
                RuntimeValue::Int(n) if *n > 0 && is_arc_handle(*n as u64) => Some(*n as u64),
                RuntimeValue::U64(n) if is_arc_handle(*n) => Some(*n),
                RuntimeValue::I64(n) if *n > 0 && is_arc_handle(*n as u64) => Some(*n as u64),
                _ => None,
            }
        }
        fn scrub(
            value: &mut RuntimeValue,
            cyclic_edges: &std::collections::BTreeSet<u64>,
            broken: &mut i64,
            retired: &mut Vec<RuntimeValue>,
        ) {
            if let Some(handle) = edge_handle(value) {
                if cyclic_edges.contains(&handle) {
                    if matches!(value, RuntimeValue::ArcCell(_)) {
                        retired.push(std::mem::replace(value, RuntimeValue::Null));
                    } else {
                        *value = RuntimeValue::Null;
                    }
                    *broken += 1;
                }
                return;
            }
            match value {
                RuntimeValue::Object(map) | RuntimeValue::BTreeMap(map) => {
                    for v in map.values_mut() {
                        scrub(v, cyclic_edges, broken, retired);
                    }
                }
                RuntimeValue::Array(items)
                | RuntimeValue::Tuple(items)
                | RuntimeValue::Set(items) => {
                    for v in items.iter_mut() {
                        scrub(v, cyclic_edges, broken, retired);
                    }
                }
                RuntimeValue::VecDeque(items) => {
                    for v in items.iter_mut() {
                        scrub(v, cyclic_edges, broken, retired);
                    }
                }
                RuntimeValue::RingBuffer {
                    buffer,
                    head,
                    count,
                    ..
                } => {
                    for i in live_ring_slots(buffer.len(), *head, *count) {
                        scrub(&mut buffer[i], cyclic_edges, broken, retired);
                    }
                }
                RuntimeValue::BinaryHeap(heap) => {
                    // Nulling an edge can change ordering. Rebuild in linear time.
                    let mut entries = std::mem::take(heap).into_vec();
                    for entry in &mut entries {
                        scrub(&mut entry.0, cyclic_edges, broken, retired);
                    }
                    *heap = entries.into();
                }
                RuntimeValue::PriorityQueue(queue) => {
                    let mut entries = std::mem::take(queue).into_vec();
                    for entry in &mut entries {
                        scrub(&mut entry.item, cyclic_edges, broken, retired);
                    }
                    *queue = entries.into();
                }
                RuntimeValue::Enum(variant) => {
                    if let Some(payload) = enum_value::EnumValue::payload_mut(variant) {
                        scrub(payload, cyclic_edges, broken, retired);
                    }
                }
                RuntimeValue::Ref(inner) => scrub(inner, cyclic_edges, broken, retired),
                _ => {}
            }
        }
        if let Some(payload) = block.value.lock().as_mut() {
            scrub(payload, &cyclic_edges, &mut broken, &mut retired);
        }
        drop(map);
        drop(retired);
        broken
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_arc_weak_count(handle: u64) -> i64 {
    ffi_guard(|| {
        let map = get_arc_map();
        map.get(&handle)
            .map(|block| block.weak.load(Ordering::SeqCst))
            .unwrap_or(0)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_weak_new(handle: u64) -> u64 {
    ffi_guard(|| {
        let map = get_arc_map();
        match map.get(&handle) {
            Some(block) => {
                if block.strong.load(Ordering::SeqCst) <= 0 {
                    return 0;
                }
                let mut cur = block.weak.load(Ordering::SeqCst);
                loop {
                    let next = if cur < 0 {
                        1
                    } else {
                        match cur.checked_add(1) {
                            Some(n) => n,
                            None => return 0,
                        }
                    };
                    match block.weak.compare_exchange_weak(
                        cur,
                        next,
                        Ordering::SeqCst,
                        Ordering::SeqCst,
                    ) {
                        Ok(_) => return handle,
                        Err(actual) => cur = actual,
                    }
                }
            }
            None => 0,
        }
    })
}

/// Clone an existing weak handle (even if its strong count already dropped to
/// zero) so copying a `Weak` variable bumps `weak` rather than double-dropping.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_weak_clone(handle: u64) -> u64 {
    ffi_guard(|| {
        let map = get_arc_map();
        let Some(block) = map.get(&handle) else {
            return 0;
        };
        let mut cur = block.weak.load(Ordering::SeqCst);
        while cur > 0 {
            let Some(next) = cur.checked_add(1) else {
                return 0;
            };
            match block
                .weak
                .compare_exchange_weak(cur, next, Ordering::SeqCst, Ordering::SeqCst)
            {
                Ok(_) => return handle,
                Err(actual) => cur = actual,
            }
        }
        0
    })
}

/// Try to promote a weak reference back to a strong one. Returns the strong
/// id on success, or 0 if the block is dead (its strong count already hit
/// zero) or unknown. A successful upgrade bumps `strong` by one.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_weak_upgrade(handle: u64) -> u64 {
    ffi_guard(|| {
        let map = get_arc_map();
        let Some(block) = map.get(&handle) else {
            return 0;
        };
        loop {
            let current = block.strong.load(Ordering::SeqCst);
            if current <= 0 {
                return 0; // dead block: the payload has already been moved out
            }
            let Some(next) = current.checked_add(1) else {
                return 0;
            };
            if block
                .strong
                .compare_exchange(current, next, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                return handle;
            }
            // Lost the race with another clone/drop; retry with the fresh count.
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_weak_drop(handle: u64) -> u64 {
    ffi_guard(|| {
        let mut map = get_arc_map();
        let block = match map.get(&handle) {
            Some(block) => Arc::clone(block),
            None => return 0,
        };
        let prev = block.weak.fetch_sub(1, Ordering::SeqCst);
        if prev <= 0 {
            block.weak.store(0, Ordering::SeqCst);
            return 0;
        }
        if prev == 1 && block.strong.load(Ordering::SeqCst) <= 0 {
            map.remove(&handle);
        }
        0
    })
}

// ============================================================================
// Memory Tracking / Heap Guard
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
enum TrackedKind {
    Scope,
    /// Memory from `alloc`. Only these blocks are raw pointers.
    Raw,
    Closure,
    Enum,
}

#[derive(Clone, Copy)]
struct TrackedAllocation {
    scope_token: u64,
    size: usize,
    /// Width of one element. `alloc` and `alloc<u8>` use 1.
    elem_size: usize,
    kind: TrackedKind,
    /// OS thread key from `thread_key()` — never `std::thread::ThreadId`
    /// (that path needs Rust TLS, which freestanding Mach-O lacks).
    thread_id: u64,
    enum_names: Option<(u64, u64)>,
}

static TRACKED_ALLOCATIONS: RuntimeMutex<BTreeMap<usize, TrackedAllocation>> =
    RuntimeMutex::new(BTreeMap::new());
static TRACKED_SCOPE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Per-thread tracked-scope stacks without `thread_local!`.
///
/// Freestanding Mach-O images linked by the Adesh native linker have no
/// CRT/`__mod_init_func` and rely on dyld TLV for Rust TLS. Phase 13 hello
/// programs aborted under dyld on Apple Silicon at the first
/// `adesh_rt_scope_enter` because that path used `thread_local!`. A
/// `RuntimeMutex` map keyed by a stable hash of `ThreadId` keeps the same
/// per-thread semantics without depending on Mach-O TLV (`ThreadId` is not
/// `Ord`, and `HashMap::new` is not `const`).
static TRACKED_SCOPE_STACKS: RuntimeMutex<BTreeMap<u64, Vec<(i64, u64)>>> =
    RuntimeMutex::new(BTreeMap::new());

fn lock_tracked_allocations() -> RuntimeMutexGuard<'static, BTreeMap<usize, TrackedAllocation>> {
    TRACKED_ALLOCATIONS.lock()
}

/// Stop tracking the allocation at `address`, and return its size.
pub(crate) fn forget_tracked(address: usize) -> Option<usize> {
    let allocation = lock_tracked_allocations().remove(&address)?;
    Some(allocation.size)
}

/// Per-OS thread identity without Rust TLS.
///
/// `std::thread::current().id()` touches the Rust runtime's thread-local
/// state. Freestanding Mach-O images linked by `adesh-linker` have no CRT
/// and incomplete TLV for rustc objects, so that call aborted under dyld
/// (Phase 13 SIGABRT on every hello, including bare `return 42`).
pub(crate) fn thread_key() -> u64 {
    #[cfg(unix)]
    {
        // `pthread_t` is an opaque pointer/int; the bit pattern is unique
        // for the lifetime of the thread and is enough as a map key.
        unsafe { libc::pthread_self() as usize as u64 }
    }
    #[cfg(windows)]
    {
        unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() as u64 }
    }
    #[cfg(not(any(unix, windows)))]
    {
        1
    }
}

fn with_tracked_scope_stack<R>(f: impl FnOnce(&mut Vec<(i64, u64)>) -> R) -> R {
    let key = thread_key();
    let mut stacks = TRACKED_SCOPE_STACKS.lock();
    let stack = stacks.entry(key).or_default();
    f(stack)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_assert_heap_allowed() -> i32 {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_scope_enter(scope_id: i64) -> i64 {
    ffi_guard(|| {
        let token = TRACKED_SCOPE_COUNTER.fetch_add(1, Ordering::Relaxed);
        with_tracked_scope_stack(|stack| stack.push((scope_id, token)));
        token as i64
    })
}

#[cfg(target_pointer_width = "32")]
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_scope_enter_i686(scope_id: u32) -> u32 {
    adesh_rt_scope_enter(i64::from(scope_id)) as u32
}

fn alloc_tracked_kind(size: i64, kind: TrackedKind) -> i64 {
    let Ok(size) = usize::try_from(size) else {
        return 0;
    };
    if size == 0 {
        return 0;
    }
    let ptr = unsafe { crate::wasm_alloc::raw_malloc(size) };
    if ptr.is_null() {
        return 0;
    }
    let (_scope_id, scope_token) =
        with_tracked_scope_stack(|stack| stack.last().copied().unwrap_or((0, 0)));
    lock_tracked_allocations().insert(
        ptr as usize,
        TrackedAllocation {
            scope_token,
            size,
            elem_size: 1,
            kind,
            thread_id: thread_key(),
            enum_names: None,
        },
    );
    ptr as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_alloc_tracked(size: i64, _metadata_ptr: i64) -> i64 {
    ffi_guard(|| alloc_tracked_kind(size, TrackedKind::Scope))
}

/// Memory from `alloc(n)`: `n` bytes that a raw pointer may read and write.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_alloc_raw(size: i64, _metadata_ptr: i64) -> i64 {
    ffi_guard(|| alloc_tracked_kind(size, TrackedKind::Raw))
}

/// `count` elements of `elem_size` bytes. `p[i]` is then element `i`.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_alloc_elements(count: i64, elem_size: i64) -> i64 {
    let Some(bytes) = count.checked_mul(elem_size) else {
        return 0;
    };
    if elem_size <= 0 {
        return 0;
    }
    let pointer = adesh_rt_alloc_raw(bytes, 0);
    if pointer != 0
        && let Some(block) = lock_tracked_allocations().get_mut(&(pointer as usize))
    {
        block.elem_size = elem_size as usize;
    }
    pointer
}

/// Allocate and track a closure environment `[fn_ptr, captures...]` that may
/// escape its defining frame. Registers it in both `TRACKED_ALLOCATIONS` and
/// `NATIVE_CLOSURES` so closure dispatch, pointer validation, and cleanup stay
/// consistent without premature scope-exit freeing.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_alloc_closure(size: i64) -> *mut core::ffi::c_void {
    ffi_guard(|| {
        let Ok(size) = usize::try_from(size) else {
            return core::ptr::null_mut();
        };
        if size == 0 {
            return core::ptr::null_mut();
        }
        let ptr = unsafe { crate::wasm_alloc::raw_malloc(size) };
        if ptr.is_null() {
            return core::ptr::null_mut();
        }
        lock_tracked_allocations().insert(
            ptr as usize,
            TrackedAllocation {
                scope_token: 0,
                size,
                elem_size: 1,
                kind: TrackedKind::Closure,
                thread_id: thread_key(),
                enum_names: None,
            },
        );
        native_abi::aot_register_closure(ptr as u64);
        ptr
    })
}

/// Allocate and track a non-escaping closure environment bound to the active
/// tracked scope, so `adesh_rt_scope_exit` reclaims it and unregisters it
/// from `NATIVE_CLOSURES` automatically.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_alloc_scoped_closure(size: i64) -> *mut core::ffi::c_void {
    ffi_guard(|| {
        let Ok(size) = usize::try_from(size) else {
            return core::ptr::null_mut();
        };
        if size == 0 {
            return core::ptr::null_mut();
        }
        let ptr = unsafe { crate::wasm_alloc::raw_malloc(size) };
        if ptr.is_null() {
            return core::ptr::null_mut();
        }
        let (_scope_id, scope_token) =
            with_tracked_scope_stack(|stack| stack.last().copied().unwrap_or((0, 0)));
        lock_tracked_allocations().insert(
            ptr as usize,
            TrackedAllocation {
                scope_token,
                size,
                elem_size: 1,
                kind: TrackedKind::Closure,
                thread_id: thread_key(),
                enum_names: None,
            },
        );
        native_abi::aot_register_closure(ptr as u64);
        ptr
    })
}

/// Allocate and track an enum `[tag, payload]` block that may escape its
/// defining frame. Non-escaping enums should use `adesh_rt_alloc_tracked`.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_alloc_enum(size: i64) -> *mut core::ffi::c_void {
    ffi_guard(|| {
        let Ok(size) = usize::try_from(size) else {
            return core::ptr::null_mut();
        };
        if size == 0 {
            return core::ptr::null_mut();
        }
        let ptr = unsafe { crate::wasm_alloc::raw_malloc(size) };
        if ptr.is_null() {
            return core::ptr::null_mut();
        }
        lock_tracked_allocations().insert(
            ptr as usize,
            TrackedAllocation {
                scope_token: 0,
                size,
                elem_size: 1,
                kind: TrackedKind::Enum,
                thread_id: thread_key(),
                enum_names: None,
            },
        );
        ptr
    })
}

/// Attach generated string pointers without changing the packed tag/payload ABI.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_register_enum(ptr: u64, enum_name: u64, variant_name: u64) -> u64 {
    if let Some(allocation) = lock_tracked_allocations().get_mut(&(ptr as usize))
        && allocation.size >= 16
        && allocation.thread_id == thread_key()
    {
        allocation.enum_names = Some((enum_name, variant_name));
    }
    ptr
}

pub fn packed_enum_field(ptr: u64, field: &str) -> Option<u64> {
    let allocations = lock_tracked_allocations();
    let allocation = allocations.get(&(ptr as usize))?;
    let (enum_name, variant_name) = allocation.enum_names?;
    if allocation.thread_id != thread_key() {
        return None;
    }
    match field {
        "tag" | "__tag" => Some(variant_name),
        "__enum" => Some(enum_name),
        // Keep the allocation lock while reading so cleanup cannot free the cell.
        "value" => Some(unsafe { (ptr as *const u64).add(1).read_unaligned() }),
        _ => None,
    }
}

/// Number of currently live tracked allocations (scope-tracked, closure, enum).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_tracked_count() -> i64 {
    ffi_guard(|| lock_tracked_allocations().len() as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_free_tracked(ptr: i64, _metadata_ptr: i64) -> i64 {
    ffi_guard(|| {
        if ptr != 0 {
            let tracked = lock_tracked_allocations().remove(&(ptr as usize));
            if let Some(alloc) = tracked {
                if alloc.kind == TrackedKind::Closure {
                    // Closure layout: [fn_ptr, capture0, capture1, ...] — release
                    // owned capture handles before freeing the environment block.
                    let words = alloc.size / core::mem::size_of::<u64>();
                    if words > 1 {
                        let base = ptr as *mut u64;
                        for i in 1..words {
                            let cap = unsafe { *base.add(i) };
                            if cap == 0 {
                                continue;
                            }
                            if is_arc_handle(cap) {
                                let _ = adesh_rt_arc_drop(cap);
                            } else if is_handle_tagged(cap) {
                                aot_free_handle(cap);
                            }
                            unsafe {
                                *base.add(i) = 0;
                            }
                        }
                    }
                    native_abi::unregister_native_closure(ptr as u64);
                }
                unsafe {
                    crate::wasm_alloc::raw_free(ptr as *mut core::ffi::c_void);
                }
                return 1;
            }
        }
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_scope_exit(scope_id: i64) -> i64 {
    ffi_guard(|| {
        let thread_id = thread_key();
        // Collect ALL popped tokens (the target scope plus any un-exited nested
        // inner scopes truncated along with it) so inner allocations never leak.
        let empty = lock_tracked_allocations().is_empty();
        let popped_tokens: Vec<u64> = {
            let mut stacks = TRACKED_SCOPE_STACKS.lock();
            let Some(stack) = stacks.get_mut(&thread_id) else {
                return 0;
            };
            let tokens =
                if let Some(index) = stack.iter().rposition(|&(active, _)| active == scope_id) {
                    // No allocation can be registered on this thread while exiting.
                    if empty {
                        stack.truncate(index);
                        if stack.is_empty() {
                            stacks.remove(&thread_id);
                        }
                        return 0;
                    }
                    let collected: Vec<u64> = stack[index..].iter().map(|&(_, tok)| tok).collect();
                    stack.truncate(index);
                    collected
                } else {
                    Vec::new()
                };
            // Remove empty thread stack entry to prevent thread-exit leaks / TID-reuse ABA.
            if stack.is_empty() {
                stacks.remove(&thread_id);
            }
            tokens
        };
        if popped_tokens.is_empty() {
            return 0;
        }

        let to_free: Vec<(usize, TrackedKind)> = {
            let mut allocations = lock_tracked_allocations();
            let pointers: Vec<(usize, TrackedKind)> = allocations
                .iter()
                .filter_map(|(&ptr, allocation)| {
                    (allocation.thread_id == thread_id
                        && popped_tokens.contains(&allocation.scope_token))
                    .then_some((ptr, allocation.kind))
                })
                .collect();
            for (ptr, _) in &pointers {
                allocations.remove(ptr);
            }
            pointers
        };
        for (ptr, kind) in to_free {
            if kind == TrackedKind::Closure {
                native_abi::unregister_native_closure(ptr as u64);
            }
            unsafe {
                crate::wasm_alloc::raw_free(ptr as *mut core::ffi::c_void);
            }
        }
        0
    })
}

#[cfg(target_pointer_width = "32")]
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_scope_exit_i686(scope_id: u32) -> u32 {
    adesh_rt_scope_exit(i64::from(scope_id)) as u32
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_validate_ptr(ptr: i64, _metadata_ptr: i64) -> i32 {
    ffi_guard(|| {
        if ptr != 0 && lock_tracked_allocations().contains_key(&(ptr as usize)) {
            1
        } else {
            0
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_init_args(argc: i32, argv: *const *const c_char) {
    let mut args = Vec::new();
    if argc > 0 && !argv.is_null() {
        for index in 0..argc as isize {
            // SAFETY: the executable entry passes the process `argc` and `argv`.
            // Each slot below `argc` is a NUL-terminated argument string.
            let ptr = unsafe { *argv.offset(index) };
            if ptr.is_null() {
                break;
            }
            let text = unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned();
            args.push(text);
        }
    }
    stdlib_call::set_program_argv(args);
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_value_to_string(value: u64) -> *mut c_char {
    let val = unpack_aot_arg(value);
    let s = val.as_string();
    let c_str = CString::new(s).unwrap_or_default();
    c_str.into_raw()
}

// ============================================================================
// Filesystem Support
// ============================================================================

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_read(path_val: u64) -> u64 {
    let path = match fs_path_arg(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Null),
    };
    match std::fs::read_to_string(&path) {
        Ok(s) => aot_store_value(RuntimeValue::String(s)),
        Err(_) => aot_store_value(RuntimeValue::Null),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_write(path_val: u64, content_val: u64) -> u64 {
    let path = match fs_path_arg(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    let content = match get_string_val(content_val) {
        Some(c) => c,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    match std::fs::write(&path, content) {
        Ok(_) => aot_store_value(RuntimeValue::Bool(true)),
        Err(_) => aot_store_value(RuntimeValue::Bool(false)),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_exists(path_val: u64) -> u64 {
    let path = match fs_path_arg(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    aot_store_value(RuntimeValue::Bool(std::path::Path::new(&path).exists()))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_is_file(path_val: u64) -> u64 {
    let path = match fs_path_arg(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    aot_store_value(RuntimeValue::Bool(std::path::Path::new(&path).is_file()))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_is_dir(path_val: u64) -> u64 {
    let path = match fs_path_arg(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    aot_store_value(RuntimeValue::Bool(std::path::Path::new(&path).is_dir()))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_mkdir(path_val: u64) -> u64 {
    let path = match fs_path_arg(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    match std::fs::create_dir_all(&path) {
        Ok(_) => aot_store_value(RuntimeValue::Bool(true)),
        Err(_) => aot_store_value(RuntimeValue::Bool(false)),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_delete(path_val: u64) -> u64 {
    let path = match fs_path_arg(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    let p = std::path::Path::new(&path);
    let res = if p.is_dir() {
        std::fs::remove_dir_all(&path).is_ok()
    } else {
        std::fs::remove_file(&path).is_ok()
    };
    aot_store_value(RuntimeValue::Bool(res))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_copy(src_val: u64, dst_val: u64) -> u64 {
    let src = match fs_path_arg(src_val) {
        Some(s) => s,
        None => return aot_store_value(RuntimeValue::Null),
    };
    let dst = match fs_path_arg(dst_val) {
        Some(d) => d,
        None => return aot_store_value(RuntimeValue::Null),
    };
    match std::fs::copy(&src, &dst) {
        Ok(n) => aot_store_value(RuntimeValue::Float(n as f64)),
        Err(_) => aot_store_value(RuntimeValue::Null),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_move(src_val: u64, dst_val: u64) -> u64 {
    let src = match fs_path_arg(src_val) {
        Some(s) => s,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    let dst = match fs_path_arg(dst_val) {
        Some(d) => d,
        None => return aot_store_value(RuntimeValue::Bool(false)),
    };
    match std::fs::rename(&src, &dst) {
        Ok(_) => aot_store_value(RuntimeValue::Bool(true)),
        Err(_) => aot_store_value(RuntimeValue::Bool(false)),
    }
}

/// # Safety
/// `args_ptr` must be null or point to at least `arg_count` readable `u64`
/// words. Only generated code calls this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_fs_path_join(args_ptr: *const u64, arg_count: usize) -> u64 {
    ffi_guard(|| {
        if args_ptr.is_null() || arg_count == 0 {
            return aot_store_value(RuntimeValue::String(String::new()));
        }
        if !valid_aot_arg_count(arg_count) {
            return 0;
        }
        let args = unsafe { std::slice::from_raw_parts(args_ptr, arg_count) };
        let mut path = std::path::PathBuf::new();
        for &arg in args {
            if let Some(s) = fs_path_arg(arg) {
                path.push(s);
            }
        }
        aot_store_value(RuntimeValue::String(path.to_string_lossy().into_owned()))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_path_basename(path_val: u64) -> u64 {
    let path_str = match fs_path_arg(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::String(String::new())),
    };
    let p = std::path::Path::new(&path_str);
    let base = p
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    aot_store_value(RuntimeValue::String(base))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_path_dirname(path_val: u64) -> u64 {
    let path_str = match fs_path_arg(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::String(String::new())),
    };
    let p = std::path::Path::new(&path_str);
    let dir = p
        .parent()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Path.adesh normalizes path separators to the host convention. Preserve
    // that observable behavior for native-JIT/AOT callers on Windows too.
    #[cfg(windows)]
    let dir = dir.replace('/', "\\");
    aot_store_value(RuntimeValue::String(dir))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_fs_path_extname(path_val: u64) -> u64 {
    let path_str = match fs_path_arg(path_val) {
        Some(p) => p,
        None => return aot_store_value(RuntimeValue::String(String::new())),
    };
    let p = std::path::Path::new(&path_str);
    let ext = p
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    aot_store_value(RuntimeValue::String(ext))
}

// ============================================================================
// Exception Handling Bridge
// ============================================================================

/// Per-thread pending exception without `thread_local!` (same Mach-O TLV
/// rationale as `TRACKED_SCOPE_STACKS`).
static CURRENT_EXCEPTIONS: RuntimeMutex<BTreeMap<u64, Option<RuntimeValue>>> =
    RuntimeMutex::new(BTreeMap::new());

pub(crate) fn with_current_exception<R>(f: impl FnOnce(&mut Option<RuntimeValue>) -> R) -> R {
    let key = thread_key();
    let mut map = CURRENT_EXCEPTIONS.lock();
    let slot = map.entry(key).or_insert(None);
    let before = slot.is_some();
    let result = f(slot);
    match (before, slot.is_some()) {
        (false, true) => adesh_rt_pending_exceptions.fetch_add(1, Ordering::Release),
        (true, false) => adesh_rt_pending_exceptions.fetch_sub(1, Ordering::Release),
        _ => 0,
    };
    result
}

/// Dropping a displaced exception can run a destructor that calls back into
/// the exception machinery. Publish the new state and unlock first.
pub(crate) fn replace_current_exception(next: Option<RuntimeValue>) {
    let old = with_current_exception(|slot| std::mem::replace(slot, next));
    drop(old);
}

/// How many threads have an exception pending, changed under the lock of
/// `CURRENT_EXCEPTIONS`. A thread always sees its own: so zero means that it
/// has none. Compiled code reads this symbol.
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static adesh_rt_pending_exceptions: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

#[unsafe(no_mangle)]
pub extern "C" fn aot_has_exception() -> i64 {
    if adesh_rt_pending_exceptions.load(Ordering::Acquire) == 0 {
        return 0;
    }
    with_current_exception(|exc| if exc.is_some() { 1 } else { 0 })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_get_exception() -> u64 {
    // Take the exception out first so the map lock is released before
    // calling back into the handle store.
    let val = with_current_exception(|exc| exc.take());
    match val {
        Some(v) => aot_store_value(v),
        None => aot_store_value(RuntimeValue::Null),
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_clear_exception() -> i64 {
    replace_current_exception(None);
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_throw_exception(val_handle: u64) -> i64 {
    // A thrown instance keeps its identity while cleanup releases the
    // source temporary. aot_get_exception transfers this owner to the catch.
    let val = object_lifetime::share(val_handle)
        .map(RuntimeValue::Instance)
        .unwrap_or_else(|| thrown_value(val_handle));
    replace_current_exception(Some(val));
    0
}

/// `name` as a text that lives for ever. Each name is stored once.
fn type_name_text(name: &str) -> *const c_char {
    static NAMES: RuntimeMutex<BTreeMap<String, &'static CStr>> =
        RuntimeMutex::new(BTreeMap::new());
    let mut names = NAMES.lock();
    if let Some(text) = names.get(name) {
        return text.as_ptr();
    }
    let text: &'static CStr = Box::leak(CString::new(name).unwrap_or_default().into_boxed_c_str());
    names.insert(name.to_string(), text);
    text.as_ptr()
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_typeof(handle: u64) -> *const c_char {
    if let Some(class) = instance_slots::class_of(handle) {
        return type_name_text(class);
    }
    let val = unpack_aot_arg(handle);
    if let RuntimeValue::Array(items) = &val {
        // Nobody releases the text.
        let name = match array_numeric_type(items) {
            "u8" => c"[u8]",
            "u16" => c"[u16]",
            "u32" => c"[u32]",
            "u64" => c"[u64]",
            "u128" => c"[u128]",
            "i8" => c"[i8]",
            "i16" => c"[i16]",
            "i32" => c"[i32]",
            "i64" => c"[i64]",
            "i128" => c"[i128]",
            "f32" => c"[f32]",
            "f64" => c"[f64]",
            _ => c"[number]",
        };
        return name.as_ptr();
    }
    if weak_instance::observed(&val).is_some() {
        return c"weak".as_ptr();
    }
    if let RuntimeValue::Object(map) = &val
        && let Some(RuntimeValue::String(name)) =
            map.get("__type__").or_else(|| map.get(CLASS_TAG_KEY))
    {
        return type_name_text(name);
    }
    match val.type_name() {
        "u8" => c"u8".as_ptr(),
        "u16" => c"u16".as_ptr(),
        "u32" => c"u32".as_ptr(),
        "u64" => c"u64".as_ptr(),
        "u128" => c"u128".as_ptr(),
        "i8" => c"i8".as_ptr(),
        "i16" => c"i16".as_ptr(),
        "i32" => c"i32".as_ptr(),
        "i64" => c"i64".as_ptr(),
        "i128" => c"i128".as_ptr(),
        "bigint" => c"bigint".as_ptr(),
        "f32" => c"f32".as_ptr(),
        "f64" => c"f64".as_ptr(),
        "bool" => c"boolean".as_ptr(),
        "char" => c"char".as_ptr(),
        "string" => c"string".as_ptr(),
        "array" => c"array".as_ptr(),
        "tuple" => c"tuple".as_ptr(),
        "set" => c"set".as_ptr(),
        "object" => c"object".as_ptr(),
        "struct" => c"struct".as_ptr(),
        "function" => c"function".as_ptr(),
        "null" => c"null".as_ptr(),
        "VecDeque" => c"VecDeque".as_ptr(),
        "HashSet" => c"HashSet".as_ptr(),
        "BTreeMap" => c"BTreeMap".as_ptr(),
        "BinaryHeap" => c"BinaryHeap".as_ptr(),
        "PriorityQueue" => c"PriorityQueue".as_ptr(),
        "BitSet" => c"BitSet".as_ptr(),
        "RingBuffer" => c"RingBuffer".as_ptr(),
        _ => c"unknown".as_ptr(),
    }
}

fn array_numeric_type(items: &[RuntimeValue]) -> &'static str {
    if items.is_empty() || items.iter().any(|v| v.as_f64().is_none()) {
        return "number";
    }
    let nums: Vec<f64> = items.iter().filter_map(RuntimeValue::as_f64).collect();
    if nums.iter().any(|n| n.fract() != 0.0) {
        return if nums.iter().all(|n| (*n as f32) as f64 == *n) {
            "f32"
        } else {
            "f64"
        };
    }
    let min = nums.iter().copied().fold(f64::INFINITY, f64::min);
    let max = nums.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if min < 0.0 {
        for (lo, hi, name) in [
            (i8::MIN as f64, i8::MAX as f64, "i8"),
            (i16::MIN as f64, i16::MAX as f64, "i16"),
            (i32::MIN as f64, i32::MAX as f64, "i32"),
            (i64::MIN as f64, i64::MAX as f64, "i64"),
        ] {
            if min >= lo && max <= hi {
                return name;
            }
        }
        "i128"
    } else if max <= u8::MAX as f64 {
        "u8"
    } else if max <= u16::MAX as f64 {
        "u16"
    } else if max <= u32::MAX as f64 {
        "u32"
    } else if max <= u64::MAX as f64 {
        "u64"
    } else {
        "u128"
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_date_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn date_method(map: &crate::fields::FieldMap, method: &str) -> Option<RuntimeValue> {
    use chrono::{Datelike, Timelike};
    let ms = map.get("__date_ts")?.as_i64()?;
    let utc = chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or(chrono::DateTime::<chrono::Utc>::UNIX_EPOCH);
    if method == "getTime" {
        return Some(RuntimeValue::Int(ms));
    }
    if method == "toISOString" {
        return Some(RuntimeValue::String(
            utc.to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        ));
    }
    if method == "toString" {
        return Some(RuntimeValue::String(utc.to_string()));
    }
    #[cfg(not(target_arch = "wasm32"))]
    let local = utc.with_timezone(&chrono::Local);
    #[cfg(target_arch = "wasm32")]
    let local = utc;
    let utc_method = method.starts_with("getUTC");
    let name = if utc_method {
        method.replacen("getUTC", "get", 1)
    } else {
        method.to_string()
    };
    let (year, month, day, hour, minute, second, weekday) = if utc_method {
        (
            utc.year(),
            utc.month0(),
            utc.day(),
            utc.hour(),
            utc.minute(),
            utc.second(),
            utc.weekday(),
        )
    } else {
        (
            local.year(),
            local.month0(),
            local.day(),
            local.hour(),
            local.minute(),
            local.second(),
            local.weekday(),
        )
    };
    let value = match name.as_str() {
        "getFullYear" => year as i64,
        "getMonth" => month as i64,
        "getDate" => day as i64,
        "getHours" => hour as i64,
        "getMinutes" => minute as i64,
        "getSeconds" => second as i64,
        "getMilliseconds" => utc.timestamp_subsec_millis() as i64,
        "getDay" => weekday.num_days_from_sunday() as i64,
        _ => return None,
    };
    Some(RuntimeValue::Int(value))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_sizeof(handle: u64) -> i64 {
    let val = unpack_aot_arg(handle);
    val.size_of_value() as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn sizeof(handle: u64) -> i64 {
    aot_sizeof(handle)
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_has_key(container_handle: u64, item_handle: u64) -> i64 {
    crate::native_abi::aot_contains(container_handle, item_handle)
}

#[unsafe(no_mangle)]
pub extern "C" fn hasKey(container_handle: u64, item_handle: u64) -> i64 {
    crate::native_abi::aot_contains(container_handle, item_handle)
}

#[unsafe(no_mangle)]
pub extern "C" fn containsKey(container_handle: u64, item_handle: u64) -> i64 {
    crate::native_abi::aot_contains(container_handle, item_handle)
}

pub extern "C" fn clock() -> f64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// The elements of an array as (argument word for a callback, value).
fn callback_arguments(array: u64) -> impl ExactSizeIterator<Item = (i64, RuntimeValue)> {
    let items = match unpack_aot_arg(array) {
        RuntimeValue::Array(items) => items,
        _ => Vec::new().into(),
    };
    items.into_iter().map(|item| match item {
        // Most integers are their own word.
        RuntimeValue::Int(n) | RuntimeValue::I64(n) if !is_handle_tagged(n as u64) => (n, item),
        _ => (untyped_word(item.clone()) as i64, item),
    })
}

/// `arr.forEach(cb)`. Like the three below, it stops at the first exception,
/// leaves it pending and returns `INDEX_ERROR_WORD`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_array_for_each(array: u64, callback: u64) -> u64 {
    ffi_guard(|| {
        let Some(callback) = Callable::of(callback) else {
            return fail_not_callable(callback);
        };
        for (word, _) in callback_arguments(array) {
            if visit(&callback, word).is_none() {
                return INDEX_ERROR_WORD;
            }
        }
        0
    })
}

/// Call `callback` with one element, and take its result. The callback borrows
/// `word`, which was made for this call.
fn visit(callback: &Callable, word: i64) -> Option<RuntimeValue> {
    let result = callback.try_call(&[word])?;
    let value = words::take_owned(result);
    if is_handle_tagged(word as u64) {
        native_abi::aot_release_handle(word as u64);
    }
    Some(value)
}

/// `arr.map(cb)`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_array_map(array: u64, callback: u64) -> u64 {
    ffi_guard(|| match Callable::of(callback) {
        Some(callback) => map(array, &callback),
        None => fail_not_callable(callback),
    })
}

fn map(array: u64, callback: &Callable) -> u64 {
    let arguments = callback_arguments(array);
    let mut out = Vec::with_capacity(arguments.len());
    for (word, _) in arguments {
        match visit(callback, word) {
            Some(result) => out.push(result),
            None => return INDEX_ERROR_WORD,
        }
    }
    aot_store_value(RuntimeValue::Array(out.into()))
}

/// `arr.filter(cb)`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_array_filter(array: u64, callback: u64) -> u64 {
    ffi_guard(|| match Callable::of(callback) {
        Some(callback) => filter(array, &callback),
        None => fail_not_callable(callback),
    })
}

fn filter(array: u64, callback: &Callable) -> u64 {
    let mut out = Vec::new();
    for (word, item) in callback_arguments(array) {
        match visit(callback, word) {
            Some(result) if result.is_truthy() => out.push(item),
            Some(_) => {}
            None => return INDEX_ERROR_WORD,
        }
    }
    aot_store_value(RuntimeValue::Array(out.into()))
}

/// `arr.some(cb)`, `arr.every(cb)`, `arr.find(cb)` and `arr.findIndex(cb)`,
/// which `query` numbers from 0 in this order. The result is a handle.
#[unsafe(no_mangle)]
pub extern "C" fn aot_array_query(array: u64, callback: u64, query: i64) -> u64 {
    ffi_guard(|| {
        let Some(callback) = Callable::of(callback) else {
            return fail_not_callable(callback);
        };
        let every = query == 1;
        let mut found = None;
        for (index, (word, item)) in callback_arguments(array).enumerate() {
            match visit(&callback, word) {
                Some(result) if result.is_truthy() != every => {
                    found = Some((index, item));
                    break;
                }
                Some(_) => {}
                None => return INDEX_ERROR_WORD,
            }
        }
        aot_store_value(match (query, found) {
            (0 | 1, found) => RuntimeValue::Bool(found.is_some() != every),
            (2, found) => found.map_or(RuntimeValue::Null, |(_, item)| item),
            (_, found) => RuntimeValue::Int(found.map_or(-1, |(index, _)| index as i64)),
        })
    })
}

/// `arr.reduce(cb, init)`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_array_reduce(array: u64, callback: u64, init: u64) -> u64 {
    ffi_guard(|| {
        let RuntimeValue::Array(items) = unpack_aot_arg(array) else {
            return aot_store_value(stored_value(init));
        };
        let Some(callback) = Callable::of(callback) else {
            return fail_not_callable(callback);
        };
        reduce(&callback, items.into_iter(), stored_value(init))
    })
}

fn reduce(
    callback: &Callable,
    items: impl Iterator<Item = RuntimeValue>,
    init: RuntimeValue,
) -> u64 {
    let mut acc = untyped_word(init);
    for item in items {
        let word = untyped_word(item);
        let Some(result) = callback.try_call(&[acc as i64, word as i64]) else {
            return INDEX_ERROR_WORD;
        };
        let value = words::take_owned(result);
        native_abi::aot_release_handle(acc);
        native_abi::aot_release_handle(word);
        acc = untyped_word(value);
    }
    aot_store_value(words::take_owned(acc))
}

/// Call a first-class callable for AOT-linked native code: a tagged
/// `RuntimeValue::Function` handle, a registered native closure fat pointer,
/// or a raw C-ABI function pointer.
///
/// # Safety
/// `callee` / `a0`..`a2` are opaque ABI words produced by generated code.
/// Only the native/AOT backends call this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_call_indirect(
    callee: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    argc: u64,
) -> u64 {
    ffi_guard(|| {
        let Some(function) = Callable::of(callee) else {
            return fail_not_callable(callee);
        };
        let count = (argc as usize).min(3);
        let raw = [a0, a1, a2];
        let mut args = Vec::with_capacity(count);
        for &item in raw.iter().take(count) {
            args.push(item as i64);
        }
        function.call(&args)
    })
}

fn fail_not_callable(callee: u64) -> u64 {
    let ty = with_arg(callee, |value| match value {
        RuntimeValue::String(_) => "string",
        _ => "value",
    });
    fail_invalid_index(&format!("type '{ty}' is not callable"))
}

/// Probe without raising an error. Plain function pointers still need the
/// general callable dispatcher. The caller keeps the closure alive.
#[unsafe(no_mangle)]
pub extern "C" fn aot_native_closure_address(callee: u64) -> u64 {
    ffi_guard(|| {
        let closure = match with_value(callee, RuntimeValue::clone) {
            Some(RuntimeValue::Function(closure)) => closure as u64,
            Some(RuntimeValue::Closure(closure)) => closure.address() as u64,
            _ => callee,
        };
        if native_abi::is_native_closure(closure) {
            closure
        } else {
            0
        }
    })
}

/// The closure that `callee` is, for compiled code that calls it directly. An
/// exception is pending if it is none. The owner of `callee` keeps the closure.
#[unsafe(no_mangle)]
pub extern "C" fn aot_closure_of(callee: u64) -> u64 {
    ffi_guard(|| {
        let closure = aot_native_closure_address(callee);
        if closure != 0 {
            closure
        } else {
            fail_not_callable(callee)
        }
    })
}

/// `Parallel.forEach(start, end, cb)`. Runs on the shared worker pool. If a
/// callback throws, its chunk stops, and once every chunk is done the first
/// exception becomes pending here and the result is `INDEX_ERROR_WORD`.
#[unsafe(no_mangle)]
pub extern "C" fn aot_parallel_for_each(start: i64, end: i64, callback: u64) -> u64 {
    ffi_guard(|| {
        let Some(callback) = Callable::of(callback) else {
            return fail_not_callable(callback);
        };
        let total = end.saturating_sub(start);
        let threads = AdeshThreadPool::global().thread_count().max(1) as i64;
        // Small ranges run inline: pool overhead would dominate, and the
        // serial path keeps iteration order deterministic.
        if total <= threads {
            for i in start..end {
                if callback.try_call(&[i]).is_none() {
                    return INDEX_ERROR_WORD;
                }
            }
            return 0;
        }
        // Round the chunk size up so `threads` chunks cover the whole range.
        let chunk = total / threads + i64::from(total % threads != 0);
        let error = std::sync::Arc::new(RuntimeMutex::new(None));
        let first_error = std::sync::Arc::clone(&error);
        let _threads = typed_array::OtherThreads::enter();
        AdeshThreadPool::global().parallel_for_each(start, end, chunk, move |i| {
            if callback.try_call(&[i]).is_some() {
                return true;
            }
            let thrown = with_current_exception(|exc| exc.take());
            let mut first = first_error.lock();
            if first.is_none() {
                *first = thrown;
            }
            false
        });
        drop(_threads);
        let thrown = error.lock().take();
        if thrown.is_none() {
            return 0;
        }
        replace_current_exception(thrown);
        INDEX_ERROR_WORD
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_make_function(fn_ptr: usize) -> u64 {
    aot_store_value(RuntimeValue::Function(fn_ptr))
}

/// Upper bound for a `BitSet` index accepted by `aot_call_method`. Guarding
/// this keeps the resize/index paths total: a bogus huge index previously
/// overflowed `idx + 64` and panicked.
const MAX_BITSET_BITS: usize = 1 << 24;

/// Upper bound for a `RingBuffer` capacity. A negative argument converts to a
/// huge usize and `Vec::with_capacity` would panic (capacity overflow) or
/// abort (OOM) instead of failing safely.
const MAX_RING_BUFFER_CAP: usize = 1 << 20;

/// # Safety
/// `type_name_handle` and `args_ptr` are consumed exactly like the other
/// `aot_make_*` entry points; `args_ptr` must be null or point to at least
/// `args_count` readable `u64` words. Only generated code calls this.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_collections_new(
    type_name_handle: u64,
    args_ptr: *const u64,
    args_count: usize,
) -> u64 {
    // FFI trap: raw slice construction below can panic on malformed inputs.
    ffi_guard(|| aot_collections_new_impl(type_name_handle, args_ptr, args_count))
}

fn aot_collections_new_impl(type_name_handle: u64, args_ptr: *const u64, args_count: usize) -> u64 {
    let type_name = get_string_val(type_name_handle).unwrap_or_default();
    if !valid_aot_arg_count(args_count) {
        return 0;
    }
    let raw_args = if args_ptr.is_null() || args_count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(args_ptr, args_count) }
    };
    let args: Vec<RuntimeValue> = raw_args.iter().map(|&h| unpack_aot_arg(h)).collect();

    match type_name.as_str() {
        "VecDeque" | "Queue" => {
            aot_store_value(RuntimeValue::VecDeque(std::collections::VecDeque::new()))
        }
        "HashSet" | "OrderedSet" => {
            aot_store_value(RuntimeValue::HashSet(std::collections::HashSet::new()))
        }
        "BTreeMap" | "OrderedMap" => aot_store_value(RuntimeValue::BTreeMap(
            std::collections::BTreeMap::new().into(),
        )),
        "HashMap" => aot_store_value(RuntimeValue::BTreeMap(
            std::collections::BTreeMap::new().into(),
        )),
        "BinaryHeap" => {
            aot_store_value(RuntimeValue::BinaryHeap(std::collections::BinaryHeap::new()))
        }
        "PriorityQueue" => aot_store_value(RuntimeValue::PriorityQueue(
            std::collections::BinaryHeap::new(),
        )),
        "BitSet" => aot_store_value(RuntimeValue::BitSet(RuntimeBitSet::new(64))),
        "RingBuffer" => {
            // Clamp the requested capacity (see MAX_RING_BUFFER_CAP).
            let cap = args
                .first()
                .and_then(|v| v.as_usize())
                .unwrap_or(16)
                .clamp(0, MAX_RING_BUFFER_CAP);
            aot_store_value(RuntimeValue::RingBuffer {
                buffer: Vec::with_capacity(cap),
                head: 0,
                tail: 0,
                count: 0,
                cap,
            })
        }
        "Vec" | "Slice" | "Stack" => aot_store_value(RuntimeValue::Array(Vec::new().into())),
        _ => aot_store_value(RuntimeValue::Null),
    }
}

/// # Safety
/// `args_ptr` must be null or point to at least `args_count` readable `u64`
/// words. Unresolvable targets or methods produce `null`. Only generated code
/// calls this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_call_method(
    target_handle: u64,
    method_name_handle: u64,
    args_ptr: *const u64,
    args_count: usize,
) -> u64 {
    // FFI trap: this dispatcher has by far the most panic-capable surface in
    // the runtime (ring-buffer modulo/index paths, bit-set resizes, string
    // byte slicing, transmuted callback calls). The known paths are made
    // total inside the impl; the guard is the belt-and-braces backstop.
    ffi_guard(|| aot_call_method_impl(target_handle, method_name_handle, args_ptr, args_count))
}

/// # Safety
/// The four `a*` words are register-passed arguments; only `argc` of them are
/// read. All values are opaque handles, so any combination is safe. Only
/// generated code calls this entry point.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn aot_call_method_varargs(
    target_handle: u64,
    method_name_handle: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    argc: u64,
) -> u64 {
    ffi_guard(|| {
        let args = [a0, a1, a2, a3];
        let count = (argc as usize).min(4);
        let h = aot_call_method_impl(target_handle, method_name_handle, args.as_ptr(), count);
        unsafe { aot_unbox(h) }
    })
}

/// What a method on a container gives back.
enum MethodResult {
    Value(RuntimeValue),
    /// The receiver after the change. Only made when the caller uses it.
    Receiver,
    Fail(&'static str),
}

/// Objects with one of these get their methods from the standard library.
const LIBRARY_KEYS: [&str; 5] = [
    "__net_kind",
    "__net_module",
    "__net_callable",
    "__url_kind",
    "__date_ts",
];

/// Run a method that only needs the receiver and its arguments, in place.
///
/// Returns `None`, with nothing changed, for a method this does not cover: one
/// that calls back into compiled code or that needs the receiver's handle.
/// Runs with the shard locked, so the rules of [`with_value`] apply.
fn method_in_place(
    target: &mut RuntimeValue,
    method: &str,
    args: &[RuntimeValue],
    dropped: &mut Vec<RuntimeValue>,
) -> Option<MethodResult> {
    use MethodResult::{Fail, Receiver, Value};
    let value = match target {
        RuntimeValue::VecDeque(deque) => match method {
            "pushBack" => {
                if let Some(arg0) = args.first() {
                    deque.push_back(arg0.clone());
                }
                RuntimeValue::Null
            }
            "pushFront" => {
                if let Some(arg0) = args.first() {
                    deque.push_front(arg0.clone());
                }
                RuntimeValue::Null
            }
            "popFront" => deque.pop_front().unwrap_or(RuntimeValue::Null),
            "popBack" => deque.pop_back().unwrap_or(RuntimeValue::Null),
            "len" | "length" => RuntimeValue::Int(deque.len() as i64),
            "isEmpty" => RuntimeValue::Bool(deque.is_empty()),
            "clear" => {
                dropped.extend(deque.drain(..));
                RuntimeValue::Null
            }
            "get" => {
                let idx = args.first().and_then(|i| i.as_usize()).unwrap_or(0);
                deque.get(idx).cloned().unwrap_or(RuntimeValue::Null)
            }
            _ => RuntimeValue::Null,
        },
        RuntimeValue::HashSet(set) => match method {
            "insert" | "add" => {
                let inserted = if let Some(arg0) = args.first() {
                    set.insert(arg0.key_text())
                } else {
                    false
                };
                RuntimeValue::Bool(inserted)
            }
            "contains" | "has" => {
                let has = if let Some(arg0) = args.first() {
                    set.contains(&arg0.key_text())
                } else {
                    false
                };
                RuntimeValue::Bool(has)
            }
            "remove" | "delete" => {
                let removed = if let Some(arg0) = args.first() {
                    set.remove(&arg0.key_text())
                } else {
                    false
                };
                RuntimeValue::Bool(removed)
            }
            "len" | "length" => RuntimeValue::Int(set.len() as i64),
            "clear" => {
                set.clear();
                RuntimeValue::Null
            }
            _ => RuntimeValue::Null,
        },
        RuntimeValue::BTreeMap(map) => match method {
            "insert" | "set" => {
                if let (Some(k), Some(v)) = (args.first(), args.get(1)) {
                    dropped.extend(map.insert(k.key_text(), v.clone()));
                }
                RuntimeValue::Null
            }
            "get" => {
                if let Some(k) = args.first() {
                    map.get(&k.key_text())
                        .cloned()
                        .unwrap_or(RuntimeValue::Null)
                } else {
                    RuntimeValue::Null
                }
            }
            "remove" | "delete" => {
                if let Some(k) = args.first() {
                    map.remove(&k.key_text()).unwrap_or(RuntimeValue::Null)
                } else {
                    RuntimeValue::Null
                }
            }
            "contains" | "containsKey" | "has" => {
                let has = if let Some(k) = args.first() {
                    map.contains_key(&k.key_text())
                } else {
                    false
                };
                RuntimeValue::Bool(has)
            }
            "len" | "length" => RuntimeValue::Int(map.len() as i64),
            "keys" => {
                let keys = map
                    .sorted()
                    .into_iter()
                    .map(|(k, _)| RuntimeValue::String(k.to_string()))
                    .collect();
                RuntimeValue::Array(keys)
            }
            "values" => {
                let vals = map
                    .sorted()
                    .into_iter()
                    .map(|(_, value)| value.clone())
                    .collect();
                RuntimeValue::Array(vals)
            }
            "entries" | "iter" => {
                let entries = map
                    .sorted()
                    .into_iter()
                    .map(|(k, value)| {
                        RuntimeValue::Array(
                            vec![RuntimeValue::String(k.to_string()), value.clone()].into(),
                        )
                    })
                    .collect();
                RuntimeValue::Array(entries)
            }
            "clear" => {
                dropped.push(RuntimeValue::BTreeMap(core::mem::take(map)));
                RuntimeValue::Null
            }
            _ => RuntimeValue::Null,
        },
        RuntimeValue::BinaryHeap(heap) => match method {
            "push" | "insert" => {
                if let Some(arg0) = args.first() {
                    heap.push(OrderedValue(arg0.clone()));
                }
                RuntimeValue::Null
            }
            "pop" => heap.pop().map(|o| o.0).unwrap_or(RuntimeValue::Null),
            "peek" => heap
                .peek()
                .map(|o| o.0.clone())
                .unwrap_or(RuntimeValue::Null),
            "len" | "length" => RuntimeValue::Int(heap.len() as i64),
            _ => RuntimeValue::Null,
        },
        RuntimeValue::PriorityQueue(pq) => match method {
            "push" => {
                if let Some(item) = args.first() {
                    let prio = args.get(1).and_then(|p| p.as_i64()).unwrap_or(0);
                    pq.push(PriorityItem {
                        item: item.clone(),
                        priority: prio,
                    });
                }
                RuntimeValue::Null
            }
            "pop" => pq.pop().map(|p| p.item).unwrap_or(RuntimeValue::Null),
            "peek" => pq
                .peek()
                .map(|p| p.item.clone())
                .unwrap_or(RuntimeValue::Null),
            "len" | "length" => RuntimeValue::Int(pq.len() as i64),
            _ => RuntimeValue::Null,
        },
        RuntimeValue::BitSet(bs) => match method {
            "set" => {
                let idx = args.first().and_then(|i| i.as_usize()).unwrap_or(0);
                if idx < MAX_BITSET_BITS {
                    bs.set(idx);
                }
                RuntimeValue::Null
            }
            "clear" => {
                if let Some(idx_v) = args.first() {
                    let idx = idx_v.as_usize().unwrap_or(0);
                    bs.clear_bit(idx);
                } else {
                    bs.clear_all();
                }
                RuntimeValue::Null
            }
            "test" | "get" => {
                let idx = args.first().and_then(|i| i.as_usize()).unwrap_or(0);
                let b = bs.get(idx);
                RuntimeValue::Bool(b)
            }
            "toggle" => {
                let idx = args.first().and_then(|i| i.as_usize()).unwrap_or(0);
                if idx < MAX_BITSET_BITS {
                    bs.toggle(idx);
                }
                RuntimeValue::Null
            }
            "count" => {
                let cnt = bs.count_ones() as i64;
                RuntimeValue::Int(cnt)
            }
            _ => RuntimeValue::Null,
        },
        RuntimeValue::RingBuffer {
            buffer,
            head,
            tail,
            count,
            cap,
        } => ring_buffer_method((buffer, head, tail, count, *cap), method, args, dropped),
        RuntimeValue::Array(arr) => {
            // A read must not reach `DerefMut`, which copies shared elements.
            match method {
                "len" | "length" => return Some(Value(RuntimeValue::Int(arr.len() as i64))),
                "count" => {
                    let count = match args.first() {
                        Some(item) => arr.iter().filter(|x| *x == item).count(),
                        None => 0,
                    };
                    return Some(Value(RuntimeValue::Int(count as i64)));
                }
                "index" => {
                    let position = args
                        .first()
                        .and_then(|item| arr.iter().position(|x| x == item));
                    return Some(Value(RuntimeValue::Int(position.map_or(-1, |i| i as i64))));
                }
                "append" | "push" => arr.extend(args.first().cloned()),
                "extend" => {
                    if let Some(RuntimeValue::Array(other)) = args.first() {
                        arr.extend_from_slice(other);
                    }
                }
                "insert" => {
                    if let [index, item, ..] = args {
                        let index = index.as_usize().unwrap_or(0).min(arr.len());
                        arr.insert(index, item.clone());
                    }
                }
                "remove" => {
                    if let Some(position) = args.first().and_then(RuntimeValue::as_i64)
                        && let Ok(position) = usize::try_from(position)
                        && position < arr.len()
                    {
                        dropped.push(arr.remove(position));
                    }
                }
                "set_index" => {
                    if let [index, item, ..] = args {
                        let index = index.as_usize().unwrap_or(0);
                        if index < arr.len() {
                            dropped.push(core::mem::replace(&mut arr[index], item.clone()));
                        }
                    }
                }
                "pop" => {
                    let Some(last) = arr.len().checked_sub(1) else {
                        return Some(Fail(ERR_POP_FROM_EMPTY));
                    };
                    let index = match args.first() {
                        None => Some(last),
                        Some(index) => index
                            .as_i64()
                            .and_then(|i| usize::try_from(i).ok())
                            .filter(|i| *i <= last),
                    };
                    return Some(match index {
                        Some(index) => Value(arr.remove(index)),
                        None => Fail("index out of bounds"),
                    });
                }
                "shift" => {
                    if !arr.is_empty() {
                        dropped.push(arr.remove(0));
                    }
                }
                "unshift" => {
                    if let Some(item) = args.first() {
                        arr.insert(0, item.clone());
                    }
                }
                "clear" => {
                    let old = core::mem::replace(arr, Vec::new().into());
                    dropped.push(RuntimeValue::Array(old));
                }
                "sort" => arr.sort_by(cmp_runtime_value),
                "reverse" => arr.reverse(),
                _ => return None,
            }
            return Some(Receiver);
        }
        // Objects of the standard library have methods of their own.
        RuntimeValue::Object(fields)
            if !LIBRARY_KEYS.iter().any(|&key| fields.contains_key(key)) =>
        {
            match (method, args) {
                ("set", [key, value, ..]) => {
                    dropped.extend(fields.insert(key.as_string(), value.clone()));
                    return Some(Receiver);
                }
                ("get", [key, ..]) => fields
                    .get(&key.as_string())
                    .cloned()
                    .unwrap_or(RuntimeValue::Null),
                ("has" | "hasOwnProperty" | "hasKey" | "containsKey", [key, ..]) => {
                    RuntimeValue::Bool(fields.contains_key(&key.as_string()))
                }
                _ => return None,
            }
        }
        RuntimeValue::Set(set) => match method {
            // Matches the interpreter: the receiver is updated and the updated
            // set is also returned.
            "delete" | "remove" => {
                if let Some(item) = args.first()
                    && let Some(at) = set.iter().position(|held| held == item)
                {
                    dropped.push(set.remove(at));
                }
                return Some(Receiver);
            }
            "clear" => {
                let old = core::mem::replace(set, Vec::new().into());
                dropped.push(RuntimeValue::Set(old));
                return Some(Receiver);
            }
            "add" | "insert" => {
                if let Some(item) = args.first()
                    && !set.contains(item)
                {
                    set.push(item.clone());
                }
                return Some(Receiver);
            }
            "contains" | "has" => {
                RuntimeValue::Bool(args.first().is_some_and(|item| set.contains(item)))
            }
            "isEmpty" | "is_empty" => RuntimeValue::Bool(set.is_empty()),
            "len" | "length" | "size" => RuntimeValue::Int(set.len() as i64),
            _ => return None,
        },
        RuntimeValue::Object(fields) if !has_hidden_key(fields) => match method {
            "get" => args
                .first()
                .and_then(|key| fields.get(&key.key_text()).cloned())
                .unwrap_or(RuntimeValue::Null),
            "set" => {
                if let [key, item, ..] = args {
                    dropped.extend(fields.insert(key.key_text(), item.clone()));
                }
                return Some(Receiver);
            }
            "has" | "hasOwnProperty" | "hasKey" | "containsKey" => RuntimeValue::Bool(
                args.first()
                    .is_some_and(|key| fields.contains_key(&key.key_text())),
            ),
            "len" | "length" => RuntimeValue::Int(fields.len() as i64),
            _ => return None,
        },
        _ => return None,
    };
    Some(Value(value))
}

/// Whether an object is more than a dictionary: class instances, dates and
/// runtime resources are marked with keys that start with two underscores.
fn has_hidden_key(fields: &SharedMap) -> bool {
    fields.has_name_with_prefix("__")
}

/// Methods of a ring buffer given as `(buffer, head, tail, count, capacity)`.
fn ring_buffer_method(
    ring: (
        &mut Vec<RuntimeValue>,
        &mut usize,
        &mut usize,
        &mut usize,
        usize,
    ),
    method: &str,
    args: &[RuntimeValue],
    dropped: &mut Vec<RuntimeValue>,
) -> RuntimeValue {
    let (buffer, head, tail, count, cap) = ring;
    match method {
        "push" => {
            // A ring without capacity can never store anything.
            if let Some(item) = args.first()
                && cap > 0
            {
                if *count < cap {
                    if buffer.len() < cap {
                        buffer.push(item.clone());
                    } else if let Some(slot) = buffer.get_mut(*tail) {
                        dropped.push(core::mem::replace(slot, item.clone()));
                    }
                    *tail = (*tail + 1) % cap;
                    *count += 1;
                } else if let Some(slot) = buffer.get_mut(*tail) {
                    dropped.push(core::mem::replace(slot, item.clone()));
                    *tail = (*tail + 1) % cap;
                    *head = (*head + 1) % cap;
                }
            }
            RuntimeValue::Null
        }
        "pop" => match buffer.get_mut(*head) {
            Some(item) if *count > 0 && cap > 0 => {
                *head = (*head + 1) % cap;
                *count -= 1;
                core::mem::replace(item, RuntimeValue::Null)
            }
            _ => RuntimeValue::Null,
        },
        "peek" => match buffer.get(*head) {
            Some(item) if *count > 0 => item.clone(),
            _ => RuntimeValue::Null,
        },
        "isFull" => RuntimeValue::Bool(*count == cap),
        "isEmpty" => RuntimeValue::Bool(*count == 0),
        "capacity" => RuntimeValue::Int(cap as i64),
        _ => RuntimeValue::Null,
    }
}

fn aot_call_method_impl(
    target_handle: u64,
    method_name_handle: u64,
    args_ptr: *const u64,
    args_count: usize,
) -> u64 {
    let method_name = text_argument(method_name_handle).unwrap_or_default();
    if !valid_aot_arg_count(args_count) {
        return 0;
    }
    let raw_args = if args_ptr.is_null() || args_count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(args_ptr, args_count) }
    };
    call_named_method::<true>(target_handle, &method_name, raw_args, true)
}

fn fail_unknown_method(method: &str) -> u64 {
    fail_invalid_index(&format!("Unknown method: '{method}'"))
}

/// Call a method of a string that needs nothing but its text. `None`, and
/// nothing happened, for everything else.
fn call_text_method(target: u64, method: &str, raw_args: &[u64]) -> Option<u64> {
    if !is_adesh_runtime_handle(target) && !immediate::is_immediate(target)
        || instance_slots::may_be_in_slot(target)
        || raw_args.len() > 2
    {
        return None;
    }
    let mut bytes = [0; 8];
    let short = immediate::text(target, &mut bytes);
    if short.is_none() && immediate::is_immediate(target) {
        return None;
    }
    if let [word] = raw_args
        && matches!(
            method,
            "split"
                | "includes"
                | "contains"
                | "startsWith"
                | "endsWith"
                | "indexOf"
                | "lastIndexOf"
        )
    {
        let search = |text: &str, pattern: &str| match method {
            "split" => Some(sequence_methods::split(text, pattern)),
            _ => sequence_methods::search(text, method, pattern),
        };
        // An inline receiver or two handles on the same shard need only one
        // lock. Borrow both texts even for s.split(s), and store after unlock.
        let mut inline = [0; 8];
        let mut buffer = [0; 64];
        // Reuse bounded storage across long cross-shard searches. Take the
        // buffer out of TLS so no borrow spans a lock or a nested call.
        thread_local! {
            static PATTERN: std::cell::Cell<String> = const { std::cell::Cell::new(String::new()) };
        }
        let mut owned = String::new();
        let pattern = if let Some(text) = immediate::text(*word, &mut inline) {
            Some(text)
        } else if is_plain(*word) {
            let shard = lock_shard(*word);
            match &shard.values.get(word)?.value {
                RuntimeValue::String(pattern)
                    if short.is_some() || shard_index(target) == shard_index(*word) =>
                {
                    let text = match short {
                        Some(text) => text,
                        None => match &shard.values.get(&target)?.value {
                            RuntimeValue::String(text) => text,
                            _ => return None,
                        },
                    };
                    let found = search(text, pattern);
                    drop(shard);
                    return found.map(aot_store_value);
                }
                // Distinct shards must never be held together.
                RuntimeValue::String(s) if s.len() <= buffer.len() => {
                    let slice = &mut buffer[..s.len()];
                    slice.copy_from_slice(s.as_bytes());
                    core::str::from_utf8(slice).ok()
                }
                RuntimeValue::String(s) => {
                    owned = PATTERN.try_with(std::cell::Cell::take).unwrap_or_default();
                    owned.push_str(s);
                    Some(owned.as_str())
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(pattern) = pattern {
            let found = match short {
                Some(text) => search(text, pattern),
                None => match &lock_shard(target).values.get(&target)?.value {
                    RuntimeValue::String(text) => search(text, pattern),
                    _ => return None,
                },
            };
            if !owned.is_empty() && owned.capacity() <= 4096 {
                owned.clear();
                let _ = PATTERN.try_with(|slot| slot.set(owned));
            }
            return found.map(aot_store_value);
        }
    }
    // Other methods may be invoked on non-text receivers. Determine that
    // before materializing their arguments.
    if short.is_none()
        && !matches!(
            &lock_shard(target).values.get(&target)?.value,
            RuntimeValue::String(_)
        )
    {
        return None;
    }
    let mut args = [RuntimeValue::Null, RuntimeValue::Null];
    for (arg, &raw) in args.iter_mut().zip(raw_args) {
        *arg = match immediate::integer(raw) {
            Some(number) => RuntimeValue::Int(number),
            None => stored_value(raw),
        };
    }
    let args = &args[..raw_args.len()];
    let run = |text: &str| match sequence_methods::part(text, method, args) {
        Ok(Some(part)) => match immediate::encode_str(part) {
            Some(word) => Ok(word),
            None => Err(Some(Ok(RuntimeValue::String(part.to_string())))),
        },
        _ => Err(sequence_methods::string_method(text, method, args)),
    };
    // Nothing can be stored while the shard is locked.
    let outcome = match short {
        Some(text) => run(text),
        None => match &lock_shard(target).values.get(&target)?.value {
            RuntimeValue::String(text) => run(text),
            _ => return None,
        },
    };
    let outcome = match outcome {
        Ok(word) => return Some(word),
        Err(outcome) => outcome,
    };
    Some(match outcome? {
        Ok(value) => aot_store_value(value),
        Err(message) => fail_invalid_index(&message),
    })
}

/// `push` and `pop` of an array in the handle table. `None`, and nothing
/// happened, for everything else.
fn call_array_method(
    target: u64,
    method: &str,
    raw_args: &[u64],
    want_result: bool,
) -> Option<u64> {
    if !is_plain(target) {
        return None;
    }
    match (method, raw_args) {
        ("push" | "append", [item]) => {
            let is_array = matches!(
                lock_shard(target).values.get(&target)?.value,
                RuntimeValue::Array(_)
            );
            if !is_array {
                return None;
            }
            let mut item = Some(stored_value(*item));
            let outcome = with_value_mut(target, |value| {
                let RuntimeValue::Array(items) = value else {
                    return None;
                };
                items.extend(item.take());
                Some(if want_result {
                    RuntimeValue::Array(items.clone())
                } else {
                    RuntimeValue::Null
                })
            });
            // An item that was not stored is dropped here, after the lock.
            drop(item);
            outcome.flatten().map(aot_store_value)
        }
        ("pop", []) => {
            let outcome = with_value_mut(target, |value| match value {
                RuntimeValue::Array(items) => Some(items.pop()),
                _ => None,
            });
            Some(match outcome.flatten()? {
                Some(last) => aot_store_value(last),
                None => fail_invalid_index(ERR_POP_FROM_EMPTY),
            })
        }
        _ => None,
    }
}

/// Call a method of a runtime value. `want_result` is false when the caller
/// drops the result: a changed receiver is then not returned a second time.
// The native compiler's method_entry selects FULL=false only for read-only
// sequence names. Keep unrelated mutation, thread, date and network code out.
// Both paths still check stored closures and dispatch on the actual value.
fn call_named_method<const FULL: bool>(
    target_handle: u64,
    method_name: &str,
    raw_args: &[u64],
    want_result: bool,
) -> u64 {
    if FULL && weak_instance::is_operation(method_name) {
        return weak_instance::call(target_handle, method_name);
    }
    if FULL
        && raw_args.is_empty()
        && let Some(operation) = weak_instance::operation_for(method_name)
        && weak_instance::is_observer(target_handle)
    {
        return weak_instance::call(target_handle, operation);
    }
    if let Some(result) = FULL
        .then(|| call_array_method(target_handle, method_name, raw_args, want_result))
        .flatten()
        .or_else(|| call_text_method(target_handle, method_name, raw_args))
    {
        return result;
    }
    let args: Vec<RuntimeValue> = raw_args.iter().map(|&h| stored_value(h)).collect();
    // `object.f(x)` calls the function that the object holds as `f`.
    let held = with_value(target_handle, |target| match target {
        RuntimeValue::Object(fields) => match fields.get(method_name) {
            Some(value @ (RuntimeValue::Closure(_) | RuntimeValue::Function(_))) => {
                Callable::from_value(value)
            }
            _ => None,
        },
        _ => None,
    });
    if let Some(function) = held.flatten() {
        // Closures take integers as words.
        let words = raw_args
            .iter()
            .zip(&args)
            .map(|(&word, value)| match value {
                RuntimeValue::Int(number) | RuntimeValue::I64(number) => *number,
                _ => word as i64,
            });
        return function.call(&words.collect::<Vec<_>>());
    }
    if FULL {
        // Destructors run after the lock is released.
        let mut dropped = Vec::new();
        let in_place = |target: &mut RuntimeValue| {
            let result = method_in_place(target, method_name, &args, &mut dropped)?;
            let receiver = match result {
                MethodResult::Receiver if want_result => Some(target.clone()),
                _ => None,
            };
            Some((result, receiver))
        };
        let outcome = with_value_mut(target_handle, in_place);
        drop(dropped);
        if let Some(Some((result, receiver))) = outcome {
            return match result {
                MethodResult::Value(value) => aot_store_value(value),
                MethodResult::Receiver => aot_store_value(receiver.unwrap_or(RuntimeValue::Null)),
                MethodResult::Fail(message) => fail_invalid_index(message),
            };
        }
    }
    let mut target_val = unpack_aot_arg(target_handle);
    if let RuntimeValue::Enum(value) = &target_val {
        target_val = value.to_object();
    }
    if FULL {
        let mut dropped = Vec::new();
        // A container that is not in the handle table is a copy already.
        match method_in_place(&mut target_val, method_name, &args, &mut dropped) {
            Some(MethodResult::Value(value)) => return aot_store_value(value),
            Some(MethodResult::Receiver) => return aot_store_value(target_val),
            Some(MethodResult::Fail(message)) => return fail_invalid_index(message),
            None => {}
        }

        // A thread is an integer.
        if method_name == "join"
            && args.is_empty()
            && let RuntimeValue::Int(id) | RuntimeValue::I64(id) = target_val
        {
            let result = threading::adesh_thread_join(id as u64);
            return aot_store_value(words::take_owned(result));
        }
    }
    let result = match &target_val {
        RuntimeValue::Array(items) => sequence_methods::array_method(items, method_name, &args),
        RuntimeValue::String(text) => sequence_methods::string_method(text, method_name, &args),
        RuntimeValue::Set(items) => sequence_methods::set_method(items, method_name, &args),
        _ => None,
    };
    match result {
        Some(Ok(value)) => return aot_store_value(value),
        Some(Err(message)) => return fail_invalid_index(&message),
        None => {}
    }

    if !FULL {
        // Standard-library objects may omit optional methods.
        return match &target_val {
            RuntimeValue::Object(map)
                if has_hidden_key(map) && !map.contains_key(CLASS_TAG_KEY) =>
            {
                aot_store_value(RuntimeValue::Null)
            }
            _ => fail_unknown_method(method_name),
        };
    }

    if method_name == "__new_date" {
        // Prefer an explicit match over `unwrap_or_else(aot_date_now)`:
        // `aot_date_now` is `extern "C"` and is not a Rust `FnOnce()` closure
        // (clippy's redundant_closure suggestion would not compile).
        let ms = match args.first().and_then(|v| {
            if let RuntimeValue::String(s) = v {
                chrono::DateTime::parse_from_rfc3339(s)
                    .ok()
                    .map(|d| d.timestamp_millis())
            } else {
                v.as_i64()
            }
        }) {
            Some(ms) => ms,
            None => aot_date_now(),
        };
        let mut map = BTreeMap::new();
        map.insert("__date_ts".to_string(), RuntimeValue::Int(ms));
        return aot_store_value(RuntimeValue::Object(map.into()));
    }
    if let RuntimeValue::Object(map) = &target_val
        && let Some(result) = date_method(map, method_name)
    {
        return aot_store_value(result);
    }

    match target_val {
        RuntimeValue::Array(arr) => match method_name {
            "map" | "filter" => match args.first().and_then(Callable::from_value) {
                Some(callback) if method_name == "map" => map(target_handle, &callback),
                Some(callback) => filter(target_handle, &callback),
                None => aot_store_value(RuntimeValue::Array(arr)),
            },
            "reduce" => {
                let Some(callback) = args.first().and_then(Callable::from_value) else {
                    return aot_store_value(RuntimeValue::Null);
                };
                let mut items = arr.into_iter();
                let init = args.get(1).cloned().or_else(|| items.next());
                reduce(&callback, items, init.unwrap_or(RuntimeValue::Null))
            }
            "join" => {
                let sep = match args.first() {
                    Some(RuntimeValue::String(sep)) => sep.as_str(),
                    _ => ",",
                };
                // Manual concat: avoid the generic `join` helper (see note in
                // `as_string` about the missing archive symbol).
                let mut out = String::new();
                for (i, x) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push_str(sep);
                    }
                    out.push_str(&x.as_string());
                }
                aot_store_value(RuntimeValue::String(out))
            }
            _ => fail_unknown_method(method_name),
        },
        RuntimeValue::Set(_) => fail_unknown_method(method_name),
        RuntimeValue::Object(mut map) => {
            #[cfg(not(target_arch = "wasm32"))]
            if (map.contains_key("__net_kind")
                || map.contains_key("__net_module")
                || map.contains_key("__url_kind")
                || map.contains_key("__net_callable"))
                && let Some(res) = crate::net::obj_bridge::dispatch_method(
                    target_handle,
                    &mut map,
                    method_name,
                    &args,
                )
            {
                return aot_store_value(res);
            }
            #[cfg(target_arch = "wasm32")]
            if let Some(RuntimeValue::String(kind)) = map.get("__net_kind")
                && kind == "URL"
                && let Some(RuntimeValue::Int(id)) = map.get("__net_id")
                && let Some(res) = crate::url::c_abi::dispatch_url_method(*id, method_name, &args)
            {
                return aot_store_value(res);
            }
            match method_name {
                "keys" | "values" | "entries" | "len" | "length" => {
                    map.remove(CLASS_TAG_KEY);
                    match method_name {
                        "keys" => aot_store_value(RuntimeValue::Array(
                            map.keys()
                                .map(|k| RuntimeValue::String(k.to_string()))
                                .collect(),
                        )),
                        "values" => {
                            aot_store_value(RuntimeValue::Array(map.values().cloned().collect()))
                        }
                        "entries" => aot_store_value(RuntimeValue::Array(
                            map.iter()
                                .map(|(k, v)| {
                                    RuntimeValue::Tuple(
                                        vec![RuntimeValue::String(k.to_string()), v.clone()].into(),
                                    )
                                })
                                .collect(),
                        )),
                        _ => aot_store_value(RuntimeValue::Int(map.len() as i64)),
                    }
                }
                "get" => {
                    let val = if let Some(k) = args.first() {
                        map.get(&k.as_string())
                            .cloned()
                            .unwrap_or(RuntimeValue::Null)
                    } else {
                        RuntimeValue::Null
                    };
                    aot_store_value(val)
                }
                "set" => {
                    if let (Some(k), Some(v)) = (args.first(), args.get(1)) {
                        map.insert(k.as_string(), v.clone());
                    }
                    aot_update_value(target_handle, RuntimeValue::Object(map.clone()));
                    aot_store_value(RuntimeValue::Object(map))
                }
                "has" | "hasOwnProperty" | "hasKey" | "containsKey" => {
                    let has = if let Some(k) = args.first() {
                        map.contains_key(&k.as_string())
                    } else {
                        false
                    };
                    aot_store_value(RuntimeValue::Bool(has))
                }
                // An object of the standard library may lack an optional method.
                _ if has_hidden_key(&map) && !map.contains_key(CLASS_TAG_KEY) => {
                    aot_store_value(RuntimeValue::Null)
                }
                _ => fail_unknown_method(method_name),
            }
        }
        RuntimeValue::String(_) => fail_unknown_method(method_name),
        other => {
            // AOT `ATP.listen` / `ATP.connect` return raw C-ABI handles.
            // OOP calls such as `server.localPort()` arrive here as integers.
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(id) = other.as_i64()
                && let Some(result) =
                    crate::net::c_abi::dispatch_raw_atp_method(id, method_name, &args)
            {
                return aot_store_value(result);
            }
            match number_methods::call(&other, method_name, &args) {
                Some(Ok(value)) => aot_store_value(value),
                Some(Err(message)) => fail_invalid_index(&message),
                None if method_name == "toString" => {
                    aot_store_value(RuntimeValue::String(other.as_string()))
                }
                None => fail_unknown_method(method_name),
            }
        }
    }
}

// ============================================================================
// Input & Type Conversions
// ============================================================================

static MOCK_INPUT_QUEUE: RuntimeMutex<std::collections::VecDeque<String>> =
    RuntimeMutex::new(std::collections::VecDeque::new());

fn get_mock_input_queue() -> RuntimeMutexGuard<'static, std::collections::VecDeque<String>> {
    MOCK_INPUT_QUEUE.lock()
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_input_mock(val_handle: u64) -> u64 {
    let val = unpack_aot_arg(val_handle);
    let mut q = get_mock_input_queue();
    if let RuntimeValue::Array(arr) = val {
        for item in arr {
            q.push_back(item.as_string());
        }
    } else {
        q.push_back(val.as_string());
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_input(prompt_handle: u64) -> u64 {
    // FFI trap: `print!` panics when writing to stdout fails (broken pipe).
    ffi_guard(|| {
        let prompt = if prompt_handle != 0 {
            get_string_val(prompt_handle).unwrap_or_default()
        } else {
            String::new()
        };
        if !prompt.is_empty() {
            print!("{}", prompt);
            let _ = std::io::stdout().flush();
        }
        let mut q = get_mock_input_queue();
        if let Some(mock_val) = q.pop_front() {
            return aot_store_value(RuntimeValue::String(mock_val));
        }
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        if line.ends_with('\n') {
            line.pop();
            if line.ends_with('\r') {
                line.pop();
            }
        }
        aot_store_value(RuntimeValue::String(line))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_to_int(val_handle: u64) -> i64 {
    with_arg(val_handle, |val| match val {
        RuntimeValue::Int(i) | RuntimeValue::I64(i) => *i,
        RuntimeValue::I32(i) => *i as i64,
        RuntimeValue::I16(i) => *i as i64,
        RuntimeValue::I8(i) => *i as i64,
        RuntimeValue::U64(u) => *u as i64,
        RuntimeValue::U32(u) => *u as i64,
        RuntimeValue::U16(u) => *u as i64,
        RuntimeValue::U8(u) => *u as i64,
        RuntimeValue::Float(f) | RuntimeValue::F64(f) => *f as i64,
        RuntimeValue::F32(f) => *f as i64,
        RuntimeValue::Bool(b) => {
            if *b {
                1
            } else {
                0
            }
        }
        RuntimeValue::String(s) => s
            .trim()
            .parse::<i64>()
            .unwrap_or_else(|_| s.trim().parse::<f64>().map(|f| f as i64).unwrap_or(0)),
        _ => 0,
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_to_float(val_handle: u64) -> f64 {
    with_arg(val_handle, |val| match val {
        RuntimeValue::Float(f) | RuntimeValue::F64(f) => *f,
        RuntimeValue::F32(f) => *f as f64,
        RuntimeValue::Int(i) | RuntimeValue::I64(i) => *i as f64,
        RuntimeValue::I32(i) => *i as f64,
        RuntimeValue::I16(i) => *i as f64,
        RuntimeValue::I8(i) => *i as f64,
        RuntimeValue::U64(u) => *u as f64,
        RuntimeValue::U32(u) => *u as f64,
        RuntimeValue::U16(u) => *u as f64,
        RuntimeValue::U8(u) => *u as f64,
        RuntimeValue::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        RuntimeValue::String(s) => s.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_to_string(val_handle: u64) -> u64 {
    let text = aot_value_as_string(val_handle).unwrap_or_else(|| {
        if val_handle == 0 {
            "null".to_string()
        } else {
            (val_handle as i64).to_string()
        }
    });
    aot_store_value(RuntimeValue::String(text))
}

#[unsafe(no_mangle)]
pub extern "C" fn aot_to_bool(val_handle: u64) -> i64 {
    i64::from(with_arg(val_handle, RuntimeValue::is_truthy))
}

/// Saturating `f64 -> i64` conversion matching Rust/AdeshLang interpreter semantics:
/// `NaN -> 0`, `+Inf -> i64::MAX`, `-Inf -> i64::MIN`, finite out-of-range saturates.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_f64_to_i64(val: f64) -> i64 {
    val as i64
}

/// Saturating `f64 -> u64` conversion matching Rust/AdeshLang interpreter semantics:
/// `NaN -> 0`, `-Inf / negative -> 0`, `+Inf -> u64::MAX`.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_f64_to_u64(val: f64) -> u64 {
    val as u64
}

/// Saturating `f32 -> i64` conversion matching Rust/AdeshLang interpreter semantics.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_f32_to_i64(val: f32) -> i64 {
    val as i64
}

/// Saturating `f32 -> u64` conversion matching Rust/AdeshLang interpreter semantics.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_f32_to_u64(val: f32) -> u64 {
    val as u64
}

/// Check whether `handle` refers to a live, valid runtime value handle.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_is_valid_handle(handle: u64) -> i32 {
    ffi_guard(|| if aot_value_exists(handle) { 1 } else { 0 })
}

/// Check whether `[ptr + offset, ptr + offset + access_size)` lies strictly
/// within a live tracked, raw AOT, or ABI-allocated heap block (supports
/// both base pointers and interior pointers).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_check_bounds(ptr: i64, offset: i64, access_size: i64) -> i32 {
    ffi_guard(|| {
        if ptr == 0 || offset < 0 || access_size <= 0 {
            return 0;
        }
        let addr = ptr as usize;
        if (addr as u64) < 0x1000 || is_handle_tagged(addr as u64) {
            return 0;
        }
        let Some(rel_end) = (offset as usize).checked_add(access_size as usize) else {
            return 0;
        };
        let check_region = |base: usize, size: usize| -> bool {
            if addr < base {
                return false;
            }
            let Some(end) = (addr - base).checked_add(rel_end) else {
                return false;
            };
            end <= size
        };
        {
            let map = lock_tracked_allocations();
            if let Some((&base, alloc)) = map.range(..=addr).next_back()
                && check_region(base, alloc.size)
            {
                return 1;
            }
        }
        if let Some((base, size)) = native_abi::lookup_raw_aot_alloc_bounds(addr)
            && check_region(base, size)
        {
            return 1;
        }
        if let Some((base, size)) = abi::lookup_abi_mem_alloc_bounds(addr)
            && check_region(base, size)
        {
            return 1;
        }
        0
    })
}

/// Validate an enum cell pointer and read its discriminant tag safely.
/// Returns `-1` if `enum_ptr` is null, unaligned, stale/forged, unreadable,
/// or `tag < 0` or `tag >= max_variants` (when `max_variants > 0`).
///
/// # Safety
/// `enum_ptr` may be untrusted; this function checks alignment, allocation
/// bounds, and readable memory range before dereferencing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adesh_rt_enum_check_tag(enum_ptr: *const i64, max_variants: i64) -> i64 {
    ffi_guard(|| {
        if enum_ptr.is_null() {
            return -1;
        }
        let addr = enum_ptr as usize;
        if (addr as u64) < 0x1000
            || is_handle_tagged(addr as u64)
            || !addr.is_multiple_of(core::mem::align_of::<i64>())
        {
            return -1;
        }
        if let Some(alloc) = lock_tracked_allocations().get(&addr)
            && alloc.size < core::mem::size_of::<i64>()
        {
            return -1;
        }
        if !is_readable_ptr_range(enum_ptr as *const u8, core::mem::size_of::<i64>()) {
            return -1;
        }
        let tag = unsafe { *enum_ptr };
        if tag < 0 || (max_variants > 0 && tag >= max_variants) {
            return -1;
        }
        tag
    })
}

// ============================================================================
// Audit Regression Tests
// ============================================================================

#[cfg(test)]
mod test_process;

#[cfg(test)]
mod audit_tests {
    use super::*;
    use crate::test_process::alone;

    // The handle store and ARC map are process-global. Tests that count what is
    // in them run `alone`: tests of other modules do not take this lock.
    static TEST_LOCK: RuntimeMutex<()> = RuntimeMutex::new(());

    fn locked<R>(body: impl FnOnce() -> R) -> R {
        let _guard = TEST_LOCK.lock();
        body()
    }

    fn str_handle(s: &str) -> u64 {
        aot_store_value(RuntimeValue::String(s.to_string()))
    }

    fn int_handle(i: i64) -> u64 {
        aot_store_value(RuntimeValue::Int(i))
    }

    #[test]
    fn audit_sharded_store_free_range_and_live_handles() {
        alone(|| {
            // Integers this wide are table entries; small ones are immediates.
            let wide = |n: i64| RuntimeValue::Int(i64::MAX - n);
            let base = aot_live_handles();
            let h1 = aot_store_value(wide(11));
            let h2 = aot_store_value(wide(22));
            let h3 = aot_store_value(wide(33));
            assert!(h2 > h1 && h3 > h2, "handles must stay sequential");
            assert_eq!(aot_live_handles(), base + 3);
            assert_eq!(aot_get_value(h2), Some(wide(22)));

            // [h1, h3) removes h1 and h2 exactly.
            assert_eq!(unsafe { aot_free_range(h1, h3) }, 2);
            assert_eq!(aot_get_value(h1), None);
            assert_eq!(aot_get_value(h2), None);
            assert_eq!(aot_get_value(h3), Some(wide(33)));

            // Double frees must be harmless no-ops, never panics.
            aot_free_handle(h1);
            aot_free_handle(h1);
            assert_eq!(unsafe { aot_free_range(h1, h3) }, 0);
            aot_free_handle(h3);
            assert_eq!(aot_live_handles(), base);

            // Degenerate range is a no-op.
            assert_eq!(unsafe { aot_free_range(50, 50) }, 0);
            assert_eq!(unsafe { aot_free_range(60, 50) }, 0);
        });
    }

    fn ints(n: i64) -> RuntimeValue {
        RuntimeValue::Array((0..n).map(RuntimeValue::Int).collect())
    }

    fn elements(handle: u64) -> *const RuntimeValue {
        match with_value(handle, |v| match v {
            RuntimeValue::Array(items) => Some(items.as_ptr()),
            _ => None,
        }) {
            Some(Some(elements)) => elements,
            _ => panic!("not an array"),
        }
    }

    #[test]
    fn element_access_neither_copies_nor_stores() {
        alone(|| {
            let array = aot_store_value(ints(1000));
            let before = elements(array);
            let live = aot_live_handles();
            // SAFETY: both functions accept any word.
            unsafe {
                for i in 0..1000 {
                    assert_eq!(aot_get_index_i64_unboxed(array, i), i as u64);
                    aot_set_index_i64(array, i, aot_make_i64(-i));
                    let index = aot_make_i64(i);
                    aot_set_index(array, index, aot_get_index(array, index));
                }
            }
            assert_eq!(aot_live_handles(), live, "scalars need no table entry");
            assert_eq!(elements(array), before, "the elements were copied");
            assert_eq!(unsafe { aot_get_index_i64_unboxed(array, 7) }, -7i64 as u64);
            aot_free_handle(array);
        });
    }

    #[test]
    fn storing_an_array_in_itself_stores_its_previous_value() {
        locked(|| {
            let a = aot_store_value(ints(2));
            // SAFETY: the function accepts any word.
            unsafe { aot_set_index_i64(a, 0, a) };
            let inner = with_value(a, |v| match v {
                RuntimeValue::Array(items) => items[0].clone(),
                _ => RuntimeValue::Null,
            });
            assert_eq!(inner, Some(ints(2)), "a cycle or a lost element");
            aot_free_handle(a);
        });
    }

    #[test]
    fn a_write_does_not_reach_values_read_before_it() {
        locked(|| {
            let a = aot_store_value(RuntimeValue::Array(vec![ints(3)].into()));
            // SAFETY: the functions accept any word.
            unsafe {
                let row = aot_get_index(a, aot_make_i64(0));
                aot_set_index_i64(row, 1, aot_make_i64(50));
                assert_eq!(
                    aot_get_value(a),
                    Some(RuntimeValue::Array(vec![ints(3)].into()))
                );
                assert_eq!(aot_get_index_i64_unboxed(row, 1), 50);
                aot_free_handle(row);
            }
            aot_free_handle(a);
        });
    }

    #[test]
    fn a_scan_of_a_string_reads_characters_not_bytes() {
        locked(|| {
            for text in ["plain ascii text".to_string(), "né à la mode".into(), {
                let mut long = "a".repeat(700);
                long.push('é');
                long + "bc"
            }] {
                let s = aot_store_value(RuntimeValue::String(text.clone()));
                for (i, c) in text.chars().enumerate() {
                    // SAFETY: the function accepts any word.
                    let read = unsafe { aot_get_index_i64_unboxed(s, i as i64) };
                    assert_eq!(
                        aot_value_as_string(read),
                        Some(c.to_string()),
                        "{text}[{i}]"
                    );
                }
                aot_free_handle(s);
            }
        });
    }

    #[test]
    fn long_patterns_work_for_aliases_inline_and_stored_receivers() {
        locked(|| {
            let long = "日😀".repeat(64);
            let pattern = str_handle(&long);
            let inline = str_handle("abc");
            let stored = str_handle(&format!("prefix{long}"));
            for (receiver, expected) in [(pattern, true), (inline, false), (stored, true)] {
                let result = call_text_method(receiver, "endsWith", &[pattern]).unwrap();
                assert!(
                    matches!(aot_get_value(result),Some(RuntimeValue::Bool(b)) if b == expected)
                );
                aot_free_handle(result);
            }
            for other in ["x".repeat(1024), "日".repeat(2000), long.clone()] {
                let needle = str_handle(&other);
                let result = call_text_method(stored, "endsWith", &[needle]).unwrap();
                assert!(
                    matches!(aot_get_value(result),Some(RuntimeValue::Bool(b)) if b == (other == long))
                );
                aot_free_handle(result);
                aot_free_handle(needle);
            }
            let parts = call_text_method(pattern, "split", &[pattern]).unwrap();
            assert!(
                matches!(aot_get_value(parts),Some(RuntimeValue::Array(items)) if items.len()==2)
            );
            for h in [parts, stored, inline, pattern] {
                aot_free_handle(h);
            }
        });
    }

    #[test]
    fn text_is_measured_and_indexed_in_any_order() {
        locked(|| {
            let mut text = "a".repeat(300) + "é€😀z";
            let s = aot_store_value(RuntimeValue::String(text.clone()));
            for step in 0..40 {
                let chars: Vec<char> = text.chars().collect();
                assert_eq!(text_length(s), Some(chars.len() as i64));
                for at in [step * 7 % 310, 303, 302, 0, chars.len() - 1, 299, 300] {
                    let expected = chars.get(at).copied();
                    let mut shard = lock_shard(s);
                    assert_eq!(shard.char_at(s, at), expected, "{step} {at}");
                    assert!(shard.text.ascii <= 300);
                }
                assert_eq!(lock_shard(s).char_at(s, chars.len()), None);
                let more = ["", "b", "ü", "日本"][step % 4];
                assert!(append_if_only_owner(s, more));
                text.push_str(more);
            }
            aot_free_handle(s);
        });
    }

    #[test]
    fn a_changed_string_is_scanned_again() {
        locked(|| {
            let s = aot_store_value(RuntimeValue::String("abcdefgh".into()));
            // SAFETY: the function accepts any word.
            let read = |i| aot_value_as_string(unsafe { aot_get_index_i64_unboxed(s, i) });
            assert_eq!(read(2).as_deref(), Some("c"));
            aot_update_value(s, RuntimeValue::String("éèàbcdef".into()));
            assert_eq!(read(2).as_deref(), Some("à"));
            aot_free_handle(s);
        });
    }

    #[test]
    fn push_and_pop_change_the_receiver_in_place() {
        locked(|| {
            let a = aot_store_value(ints(100));
            let push = aot_store_value(RuntimeValue::String("append".into()));
            let pop = aot_store_value(RuntimeValue::String("pop".into()));
            let item = aot_make_i64(7);
            // SAFETY: `item` outlives the call and is one readable word.
            let changed = unsafe { aot_call_method(a, push, &item, 1) };
            assert_eq!(aot_len(a), 101);
            assert_eq!(aot_len(changed), 101, "push returns the updated array");
            // SAFETY: no arguments are passed.
            let popped = unsafe { aot_call_method(a, pop, std::ptr::null(), 0) };
            assert_eq!(aot_get_value(popped), Some(RuntimeValue::Int(7)));
            assert_eq!(aot_len(a), 100);
            assert_eq!(aot_len(changed), 101, "the earlier result is its own value");
            for handle in [a, push, pop, changed] {
                aot_free_handle(handle);
            }
        });
    }

    #[test]
    fn audit_arc_weak_protocol() {
        alone(|| {
            let base = aot_live_handles();
            let v = int_handle(42);
            let strong = adesh_rt_arc_new(v);
            assert_eq!(adesh_rt_arc_strong_count(strong), 1);
            assert_eq!(adesh_rt_arc_weak_count(strong), 0);

            let replacement = int_handle(99);
            assert_eq!(adesh_rt_arc_set(strong, replacement), 0);
            let updated = adesh_rt_arc_get(strong);
            assert_eq!(aot_get_value(updated), Some(RuntimeValue::Int(99)));
            aot_free_handle(updated);

            let weak = adesh_rt_weak_new(strong);
            assert_eq!(weak, strong);
            assert_eq!(adesh_rt_arc_weak_count(strong), 1);

            // Upgrade works while the block is alive and bumps strong.
            assert_eq!(adesh_rt_weak_upgrade(weak), strong);
            assert_eq!(adesh_rt_arc_strong_count(strong), 2);

            // Drop both strong refs: the block dies and the value moves out.
            assert_eq!(adesh_rt_arc_drop(strong), 0);
            assert_eq!(adesh_rt_arc_drop(strong), 0);
            assert_eq!(adesh_rt_arc_strong_count(strong), 0);

            // A dangling weak ref must NOT resurrect the dead block.
            assert_eq!(adesh_rt_weak_upgrade(weak), 0);
            assert_eq!(adesh_rt_arc_clone(strong), 0); // dead block cannot be cloned
            assert_eq!(adesh_rt_arc_strong_count(strong), 0);
            assert_eq!(adesh_rt_weak_new(strong), 0);
            let got = adesh_rt_arc_get(strong);
            assert_eq!(aot_get_value(got), Some(RuntimeValue::Null));
            aot_free_handle(got);

            // Double drop is a safe no-op (count cannot drift negative).
            assert_eq!(adesh_rt_arc_drop(strong), 0);

            // The final weak drop releases the dead block from the map.
            assert_eq!(adesh_rt_weak_drop(weak), 0);
            // Weak underflow is clamped, not negative.
            assert_eq!(adesh_rt_weak_drop(weak), 0);
            assert_eq!(adesh_rt_arc_weak_count(strong), 0);
            let got2 = adesh_rt_arc_get(strong);
            assert_eq!(aot_get_value(got2), Some(RuntimeValue::Null));
            aot_free_handle(got2);

            // Unknown ids report failure without inventing references.
            assert_eq!(adesh_rt_weak_new(999_999), 0);
            assert_eq!(adesh_rt_weak_upgrade(999_999), 0);
            assert_eq!(adesh_rt_weak_drop(999_999), 0);

            aot_free_handle(v);
            aot_free_handle(replacement);
            // Exact equality only holds when every concurrent test also takes
            // TEST_LOCK before touching the global store. Assert no leak from
            // this test (count must not grow); tolerate ambient frees.
            let end = aot_live_handles();
            assert!(
                end <= base,
                "audit_arc_weak_protocol leaked handles: base={base} end={end}"
            );
        });
    }

    #[test]
    fn ring_buffer_pop_moves_the_value_out_of_the_slot() {
        let mut buffer = vec![RuntimeValue::Int(42)];
        let (mut head, mut tail, mut count) = (0, 1, 1);
        let mut dropped = Vec::new();
        let value = ring_buffer_method(
            (&mut buffer, &mut head, &mut tail, &mut count, 2),
            "pop",
            &[],
            &mut dropped,
        );
        assert_eq!(value, RuntimeValue::Int(42));
        assert_eq!(buffer[0], RuntimeValue::Null);
        assert_eq!(count, 0);
        assert!(dropped.is_empty());
    }

    #[test]
    fn cycle_break_releases_strong_cells_outside_registry_lock() {
        locked(|| {
            let owner = adesh_rt_arc_new(0);
            let strong = arc_cell::aot_arc_cell_new(adesh_rt_arc_clone(owner), 0);
            let weak = arc_cell::aot_arc_cell_new(adesh_rt_weak_new(owner), 1);
            let observer = adesh_rt_weak_new(owner);
            // SAFETY: Both names point to static, nul-terminated literals.
            let (name, variant) = unsafe {
                (
                    enum_value::Name::new(c"Edge".as_ptr() as u64),
                    enum_value::Name::new(c"Link".as_ptr() as u64),
                )
            };
            let payload =
                aot_store_value(RuntimeValue::Enum(Arc::new(enum_value::EnumValue::new(
                    name,
                    variant,
                    Some(RuntimeValue::Array(
                        vec![aot_get_value(strong).unwrap(), aot_get_value(weak).unwrap()].into(),
                    )),
                ))));
            adesh_rt_arc_set(owner, payload);
            for h in [payload, strong, weak] {
                aot_free_handle(h);
            }
            assert_eq!(adesh_rt_arc_detect_cycle(owner), 1);
            assert_eq!(adesh_rt_arc_break_cycle(owner), 1);
            assert_eq!(adesh_rt_arc_strong_count(owner), 1);
            assert_eq!(adesh_rt_arc_weak_count(owner), 2);
            assert_eq!(adesh_rt_arc_detect_cycle(owner), 0);
            adesh_rt_arc_drop(owner);
            assert_eq!(adesh_rt_weak_upgrade(observer), 0);
            adesh_rt_weak_drop(observer);
        });
    }

    #[test]
    fn cycle_break_visits_queues_heaps_and_live_ring_slots() {
        locked(|| {
            let seed = int_handle(1);
            let owner = adesh_rt_arc_new(seed);
            aot_free_handle(seed);
            let edge = RuntimeValue::U64(owner);
            let payload = aot_store_value(RuntimeValue::Array(
                vec![
                    RuntimeValue::RingBuffer {
                        buffer: vec![edge.clone(), edge.clone(), edge.clone()],
                        head: 2,
                        tail: 1,
                        count: 2,
                        cap: 3,
                    },
                    RuntimeValue::BinaryHeap([OrderedValue(edge.clone())].into()),
                    RuntimeValue::PriorityQueue(
                        [PriorityItem {
                            item: edge,
                            priority: 1,
                        }]
                        .into(),
                    ),
                ]
                .into(),
            ));
            adesh_rt_arc_set(owner, payload);
            aot_free_handle(payload);
            let found = adesh_rt_arc_detect_cycle(owner);
            let cleared = adesh_rt_arc_break_cycle(owner);
            let remaining = adesh_rt_arc_detect_cycle(owner);
            adesh_rt_arc_drop(owner);
            assert_eq!(found, 1);
            assert_eq!(cleared, 4);
            assert_eq!(remaining, 0);
        });
    }

    #[test]
    fn audit_ring_buffer_zero_cap_is_total() {
        locked(|| {
            let name = str_handle("RingBuffer");
            let zero = int_handle(0); // zero capacity: used to panic on push/pop
            let rb = unsafe { aot_collections_new(name, [zero].as_ptr(), 1) };
            let item = int_handle(5);

            let push_m = str_handle("push");
            let _ = unsafe { aot_call_method(rb, push_m, [item].as_ptr(), 1) };
            let pop_m = str_handle("pop");
            let popped = unsafe { aot_call_method(rb, pop_m, std::ptr::null(), 0) };
            assert_eq!(aot_get_value(popped), Some(RuntimeValue::Null));
            let peek_m = str_handle("peek");
            let peeked = unsafe { aot_call_method(rb, peek_m, std::ptr::null(), 0) };
            assert_eq!(aot_get_value(peeked), Some(RuntimeValue::Null));

            // A normal ring still round-trips values.
            let cap8 = int_handle(8);
            let rb2 = unsafe { aot_collections_new(name, [cap8].as_ptr(), 1) };
            let _ = unsafe { aot_call_method(rb2, push_m, [item].as_ptr(), 1) };
            let got = unsafe { aot_call_method(rb2, peek_m, std::ptr::null(), 0) };
            assert_eq!(aot_get_value(got), Some(RuntimeValue::Int(5)));
        });
    }

    #[test]
    fn audit_bitset_huge_index_is_total() {
        locked(|| {
            let name = str_handle("BitSet");
            let bs = unsafe { aot_collections_new(name, std::ptr::null(), 0) };
            let neg = int_handle(-1); // as_usize -> usize::MAX: used to panic
            let set_m = str_handle("set");
            let _ = unsafe { aot_call_method(bs, set_m, [neg].as_ptr(), 1) };
            let toggle_m = str_handle("toggle");
            let _ = unsafe { aot_call_method(bs, toggle_m, [neg].as_ptr(), 1) };
        });
    }

    #[test]
    fn audit_string_substring_boundaries() {
        locked(|| {
            // Positions count characters, as in the interpreter: byte 2 is
            // inside 'é'.
            let s = str_handle("héllo");
            let sub_m = str_handle("substring");
            let two = int_handle(2);
            let four = int_handle(4);
            let five = int_handle(5);

            let mid_char = unsafe { aot_call_method(s, sub_m, [two, four].as_ptr(), 2) };
            assert_eq!(
                aot_get_value(mid_char),
                Some(RuntimeValue::String("ll".to_string()))
            );

            let inverted = unsafe { aot_call_method(s, sub_m, [five, two].as_ptr(), 2) };
            assert_eq!(
                aot_get_value(inverted),
                Some(RuntimeValue::String(String::new()))
            );

            let whole = unsafe { aot_call_method(s, sub_m, std::ptr::null(), 0) };
            assert_eq!(
                aot_get_value(whole),
                Some(RuntimeValue::String("héllo".to_string()))
            );
        });
    }

    #[test]
    fn audit_parse_hex_color_is_total() {
        assert_eq!(parse_hex_color("#ff8000"), Some((255, 128, 0)));
        assert_eq!(parse_hex_color("fa0"), Some((255, 170, 0)));
        // Multi-byte UTF-8 in the color string used to panic the byte slicing.
        assert_eq!(parse_hex_color("aébcd"), None);
        assert_eq!(parse_hex_color(""), None);
        assert_eq!(parse_hex_color("zzzzzz"), None);
    }

    static TP_SUM: AtomicI64 = AtomicI64::new(0);

    extern "C" fn tp_callback(i: i64) {
        TP_SUM.fetch_add(i, Ordering::Relaxed);
    }

    #[test]
    fn audit_parallel_for_each_covers_range() {
        TP_SUM.store(0, Ordering::Relaxed);
        let rc = aot_parallel_for_each(0, 10_000, tp_callback as *const () as u64);
        assert_eq!(rc, 0);
        assert_eq!(TP_SUM.load(Ordering::Relaxed), 10_000 * 9_999 / 2);
    }

    #[test]
    fn audit_raw_integer_words_are_never_dereferenced_as_strings() {
        locked(|| {
            let raw = 0x20_000u64;
            assert_eq!(unpack_aot_arg(raw), RuntimeValue::Int(raw as i64));

            let wrapped = aot_wrap_ptr(raw);
            assert_eq!(aot_get_value(wrapped), Some(RuntimeValue::Int(raw as i64)));

            let args = [raw];
            let array = unsafe { aot_make_array(args.as_ptr(), args.len()) };
            assert_eq!(
                aot_get_value(array),
                Some(RuntimeValue::Array(
                    vec![RuntimeValue::Int(raw as i64)].into()
                ))
            );
            aot_free_handle(array);
            aot_free_handle(wrapped);
        });
    }

    #[test]
    fn audit_real_cstr_literal_still_unpacks_as_string() {
        locked(|| {
            let c = CString::new("adesh-literal").unwrap();
            let ptr = c.as_ptr() as u64;
            assert_eq!(
                unpack_aot_arg(ptr),
                RuntimeValue::String("adesh-literal".to_string())
            );
            // Explicit string ABI / wrap still boxes real pointers.
            let h = unsafe { aot_make_string(c.as_ptr()) };
            assert_eq!(
                aot_get_value(h),
                Some(RuntimeValue::String("adesh-literal".to_string()))
            );
            aot_free_handle(h);
        });
    }

    #[test]
    fn audit_get_index_non_numeric_uses_failure_convention() {
        locked(|| {
            aot_clear_exception();
            let arr = aot_store_value(RuntimeValue::Array(
                vec![RuntimeValue::Int(10), RuntimeValue::Int(20)].into(),
            ));
            let bad_idx = aot_store_value(RuntimeValue::Null);
            let got = unsafe { aot_get_index(arr, bad_idx) };
            // 0 used to signal failure, but it is also the word for an element
            // that holds integer 0, so compiled code could not tell them apart.
            assert_eq!(
                got, INDEX_ERROR_WORD,
                "invalid index must not read an element"
            );
            assert_eq!(aot_has_exception(), 1);
            let _ = aot_get_exception(); // clears pending
            aot_free_handle(arr);
            aot_free_handle(bad_idx);
        });
    }

    /// Runs `access` and returns the error text it left pending.
    fn index_error(access: impl FnOnce() -> u64) -> String {
        aot_clear_exception();
        assert_eq!(access(), INDEX_ERROR_WORD);
        assert_eq!(aot_has_exception(), 1);
        match with_current_exception(|exc| exc.take()) {
            Some(RuntimeValue::String(message)) => message,
            other => panic!("unexpected exception {other:?}"),
        }
    }

    #[test]
    fn index_access_outside_an_array_is_an_error_for_every_element_type() {
        alone(|| {
            let arrays = [
                vec![RuntimeValue::Int(1), RuntimeValue::Int(2)],
                vec![RuntimeValue::F64(1.5), RuntimeValue::F64(2.5)],
                vec![
                    RuntimeValue::String("a".into()),
                    RuntimeValue::String("b".into()),
                ],
                vec![
                    RuntimeValue::Array(vec![RuntimeValue::Int(1)].into()),
                    RuntimeValue::Array(vec![RuntimeValue::Int(2)].into()),
                ],
            ];
            for items in arrays {
                let arr = aot_store_value(RuntimeValue::Array(items.clone().into()));
                let before = aot_live_handles();
                for index in [2, 3, i64::MAX, -3, i64::MIN] {
                    let read = index_error(|| unsafe { aot_get_index_i64_unboxed(arr, index) });
                    assert_eq!(read, ERR_INDEX_OUT_OF_BOUNDS, "read {index}");
                }
                for index in [2, 3, i64::MAX] {
                    let write = index_error(|| unsafe { aot_set_index_i64(arr, index, 7) });
                    assert_eq!(write, ERR_INDEX_OUT_OF_BOUNDS, "write {index}");
                }
                for index in [-1, i64::MIN] {
                    let write = index_error(|| unsafe { aot_set_index_i64(arr, index, 7) });
                    assert_eq!(write, ERR_NEGATIVE_INDEX_WRITE, "write {index}");
                }
                assert_eq!(aot_live_handles(), before, "failed accesses leak handles");
                assert_eq!(aot_get_value(arr), Some(RuntimeValue::Array(items.into())));
                aot_free_handle(arr);
            }
        });
    }

    #[test]
    fn quick_index_preserves_short_text_and_negative_bounds() {
        locked(|| {
            let text = str_handle("a long text 日本語");
            assert!(
                matches!(quick_element(text,-2),Some(QuickElement::Value(RuntimeValue::String(s))) if s=="本")
            );
            assert!(quick_element(text, i64::MIN).is_none());
            aot_free_handle(text);
            let arr = aot_store_value(RuntimeValue::Array(
                vec![RuntimeValue::String("x".into()), RuntimeValue::Int(27)].into(),
            ));
            assert!(matches!(
                quick_element(arr, -2),
                Some(QuickElement::Word(_))
            ));
            assert!(quick_element(arr, i64::MIN).is_none());
            let item = aot_get_index_impl(arr, immediate::encode(&RuntimeValue::Int(-2)).unwrap());
            assert!(matches!(aot_get_value(item),Some(RuntimeValue::String(s)) if s=="x"));
            aot_free_handle(item);
            aot_free_handle(arr);
        });
    }

    #[test]
    fn arc_field_replacement_preserves_readers() {
        locked(|| {
            let obj = aot_store_value(RuntimeValue::Object(BTreeMap::new().into()));
            let shared = adesh_rt_arc_new(obj);
            let value = str_handle("a long string stored in a field");
            assert_eq!(aot_set_field_str(shared, c"key".as_ptr(), value), shared);
            aot_free_handle(value);
            let before = arc_get_runtime_value(shared).unwrap();
            assert_eq!(aot_set_field_i64(shared, c"key".as_ptr(), 7), shared);
            assert!(
                matches!(before,RuntimeValue::Object(fields) if matches!(fields.get("key"),Some(RuntimeValue::String(s)) if s=="a long string stored in a field"))
            );
            assert!(
                matches!(arc_get_runtime_value(shared),Some(RuntimeValue::Object(fields)) if matches!(fields.get("key"),Some(RuntimeValue::Int(7))))
            );
            adesh_rt_arc_drop(shared);
            aot_free_handle(obj);
        });
    }

    #[test]
    fn index_reads_count_from_the_end() {
        locked(|| {
            let arr = aot_store_value(RuntimeValue::Array(
                vec![RuntimeValue::Int(10), RuntimeValue::Int(20)].into(),
            ));
            assert_eq!(unsafe { aot_get_index_i64_unboxed(arr, -1) }, 20);
            assert_eq!(unsafe { aot_get_index_i64_unboxed(arr, -2) }, 10);
            aot_free_handle(arr);
        });
    }

    #[test]
    fn indexing_a_scalar_is_an_error() {
        locked(|| {
            let n = aot_store_value(RuntimeValue::Int(5));
            assert_eq!(
                index_error(|| unsafe { aot_get_index_i64_unboxed(n, 0) }),
                ERR_NOT_INDEXABLE
            );
            assert_eq!(
                index_error(|| unsafe { aot_set_index_i64(n, 0, 1) }),
                ERR_NOT_INDEX_ASSIGNABLE
            );
            aot_free_handle(n);
        });
    }

    #[test]
    fn arrays_beyond_a_million_elements_are_indexed_exactly() {
        locked(|| {
            let last = 1_000_000i64;
            let arr = aot_store_value(RuntimeValue::Array(
                (0..=last).map(RuntimeValue::Int).collect(),
            ));
            assert_eq!(aot_len(arr), last + 1);
            assert_eq!(unsafe { aot_get_index_i64_unboxed(arr, last) }, last as u64);
            index_error(|| unsafe { aot_get_index_i64_unboxed(arr, last + 1) });
            aot_free_handle(arr);
        });
    }

    /// A string literal is a bare pointer. Its bytes used to be read as an array
    /// header, so `"ab"` had length 25185 and no elements.
    #[test]
    fn string_literal_pointers_are_not_read_as_array_headers() {
        locked(|| {
            // Aligned, and zero-padded like a pooled literal.
            let words: [u64; 4] = [u64::from_le_bytes(*b"ab\0\0\0\0\0\0"), 0, 0, 0];
            let literal = words.as_ptr() as u64;
            assert_eq!(aot_len(literal), 2);
            let element = unsafe { aot_get_index_i64_unboxed(literal, 1) };
            assert_eq!(get_string_val(element).as_deref(), Some("b"));
            index_error(|| unsafe { aot_get_index_i64_unboxed(literal, 2) });
            let method = c"len";
            let len =
                unsafe { aot_call_method(literal, method.as_ptr() as u64, std::ptr::null(), 0) };
            assert_eq!(unsafe { aot_unbox(len) }, 2);
        });
    }

    #[test]
    fn audit_get_index_i64_unboxed_returns_float_bits() {
        locked(|| {
            let arr = aot_store_value(RuntimeValue::Array(
                vec![RuntimeValue::Int(7), RuntimeValue::F64(1.5)].into(),
            ));
            let i0 = unsafe { aot_get_index_i64_unboxed(arr, 0) };
            assert_eq!(i0, 7);
            let bits = unsafe { aot_get_index_i64_unboxed(arr, 1) };
            assert_eq!(bits, 1.5f64.to_bits());
            aot_free_handle(arr);
        });
    }

    #[test]
    fn audit_f64_as_string_keeps_trailing_dot() {
        locked(|| {
            let h = aot_make_f64(9.0);
            assert_eq!(aot_get_value(h), Some(RuntimeValue::F64(9.0)));
            assert_eq!(aot_get_value(h).unwrap().as_string(), "9.0");
            assert_eq!(float_text(32.0), "32.0");
            assert_eq!(float_text(3.5), "3.5");
            aot_free_handle(h);
        });
    }

    extern "C" fn audit_indirect_add(a: u64, b: u64, _c: u64, _d: u64) -> u64 {
        a.wrapping_add(b)
    }

    #[test]
    fn audit_call_indirect_raw_fn_ptr() {
        locked(|| {
            let fp = audit_indirect_add as *const () as u64;
            let got = unsafe { aot_call_indirect(fp, 20, 22, 0, 2) };
            assert_eq!(got, 42);
        });
    }

    #[test]
    fn audit_aot_make_array_null_nonzero_returns_zero() {
        locked(|| {
            // Nonzero count with a null buffer is an ABI error (same as spread),
            // not a silent empty array.
            assert_eq!(unsafe { aot_make_array(std::ptr::null(), 3) }, 0);
            let empty = unsafe { aot_make_array(std::ptr::null(), 0) };
            assert_eq!(
                aot_get_value(empty),
                Some(RuntimeValue::Array(Vec::new().into()))
            );
            aot_free_handle(empty);
        });
    }

    #[test]
    fn audit_ffi_rejects_impossible_slice_counts() {
        let count = isize::MAX as usize / std::mem::size_of::<u64>() + 1;
        let invalid_ptr = std::ptr::dangling::<u64>();
        assert_eq!(unsafe { aot_make_array(invalid_ptr, count) }, 0);
        assert_eq!(unsafe { aot_make_object(invalid_ptr, count) }, 0);
        assert_eq!(unsafe { aot_make_tuple(invalid_ptr, count) }, 0);
        assert_eq!(unsafe { aot_make_set(invalid_ptr, count) }, 0);
        assert_eq!(unsafe { aot_fs_path_join(invalid_ptr, count) }, 0);
        assert_eq!(unsafe { aot_collections_new(0, invalid_ptr, count) }, 0);
        assert_eq!(unsafe { aot_call_method(0, 0, invalid_ptr, count) }, 0);
        assert_eq!(
            unsafe { aot_print_with_options(invalid_ptr, i64::MAX, 0) },
            0
        );
    }

    #[test]
    fn audit_tracked_allocations_free_explicitly_and_at_scope_exit() {
        locked(|| {
            let scope = 70_001;
            assert_ne!(adesh_rt_scope_enter(scope), 0);
            let first = adesh_rt_alloc_tracked(32, 0);
            let second = adesh_rt_alloc_tracked(16, 0);
            assert_ne!(first, 0);
            assert_ne!(second, 0);
            assert_eq!(adesh_rt_validate_ptr(first, 0), 1);
            assert_eq!(adesh_rt_validate_ptr(second, 0), 1);

            adesh_rt_free_tracked(first, 0);
            assert_eq!(adesh_rt_validate_ptr(first, 0), 0);
            assert_eq!(adesh_rt_validate_ptr(second, 0), 1);

            adesh_rt_scope_exit(scope);
            assert_eq!(adesh_rt_validate_ptr(second, 0), 0);
        });
    }

    #[test]
    fn audit_nested_tracked_scopes_with_reused_ids_are_isolated() {
        locked(|| {
            let scope = 70_002;
            adesh_rt_scope_enter(scope);
            let outer = adesh_rt_alloc_tracked(8, 0);
            adesh_rt_scope_enter(scope);
            let inner = adesh_rt_alloc_tracked(8, 0);
            adesh_rt_scope_exit(scope);
            assert_eq!(adesh_rt_validate_ptr(inner, 0), 0);
            assert_eq!(adesh_rt_validate_ptr(outer, 0), 1);
            adesh_rt_scope_exit(scope);
            assert_eq!(adesh_rt_validate_ptr(outer, 0), 0);
        });
    }

    #[test]
    fn audit_object_field_updates_preserve_handle_identity() {
        locked(|| {
            let object = aot_store_value(RuntimeValue::Object(BTreeMap::new().into()));
            let field = str_handle("count");
            let value = int_handle(42);
            assert_eq!(aot_set_field(object, field, value), object);
            let got = aot_get_field(object, field);
            assert_eq!(got, 42);
            aot_free_handle(object);
            aot_free_handle(field);
            aot_free_handle(value);
        });
    }

    #[test]
    fn test_runtime_bitset_word_packing_and_popcnt() {
        let mut bs = RuntimeBitSet::new(128);
        assert_eq!(bs.len(), 128);
        assert_eq!(bs.words.len(), 2);
        assert_eq!(bs.count_ones(), 0);

        bs.set(0);
        bs.set(63);
        bs.set(64);
        bs.set(127);
        assert_eq!(bs.count_ones(), 4);
        assert!(bs.get(0));
        assert!(bs.get(63));
        assert!(bs.get(64));
        assert!(bs.get(127));
        assert!(!bs.get(1));
        assert!(!bs.get(62));

        bs.toggle(0);
        assert!(!bs.get(0));
        assert_eq!(bs.count_ones(), 3);

        bs.clear_bit(63);
        assert!(!bs.get(63));
        assert_eq!(bs.count_ones(), 2);

        bs.clear_all();
        assert_eq!(bs.count_ones(), 0);
        assert!(!bs.get(64));
    }

    #[test]
    fn test_cmp_runtime_value_zero_allocation() {
        let v_int = RuntimeValue::Int(42);
        let v_float = RuntimeValue::Float(42.0);
        let v_i32 = RuntimeValue::I32(42);
        let v_str1 = RuntimeValue::String("apple".to_string());
        let v_str2 = RuntimeValue::String("banana".to_string());

        assert_eq!(cmp_runtime_value(&v_int, &v_i32), std::cmp::Ordering::Equal);
        assert_eq!(
            cmp_runtime_value(&v_int, &v_float),
            std::cmp::Ordering::Equal
        );
        assert_eq!(
            cmp_runtime_value(&v_str1, &v_str2),
            std::cmp::Ordering::Less
        );

        let arr1 = RuntimeValue::Array(vec![RuntimeValue::Int(1), RuntimeValue::Int(2)].into());
        let arr2 = RuntimeValue::Array(vec![RuntimeValue::Int(1), RuntimeValue::Int(3)].into());
        assert_eq!(cmp_runtime_value(&arr1, &arr2), std::cmp::Ordering::Less);
    }

    #[test]
    fn phase19_3_tracked_closure_enum_and_double_free_safety() {
        locked(|| {
            let base = adesh_rt_tracked_count();

            // Escaping closure survives scope exit and unregisters cleanly on free.
            let scope = 71_001;
            adesh_rt_scope_enter(scope);
            let esc_closure = adesh_rt_alloc_closure(24);
            let scoped_closure = adesh_rt_alloc_scoped_closure(16);
            let esc_enum = adesh_rt_alloc_enum(16);
            assert!(!esc_closure.is_null());
            assert!(!scoped_closure.is_null());
            assert!(!esc_enum.is_null());
            assert!(native_abi::is_native_closure(esc_closure as u64));
            assert!(native_abi::is_native_closure(scoped_closure as u64));
            assert_eq!(adesh_rt_tracked_count(), base + 3);

            adesh_rt_scope_exit(scope);
            // Scoped closure was freed and unregistered; escaping ones remain valid.
            assert_eq!(adesh_rt_validate_ptr(scoped_closure as i64, 0), 0);
            assert!(!native_abi::is_native_closure(scoped_closure as u64));
            assert_eq!(adesh_rt_validate_ptr(esc_closure as i64, 0), 1);
            assert_eq!(adesh_rt_validate_ptr(esc_enum as i64, 0), 1);

            // Free via aot_free and verify double-free is a safe no-op.
            native_abi::aot_free(esc_closure);
            assert_eq!(adesh_rt_validate_ptr(esc_closure as i64, 0), 0);
            assert!(!native_abi::is_native_closure(esc_closure as u64));
            assert_eq!(adesh_rt_free_tracked(esc_closure as i64, 0), 0);

            assert_eq!(adesh_rt_free_tracked(esc_enum as i64, 0), 1);
            assert_eq!(adesh_rt_free_tracked(esc_enum as i64, 0), 0);
            assert_eq!(adesh_rt_tracked_count(), base);
        });
    }

    #[test]
    fn phase19_3_arc_concurrent_clone_drop_and_weak_upgrade() {
        locked(|| {
            let v = int_handle(777);
            let strong = adesh_rt_arc_new(v);
            let weak = adesh_rt_weak_new(strong);
            assert_eq!(adesh_rt_arc_strong_count(strong), 1);
            assert_eq!(adesh_rt_arc_weak_count(strong), 1);

            std::thread::scope(|s| {
                for _ in 0..4 {
                    s.spawn(|| {
                        for _ in 0..50 {
                            let c = adesh_rt_arc_clone(strong);
                            assert_eq!(c, strong);
                            let u = adesh_rt_weak_upgrade(weak);
                            if u != 0 {
                                assert_eq!(adesh_rt_arc_drop(u), 0);
                            }
                            assert_eq!(adesh_rt_arc_drop(c), 0);
                        }
                    });
                }
            });

            assert_eq!(adesh_rt_arc_strong_count(strong), 1);
            assert_eq!(adesh_rt_arc_drop(strong), 0);
            assert_eq!(adesh_rt_arc_strong_count(strong), 0);
            assert_eq!(adesh_rt_weak_upgrade(weak), 0);
            assert_eq!(adesh_rt_weak_drop(weak), 0);
            aot_free_handle(v);
        });
    }

    #[test]
    fn phase19_8_handle_tagging_negative_i64_and_stale_handle_safety() {
        locked(|| {
            assert!(!is_handle_tagged(0));
            assert!(!is_handle_tagged(HANDLE_TAG));
            assert!(!is_handle_tagged((-1_i64) as u64));
            assert!(!is_handle_tagged((-42_i64) as u64));
            assert!(!is_handle_tagged(i64::MIN as u64));

            // Negative integers must never be misclassified as handles.
            assert_eq!(aot_get_value((-5_i64) as u64), None);
            assert!(!aot_value_exists((-5_i64) as u64));
            assert_eq!(aot_value_as_string((-5_i64) as u64), None);
            assert_eq!(unpack_aot_arg((-5_i64) as u64), RuntimeValue::Int(-5));

            let neg_str_h = aot_to_string((-5_i64) as u64);
            assert_eq!(aot_value_as_string(neg_str_h).as_deref(), Some("-5"));
            aot_free_handle(neg_str_h);

            // Live handle -> free -> stale handle must NOT resurrect or leak tag bits.
            let h = aot_store_value(RuntimeValue::Int(i64::MAX));
            assert!(is_handle_tagged(h));
            assert_eq!(adesh_rt_is_valid_handle(h), 1);
            aot_free_handle(h);
            assert_eq!(adesh_rt_is_valid_handle(h), 0);

            assert!(!aot_try_update_value(h, RuntimeValue::Int(999)));
            aot_update_value(h, RuntimeValue::Int(999));
            assert_eq!(aot_get_value(h), None);
            assert_eq!(unsafe { aot_unbox(h) }, 0);
            assert_eq!(unpack_aot_arg(h), RuntimeValue::Null);

            // Forged handle with top bit pattern `01` also must not validate or resurrect.
            let forged = HANDLE_TAG | 0x00FF_FFFF_DEAD_BEEF;
            assert!(is_handle_tagged(forged));
            assert_eq!(adesh_rt_is_valid_handle(forged), 0);
            assert!(!aot_try_update_value(forged, RuntimeValue::Int(1)));
            assert_eq!(unsafe { aot_unbox(forged) }, 0);
        });
    }

    #[test]
    fn phase19_8_pointer_provenance_cross_allocator_and_bounds_safety() {
        locked(|| {
            // 1. aot_alloc / aot_free provenance & double-free / forged ptr rejection.
            assert!(native_abi::aot_alloc(0).is_null());
            assert!(native_abi::aot_alloc(-16).is_null());

            let raw_p = native_abi::aot_alloc(32);
            assert!(!raw_p.is_null());
            assert_eq!(adesh_rt_check_bounds(raw_p as i64, 0, 32), 1);
            assert_eq!(adesh_rt_check_bounds(raw_p as i64, 16, 16), 1);
            assert_eq!(adesh_rt_check_bounds((raw_p as usize + 8) as i64, 0, 24), 1);
            assert_eq!(adesh_rt_check_bounds((raw_p as usize + 8) as i64, 0, 25), 0);
            assert_eq!(adesh_rt_check_bounds(raw_p as i64, 0, 33), 0);
            assert_eq!(adesh_rt_check_bounds(raw_p as i64, -1, 4), 0);
            assert_eq!(adesh_rt_check_bounds(raw_p as i64, i64::MAX, 4), 0);

            // Cross-allocator free with wrong allocator must be ignored safely.
            abi::adesh_mem_free(raw_p as *mut u8, 32, 8);
            assert_eq!(adesh_rt_check_bounds(raw_p as i64, 0, 32), 1);

            native_abi::aot_free(raw_p);
            assert_eq!(adesh_rt_check_bounds(raw_p as i64, 0, 1), 0);
            // Double free & forged pointers must be harmless no-ops.
            native_abi::aot_free(raw_p);
            native_abi::aot_free(0x20000 as *mut core::ffi::c_void);
            native_abi::aot_free((HANDLE_TAG | 1) as *mut core::ffi::c_void);

            // 2. adesh_mem_alloc / adesh_mem_realloc / adesh_mem_free provenance & mismatch checks.
            let abi_p = abi::adesh_mem_alloc(64, 16);
            assert!(!abi_p.is_null());
            assert_eq!(adesh_rt_check_bounds(abi_p as i64, 0, 64), 1);
            assert_eq!(adesh_rt_check_bounds(abi_p as i64, 60, 8), 0);

            // Mismatched size or align free/realloc must be rejected without freeing.
            abi::adesh_mem_free(abi_p, 32, 16);
            abi::adesh_mem_free(abi_p, 64, 8);
            assert!(abi::adesh_mem_realloc(abi_p, 32, 128, 16).is_null());
            assert_eq!(adesh_rt_check_bounds(abi_p as i64, 0, 64), 1);

            // Cross-allocator free via aot_free must be ignored cleanly.
            native_abi::aot_free(abi_p as *mut core::ffi::c_void);
            assert_eq!(adesh_rt_check_bounds(abi_p as i64, 0, 64), 1);

            let abi_p2 = abi::adesh_mem_realloc(abi_p, 64, 128, 16);
            assert!(!abi_p2.is_null());
            assert_eq!(adesh_rt_check_bounds(abi_p2 as i64, 0, 128), 1);
            abi::adesh_mem_free(abi_p2, 128, 16);
            assert_eq!(adesh_rt_check_bounds(abi_p2 as i64, 0, 1), 0);
            abi::adesh_mem_free(abi_p2, 128, 16); // double free no-op

            // 3. Tracked allocations bounds check.
            let tracked = adesh_rt_alloc_tracked(24, 0);
            assert_ne!(tracked, 0);
            assert_eq!(adesh_rt_check_bounds(tracked, 0, 24), 1);
            assert_eq!(adesh_rt_check_bounds(tracked, 8, 16), 1);
            assert_eq!(adesh_rt_check_bounds(tracked, 8, 17), 0);
            assert_eq!(adesh_rt_free_tracked(tracked, 0), 1);
            assert_eq!(adesh_rt_check_bounds(tracked, 0, 1), 0);
        });
    }

    #[test]
    fn phase19_8_enum_tag_and_abi_bounds_validation() {
        locked(|| {
            // Null, unaligned, small integer, and handle-tagged pointers all return -1 cleanly.
            assert_eq!(unsafe { adesh_rt_enum_check_tag(std::ptr::null(), 4) }, -1);
            assert_eq!(
                unsafe { adesh_rt_enum_check_tag(0x20000 as *const i64, 4) },
                -1
            );
            assert_eq!(
                unsafe { adesh_rt_enum_check_tag((HANDLE_TAG | 5) as *const i64, 4) },
                -1
            );
            let unaligned_buf = [0_u8; 16];
            let unaligned_ptr = unsafe { unaligned_buf.as_ptr().add(1) as *const i64 };
            assert_eq!(unsafe { adesh_rt_enum_check_tag(unaligned_ptr, 4) }, -1);

            // Undersized tracked allocation (< 8 bytes) is rejected before dereference.
            let tiny = adesh_rt_alloc_tracked(4, 0);
            assert_ne!(tiny, 0);
            assert_eq!(
                unsafe { adesh_rt_enum_check_tag(tiny as *const i64, 4) },
                -1
            );
            assert_eq!(adesh_rt_free_tracked(tiny, 0), 1);

            // Valid aligned enum cell with in-range and out-of-range tags.
            let mut cell: i64 = 2;
            assert_eq!(
                unsafe { adesh_rt_enum_check_tag(&cell as *const i64, 4) },
                2
            );
            assert_eq!(
                unsafe { adesh_rt_enum_check_tag(&cell as *const i64, 2) },
                -1
            );
            cell = -3;
            assert_eq!(
                unsafe { adesh_rt_enum_check_tag(&cell as *const i64, 4) },
                -1
            );

            // Corrupted AdeshString len/ptr never panics or segfaults.
            let bad_str = abi::AdeshString {
                ptr: 0x20000 as *const u8,
                len: 16,
                cap: 16,
                flags: 0,
                reserved: 0,
            };
            assert_eq!(bad_str.as_str(), None);

            // stream_io::arg_to_string never dereferences small integer 0x20000.
            assert_eq!(stream_io::arg_to_string(0x20000), "131072");
            assert_eq!(stream_io::extract_bytes_from_arg(0x20000), Vec::<u8>::new());
        });
    }

    /// A panic in the runtime must not turn into a made-up result. It ends the
    /// process, as it does in builds with `panic = "abort"`.
    #[test]
    fn a_panic_in_the_runtime_stops_the_process() {
        const CHILD: &str = "ADESH_TEST_GUARD_CHILD";
        if std::env::var_os(CHILD).is_some() {
            ffi_guard(|| panic!("simulated runtime bug"));
            println!("UNREACHABLE");
            return;
        }
        let child = crate::test_process::test_command()
            .args(["a_panic_in_the_runtime_stops_the_process", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(!child.status.success());
        let stderr = String::from_utf8_lossy(&child.stderr);
        assert!(stderr.contains("simulated runtime bug"), "{stderr}");
        assert!(stderr.contains("internal error"), "{stderr}");
        assert!(!String::from_utf8_lossy(&child.stdout).contains("UNREACHABLE"));
    }

    #[test]
    fn phase19_8_arc_set_drop_and_sys_io_boundaries() {
        locked(|| {
            // is_readable_ptr_range rejects null, zero-len, low integers, handle tags, and overflow.
            assert!(!is_readable_ptr_range(std::ptr::null(), 8));
            let stack_buf = [1_u8; 8];
            assert!(!is_readable_ptr_range(stack_buf.as_ptr(), 0));
            assert!(is_readable_ptr_range(stack_buf.as_ptr(), 8));
            assert!(!is_readable_ptr_range(0x100 as *const u8, 8));
            assert!(!is_readable_ptr_range((HANDLE_TAG | 7) as *const u8, 8));
            assert!(!is_readable_ptr_range(usize::MAX as *const u8, 16));

            // RuntimeMutex recovers cleanly from thread panic poisoning.
            let m = std::sync::Arc::new(RuntimeMutex::new(41_u64));
            let m2 = std::sync::Arc::clone(&m);
            let _ = std::thread::spawn(move || {
                let mut g = m2.lock();
                *g += 1;
                panic!("poison lock intentionally");
            })
            .join();
            assert_eq!(*m.lock(), 42);

            // Standard I/O descriptors (0, 1, 2) cannot be closed via sys_close, and oversized reads fail safely.
            assert_eq!(sys_io::sys_close(0), -1);
            assert_eq!(sys_io::sys_close(1), -1);
            assert_eq!(sys_io::sys_close(2), -1);
            assert_eq!(sys_io::sys_read(999_999, 0, 1024 * 1024 * 1024), -1);
            assert_eq!(sys_io::sys_read(999_999, 0, 16), -1);

            // Overflowing or zero ABI allocation sizes return null safely.
            assert!(abi::adesh_mem_alloc(0, 8).is_null());
            assert!(abi::adesh_mem_alloc(usize::MAX, 16).is_null());

            // ARC set, drop, and double-drop remain consistent and never underflow strong count.
            let h1 = int_handle(10);
            let h2 = int_handle(20);
            let arc = adesh_rt_arc_new(h1);
            let weak = adesh_rt_weak_new(arc);
            assert_eq!(adesh_rt_arc_set(arc, h2), 0);
            let got = adesh_rt_arc_get(arc);
            assert_eq!(aot_get_value(got), Some(RuntimeValue::Int(20)));
            aot_free_handle(got);

            assert_eq!(adesh_rt_arc_drop(arc), 0);
            assert_eq!(adesh_rt_arc_strong_count(arc), 0);
            assert_eq!(adesh_rt_arc_drop(arc), 0);
            assert_eq!(adesh_rt_arc_strong_count(arc), 0);
            assert_eq!(adesh_rt_arc_set(arc, h1), 0);
            assert_eq!(adesh_rt_weak_drop(weak), 0);
            aot_free_handle(h1);
            aot_free_handle(h2);
        });
    }
}
