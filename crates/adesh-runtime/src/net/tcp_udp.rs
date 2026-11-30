//! Production Async TCP and UDP networking built on Phase 20's `IoReactor`
//! and `socket2` portable socket configuration.

use std::future::Future;
use std::io;
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket,
};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, Socket, TcpKeepalive, Type};

use crate::async_rt::io::{
    AsyncRead, AsyncWrite, AsyncWriteExt, Interest, IoToken, global_io_reactor,
};
use crate::async_rt::net::{AsyncTcpListener, AsyncTcpStream, AsyncUdpSocket};
use crate::async_rt::scope::AsyncCancellationToken;
use crate::net::diagnostics::{NetTraceCategory, global_net_metrics};
use crate::net::error::{NetResult, NetworkError, NetworkErrorKind};
use crate::net::policy::{IpAddress, current_network_policy};
use crate::net::transport::{
    AsyncDatagram, Connection, ConnectionState, Listener, SocketConfig, read_exact_stream,
    read_some_stream, run_with_timeout_and_cancel, write_all_stream,
};

/// Maximum safe IPv4 UDP datagram payload size.
pub const MAX_UDP_DATAGRAM_BYTES: usize = 65_507;

/// Apply portable socket options onto a `socket2::Socket`.
fn apply_tcp_socket_options(sock: &Socket, cfg: &SocketConfig, is_v6: bool) -> NetResult<()> {
    sock.set_reuse_address(cfg.reuse_addr)
        .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))?;
    if is_v6 && let Some(v6_only) = cfg.ipv6_only {
        let _ = sock.set_only_v6(v6_only);
    }
    if let Some(sz) = cfg.recv_buffer_size {
        sock.set_recv_buffer_size(sz)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))?;
    }
    if let Some(sz) = cfg.send_buffer_size {
        sock.set_send_buffer_size(sz)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))?;
    }
    if let Some(ka) = cfg.keepalive {
        let keepalive = TcpKeepalive::new().with_time(ka);
        let _ = sock.set_tcp_keepalive(&keepalive);
    }
    Ok(())
}

/// Apply live stream options (nodelay, keepalive, buffers) to a connected `TcpStream`.
fn apply_stream_options(stream: &TcpStream, cfg: &SocketConfig) -> NetResult<()> {
    stream
        .set_nodelay(cfg.nodelay)
        .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))?;
    let sock_ref = socket2::SockRef::from(stream);
    if let Some(ka) = cfg.keepalive {
        let keepalive = TcpKeepalive::new().with_time(ka);
        let _ = sock_ref.set_tcp_keepalive(&keepalive);
    }
    if let Some(sz) = cfg.recv_buffer_size {
        let _ = sock_ref.set_recv_buffer_size(sz);
    }
    if let Some(sz) = cfg.send_buffer_size {
        let _ = sock_ref.set_send_buffer_size(sz);
    }
    Ok(())
}

/// Production async TCP connection with state tracking, timeouts, cancellation,
/// socket options, and automatic metrics accounting.
pub struct TcpConnection {
    stream: AsyncTcpStream,
    state: ConnectionState,
    config: SocketConfig,
    local_addr: SocketAddr,
    peer_addr: SocketAddr,
    counted_open: bool,
    server_active_counter: Option<Arc<AtomicUsize>>,
}

impl TcpConnection {
    /// Nonblocking async TCP connect to a resolved `SocketAddr` driven by `IoReactor`.
    pub async fn connect_addr(
        addr: SocketAddr,
        config: SocketConfig,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<Self> {
        let started = Instant::now();
        let timeout_dur = config.connect_timeout;
        let fut = Self::connect_addr_inner(addr, config.clone());
        let res = run_with_timeout_and_cancel(
            fut,
            timeout_dur,
            NetworkErrorKind::ConnectionTimeout,
            cancel,
            "tcp_connect",
        )
        .await;

        let elapsed_us = started.elapsed().as_micros() as u64;
        let metrics = global_net_metrics();
        match &res {
            Ok(_) => {
                metrics.tcp_connect_count.fetch_add(1, Ordering::Relaxed);
                metrics
                    .tcp_connect_duration_us
                    .fetch_add(elapsed_us, Ordering::Relaxed);
                metrics.record_trace(
                    NetTraceCategory::Tcp,
                    "connect",
                    &addr.to_string(),
                    elapsed_us,
                    "ok",
                );
            }
            Err(e) => {
                metrics.connection_errors.fetch_add(1, Ordering::Relaxed);
                metrics.record_trace(
                    NetTraceCategory::Tcp,
                    "connect",
                    &addr.to_string(),
                    elapsed_us,
                    e.code(),
                );
            }
        }
        res
    }

    async fn connect_addr_inner(addr: SocketAddr, config: SocketConfig) -> NetResult<Self> {
        current_network_policy().validate_socket_addr(addr)?;
        let domain = match addr {
            SocketAddr::V4(_) => Domain::IPV4,
            SocketAddr::V6(_) => Domain::IPV6,
        };
        let sock = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionRefused))?;
        apply_tcp_socket_options(&sock, &config, addr.is_ipv6())?;
        sock.set_nonblocking(true)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionRefused))?;

        let connect_res = sock.connect(&addr.into());
        match connect_res {
            Ok(()) => {}
            Err(ref e) if is_in_progress(e) => {
                // Wait for writability on the Phase 20 IoReactor, then inspect SO_ERROR.
                wait_socket_writable(&sock).await?;
                if let Some(so_err) = sock
                    .take_error()
                    .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionRefused))?
                {
                    return Err(NetworkError::from_io(
                        so_err,
                        NetworkErrorKind::ConnectionRefused,
                    ));
                }
            }
            Err(e) => {
                return Err(NetworkError::from_io(
                    e,
                    NetworkErrorKind::ConnectionRefused,
                ));
            }
        }

        let std_stream: TcpStream = sock.into();
        apply_stream_options(&std_stream, &config)?;
        let local_addr = std_stream
            .local_addr()
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionReset))?;
        let peer_addr = std_stream.peer_addr().unwrap_or(addr);
        let async_stream = AsyncTcpStream::from_std(std_stream)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionReset))?;

        let metrics = global_net_metrics();
        metrics.active_connections.fetch_add(1, Ordering::Relaxed);
        metrics.open_tcp_connections.fetch_add(1, Ordering::Relaxed);
        metrics
            .total_tcp_connections
            .fetch_add(1, Ordering::Relaxed);

        Ok(Self {
            stream: async_stream,
            state: ConnectionState::Connected,
            config,
            local_addr,
            peer_addr,
            counted_open: true,
            server_active_counter: None,
        })
    }

    /// Wrap an already-accepted `AsyncTcpStream` into a tracked `TcpConnection`.
    pub fn from_accepted(
        stream: AsyncTcpStream,
        config: SocketConfig,
        server_active_counter: Option<Arc<AtomicUsize>>,
    ) -> NetResult<Self> {
        let local_addr = stream
            .local_addr()
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionReset))?;
        let peer_addr = stream
            .peer_addr()
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionReset))?;
        let metrics = global_net_metrics();
        metrics.active_connections.fetch_add(1, Ordering::Relaxed);
        metrics.open_tcp_connections.fetch_add(1, Ordering::Relaxed);
        metrics
            .total_tcp_connections
            .fetch_add(1, Ordering::Relaxed);
        Ok(Self {
            stream,
            state: ConnectionState::Connected,
            config,
            local_addr,
            peer_addr,
            counted_open: true,
            server_active_counter,
        })
    }

    pub fn config(&self) -> &SocketConfig {
        &self.config
    }

    pub fn set_read_timeout(&mut self, dur: Option<Duration>) {
        self.config.read_timeout = dur;
    }

    pub fn set_write_timeout(&mut self, dur: Option<Duration>) {
        self.config.write_timeout = dur;
    }

    pub fn set_nodelay(&mut self, nodelay: bool) -> NetResult<()> {
        self.config.nodelay = nodelay;
        self.stream
            .inner_ref()
            .set_nodelay(nodelay)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))
    }

    pub fn set_keepalive(&mut self, keepalive: Option<Duration>) -> NetResult<()> {
        self.config.keepalive = keepalive;
        if let Some(ka) = keepalive {
            let sock_ref = socket2::SockRef::from(self.stream.inner_ref());
            let cfg = TcpKeepalive::new().with_time(ka);
            sock_ref
                .set_tcp_keepalive(&cfg)
                .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))?;
        }
        Ok(())
    }

    pub async fn read_exact_with_cancel(
        &mut self,
        buf: &mut [u8],
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<()> {
        if self.state == ConnectionState::Closed {
            return Err(NetworkError::new(
                NetworkErrorKind::UnexpectedEof,
                "cannot read_exact on closed connection",
            ));
        }
        let timeout_dur = self.config.read_timeout;
        let res = run_with_timeout_and_cancel(
            read_exact_stream(&mut self.stream, buf),
            timeout_dur,
            NetworkErrorKind::ReadTimeout,
            cancel,
            "tcp_read_exact",
        )
        .await;
        if res.is_err() {
            self.state = ConnectionState::Faulted;
        }
        res
    }

    pub async fn write_all_with_cancel(
        &mut self,
        data: &[u8],
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<()> {
        if self.state != ConnectionState::Connected {
            return Err(NetworkError::new(
                NetworkErrorKind::BrokenPipe,
                format!("cannot write in connection state {}", self.state.as_str()),
            ));
        }
        let timeout_dur = self.config.write_timeout;
        let res = run_with_timeout_and_cancel(
            write_all_stream(&mut self.stream, data),
            timeout_dur,
            NetworkErrorKind::WriteTimeout,
            cancel,
            "tcp_write",
        )
        .await;
        if res.is_err() {
            self.state = ConnectionState::Faulted;
        }
        res
    }

    pub async fn read_with_cancel(
        &mut self,
        buf: &mut [u8],
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<usize> {
        if self.state == ConnectionState::Closed {
            return Ok(0);
        }
        let timeout_dur = self.config.read_timeout;
        let res = run_with_timeout_and_cancel(
            read_some_stream(&mut self.stream, buf),
            timeout_dur,
            NetworkErrorKind::ReadTimeout,
            cancel,
            "tcp_read",
        )
        .await;
        match &res {
            Ok(0) => self.state = ConnectionState::Closed,
            Err(_) => self.state = ConnectionState::Faulted,
            Ok(_) => {}
        }
        res
    }

    pub async fn flush(&mut self) -> NetResult<()> {
        self.stream
            .flush()
            .await
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::WriteError))
    }

    pub fn shutdown(&mut self, how: Shutdown) -> NetResult<()> {
        self.state = match how {
            Shutdown::Both => ConnectionState::Closed,
            _ => ConnectionState::ShuttingDown,
        };
        let res = match how {
            Shutdown::Write => self.stream.shutdown_write(),
            Shutdown::Both | Shutdown::Read => self.stream.shutdown_both(),
        };
        match res {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotConnected => Ok(()),
            Err(e) => Err(NetworkError::from_io(e, NetworkErrorKind::WriteError)),
        }
    }

    /// Borrow underlying Phase 20 `AsyncTcpStream`.
    pub fn inner_stream(&self) -> &AsyncTcpStream {
        &self.stream
    }

    /// Non-blocking check whether a pooled idle connection is still open and readable/healthy.
    /// Returns `true` if `peek` returns `WouldBlock` (idle, no EOF/RST) or buffered unread data;
    /// returns `false` if EOF (0 bytes) or socket error occurred.
    pub fn is_alive(&self) -> bool {
        if self.state != ConnectionState::Connected {
            return false;
        }
        let mut probe = [0u8; 1];
        match self.stream.inner_ref().peek(&mut probe) {
            Ok(0) => false, // Remote closed cleanly
            Ok(_) => true,
            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => true,
            Err(_) => false,
        }
    }
}

impl Drop for TcpConnection {
    fn drop(&mut self) {
        if self.counted_open {
            self.counted_open = false;
            let metrics = global_net_metrics();
            metrics.active_connections.fetch_sub(1, Ordering::Relaxed);
            metrics.open_tcp_connections.fetch_sub(1, Ordering::Relaxed);
        }
        if let Some(counter) = self.server_active_counter.take() {
            counter.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl AsyncRead for TcpConnection {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.stream).poll_read(cx, buf);
        if let Poll::Ready(Ok(n)) = &poll
            && *n > 0
        {
            global_net_metrics()
                .bytes_received
                .fetch_add(*n as u64, Ordering::Relaxed);
        }
        poll
    }
}

impl AsyncWrite for TcpConnection {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let poll = Pin::new(&mut self.stream).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = &poll
            && *n > 0
        {
            global_net_metrics()
                .bytes_transmitted
                .fetch_add(*n as u64, Ordering::Relaxed);
        }
        poll
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.state = ConnectionState::ShuttingDown;
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

impl Connection for TcpConnection {
    fn local_addr(&self) -> NetResult<SocketAddr> {
        Ok(self.local_addr)
    }

    fn peer_addr(&self) -> NetResult<SocketAddr> {
        Ok(self.peer_addr)
    }

    fn state(&self) -> ConnectionState {
        self.state
    }

    fn shutdown_graceful(&mut self) -> Pin<Box<dyn Future<Output = NetResult<()>> + Send + '_>> {
        Box::pin(async move {
            let _ = self.flush().await;
            self.shutdown(Shutdown::Both)
        })
    }
}

/// Production async TCP server with backlog, connection limit, per-connection
/// options, and graceful shutdown cancellation.
pub struct TcpServer {
    listener: AsyncTcpListener,
    config: SocketConfig,
    max_connections: usize,
    active_count: Arc<AtomicUsize>,
    shutdown_token: AsyncCancellationToken,
    closed: AtomicBool,
}

impl TcpServer {
    pub fn bind(addr: SocketAddr, config: SocketConfig, max_connections: usize) -> NetResult<Self> {
        let domain = match addr {
            SocketAddr::V4(_) => Domain::IPV4,
            SocketAddr::V6(_) => Domain::IPV6,
        };
        let sock = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))?;
        apply_tcp_socket_options(&sock, &config, addr.is_ipv6())?;
        sock.bind(&addr.into())
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))?;
        sock.listen(config.backlog.max(1))
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))?;
        sock.set_nonblocking(true)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))?;

        let std_listener: TcpListener = sock.into();
        let reactor = global_io_reactor()
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionReset))?;
        let listener = AsyncTcpListener::from_std_on(std_listener, reactor)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionReset))?;

        Ok(Self {
            listener,
            config,
            max_connections: max_connections.max(1),
            active_count: Arc::new(AtomicUsize::new(0)),
            shutdown_token: AsyncCancellationToken::new(),
            closed: AtomicBool::new(false),
        })
    }

    pub fn local_addr(&self) -> NetResult<SocketAddr> {
        self.listener
            .local_addr()
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionReset))
    }

    pub fn shutdown_token(&self) -> AsyncCancellationToken {
        self.shutdown_token.clone()
    }

    pub fn active_connections(&self) -> usize {
        self.active_count.load(Ordering::Relaxed)
    }

    pub fn initiate_shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        self.shutdown_token.cancel();
    }

    /// Accept the next incoming TCP connection, honoring server shutdown,
    /// external cancellation, optional timeout, and `max_connections`.
    pub async fn accept(
        &self,
        timeout_dur: Option<Duration>,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<(TcpConnection, SocketAddr)> {
        if self.closed.load(Ordering::Acquire) || self.shutdown_token.is_cancelled() {
            return Err(NetworkError::cancelled("tcp_server_shutdown"));
        }

        let shutdown_tok = self.shutdown_token.clone();
        let accept_fut = async {
            let (stream, peer) = run_with_timeout_and_cancel(
                async {
                    self.listener
                        .accept()
                        .await
                        .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionReset))
                },
                None,
                NetworkErrorKind::ConnectionTimeout,
                Some(&shutdown_tok),
                "tcp_server_shutdown",
            )
            .await?;

            // Atomically reserve a server connection slot.
            loop {
                let cur = self.active_count.load(Ordering::Acquire);
                if cur >= self.max_connections {
                    drop(stream);
                    return Err(NetworkError::resource_limit(format!(
                        "TCP server connection limit ({}) reached",
                        self.max_connections
                    )));
                }
                if self
                    .active_count
                    .compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    break;
                }
            }
            match TcpConnection::from_accepted(
                stream,
                self.config.clone(),
                Some(Arc::clone(&self.active_count)),
            ) {
                Ok(conn) => Ok((conn, peer)),
                Err(e) => {
                    self.active_count.fetch_sub(1, Ordering::Release);
                    Err(e)
                }
            }
        };

        run_with_timeout_and_cancel(
            accept_fut,
            timeout_dur,
            NetworkErrorKind::ConnectionTimeout,
            cancel,
            "tcp_accept",
        )
        .await
    }
}

impl Listener for TcpServer {
    type Stream = TcpConnection;

    fn local_addr(&self) -> NetResult<SocketAddr> {
        TcpServer::local_addr(self)
    }

    fn accept_next(
        &self,
    ) -> Pin<Box<dyn Future<Output = NetResult<(Self::Stream, SocketAddr)>> + Send + '_>> {
        Box::pin(async move { self.accept(None, None).await })
    }

    fn close(&self) {
        self.initiate_shutdown();
    }
}

/// Production async UDP endpoint supporting IPv4/IPv6, broadcast, multicast,
/// payload + sender address retrieval, timeouts, and cancellation.
pub struct UdpEndpoint {
    socket: AsyncUdpSocket,
    config: SocketConfig,
}

impl UdpEndpoint {
    pub fn bind(addr: SocketAddr, config: SocketConfig) -> NetResult<Self> {
        let domain = match addr {
            SocketAddr::V4(_) => Domain::IPV4,
            SocketAddr::V6(_) => Domain::IPV6,
        };
        let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))?;
        sock.set_reuse_address(config.reuse_addr)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))?;
        if addr.is_ipv6()
            && let Some(v6_only) = config.ipv6_only
        {
            let _ = sock.set_only_v6(v6_only);
        }
        if let Some(sz) = config.recv_buffer_size {
            let _ = sock.set_recv_buffer_size(sz);
        }
        if let Some(sz) = config.send_buffer_size {
            let _ = sock.set_send_buffer_size(sz);
        }
        sock.bind(&addr.into())
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))?;
        sock.set_nonblocking(true)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))?;

        let std_udp: UdpSocket = sock.into();
        if config.broadcast {
            let _ = std_udp.set_broadcast(true);
        }
        if let Some(ttl) = config.multicast_ttl {
            if addr.is_ipv4() {
                let _ = std_udp.set_multicast_ttl_v4(ttl);
            } else {
                let _ = std_udp.set_multicast_loop_v6(true);
            }
        }

        let reactor = global_io_reactor()
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionReset))?;
        let async_udp = AsyncUdpSocket::from_std_on(std_udp, reactor)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionReset))?;

        Ok(Self {
            socket: async_udp,
            config,
        })
    }

    pub fn local_addr(&self) -> NetResult<SocketAddr> {
        self.socket
            .local_addr()
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionReset))
    }

    pub fn inner_socket(&self) -> &AsyncUdpSocket {
        &self.socket
    }

    pub fn set_broadcast(&self, enabled: bool) -> NetResult<()> {
        self.socket
            .inner_ref()
            .set_broadcast(enabled)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))
    }

    pub fn join_multicast_v4(&self, multiaddr: Ipv4Addr, interface: Ipv4Addr) -> NetResult<()> {
        self.socket
            .inner_ref()
            .join_multicast_v4(&multiaddr, &interface)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))
    }

    pub fn leave_multicast_v4(&self, multiaddr: Ipv4Addr, interface: Ipv4Addr) -> NetResult<()> {
        self.socket
            .inner_ref()
            .leave_multicast_v4(&multiaddr, &interface)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))
    }

    pub fn join_multicast_v6(&self, multiaddr: Ipv6Addr, interface: u32) -> NetResult<()> {
        self.socket
            .inner_ref()
            .join_multicast_v6(&multiaddr, interface)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))
    }

    pub fn leave_multicast_v6(&self, multiaddr: Ipv6Addr, interface: u32) -> NetResult<()> {
        self.socket
            .inner_ref()
            .leave_multicast_v6(&multiaddr, interface)
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::InvalidAddress))
    }

    pub async fn send_to(
        &self,
        data: &[u8],
        target: SocketAddr,
        timeout_dur: Option<Duration>,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<usize> {
        current_network_policy().validate_socket_addr(target)?;
        if data.len() > MAX_UDP_DATAGRAM_BYTES {
            return Err(NetworkError::resource_limit(format!(
                "UDP datagram size {} exceeds maximum {}",
                data.len(),
                MAX_UDP_DATAGRAM_BYTES
            )));
        }
        let eff_timeout = timeout_dur.or(self.config.write_timeout);
        let fut = async {
            let n = self
                .socket
                .send_to(data, target)
                .await
                .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::WriteError))?;
            global_net_metrics()
                .bytes_transmitted
                .fetch_add(n as u64, Ordering::Relaxed);
            Ok(n)
        };
        run_with_timeout_and_cancel(
            fut,
            eff_timeout,
            NetworkErrorKind::WriteTimeout,
            cancel,
            "udp_send",
        )
        .await
    }

    pub async fn recv_from(
        &self,
        buf: &mut [u8],
        timeout_dur: Option<Duration>,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<(usize, SocketAddr)> {
        let eff_timeout = timeout_dur.or(self.config.read_timeout);
        let fut = async {
            let (n, peer) = self
                .socket
                .recv_from(buf)
                .await
                .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ReadError))?;
            global_net_metrics()
                .bytes_received
                .fetch_add(n as u64, Ordering::Relaxed);
            Ok((n, peer))
        };
        run_with_timeout_and_cancel(
            fut,
            eff_timeout,
            NetworkErrorKind::ReadTimeout,
            cancel,
            "udp_recv",
        )
        .await
    }
}

impl AsyncDatagram for UdpEndpoint {
    fn local_addr(&self) -> NetResult<SocketAddr> {
        UdpEndpoint::local_addr(self)
    }

    fn send_datagram<'a>(
        &'a self,
        data: &'a [u8],
        target: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = NetResult<usize>> + Send + 'a>> {
        Box::pin(async move { self.send_to(data, target, None, None).await })
    }

    fn recv_datagram<'a>(
        &'a self,
        buf: &'a mut [u8],
    ) -> Pin<Box<dyn Future<Output = NetResult<(usize, SocketAddr)>> + Send + 'a>> {
        Box::pin(async move { self.recv_from(buf, None, None).await })
    }
}

/// Platform helper checking whether a non-blocking `connect()` error means in-progress.
fn is_in_progress(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::WouldBlock {
        return true;
    }
    #[cfg(unix)]
    {
        matches!(err.raw_os_error(), Some(libc::EINPROGRESS | libc::EALREADY))
    }
    #[cfg(windows)]
    {
        // WSAEWOULDBLOCK = 10035, WSAEINPROGRESS = 10036
        matches!(err.raw_os_error(), Some(10035 | 10036))
    }
}

/// Wait asynchronously for a connecting socket to become writable on `IoReactor`.
async fn wait_socket_writable(sock: &Socket) -> NetResult<()> {
    let reactor = global_io_reactor()
        .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionRefused))?;

    #[cfg(unix)]
    let raw = {
        use std::os::unix::io::AsRawFd;
        sock.as_raw_fd()
    };
    #[cfg(windows)]
    let raw = {
        use std::os::windows::io::AsRawSocket;
        sock.as_raw_socket()
    };

    let token = reactor
        .register(raw, Interest::BOTH)
        .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ConnectionRefused))?;

    struct ConnectGuard {
        reactor: &'static crate::async_rt::io::IoReactor,
        token: IoToken,
        raw: crate::async_rt::io::RawIoHandle,
    }
    impl Drop for ConnectGuard {
        fn drop(&mut self) {
            self.reactor.deregister(self.token, self.raw);
        }
    }

    let _guard = ConnectGuard {
        reactor,
        token,
        raw,
    };

    struct WaitWritable<'a> {
        reactor: &'static crate::async_rt::io::IoReactor,
        token: IoToken,
        sock: &'a Socket,
        registered: bool,
    }

    impl Future for WaitWritable<'_> {
        type Output = NetResult<()>;

        fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
            // Check if connection already completed or errored.
            if let Ok(Some(err)) = self.sock.take_error() {
                return Poll::Ready(Err(NetworkError::from_io(
                    err,
                    NetworkErrorKind::ConnectionRefused,
                )));
            }
            if self.registered {
                // Re-polled after reactor signaled readiness.
                return Poll::Ready(Ok(()));
            }
            if self.sock.peer_addr().is_ok() {
                return Poll::Ready(Ok(()));
            }
            if self.reactor.is_shutdown() {
                return Poll::Ready(Err(NetworkError::new(
                    NetworkErrorKind::BrokenPipe,
                    "I/O reactor is shut down",
                )));
            }
            self.reactor.clear_writable(self.token);
            self.reactor.register_write_waker(self.token, cx.waker());
            self.registered = true;
            Poll::Pending
        }
    }

    WaitWritable {
        reactor,
        token,
        sock,
        registered: false,
    }
    .await
}

/// Helper to check whether an IP address is private/loopback/link-local (useful for DNS rebinding checks).
/// Unwraps IPv4-mapped IPv6 addresses (`::ffff:127.0.0.1`) so checks cannot be bypassed.
pub fn is_private_ip(ip: IpAddr) -> bool {
    let addr = IpAddress::from_std(ip);
    !addr.is_global()
}
