//! Long-running allocation/ownership stress (configurable via ADESH_MEM_ITERS).

use std::alloc::Layout;
use std::env;

use adeshlang::utils::memory::{
    BumpAllocator, Shared, get_memory_report, reset_memory_report, set_memory_reporting_enabled,
};

fn iters(default: usize) -> usize {
    env::var("ADESH_MEM_ITERS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default)
}

#[test]
fn bump_repeated_alloc_reset_bounded() {
    let n = iters(100_000);
    let mut bump = BumpAllocator::new();
    let layout = Layout::from_size_align(48, 8).unwrap();
    let mut peak_reserved = 0usize;
    for i in 0..n {
        assert!(!bump.alloc_raw(layout).is_null());
        if i % 512 == 511 {
            peak_reserved = peak_reserved.max(bump.reserved_capacity());
            bump.reset();
        }
    }
    bump.reset();
    // After reset, live is 0; reserved may cache chunks (not a leak).
    assert_eq!(bump.stats().0, 0);
    assert!(peak_reserved > 0);
}

#[test]
fn shared_churn_no_strong_leak() {
    let n = iters(50_000);
    set_memory_reporting_enabled(true);
    reset_memory_report();
    for _ in 0..n {
        let s = Shared::new(0u64);
        let w = s.downgrade();
        let c = s.clone();
        drop(c);
        drop(s);
        assert!(!w.is_alive());
    }
    let report = get_memory_report();
    assert_eq!(report.active_shared, 0);
    set_memory_reporting_enabled(false);
}

#[test]
fn nested_shared_drop_inner() {
    let outer = Shared::new(Shared::new(7u32));
    assert_eq!(**outer, 7);
    let inner_weak = (*outer).downgrade();
    drop(outer);
    assert!(!inner_weak.is_alive());
}
