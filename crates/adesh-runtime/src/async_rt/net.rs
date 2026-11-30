//! Native Asynchronous Networking (`AsyncTcpListener`, `AsyncTcpStream`, `AsyncUdpSocket`).
//!
//! Built directly on nonblocking OS sockets registered with `IoReactor`
//! (Linux `epoll`, macOS `kqueue`, Windows `IOCP` + `WSAPoll`) — zero Tokio dependency,
//! zero busy-polling, zero blocking of async executor workers.

use std::future::Future;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use crate::async_rt::diagnostics::global_metrics;
use crate::async_rt::io::{
    AsyncRead, AsyncWrite, Interest, IoReactor, IoToken, MAX_IO_BUFFER_LEN, RawIoHandle,
    global_io_reactor,
};
use crate::async_rt::timer::timeout;

#[cfg(unix)]
fn raw_handle_tcp_listener(s: &TcpListener) -> RawIoHandle {
    use std::os::unix::io::AsRawFd;
    s.as_raw_fd()
}

#[cfg(windows)]
fn raw_handle_tcp_listener(s: &TcpListener) -> RawIoHandle {
    use std::os::windows::io::AsRawSocket;
    s.as_raw_socket()
}

#[cfg(unix)]
fn raw_handle_tcp_stream(s: &TcpStream) -> RawIoHandle {
    use std::os::unix::io::AsRawFd;
    s.as_raw_fd()
}

#[cfg(windows)]
fn raw_handle_tcp_stream(s: &TcpStream) -> RawIoHandle {
    use std::os::windows::io::AsRawSocket;
    s.as_raw_socket()
}

#[cfg(unix)]
fn raw_handle_udp(s: &UdpSocket) -> RawIoHandle {
    use std::os::unix::io::AsRawFd;
    s.as_raw_fd()
}

#[cfg(windows)]
fn raw_handle_udp(s: &UdpSocket) -> RawIoHandle {
    use std::os::windows::io::AsRawSocket;
    s.as_raw_socket()
}

/// Nonblocking asynchronous TCP listener backed by the OS I/O reactor.
pub struct AsyncTcpListener {
    inner: TcpListener,
    token: IoToken,
    reactor: &'static IoReactor,
}

impl AsyncTcpListener {
    /// Bind a new nonblocking TCP listener to `addr`.
    pub fn bind<A: ToSocketAddrs>(addr: A) -> io::Result<Self> {
        let reactor = global_io_reactor()?;
        Self::bind_on(addr, reactor)
    }

    /// Bind a new nonblocking TCP listener to `addr` registered on a specific reactor.
    pub fn bind_on<A: ToSocketAddrs>(addr: A, reactor: &'static IoReactor) -> io::Result<Self> {
        let inner = TcpListener::bind(addr)?;
        inner.set_nonblocking(true)?;
        let token = reactor.register(raw_handle_tcp_listener(&inner), Interest::READABLE)?;
        Ok(Self {
            inner,
            token,
            reactor,
        })
    }

    /// Wrap an existing `std::net::TcpListener` registered on a specific reactor.
    pub fn from_std_on(inner: TcpListener, reactor: &'static IoReactor) -> io::Result<Self> {
        inner.set_nonblocking(true)?;
        let token = reactor.register(raw_handle_tcp_listener(&inner), Interest::READABLE)?;
        Ok(Self {
            inner,
            token,
            reactor,
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    /// Asynchronously accept an incoming TCP connection.
    pub fn accept(&self) -> AcceptFuture<'_> {
        AcceptFuture { listener: self }
    }

    /// Poll for an incoming connection.
    pub fn poll_accept(
        &self,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<(AsyncTcpStream, SocketAddr)>> {
        loop {
            self.reactor.clear_readable(self.token);
            match self.inner.accept() {
                Ok((stream, addr)) => {
                    global_metrics()
                        .io_ops
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    match AsyncTcpStream::from_std_on(stream, self.reactor) {
                        Ok(async_stream) => return Poll::Ready(Ok((async_stream, addr))),
                        Err(e) => return Poll::Ready(Err(e)),
                    }
                }
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if self.reactor.is_shutdown() {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "I/O reactor is shut down",
                        )));
                    }
                    self.reactor.register_read_waker(self.token, cx.waker());
                    return Poll::Pending;
                }
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}

impl Drop for AsyncTcpListener {
    fn drop(&mut self) {
        self.reactor
            .deregister(self.token, raw_handle_tcp_listener(&self.inner));
    }
}

pub struct AcceptFuture<'a> {
    listener: &'a AsyncTcpListener,
}

impl Future for AcceptFuture<'_> {
    type Output = io::Result<(AsyncTcpStream, SocketAddr)>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.listener.poll_accept(cx)
    }
}

/// Nonblocking asynchronous TCP stream registered with `IoReactor`.
pub struct AsyncTcpStream {
    inner: TcpStream,
    token: IoToken,
    reactor: &'static IoReactor,
}

impl AsyncTcpStream {
    /// Wrap an existing `std::net::TcpStream` into a nonblocking reactor-registered stream.
    pub fn from_std(stream: TcpStream) -> io::Result<Self> {
        let reactor = global_io_reactor()?;
        Self::from_std_on(stream, reactor)
    }

    /// Wrap an existing `std::net::TcpStream` registered on a specific reactor.
    pub fn from_std_on(stream: TcpStream, reactor: &'static IoReactor) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        let token = reactor.register(raw_handle_tcp_stream(&stream), Interest::BOTH)?;
        Ok(Self {
            inner: stream,
            token,
            reactor,
        })
    }

    /// Asynchronously establish a TCP connection to `addr` without blocking the executor worker.
    pub async fn connect(addr: SocketAddr) -> io::Result<Self> {
        // Initiate nonblocking connect through platform socket or fallback to blocking pool.
        let reactor = global_io_reactor()?;
        let stream = crate::async_rt::executor::global_runtime()
            .spawn_blocking(move || TcpStream::connect(addr))
            .map_err(|_| io::Error::other("blocking pool unavailable"))?
            .await
            .map_err(|e| io::Error::other(e.to_string()))??;
        stream.set_nonblocking(true)?;
        let token = reactor.register(raw_handle_tcp_stream(&stream), Interest::BOTH)?;
        global_metrics()
            .io_ops
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(Self {
            inner: stream,
            token,
            reactor,
        })
    }

    /// Connect with a monotonic timeout.
    pub async fn connect_timeout(addr: SocketAddr, dur: Duration) -> io::Result<Self> {
        match timeout(dur, Self::connect(addr)).await {
            Ok(res) => res,
            Err(_) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "TCP connect timed out",
            )),
        }
    }

    pub fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.inner.peer_addr()
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    pub fn shutdown_both(&self) -> io::Result<()> {
        self.inner.shutdown(Shutdown::Both)
    }

    pub fn shutdown_write(&self) -> io::Result<()> {
        self.inner.shutdown(Shutdown::Write)
    }

    pub fn inner_ref(&self) -> &TcpStream {
        &self.inner
    }
}

impl AsyncRead for AsyncTcpStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let capped = buf.len().min(MAX_IO_BUFFER_LEN);
        let slice = &mut buf[..capped];
        loop {
            self.reactor.clear_readable(self.token);
            match (&self.inner).read(slice) {
                Ok(n) => {
                    global_metrics()
                        .io_ops
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return Poll::Ready(Ok(n));
                }
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if self.reactor.is_shutdown() {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "I/O reactor is shut down",
                        )));
                    }
                    self.reactor.register_read_waker(self.token, cx.waker());
                    return Poll::Pending;
                }
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}

impl AsyncWrite for AsyncTcpStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let capped = buf.len().min(MAX_IO_BUFFER_LEN);
        let slice = &buf[..capped];
        loop {
            self.reactor.clear_writable(self.token);
            match (&self.inner).write(slice) {
                Ok(n) => {
                    global_metrics()
                        .io_ops
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return Poll::Ready(Ok(n));
                }
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if self.reactor.is_shutdown() {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "I/O reactor is shut down",
                        )));
                    }
                    self.reactor.register_write_waker(self.token, cx.waker());
                    return Poll::Pending;
                }
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready((&self.inner).flush())
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(self.inner.shutdown(Shutdown::Write))
    }
}

impl Drop for AsyncTcpStream {
    fn drop(&mut self) {
        self.reactor
            .deregister(self.token, raw_handle_tcp_stream(&self.inner));
    }
}

/// Nonblocking asynchronous UDP socket registered with `IoReactor`.
pub struct AsyncUdpSocket {
    inner: UdpSocket,
    token: IoToken,
    reactor: &'static IoReactor,
}

impl AsyncUdpSocket {
    pub fn bind<A: ToSocketAddrs>(addr: A) -> io::Result<Self> {
        let reactor = global_io_reactor()?;
        Self::bind_on(addr, reactor)
    }

    pub fn bind_on<A: ToSocketAddrs>(addr: A, reactor: &'static IoReactor) -> io::Result<Self> {
        let inner = UdpSocket::bind(addr)?;
        inner.set_nonblocking(true)?;
        let token = reactor.register(raw_handle_udp(&inner), Interest::BOTH)?;
        Ok(Self {
            inner,
            token,
            reactor,
        })
    }

    /// Wrap an existing `std::net::UdpSocket` registered on a specific reactor.
    pub fn from_std_on(inner: UdpSocket, reactor: &'static IoReactor) -> io::Result<Self> {
        inner.set_nonblocking(true)?;
        let token = reactor.register(raw_handle_udp(&inner), Interest::BOTH)?;
        Ok(Self {
            inner,
            token,
            reactor,
        })
    }

    pub fn inner_ref(&self) -> &UdpSocket {
        &self.inner
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }

    pub fn send_to<'a>(&'a self, buf: &'a [u8], target: SocketAddr) -> UdpSendToFuture<'a> {
        UdpSendToFuture {
            socket: self,
            buf,
            target,
        }
    }

    pub fn recv_from<'a>(&'a self, buf: &'a mut [u8]) -> UdpRecvFromFuture<'a> {
        UdpRecvFromFuture { socket: self, buf }
    }
}

impl Drop for AsyncUdpSocket {
    fn drop(&mut self) {
        self.reactor
            .deregister(self.token, raw_handle_udp(&self.inner));
    }
}

pub struct UdpSendToFuture<'a> {
    socket: &'a AsyncUdpSocket,
    buf: &'a [u8],
    target: SocketAddr,
}

impl Future for UdpSendToFuture<'_> {
    type Output = io::Result<usize>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let capped = self.buf.len().min(65_507);
        loop {
            self.socket.reactor.clear_writable(self.socket.token);
            match self.socket.inner.send_to(&self.buf[..capped], self.target) {
                Ok(n) => {
                    global_metrics()
                        .io_ops
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return Poll::Ready(Ok(n));
                }
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if self.socket.reactor.is_shutdown() {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "I/O reactor is shut down",
                        )));
                    }
                    self.socket
                        .reactor
                        .register_write_waker(self.socket.token, cx.waker());
                    return Poll::Pending;
                }
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}

pub struct UdpRecvFromFuture<'a> {
    socket: &'a AsyncUdpSocket,
    buf: &'a mut [u8],
}

impl Future for UdpRecvFromFuture<'_> {
    type Output = io::Result<(usize, SocketAddr)>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        loop {
            this.socket.reactor.clear_readable(this.socket.token);
            match this.socket.inner.recv_from(this.buf) {
                Ok(pair) => {
                    global_metrics()
                        .io_ops
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    return Poll::Ready(Ok(pair));
                }
                Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                    if this.socket.reactor.is_shutdown() {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "I/O reactor is shut down",
                        )));
                    }
                    this.socket
                        .reactor
                        .register_read_waker(this.socket.token, cx.waker());
                    return Poll::Pending;
                }
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}
