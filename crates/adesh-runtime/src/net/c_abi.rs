//! Phase 21 C-ABI entry points (`adesh_net_*`, `adesh_dns_*`, `adesh_tls_*`,
//! `adesh_http_*`, `adesh_h2_*`, `adesh_h3_*`, `adesh_atp_*`, `adesh_ws_*`,
//! `adesh_net_diag_*`) linked into standalone AOT native binaries via
//! `adeshlink`, resolved dynamically by NJIT, and called directly by the
//! AdeshLang Interpreter.
//!
//! All functions enforce:
//! - Panic containment (`std::panic::catch_unwind`) at the FFI boundary.
//! - Generation-safe opaque `i64` handle stores (0 or negative = error).
//! - Structured `[NET-E###]` thread-local error recording (`adesh_net_last_error`).
//! - Seamless string-handle interop across AOT, NJIT, and Interpreter via
//!   `crate::runtime_handle_to_bytes` and `crate::runtime_string_to_handle`.
//! - Shared Phase 20 cancellation tokens via `lookup_cancel_token`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::async_rt::c_abi::lookup_cancel_token;
use crate::async_rt::executor::global_runtime;
use crate::async_rt::future::register_rust_future;
use crate::async_rt::sync::AsyncMutex;
use crate::net::atp::{AtpEngine, ConnectionId, Delivery, SendRequest};
use crate::net::diagnostics::global_net_metrics;
use crate::net::dns::{global_dns_resolver, validate_hostname};
use crate::net::error::{
    NetworkError, NetworkErrorKind, clear_last_network_error, last_network_error,
    set_last_network_error,
};
use crate::net::http1::{
    HttpClient, HttpClientConfig, HttpHeaders, HttpRequest, HttpResponse, HttpRouter, HttpServer,
    HttpServerConfig, RedirectPolicy, StreamingHttpResponse,
};
use crate::net::http2::{Http2Client, Http2ConnectOutcome, Http2Server};
use crate::net::http3::{H3_ALPN, Http3Client, Http3Server};
use crate::net::tcp_udp::{TcpConnection, TcpServer, UdpEndpoint};
use crate::net::tls::{AsyncTlsListener, AsyncTlsStream, TlsClientConfig, TlsServerConfig};
use crate::net::transport::{Connection, SecureStream, SocketConfig};
use crate::net::websocket::{WebSocketConnection, WebSocketServer, WsConfig, WsMessage};
use crate::{runtime_handle_to_bytes, runtime_string_to_handle};

// ---------------------------------------------------------------------------
// Generic Thread-Safe Opaque Handle Store
// ---------------------------------------------------------------------------

struct NetHandleStore<T> {
    next: AtomicI64,
    map: Mutex<HashMap<i64, T>>,
}

impl<T> NetHandleStore<T> {
    fn new() -> Self {
        Self {
            next: AtomicI64::new(1),
            map: Mutex::new(HashMap::new()),
        }
    }

    fn insert(&self, value: T) -> i64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut g) = self.map.lock() {
            g.insert(id, value);
        }
        id
    }

    fn remove(&self, id: i64) -> Option<T> {
        if id <= 0 {
            return None;
        }
        self.map.lock().ok()?.remove(&id)
    }

    fn with_ref<R>(&self, id: i64, f: impl FnOnce(&T) -> R) -> Option<R> {
        if id <= 0 {
            return None;
        }
        let guard = self.map.lock().ok()?;
        guard.get(&id).map(f)
    }

    fn with_mut<R>(&self, id: i64, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        if id <= 0 {
            return None;
        }
        let mut guard = self.map.lock().ok()?;
        guard.get_mut(&id).map(f)
    }
}

fn read_str(handle: u64) -> String {
    String::from_utf8_lossy(&runtime_handle_to_bytes(handle)).into_owned()
}

fn write_str(s: String) -> i64 {
    runtime_string_to_handle(s) as i64
}

fn opt_timeout(ms: i64) -> Option<Duration> {
    if ms > 0 {
        Some(Duration::from_millis(ms as u64))
    } else {
        None
    }
}

fn parse_alpn_csv(csv: &str) -> Vec<Vec<u8>> {
    csv.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.as_bytes().to_vec())
        .collect()
}

fn record_err(err: NetworkError) -> i64 {
    set_last_network_error(err);
    -1
}

fn record_err_str(err: NetworkError) -> i64 {
    set_last_network_error(err);
    write_str(String::new())
}

fn ffi_i64(f: impl FnOnce() -> i64 + std::panic::UnwindSafe) -> i64 {
    std::panic::catch_unwind(f).unwrap_or_else(|_| {
        set_last_network_error(NetworkError::new(
            NetworkErrorKind::ReadError,
            "panic contained at Phase 21 networking FFI boundary",
        ));
        -1
    })
}

/// Eagerly spawn a Phase 21 async network future on the shared Phase 20 executor
/// and wrap its `JoinHandle` as a C-ABI future handle.
///
/// Eager scheduling allows concurrent handshakes (`let acc = tls.accept(...);
/// let cli = await tls.connect(...); let srv = await acc;`) and true HTTP/2 / HTTP/1.1
/// request concurrency (`let f1 = http.get(...); let f2 = http.get(...);`) without
/// requiring manual `spawn` boilerplate at every call site.
fn spawn_net_future<F: std::future::Future<Output = i64> + Send + 'static>(fut: F) -> i64 {
    let join = global_runtime().spawn(fut);
    register_rust_future(async move { join.await.unwrap_or(-1) })
}

// ---------------------------------------------------------------------------
// Global Resource Handle Stores
// ---------------------------------------------------------------------------

fn tcp_conn_store() -> &'static NetHandleStore<Arc<AsyncMutex<TcpConnection>>> {
    static S: OnceLock<NetHandleStore<Arc<AsyncMutex<TcpConnection>>>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn tcp_srv_store() -> &'static NetHandleStore<Arc<TcpServer>> {
    static S: OnceLock<NetHandleStore<Arc<TcpServer>>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn udp_ep_store() -> &'static NetHandleStore<Arc<UdpEndpoint>> {
    static S: OnceLock<NetHandleStore<Arc<UdpEndpoint>>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn tls_cfg_store() -> &'static NetHandleStore<TlsClientConfig> {
    static S: OnceLock<NetHandleStore<TlsClientConfig>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn tls_stream_store() -> &'static NetHandleStore<Arc<AsyncMutex<AsyncTlsStream>>> {
    static S: OnceLock<NetHandleStore<Arc<AsyncMutex<AsyncTlsStream>>>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn tls_listener_store() -> &'static NetHandleStore<Arc<AsyncTlsListener>> {
    static S: OnceLock<NetHandleStore<Arc<AsyncTlsListener>>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn http_client_store() -> &'static NetHandleStore<Arc<HttpClient>> {
    static S: OnceLock<NetHandleStore<Arc<HttpClient>>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn default_http_client() -> Arc<HttpClient> {
    static C: OnceLock<Arc<HttpClient>> = OnceLock::new();
    Arc::clone(C.get_or_init(|| Arc::new(HttpClient::new(HttpClientConfig::default()))))
}

fn http_req_store() -> &'static NetHandleStore<HttpRequest> {
    static S: OnceLock<NetHandleStore<HttpRequest>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn http_resp_store() -> &'static NetHandleStore<HttpResponse> {
    static S: OnceLock<NetHandleStore<HttpResponse>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn http_stream_resp_store()
-> &'static NetHandleStore<Arc<AsyncMutex<Option<StreamingHttpResponse>>>> {
    static S: OnceLock<NetHandleStore<Arc<AsyncMutex<Option<StreamingHttpResponse>>>>> =
        OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn http_router_store() -> &'static NetHandleStore<HttpRouter> {
    static S: OnceLock<NetHandleStore<HttpRouter>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

struct RunningHttp1Server {
    server: Arc<HttpServer>,
    port: u16,
}

fn running_http1_store() -> &'static NetHandleStore<RunningHttp1Server> {
    static S: OnceLock<NetHandleStore<RunningHttp1Server>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn h2_client_store() -> &'static NetHandleStore<Arc<Http2Client>> {
    static S: OnceLock<NetHandleStore<Arc<Http2Client>>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

struct RunningH2Server {
    server: Arc<Http2Server>,
    port: u16,
}

fn running_h2_store() -> &'static NetHandleStore<RunningH2Server> {
    static S: OnceLock<NetHandleStore<RunningH2Server>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

struct H3ShutdownHandle {
    shutdown: Arc<std::sync::atomic::AtomicBool>,
    cancel: crate::async_rt::scope::AsyncCancellationToken,
}

impl H3ShutdownHandle {
    fn initiate_shutdown(&self) {
        self.shutdown
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.cancel.cancel();
    }
}

struct RunningH3Server {
    handle: Arc<H3ShutdownHandle>,
    port: u16,
}

fn running_h3_store() -> &'static NetHandleStore<RunningH3Server> {
    static S: OnceLock<NetHandleStore<RunningH3Server>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn ws_conn_store() -> &'static NetHandleStore<Arc<AsyncMutex<WebSocketConnection>>> {
    static S: OnceLock<NetHandleStore<Arc<AsyncMutex<WebSocketConnection>>>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn ws_srv_store() -> &'static NetHandleStore<Arc<WebSocketServer>> {
    static S: OnceLock<NetHandleStore<Arc<WebSocketServer>>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

// ===========================================================================
// 1. Error & TCP / UDP (`std:net` extensions)
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_last_error() -> i64 {
    ffi_i64(|| {
        let msg = last_network_error()
            .map(|e| e.to_string())
            .unwrap_or_default();
        write_str(msg)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_clear_error() -> i64 {
    ffi_i64(|| {
        clear_last_network_error();
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_tcp_connect_addr(addr_h: u64, timeout_ms: i64) -> i64 {
    ffi_i64(|| {
        let addr_str = read_str(addr_h);
        let mut cfg = SocketConfig::default();
        if let Some(t) = opt_timeout(timeout_ms) {
            cfg.connect_timeout = Some(t);
        }
        spawn_net_future(async move {
            let addrs = if let Ok(sa) = addr_str.parse::<SocketAddr>() {
                vec![sa]
            } else {
                let (host, port) = match crate::net::transport::split_host_port(&addr_str) {
                    Ok(hp) => hp,
                    Err(e) => return record_err(e),
                };
                match global_dns_resolver()
                    .lookup_socket_addrs(&host, port, None)
                    .await
                {
                    Ok(a) if !a.is_empty() => a,
                    Ok(_) => {
                        return record_err(NetworkError::new(
                            NetworkErrorKind::ResolveFailed,
                            format!("no addresses resolved for '{addr_str}'"),
                        ));
                    }
                    Err(e) => return record_err(e),
                }
            };
            let mut last_e = None;
            for sa in addrs {
                match TcpConnection::connect_addr(sa, cfg.clone(), None).await {
                    Ok(conn) => return tcp_conn_store().insert(Arc::new(AsyncMutex::new(conn))),
                    Err(e) => last_e = Some(e),
                }
            }
            record_err(last_e.unwrap_or_else(|| {
                NetworkError::new(NetworkErrorKind::ConnectionRefused, "TCP connect failed")
            }))
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_tcp_listen_addr(addr_h: u64, backlog: i64, max_conns: i64) -> i64 {
    ffi_i64(|| {
        let addr_str = read_str(addr_h);
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return record_err(NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                format!("invalid TCP listen address: '{addr_str}'"),
            ));
        };
        let mut cfg = SocketConfig::default();
        if backlog > 0 {
            cfg.backlog = backlog as i32;
        }
        let max_c = if max_conns > 0 {
            max_conns as usize
        } else {
            1024
        };
        match TcpServer::bind(addr, cfg, max_c) {
            Ok(srv) => tcp_srv_store().insert(Arc::new(srv)),
            Err(e) => record_err(e),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_tcp_server_port(srv_h: i64) -> i64 {
    ffi_i64(|| {
        tcp_srv_store()
            .with_ref(srv_h, |s| {
                s.local_addr().map(|a| a.port() as i64).unwrap_or(-1)
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_tcp_accept_timeout(srv_h: i64, timeout_ms: i64, cancel_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(srv) = tcp_srv_store().with_ref(srv_h, Arc::clone) else {
            return register_rust_future(async { -1 });
        };
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            match srv.accept(opt_timeout(timeout_ms), cancel.as_ref()).await {
                Ok((conn, _peer)) => tcp_conn_store().insert(Arc::new(AsyncMutex::new(conn))),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_tcp_read_timeout(
    conn_h: i64,
    max_bytes: i64,
    timeout_ms: i64,
    cancel_h: i64,
) -> i64 {
    ffi_i64(|| {
        let Some(conn) = tcp_conn_store().with_ref(conn_h, Arc::clone) else {
            return register_rust_future(async { write_str(String::new()) });
        };
        let cap = max_bytes.clamp(1, 16 * 1024 * 1024) as usize;
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            let mut guard = conn.lock().await;
            guard.set_read_timeout(opt_timeout(timeout_ms));
            let mut buf = vec![0u8; cap];
            match guard.read_with_cancel(&mut buf, cancel.as_ref()).await {
                Ok(n) => {
                    buf.truncate(n);
                    write_str(String::from_utf8_lossy(&buf).into_owned())
                }
                Err(e) => record_err_str(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_tcp_write_timeout(
    conn_h: i64,
    data_h: u64,
    timeout_ms: i64,
    cancel_h: i64,
) -> i64 {
    ffi_i64(|| {
        let Some(conn) = tcp_conn_store().with_ref(conn_h, Arc::clone) else {
            return register_rust_future(async { -1 });
        };
        let bytes = runtime_handle_to_bytes(data_h);
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            let mut guard = conn.lock().await;
            guard.set_write_timeout(opt_timeout(timeout_ms));
            match guard.write_all_with_cancel(&bytes, cancel.as_ref()).await {
                Ok(()) => bytes.len() as i64,
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_tcp_set_nodelay(conn_h: i64, enabled: i64) -> i64 {
    ffi_i64(|| {
        let Some(conn) = tcp_conn_store().with_ref(conn_h, Arc::clone) else {
            return -1;
        };
        global_runtime().block_on(async move {
            let guard = conn.lock().await;
            match guard.inner_stream().inner_ref().set_nodelay(enabled != 0) {
                Ok(()) => 0,
                Err(e) => record_err(NetworkError::from_io(e, NetworkErrorKind::WriteError)),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_tcp_peer_addr(conn_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(conn) = tcp_conn_store().with_ref(conn_h, Arc::clone) else {
            return write_str(String::new());
        };
        let s = global_runtime().block_on(async move {
            let guard = conn.lock().await;
            guard.peer_addr().map(|a| a.to_string()).unwrap_or_default()
        });
        write_str(s)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_tcp_local_addr(conn_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(conn) = tcp_conn_store().with_ref(conn_h, Arc::clone) else {
            return write_str(String::new());
        };
        let s = global_runtime().block_on(async move {
            let guard = conn.lock().await;
            guard
                .local_addr()
                .map(|a| a.to_string())
                .unwrap_or_default()
        });
        write_str(s)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_tcp_shutdown(conn_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(conn) = tcp_conn_store().remove(conn_h) else {
            return register_rust_future(async { -1 });
        };
        spawn_net_future(async move {
            let mut guard = conn.lock().await;
            match guard.shutdown(std::net::Shutdown::Both) {
                Ok(()) => 0,
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_tcp_server_shutdown(srv_h: i64) -> i64 {
    ffi_i64(|| {
        if let Some(srv) = tcp_srv_store().remove(srv_h) {
            srv.initiate_shutdown();
            0
        } else {
            -1
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_udp_bind_addr(addr_h: u64) -> i64 {
    ffi_i64(|| {
        let addr_str = read_str(addr_h);
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return record_err(NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                format!("invalid UDP bind address: '{addr_str}'"),
            ));
        };
        match UdpEndpoint::bind(addr, SocketConfig::default()) {
            Ok(ep) => udp_ep_store().insert(Arc::new(ep)),
            Err(e) => record_err(e),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_udp_ep_port(ep_h: i64) -> i64 {
    ffi_i64(|| {
        udp_ep_store()
            .with_ref(ep_h, |ep| {
                ep.local_addr().map(|a| a.port() as i64).unwrap_or(-1)
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_udp_send_to(ep_h: i64, addr_h: u64, data_h: u64) -> i64 {
    ffi_i64(|| {
        let Some(ep) = udp_ep_store().with_ref(ep_h, Arc::clone) else {
            return register_rust_future(async { -1 });
        };
        let addr_str = read_str(addr_h);
        let data = runtime_handle_to_bytes(data_h);
        spawn_net_future(async move {
            let Ok(target) = addr_str.parse::<SocketAddr>() else {
                return record_err(NetworkError::new(
                    NetworkErrorKind::InvalidAddress,
                    format!("invalid UDP destination address: '{addr_str}'"),
                ));
            };
            match ep.send_to(&data, target, None, None).await {
                Ok(n) => n as i64,
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_udp_recv_from(ep_h: i64, max_bytes: i64, timeout_ms: i64) -> i64 {
    ffi_i64(|| {
        let Some(ep) = udp_ep_store().with_ref(ep_h, Arc::clone) else {
            return register_rust_future(async { write_str(String::new()) });
        };
        let cap = max_bytes.clamp(1, 65_535) as usize;
        spawn_net_future(async move {
            let mut buf = vec![0u8; cap];
            match ep.recv_from(&mut buf, opt_timeout(timeout_ms), None).await {
                Ok((n, peer)) => {
                    let payload = String::from_utf8_lossy(&buf[..n]);
                    write_str(format!("{peer}|{payload}"))
                }
                Err(e) => record_err_str(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_udp_set_broadcast(ep_h: i64, enabled: i64) -> i64 {
    ffi_i64(|| {
        udp_ep_store()
            .with_ref(ep_h, |ep| match ep.set_broadcast(enabled != 0) {
                Ok(()) => 0,
                Err(e) => record_err(e),
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_udp_ep_close(ep_h: i64) -> i64 {
    ffi_i64(|| {
        if udp_ep_store().remove(ep_h).is_some() {
            0
        } else {
            -1
        }
    })
}

// ===========================================================================
// 2. Async DNS (`std:net:dns`)
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_dns_lookup(host_h: u64) -> i64 {
    adesh_dns_lookup_timeout(host_h, 0, 0)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_dns_lookup_timeout(host_h: u64, timeout_ms: i64, cancel_h: i64) -> i64 {
    ffi_i64(|| {
        let host = read_str(host_h);
        let cancel = lookup_cancel_token(cancel_h);
        let timeout = opt_timeout(timeout_ms);
        spawn_net_future(async move {
            let resolver = global_dns_resolver();
            let fut = resolver.lookup(&host, cancel.as_ref());
            let res = if let Some(t) = timeout {
                crate::net::transport::run_with_timeout_and_cancel(
                    fut,
                    Some(t),
                    NetworkErrorKind::DnsError,
                    cancel.as_ref(),
                    "dns_lookup",
                )
                .await
            } else {
                fut.await
            };
            match res {
                Ok(r) => {
                    let joined = r
                        .addresses
                        .iter()
                        .map(|ip| ip.to_string())
                        .collect::<Vec<_>>()
                        .join(",");
                    write_str(joined)
                }
                Err(e) => record_err_str(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_dns_lookup_v4(host_h: u64) -> i64 {
    ffi_i64(|| {
        let host = read_str(host_h);
        spawn_net_future(async move {
            match global_dns_resolver().lookup(&host, None).await {
                Ok(r) => {
                    let joined = r
                        .addresses
                        .iter()
                        .filter(|ip| ip.is_ipv4())
                        .map(|ip| ip.to_string())
                        .collect::<Vec<_>>()
                        .join(",");
                    write_str(joined)
                }
                Err(e) => record_err_str(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_dns_lookup_v6(host_h: u64) -> i64 {
    ffi_i64(|| {
        let host = read_str(host_h);
        spawn_net_future(async move {
            match global_dns_resolver().lookup(&host, None).await {
                Ok(r) => {
                    let joined = r
                        .addresses
                        .iter()
                        .filter(|ip| ip.is_ipv6())
                        .map(|ip| ip.to_string())
                        .collect::<Vec<_>>()
                        .join(",");
                    write_str(joined)
                }
                Err(e) => record_err_str(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_dns_validate_hostname(host_h: u64) -> i64 {
    ffi_i64(|| {
        let host = read_str(host_h);
        if validate_hostname(&host).is_ok() {
            1
        } else {
            0
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_dns_cache_len() -> i64 {
    ffi_i64(|| global_dns_resolver().cache_len() as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_dns_cache_invalidate(host_h: u64) -> i64 {
    ffi_i64(|| {
        let host = read_str(host_h);
        global_dns_resolver().cache_invalidate(&host);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_dns_cache_clear() -> i64 {
    ffi_i64(|| {
        global_dns_resolver().cache_clear();
        0
    })
}

// ===========================================================================
// 3. TLS (`std:crypto:tls`)
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_client_config_new() -> i64 {
    ffi_i64(|| tls_cfg_store().insert(TlsClientConfig::default()))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_client_config_add_ca_pem(cfg_h: i64, pem_h: u64) -> i64 {
    ffi_i64(|| {
        let pem = runtime_handle_to_bytes(pem_h);
        tls_cfg_store()
            .with_mut(cfg_h, |c| {
                c.custom_ca_pems.push(pem);
                0
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_client_config_add_ca_file(cfg_h: i64, path_h: u64) -> i64 {
    ffi_i64(|| {
        let path = read_str(path_h);
        match std::fs::read(&path) {
            Ok(pem) => tls_cfg_store()
                .with_mut(cfg_h, |c| {
                    c.custom_ca_pems.push(pem);
                    0
                })
                .unwrap_or(-1),
            Err(e) => record_err(NetworkError::from_io(e, NetworkErrorKind::CertificateError)),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_client_config_set_alpn(cfg_h: i64, alpn_h: u64) -> i64 {
    ffi_i64(|| {
        let alpn = parse_alpn_csv(&read_str(alpn_h));
        tls_cfg_store()
            .with_mut(cfg_h, |c| {
                c.alpn_protocols = alpn;
                0
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_client_config_set_timeout(cfg_h: i64, timeout_ms: i64) -> i64 {
    ffi_i64(|| {
        tls_cfg_store()
            .with_mut(cfg_h, |c| {
                c.handshake_timeout = opt_timeout(timeout_ms);
                0
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_client_config_drop(cfg_h: i64) -> i64 {
    ffi_i64(|| {
        if tls_cfg_store().remove(cfg_h).is_some() {
            0
        } else {
            -1
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_connect(host_h: u64, port: i64, cfg_h: i64, cancel_h: i64) -> i64 {
    ffi_i64(|| {
        let host = read_str(host_h);
        let cfg = tls_cfg_store()
            .with_ref(cfg_h, Clone::clone)
            .unwrap_or_default();
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            let addrs = match global_dns_resolver()
                .lookup_socket_addrs(&host, port as u16, cancel.as_ref())
                .await
            {
                Ok(a) if !a.is_empty() => a,
                Ok(_) => {
                    return record_err(NetworkError::new(
                        NetworkErrorKind::ResolveFailed,
                        format!("no addresses resolved for '{host}'"),
                    ));
                }
                Err(e) => return record_err(e),
            };
            let mut tcp = None;
            let mut last_e = None;
            for a in addrs {
                match TcpConnection::connect_addr(a, SocketConfig::default(), cancel.as_ref()).await
                {
                    Ok(c) => {
                        tcp = Some(c);
                        break;
                    }
                    Err(e) => last_e = Some(e),
                }
            }
            let Some(tcp_conn) = tcp else {
                return record_err(last_e.unwrap_or_else(|| {
                    NetworkError::new(
                        NetworkErrorKind::ConnectionRefused,
                        "TLS TCP connect failed",
                    )
                }));
            };
            match AsyncTlsStream::connect_over_tcp(tcp_conn, &host, &cfg, cancel.as_ref()).await {
                Ok(tls) => tls_stream_store().insert(Arc::new(AsyncMutex::new(tls))),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_write(stream_h: i64, data_h: u64, timeout_ms: i64) -> i64 {
    ffi_i64(|| {
        let Some(s) = tls_stream_store().with_ref(stream_h, Arc::clone) else {
            return register_rust_future(async { -1 });
        };
        let bytes = runtime_handle_to_bytes(data_h);
        spawn_net_future(async move {
            let mut guard = s.lock().await;
            let fut = crate::net::transport::write_all_stream(&mut *guard, &bytes);
            let res = crate::net::transport::run_with_timeout_and_cancel(
                fut,
                opt_timeout(timeout_ms),
                NetworkErrorKind::WriteTimeout,
                None,
                "tls_write",
            )
            .await;
            match res {
                Ok(()) => bytes.len() as i64,
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_read(stream_h: i64, max_bytes: i64, timeout_ms: i64) -> i64 {
    ffi_i64(|| {
        let Some(s) = tls_stream_store().with_ref(stream_h, Arc::clone) else {
            return register_rust_future(async { write_str(String::new()) });
        };
        let cap = max_bytes.clamp(1, 16 * 1024 * 1024) as usize;
        spawn_net_future(async move {
            let mut guard = s.lock().await;
            let mut buf = vec![0u8; cap];
            let fut = crate::net::transport::read_some_stream(&mut *guard, &mut buf);
            let res = crate::net::transport::run_with_timeout_and_cancel(
                fut,
                opt_timeout(timeout_ms),
                NetworkErrorKind::ReadTimeout,
                None,
                "tls_read",
            )
            .await;
            match res {
                Ok(n) => {
                    buf.truncate(n);
                    write_str(String::from_utf8_lossy(&buf).into_owned())
                }
                Err(e) => record_err_str(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_alpn_protocol(stream_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(s) = tls_stream_store().with_ref(stream_h, Arc::clone) else {
            return write_str(String::new());
        };
        let proto = global_runtime().block_on(async move {
            let guard = s.lock().await;
            guard.alpn_protocol().unwrap_or_default()
        });
        write_str(proto)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_protocol_version(stream_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(s) = tls_stream_store().with_ref(stream_h, Arc::clone) else {
            return write_str(String::new());
        };
        let ver = global_runtime().block_on(async move {
            let guard = s.lock().await;
            guard.tls_version().unwrap_or_default().to_string()
        });
        write_str(ver)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_shutdown(stream_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(s) = tls_stream_store().remove(stream_h) else {
            return register_rust_future(async { -1 });
        };
        spawn_net_future(async move {
            let mut guard = s.lock().await;
            match crate::async_rt::io::AsyncWriteExt::shutdown(&mut *guard).await {
                Ok(()) => 0,
                Err(e) => record_err(NetworkError::from_io(e, NetworkErrorKind::TlsError)),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_close(stream_h: i64) -> i64 {
    ffi_i64(|| {
        if tls_stream_store().remove(stream_h).is_some() {
            0
        } else {
            -1
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_listen_pem(addr_h: u64, cert_h: u64, key_h: u64, alpn_h: u64) -> i64 {
    ffi_i64(|| {
        let addr_str = read_str(addr_h);
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return record_err(NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                format!("invalid TLS listen address: '{addr_str}'"),
            ));
        };
        let mut cfg = TlsServerConfig::from_pem(
            runtime_handle_to_bytes(cert_h),
            runtime_handle_to_bytes(key_h),
        );
        cfg.alpn_protocols = parse_alpn_csv(&read_str(alpn_h));
        match AsyncTlsListener::bind(addr, SocketConfig::default(), 1024, &cfg) {
            Ok(l) => tls_listener_store().insert(Arc::new(l)),
            Err(e) => record_err(e),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_listen_files(
    addr_h: u64,
    cert_path_h: u64,
    key_path_h: u64,
    alpn_h: u64,
) -> i64 {
    ffi_i64(|| {
        let addr_str = read_str(addr_h);
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return record_err(NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                format!("invalid TLS listen address: '{addr_str}'"),
            ));
        };
        let cert_pem = match std::fs::read(read_str(cert_path_h)) {
            Ok(b) => b,
            Err(e) => {
                return record_err(NetworkError::from_io(e, NetworkErrorKind::CertificateError));
            }
        };
        let key_pem = match std::fs::read(read_str(key_path_h)) {
            Ok(b) => b,
            Err(e) => {
                return record_err(NetworkError::from_io(e, NetworkErrorKind::CertificateError));
            }
        };
        let mut cfg = TlsServerConfig::from_pem(cert_pem, key_pem);
        cfg.alpn_protocols = parse_alpn_csv(&read_str(alpn_h));
        match AsyncTlsListener::bind(addr, SocketConfig::default(), 1024, &cfg) {
            Ok(l) => tls_listener_store().insert(Arc::new(l)),
            Err(e) => record_err(e),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_listener_port(listener_h: i64) -> i64 {
    ffi_i64(|| {
        tls_listener_store()
            .with_ref(listener_h, |l| {
                l.local_addr().map(|a| a.port() as i64).unwrap_or(-1)
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_accept(listener_h: i64, timeout_ms: i64, cancel_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(l) = tls_listener_store().with_ref(listener_h, Arc::clone) else {
            return register_rust_future(async { -1 });
        };
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            match l.accept(opt_timeout(timeout_ms), cancel.as_ref()).await {
                Ok((tls, _peer)) => tls_stream_store().insert(Arc::new(AsyncMutex::new(tls))),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_listener_close(listener_h: i64) -> i64 {
    ffi_i64(|| {
        if let Some(l) = tls_listener_store().remove(listener_h) {
            l.initiate_shutdown();
            0
        } else {
            -1
        }
    })
}

// ===========================================================================
// 4. HTTP/1.1 & HTTPS Client, Builder, Streaming, Pool & Server (`std:http`)
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_client_new() -> i64 {
    ffi_i64(|| http_client_store().insert(Arc::new(HttpClient::new(HttpClientConfig::default()))))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_client_with_ca_pem(ca_pem_h: u64) -> i64 {
    ffi_i64(|| {
        let mut cfg = HttpClientConfig::default();
        cfg.tls
            .custom_ca_pems
            .push(runtime_handle_to_bytes(ca_pem_h));
        http_client_store().insert(Arc::new(HttpClient::new(cfg)))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_client_with_ca_file(path_h: u64) -> i64 {
    ffi_i64(|| {
        let path = read_str(path_h);
        match std::fs::read(&path) {
            Ok(pem) => {
                let mut cfg = HttpClientConfig::default();
                cfg.tls.custom_ca_pems.push(pem);
                http_client_store().insert(Arc::new(HttpClient::new(cfg)))
            }
            Err(e) => record_err(NetworkError::from_io(e, NetworkErrorKind::CertificateError)),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_client_configured(
    max_per_host: i64,
    max_idle: i64,
    max_active: i64,
    max_redirects: i64,
) -> i64 {
    ffi_i64(|| {
        let mut cfg = HttpClientConfig::default();
        if max_per_host > 0 {
            cfg.pool.max_idle_per_host = max_per_host as usize;
        }
        if max_idle > 0 {
            cfg.pool.max_idle_global = max_idle as usize;
        }
        if max_active > 0 {
            cfg.pool.max_active_connections = max_active as usize;
        }
        cfg.redirect_policy = if max_redirects <= 0 {
            RedirectPolicy::None
        } else {
            RedirectPolicy::Limited(max_redirects as usize)
        };
        http_client_store().insert(Arc::new(HttpClient::new(cfg)))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_client_pool_idle(client_h: i64) -> i64 {
    ffi_i64(|| {
        http_client_store()
            .with_ref(client_h, |c| c.pool().stats().idle_connections as i64)
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_client_pool_active(client_h: i64) -> i64 {
    ffi_i64(|| {
        http_client_store()
            .with_ref(client_h, |c| c.pool().stats().active_connections as i64)
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_client_pool_cleanup(client_h: i64) -> i64 {
    ffi_i64(|| {
        http_client_store()
            .with_ref(client_h, |c| c.pool().cleanup_expired() as i64)
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_client_close(client_h: i64) -> i64 {
    ffi_i64(|| {
        if let Some(c) = http_client_store().remove(client_h) {
            c.shutdown();
            0
        } else {
            -1
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_request_new(method_h: u64, url_h: u64) -> i64 {
    ffi_i64(|| {
        let req = HttpRequest::new(read_str(method_h), read_str(url_h));
        http_req_store().insert(req)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_request_header(req_h: i64, name_h: u64, val_h: u64) -> i64 {
    ffi_i64(|| {
        let name = read_str(name_h);
        let val = read_str(val_h);
        http_req_store()
            .with_mut(req_h, |r| match r.headers.insert(name, val) {
                Ok(()) => req_h,
                Err(e) => record_err(e),
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_request_query(req_h: i64, key_h: u64, val_h: u64) -> i64 {
    ffi_i64(|| {
        let k = read_str(key_h);
        let v = read_str(val_h);
        http_req_store()
            .with_mut(req_h, |r| {
                r.query_params.push((k, v));
                req_h
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_request_body(req_h: i64, body_h: u64) -> i64 {
    ffi_i64(|| {
        let bytes = runtime_handle_to_bytes(body_h);
        http_req_store()
            .with_mut(req_h, |r| {
                r.body = bytes;
                req_h
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_request_json(req_h: i64, json_h: u64) -> i64 {
    ffi_i64(|| {
        let bytes = runtime_handle_to_bytes(json_h);
        http_req_store()
            .with_mut(req_h, |r| {
                let _ = r.headers.insert("Content-Type", "application/json");
                r.body = bytes;
                req_h
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_request_timeout(req_h: i64, timeout_ms: i64) -> i64 {
    ffi_i64(|| {
        http_req_store()
            .with_mut(req_h, |r| {
                r.timeout = opt_timeout(timeout_ms);
                req_h
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_request_send(client_h: i64, req_h: i64, cancel_h: i64) -> i64 {
    ffi_i64(|| {
        let client = if client_h > 0 {
            match http_client_store().with_ref(client_h, Arc::clone) {
                Some(c) => c,
                None => return register_rust_future(async { -1 }),
            }
        } else {
            default_http_client()
        };
        let Some(req) = http_req_store().remove(req_h) else {
            return register_rust_future(async { -1 });
        };
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            match client.send(req, cancel.as_ref()).await {
                Ok(resp) => http_resp_store().insert(resp),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_request_send_streaming(
    client_h: i64,
    req_h: i64,
    cancel_h: i64,
) -> i64 {
    ffi_i64(|| {
        let client = if client_h > 0 {
            match http_client_store().with_ref(client_h, Arc::clone) {
                Some(c) => c,
                None => return register_rust_future(async { -1 }),
            }
        } else {
            default_http_client()
        };
        let Some(req) = http_req_store().remove(req_h) else {
            return register_rust_future(async { -1 });
        };
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            match client.send_streaming(req, cancel.as_ref()).await {
                Ok(sresp) => {
                    http_stream_resp_store().insert(Arc::new(AsyncMutex::new(Some(sresp))))
                }
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_request_send_chunked(
    client_h: i64,
    req_h: i64,
    chunks_h: u64,
    cancel_h: i64,
) -> i64 {
    ffi_i64(|| {
        let client = if client_h > 0 {
            match http_client_store().with_ref(client_h, Arc::clone) {
                Some(c) => c,
                None => return register_rust_future(async { -1 }),
            }
        } else {
            default_http_client()
        };
        let Some(req) = http_req_store().remove(req_h) else {
            return register_rust_future(async { -1 });
        };
        let raw_chunks = read_str(chunks_h);
        let chunks: Vec<Vec<u8>> = raw_chunks
            .split('|')
            .filter(|s| !s.is_empty())
            .map(|s| s.as_bytes().to_vec())
            .collect();
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            match client
                .send_chunked_upload(req, chunks, cancel.as_ref())
                .await
            {
                Ok(resp) => http_resp_store().insert(resp),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_get(url_h: u64) -> i64 {
    ffi_i64(|| {
        let url = read_str(url_h);
        let client = default_http_client();
        spawn_net_future(async move {
            match client.send(HttpRequest::new("GET", url), None).await {
                Ok(resp) => http_resp_store().insert(resp),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_post(url_h: u64, body_h: u64) -> i64 {
    ffi_i64(|| {
        let url = read_str(url_h);
        let body = runtime_handle_to_bytes(body_h);
        let client = default_http_client();
        spawn_net_future(async move {
            let req = HttpRequest::new("POST", url).body_bytes(body);
            match client.send(req, None).await {
                Ok(resp) => http_resp_store().insert(resp),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_post_json(url_h: u64, json_h: u64) -> i64 {
    ffi_i64(|| {
        let url = read_str(url_h);
        let json_str = read_str(json_h);
        let client = default_http_client();
        spawn_net_future(async move {
            let req = match HttpRequest::new("POST", url).json(json_str) {
                Ok(r) => r,
                Err(e) => return record_err(e),
            };
            match client.send(req, None).await {
                Ok(resp) => http_resp_store().insert(resp),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_response_status(resp_h: i64) -> i64 {
    ffi_i64(|| {
        http_resp_store()
            .with_ref(resp_h, |r| r.status as i64)
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_response_body(resp_h: i64) -> i64 {
    ffi_i64(|| {
        let text = http_resp_store()
            .with_ref(resp_h, |r| r.body_text())
            .unwrap_or_default();
        write_str(text)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_response_header(resp_h: i64, name_h: u64) -> i64 {
    ffi_i64(|| {
        let name = read_str(name_h);
        let val = http_resp_store()
            .with_ref(resp_h, |r| r.headers.get(&name).unwrap_or("").to_string())
            .unwrap_or_default();
        write_str(val)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_response_final_url(resp_h: i64) -> i64 {
    ffi_i64(|| {
        let url = http_resp_store()
            .with_ref(resp_h, |r| r.final_url.clone())
            .unwrap_or_default();
        write_str(url)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_response_duration_ms(resp_h: i64) -> i64 {
    ffi_i64(|| {
        http_resp_store()
            .with_ref(resp_h, |r| (r.duration_us / 1000) as i64)
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_response_close(resp_h: i64) -> i64 {
    ffi_i64(|| {
        if http_resp_store().remove(resp_h).is_some() {
            0
        } else {
            -1
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_stream_status(sresp_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(sr) = http_stream_resp_store().with_ref(sresp_h, Arc::clone) else {
            return -1;
        };
        global_runtime().block_on(async move {
            let guard = sr.lock().await;
            guard.as_ref().map(|s| s.status as i64).unwrap_or(-1)
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_stream_read_chunk(sresp_h: i64, max_bytes: i64, cancel_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(sr) = http_stream_resp_store().with_ref(sresp_h, Arc::clone) else {
            return register_rust_future(async { write_str(String::new()) });
        };
        let cap = max_bytes.clamp(1, 16 * 1024 * 1024) as usize;
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            let mut guard = sr.lock().await;
            let Some(stream) = guard.as_mut() else {
                return write_str(String::new());
            };
            match stream.next_chunk(cap, cancel.as_ref()).await {
                Ok(Some(chunk)) => write_str(String::from_utf8_lossy(&chunk).into_owned()),
                Ok(None) => write_str(String::new()),
                Err(e) => record_err_str(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_stream_close(sresp_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(sr) = http_stream_resp_store().remove(sresp_h) else {
            return -1;
        };
        global_runtime().block_on(async move {
            let mut guard = sr.lock().await;
            if let Some(s) = guard.take() {
                s.finish();
            }
        });
        0
    })
}

// --- HTTP/1.1 & HTTPS Server + Router ---

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_server_new() -> i64 {
    ffi_i64(|| http_router_store().insert(HttpRouter::new()))
}

fn split_method_path(spec: &str) -> (&str, &str) {
    let trimmed = spec.trim();
    if let Some((m, p)) = trimmed.split_once(' ') {
        (m.trim(), p.trim())
    } else {
        ("GET", trimmed)
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_server_route_text(
    router_h: i64,
    method_path_h: u64,
    status: i64,
    body_h: u64,
) -> i64 {
    ffi_i64(|| {
        let spec = read_str(method_path_h);
        let (method, pattern) = split_method_path(&spec);
        let body = read_str(body_h);
        let st = status.clamp(100, 599) as u16;
        http_router_store()
            .with_mut(router_h, |router| {
                router.route(method, pattern, move |req| {
                    let mut rendered = body.clone();
                    for (k, v) in &req.params {
                        rendered = rendered.replace(&format!("{{{k}}}"), v);
                    }
                    async move { HttpResponse::text(st, rendered) }
                });
                0
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_server_route_json(
    router_h: i64,
    method_path_h: u64,
    status: i64,
    json_h: u64,
) -> i64 {
    ffi_i64(|| {
        let spec = read_str(method_path_h);
        let (method, pattern) = split_method_path(&spec);
        let json = read_str(json_h);
        let st = status.clamp(100, 599) as u16;
        http_router_store()
            .with_mut(router_h, |router| {
                router.route(method, pattern, move |_req| {
                    let body = json.clone();
                    async move { HttpResponse::json(st, body) }
                });
                0
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_server_route_echo(
    router_h: i64,
    method_h: u64,
    pattern_h: u64,
) -> i64 {
    ffi_i64(|| {
        let method = read_str(method_h);
        let pattern = read_str(pattern_h);
        http_router_store()
            .with_mut(router_h, |router| {
                router.route(&method, &pattern, move |req| async move {
                    let body_s = String::from_utf8_lossy(&req.body);
                    let hdr_custom = req.headers.get("X-Custom").unwrap_or("");
                    let out = if hdr_custom.is_empty() {
                        format!("{} {} {}", req.method, req.path, body_s)
                    } else {
                        format!(
                            "{} {} [X-Custom={}] {}",
                            req.method, req.path, hdr_custom, body_s
                        )
                    };
                    let mut resp = HttpResponse::text(200, out.trim_end().to_string());
                    if let Some(ct) = req.headers.get("Content-Type") {
                        let _ = resp.headers.insert("Content-Type", ct);
                    }
                    resp
                });
                0
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_server_route_delay(
    router_h: i64,
    method_path_h: u64,
    delay_ms: i64,
    body_h: u64,
) -> i64 {
    ffi_i64(|| {
        let spec = read_str(method_path_h);
        let (method, pattern) = split_method_path(&spec);
        let body = read_str(body_h);
        let ms = delay_ms.max(0) as u64;
        http_router_store()
            .with_mut(router_h, |router| {
                router.route(method, pattern, move |_req| {
                    let b = body.clone();
                    async move {
                        crate::async_rt::sleep(Duration::from_millis(ms)).await;
                        HttpResponse::text(200, b)
                    }
                });
                0
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_server_start(router_h: i64, addr_h: u64) -> i64 {
    ffi_i64(|| {
        let Some(router) = http_router_store().remove(router_h) else {
            return -1;
        };
        let addr_str = read_str(addr_h);
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return record_err(NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                format!("invalid HTTP server address: '{addr_str}'"),
            ));
        };
        let srv = match HttpServer::bind(addr, HttpServerConfig::default(), router) {
            Ok(s) => Arc::new(s),
            Err(e) => return record_err(e),
        };
        let port = srv.local_addr().map(|a| a.port()).unwrap_or(0);
        let srv_bg = Arc::clone(&srv);
        drop(global_runtime().spawn(async move {
            let _ = srv_bg.run().await;
        }));
        running_http1_store().insert(RunningHttp1Server { server: srv, port })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_server_start_tls_files(
    router_h: i64,
    addr_h: u64,
    cert_path_h: u64,
    key_path_h: u64,
) -> i64 {
    ffi_i64(|| {
        let Some(router) = http_router_store().remove(router_h) else {
            return -1;
        };
        let addr_str = read_str(addr_h);
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return record_err(NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                format!("invalid HTTPS server address: '{addr_str}'"),
            ));
        };
        let cert_pem = match std::fs::read(read_str(cert_path_h)) {
            Ok(b) => b,
            Err(e) => {
                return record_err(NetworkError::from_io(e, NetworkErrorKind::CertificateError));
            }
        };
        let key_pem = match std::fs::read(read_str(key_path_h)) {
            Ok(b) => b,
            Err(e) => {
                return record_err(NetworkError::from_io(e, NetworkErrorKind::CertificateError));
            }
        };
        let mut tls_cfg = TlsServerConfig::from_pem(cert_pem, key_pem);
        tls_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
        let srv = match HttpServer::bind_tls(addr, HttpServerConfig::default(), &tls_cfg, router) {
            Ok(s) => Arc::new(s),
            Err(e) => return record_err(e),
        };
        let port = srv.local_addr().map(|a| a.port()).unwrap_or(0);
        let srv_bg = Arc::clone(&srv);
        drop(global_runtime().spawn(async move {
            let _ = srv_bg.run().await;
        }));
        running_http1_store().insert(RunningHttp1Server { server: srv, port })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_server_port(running_h: i64) -> i64 {
    ffi_i64(|| {
        running_http1_store()
            .with_ref(running_h, |r| r.port as i64)
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_server_shutdown(running_h: i64) -> i64 {
    ffi_i64(|| {
        if let Some(r) = running_http1_store().remove(running_h) {
            r.server.initiate_shutdown();
            0
        } else {
            -1
        }
    })
}

// ===========================================================================
// 5. HTTP/2 Client & Server (`std:http` H2 APIs)
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_h2_connect_h2c(addr_h: u64, authority_h: u64, cancel_h: i64) -> i64 {
    ffi_i64(|| {
        let addr_str = read_str(addr_h);
        let auth = read_str(authority_h);
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            let Ok(addr) = addr_str.parse::<SocketAddr>() else {
                return record_err(NetworkError::new(
                    NetworkErrorKind::InvalidAddress,
                    format!("invalid HTTP/2 address: '{addr_str}'"),
                ));
            };
            match Http2Client::connect_h2c(addr, &auth, cancel.as_ref()).await {
                Ok(c) => h2_client_store().insert(Arc::new(c)),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_h2_connect_tls_file(
    addr_h: u64,
    server_name_h: u64,
    ca_path_h: u64,
    cancel_h: i64,
) -> i64 {
    ffi_i64(|| {
        let addr_str = read_str(addr_h);
        let sni = read_str(server_name_h);
        let ca_path = read_str(ca_path_h);
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            let Ok(addr) = addr_str.parse::<SocketAddr>() else {
                return record_err(NetworkError::new(
                    NetworkErrorKind::InvalidAddress,
                    format!("invalid HTTP/2 TLS address: '{addr_str}'"),
                ));
            };
            let mut tls_cfg = TlsClientConfig::default();
            if !ca_path.is_empty() {
                match std::fs::read(&ca_path) {
                    Ok(pem) => tls_cfg.custom_ca_pems.push(pem),
                    Err(e) => {
                        return record_err(NetworkError::from_io(
                            e,
                            NetworkErrorKind::CertificateError,
                        ));
                    }
                }
            }
            match Http2Client::connect_tls(addr, &sni, tls_cfg, cancel.as_ref()).await {
                Ok(Http2ConnectOutcome::Http2(c)) => h2_client_store().insert(Arc::new(c)),
                Ok(Http2ConnectOutcome::FallbackHttp1(_)) => record_err(NetworkError::new(
                    NetworkErrorKind::HttpProtocolError,
                    "server negotiated http/1.1 instead of h2 via ALPN",
                )),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_h2_request(
    h2_h: i64,
    method_path_h: u64,
    body_h: u64,
    timeout_ms: i64,
) -> i64 {
    ffi_i64(|| {
        let Some(client) = h2_client_store().with_ref(h2_h, Arc::clone) else {
            return register_rust_future(async { -1 });
        };
        let spec = read_str(method_path_h);
        let (method_s, path_s) = split_method_path(&spec);
        let method = method_s.to_string();
        let path = path_s.to_string();
        let body = runtime_handle_to_bytes(body_h);
        spawn_net_future(async move {
            match client
                .request(
                    &method,
                    &path,
                    HttpHeaders::new(),
                    body,
                    opt_timeout(timeout_ms),
                    None,
                )
                .await
            {
                Ok(resp) => http_resp_store().insert(resp),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_h2_request_cancel(
    h2_h: i64,
    method_path_h: u64,
    body_h: u64,
    cancel_h: i64,
) -> i64 {
    ffi_i64(|| {
        let Some(client) = h2_client_store().with_ref(h2_h, Arc::clone) else {
            return register_rust_future(async { -1 });
        };
        let spec = read_str(method_path_h);
        let (method_s, path_s) = split_method_path(&spec);
        let method = method_s.to_string();
        let path = path_s.to_string();
        let body = runtime_handle_to_bytes(body_h);
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            match client
                .request(
                    &method,
                    &path,
                    HttpHeaders::new(),
                    body,
                    None,
                    cancel.as_ref(),
                )
                .await
            {
                Ok(resp) => http_resp_store().insert(resp),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_h2_ping(h2_h: i64, timeout_ms: i64) -> i64 {
    ffi_i64(|| {
        let Some(client) = h2_client_store().with_ref(h2_h, Arc::clone) else {
            return register_rust_future(async { -1 });
        };
        spawn_net_future(async move {
            match client.ping(*b"ADESHP21", opt_timeout(timeout_ms)).await {
                Ok(echo) if &echo == b"ADESHP21" => 1,
                Ok(_) => 0,
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_h2_close(h2_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(client) = h2_client_store().remove(h2_h) else {
            return register_rust_future(async { -1 });
        };
        spawn_net_future(async move {
            client.shutdown().await;
            0
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_h2_server_start_h2c(router_h: i64, addr_h: u64) -> i64 {
    ffi_i64(|| {
        let Some(router) = http_router_store().remove(router_h) else {
            return -1;
        };
        let addr_str = read_str(addr_h);
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return record_err(NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                format!("invalid HTTP/2 h2c server address: '{addr_str}'"),
            ));
        };
        let srv = match Http2Server::bind_h2c(addr, router) {
            Ok(s) => Arc::new(s),
            Err(e) => return record_err(e),
        };
        let port = srv.local_addr().map(|a| a.port()).unwrap_or(0);
        let srv_bg = Arc::clone(&srv);
        drop(global_runtime().spawn(async move {
            let _ = srv_bg.run().await;
        }));
        running_h2_store().insert(RunningH2Server { server: srv, port })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_h2_server_start_tls_files(
    router_h: i64,
    addr_h: u64,
    cert_path_h: u64,
    key_path_h: u64,
) -> i64 {
    ffi_i64(|| {
        let Some(router) = http_router_store().remove(router_h) else {
            return -1;
        };
        let addr_str = read_str(addr_h);
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return record_err(NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                format!("invalid HTTP/2 TLS server address: '{addr_str}'"),
            ));
        };
        let cert_pem = match std::fs::read(read_str(cert_path_h)) {
            Ok(b) => b,
            Err(e) => {
                return record_err(NetworkError::from_io(e, NetworkErrorKind::CertificateError));
            }
        };
        let key_pem = match std::fs::read(read_str(key_path_h)) {
            Ok(b) => b,
            Err(e) => {
                return record_err(NetworkError::from_io(e, NetworkErrorKind::CertificateError));
            }
        };
        let mut tls_cfg = TlsServerConfig::from_pem(cert_pem, key_pem);
        tls_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let srv = match Http2Server::bind_tls(addr, tls_cfg, router) {
            Ok(s) => Arc::new(s),
            Err(e) => return record_err(e),
        };
        let port = srv.local_addr().map(|a| a.port()).unwrap_or(0);
        let srv_bg = Arc::clone(&srv);
        drop(global_runtime().spawn(async move {
            let _ = srv_bg.run().await;
        }));
        running_h2_store().insert(RunningH2Server { server: srv, port })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_h2_server_port(running_h: i64) -> i64 {
    ffi_i64(|| {
        running_h2_store()
            .with_ref(running_h, |r| r.port as i64)
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_h2_server_shutdown(running_h: i64) -> i64 {
    ffi_i64(|| {
        if let Some(r) = running_h2_store().remove(running_h) {
            r.server.initiate_shutdown();
            0
        } else {
            -1
        }
    })
}

// ===========================================================================
// 5b. HTTP/3 Client & Server (`std:http` H3 APIs) — quinn-proto + Phase 20 UDP
// ===========================================================================

/// Return the HTTP/3 ALPN identifier (`h3`) as a runtime string handle.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_h3_alpn() -> i64 {
    ffi_i64(|| write_str(String::from_utf8_lossy(H3_ALPN).into_owned()))
}

/// `1` when this runtime uses static-table-only QPACK (dynamic capacity = 0).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_h3_qpack_static_only() -> i64 {
    ffi_i64(|| i64::from(crate::net::http3::H3_QPACK_STATIC_ONLY))
}

/// One-shot HTTP/3 request over QUIC/TLS 1.3.
///
/// `method_url_h` is `"METHOD https://host/path"` (space-separated) or a bare
/// `https://...` URL (defaults to GET). `ca_pem_or_path_h` may be empty, a PEM
/// blob containing `BEGIN CERTIFICATE`, or a filesystem path to a CA PEM.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_h3_request(
    method_url_h: u64,
    body_h: u64,
    ca_pem_or_path_h: u64,
    cancel_h: i64,
) -> i64 {
    ffi_i64(|| {
        let spec = read_str(method_url_h);
        let body = runtime_handle_to_bytes(body_h);
        let ca = read_str(ca_pem_or_path_h);
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            let (method, url) = {
                let trimmed = spec.trim();
                if let Some((m, rest)) = trimmed.split_once(' ') {
                    if rest.trim_start().starts_with("https://") {
                        (m.to_string(), rest.trim_start().to_string())
                    } else {
                        ("GET".to_string(), trimmed.to_string())
                    }
                } else {
                    ("GET".to_string(), trimmed.to_string())
                }
            };
            let mut tls = TlsClientConfig::default().with_tls13_only();
            if !ca.is_empty() {
                if ca.contains("BEGIN CERTIFICATE") {
                    tls = tls.with_custom_ca_pem(ca.into_bytes());
                } else {
                    match std::fs::read(&ca) {
                        Ok(pem) => tls = tls.with_custom_ca_pem(pem),
                        Err(e) => {
                            return record_err(NetworkError::from_io(
                                e,
                                NetworkErrorKind::CertificateError,
                            ));
                        }
                    }
                }
            }
            let client = Http3Client::new(tls);
            let mut req = HttpRequest::new(&method, url);
            if !body.is_empty() {
                req.body = body;
            }
            match client.request(&req, cancel.as_ref()).await {
                Ok(resp) => http_resp_store().insert(resp),
                Err(e) => record_err(e),
            }
        })
    })
}

fn start_h3_server(
    router_h: i64,
    addr_str: &str,
    cert_src: &str,
    key_src: &str,
    is_pem_text: bool,
) -> i64 {
    let Some(router) = http_router_store().remove(router_h) else {
        return -1;
    };
    let Ok(addr) = addr_str.parse::<SocketAddr>() else {
        return record_err(NetworkError::new(
            NetworkErrorKind::InvalidAddress,
            format!("invalid HTTP/3 server address: '{addr_str}'"),
        ));
    };
    let cert_pem = if is_pem_text {
        cert_src.as_bytes().to_vec()
    } else {
        match std::fs::read(cert_src) {
            Ok(b) => b,
            Err(e) => {
                return record_err(NetworkError::from_io(e, NetworkErrorKind::CertificateError));
            }
        }
    };
    let key_pem = if is_pem_text {
        key_src.as_bytes().to_vec()
    } else {
        match std::fs::read(key_src) {
            Ok(b) => b,
            Err(e) => {
                return record_err(NetworkError::from_io(e, NetworkErrorKind::CertificateError));
            }
        }
    };
    let tls_cfg = TlsServerConfig::from_pem(cert_pem, key_pem);
    let cancel = crate::async_rt::scope::AsyncCancellationToken::new();
    let cancel_srv = cancel.clone();
    let router = Arc::new(router);

    let bound = global_runtime().block_on(async {
        let srv = Http3Server::bind(addr, tls_cfg).await?;
        let port = srv.local_addr()?.port();
        Ok::<_, NetworkError>((srv, port))
    });
    let (srv, port) = match bound {
        Ok(v) => v,
        Err(e) => return record_err(e),
    };

    let handle = Arc::new(H3ShutdownHandle {
        shutdown: srv.shutdown_flag(),
        cancel,
    });
    drop(global_runtime().spawn(async move {
        let _ = srv.serve_router(router, Some(cancel_srv)).await;
    }));
    running_h3_store().insert(RunningH3Server { handle, port })
}

/// Start an HTTP/3 server with a previously configured HTTP router and TLS PEM files.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_h3_server_start_tls_files(
    router_h: i64,
    addr_h: u64,
    cert_path_h: u64,
    key_path_h: u64,
) -> i64 {
    ffi_i64(|| {
        start_h3_server(
            router_h,
            &read_str(addr_h),
            &read_str(cert_path_h),
            &read_str(key_path_h),
            false,
        )
    })
}

/// Start an HTTP/3 server with inline PEM certificate/key material.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_h3_server_start_tls_pem(
    router_h: i64,
    addr_h: u64,
    cert_pem_h: u64,
    key_pem_h: u64,
) -> i64 {
    ffi_i64(|| {
        start_h3_server(
            router_h,
            &read_str(addr_h),
            &read_str(cert_pem_h),
            &read_str(key_pem_h),
            true,
        )
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_h3_server_port(running_h: i64) -> i64 {
    ffi_i64(|| {
        running_h3_store()
            .with_ref(running_h, |r| r.port as i64)
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_h3_server_shutdown(running_h: i64) -> i64 {
    ffi_i64(|| {
        if let Some(r) = running_h3_store().remove(running_h) {
            r.handle.initiate_shutdown();
            0
        } else {
            -1
        }
    })
}

// ===========================================================================
// 6. WebSocket (`std:websocket`)
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_ws_connect(url_h: u64, timeout_ms: i64, cancel_h: i64) -> i64 {
    ffi_i64(|| {
        let url = read_str(url_h);
        let mut cfg = WsConfig::default();
        if let Some(t) = opt_timeout(timeout_ms) {
            cfg.handshake_timeout = Some(t);
            cfg.io_timeout = Some(t);
        }
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            match WebSocketConnection::connect(&url, &HttpHeaders::new(), cfg, cancel.as_ref())
                .await
            {
                Ok(ws) => ws_conn_store().insert(Arc::new(AsyncMutex::new(ws))),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_ws_connect_tls_file(
    url_h: u64,
    ca_path_h: u64,
    timeout_ms: i64,
    cancel_h: i64,
) -> i64 {
    ffi_i64(|| {
        let url = read_str(url_h);
        let ca_path = read_str(ca_path_h);
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            let mut cfg = WsConfig::default();
            if let Some(t) = opt_timeout(timeout_ms) {
                cfg.handshake_timeout = Some(t);
                cfg.io_timeout = Some(t);
            }
            if !ca_path.is_empty() {
                match std::fs::read(&ca_path) {
                    Ok(pem) => cfg.tls.custom_ca_pems.push(pem),
                    Err(e) => {
                        return record_err(NetworkError::from_io(
                            e,
                            NetworkErrorKind::CertificateError,
                        ));
                    }
                }
            }
            match WebSocketConnection::connect(&url, &HttpHeaders::new(), cfg, cancel.as_ref())
                .await
            {
                Ok(ws) => ws_conn_store().insert(Arc::new(AsyncMutex::new(ws))),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_ws_send_text(ws_h: i64, text_h: u64, cancel_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(ws) = ws_conn_store().with_ref(ws_h, Arc::clone) else {
            return register_rust_future(async { -1 });
        };
        let text = read_str(text_h);
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            let mut guard = ws.lock().await;
            match guard.send_text(&text, cancel.as_ref()).await {
                Ok(()) => text.len() as i64,
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_ws_send_ping(ws_h: i64, payload_h: u64, cancel_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(ws) = ws_conn_store().with_ref(ws_h, Arc::clone) else {
            return register_rust_future(async { -1 });
        };
        let data = runtime_handle_to_bytes(payload_h);
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            let mut guard = ws.lock().await;
            match guard.send_ping(&data, cancel.as_ref()).await {
                Ok(()) => 0,
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_ws_recv_text(ws_h: i64, cancel_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(ws) = ws_conn_store().with_ref(ws_h, Arc::clone) else {
            return register_rust_future(async { write_str(String::new()) });
        };
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            let mut guard = ws.lock().await;
            match guard.recv(cancel.as_ref()).await {
                Ok(WsMessage::Text(t)) => write_str(t),
                Ok(WsMessage::Binary(b)) => write_str(String::from_utf8_lossy(&b).into_owned()),
                Ok(WsMessage::Pong(p)) => {
                    write_str(format!("PONG:{}", String::from_utf8_lossy(&p)))
                }
                Ok(WsMessage::Ping(p)) => {
                    write_str(format!("PING:{}", String::from_utf8_lossy(&p)))
                }
                Ok(WsMessage::Close(_)) => write_str(String::new()),
                Err(e) => record_err_str(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_ws_close(ws_h: i64, code: i64, reason_h: u64) -> i64 {
    ffi_i64(|| {
        let Some(ws) = ws_conn_store().remove(ws_h) else {
            return register_rust_future(async { -1 });
        };
        let reason = read_str(reason_h);
        let c = if (1000..=4999).contains(&code) {
            code as u16
        } else {
            1000
        };
        spawn_net_future(async move {
            let mut guard = ws.lock().await;
            match guard.close(c, &reason, None).await {
                Ok(()) => 0,
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_ws_server_bind(addr_h: u64) -> i64 {
    ffi_i64(|| {
        let addr_str = read_str(addr_h);
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return record_err(NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                format!("invalid WebSocket bind address: '{addr_str}'"),
            ));
        };
        match WebSocketServer::bind(addr, WsConfig::default()) {
            Ok(s) => ws_srv_store().insert(Arc::new(s)),
            Err(e) => record_err(e),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_ws_server_bind_tls_files(
    addr_h: u64,
    cert_path_h: u64,
    key_path_h: u64,
) -> i64 {
    ffi_i64(|| {
        let addr_str = read_str(addr_h);
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return record_err(NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                format!("invalid WSS bind address: '{addr_str}'"),
            ));
        };
        let cert_pem = match std::fs::read(read_str(cert_path_h)) {
            Ok(b) => b,
            Err(e) => {
                return record_err(NetworkError::from_io(e, NetworkErrorKind::CertificateError));
            }
        };
        let key_pem = match std::fs::read(read_str(key_path_h)) {
            Ok(b) => b,
            Err(e) => {
                return record_err(NetworkError::from_io(e, NetworkErrorKind::CertificateError));
            }
        };
        let tls_cfg = TlsServerConfig::from_pem(cert_pem, key_pem);
        match WebSocketServer::bind_tls(addr, &tls_cfg, WsConfig::default()) {
            Ok(s) => ws_srv_store().insert(Arc::new(s)),
            Err(e) => record_err(e),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_ws_server_port(srv_h: i64) -> i64 {
    ffi_i64(|| {
        ws_srv_store()
            .with_ref(srv_h, |s| {
                s.local_addr().map(|a| a.port() as i64).unwrap_or(-1)
            })
            .unwrap_or(-1)
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_ws_server_accept(srv_h: i64, timeout_ms: i64, cancel_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(s) = ws_srv_store().with_ref(srv_h, Arc::clone) else {
            return register_rust_future(async { -1 });
        };
        let cancel = lookup_cancel_token(cancel_h);
        spawn_net_future(async move {
            match s.accept(opt_timeout(timeout_ms), cancel.as_ref()).await {
                Ok((ws, _peer)) => ws_conn_store().insert(Arc::new(AsyncMutex::new(ws))),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_ws_server_shutdown(srv_h: i64) -> i64 {
    ffi_i64(|| {
        if let Some(s) = ws_srv_store().remove(srv_h) {
            s.initiate_shutdown();
            0
        } else {
            -1
        }
    })
}

// ===========================================================================
// 7. Network Diagnostics & Observability (`std:net:diagnostics`)
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_snapshot_json() -> i64 {
    ffi_i64(|| write_str(global_net_metrics().snapshot().to_json()))
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_active_connections() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().active_connections as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_open_tcp() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().open_tcp_connections as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_total_requests() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().total_http_requests as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_bytes_tx() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().bytes_transmitted as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_bytes_rx() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().bytes_received as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_dns_hits() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().dns_cache_hits as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_dns_misses() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().dns_cache_misses as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_pool_hits() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().pool_hits as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_pool_misses() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().pool_misses as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_tls_handshakes() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().tls_handshakes as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_active_ws() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().active_websocket_connections as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_errors() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().connection_errors as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_timeouts() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().timeouts as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_cancelled() -> i64 {
    ffi_i64(|| global_net_metrics().snapshot().cancelled_requests as i64)
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_set_tracing(enabled: i64) -> i64 {
    ffi_i64(|| {
        global_net_metrics().set_tracing_enabled(enabled != 0);
        0
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_diag_trace_count() -> i64 {
    ffi_i64(|| global_net_metrics().trace_events().len() as i64)
}

// ===========================================================================
// 8. Unified OOP Module Handles & Runtime Object Construction / Invocation
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_module() -> u64 {
    crate::aot_store_value(crate::net::obj_bridge::build_net_module())
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_dns_module() -> u64 {
    crate::aot_store_value(crate::net::obj_bridge::build_dns_module())
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_module() -> u64 {
    crate::aot_store_value(crate::net::obj_bridge::build_tls_module())
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_module() -> u64 {
    crate::aot_store_value(crate::net::obj_bridge::build_http_module())
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_ws_module() -> u64 {
    crate::aot_store_value(crate::net::obj_bridge::build_ws_module())
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_url_module() -> u64 {
    crate::aot_store_value(crate::net::obj_bridge::build_url_module())
}

/// Construct a built-in networking/URL class (`new URL(...)`, `new HttpRouter()`, etc.).
///
/// # Safety
/// `args_ptr` must be null or point to `args_count` readable `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adesh_net_construct(
    cls_name_h: u64,
    args_ptr: *const u64,
    args_count: usize,
) -> u64 {
    let cls_name = read_str(cls_name_h);
    let raw_args = if args_ptr.is_null() || args_count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(args_ptr, args_count) }
    };
    let args: Vec<crate::RuntimeValue> =
        raw_args.iter().map(|&h| crate::unpack_aot_arg(h)).collect();
    match crate::net::obj_bridge::construct_named_class(&cls_name, &args) {
        Some(v) => crate::aot_store_value(v),
        None => crate::aot_store_value(crate::RuntimeValue::Null),
    }
}

/// Invoke either a `__net_callable` object (e.g. `SecurityPolicy()`, `URL(...)`)
/// or a regular Adesh function/closure pointer.
///
/// # Safety
/// `args_ptr` must be null or point to `args_count` readable `u64` words.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn adesh_net_invoke_callable(
    target_h: u64,
    args_ptr: *const u64,
    args_count: usize,
) -> u64 {
    let raw_args = if args_ptr.is_null() || args_count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(args_ptr, args_count) }
    };
    let target_val = crate::unpack_aot_arg(target_h);
    if let crate::RuntimeValue::Object(ref map) = target_val
        && let Some(crate::RuntimeValue::String(cname)) = map.get("__net_callable")
    {
        let args: Vec<crate::RuntimeValue> =
            raw_args.iter().map(|&h| crate::unpack_aot_arg(h)).collect();
        let res = crate::net::obj_bridge::invoke_named_callable(cname, &args);
        return crate::aot_store_value(res);
    }
    if let Some(function) = crate::closure::Callable::from_value(&target_val) {
        let iargs: Vec<i64> = raw_args.iter().map(|&h| h as i64).collect();
        return function.call(&iargs);
    }
    crate::aot_store_value(crate::RuntimeValue::Null)
}

// ===========================================================================
// 9. Extended Phase 21 C-ABI Primitives (DNSSEC, Happy Eyeballs, Policy, H3, WS)
// ===========================================================================

#[unsafe(no_mangle)]
pub extern "C" fn adesh_net_interfaces_json() -> i64 {
    ffi_i64(|| {
        let list = crate::net::policy::list_network_interfaces();
        let items: Vec<String> = list
            .into_iter()
            .map(|i| {
                let addrs: Vec<String> = i
                    .addresses
                    .into_iter()
                    .map(|a| format!("\"{a}\""))
                    .collect();
                format!(
                    "{{\"name\":\"{}\",\"is_up\":{},\"is_loopback\":{},\"addresses\":[{}]}}",
                    i.name,
                    i.is_up,
                    i.is_loopback,
                    addrs.join(",")
                )
            })
            .collect();
        write_str(format!("[{}]", items.join(",")))
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_dns_query_records_json(host_h: u64, rtype_h: u64) -> i64 {
    ffi_i64(|| {
        let host = read_str(host_h);
        let rtype_s = read_str(rtype_h);
        let Ok(rtype) = crate::net::dns::dns_type_from_str(&rtype_s) else {
            return register_rust_future(async { write_str("[]".to_string()) });
        };
        spawn_net_future(async move {
            match global_dns_resolver()
                .query_records(&host, rtype, None)
                .await
            {
                Ok(resp) => {
                    let entries: Vec<String> = resp
                        .records
                        .into_iter()
                        .map(|r| {
                            format!(
                                "{{\"name\":\"{}\",\"type\":\"{}\",\"ttl\":{}}}",
                                r.name,
                                crate::net::dns::dns_type_to_str(r.rtype),
                                r.ttl
                            )
                        })
                        .collect();
                    write_str(format!("[{}]", entries.join(",")))
                }
                Err(e) => record_err_str(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_dns_happy_eyeballs(host_h: u64, port: i64, timeout_ms: i64) -> i64 {
    ffi_i64(|| {
        let host = read_str(host_h);
        let p = port.clamp(1, 65_535) as u16;
        let mut cfg = SocketConfig::default();
        if timeout_ms > 0 {
            cfg.connect_timeout = Some(Duration::from_millis(timeout_ms as u64));
        }
        spawn_net_future(async move {
            match crate::net::dns::connect_happy_eyeballs(&host, p, cfg, None).await {
                Ok(conn) => tcp_conn_store().insert(Arc::new(AsyncMutex::new(conn))),
                Err(e) => record_err(e),
            }
        })
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_tls_generate_self_signed_json(cn_h: u64) -> i64 {
    ffi_i64(|| {
        let cn = read_str(cn_h);
        let cn_eff = if cn.is_empty() {
            "localhost".to_string()
        } else {
            cn
        };
        match crate::net::tls::generate_self_signed_cert(
            &cn_eff,
            &[cn_eff.clone(), "127.0.0.1".to_string()],
        ) {
            Ok((cert, key)) => {
                let c = String::from_utf8_lossy(&cert)
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n");
                let k = String::from_utf8_lossy(&key)
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('\n', "\\n");
                write_str(format!("{{\"cert_pem\":\"{c}\",\"key_pem\":\"{k}\"}}"))
            }
            Err(e) => record_err_str(e),
        }
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_http_gzip_compress(data_h: u64) -> i64 {
    ffi_i64(|| {
        let data = runtime_handle_to_bytes(data_h);
        match crate::net::http_ecosystem::compress_gzip(&data) {
            Ok(out) => write_str(String::from_utf8_lossy(&out).into_owned()),
            Err(e) => record_err_str(e),
        }
    })
}

// ===========================================================================
// 10. ATP — Adesh Transport Protocol (`std:atp` / `ATP`)
// ===========================================================================

struct AtpConnRef {
    engine: Arc<AtpEngine>,
    conn_id: ConnectionId,
}

fn atp_engine_store() -> &'static NetHandleStore<Arc<AtpEngine>> {
    static S: OnceLock<NetHandleStore<Arc<AtpEngine>>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn atp_conn_store() -> &'static NetHandleStore<AtpConnRef> {
    static S: OnceLock<NetHandleStore<AtpConnRef>> = OnceLock::new();
    S.get_or_init(NetHandleStore::new)
}

fn atp_record_err(msg: impl Into<String>) -> i64 {
    record_err(NetworkError::new(NetworkErrorKind::ConnectionReset, msg))
}

fn delivery_to_json(d: &Delivery) -> String {
    match d {
        Delivery::Connected { connection_id } => format!(
            "{{\"type\":\"connected\",\"connectionId\":{}}}",
            connection_id.0
        ),
        Delivery::Closed {
            connection_id,
            reason,
        } => {
            let r = reason.replace('\\', "\\\\").replace('"', "\\\"");
            format!(
                "{{\"type\":\"closed\",\"connectionId\":{},\"reason\":\"{r}\"}}",
                connection_id.0
            )
        }
        Delivery::Message {
            connection_id,
            stream_id,
            message_id,
            data,
        } => {
            let text = String::from_utf8_lossy(data)
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n");
            format!(
                "{{\"type\":\"message\",\"connectionId\":{},\"streamId\":{},\"messageId\":{},\"text\":\"{text}\"}}",
                connection_id.0, stream_id, message_id
            )
        }
        Delivery::Datagram {
            connection_id,
            data,
        } => {
            let text = String::from_utf8_lossy(data)
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n");
            format!(
                "{{\"type\":\"datagram\",\"connectionId\":{},\"text\":\"{text}\"}}",
                connection_id.0
            )
        }
        Delivery::StreamOpen {
            connection_id,
            stream_id,
        } => format!(
            "{{\"type\":\"streamOpen\",\"connectionId\":{},\"streamId\":{}}}",
            connection_id.0, stream_id
        ),
        Delivery::StreamClose {
            connection_id,
            stream_id,
        } => format!(
            "{{\"type\":\"streamClose\",\"connectionId\":{},\"streamId\":{}}}",
            connection_id.0, stream_id
        ),
        Delivery::Error {
            connection_id,
            error,
        } => {
            let cid = connection_id.map(|c| c.0).unwrap_or(0);
            let e = error.to_string().replace('\\', "\\\\").replace('"', "\\\"");
            format!("{{\"type\":\"error\",\"connectionId\":{cid},\"error\":\"{e}\"}}")
        }
    }
}

fn atp_parse_host_port(host_h: u64, port: i64) -> Result<SocketAddr, String> {
    let host = read_str(host_h);
    let host = if host.is_empty() {
        "127.0.0.1".to_string()
    } else {
        host
    };
    let port = port.clamp(0, 65_535) as u16;
    format!("{host}:{port}")
        .parse::<SocketAddr>()
        .map_err(|e| format!("invalid ATP address '{host}:{port}': {e}"))
}

/// Listen for ATP connections on `host:port` (port may be 0).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_atp_listen(addr_h: u64) -> i64 {
    ffi_i64(|| {
        let addr_str = read_str(addr_h);
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return atp_record_err(format!("invalid ATP listen address: '{addr_str}'"));
        };
        match AtpEngine::new_server(addr) {
            Ok(engine) => {
                engine.start();
                atp_engine_store().insert(engine)
            }
            Err(e) => atp_record_err(e.to_string()),
        }
    })
}

/// Listen for ATP connections given host string + port (avoids string+int concat).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_atp_listen_host_port(host_h: u64, port: i64) -> i64 {
    ffi_i64(|| match atp_parse_host_port(host_h, port) {
        Ok(addr) => match AtpEngine::new_server(addr) {
            Ok(engine) => {
                engine.start();
                atp_engine_store().insert(engine)
            }
            Err(e) => atp_record_err(e.to_string()),
        },
        Err(e) => atp_record_err(e),
    })
}

/// Connect an ATP client to `host:port`. Returns a connection handle.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_atp_connect(addr_h: u64) -> i64 {
    ffi_i64(|| {
        let addr_str = read_str(addr_h);
        let Ok(addr) = addr_str.parse::<SocketAddr>() else {
            return atp_record_err(format!("invalid ATP connect address: '{addr_str}'"));
        };
        match AtpEngine::new_client(addr) {
            Ok(engine) => match engine.ensure_client_handshake() {
                Ok(conn_id) => {
                    engine.start();
                    let _engine_h = atp_engine_store().insert(Arc::clone(&engine));
                    atp_conn_store().insert(AtpConnRef { engine, conn_id })
                }
                Err(e) => atp_record_err(e.to_string()),
            },
            Err(e) => atp_record_err(e.to_string()),
        }
    })
}

/// Connect an ATP client given host string + port (avoids string+int concat).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_atp_connect_host_port(host_h: u64, port: i64) -> i64 {
    ffi_i64(|| match atp_parse_host_port(host_h, port) {
        Ok(addr) => match AtpEngine::new_client(addr) {
            Ok(engine) => match engine.ensure_client_handshake() {
                Ok(conn_id) => {
                    engine.start();
                    let _engine_h = atp_engine_store().insert(Arc::clone(&engine));
                    atp_conn_store().insert(AtpConnRef { engine, conn_id })
                }
                Err(e) => atp_record_err(e.to_string()),
            },
            Err(e) => atp_record_err(e.to_string()),
        },
        Err(e) => atp_record_err(e),
    })
}

/// Non-blocking accept: returns a new connection handle, or 0 if none ready.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_atp_accept(engine_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(engine) = atp_engine_store().with_ref(engine_h, Arc::clone) else {
            return -1;
        };
        engine.poll_once();
        for d in engine.poll_deliveries() {
            if let Delivery::Connected { connection_id } = d {
                return atp_conn_store().insert(AtpConnRef {
                    engine: Arc::clone(&engine),
                    conn_id: connection_id,
                });
            }
        }
        0
    })
}

/// Local bound port for an ATP listen engine.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_atp_local_port(engine_h: i64) -> i64 {
    ffi_i64(|| {
        atp_engine_store()
            .with_ref(engine_h, |e| {
                e.local_addr().map(|a| a.port() as i64).unwrap_or(-1)
            })
            .unwrap_or(-1)
    })
}

/// Send a reliable+ordered message (2-arg convenience for NJIT / AOT).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_atp_send2(conn_h: i64, data_h: u64) -> i64 {
    adesh_atp_send(conn_h, data_h, -1)
}

/// Send a message on an ATP connection.
/// `flags`: bit0 = reliable, bit1 = ordered (both default on when flags < 0).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_atp_send(conn_h: i64, data_h: u64, flags: i64) -> i64 {
    ffi_i64(|| {
        let Some(conn) = atp_conn_store().with_ref(conn_h, |c| AtpConnRef {
            engine: Arc::clone(&c.engine),
            conn_id: c.conn_id,
        }) else {
            return -1;
        };
        let data = runtime_handle_to_bytes(data_h);
        let (reliable, ordered) = if flags < 0 {
            (true, true)
        } else {
            ((flags & 1) != 0, (flags & 2) != 0)
        };
        let stream_id = if conn.engine.is_server { 2 } else { 1 };
        conn.engine.submit_request(SendRequest::Message {
            connection_id: conn.conn_id,
            stream_id,
            data,
            reliable,
            ordered,
        });
        0
    })
}

/// Non-blocking recv: returns a JSON delivery string handle, or empty string if none.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_atp_recv(conn_h: i64) -> i64 {
    ffi_i64(|| {
        let Some(conn) = atp_conn_store().with_ref(conn_h, |c| AtpConnRef {
            engine: Arc::clone(&c.engine),
            conn_id: c.conn_id,
        }) else {
            return write_str(String::new());
        };
        conn.engine.poll_once();
        let deliveries = conn.engine.poll_deliveries();
        for d in deliveries {
            let matched = match &d {
                Delivery::Connected { connection_id }
                | Delivery::Closed { connection_id, .. }
                | Delivery::Message { connection_id, .. }
                | Delivery::Datagram { connection_id, .. }
                | Delivery::StreamOpen { connection_id, .. }
                | Delivery::StreamClose { connection_id, .. } => *connection_id == conn.conn_id,
                Delivery::Error { connection_id, .. } => {
                    connection_id.map(|c| c == conn.conn_id).unwrap_or(true)
                }
            };
            if matched {
                return write_str(delivery_to_json(&d));
            }
        }
        write_str(String::new())
    })
}

/// Async poll: wait up to `timeout_ms` for a delivery on a connection (Phase 20 timers).
#[unsafe(no_mangle)]
pub extern "C" fn adesh_atp_poll(conn_h: i64, timeout_ms: i64) -> i64 {
    ffi_i64(|| {
        let Some(conn) = atp_conn_store().with_ref(conn_h, |c| AtpConnRef {
            engine: Arc::clone(&c.engine),
            conn_id: c.conn_id,
        }) else {
            return register_rust_future(async { write_str(String::new()) });
        };
        let deadline = if timeout_ms > 0 {
            Duration::from_millis(timeout_ms as u64)
        } else {
            Duration::from_millis(50)
        };
        spawn_net_future(async move {
            let started = std::time::Instant::now();
            loop {
                conn.engine.poll_once();
                let deliveries = conn.engine.poll_deliveries();
                for d in deliveries {
                    let matched = match &d {
                        Delivery::Connected { connection_id }
                        | Delivery::Closed { connection_id, .. }
                        | Delivery::Message { connection_id, .. }
                        | Delivery::Datagram { connection_id, .. }
                        | Delivery::StreamOpen { connection_id, .. }
                        | Delivery::StreamClose { connection_id, .. } => {
                            *connection_id == conn.conn_id
                        }
                        Delivery::Error { connection_id, .. } => {
                            connection_id.map(|c| c == conn.conn_id).unwrap_or(true)
                        }
                    };
                    if matched {
                        return write_str(delivery_to_json(&d));
                    }
                }
                if started.elapsed() >= deadline {
                    return write_str(String::new());
                }
                crate::async_rt::timer::sleep(Duration::from_millis(5)).await;
            }
        })
    })
}

/// Close an ATP connection or listen engine handle.
#[unsafe(no_mangle)]
pub extern "C" fn adesh_atp_close(handle: i64) -> i64 {
    ffi_i64(|| {
        if let Some(conn) = atp_conn_store().remove(handle) {
            conn.engine.submit_request(SendRequest::Close {
                connection_id: conn.conn_id,
            });
            return 0;
        }
        if let Some(engine) = atp_engine_store().remove(handle) {
            engine.stop();
            return 0;
        }
        -1
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn adesh_atp_module() -> u64 {
    crate::aot_store_value(crate::net::obj_bridge::build_atp_module())
}

/// Method dispatch for raw C-ABI ATP handles.
///
/// Standalone AOT lowers `ATP.listen` / `ATP.connect` to integer handles.
/// The OOP example then calls `server.localPort()` and `conn.receive()` on
/// those integers, which the object bridge never sees. Return the same
/// shapes the object bridge uses so `typeof conn == "object"` holds.
pub(crate) fn dispatch_raw_atp_method(
    id: i64,
    method: &str,
    args: &[crate::RuntimeValue],
) -> Option<crate::RuntimeValue> {
    if id <= 0 {
        return None;
    }
    // Connection and engine stores allocate ids independently, so `close`
    // prefers a live connection and only then a listen engine.
    if matches!(method, "send" | "receive" | "recv" | "close" | "ping")
        && atp_conn_store().with_ref(id, |_| ()).is_some()
    {
        return Some(dispatch_raw_atp_conn(id, method, args));
    }
    if matches!(
        method,
        "accept" | "close" | "port" | "localPort" | "local_port"
    ) && atp_engine_store().with_ref(id, |_| ()).is_some()
    {
        return Some(dispatch_raw_atp_server(id, method));
    }
    None
}

pub(crate) fn dispatch_raw_atp_server_method(id: i64, method: &str) -> Option<crate::RuntimeValue> {
    atp_engine_store().with_ref(id, |_| ())?;
    Some(dispatch_raw_atp_server(id, method))
}

pub(crate) fn dispatch_raw_atp_conn_method(
    id: i64,
    method: &str,
    args: &[crate::RuntimeValue],
) -> Option<crate::RuntimeValue> {
    atp_conn_store().with_ref(id, |_| ())?;
    Some(dispatch_raw_atp_conn(id, method, args))
}

fn tagged_atp(kind: &str, id: i64) -> crate::RuntimeValue {
    let mut map = std::collections::BTreeMap::new();
    map.insert(
        "__net_kind".to_string(),
        crate::RuntimeValue::String(kind.to_string()),
    );
    map.insert("__net_id".to_string(), crate::RuntimeValue::Int(id));
    map.insert(
        "type".to_string(),
        crate::RuntimeValue::String(kind.to_string()),
    );
    crate::RuntimeValue::Object(map.into())
}

fn dispatch_raw_atp_server(id: i64, method: &str) -> crate::RuntimeValue {
    match method {
        "accept" => {
            let Some(engine) = atp_engine_store().with_ref(id, Arc::clone) else {
                return crate::RuntimeValue::Null;
            };
            engine.poll_once();
            for delivery in engine.poll_deliveries() {
                if let Delivery::Connected { connection_id } = delivery {
                    let conn_id = atp_conn_store().insert(AtpConnRef {
                        engine: Arc::clone(&engine),
                        conn_id: connection_id,
                    });
                    let mut map = match tagged_atp("AtpConnection", conn_id) {
                        crate::RuntimeValue::Object(map) => map,
                        _ => return crate::RuntimeValue::Null,
                    };
                    map.insert(
                        "connectionId".to_string(),
                        crate::RuntimeValue::Int(connection_id.0 as i64),
                    );
                    return crate::RuntimeValue::Object(map);
                }
            }
            crate::RuntimeValue::Null
        }
        "close" => {
            if let Some(engine) = atp_engine_store().remove(id) {
                engine.stop();
            }
            crate::RuntimeValue::Bool(true)
        }
        "port" | "localPort" | "local_port" => crate::RuntimeValue::Int(
            atp_engine_store()
                .with_ref(id, |engine| {
                    engine
                        .local_addr()
                        .map(|addr| addr.port() as i64)
                        .unwrap_or(-1)
                })
                .unwrap_or(-1),
        ),
        _ => crate::RuntimeValue::Null,
    }
}

fn dispatch_raw_atp_conn(
    id: i64,
    method: &str,
    args: &[crate::RuntimeValue],
) -> crate::RuntimeValue {
    match method {
        "send" => {
            let Some(conn) = atp_conn_store().with_ref(id, |conn| AtpConnRef {
                engine: Arc::clone(&conn.engine),
                conn_id: conn.conn_id,
            }) else {
                return crate::RuntimeValue::Bool(false);
            };
            let data = args
                .first()
                .map(|value| value.as_string().into_bytes())
                .unwrap_or_default();
            let stream_id = if conn.engine.is_server { 2 } else { 1 };
            conn.engine.submit_request(SendRequest::Message {
                connection_id: conn.conn_id,
                stream_id,
                data,
                reliable: true,
                ordered: true,
            });
            crate::RuntimeValue::Bool(true)
        }
        "receive" | "recv" => {
            let Some(conn) = atp_conn_store().with_ref(id, |conn| AtpConnRef {
                engine: Arc::clone(&conn.engine),
                conn_id: conn.conn_id,
            }) else {
                return crate::RuntimeValue::Null;
            };
            conn.engine.poll_once();
            for delivery in conn.engine.poll_deliveries() {
                let matched = match &delivery {
                    Delivery::Connected { connection_id }
                    | Delivery::Closed { connection_id, .. }
                    | Delivery::Message { connection_id, .. }
                    | Delivery::Datagram { connection_id, .. }
                    | Delivery::StreamOpen { connection_id, .. }
                    | Delivery::StreamClose { connection_id, .. } => *connection_id == conn.conn_id,
                    Delivery::Error { connection_id, .. } => {
                        connection_id.map(|c| c == conn.conn_id).unwrap_or(true)
                    }
                };
                if matched {
                    return crate::net::obj_bridge::delivery_to_runtime(&delivery);
                }
            }
            crate::RuntimeValue::Null
        }
        "close" => {
            if let Some(conn) = atp_conn_store().remove(id) {
                conn.engine.submit_request(SendRequest::Close {
                    connection_id: conn.conn_id,
                });
            }
            crate::RuntimeValue::Bool(true)
        }
        "ping" => {
            if let Some(conn) = atp_conn_store().with_ref(id, |conn| AtpConnRef {
                engine: Arc::clone(&conn.engine),
                conn_id: conn.conn_id,
            }) {
                conn.engine.submit_request(SendRequest::Ping {
                    connection_id: conn.conn_id,
                });
            }
            crate::RuntimeValue::Bool(true)
        }
        _ => crate::RuntimeValue::Null,
    }
}
