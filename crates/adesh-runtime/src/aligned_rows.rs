//! Storage for values that have to start on cache lines and that grows where
//! it is.
//!
//! The standard allocator interface copies memory that needs more than the
//! usual alignment into new memory each time it grows. For large blocks the
//! system can move the pages instead, if it is asked for normal alignment.

use std::alloc::{Layout, alloc, dealloc, realloc};
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

/// What every allocator gives without extra work.
const USUAL_ALIGN: usize = 2 * std::mem::size_of::<usize>();

pub(crate) struct AlignedRows<T> {
    /// The first value, somewhere in `block`.
    start: NonNull<T>,
    len: usize,
    capacity: usize,
    /// Where the memory starts, if there is any.
    block: *mut u8,
}

// SAFETY: this owns its values, like a `Vec`.
unsafe impl<T: Send> Send for AlignedRows<T> {}

impl<T> AlignedRows<T> {
    /// How far the first value may be from the start of the block.
    const SLACK: usize = std::mem::align_of::<T>().saturating_sub(USUAL_ALIGN);

    pub(crate) const fn new() -> Self {
        Self {
            start: NonNull::dangling(),
            len: 0,
            capacity: 0,
            block: std::ptr::null_mut(),
        }
    }

    fn layout(capacity: usize) -> Option<Layout> {
        let bytes = capacity.checked_mul(std::mem::size_of::<T>())?;
        let align = std::mem::align_of::<T>().min(USUAL_ALIGN);
        Layout::from_size_align(bytes.checked_add(Self::SLACK)?, align).ok()
    }

    /// Make room for `more` values. False if there is no memory for them.
    fn reserve(&mut self, more: usize) -> bool {
        const { assert!(std::mem::size_of::<T>() != 0) };
        let Some(needed) = self.len.checked_add(more) else {
            return false;
        };
        if needed <= self.capacity {
            return true;
        }
        let capacity = needed.max(self.capacity.saturating_mul(2));
        let Some(layout) = Self::layout(capacity) else {
            return false;
        };
        let (block, before) = if self.block.is_null() {
            // SAFETY: the layout is not empty, as the values are not and at
            // least one is needed.
            (unsafe { alloc(layout) }, 0)
        } else {
            let old = Self::layout(self.capacity).expect("it was allocated so");
            let before = self.start.as_ptr() as usize - self.block as usize;
            // SAFETY: the block has the layout `old`, with the same alignment,
            // and `layout` checked the new size.
            (unsafe { realloc(self.block, old, layout.size()) }, before)
        };
        if block.is_null() {
            return false;
        }
        let after = block.align_offset(std::mem::align_of::<T>());
        assert!(after <= Self::SLACK);
        // SAFETY: both places are at most `SLACK` into the block, which has
        // room for `capacity` values after that. The values were moved with the
        // block, so they are `before` bytes from its start.
        unsafe {
            if after != before {
                let bytes = self.len * std::mem::size_of::<T>();
                std::ptr::copy(block.add(before), block.add(after), bytes);
            }
            self.start = NonNull::new_unchecked(block.add(after).cast());
        }
        self.block = block;
        self.capacity = capacity;
        true
    }

    /// Append `count` values. False, and nothing happened, if there is no
    /// memory for them.
    pub(crate) fn extend(&mut self, count: usize, mut make: impl FnMut() -> T) -> bool {
        if !self.reserve(count) {
            return false;
        }
        for _ in 0..count {
            let value = make();
            // SAFETY: there is room for `count` values after the first `len`.
            unsafe { self.start.add(self.len).write(value) };
            self.len += 1;
        }
        true
    }
}

impl<T> Deref for AlignedRows<T> {
    type Target = [T];

    #[inline(always)]
    fn deref(&self) -> &[T] {
        // SAFETY: the first `len` values are there, and `start` is aligned.
        unsafe { std::slice::from_raw_parts(self.start.as_ptr(), self.len) }
    }
}

impl<T> DerefMut for AlignedRows<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: as in `deref`; `self` is borrowed for as long as the result.
        unsafe { std::slice::from_raw_parts_mut(self.start.as_ptr(), self.len) }
    }
}

impl<T> Drop for AlignedRows<T> {
    fn drop(&mut self) {
        if self.block.is_null() {
            return;
        }
        let layout = Self::layout(self.capacity).expect("it was allocated so");
        // SAFETY: the values are not used again, and the block has this layout.
        unsafe {
            std::ptr::drop_in_place::<[T]>(&mut **self);
            dealloc(self.block, layout);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    #[repr(align(64))]
    struct Line(Rc<()>, usize);

    #[test]
    fn values_stay_aligned_and_whole_as_it_grows() {
        let owner = Rc::new(());
        let mut rows = AlignedRows::new();
        assert!(rows.is_empty());
        let mut others = Vec::new();
        let mut next = 0;
        while rows.len() < 20_000 {
            assert!(rows.extend(1 + rows.len() / 3, || {
                next += 1;
                Line(owner.clone(), next - 1)
            }));
            assert_eq!(rows.as_ptr() as usize % 64, 0);
            assert!(rows.iter().enumerate().all(|(at, line)| line.1 == at));
            // So that the block cannot always grow where it is.
            others.push(vec![1u8; 24 + rows.len() * 7]);
        }
        rows[7].1 = 70;
        assert_eq!(rows[7].1, 70);
        assert_eq!(Rc::strong_count(&rows[0].0), rows.len() + 1);
        drop(rows);
        assert_eq!(Rc::strong_count(&owner), 1);
    }

    #[test]
    fn too_much_is_refused() {
        let mut rows = AlignedRows::<Line>::new();
        assert!(!rows.extend(usize::MAX / 8, || unreachable!()));
        assert!(!rows.extend(usize::MAX, || unreachable!()));
        assert!(rows.is_empty());
    }
}
