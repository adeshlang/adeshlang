//! Checked access to the memory that `alloc` returns.
//!
//! `alloc(n)` reserves `n` bytes, and `p[i]` is the byte at `i`, on every
//! engine. A pointer is an address here, so each access looks up the block
//! that it belongs to: nothing outside of a live block is read or written.

use crate::{fail_invalid_index, lock_tracked_allocations};

/// Calls `access` with the address of byte `index` from `pointer` on. The block
/// cannot be freed meanwhile. `verb` is for the error.
fn with_byte(
    pointer: u64,
    index: i64,
    verb: &str,
    access: impl FnOnce(*mut u8) -> u64,
) -> Result<u64, String> {
    let blocks = lock_tracked_allocations();
    let address = pointer as usize;
    let block = blocks.range(..=address).next_back();
    let Some((start, block)) = block.filter(|(start, block)| address - **start < block.size) else {
        return Err(format!("Invalid pointer: {pointer}"));
    };
    let offset = i64::try_from(address - start)
        .ok()
        .and_then(|before| before.checked_add(index))
        .and_then(|offset| usize::try_from(offset).ok());
    match offset {
        Some(offset) if offset < block.size => Ok(access((start + offset) as *mut u8)),
        _ => Err(format!(
            "Pointer {verb} out of bounds: offset {index} >= size {}",
            block.size
        )),
    }
}

fn finish(result: Result<u64, String>) -> u64 {
    result.unwrap_or_else(|error| fail_invalid_index(&error))
}

/// The byte at `pointer[index]`, or [`crate::INDEX_ERROR_WORD`] with an exception set.
#[unsafe(no_mangle)]
pub extern "C" fn aot_pointer_load(pointer: u64, index: i64) -> u64 {
    // SAFETY: `with_byte` passes an address inside a live block, and the lock
    // that it holds keeps the block alive.
    finish(with_byte(pointer, index, "load", |byte| {
        u64::from(unsafe { byte.read() })
    }))
}

/// `pointer[index] = value`. Returns 0, or [`crate::INDEX_ERROR_WORD`] with an
/// exception set.
#[unsafe(no_mangle)]
pub extern "C" fn aot_pointer_store(pointer: u64, index: i64, value: i64) -> u64 {
    let Ok(value) = u8::try_from(value) else {
        return fail_invalid_index("value must be 0..255");
    };
    // SAFETY: as in `aot_pointer_load`.
    finish(with_byte(pointer, index, "store", |byte| {
        unsafe { byte.write(value) };
        0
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
    use crate::{INDEX_ERROR_WORD, adesh_rt_alloc_tracked, adesh_rt_free_tracked};

    #[test]
    fn a_returned_block_outlives_its_scope() {
        crate::adesh_rt_scope_enter(7_001);
        let returned = adesh_rt_alloc_tracked(2, 0);
        let local = adesh_rt_alloc_tracked(2, 0);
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
        let block = adesh_rt_alloc_tracked(4, 0);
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
}
