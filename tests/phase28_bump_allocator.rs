use adeshlang::utils::memory::{Arena, BumpAllocator};
use std::sync::{Arc, Mutex};

#[repr(align(128))]
struct OverAligned(u8);

#[test]
fn bump_allocator_honors_actual_pointer_alignment() {
    let mut bump = BumpAllocator::with_chunk_size(3);
    let value = bump.alloc(OverAligned(7));

    assert_eq!((value as *const OverAligned as usize) % 128, 0);
    assert_eq!(value.0, 7);
}

struct DropTrace {
    id: usize,
    trace: Arc<Mutex<Vec<usize>>>,
}

impl Drop for DropTrace {
    fn drop(&mut self) {
        self.trace.lock().unwrap().push(self.id);
    }
}

struct PanicOnDrop(Arc<Mutex<Vec<usize>>>);

impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        self.0.lock().unwrap().push(2);
        panic!("intentional destructor panic for cleanup test");
    }
}

#[test]
fn bump_reset_drops_initialized_values_in_reverse_order_once() {
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut bump = BumpAllocator::with_chunk_size(8);
    let _ = bump.alloc(DropTrace {
        id: 1,
        trace: trace.clone(),
    });
    let _ = bump.alloc(DropTrace {
        id: 2,
        trace: trace.clone(),
    });

    bump.reset();
    assert_eq!(*trace.lock().unwrap(), vec![2, 1]);

    let _ = bump.alloc(DropTrace {
        id: 3,
        trace: trace.clone(),
    });
    drop(bump);
    assert_eq!(*trace.lock().unwrap(), vec![2, 1, 3]);
}

#[test]
fn arena_reset_runs_value_destructors_before_reuse() {
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut arena = Arena::new();
    let _ = arena.alloc(DropTrace {
        id: 4,
        trace: trace.clone(),
    });

    arena.reset();
    assert_eq!(*trace.lock().unwrap(), vec![4]);
}

#[test]
fn destructor_panic_does_not_skip_other_region_cleanup() {
    let trace = Arc::new(Mutex::new(Vec::new()));
    let mut bump = BumpAllocator::with_chunk_size(8);
    let _ = bump.alloc(DropTrace {
        id: 1,
        trace: trace.clone(),
    });
    let _ = bump.alloc(PanicOnDrop(trace.clone()));
    let _ = bump.alloc(DropTrace {
        id: 3,
        trace: trace.clone(),
    });

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| bump.reset()));
    assert!(result.is_err());
    assert_eq!(*trace.lock().unwrap(), vec![3, 2, 1]);
    assert_eq!(bump.stats().0, 0);
}
