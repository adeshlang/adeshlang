//! Allocation lifecycle tests (P0).

use std::alloc::Layout;

use adesh_runtime::allocator::{ArenaAllocator, PoolAllocator, SystemAllocator};
use adeshlang::utils::memory::{
    AllocationSite, BumpAllocator, arena_alloc, arena_reset, bump_alloc, bump_reset,
    get_memory_report, reset_memory_report, set_allocation_site_profiling,
    set_memory_reporting_enabled, with_allocation_site,
};

#[test]
fn bump_alloc_free_via_reset_reconciles_live_bytes() {
    set_memory_reporting_enabled(true);
    reset_memory_report();
    let mut bump = BumpAllocator::new();
    let layout = Layout::from_size_align(64, 8).unwrap();
    for _ in 0..100 {
        assert!(!bump.alloc_raw(layout).is_null());
    }
    let (live, _, _) = bump.stats();
    assert!(live >= 64 * 100);
    bump.reset();
    let (live_after, _, _) = bump.stats();
    assert_eq!(live_after, 0);
}

#[test]
fn pool_alloc_free_cycle_no_growth() {
    let mut pool = PoolAllocator::new(32, 64);
    for _ in 0..10_000 {
        let p = pool.alloc();
        assert!(!p.is_null());
        pool.free(p);
    }
    assert_eq!(pool.available(), 64);
    let frag = pool.fragmentation_snapshot();
    assert_eq!(frag.live_slots, 0);
    assert_eq!(frag.external_fragmentation_bp, 0);
}

#[test]
fn system_allocate_deallocate_roundtrip() {
    let sys = SystemAllocator::new();
    let mut ptrs = Vec::new();
    for sz in [8usize, 16, 64, 256, 4096] {
        let p = sys.allocate(sz, 8);
        assert!(!p.is_null());
        ptrs.push((p, sz));
    }
    for (p, sz) in ptrs {
        unsafe { sys.deallocate(p, sz, 8) };
    }
}

#[test]
fn arena_bulk_reset_runs_clean() {
    let mut arena = ArenaAllocator::new(8192);
    for _ in 0..500 {
        assert!(!arena.alloc(24, 8).is_null());
    }
    arena.reset();
    assert!(!arena.alloc(24, 8).is_null());
}

#[test]
fn thread_local_arena_bump_reporting() {
    set_memory_reporting_enabled(true);
    reset_memory_report();
    let _ = arena_alloc(1u64);
    let _ = bump_alloc(2u64);
    let before = get_memory_report();
    assert!(before.arena_allocations >= 1);
    assert!(before.bump_allocations >= 1);
    arena_reset();
    bump_reset();
    let after = get_memory_report();
    assert!(after.arena_deallocations >= 1);
    assert!(after.bump_deallocations >= 1);
    set_memory_reporting_enabled(false);
}

#[test]
fn mixed_size_bump_alignment() {
    let mut bump = BumpAllocator::new();
    for align in [1usize, 2, 4, 8, 16, 32, 64, 128] {
        let layout = Layout::from_size_align(align, align).unwrap();
        let p = bump.alloc_raw(layout);
        assert!(!p.is_null());
        assert_eq!(p as usize % align, 0, "align={align}");
    }
}

#[test]
fn allocation_site_profiling_records_top_sites() {
    set_allocation_site_profiling(true);
    reset_memory_report();
    with_allocation_site(
        AllocationSite {
            file: Some("tests/memory/allocation.rs".into()),
            line: Some(100),
            column: Some(1),
            function: Some("allocation_site_profiling_records_top_sites".into()),
            category: Some("arena".into()),
        },
        || {
            let _ = arena_alloc([0u8; 32]);
            let _ = arena_alloc([0u8; 32]);
        },
    );
    let report = get_memory_report();
    assert!(
        !report.allocation_sites.is_empty(),
        "expected site stats when detailed profiling is on"
    );
    assert!(report.allocation_sites[0].count >= 2);
    assert!(report.allocation_sites[0].bytes >= 64);
    let json = report.to_json();
    assert!(json.contains("allocation_sites"));
    assert!(json.contains("allocation.rs"));
    set_allocation_site_profiling(false);
    set_memory_reporting_enabled(false);
}
