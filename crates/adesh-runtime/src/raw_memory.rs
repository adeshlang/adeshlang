//! Checked access to the memory that `alloc` returns.
//!
//! `alloc(n)` and `alloc<u8>(n)` reserve `n` bytes, and `p[i]` is the byte at
//! `i`. `alloc<T>(n)` reserves `n` elements of `T`, and `p[i]` is element `i`.
//! A pointer is an address here, so each access looks up the block that it
//! belongs to: nothing outside of a live block is read or written.

use crate::{fail_invalid_index, lock_tracked_allocations};

/// The live block that holds `pointer`, as `(start, size, elem_size)`.
fn block_of(pointer: u64) -> Option<(usize, usize, usize)> {
    let blocks = lock_tracked_allocations();
    let address = pointer as usize;
    let (start, block) = blocks.range(..=address).next_back()?;
    // Closures, enums and other scope blocks share this table. They are not
    // memory from `alloc`, so a word inside one is not a raw pointer.
    if block.kind != crate::TrackedKind::Raw || address - *start >= block.size {
        return None;
    }
    Some((*start, block.size, block.elem_size.max(1)))
}

/// Whether `word` is an address inside a live block from `alloc`.
pub fn is_tracked_pointer(word: u64) -> bool {
    block_of(word).is_some()
}

/// Calls `access` with the address of element `index` from `pointer` on, and
/// the width of that element. The block cannot be freed meanwhile.
fn with_element(
    pointer: u64,
    index: i64,
    verb: &str,
    access: impl FnOnce(*mut u8, usize) -> Result<u64, String>,
) -> Result<u64, String> {
    let blocks = lock_tracked_allocations();
    let address = pointer as usize;
    let block = blocks.range(..=address).next_back();
    let Some((start, block)) = block.filter(|(start, block)| {
        block.kind == crate::TrackedKind::Raw && address - **start < block.size
    }) else {
        return Err(format!("Invalid pointer: {pointer}"));
    };
    let elem = block.elem_size.max(1);
    let offset = i64::try_from(address - start).ok().and_then(|before| {
        index
            .checked_mul(elem as i64)
            .and_then(|scaled| before.checked_add(scaled))
    });
    let Some(offset) = offset.and_then(|offset| usize::try_from(offset).ok()) else {
        return Err(format!(
            "Pointer {verb} out of bounds: offset {index} >= size {}",
            block.size
        ));
    };
    if offset.checked_add(elem).is_none_or(|end| end > block.size) {
        return Err(format!(
            "Pointer {verb} out of bounds: offset {index} >= size {}",
            block.size
        ));
    }
    access((start + offset) as *mut u8, elem)
}

fn finish(result: Result<u64, String>) -> u64 {
    result.unwrap_or_else(|error| fail_invalid_index(&error))
}

fn load_element(at: *mut u8, elem: usize) -> u64 {
    // SAFETY: the caller holds the block lock and `at` is inside the block.
    unsafe {
        match elem {
            1 => u64::from(at.read()),
            2 => i16::from_le_bytes([at.read(), at.add(1).read()]) as u64,
            4 => i32::from_le_bytes([
                at.read(),
                at.add(1).read(),
                at.add(2).read(),
                at.add(3).read(),
            ]) as u64,
            8 => i64::from_le_bytes([
                at.read(),
                at.add(1).read(),
                at.add(2).read(),
                at.add(3).read(),
                at.add(4).read(),
                at.add(5).read(),
                at.add(6).read(),
                at.add(7).read(),
            ]) as u64,
            _ => u64::from(at.read()),
        }
    }
}

fn store_element(at: *mut u8, elem: usize, value: i64) -> Result<(), String> {
    if elem == 1 {
        let Ok(byte) = u8::try_from(value) else {
            return Err("value must be 0..255".to_string());
        };
        // SAFETY: the caller holds the block lock and `at` is inside the block.
        unsafe { at.write(byte) };
        return Ok(());
    }
    let bytes = value.to_le_bytes();
    // SAFETY: as above; `elem` is 2, 4 or 8 and those bytes are inside the block.
    unsafe {
        for (i, byte) in bytes.iter().take(elem).enumerate() {
            at.add(i).write(*byte);
        }
    }
    Ok(())
}

/// The element at `pointer[index]`, or [`crate::INDEX_ERROR_WORD`] with an exception set.
#[unsafe(no_mangle)]
pub extern "C" fn aot_pointer_load(pointer: u64, index: i64) -> u64 {
    finish(with_element(pointer, index, "load", |at, elem| {
        Ok(load_element(at, elem))
    }))
}

/// `pointer[index] = value`. Returns 0, or [`crate::INDEX_ERROR_WORD`] with an
/// exception set.
#[unsafe(no_mangle)]
pub extern "C" fn aot_pointer_store(pointer: u64, index: i64, value: i64) -> u64 {
    finish(with_element(pointer, index, "store", |at, elem| {
        store_element(at, elem, value)?;
        Ok(0)
    }))
}

/// Takes the block at `pointer` out of the scope that would free it: the
/// function returns the pointer. From then on only `free` ends the block.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_keep_tracked(pointer: i64) -> i64 {
    if let Some(block) = lock_tracked_allocations().get_mut(&(pointer as usize)) {
        // The token of a block that was made outside of any scope.
        block.scope_token = 0;
    }
    pointer
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        INDEX_ERROR_WORD, adesh_rt_alloc_elements, adesh_rt_alloc_raw, adesh_rt_free_tracked,
    };

    #[test]
    fn a_returned_block_outlives_its_scope() {
        crate::adesh_rt_scope_enter(7_001);
        let returned = adesh_rt_alloc_raw(2, 0);
        let local = adesh_rt_alloc_raw(2, 0);
        adesh_rt_keep_tracked(returned);
        crate::adesh_rt_scope_exit(7_001);
        assert_eq!(aot_pointer_store(returned as u64, 1, 5), 0);
        assert_eq!(aot_pointer_load(returned as u64, 1), 5);
        assert_eq!(aot_pointer_load(local as u64, 0), INDEX_ERROR_WORD);
        adesh_rt_free_tracked(returned, 0);
        crate::with_current_exception(|exception| *exception = None);
    }

    #[test]
    fn only_bytes_of_a_live_block_are_accessed() {
        let block = adesh_rt_alloc_raw(4, 0);
        let pointer = block as u64;
        for index in 0..4 {
            assert_eq!(aot_pointer_store(pointer, index, 10 + index), 0);
        }
        assert_eq!(aot_pointer_load(pointer, 3), 13);
        // From the middle of the block.
        assert_eq!(aot_pointer_load(pointer + 2, -1), 11);
        for index in [4, -1, i64::MAX, i64::MIN] {
            assert_eq!(aot_pointer_store(pointer, index, 1), INDEX_ERROR_WORD);
            assert_eq!(aot_pointer_load(pointer, index), INDEX_ERROR_WORD);
        }
        for value in [-1, 256] {
            assert_eq!(aot_pointer_store(pointer, 0, value), INDEX_ERROR_WORD);
        }
        adesh_rt_free_tracked(block, 0);
        assert_eq!(aot_pointer_load(pointer, 0), INDEX_ERROR_WORD);
        assert_eq!(aot_pointer_load(0, 0), INDEX_ERROR_WORD);
        crate::with_current_exception(|exception| *exception = None);
    }

    #[test]
    fn a_wide_element_is_one_index() {
        let block = adesh_rt_alloc_elements(2, 4);
        let pointer = block as u64;
        assert_eq!(aot_pointer_store(pointer, 0, 1000), 0);
        assert_eq!(aot_pointer_store(pointer, 1, -2), 0);
        assert_eq!(aot_pointer_load(pointer, 0), 1000);
        assert_eq!(aot_pointer_load(pointer, 1) as i64, -2);
        assert_eq!(aot_pointer_load(pointer, 2), INDEX_ERROR_WORD);
        adesh_rt_free_tracked(block, 0);
        crate::with_current_exception(|exception| *exception = None);
    }

    #[test]
    fn a_closure_is_not_raw_memory() {
        let closure = crate::adesh_rt_alloc_closure(16) as u64;
        assert_ne!(closure, 0);
        assert!(!is_tracked_pointer(closure));
        assert_eq!(aot_pointer_load(closure, 0), INDEX_ERROR_WORD);
        crate::adesh_rt_free_tracked(closure as i64, 0);
        crate::with_current_exception(|exception| *exception = None);
    }
}
