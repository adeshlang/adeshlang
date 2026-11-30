//! Phase 21 Transport Abstractions.
//!
//! Defines reusable transport traits (`AsyncStream`, `AsyncDatagram`, `Connection`,
//! `Listener`, `SecureStream`), `ConnectionState`, `SocketConfig`, `ResourceLimits`,
//! and cancellation/timeout composition helpers built directly on Phase 20's
//! `AsyncRead`, `AsyncWrite`, `TimerReactor`, and `AsyncCancellationToken`.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use crate::async_rt::io::{AsyncRead, AsyncWrite};
use crate::async_rt::scope::AsyncCancellationToken;
use crate::async_rt::timer::sleep;
use crate::net::diagnostics::global_net_metrics;
use crate::net::error::{NetResult, NetworkError, NetworkErrorKind};

/// Lifecycle state of a network connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    Connected,
    ShuttingDown,
    Closed,
    Faulted,
}

impl ConnectionState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::ShuttingDown => "shutting_down",
            Self::Closed => "closed",
            Self::Faulted => "faulted",
        }
    }

    pub const fn as_i64(self) -> i64 {
        match self {
            Self::Connecting => 0,
            Self::Connected => 1,
            Self::ShuttingDown => 2,
            Self::Closed => 3,
            Self::Faulted => 4,
        }
    }
}

/// Portable socket configuration options applied prior to connect/bind or on live sockets.
#[derive(Debug, Clone)]
pub struct SocketConfig {
    pub reuse_addr: bool,
    pub nodelay: bool,
    pub keepalive: Option<Duration>,
    pub recv_buffer_size: Option<usize>,
    pub send_buffer_size: Option<usize>,
    pub ipv6_only: Option<bool>,
    pub backlog: i32,
    pub connect_timeout: Option<Duration>,
    pub read_timeout: Option<Duration>,
    pub write_timeout: Option<Duration>,
    pub broadcast: bool,
    pub multicast_ttl: Option<u32>,
}

impl Default for SocketConfig {
    fn default() -> Self {
        Self {
            reuse_addr: true,
            nodelay: true,
            keepalive: Some(Duration::from_secs(60)),
            recv_buffer_size: None,
            send_buffer_size: None,
            ipv6_only: None,
            backlog: 1024,
            connect_timeout: Some(Duration::from_secs(30)),
            read_timeout: None,
            write_timeout: None,
            broadcast: false,
            multicast_ttl: None,
        }
    }
}

/// Safe default resource limits enforced across the Phase 21 networking stack.
#[derive(Debug, Clone)]
pub struct ResourceLimits {
    pub max_open_connections: usize,
    pub max_concurrent_requests: usize,
    pub max_idle_per_host: usize,
    pub max_idle_global: usize,
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
    pub max_header_bytes: usize,
    pub max_ws_message_bytes: usize,
    pub max_pending_dns: usize,
    pub dns_cache_capacity: usize,
    pub max_redirects: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_open_connections: 1024,
            max_concurrent_requests: 512,
            max_idle_per_host: 16,
            max_idle_global: 128,
            max_request_bytes: 16 * 1024 * 1024,
            max_response_bytes: 64 * 1024 * 1024,
            max_header_bytes: 64 * 1024,
            max_ws_message_bytes: 16 * 1024 * 1024,
            max_pending_dns: 64,
            dns_cache_capacity: 1024,
            max_redirects: 10,
        }
    }
}

/// Marker trait for bidirectional asynchronous byte streams built on Phase 20 I/O.
pub trait AsyncStream: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> AsyncStream for T {}

/// Core metadata and lifecycle operations shared by network connections.
pub trait Connection: AsyncStream {
    fn local_addr(&self) -> NetResult<SocketAddr>;
    fn peer_addr(&self) -> NetResult<SocketAddr>;
    fn state(&self) -> ConnectionState;
    fn shutdown_graceful(&mut self) -> Pin<Box<dyn Future<Output = NetResult<()>> + Send + '_>>;
}

/// Marker/metadata trait for encrypted TLS streams.
pub trait SecureStream: Connection {
    fn alpn_protocol(&self) -> Option<String>;
    fn tls_version(&self) -> Option<&'static str>;
    fn peer_verified(&self) -> bool;
}

/// Asynchronous connection listener abstraction.
pub trait Listener: Send + Sync {
    type Stream: Connection;
    fn local_addr(&self) -> NetResult<SocketAddr>;
    fn accept_next(&self) -> Pin<Box<dyn Future<Output = NetResult<(Self::Stream, SocketAddr)>> + Send + '_>>;
    fn close(&self);
}

/// Asynchronous datagram abstraction (UDP).
pub trait AsyncDatagram: Send + Sync {
    fn local_addr(&self) -> NetResult<SocketAddr>;
    fn send_datagram<'a>(
        &'a self,
        data: &'a [u8],
        target: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = NetResult<usize>> + Send + 'a>>;
    fn recv_datagram<'a>(
        &'a self,
        buf: &'a mut [u8],
    ) -> Pin<Box<dyn Future<Output = NetResult<(usize, SocketAddr)>> + Send + 'a>>;
}

/// Race a fallible async operation against an optional `Duration` timeout and
/// an optional `AsyncCancellationToken` without spawning extra tasks.
pub async fn run_with_timeout_and_cancel<F, T>(
    fut: F,
    timeout_dur: Option<Duration>,
    timeout_kind: NetworkErrorKind,
    cancel: Option<&AsyncCancellationToken>,
    op_name: &'static str,
) -> NetResult<T>
where
    F: Future<Output = NetResult<T>> + Send,
{
    if let Some(tok) = cancel
        && tok.is_cancelled()
    {
        global_net_metrics()
            .cancelled_requests
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return Err(NetworkError::cancelled(op_name));
    }

    let sleep_fut = timeout_dur.map(sleep);
    let cancel_fut = cancel.map(|t| t.cancelled());

    RaceFuture {
        inner: Box::pin(fut),
        timer: sleep_fut.map(Box::pin),
        cancel: cancel_fut.map(Box::pin),
        timeout_kind,
        op_name,
    }
    .await
}

struct RaceFuture<'a, T> {
    inner: Pin<Box<dyn Future<Output = NetResult<T>> + Send + 'a>>,
    timer: Option<Pin<Box<crate::async_rt::timer::SleepFuture>>>,
    cancel: Option<Pin<Box<crate::async_rt::scope::CancelledFuture>>>,
    timeout_kind: NetworkErrorKind,
    op_name: &'static str,
}

impl<T> Future for RaceFuture<'_, T> {
    type Output = NetResult<T>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Some(cancel) = self.cancel.as_mut()
            && cancel.as_mut().poll(cx).is_ready()
        {
            global_net_metrics()
                .cancelled_requests
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Poll::Ready(Err(NetworkError::cancelled(self.op_name)));
        }

        if let Poll::Ready(res) = self.inner.as_mut().poll(cx) {
            return Poll::Ready(res);
        }

        if let Some(timer) = self.timer.as_mut()
            && timer.as_mut().poll(cx).is_ready()
        {
            global_net_metrics()
                .timeouts
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Poll::Ready(Err(NetworkError::new(
                self.timeout_kind,
                format!("{} timed out", self.op_name),
            )));
        }

        Poll::Pending
    }
}

/// Async helper to write an entire slice through any `AsyncWrite`.
pub async fn write_all_stream<S: AsyncWrite + Unpin>(
    stream: &mut S,
    mut buf: &[u8],
) -> NetResult<()> {
    use crate::async_rt::io::AsyncWriteExt;
    while !buf.is_empty() {
        let n = stream
            .write(buf)
            .await
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::WriteError))?;
        if n == 0 {
            return Err(NetworkError::new(
                NetworkErrorKind::WriteError,
                "write zero bytes (connection closed)",
            ));
        }
        global_net_metrics()
            .bytes_transmitted
            .fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
        buf = &buf[n..];
    }
    Ok(())
}

/// Async helper to read up to `buf.len()` bytes through any `AsyncRead`.
pub async fn read_some_stream<S: AsyncRead + Unpin>(
    stream: &mut S,
    buf: &mut [u8],
) -> NetResult<usize> {
    use crate::async_rt::io::AsyncReadExt;
    let n = stream
        .read(buf)
        .await
        .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ReadError))?;
    if n > 0 {
        global_net_metrics()
            .bytes_received
            .fetch_add(n as u64, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(n)
}

/// Async helper to read exact byte count through any `AsyncRead`.
pub async fn read_exact_stream<S: AsyncRead + Unpin>(
    stream: &mut S,
    mut buf: &mut [u8],
) -> NetResult<()> {
    while !buf.is_empty() {
        let n = read_some_stream(stream, buf).await?;
        if n == 0 {
            return Err(NetworkError::new(
                NetworkErrorKind::UnexpectedEof,
                "unexpected EOF while reading from stream",
            ));
        }
        buf = &mut buf[n..];
    }
    Ok(())
}

/// Helper to parse a `host:port` string supporting IPv4, IPv6 (`[::1]:8080`), or hostnames.
pub fn split_host_port(addr: &str) -> NetResult<(String, u16)> {
    let trimmed = addr.trim();
    if trimmed.is_empty() {
        return Err(NetworkError::invalid_address("empty network address"));
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let close = rest
            .find(']')
            .ok_or_else(|| NetworkError::invalid_address(format!("unclosed IPv6 bracket: {addr}")))?;
        let host = &rest[..close];
        let after = &rest[close + 1..];
        let port_str = after
            .strip_prefix(':')
            .ok_or_else(|| NetworkError::invalid_address(format!("missing port in address: {addr}")))?;
        let port: u16 = port_str
            .parse()
            .map_err(|_| NetworkError::invalid_address(format!("invalid port in address: {addr}")))?;
        return Ok((host.to_string(), port));
    }
    let (host, port_str) = trimmed
        .rsplit_once(':')
        .ok_or_else(|| NetworkError::invalid_address(format!("missing ':port' in address: {addr}")))?;
    if host.is_empty() || host.contains(':') {
        return Err(NetworkError::invalid_address(format!(
            "invalid host in address (wrap IPv6 in brackets): {addr}"
        )));
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| NetworkError::invalid_address(format!("invalid port in address: {addr}")))?;
    Ok((host.to_string(), port))
}

/// Non-blocking peek check used by connection pools to detect closed/stale sockets.
pub fn is_io_would_block(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::WouldBlock
}
