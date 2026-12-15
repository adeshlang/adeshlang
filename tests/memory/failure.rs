//! Failure injection and safety tests (P0/P10).

use std::alloc::Layout;

use adesh_runtime::allocator::{PoolAllocator, SystemAllocator};
use adeshlang::utils::memory::BumpAllocator;

#[test]
fn system_zero_size_returns_null() {
    let sys = SystemAllocator::new();
    assert!(sys.allocate(0, 8).is_null());
}

#[test]
fn pool_exhaustion_returns_null_without_panic() {
    let mut pool = PoolAllocator::new(16, 2);
    assert!(!pool.alloc().is_null());
    assert!(!pool.alloc().is_null());
    assert!(pool.alloc().is_null());
}

#[test]
fn pool_double_free_ignored() {
    let mut pool = PoolAllocator::new(16, 4);
    let p = pool.alloc();
    pool.free(p);
    pool.free(p);
    assert_eq!(pool.available(), 4);
}

#[test]
fn bump_invalid_zero_layout_is_sentinel() {
    let mut bump = BumpAllocator::new();
    let layout = Layout::from_size_align(0, 8).unwrap();
    let p = bump.alloc_raw(layout);
    // Zero-size path returns aligned non-null sentinel; must not crash.
    assert!(!p.is_null());
}

#[test]
fn bump_destructor_panic_still_cleans_peers() {
    struct Boom;
    impl Drop for Boom {
        fn drop(&mut self) {
            panic!("boom");
        }
    }
    struct Marker;
    static MARKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    impl Drop for Marker {
        fn drop(&mut self) {
            MARKED.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    let mut bump = BumpAllocator::new();
    let _ = bump.alloc(Marker);
    let _ = bump.alloc(Boom);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| bump.reset()));
    assert!(result.is_err());
    assert!(MARKED.load(std::sync::atomic::Ordering::SeqCst));
}
