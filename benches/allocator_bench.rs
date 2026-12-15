//! P0 allocator microbenchmarks (Criterion) + JSON summary export.
//!
//! Run:
//!   cargo bench --bench allocator_bench
//! JSON summary:
//!   benches/allocator_results/latest.json

use std::alloc::Layout;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

use adesh_runtime::allocator::{ArenaAllocator, PoolAllocator, SystemAllocator};
use adeshlang::utils::memory::{BumpAllocator, Shared, Unique};
use criterion::{BenchmarkId, Criterion, black_box, criterion_group, criterion_main};

fn sizes_small() -> &'static [usize] {
    &[8, 16, 24, 32, 64, 128]
}

fn sizes_medium() -> &'static [usize] {
    &[256, 512, 1024, 4096, 16384]
}

fn bench_bump_sizes(c: &mut Criterion) {
    let mut group = c.benchmark_group("bump_alloc");
    for &sz in sizes_small().iter().chain(sizes_medium().iter()) {
        group.bench_with_input(BenchmarkId::from_parameter(sz), &sz, |b, &sz| {
            b.iter(|| {
                let mut bump = BumpAllocator::new();
                let layout = Layout::from_size_align(sz, 8).expect("layout");
                for _ in 0..64 {
                    let _ = black_box(bump.alloc_raw(layout));
                }
                bump.reset();
            })
        });
    }
    group.finish();
}

fn bench_system_sizes(c: &mut Criterion) {
    let mut group = c.benchmark_group("system_alloc");
    let sys = SystemAllocator::new();
    for &sz in sizes_small().iter().chain(sizes_medium().iter()) {
        group.bench_with_input(BenchmarkId::from_parameter(sz), &sz, |b, &sz| {
            b.iter(|| {
                let mut ptrs = Vec::with_capacity(32);
                for _ in 0..32 {
                    let p = sys.allocate(sz, 8);
                    if !p.is_null() {
                        ptrs.push(p);
                    }
                }
                for p in ptrs {
                    // SAFETY: allocated by this SystemAllocator with size/align.
                    unsafe { sys.deallocate(p, sz, 8) };
                }
            })
        });
    }
    group.finish();
}

fn bench_pool_fixed(c: &mut Criterion) {
    let mut group = c.benchmark_group("pool_alloc");
    for &chunk in &[16usize, 64, 256] {
        group.bench_with_input(BenchmarkId::from_parameter(chunk), &chunk, |b, &chunk| {
            b.iter(|| {
                let mut pool = PoolAllocator::new(chunk, 256);
                let mut ptrs = Vec::with_capacity(128);
                for _ in 0..128 {
                    let p = pool.alloc();
                    if !p.is_null() {
                        ptrs.push(p);
                    }
                }
                for p in ptrs {
                    pool.free(p);
                }
            })
        });
    }
    group.finish();
}

fn bench_arena_reset(c: &mut Criterion) {
    c.bench_function("arena_alloc_reset_1k", |b| {
        b.iter(|| {
            let mut arena = ArenaAllocator::new(64 * 1024);
            for _ in 0..1024 {
                let _ = black_box(arena.alloc(32, 8));
            }
            arena.reset();
        })
    });
}

fn bench_shared_clone_drop(c: &mut Criterion) {
    c.bench_function("shared_clone_drop_1k", |b| {
        b.iter(|| {
            let root = Shared::new(42u64);
            let mut clones = Vec::with_capacity(1024);
            for _ in 0..1024 {
                clones.push(root.clone());
            }
            drop(clones);
            black_box(root.strong_count());
        })
    });
}

fn bench_unique_move(c: &mut Criterion) {
    c.bench_function("unique_new_into_inner_1k", |b| {
        b.iter(|| {
            for _ in 0..1024 {
                let u = Unique::new(7u64);
                let v = u.into_inner();
                black_box(v);
            }
        })
    });
}

fn write_json_summary() {
    let iterations = 50_000usize;
    let mut samples = Vec::new();

    {
        let start = Instant::now();
        let mut bump = BumpAllocator::new();
        let layout = Layout::from_size_align(64, 8).expect("layout");
        for i in 0..iterations {
            let _ = bump.alloc_raw(layout);
            if i % 1024 == 1023 {
                bump.reset();
            }
        }
        bump.reset();
        let elapsed = start.elapsed().as_secs_f64().max(1e-9);
        samples.push(sample_json("bump_64B_mixed_reset", iterations, elapsed));
    }

    {
        let start = Instant::now();
        let mut pool = PoolAllocator::new(64, 4096);
        for _ in 0..iterations {
            let p = pool.alloc();
            if !p.is_null() {
                pool.free(p);
            }
        }
        let elapsed = start.elapsed().as_secs_f64().max(1e-9);
        let frag = pool.fragmentation_snapshot();
        samples.push(format!(
            "{{\"name\":\"pool_64B_alloc_free\",\"iters\":{},\"secs\":{:.6},\"ops_per_sec\":{:.0},\"external_frag_bp\":{},\"reserved\":{},\"live\":{}}}",
            iterations,
            elapsed,
            iterations as f64 / elapsed,
            frag.external_fragmentation_bp,
            frag.reserved_bytes,
            frag.live_bytes
        ));
    }

    {
        let start = Instant::now();
        let root = Shared::new(1u64);
        for _ in 0..iterations {
            let c = root.clone();
            drop(c);
        }
        let elapsed = start.elapsed().as_secs_f64().max(1e-9);
        samples.push(sample_json("shared_clone_drop", iterations, elapsed));
    }

    let body = format!(
        "{{\"generated\":\"allocator_bench\",\"env\":{{\"os\":\"{}\",\"arch\":\"{}\"}},\"samples\":[{}]}}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        samples.join(",")
    );

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("benches/allocator_results");
    let _ = fs::create_dir_all(&dir);
    let path = dir.join("latest.json");
    let _ = fs::write(&path, body);
    eprintln!("Wrote {}", path.display());
}

fn sample_json(name: &str, iters: usize, secs: f64) -> String {
    format!(
        "{{\"name\":\"{name}\",\"iters\":{iters},\"secs\":{secs:.6},\"ops_per_sec\":{:.0}}}",
        iters as f64 / secs
    )
}

fn json_export_bench(c: &mut Criterion) {
    c.bench_function("json_summary_export", |b| {
        b.iter(|| {
            write_json_summary();
            black_box(())
        })
    });
}

criterion_group!(
    benches,
    bench_bump_sizes,
    bench_system_sizes,
    bench_pool_fixed,
    bench_arena_reset,
    bench_shared_clone_drop,
    bench_unique_move,
    json_export_bench,
);
criterion_main!(benches);
