//! Resource / cycle / report tests tied to memory engineering.

use adesh_runtime::adesh_rt_arc_break_cycle;
use adesh_runtime::adesh_rt_arc_detect_cycle;
use adesh_runtime::adesh_rt_arc_new;
use adeshlang::utils::memory::{
    MemoryReport, get_process_heap_profile, reset_process_heap_profile, set_heap_profiling_enabled,
};

#[test]
fn memory_report_json_roundtrip_shape() {
    let mut report = MemoryReport::new();
    report.record_heap_alloc(128);
    report.record_bump_alloc(64);
    let json = report.to_json();
    assert!(json.contains("\"heap_allocations\":1"));
    assert!(json.contains("\"bump_allocations\":1"));
    assert!(json.contains("\"current_live_bytes\":192"));
}

#[test]
fn write_allocator_benchmark_json_smoke() {
    use std::alloc::Layout;
    use std::time::Instant;

    use adesh_runtime::allocator::PoolAllocator;
    use adeshlang::utils::memory::{BumpAllocator, Shared};

    let iterations = 5_000usize;
    let mut samples = Vec::new();

    let start = Instant::now();
    let mut bump = BumpAllocator::new();
    let layout = Layout::from_size_align(64, 8).unwrap();
    for i in 0..iterations {
        let _ = bump.alloc_raw(layout);
        if i % 256 == 255 {
            bump.reset();
        }
    }
    bump.reset();
    let secs = start.elapsed().as_secs_f64().max(1e-9);
    samples.push(format!(
        "{{\"name\":\"bump_64B_mixed_reset\",\"iters\":{iterations},\"secs\":{secs:.6},\"ops_per_sec\":{:.0}}}",
        iterations as f64 / secs
    ));

    let start = Instant::now();
    let mut pool = PoolAllocator::new(64, 512);
    for _ in 0..iterations {
        let p = pool.alloc();
        if !p.is_null() {
            pool.free(p);
        }
    }
    let secs = start.elapsed().as_secs_f64().max(1e-9);
    let frag = pool.fragmentation_snapshot();
    samples.push(format!(
        "{{\"name\":\"pool_64B_alloc_free\",\"iters\":{iterations},\"secs\":{secs:.6},\"ops_per_sec\":{:.0},\"external_frag_bp\":{},\"reserved\":{},\"live\":{}}}",
        iterations as f64 / secs,
        frag.external_fragmentation_bp,
        frag.reserved_bytes,
        frag.live_bytes
    ));

    let start = Instant::now();
    let root = Shared::new(1u64);
    for _ in 0..iterations {
        drop(root.clone());
    }
    let secs = start.elapsed().as_secs_f64().max(1e-9);
    samples.push(format!(
        "{{\"name\":\"shared_clone_drop\",\"iters\":{iterations},\"secs\":{secs:.6},\"ops_per_sec\":{:.0}}}",
        iterations as f64 / secs
    ));

    let body = format!(
        "{{\"generated\":\"allocator_bench_smoke\",\"env\":{{\"os\":\"{}\",\"arch\":\"{}\"}},\"samples\":[{}]}}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        samples.join(",")
    );
    let dir =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("benches/allocator_results");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("latest.json");
    std::fs::write(&path, &body).expect("write json");
    assert!(path.exists());
    assert!(body.contains("bump_64B_mixed_reset"));
}

#[test]
fn process_heap_profile_opt_in() {
    reset_process_heap_profile();
    set_heap_profiling_enabled(false);
    let quiet = get_process_heap_profile();
    assert!(!quiet.enabled);
    set_heap_profiling_enabled(true);
    reset_process_heap_profile();
    // Allocate via Vec to hit GlobalAlloc when ProfilingAllocator is installed
    // (non-mimalloc builds). Counters may stay 0 under default mimalloc.
    let _v = vec![0u8; 4096];
    let _ = get_process_heap_profile();
    set_heap_profiling_enabled(false);
    reset_process_heap_profile();
}

#[test]
fn arc_cycle_detect_and_break_abi() {
    // Two empty objects cannot form a nested-handle cycle; API must stay safe.
    let a = adesh_rt_arc_new(0);
    assert_eq!(adesh_rt_arc_detect_cycle(a), 0);
    assert_eq!(adesh_rt_arc_break_cycle(a), 0);
}
