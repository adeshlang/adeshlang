//! System Page Allocator.

use std::alloc::{Layout, alloc, alloc_zeroed, dealloc, realloc};
use std::ops::{Deref, DerefMut};
use std::ptr::{NonNull, null_mut};

/// Zero-dependency System Page Allocator wrapping global OS virtual memory.
pub struct SystemAllocator;

impl SystemAllocator {
    pub const fn new() -> Self {
        Self
    }

    #[inline]
    pub fn allocate(&self, size: usize, align: usize) -> *mut u8 {
        if size == 0 {
            return null_mut();
        }
        let align = if align == 0 { 8 } else { align };
        if let Ok(layout) = Layout::from_size_align(size, align) {
            // SAFETY: the layout is valid and non-zero, as required by `alloc`.
            unsafe { alloc(layout) }
        } else {
            null_mut()
        }
    }

    /// Allocate a byte region whose ownership and deallocation are managed by
    /// Rust. Returns `None` for zero size, invalid alignment, or allocation
    /// failure.
    pub fn allocate_owned(&self, size: usize, align: usize) -> Option<SystemAllocation> {
        if size == 0 {
            return None;
        }
        let effective_align = if align == 0 { 8 } else { align };
        let layout = Layout::from_size_align(size, effective_align).ok()?;
        // SAFETY: `layout` has non-zero size and is valid for the global allocator.
        // Zeroing ensures safe slice access never exposes uninitialized bytes.
        let ptr = NonNull::new(unsafe { alloc_zeroed(layout) })?;
        Some(SystemAllocation { ptr, layout })
    }

    #[inline]
    /// Release an allocation returned by [`Self::allocate`].
    ///
    /// # Safety
    /// `ptr` must be null or a live pointer returned by this allocator for
    /// exactly `size` bytes and the same effective alignment. It must not have
    /// been deallocated or reallocated already. The exact layout is required
    /// by Rust's global allocator contract.
    pub unsafe fn deallocate(&self, ptr: *mut u8, size: usize, align: usize) {
        if ptr.is_null() || size == 0 {
            return;
        }
        let align = if align == 0 { 8 } else { align };
        if let Ok(layout) = Layout::from_size_align(size, align) {
            unsafe { dealloc(ptr, layout) };
        }
    }

    #[inline]
    /// Resize an allocation, preserving its contents up to `min(old_size, new_size)`.
    ///
    /// # Safety
    /// For non-null `ptr`, it must be a live pointer returned by this allocator
    /// for exactly `old_size` bytes and the same effective alignment, and must
    /// not have been freed or reallocated already. If this returns null for a
    /// non-zero `new_size`, `ptr` remains allocated and valid.
    pub unsafe fn reallocate(
        &self,
        ptr: *mut u8,
        old_size: usize,
        new_size: usize,
        align: usize,
    ) -> *mut u8 {
        let align = if align == 0 { 8 } else { align };
        if ptr.is_null() {
            return self.allocate(new_size, align);
        }
        if old_size == 0 {
            return null_mut();
        }
        if new_size == 0 {
            // SAFETY: the caller contract for this method requires `ptr` to
            // be live with precisely this old layout.
            unsafe { self.deallocate(ptr, old_size, align) };
            return null_mut();
        }
        if let Ok(old_layout) = Layout::from_size_align(old_size, align) {
            // SAFETY: guaranteed by the method's caller contract.
            unsafe { realloc(ptr, old_layout, new_size) }
        } else {
            null_mut()
        }
    }
}

/// Unique RAII owner of a raw system allocation.
///
/// The zero-initialized byte slice has exactly the requested length and
/// alignment. The type is intentionally non-Clone so the allocation has one
/// owning location.
pub struct SystemAllocation {
    ptr: NonNull<u8>,
    layout: Layout,
}

// SAFETY: the allocation has unique ownership, and the process global
// allocator permits deallocation from a thread other than the allocating one.
unsafe impl Send for SystemAllocation {}
// SAFETY: shared access only exposes immutable bytes; mutation requires `&mut
// self`, while raw-pointer mutation requires the caller to use unsafe code.
unsafe impl Sync for SystemAllocation {}

impl SystemAllocation {
    pub fn as_ptr(&self) -> *const u8 {
        self.ptr.as_ptr()
    }

    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr.as_ptr()
    }

    pub fn len(&self) -> usize {
        self.layout.size()
    }

    pub fn is_empty(&self) -> bool {
        self.layout.size() == 0
    }

    /// Transfer the raw allocation to the caller.
    ///
    /// # Safety
    /// The caller must eventually deallocate the returned pointer using the
    /// returned exact layout, exactly once, after all derived pointers stop
    /// being used.
    pub unsafe fn into_raw(self) -> (*mut u8, Layout) {
        let this = std::mem::ManuallyDrop::new(self);
        (this.ptr.as_ptr(), this.layout)
    }
}

impl Deref for SystemAllocation {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        // SAFETY: allocate_owned zero-initializes the allocation, and this type uniquely owns it;
        // allocation is valid until `self` is dropped.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.layout.size()) }
    }
}

impl DerefMut for SystemAllocation {
    fn deref_mut(&mut self) -> &mut Self::Target {
        // SAFETY: `&mut self` provides unique access to the owned allocation.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.layout.size()) }
    }
}

impl Drop for SystemAllocation {
    fn drop(&mut self) {
        // SAFETY: `ptr` and `layout` are created together by `allocate_owned`
        // and this non-Clone owner deallocates them exactly once.
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) };
    }
}

impl Default for SystemAllocator {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::SystemAllocator;

    #[test]
    fn zero_sized_allocation_is_rejected_without_calling_global_alloc() {
        assert!(SystemAllocator::new().allocate(0, 8).is_null());
    }

    #[test]
    fn reallocation_preserves_bytes_and_zero_size_releases() {
        let allocator = SystemAllocator::new();
        let ptr = allocator.allocate(8, 8);
        assert!(!ptr.is_null());
        unsafe {
            ptr.write_bytes(0x5a, 8);
            let resized = allocator.reallocate(ptr, 8, 32, 8);
            assert!(!resized.is_null());
            assert!((0..8).all(|i| *resized.add(i) == 0x5a));
            assert!(allocator.reallocate(resized, 32, 0, 8).is_null());
        }
    }

    #[test]
    fn invalid_alignment_fails_without_touching_the_pointer() {
        let allocator = SystemAllocator::new();
        assert!(allocator.allocate(8, 3).is_null());
        assert!(!allocator.allocate(8, 0).is_null());
    }

    #[test]
    fn owned_allocation_is_aligned_and_writable() {
        let allocator = SystemAllocator::new();
        let mut allocation = allocator.allocate_owned(37, 64).expect("valid allocation");
        assert_eq!(allocation.len(), 37);
        assert!(!allocation.is_empty());
        assert_eq!(allocation.as_ptr() as usize % 64, 0);
        assert!(allocation.iter().all(|byte| *byte == 0));
        allocation[0] = 0xA5;
        allocation[36] = 0x5A;
        assert_eq!(allocation[0], 0xA5);
        assert_eq!(allocation[36], 0x5A);
        assert!(allocator.allocate_owned(0, 8).is_none());
    }
}
