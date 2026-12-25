//! The stack of the threads that run code of the program.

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
    thread_local! {
        static LOWEST: Option<usize> = lowest_address();
    }
    let here = 0u8;
    let here = std::hint::black_box(&raw const here) as usize;
    // A thread that is about to end has no such value any more.
    let lowest = LOWEST.try_with(|lowest| *lowest).ok()??;
    here.checked_sub(lowest)
}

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
