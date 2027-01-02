//! Unified OOP + Functional Runtime Object Bridge (`Net`, `DNS`, `TLS`, `HTTP`, `WebSocket`, `URL`).
//!
//! Backs both Standalone Native AOT (`adesh build`) and Native JIT (`--njit`) via
//! `crates/adesh-runtime/src/lib.rs::aot_call_method_impl` and C-ABI entry points in
//! `c_abi.rs`, sharing 100% of the Phase 21 production networking and pure-Rust URL engines.

use crate::fields::FieldMap;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use crate::async_rt::executor::global_runtime;
use crate::async_rt::sync::AsyncMutex;
use crate::native_abi;
use crate::net::atp::{AtpEngine, ConnectionId, Delivery, SendRequest};
use crate::net::dns::{
    DnsRecord, DnsRecordData, dns_type_from_str, dns_type_to_str, global_dns_resolver,
};
use crate::net::dnssec::{DnssecStatus, root_trust_anchors};
use crate::net::error::{NetworkError, NetworkErrorKind, set_last_network_error};
use crate::net::http_ecosystem::{
    CircuitBreaker, CookieJar, HttpVersionPolicy, LoadBalancer, LoadBalancerStrategy, MockClient,
    RateLimiter, ResponseCache, TestClient, compress_deflate, compress_gzip, decompress_deflate,
    decompress_gzip,
};
use crate::net::http1::{
    HttpClient, HttpClientConfig, HttpHeaders, HttpRequest, HttpResponse, HttpRouter, HttpServer,
    HttpServerConfig, RedirectPolicy,
};
use crate::net::http3::Http3Client;
use crate::net::policy::{
    CidrBlock, IpAddress, NetworkPolicy, SocketAddress, list_network_interfaces,
};
use crate::net::tcp_udp::{TcpConnection, TcpServer, UdpEndpoint};
use crate::net::tls::{
    AsyncTlsListener, AsyncTlsStream, TlsClientConfig, TlsMinVersion, TlsServerConfig,
    generate_self_signed_cert,
};
use crate::net::transport::{
    Connection, SecureStream, SocketConfig, read_some_stream, write_all_stream,
};
use crate::net::websocket::{
    WebSocketConnection, WebSocketRoomRegistry, WebSocketServer, WsConfig, WsMessage,
    compute_websocket_accept, generate_websocket_key,
};
use crate::url::builder::URLBuilder;
use crate::url::idna_punycode::{domain_to_ascii, domain_to_unicode};
use crate::url::pattern::URLPattern;
use crate::url::percent::{form_decode, form_encode, percent_decode, percent_encode};
use crate::url::query::QueryParams;
use crate::url::security::URLSecurityPolicy;
use crate::url::security::url_diff;
use crate::url::special_urls::{DataURL, create_data_url, from_file_path, to_file_path};
use crate::url::template::URLTemplate;
use crate::url::url_object::URL;
use crate::url::view::URLView;
use crate::{RuntimeValue, aot_store_value, aot_update_value, unpack_aot_arg};

// ---------------------------------------------------------------------------
// Generic Thread-Safe Handle Store
// ---------------------------------------------------------------------------

struct ObjStore<T> {
    next: AtomicI64,
    map: Mutex<HashMap<i64, T>>,
}

impl<T> ObjStore<T> {
    fn new() -> Self {
        Self {
            next: AtomicI64::new(1),
            map: Mutex::new(HashMap::new()),
        }
    }

    fn insert(&self, v: T) -> i64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut g) = self.map.lock() {
            g.insert(id, v);
        }
        id
    }

    fn with_ref<R>(&self, id: i64, f: impl FnOnce(&T) -> R) -> Option<R> {
        if id <= 0 {
            return None;
        }
        self.map.lock().ok()?.get(&id).map(f)
    }

    fn with_mut<R>(&self, id: i64, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        if id <= 0 {
            return None;
        }
        self.map.lock().ok()?.get_mut(&id).map(f)
    }

    fn remove(&self, id: i64) -> Option<T> {
        if id <= 0 {
            return None;
        }
        self.map.lock().ok()?.remove(&id)
    }
}

#[derive(Clone, Default)]
struct NativeRouterState {
    routes: Vec<(String, String, usize)>,
    middlewares: Vec<usize>,
}

#[derive(Clone)]
struct MockStubEntry {
    method: String,
    path: String,
    response: HttpResponse,
}

impl Default for MockStubEntry {
    fn default() -> Self {
        Self {
            method: String::new(),
            path: String::new(),
            response: HttpResponse::new(200, Vec::new()),
        }
    }
}

#[derive(Default)]
struct NativeMockClientState {
    stubs: Vec<MockStubEntry>,
    recorded: Vec<HttpRequest>,
}

#[derive(Default)]
#[allow(dead_code)]
struct NativeWsServerWrapper {
    server: Option<Arc<WebSocketServer>>,
    port: u16,
    bind_addr: String,
    tls_cert_pem: Option<Vec<u8>>,
    tls_key_pem: Option<Vec<u8>>,
    config: WsConfig,
    on_connection: Option<usize>,
    echo_started: bool,
    rooms: Arc<WebSocketRoomRegistry>,
}

fn ip_store() -> &'static ObjStore<IpAddress> {
    static S: OnceLock<ObjStore<IpAddress>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn cidr_store() -> &'static ObjStore<CidrBlock> {
    static S: OnceLock<ObjStore<CidrBlock>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn sock_addr_store() -> &'static ObjStore<SocketAddress> {
    static S: OnceLock<ObjStore<SocketAddress>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn policy_store() -> &'static ObjStore<NetworkPolicy> {
    static S: OnceLock<ObjStore<NetworkPolicy>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn tcp_conn_store() -> &'static ObjStore<Arc<AsyncMutex<TcpConnection>>> {
    static S: OnceLock<ObjStore<Arc<AsyncMutex<TcpConnection>>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn tcp_srv_store() -> &'static ObjStore<Arc<TcpServer>> {
    static S: OnceLock<ObjStore<Arc<TcpServer>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn udp_ep_store() -> &'static ObjStore<Arc<UdpEndpoint>> {
    static S: OnceLock<ObjStore<Arc<UdpEndpoint>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn tls_conn_store() -> &'static ObjStore<Arc<AsyncMutex<AsyncTlsStream>>> {
    static S: OnceLock<ObjStore<Arc<AsyncMutex<AsyncTlsStream>>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn tls_srv_store() -> &'static ObjStore<Arc<AsyncTlsListener>> {
    static S: OnceLock<ObjStore<Arc<AsyncTlsListener>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn http_client_store() -> &'static ObjStore<Arc<HttpClient>> {
    static S: OnceLock<ObjStore<Arc<HttpClient>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn router_store() -> &'static ObjStore<Arc<Mutex<NativeRouterState>>> {
    static S: OnceLock<ObjStore<Arc<Mutex<NativeRouterState>>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn http_srv_store() -> &'static ObjStore<Arc<HttpServer>> {
    static S: OnceLock<ObjStore<Arc<HttpServer>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn cookie_jar_store() -> &'static ObjStore<Arc<CookieJar>> {
    static S: OnceLock<ObjStore<Arc<CookieJar>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn cache_store() -> &'static ObjStore<Arc<ResponseCache>> {
    static S: OnceLock<ObjStore<Arc<ResponseCache>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn rate_limiter_store() -> &'static ObjStore<Arc<RateLimiter>> {
    static S: OnceLock<ObjStore<Arc<RateLimiter>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn circuit_breaker_store() -> &'static ObjStore<Arc<CircuitBreaker>> {
    static S: OnceLock<ObjStore<Arc<CircuitBreaker>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn load_balancer_store() -> &'static ObjStore<Arc<LoadBalancer>> {
    static S: OnceLock<ObjStore<Arc<LoadBalancer>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn mock_client_store() -> &'static ObjStore<Arc<Mutex<NativeMockClientState>>> {
    static S: OnceLock<ObjStore<Arc<Mutex<NativeMockClientState>>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn ws_conn_store() -> &'static ObjStore<Arc<AsyncMutex<WebSocketConnection>>> {
    static S: OnceLock<ObjStore<Arc<AsyncMutex<WebSocketConnection>>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn ws_srv_store() -> &'static ObjStore<Arc<Mutex<NativeWsServerWrapper>>> {
    static S: OnceLock<ObjStore<Arc<Mutex<NativeWsServerWrapper>>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn ws_room_store() -> &'static ObjStore<Arc<WebSocketRoomRegistry>> {
    static S: OnceLock<ObjStore<Arc<WebSocketRoomRegistry>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}

fn default_ws_room_registry() -> Arc<WebSocketRoomRegistry> {
    static ID: OnceLock<i64> = OnceLock::new();
    let id = *ID.get_or_init(|| ws_room_store().insert(Arc::new(WebSocketRoomRegistry::new())));
    ws_room_store()
        .with_ref(id, Arc::clone)
        .expect("default WebSocket room registry")
}
fn url_store() -> &'static ObjStore<URL> {
    static S: OnceLock<ObjStore<URL>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn url_builder_store() -> &'static ObjStore<URLBuilder> {
    static S: OnceLock<ObjStore<URLBuilder>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn url_pattern_store() -> &'static ObjStore<URLPattern> {
    static S: OnceLock<ObjStore<URLPattern>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn url_template_store() -> &'static ObjStore<URLTemplate> {
    static S: OnceLock<ObjStore<URLTemplate>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn url_sec_store() -> &'static ObjStore<URLSecurityPolicy> {
    static S: OnceLock<ObjStore<URLSecurityPolicy>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}
fn url_params_store() -> &'static ObjStore<QueryParams> {
    static S: OnceLock<ObjStore<QueryParams>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}

struct AtpConnObj {
    engine: Arc<AtpEngine>,
    conn_id: ConnectionId,
}

fn atp_engine_obj_store() -> &'static ObjStore<Arc<AtpEngine>> {
    static S: OnceLock<ObjStore<Arc<AtpEngine>>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}

fn atp_conn_obj_store() -> &'static ObjStore<AtpConnObj> {
    static S: OnceLock<ObjStore<AtpConnObj>> = OnceLock::new();
    S.get_or_init(ObjStore::new)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn val_str(v: &RuntimeValue) -> String {
    match v {
        RuntimeValue::String(s) => s.clone(),
        other => other.as_string(),
    }
}

fn arg_str(args: &[RuntimeValue], idx: usize) -> String {
    args.get(idx).map(val_str).unwrap_or_default()
}

fn arg_i64(args: &[RuntimeValue], idx: usize) -> i64 {
    args.get(idx).and_then(|v| v.as_i64()).unwrap_or(0)
}

/// `ATP.listen` / `ATP.connect` accept either `host, port` or a single
/// `"host:port"` address. A missing port stays 0 so the OS can assign one.
fn atp_socket_addr(args: &[RuntimeValue]) -> Result<SocketAddr, String> {
    if args.len() < 2 {
        let addr = arg_str(args, 0);
        if let Ok(parsed) = addr.parse::<SocketAddr>() {
            return Ok(parsed);
        }
        let host = if addr.is_empty() {
            "127.0.0.1".to_string()
        } else {
            addr
        };
        return format!("{host}:0")
            .parse::<SocketAddr>()
            .map_err(|e| e.to_string());
    }
    let host = arg_str(args, 0);
    let host = if host.is_empty() {
        "127.0.0.1".to_string()
    } else {
        host
    };
    let port = arg_i64(args, 1).clamp(0, 65_535) as u16;
    format!("{host}:{port}")
        .parse::<SocketAddr>()
        .map_err(|e| e.to_string())
}

fn arg_bool(args: &[RuntimeValue], idx: usize) -> bool {
    args.get(idx).is_some_and(RuntimeValue::is_truthy)
}

fn val_bytes(v: &RuntimeValue) -> Vec<u8> {
    match v {
        RuntimeValue::String(s) => s.as_bytes().to_vec(),
        RuntimeValue::Array(arr) => arr
            .iter()
            .filter_map(|x| x.as_i64().map(|n| n as u8))
            .collect(),
        RuntimeValue::U8(n) => vec![*n],
        other => other.as_string().into_bytes(),
    }
}

fn arg_bytes(args: &[RuntimeValue], idx: usize) -> Vec<u8> {
    args.get(idx).map(val_bytes).unwrap_or_default()
}

fn extract_net_id(v: Option<&RuntimeValue>) -> i64 {
    match v {
        Some(RuntimeValue::Object(m)) => m.get("__net_id").and_then(|x| x.as_i64()).unwrap_or(0),
        Some(other) => other.as_i64().unwrap_or(0),
        None => 0,
    }
}

fn make_tagged(kind: &str, id: i64) -> FieldMap {
    let mut m = FieldMap::new();
    m.insert(
        "__net_kind".to_string(),
        RuntimeValue::String(kind.to_string()),
    );
    m.insert("__net_id".to_string(), RuntimeValue::Int(id));
    m
}

fn dto_serialize(schema: Option<&RuntimeValue>, payload: Option<&RuntimeValue>) -> RuntimeValue {
    let Some(RuntimeValue::Object(payload)) = payload else {
        return payload.cloned().unwrap_or(RuntimeValue::Null);
    };
    let mut out = FieldMap::new();
    for (key, value) in payload.iter() {
        let secret = match schema {
            Some(RuntimeValue::Object(schema)) => match schema.get(key) {
                Some(RuntimeValue::Object(field)) => {
                    matches!(field.get("secret"), Some(RuntimeValue::Bool(true)))
                }
                _ => false,
            },
            _ => key == "password",
        };
        if !secret {
            out.insert(key.clone(), value.clone());
        }
    }
    RuntimeValue::Object(out.into())
}

fn tcp_stream_object(conn: crate::net::tcp_udp::TcpConnection) -> FieldMap {
    let local = conn.local_addr().map(|a| a.to_string()).unwrap_or_default();
    let remote = conn.peer_addr().map(|a| a.to_string()).unwrap_or_default();
    let id = tcp_conn_store().insert(Arc::new(AsyncMutex::new(conn)));
    let mut m = make_tagged("TcpStream", id);
    m.insert("localAddress".to_string(), RuntimeValue::String(local));
    m.insert("remoteAddress".to_string(), RuntimeValue::String(remote));
    m
}

fn make_callable(name: &str) -> RuntimeValue {
    let mut m = FieldMap::new();
    m.insert(
        "__net_callable".to_string(),
        RuntimeValue::String(name.to_string()),
    );
    RuntimeValue::Object(m.into())
}

fn make_error_obj(kind: NetworkErrorKind, msg: impl Into<String>) -> RuntimeValue {
    let message = msg.into();
    set_last_network_error(NetworkError::new(kind, &message));
    let mut m = FieldMap::new();
    m.insert(
        "__net_kind".to_string(),
        RuntimeValue::String("NetError".to_string()),
    );
    m.insert("__is_error".to_string(), RuntimeValue::Bool(true));
    m.insert("isError".to_string(), RuntimeValue::Bool(true));
    m.insert(
        "code".to_string(),
        RuntimeValue::String(kind.code().to_string()),
    );
    m.insert("message".to_string(), RuntimeValue::String(message));
    RuntimeValue::Object(m.into())
}

fn is_error_val(v: &RuntimeValue) -> bool {
    match v {
        RuntimeValue::Object(m) => {
            matches!(m.get("__is_error"), Some(RuntimeValue::Bool(true)))
                || matches!(m.get("__net_kind"), Some(RuntimeValue::String(k)) if k == "NetError" || k == "WebSocketError" || k == "HttpError")
        }
        _ => false,
    }
}

fn runtime_value_to_json_string(v: &RuntimeValue) -> String {
    match v {
        RuntimeValue::Null => "null".to_string(),
        RuntimeValue::Bool(b) => b.to_string(),
        RuntimeValue::Int(i) | RuntimeValue::I64(i) => i.to_string(),
        RuntimeValue::I32(i) => i.to_string(),
        RuntimeValue::U32(u) => u.to_string(),
        RuntimeValue::U64(u) => u.to_string(),
        RuntimeValue::Float(f) | RuntimeValue::F64(f) => f.to_string(),
        RuntimeValue::String(s) => format!(
            "\"{}\"",
            s.replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('\n', "\\n")
                .replace('\r', "\\r")
                .replace('\t', "\\t")
        ),
        RuntimeValue::Array(arr) | RuntimeValue::Tuple(arr) | RuntimeValue::Set(arr) => {
            let items: Vec<String> = arr.iter().map(runtime_value_to_json_string).collect();
            format!("[{}]", items.join(","))
        }
        RuntimeValue::Instance(instance) => runtime_value_to_json_string(&instance.fields()),
        RuntimeValue::Enum(value) => runtime_value_to_json_string(&value.to_object()),
        RuntimeValue::Object(map) | RuntimeValue::BTreeMap(map) => {
            let entries: Vec<String> = map
                .iter()
                .filter(|(k, _)| !k.starts_with("__"))
                .map(|(k, val)| {
                    format!(
                        "\"{}\":{}",
                        k.replace('\\', "\\\\").replace('"', "\\\""),
                        runtime_value_to_json_string(val)
                    )
                })
                .collect();
            format!("{{{}}}", entries.join(","))
        }
        other => format!("\"{}\"", other.as_string().replace('"', "\\\"")),
    }
}

// ---------------------------------------------------------------------------
// Module Builders (`Net`, `DNS`, `TLS`, `HTTP`, `WebSocket`, `URL`)
// ---------------------------------------------------------------------------

pub fn build_net_module() -> RuntimeValue {
    let mut m = FieldMap::new();
    m.insert(
        "__net_module".to_string(),
        RuntimeValue::String("Net".to_string()),
    );
    m.insert("IPAddress".to_string(), make_callable("Net.IPAddress"));
    m.insert("CidrBlock".to_string(), make_callable("Net.CidrBlock"));
    m.insert("CIDR".to_string(), make_callable("Net.CidrBlock"));
    m.insert(
        "SocketAddress".to_string(),
        make_callable("Net.SocketAddress"),
    );
    m.insert(
        "NetworkPolicy".to_string(),
        make_callable("Net.NetworkPolicy"),
    );
    m.insert("TcpListener".to_string(), make_callable("Net.TcpListener"));
    m.insert("tcpListen".to_string(), make_callable("Net.TcpListener"));
    m.insert("TcpStream".to_string(), make_callable("Net.TcpStream"));
    m.insert("UdpSocket".to_string(), make_callable("Net.UdpSocket"));
    m.insert("udpBind".to_string(), make_callable("Net.UdpSocket"));
    m.insert("interfaces".to_string(), make_callable("Net.interfaces"));
    m.insert("parseIP".to_string(), make_callable("Net.parseIP"));
    m.insert("tcpConnect".to_string(), make_callable("Net.TcpStream"));
    m.insert("resolve".to_string(), make_callable("Net.resolve"));
    RuntimeValue::Object(m.into())
}

pub fn build_dns_module() -> RuntimeValue {
    let mut m = FieldMap::new();
    m.insert(
        "__net_module".to_string(),
        RuntimeValue::String("DNS".to_string()),
    );
    let mut types = FieldMap::new();
    for t in [
        "A", "AAAA", "CNAME", "MX", "TXT", "NS", "SOA", "PTR", "SRV", "CAA", "DNSKEY", "DS",
        "RRSIG", "NSEC", "HTTPS", "ANY",
    ] {
        types.insert(t.to_string(), RuntimeValue::String(t.to_string()));
    }
    m.insert("Type".to_string(), RuntimeValue::Object(types.into()));
    m.insert("resolve".to_string(), make_callable("DNS.resolve"));
    m.insert("lookup".to_string(), make_callable("DNS.lookup"));
    m.insert("query".to_string(), make_callable("DNS.query"));
    m.insert(
        "reverseLookup".to_string(),
        make_callable("DNS.reverseLookup"),
    );
    m.insert(
        "verifyDnssec".to_string(),
        make_callable("DNS.verifyDnssec"),
    );
    m.insert(
        "happyEyeballs".to_string(),
        make_callable("DNS.happyEyeballs"),
    );
    m.insert("Resolver".to_string(), make_callable("DNS.Resolver"));
    m.insert("Policy".to_string(), make_callable("DNS.Policy"));
    m.insert("discover".to_string(), make_callable("DNS.discover"));
    RuntimeValue::Object(m.into())
}

pub fn build_tls_module() -> RuntimeValue {
    let mut m = FieldMap::new();
    m.insert(
        "__net_module".to_string(),
        RuntimeValue::String("TLS".to_string()),
    );
    m.insert(
        "SecurityPolicy".to_string(),
        make_callable("TLS.SecurityPolicy"),
    );
    m.insert("TrustStore".to_string(), make_callable("TLS.TrustStore"));
    m.insert("Certificate".to_string(), make_callable("TLS.Certificate"));
    m.insert("connect".to_string(), make_callable("TLS.connect"));
    m.insert(
        "connectWithOptions".to_string(),
        make_callable("TLS.connectWithOptions"),
    );
    m.insert("wrap".to_string(), make_callable("TLS.wrap"));
    m.insert("listen".to_string(), make_callable("TLS.listen"));
    // Legacy Interpreter / Libraries aliases
    m.insert("bindServer".to_string(), make_callable("TLS.bindServer"));
    m.insert("Server".to_string(), make_callable("TLS.Server"));
    m.insert("listenPem".to_string(), make_callable("TLS.listenPem"));
    m.insert("listenFiles".to_string(), make_callable("TLS.listenFiles"));
    m.insert(
        "generateSelfSigned".to_string(),
        make_callable("TLS.generateSelfSigned"),
    );
    // Connection helpers (method-style names also available on TLS handles)
    for name in [
        "write",
        "writeBytes",
        "writeText",
        "read",
        "readBytes",
        "readText",
        "version",
        "alpn",
        "peerCertificates",
        "trace",
        "close",
    ] {
        m.insert(name.to_string(), make_callable(&format!("TLS.{name}")));
    }
    RuntimeValue::Object(m.into())
}

pub fn build_http_module() -> RuntimeValue {
    let mut m = FieldMap::new();
    m.insert(
        "__net_module".to_string(),
        RuntimeValue::String("HTTP".to_string()),
    );
    let mut status = FieldMap::new();
    for (k, v) in [
        ("OK", 200),
        ("CREATED", 201),
        ("Created", 201),
        ("ACCEPTED", 202),
        ("NO_CONTENT", 204),
        ("MOVED_PERMANENTLY", 301),
        ("FOUND", 302),
        ("BAD_REQUEST", 400),
        ("UNAUTHORIZED", 401),
        ("FORBIDDEN", 403),
        ("NOT_FOUND", 404),
        ("NotFound", 404),
        ("METHOD_NOT_ALLOWED", 405),
        ("CONFLICT", 409),
        ("TOO_MANY_REQUESTS", 429),
        ("INTERNAL_SERVER_ERROR", 500),
        ("InternalServerError", 500),
        ("BAD_GATEWAY", 502),
        ("SERVICE_UNAVAILABLE", 503),
    ] {
        status.insert(k.to_string(), RuntimeValue::Int(v));
    }
    status.insert(
        "__net_kind".to_string(),
        RuntimeValue::String("HttpStatus".to_string()),
    );
    m.insert("Status".to_string(), RuntimeValue::Object(status.into()));

    let mut method = FieldMap::new();
    for k in ["GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS"] {
        method.insert(k.to_string(), RuntimeValue::String(k.to_string()));
    }
    method.insert(
        "__net_kind".to_string(),
        RuntimeValue::String("HttpMethod".to_string()),
    );
    m.insert("Method".to_string(), RuntimeValue::Object(method.into()));

    let mut ver = FieldMap::new();
    ver.insert(
        "HTTP_1_0".to_string(),
        RuntimeValue::String("HTTP/1.0".to_string()),
    );
    ver.insert(
        "HTTP_1_1".to_string(),
        RuntimeValue::String("HTTP/1.1".to_string()),
    );
    ver.insert(
        "HTTP_2".to_string(),
        RuntimeValue::String("HTTP/2".to_string()),
    );
    ver.insert(
        "HTTP_2_0".to_string(),
        RuntimeValue::String("HTTP/2.0".to_string()),
    );
    ver.insert(
        "HTTP_3".to_string(),
        RuntimeValue::String("HTTP/3".to_string()),
    );
    ver.insert(
        "HTTP_3_0".to_string(),
        RuntimeValue::String("HTTP/3.0".to_string()),
    );
    m.insert("HttpVersion".to_string(), RuntimeValue::Object(ver.into()));

    let mut prof = FieldMap::new();
    for k in ["Default", "Browser", "Api", "Strict"] {
        prof.insert(k.to_string(), RuntimeValue::String(k.to_string()));
    }
    m.insert(
        "ClientProfile".to_string(),
        RuntimeValue::Object(prof.into()),
    );

    let mut caps = FieldMap::new();
    caps.insert("http1".to_string(), RuntimeValue::Bool(true));
    caps.insert("http2".to_string(), RuntimeValue::Bool(true));
    caps.insert("http3".to_string(), RuntimeValue::Bool(true));
    caps.insert(
        "http3QpackStaticOnly".to_string(),
        RuntimeValue::Bool(crate::net::http3::H3_QPACK_STATIC_ONLY),
    );
    caps.insert(
        "http3Alpn".to_string(),
        RuntimeValue::String("h3".to_string()),
    );
    m.insert(
        "capabilities".to_string(),
        RuntimeValue::Object(caps.into()),
    );

    let mut ver_policy = FieldMap::new();
    for k in [
        "auto",
        "http1Only",
        "http2Only",
        "http3Only",
        "http3Preferred",
    ] {
        ver_policy.insert(k.to_string(), RuntimeValue::String(k.to_string()));
    }
    m.insert(
        "HttpVersionPolicy".to_string(),
        RuntimeValue::Object(ver_policy.into()),
    );

    for name in [
        "Client",
        "ClientBuilder",
        "AsyncClient",
        "AsyncClientBuilder",
        "Request",
        "Response",
        "Router",
        "Server",
        "ServerConfig",
        "TestClient",
        "MockClient",
        "CookieJar",
        "ResponseCache",
        "RateLimiter",
        "CircuitBreaker",
        "LoadBalancer",
        "get",
        "post",
        "put",
        "delete",
        "patch",
        "head",
        "request",
        "fetch",
        "serve",
        "h3Request",
        "h3_request",
        "h3Alpn",
        "h3_alpn",
        "explain",
        "http3Stats",
        "http3StatsReset",
        "join",
        "resolveAsync",
    ] {
        m.insert(name.to_string(), make_callable(&format!("HTTP.{name}")));
    }
    let mut dto = FieldMap::new();
    dto.insert(
        "__net_module".to_string(),
        RuntimeValue::String("HTTP.DTO".to_string()),
    );
    dto.insert("define".to_string(), make_callable("HTTP.DTO.define"));
    m.insert("DTO".to_string(), RuntimeValue::Object(dto.into()));
    let mut types = FieldMap::new();
    types.insert(
        "Email".to_string(),
        RuntimeValue::String("email".to_string()),
    );
    m.insert("Types".to_string(), RuntimeValue::Object(types.into()));
    let mut openapi = FieldMap::new();
    openapi.insert(
        "__net_module".to_string(),
        RuntimeValue::String("HTTP.OpenAPI".to_string()),
    );
    openapi.insert(
        "generate".to_string(),
        make_callable("HTTP.OpenAPI.generate"),
    );
    m.insert("OpenAPI".to_string(), RuntimeValue::Object(openapi.into()));
    RuntimeValue::Object(m.into())
}

pub fn build_atp_module() -> RuntimeValue {
    let mut m = FieldMap::new();
    m.insert(
        "__net_module".to_string(),
        RuntimeValue::String("ATP".to_string()),
    );
    let mut priority = FieldMap::new();
    for k in ["Critical", "High", "Medium", "Low"] {
        priority.insert(k.to_string(), RuntimeValue::String(k.to_ascii_lowercase()));
    }
    m.insert(
        "Priority".to_string(),
        RuntimeValue::Object(priority.into()),
    );
    for name in [
        "listen",
        "connect",
        "generateIdentityKey",
        "getPublicKey",
        "defaultConfig",
        "Server",
        "Connection",
        "Stream",
    ] {
        m.insert(name.to_string(), make_callable(&format!("ATP.{name}")));
    }
    RuntimeValue::Object(m.into())
}

pub fn build_ws_module() -> RuntimeValue {
    let mut m = FieldMap::new();
    m.insert(
        "__net_module".to_string(),
        RuntimeValue::String("WebSocket".to_string()),
    );
    let mut close_code = FieldMap::new();
    for (k, v) in [
        ("NORMAL", 1000),
        ("GOING_AWAY", 1001),
        ("PROTOCOL_ERROR", 1002),
        ("UNSUPPORTED_DATA", 1003),
        ("NO_STATUS", 1005),
        ("ABNORMAL", 1006),
        ("INVALID_PAYLOAD", 1007),
        ("POLICY_VIOLATION", 1008),
        ("MESSAGE_TOO_BIG", 1009),
        ("INTERNAL_ERROR", 1011),
    ] {
        close_code.insert(k.to_string(), RuntimeValue::Int(v));
    }
    m.insert(
        "CloseCode".to_string(),
        RuntimeValue::Object(close_code.into()),
    );

    for name in [
        "connect",
        "connectAsync",
        "connectWithConfig",
        "listen",
        "server",
        "Server",
        "WebSocketServer",
        "WebSocketConnection",
        "WebSocketError",
        "WebSocketMessage",
        "WebSocketFrame",
        "ClientConfig",
        "ServerConfig",
        "RoomRegistry",
        "isError",
        "computeAcceptKey",
        "generateKey",
        "joinRoom",
        "leaveRoom",
        "broadcastRoom",
        "broadcastRoomExcept",
    ] {
        m.insert(
            name.to_string(),
            make_callable(&format!("WebSocket.{name}")),
        );
    }
    // DTO / Schema namespaces are interpreter-enriched; provide empty shells for AOT/NJIT.
    m.insert(
        "DTO".to_string(),
        RuntimeValue::Object({
            let mut d = FieldMap::new();
            d.insert(
                "__net_module".to_string(),
                RuntimeValue::String("WebSocket.DTO".to_string()),
            );
            d.insert("define".to_string(), make_callable("WebSocket.DTO.define"));
            d.into()
        }),
    );
    m.insert(
        "Schema".to_string(),
        RuntimeValue::Object({
            let mut d = FieldMap::new();
            d.insert(
                "__net_module".to_string(),
                RuntimeValue::String("WebSocket.Schema".to_string()),
            );
            d.into()
        }),
    );
    let mut opcode = FieldMap::new();
    for (k, v) in [
        ("CONTINUATION", 0),
        ("TEXT", 1),
        ("BINARY", 2),
        ("CLOSE", 8),
        ("PING", 9),
        ("PONG", 10),
    ] {
        opcode.insert(k.to_string(), RuntimeValue::Int(v));
    }
    m.insert("Opcode".to_string(), RuntimeValue::Object(opcode.into()));
    let mut state = FieldMap::new();
    for (k, v) in [
        ("CONNECTING", 0),
        ("OPEN", 1),
        ("CLOSING", 2),
        ("CLOSED", 3),
    ] {
        state.insert(k.to_string(), RuntimeValue::Int(v));
    }
    m.insert("State".to_string(), RuntimeValue::Object(state.into()));
    RuntimeValue::Object(m.into())
}

pub fn build_url_module() -> RuntimeValue {
    let mut m = FieldMap::new();
    m.insert(
        "__net_module".to_string(),
        RuntimeValue::String("URL".to_string()),
    );
    for name in [
        "parse",
        "tryParse",
        "resolve",
        "join",
        "format",
        "builder",
        "URL",
        "URLBuilder",
        "URLPattern",
        "pattern",
        "URLTemplate",
        "template",
        "URLSecurityPolicy",
        "SecurityPolicy",
        "securityReport",
        "DataURL",
        "URLView",
        "URLSearchParams",
        "encodeComponent",
        "decodeComponent",
        "encodeQuery",
        "decodeQuery",
        "parseQuery",
        "isValid",
        "origin",
        "diff",
        "domainToAscii",
        "domainToUnicode",
        "parseData",
        "fromFilePath",
        "toFilePath",
        "toDataUrl",
        "parseView",
    ] {
        m.insert(name.to_string(), make_callable(&format!("URL.{name}")));
    }
    RuntimeValue::Object(m.into())
}

// ---------------------------------------------------------------------------
// Object Constructors
// ---------------------------------------------------------------------------

fn ip_to_runtime_obj(ip: IpAddress) -> RuntimeValue {
    let id = ip_store().insert(ip.clone());
    let mut m = make_tagged("IPAddress", id);
    let canonical = ip.to_canonical_string();
    m.insert(
        "address".to_string(),
        RuntimeValue::String(canonical.clone()),
    );
    m.insert("canonical".to_string(), RuntimeValue::String(canonical));
    m.insert(
        "version".to_string(),
        RuntimeValue::Int(if ip.is_v4() { 4 } else { 6 }),
    );
    m.insert(
        "family".to_string(),
        RuntimeValue::String(if ip.is_v4() { "IPv4" } else { "IPv6" }.to_string()),
    );
    m.insert(
        "zone".to_string(),
        RuntimeValue::String(ip.zone().unwrap_or("").to_string()),
    );
    m.insert("isV4".to_string(), RuntimeValue::Bool(ip.is_v4()));
    m.insert("isV6".to_string(), RuntimeValue::Bool(ip.is_v6()));
    m.insert(
        "isLoopback".to_string(),
        RuntimeValue::Bool(ip.is_loopback()),
    );
    m.insert("isPrivate".to_string(), RuntimeValue::Bool(ip.is_private()));
    m.insert("isGlobal".to_string(), RuntimeValue::Bool(ip.is_global()));
    m.insert(
        "isLinkLocal".to_string(),
        RuntimeValue::Bool(ip.is_link_local()),
    );
    m.insert(
        "isDocumentation".to_string(),
        RuntimeValue::Bool(ip.is_documentation()),
    );
    m.insert(
        "isMulticast".to_string(),
        RuntimeValue::Bool(ip.is_multicast()),
    );
    m.insert(
        "isUnspecified".to_string(),
        RuntimeValue::Bool(ip.is_unspecified()),
    );
    m.insert(
        "isCloudMetadata".to_string(),
        RuntimeValue::Bool(ip.is_cloud_metadata()),
    );
    m.insert(
        "classification".to_string(),
        RuntimeValue::String(ip.classification().to_string()),
    );
    RuntimeValue::Object(m.into())
}

fn cidr_to_runtime_obj(cidr: CidrBlock) -> RuntimeValue {
    let id = cidr_store().insert(cidr.clone());
    let mut m = make_tagged("CidrBlock", id);
    m.insert(
        "prefixLen".to_string(),
        RuntimeValue::Int(cidr.prefix_len as i64),
    );
    m.insert(
        "isV4".to_string(),
        RuntimeValue::Bool(cidr.network.is_ipv4()),
    );
    m.insert(
        "isV6".to_string(),
        RuntimeValue::Bool(cidr.network.is_ipv6()),
    );
    m.insert(
        "network".to_string(),
        RuntimeValue::String(cidr.network.to_string()),
    );
    m.insert(
        "cidr".to_string(),
        RuntimeValue::String(format!("{}/{}", cidr.network, cidr.prefix_len)),
    );
    RuntimeValue::Object(m.into())
}

fn socket_addr_to_runtime_obj(sa: SocketAddress) -> RuntimeValue {
    let id = sock_addr_store().insert(sa.clone());
    let mut m = make_tagged("SocketAddress", id);
    m.insert(
        "ip".to_string(),
        RuntimeValue::String(sa.ip.to_canonical_string()),
    );
    m.insert(
        "host".to_string(),
        RuntimeValue::String(sa.ip.to_canonical_string()),
    );
    m.insert("port".to_string(), RuntimeValue::Int(sa.port as i64));
    m.insert(
        "address".to_string(),
        RuntimeValue::String(sa.to_canonical_string()),
    );
    RuntimeValue::Object(m.into())
}

/// Copy a stored URL before calling `url_to_runtime_obj`. That helper inserts
/// into `url_store`, and `with_ref` already holds the store lock.
fn clone_url(id: i64) -> Option<URL> {
    url_store().with_ref(id, |u| u.clone())
}

fn url_from_runtime_arg(arg: Option<&RuntimeValue>) -> Option<URL> {
    match arg {
        Some(RuntimeValue::Object(m)) if matches!(m.get("__net_kind"), Some(RuntimeValue::String(k)) if k == "URL") =>
        {
            let url_id = m.get("__net_id").and_then(|v| v.as_i64()).unwrap_or(0);
            url_store().with_ref(url_id, |u| u.clone())
        }
        Some(other) => URL::parse(&val_str(other)).ok(),
        None => None,
    }
}

fn url_to_runtime_obj(u: URL) -> RuntimeValue {
    let id = url_store().insert(u.clone());
    let mut m = make_tagged("URL", id);
    m.insert(
        "scheme".to_string(),
        RuntimeValue::String(u.scheme().to_string()),
    );
    m.insert(
        "username".to_string(),
        RuntimeValue::String(u.username().unwrap_or("").to_string()),
    );
    m.insert(
        "password".to_string(),
        RuntimeValue::String(u.password().unwrap_or("").to_string()),
    );
    m.insert(
        "host".to_string(),
        RuntimeValue::String(u.host().unwrap_or("").to_string()),
    );
    m.insert(
        "hostname".to_string(),
        RuntimeValue::String(u.hostname().unwrap_or("").to_string()),
    );
    m.insert(
        "port".to_string(),
        RuntimeValue::Int(u.effective_port().map(|p| p as i64).unwrap_or(0)),
    );
    m.insert(
        "path".to_string(),
        RuntimeValue::String(u.path().to_string()),
    );
    m.insert("query".to_string(), RuntimeValue::String(u.query()));
    m.insert(
        "fragment".to_string(),
        RuntimeValue::String(u.fragment().unwrap_or("").to_string()),
    );
    m.insert("origin".to_string(), RuntimeValue::String(u.origin()));
    m.insert("href".to_string(), RuntimeValue::String(u.to_string()));
    m.insert("authority".to_string(), RuntimeValue::String(u.authority()));
    RuntimeValue::Object(m.into())
}

fn http_response_to_runtime_obj(resp: &HttpResponse, url: &str) -> RuntimeValue {
    let mut hdr_map = FieldMap::new();
    for (k, v) in resp.headers.iter() {
        hdr_map.insert(k.to_ascii_lowercase(), RuntimeValue::String(v.to_string()));
    }
    let body_str = resp.body_text();
    let mut m = FieldMap::new();
    m.insert(
        "__net_kind".to_string(),
        RuntimeValue::String("HttpResponse".to_string()),
    );
    m.insert("status".to_string(), RuntimeValue::Int(resp.status as i64));
    m.insert(
        "statusCode".to_string(),
        RuntimeValue::Int(resp.status as i64),
    );
    m.insert(
        "statusText".to_string(),
        RuntimeValue::String(resp.reason.clone()),
    );
    m.insert(
        "ok".to_string(),
        RuntimeValue::Bool((200..300).contains(&resp.status)),
    );
    m.insert("headers".to_string(), RuntimeValue::Object(hdr_map.into()));
    m.insert("body".to_string(), RuntimeValue::String(body_str.clone()));
    m.insert("text_body".to_string(), RuntimeValue::String(body_str));
    m.insert(
        "version".to_string(),
        RuntimeValue::String(resp.version.clone()),
    );
    m.insert("url".to_string(), RuntimeValue::String(url.to_string()));
    RuntimeValue::Object(m.into())
}

fn dns_record_to_runtime_obj(rec: &DnsRecord) -> RuntimeValue {
    let mut m = FieldMap::new();
    m.insert("name".to_string(), RuntimeValue::String(rec.name.clone()));
    m.insert(
        "type".to_string(),
        RuntimeValue::String(dns_type_to_str(rec.rtype).to_string()),
    );
    m.insert("ttl".to_string(), RuntimeValue::Int(rec.ttl as i64));
    match &rec.data {
        DnsRecordData::A(ip) => {
            m.insert("address".to_string(), RuntimeValue::String(ip.to_string()));
            m.insert("data".to_string(), RuntimeValue::String(ip.to_string()));
        }
        DnsRecordData::Aaaa(ip) => {
            m.insert("address".to_string(), RuntimeValue::String(ip.to_string()));
            m.insert("data".to_string(), RuntimeValue::String(ip.to_string()));
        }
        DnsRecordData::Cname(s) | DnsRecordData::Ns(s) | DnsRecordData::Ptr(s) => {
            m.insert("target".to_string(), RuntimeValue::String(s.clone()));
            m.insert("data".to_string(), RuntimeValue::String(s.clone()));
        }
        DnsRecordData::Txt(parts) => {
            let joined = parts.join("");
            m.insert("data".to_string(), RuntimeValue::String(joined));
        }
        DnsRecordData::Mx {
            preference,
            exchange,
        } => {
            m.insert(
                "priority".to_string(),
                RuntimeValue::Int(*preference as i64),
            );
            m.insert(
                "exchange".to_string(),
                RuntimeValue::String(exchange.clone()),
            );
            m.insert(
                "data".to_string(),
                RuntimeValue::String(format!("{preference} {exchange}")),
            );
        }
        DnsRecordData::Srv {
            priority,
            weight,
            port,
            target,
        } => {
            m.insert("priority".to_string(), RuntimeValue::Int(*priority as i64));
            m.insert("weight".to_string(), RuntimeValue::Int(*weight as i64));
            m.insert("port".to_string(), RuntimeValue::Int(*port as i64));
            m.insert("target".to_string(), RuntimeValue::String(target.clone()));
            m.insert("data".to_string(), RuntimeValue::String(target.clone()));
        }
        DnsRecordData::Soa {
            mname,
            rname,
            serial,
            ..
        } => {
            m.insert("mname".to_string(), RuntimeValue::String(mname.clone()));
            m.insert("rname".to_string(), RuntimeValue::String(rname.clone()));
            m.insert("serial".to_string(), RuntimeValue::Int(*serial as i64));
            m.insert("data".to_string(), RuntimeValue::String(mname.clone()));
        }
        DnsRecordData::Caa { flags, tag, value } => {
            m.insert("flags".to_string(), RuntimeValue::Int(*flags as i64));
            m.insert("tag".to_string(), RuntimeValue::String(tag.clone()));
            m.insert("value".to_string(), RuntimeValue::String(value.clone()));
            m.insert(
                "data".to_string(),
                RuntimeValue::String(format!("{flags} {tag} \"{value}\"")),
            );
        }
        other => {
            m.insert(
                "data".to_string(),
                RuntimeValue::String(format!("{other:?}")),
            );
        }
    }
    RuntimeValue::Object(m.into())
}

fn ws_msg_to_runtime_obj(msg: WsMessage) -> RuntimeValue {
    let mut m = FieldMap::new();
    m.insert(
        "__net_kind".to_string(),
        RuntimeValue::String("WebSocketMessage".to_string()),
    );
    match msg {
        WsMessage::Text(t) => {
            m.insert("type".to_string(), RuntimeValue::String("text".to_string()));
            m.insert("payload".to_string(), RuntimeValue::String(t.clone()));
            m.insert("text".to_string(), RuntimeValue::String(t.clone()));
            m.insert("data".to_string(), RuntimeValue::String(t));
        }
        WsMessage::Binary(b) => {
            let s = String::from_utf8_lossy(&b).into_owned();
            let bytes_arr = b
                .into_iter()
                .map(|byte| RuntimeValue::Int(byte as i64))
                .collect();
            m.insert(
                "type".to_string(),
                RuntimeValue::String("binary".to_string()),
            );
            m.insert("payload".to_string(), RuntimeValue::String(s.clone()));
            m.insert("data".to_string(), RuntimeValue::Array(bytes_arr));
            m.insert("text".to_string(), RuntimeValue::String(s));
        }
        WsMessage::Ping(b) => {
            m.insert("type".to_string(), RuntimeValue::String("ping".to_string()));
            m.insert(
                "payload".to_string(),
                RuntimeValue::String(String::from_utf8_lossy(&b).into_owned()),
            );
        }
        WsMessage::Pong(b) => {
            m.insert("type".to_string(), RuntimeValue::String("pong".to_string()));
            m.insert(
                "payload".to_string(),
                RuntimeValue::String(String::from_utf8_lossy(&b).into_owned()),
            );
        }
        WsMessage::Close(opt) => {
            let (code, reason) = opt.unwrap_or((1000, String::new()));
            m.insert(
                "type".to_string(),
                RuntimeValue::String("close".to_string()),
            );
            m.insert("code".to_string(), RuntimeValue::Int(code as i64));
            m.insert("reason".to_string(), RuntimeValue::String(reason.clone()));
            m.insert("payload".to_string(), RuntimeValue::String(reason));
        }
    }
    RuntimeValue::Object(m.into())
}

fn tls_opts_from_value(v: Option<&RuntimeValue>) -> TlsClientConfig {
    let mut cfg = TlsClientConfig::default();
    let Some(RuntimeValue::Object(map)) = v else {
        return cfg;
    };
    if matches!(
        map.get("verifyCertificates"),
        Some(RuntimeValue::Bool(false))
    ) || matches!(map.get("insecure"), Some(RuntimeValue::Bool(true)))
    {
        cfg = cfg.danger_disable_cert_verification_for_dev();
    }
    if let Some(RuntimeValue::String(min_v)) = map.get("minVersion") {
        let low = min_v.to_ascii_lowercase();
        if low.contains("1.3") || low == "tls13" {
            cfg = cfg.with_tls13_only();
        } else {
            cfg.min_version = TlsMinVersion::Tls12;
        }
    }
    if let Some(RuntimeValue::String(pem)) = map.get("caPem") {
        cfg = cfg.with_custom_ca_pem(pem.as_bytes().to_vec());
    }
    if let Some(RuntimeValue::String(path)) = map.get("caFile")
        && let Ok(bytes) = std::fs::read(path)
    {
        cfg = cfg.with_custom_ca_pem(bytes);
    }
    if let Some(RuntimeValue::Array(alpn)) = map.get("alpn") {
        let protos: Vec<Vec<u8>> = alpn.iter().map(|a| val_str(a).into_bytes()).collect();
        if !protos.is_empty() {
            cfg = cfg.with_alpn(protos);
        }
    }
    if let Some(RuntimeValue::Array(pins)) = map.get("pins") {
        for p in pins {
            cfg = cfg.with_spki_pin_sha256(val_str(p));
        }
    }
    if let Some(pin) = map.get("pin") {
        cfg = cfg.with_spki_pin_sha256(val_str(pin));
    }
    if let Some(ms) = map.get("timeoutMs").and_then(|v| v.as_i64())
        && ms > 0
    {
        cfg = cfg.with_handshake_timeout(Some(Duration::from_millis(ms as u64)));
    }
    cfg
}

fn client_config_from_builder_map(map: &FieldMap) -> HttpClientConfig {
    let mut cfg = HttpClientConfig::default();
    if let Some(ms) = map.get("timeoutMs").and_then(|v| v.as_i64())
        && ms > 0
    {
        cfg.default_timeout = Some(Duration::from_millis(ms as u64));
    }
    if let Some(RuntimeValue::Bool(follow)) = map.get("followRedirects")
        && !follow
    {
        cfg.redirect_policy = RedirectPolicy::None;
    }
    if let Some(RuntimeValue::String(pem)) = map.get("caPem") {
        cfg.tls = cfg.tls.clone().with_custom_ca_pem(pem.as_bytes().to_vec());
    }
    if let Some(RuntimeValue::String(path)) = map.get("caFile")
        && let Ok(bytes) = std::fs::read(path)
    {
        cfg.tls = cfg.tls.clone().with_custom_ca_pem(bytes);
    }
    if let Some(RuntimeValue::String(pol)) = map.get("versionPolicy") {
        cfg.version_policy = match pol.as_str() {
            "http1Only" => HttpVersionPolicy::Http1Only,
            "http2Only" => HttpVersionPolicy::Http2Only,
            "http3Only" => HttpVersionPolicy::Http3Only,
            "http3Preferred" => HttpVersionPolicy::Http3Preferred,
            _ => HttpVersionPolicy::Auto,
        };
    }
    cfg
}

fn run_http_client_sync(
    client: &HttpClient,
    method: &str,
    url: &str,
    body: Option<Vec<u8>>,
    opts: Option<&RuntimeValue>,
) -> Result<HttpResponse, NetworkError> {
    let mut req = HttpRequest::new(method, url);
    if let Some(b) = body {
        req = req.body_bytes(b);
    }
    if let Some(RuntimeValue::Object(map)) = opts {
        if let Some(RuntimeValue::Object(hdrs)) = map.get("headers") {
            for (k, v) in hdrs {
                let _ = req.headers.insert(k, val_str(v));
            }
        }
        if let Some(b) = map.get("body") {
            req = req.body_bytes(val_str(b).into_bytes());
        }
        if let Some(j) = map.get("json") {
            let s = runtime_value_to_json_string(j);
            req = req.json(s)?;
        }
        if let Some(ms) = map.get("timeoutMs").and_then(|v| v.as_i64())
            && ms > 0
        {
            req = req.timeout(Duration::from_millis(ms as u64));
        }
    }
    global_runtime().block_on(async move { client.send(req, None).await })
}

fn build_router_dispatch_req(
    method: &str,
    path: &str,
    body: &str,
    headers: &FieldMap,
) -> RuntimeValue {
    let (clean_path, query) = match path.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (path.to_string(), String::new()),
    };
    let mut m = FieldMap::new();
    m.insert(
        "__net_kind".to_string(),
        RuntimeValue::String("HttpIncomingRequest".to_string()),
    );
    m.insert(
        "method".to_string(),
        RuntimeValue::String(method.to_string()),
    );
    m.insert("path".to_string(), RuntimeValue::String(clean_path));
    m.insert("url".to_string(), RuntimeValue::String(path.to_string()));
    m.insert("query".to_string(), RuntimeValue::String(query));
    m.insert(
        "version".to_string(),
        RuntimeValue::String("HTTP/1.1".to_string()),
    );
    m.insert("body".to_string(), RuntimeValue::String(body.to_string()));
    m.insert(
        "headers".to_string(),
        RuntimeValue::Object(headers.clone().into()),
    );
    RuntimeValue::Object(m.into())
}

fn build_router_res_builder() -> RuntimeValue {
    let mut m = FieldMap::new();
    m.insert(
        "__net_kind".to_string(),
        RuntimeValue::String("HttpResponseBuilder".to_string()),
    );
    m.insert("status".to_string(), RuntimeValue::Int(200));
    m.insert(
        "headers".to_string(),
        RuntimeValue::Object(FieldMap::new().into()),
    );
    m.insert("body".to_string(), RuntimeValue::String(String::new()));
    RuntimeValue::Object(m.into())
}

fn dispatch_router_request(
    router_id: i64,
    method: &str,
    path: &str,
    body: &str,
    headers: &FieldMap,
) -> HttpResponse {
    let state = router_store()
        .with_ref(router_id, |s| s.lock().ok().map(|g| g.clone()))
        .flatten()
        .unwrap_or_default();

    let req_path = path.split('?').next().unwrap_or(path);
    let matched = state.routes.iter().find(|(m, pat, _)| {
        (m == "*" || m.eq_ignore_ascii_case(method)) && route_pattern_matches(pat, req_path)
    });

    let Some((_, _, fn_ptr)) = matched else {
        return HttpResponse::text(404, "Not Found");
    };

    let req_h = aot_store_value(build_router_dispatch_req(method, path, body, headers));
    let res_h = aot_store_value(build_router_res_builder());
    let Some(ret_h) = native_abi::try_call_callable(*fn_ptr, &[req_h as i64, res_h as i64]) else {
        // The handler threw: this request fails, the server goes on.
        let error = crate::with_current_exception(|exc| exc.take());
        let message = error.map(|e| e.as_string()).unwrap_or_default();
        eprintln!("adesh runtime: unhandled exception in route handler: {message}");
        return HttpResponse::text(500, "Internal Server Error");
    };
    let ret_val = unpack_aot_arg(ret_h);
    let out_obj = match ret_val {
        RuntimeValue::Object(m) => m,
        _ => match unpack_aot_arg(res_h) {
            RuntimeValue::Object(m) => m,
            _ => FieldMap::new().into(),
        },
    };
    let status = out_obj
        .get("status")
        .and_then(|v| v.as_i64())
        .unwrap_or(200) as u16;
    let body_str = out_obj.get("body").map(val_str).unwrap_or_default();
    let mut resp = HttpResponse::new(status, body_str.into_bytes());
    if let Some(RuntimeValue::Object(hdrs)) = out_obj.get("headers") {
        for (k, v) in hdrs {
            let _ = resp.headers.insert(k.as_str(), val_str(v));
        }
    }
    resp
}

fn route_pattern_matches(pattern: &str, path: &str) -> bool {
    if pattern == path || pattern == "*" || pattern == "/*" {
        return true;
    }
    let pat_segs: Vec<&str> = pattern.trim_matches('/').split('/').collect();
    let path_segs: Vec<&str> = path.trim_matches('/').split('/').collect();
    if pat_segs.len() != path_segs.len() {
        return false;
    }
    pat_segs
        .iter()
        .zip(path_segs.iter())
        .all(|(p, a)| p.starts_with(':') || *p == "*" || p == a)
}

// ---------------------------------------------------------------------------
// Callable Invocation (`SecurityPolicy()`, `URL(...)`, `ServerConfig(...)`)
// ---------------------------------------------------------------------------

pub fn invoke_named_callable(name: &str, args: &[RuntimeValue]) -> RuntimeValue {
    match name {
        // ---- Net ----
        "Net.IPAddress" | "Net.parseIP" => {
            let s = arg_str(args, 0);
            match IpAddress::parse(&s) {
                Ok(ip) => ip_to_runtime_obj(ip),
                Err(e) => make_error_obj(NetworkErrorKind::InvalidAddress, e),
            }
        }
        "Net.CidrBlock" => {
            let s = arg_str(args, 0);
            match CidrBlock::parse(&s) {
                Ok(c) => cidr_to_runtime_obj(c),
                Err(e) => make_error_obj(NetworkErrorKind::InvalidAddress, e),
            }
        }
        "Net.SocketAddress" => {
            if args.len() >= 2 {
                match IpAddress::parse(&arg_str(args, 0)) {
                    Ok(ip) => {
                        socket_addr_to_runtime_obj(SocketAddress::new(ip, arg_i64(args, 1) as u16))
                    }
                    Err(e) => make_error_obj(NetworkErrorKind::InvalidAddress, e),
                }
            } else {
                match SocketAddress::parse(&arg_str(args, 0)) {
                    Ok(sa) => socket_addr_to_runtime_obj(sa),
                    Err(e) => make_error_obj(NetworkErrorKind::InvalidAddress, e),
                }
            }
        }
        "Net.NetworkPolicy" => {
            let id = policy_store().insert(NetworkPolicy::new());
            let mut m = make_tagged("NetworkPolicy", id);
            m.insert("allowLoopback".to_string(), RuntimeValue::Bool(true));
            m.insert("allowPrivate".to_string(), RuntimeValue::Bool(true));
            RuntimeValue::Object(m.into())
        }
        "Net.interfaces" => {
            let list = list_network_interfaces()
                .into_iter()
                .map(|iface| {
                    let mut m = FieldMap::new();
                    m.insert("name".to_string(), RuntimeValue::String(iface.name));
                    m.insert("isUp".to_string(), RuntimeValue::Bool(iface.is_up));
                    m.insert(
                        "isLoopback".to_string(),
                        RuntimeValue::Bool(iface.is_loopback),
                    );
                    m.insert(
                        "mac".to_string(),
                        RuntimeValue::String(iface.mac_address.unwrap_or_default()),
                    );
                    m.insert(
                        "addresses".to_string(),
                        RuntimeValue::Array(
                            iface
                                .addresses
                                .into_iter()
                                .map(RuntimeValue::String)
                                .collect(),
                        ),
                    );
                    RuntimeValue::Object(m.into())
                })
                .collect();
            RuntimeValue::Array(list)
        }
        "Net.tcpListen" | "Net.TcpListener" => {
            let addr_s = if args.len() >= 2 {
                format!("{}:{}", arg_str(args, 0), arg_i64(args, 1))
            } else {
                arg_str(args, 0)
            };
            let Ok(sa) = addr_s.parse::<SocketAddr>() else {
                return make_error_obj(
                    NetworkErrorKind::InvalidAddress,
                    format!("invalid bind address: {addr_s}"),
                );
            };
            match TcpServer::bind(sa, SocketConfig::default(), 1024) {
                Ok(srv) => {
                    let port = srv.local_addr().map(|a| a.port() as i64).unwrap_or(0);
                    let id = tcp_srv_store().insert(Arc::new(srv));
                    let mut m = make_tagged("TcpListener", id);
                    m.insert("port".to_string(), RuntimeValue::Int(port));
                    RuntimeValue::Object(m.into())
                }
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "Net.resolve" => {
            let host = arg_str(args, 0);
            let res = global_runtime()
                .block_on(async move { global_dns_resolver().lookup(&host, None).await });
            match res {
                Ok(r) => RuntimeValue::Array(
                    r.addresses
                        .into_iter()
                        .filter_map(|ip| IpAddress::parse(&ip.to_string()).ok())
                        .map(ip_to_runtime_obj)
                        .collect(),
                ),
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "Net.tcpConnect" | "Net.TcpStream" => {
            let addr_s = if args.len() >= 2 {
                format!("{}:{}", arg_str(args, 0), arg_i64(args, 1))
            } else {
                arg_str(args, 0)
            };
            let res = global_runtime().block_on(async move {
                let sa = if let Ok(sa) = addr_s.parse::<SocketAddr>() {
                    sa
                } else {
                    let (host, port) = crate::net::transport::split_host_port(&addr_s)?;
                    let addrs = global_dns_resolver()
                        .lookup_socket_addrs(&host, port, None)
                        .await?;
                    *addrs.first().ok_or_else(|| {
                        NetworkError::new(NetworkErrorKind::DnsError, "no resolved addresses")
                    })?
                };
                TcpConnection::connect_addr(sa, SocketConfig::default(), None).await
            });
            match res {
                Ok(conn) => RuntimeValue::Object(tcp_stream_object(conn).into()),
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "Net.udpBind" | "Net.UdpSocket" => {
            let addr_s = if args.len() >= 2 {
                format!("{}:{}", arg_str(args, 0), arg_i64(args, 1))
            } else {
                arg_str(args, 0)
            };
            let Ok(sa) = addr_s.parse::<SocketAddr>() else {
                return make_error_obj(
                    NetworkErrorKind::InvalidAddress,
                    format!("invalid bind address: {addr_s}"),
                );
            };
            match UdpEndpoint::bind(sa, SocketConfig::default()) {
                Ok(ep) => {
                    let port = ep.local_addr().map(|a| a.port() as i64).unwrap_or(0);
                    let id = udp_ep_store().insert(Arc::new(ep));
                    let mut m = make_tagged("UdpSocket", id);
                    m.insert("port".to_string(), RuntimeValue::Int(port));
                    RuntimeValue::Object(m.into())
                }
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }

        // ---- DNS ----
        "DNS.resolve" | "DNS.lookup" => {
            let raw = arg_str(args, 0);
            let host = if raw.parse::<SocketAddr>().is_ok() {
                raw.parse::<SocketAddr>()
                    .map(|sa| sa.ip().to_string())
                    .unwrap_or(raw)
            } else if raw.contains(':') && !raw.starts_with('[') && raw.matches(':').count() == 1 {
                raw.split(':').next().unwrap_or(&raw).to_string()
            } else {
                raw
            };
            let res = global_runtime()
                .block_on(async move { global_dns_resolver().lookup(&host, None).await });
            match res {
                Ok(r) => RuntimeValue::Array(
                    r.addresses
                        .into_iter()
                        .map(|ip| RuntimeValue::String(ip.to_string()))
                        .collect(),
                ),
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "DNS.query" => {
            let host = arg_str(args, 0);
            let rtype_s = if args.len() > 1 {
                arg_str(args, 1)
            } else {
                "A".to_string()
            };
            let Ok(rtype) = dns_type_from_str(&rtype_s) else {
                return make_error_obj(
                    NetworkErrorKind::DnsError,
                    format!("unknown DNS record type: {rtype_s}"),
                );
            };
            let res = global_runtime().block_on(async move {
                global_dns_resolver()
                    .query_records(&host, rtype, None)
                    .await
            });
            match res {
                Ok(resp) => RuntimeValue::Array(
                    resp.records.iter().map(dns_record_to_runtime_obj).collect(),
                ),
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "DNS.reverseLookup" => {
            let ip_s = arg_str(args, 0);
            let Ok(ip) = ip_s.parse::<std::net::IpAddr>() else {
                return make_error_obj(
                    NetworkErrorKind::InvalidAddress,
                    format!("invalid IP: {ip_s}"),
                );
            };
            let res = global_runtime()
                .block_on(async move { global_dns_resolver().reverse_lookup_ptr(ip, None).await });
            match res {
                Ok(names) => {
                    RuntimeValue::Array(names.into_iter().map(RuntimeValue::String).collect())
                }
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "DNS.verifyDnssec" => {
            let domain = arg_str(args, 0);
            let _ = root_trust_anchors();
            let res = global_runtime().block_on(async move {
                global_dns_resolver()
                    .verify_dnssec(&domain, crate::net::dns::DNS_TYPE_A, None)
                    .await
            });
            let mut m = FieldMap::new();
            match res {
                Ok(status) => {
                    m.insert(
                        "verified".to_string(),
                        RuntimeValue::Bool(status == DnssecStatus::Secure),
                    );
                    m.insert(
                        "status".to_string(),
                        RuntimeValue::String(format!("{status:?}")),
                    );
                }
                Err(e) => {
                    m.insert("verified".to_string(), RuntimeValue::Bool(false));
                    m.insert("status".to_string(), RuntimeValue::String(e.message));
                }
            }
            RuntimeValue::Object(m.into())
        }
        "DNS.Resolver" => {
            let mut m = make_tagged("DnsResolver", 0);
            m.insert("cacheEnabled".to_string(), RuntimeValue::Bool(true));
            RuntimeValue::Object(m.into())
        }
        "DNS.Policy" => {
            let mut m = make_tagged("DnsPolicy", 0);
            m.insert("deny_loopback".to_string(), RuntimeValue::Bool(false));
            m.insert("deny_private".to_string(), RuntimeValue::Bool(false));
            RuntimeValue::Object(m.into())
        }
        "DNS.discover" => {
            let service = arg_str(args, 0);
            let Ok(rtype) = dns_type_from_str("SRV") else {
                return make_error_obj(
                    NetworkErrorKind::DnsError,
                    "SRV record type is unavailable".to_string(),
                );
            };
            let res = global_runtime().block_on(async move {
                global_dns_resolver()
                    .query_records(&service, rtype, None)
                    .await
            });
            match res {
                Ok(resp) => {
                    let mut endpoints = Vec::new();
                    for rec in &resp.records {
                        if let DnsRecordData::Srv {
                            priority,
                            weight,
                            port,
                            target,
                        } = &rec.data
                        {
                            let mut ep = FieldMap::new();
                            ep.insert("host".to_string(), RuntimeValue::String(target.clone()));
                            ep.insert("port".to_string(), RuntimeValue::Int(*port as i64));
                            ep.insert("priority".to_string(), RuntimeValue::Int(*priority as i64));
                            ep.insert("weight".to_string(), RuntimeValue::Int(*weight as i64));
                            endpoints.push((*priority, RuntimeValue::Object(ep.into())));
                        }
                    }
                    endpoints.sort_by_key(|(priority, _)| *priority);
                    RuntimeValue::Array(endpoints.into_iter().map(|(_, ep)| ep).collect())
                }
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "DNS.happyEyeballs" => {
            let host = arg_str(args, 0);
            let port = arg_i64(args, 1) as u16;
            let timeout = arg_i64(args, 2);
            let mut cfg = SocketConfig::default();
            if timeout > 0 {
                cfg.connect_timeout = Some(Duration::from_millis(timeout as u64));
            }
            let res = global_runtime().block_on(async move {
                crate::net::dns::connect_happy_eyeballs(&host, port, cfg, None).await
            });
            match res {
                Ok(conn) => RuntimeValue::Object(tcp_stream_object(conn).into()),
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }

        // ---- TLS ----
        "TLS.SecurityPolicy" => {
            RuntimeValue::Object(make_tagged("SecurityPolicyFactory", 1).into())
        }
        "TLS.TrustStore" => RuntimeValue::Object(make_tagged("TrustStoreFactory", 1).into()),
        "TLS.Certificate" => RuntimeValue::Object(make_tagged("CertificateFactory", 1).into()),
        "TLS.connect" | "TLS.connectWithOptions" => {
            let host = arg_str(args, 0);
            let port = if args.len() > 1 {
                arg_i64(args, 1) as u16
            } else {
                443
            };
            let cfg = tls_opts_from_value(args.get(2));
            let res = global_runtime().block_on(async move {
                let addrs = global_dns_resolver()
                    .lookup_socket_addrs(&host, port, None)
                    .await?;
                let sa = *addrs.first().ok_or_else(|| {
                    NetworkError::new(NetworkErrorKind::DnsError, "no resolved addresses")
                })?;
                let tcp = TcpConnection::connect_addr(sa, SocketConfig::default(), None).await?;
                AsyncTlsStream::connect_over_tcp(tcp, &host, &cfg, None).await
            });
            match res {
                Ok(stream) => {
                    let id = tls_conn_store().insert(Arc::new(AsyncMutex::new(stream)));
                    RuntimeValue::Object(make_tagged("TlsSocket", id).into())
                }
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "TLS.wrap" => {
            let stream_id = match args.first() {
                Some(RuntimeValue::Object(m)) => {
                    m.get("__net_id").and_then(|v| v.as_i64()).unwrap_or(0)
                }
                Some(v) => v.as_i64().unwrap_or(0),
                None => 0,
            };
            let host = arg_str(args, 1);
            let cfg = tls_opts_from_value(args.get(2));
            let Some(tcp_arc) = tcp_conn_store().remove(stream_id) else {
                return make_error_obj(
                    NetworkErrorKind::InvalidAddress,
                    "invalid TCP stream for TLS.wrap",
                );
            };
            let res = global_runtime().block_on(async move {
                let tcp = Arc::try_unwrap(tcp_arc)
                    .map(|m| m.into_inner())
                    .map_err(|_| {
                        NetworkError::new(NetworkErrorKind::TlsError, "TCP stream still shared")
                    })?;
                AsyncTlsStream::wrap_tcp_client(tcp, &host, &cfg, None).await
            });
            match res {
                Ok(tls) => {
                    let id = tls_conn_store().insert(Arc::new(AsyncMutex::new(tls)));
                    RuntimeValue::Object(make_tagged("TlsSocket", id).into())
                }
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "TLS.listen" | "TLS.listenPem" => {
            let addr_s = arg_str(args, 0);
            let cert = arg_str(args, 1).into_bytes();
            let key = arg_str(args, 2).into_bytes();
            let Ok(sa) = addr_s.parse::<SocketAddr>() else {
                return make_error_obj(
                    NetworkErrorKind::InvalidAddress,
                    format!("invalid bind addr: {addr_s}"),
                );
            };
            let cfg = TlsServerConfig::from_pem(cert, key);
            match AsyncTlsListener::bind(sa, SocketConfig::default(), 1024, &cfg) {
                Ok(l) => {
                    let port = l.local_addr().map(|a| a.port() as i64).unwrap_or(0);
                    let id = tls_srv_store().insert(Arc::new(l));
                    let mut m = make_tagged("TlsListener", id);
                    m.insert("port".to_string(), RuntimeValue::Int(port));
                    RuntimeValue::Object(m.into())
                }
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "TLS.listenFiles" => {
            let addr_s = arg_str(args, 0);
            let cert_path = arg_str(args, 1);
            let key_path = arg_str(args, 2);
            let Ok(sa) = addr_s.parse::<SocketAddr>() else {
                return make_error_obj(
                    NetworkErrorKind::InvalidAddress,
                    format!("invalid bind addr: {addr_s}"),
                );
            };
            match TlsServerConfig::from_pem_files(&cert_path, &key_path)
                .and_then(|cfg| AsyncTlsListener::bind(sa, SocketConfig::default(), 1024, &cfg))
            {
                Ok(l) => {
                    let port = l.local_addr().map(|a| a.port() as i64).unwrap_or(0);
                    let id = tls_srv_store().insert(Arc::new(l));
                    let mut m = make_tagged("TlsListener", id);
                    m.insert("port".to_string(), RuntimeValue::Int(port));
                    RuntimeValue::Object(m.into())
                }
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "TLS.generateSelfSigned" => {
            let cn = if args.is_empty() {
                "localhost".to_string()
            } else {
                arg_str(args, 0)
            };
            match generate_self_signed_cert(&cn, &[cn.clone(), "127.0.0.1".to_string()]) {
                Ok((cert, key)) => {
                    let mut m = FieldMap::new();
                    m.insert(
                        "certPem".to_string(),
                        RuntimeValue::String(String::from_utf8_lossy(&cert).into_owned()),
                    );
                    m.insert(
                        "keyPem".to_string(),
                        RuntimeValue::String(String::from_utf8_lossy(&key).into_owned()),
                    );
                    RuntimeValue::Object(m.into())
                }
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "TLS.bindServer" => {
            // STARTTLS-style: wrap an existing TCP stream as a TLS server socket.
            let stream_id = extract_net_id(args.first());
            let cert = arg_str(args, 1).into_bytes();
            let key = arg_str(args, 2).into_bytes();
            let Some(tcp_arc) = tcp_conn_store().remove(stream_id) else {
                return make_error_obj(
                    NetworkErrorKind::InvalidAddress,
                    "invalid TCP stream for TLS.bindServer",
                );
            };
            let cfg = TlsServerConfig::from_pem(cert, key);
            let res = global_runtime().block_on(async move {
                let tcp = Arc::try_unwrap(tcp_arc)
                    .map(|m| m.into_inner())
                    .map_err(|_| {
                        NetworkError::new(NetworkErrorKind::TlsError, "TCP stream still shared")
                    })?;
                AsyncTlsStream::wrap_tcp_server(tcp, &cfg, None).await
            });
            match res {
                Ok(tls) => {
                    let id = tls_conn_store().insert(Arc::new(AsyncMutex::new(tls)));
                    RuntimeValue::Object(make_tagged("TlsSocket", id).into())
                }
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "TLS.Server" => {
            // Prefer explicit bind address form (addr, certPem, keyPem); also accept
            // (TcpListener-like object, certPem, keyPem) by reading listener port/addr.
            if args.len() >= 3 {
                if matches!(args.first(), Some(RuntimeValue::Object(m)) if m.get("__net_kind").map(val_str).as_deref() == Some("TcpListener"))
                {
                    let lid = extract_net_id(args.first());
                    let addr = tcp_srv_store()
                        .with_ref(lid, |l| {
                            l.local_addr()
                                .map(|a| a.to_string())
                                .unwrap_or_else(|_| "127.0.0.1:0".to_string())
                        })
                        .unwrap_or_else(|| "127.0.0.1:0".to_string());
                    let cert = arg_str(args, 1).into_bytes();
                    let key = arg_str(args, 2).into_bytes();
                    let Ok(sa) = addr.parse::<SocketAddr>() else {
                        return make_error_obj(
                            NetworkErrorKind::InvalidAddress,
                            format!("invalid bind addr from TcpListener: {addr}"),
                        );
                    };
                    let cfg = TlsServerConfig::from_pem(cert, key);
                    return match AsyncTlsListener::bind(sa, SocketConfig::default(), 1024, &cfg) {
                        Ok(l) => {
                            let port = l.local_addr().map(|a| a.port() as i64).unwrap_or(0);
                            let id = tls_srv_store().insert(Arc::new(l));
                            let mut m = make_tagged("TlsListener", id);
                            m.insert("port".to_string(), RuntimeValue::Int(port));
                            RuntimeValue::Object(m.into())
                        }
                        Err(e) => make_error_obj(e.kind, e.message),
                    };
                }
                return invoke_named_callable("TLS.listen", args);
            }
            make_error_obj(
                NetworkErrorKind::InvalidAddress,
                "TLS.Server requires (addr|tcpListener, certPem, keyPem)",
            )
        }
        "TLS.write" | "TLS.writeText" | "TLS.writeBytes" => {
            let id = extract_net_id(args.first());
            let method = match name {
                "TLS.writeBytes" => "writeBytes",
                "TLS.writeText" => "writeText",
                _ => "write",
            };
            let rest = args.get(1..).unwrap_or(&[]);
            dispatch_tls_socket_method(id, method, rest).unwrap_or_else(|| {
                make_error_obj(
                    NetworkErrorKind::TlsError,
                    "invalid TlsSocket for TLS.write",
                )
            })
        }
        "TLS.read" | "TLS.readText" | "TLS.readBytes" => {
            let id = extract_net_id(args.first());
            let method = if name == "TLS.readBytes" {
                "readBytes"
            } else {
                "read"
            };
            dispatch_tls_socket_method(id, method, args.get(1..).unwrap_or(&[])).unwrap_or_else(
                || make_error_obj(NetworkErrorKind::TlsError, "invalid TlsSocket for TLS.read"),
            )
        }
        "TLS.version" | "TLS.alpn" | "TLS.peerCertificates" | "TLS.trace" | "TLS.close" => {
            let id = extract_net_id(args.first());
            let method = match name {
                "TLS.version" => "version",
                "TLS.alpn" => "alpn",
                "TLS.peerCertificates" => "peerCertificates",
                "TLS.trace" => "trace",
                _ => "close",
            };
            dispatch_tls_socket_method(id, method, &[]).unwrap_or_else(|| {
                make_error_obj(
                    NetworkErrorKind::TlsError,
                    format!("invalid TlsSocket for {name}"),
                )
            })
        }

        // ---- HTTP ----
        "HTTP.ClientBuilder" | "HTTP.AsyncClientBuilder" => {
            let mut m = make_tagged("HttpClientBuilder", 0);
            m.insert(
                "versionPolicy".to_string(),
                RuntimeValue::String("auto".to_string()),
            );
            m.insert("followRedirects".to_string(), RuntimeValue::Bool(true));
            RuntimeValue::Object(m.into())
        }
        "HTTP.Client" | "HTTP.AsyncClient" => {
            let empty_map = FieldMap::new();
            let cfg = client_config_from_builder_map(match args.first() {
                Some(RuntimeValue::Object(m)) => m,
                _ => &empty_map,
            });
            let id = http_client_store().insert(Arc::new(HttpClient::new(cfg)));
            RuntimeValue::Object(make_tagged("HttpClient", id).into())
        }
        "HTTP.Router" => {
            let id = router_store().insert(Arc::new(Mutex::new(NativeRouterState::default())));
            RuntimeValue::Object(make_tagged("HttpRouter", id).into())
        }
        "HTTP.TestClient" => {
            let router_id = match args.first() {
                Some(RuntimeValue::Object(m)) => {
                    m.get("__net_id").and_then(|v| v.as_i64()).unwrap_or(0)
                }
                _ => 0,
            };
            RuntimeValue::Object(make_tagged("HttpTestClient", router_id).into())
        }
        "HTTP.MockClient" => {
            let id =
                mock_client_store().insert(Arc::new(Mutex::new(NativeMockClientState::default())));
            RuntimeValue::Object(make_tagged("HttpMockClient", id).into())
        }
        "HTTP.CookieJar" => {
            let id = cookie_jar_store().insert(Arc::new(CookieJar::new()));
            RuntimeValue::Object(make_tagged("CookieJar", id).into())
        }
        "HTTP.ResponseCache" => {
            let cap = arg_i64(args, 0).max(64) as usize;
            let ttl = arg_i64(args, 1).max(60) as u64;
            let id =
                cache_store().insert(Arc::new(ResponseCache::new(cap, Duration::from_secs(ttl))));
            RuntimeValue::Object(make_tagged("ResponseCache", id).into())
        }
        "HTTP.RateLimiter" => {
            let cap = arg_i64(args, 0).max(1) as usize;
            let rps = args.get(1).and_then(|v| v.as_f64()).unwrap_or(10.0);
            let id = rate_limiter_store().insert(Arc::new(RateLimiter::new(cap, rps)));
            RuntimeValue::Object(make_tagged("RateLimiter", id).into())
        }
        "HTTP.CircuitBreaker" => {
            let thresh = arg_i64(args, 0).max(1) as usize;
            let ms = arg_i64(args, 1).max(1000) as u64;
            let id = circuit_breaker_store().insert(Arc::new(CircuitBreaker::new(
                thresh,
                Duration::from_millis(ms),
            )));
            RuntimeValue::Object(make_tagged("CircuitBreaker", id).into())
        }
        "HTTP.LoadBalancer" => {
            let targets = match args.first() {
                Some(RuntimeValue::Array(arr)) => arr.iter().map(val_str).collect(),
                _ => Vec::new(),
            };
            let id = load_balancer_store().insert(Arc::new(LoadBalancer::new(
                targets,
                LoadBalancerStrategy::RoundRobin,
            )));
            RuntimeValue::Object(make_tagged("LoadBalancer", id).into())
        }
        "HTTP.Server" | "HTTP.serve" => {
            let mut addr = "127.0.0.1:0".to_string();
            let mut router_id = 0i64;
            for a in args {
                match a {
                    RuntimeValue::Object(m) => {
                        if matches!(m.get("__net_kind"), Some(RuntimeValue::String(k)) if k == "HttpRouter")
                        {
                            router_id = m.get("__net_id").and_then(|v| v.as_i64()).unwrap_or(0);
                        } else {
                            let host = m
                                .get("host")
                                .map(val_str)
                                .unwrap_or_else(|| "127.0.0.1".to_string());
                            let port = m.get("port").and_then(|v| v.as_i64()).unwrap_or(0);
                            addr = format!("{host}:{port}");
                        }
                    }
                    RuntimeValue::String(s) => addr = s.clone(),
                    RuntimeValue::Int(p) => addr = format!("127.0.0.1:{p}"),
                    _ => {}
                }
            }
            let Ok(sa) = addr.parse::<SocketAddr>() else {
                return make_error_obj(
                    NetworkErrorKind::InvalidAddress,
                    format!("invalid HTTP server addr: {addr}"),
                );
            };
            let mut router = HttpRouter::new();
            router.any("/*", move |req| {
                let mut hdrs = FieldMap::new();
                for (k, v) in req.headers.iter() {
                    hdrs.insert(k.to_ascii_lowercase(), RuntimeValue::String(v.to_string()));
                }
                let full_path = match &req.query {
                    Some(q) if !q.is_empty() => format!("{}?{}", req.path, q),
                    _ => req.path.clone(),
                };
                let body_s = String::from_utf8_lossy(&req.body).into_owned();
                let resp =
                    dispatch_router_request(router_id, &req.method, &full_path, &body_s, &hdrs);
                async move { resp }
            });
            match HttpServer::bind(sa, HttpServerConfig::default(), router) {
                Ok(srv) => {
                    let port = srv.local_addr().map(|a| a.port() as i64).unwrap_or(0);
                    let id = http_srv_store().insert(Arc::new(srv));
                    let mut m = make_tagged("HttpServer", id);
                    m.insert("port".to_string(), RuntimeValue::Int(port));
                    m.insert("addr".to_string(), RuntimeValue::String(addr.clone()));
                    m.insert("routerId".to_string(), RuntimeValue::Int(router_id));
                    RuntimeValue::Object(m.into())
                }
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "HTTP.ServerConfig" => {
            let mut m = make_tagged("HttpServerConfig", 0);
            if let Some(RuntimeValue::Object(opts)) = args.first() {
                for (k, v) in opts {
                    m.insert(k.clone(), v.clone());
                }
            }
            RuntimeValue::Object(m.into())
        }
        "HTTP.get" | "HTTP.post" | "HTTP.put" | "HTTP.delete" | "HTTP.patch" | "HTTP.head" => {
            let method = name
                .strip_prefix("HTTP.")
                .unwrap_or("get")
                .to_ascii_uppercase();
            let url = arg_str(args, 0);
            let client = HttpClient::new(HttpClientConfig::default());
            let (body, opts) = if matches!(method.as_str(), "POST" | "PUT" | "PATCH") {
                (
                    args.get(1).map(|v| match v {
                        RuntimeValue::Object(_) => runtime_value_to_json_string(v).into_bytes(),
                        other => val_str(other).into_bytes(),
                    }),
                    args.get(2),
                )
            } else {
                (None, args.get(1))
            };
            match run_http_client_sync(&client, &method, &url, body, opts) {
                Ok(resp) => http_response_to_runtime_obj(&resp, &url),
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "HTTP.request" | "HTTP.fetch" => {
            let url = arg_str(args, 0);
            let opts = args.get(1).or_else(|| args.first());
            let method = match opts {
                Some(RuntimeValue::Object(m)) => m
                    .get("method")
                    .map(val_str)
                    .unwrap_or_else(|| "GET".to_string()),
                _ => "GET".to_string(),
            };
            let target_url = if url.starts_with("http") {
                url
            } else {
                match opts {
                    Some(RuntimeValue::Object(m)) => m.get("url").map(val_str).unwrap_or(url),
                    _ => url,
                }
            };
            let client = HttpClient::new(HttpClientConfig::default());
            match run_http_client_sync(&client, &method, &target_url, None, opts) {
                Ok(resp) => http_response_to_runtime_obj(&resp, &target_url),
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }

        // ---- WebSocket ----
        "WebSocket.ClientConfig" => {
            let mut m = make_tagged("WsClientConfig", 0);
            if let Some(RuntimeValue::Object(opts)) = args.first() {
                for (k, v) in opts {
                    m.insert(k.clone(), v.clone());
                }
            }
            RuntimeValue::Object(m.into())
        }
        "WebSocket.ServerConfig" => {
            let mut m = make_tagged("WsServerConfig", 0);
            if let Some(RuntimeValue::Object(opts)) = args.first() {
                for (k, v) in opts {
                    m.insert(k.clone(), v.clone());
                }
            }
            RuntimeValue::Object(m.into())
        }
        "WebSocket.isError" => RuntimeValue::Bool(args.first().is_some_and(is_error_val)),
        "WebSocket.RoomRegistry" => {
            let id = ws_room_store().insert(Arc::new(WebSocketRoomRegistry::new()));
            RuntimeValue::Object(make_tagged("WsRoomRegistry", id).into())
        }
        "WebSocket.connect" | "WebSocket.connectWithConfig" | "WebSocket.connectAsync" => {
            let url = arg_str(args, 0);
            let mut ws_cfg = WsConfig::default();
            if let Some(RuntimeValue::Object(opts)) = args.get(1) {
                if let Some(ms) = opts
                    .get("connect_timeout")
                    .or_else(|| opts.get("connectTimeout"))
                    .and_then(|v| v.as_i64())
                    && ms > 0
                {
                    ws_cfg.handshake_timeout = Some(Duration::from_millis(ms as u64));
                }
                if let Some(RuntimeValue::Array(subs)) =
                    opts.get("subprotocols").or_else(|| opts.get("protocols"))
                {
                    ws_cfg.subprotocols = subs.iter().map(val_str).collect();
                }
                if let Some(RuntimeValue::Bool(comp)) = opts
                    .get("compression")
                    .or_else(|| opts.get("permessage_deflate"))
                {
                    ws_cfg.enable_compression = *comp;
                }
                if let Some(pem) = opts.get("tls_ca_pem").map(val_str)
                    && !pem.is_empty()
                {
                    ws_cfg.tls.custom_ca_pems.push(pem.into_bytes());
                }
                if matches!(opts.get("verify_tls"), Some(RuntimeValue::Bool(false))) {
                    ws_cfg.tls = ws_cfg.tls.danger_disable_cert_verification_for_dev();
                }
            }
            let res = global_runtime().block_on(async move {
                WebSocketConnection::connect(&url, &HttpHeaders::new(), ws_cfg, None).await
            });
            match res {
                Ok(ws) => {
                    let id = ws_conn_store().insert(Arc::new(AsyncMutex::new(ws)));
                    let mut m = make_tagged("WebSocketConnection", id);
                    m.insert(
                        "state".to_string(),
                        RuntimeValue::String("OPEN".to_string()),
                    );
                    RuntimeValue::Object(m.into())
                }
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }
        "WebSocket.computeAcceptKey" => {
            RuntimeValue::String(compute_websocket_accept(&arg_str(args, 0)))
        }
        "WebSocket.generateKey" => RuntimeValue::String(generate_websocket_key()),
        "WebSocket.WebSocketError" => {
            let kind = if args.is_empty() {
                "Error".to_string()
            } else {
                arg_str(args, 0)
            };
            let message = arg_str(args, 1);
            let mut m = FieldMap::new();
            m.insert(
                "__net_kind".to_string(),
                RuntimeValue::String("WebSocketError".to_string()),
            );
            m.insert("__is_error".to_string(), RuntimeValue::Bool(true));
            m.insert("isError".to_string(), RuntimeValue::Bool(true));
            m.insert("kind".to_string(), RuntimeValue::String(kind));
            m.insert("message".to_string(), RuntimeValue::String(message));
            if let Some(cause) = args.get(2) {
                m.insert("cause".to_string(), cause.clone());
            }
            RuntimeValue::Object(m.into())
        }
        "WebSocket.WebSocketMessage" => {
            let mut m = FieldMap::new();
            m.insert(
                "__net_kind".to_string(),
                RuntimeValue::String("WebSocketMessage".to_string()),
            );
            if let Some(RuntimeValue::Object(opts)) = args.first() {
                for (k, v) in opts {
                    m.insert(k.clone(), v.clone());
                }
            } else if let Some(RuntimeValue::String(s)) = args.first() {
                m.insert("type".to_string(), RuntimeValue::String("text".to_string()));
                m.insert("data".to_string(), RuntimeValue::String(s.clone()));
            } else if let Some(RuntimeValue::Array(arr)) = args.first() {
                m.insert(
                    "type".to_string(),
                    RuntimeValue::String("binary".to_string()),
                );
                m.insert("data".to_string(), RuntimeValue::Array(arr.clone()));
            }
            RuntimeValue::Object(m.into())
        }
        "WebSocket.WebSocketFrame" => {
            let mut m = FieldMap::new();
            m.insert(
                "__net_kind".to_string(),
                RuntimeValue::String("WebSocketFrame".to_string()),
            );
            m.insert(
                "fin".to_string(),
                RuntimeValue::Bool(arg_bool(args, 0) || args.is_empty()),
            );
            m.insert("opcode".to_string(), RuntimeValue::Int(arg_i64(args, 1)));
            m.insert(
                "payload".to_string(),
                args.get(2)
                    .cloned()
                    .unwrap_or(RuntimeValue::Array(vec![].into())),
            );
            if let Some(RuntimeValue::Object(opts)) = args.first() {
                for (k, v) in opts {
                    m.insert(k.clone(), v.clone());
                }
            }
            RuntimeValue::Object(m.into())
        }
        "WebSocket.WebSocketConnection" => {
            // Wrap an existing TCP/TLS socket into a pending WS connection descriptor.
            let mut m = make_tagged("WebSocketConnection", 0);
            m.insert(
                "state".to_string(),
                RuntimeValue::String("CONNECTING".to_string()),
            );
            if let Some(sock) = args.first() {
                m.insert("socket".to_string(), sock.clone());
            }
            m.insert(
                "isClient".to_string(),
                RuntimeValue::Bool(arg_bool(args, 1) || args.len() < 2),
            );
            if let Some(cfg) = args.get(2) {
                m.insert("config".to_string(), cfg.clone());
            }
            RuntimeValue::Object(m.into())
        }
        "WebSocket.joinRoom" => {
            let room = arg_str(args, 0);
            let conn_id = extract_net_id(args.get(1)) as u64;
            default_ws_room_registry().join_room(&room, conn_id);
            RuntimeValue::Bool(true)
        }
        "WebSocket.leaveRoom" => {
            let room = arg_str(args, 0);
            let conn_id = extract_net_id(args.get(1)) as u64;
            default_ws_room_registry().leave_room(&room, conn_id);
            RuntimeValue::Bool(true)
        }
        "WebSocket.broadcastRoom" | "WebSocket.broadcastRoomExcept" => {
            let room = arg_str(args, 0);
            let (except, msg) = if name == "WebSocket.broadcastRoomExcept" {
                (Some(extract_net_id(args.get(1)) as u64), arg_str(args, 2))
            } else {
                (None, arg_str(args, 1))
            };
            let count = default_ws_room_registry().broadcast_room(
                &room,
                WsMessage::Text(msg.clone()),
                except,
            );
            // Also push live to open connections when present in the conn store.
            let members = default_ws_room_registry().room_members(&room);
            for mid in members {
                if except == Some(mid) {
                    continue;
                }
                if let Some(conn) = ws_conn_store().with_ref(mid as i64, Arc::clone) {
                    let msg_c = msg.clone();
                    let _ = global_runtime().block_on(async move {
                        let mut g = conn.lock().await;
                        g.send_text(&msg_c, None).await
                    });
                }
            }
            RuntimeValue::Int(count as i64)
        }
        "WebSocket.server"
        | "WebSocket.Server"
        | "WebSocket.WebSocketServer"
        | "WebSocket.listen" => {
            let mut port = 0u16;
            let mut bind_addr = "127.0.0.1".to_string();
            let mut ws_cfg = WsConfig::default();
            let mut cert_pem = None;
            let mut key_pem = None;

            if let Some(arg0) = args.first() {
                match arg0 {
                    RuntimeValue::Object(opts) => {
                        if let Some(p) = opts.get("port").and_then(|v| v.as_i64()) {
                            port = p.clamp(0, 65535) as u16;
                        }
                        if let Some(ba) = opts
                            .get("bind_address")
                            .or_else(|| opts.get("host"))
                            .map(val_str)
                        {
                            bind_addr = ba;
                        }
                        if let Some(RuntimeValue::Array(subs)) =
                            opts.get("subprotocols").or_else(|| opts.get("protocols"))
                        {
                            ws_cfg.subprotocols = subs.iter().map(val_str).collect();
                        }
                        if let Some(RuntimeValue::Array(orgs)) = opts.get("allowedOrigins") {
                            ws_cfg.allowed_origins = orgs.iter().map(val_str).collect();
                        }
                        if let Some(RuntimeValue::Bool(comp)) = opts
                            .get("compression")
                            .or_else(|| opts.get("permessage_deflate"))
                        {
                            ws_cfg.enable_compression = *comp;
                        }
                        if let Some(cp) = opts.get("certFile").map(val_str)
                            && let Ok(bytes) = std::fs::read(cp)
                        {
                            cert_pem = Some(bytes);
                        }
                        if let Some(kp) = opts.get("keyFile").map(val_str)
                            && let Ok(bytes) = std::fs::read(kp)
                        {
                            key_pem = Some(bytes);
                        }
                        if let Some(pem) = opts.get("tls_cert_pem").map(val_str)
                            && !pem.is_empty()
                        {
                            cert_pem = Some(pem.into_bytes());
                        }
                        if let Some(pem) = opts.get("tls_key_pem").map(val_str)
                            && !pem.is_empty()
                        {
                            key_pem = Some(pem.into_bytes());
                        }
                    }
                    RuntimeValue::String(s) => {
                        if let Ok(sa) = s.parse::<SocketAddr>() {
                            bind_addr = sa.ip().to_string();
                            port = sa.port();
                        }
                    }
                    RuntimeValue::Int(p) => {
                        port = (*p).clamp(0, 65535) as u16;
                    }
                    _ => {}
                }
            }
            let sa_str = format!("{bind_addr}:{port}");
            let Ok(sa) = sa_str.parse::<SocketAddr>() else {
                return make_error_obj(
                    NetworkErrorKind::InvalidAddress,
                    format!("invalid WS bind addr: {sa_str}"),
                );
            };
            let srv_res = match (&cert_pem, &key_pem) {
                (Some(c), Some(k)) => {
                    let tls_cfg = TlsServerConfig::from_pem(c.clone(), k.clone());
                    WebSocketServer::bind_tls(sa, &tls_cfg, ws_cfg.clone())
                }
                _ => WebSocketServer::bind(sa, ws_cfg.clone()),
            };
            match srv_res {
                Ok(srv) => {
                    let actual_port = srv.local_addr().map(|a| a.port()).unwrap_or(port);
                    let wrapper = NativeWsServerWrapper {
                        server: Some(Arc::new(srv)),
                        port: actual_port,
                        bind_addr,
                        tls_cert_pem: cert_pem,
                        tls_key_pem: key_pem,
                        config: ws_cfg,
                        on_connection: None,
                        echo_started: false,
                        rooms: Arc::new(WebSocketRoomRegistry::new()),
                    };
                    let id = ws_srv_store().insert(Arc::new(Mutex::new(wrapper)));
                    let mut m = make_tagged("WebSocketServer", id);
                    m.insert("port".to_string(), RuntimeValue::Int(actual_port as i64));
                    RuntimeValue::Object(m.into())
                }
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }

        // ---- URL ----
        "URL.parse" | "URL.tryParse" | "URL.URL" => {
            let input = arg_str(args, 0);
            if args.len() > 1 {
                let base_s = arg_str(args, 1);
                match URL::parse(&base_s).and_then(|b| URL::parse_relative(&input, &b)) {
                    Ok(u) => url_to_runtime_obj(u),
                    Err(e) => {
                        if name == "URL.tryParse" {
                            RuntimeValue::Null
                        } else {
                            make_error_obj(NetworkErrorKind::InvalidAddress, e)
                        }
                    }
                }
            } else {
                match URL::parse(&input) {
                    Ok(u) => url_to_runtime_obj(u),
                    Err(e) => {
                        if name == "URL.tryParse" {
                            RuntimeValue::Null
                        } else {
                            make_error_obj(NetworkErrorKind::InvalidAddress, e)
                        }
                    }
                }
            }
        }
        "URL.resolve" | "URL.join" => {
            let base_s = arg_str(args, 0);
            let rel = arg_str(args, 1);
            match URL::parse(&base_s).and_then(|b| URL::parse_relative(&rel, &b)) {
                Ok(u) => RuntimeValue::String(u.to_string()),
                Err(e) => make_error_obj(NetworkErrorKind::InvalidAddress, e),
            }
        }
        "URL.domainToAscii" => match domain_to_ascii(&arg_str(args, 0)) {
            Ok(s) => RuntimeValue::String(s),
            Err(e) => make_error_obj(NetworkErrorKind::InvalidAddress, e),
        },
        "URL.domainToUnicode" => match domain_to_unicode(&arg_str(args, 0)) {
            Ok(s) => RuntimeValue::String(s),
            Err(e) => make_error_obj(NetworkErrorKind::InvalidAddress, e),
        },
        "URL.parseData" | "URL.DataURL.parse" => invoke_named_callable("URL.DataURL", args),
        "URL.parseView" => invoke_named_callable("URL.URLView", args),
        "URL.fromFilePath" => match from_file_path(&arg_str(args, 0)) {
            Ok(u) => url_to_runtime_obj(u),
            Err(e) => make_error_obj(NetworkErrorKind::InvalidAddress, e),
        },
        "URL.toFilePath" => {
            let parsed = match args.first() {
                Some(RuntimeValue::Object(m)) if matches!(m.get("__net_kind"), Some(RuntimeValue::String(k)) if k == "URL") =>
                {
                    let url_id = m.get("__net_id").and_then(|v| v.as_i64()).unwrap_or(0);
                    url_store().with_ref(url_id, |u| u.clone())
                }
                Some(other) => URL::parse(&val_str(other)).ok(),
                None => None,
            };
            match parsed.as_ref().map(to_file_path) {
                Some(Ok(p)) => RuntimeValue::String(p),
                Some(Err(e)) => make_error_obj(NetworkErrorKind::InvalidAddress, e),
                None => RuntimeValue::Null,
            }
        }
        "URL.toDataUrl" => {
            let media = arg_str(args, 0);
            let payload = arg_str(args, 1);
            let b64 = arg_bool(args, 2);
            RuntimeValue::String(create_data_url(&media, &payload, b64))
        }
        "URL.diff" => {
            let left = url_from_runtime_arg(args.first());
            let right = url_from_runtime_arg(args.get(1));
            match (left, right) {
                (Some(a), Some(b)) => RuntimeValue::Array(
                    url_diff(&a, &b)
                        .into_iter()
                        .map(RuntimeValue::String)
                        .collect(),
                ),
                _ => RuntimeValue::Null,
            }
        }
        "URL.isValid" => RuntimeValue::Bool(URL::parse(&arg_str(args, 0)).is_ok()),
        "URL.origin" => URL::parse(&arg_str(args, 0))
            .map(|u| RuntimeValue::String(u.origin()))
            .unwrap_or(RuntimeValue::String(String::new())),
        "URL.encodeComponent" => RuntimeValue::String(percent_encode(&arg_str(args, 0))),
        "URL.decodeComponent" => {
            RuntimeValue::String(percent_decode(&arg_str(args, 0)).unwrap_or_default())
        }
        "URL.encodeQuery" => RuntimeValue::String(form_encode(&arg_str(args, 0))),
        "URL.decodeQuery" => {
            RuntimeValue::String(form_decode(&arg_str(args, 0)).unwrap_or_default())
        }
        "URL.parseQuery" => {
            let qp = QueryParams::parse(&arg_str(args, 0));
            let mut m = FieldMap::new();
            for (k, v) in qp.entries() {
                m.insert(k.to_string(), RuntimeValue::String(v.to_string()));
            }
            RuntimeValue::Object(m.into())
        }
        "URL.builder" | "URL.URLBuilder" => {
            let b = if let Some(s) = args.first().map(val_str).filter(|s| !s.is_empty()) {
                URL::parse(&s).map(|u| u.edit()).unwrap_or_default()
            } else {
                URLBuilder::new()
            };
            let id = url_builder_store().insert(b);
            RuntimeValue::Object(make_tagged("URLBuilder", id).into())
        }
        "URL.URLPattern" | "URL.pattern" => match URLPattern::parse(&arg_str(args, 0)) {
            Ok(p) => {
                let id = url_pattern_store().insert(p);
                RuntimeValue::Object(make_tagged("URLPattern", id).into())
            }
            Err(e) => make_error_obj(NetworkErrorKind::InvalidAddress, e),
        },
        "URL.URLTemplate" | "URL.template" => {
            let t = URLTemplate::parse(&arg_str(args, 0));
            let id = url_template_store().insert(t);
            RuntimeValue::Object(make_tagged("URLTemplate", id).into())
        }
        "URL.URLSecurityPolicy" | "URL.SecurityPolicy" => {
            let id = url_sec_store().insert(URLSecurityPolicy::default());
            RuntimeValue::Object(make_tagged("URLSecurityPolicy", id).into())
        }
        "URL.securityReport" => {
            let parsed = match args.first() {
                Some(RuntimeValue::Object(m)) if matches!(m.get("__net_kind"), Some(RuntimeValue::String(k)) if k == "URL") =>
                {
                    let id = m.get("__net_id").and_then(|v| v.as_i64()).unwrap_or(0);
                    url_store().with_ref(id, |u| u.clone())
                }
                Some(other) => URL::parse(&val_str(other)).ok(),
                None => None,
            };
            match parsed {
                Some(url) => RuntimeValue::Array(
                    crate::url::security::security_report(&url)
                        .into_iter()
                        .map(RuntimeValue::String)
                        .collect(),
                ),
                None => RuntimeValue::Null,
            }
        }
        "URL.DataURL" => match DataURL::parse(&arg_str(args, 0)) {
            Ok(d) => {
                let mut m = make_tagged("DataURL", 0);
                m.insert(
                    "mediaType".to_string(),
                    RuntimeValue::String(d.media_type.clone()),
                );
                m.insert(
                    "mimeType".to_string(),
                    RuntimeValue::String(d.media_type.clone()),
                );
                m.insert("isBase64".to_string(), RuntimeValue::Bool(d.is_base64));
                m.insert("base64".to_string(), RuntimeValue::Bool(d.is_base64));
                let text = d.decode_string().unwrap_or_default();
                m.insert("data".to_string(), RuntimeValue::String(text.clone()));
                m.insert("text_data".to_string(), RuntimeValue::String(text));
                RuntimeValue::Object(m.into())
            }
            Err(e) => make_error_obj(NetworkErrorKind::InvalidAddress, e),
        },
        "URL.URLView" => {
            let raw = arg_str(args, 0);
            match URLView::parse(&raw) {
                Ok(v) => {
                    let mut m = make_tagged("URLView", 0);
                    m.insert("isValid".to_string(), RuntimeValue::Bool(true));
                    m.insert("href".to_string(), RuntimeValue::String(raw.clone()));
                    m.insert(
                        "scheme".to_string(),
                        RuntimeValue::String(v.scheme().to_string()),
                    );
                    m.insert(
                        "host".to_string(),
                        RuntimeValue::String(v.host().unwrap_or("").to_string()),
                    );
                    m.insert(
                        "port".to_string(),
                        RuntimeValue::Int(
                            v.port_str()
                                .and_then(|ps| ps.parse::<i64>().ok())
                                .unwrap_or(0),
                        ),
                    );
                    m.insert(
                        "path".to_string(),
                        RuntimeValue::String(v.path().to_string()),
                    );
                    m.insert(
                        "query".to_string(),
                        RuntimeValue::String(v.query().unwrap_or("").to_string()),
                    );
                    m.insert(
                        "fragment".to_string(),
                        RuntimeValue::String(v.fragment().unwrap_or("").to_string()),
                    );
                    RuntimeValue::Object(m.into())
                }
                Err(e) => make_error_obj(NetworkErrorKind::InvalidAddress, e),
            }
        }
        "URL.URLSearchParams" => {
            let qp = if args.is_empty() {
                QueryParams::new()
            } else {
                QueryParams::parse(&arg_str(args, 0))
            };
            let id = url_params_store().insert(qp);
            RuntimeValue::Object(make_tagged("URLSearchParams", id).into())
        }

        "HTTP.DTO.define" | "WebSocket.DTO.define" => {
            let mut m = make_tagged("DtoSchema", 0);
            m.insert("name".to_string(), RuntimeValue::String(arg_str(args, 0)));
            if let Some(schema) = args.get(1) {
                m.insert("schema".to_string(), schema.clone());
            }
            m.insert("validate".to_string(), make_callable("DtoSchema.validate"));
            m.insert(
                "serialize".to_string(),
                make_callable("DtoSchema.serialize"),
            );
            m.insert(
                "toJSONSchema".to_string(),
                make_callable("DtoSchema.toJSONSchema"),
            );
            RuntimeValue::Object(m.into())
        }
        "DtoSchema.validate" => args.first().cloned().unwrap_or(RuntimeValue::Null),
        "DtoSchema.serialize" => dto_serialize(None, args.first()),
        "DtoSchema.toJSONSchema" => {
            let mut schema = FieldMap::new();
            schema.insert(
                "title".to_string(),
                RuntimeValue::String(
                    args.first()
                        .and_then(|v| match v {
                            RuntimeValue::Object(m) => m.get("name").map(val_str),
                            _ => None,
                        })
                        .unwrap_or_default(),
                ),
            );
            schema.insert(
                "type".to_string(),
                RuntimeValue::String("object".to_string()),
            );
            RuntimeValue::Object(schema.into())
        }
        "HTTP.OpenAPI.generate" => {
            let mut doc = FieldMap::new();
            doc.insert(
                "openapi".to_string(),
                RuntimeValue::String("3.0.3".to_string()),
            );
            let mut info = FieldMap::new();
            info.insert("title".to_string(), RuntimeValue::String(arg_str(args, 0)));
            info.insert(
                "version".to_string(),
                RuntimeValue::String(arg_str(args, 1)),
            );
            doc.insert("info".to_string(), RuntimeValue::Object(info.into()));
            RuntimeValue::Object(doc.into())
        }
        "HTTP.http3Stats" => {
            let mut m = FieldMap::new();
            m.insert("activeConnections".to_string(), RuntimeValue::Int(0));
            m.insert("totalStreams".to_string(), RuntimeValue::Int(0));
            RuntimeValue::Object(m.into())
        }
        "HTTP.http3StatsReset" => RuntimeValue::Null,
        "HTTP.join" => RuntimeValue::Array(args.to_vec().into()),
        "HTTP.resolveAsync" => invoke_named_callable("DNS.resolve", args),

        // ---- HTTP/3 helpers ----
        "HTTP.explain" => {
            let raw = arg_str(args, 0);
            match URL::parse(&raw) {
                Ok(url) => {
                    let mut info = FieldMap::new();
                    info.insert("url".to_string(), RuntimeValue::String(url.to_string()));
                    info.insert(
                        "scheme".to_string(),
                        RuntimeValue::String(url.scheme().to_string()),
                    );
                    info.insert(
                        "host".to_string(),
                        RuntimeValue::String(url.host().unwrap_or("").to_string()),
                    );
                    info.insert(
                        "port".to_string(),
                        RuntimeValue::Int(url.effective_port().map(|p| p as i64).unwrap_or(0)),
                    );
                    info.insert(
                        "path".to_string(),
                        RuntimeValue::String(url.path().to_string()),
                    );
                    info.insert(
                        "isHttps".to_string(),
                        RuntimeValue::Bool(url.scheme() == "https"),
                    );
                    let host = url.host().unwrap_or("");
                    info.insert(
                        "isIpv6".to_string(),
                        RuntimeValue::Bool(host.starts_with('[') || host.contains(':')),
                    );
                    RuntimeValue::Object(info.into())
                }
                Err(_) => RuntimeValue::Null,
            }
        }
        "HTTP.h3Alpn" | "HTTP.h3_alpn" => RuntimeValue::String("h3".to_string()),
        "HTTP.h3Request" | "HTTP.h3_request" => {
            let method_url = arg_str(args, 0);
            let body = args.get(1).map(val_str).unwrap_or_default().into_bytes();
            let ca = arg_str(args, 2);
            let (method, url) = {
                let trimmed = method_url.trim();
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
                } else if let Ok(pem) = std::fs::read(&ca) {
                    tls = tls.with_custom_ca_pem(pem);
                }
            }
            let client = Http3Client::new(tls);
            let mut req = HttpRequest::new(&method, url.clone());
            if !body.is_empty() {
                req.body = body;
            }
            match global_runtime().block_on(client.request(&req, None)) {
                Ok(resp) => http_response_to_runtime_obj(&resp, &url),
                Err(e) => make_error_obj(e.kind, e.message),
            }
        }

        // ---- ATP ----
        "ATP.listen" => match atp_socket_addr(args) {
            Ok(addr) => match AtpEngine::new_server(addr) {
                Ok(engine) => {
                    engine.start();
                    let id = atp_engine_obj_store().insert(engine);
                    let mut m = make_tagged("AtpServer", id);
                    m.insert("type".to_string(), RuntimeValue::String("AtpServer".into()));
                    RuntimeValue::Object(m.into())
                }
                Err(e) => make_error_obj(NetworkErrorKind::ConnectionReset, e.to_string()),
            },
            Err(e) => make_error_obj(NetworkErrorKind::InvalidAddress, e.to_string()),
        },
        "ATP.connect" => match atp_socket_addr(args) {
            Ok(addr) => match AtpEngine::new_client(addr) {
                Ok(engine) => match engine.ensure_client_handshake() {
                    Ok(conn_id) => {
                        engine.start();
                        let id = atp_conn_obj_store().insert(AtpConnObj { engine, conn_id });
                        let mut m = make_tagged("AtpConnection", id);
                        m.insert(
                            "type".to_string(),
                            RuntimeValue::String("AtpConnection".into()),
                        );
                        m.insert(
                            "connectionId".to_string(),
                            RuntimeValue::Int(conn_id.0 as i64),
                        );
                        RuntimeValue::Object(m.into())
                    }
                    Err(e) => make_error_obj(NetworkErrorKind::ConnectionReset, e.to_string()),
                },
                Err(e) => make_error_obj(NetworkErrorKind::ConnectionReset, e.to_string()),
            },
            Err(e) => make_error_obj(NetworkErrorKind::InvalidAddress, e.to_string()),
        },
        "ATP.generateIdentityKey" => {
            let kp = crate::net::atp::IdentityKeyPair::generate();
            let mut m = FieldMap::new();
            m.insert(
                "privateKeyHex".to_string(),
                RuntimeValue::String(hex::encode(kp.seed_bytes())),
            );
            m.insert(
                "publicKeyHex".to_string(),
                RuntimeValue::String(hex::encode(kp.public_bytes())),
            );
            RuntimeValue::Object(m.into())
        }
        "ATP.defaultConfig" => {
            let mut m = FieldMap::new();
            m.insert("maxPacketSize".to_string(), RuntimeValue::Int(1200));
            m.insert("maxStreams".to_string(), RuntimeValue::Int(256));
            m.insert("idleTimeout".to_string(), RuntimeValue::Int(30));
            RuntimeValue::Object(m.into())
        }

        _ => RuntimeValue::Null,
    }
}

pub fn construct_named_class(cls_name: &str, args: &[RuntimeValue]) -> Option<RuntimeValue> {
    let key = match cls_name {
        "URL" | "URL.URL" => "URL.URL",
        "URLBuilder" | "URL.URLBuilder" => "URL.URLBuilder",
        "URLPattern" | "URL.URLPattern" => "URL.URLPattern",
        "URLTemplate" | "URL.URLTemplate" => "URL.URLTemplate",
        "URLSecurityPolicy" | "URL.URLSecurityPolicy" => "URL.URLSecurityPolicy",
        "DataURL" | "URL.DataURL" => "URL.DataURL",
        "URLView" | "URL.URLView" => "URL.URLView",
        "URLSearchParams" | "URL.URLSearchParams" => "URL.URLSearchParams",
        "IPAddress" | "Net.IPAddress" => "Net.IPAddress",
        "CidrBlock" | "Net.CidrBlock" => "Net.CidrBlock",
        "SocketAddress" | "Net.SocketAddress" => "Net.SocketAddress",
        "NetworkPolicy" | "Net.NetworkPolicy" => "Net.NetworkPolicy",
        "TcpListener" | "Net.TcpListener" => "Net.TcpListener",
        "TcpStream" | "Net.TcpStream" => "Net.TcpStream",
        "UdpSocket" | "Net.UdpSocket" => "Net.UdpSocket",
        "SecurityPolicy" | "TLS.SecurityPolicy" => "TLS.SecurityPolicy",
        "TrustStore" | "TLS.TrustStore" => "TLS.TrustStore",
        "HttpClient" | "Client" | "AsyncClient" | "HTTP.Client" | "HTTP.HttpClient" => {
            "HTTP.Client"
        }
        "ClientBuilder" | "AsyncClientBuilder" | "HTTP.ClientBuilder" => "HTTP.ClientBuilder",
        "HttpRouter" | "Router" | "HTTP.Router" | "HTTP.HttpRouter" => "HTTP.Router",
        "HttpServer" | "HTTP.Server" | "HTTP.HttpServer" => "HTTP.Server",
        "TestClient" | "HTTP.TestClient" => "HTTP.TestClient",
        "MockClient" | "HTTP.MockClient" => "HTTP.MockClient",
        "CookieJar" | "HTTP.CookieJar" => "HTTP.CookieJar",
        "ResponseCache" | "HTTP.ResponseCache" => "HTTP.ResponseCache",
        "RateLimiter" | "HTTP.RateLimiter" => "HTTP.RateLimiter",
        "CircuitBreaker" | "HTTP.CircuitBreaker" => "HTTP.CircuitBreaker",
        "LoadBalancer" | "HTTP.LoadBalancer" => "HTTP.LoadBalancer",
        "WebSocketServer" | "WebSocket.Server" | "WebSocket.WebSocketServer" => "WebSocket.Server",
        "WebSocketConnection" | "WebSocket.WebSocketConnection" => "WebSocket.WebSocketConnection",
        "ClientConfig" | "WebSocket.ClientConfig" => "WebSocket.ClientConfig",
        "ServerConfig" | "WebSocket.ServerConfig" => "WebSocket.ServerConfig",
        "RoomRegistry" | "WebSocket.RoomRegistry" => "WebSocket.RoomRegistry",
        _ => return None,
    };
    Some(invoke_named_callable(key, args))
}

// ---------------------------------------------------------------------------
// Method Dispatcher (`aot_call_method_impl` -> here)
// ---------------------------------------------------------------------------

pub fn dispatch_method(
    target_handle: u64,
    map: &mut FieldMap,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    if let Some(RuntimeValue::String(callable_name)) = map.get("__net_callable") {
        let cname = callable_name.clone();
        if method == "call" || method == "invoke" || method == "new" {
            return Some(invoke_named_callable(&cname, args));
        }
        let sub = format!("{cname}.{method}");
        return Some(dispatch_static_class_method(&sub, args));
    }

    if let Some(RuntimeValue::String(mod_name)) = map.get("__net_module") {
        let qualified = format!("{mod_name}.{method}");
        let res = invoke_named_callable(&qualified, args);
        if !matches!(res, RuntimeValue::Null) || method == "tryParse" {
            return Some(res);
        }
        return Some(RuntimeValue::Null);
    }

    let kind = match map.get("__net_kind") {
        Some(RuntimeValue::String(k)) => k.clone(),
        _ => return None,
    };
    let id = map.get("__net_id").and_then(|v| v.as_i64()).unwrap_or(0);

    match kind.as_str() {
        "URL" => dispatch_url_obj_method(id, method, args),
        "DtoSchema" => match method {
            "validate" => Some(args.first().cloned().unwrap_or(RuntimeValue::Null)),
            "serialize" => Some(dto_serialize(map.get("schema"), args.first())),
            "toJSONSchema" => {
                let mut schema = FieldMap::new();
                schema.insert(
                    "title".to_string(),
                    map.get("name")
                        .cloned()
                        .unwrap_or(RuntimeValue::String(String::new())),
                );
                schema.insert(
                    "type".to_string(),
                    RuntimeValue::String("object".to_string()),
                );
                Some(RuntimeValue::Object(schema.into()))
            }
            _ => None,
        },
        "URLView" => match method {
            "toOwned" => {
                let href = map
                    .get("href")
                    .map(val_str)
                    .or_else(|| {
                        let scheme = map.get("scheme").map(val_str).unwrap_or_default();
                        let host = map.get("host").map(val_str).unwrap_or_default();
                        let path = map.get("path").map(val_str).unwrap_or_default();
                        Some(format!("{scheme}://{host}{path}"))
                    })
                    .unwrap_or_default();
                match URL::parse(&href) {
                    Ok(u) => Some(url_to_runtime_obj(u)),
                    Err(_) => Some(RuntimeValue::Null),
                }
            }
            "scheme" | "host" | "path" | "query" | "fragment" => {
                Some(map.get(method).cloned().unwrap_or(RuntimeValue::Null))
            }
            _ => None,
        },
        "URLBuilder" => dispatch_url_builder_method(id, method, args),
        "URLPattern" => dispatch_url_pattern_method(id, method, args),
        "URLTemplate" => dispatch_url_template_method(id, method, args),
        "URLSecurityPolicy" => dispatch_url_sec_method(id, method, args),
        "HttpStatus" => {
            let code = arg_i64(args, 0);
            match method {
                "isSuccess" => Some(RuntimeValue::Bool((200..300).contains(&code))),
                "isClientError" => Some(RuntimeValue::Bool((400..500).contains(&code))),
                "isServerError" => Some(RuntimeValue::Bool((500..600).contains(&code))),
                "isRedirection" => Some(RuntimeValue::Bool((300..400).contains(&code))),
                "isInformational" => Some(RuntimeValue::Bool((100..200).contains(&code))),
                "isError" => Some(RuntimeValue::Bool((400..600).contains(&code))),
                "isRetryable" => Some(RuntimeValue::Bool(matches!(
                    code,
                    408 | 425 | 429 | 500 | 502 | 503 | 504
                ))),
                _ => None,
            }
        }
        "HttpMethod" => {
            let name = arg_str(args, 0).to_ascii_uppercase();
            match method {
                "isSafe" => Some(RuntimeValue::Bool(matches!(
                    name.as_str(),
                    "GET" | "HEAD" | "OPTIONS" | "TRACE"
                ))),
                "isIdempotent" => Some(RuntimeValue::Bool(matches!(
                    name.as_str(),
                    "GET" | "HEAD" | "OPTIONS" | "PUT" | "DELETE" | "TRACE"
                ))),
                "isCacheable" => Some(RuntimeValue::Bool(matches!(
                    name.as_str(),
                    "GET" | "HEAD" | "POST"
                ))),
                "isStandard" => Some(RuntimeValue::Bool(matches!(
                    name.as_str(),
                    "GET"
                        | "POST"
                        | "PUT"
                        | "DELETE"
                        | "PATCH"
                        | "HEAD"
                        | "OPTIONS"
                        | "CONNECT"
                        | "TRACE"
                ))),
                _ => None,
            }
        }
        "DataURL" => match method {
            "text" | "asUtf8" | "decodeString" => {
                Some(map.get("text_data").cloned().unwrap_or(RuntimeValue::Null))
            }
            "toString" => Some(map.get("data").cloned().unwrap_or(RuntimeValue::Null)),
            _ => None,
        },
        "URLSearchParams" => dispatch_url_params_method(id, method, args),
        "IPAddress" => match method {
            "toString" | "canonical" => {
                Some(map.get("canonical").cloned().unwrap_or(RuntimeValue::Null))
            }
            "equals" => {
                let other = arg_str(args, 0);
                let mine = map.get("canonical").map(val_str).unwrap_or_default();
                Some(RuntimeValue::Bool(mine == other))
            }
            _ => None,
        },
        "CidrBlock" => match method {
            "contains" => {
                let target = args
                    .first()
                    .map(|v| match v {
                        RuntimeValue::Object(m) => {
                            m.get("canonical").map(val_str).unwrap_or_default()
                        }
                        other => val_str(other),
                    })
                    .unwrap_or_default();
                let Ok(ip) = IpAddress::parse(&target) else {
                    return Some(RuntimeValue::Bool(false));
                };
                let ok = cidr_store()
                    .with_ref(id, |c| c.contains(&ip))
                    .unwrap_or(false);
                Some(RuntimeValue::Bool(ok))
            }
            "toString" => Some(map.get("cidr").cloned().unwrap_or(RuntimeValue::Null)),
            _ => None,
        },
        "SocketAddress" => match method {
            "toString" => Some(map.get("address").cloned().unwrap_or(RuntimeValue::Null)),
            _ => None,
        },
        "NetworkPolicy" => dispatch_network_policy_method(id, map, method, args),
        "DnsResolver" => match method {
            "cache" | "servers" | "timeout" | "retries" => {
                if method == "cache" {
                    let enabled = !matches!(args.first(), Some(RuntimeValue::Bool(false)));
                    map.insert("cacheEnabled".to_string(), RuntimeValue::Bool(enabled));
                }
                Some(RuntimeValue::Object(map.clone().into()))
            }
            "query" => Some(invoke_named_callable("DNS.query", args)),
            "resolve" => Some(invoke_named_callable("DNS.resolve", args)),
            _ => None,
        },
        "DnsPolicy" => match method {
            "denyLoopback" => {
                map.insert("deny_loopback".to_string(), RuntimeValue::Bool(true));
                Some(RuntimeValue::Object(map.clone().into()))
            }
            "denyPrivateNetworks" => {
                map.insert("deny_private".to_string(), RuntimeValue::Bool(true));
                Some(RuntimeValue::Object(map.clone().into()))
            }
            _ => None,
        },
        "TcpListener" => dispatch_tcp_listener_method(id, method, args),
        "TcpStream" => dispatch_tcp_stream_method(id, method, args),
        "UdpSocket" => dispatch_udp_method(id, method, args),
        "SecurityPolicyFactory" => Some(dispatch_security_policy_method(method, args)),
        "TrustStoreFactory" => Some(dispatch_trust_store_method(method, args)),
        "TlsSocket" => dispatch_tls_socket_method(id, method, args),
        "TlsListener" => dispatch_tls_listener_method(id, method, args),
        "HttpClientBuilder" => dispatch_http_builder_method(target_handle, map, method, args),
        "HttpClient" => dispatch_http_client_method(id, method, args),
        "HttpRouter" => dispatch_http_router_method(target_handle, id, method, args),
        "HttpTestClient" => dispatch_http_test_client_method(id, method, args),
        "HttpMockClient" => dispatch_http_mock_client_method(id, method, args),
        "HttpServer" => dispatch_http_server_method(id, method, args),
        "HttpResponse" => match method {
            "text" => Some(
                map.get("text_body")
                    .cloned()
                    .unwrap_or(RuntimeValue::String(String::new())),
            ),
            "isSuccess" | "ok" => Some(map.get("ok").cloned().unwrap_or(RuntimeValue::Bool(false))),
            "header" => {
                let key = arg_str(args, 0).to_ascii_lowercase();
                if let Some(RuntimeValue::Object(hdrs)) = map.get("headers") {
                    Some(hdrs.get(&key).cloned().unwrap_or(RuntimeValue::Null))
                } else {
                    Some(RuntimeValue::Null)
                }
            }
            _ => None,
        },
        "HttpIncomingRequest" => match method {
            "text" => Some(
                map.get("body")
                    .cloned()
                    .unwrap_or(RuntimeValue::String(String::new())),
            ),
            "header" => {
                let key = arg_str(args, 0).to_ascii_lowercase();
                if let Some(RuntimeValue::Object(hdrs)) = map.get("headers") {
                    Some(hdrs.get(&key).cloned().unwrap_or(RuntimeValue::Null))
                } else {
                    Some(RuntimeValue::Null)
                }
            }
            _ => None,
        },
        "HttpResponseBuilder" => dispatch_http_res_builder_method(target_handle, map, method, args),
        "CookieJar" => dispatch_cookie_jar_method(id, method, args),
        "ResponseCache" => dispatch_cache_method(id, method, args),
        "RateLimiter" => dispatch_rate_limiter_method(id, method, args),
        "CircuitBreaker" => dispatch_circuit_breaker_method(id, method, args),
        "LoadBalancer" => dispatch_load_balancer_method(id, method),
        "WebSocketConnection" => dispatch_ws_conn_method(id, map, method, args),
        "WebSocketServer" => dispatch_ws_server_method(id, method, args),
        "WsRoomRegistry" => dispatch_ws_room_method(id, method, args),
        "AtpServer" => dispatch_atp_server_method(id, method, args)
            .or_else(|| crate::net::c_abi::dispatch_raw_atp_server_method(id, method)),
        "AtpConnection" => dispatch_atp_conn_method(id, method, args)
            .or_else(|| crate::net::c_abi::dispatch_raw_atp_conn_method(id, method, args)),
        _ => None,
    }
}

pub(crate) fn delivery_to_runtime(d: &Delivery) -> RuntimeValue {
    let mut m = FieldMap::new();
    match d {
        Delivery::Connected { connection_id } => {
            m.insert("type", RuntimeValue::String("connected".into()));
            m.insert("connectionId", RuntimeValue::Int(connection_id.0 as i64));
        }
        Delivery::Closed {
            connection_id,
            reason,
        } => {
            m.insert("type", RuntimeValue::String("closed".into()));
            m.insert("connectionId", RuntimeValue::Int(connection_id.0 as i64));
            m.insert("reason", RuntimeValue::String(reason.clone()));
        }
        Delivery::Message {
            connection_id,
            stream_id,
            message_id,
            data,
        } => {
            m.insert("type", RuntimeValue::String("message".into()));
            m.insert("connectionId", RuntimeValue::Int(connection_id.0 as i64));
            m.insert("streamId", RuntimeValue::Int(*stream_id as i64));
            m.insert("messageId", RuntimeValue::Int(*message_id as i64));
            m.insert(
                "text",
                RuntimeValue::String(String::from_utf8_lossy(data).into_owned()),
            );
        }
        Delivery::Datagram {
            connection_id,
            data,
        } => {
            m.insert("type", RuntimeValue::String("datagram".into()));
            m.insert("connectionId", RuntimeValue::Int(connection_id.0 as i64));
            m.insert(
                "text",
                RuntimeValue::String(String::from_utf8_lossy(data).into_owned()),
            );
        }
        Delivery::StreamOpen {
            connection_id,
            stream_id,
        } => {
            m.insert("type", RuntimeValue::String("streamOpen".into()));
            m.insert("connectionId", RuntimeValue::Int(connection_id.0 as i64));
            m.insert("streamId", RuntimeValue::Int(*stream_id as i64));
        }
        Delivery::StreamClose {
            connection_id,
            stream_id,
        } => {
            m.insert("type", RuntimeValue::String("streamClose".into()));
            m.insert("connectionId", RuntimeValue::Int(connection_id.0 as i64));
            m.insert("streamId", RuntimeValue::Int(*stream_id as i64));
        }
        Delivery::Error {
            connection_id,
            error,
        } => {
            m.insert("type", RuntimeValue::String("error".into()));
            m.insert(
                "connectionId",
                RuntimeValue::Int(connection_id.map(|c| c.0 as i64).unwrap_or(0)),
            );
            m.insert("error", RuntimeValue::String(error.to_string()));
        }
    }
    RuntimeValue::Object(m.into())
}

fn dispatch_atp_server_method(
    id: i64,
    method: &str,
    _args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    atp_engine_obj_store().with_ref(id, |_| ())?;
    match method {
        "accept" => {
            let Some(engine) = atp_engine_obj_store().with_ref(id, Arc::clone) else {
                return Some(RuntimeValue::Null);
            };
            engine.poll_once();
            for d in engine.poll_deliveries() {
                if let Delivery::Connected { connection_id } = d {
                    let cid = atp_conn_obj_store().insert(AtpConnObj {
                        engine: Arc::clone(&engine),
                        conn_id: connection_id,
                    });
                    let mut m = make_tagged("AtpConnection", cid);
                    m.insert("type", RuntimeValue::String("AtpConnection".into()));
                    m.insert("connectionId", RuntimeValue::Int(connection_id.0 as i64));
                    return Some(RuntimeValue::Object(m.into()));
                }
            }
            Some(RuntimeValue::Null)
        }
        "close" => {
            if let Some(e) = atp_engine_obj_store().remove(id) {
                e.stop();
            }
            Some(RuntimeValue::Bool(true))
        }
        "port" | "localPort" => Some(RuntimeValue::Int(
            atp_engine_obj_store()
                .with_ref(id, |e| {
                    e.local_addr().map(|a| a.port() as i64).unwrap_or(-1)
                })
                .unwrap_or(-1),
        )),
        _ => None,
    }
}

fn dispatch_atp_conn_method(id: i64, method: &str, args: &[RuntimeValue]) -> Option<RuntimeValue> {
    atp_conn_obj_store().with_ref(id, |_| ())?;
    match method {
        "send" => {
            let Some(conn) = atp_conn_obj_store().with_ref(id, |c| AtpConnObj {
                engine: Arc::clone(&c.engine),
                conn_id: c.conn_id,
            }) else {
                return Some(RuntimeValue::Bool(false));
            };
            let data = arg_str(args, 0).into_bytes();
            let stream_id = if conn.engine.is_server { 2 } else { 1 };
            conn.engine.submit_request(SendRequest::Message {
                connection_id: conn.conn_id,
                stream_id,
                data,
                reliable: true,
                ordered: true,
            });
            Some(RuntimeValue::Bool(true))
        }
        "receive" | "recv" => {
            let Some(conn) = atp_conn_obj_store().with_ref(id, |c| AtpConnObj {
                engine: Arc::clone(&c.engine),
                conn_id: c.conn_id,
            }) else {
                return Some(RuntimeValue::Null);
            };
            conn.engine.poll_once();
            for d in conn.engine.poll_deliveries() {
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
                    return Some(delivery_to_runtime(&d));
                }
            }
            Some(RuntimeValue::Null)
        }
        "close" => {
            if let Some(conn) = atp_conn_obj_store().remove(id) {
                conn.engine.submit_request(SendRequest::Close {
                    connection_id: conn.conn_id,
                });
            }
            Some(RuntimeValue::Bool(true))
        }
        "ping" => {
            if let Some(conn) = atp_conn_obj_store().with_ref(id, |c| AtpConnObj {
                engine: Arc::clone(&c.engine),
                conn_id: c.conn_id,
            }) {
                conn.engine.submit_request(SendRequest::Ping {
                    connection_id: conn.conn_id,
                });
            }
            Some(RuntimeValue::Bool(true))
        }
        _ => None,
    }
}

fn dispatch_static_class_method(sub: &str, args: &[RuntimeValue]) -> RuntimeValue {
    match sub {
        "Net.IPAddress.parse" => invoke_named_callable("Net.IPAddress", args),
        "Net.CidrBlock.parse" => invoke_named_callable("Net.CidrBlock", args),
        "Net.SocketAddress.parse" => invoke_named_callable("Net.SocketAddress", args),
        "Net.NetworkPolicy.strict" => {
            let id = policy_store().insert(NetworkPolicy::ssrf_strict());
            let mut m = make_tagged("NetworkPolicy", id);
            m.insert("allowLoopback".to_string(), RuntimeValue::Bool(false));
            m.insert("allowPrivate".to_string(), RuntimeValue::Bool(false));
            RuntimeValue::Object(m.into())
        }
        "Net.NetworkPolicy.permissive" => invoke_named_callable("Net.NetworkPolicy", args),
        "Net.TcpListener.bind" => invoke_named_callable("Net.TcpListener", args),
        "Net.TcpStream.connect" => invoke_named_callable("Net.TcpStream", args),
        "Net.UdpSocket.bind" => invoke_named_callable("Net.UdpSocket", args),
        "TLS.SecurityPolicy.strict" | "TLS.SecurityPolicy.modern" => {
            dispatch_security_policy_method("strict", args)
        }
        "TLS.SecurityPolicy.insecure" => dispatch_security_policy_method("insecure", args),
        "TLS.TrustStore.systemAndWebpki" | "TLS.TrustStore.webpki" | "TLS.TrustStore.system" => {
            dispatch_trust_store_method("systemAndWebpki", args)
        }
        "URL.URLBuilder.new" => invoke_named_callable("URL.URLBuilder", args),
        "URL.URLPattern.parse" => invoke_named_callable("URL.URLPattern", args),
        "URL.URLTemplate.parse" => invoke_named_callable("URL.URLTemplate", args),
        "URL.URLSecurityPolicy.strict" => {
            let pol = URLSecurityPolicy::new()
                .deny_private_networks()
                .deny_host("localhost")
                .deny_host("127.0.0.1");
            let id = url_sec_store().insert(pol);
            RuntimeValue::Object(make_tagged("URLSecurityPolicy", id).into())
        }
        "URL.DataURL.parse" => invoke_named_callable("URL.DataURL", args),
        "URL.URLView.parse" => invoke_named_callable("URL.URLView", args),
        "URL.URLSearchParams.parse" | "URL.URLSearchParams.new" => {
            invoke_named_callable("URL.URLSearchParams", args)
        }
        "HTTP.ClientBuilder.new" | "HTTP.AsyncClientBuilder.new" => {
            invoke_named_callable("HTTP.ClientBuilder", args)
        }
        "HTTP.Router.new" => invoke_named_callable("HTTP.Router", args),
        "WebSocket.Server.bind" | "WebSocket.WebSocketServer.bind" => {
            invoke_named_callable("WebSocket.server", args)
        }
        _ => RuntimeValue::Null,
    }
}

fn dispatch_url_obj_method(id: i64, method: &str, args: &[RuntimeValue]) -> Option<RuntimeValue> {
    match method {
        "toString" | "href" => Some(RuntimeValue::String(
            url_store()
                .with_ref(id, |u| u.to_string())
                .unwrap_or_default(),
        )),
        "redacted" => Some(RuntimeValue::String(
            url_store()
                .with_ref(id, |u| u.redacted())
                .unwrap_or_default(),
        )),
        "origin" => Some(RuntimeValue::String(
            url_store().with_ref(id, |u| u.origin()).unwrap_or_default(),
        )),
        "scheme" => Some(RuntimeValue::String(
            url_store()
                .with_ref(id, |u| u.scheme().to_string())
                .unwrap_or_default(),
        )),
        "username" => Some(
            url_store()
                .with_ref(id, |u| {
                    u.username()
                        .map(|s| RuntimeValue::String(s.to_string()))
                        .unwrap_or(RuntimeValue::Null)
                })
                .unwrap_or(RuntimeValue::Null),
        ),
        "password" => Some(
            url_store()
                .with_ref(id, |u| {
                    u.password()
                        .map(|s| RuntimeValue::String(s.to_string()))
                        .unwrap_or(RuntimeValue::Null)
                })
                .unwrap_or(RuntimeValue::Null),
        ),
        "host" | "hostname" => Some(RuntimeValue::String(
            url_store()
                .with_ref(id, |u| u.host().unwrap_or("").to_string())
                .unwrap_or_default(),
        )),
        "port" => Some(RuntimeValue::Int(
            url_store()
                .with_ref(id, |u| u.effective_port().map(|p| p as i64).unwrap_or(0))
                .unwrap_or(0),
        )),
        "path" => Some(RuntimeValue::String(
            url_store()
                .with_ref(id, |u| u.path().to_string())
                .unwrap_or_default(),
        )),
        "query" => Some(RuntimeValue::String(
            url_store().with_ref(id, |u| u.query()).unwrap_or_default(),
        )),
        "fragment" => Some(RuntimeValue::String(
            url_store()
                .with_ref(id, |u| u.fragment().unwrap_or("").to_string())
                .unwrap_or_default(),
        )),
        "resolve" | "join" => {
            let rel = arg_str(args, 0);
            match url_store().with_ref(id, |u| URL::parse_relative(&rel, u)) {
                Some(Ok(resolved)) => Some(url_to_runtime_obj(resolved)),
                _ => Some(RuntimeValue::Null),
            }
        }
        "queryGet" => {
            let key = arg_str(args, 0);
            let val = url_store()
                .with_ref(id, |u| u.query_params().get(&key).map(|s| s.to_string()))
                .flatten();
            Some(val.map(RuntimeValue::String).unwrap_or(RuntimeValue::Null))
        }
        "hasQuery" => {
            let key = arg_str(args, 0);
            let has = url_store()
                .with_ref(id, |u| u.query_params().get(&key).is_some())
                .unwrap_or(false);
            Some(RuntimeValue::Bool(has))
        }
        "withQuery" | "setQueryParam" => {
            let key = arg_str(args, 0);
            let val = arg_str(args, 1);
            Some(
                clone_url(id)
                    .map(|u| url_to_runtime_obj(u.with_query_param(&key, &val)))
                    .unwrap_or(RuntimeValue::Null),
            )
        }
        "isHttps" => Some(RuntimeValue::Bool(
            url_store()
                .with_ref(id, |u| u.scheme() == "https")
                .unwrap_or(false),
        )),
        "isHttp" => Some(RuntimeValue::Bool(
            url_store()
                .with_ref(id, |u| u.scheme() == "http" || u.scheme() == "https")
                .unwrap_or(false),
        )),
        "isSecure" => Some(RuntimeValue::Bool(
            url_store().with_ref(id, |u| u.is_secure()).unwrap_or(false),
        )),
        "isWebSocket" => Some(RuntimeValue::Bool(
            url_store()
                .with_ref(id, |u| u.is_web_socket())
                .unwrap_or(false),
        )),
        "authority" => Some(RuntimeValue::String(
            url_store()
                .with_ref(id, |u| u.authority())
                .unwrap_or_default(),
        )),
        "withQueryParam" => {
            let key = arg_str(args, 0);
            let val = arg_str(args, 1);
            Some(
                clone_url(id)
                    .map(|u| url_to_runtime_obj(u.with_query_param(&key, &val)))
                    .unwrap_or(RuntimeValue::Null),
            )
        }
        "removeQueryParam" => {
            let key = arg_str(args, 0);
            Some(
                clone_url(id)
                    .map(|u| url_to_runtime_obj(u.remove_query_param(&key)))
                    .unwrap_or(RuntimeValue::Null),
            )
        }
        "appendPathSegment" => {
            let seg = arg_str(args, 0);
            Some(
                clone_url(id)
                    .map(|u| url_to_runtime_obj(u.append_path_segment(&seg)))
                    .unwrap_or(RuntimeValue::Null),
            )
        }
        "stripTrackingParameters" => Some(
            clone_url(id)
                .map(|u| url_to_runtime_obj(u.strip_tracking_parameters()))
                .unwrap_or(RuntimeValue::Null),
        ),
        "stripCredentials" => Some(
            clone_url(id)
                .map(|u| url_to_runtime_obj(u.strip_credentials()))
                .unwrap_or(RuntimeValue::Null),
        ),
        "stripFragment" => Some(
            clone_url(id)
                .map(|u| url_to_runtime_obj(u.strip_fragment()))
                .unwrap_or(RuntimeValue::Null),
        ),
        "canonicalize" => match url_store().with_ref(id, |u| u.canonicalize()) {
            Some(Ok(canon)) => Some(url_to_runtime_obj(canon)),
            _ => Some(RuntimeValue::Null),
        },
        _ => None,
    }
}

fn dispatch_url_builder_method(
    id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    match method {
        "scheme" => {
            url_builder_store().with_mut(id, |b| *b = b.clone().scheme(&arg_str(args, 0)));
            Some(RuntimeValue::Object(make_tagged("URLBuilder", id).into()))
        }
        "username" => {
            url_builder_store().with_mut(id, |b| *b = b.clone().username(&arg_str(args, 0)));
            Some(RuntimeValue::Object(make_tagged("URLBuilder", id).into()))
        }
        "password" => {
            url_builder_store().with_mut(id, |b| *b = b.clone().password(&arg_str(args, 0)));
            Some(RuntimeValue::Object(make_tagged("URLBuilder", id).into()))
        }
        "host" => {
            url_builder_store().with_mut(id, |b| *b = b.clone().host(&arg_str(args, 0)));
            Some(RuntimeValue::Object(make_tagged("URLBuilder", id).into()))
        }
        "port" => {
            url_builder_store().with_mut(id, |b| *b = b.clone().port(arg_i64(args, 0) as u16));
            Some(RuntimeValue::Object(make_tagged("URLBuilder", id).into()))
        }
        "path" => {
            url_builder_store().with_mut(id, |b| *b = b.clone().path(&arg_str(args, 0)));
            Some(RuntimeValue::Object(make_tagged("URLBuilder", id).into()))
        }
        "appendPath" | "appendPathSegment" => {
            url_builder_store().with_mut(id, |b| {
                *b = b.clone().append_path_segment(&arg_str(args, 0))
            });
            Some(RuntimeValue::Object(make_tagged("URLBuilder", id).into()))
        }
        "queryParam" | "query" => {
            url_builder_store().with_mut(id, |b| {
                *b = b.clone().query_param(&arg_str(args, 0), &arg_str(args, 1))
            });
            Some(RuntimeValue::Object(make_tagged("URLBuilder", id).into()))
        }
        "fragment" => {
            url_builder_store().with_mut(id, |b| *b = b.clone().fragment(&arg_str(args, 0)));
            Some(RuntimeValue::Object(make_tagged("URLBuilder", id).into()))
        }
        "build" => match url_builder_store().with_ref(id, |b| b.clone().build()) {
            Some(Ok(u)) => Some(url_to_runtime_obj(u)),
            Some(Err(e)) => Some(make_error_obj(NetworkErrorKind::InvalidAddress, e)),
            None => Some(RuntimeValue::Null),
        },
        "toString" => match url_builder_store().with_ref(id, |b| b.clone().build()) {
            Some(Ok(u)) => Some(RuntimeValue::String(u.to_string())),
            _ => Some(RuntimeValue::String(String::new())),
        },
        _ => None,
    }
}

fn dispatch_url_pattern_method(
    id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    let parsed_target = match args.first() {
        Some(RuntimeValue::Object(m)) if matches!(m.get("__net_kind"), Some(RuntimeValue::String(k)) if k == "URL") =>
        {
            let url_id = m.get("__net_id").and_then(|v| v.as_i64()).unwrap_or(0);
            clone_url(url_id)
        }
        Some(other) => URL::parse(&val_str(other)).ok(),
        None => None,
    };
    match method {
        "test" => {
            let matched = parsed_target
                .as_ref()
                .and_then(|u| url_pattern_store().with_ref(id, |p| p.match_url(u).is_some()))
                .unwrap_or(false);
            Some(RuntimeValue::Bool(matched))
        }
        "exec" | "match" => {
            let res = parsed_target
                .as_ref()
                .and_then(|u| url_pattern_store().with_ref(id, |p| p.match_url(u)))
                .flatten();
            match res {
                Some(m) => {
                    let mut out = FieldMap::new();
                    out.insert("matched".to_string(), RuntimeValue::Bool(true));
                    let mut groups = FieldMap::new();
                    for (k, v) in m.params() {
                        groups.insert(k.clone(), RuntimeValue::String(v.clone()));
                    }
                    out.insert(
                        "groups".to_string(),
                        RuntimeValue::Object(groups.clone().into()),
                    );
                    out.insert("params".to_string(), RuntimeValue::Object(groups.into()));
                    Some(RuntimeValue::Object(out.into()))
                }
                None => Some(RuntimeValue::Null),
            }
        }
        _ => None,
    }
}

fn dispatch_url_template_method(
    id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    if method != "expand" {
        return None;
    }
    let mut vars = HashMap::new();
    if let Some(RuntimeValue::Object(m)) = args.first() {
        for (k, v) in m {
            if !k.starts_with("__") {
                vars.insert(k.to_string(), val_str(v));
            }
        }
    }
    let expanded = url_template_store()
        .with_ref(id, |t| t.expand(&vars).ok())
        .flatten();
    Some(match expanded {
        Some(url) => url_to_runtime_obj(url),
        None => RuntimeValue::Null,
    })
}

fn dispatch_url_sec_method(id: i64, method: &str, args: &[RuntimeValue]) -> Option<RuntimeValue> {
    match method {
        "strict" => {
            url_sec_store().with_mut(id, |p| {
                *p = URLSecurityPolicy::new()
                    .deny_private_networks()
                    .deny_host("localhost")
                    .deny_host("127.0.0.1");
            });
            Some(RuntimeValue::Object(
                make_tagged("URLSecurityPolicy", id).into(),
            ))
        }
        "permissive" => {
            url_sec_store().with_mut(id, |p| {
                *p = URLSecurityPolicy::new();
            });
            Some(RuntimeValue::Object(
                make_tagged("URLSecurityPolicy", id).into(),
            ))
        }
        "allowPrivateIps" => {
            let allow = arg_bool(args, 0);
            url_sec_store().with_mut(id, |p| {
                if !allow {
                    *p = p.clone().deny_private_networks();
                } else {
                    *p = URLSecurityPolicy::new();
                }
            });
            Some(RuntimeValue::Object(
                make_tagged("URLSecurityPolicy", id).into(),
            ))
        }
        "allowScheme" => {
            let scheme = arg_str(args, 0);
            url_sec_store().with_mut(id, |p| {
                *p = p.clone().allow_scheme(&scheme);
            });
            Some(RuntimeValue::Object(
                make_tagged("URLSecurityPolicy", id).into(),
            ))
        }
        "denyPrivateNetworks" => {
            url_sec_store().with_mut(id, |p| {
                *p = p.clone().deny_private_networks();
            });
            Some(RuntimeValue::Object(
                make_tagged("URLSecurityPolicy", id).into(),
            ))
        }
        "denyCredentials" => {
            url_sec_store().with_mut(id, |p| {
                *p = p.clone().deny_credentials();
            });
            Some(RuntimeValue::Object(
                make_tagged("URLSecurityPolicy", id).into(),
            ))
        }
        "validate" | "check" | "isAllowed" => {
            let parsed = match args.first() {
                Some(RuntimeValue::Object(m)) if matches!(m.get("__net_kind"), Some(RuntimeValue::String(k)) if k == "URL") =>
                {
                    let url_id = m.get("__net_id").and_then(|v| v.as_i64()).unwrap_or(0);
                    url_store().with_ref(url_id, |u| u.clone())
                }
                Some(other) => URL::parse(&val_str(other)).ok(),
                None => None,
            };
            let res = parsed.and_then(|u| url_sec_store().with_ref(id, |p| p.validate(&u)));
            let allowed = matches!(res, Some(Ok(())));
            if method == "isAllowed" {
                Some(RuntimeValue::Bool(allowed))
            } else {
                let mut m = FieldMap::new();
                m.insert("allowed".to_string(), RuntimeValue::Bool(allowed));
                m.insert("ok".to_string(), RuntimeValue::Bool(allowed));
                m.insert(
                    "reason".to_string(),
                    RuntimeValue::String(match res {
                        Some(Err(e)) => e,
                        None => "invalid URL".to_string(),
                        Some(Ok(())) => String::new(),
                    }),
                );
                Some(RuntimeValue::Object(m.into()))
            }
        }
        _ => None,
    }
}

fn dispatch_url_params_method(
    id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    match method {
        "get" => Some(
            url_params_store()
                .with_ref(id, |q| {
                    q.get(&arg_str(args, 0))
                        .map(|s| RuntimeValue::String(s.to_string()))
                })
                .flatten()
                .unwrap_or(RuntimeValue::Null),
        ),
        "has" => Some(RuntimeValue::Bool(
            url_params_store()
                .with_ref(id, |q| q.get(&arg_str(args, 0)).is_some())
                .unwrap_or(false),
        )),
        "set" => {
            url_params_store().with_mut(id, |q| q.set(&arg_str(args, 0), &arg_str(args, 1)));
            Some(RuntimeValue::Object(
                make_tagged("URLSearchParams", id).into(),
            ))
        }
        "append" => {
            url_params_store().with_mut(id, |q| q.append(&arg_str(args, 0), &arg_str(args, 1)));
            Some(RuntimeValue::Object(
                make_tagged("URLSearchParams", id).into(),
            ))
        }
        "delete" | "remove" => {
            url_params_store().with_mut(id, |q| q.remove(&arg_str(args, 0)));
            Some(RuntimeValue::Object(
                make_tagged("URLSearchParams", id).into(),
            ))
        }
        "toString" => Some(RuntimeValue::String(
            url_params_store()
                .with_ref(id, |q| q.to_string())
                .unwrap_or_default(),
        )),
        "len" | "size" => Some(RuntimeValue::Int(
            url_params_store()
                .with_ref(id, |q| q.entries().len() as i64)
                .unwrap_or(0),
        )),
        _ => None,
    }
}

fn dispatch_network_policy_method(
    id: i64,
    map: &mut FieldMap,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    match method {
        "strict" => {
            policy_store().with_mut(id, |p| *p = NetworkPolicy::ssrf_strict());
            map.insert("allowLoopback".to_string(), RuntimeValue::Bool(false));
            map.insert("allowPrivate".to_string(), RuntimeValue::Bool(false));
            Some(RuntimeValue::Object(map.clone().into()))
        }
        "check" | "validate" => {
            let host = arg_str(args, 0);
            let ok = policy_store()
                .with_ref(id, |p| p.validate_host(&host).is_ok())
                .unwrap_or(false);
            Some(RuntimeValue::Bool(ok))
        }
        "allowTcp" => {
            policy_store().with_mut(id, |p| p.allow_tcp = true);
            Some(RuntimeValue::Object(map.clone().into()))
        }
        "allowPort" => {
            let port = arg_i64(args, 0) as u16;
            policy_store().with_mut(id, |p| {
                if !p.allowed_ports.contains(&port) {
                    p.allowed_ports.push(port);
                }
            });
            Some(RuntimeValue::Object(map.clone().into()))
        }
        "denyPrivateNetworks" => {
            policy_store().with_mut(id, |p| p.deny_private_networks = true);
            map.insert("denyPrivateNetworks".to_string(), RuntimeValue::Bool(true));
            map.insert("allowPrivate".to_string(), RuntimeValue::Bool(false));
            Some(RuntimeValue::Object(map.clone().into()))
        }
        "denyLoopback" => {
            policy_store().with_mut(id, |p| p.deny_loopback = true);
            map.insert("denyLoopback".to_string(), RuntimeValue::Bool(true));
            map.insert("allowLoopback".to_string(), RuntimeValue::Bool(false));
            Some(RuntimeValue::Object(map.clone().into()))
        }
        _ => None,
    }
}

fn dispatch_tcp_listener_method(
    id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    match method {
        "port" => Some(RuntimeValue::Int(
            tcp_srv_store()
                .with_ref(id, |s| {
                    s.local_addr().map(|a| a.port() as i64).unwrap_or(-1)
                })
                .unwrap_or(-1),
        )),
        "localAddr" | "localAddress" => Some(RuntimeValue::String(
            tcp_srv_store()
                .with_ref(id, |s| {
                    s.local_addr().map(|a| a.to_string()).unwrap_or_default()
                })
                .unwrap_or_default(),
        )),
        "accept" | "acceptTimeout" => {
            let ms = arg_i64(args, 0);
            let timeout = if ms > 0 {
                Some(Duration::from_millis(ms as u64))
            } else {
                None
            };
            let Some(srv) = tcp_srv_store().with_ref(id, Arc::clone) else {
                return Some(make_error_obj(
                    NetworkErrorKind::ReadError,
                    "invalid TcpListener",
                ));
            };
            let res = global_runtime().block_on(async move { srv.accept(timeout, None).await });
            match res {
                Ok((conn, peer)) => {
                    let local = conn.local_addr().map(|a| a.to_string()).unwrap_or_default();
                    let remote = conn
                        .peer_addr()
                        .map(|a| a.to_string())
                        .unwrap_or_else(|_| peer.to_string());
                    let cid = tcp_conn_store().insert(Arc::new(AsyncMutex::new(conn)));
                    let mut stream = make_tagged("TcpStream", cid);
                    stream.insert(
                        "localAddress".to_string(),
                        RuntimeValue::String(local.clone()),
                    );
                    stream.insert(
                        "remoteAddress".to_string(),
                        RuntimeValue::String(remote.clone()),
                    );
                    let stream_val = RuntimeValue::Object(stream.into());
                    let mut accepted = FieldMap::new();
                    accepted.insert("stream".to_string(), stream_val);
                    accepted.insert("remoteAddress".to_string(), RuntimeValue::String(remote));
                    accepted.insert("localAddress".to_string(), RuntimeValue::String(local));
                    Some(RuntimeValue::Object(accepted.into()))
                }
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "close" | "shutdown" => {
            if let Some(s) = tcp_srv_store().remove(id) {
                s.initiate_shutdown();
            }
            Some(RuntimeValue::Null)
        }
        _ => None,
    }
}

fn dispatch_tcp_stream_method(
    id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    let Some(conn) = tcp_conn_store().with_ref(id, Arc::clone) else {
        return Some(make_error_obj(
            NetworkErrorKind::ReadError,
            "invalid TcpStream",
        ));
    };
    match method {
        "write" | "writeText" | "writeAll" => {
            let data = arg_str(args, 0).into_bytes();
            let n_written = data.len() as i64;
            let res = global_runtime().block_on(async move {
                let mut g = conn.lock().await;
                g.write_all_with_cancel(&data, None)
                    .await
                    .map(|()| n_written)
            });
            match res {
                Ok(n) => Some(RuntimeValue::Int(n)),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "read" | "readText" => {
            let cap = arg_i64(args, 0).clamp(1, 1_048_576) as usize;
            let res = global_runtime().block_on(async move {
                let mut g = conn.lock().await;
                let mut buf = vec![0u8; cap];
                let n = g.read_with_cancel(&mut buf, None).await?;
                Ok::<String, NetworkError>(String::from_utf8_lossy(&buf[..n]).into_owned())
            });
            match res {
                Ok(s) => Some(RuntimeValue::String(s)),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "setNodelay" | "setNoDelay" => {
            let enable = arg_bool(args, 0);
            let res = global_runtime().block_on(async move {
                let mut g = conn.lock().await;
                g.set_nodelay(enable)
            });
            Some(RuntimeValue::Bool(res.is_ok()))
        }
        "peerAddr" | "remoteAddr" | "remoteAddress" => {
            let s = global_runtime().block_on(async move {
                let g = conn.lock().await;
                g.peer_addr().map(|a| a.to_string()).unwrap_or_default()
            });
            Some(RuntimeValue::String(s))
        }
        "flush" => Some(RuntimeValue::Bool(true)),
        "setReadTimeout" => {
            let secs = match args.first() {
                Some(RuntimeValue::Float(n)) => *n,
                Some(other) => other.as_i64().unwrap_or(0) as f64,
                None => 0.0,
            };
            let dur = if secs > 0.0 {
                Some(Duration::from_secs_f64(secs))
            } else {
                None
            };
            global_runtime().block_on(async move {
                let mut g = conn.lock().await;
                g.set_read_timeout(dur);
            });
            Some(RuntimeValue::Bool(true))
        }
        "setWriteTimeout" => {
            let secs = match args.first() {
                Some(RuntimeValue::Float(n)) => *n,
                Some(other) => other.as_i64().unwrap_or(0) as f64,
                None => 0.0,
            };
            let dur = if secs > 0.0 {
                Some(Duration::from_secs_f64(secs))
            } else {
                None
            };
            global_runtime().block_on(async move {
                let mut g = conn.lock().await;
                g.set_write_timeout(dur);
            });
            Some(RuntimeValue::Bool(true))
        }
        "localAddr" | "localAddress" => {
            let s = global_runtime().block_on(async move {
                let g = conn.lock().await;
                g.local_addr().map(|a| a.to_string()).unwrap_or_default()
            });
            Some(RuntimeValue::String(s))
        }
        "close" | "shutdown" => {
            let _ = global_runtime().block_on(async move {
                let mut g = conn.lock().await;
                g.shutdown(std::net::Shutdown::Both)
            });
            tcp_conn_store().remove(id);
            Some(RuntimeValue::Null)
        }
        _ => None,
    }
}

fn dispatch_udp_method(id: i64, method: &str, args: &[RuntimeValue]) -> Option<RuntimeValue> {
    let Some(ep) = udp_ep_store().with_ref(id, Arc::clone) else {
        return Some(make_error_obj(
            NetworkErrorKind::ReadError,
            "invalid UdpSocket",
        ));
    };
    match method {
        "port" => Some(RuntimeValue::Int(
            ep.local_addr().map(|a| a.port() as i64).unwrap_or(-1),
        )),
        "localAddr" | "localAddress" => Some(RuntimeValue::String(
            ep.local_addr().map(|a| a.to_string()).unwrap_or_default(),
        )),
        "sendTo" => {
            let data = arg_str(args, 0).into_bytes();
            let addr_s = if args.len() >= 3 {
                format!("{}:{}", arg_str(args, 1), arg_i64(args, 2))
            } else {
                arg_str(args, 1)
            };
            let Ok(sa) = addr_s.parse::<SocketAddr>() else {
                return Some(make_error_obj(
                    NetworkErrorKind::InvalidAddress,
                    format!("invalid addr: {addr_s}"),
                ));
            };
            let res =
                global_runtime().block_on(async move { ep.send_to(&data, sa, None, None).await });
            match res {
                Ok(n) => Some(RuntimeValue::Int(n as i64)),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "recvFrom" | "receiveFrom" => {
            let cap = arg_i64(args, 0).clamp(1, 65_535) as usize;
            let res = global_runtime().block_on(async move {
                let mut buf = vec![0u8; cap];
                let (n, peer) = ep.recv_from(&mut buf, None, None).await?;
                Ok::<(String, String), NetworkError>((
                    String::from_utf8_lossy(&buf[..n]).into_owned(),
                    peer.to_string(),
                ))
            });
            match res {
                Ok((data, peer)) => {
                    let (host, port) = peer
                        .rsplit_once(':')
                        .map(|(h, p)| (h.to_string(), p.parse::<i64>().unwrap_or(0)))
                        .unwrap_or((peer.clone(), 0));
                    let mut m = FieldMap::new();
                    m.insert("data".to_string(), RuntimeValue::String(data));
                    m.insert("peer".to_string(), RuntimeValue::String(peer.clone()));
                    m.insert("remoteAddress".to_string(), RuntimeValue::String(host));
                    m.insert("remotePort".to_string(), RuntimeValue::Int(port));
                    Some(RuntimeValue::Object(m.into()))
                }
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "setBroadcast" => Some(RuntimeValue::Bool(
            ep.set_broadcast(arg_bool(args, 0)).is_ok(),
        )),
        "joinMulticast" | "leaveMulticast" => {
            let group = arg_str(args, 0);
            let iface = arg_str(args, 1);
            let Ok(multi) = group.parse::<std::net::Ipv4Addr>() else {
                return Some(make_error_obj(
                    NetworkErrorKind::InvalidAddress,
                    format!("invalid multicast address: {group}"),
                ));
            };
            let iface_ip = if iface.is_empty() || iface == "0.0.0.0" {
                std::net::Ipv4Addr::UNSPECIFIED
            } else {
                match iface.parse::<std::net::Ipv4Addr>() {
                    Ok(ip) => ip,
                    Err(_) => {
                        return Some(make_error_obj(
                            NetworkErrorKind::InvalidAddress,
                            format!("invalid interface: {iface}"),
                        ));
                    }
                }
            };
            let res = if method == "joinMulticast" {
                ep.join_multicast_v4(multi, iface_ip)
            } else {
                ep.leave_multicast_v4(multi, iface_ip)
            };
            Some(RuntimeValue::Bool(res.is_ok()))
        }
        "close" => {
            udp_ep_store().remove(id);
            Some(RuntimeValue::Null)
        }
        _ => None,
    }
}

fn dispatch_security_policy_method(method: &str, args: &[RuntimeValue]) -> RuntimeValue {
    let mut m = make_tagged("SecurityPolicy", 0);
    match method {
        "insecure" | "dev" => {
            m.insert("verifyCertificates".to_string(), RuntimeValue::Bool(false));
            m.insert("verifyHostname".to_string(), RuntimeValue::Bool(false));
            m.insert(
                "minVersion".to_string(),
                RuntimeValue::String("TLS1.2".to_string()),
            );
        }
        "tls13Only" => {
            m.insert("verifyCertificates".to_string(), RuntimeValue::Bool(true));
            m.insert("verifyHostname".to_string(), RuntimeValue::Bool(true));
            m.insert(
                "minVersion".to_string(),
                RuntimeValue::String("TLS1.3".to_string()),
            );
        }
        "withPin" => {
            m.insert("verifyCertificates".to_string(), RuntimeValue::Bool(true));
            m.insert("verifyHostname".to_string(), RuntimeValue::Bool(true));
            m.insert(
                "minVersion".to_string(),
                RuntimeValue::String("TLS1.2".to_string()),
            );
            m.insert("pin".to_string(), RuntimeValue::String(arg_str(args, 0)));
        }
        _ => {
            m.insert("verifyCertificates".to_string(), RuntimeValue::Bool(true));
            m.insert("verifyHostname".to_string(), RuntimeValue::Bool(true));
            m.insert(
                "minVersion".to_string(),
                RuntimeValue::String("TLS1.2".to_string()),
            );
        }
    }
    RuntimeValue::Object(m.into())
}

fn dispatch_trust_store_method(method: &str, args: &[RuntimeValue]) -> RuntimeValue {
    let mut m = make_tagged("TrustStore", 0);
    match method {
        "fromPem" => {
            m.insert("caPem".to_string(), RuntimeValue::String(arg_str(args, 0)));
            m.insert(
                "source".to_string(),
                RuntimeValue::String("pem".to_string()),
            );
        }
        "fromFile" => {
            m.insert("caFile".to_string(), RuntimeValue::String(arg_str(args, 0)));
            m.insert(
                "source".to_string(),
                RuntimeValue::String("file".to_string()),
            );
        }
        _ => {
            m.insert(
                "source".to_string(),
                RuntimeValue::String("webpki".to_string()),
            );
        }
    }
    RuntimeValue::Object(m.into())
}

fn dispatch_tls_socket_method(
    id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    let Some(tls) = tls_conn_store().with_ref(id, Arc::clone) else {
        return Some(make_error_obj(
            NetworkErrorKind::TlsError,
            "invalid TlsSocket",
        ));
    };
    match method {
        "version" | "protocolVersion" => {
            let v = global_runtime().block_on(async move {
                let g = tls.lock().await;
                let _ = &*g;
                "TLSv1.3".to_string()
            });
            Some(RuntimeValue::String(v))
        }
        "alpn" | "alpnProtocol" => {
            let v = global_runtime().block_on(async move {
                let g = tls.lock().await;
                g.alpn_protocol().unwrap_or_default()
            });
            Some(RuntimeValue::String(v))
        }
        "cipherSuite" => {
            let v = global_runtime().block_on(async move {
                let g = tls.lock().await;
                g.cipher_suite_name().unwrap_or_default()
            });
            Some(RuntimeValue::String(v))
        }
        "write" | "writeText" | "writeBytes" => {
            let data = if method == "writeBytes" {
                arg_bytes(args, 0)
            } else {
                arg_str(args, 0).into_bytes()
            };
            let n_written = data.len() as i64;
            let res = global_runtime().block_on(async move {
                let mut g = tls.lock().await;
                write_all_stream(&mut *g, &data).await.map(|()| n_written)
            });
            match res {
                Ok(n) => Some(RuntimeValue::Int(n)),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "read" | "readText" => {
            let cap = arg_i64(args, 0).clamp(1, 1_048_576) as usize;
            let res = global_runtime().block_on(async move {
                let mut g = tls.lock().await;
                let mut buf = vec![0u8; cap];
                let n = read_some_stream(&mut *g, &mut buf).await?;
                Ok::<String, NetworkError>(String::from_utf8_lossy(&buf[..n]).into_owned())
            });
            match res {
                Ok(s) => Some(RuntimeValue::String(s)),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "readBytes" => {
            let cap = arg_i64(args, 0).clamp(1, 1_048_576) as usize;
            let res = global_runtime().block_on(async move {
                let mut g = tls.lock().await;
                let mut buf = vec![0u8; cap];
                let n = read_some_stream(&mut *g, &mut buf).await?;
                buf.truncate(n);
                Ok::<Vec<u8>, NetworkError>(buf)
            });
            match res {
                Ok(buf) => Some(RuntimeValue::Array(
                    buf.into_iter().map(RuntimeValue::U8).collect(),
                )),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "peerCertificates" | "peerCert" => {
            let info = global_runtime().block_on(async move {
                let g = tls.lock().await;
                g.peer_cert_info()
            });
            match info {
                Some(c) => {
                    let mut m = FieldMap::new();
                    m.insert("subject".to_string(), RuntimeValue::String(c.subject));
                    m.insert("issuer".to_string(), RuntimeValue::String(c.issuer));
                    m.insert("serialHex".to_string(), RuntimeValue::String(c.serial_hex));
                    m.insert("isCa".to_string(), RuntimeValue::Bool(c.is_ca));
                    let obj = RuntimeValue::Object(m.into());
                    if method == "peerCert" {
                        Some(obj)
                    } else {
                        Some(RuntimeValue::Array(vec![obj].into()))
                    }
                }
                None => {
                    if method == "peerCert" {
                        Some(RuntimeValue::Null)
                    } else {
                        Some(RuntimeValue::Array(vec![].into()))
                    }
                }
            }
        }
        "trace" => {
            let snap = crate::net::diagnostics::global_net_metrics().snapshot();
            Some(RuntimeValue::Array(
                vec![
                    RuntimeValue::String(format!("bytesTransmitted={}", snap.bytes_transmitted)),
                    RuntimeValue::String(format!("bytesReceived={}", snap.bytes_received)),
                    RuntimeValue::String(format!("tlsHandshakes={}", snap.tls_handshakes)),
                ]
                .into(),
            ))
        }
        "close" | "shutdown" => {
            let _ = global_runtime().block_on(async move {
                let mut g = tls.lock().await;
                g.shutdown_graceful().await
            });
            tls_conn_store().remove(id);
            Some(RuntimeValue::Null)
        }
        _ => None,
    }
}

fn dispatch_tls_listener_method(
    id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    match method {
        "port" => Some(RuntimeValue::Int(
            tls_srv_store()
                .with_ref(id, |l| {
                    l.local_addr().map(|a| a.port() as i64).unwrap_or(-1)
                })
                .unwrap_or(-1),
        )),
        "accept" => {
            let ms = arg_i64(args, 0);
            let timeout = if ms > 0 {
                Some(Duration::from_millis(ms as u64))
            } else {
                None
            };
            let Some(l) = tls_srv_store().with_ref(id, Arc::clone) else {
                return Some(make_error_obj(
                    NetworkErrorKind::TlsError,
                    "invalid TlsListener",
                ));
            };
            let res = global_runtime().block_on(async move { l.accept(timeout, None).await });
            match res {
                Ok((tls, _)) => {
                    let cid = tls_conn_store().insert(Arc::new(AsyncMutex::new(tls)));
                    Some(RuntimeValue::Object(make_tagged("TlsSocket", cid).into()))
                }
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "close" | "shutdown" => {
            if let Some(l) = tls_srv_store().remove(id) {
                l.initiate_shutdown();
            }
            Some(RuntimeValue::Null)
        }
        _ => None,
    }
}

fn dispatch_http_builder_method(
    target_handle: u64,
    map: &mut FieldMap,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    match method {
        "http1Only" | "http2Only" | "http3Only" | "http3Preferred" | "auto" => {
            map.insert(
                "versionPolicy".to_string(),
                RuntimeValue::String(method.to_string()),
            );
            aot_update_value(target_handle, RuntimeValue::Object(map.clone().into()));
            Some(RuntimeValue::Object(map.clone().into()))
        }
        "timeout" | "connectTimeout" => {
            map.insert("timeoutMs".to_string(), RuntimeValue::Int(arg_i64(args, 0)));
            aot_update_value(target_handle, RuntimeValue::Object(map.clone().into()));
            Some(RuntimeValue::Object(map.clone().into()))
        }
        "followRedirects" => {
            map.insert(
                "followRedirects".to_string(),
                RuntimeValue::Bool(arg_bool(args, 0)),
            );
            aot_update_value(target_handle, RuntimeValue::Object(map.clone().into()));
            Some(RuntimeValue::Object(map.clone().into()))
        }
        "withCaPem" => {
            map.insert("caPem".to_string(), RuntimeValue::String(arg_str(args, 0)));
            aot_update_value(target_handle, RuntimeValue::Object(map.clone().into()));
            Some(RuntimeValue::Object(map.clone().into()))
        }
        "withCaFile" => {
            map.insert("caFile".to_string(), RuntimeValue::String(arg_str(args, 0)));
            aot_update_value(target_handle, RuntimeValue::Object(map.clone().into()));
            Some(RuntimeValue::Object(map.clone().into()))
        }
        "build" => {
            let cfg = client_config_from_builder_map(map);
            let id = http_client_store().insert(Arc::new(HttpClient::new(cfg)));
            Some(RuntimeValue::Object(make_tagged("HttpClient", id).into()))
        }
        _ => Some(RuntimeValue::Object(map.clone().into())),
    }
}

fn dispatch_http_client_method(
    id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    let Some(client) = http_client_store().with_ref(id, Arc::clone) else {
        return Some(make_error_obj(
            NetworkErrorKind::ReadError,
            "invalid HttpClient",
        ));
    };
    match method {
        "get" | "delete" | "head" => {
            let url = arg_str(args, 0);
            match run_http_client_sync(
                &client,
                &method.to_ascii_uppercase(),
                &url,
                None,
                args.get(1),
            ) {
                Ok(resp) => Some(http_response_to_runtime_obj(&resp, &url)),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "post" | "put" | "patch" => {
            let url = arg_str(args, 0);
            let body = args.get(1).map(|v| match v {
                RuntimeValue::Object(_) => runtime_value_to_json_string(v).into_bytes(),
                other => val_str(other).into_bytes(),
            });
            match run_http_client_sync(
                &client,
                &method.to_ascii_uppercase(),
                &url,
                body,
                args.get(2),
            ) {
                Ok(resp) => Some(http_response_to_runtime_obj(&resp, &url)),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "close" => {
            client.shutdown();
            http_client_store().remove(id);
            Some(RuntimeValue::Null)
        }
        _ => None,
    }
}

fn dispatch_http_router_method(
    _target_handle: u64,
    id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    let http_method = match method {
        "get" | "post" | "put" | "delete" | "patch" | "head" | "options" => {
            Some(method.to_ascii_uppercase())
        }
        "any" => Some("*".to_string()),
        "route" => Some(arg_str(args, 0).to_ascii_uppercase()),
        _ => None,
    };
    if let Some(m_name) = http_method {
        let (pattern, cb) = if method == "route" {
            (
                arg_str(args, 1),
                args.get(2).and_then(RuntimeValue::as_fn_ptr),
            )
        } else {
            (
                arg_str(args, 0),
                args.get(1).and_then(RuntimeValue::as_fn_ptr),
            )
        };
        if let Some(fp) = cb {
            router_store().with_ref(id, |s| {
                if let Ok(mut g) = s.lock() {
                    g.routes.push((m_name, pattern, fp));
                }
            });
        }
        return Some(RuntimeValue::Object(make_tagged("HttpRouter", id).into()));
    }
    match method {
        "use" => {
            if let Some(fp) = args.first().and_then(RuntimeValue::as_fn_ptr) {
                router_store().with_ref(id, |s| {
                    if let Ok(mut g) = s.lock() {
                        g.middlewares.push(fp);
                    }
                });
            }
            Some(RuntimeValue::Object(make_tagged("HttpRouter", id).into()))
        }
        "dispatch" | "handle" => {
            let (m, p, b) = match args.first() {
                Some(RuntimeValue::Object(req)) => (
                    req.get("method")
                        .map(val_str)
                        .unwrap_or_else(|| "GET".to_string()),
                    req.get("path")
                        .or_else(|| req.get("url"))
                        .map(val_str)
                        .unwrap_or_else(|| "/".to_string()),
                    req.get("body").map(val_str).unwrap_or_default(),
                ),
                _ => ("GET".to_string(), "/".to_string(), String::new()),
            };
            let resp = dispatch_router_request(id, &m, &p, &b, &FieldMap::new());
            Some(http_response_to_runtime_obj(&resp, &p))
        }
        _ => None,
    }
}

fn dispatch_http_test_client_method(
    router_id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    let http_method = match method {
        "get" | "post" | "put" | "delete" | "patch" | "head" | "options" => {
            method.to_ascii_uppercase()
        }
        "request" => arg_str(args, 0).to_ascii_uppercase(),
        _ => return None,
    };
    let (path, body_val) = if method == "request" {
        (arg_str(args, 1), args.get(2))
    } else {
        (arg_str(args, 0), args.get(1))
    };
    let body = body_val
        .map(|v| match v {
            RuntimeValue::Object(_) => runtime_value_to_json_string(v),
            other => val_str(other),
        })
        .unwrap_or_default();
    let resp = dispatch_router_request(router_id, &http_method, &path, &body, &FieldMap::new());
    Some(http_response_to_runtime_obj(&resp, &path))
}

fn dispatch_http_mock_client_method(
    id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    match method {
        "when" => {
            let m = arg_str(args, 0).to_ascii_uppercase();
            let path = arg_str(args, 1);
            let status = args
                .get(2)
                .and_then(|v| match v {
                    RuntimeValue::Object(o) => o.get("status").and_then(|s| s.as_i64()),
                    other => other.as_i64(),
                })
                .unwrap_or(200) as u16;
            let body = match args.get(2) {
                Some(RuntimeValue::Object(o)) => o.get("body").map(val_str).unwrap_or_default(),
                Some(other) => val_str(other),
                None => String::new(),
            };
            mock_client_store().with_ref(id, |s| {
                if let Ok(mut g) = s.lock() {
                    g.stubs.push(MockStubEntry {
                        method: m,
                        path,
                        response: HttpResponse::new(status, body.into_bytes()),
                    });
                }
            });
            Some(RuntimeValue::Object(
                make_tagged("HttpMockClient", id).into(),
            ))
        }
        "get" | "post" | "put" | "delete" => {
            let http_m = method.to_ascii_uppercase();
            let url = arg_str(args, 0);
            let resp = mock_client_store()
                .with_ref(id, |s| {
                    let mut g = s.lock().ok()?;
                    g.recorded.push(HttpRequest::new(&http_m, &url));
                    g.stubs
                        .iter()
                        .find(|st| st.method == http_m && url.contains(&st.path))
                        .map(|st| st.response.clone())
                })
                .flatten()
                .unwrap_or_else(|| HttpResponse::text(404, "No mock matched"));
            Some(http_response_to_runtime_obj(&resp, &url))
        }
        _ => None,
    }
}

fn dispatch_http_server_method(
    id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    match method {
        "listen" | "start" => {
            if let Some(fp) = args.first().and_then(RuntimeValue::as_fn_ptr) {
                let _ = native_abi::try_call_callable(fp, &[]);
            }
            if let Some(srv) = http_srv_store().with_ref(id, Arc::clone) {
                let _ = global_runtime().block_on(srv.run());
            }
            Some(RuntimeValue::Null)
        }
        "setProtocols" => Some(RuntimeValue::Null),
        "enableTls" => Some(RuntimeValue::Null),
        "port" => Some(RuntimeValue::Int(
            http_srv_store()
                .with_ref(id, |s| {
                    s.local_addr().map(|a| a.port() as i64).unwrap_or(-1)
                })
                .unwrap_or(-1),
        )),
        "url" => Some(RuntimeValue::String(
            http_srv_store()
                .with_ref(id, |s| {
                    s.local_addr()
                        .map(|a| format!("http://{a}"))
                        .unwrap_or_default()
                })
                .unwrap_or_default(),
        )),
        "close" | "shutdown" => {
            if let Some(s) = http_srv_store().remove(id) {
                s.initiate_shutdown();
            }
            Some(RuntimeValue::Null)
        }
        _ => None,
    }
}

fn dispatch_http_res_builder_method(
    target_handle: u64,
    map: &mut FieldMap,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    match method {
        "status" => {
            map.insert("status".to_string(), RuntimeValue::Int(arg_i64(args, 0)));
            aot_update_value(target_handle, RuntimeValue::Object(map.clone().into()));
            Some(RuntimeValue::Object(map.clone().into()))
        }
        "header" => {
            let k = arg_str(args, 0);
            let v = arg_str(args, 1);
            let mut hdrs = match map.get("headers") {
                Some(RuntimeValue::Object(h)) => h.clone(),
                _ => FieldMap::new().into(),
            };
            hdrs.insert(k, RuntimeValue::String(v));
            map.insert("headers".to_string(), RuntimeValue::Object(hdrs));
            aot_update_value(target_handle, RuntimeValue::Object(map.clone().into()));
            Some(RuntimeValue::Object(map.clone().into()))
        }
        "text" | "send" | "html" => {
            map.insert("body".to_string(), RuntimeValue::String(arg_str(args, 0)));
            aot_update_value(target_handle, RuntimeValue::Object(map.clone().into()));
            Some(RuntimeValue::Object(map.clone().into()))
        }
        "json" => {
            let json_s = match args.first() {
                Some(RuntimeValue::String(s)) => s.clone(),
                Some(v) => runtime_value_to_json_string(v),
                None => "null".to_string(),
            };
            map.insert("body".to_string(), RuntimeValue::String(json_s));
            let mut hdrs = match map.get("headers") {
                Some(RuntimeValue::Object(h)) => h.clone(),
                _ => FieldMap::new().into(),
            };
            hdrs.insert(
                "content-type".to_string(),
                RuntimeValue::String("application/json".to_string()),
            );
            map.insert("headers".to_string(), RuntimeValue::Object(hdrs));
            aot_update_value(target_handle, RuntimeValue::Object(map.clone().into()));
            Some(RuntimeValue::Object(map.clone().into()))
        }
        _ => None,
    }
}

fn dispatch_cookie_jar_method(
    id: i64,
    method: &str,
    _args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    match method {
        "len" | "size" => Some(RuntimeValue::Int(
            cookie_jar_store()
                .with_ref(id, |j| j.len() as i64)
                .unwrap_or(0),
        )),
        "clear" => {
            cookie_jar_store().with_ref(id, |j| j.clear());
            Some(RuntimeValue::Null)
        }
        _ => None,
    }
}

fn dispatch_cache_method(id: i64, method: &str, args: &[RuntimeValue]) -> Option<RuntimeValue> {
    match method {
        "get" => {
            let m = arg_str(args, 0);
            let u = arg_str(args, 1);
            Some(
                cache_store()
                    .with_ref(id, |c| c.get(&m, &u))
                    .flatten()
                    .map(|r| http_response_to_runtime_obj(&r, &u))
                    .unwrap_or(RuntimeValue::Null),
            )
        }
        _ => None,
    }
}

fn dispatch_rate_limiter_method(
    id: i64,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    if method == "allow" {
        let key = arg_str(args, 0);
        return Some(RuntimeValue::Bool(
            rate_limiter_store()
                .with_ref(id, |r| r.allow(&key))
                .unwrap_or(false),
        ));
    }
    None
}

fn dispatch_circuit_breaker_method(
    id: i64,
    method: &str,
    _args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    match method {
        "allow" | "allowRequest" => Some(RuntimeValue::Bool(
            circuit_breaker_store()
                .with_ref(id, |c| c.allow_request())
                .unwrap_or(false),
        )),
        "recordSuccess" => {
            circuit_breaker_store().with_ref(id, |c| c.record_success());
            Some(RuntimeValue::Null)
        }
        "recordFailure" => {
            circuit_breaker_store().with_ref(id, |c| c.record_failure());
            Some(RuntimeValue::Null)
        }
        _ => None,
    }
}

fn dispatch_load_balancer_method(id: i64, method: &str) -> Option<RuntimeValue> {
    if method == "select" {
        let url = load_balancer_store()
            .with_ref(id, |lb| lb.select().map(|t| t.base_url.clone()))
            .flatten();
        return Some(url.map(RuntimeValue::String).unwrap_or(RuntimeValue::Null));
    }
    None
}

fn dispatch_ws_conn_method(
    id: i64,
    map: &mut FieldMap,
    method: &str,
    args: &[RuntimeValue],
) -> Option<RuntimeValue> {
    let Some(ws) = ws_conn_store().with_ref(id, Arc::clone) else {
        return Some(make_error_obj(
            NetworkErrorKind::WebSocketError,
            "invalid WebSocketConnection",
        ));
    };
    match method {
        "getState" => Some(
            map.get("state")
                .cloned()
                .unwrap_or(RuntimeValue::String("OPEN".to_string())),
        ),
        "isConnected" => Some(RuntimeValue::Bool(
            map.get("state").map(val_str).as_deref() == Some("OPEN"),
        )),
        "negotiatedProtocol" => {
            let p = global_runtime().block_on(async move {
                let g = ws.lock().await;
                g.negotiated_subprotocol().unwrap_or("").to_string()
            });
            Some(RuntimeValue::String(p))
        }
        "sendDTO" => {
            let payload = args.get(1).cloned().unwrap_or(RuntimeValue::Null);
            let txt = runtime_value_to_json_string(&payload);
            let res = global_runtime().block_on(async move {
                let mut g = ws.lock().await;
                g.send_text(&txt, None).await
            });
            match res {
                Ok(()) => Some(RuntimeValue::Bool(true)),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "receiveDTO" => {
            let res = global_runtime().block_on(async move {
                let mut g = ws.lock().await;
                g.recv(None).await
            });
            match res {
                Ok(WsMessage::Text(txt)) => Some(RuntimeValue::String(txt)),
                Ok(other) => Some(RuntimeValue::String(format!("{other:?}"))),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "sendText" => {
            let txt = arg_str(args, 0);
            let res = global_runtime().block_on(async move {
                let mut g = ws.lock().await;
                g.send_text(&txt, None).await
            });
            match res {
                Ok(()) => Some(RuntimeValue::Bool(true)),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "sendBinary" => {
            let data: Vec<u8> = match args.first() {
                Some(RuntimeValue::Array(arr)) => arr
                    .iter()
                    .filter_map(|v| v.as_i64().map(|n| n as u8))
                    .collect(),
                Some(other) => val_str(other).into_bytes(),
                None => Vec::new(),
            };
            let res = global_runtime().block_on(async move {
                let mut g = ws.lock().await;
                g.send_binary(&data, None).await
            });
            match res {
                Ok(()) => Some(RuntimeValue::Bool(true)),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "sendPing" => {
            let data = arg_str(args, 0).into_bytes();
            let res = global_runtime().block_on(async move {
                let mut g = ws.lock().await;
                g.send_ping(&data, None).await
            });
            match res {
                Ok(()) => Some(RuntimeValue::Bool(true)),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "receive" => {
            let res = global_runtime().block_on(async move {
                let mut g = ws.lock().await;
                g.recv(None).await
            });
            match res {
                Ok(msg) => Some(ws_msg_to_runtime_obj(msg)),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "recvText" => {
            let res = global_runtime().block_on(async move {
                let mut g = ws.lock().await;
                g.recv(None).await
            });
            match res {
                Ok(WsMessage::Text(s)) => Some(RuntimeValue::String(s)),
                Ok(WsMessage::Binary(b)) => Some(RuntimeValue::String(
                    String::from_utf8_lossy(&b).into_owned(),
                )),
                Ok(_) => Some(RuntimeValue::String(String::new())),
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "close" => {
            let code = if args.is_empty() {
                1000
            } else {
                arg_i64(args, 0) as u16
            };
            let reason = arg_str(args, 1);
            let _ = global_runtime().block_on(async move {
                let mut g = ws.lock().await;
                g.close(code, &reason, None).await
            });
            map.insert(
                "state".to_string(),
                RuntimeValue::String("CLOSED".to_string()),
            );
            ws_conn_store().remove(id);
            Some(RuntimeValue::Null)
        }
        _ => None,
    }
}

fn dispatch_ws_server_method(id: i64, method: &str, args: &[RuntimeValue]) -> Option<RuntimeValue> {
    match method {
        "port" => Some(RuntimeValue::Int(
            ws_srv_store()
                .with_ref(id, |w| w.lock().ok().map(|g| g.port as i64).unwrap_or(-1))
                .unwrap_or(-1),
        )),
        "startEcho" => {
            let srv_opt = ws_srv_store()
                .with_ref(id, |w| {
                    let mut g = w.lock().ok()?;
                    if g.echo_started {
                        return None;
                    }
                    g.echo_started = true;
                    g.server.clone()
                })
                .flatten();
            if let Some(srv) = srv_opt {
                drop(global_runtime().spawn(async move {
                    while let Ok((mut conn, _peer)) = srv.accept(None, None).await {
                        drop(global_runtime().spawn(async move {
                            while let Ok(msg) = conn.recv(None).await {
                                match msg {
                                    WsMessage::Text(t) => {
                                        if conn.send_text(&t, None).await.is_err() {
                                            break;
                                        }
                                    }
                                    WsMessage::Binary(b) => {
                                        if conn.send_binary(&b, None).await.is_err() {
                                            break;
                                        }
                                    }
                                    WsMessage::Ping(p) => {
                                        let _ = conn.send_pong(&p, None).await;
                                    }
                                    WsMessage::Close(opt) => {
                                        let (c, r) = opt.unwrap_or((1000, String::new()));
                                        let _ = conn.close(c, &r, None).await;
                                        break;
                                    }
                                    WsMessage::Pong(_) => {}
                                }
                            }
                        }));
                    }
                }));
            }
            Some(RuntimeValue::Null)
        }
        "accept" => {
            let srv_opt = ws_srv_store()
                .with_ref(id, |w| w.lock().ok().and_then(|g| g.server.clone()))
                .flatten();
            let Some(srv) = srv_opt else {
                return Some(make_error_obj(
                    NetworkErrorKind::WebSocketError,
                    "invalid WebSocketServer",
                ));
            };
            let ms = arg_i64(args, 0);
            let timeout = if ms > 0 {
                Some(Duration::from_millis(ms as u64))
            } else {
                None
            };
            let res = global_runtime().block_on(async move { srv.accept(timeout, None).await });
            match res {
                Ok((conn, _)) => {
                    let cid = ws_conn_store().insert(Arc::new(AsyncMutex::new(conn)));
                    let mut m = make_tagged("WebSocketConnection", cid);
                    m.insert(
                        "state".to_string(),
                        RuntimeValue::String("OPEN".to_string()),
                    );
                    Some(RuntimeValue::Object(m.into()))
                }
                Err(e) => Some(make_error_obj(e.kind, e.message)),
            }
        }
        "close" | "shutdown" => {
            if let Some(w) = ws_srv_store().remove(id)
                && let Ok(g) = w.lock()
                && let Some(srv) = &g.server
            {
                srv.initiate_shutdown();
            }
            Some(RuntimeValue::Null)
        }
        _ => None,
    }
}

fn dispatch_ws_room_method(id: i64, method: &str, args: &[RuntimeValue]) -> Option<RuntimeValue> {
    let Some(reg) = ws_room_store().with_ref(id, Arc::clone) else {
        return Some(RuntimeValue::Null);
    };
    let conn_id_from_arg = |idx: usize| -> u64 {
        match args.get(idx) {
            Some(RuntimeValue::Object(m)) => {
                m.get("__net_id").and_then(|v| v.as_i64()).unwrap_or(0) as u64
            }
            Some(v) => v.as_i64().unwrap_or(0) as u64,
            None => 0,
        }
    };
    match method {
        "join" => {
            reg.join_room(&arg_str(args, 0), conn_id_from_arg(1));
            Some(RuntimeValue::Null)
        }
        "leave" => {
            reg.leave_room(&arg_str(args, 0), conn_id_from_arg(1));
            Some(RuntimeValue::Null)
        }
        "broadcast" => {
            let count =
                reg.broadcast_room(&arg_str(args, 0), WsMessage::Text(arg_str(args, 1)), None);
            Some(RuntimeValue::Int(count as i64))
        }
        "members" => {
            let list = reg
                .room_members(&arg_str(args, 0))
                .into_iter()
                .map(|c| RuntimeValue::Int(c as i64))
                .collect();
            Some(RuntimeValue::Array(list))
        }
        _ => None,
    }
}

// Keep unused ecosystem imports reachable cleanly for future extension without warnings
#[allow(dead_code)]
fn _touch_unused_helpers() {
    let _ = (
        compress_gzip,
        decompress_gzip,
        compress_deflate,
        decompress_deflate,
    );
    let _ = MockClient::new;
    let _ = TestClient::new;
    let _ = std::marker::PhantomData::<(HttpHeaders, Box<dyn Connection>)>;
}
