//! Unified Cross-Platform Asynchronous I/O Reactor and AsyncRead/AsyncWrite traits.
//!
//! Platform implementations:
//! - **Linux**: Native `epoll` (`epoll_create1`, `epoll_ctl`, `epoll_wait`) + `eventfd` wakeup.
//! - **macOS**: Native `kqueue` (`kqueue`, `kevent`) + nonblocking wakeup pipe.
//! - **Windows**: Native IOCP (`CreateIoCompletionPort`, `GetQueuedCompletionStatus`,
//!   `PostQueuedCompletionStatus`) with WinSock nonblocking readiness notification.
//! - **WASM / Unsupported**: Explicitly reports `ErrorKind::Unsupported` — never pretends
//!   native OS readiness exists when host capabilities do not provide it.

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll, Waker};
use std::thread::{self, JoinHandle};

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
use crate::async_rt::diagnostics::{TraceEventKind, global_metrics};

/// Maximum single async I/O buffer slice size (16 MiB) for checked bounds safety.
pub const MAX_IO_BUFFER_LEN: usize = 16 * 1024 * 1024;

/// Platform Event Demultiplexer Kind (Phase 9 compatible).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventMuxKind {
    WindowsIocp,
    LinuxEpoll,
    MacosKqueue,
    PortablePolling,
    Epoll,
    Kqueue,
    Iocp,
}

impl EventMuxKind {
    pub fn current() -> Self {
        #[cfg(target_os = "windows")]
        return EventMuxKind::Iocp;
        #[cfg(target_os = "linux")]
        return EventMuxKind::Epoll;
        #[cfg(target_os = "macos")]
        return EventMuxKind::Kqueue;
        #[cfg(not(any(target_os = "windows", target_os = "linux", target_os = "macos")))]
        return EventMuxKind::PortablePolling;
    }

    pub fn for_current_platform() -> Self {
        Self::current()
    }
}

/// Bitmask of I/O readiness interests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interest(u8);

impl Interest {
    pub const READABLE: Self = Self(1 << 0);
    pub const WRITABLE: Self = Self(1 << 1);
    pub const BOTH: Self = Self(Self::READABLE.0 | Self::WRITABLE.0);

    pub fn is_readable(self) -> bool {
        (self.0 & Self::READABLE.0) != 0
    }

    pub fn is_writable(self) -> bool {
        (self.0 & Self::WRITABLE.0) != 0
    }
}

/// Raw OS handle/descriptor identifier registered with `IoReactor`.
#[cfg(unix)]
pub type RawIoHandle = std::os::unix::io::RawFd;

#[cfg(windows)]
pub type RawIoHandle = std::os::windows::io::RawSocket;

#[cfg(not(any(unix, windows)))]
pub type RawIoHandle = i64;

/// Token identifying a registered I/O source in `IoReactor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IoToken(pub u64);

struct IoSourceEntry {
    #[allow(dead_code)]
    raw: RawIoHandle,
    #[cfg(target_os = "macos")]
    interest: Interest,
    read_wakers: Vec<Waker>,
    write_wakers: Vec<Waker>,
    readable_ready: bool,
    writable_ready: bool,
}

/// Asynchronous byte-stream read trait.
pub trait AsyncRead {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>>;
}

/// Asynchronous byte-stream write trait.
pub trait AsyncWrite {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>>;

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>>;

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>>;
}

/// Extension methods providing ergonomic `.read()`, `.write()`, `.write_all()`, `.flush()` futures.
pub trait AsyncReadExt: AsyncRead + Unpin {
    fn read<'a>(&'a mut self, buf: &'a mut [u8]) -> ReadFuture<'a, Self>
    where
        Self: Sized,
    {
        ReadFuture { reader: self, buf }
    }
}

impl<T: AsyncRead + Unpin + ?Sized> AsyncReadExt for T {}

pub struct ReadFuture<'a, R: AsyncRead + Unpin + ?Sized> {
    reader: &'a mut R,
    buf: &'a mut [u8],
}

impl<R: AsyncRead + Unpin + ?Sized> Future for ReadFuture<'_, R> {
    type Output = io::Result<usize>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        Pin::new(&mut *this.reader).poll_read(cx, this.buf)
    }
}

pub trait AsyncWriteExt: AsyncWrite + Unpin {
    fn write<'a>(&'a mut self, buf: &'a [u8]) -> WriteFuture<'a, Self>
    where
        Self: Sized,
    {
        WriteFuture { writer: self, buf }
    }

    fn write_all<'a>(&'a mut self, buf: &'a [u8]) -> WriteAllFuture<'a, Self>
    where
        Self: Sized,
    {
        WriteAllFuture {
            writer: self,
            buf,
            pos: 0,
        }
    }

    fn flush(&mut self) -> FlushFuture<'_, Self>
    where
        Self: Sized,
    {
        FlushFuture { writer: self }
    }

    fn shutdown(&mut self) -> ShutdownFuture<'_, Self>
    where
        Self: Sized,
    {
        ShutdownFuture { writer: self }
    }
}

impl<T: AsyncWrite + Unpin + ?Sized> AsyncWriteExt for T {}

pub struct WriteFuture<'a, W: AsyncWrite + Unpin + ?Sized> {
    writer: &'a mut W,
    buf: &'a [u8],
}

impl<W: AsyncWrite + Unpin + ?Sized> Future for WriteFuture<'_, W> {
    type Output = io::Result<usize>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        Pin::new(&mut *this.writer).poll_write(cx, this.buf)
    }
}

pub struct WriteAllFuture<'a, W: AsyncWrite + Unpin + ?Sized> {
    writer: &'a mut W,
    buf: &'a [u8],
    pos: usize,
}

impl<W: AsyncWrite + Unpin + ?Sized> Future for WriteAllFuture<'_, W> {
    type Output = io::Result<()>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        while this.pos < this.buf.len() {
            match Pin::new(&mut *this.writer).poll_write(cx, &this.buf[this.pos..]) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
                Poll::Ready(Ok(0)) => {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "failed to write whole buffer",
                    )));
                }
                Poll::Ready(Ok(n)) => this.pos += n,
            }
        }
        Poll::Ready(Ok(()))
    }
}

pub struct FlushFuture<'a, W: AsyncWrite + Unpin + ?Sized> {
    writer: &'a mut W,
}

impl<W: AsyncWrite + Unpin + ?Sized> Future for FlushFuture<'_, W> {
    type Output = io::Result<()>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut *self.writer).poll_flush(cx)
    }
}

pub struct ShutdownFuture<'a, W: AsyncWrite + Unpin + ?Sized> {
    writer: &'a mut W,
}

impl<W: AsyncWrite + Unpin + ?Sized> Future for ShutdownFuture<'_, W> {
    type Output = io::Result<()>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut *self.writer).poll_shutdown(cx)
    }
}

// ===========================================================================
// Platform-Specific Reactor Drivers
// ===========================================================================

/// Cross-platform readiness/completion I/O reactor.
pub struct IoReactor {
    sources: Arc<Mutex<HashMap<u64, IoSourceEntry>>>,
    next_token: AtomicU64,
    shutdown: Arc<AtomicBool>,
    #[cfg(target_os = "linux")]
    epoll_fd: i32,
    #[cfg(target_os = "linux")]
    wake_fd: i32,
    #[cfg(target_os = "macos")]
    kq_fd: i32,
    #[cfg(target_os = "macos")]
    wake_write_fd: i32,
    #[cfg(target_os = "windows")]
    iocp_handle: isize,
    driver: Mutex<Option<JoinHandle<()>>>,
}

// ---------------------------------------------------------------------------
// Linux: epoll + eventfd
// ---------------------------------------------------------------------------
#[cfg(target_os = "linux")]
impl IoReactor {
    const WAKE_TOKEN: u64 = 0;

    pub fn new() -> io::Result<Self> {
        // SAFETY: `epoll_create1` with `EPOLL_CLOEXEC` has no pointer preconditions.
        let epoll_fd = unsafe { libc::epoll_create1(libc::EPOLL_CLOEXEC) };
        if epoll_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `eventfd` creates an independent kernel event file descriptor.
        let wake_fd = unsafe { libc::eventfd(0, libc::EFD_NONBLOCK | libc::EFD_CLOEXEC) };
        if wake_fd < 0 {
            let err = io::Error::last_os_error();
            unsafe { libc::close(epoll_fd) };
            return Err(err);
        }

        let mut wake_ev = libc::epoll_event {
            events: (libc::EPOLLIN | libc::EPOLLET) as u32,
            u64: Self::WAKE_TOKEN,
        };
        // SAFETY: `epoll_fd` and `wake_fd` are valid open descriptors; `wake_ev` is stack-initialized.
        let rc = unsafe { libc::epoll_ctl(epoll_fd, libc::EPOLL_CTL_ADD, wake_fd, &mut wake_ev) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(wake_fd);
                libc::close(epoll_fd);
            }
            return Err(err);
        }

        let sources: Arc<Mutex<HashMap<u64, IoSourceEntry>>> = Arc::new(Mutex::new(HashMap::new()));
        let shutdown = Arc::new(AtomicBool::new(false));

        let src_clone = sources.clone();
        let sd_clone = shutdown.clone();
        let driver = thread::Builder::new()
            .name("adesh-io-epoll".to_string())
            .spawn(move || linux_epoll_loop(epoll_fd, wake_fd, src_clone, sd_clone))
            .inspect_err(|_| unsafe {
                libc::close(wake_fd);
                libc::close(epoll_fd);
            })?;

        Ok(Self {
            sources,
            next_token: AtomicU64::new(1),
            shutdown,
            epoll_fd,
            wake_fd,
            driver: Mutex::new(Some(driver)),
        })
    }

    pub fn register(&self, raw: RawIoHandle, interest: Interest) -> io::Result<IoToken> {
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        {
            let mut map = self.sources.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(
                token,
                IoSourceEntry {
                    raw,
                    read_wakers: Vec::new(),
                    write_wakers: Vec::new(),
                    readable_ready: false,
                    writable_ready: false,
                },
            );
        }

        let mut events = (libc::EPOLLET | libc::EPOLLRDHUP) as u32;
        if interest.is_readable() {
            events |= libc::EPOLLIN as u32;
        }
        if interest.is_writable() {
            events |= libc::EPOLLOUT as u32;
        }
        let mut ev = libc::epoll_event { events, u64: token };
        // SAFETY: `self.epoll_fd` is open for the lifetime of `IoReactor`, and `raw` is owned by the caller.
        let rc = unsafe { libc::epoll_ctl(self.epoll_fd, libc::EPOLL_CTL_ADD, raw, &mut ev) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if let Ok(mut map) = self.sources.lock() {
                map.remove(&token);
            }
            return Err(err);
        }
        global_metrics().trace(token, 0, TraceEventKind::IoRegistered);
        Ok(IoToken(token))
    }

    pub fn deregister(&self, token: IoToken, raw: RawIoHandle) {
        // SAFETY: Removing a descriptor from epoll is safe even if already closed (returns EBADF/ENOENT, ignored).
        unsafe {
            let _ = libc::epoll_ctl(
                self.epoll_fd,
                libc::EPOLL_CTL_DEL,
                raw,
                std::ptr::null_mut(),
            );
        }
        let wakers = {
            let mut map = self.sources.lock().unwrap_or_else(|e| e.into_inner());
            map.remove(&token.0)
                .map(|e| (e.read_wakers, e.write_wakers))
        };
        if let Some((rw, ww)) = wakers {
            for w in rw.into_iter().chain(ww) {
                w.wake();
            }
        }
    }

    fn wake_driver(&self) {
        let val: u64 = 1;
        // SAFETY: Writing an 8-byte u64 counter increment to a valid eventfd.
        unsafe {
            let _ = libc::write(
                self.wake_fd,
                &val as *const u64 as *const libc::c_void,
                std::mem::size_of::<u64>(),
            );
        }
    }

    pub fn shutdown(&self) {
        if self.shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        self.wake_driver();
        if let Ok(mut drv) = self.driver.lock()
            && let Some(h) = drv.take()
        {
            let _ = h.join();
        }
        let wakers = {
            let mut map = self.sources.lock().unwrap_or_else(|e| e.into_inner());
            let drained: Vec<Waker> = map
                .drain()
                .flat_map(|(_, e)| e.read_wakers.into_iter().chain(e.write_wakers))
                .collect();
            drained
        };
        for w in wakers {
            w.wake();
        }
        // SAFETY: Driver thread has exited; closing `wake_fd` and `epoll_fd` exactly once.
        unsafe {
            libc::close(self.wake_fd);
            libc::close(self.epoll_fd);
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_epoll_loop(
    epoll_fd: i32,
    wake_fd: i32,
    sources: Arc<Mutex<HashMap<u64, IoSourceEntry>>>,
    shutdown: Arc<AtomicBool>,
) {
    let mut events = vec![libc::epoll_event { events: 0, u64: 0 }; 128];
    loop {
        // SAFETY: `events` buffer has capacity 128; `epoll_fd` remains open until this thread exits.
        let n =
            unsafe { libc::epoll_wait(epoll_fd, events.as_mut_ptr(), events.len() as i32, 250) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }

        let mut to_wake: Vec<Waker> = Vec::new();
        {
            let mut map = sources.lock().unwrap_or_else(|e| e.into_inner());
            for ev in &events[..n as usize] {
                let token = ev.u64;
                if token == IoReactor::WAKE_TOKEN {
                    let mut buf: u64 = 0;
                    // SAFETY: Draining the nonblocking eventfd counter.
                    unsafe {
                        let _ = libc::read(
                            wake_fd,
                            &mut buf as *mut u64 as *mut libc::c_void,
                            std::mem::size_of::<u64>(),
                        );
                    }
                    continue;
                }
                let ev_bits = ev.events;
                let readable = (ev_bits
                    & (libc::EPOLLIN | libc::EPOLLERR | libc::EPOLLHUP | libc::EPOLLRDHUP) as u32)
                    != 0;
                let writable =
                    (ev_bits & (libc::EPOLLOUT | libc::EPOLLERR | libc::EPOLLHUP) as u32) != 0;

                if let Some(entry) = map.get_mut(&token) {
                    if readable {
                        entry.readable_ready = true;
                        to_wake.append(&mut entry.read_wakers);
                    }
                    if writable {
                        entry.writable_ready = true;
                        to_wake.append(&mut entry.write_wakers);
                    }
                }
                global_metrics().trace(token, 0, TraceEventKind::IoReady);
            }
        }

        for w in to_wake {
            w.wake();
        }

        if shutdown.load(Ordering::Acquire) {
            break;
        }
    }
}

// ---------------------------------------------------------------------------
// macOS: kqueue + wake pipe
// ---------------------------------------------------------------------------
#[cfg(target_os = "macos")]
impl IoReactor {
    pub fn new() -> io::Result<Self> {
        // SAFETY: `kqueue()` takes no arguments and returns a new fd or -1.
        let kq_fd = unsafe { libc::kqueue() };
        if kq_fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut fds = [0i32; 2];
        // SAFETY: `fds` is a valid 2-element i32 array for `pipe`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
            let err = io::Error::last_os_error();
            unsafe { libc::close(kq_fd) };
            return Err(err);
        }
        let (wake_read_fd, wake_write_fd) = (fds[0], fds[1]);
        unsafe {
            libc::fcntl(wake_read_fd, libc::F_SETFL, libc::O_NONBLOCK);
            libc::fcntl(wake_write_fd, libc::F_SETFL, libc::O_NONBLOCK);
        }
        let wake_change = libc::kevent {
            ident: wake_read_fd as usize,
            filter: libc::EVFILT_READ,
            flags: libc::EV_ADD | libc::EV_CLEAR,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        // SAFETY: Registering `wake_read_fd` on open `kq_fd`.
        if unsafe {
            libc::kevent(
                kq_fd,
                &wake_change,
                1,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
            )
        } < 0
        {
            let err = io::Error::last_os_error();
            unsafe {
                libc::close(wake_read_fd);
                libc::close(wake_write_fd);
                libc::close(kq_fd);
            }
            return Err(err);
        }

        let sources: Arc<Mutex<HashMap<u64, IoSourceEntry>>> = Arc::new(Mutex::new(HashMap::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let src_clone = sources.clone();
        let sd_clone = shutdown.clone();
        let driver = thread::Builder::new()
            .name("adesh-io-kqueue".to_string())
            .spawn(move || macos_kqueue_loop(kq_fd, wake_read_fd, src_clone, sd_clone))
            .inspect_err(|_| unsafe {
                libc::close(wake_read_fd);
                libc::close(wake_write_fd);
                libc::close(kq_fd);
            })?;

        Ok(Self {
            sources,
            next_token: AtomicU64::new(1),
            shutdown,
            kq_fd,
            wake_write_fd,
            driver: Mutex::new(Some(driver)),
        })
    }

    pub fn register(&self, raw: RawIoHandle, interest: Interest) -> io::Result<IoToken> {
        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        {
            let mut map = self.sources.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(
                token,
                IoSourceEntry {
                    raw,
                    interest,
                    read_wakers: Vec::new(),
                    write_wakers: Vec::new(),
                    readable_ready: false,
                    writable_ready: false,
                },
            );
        }

        let mut changes = Vec::with_capacity(2);
        if interest.is_readable() {
            changes.push(libc::kevent {
                ident: raw as usize,
                filter: libc::EVFILT_READ,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: 0,
                data: 0,
                udata: token as *mut libc::c_void,
            });
        }
        if interest.is_writable() {
            changes.push(libc::kevent {
                ident: raw as usize,
                filter: libc::EVFILT_WRITE,
                flags: libc::EV_ADD | libc::EV_CLEAR,
                fflags: 0,
                data: 0,
                udata: token as *mut libc::c_void,
            });
        }
        // SAFETY: `self.kq_fd` is valid and `changes` holds properly initialized `kevent` structs.
        if !changes.is_empty()
            && unsafe {
                libc::kevent(
                    self.kq_fd,
                    changes.as_ptr(),
                    changes.len() as i32,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                )
            } < 0
        {
            let err = io::Error::last_os_error();
            if let Ok(mut map) = self.sources.lock() {
                map.remove(&token);
            }
            return Err(err);
        }
        global_metrics().trace(token, 0, TraceEventKind::IoRegistered);
        Ok(IoToken(token))
    }

    pub fn deregister(&self, token: IoToken, raw: RawIoHandle) {
        let removed = {
            let mut map = self.sources.lock().unwrap_or_else(|e| e.into_inner());
            map.remove(&token.0)
        };
        let interest = removed
            .as_ref()
            .map(|e| e.interest)
            .unwrap_or(Interest::BOTH);
        // Delete each registered filter individually so ENOENT on one does not
        // prevent deleting the other.
        for (enabled, filter) in [
            (interest.is_readable(), libc::EVFILT_READ),
            (interest.is_writable(), libc::EVFILT_WRITE),
        ] {
            if !enabled {
                continue;
            }
            let change = libc::kevent {
                ident: raw as usize,
                filter,
                flags: libc::EV_DELETE,
                fflags: 0,
                data: 0,
                udata: std::ptr::null_mut(),
            };
            // SAFETY: Deleting registered filter on `kq_fd`; errors on already-closed fds are ignored.
            unsafe {
                let _ = libc::kevent(
                    self.kq_fd,
                    &change,
                    1,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                );
            }
        }
        if let Some(entry) = removed {
            for w in entry.read_wakers.into_iter().chain(entry.write_wakers) {
                w.wake();
            }
        }
    }

    pub fn shutdown(&self) {
        if self.shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        let b: u8 = 1;
        unsafe {
            let _ = libc::write(
                self.wake_write_fd,
                &b as *const u8 as *const libc::c_void,
                1,
            );
        }
        if let Ok(mut drv) = self.driver.lock()
            && let Some(h) = drv.take()
        {
            let _ = h.join();
        }
        let remaining: Vec<Waker> = {
            let mut map = self.sources.lock().unwrap_or_else(|e| e.into_inner());
            map.drain()
                .flat_map(|(_, e)| e.read_wakers.into_iter().chain(e.write_wakers))
                .collect()
        };
        for w in remaining {
            w.wake();
        }
        unsafe {
            libc::close(self.wake_write_fd);
            libc::close(self.kq_fd);
        }
    }
}

#[cfg(target_os = "macos")]
fn macos_kqueue_loop(
    kq_fd: i32,
    wake_read_fd: i32,
    sources: Arc<Mutex<HashMap<u64, IoSourceEntry>>>,
    shutdown: Arc<AtomicBool>,
) {
    let mut events = vec![
        libc::kevent {
            ident: 0,
            filter: 0,
            flags: 0,
            fflags: 0,
            data: 0,
            udata: std::ptr::null_mut(),
        };
        128
    ];
    let ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 250_000_000,
    };
    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }
        // SAFETY: `events` buffer has capacity 128; `kq_fd` stays open until this thread exits.
        let n = unsafe {
            libc::kevent(
                kq_fd,
                std::ptr::null(),
                0,
                events.as_mut_ptr(),
                events.len() as i32,
                &ts,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            break;
        }
        let mut to_wake = Vec::new();
        {
            let mut map = sources.lock().unwrap_or_else(|e| e.into_inner());
            for ev in &events[..n as usize] {
                if ev.udata.is_null() {
                    let mut buf = [0u8; 16];
                    unsafe {
                        let _ = libc::read(
                            wake_read_fd,
                            buf.as_mut_ptr() as *mut libc::c_void,
                            buf.len(),
                        );
                    }
                    continue;
                }
                let token = ev.udata as u64;
                if let Some(entry) = map.get_mut(&token) {
                    let is_err = (ev.flags & libc::EV_ERROR) != 0;
                    if is_err || ev.filter == libc::EVFILT_READ {
                        entry.readable_ready = true;
                        to_wake.append(&mut entry.read_wakers);
                    }
                    if is_err || ev.filter == libc::EVFILT_WRITE {
                        entry.writable_ready = true;
                        to_wake.append(&mut entry.write_wakers);
                    }
                    global_metrics().trace(token, 0, TraceEventKind::IoReady);
                }
            }
        }
        for w in to_wake {
            w.wake();
        }
        if shutdown.load(Ordering::Acquire) {
            break;
        }
    }
    unsafe {
        libc::close(wake_read_fd);
    }
}

// ---------------------------------------------------------------------------
// Windows: IOCP + WinSock nonblocking readiness poller
// ---------------------------------------------------------------------------
#[cfg(target_os = "windows")]
impl IoReactor {
    pub fn new() -> io::Result<Self> {
        use std::sync::Once;
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Networking::WinSock::{WSADATA, WSAStartup};
        use windows_sys::Win32::System::IO::CreateIoCompletionPort;

        static WINSOCK_INIT: Once = Once::new();
        WINSOCK_INIT.call_once(|| {
            // SAFETY: `WSADATA` is zero-initialized and populated by `WSAStartup`.
            let mut data: WSADATA = unsafe { std::mem::zeroed() };
            let _ = unsafe { WSAStartup(0x0202, &mut data) };
        });

        // SAFETY: Creating a standalone Windows I/O Completion Port with `INVALID_HANDLE_VALUE`.
        let iocp = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, 0, 0, 0) };
        if iocp == 0 {
            return Err(io::Error::last_os_error());
        }

        let sources: Arc<Mutex<HashMap<u64, IoSourceEntry>>> = Arc::new(Mutex::new(HashMap::new()));
        let shutdown = Arc::new(AtomicBool::new(false));
        let src_clone = sources.clone();
        let sd_clone = shutdown.clone();
        let driver = thread::Builder::new()
            .name("adesh-io-iocp".to_string())
            .spawn(move || windows_iocp_loop(iocp, src_clone, sd_clone))
            .inspect_err(|_| {
                unsafe { CloseHandle(iocp) };
            })?;

        Ok(Self {
            sources,
            next_token: AtomicU64::new(1),
            shutdown,
            iocp_handle: iocp,
            driver: Mutex::new(Some(driver)),
        })
    }

    pub fn register(&self, raw: RawIoHandle, _interest: Interest) -> io::Result<IoToken> {
        use windows_sys::Win32::Networking::WinSock::{
            INVALID_SOCKET, SO_TYPE, SOL_SOCKET, WSAGetLastError, getsockopt,
        };
        use windows_sys::Win32::System::IO::PostQueuedCompletionStatus;

        if raw == INVALID_SOCKET as RawIoHandle {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid Windows socket handle",
            ));
        }
        let mut sock_type: i32 = 0;
        let mut opt_len: i32 = std::mem::size_of::<i32>() as i32;
        // SAFETY: `sock_type` and `opt_len` point to valid stack integers.
        let rc = unsafe {
            getsockopt(
                raw as usize,
                SOL_SOCKET,
                SO_TYPE,
                &mut sock_type as *mut i32 as *mut u8,
                &mut opt_len,
            )
        };
        if rc != 0 {
            let err = unsafe { WSAGetLastError() };
            return Err(io::Error::from_raw_os_error(err));
        }

        let token = self.next_token.fetch_add(1, Ordering::Relaxed);
        {
            let mut map = self.sources.lock().unwrap_or_else(|e| e.into_inner());
            map.insert(
                token,
                IoSourceEntry {
                    raw,
                    read_wakers: Vec::new(),
                    write_wakers: Vec::new(),
                    readable_ready: false,
                    writable_ready: false,
                },
            );
        }
        // Wake the IOCP driver so newly registered sockets are picked up immediately.
        // SAFETY: `self.iocp_handle` is a valid IOCP handle created in `new()`.
        unsafe {
            let _ = PostQueuedCompletionStatus(self.iocp_handle, 0, 0, std::ptr::null());
        }
        global_metrics().trace(token, 0, TraceEventKind::IoRegistered);
        Ok(IoToken(token))
    }

    pub fn deregister(&self, token: IoToken, _raw: RawIoHandle) {
        if let Ok(mut map) = self.sources.lock()
            && let Some(entry) = map.remove(&token.0)
        {
            for w in entry.read_wakers.into_iter().chain(entry.write_wakers) {
                w.wake();
            }
        }
    }

    fn wake_driver_windows(&self) {
        use windows_sys::Win32::System::IO::PostQueuedCompletionStatus;
        // SAFETY: `self.iocp_handle` remains open until `shutdown()`.
        unsafe {
            let _ = PostQueuedCompletionStatus(self.iocp_handle, 0, 0, std::ptr::null());
        }
    }

    pub fn shutdown(&self) {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::IO::PostQueuedCompletionStatus;

        if self.shutdown.swap(true, Ordering::AcqRel) {
            return;
        }
        unsafe {
            let _ = PostQueuedCompletionStatus(self.iocp_handle, 0, usize::MAX, std::ptr::null());
        }
        if let Ok(mut drv) = self.driver.lock()
            && let Some(h) = drv.take()
        {
            let _ = h.join();
        }
        let remaining: Vec<Waker> = {
            let mut map = self.sources.lock().unwrap_or_else(|e| e.into_inner());
            map.drain()
                .flat_map(|(_, e)| e.read_wakers.into_iter().chain(e.write_wakers))
                .collect()
        };
        for w in remaining {
            w.wake();
        }
        unsafe {
            CloseHandle(self.iocp_handle);
        }
    }

    /// Expose the raw Windows IOCP handle for overlapped completion registration & tests.
    pub fn raw_iocp_handle(&self) -> isize {
        self.iocp_handle
    }

    /// Post an IOCP overlapped operation whose buffer remains pinned and alive
    /// until `GetQueuedCompletionStatus` dequeues the `OVERLAPPED` pointer,
    /// even if the caller cancels the handle early.
    pub fn post_overlapped_op(&self, buf: Vec<u8>) -> io::Result<Arc<IocpOverlappedOp>> {
        use windows_sys::Win32::System::IO::PostQueuedCompletionStatus;

        let op = Arc::new(IocpOverlappedOp {
            overlapped: std::cell::UnsafeCell::new(unsafe { std::mem::zeroed() }),
            buffer: std::sync::Mutex::new(Some(buf)),
            completed: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            waker: Mutex::new(None),
        });
        // Retain one strong Arc ref across the OS/IOCP boundary until dequeued.
        let raw_arc = Arc::into_raw(op.clone());
        let ov_ptr = unsafe { (*op.overlapped.get()).Internal };
        let _ = ov_ptr;
        let overlapped_ptr = op.overlapped.get();
        // SAFETY: `raw_arc` is transferred into `completion_key = raw_arc as usize`,
        // and reconstructed by `windows_iocp_loop` on `GetQueuedCompletionStatus`.
        let ok = unsafe {
            PostQueuedCompletionStatus(self.iocp_handle, 0, raw_arc as usize, overlapped_ptr)
        };
        if ok == 0 {
            // Reclaim the leaked Arc ref on failure.
            unsafe { drop(Arc::from_raw(raw_arc)) };
            return Err(io::Error::last_os_error());
        }
        Ok(op)
    }
}

/// Heap-owned IOCP overlapped state whose buffer is only released upon IOCP completion.
#[cfg(target_os = "windows")]
pub struct IocpOverlappedOp {
    overlapped: std::cell::UnsafeCell<windows_sys::Win32::System::IO::OVERLAPPED>,
    buffer: Mutex<Option<Vec<u8>>>,
    completed: AtomicBool,
    cancelled: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

#[cfg(target_os = "windows")]
// SAFETY: `overlapped` is only mutated before submission or exclusively inside the IOCP completion dequeue.
unsafe impl Send for IocpOverlappedOp {}
#[cfg(target_os = "windows")]
unsafe impl Sync for IocpOverlappedOp {}

#[cfg(target_os = "windows")]
impl IocpOverlappedOp {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_completed(&self) -> bool {
        self.completed.load(Ordering::Acquire)
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    pub fn has_buffer_alive(&self) -> bool {
        self.buffer
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    }

    pub fn set_waker(&self, waker: &Waker) {
        if self.completed.load(Ordering::Acquire) {
            waker.wake_by_ref();
            return;
        }
        let mut g = self.waker.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(waker.clone());
        if self.completed.load(Ordering::Acquire)
            && let Some(w) = g.take()
        {
            w.wake();
        }
    }
}

#[cfg(target_os = "windows")]
fn dispatch_iocp_completion(
    key: usize,
    overlapped: *mut windows_sys::Win32::System::IO::OVERLAPPED,
) -> bool {
    if key == usize::MAX {
        return true;
    }
    if key != 0 && !overlapped.is_null() {
        // SAFETY: `key` was produced by `Arc::into_raw` in `post_overlapped_op`.
        let op: Arc<IocpOverlappedOp> = unsafe { Arc::from_raw(key as *const IocpOverlappedOp) };
        if let Ok(mut buf_guard) = op.buffer.lock() {
            // Release the buffer only now that IOCP has completed/dequeued the op.
            let _ = buf_guard.take();
        }
        op.completed.store(true, Ordering::Release);
        if let Ok(mut wg) = op.waker.lock()
            && let Some(w) = wg.take()
        {
            w.wake();
        }
    }
    false
}

#[cfg(target_os = "windows")]
fn windows_iocp_loop(
    iocp: isize,
    sources: Arc<Mutex<HashMap<u64, IoSourceEntry>>>,
    shutdown: Arc<AtomicBool>,
) {
    use windows_sys::Win32::Networking::WinSock::{
        POLLERR, POLLHUP, POLLNVAL, POLLRDNORM, POLLWRNORM, WSAPOLLFD, WSAPoll,
    };
    use windows_sys::Win32::System::IO::GetQueuedCompletionStatus;

    let error_mask = (POLLERR | POLLHUP | POLLNVAL) as i16;

    loop {
        if shutdown.load(Ordering::Acquire) {
            break;
        }

        // Snapshot registered sockets with active waiters for nonblocking readiness poll.
        let poll_fds: Vec<(u64, WSAPOLLFD)> = {
            let map = sources.lock().unwrap_or_else(|e| e.into_inner());
            let mut fds = Vec::new();
            for (&tok, entry) in map.iter() {
                let mut ev: i16 = 0;
                if !entry.read_wakers.is_empty() {
                    ev |= POLLRDNORM as i16;
                }
                if !entry.write_wakers.is_empty() {
                    ev |= POLLWRNORM as i16;
                }
                if ev != 0 {
                    fds.push((
                        tok,
                        WSAPOLLFD {
                            fd: entry.raw as usize,
                            events: ev,
                            revents: 0,
                        },
                    ));
                }
            }
            fds
        };

        if poll_fds.is_empty() {
            let mut bytes = 0u32;
            let mut key = 0usize;
            let mut overlapped = std::ptr::null_mut();
            // SAFETY: Valid IOCP handle; waits up to 25ms or until posted wakeup.
            let ok = unsafe {
                GetQueuedCompletionStatus(iocp, &mut bytes, &mut key, &mut overlapped, 25)
            };
            if ok != 0 && dispatch_iocp_completion(key, overlapped) {
                break;
            }
            continue;
        }

        // Drain any queued wakeups non-blockingly so IOCP queue does not accumulate.
        loop {
            let mut bytes = 0u32;
            let mut key = 0usize;
            let mut overlapped = std::ptr::null_mut();
            let ok = unsafe {
                GetQueuedCompletionStatus(iocp, &mut bytes, &mut key, &mut overlapped, 0)
            };
            if ok == 0 {
                break;
            }
            if dispatch_iocp_completion(key, overlapped) {
                return;
            }
        }

        let mut raw_fds: Vec<WSAPOLLFD> = poll_fds.iter().map(|(_, p)| *p).collect();
        // SAFETY: `raw_fds` is a contiguous initialized array of `WSAPOLLFD`.
        let ready = unsafe { WSAPoll(raw_fds.as_mut_ptr(), raw_fds.len() as u32, 10) };

        let mut to_wake = Vec::new();
        if ready > 0 {
            let mut map = sources.lock().unwrap_or_else(|e| e.into_inner());
            for (i, pfd) in raw_fds.iter().enumerate() {
                if pfd.revents == 0 {
                    continue;
                }
                let tok = poll_fds[i].0;
                if let Some(entry) = map.get_mut(&tok) {
                    let is_err = (pfd.revents & error_mask) != 0;
                    if (pfd.revents & (POLLRDNORM as i16)) != 0 || is_err {
                        entry.readable_ready = true;
                        to_wake.append(&mut entry.read_wakers);
                    }
                    if (pfd.revents & (POLLWRNORM as i16)) != 0 || is_err {
                        entry.writable_ready = true;
                        to_wake.append(&mut entry.write_wakers);
                    }
                    global_metrics().trace(tok, 0, TraceEventKind::IoReady);
                }
            }
        } else if ready < 0 {
            // One stale/closed socket in the batch can cause `WSAPoll` to fail
            // with `WSAENOTSOCK`. Probe each still-registered socket individually
            // so healthy sockets are never starved and closed ones wake cleanly.
            for (tok, mut single) in poll_fds {
                let still_registered = {
                    let map = sources.lock().unwrap_or_else(|e| e.into_inner());
                    map.contains_key(&tok)
                };
                if !still_registered {
                    continue;
                }
                let rc = unsafe { WSAPoll(&mut single, 1, 0) };
                if rc < 0 || single.revents != 0 {
                    let mut map = sources.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(entry) = map.get_mut(&tok) {
                        if rc < 0 || (single.revents & ((POLLRDNORM as i16) | error_mask)) != 0 {
                            entry.readable_ready = true;
                            to_wake.append(&mut entry.read_wakers);
                        }
                        if rc < 0 || (single.revents & ((POLLWRNORM as i16) | error_mask)) != 0 {
                            entry.writable_ready = true;
                            to_wake.append(&mut entry.write_wakers);
                        }
                    }
                }
            }
        }
        for w in to_wake {
            w.wake();
        }
    }
}

// ---------------------------------------------------------------------------
// WASM / Unsupported Platforms
// ---------------------------------------------------------------------------
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
impl IoReactor {
    pub fn new() -> io::Result<Self> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "native OS async I/O reactor is not supported on this platform",
        ))
    }

    pub fn register(&self, _raw: RawIoHandle, _interest: Interest) -> io::Result<IoToken> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "native OS async I/O reactor is not supported on this platform",
        ))
    }

    pub fn deregister(&self, _token: IoToken, _raw: RawIoHandle) {}

    pub fn shutdown(&self) {}
}

// ---------------------------------------------------------------------------
// Shared Reactor Waker Registration Helpers
// ---------------------------------------------------------------------------
impl IoReactor {
    /// Returns true once `shutdown()` has been initiated on this reactor.
    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(Ordering::Acquire)
    }

    /// Register a waker to be notified when `token` becomes readable.
    pub fn register_read_waker(&self, token: IoToken, waker: &Waker) {
        let mut wake_now = false;
        let mut notify_driver = false;
        if let Ok(mut map) = self.sources.lock()
            && let Some(entry) = map.get_mut(&token.0)
        {
            if entry.readable_ready {
                entry.readable_ready = false;
                wake_now = true;
            } else {
                notify_driver = entry.read_wakers.is_empty();
                if !entry.read_wakers.iter().any(|w| w.will_wake(waker)) {
                    entry.read_wakers.push(waker.clone());
                }
            }
        }
        if wake_now {
            waker.wake_by_ref();
        } else if notify_driver {
            #[cfg(target_os = "windows")]
            self.wake_driver_windows();
        }
    }

    /// Register a waker to be notified when `token` becomes writable.
    pub fn register_write_waker(&self, token: IoToken, waker: &Waker) {
        let mut wake_now = false;
        let mut notify_driver = false;
        if let Ok(mut map) = self.sources.lock()
            && let Some(entry) = map.get_mut(&token.0)
        {
            if entry.writable_ready {
                entry.writable_ready = false;
                wake_now = true;
            } else {
                notify_driver = entry.write_wakers.is_empty();
                if !entry.write_wakers.iter().any(|w| w.will_wake(waker)) {
                    entry.write_wakers.push(waker.clone());
                }
            }
        }
        if wake_now {
            waker.wake_by_ref();
        } else if notify_driver {
            #[cfg(target_os = "windows")]
            self.wake_driver_windows();
        }
    }

    /// Clear cached readable readiness flag before calling a nonblocking OS read.
    pub fn clear_readable(&self, token: IoToken) {
        if let Ok(mut map) = self.sources.lock()
            && let Some(entry) = map.get_mut(&token.0)
        {
            entry.readable_ready = false;
        }
    }

    /// Clear cached writable readiness flag before calling a nonblocking OS write.
    pub fn clear_writable(&self, token: IoToken) {
        if let Ok(mut map) = self.sources.lock()
            && let Some(entry) = map.get_mut(&token.0)
        {
            entry.writable_ready = false;
        }
    }
}

impl Drop for IoReactor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Process-wide singleton `IoReactor`.
pub fn global_io_reactor() -> io::Result<&'static IoReactor> {
    static REACTOR: OnceLock<Result<IoReactor, String>> = OnceLock::new();
    match REACTOR.get_or_init(|| IoReactor::new().map_err(|e| e.to_string())) {
        Ok(r) => Ok(r),
        Err(msg) => Err(io::Error::new(io::ErrorKind::Unsupported, msg.clone())),
    }
}
