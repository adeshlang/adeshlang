use adeshlang::cli::ParsedArgs;
use adeshlang::utils::memory::{
    MemoryReport, Shared, Unique, arena_alloc, arena_reset, bump_alloc, bump_reset,
    get_memory_report, reset_memory_report, set_memory_reporting_enabled,
};

#[test]
fn report_tracks_allocations_deallocations_sources_and_failures() {
    let mut report = MemoryReport::new();
    report.record_heap_alloc(12);
    report.record_arena_alloc(8);
    report.record_bump_alloc(6);
    report.record_heap_dealloc(2);
    report.record_arena_dealloc(8);
    report.record_bump_dealloc(6);
    report.record_allocation_failure();

    assert_eq!(report.total_allocations(), 3);
    assert_eq!(report.total_bytes(), 26);
    assert_eq!(report.current_bytes, 10);
    assert_eq!(report.peak_bytes, 26);
    assert_eq!(report.heap_deallocations, 1);
    assert_eq!(report.arena_deallocations, 1);
    assert_eq!(report.bump_deallocations, 1);
    assert_eq!(report.failed_allocations, 1);
    assert_eq!(report.by_source.get("heap"), Some(&(1, 12)));
    assert_eq!(report.by_source.get("arena"), Some(&(1, 8)));
    assert_eq!(report.by_source.get("bump"), Some(&(1, 6)));
}

#[test]
fn report_counters_saturate_instead_of_wrapping() {
    let mut report = MemoryReport::new();
    report.heap_allocations = usize::MAX;
    report.heap_bytes = usize::MAX;
    report.current_bytes = usize::MAX;
    report.record_heap_alloc(1);

    assert_eq!(report.heap_allocations, usize::MAX);
    assert_eq!(report.heap_bytes, usize::MAX);
    assert_eq!(report.current_bytes, usize::MAX);
    assert_eq!(report.total_allocations(), usize::MAX);
    assert_eq!(report.total_bytes(), usize::MAX);
}

#[test]
fn optional_thread_local_hooks_track_arena_and_bump_lifetimes() {
    reset_memory_report();
    set_memory_reporting_enabled(true);

    let _arena_value = arena_alloc([0_u8; 16]);
    let _bump_value = bump_alloc([0_u8; 8]);
    let allocated = get_memory_report();
    assert_eq!(allocated.current_bytes, 24);
    assert_eq!(allocated.by_source.get("arena"), Some(&(1, 16)));
    assert_eq!(allocated.by_source.get("bump"), Some(&(1, 8)));

    arena_reset();
    bump_reset();
    let released = get_memory_report();
    assert_eq!(released.current_bytes, 0);
    assert_eq!(released.arena_deallocations, 1);
    assert_eq!(released.bump_deallocations, 1);

    set_memory_reporting_enabled(false);
    reset_memory_report();
    let _untracked = bump_alloc(10_u64);
    assert_eq!(get_memory_report().total_allocations(), 0);
    bump_reset();
}

#[test]
fn active_smart_pointer_counts_and_bump_fragmentation_are_tracked() {
    reset_memory_report();
    set_memory_reporting_enabled(true);

    let shared = Shared::new(1_u32);
    let weak = shared.downgrade();
    let unique = Unique::new(2_u32);
    let _bump = bump_alloc([0_u8; 64]);

    let report = get_memory_report();
    assert!(report.active_shared >= 1);
    assert!(report.active_weak >= 1);
    assert!(report.active_unique >= 1);
    assert!(report.bump_reserved_bytes >= report.bump_live_bytes);

    drop(unique);
    drop(weak);
    drop(shared);
    bump_reset();

    let after = get_memory_report();
    assert_eq!(after.active_shared, 0);
    assert_eq!(after.active_weak, 0);
    assert_eq!(after.active_unique, 0);

    set_memory_reporting_enabled(false);
    reset_memory_report();
}

#[test]
fn process_heap_profile_counters_are_opt_in() {
    use adeshlang::utils::memory::{
        get_process_heap_profile, reset_process_heap_profile, set_heap_profiling_enabled,
    };
    set_heap_profiling_enabled(false);
    reset_process_heap_profile();
    let quiet = get_process_heap_profile();
    assert!(!quiet.enabled);
    assert_eq!(quiet.allocations, 0);

    set_heap_profiling_enabled(true);
    reset_process_heap_profile();
    // Direct counter API is exercised even when GlobalAlloc is not installed in tests.
    let _ = std::hint::black_box(Vec::<u8>::with_capacity(64));
    let report = get_process_heap_profile();
    assert!(report.enabled);
    set_heap_profiling_enabled(false);
    reset_process_heap_profile();
}

#[test]
fn runtime_memory_report_flags_are_opt_in_aliases() {
    for flag in ["--memory-report", "--profile-allocations", "--heap-stats"] {
        let args = ["adesh", "run", "example.adesh", flag].map(str::to_string);
        let parsed = ParsedArgs::parse(&args).expect("memory report flag should parse");
        assert!(parsed.config.show_memory, "{flag} must enable reporting");
    }

    let args = ["adesh", "run", "example.adesh"].map(str::to_string);
    let parsed = ParsedArgs::parse(&args).expect("plain run should parse");
    assert!(!parsed.config.show_memory);
}
