//! Memory Management Infrastructure
//!
//! Provides foundational memory safety primitives for the language runtime:
//! - Reference counting for internal tracking (non-GC)
//! - Unique ownership API for safe value handling
//! - Borrow-like temporary reference tracking
//! - Lifetime validation support for HIR passes
//! - Debug mode poisoning for freed values
//! - Small String Optimization (SSO) for strings under 22 bytes
//! - Small Array Optimization (SAO) for arrays under 8 elements
//! - Bump allocator for short-lived AST/HIR nodes
//! - Arena allocator for runtime temporaries
//!
//! NOTE: This is foundational infrastructure, not a full borrow checker.
//! It provides internal safety mechanisms that can be extended in the future.

use std::alloc::{GlobalAlloc, Layout, System, alloc, dealloc};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use crate::memory::policy::memory_policy;

#[inline]
fn assert_arc_enabled() {
    let policy = memory_policy();
    if !policy.allow_arc {
        panic!(
            "ARC is disabled in the current memory policy (embedded mode). Use stack/arena ownership instead of `share`."
        );
    }
}

#[inline]
fn assert_weak_enabled() {
    let policy = memory_policy();
    if !(policy.allow_arc && policy.allow_weak) {
        panic!("Weak references are disabled in the current memory policy (embedded mode).");
    }
}

// ============================================
// REFERENCE COUNTING INFRASTRUCTURE
// ============================================

/// Reference count tracker for runtime values
/// Uses atomic operations for thread-safety
#[derive(Debug)]
pub struct RefCount {
    /// Strong reference count
    strong: AtomicUsize,
    /// Weak reference count (for future weak pointer support)
    weak: AtomicUsize,
    /// Unique ID for debugging and tracking
    id: u64,
}

static REF_COUNT_ID: AtomicU64 = AtomicU64::new(1);

impl RefCount {
    /// Create a new reference count with initial strong count of 1
    #[inline]
    pub fn new() -> Self {
        RefCount {
            strong: AtomicUsize::new(1),
            weak: AtomicUsize::new(0),
            id: REF_COUNT_ID.fetch_add(1, Ordering::Relaxed),
        }
    }

    /// Increment strong reference count with Relaxed ordering.
    #[inline]
    pub fn inc_strong(&self) -> usize {
        self.strong
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                if count == 0 {
                    None
                } else {
                    count.checked_add(1)
                }
            })
            .map(|old| old + 1)
            .expect("cannot clone an exhausted or destroyed reference count")
    }

    /// Decrement strong reference count, returns true if count reached 0.
    /// Uses Release ordering on fetch_sub and an Acquire fence on drop
    /// to eliminate pipeline serialization barriers.
    #[inline]
    pub fn dec_strong(&self) -> bool {
        if self
            .strong
            .try_update(Ordering::Release, Ordering::Relaxed, |count| {
                count.checked_sub(1)
            })
            == Ok(1)
        {
            std::sync::atomic::fence(Ordering::Acquire);
            true
        } else {
            false
        }
    }

    /// Get current strong reference count
    #[inline]
    pub fn strong_count(&self) -> usize {
        self.strong.load(Ordering::Relaxed)
    }

    /// Increment weak reference count
    #[inline]
    pub fn inc_weak(&self) -> usize {
        self.weak
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
                count.checked_add(1)
            })
            .map(|old| old + 1)
            .expect("weak reference count overflow")
    }

    /// Decrement weak reference count
    #[inline]
    pub fn dec_weak(&self) -> usize {
        let Ok(prev) = self
            .weak
            .try_update(Ordering::Release, Ordering::Relaxed, |count| {
                count.checked_sub(1)
            })
        else {
            return 0;
        };
        if prev == 1 {
            std::sync::atomic::fence(Ordering::Acquire);
        }
        prev.saturating_sub(1)
    }

    /// Get unique ID for this reference
    #[inline]
    pub fn id(&self) -> u64 {
        self.id
    }
}

impl Default for RefCount {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================
// UNIQUE OWNERSHIP TRACKING
// ============================================

/// Ownership state for runtime values
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnershipKind {
    /// Value is uniquely owned - can be moved or borrowed
    Unique = 0,
    /// Value is shared (reference counted)
    Shared = 1,
    /// Value has been moved and is no longer valid
    Moved = 2,
    /// Value is temporarily borrowed (immutable)
    Borrowed = 3,
    /// Value is temporarily borrowed (mutable)
    BorrowedMut = 4,
    /// Value has been freed/poisoned (debug mode)
    Poisoned = 5,
}

impl OwnershipKind {
    #[inline]
    fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::Unique,
            1 => Self::Shared,
            2 => Self::Moved,
            3 => Self::Borrowed,
            4 => Self::BorrowedMut,
            _ => Self::Poisoned,
        }
    }
}

/// Tracks ownership state of a runtime value (thread-safe packed atomic state:
/// bits 0..7 store the underlying owner state, bit 8 marks an exclusive borrow,
/// and bits 9..64 store the immutable-borrow count. The public borrow state is
/// derived from these fields so ending a borrow cannot erase Shared/Moved/Poisoned.
#[derive(Debug)]
pub struct OwnershipTracker {
    state: AtomicU64,
    /// Source location where value was created (for debugging)
    created_at: Option<String>,
}

impl OwnershipTracker {
    const KIND_MASK: u64 = 0xFF;
    const MUT_BIT: u64 = 1 << 8;
    const BORROW_SHIFT: u32 = 9;
    const MAX_BORROWS: usize = (u64::MAX >> Self::BORROW_SHIFT) as usize;

    #[inline]
    fn pack(kind: OwnershipKind, borrow_count: usize, mut_borrowed: bool) -> u64 {
        (kind as u64)
            | (if mut_borrowed { Self::MUT_BIT } else { 0 })
            | ((borrow_count as u64) << Self::BORROW_SHIFT)
    }

    #[inline]
    fn unpack(raw: u64) -> (OwnershipKind, usize, bool) {
        let kind = OwnershipKind::from_u8((raw & Self::KIND_MASK) as u8);
        let mut_borrowed = (raw & Self::MUT_BIT) != 0;
        let borrow_count = (raw >> Self::BORROW_SHIFT) as usize;
        (kind, borrow_count, mut_borrowed)
    }

    /// Create a new unique ownership tracker
    #[inline]
    pub fn new_unique() -> Self {
        OwnershipTracker {
            state: AtomicU64::new(Self::pack(OwnershipKind::Unique, 0, false)),
            created_at: None,
        }
    }

    /// Create with source location for debugging
    pub fn new_with_location(loc: String) -> Self {
        OwnershipTracker {
            state: AtomicU64::new(Self::pack(OwnershipKind::Unique, 0, false)),
            created_at: Some(loc),
        }
    }

    /// Get current ownership kind
    #[inline]
    pub fn kind(&self) -> OwnershipKind {
        let (owner, borrow_count, mut_borrowed) = Self::unpack(self.state.load(Ordering::Acquire));
        if matches!(owner, OwnershipKind::Moved | OwnershipKind::Poisoned) {
            owner
        } else if mut_borrowed {
            OwnershipKind::BorrowedMut
        } else if borrow_count > 0 {
            OwnershipKind::Borrowed
        } else {
            owner
        }
    }

    /// Try to borrow immutably - returns false if already mutably borrowed or moved
    pub fn try_borrow(&self) -> bool {
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            let (kind, borrow_count, mut_borrowed) = Self::unpack(cur);
            match kind {
                OwnershipKind::Unique | OwnershipKind::Shared if !mut_borrowed => {
                    let Some(next_count) = borrow_count.checked_add(1) else {
                        return false;
                    };
                    if next_count > Self::MAX_BORROWS {
                        return false;
                    }
                    let next = Self::pack(kind, next_count, false);
                    match self.state.compare_exchange_weak(
                        cur,
                        next,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => return true,
                        Err(actual) => cur = actual,
                    }
                }
                OwnershipKind::Borrowed
                | OwnershipKind::BorrowedMut
                | OwnershipKind::Moved
                | OwnershipKind::Poisoned
                | OwnershipKind::Unique
                | OwnershipKind::Shared => return false,
            }
        }
    }

    /// Release an immutable borrow
    pub fn release_borrow(&self) {
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            let (kind, borrow_count, mut_borrowed) = Self::unpack(cur);
            if borrow_count == 0 {
                return;
            }
            let new_count = borrow_count - 1;
            let next = Self::pack(kind, new_count, mut_borrowed);
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Try to borrow mutably - returns false if any borrows exist or moved
    pub fn try_borrow_mut(&self) -> bool {
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            let (kind, borrow_count, mut_borrowed) = Self::unpack(cur);
            if kind == OwnershipKind::Unique && borrow_count == 0 && !mut_borrowed {
                let next = Self::pack(OwnershipKind::Unique, 0, true);
                match self.state.compare_exchange_weak(
                    cur,
                    next,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => return true,
                    Err(actual) => cur = actual,
                }
            } else {
                return false;
            }
        }
    }

    /// Release a mutable borrow
    pub fn release_borrow_mut(&self) {
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            let (kind, borrow_count, mut_borrowed) = Self::unpack(cur);
            if !mut_borrowed {
                return;
            }
            let next = Self::pack(kind, borrow_count, false);
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Mark as moved - value is no longer valid through this tracker
    pub fn mark_moved(&self) {
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            let (_, borrow_count, mut_borrowed) = Self::unpack(cur);
            let next = Self::pack(OwnershipKind::Moved, borrow_count, mut_borrowed);
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Mark as shared (reference counted)
    pub fn mark_shared(&self) {
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            let (_, borrow_count, mut_borrowed) = Self::unpack(cur);
            let next = Self::pack(OwnershipKind::Shared, borrow_count, mut_borrowed);
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Poison the value in debug mode
    #[cfg(debug_assertions)]
    pub fn poison(&self) {
        let mut cur = self.state.load(Ordering::Acquire);
        loop {
            let (_, borrow_count, mut_borrowed) = Self::unpack(cur);
            let next = Self::pack(OwnershipKind::Poisoned, borrow_count, mut_borrowed);
            match self
                .state
                .compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => return,
                Err(actual) => cur = actual,
            }
        }
    }

    /// Check if value is valid (not moved or poisoned)
    #[inline]
    pub fn is_valid(&self) -> bool {
        !matches!(self.kind(), OwnershipKind::Moved | OwnershipKind::Poisoned)
    }

    /// True when ownership has been transferred away from this tracker.
    #[inline]
    pub fn is_moved(&self) -> bool {
        matches!(self.kind(), OwnershipKind::Moved)
    }

    /// Returns true if any immutable or mutable borrows are active
    #[inline]
    pub fn is_borrowed(&self) -> bool {
        let (_, borrow_count, mut_borrowed) = Self::unpack(self.state.load(Ordering::Acquire));
        borrow_count > 0 || mut_borrowed
    }

    /// Returns true if the value can be moved (no active borrows and not moved/poisoned)
    #[inline]
    pub fn can_move(&self) -> bool {
        self.is_valid() && !self.is_borrowed()
    }
}

impl Clone for OwnershipTracker {
    fn clone(&self) -> Self {
        OwnershipTracker {
            state: AtomicU64::new(Self::pack(OwnershipKind::Unique, 0, false)),
            created_at: self.created_at.clone(),
        }
    }
}

impl Default for OwnershipTracker {
    fn default() -> Self {
        Self::new_unique()
    }
}

// ============================================
// SMALL STRING OPTIMIZATION (SSO)
// ============================================

/// Maximum inline string size (22 bytes to fit in 24-byte struct)
pub const SSO_MAX_LEN: usize = 22;

/// Small String Optimized string - stores small strings inline
#[derive(Clone)]
pub enum SsoString {
    /// Inline storage for strings <= SSO_MAX_LEN bytes
    Inline {
        /// Inline buffer (22 bytes max)
        buf: [u8; SSO_MAX_LEN],
        /// Length of the string
        len: u8,
    },
    /// Heap-allocated storage for larger strings
    Heap(Arc<str>),
}

impl SsoString {
    /// Create a new SSO string from a string slice
    #[inline]
    pub fn new(s: &str) -> Self {
        if s.len() <= SSO_MAX_LEN {
            let mut buf = [0u8; SSO_MAX_LEN];
            buf[..s.len()].copy_from_slice(s.as_bytes());
            SsoString::Inline {
                buf,
                len: s.len() as u8,
            }
        } else {
            SsoString::Heap(Arc::from(s))
        }
    }

    /// Create from owned String
    #[inline]
    pub fn from_string(s: String) -> Self {
        if s.len() <= SSO_MAX_LEN {
            let mut buf = [0u8; SSO_MAX_LEN];
            buf[..s.len()].copy_from_slice(s.as_bytes());
            SsoString::Inline {
                buf,
                len: s.len() as u8,
            }
        } else {
            SsoString::Heap(Arc::from(s.as_str()))
        }
    }

    /// Get string as &str
    #[inline]
    pub fn as_str(&self) -> &str {
        match self {
            SsoString::Inline { buf, len } => {
                // SAFETY: We only ever create SsoString from valid &str or String,
                // both of which guarantee valid UTF-8. The length is tracked correctly
                // in the `len` field which is set during construction.
                #[cfg(debug_assertions)]
                {
                    // In debug mode, validate UTF-8 to catch any bugs in construction
                    debug_assert!(
                        std::str::from_utf8(&buf[..*len as usize]).is_ok(),
                        "SsoString contains invalid UTF-8"
                    );
                }
                unsafe { std::str::from_utf8_unchecked(&buf[..*len as usize]) }
            }
            SsoString::Heap(s) => s,
        }
    }

    /// Get string length
    #[inline]
    pub fn len(&self) -> usize {
        match self {
            SsoString::Inline { len, .. } => *len as usize,
            SsoString::Heap(s) => s.len(),
        }
    }

    /// Check if string is empty
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Check if using inline storage
    #[inline]
    pub fn is_inline(&self) -> bool {
        matches!(self, SsoString::Inline { .. })
    }
}

impl std::fmt::Debug for SsoString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.as_str())
    }
}

impl std::fmt::Display for SsoString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

impl PartialEq for SsoString {
    fn eq(&self, other: &Self) -> bool {
        self.as_str() == other.as_str()
    }
}

impl Eq for SsoString {}

impl std::hash::Hash for SsoString {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state)
    }
}

// ============================================
// SMALL ARRAY OPTIMIZATION (SAO)
// ============================================

/// Maximum number of elements for inline array storage
pub const SAO_MAX_ELEMENTS: usize = 8;

/// Small Array Optimized vector - stores small arrays inline
/// Note: This is a simplified version. The actual Value enum handles this inline.
#[derive(Clone, Debug)]
pub enum SaoArray<T: Clone> {
    /// Inline storage for arrays <= SAO_MAX_ELEMENTS elements
    Inline {
        /// Array of elements (fixed size)
        data: [Option<T>; SAO_MAX_ELEMENTS],
        /// Number of elements
        len: u8,
    },
    /// Heap-allocated storage for larger arrays
    Heap(Vec<T>),
}

impl<T: Clone + Default> SaoArray<T> {
    /// Create a new empty SAO array
    pub fn new() -> Self {
        SaoArray::Inline {
            data: Default::default(),
            len: 0,
        }
    }

    /// Create from a Vec
    pub fn from_vec(v: Vec<T>) -> Self {
        if v.len() <= SAO_MAX_ELEMENTS {
            let len = v.len() as u8;
            let mut data: [Option<T>; SAO_MAX_ELEMENTS] = Default::default();
            for (i, item) in v.into_iter().enumerate() {
                data[i] = Some(item);
            }
            SaoArray::Inline { data, len }
        } else {
            SaoArray::Heap(v)
        }
    }

    /// Get length
    #[inline]
    pub fn len(&self) -> usize {
        match self {
            SaoArray::Inline { len, .. } => *len as usize,
            SaoArray::Heap(v) => v.len(),
        }
    }

    /// Check if empty
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Check if using inline storage
    #[inline]
    pub fn is_inline(&self) -> bool {
        matches!(self, SaoArray::Inline { .. })
    }

    /// Get element at index
    pub fn get(&self, index: usize) -> Option<&T> {
        match self {
            SaoArray::Inline { data, len } => {
                if index < *len as usize {
                    data[index].as_ref()
                } else {
                    None
                }
            }
            SaoArray::Heap(v) => v.get(index),
        }
    }

    /// Convert to Vec
    pub fn to_vec(&self) -> Vec<T> {
        match self {
            SaoArray::Inline { data, len } => data[..*len as usize]
                .iter()
                .filter_map(|x| x.clone())
                .collect(),
            SaoArray::Heap(v) => v.clone(),
        }
    }
}

impl<T: Clone + Default> Default for SaoArray<T> {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================
// BUMP ALLOCATOR
// ============================================

/// Bump allocator for short-lived allocations (AST/HIR nodes)
///
/// This allocator is very fast for allocation but cannot free individual
/// objects - the entire arena is freed at once when reset or dropped.
pub struct BumpAllocator {
    /// Preferred size of each newly allocated chunk.
    chunk_size: usize,
    /// Position in the newest chunk.
    chunk: Option<NonNull<u8>>,
    position: usize,
    /// Each pointer paired with the exact layout used to allocate it.
    chunks: Vec<(NonNull<u8>, Layout)>,
    /// Values allocated through `alloc<T>`; raw allocations have no drop glue.
    drop_entries: Vec<DropEntry>,
    /// Statistics
    total_allocated: usize,
    allocation_count: usize,
}

#[derive(Clone, Copy)]
struct DropEntry {
    ptr: *mut u8,
    drop_fn: unsafe fn(*mut u8),
}

unsafe fn drop_bump_value<T>(ptr: *mut u8) {
    // SAFETY: `alloc<T>` wrote one initialized `T` at this pointer, and the
    // entry is removed before invocation so it is run at most once.
    unsafe { ptr.cast::<T>().drop_in_place() };
}

impl BumpAllocator {
    /// Default chunk size (64KB)
    pub const DEFAULT_CHUNK_SIZE: usize = 64 * 1024;

    /// Create a new bump allocator with default chunk size
    pub fn new() -> Self {
        Self::with_chunk_size(Self::DEFAULT_CHUNK_SIZE)
    }

    /// Create a new bump allocator with specified chunk size
    pub fn with_chunk_size(chunk_size: usize) -> Self {
        BumpAllocator {
            chunk_size: chunk_size.max(1),
            chunk: None,
            position: 0,
            chunks: Vec::new(),
            drop_entries: Vec::new(),
            total_allocated: 0,
            allocation_count: 0,
        }
    }

    fn allocate_chunk(&mut self, minimum_size: usize, align: usize) -> Option<NonNull<u8>> {
        self.chunks.try_reserve(1).ok()?;
        let size = self.chunk_size.max(minimum_size);
        let layout = Layout::from_size_align(size, align.max(8)).ok()?;
        // SAFETY: `layout` is valid and non-zero.
        let ptr = NonNull::new(unsafe { alloc(layout) })?;
        self.chunks.push((ptr, layout));
        self.chunk = Some(ptr);
        self.position = 0;
        Some(ptr)
    }

    /// Allocate memory for a value of type T
    pub fn alloc<T>(&mut self, value: T) -> &mut T {
        match self.try_alloc(value) {
            Ok(value) => value,
            Err(_) => std::alloc::handle_alloc_error(Layout::new::<T>()),
        }
    }

    /// Fallible value allocation. On failure, returns the original value
    /// unchanged so the caller can recover or drop it.
    pub fn try_alloc<T>(&mut self, value: T) -> Result<&mut T, T> {
        if std::mem::needs_drop::<T>() && self.drop_entries.try_reserve(1).is_err() {
            return Err(value);
        }
        let Some(ptr) = self.try_alloc_raw(Layout::new::<T>()) else {
            return Err(value);
        };
        let typed_ptr = ptr.cast::<T>();
        // SAFETY: `try_alloc_raw` returns aligned storage with enough space for one T.
        unsafe { typed_ptr.as_ptr().write(value) };
        if std::mem::needs_drop::<T>() {
            self.drop_entries.push(DropEntry {
                ptr: ptr.as_ptr(),
                drop_fn: drop_bump_value::<T>,
            });
        }
        // SAFETY: the allocation remains owned by this allocator until reset/drop.
        Ok(unsafe { &mut *typed_ptr.as_ptr() })
    }

    /// Allocate uninitialized raw memory with the given layout.
    /// Returns null on allocation failure. The caller owns initialization and
    /// destructor handling for any value placed in this memory.
    pub fn alloc_raw(&mut self, layout: Layout) -> *mut u8 {
        self.try_alloc_raw(layout)
            .map_or(std::ptr::null_mut(), NonNull::as_ptr)
    }

    /// Fallible raw allocation. Raw allocations are uninitialized and carry
    /// no destructor; callers must initialize and clean up values themselves.
    pub fn try_alloc_raw(&mut self, layout: Layout) -> Option<NonNull<u8>> {
        if layout.size() == 0 {
            self.allocation_count = self.allocation_count.saturating_add(1);
            return NonNull::new(layout.align() as *mut u8);
        }

        if let Some(chunk) = self.chunk
            && let Some(ptr) = self.try_alloc_from_chunk(chunk, layout)
        {
            return Some(ptr);
        }

        let minimum_size = layout.size().checked_add(layout.align() - 1)?;
        let chunk = self.allocate_chunk(minimum_size, layout.align())?;
        self.try_alloc_from_chunk(chunk, layout)
    }

    fn try_alloc_from_chunk(&mut self, chunk: NonNull<u8>, layout: Layout) -> Option<NonNull<u8>> {
        let (current_chunk, chunk_layout) = self.chunks.last().copied()?;
        if current_chunk != chunk {
            return None;
        }
        let base = chunk.as_ptr() as usize;
        let current = base.checked_add(self.position)?;
        let aligned = current.checked_add(layout.align() - 1)? & !(layout.align() - 1);
        let offset = aligned.checked_sub(base)?;
        let end = offset.checked_add(layout.size())?;
        if end > chunk_layout.size() {
            return None;
        }
        self.position = end;
        self.total_allocated = self.total_allocated.saturating_add(layout.size());
        self.allocation_count = self.allocation_count.saturating_add(1);
        // SAFETY: the checked range lies within the currently allocated chunk.
        Some(unsafe { NonNull::new_unchecked(aligned as *mut u8) })
    }

    /// Reset the allocator (reuse memory without deallocation)
    pub fn reset(&mut self) {
        let drop_panic = self.run_drop_entries();
        // Keep the first chunk, deallocate others
        while self.chunks.len() > 1 {
            if let Some((chunk, layout)) = self.chunks.pop() {
                // SAFETY: the exact layout is stored with the original pointer.
                unsafe { dealloc(chunk.as_ptr(), layout) };
            }
        }
        if let Some((chunk, _)) = self.chunks.first() {
            self.chunk = Some(*chunk);
        } else {
            self.chunk = None;
        }
        self.position = 0;
        self.total_allocated = 0;
        self.allocation_count = 0;
        if let Some(payload) = drop_panic
            && !std::thread::panicking()
        {
            std::panic::resume_unwind(payload);
        }
    }

    /// Get statistics
    pub fn stats(&self) -> (usize, usize, usize) {
        (
            self.total_allocated,
            self.allocation_count,
            self.chunks.len(),
        )
    }

    /// Sum of reserved chunk capacities (not just live payload bytes).
    pub fn reserved_capacity(&self) -> usize {
        self.chunks
            .iter()
            .fold(0usize, |acc, (_, layout)| acc.saturating_add(layout.size()))
    }

    fn run_drop_entries(&mut self) -> Option<Box<dyn std::any::Any + Send>> {
        let mut first_panic = None;
        for entry in self.drop_entries.drain(..).rev() {
            // SAFETY: each entry is created only after writing a fully
            // initialized value and is drained exactly once before reuse/free.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
                (entry.drop_fn)(entry.ptr)
            }));
            if let Err(payload) = result
                && first_panic.is_none()
            {
                first_panic = Some(payload);
            }
        }
        first_panic
    }
}

impl Default for BumpAllocator {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for BumpAllocator {
    fn drop(&mut self) {
        let drop_panic = self.run_drop_entries();
        for (chunk, layout) in &self.chunks {
            // SAFETY: the exact layout is stored with the original pointer.
            unsafe { dealloc(chunk.as_ptr(), *layout) };
        }
        if let Some(payload) = drop_panic
            && !std::thread::panicking()
        {
            std::panic::resume_unwind(payload);
        }
    }
}

// `BumpAllocator` is intentionally neither `Send` nor `Sync`; callers that need
// cross-thread access must provide synchronization and an ownership protocol.

// ============================================
// ARENA ALLOCATOR
// ============================================

/// Thread-local arena for runtime temporaries
///
/// Provides fast allocation for values that have a bounded lifetime
/// (e.g., function call arguments, intermediate expression results).
pub struct Arena {
    /// Bump allocator for this arena
    bump: BumpAllocator,
    /// Arena generation (incremented on reset)
    generation: u64,
}

impl Arena {
    /// Create a new arena
    pub fn new() -> Self {
        Arena {
            bump: BumpAllocator::new(),
            generation: 0,
        }
    }

    /// Allocate a value in this arena
    pub fn alloc<T>(&mut self, value: T) -> &mut T {
        self.bump.alloc(value)
    }

    /// Reset the arena, invalidating all allocations
    pub fn reset(&mut self) {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.bump.reset()));
        self.generation = self.generation.saturating_add(1);
        if let Err(payload) = result
            && !std::thread::panicking()
        {
            std::panic::resume_unwind(payload);
        }
    }

    /// Get current generation
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Get allocation statistics
    pub fn stats(&self) -> (usize, usize, usize) {
        self.bump.stats()
    }
}

impl Default for Arena {
    fn default() -> Self {
        Self::new()
    }
}

// ============================================
// LIFETIME SCOPE TRACKING (for HIR passes)
// ============================================

/// Represents a scope for lifetime tracking
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeId(pub u32);

/// Represents a lifetime (bound to a scope)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lifetime {
    /// Scope where this lifetime is valid
    pub scope: ScopeId,
    /// Whether this can escape the scope
    pub can_escape: bool,
}

impl Lifetime {
    /// Create a new lifetime bound to a scope
    pub fn new(scope: ScopeId) -> Self {
        Lifetime {
            scope,
            can_escape: false,
        }
    }

    /// Create a lifetime that can escape its scope
    pub fn escapable(scope: ScopeId) -> Self {
        Lifetime {
            scope,
            can_escape: true,
        }
    }

    /// Check if this lifetime outlives another
    pub fn outlives(&self, other: &Lifetime) -> bool {
        // A lifetime outlives another if its scope is the same or outer
        // For simplicity, we compare scope IDs (lower = outer)
        self.scope.0 <= other.scope.0
    }
}

/// Lifetime scope tracker for HIR analysis
#[derive(Debug, Default)]
pub struct LifetimeTracker {
    /// Current scope depth
    current_scope: u32,
    /// Stack of active scopes
    scope_stack: Vec<ScopeId>,
    /// Variables and their lifetimes
    var_lifetimes: std::collections::HashMap<String, Lifetime>,
}

impl LifetimeTracker {
    /// Create a new lifetime tracker
    pub fn new() -> Self {
        let mut tracker = LifetimeTracker::default();
        tracker.enter_scope(); // Global scope
        tracker
    }

    /// Enter a new scope
    pub fn enter_scope(&mut self) -> ScopeId {
        let id = ScopeId(self.current_scope);
        self.scope_stack.push(id);
        self.current_scope += 1;
        id
    }

    /// Exit current scope
    pub fn exit_scope(&mut self) -> Option<ScopeId> {
        self.scope_stack.pop()
    }

    /// Get current scope
    pub fn current_scope(&self) -> Option<ScopeId> {
        self.scope_stack.last().copied()
    }

    /// Register a variable with a lifetime
    pub fn register_var(&mut self, name: String, can_escape: bool) {
        if let Some(scope) = self.current_scope() {
            let lifetime = if can_escape {
                Lifetime::escapable(scope)
            } else {
                Lifetime::new(scope)
            };
            self.var_lifetimes.insert(name, lifetime);
        }
    }

    /// Get lifetime of a variable
    pub fn get_lifetime(&self, name: &str) -> Option<&Lifetime> {
        self.var_lifetimes.get(name)
    }

    /// Check if a value can escape current scope
    pub fn can_escape(&self, name: &str) -> bool {
        self.get_lifetime(name)
            .map(|lt| lt.can_escape)
            .unwrap_or(true) // Unknown variables assumed escapable
    }

    /// Validate that a reference doesn't escape its owner scope
    pub fn validate_no_escape(&self, var_name: &str, target_scope: ScopeId) -> Result<(), String> {
        if let Some(lt) = self.get_lifetime(var_name) {
            if !lt.can_escape && lt.scope.0 > target_scope.0 {
                return Err(format!(
                    "Reference to '{}' escapes its scope (scope {} -> {})",
                    var_name, lt.scope.0, target_scope.0
                ));
            }
        }
        Ok(())
    }
}

// ============================================
// DEBUG MODE POISONING
// ============================================

/// Poison pattern for freed values (debug mode)
#[cfg(debug_assertions)]
pub const POISON_PATTERN: u64 = 0xDEAD_BEEF_DEAD_BEEF;

/// Check if a value appears poisoned (debug mode)
///
/// # Safety
/// The caller must ensure that `ptr` points to valid, aligned memory.
#[cfg(debug_assertions)]
#[inline]
pub unsafe fn is_poisoned(ptr: *const u64) -> bool {
    unsafe { *ptr == POISON_PATTERN }
}

/// Poison a memory region (debug mode)
///
/// # Safety
/// The caller must ensure that `ptr` points to valid memory of at least `size` bytes.
#[cfg(debug_assertions)]
pub unsafe fn poison_memory(ptr: *mut u8, size: usize) {
    let pattern = POISON_PATTERN.to_ne_bytes();
    unsafe {
        for i in 0..size {
            *ptr.add(i) = pattern[i % 8];
        }
    }
}

// ============================================
// SMART POINTERS - USER-FACING API
// ============================================

/// Allocation source tag for debugging memory
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocSource {
    /// Stack-allocated value
    Stack,
    /// Heap-allocated value
    Heap,
    /// Arena-allocated value
    Arena,
    /// Bump allocator
    Bump,
    /// Unknown/untracked
    Unknown,
}

impl std::fmt::Display for AllocSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AllocSource::Stack => write!(f, "stack"),
            AllocSource::Heap => write!(f, "heap"),
            AllocSource::Arena => write!(f, "arena"),
            AllocSource::Bump => write!(f, "bump"),
            AllocSource::Unknown => write!(f, "unknown"),
        }
    }
}

/// Shared smart pointer - allows multiple owners with reference counting
/// Similar to Rc<T> but tracks allocation source and supports weak refs
#[derive(Debug)]
pub struct Shared<T> {
    /// The actual data
    data: Arc<SharedInner<T>>,
}

#[derive(Debug)]
#[allow(dead_code)] // ref_count is infrastructure for future direct reference counting
struct SharedInner<T> {
    value: T,
    ref_count: RefCount,
    alloc_source: AllocSource,
    #[cfg(debug_assertions)]
    created_at: Option<String>,
}

impl<T: Clone> Clone for SharedInner<T> {
    fn clone(&self) -> Self {
        Self {
            value: self.value.clone(),
            ref_count: RefCount::new(),
            alloc_source: self.alloc_source,
            #[cfg(debug_assertions)]
            created_at: self.created_at.clone(),
        }
    }
}

impl<T> Shared<T> {
    /// Create a new shared value
    pub fn new(value: T) -> Self {
        assert_arc_enabled();
        note_active_delta("shared", 1);
        Shared {
            data: Arc::new(SharedInner {
                value,
                ref_count: RefCount::new(),
                alloc_source: AllocSource::Heap,
                #[cfg(debug_assertions)]
                created_at: None,
            }),
        }
    }

    /// Create with allocation source tag
    pub fn with_source(value: T, source: AllocSource) -> Self {
        assert_arc_enabled();
        note_active_delta("shared", 1);
        Shared {
            data: Arc::new(SharedInner {
                value,
                ref_count: RefCount::new(),
                alloc_source: source,
                #[cfg(debug_assertions)]
                created_at: None,
            }),
        }
    }

    /// Create with debug location
    #[cfg(debug_assertions)]
    pub fn with_location(value: T, location: String) -> Self {
        assert_arc_enabled();
        note_active_delta("shared", 1);
        Shared {
            data: Arc::new(SharedInner {
                value,
                ref_count: RefCount::new(),
                alloc_source: AllocSource::Heap,
                created_at: Some(location),
            }),
        }
    }

    /// Get reference to inner value
    #[inline]
    pub fn get(&self) -> &T {
        &self.data.value
    }

    /// Get strong reference count
    #[inline]
    pub fn strong_count(&self) -> usize {
        Arc::strong_count(&self.data)
    }

    /// Get weak reference count
    #[inline]
    pub fn weak_count(&self) -> usize {
        Arc::weak_count(&self.data)
    }

    /// Get allocation source
    #[inline]
    pub fn alloc_source(&self) -> AllocSource {
        self.data.alloc_source
    }

    /// Create a weak reference to this value
    pub fn downgrade(&self) -> Weak<T> {
        assert_weak_enabled();
        note_active_delta("weak", 1);
        Weak {
            data: Arc::downgrade(&self.data),
        }
    }

    /// Check if this is the only reference
    pub fn is_unique(&self) -> bool {
        Arc::strong_count(&self.data) == 1
    }

    /// Try to get mutable reference (only if unique)
    pub fn get_mut(&mut self) -> Option<&mut T> {
        Arc::get_mut(&mut self.data).map(|inner| &mut inner.value)
    }
}

impl<T: Clone> Shared<T> {
    /// Get a mutable reference, cloning if necessary
    pub fn make_mut(&mut self) -> &mut T {
        // make_mut also dissociates weak references when there is one strong
        // owner. get_mut alone would fail while those weak references exist.
        &mut Arc::make_mut(&mut self.data).value
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        assert_arc_enabled();
        note_active_delta("shared", 1);
        Shared {
            data: Arc::clone(&self.data),
        }
    }
}

impl<T> Drop for Shared<T> {
    fn drop(&mut self) {
        note_active_delta("shared", -1);
    }
}

impl<T> std::ops::Deref for Shared<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        self.get()
    }
}

/// Weak reference - non-owning reference that doesn't prevent deallocation
#[derive(Debug)]
pub struct Weak<T> {
    data: std::sync::Weak<SharedInner<T>>,
}

impl<T> Weak<T> {
    /// Create a new dangling weak reference
    pub fn new() -> Self {
        note_active_delta("weak", 1);
        Weak {
            data: std::sync::Weak::new(),
        }
    }

    /// Try to upgrade to a strong reference
    pub fn upgrade(&self) -> Option<Shared<T>> {
        assert_arc_enabled();
        self.data.upgrade().map(|data| {
            note_active_delta("shared", 1);
            Shared { data }
        })
    }

    /// Check if the value is still alive
    pub fn is_alive(&self) -> bool {
        self.data.strong_count() > 0
    }

    /// Get strong count (0 if dropped)
    pub fn strong_count(&self) -> usize {
        self.data.strong_count()
    }
}

impl<T> Clone for Weak<T> {
    fn clone(&self) -> Self {
        note_active_delta("weak", 1);
        Weak {
            data: self.data.clone(),
        }
    }
}

impl<T> Default for Weak<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Drop for Weak<T> {
    fn drop(&mut self) {
        note_active_delta("weak", -1);
    }
}

/// Unique smart pointer - move-only, no copy allowed
/// Similar to Box<T> but with ownership tracking
#[derive(Debug)]
pub struct Unique<T> {
    value: Box<T>,
    ownership: OwnershipTracker,
    alloc_source: AllocSource,
}

impl<T> Unique<T> {
    /// Create a new unique value
    pub fn new(value: T) -> Self {
        note_active_delta("unique", 1);
        Unique {
            value: Box::new(value),
            ownership: OwnershipTracker::new_unique(),
            alloc_source: AllocSource::Heap,
        }
    }

    /// Create with allocation source
    pub fn with_source(value: T, source: AllocSource) -> Self {
        note_active_delta("unique", 1);
        Unique {
            value: Box::new(value),
            ownership: OwnershipTracker::new_unique(),
            alloc_source: source,
        }
    }

    /// Get reference to inner value
    #[inline]
    pub fn get(&self) -> &T {
        &self.value
    }

    /// Get mutable reference to inner value
    #[inline]
    pub fn get_mut(&mut self) -> &mut T {
        &mut self.value
    }

    /// Convert to inner value, consuming the Unique
    ///
    /// NOTE: We use ManuallyDrop + ptr::read because Unique implements Drop.
    /// Simply using *self.value would trigger the Drop impl which poisons
    /// the value in debug mode. ManuallyDrop prevents this.
    pub fn into_inner(self) -> T {
        // Use ManuallyDrop to prevent Drop from running (which would poison the value)
        use std::mem::ManuallyDrop;
        note_active_delta("unique", -1);
        let this = ManuallyDrop::new(self);
        // SAFETY: We're consuming self and only reading the value once.
        // ManuallyDrop ensures our Drop impl doesn't run.
        unsafe { std::ptr::read(&*this.value) }
    }

    /// Get allocation source
    #[inline]
    pub fn alloc_source(&self) -> AllocSource {
        self.alloc_source
    }

    /// Try to borrow immutably
    pub fn try_borrow(&self) -> bool {
        self.ownership.try_borrow()
    }

    /// Release immutable borrow
    pub fn release_borrow(&self) {
        self.ownership.release_borrow()
    }

    /// Convert to shared (transfers ownership)
    pub fn into_shared(self) -> Shared<T> {
        assert_arc_enabled();
        let value = self.into_inner();
        Shared::new(value)
    }
}

impl<T> std::ops::Deref for Unique<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

impl<T> std::ops::DerefMut for Unique<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.value
    }
}

impl<T> Drop for Unique<T> {
    fn drop(&mut self) {
        note_active_delta("unique", -1);
        // Poison in debug mode
        #[cfg(debug_assertions)]
        self.ownership.poison();
    }
}

// ============================================
// MEMORY REPORTING (--memory mode)
// ============================================

/// Optional source attribution for instrumented allocations (detailed profile only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct AllocationSite {
    pub file: Option<String>,
    pub line: Option<u32>,
    pub column: Option<u32>,
    pub function: Option<String>,
    pub category: Option<String>,
}

impl AllocationSite {
    pub fn label(&self) -> String {
        let file = self.file.as_deref().unwrap_or("<unknown>");
        let line = self
            .line
            .map(|n| n.to_string())
            .unwrap_or_else(|| "?".into());
        let func = self.function.as_deref().unwrap_or("<fn>");
        let cat = self.category.as_deref().unwrap_or("heap");
        format!("{file}:{line} {func} [{cat}]")
    }
}

/// Aggregated allocation-site counters (detailed profiling).
#[derive(Debug, Clone, Default)]
pub struct AllocationSiteStats {
    pub site: AllocationSite,
    pub count: usize,
    pub bytes: usize,
}

/// Memory statistics for reporting
#[derive(Debug, Clone, Default)]
pub struct MemoryReport {
    /// Total heap allocations
    pub heap_allocations: usize,
    /// Number of heap deallocation events recorded
    pub heap_deallocations: usize,
    /// Total heap bytes allocated
    pub heap_bytes: usize,
    /// Total arena allocations
    pub arena_allocations: usize,
    /// Number of arena release events recorded
    pub arena_deallocations: usize,
    /// Total arena bytes
    pub arena_bytes: usize,
    /// Total bump allocations
    pub bump_allocations: usize,
    /// Number of bump reset/release events recorded
    pub bump_deallocations: usize,
    /// Total bump bytes
    pub bump_bytes: usize,
    /// Active shared pointers
    pub active_shared: usize,
    /// Active unique pointers
    pub active_unique: usize,
    /// Active weak references
    pub active_weak: usize,
    /// Peak memory usage (bytes)
    pub peak_bytes: usize,
    /// Current memory usage (bytes)
    pub current_bytes: usize,
    /// Failed allocation requests reported by an instrumented allocator
    pub failed_allocations: usize,
    /// Allocation breakdown by source
    pub by_source: std::collections::HashMap<String, (usize, usize)>, // source -> (count, bytes)
    /// Estimated bump-allocator internal fragmentation in basis points
    /// (`unused_capacity * 10000 / reserved_capacity`). None/0 when unknown.
    pub bump_fragmentation_bp: usize,
    /// Reserved bump capacity observed while reporting is enabled
    pub bump_reserved_bytes: usize,
    /// Live bump payload bytes observed while reporting is enabled
    pub bump_live_bytes: usize,
    /// Top allocation sites when detailed profiling is enabled (by bytes desc).
    pub allocation_sites: Vec<AllocationSiteStats>,
}

impl MemoryReport {
    /// Create a new empty report
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a heap allocation
    pub fn record_heap_alloc(&mut self, bytes: usize) {
        self.heap_allocations = self.heap_allocations.saturating_add(1);
        self.heap_bytes = self.heap_bytes.saturating_add(bytes);
        self.current_bytes = self.current_bytes.saturating_add(bytes);
        self.peak_bytes = self.peak_bytes.max(self.current_bytes);
        self.record_source_alloc("heap", bytes);
    }

    /// Record a heap deallocation
    pub fn record_heap_dealloc(&mut self, bytes: usize) {
        self.heap_deallocations = self.heap_deallocations.saturating_add(1);
        self.current_bytes = self.current_bytes.saturating_sub(bytes);
    }

    /// Record an arena allocation
    pub fn record_arena_alloc(&mut self, bytes: usize) {
        self.arena_allocations = self.arena_allocations.saturating_add(1);
        self.arena_bytes = self.arena_bytes.saturating_add(bytes);
        self.current_bytes = self.current_bytes.saturating_add(bytes);
        self.peak_bytes = self.peak_bytes.max(self.current_bytes);
        self.record_source_alloc("arena", bytes);
    }

    /// Record a bump allocation
    pub fn record_bump_alloc(&mut self, bytes: usize) {
        self.bump_allocations = self.bump_allocations.saturating_add(1);
        self.bump_bytes = self.bump_bytes.saturating_add(bytes);
        self.current_bytes = self.current_bytes.saturating_add(bytes);
        self.peak_bytes = self.peak_bytes.max(self.current_bytes);
        self.record_source_alloc("bump", bytes);
    }

    /// Record a bulk arena release or reset. `bytes` is the region's live
    /// allocation footprint at reset time, not its reserved capacity.
    pub fn record_arena_dealloc(&mut self, bytes: usize) {
        self.arena_deallocations = self.arena_deallocations.saturating_add(1);
        self.current_bytes = self.current_bytes.saturating_sub(bytes);
    }

    /// Record a bump-region reset. `bytes` is the used footprint before reset.
    pub fn record_bump_dealloc(&mut self, bytes: usize) {
        self.bump_deallocations = self.bump_deallocations.saturating_add(1);
        self.current_bytes = self.current_bytes.saturating_sub(bytes);
    }

    /// Record an allocation failure observed by an instrumented allocator.
    pub fn record_allocation_failure(&mut self) {
        self.failed_allocations = self.failed_allocations.saturating_add(1);
    }

    fn record_source_alloc(&mut self, source: &str, bytes: usize) {
        let entry = self.by_source.entry(source.to_string()).or_default();
        entry.0 = entry.0.saturating_add(1);
        entry.1 = entry.1.saturating_add(bytes);
    }

    /// Record an attributed allocation site (no-op unless detailed profiling is on).
    pub fn record_allocation_site(&mut self, mut site: AllocationSite, bytes: usize) {
        if site.category.is_none() {
            site.category = Some("heap".into());
        }
        if let Some(existing) = self.allocation_sites.iter_mut().find(|s| s.site == site) {
            existing.count = existing.count.saturating_add(1);
            existing.bytes = existing.bytes.saturating_add(bytes);
        } else if self.allocation_sites.len() < 256 {
            self.allocation_sites.push(AllocationSiteStats {
                site,
                count: 1,
                bytes,
            });
        }
        self.allocation_sites
            .sort_by(|a, b| b.bytes.cmp(&a.bytes).then(b.count.cmp(&a.count)));
        if self.allocation_sites.len() > 64 {
            self.allocation_sites.truncate(64);
        }
    }

    /// Human-readable top allocation sites (empty when detailed profiling is off).
    pub fn format_allocation_sites(&self, limit: usize) -> String {
        if self.allocation_sites.is_empty() {
            return "  (no allocation-site data; enable --memory-profile=detailed)\n".into();
        }
        let mut out = String::from("Top allocation sites:\n");
        for (i, s) in self.allocation_sites.iter().take(limit).enumerate() {
            out.push_str(&format!(
                "  {}. {} — {} allocs, {} bytes\n",
                i + 1,
                s.site.label(),
                s.count,
                format_bytes(s.bytes)
            ));
        }
        out
    }

    /// Get total allocations
    pub fn total_allocations(&self) -> usize {
        self.heap_allocations
            .saturating_add(self.arena_allocations)
            .saturating_add(self.bump_allocations)
    }

    /// Get total release events recorded across all allocation sources.
    pub fn total_deallocations(&self) -> usize {
        self.heap_deallocations
            .saturating_add(self.arena_deallocations)
            .saturating_add(self.bump_deallocations)
    }

    /// Get total bytes
    pub fn total_bytes(&self) -> usize {
        self.heap_bytes
            .saturating_add(self.arena_bytes)
            .saturating_add(self.bump_bytes)
    }

    /// Format as human-readable string
    pub fn format(&self) -> String {
        format!(
            "Memory Report:\n\
             ├─ Heap: {} allocations, {} bytes\n\
             ├─ Arena: {} allocations, {} bytes\n\
             ├─ Bump: {} allocations, {} bytes\n\
             ├─ Total: {} allocations, {} bytes\n\
             ├─ Peak: {} bytes\n\
             ├─ Current: {} bytes\n\
             ├─ Deallocations: {} heap, {} arena resets, {} bump resets\n\
             ├─ Failed allocations: {}\n\
             ├─ Bump fragmentation (estimate): {} bp (live {} / reserved {})\n\
             └─ Smart Pointers: {} shared, {} unique, {} weak",
            self.heap_allocations,
            format_bytes(self.heap_bytes),
            self.arena_allocations,
            format_bytes(self.arena_bytes),
            self.bump_allocations,
            format_bytes(self.bump_bytes),
            self.total_allocations(),
            format_bytes(self.total_bytes()),
            format_bytes(self.peak_bytes),
            format_bytes(self.current_bytes),
            self.heap_deallocations,
            self.arena_deallocations,
            self.bump_deallocations,
            self.failed_allocations,
            self.bump_fragmentation_bp,
            format_bytes(self.bump_live_bytes),
            format_bytes(self.bump_reserved_bytes),
            self.active_shared,
            self.active_unique,
            self.active_weak
        )
    }

    /// Machine-readable JSON for `--memory-profile=json` / tooling.
    /// Distinguishes live tracked bytes from bump reserved capacity.
    pub fn to_json(&self) -> String {
        let mut sources = String::from("{");
        let mut first = true;
        for (name, (count, bytes)) in &self.by_source {
            if !first {
                sources.push(',');
            }
            first = false;
            sources.push_str(&format!(
                "\"{}\":{{\"count\":{},\"bytes\":{}}}",
                name.replace('"', "\\\""),
                count,
                bytes
            ));
        }
        sources.push('}');
        format!(
            "{{\
\"heap_allocations\":{},\
\"heap_deallocations\":{},\
\"heap_bytes\":{},\
\"arena_allocations\":{},\
\"arena_deallocations\":{},\
\"arena_bytes\":{},\
\"bump_allocations\":{},\
\"bump_deallocations\":{},\
\"bump_bytes\":{},\
\"total_allocations\":{},\
\"total_deallocations\":{},\
\"current_live_bytes\":{},\
\"peak_live_bytes\":{},\
\"tracked_allocated_bytes\":{},\
\"failed_allocations\":{},\
\"bump_fragmentation_bp\":{},\
\"bump_live_bytes\":{},\
\"bump_reserved_bytes\":{},\
\"active_shared\":{},\
\"active_unique\":{},\
\"active_weak\":{},\
\"by_source\":{},\
\"allocation_sites\":{}\
}}",
            self.heap_allocations,
            self.heap_deallocations,
            self.heap_bytes,
            self.arena_allocations,
            self.arena_deallocations,
            self.arena_bytes,
            self.bump_allocations,
            self.bump_deallocations,
            self.bump_bytes,
            self.total_allocations(),
            self.total_deallocations(),
            self.current_bytes,
            self.peak_bytes,
            self.total_bytes(),
            self.failed_allocations,
            self.bump_fragmentation_bp,
            self.bump_live_bytes,
            self.bump_reserved_bytes,
            self.active_shared,
            self.active_unique,
            self.active_weak,
            sources,
            self.allocation_sites_json()
        )
    }

    fn allocation_sites_json(&self) -> String {
        let mut out = String::from("[");
        for (i, s) in self.allocation_sites.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(&format!(
                "{{\"label\":{},\"count\":{},\"bytes\":{},\"file\":{},\"line\":{},\"function\":{},\"category\":{}}}",
                json_str(&s.site.label()),
                s.count,
                s.bytes,
                json_opt_str(s.site.file.as_deref()),
                s.site
                    .line
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "null".into()),
                json_opt_str(s.site.function.as_deref()),
                json_opt_str(s.site.category.as_deref()),
            ));
        }
        out.push(']');
        out
    }
}

fn json_str(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn json_opt_str(s: Option<&str>) -> String {
    match s {
        Some(v) => json_str(v),
        None => "null".into(),
    }
}

impl MemoryReport {
    fn adjust_active(slot: &mut usize, delta: isize) {
        if delta >= 0 {
            *slot = slot.saturating_add(delta as usize);
        } else {
            *slot = slot.saturating_sub((-delta) as usize);
        }
    }
}

fn note_active_delta(kind: &str, delta: isize) {
    if !memory_reporting_enabled() {
        return;
    }
    THREAD_MEMORY_REPORT.with(|report| {
        let mut report = report.borrow_mut();
        match kind {
            "shared" => MemoryReport::adjust_active(&mut report.active_shared, delta),
            "unique" => MemoryReport::adjust_active(&mut report.active_unique, delta),
            "weak" => MemoryReport::adjust_active(&mut report.active_weak, delta),
            _ => {}
        }
    });
}

/// Refresh bump fragmentation estimate from the thread-local bump allocator.
pub fn refresh_bump_fragmentation_estimate() {
    if !memory_reporting_enabled() {
        return;
    }
    let (live, reserved) = THREAD_BUMP.with(|bump| {
        let bump = bump.borrow();
        let (live, _, _) = bump.stats();
        let reserved = bump.reserved_capacity();
        (live, reserved)
    });
    THREAD_MEMORY_REPORT.with(|report| {
        let mut report = report.borrow_mut();
        report.bump_live_bytes = live;
        report.bump_reserved_bytes = reserved;
        report.bump_fragmentation_bp = if reserved == 0 {
            0
        } else {
            let unused = reserved.saturating_sub(live);
            (unused.saturating_mul(10_000)) / reserved
        };
    });
}

/// Format bytes in human-readable form
fn format_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{} B", bytes)
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else if bytes < 1024 * 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

// ============================================
// THREAD-LOCAL STORAGE FOR ARENAS
// ============================================

thread_local! {
    /// Thread-local arena for temporary allocations
    static THREAD_ARENA: std::cell::RefCell<Arena> = std::cell::RefCell::new(Arena::new());

    /// Thread-local bump allocator
    static THREAD_BUMP: std::cell::RefCell<BumpAllocator> = std::cell::RefCell::new(BumpAllocator::new());

    /// Thread-local memory report
    static THREAD_MEMORY_REPORT: std::cell::RefCell<MemoryReport> = std::cell::RefCell::new(MemoryReport::new());

    /// Disabled by default; only a TLS flag check remains on the fast path.
    static MEMORY_REPORTING_ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// Detailed allocation-site attribution (off by default; non-zero overhead).
    static ALLOCATION_SITE_PROFILING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };

    /// Current allocation site tag for instrumented helpers (detailed mode).
    static CURRENT_ALLOCATION_SITE: std::cell::RefCell<Option<AllocationSite>> =
        const { std::cell::RefCell::new(None) };
}

/// Allocate in thread-local arena
pub fn arena_alloc<T>(value: T) -> *mut T {
    let ptr = THREAD_ARENA.with(|arena| {
        let mut arena = arena.borrow_mut();
        arena.alloc(value) as *mut T
    });
    if memory_reporting_enabled() {
        record_alloc(AllocSource::Arena, std::mem::size_of::<T>());
    }
    ptr
}

/// Reset thread-local arena
pub fn arena_reset() {
    let bytes_used = THREAD_ARENA.with(|arena| arena.borrow().stats().0);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        THREAD_ARENA.with(|arena| {
            arena.borrow_mut().reset();
        });
    }));
    if memory_reporting_enabled() {
        record_dealloc(AllocSource::Arena, bytes_used);
    }
    if let Err(payload) = result
        && !std::thread::panicking()
    {
        std::panic::resume_unwind(payload);
    }
}

/// Allocate in thread-local bump allocator
pub fn bump_alloc<T>(value: T) -> *mut T {
    let ptr = THREAD_BUMP.with(|bump| {
        let mut bump = bump.borrow_mut();
        bump.alloc(value) as *mut T
    });
    if memory_reporting_enabled() {
        record_alloc(AllocSource::Bump, std::mem::size_of::<T>());
    }
    ptr
}

/// Reset thread-local bump allocator
pub fn bump_reset() {
    let bytes_used = THREAD_BUMP.with(|bump| bump.borrow().stats().0);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        THREAD_BUMP.with(|bump| {
            bump.borrow_mut().reset();
        });
    }));
    if memory_reporting_enabled() {
        record_dealloc(AllocSource::Bump, bytes_used);
    }
    if let Err(payload) = result
        && !std::thread::panicking()
    {
        std::panic::resume_unwind(payload);
    }
}

/// Get thread-local memory report
pub fn get_memory_report() -> MemoryReport {
    refresh_bump_fragmentation_estimate();
    THREAD_MEMORY_REPORT.with(|report| report.borrow().clone())
}

/// Enable or disable per-thread allocation reporting. It is disabled by
/// default; instrumented allocation helpers perform a TLS flag check.
pub fn set_memory_reporting_enabled(enabled: bool) {
    MEMORY_REPORTING_ENABLED.with(|state| state.set(enabled));
}

fn memory_reporting_enabled() -> bool {
    MEMORY_REPORTING_ENABLED.with(std::cell::Cell::get)
}

/// Enable or disable allocation-site attribution (implies memory reporting).
pub fn set_allocation_site_profiling(enabled: bool) {
    ALLOCATION_SITE_PROFILING.with(|state| state.set(enabled));
    if enabled {
        set_memory_reporting_enabled(true);
    }
}

pub fn allocation_site_profiling_enabled() -> bool {
    ALLOCATION_SITE_PROFILING.with(std::cell::Cell::get)
}

/// Tag subsequent instrumented allocations on this thread with a source site.
pub fn set_current_allocation_site(site: Option<AllocationSite>) {
    CURRENT_ALLOCATION_SITE.with(|slot| *slot.borrow_mut() = site);
}

/// Run `f` with a temporary allocation-site tag.
pub fn with_allocation_site<R>(site: AllocationSite, f: impl FnOnce() -> R) -> R {
    let prev = CURRENT_ALLOCATION_SITE.with(|slot| slot.borrow().clone());
    set_current_allocation_site(Some(site));
    let result = f();
    set_current_allocation_site(prev);
    result
}

/// Clear this thread's accumulated memory report.
pub fn reset_memory_report() {
    THREAD_MEMORY_REPORT.with(|report| *report.borrow_mut() = MemoryReport::new());
    reset_process_heap_profile();
}

// ============================================
// PROCESS-WIDE HEAP PROFILING (opt-in)
// ============================================

static HEAP_PROFILING_ENABLED: AtomicBool = AtomicBool::new(false);
static HEAP_ALLOCS: AtomicU64 = AtomicU64::new(0);
static HEAP_DEALLOCS: AtomicU64 = AtomicU64::new(0);
static HEAP_BYTES_ALLOCATED: AtomicU64 = AtomicU64::new(0);
static HEAP_BYTES_DEALLOCATED: AtomicU64 = AtomicU64::new(0);
static HEAP_LIVE_BYTES: AtomicU64 = AtomicU64::new(0);
static HEAP_PEAK_BYTES: AtomicU64 = AtomicU64::new(0);
static HEAP_FAILURES: AtomicU64 = AtomicU64::new(0);

/// Enable or disable process-wide GlobalAlloc interception counters.
pub fn set_heap_profiling_enabled(enabled: bool) {
    HEAP_PROFILING_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Whether the process-wide heap profiler is enabled.
pub fn heap_profiling_enabled() -> bool {
    HEAP_PROFILING_ENABLED.load(Ordering::Relaxed)
}

/// Reset process-wide heap profiler counters.
pub fn reset_process_heap_profile() {
    HEAP_ALLOCS.store(0, Ordering::Relaxed);
    HEAP_DEALLOCS.store(0, Ordering::Relaxed);
    HEAP_BYTES_ALLOCATED.store(0, Ordering::Relaxed);
    HEAP_BYTES_DEALLOCATED.store(0, Ordering::Relaxed);
    HEAP_LIVE_BYTES.store(0, Ordering::Relaxed);
    HEAP_PEAK_BYTES.store(0, Ordering::Relaxed);
    HEAP_FAILURES.store(0, Ordering::Relaxed);
}

/// Snapshot of process-wide heap profiler counters.
#[derive(Debug, Clone, Default)]
pub struct ProcessHeapProfile {
    pub enabled: bool,
    pub allocations: u64,
    pub deallocations: u64,
    pub bytes_allocated: u64,
    pub bytes_deallocated: u64,
    pub live_bytes: u64,
    pub peak_bytes: u64,
    pub failures: u64,
}

/// Read process-wide heap profiler counters.
pub fn get_process_heap_profile() -> ProcessHeapProfile {
    ProcessHeapProfile {
        enabled: heap_profiling_enabled(),
        allocations: HEAP_ALLOCS.load(Ordering::Relaxed),
        deallocations: HEAP_DEALLOCS.load(Ordering::Relaxed),
        bytes_allocated: HEAP_BYTES_ALLOCATED.load(Ordering::Relaxed),
        bytes_deallocated: HEAP_BYTES_DEALLOCATED.load(Ordering::Relaxed),
        live_bytes: HEAP_LIVE_BYTES.load(Ordering::Relaxed),
        peak_bytes: HEAP_PEAK_BYTES.load(Ordering::Relaxed),
        failures: HEAP_FAILURES.load(Ordering::Relaxed),
    }
}

fn note_global_alloc(bytes: usize) {
    if !heap_profiling_enabled() {
        return;
    }
    HEAP_ALLOCS.fetch_add(1, Ordering::Relaxed);
    HEAP_BYTES_ALLOCATED.fetch_add(bytes as u64, Ordering::Relaxed);
    let live = HEAP_LIVE_BYTES.fetch_add(bytes as u64, Ordering::Relaxed) + bytes as u64;
    HEAP_PEAK_BYTES.fetch_max(live, Ordering::Relaxed);
}

fn note_global_dealloc(bytes: usize) {
    if !heap_profiling_enabled() {
        return;
    }
    HEAP_DEALLOCS.fetch_add(1, Ordering::Relaxed);
    HEAP_BYTES_DEALLOCATED.fetch_add(bytes as u64, Ordering::Relaxed);
    let _ = HEAP_LIVE_BYTES.try_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
        Some(v.saturating_sub(bytes as u64))
    });
}

fn note_global_failure() {
    if heap_profiling_enabled() {
        HEAP_FAILURES.fetch_add(1, Ordering::Relaxed);
    }
}

/// Opt-in `GlobalAlloc` wrapper around the system allocator that feeds
/// [`get_process_heap_profile`]. Install from the `adesh` binary with
/// `#[global_allocator]` when the `mimalloc` feature is not selected.
pub struct ProfilingAllocator;

unsafe impl GlobalAlloc for ProfilingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if ptr.is_null() {
            note_global_failure();
        } else {
            note_global_alloc(layout.size());
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if ptr.is_null() {
            note_global_failure();
        } else {
            note_global_alloc(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        note_global_dealloc(layout.size());
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = unsafe { System.realloc(ptr, layout, new_size) };
        if new_ptr.is_null() {
            note_global_failure();
        } else {
            note_global_dealloc(layout.size());
            note_global_alloc(new_size);
        }
        new_ptr
    }
}

/// Record allocation in thread-local memory report
pub fn record_alloc(source: AllocSource, bytes: usize) {
    THREAD_MEMORY_REPORT.with(|report| {
        let mut report = report.borrow_mut();
        match source {
            AllocSource::Heap => report.record_heap_alloc(bytes),
            AllocSource::Arena => report.record_arena_alloc(bytes),
            AllocSource::Bump => report.record_bump_alloc(bytes),
            // Stack and Unknown allocations are not tracked in the memory report
            // since stack allocations don't go through the allocator and
            // unknown allocations represent legacy/untracked paths
            AllocSource::Stack | AllocSource::Unknown => {}
        }
        if allocation_site_profiling_enabled()
            && !matches!(source, AllocSource::Stack | AllocSource::Unknown)
        {
            let mut site = CURRENT_ALLOCATION_SITE
                .with(|slot| slot.borrow().clone())
                .unwrap_or_default();
            if site.category.is_none() {
                site.category = Some(
                    match source {
                        AllocSource::Heap => "heap",
                        AllocSource::Arena => "arena",
                        AllocSource::Bump => "bump",
                        AllocSource::Stack | AllocSource::Unknown => "unknown",
                    }
                    .into(),
                );
            }
            report.record_allocation_site(site, bytes);
        }
    });
}

/// Record a deallocation from an explicitly instrumented allocation path.
pub fn record_dealloc(source: AllocSource, bytes: usize) {
    THREAD_MEMORY_REPORT.with(|report| {
        let mut report = report.borrow_mut();
        match source {
            AllocSource::Heap => report.record_heap_dealloc(bytes),
            AllocSource::Arena => report.record_arena_dealloc(bytes),
            AllocSource::Bump => report.record_bump_dealloc(bytes),
            AllocSource::Stack | AllocSource::Unknown => {}
        }
    });
}

// ============================================
// BORROW CHECKER PREPASS SUPPORT
// ============================================

/// Borrow state for a variable during analysis
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BorrowState {
    /// Not borrowed
    Unborrowed,
    /// Immutably borrowed (count of active borrows)
    ImmutablyBorrowed(usize),
    /// Mutably borrowed
    MutablyBorrowed,
    /// Moved (no longer accessible)
    Moved,
}

/// Borrow checker context for HIR analysis
#[derive(Debug, Default)]
pub struct BorrowChecker {
    /// Variable borrow states
    states: std::collections::HashMap<String, BorrowState>,
    /// Errors accumulated during checking
    errors: Vec<BorrowError>,
    /// Current scope depth
    scope_depth: usize,
}

/// Error from borrow checking
#[derive(Debug, Clone)]
pub struct BorrowError {
    pub variable: String,
    pub message: String,
    pub location: Option<String>,
}

impl BorrowChecker {
    /// Create a new borrow checker
    pub fn new() -> Self {
        Self::default()
    }

    /// Enter a new scope
    pub fn enter_scope(&mut self) {
        self.scope_depth += 1;
    }

    /// Exit current scope (releases all borrows in scope)
    pub fn exit_scope(&mut self) {
        self.scope_depth = self.scope_depth.saturating_sub(1);
    }

    /// Declare a new variable
    pub fn declare(&mut self, name: String) {
        self.states.insert(name, BorrowState::Unborrowed);
    }

    /// Try to borrow immutably
    pub fn try_borrow(&mut self, name: &str) -> bool {
        match self.states.get(name) {
            Some(BorrowState::Unborrowed) => {
                self.states
                    .insert(name.to_string(), BorrowState::ImmutablyBorrowed(1));
                true
            }
            Some(BorrowState::ImmutablyBorrowed(n)) => {
                self.states
                    .insert(name.to_string(), BorrowState::ImmutablyBorrowed(n + 1));
                true
            }
            Some(BorrowState::MutablyBorrowed) => {
                self.errors.push(BorrowError {
                    variable: name.to_string(),
                    message: format!("Cannot borrow '{}' immutably while mutably borrowed", name),
                    location: None,
                });
                false
            }
            Some(BorrowState::Moved) => {
                self.errors.push(BorrowError {
                    variable: name.to_string(),
                    message: format!("Cannot borrow '{}' - value has been moved", name),
                    location: None,
                });
                false
            }
            None => {
                self.errors.push(BorrowError {
                    variable: name.to_string(),
                    message: format!("Unknown variable '{}'", name),
                    location: None,
                });
                false
            }
        }
    }

    /// Try to borrow mutably
    pub fn try_borrow_mut(&mut self, name: &str) -> bool {
        match self.states.get(name) {
            Some(BorrowState::Unborrowed) => {
                self.states
                    .insert(name.to_string(), BorrowState::MutablyBorrowed);
                true
            }
            Some(BorrowState::ImmutablyBorrowed(_)) => {
                self.errors.push(BorrowError {
                    variable: name.to_string(),
                    message: format!("Cannot borrow '{}' mutably while immutably borrowed", name),
                    location: None,
                });
                false
            }
            Some(BorrowState::MutablyBorrowed) => {
                self.errors.push(BorrowError {
                    variable: name.to_string(),
                    message: format!("Cannot borrow '{}' mutably more than once", name),
                    location: None,
                });
                false
            }
            Some(BorrowState::Moved) => {
                self.errors.push(BorrowError {
                    variable: name.to_string(),
                    message: format!("Cannot borrow '{}' - value has been moved", name),
                    location: None,
                });
                false
            }
            None => {
                self.errors.push(BorrowError {
                    variable: name.to_string(),
                    message: format!("Unknown variable '{}'", name),
                    location: None,
                });
                false
            }
        }
    }

    /// Release an immutable borrow
    pub fn release_borrow(&mut self, name: &str) {
        if let Some(BorrowState::ImmutablyBorrowed(n)) = self.states.get(name) {
            if *n <= 1 {
                self.states
                    .insert(name.to_string(), BorrowState::Unborrowed);
            } else {
                self.states
                    .insert(name.to_string(), BorrowState::ImmutablyBorrowed(n - 1));
            }
        }
    }

    /// Release a mutable borrow
    pub fn release_borrow_mut(&mut self, name: &str) {
        if let Some(BorrowState::MutablyBorrowed) = self.states.get(name) {
            self.states
                .insert(name.to_string(), BorrowState::Unborrowed);
        }
    }

    /// Mark a variable as moved
    pub fn mark_moved(&mut self, name: &str) {
        if self.states.contains_key(name) {
            self.states.insert(name.to_string(), BorrowState::Moved);
        }
    }

    /// Get accumulated errors
    pub fn errors(&self) -> &[BorrowError] {
        &self.errors
    }

    /// Get accumulated errors (alias)
    pub fn get_errors(&self) -> &[BorrowError] {
        &self.errors
    }

    /// Get borrow state of a variable
    pub fn get_state(&self, name: &str) -> Option<&BorrowState> {
        self.states.get(name)
    }

    /// Check if variable is currently borrowed (mutably or immutably)
    pub fn is_borrowed(&self, name: &str) -> bool {
        matches!(
            self.states.get(name),
            Some(BorrowState::ImmutablyBorrowed(_)) | Some(BorrowState::MutablyBorrowed)
        )
    }

    /// Check if there are any errors
    pub fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }

    /// Clear errors
    pub fn clear_errors(&mut self) {
        self.errors.clear();
    }
}

// ============================================
// TESTS
// ============================================

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_make_mut_dissociates_weak_and_preserves_other_owners() {
        let mut value = Shared::new(String::from("original"));
        let weak = value.downgrade();
        value.make_mut().push_str(" updated");
        assert!(weak.upgrade().is_none());
        let other = value.clone();
        value.make_mut().push('!');
        assert_eq!(other.get(), "original updated");
        assert_eq!(value.get(), "original updated!");
    }

    #[test]
    fn concurrent_weak_upgrade_never_resurrects_payload() {
        struct Payload(Arc<AtomicUsize>);
        impl Drop for Payload {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        for _ in 0..32 {
            let drops = Arc::new(AtomicUsize::new(0));
            let owner = Shared::new(Payload(Arc::clone(&drops)));
            let weak = owner.downgrade();
            let observer = weak.clone();
            let thread = std::thread::spawn(move || {
                for _ in 0..1000 {
                    drop(observer.upgrade());
                }
            });
            drop(owner);
            thread.join().unwrap();
            assert!(weak.upgrade().is_none());
            assert_eq!(drops.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn test_ref_count() {
        let rc = RefCount::new();
        assert_eq!(rc.strong_count(), 1);

        rc.inc_strong();
        assert_eq!(rc.strong_count(), 2);

        assert!(!rc.dec_strong());
        assert_eq!(rc.strong_count(), 1);

        assert!(rc.dec_strong());
        assert!(!rc.dec_strong());
        assert_eq!(rc.strong_count(), 0);
        assert_eq!(rc.dec_weak(), 0);
        assert_eq!(rc.inc_weak(), 1);
        assert_eq!(rc.dec_weak(), 0);
    }

    #[test]
    fn test_ownership_tracker() {
        let tracker = OwnershipTracker::new_unique();
        assert!(tracker.is_valid());
        assert_eq!(tracker.kind(), OwnershipKind::Unique);

        // Test borrowing
        assert!(tracker.try_borrow());
        assert_eq!(tracker.kind(), OwnershipKind::Borrowed);

        tracker.release_borrow();
        assert_eq!(tracker.kind(), OwnershipKind::Unique);

        // Test mutable borrowing
        assert!(tracker.try_borrow_mut());
        assert_eq!(tracker.kind(), OwnershipKind::BorrowedMut);

        // Can't borrow while mutably borrowed
        assert!(!tracker.try_borrow());

        tracker.release_borrow_mut();
        assert_eq!(tracker.kind(), OwnershipKind::Unique);
    }

    #[test]
    fn immutable_borrow_release_preserves_shared_owner_state() {
        let tracker = OwnershipTracker::new_unique();
        tracker.mark_shared();

        assert!(tracker.try_borrow());
        assert_eq!(tracker.kind(), OwnershipKind::Borrowed);
        tracker.release_borrow();

        assert_eq!(tracker.kind(), OwnershipKind::Shared);
        assert!(tracker.is_valid());
        assert!(tracker.can_move());
    }

    #[test]
    fn releasing_borrow_does_not_revive_moved_or_poisoned_value() {
        let moved = OwnershipTracker::new_unique();
        assert!(moved.try_borrow());
        moved.mark_moved();
        moved.release_borrow();
        assert_eq!(moved.kind(), OwnershipKind::Moved);
        assert!(!moved.is_valid());
        assert!(!moved.try_borrow());

        let poisoned = OwnershipTracker::new_unique();
        assert!(poisoned.try_borrow_mut());
        #[cfg(debug_assertions)]
        poisoned.poison();
        poisoned.release_borrow_mut();
        #[cfg(debug_assertions)]
        {
            assert_eq!(poisoned.kind(), OwnershipKind::Poisoned);
            assert!(!poisoned.is_valid());
        }
    }

    #[test]
    fn immutable_borrow_count_saturates_without_corrupting_state() {
        let tracker = OwnershipTracker::new_unique();
        tracker.state.store(
            OwnershipTracker::pack(OwnershipKind::Unique, OwnershipTracker::MAX_BORROWS, false),
            Ordering::Release,
        );

        assert!(!tracker.try_borrow());
        assert_eq!(tracker.kind(), OwnershipKind::Borrowed);
        assert!(tracker.is_borrowed());
    }

    #[test]
    fn test_sso_string() {
        // Short string - inline
        let short = SsoString::new("hello");
        assert!(short.is_inline());
        assert_eq!(short.as_str(), "hello");
        assert_eq!(short.len(), 5);

        // Long string - heap
        let long_str = "this is a very long string that exceeds the SSO limit";
        let long = SsoString::new(long_str);
        assert!(!long.is_inline());
        assert_eq!(long.len(), long_str.len());
    }

    #[test]
    fn test_bump_allocator() {
        let mut bump = BumpAllocator::new();

        let a = bump.alloc(42i32);
        assert_eq!(*a, 42);

        let b = bump.alloc("hello".to_string());
        assert_eq!(b.as_str(), "hello");

        let (total, count, chunks) = bump.stats();
        assert!(total > 0);
        assert_eq!(count, 2);
        assert_eq!(chunks, 1);

        bump.reset();
        let (total, count, _) = bump.stats();
        assert_eq!(total, 0);
        assert_eq!(count, 0);
    }

    #[test]
    fn test_arena() {
        let mut arena = Arena::new();
        assert_eq!(arena.generation(), 0);

        let _x = arena.alloc(100i32);
        let _y = arena.alloc("test".to_string());

        arena.reset();
        assert_eq!(arena.generation(), 1);
    }

    #[test]
    fn test_lifetime_tracker() {
        let mut tracker = LifetimeTracker::new();

        // Register variable in global scope
        tracker.register_var("global".to_string(), true);

        // Enter function scope
        let fn_scope = tracker.enter_scope();
        tracker.register_var("local".to_string(), false);

        // local cannot escape to global
        assert!(tracker.validate_no_escape("local", ScopeId(0)).is_err());

        // global can be referenced anywhere
        assert!(tracker.validate_no_escape("global", fn_scope).is_ok());

        tracker.exit_scope();
    }

    #[test]
    fn test_shared_pointer() {
        let shared1 = Shared::new(42);
        assert_eq!(*shared1, 42);
        assert_eq!(shared1.strong_count(), 1);

        // Clone creates a new reference
        let shared2 = shared1.clone();
        assert_eq!(*shared2, 42);
        assert_eq!(shared1.strong_count(), 2);
        assert_eq!(shared2.strong_count(), 2);

        // Test weak reference
        let weak = shared1.downgrade();
        assert!(weak.is_alive());

        let upgraded = weak.upgrade();
        assert!(upgraded.is_some());
        assert_eq!(*upgraded.unwrap(), 42);
    }

    #[test]
    fn test_unique_pointer() {
        let mut unique = Unique::new(100);
        assert_eq!(*unique, 100);

        // Modify through mutable reference
        *unique.get_mut() = 200;
        assert_eq!(*unique, 200);

        // Convert to shared
        let shared = unique.into_shared();
        assert_eq!(*shared, 200);
    }

    #[test]
    fn test_memory_report() {
        let mut report = MemoryReport::new();

        report.record_heap_alloc(1024);
        report.record_arena_alloc(512);
        report.record_bump_alloc(256);

        assert_eq!(report.total_allocations(), 3);
        assert_eq!(report.total_bytes(), 1024 + 512 + 256);
        assert_eq!(report.peak_bytes, 1024 + 512 + 256);

        report.record_heap_dealloc(1024);
        assert_eq!(report.current_bytes, 512 + 256);
    }

    #[test]
    fn test_borrow_checker() {
        let mut checker = BorrowChecker::new();

        // Declare a variable
        checker.declare("x".to_string());

        // Multiple immutable borrows allowed
        assert!(checker.try_borrow("x"));
        assert!(checker.try_borrow("x"));

        // Mutable borrow not allowed while immutably borrowed
        assert!(!checker.try_borrow_mut("x"));
        assert!(checker.has_errors());

        // Release borrows
        checker.release_borrow("x");
        checker.release_borrow("x");
        checker.clear_errors();

        // Now mutable borrow works
        assert!(checker.try_borrow_mut("x"));

        // Can't borrow immutably while mutably borrowed
        assert!(!checker.try_borrow("x"));
    }

    #[test]
    fn test_alloc_source() {
        let shared_heap = Shared::with_source(42, AllocSource::Heap);
        assert_eq!(shared_heap.alloc_source(), AllocSource::Heap);

        let shared_arena = Shared::with_source(42, AllocSource::Arena);
        assert_eq!(shared_arena.alloc_source(), AllocSource::Arena);
    }
}
