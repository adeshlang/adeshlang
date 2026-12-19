//! Fixed-Size Pool / Slab Allocator.

use std::alloc::Layout;
use std::ptr::null_mut;

/// Fixed-size Pool / Slab Allocator with $O(1)$ allocate and $O(1)$ free via free-list.
pub struct PoolAllocator {
    chunk_size: usize,
    capacity: usize,
    buffer: *mut u8,
    free_list: Vec<*mut u8>,
    free_slots: Vec<bool>,
}

impl PoolAllocator {
    pub fn new(chunk_size: usize, capacity: usize) -> Self {
        Self::try_new(chunk_size, capacity).unwrap_or_else(|| Self {
            chunk_size: 16,
            capacity: 0,
            buffer: null_mut(),
            free_list: Vec::new(),
            free_slots: Vec::new(),
        })
    }

    /// Construct a pool without aborting on invalid size or metadata allocation failure.
    pub fn try_new(chunk_size: usize, capacity: usize) -> Option<Self> {
        let requested_chunk_size = chunk_size.max(std::mem::size_of::<usize>());
        let chunk_size = requested_chunk_size.checked_add(15)? & !15;
        let total_bytes = chunk_size.checked_mul(capacity)?;
        let layout = Layout::from_size_align(total_bytes, 16).ok()?;
        // Reserve metadata first, so failure cannot leak a raw allocation.
        let mut free_list = Vec::new();
        free_list.try_reserve_exact(capacity).ok()?;
        let mut free_slots = Vec::new();
        free_slots.try_reserve_exact(capacity).ok()?;
        free_slots.resize(capacity, true);
        let buffer = if capacity == 0 {
            null_mut()
        } else {
            let ptr = unsafe { std::alloc::alloc(layout) };
            if ptr.is_null() {
                return None;
            }
            ptr
        };

        if !buffer.is_null() {
            for i in 0..capacity {
                // SAFETY: i < capacity, so the offset stays inside the buffer.
                unsafe {
                    free_list.push(buffer.add(i * chunk_size));
                }
            }
        }

        Some(Self {
            chunk_size,
            capacity,
            buffer,
            free_list,
            free_slots,
        })
    }

    pub fn alloc(&mut self) -> *mut u8 {
        let Some(ptr) = self.free_list.pop() else {
            return null_mut();
        };
        let offset = (ptr as usize).wrapping_sub(self.buffer as usize);
        let slot = offset / self.chunk_size;
        if let Some(is_free) = self.free_slots.get_mut(slot) {
            *is_free = false;
        }
        ptr
    }

    pub fn free(&mut self, ptr: *mut u8) {
        if ptr.is_null() {
            return;
        }
        // Audit fix: only accept pointers that live inside this pool's
        // buffer and are chunk-aligned; foreign or stale pointers used to be
        // pushed blindly, silently corrupting the free list.
        let base = self.buffer as usize;
        let end = base.saturating_add(self.chunk_size.saturating_mul(self.capacity));
        let offset = (ptr as usize).wrapping_sub(base);
        let in_range = (ptr as usize) >= base && (ptr as usize) < end;
        let chunk_aligned = offset.is_multiple_of(self.chunk_size);
        if in_range && chunk_aligned {
            let slot = offset / self.chunk_size;
            if let Some(is_free) = self.free_slots.get_mut(slot)
                && !*is_free
                && self.free_list.len() < self.capacity
            {
                *is_free = true;
                self.free_list.push(ptr);
            }
        }
    }

    pub fn available(&self) -> usize {
        self.free_list.len()
    }

    /// Snapshot for fragmentation analysis.
    /// Fixed-size pools have zero *external* fragmentation among free slots
    /// (all free blocks are identical size). Internal waste is stride padding.
    pub fn fragmentation_snapshot(&self) -> PoolFragmentation {
        let free_slots = self.free_list.len();
        let live_slots = self.capacity.saturating_sub(free_slots);
        let reserved = self.chunk_size.saturating_mul(self.capacity);
        let live_bytes = self.chunk_size.saturating_mul(live_slots);
        let free_bytes = self.chunk_size.saturating_mul(free_slots);
        // Every free slot is interchangeable for this size class, so external
        // fragmentation for pool requests is zero by construction. Do not apply
        // the general-heap formula 1-(largest/total_free) here — that would
        // treat N equal free slots as "fragmented" simply because they are not
        // one coalesced region.
        PoolFragmentation {
            chunk_size: self.chunk_size,
            capacity_slots: self.capacity,
            free_slots,
            live_slots,
            reserved_bytes: reserved,
            live_bytes,
            free_bytes,
            largest_free_block: if free_slots == 0 { 0 } else { self.chunk_size },
            external_fragmentation_bp: 0,
            notes: "fixed-size pool: external_fragmentation_bp is always 0 (size-class free slots are interchangeable); internal waste is stride padding only",
        }
    }
}

/// Fragmentation metrics for [`PoolAllocator`].
#[derive(Debug, Clone, Copy)]
pub struct PoolFragmentation {
    pub chunk_size: usize,
    pub capacity_slots: usize,
    pub free_slots: usize,
    pub live_slots: usize,
    pub reserved_bytes: usize,
    pub live_bytes: usize,
    pub free_bytes: usize,
    pub largest_free_block: usize,
    /// Basis points of `1 - largest_free/total_free` (0 when free_bytes==0).
    pub external_fragmentation_bp: usize,
    pub notes: &'static str,
}

impl Drop for PoolAllocator {
    fn drop(&mut self) {
        if !self.buffer.is_null() {
            let total_bytes = self.chunk_size.saturating_mul(self.capacity);
            if let Ok(layout) = Layout::from_size_align(total_bytes, 16) {
                // SAFETY: buffer was allocated with exactly this layout.
                unsafe { std::alloc::dealloc(self.buffer, layout) };
            }
            self.buffer = null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PoolAllocator;

    #[test]
    fn pool_rejects_duplicate_and_foreign_frees() {
        let mut pool = PoolAllocator::new(16, 2);
        let a = pool.alloc();
        let b = pool.alloc();
        assert!(!a.is_null() && !b.is_null() && a != b);
        assert_eq!(pool.available(), 0);

        pool.free(a);
        pool.free(a);
        pool.free(std::ptr::dangling_mut::<u8>());
        assert_eq!(pool.available(), 1);
        assert_eq!(pool.alloc(), a);
        assert_eq!(pool.alloc(), std::ptr::null_mut());
    }

    #[test]
    fn pool_zero_capacity_is_empty() {
        let mut pool = PoolAllocator::new(0, 0);
        assert!(pool.alloc().is_null());
        assert_eq!(pool.available(), 0);
    }

    #[test]
    fn pool_rounds_stride_for_aligned_chunks() {
        let mut pool = PoolAllocator::new(24, 2);
        let a = pool.alloc();
        let b = pool.alloc();
        assert_eq!(a as usize % 16, 0);
        assert_eq!(b as usize % 16, 0);
    }

    #[test]
    fn pool_reports_layout_overflow_without_allocating() {
        assert!(PoolAllocator::try_new(usize::MAX, 1).is_none());
        assert!(PoolAllocator::try_new(16, usize::MAX).is_none());
        assert!(PoolAllocator::try_new(16, 0).is_some());
        assert!(PoolAllocator::new(usize::MAX, 1).alloc().is_null());
    }
}
