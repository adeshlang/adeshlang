use crate::utils::collections::FastMap;
use once_cell::sync::Lazy;
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

pub const ENDIANNESS_LITTLE: u8 = 0;
pub const ENDIANNESS_BIG: u8 = 1;

static TARGET_ENDIANNESS: AtomicU8 = AtomicU8::new(ENDIANNESS_LITTLE);

/// Set the target byte order for memory operations.
pub fn set_target_endianness(big_endian: bool) {
    TARGET_ENDIANNESS.store(
        if big_endian {
            ENDIANNESS_BIG
        } else {
            ENDIANNESS_LITTLE
        },
        Ordering::SeqCst,
    );
}

/// Check if the target byte order is big-endian.
pub fn is_target_big_endian() -> bool {
    TARGET_ENDIANNESS.load(Ordering::Relaxed) == ENDIANNESS_BIG
}

/// Pack a 64-bit integer into typed memory bytes using the target endianness.
pub fn pack_typed_val(val: i64, elem_size: usize) -> Vec<u8> {
    let is_be = is_target_big_endian();
    match elem_size {
        1 => vec![val as u8],
        2 => {
            let v = val as i16;
            if is_be {
                v.to_be_bytes().to_vec()
            } else {
                v.to_le_bytes().to_vec()
            }
        }
        4 => {
            let v = val as i32;
            if is_be {
                v.to_be_bytes().to_vec()
            } else {
                v.to_le_bytes().to_vec()
            }
        }
        8 => {
            let v = val;
            if is_be {
                v.to_be_bytes().to_vec()
            } else {
                v.to_le_bytes().to_vec()
            }
        }
        16 => {
            let v = val as i128;
            if is_be {
                v.to_be_bytes().to_vec()
            } else {
                v.to_le_bytes().to_vec()
            }
        }
        _ => vec![val as u8],
    }
}

/// Unpack typed memory bytes into a 64-bit integer using the target endianness.
pub fn unpack_typed_bytes(bytes: &[u8]) -> i64 {
    let is_be = is_target_big_endian();
    match bytes.len() {
        0 => 0,
        1 => bytes[0] as i64,
        2 => {
            let arr = [bytes[0], bytes[1]];
            if is_be {
                i16::from_be_bytes(arr) as i64
            } else {
                i16::from_le_bytes(arr) as i64
            }
        }
        4 => {
            let arr = [bytes[0], bytes[1], bytes[2], bytes[3]];
            if is_be {
                i32::from_be_bytes(arr) as i64
            } else {
                i32::from_le_bytes(arr) as i64
            }
        }
        8 => {
            let arr = [
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ];
            if is_be {
                i64::from_be_bytes(arr)
            } else {
                i64::from_le_bytes(arr)
            }
        }
        _ => {
            if bytes.len() < 8 {
                let mut buf = [0u8; 8];
                let copy_len = bytes.len();
                if is_be {
                    buf[8 - copy_len..].copy_from_slice(&bytes[..copy_len]);
                    i64::from_be_bytes(buf)
                } else {
                    buf[..copy_len].copy_from_slice(&bytes[..copy_len]);
                    i64::from_le_bytes(buf)
                }
            } else {
                let arr: [u8; 8] = bytes[..8].try_into().unwrap();
                if is_be {
                    i64::from_be_bytes(arr)
                } else {
                    i64::from_le_bytes(arr)
                }
            }
        }
    }
}

/// Record labels only while the corresponding allocation is live.
pub fn tag_ptr(ptr: u64, label: &str) {
    if let Ok(mut table) = GLOBAL_ALLOCATIONS.lock()
        && let Some(entry) = table.live.get_mut(&decode_handle(ptr))
    {
        entry.label = Some(label.to_string());
    }
}

/// Pointer state tracking for memory safety
#[derive(Debug, Clone)]
pub enum PtrState {
    /// Pointer is valid: size in bytes, element size in bytes, and owner thread ID
    Alive {
        size: usize,
        elem_size: usize,
        owner_thread: u64,
    },
    /// Pointer has been freed (use-after-free detection)
    Freed,
}

/// Allocation entry with state tracking and optional debug info
#[derive(Debug, Clone)]
struct AllocEntry {
    state: PtrState,
    data: Vec<u8>,
    label: Option<String>,
}

// IDs are consecutive, published under the same lock as the live entry,
// and never reused. Missing issued IDs therefore identify freed pointers.
#[derive(Default)]
struct AllocationTable {
    last: u64,
    live: FastMap<u64, AllocEntry>,
    labels: std::collections::VecDeque<(u64, String)>,
}

impl AllocationTable {
    fn issued(&self, id: u64) -> bool {
        id != 0 && id <= self.last
    }
}

static GLOBAL_ALLOCATIONS: Lazy<Mutex<AllocationTable>> =
    Lazy::new(|| Mutex::new(AllocationTable::default()));

// Per-process secret to obfuscate pointer handles so they cannot be guessed.
// Handle exposed to users = raw_id ^ POINTER_SECRET.
// wasm32-unknown-unknown has no clock (`SystemTime::now` panics there), so
// browser builds use a fixed compile-time seed.
static POINTER_SECRET: Lazy<u64> = Lazy::new(|| {
    #[cfg(not(target_arch = "wasm32"))]
    {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let seed = nanos ^ 0xA5A5_A5A5_A5A5_A5A5u64;
        if seed == 0 {
            0x1F42_7D38_4A93_BC27u64
        } else {
            seed
        }
    }
    #[cfg(target_arch = "wasm32")]
    {
        0x1F42_7D38_4A93_BC27u64
    }
});

#[inline]
fn decode_handle(handle: u64) -> u64 {
    handle ^ *POINTER_SECRET
}

#[inline]
fn encode_handle(raw_id: u64) -> u64 {
    raw_id ^ *POINTER_SECRET
}

/// Region context for arena-style scoped allocations
#[derive(Debug, Clone)]
struct RegionCtx {
    name: String,
    allocations_raw: Vec<u64>,
}

/// Per-thread region stacks
static REGION_STACKS: Lazy<Mutex<HashMap<u64, Vec<RegionCtx>>>> =
    Lazy::new(|| Mutex::new(HashMap::new()));

/// Poison pattern for freed memory in debug builds
#[cfg(debug_assertions)]
const POISON_PATTERN: u8 = 0xDE;

/// Type size table for typed pointer arithmetic
#[inline]
pub fn elem_size_of(type_name: &str) -> usize {
    match type_name {
        "u8" | "i8" => 1,
        "u16" | "i16" => 2,
        "u32" | "i32" | "f32" => 4,
        "u64" | "i64" | "f64" => 8,
        "u128" | "i128" => 16,
        _ => 1, // default to byte
    }
}

/// Get current thread ID for tracking
fn current_thread_id() -> u64 {
    let thread_id = thread::current().id();
    // Hash the thread ID to a u64
    // Use a simple approach: convert the debug string representation to a hash
    format!("{:?}", thread_id).len() as u64
        | (format!("{:?}", thread_id)
            .as_bytes()
            .iter()
            .fold(0u64, |acc, &b| acc.wrapping_mul(31).wrapping_add(b as u64)))
}

/// Allocate memory with element type tracking
/// elem_size = 1 for byte arrays (*u8)
#[inline]
pub fn alloc_typed(size: usize, elem_size: usize) -> Result<u64, String> {
    // Check if heap allocation is forbidden (embedded mode)
    if !crate::memory::memory_policy().allow_heap {
        return Err("Pointer allocation forbidden in embedded mode".to_string());
    }

    if size == 0 {
        return Err("Cannot allocate 0 bytes".to_string());
    }
    if elem_size == 0 {
        return Err("Element size must be > 0".to_string());
    }

    // Reject capacity overflow and allocation failure before assigning a
    // handle. vec![0; size] can abort the process for invalid guest sizes.
    let mut data = Vec::new();
    data.try_reserve_exact(size)
        .map_err(|_| "allocation size exceeds available memory".to_string())?;
    data.resize(size, 0);
    let owner_thread = current_thread_id();

    let entry = AllocEntry {
        state: PtrState::Alive {
            size,
            elem_size,
            owner_thread,
        },
        data,
        label: None,
    };
    let raw_id = {
        let mut table = GLOBAL_ALLOCATIONS.lock().unwrap();
        let id = table
            .last
            .checked_add(1)
            .ok_or("Pointer handle space exhausted")?;
        table.live.insert(id, entry);
        table.last = id;
        id
    };
    let handle = encode_handle(raw_id);

    // If inside a region, record this allocation for auto-free on region_end
    {
        let tid = current_thread_id();
        let mut stacks = REGION_STACKS.lock().unwrap();
        if let Some(stack) = stacks.get_mut(&tid) {
            if let Some(top) = stack.last_mut() {
                top.allocations_raw.push(raw_id);
            }
        }
    }
    Ok(handle)
}

/// Allocate memory (default to byte-level for backward compatibility)
#[inline]
pub fn alloc(size: usize) -> Result<u64, String> {
    alloc_typed(size, 1)
}

/// Free a pointer and mark as Freed (poison memory in debug mode)
#[inline]
pub fn free(ptr: u64) -> Result<(), String> {
    let raw_id = decode_handle(ptr);
    let mut guard = GLOBAL_ALLOCATIONS.lock().unwrap();

    let Some(mut entry) = guard.live.remove(&raw_id) else {
        if guard.issued(raw_id) {
            let label = guard
                .labels
                .iter()
                .find(|(id, _)| *id == raw_id)
                .map(|(_, name)| format!("'{name}'"))
                .unwrap_or_else(|| "<unknown>".to_string());
            return Err(format!("Double-free detected on variable {label}"));
        }
        return Err("Attempt to free invalid pointer <unknown>".to_string());
    };
    if let Some(label) = entry.label {
        if guard.labels.len() == 256 {
            guard.labels.pop_front();
        }
        guard.labels.push_back((raw_id, label));
    }
    drop(guard);
    entry.data.fill(0);
    #[cfg(debug_assertions)]
    entry.data.fill(POISON_PATTERN);
    Ok(())
}

/// Load byte from pointer with state validation
#[inline]
pub fn load_u8(ptr: u64, offset: usize) -> Result<u8, String> {
    let raw_id = decode_handle(ptr);
    let guard = GLOBAL_ALLOCATIONS.lock().unwrap();
    let current_thread = current_thread_id();

    if let Some(entry) = guard.live.get(&raw_id) {
        match &entry.state {
            PtrState::Freed => Err(format!("Use-after-free: pointer {} was already freed", ptr)),
            PtrState::Alive {
                size, owner_thread, ..
            } => {
                // Check for cross-thread read (warning, but allowed)
                if *owner_thread != current_thread {
                    eprintln!(
                        "Warning: read from pointer {} owned by thread {} from thread {}",
                        ptr, owner_thread, current_thread
                    );
                }

                if offset < *size {
                    // All byte patterns are legal in a live allocation.
                    // The state check above rejects every read after free.
                    Ok(entry.data[offset])
                } else {
                    Err(format!(
                        "Pointer load out of bounds: offset {} >= size {}",
                        offset, size
                    ))
                }
            }
        }
    } else if guard.issued(raw_id) {
        Err(format!("Use-after-free: pointer {ptr} was already freed"))
    } else {
        Err(format!("Invalid pointer: {}", ptr))
    }
}

/// Store byte to pointer with state validation and cross-thread write detection
#[inline]
pub fn store_u8(ptr: u64, offset: usize, value: u8) -> Result<(), String> {
    let raw_id = decode_handle(ptr);
    let mut guard = GLOBAL_ALLOCATIONS.lock().unwrap();
    let current_thread = current_thread_id();

    if let Some(entry) = guard.live.get_mut(&raw_id) {
        match &entry.state {
            PtrState::Freed => Err(format!("Use-after-free: pointer {} was already freed", ptr)),
            PtrState::Alive {
                size, owner_thread, ..
            } => {
                // Detect unsynchronized cross-thread write
                if *owner_thread != current_thread {
                    return Err(format!(
                        "Unsynchronized cross-thread write detected: \
                         pointer {} owned by thread {} written from thread {}. \
                         Use synchronization primitives (mutex, atomics) for shared access.",
                        ptr, owner_thread, current_thread
                    ));
                }

                if offset < *size {
                    entry.data[offset] = value;
                    Ok(())
                } else {
                    Err(format!(
                        "Pointer store out of bounds: offset {} >= size {}",
                        offset, size
                    ))
                }
            }
        }
    } else if guard.issued(raw_id) {
        Err(format!("Use-after-free: pointer {ptr} was already freed"))
    } else {
        Err("Invalid pointer".to_string())
    }
}

/// Load typed element from pointer (element-based indexing)
/// Computes: address = base_ptr + (index * elem_size)
#[inline]
pub fn load_typed(ptr: u64, index: usize) -> Result<Vec<u8>, String> {
    let raw_id = decode_handle(ptr);
    let guard = GLOBAL_ALLOCATIONS.lock().unwrap();
    let current_thread = current_thread_id();

    if let Some(entry) = guard.live.get(&raw_id) {
        match &entry.state {
            PtrState::Freed => Err(format!("Use-after-free: pointer {} was already freed", ptr)),
            PtrState::Alive {
                size,
                elem_size,
                owner_thread,
            } => {
                // Check for cross-thread read (warning)
                if *owner_thread != current_thread {
                    eprintln!(
                        "Warning: typed read from pointer {} owned by thread {} from thread {}",
                        ptr, owner_thread, current_thread
                    );
                }

                let byte_offset = index
                    .checked_mul(*elem_size)
                    .ok_or_else(|| format!("Index overflow: {} * {}", index, elem_size))?;

                let end_offset = byte_offset
                    .checked_add(*elem_size)
                    .ok_or_else(|| format!("Offset overflow: {} + {}", byte_offset, elem_size))?;

                if end_offset > *size {
                    return Err(format!(
                        "Typed pointer load out of bounds: index {} (offset {}..{}) exceeds size {}",
                        index, byte_offset, end_offset, size
                    ));
                }

                Ok(entry.data[byte_offset..end_offset].to_vec())
            }
        }
    } else if guard.issued(raw_id) {
        Err(format!("Use-after-free: pointer {ptr} was already freed"))
    } else {
        Err(format!("Invalid pointer: {}", ptr))
    }
}

/// Store typed element to pointer (element-based indexing) with cross-thread detection
#[inline]
pub fn store_typed(ptr: u64, index: usize, value: &[u8]) -> Result<(), String> {
    let raw_id = decode_handle(ptr);
    let mut guard = GLOBAL_ALLOCATIONS.lock().unwrap();
    let current_thread = current_thread_id();

    if let Some(entry) = guard.live.get_mut(&raw_id) {
        match &entry.state {
            PtrState::Freed => Err(format!("Use-after-free: pointer {} was already freed", ptr)),
            PtrState::Alive {
                size,
                elem_size,
                owner_thread,
            } => {
                // Detect unsynchronized cross-thread write
                if *owner_thread != current_thread {
                    return Err(format!(
                        "Unsynchronized cross-thread write detected: \
                         pointer {} owned by thread {} written from thread {}. \
                         Use synchronization primitives (mutex, atomics) for shared access.",
                        ptr, owner_thread, current_thread
                    ));
                }

                if value.len() != *elem_size {
                    return Err(format!(
                        "Value size mismatch: expected {} bytes, got {}",
                        elem_size,
                        value.len()
                    ));
                }

                let byte_offset = index
                    .checked_mul(*elem_size)
                    .ok_or_else(|| format!("Index overflow: {} * {}", index, elem_size))?;

                let end_offset = byte_offset
                    .checked_add(*elem_size)
                    .ok_or_else(|| format!("Offset overflow: {} + {}", byte_offset, elem_size))?;

                if end_offset > *size {
                    return Err(format!(
                        "Typed pointer store out of bounds: index {} (offset {}..{}) exceeds size {}",
                        index, byte_offset, end_offset, size
                    ));
                }

                entry.data[byte_offset..end_offset].copy_from_slice(value);
                Ok(())
            }
        }
    } else if guard.issued(raw_id) {
        Err(format!("Use-after-free: pointer {ptr} was already freed"))
    } else {
        Err("Invalid pointer".to_string())
    }
}

/// Get allocation size in bytes (also checks ownership)
#[inline]
pub fn size_of(ptr: u64) -> Option<usize> {
    let raw_id = decode_handle(ptr);
    let guard = GLOBAL_ALLOCATIONS.lock().unwrap();
    guard
        .live
        .get(&raw_id)
        .and_then(|entry| match &entry.state {
            PtrState::Alive { size, .. } => Some(*size),
            PtrState::Freed => None,
        })
}

/// Get allocation size with thread check
#[inline]
pub fn size_of_checked(ptr: u64) -> Result<usize, String> {
    let raw_id = decode_handle(ptr);
    let guard = GLOBAL_ALLOCATIONS.lock().unwrap();
    let current_thread = current_thread_id();

    guard
        .live
        .get(&raw_id)
        .ok_or_else(|| {
            if guard.issued(raw_id) {
                format!("Cannot get size of freed pointer: {ptr}")
            } else {
                format!("Invalid pointer: {ptr}")
            }
        })
        .and_then(|entry| match &entry.state {
            PtrState::Alive {
                size, owner_thread, ..
            } => {
                if *owner_thread != current_thread {
                    eprintln!(
                        "Warning: size check on pointer {} owned by thread {} from thread {}",
                        ptr, owner_thread, current_thread
                    );
                }
                Ok(*size)
            }
            PtrState::Freed => Err(format!("Cannot get size of freed pointer: {}", ptr)),
        })
}

/// Whether `word` is a pointer that `alloc` returned, freed or not.
pub fn is_allocation(word: u64) -> bool {
    let allocations = GLOBAL_ALLOCATIONS.lock();
    let allocations = allocations.unwrap_or_else(std::sync::PoisonError::into_inner);
    allocations.issued(decode_handle(word))
}

/// Get element size in bytes recorded for the pointer
#[inline]
pub fn elem_size_of_ptr(ptr: u64) -> Result<usize, String> {
    let raw_id = decode_handle(ptr);
    let guard = GLOBAL_ALLOCATIONS.lock().unwrap();
    let current_thread = current_thread_id();
    guard
        .live
        .get(&raw_id)
        .ok_or_else(|| {
            if guard.issued(raw_id) {
                format!("Cannot get elem_size of freed pointer: {ptr}")
            } else {
                format!("Invalid pointer: {ptr}")
            }
        })
        .and_then(|entry| match &entry.state {
            PtrState::Alive {
                elem_size,
                owner_thread,
                ..
            } => {
                if *owner_thread != current_thread {
                    eprintln!(
                        "Warning: elem_size query on pointer {} owned by thread {} from thread {}",
                        ptr, owner_thread, current_thread
                    );
                }
                Ok(*elem_size)
            }
            PtrState::Freed => Err(format!("Cannot get elem_size of freed pointer: {}", ptr)),
        })
}

/// Get pointer state (for debugging/testing)
#[inline]
pub fn get_state(ptr: u64) -> Option<PtrState> {
    let raw_id = decode_handle(ptr);
    let table = GLOBAL_ALLOCATIONS.lock().unwrap();
    table
        .live
        .get(&raw_id)
        .map(|entry| entry.state.clone())
        .or_else(|| table.issued(raw_id).then_some(PtrState::Freed))
}

/// Returns true if `ptr` is a valid, live (not-freed) heap allocation handle.
/// Used by the interpreter to decide whether to tag a numeric value as a pointer label.
#[inline]
pub fn is_live_ptr(ptr: u64) -> bool {
    let raw_id = decode_handle(ptr);
    GLOBAL_ALLOCATIONS
        .lock()
        .ok()
        .and_then(|g| {
            g.live
                .get(&raw_id)
                .map(|e| matches!(e.state, PtrState::Alive { .. }))
        })
        .unwrap_or(false)
}
/// Begin a region (arena). Nested regions are supported per thread.
#[inline]
pub fn begin_region(name: &str) {
    let tid = current_thread_id();
    let mut stacks = REGION_STACKS.lock().unwrap();
    let stack = stacks.entry(tid).or_insert_with(Vec::new);
    stack.push(RegionCtx {
        name: name.to_string(),
        allocations_raw: Vec::new(),
    });
}

/// End a region and free all allocations recorded within.
#[inline]
pub fn end_region(name: &str) -> Result<(), String> {
    let tid = current_thread_id();
    let mut stacks = REGION_STACKS.lock().unwrap();
    let stack = stacks
        .get_mut(&tid)
        .ok_or_else(|| "No active region stack".to_string())?;
    let ctx = stack.pop().ok_or_else(|| "No active region".to_string())?;
    if ctx.name != name {
        // Put it back to avoid corruption
        stack.push(ctx.clone());
        return Err(format!(
            "Mismatched region end: expected '{}', got '{}'",
            ctx.name, name
        ));
    }
    drop(stacks); // release lock before freeing

    // Free all allocations; ignore errors for already-freed
    for raw_id in ctx.allocations_raw {
        let handle = encode_handle(raw_id);
        let _ = free(handle);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_handles_survive_label_eviction_without_per_free_records() {
        let first = alloc(8).unwrap();
        tag_ptr(first, "old");
        free(first).unwrap();
        for _ in 0..4096 {
            let p = alloc(8).unwrap();
            tag_ptr(p, "item");
            free(p).unwrap();
        }
        let table = GLOBAL_ALLOCATIONS.lock().unwrap();
        assert!(table.labels.len() <= 256);
        assert!(
            !table
                .labels
                .iter()
                .any(|(id, _)| *id == decode_handle(first))
        );
        assert!(!table.live.contains_key(&decode_handle(first)));
        drop(table);
        assert!(is_allocation(first));
        assert!(!is_live_ptr(first));
        assert!(matches!(get_state(first), Some(PtrState::Freed)));
        assert!(load_u8(first, 0).unwrap_err().contains("Use-after-free"));
        assert!(free(first).unwrap_err().contains("Double-free"));
        assert!(!is_allocation(encode_handle(0)));
        assert!(get_state(encode_handle(u64::MAX)).is_none());
    }

    #[test]
    fn impossible_layout_and_wrapping_indices_leave_the_heap_intact() {
        assert!(alloc_typed(usize::MAX, 8).is_err());
        let ptr = alloc_typed(8, 8).unwrap();
        store_typed(ptr, 0, &17i64.to_le_bytes()).unwrap();
        let index = usize::MAX / 8 + 1;
        assert!(load_typed(ptr, index).is_err());
        assert!(store_typed(ptr, index, &99i64.to_le_bytes()).is_err());
        assert_eq!(load_typed(ptr, 0).unwrap(), 17i64.to_le_bytes());
        free(ptr).unwrap();
    }

    #[test]
    fn freeing_releases_storage_and_preserves_stale_pointer_checks() {
        let ptr = alloc(65536).unwrap();
        free(ptr).unwrap();
        assert!(
            !GLOBAL_ALLOCATIONS
                .lock()
                .unwrap()
                .live
                .contains_key(&decode_handle(ptr))
        );
        assert!(matches!(get_state(ptr), Some(PtrState::Freed)));
        assert!(load_u8(ptr, 0).is_err());
        assert!(store_u8(ptr, 0, 1).is_err());
        assert!(load_typed(ptr, 0).is_err());
        assert!(store_typed(ptr, 0, &[1]).is_err());
        assert!(free(ptr).unwrap_err().contains("Double-free"));
    }

    #[test]
    fn all_live_byte_values_round_trip() {
        let ptr = alloc(256).unwrap();
        for value in u8::MIN..=u8::MAX {
            store_u8(ptr, usize::from(value), value).unwrap();
            assert_eq!(load_u8(ptr, usize::from(value)).unwrap(), value);
        }
        free(ptr).unwrap();
    }

    #[test]
    fn typed_alloc_uses_element_width_for_indexing() {
        let ptr = alloc_typed(4, 2).expect("allocate two u16 elements");
        assert_eq!(size_of(ptr), Some(4));
        assert_eq!(elem_size_of_ptr(ptr).unwrap(), 2);
        store_typed(ptr, 0, &513i16.to_le_bytes()).unwrap();
        store_typed(ptr, 1, &1025i16.to_le_bytes()).unwrap();
        assert_eq!(load_typed(ptr, 0).unwrap(), 513i16.to_le_bytes());
        assert_eq!(load_typed(ptr, 1).unwrap(), 1025i16.to_le_bytes());
        assert!(load_typed(ptr, 2).is_err());
        free(ptr).unwrap();
    }

    #[test]
    fn untyped_alloc_remains_byte_width() {
        let ptr = alloc(2).expect("allocate two bytes");
        assert_eq!(elem_size_of_ptr(ptr).unwrap(), 1);
        store_u8(ptr, 0, 255).unwrap();
        assert_eq!(load_u8(ptr, 0).unwrap(), 255);
        free(ptr).unwrap();
    }
}
