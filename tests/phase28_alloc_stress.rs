//! Allocation-heavy stress checks for Phase 28 bump/arena helpers.
//! These are correctness-oriented timing samples, not formal Criterion benches.

use std::time::Instant;

use adeshlang::utils::memory::{
    BumpAllocator, arena_alloc, arena_reset, bump_alloc, bump_reset, get_memory_report,
    reset_memory_report, set_memory_reporting_enabled,
};

#[test]
fn bump_allocator_repeated_alloc_reset_stays_bounded() {
    let mut bump = BumpAllocator::new();
    let mut peak = 0usize;
    for round in 0..200 {
        for i in 0..64 {
            let value = bump.alloc(round * 64 + i);
            assert_eq!(*value, round * 64 + i);
        }
        let (used, count, _) = bump.stats();
        peak = peak.max(used);
        assert!(count > 0);
        bump.reset();
        let (used_after, count_after, _) = bump.stats();
        assert_eq!(used_after, 0, "reset must clear live bump usage");
        assert_eq!(count_after, 0, "reset must clear allocation count");
    }
    assert!(peak > 0);
}

#[test]
fn instrumented_helper_stress_records_peak_without_leak_after_reset() {
    reset_memory_report();
    set_memory_reporting_enabled(true);

    let start = Instant::now();
    for _ in 0..500 {
        let _a = arena_alloc([0_u8; 32]);
        let _b = bump_alloc([0_u8; 16]);
        arena_reset();
        bump_reset();
    }
    let elapsed = start.elapsed();

    let report = get_memory_report();
    assert_eq!(report.current_bytes, 0);
    assert!(report.peak_bytes >= 48);
    assert!(report.total_allocations() >= 1_000);
    assert!(report.total_deallocations() >= 1_000);
    assert!(
        elapsed.as_secs() < 30,
        "allocation stress unexpectedly slow: {elapsed:?}"
    );

    set_memory_reporting_enabled(false);
    reset_memory_report();
}
