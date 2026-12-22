//! Debug-profile stress and timing samples for ownership primitives.
use adesh_runtime::allocator::{PoolAllocator, SystemAllocator};
use adeshlang::utils::memory::BumpAllocator;
use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

struct Payload(Arc<AtomicUsize>);

impl Drop for Payload {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn allocation_and_destruction_debug_sample() {
    const ITERATIONS: usize = 100_000;
    let system = SystemAllocator::new();
    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let mut allocation = system.allocate_owned(32, 16).unwrap();
        allocation[0] = 42;
        black_box(&allocation);
    }
    let system_elapsed = start.elapsed();

    let mut pool = PoolAllocator::try_new(32, 128).unwrap();
    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let ptr = pool.alloc();
        assert!(!ptr.is_null());
        unsafe { ptr.write(42) };
        black_box(ptr);
        pool.free(ptr);
    }
    let pool_elapsed = start.elapsed();
    assert_eq!(pool.available(), 128);

    let drops = Arc::new(AtomicUsize::new(0));
    let mut bump = BumpAllocator::new();
    let start = Instant::now();
    for _ in 0..ITERATIONS {
        black_box(bump.alloc(Payload(Arc::clone(&drops))));
    }
    let allocate_elapsed = start.elapsed();
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    let start = Instant::now();
    bump.reset();
    let destroy_elapsed = start.elapsed();
    assert_eq!(drops.load(Ordering::Relaxed), ITERATIONS);
    println!(
        "debug {ITERATIONS} iterations: system={system_elapsed:?} pool={pool_elapsed:?} bump_alloc={allocate_elapsed:?} bump_destroy={destroy_elapsed:?}"
    );
}

#[test]
fn pool_exhaustion_and_reuse_preserve_capacity() {
    let mut pool = PoolAllocator::try_new(64, 4096).unwrap();
    for _ in 0..16 {
        let addresses: Vec<_> = (0..4096).map(|_| pool.alloc()).collect();
        assert!(addresses.iter().all(|p| !p.is_null()));
        assert!(pool.alloc().is_null());
        for address in addresses.into_iter().rev() {
            pool.free(address);
            pool.free(address);
        }
        assert_eq!(pool.available(), 4096);
    }
}
