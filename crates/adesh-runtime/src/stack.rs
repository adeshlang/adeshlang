//! The stack of the threads that run code of the program.

#[cfg(not(any(windows, target_os = "macos")))]
use std::cell::Cell;
use std::sync::atomic::AtomicUsize;
#[cfg(not(any(windows, target_os = "macos")))]
use std::sync::atomic::{AtomicBool, Ordering};

/// The stack size for a thread that runs code of the program. The default of
/// the standard library, 2 MiB, is a small part of what the main thread has, so
/// that a function which works there could overflow the stack of a worker. Only
/// the pages that a thread touches use memory.
pub const PROGRAM_STACK_SIZE: usize = if cfg!(target_pointer_width = "64") {
    64 * 1024 * 1024
} else {
    4 * 1024 * 1024
};

/// The lowest address of the stack of this thread, if the system tells it.
fn lowest_address() -> Option<usize> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut attributes = std::mem::MaybeUninit::<libc::pthread_attr_t>::uninit();
        let mut address = std::ptr::null_mut();
        let mut size = 0;
        // SAFETY: `pthread_getattr_np` initializes the attributes if it returns
        // zero, and they are destroyed once. The pointers are valid.
        unsafe {
            if libc::pthread_getattr_np(libc::pthread_self(), attributes.as_mut_ptr()) != 0 {
                return None;
            }
            let found =
                libc::pthread_attr_getstack(attributes.as_ptr(), &mut address, &mut size) == 0;
            libc::pthread_attr_destroy(attributes.as_mut_ptr());
            found.then_some(address as usize)
        }
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: both functions only read what belongs to the current thread.
        let (top, size) = unsafe {
            let thread = libc::pthread_self();
            (
                libc::pthread_get_stackaddr_np(thread) as usize,
                libc::pthread_get_stacksize_np(thread),
            )
        };
        top.checked_sub(size)
    }
    #[cfg(windows)]
    {
        let (mut low, mut high) = (0, 0);
        // SAFETY: both pointers are valid for writes.
        unsafe {
            windows_sys::Win32::System::Threading::GetCurrentThreadStackLimits(&mut low, &mut high)
        };
        (low != 0).then_some(low)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        windows
    )))]
    None
}

/// How many bytes of the stack of this thread are free, if that is known.
#[inline]
pub fn remaining() -> Option<usize> {
    let (here, lowest) = stack_bounds()?;
    here.checked_sub(lowest)
}

/// An inlined local can live near the top of a large stack frame. Measure
/// the actual stack pointer so that space already reserved is not counted.
#[inline]
fn stack_bounds() -> Option<(usize, usize)> {
    #[cfg(not(any(windows, target_os = "macos")))]
    thread_local! {
        static LOWEST: Option<usize> = lowest_address();
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    let lowest = LOWEST.try_with(|lowest| *lowest).ok()??;
    #[cfg(any(windows, target_os = "macos"))]
    let lowest = lowest_address()?;
    let here: usize;
    // SAFETY: read SP without changing memory, flags or the stack.
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("mov {}, sp", out(reg) here, options(nostack,nomem,preserves_flags));
    }
    #[cfg(target_arch = "riscv64")]
    unsafe {
        core::arch::asm!("mv {}, sp", out(reg) here, options(nostack,nomem));
    }
    #[cfg(not(any(target_arch = "aarch64", target_arch = "riscv64")))]
    {
        let marker = 0u8;
        here = std::hint::black_box(&raw const marker) as usize;
    }
    Some((here, lowest))
}

/// The stack that must be left for a call of a function that can call itself:
/// enough for everything between two checks, and to handle the error.
const RESERVE: usize = 512 * 1024;

/// The lowest address where compiled code may start another call, and how far
/// above it the stack of the main thread of the program goes. Compiled code
/// reads this symbol: outside of the range it asks [`adesh_rt_stack_is_low`].
/// Both are zero until the first question.
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static adesh_rt_stack_bounds: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

/// The lower end of [`adesh_rt_stack_bounds`] for executables: there the stack
/// of the main thread is above all others, so that one comparison is enough.
/// Below this address, code asks.
#[allow(non_upper_case_globals)]
#[unsafe(no_mangle)]
pub static adesh_rt_stack_limit: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Whether too little of the stack of this thread is left for another call.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_rt_stack_is_low() -> u64 {
    let Some((here, lowest)) = stack_bounds() else {
        return 0;
    };
    if here.saturating_sub(lowest) < RESERVE {
        return 1;
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    publish_bounds(here, lowest);
    0
}

/// Let compiled code check the stack of this thread by itself, unless it
/// already does so for another one. Other threads ask each time.
#[cfg(not(any(windows, target_os = "macos")))]
fn publish_bounds(here: usize, lowest: usize) {
    /// Takes the bounds back: the stack may become one of another thread.
    struct Bounds;
    impl Drop for Bounds {
        fn drop(&mut self) {
            adesh_rt_stack_limit.store(usize::MAX, Ordering::SeqCst);
            // First the size: a range without one contains nothing.
            adesh_rt_stack_bounds[1].store(0, Ordering::SeqCst);
            adesh_rt_stack_bounds[0].store(0, Ordering::SeqCst);
            IS_TAKEN.store(false, Ordering::SeqCst);
        }
    }
    static IS_TAKEN: AtomicBool = AtomicBool::new(false);
    thread_local! {
        static BOUNDS: Cell<Option<Bounds>> = const { Cell::new(None) };
    }
    if IS_TAKEN.swap(true, Ordering::SeqCst) {
        return;
    }
    // The callers are above this frame, and most of the stack is below it.
    // What is further up asks, which costs a call and is right too.
    let low = lowest + RESERVE;
    if BOUNDS.try_with(|bounds| bounds.set(Some(Bounds))).is_err() {
        IS_TAKEN.store(false, Ordering::SeqCst);
        return;
    }
    adesh_rt_stack_bounds[0].store(low, Ordering::SeqCst);
    adesh_rt_stack_bounds[1].store(here + CALLERS - low, Ordering::SeqCst);
    adesh_rt_stack_limit.store(low, Ordering::SeqCst);
}

/// How far above the first question the frames of the program may start. Other
/// threads have their stacks much further away than this.
#[cfg(not(any(windows, target_os = "macos")))]
const CALLERS: usize = 64 * 1024;

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    fn the_free_stack_is_measured_for_each_thread() {
        #[inline(never)]
        fn deeper() -> usize {
            let used = std::hint::black_box([0u8; 100_000]);
            super::remaining().unwrap() + usize::from(used[0])
        }
        for size in [1 << 20, 16 << 20] {
            let thread = std::thread::Builder::new().stack_size(size).spawn(move || {
                let free = super::remaining().unwrap();
                assert!(
                    free > size / 2 && free < size + (1 << 20),
                    "{free} of {size}"
                );
                assert!(free - deeper() >= 100_000);
            });
            thread.unwrap().join().unwrap();
        }
    }
}
