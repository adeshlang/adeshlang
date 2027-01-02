//! Native C ABI system calls, low-level file descriptor I/O, process management, and sockets.
//!
//! Provides production-ready implementations of:
//! - File descriptors: `sys_open`, `sys_read`, `sys_write`, `sys_close`, `sys_seek`,
//!   `fileOpen`, `fileRelease`, and `FileOwnerGuard` RAII
//! - Networking sockets: `sys_socket`, `sys_bind`, `sys_connect`, `sys_send`, `sys_recv`
//! - Process lifecycle: `sys_spawn`, `sys_wait`, `sys_exit`
//! - Adesh high-level process ABI: `processSpawn`, `processWait`, `processWaitTimeout`,
//!   `processKill`, `processTerminate`, `processRelease`, `processReadStdout`,
//!   `processReadStderr`, `processWriteStdin`, `processWriteLine`, `processReadLine`,
//!   `processReadBytes`, `processGetInfo`

use crate::resource_trace::{
    set_active_fd_count, set_active_process_count, trace_fd_close, trace_fd_open,
    trace_fd_overflow, trace_handle_overflow, trace_process_kill, trace_process_release,
    trace_process_spawn, trace_process_stale, trace_process_wait, trace_shutdown_cleanup,
};
use crate::stream_io::{arg_to_string, extract_bytes_from_arg, extract_usize_arg};
use crate::{RuntimeValue, aot_get_value, aot_make_object, aot_set_field_str, aot_store_value};
use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

#[derive(Debug)]
pub enum IoDescriptor {
    File(File),
    TcpStream(TcpStream),
    TcpListener(TcpListener),
    UdpSocket(UdpSocket),
}

static NEXT_FD: AtomicI64 = AtomicI64::new(3);
static NEXT_FD_CAP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
static NEXT_PROCESS_HANDLE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static NEXT_PROCESS_CAP: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// Capability-authenticated process handle: high 32 bits = generation, low 32 = id.
#[inline]
fn pack_process_handle(id: u32, cap: u32) -> u64 {
    ((cap as u64) << 32) | (id as u64)
}

/// Capability-authenticated FD: high 32 bits = generation, low 32 = id.
#[inline]
fn pack_fd_handle(id: i32, cap: u32) -> i64 {
    ((cap as i64) << 32) | (i64::from(id) & 0xFFFF_FFFF)
}

#[inline]
fn unpack_fd_handle(handle: i64) -> (i32, u32) {
    (
        (handle & 0xFFFF_FFFF) as i32,
        ((handle as u64) >> 32) as u32,
    )
}

fn allocate_fd_from(counter: &AtomicI64) -> Option<i64> {
    counter
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |current| {
            // Keep stdio (0/1/2) reserved and refuse wrap/negative revival.
            if current < 3 || current == i64::MAX {
                None
            } else {
                current.checked_add(1)
            }
        })
        .ok()
}

fn allocate_fd() -> Option<i64> {
    match allocate_fd_from(&NEXT_FD) {
        Some(id) => {
            // Capability tag prevents forged/stale FD reuse after close.
            let cap = match NEXT_FD_CAP
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |c| c.checked_add(1))
            {
                Ok(prev) => prev,
                Err(_) => {
                    trace_fd_overflow();
                    return None;
                }
            };
            if id > i64::from(i32::MAX) {
                trace_fd_overflow();
                return None;
            }
            Some(pack_fd_handle(id as i32, cap))
        }
        None => {
            trace_fd_overflow();
            None
        }
    }
}

const MAX_SINGLE_IO_READ: usize = 64 * 1024 * 1024;

fn lock_rw_read<T>(rw: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    rw.read().unwrap_or_else(|e| e.into_inner())
}

fn lock_rw_write<T>(rw: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    rw.write().unwrap_or_else(|e| e.into_inner())
}

fn lock_mutex<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn try_alloc_zeroed(count: usize) -> Option<Vec<u8>> {
    if count > MAX_SINGLE_IO_READ {
        return None;
    }
    let mut buf = Vec::new();
    if buf.try_reserve_exact(count).is_err() {
        return None;
    }
    buf.resize(count, 0);
    Some(buf)
}

/// RAII owner for a managed file descriptor. Dropping the last strong owner
/// closes the FD via `sys_close` (idempotent with explicit `fileRelease`/`sys_close`).
pub struct FileOwnerGuard {
    fd: i64,
    released: std::sync::atomic::AtomicBool,
}

impl FileOwnerGuard {
    /// Wrap an already-registered managed FD.
    pub fn new(fd: i64) -> Arc<Self> {
        Arc::new(Self {
            fd,
            released: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Open `path` into the managed FD table and return a RAII owner.
    pub fn open(path: &str, flags: i64, mode: i64) -> Option<Arc<Self>> {
        let fd = open_path_into_table(path, flags, mode)?;
        Some(Self::new(fd))
    }

    pub fn fd(&self) -> i64 {
        self.fd
    }

    /// Explicitly close the FD once. Returns true if this call performed the close.
    pub fn release_now(&self) -> bool {
        if self
            .released
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return false;
        }
        sys_close(self.fd) == 0
    }
}

impl Drop for FileOwnerGuard {
    fn drop(&mut self) {
        // Destructor panic policy: never unwind out of Drop across engines.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = self.release_now();
        }));
    }
}

/// RAII token registered against an AOT/NJIT object handle. When the handle is
/// removed from the runtime table (`aot_release_handle` / `aot_free_handle`),
/// the owner releases its managed resource exactly once.
pub enum ObjectResourceOwner {
    File(Arc<FileOwnerGuard>),
    Process {
        handle: u64,
        released: std::sync::atomic::AtomicBool,
    },
    /// Managed socket / FD owned by a language object handle.
    Socket {
        fd: i64,
        released: std::sync::atomic::AtomicBool,
    },
}

impl ObjectResourceOwner {
    pub fn file(guard: Arc<FileOwnerGuard>) -> Self {
        Self::File(guard)
    }

    pub fn process(handle: u64) -> Self {
        Self::Process {
            handle,
            released: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn socket(fd: i64) -> Self {
        Self::Socket {
            fd,
            released: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn release_now(&self) {
        match self {
            Self::File(guard) => {
                let _ = guard.release_now();
            }
            Self::Process { handle, released } => {
                if released.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let _ = processRelease(*handle);
            }
            Self::Socket { fd, released } => {
                if released.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    return;
                }
                let _ = sys_close(*fd);
            }
        }
    }
}

impl Drop for ObjectResourceOwner {
    fn drop(&mut self) {
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.release_now();
        }));
    }
}

/// Set before the first entry of [`object_owners`]: most programs have none.
static ANY_OBJECT_OWNERS: AtomicBool = AtomicBool::new(false);

fn object_owners() -> &'static Mutex<BTreeMap<u64, ObjectResourceOwner>> {
    static OWNERS: std::sync::OnceLock<Mutex<BTreeMap<u64, ObjectResourceOwner>>> =
        std::sync::OnceLock::new();
    OWNERS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Whether an object was ever bound to a resource.
pub(crate) fn any_object_owners() -> bool {
    ANY_OBJECT_OWNERS.load(Ordering::Acquire)
}

/// Bind a resource owner to an AOT object handle so abandoning the value closes it.
pub fn register_object_resource_owner(object_handle: u64, owner: ObjectResourceOwner) {
    if object_handle == 0 {
        owner.release_now();
        return;
    }
    if !ANY_OBJECT_OWNERS.swap(true, Ordering::AcqRel) {
        crate::instance_slots::begin_epoch();
    }
    let mut table = lock_mutex(object_owners());
    if let Some(prev) = table.insert(object_handle, owner) {
        prev.release_now();
    }
}

/// Invoked when an AOT handle is removed; releases any bound resource owner.
pub fn release_object_resource_owner(object_handle: u64) {
    if object_handle == 0 || !any_object_owners() {
        return;
    }
    if let Some(owner) = lock_mutex(object_owners()).remove(&object_handle) {
        owner.release_now();
    }
}

fn open_path_into_table(path: &str, flags: i64, _mode: i64) -> Option<i64> {
    if path.is_empty() {
        return None;
    }

    let access = flags & 0x3;
    let read = access == 0 || access == 2;
    let write = access == 1 || access == 2;
    let append = (flags & 0x400) != 0;
    let trunc = (flags & 0x200) != 0;
    let create = (flags & 0x40) != 0;

    let mut opts = OpenOptions::new();
    opts.read(read);
    opts.write(write || append);
    opts.append(append);
    if trunc && !append {
        opts.truncate(true);
    }
    if create {
        opts.create(true);
    }

    let file = opts.open(path).ok()?;
    let fd = allocate_fd()?;
    let mut table = lock_rw_write(fd_table());
    table.insert(fd, Arc::new(Mutex::new(IoDescriptor::File(file))));
    set_active_fd_count(table.len() as u64);
    trace_fd_open(fd);
    Some(fd)
}

fn fd_table() -> &'static RwLock<BTreeMap<i64, Arc<Mutex<IoDescriptor>>>> {
    static TABLE: std::sync::OnceLock<RwLock<BTreeMap<i64, Arc<Mutex<IoDescriptor>>>>> =
        std::sync::OnceLock::new();
    TABLE.get_or_init(|| RwLock::new(BTreeMap::new()))
}

fn process_table() -> &'static RwLock<BTreeMap<i64, Arc<Mutex<Child>>>> {
    static TABLE: std::sync::OnceLock<RwLock<BTreeMap<i64, Arc<Mutex<Child>>>>> =
        std::sync::OnceLock::new();
    TABLE.get_or_init(|| RwLock::new(BTreeMap::new()))
}

// High-level process handles are monotonically allocated runtime IDs, not OS
// PIDs. This prevents stale language handles from resolving to a later child
// after the operating system reuses a PID.
fn managed_process_table() -> &'static RwLock<BTreeMap<u64, Arc<Mutex<Child>>>> {
    static TABLE: std::sync::OnceLock<RwLock<BTreeMap<u64, Arc<Mutex<Child>>>>> =
        std::sync::OnceLock::new();
    TABLE.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// Exit codes retained after a successful wait until `processRelease`, matching
/// interpreter process-table metadata retirement (live child gone, status kept).
fn exited_process_table() -> &'static RwLock<BTreeMap<u64, i64>> {
    static TABLE: std::sync::OnceLock<RwLock<BTreeMap<u64, i64>>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| RwLock::new(BTreeMap::new()))
}

fn remember_exited_process(handle: u64, code: i64) {
    let mut table = lock_rw_write(exited_process_table());
    table.insert(handle, code);
}

fn captured_stdio() -> &'static RwLock<BTreeMap<u64, (String, String)>> {
    static TABLE: std::sync::OnceLock<RwLock<BTreeMap<u64, (String, String)>>> =
        std::sync::OnceLock::new();
    TABLE.get_or_init(|| RwLock::new(BTreeMap::new()))
}

fn remember_captured_stdio(handle: u64, stdout: String, stderr: String) {
    lock_rw_write(captured_stdio()).insert(handle, (stdout, stderr));
}

fn captured_stdout(handle: u64) -> Option<String> {
    lock_rw_read(captured_stdio())
        .get(&handle)
        .map(|(out, _)| out.clone())
}

fn captured_stderr(handle: u64) -> Option<String> {
    lock_rw_read(captured_stdio())
        .get(&handle)
        .map(|(_, err)| err.clone())
}

fn take_captured_stdio(handle: u64) {
    lock_rw_write(captured_stdio()).remove(&handle);
}

fn read_child_pipe(pipe: &mut Option<impl Read>) -> String {
    let mut buf = Vec::new();
    if let Some(stream) = pipe.as_mut() {
        let _ = stream.read_to_end(&mut buf);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn take_exited_process(handle: u64) -> Option<i64> {
    let mut table = lock_rw_write(exited_process_table());
    table.remove(&handle)
}

fn peek_exited_process(handle: u64) -> Option<i64> {
    let table = lock_rw_read(exited_process_table());
    table.get(&handle).copied()
}

fn allocate_process_handle_from(counter: &std::sync::atomic::AtomicU64) -> Option<u64> {
    counter
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(1)
        })
        .ok()
}

fn allocate_process_handle() -> Option<u64> {
    match allocate_process_handle_from(&NEXT_PROCESS_HANDLE) {
        Some(id) => {
            if id > u64::from(u32::MAX) {
                trace_handle_overflow("process");
                return None;
            }
            let cap = match NEXT_PROCESS_CAP
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |c| c.checked_add(1))
            {
                Ok(prev) => prev,
                Err(_) => {
                    trace_handle_overflow("process");
                    return None;
                }
            };
            Some(pack_process_handle(id as u32, cap))
        }
        None => {
            trace_handle_overflow("process");
            None
        }
    }
}

/// Reject forged process handles that only guess the id half.
pub fn process_handle_is_authentic(handle: u64) -> bool {
    if handle == 0 {
        return false;
    }
    let live = {
        let table = lock_rw_read(managed_process_table());
        table.contains_key(&handle)
    };
    if live {
        return true;
    }
    peek_exited_process(handle).is_some()
}

fn register_managed_process(mut child: Child) -> Option<(u64, u64)> {
    let Some(handle) = allocate_process_handle() else {
        // Do not orphan a successfully spawned child if the logical handle
        // space is exhausted. Make a best-effort terminate and reap.
        let _ = child.kill();
        let _ = child.wait();
        return None;
    };
    let pid = u64::from(child.id());
    let mut table = lock_rw_write(managed_process_table());
    table.insert(handle, Arc::new(Mutex::new(child)));
    set_active_process_count(table.len() as u64);
    Some((handle, pid))
}

fn get_managed_process(handle: u64) -> Option<Arc<Mutex<Child>>> {
    let table = lock_rw_read(managed_process_table());
    table.get(&handle).cloned()
}

fn terminate_managed_process(handle: u64) {
    let child_arc = {
        let mut table = lock_rw_write(managed_process_table());
        let removed = table.remove(&handle);
        set_active_process_count(table.len() as u64);
        removed
    };
    if let Some(child_arc) = child_arc {
        let mut child = lock_mutex(&child_arc);
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// Release a high-level process handle: remove the table entry and best-effort
/// kill/reap the child if it is still running. Idempotent for stale handles.
fn release_managed_process(handle: u64) -> bool {
    let child_arc = {
        let mut table = lock_rw_write(managed_process_table());
        let removed = table.remove(&handle);
        set_active_process_count(table.len() as u64);
        removed
    };
    let had_live = child_arc.is_some();
    if let Some(child_arc) = child_arc {
        let mut child = lock_mutex(&child_arc);
        let _ = child.kill();
        let _ = child.wait();
    }
    take_captured_stdio(handle);
    let had_exited = take_exited_process(handle).is_some();
    let had_entry = had_live || had_exited;
    trace_process_release(handle, had_entry);
    if !had_entry {
        trace_process_stale(handle, "release");
    }
    had_entry
}

/// Best-effort shutdown cleanup for remaining managed processes and FDs.
/// Intended for tests and orderly runtime teardown; not a substitute for
/// language-level deterministic destruction.
pub fn shutdown_managed_io_resources() -> (u64, u64) {
    let processes = {
        let mut table = lock_rw_write(managed_process_table());
        let handles: Vec<u64> = table.keys().copied().collect();
        let count = handles.len() as u64;
        for handle in handles {
            if let Some(child_arc) = table.remove(&handle) {
                let mut child = lock_mutex(&child_arc);
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        set_active_process_count(0);
        count
    };
    let fds = {
        let mut table = lock_rw_write(fd_table());
        let count = table.len() as u64;
        table.clear();
        set_active_fd_count(0);
        count
    };
    trace_shutdown_cleanup(processes, fds);
    (processes, fds)
}

fn make_empty_object() -> u64 {
    unsafe { aot_make_object(std::ptr::null(), 0) }
}

fn make_string_handle(s: String) -> u64 {
    aot_store_value(RuntimeValue::String(s))
}

// ============================================================================
// Low-Level File Descriptors C ABI
// ============================================================================

/// `sys_open(path: u64, flags: i64, mode: i64) -> i64`
///
/// Flags:
/// - 0: O_RDONLY
/// - 1: O_WRONLY
/// - 2: O_RDWR
/// - 0x40 (64): O_CREAT
/// - 0x200 (512): O_TRUNC
/// - 0x400 (1024): O_APPEND
#[unsafe(no_mangle)]
pub extern "C" fn sys_open(path_raw: u64, flags: i64, mode: i64) -> i64 {
    crate::ffi_guard(|| {
        let path_str = arg_to_string(path_raw);
        open_path_into_table(&path_str, flags, mode).unwrap_or(-1)
    })
}

/// `fileOpen(path: u64, flags: i64, mode: i64) -> u64`
///
/// High-level open that returns `{ fd }` for AOT/native callers. Prefer pairing
/// with `fileRelease(fd)` (or a language `__owner` token that closes on drop).
#[unsafe(no_mangle)]
pub extern "C" fn fileOpen(path_raw: u64, flags: i64, mode: i64) -> u64 {
    crate::ffi_guard(|| {
        let path_str = arg_to_string(path_raw);
        let Some(guard) = FileOwnerGuard::open(&path_str, flags, mode) else {
            return 0;
        };
        let fd = guard.fd();
        let obj = make_empty_object();
        if obj == 0 {
            let _ = guard.release_now();
            return 0;
        }
        if aot_set_field_str(obj, c"fd".as_ptr() as *const _, fd as u64) == 0 {
            crate::aot_free_handle(obj);
            let _ = guard.release_now();
            return 0;
        }
        register_object_resource_owner(obj, ObjectResourceOwner::file(guard));
        obj
    })
}

/// `fileRelease(fd: i64) -> i64`
///
/// Idempotent close of a managed FD (1 on success, 0 if already closed/unknown).
#[unsafe(no_mangle)]
pub extern "C" fn fileRelease(fd: i64) -> i64 {
    crate::ffi_guard(|| if sys_close(fd) == 0 { 1 } else { 0 })
}

/// `sys_read(fd: i64, buf_ptr: u64, count: usize) -> i64`
#[unsafe(no_mangle)]
pub extern "C" fn sys_read(fd: i64, buf_ptr: u64, count: usize) -> i64 {
    crate::ffi_guard(|| {
        if count == 0 {
            return 0;
        }
        let Some(mut temp_buf) = try_alloc_zeroed(count) else {
            return -1;
        };

        let write_back = |temp_buf: &[u8], n: usize| {
            if let Some(mut val) = aot_get_value(buf_ptr) {
                if let RuntimeValue::Array(ref mut arr) = val {
                    for i in 0..n {
                        if i < arr.len() {
                            arr[i] = RuntimeValue::U8(temp_buf[i]);
                        } else {
                            arr.push(RuntimeValue::U8(temp_buf[i]));
                        }
                    }
                    crate::aot_update_value(buf_ptr, val);
                }
            } else if buf_ptr >= crate::MIN_PLAUSIBLE_CSTR_ADDR
                && !crate::is_handle_tagged(buf_ptr)
                && n > 0
                && crate::is_readable_ptr_range(buf_ptr as *const u8, n)
            {
                unsafe {
                    std::ptr::copy_nonoverlapping(temp_buf.as_ptr(), buf_ptr as *mut u8, n);
                }
            }
        };

        if fd == 0 {
            match std::io::stdin().read(&mut temp_buf) {
                Ok(n) => {
                    write_back(&temp_buf, n);
                    n as i64
                }
                Err(_) => -1,
            }
        } else {
            let descriptor_opt = {
                let table = lock_rw_read(fd_table());
                table.get(&fd).cloned()
            };

            if let Some(desc_arc) = descriptor_opt {
                let mut desc = lock_mutex(&desc_arc);
                let read_res = match &mut *desc {
                    IoDescriptor::File(f) => f.read(&mut temp_buf),
                    IoDescriptor::TcpStream(s) => s.read(&mut temp_buf),
                    _ => return -1,
                };

                match read_res {
                    Ok(n) => {
                        write_back(&temp_buf, n);
                        n as i64
                    }
                    Err(_) => -1,
                }
            } else {
                -1
            }
        }
    })
}

/// `sys_write(fd: i64, buf_ptr: u64, count: usize) -> i64`
#[unsafe(no_mangle)]
pub extern "C" fn sys_write(fd: i64, buf_ptr: u64, count: usize) -> i64 {
    crate::ffi_guard(|| {
        let bytes: Vec<u8> = if aot_get_value(buf_ptr).is_some() {
            extract_bytes_from_arg(buf_ptr)
        } else if buf_ptr >= crate::MIN_PLAUSIBLE_CSTR_ADDR
            && !crate::is_handle_tagged(buf_ptr)
            && count > 0
            && count <= MAX_SINGLE_IO_READ
            && crate::is_readable_ptr_range(buf_ptr as *const u8, count)
        {
            unsafe { std::slice::from_raw_parts(buf_ptr as *const u8, count).to_vec() }
        } else {
            extract_bytes_from_arg(buf_ptr)
        };

        let len_to_write = if count > 0 && count <= bytes.len() {
            count
        } else {
            bytes.len()
        };
        let slice_to_write = &bytes[..len_to_write];

        if fd == 1 {
            match std::io::stdout().write_all(slice_to_write) {
                Ok(_) => {
                    let _ = std::io::stdout().flush();
                    slice_to_write.len() as i64
                }
                Err(_) => -1,
            }
        } else if fd == 2 {
            match std::io::stderr().write_all(slice_to_write) {
                Ok(_) => {
                    let _ = std::io::stderr().flush();
                    slice_to_write.len() as i64
                }
                Err(_) => -1,
            }
        } else {
            let descriptor_opt = {
                let table = lock_rw_read(fd_table());
                table.get(&fd).cloned()
            };

            if let Some(desc_arc) = descriptor_opt {
                let mut desc = lock_mutex(&desc_arc);
                let write_res = match &mut *desc {
                    IoDescriptor::File(f) => f.write_all(slice_to_write),
                    IoDescriptor::TcpStream(s) => s.write_all(slice_to_write),
                    _ => return -1,
                };

                match write_res {
                    Ok(_) => slice_to_write.len() as i64,
                    Err(_) => -1,
                }
            } else {
                -1
            }
        }
    })
}

/// `sys_close(fd: i64) -> i64`
#[unsafe(no_mangle)]
pub extern "C" fn sys_close(fd: i64) -> i64 {
    crate::ffi_guard(|| {
        if fd < 3 {
            return -1;
        }
        let mut table = lock_rw_write(fd_table());
        let existed = table.remove(&fd).is_some();
        set_active_fd_count(table.len() as u64);
        trace_fd_close(fd, existed);
        if existed { 0 } else { -1 }
    })
}

/// `sys_seek(fd: i64, offset: i64, whence: i64) -> i64`
///
/// Whence:
/// - 0: SEEK_SET
/// - 1: SEEK_CUR
/// - 2: SEEK_END
#[unsafe(no_mangle)]
pub extern "C" fn sys_seek(fd: i64, offset: i64, whence: i64) -> i64 {
    crate::ffi_guard(|| {
        let seek_from = match whence {
            0 => {
                if offset < 0 {
                    return -1;
                }
                SeekFrom::Start(offset as u64)
            }
            1 => SeekFrom::Current(offset),
            2 => SeekFrom::End(offset),
            _ => return -1,
        };

        let descriptor_opt = {
            let table = lock_rw_read(fd_table());
            table.get(&fd).cloned()
        };

        if let Some(desc_arc) = descriptor_opt {
            let mut desc = lock_mutex(&desc_arc);
            if let IoDescriptor::File(f) = &mut *desc {
                match f.seek(seek_from) {
                    Ok(pos) => pos as i64,
                    Err(_) => -1,
                }
            } else {
                -1
            }
        } else {
            -1
        }
    })
}

// ============================================================================
// Low-Level Networking Sockets C ABI
// ============================================================================

/// `sys_socket(domain: i32, sock_type: i32, protocol: i32) -> i64`
#[unsafe(no_mangle)]
pub extern "C" fn sys_socket(_domain: i32, _sock_type: i32, _protocol: i32) -> i64 {
    crate::ffi_guard(|| allocate_fd().unwrap_or(-1))
}

/// Wrap a managed socket FD in `{ fd }` with an `ObjectResourceOwner::Socket`
/// so abandoning the object closes the FD exactly once (AOT/NJIT parity with
/// interpreter TcpStream/TcpListener `__owner`).
#[unsafe(no_mangle)]
pub extern "C" fn socketOwned(fd: i64) -> u64 {
    crate::ffi_guard(|| {
        if fd == 0 || fd == -1 {
            return 0;
        }
        let (_id, cap) = unpack_fd_handle(fd);
        // Managed FDs are capability-tagged; reject forged id-only values.
        if fd >= 3 && cap == 0 {
            return 0;
        }
        let obj = make_empty_object();
        if obj == 0 {
            let _ = sys_close(fd);
            return 0;
        }
        aot_set_field_str(obj, c"fd".as_ptr() as *const _, fd as u64);
        register_object_resource_owner(obj, ObjectResourceOwner::socket(fd));
        crate::resource_trace::trace_socket_open(fd as u64, "socket-owned");
        obj
    })
}

/// `sys_bind(fd: i64, addr_ptr: u64, port: u16) -> i64`
#[unsafe(no_mangle)]
pub extern "C" fn sys_bind(fd: i64, addr_ptr: u64, port: u16) -> i64 {
    crate::ffi_guard(|| {
        if fd < 3 {
            return -1;
        }
        let addr_str = arg_to_string(addr_ptr);
        let full_addr = if addr_str.is_empty() {
            format!("0.0.0.0:{}", port)
        } else {
            format!("{}:{}", addr_str, port)
        };

        match TcpListener::bind(&full_addr) {
            Ok(listener) => {
                let mut table = lock_rw_write(fd_table());
                table.insert(
                    fd,
                    Arc::new(Mutex::new(IoDescriptor::TcpListener(listener))),
                );
                0
            }
            Err(_) => -1,
        }
    })
}

/// `sys_connect(fd: i64, addr_ptr: u64, port: u16) -> i64`
#[unsafe(no_mangle)]
pub extern "C" fn sys_connect(fd: i64, addr_ptr: u64, port: u16) -> i64 {
    crate::ffi_guard(|| {
        if fd < 3 {
            return -1;
        }
        let addr_str = arg_to_string(addr_ptr);
        let full_addr = if addr_str.is_empty() {
            format!("127.0.0.1:{}", port)
        } else {
            format!("{}:{}", addr_str, port)
        };

        match TcpStream::connect(&full_addr) {
            Ok(stream) => {
                let mut table = lock_rw_write(fd_table());
                table.insert(fd, Arc::new(Mutex::new(IoDescriptor::TcpStream(stream))));
                0
            }
            Err(_) => -1,
        }
    })
}

/// `sys_send(fd: i64, buf_ptr: u64, count: usize) -> i64`
#[unsafe(no_mangle)]
pub extern "C" fn sys_send(fd: i64, buf_ptr: u64, count: usize) -> i64 {
    sys_write(fd, buf_ptr, count)
}

/// `sys_recv(fd: i64, buf_ptr: u64, count: usize) -> i64`
#[unsafe(no_mangle)]
pub extern "C" fn sys_recv(fd: i64, buf_ptr: u64, count: usize) -> i64 {
    sys_read(fd, buf_ptr, count)
}

// ============================================================================
// Low-Level Process Lifecycle C ABI
// ============================================================================

/// `sys_spawn(cmd_ptr: u64, args_ptr: u64) -> i64`
#[unsafe(no_mangle)]
pub extern "C" fn sys_spawn(cmd_ptr: u64, args_ptr: u64) -> i64 {
    crate::ffi_guard(|| {
        let cmd_str = arg_to_string(cmd_ptr);
        if cmd_str.is_empty() {
            return -1;
        }

        let mut cmd = Command::new(&cmd_str);

        if let Some(RuntimeValue::Array(args_arr)) = aot_get_value(args_ptr) {
            for arg_val in args_arr {
                cmd.arg(arg_val.as_string());
            }
        }

        match cmd.spawn() {
            Ok(child) => {
                let pid = child.id() as i64;
                let mut table = lock_rw_write(process_table());
                table.insert(pid, Arc::new(Mutex::new(child)));
                pid
            }
            Err(_) => -1,
        }
    })
}

/// `sys_wait(pid: i64) -> i64`
#[unsafe(no_mangle)]
pub extern "C" fn sys_wait(pid: i64) -> i64 {
    crate::ffi_guard(|| {
        let child_arc = {
            let mut table = lock_rw_write(process_table());
            table.remove(&pid)
        };

        if let Some(child_arc) = child_arc {
            let mut child = lock_mutex(&child_arc);
            match child.wait() {
                Ok(status) => status.code().unwrap_or(-1) as i64,
                Err(_) => -1,
            }
        } else {
            -1
        }
    })
}

/// `sys_exit(code: i32) -> !`
#[unsafe(no_mangle)]
pub extern "C" fn sys_exit(code: i32) -> ! {
    std::process::exit(code);
}

// ============================================================================
// High-Level Process Standard Library Builtins (Matching Process.adesh)
// ============================================================================

/// `processSpawn(cmd_val: u64, args_val: u64, cwd_val: u64, env_val: u64, stdio_val: u64) -> u64`
///
/// The returned object's `handle` is an opaque monotonic runtime identifier;
/// `pid` is the operating-system process ID. High-level process operations
/// accept the opaque handle. The low-level `sys_spawn`/`sys_wait` ABI uses PIDs.
#[unsafe(no_mangle)]
pub extern "C" fn processSpawn(
    cmd_val: u64,
    args_val: u64,
    cwd_val: u64,
    _env_val: u64,
    _stdio_val: u64,
) -> u64 {
    crate::ffi_guard(|| {
        let cmd_str = arg_to_string(cmd_val);
        if cmd_str.is_empty() {
            return 0;
        }

        let mut cmd = Command::new(&cmd_str);

        if let Some(RuntimeValue::Array(args_arr)) = aot_get_value(args_val) {
            for arg in args_arr {
                cmd.arg(arg.as_string());
            }
        }

        let cwd_str = arg_to_string(cwd_val);
        if !cwd_str.is_empty() {
            cmd.current_dir(cwd_str);
        }

        cmd.stdin(Stdio::piped());
        cmd.stdout(Stdio::piped());
        cmd.stderr(Stdio::piped());

        match cmd.spawn() {
            Ok(child) => {
                let Some((handle, pid)) = register_managed_process(child) else {
                    return 0;
                };
                trace_process_spawn(handle, pid);

                let obj = make_empty_object();
                if obj == 0 {
                    terminate_managed_process(handle);
                    return 0;
                }
                if aot_set_field_str(obj, c"handle".as_ptr() as *const _, handle) == 0
                    || aot_set_field_str(obj, c"pid".as_ptr() as *const _, pid) == 0
                {
                    crate::aot_free_handle(obj);
                    terminate_managed_process(handle);
                    return 0;
                }
                // Bind process release to the result object handle so abandoning
                // the value (without wait/release) reaps the child — AOT parity
                // with interpreter `__owner` / ProcessOwnerGuard.
                register_object_resource_owner(obj, ObjectResourceOwner::process(handle));
                obj
            }
            Err(_) => 0,
        }
    })
}

/// `processWait(handle_id: u64) -> u64`
#[unsafe(no_mangle)]
pub extern "C" fn processWait(handle_id: u64) -> u64 {
    crate::ffi_guard(|| {
        // Interpreter parity: after a successful wait the live child is gone but
        // exit metadata remains until `processRelease` / owner drop.
        if let Some(code) = peek_exited_process(handle_id) {
            let obj = make_empty_object();
            aot_set_field_str(obj, c"code".as_ptr() as *const _, code as u64);
            aot_set_field_str(
                obj,
                c"success".as_ptr() as *const _,
                if code == 0 { 1 } else { 0 },
            );
            return obj;
        }

        let child_arc = {
            let mut table = lock_rw_write(managed_process_table());
            let removed = table.remove(&handle_id);
            set_active_process_count(table.len() as u64);
            removed
        };
        let code = if let Some(child_arc) = child_arc {
            let mut child = lock_mutex(&child_arc);
            // Capture pipes before wait drops the child. `processReadStdout`
            // runs after `wait`, matching the interpreter.
            let stdout = read_child_pipe(&mut child.stdout);
            let stderr = read_child_pipe(&mut child.stderr);
            remember_captured_stdio(handle_id, stdout, stderr);
            let wait_result = child.wait();
            drop(child);
            match wait_result {
                Ok(status) => {
                    let code = status.code().unwrap_or(-1) as i64;
                    remember_exited_process(handle_id, code);
                    trace_process_wait(handle_id, code);
                    code
                }
                Err(_) => {
                    // Preserve the only runtime handle if waiting failed so
                    // callers can retry rather than orphaning the child.
                    let mut table = lock_rw_write(managed_process_table());
                    table.entry(handle_id).or_insert(child_arc);
                    set_active_process_count(table.len() as u64);
                    -1
                }
            }
        } else {
            trace_process_stale(handle_id, "wait");
            -1
        };

        let obj = make_empty_object();
        aot_set_field_str(obj, c"code".as_ptr() as *const _, code as u64);
        aot_set_field_str(
            obj,
            c"success".as_ptr() as *const _,
            if code == 0 { 1 } else { 0 },
        );
        obj
    })
}

/// `processRelease(handle_id: u64) -> u64`
///
/// Abandon a high-level process handle. Removes the managed-table entry and
/// best-effort kills/reaps the child if it is still running. Safe and
/// idempotent for already-waited or unknown handles (returns 0).
#[unsafe(no_mangle)]
pub extern "C" fn processRelease(handle_id: u64) -> u64 {
    crate::ffi_guard(|| {
        if release_managed_process(handle_id) {
            1
        } else {
            0
        }
    })
}

/// `processWaitTimeout(handle_id: u64, timeout_ms: u64) -> u64`
#[unsafe(no_mangle)]
pub extern "C" fn processWaitTimeout(handle_id: u64, timeout_ms: u64) -> u64 {
    crate::ffi_guard(|| {
        let child_arc = { get_managed_process(handle_id) };

        if let Some(child_arc) = child_arc {
            let start = std::time::Instant::now();
            let timeout = Duration::from_millis(timeout_ms);
            loop {
                {
                    let mut child = lock_mutex(&child_arc);
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            let code = status.code().unwrap_or(-1) as i64;
                            {
                                let mut table = lock_rw_write(managed_process_table());
                                table.remove(&handle_id);
                                set_active_process_count(table.len() as u64);
                            }
                            remember_exited_process(handle_id, code);
                            trace_process_wait(handle_id, code);

                            let obj = make_empty_object();
                            aot_set_field_str(obj, c"code".as_ptr() as *const _, code as u64);
                            aot_set_field_str(
                                obj,
                                c"success".as_ptr() as *const _,
                                if code == 0 { 1 } else { 0 },
                            );
                            return obj;
                        }
                        Ok(None) => {}
                        Err(_) => break,
                    }
                }

                if start.elapsed() >= timeout {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        let obj = make_empty_object();
        aot_set_field_str(obj, c"code".as_ptr() as *const _, -2i64 as u64);
        aot_set_field_str(obj, c"success".as_ptr() as *const _, 0);
        obj
    })
}

/// `processTerminate(handle_id: u64) -> u64`
#[unsafe(no_mangle)]
pub extern "C" fn processTerminate(handle_id: u64) -> u64 {
    processKill(handle_id, 15)
}

/// `processKill(handle_id: u64, _sig_code: u64) -> u64`
#[unsafe(no_mangle)]
pub extern "C" fn processKill(handle_id: u64, _sig_code: u64) -> u64 {
    crate::ffi_guard(|| {
        let child_arc = get_managed_process(handle_id);

        if let Some(child_arc) = child_arc {
            let mut child = lock_mutex(&child_arc);
            let ok = child.kill().is_ok();
            trace_process_kill(handle_id, ok);
            if ok { 1 } else { 0 }
        } else {
            trace_process_kill(handle_id, false);
            trace_process_stale(handle_id, "kill");
            0
        }
    })
}

/// `processReadStdout(handle_id: u64) -> u64`
#[unsafe(no_mangle)]
pub extern "C" fn processReadStdout(handle_id: u64) -> u64 {
    crate::ffi_guard(|| {
        if let Some(text) = captured_stdout(handle_id) {
            return make_string_handle(text);
        }
        let child_arc = get_managed_process(handle_id);

        if let Some(child_arc) = child_arc {
            let mut child = lock_mutex(&child_arc);
            if let Some(ref mut stdout) = child.stdout {
                let mut out = String::new();
                if stdout.read_to_string(&mut out).is_ok() {
                    return make_string_handle(out);
                }
            }
        }
        make_string_handle(String::new())
    })
}

/// `processReadStderr(handle_id: u64) -> u64`
#[unsafe(no_mangle)]
pub extern "C" fn processReadStderr(handle_id: u64) -> u64 {
    crate::ffi_guard(|| {
        if let Some(text) = captured_stderr(handle_id) {
            return make_string_handle(text);
        }
        let child_arc = get_managed_process(handle_id);

        if let Some(child_arc) = child_arc {
            let mut child = lock_mutex(&child_arc);
            if let Some(ref mut stderr) = child.stderr {
                let mut out = String::new();
                if stderr.read_to_string(&mut out).is_ok() {
                    return make_string_handle(out);
                }
            }
        }
        make_string_handle(String::new())
    })
}

/// `processWriteStdin(handle_id: u64, data_val: u64) -> u64`
#[unsafe(no_mangle)]
pub extern "C" fn processWriteStdin(handle_id: u64, data_val: u64) -> u64 {
    crate::ffi_guard(|| {
        let child_arc = get_managed_process(handle_id);

        if let Some(child_arc) = child_arc {
            let mut child = lock_mutex(&child_arc);
            if let Some(ref mut stdin) = child.stdin {
                let bytes = extract_bytes_from_arg(data_val);
                if stdin.write_all(&bytes).is_ok() {
                    let _ = stdin.flush();
                    return bytes.len() as u64;
                }
            }
        }
        0
    })
}

/// `processWriteLine(handle_id: u64, line_val: u64) -> u64`
#[unsafe(no_mangle)]
pub extern "C" fn processWriteLine(handle_id: u64, line_val: u64) -> u64 {
    crate::ffi_guard(|| {
        let mut s = arg_to_string(line_val);
        s.push('\n');
        let str_val = make_string_handle(s);
        processWriteStdin(handle_id, str_val)
    })
}

/// `processReadLine(handle_id: u64) -> u64`
#[unsafe(no_mangle)]
pub extern "C" fn processReadLine(handle_id: u64) -> u64 {
    crate::ffi_guard(|| {
        let child_arc = get_managed_process(handle_id);

        if let Some(child_arc) = child_arc {
            let mut child = lock_mutex(&child_arc);
            if let Some(ref mut stdout) = child.stdout {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                if reader.read_line(&mut line).is_ok() {
                    return make_string_handle(line);
                }
            }
        }
        0
    })
}

/// `processReadBytes(handle_id: u64, count_val: u64) -> u64`
#[unsafe(no_mangle)]
pub extern "C" fn processReadBytes(handle_id: u64, count_val: u64) -> u64 {
    crate::ffi_guard(|| {
        let count = extract_usize_arg(count_val);
        let Some(mut buf) = try_alloc_zeroed(count) else {
            return 0;
        };
        let child_arc = get_managed_process(handle_id);

        if let Some(child_arc) = child_arc {
            let mut child = lock_mutex(&child_arc);
            if let Some(ref mut stdout) = child.stdout
                && let Ok(n) = stdout.read(&mut buf)
            {
                let arr: Vec<RuntimeValue> =
                    buf[..n].iter().map(|&b| RuntimeValue::U8(b)).collect();
                return aot_store_value(RuntimeValue::Array(arr.into()));
            }
        }
        0
    })
}

/// `processGetInfo(pid_val: u64) -> u64`
#[unsafe(no_mangle)]
pub extern "C" fn processGetInfo(pid_val: u64) -> u64 {
    crate::ffi_guard(|| {
        let pid = if pid_val == 0 {
            std::process::id() as i64
        } else {
            pid_val as i64
        };

        let obj = make_empty_object();
        aot_set_field_str(obj, c"pid".as_ptr() as *const _, pid as u64);
        aot_set_field_str(obj, c"parentId".as_ptr() as *const _, 0);
        aot_set_field_str(obj, c"cpuTime".as_ptr() as *const _, 0);
        aot_set_field_str(obj, c"memoryUsage".as_ptr() as *const _, 0);
        aot_set_field_str(obj, c"startTime".as_ptr() as *const _, 0);

        if let Ok(exe_path) = std::env::current_exe() {
            let exe_str = exe_path.to_string_lossy().to_string();
            let exe_val = make_string_handle(exe_str);
            aot_set_field_str(obj, c"executable".as_ptr() as *const _, exe_val);
        }

        obj
    })
}

#[cfg(test)]
mod process_handle_tests {
    use super::*;

    fn completed_child() -> Child {
        #[cfg(windows)]
        {
            Command::new("cmd.exe")
                .args(["/C", "exit", "0"])
                .spawn()
                .expect("spawn test child")
        }
        #[cfg(not(windows))]
        {
            Command::new("sh")
                .args(["-c", "exit 0"])
                .spawn()
                .expect("spawn test child")
        }
    }

    #[test]
    fn logical_process_handles_are_removed_after_wait_and_never_reused() {
        let (handle, pid) = register_managed_process(completed_child()).expect("register child");
        assert!(handle > 0);
        assert!(pid > 0);
        assert!(get_managed_process(handle).is_some());

        let result = processWait(handle);
        assert_ne!(result, 0);
        // Live child is retired; exit metadata remains until release (interp parity).
        assert!(get_managed_process(handle).is_none());
        assert!(peek_exited_process(handle).is_some());
        assert_eq!(processKill(handle, 9), 0);

        let next = allocate_process_handle().expect("next process handle");
        assert_ne!(handle, next, "a stale process handle must never be revived");
        assert_eq!(processRelease(handle), 1);
        assert!(peek_exited_process(handle).is_none());
    }

    #[test]
    fn process_wait_retains_exit_status_until_release_and_rejects_stale() {
        let (handle, _) = register_managed_process(completed_child()).expect("register");
        let status1 = processWait(handle);
        assert_ne!(status1, 0);
        let status2 = processWait(handle);
        assert_ne!(status2, 0, "second wait must return cached exit metadata");
        crate::aot_free_handle(status1);
        crate::aot_free_handle(status2);
        assert_eq!(processRelease(handle), 1);
        let stale = processWait(handle);
        assert_ne!(stale, 0);
        // Forged / released handle: success=false, code=-1
        let code = match crate::aot_get_value(stale) {
            Some(RuntimeValue::Object(o)) => match o.get("code") {
                Some(RuntimeValue::Int(c)) => *c,
                _ => panic!("expected code"),
            },
            _ => panic!("expected status object"),
        };
        assert_eq!(code, -1);
        crate::aot_free_handle(stale);
        assert_eq!(processRelease(999_999), 0, "forged handle must be stale");
    }

    #[test]
    fn high_level_spawn_returns_separate_opaque_handle_and_pid() {
        #[cfg(windows)]
        let (command, args) = (
            "cmd.exe",
            vec![
                RuntimeValue::String("/C".into()),
                RuntimeValue::String("exit 0".into()),
            ],
        );
        #[cfg(not(windows))]
        let (command, args) = (
            "sh",
            vec![
                RuntimeValue::String("-c".into()),
                RuntimeValue::String("exit 0".into()),
            ],
        );

        let command = aot_store_value(RuntimeValue::String(command.into()));
        let args = aot_store_value(RuntimeValue::Array(args.into()));
        let cwd = aot_store_value(RuntimeValue::String(String::new()));
        let spawned = processSpawn(command, args, cwd, 0, 0);
        assert_ne!(spawned, 0, "process spawn should return its result object");

        let process = aot_get_value(spawned).expect("spawn result object");
        let RuntimeValue::Object(process) = process else {
            panic!("spawn result must be an object");
        };
        let handle = match process.get("handle") {
            Some(RuntimeValue::Int(id)) if *id > 0 => *id as u64,
            other => panic!("expected positive logical handle, got {other:?}"),
        };
        let pid = match process.get("pid") {
            Some(RuntimeValue::Int(id)) if *id > 0 => *id as u64,
            other => panic!("expected positive OS PID, got {other:?}"),
        };

        assert!(get_managed_process(handle).is_some());
        let status = processWait(handle);
        assert_ne!(status, 0);
        assert!(get_managed_process(handle).is_none());

        // Release temporary ABI handles used by the test.
        crate::aot_free_handle(command);
        crate::aot_free_handle(args);
        crate::aot_free_handle(cwd);
        crate::aot_free_handle(spawned);
        crate::aot_free_handle(status);
        assert!(pid > 0);
    }

    #[test]
    fn process_handle_allocator_retires_at_overflow() {
        let counter = std::sync::atomic::AtomicU64::new(u64::MAX);
        assert_eq!(allocate_process_handle_from(&counter), None);
        assert_eq!(counter.load(Ordering::Relaxed), u64::MAX);
    }

    #[test]
    fn failed_result_construction_can_remove_and_reap_registered_child() {
        let (handle, _) = register_managed_process(completed_child()).expect("register child");
        assert!(get_managed_process(handle).is_some());
        terminate_managed_process(handle);
        assert!(get_managed_process(handle).is_none());
    }

    #[test]
    fn process_release_removes_abandoned_handle_and_is_idempotent() {
        let (handle, _) = register_managed_process(completed_child()).expect("register child");
        assert!(get_managed_process(handle).is_some());

        assert_eq!(processRelease(handle), 1);
        assert!(get_managed_process(handle).is_none());
        assert_eq!(processRelease(handle), 0);
        assert_eq!(processKill(handle, 9), 0);

        // Stale wait still returns a status object with a failure code; the
        // handle must not reappear in the managed table.
        let status = processWait(handle);
        assert_ne!(status, 0);
        assert!(get_managed_process(handle).is_none());
        crate::aot_free_handle(status);
    }

    #[test]
    fn fd_allocator_retires_at_overflow_without_wrapping() {
        let counter = AtomicI64::new(i64::MAX);
        assert_eq!(allocate_fd_from(&counter), None);
        assert_eq!(counter.load(Ordering::SeqCst), i64::MAX);

        let low = AtomicI64::new(2);
        assert_eq!(allocate_fd_from(&low), None);
        assert_eq!(low.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn shutdown_managed_io_resources_reaps_remaining_children() {
        let (handle, _) = register_managed_process(completed_child()).expect("register child");
        assert!(get_managed_process(handle).is_some());
        let (processes, _fds) = shutdown_managed_io_resources();
        assert!(processes >= 1);
        assert!(get_managed_process(handle).is_none());
    }

    #[test]
    fn file_owner_guard_closes_fd_on_drop_and_release_is_idempotent() {
        let dir = std::env::temp_dir().join(format!(
            "adesh-file-owner-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("owned.txt");
        std::fs::write(&path, b"hi").expect("seed file");

        let fd = {
            let guard =
                FileOwnerGuard::open(path.to_str().expect("utf8 path"), 0, 0).expect("open");
            let fd = guard.fd();
            assert!(fd >= 3);
            // Explicit release wins; Drop must not double-close unsafely.
            assert!(guard.release_now());
            assert!(!guard.release_now());
            assert_eq!(fileRelease(fd), 0);
            fd
        };
        assert_eq!(sys_close(fd), -1);

        let auto_fd = {
            let guard =
                FileOwnerGuard::open(path.to_str().expect("utf8 path"), 0, 0).expect("reopen");
            guard.fd()
        };
        // Guard dropped at end of block → FD closed.
        assert_eq!(sys_close(auto_fd), -1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
