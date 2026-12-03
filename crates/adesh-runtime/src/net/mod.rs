//! Phase 21 Production Networking & Secure Web Ecosystem.
//!
//! Built directly on top of the Phase 20 Native Async Runtime (`crate::async_rt`)
//! with zero duplicate async runtime dependencies.

pub mod diagnostics;
pub mod error;

#[cfg(not(target_arch = "wasm32"))]
pub mod atp;
#[cfg(not(target_arch = "wasm32"))]
pub mod c_abi;
#[cfg(not(target_arch = "wasm32"))]
pub mod dns;
#[cfg(not(target_arch = "wasm32"))]
pub mod dnssec;
#[cfg(not(target_arch = "wasm32"))]
pub mod http1;
#[cfg(not(target_arch = "wasm32"))]
pub mod http2;
#[cfg(not(target_arch = "wasm32"))]
pub mod http3;
#[cfg(not(target_arch = "wasm32"))]
pub mod http_ecosystem;
#[cfg(not(target_arch = "wasm32"))]
pub mod obj_bridge;
#[cfg(not(target_arch = "wasm32"))]
pub mod policy;
#[cfg(not(target_arch = "wasm32"))]
pub mod pool;
#[cfg(not(target_arch = "wasm32"))]
pub mod tcp_udp;
#[cfg(not(target_arch = "wasm32"))]
pub mod tls;
#[cfg(not(target_arch = "wasm32"))]
pub mod transport;
#[cfg(not(target_arch = "wasm32"))]
pub mod websocket;

pub mod target_caps;
/// Capability boundary + diagnostics for Browser WASM / WASI (available on all
/// hosts so tooling and `adesh-wasm` can query the same matrix).
pub mod wasm;

pub use diagnostics::{
    MAX_NET_TRACE_EVENTS, NetTraceCategory, NetTraceEvent, NetworkMetrics, NetworkMetricsSnapshot,
    global_net_metrics, is_sensitive_header, redact_sensitive,
};
pub use error::{
    NetResult, NetworkError, NetworkErrorKind, clear_last_network_error, last_network_error,
    set_last_network_error,
};

#[cfg(not(target_arch = "wasm32"))]
pub use dns::{
    AsyncDnsResolver, DNS_CLASS_IN, DNS_TYPE_A, DNS_TYPE_AAAA, DNS_TYPE_ANY, DNS_TYPE_CAA,
    DNS_TYPE_CNAME, DNS_TYPE_DNSKEY, DNS_TYPE_DS, DNS_TYPE_HTTPS, DNS_TYPE_MX, DNS_TYPE_NS,
    DNS_TYPE_NSEC, DNS_TYPE_OPT, DNS_TYPE_PTR, DNS_TYPE_RRSIG, DNS_TYPE_SOA, DNS_TYPE_SRV,
    DNS_TYPE_TXT, DnsConfig, DnsRecord, DnsRecordData, DnsResolution, ParsedDnsResponse,
    encode_dns_query, encode_dns_query_ex, global_dns_resolver, parse_dns_response,
    system_nameservers, validate_hostname,
};
#[cfg(not(target_arch = "wasm32"))]
pub use dnssec::{
    DnskeyRdata, DnssecStatus, DsRdata, RrsigRdata, root_trust_anchors, verify_ds_matches_dnskey,
    verify_rrsig,
};
#[cfg(not(target_arch = "wasm32"))]
pub use http_ecosystem::{
    BudgetPolicy, CircuitBreaker, CircuitState, ConcurrencyGuard, ConcurrencyLimiter, CookieJar,
    CorsConfig, CsrfConfig, HttpCookie, HttpVersionPolicy, LoadBalancer, LoadBalancerStrategy,
    MockClient, MultipartForm, MultipartPart, ProblemDetails, RateLimiter, ResponseCache,
    RetryPolicy, ReverseProxy, SecurityHeadersConfig, SseEvent, StaticFileHandler, TestClient,
    UpstreamTarget, compress_deflate, compress_gzip, decompress_deflate, decompress_gzip,
    guess_mime, maybe_decompress_response,
};
#[cfg(not(target_arch = "wasm32"))]
pub use http1::{
    BodyFraming, HttpClient, HttpClientConfig, HttpHeaders, HttpRequest, HttpResponse, HttpRouter,
    HttpServer, HttpServerConfig, IncomingHttpRequest, ParsedUrl, RedirectPolicy, StreamBufReader,
    StreamingHttpResponse, default_reason_phrase, determine_body_framing, encode_http1_request,
    encode_http1_response, is_valid_header_value, is_valid_http_token, parse_header_lines,
    parse_request_and_headers, parse_status_and_headers, url_encode_component,
    validate_percent_encoding,
};
#[cfg(not(target_arch = "wasm32"))]
pub use http2::{
    DEFAULT_INITIAL_WINDOW_SIZE, DEFAULT_MAX_FRAME_SIZE, FRAME_CONTINUATION, FRAME_DATA,
    FRAME_GOAWAY, FRAME_HEADERS, FRAME_PING, FRAME_PRIORITY, FRAME_PUSH_PROMISE, FRAME_RST_STREAM,
    FRAME_SETTINGS, FRAME_WINDOW_UPDATE, H2_CANCEL, H2_COMPRESSION_ERROR, H2_FLOW_CONTROL_ERROR,
    H2_FRAME_SIZE_ERROR, H2_NO_ERROR, H2_PROTOCOL_ERROR, HTTP2_PREFACE, HpackCodec, Http2Client,
    Http2ConnectOutcome, Http2Frame, Http2Server, h2_request_url,
};
#[cfg(not(target_arch = "wasm32"))]
pub use http3::{
    H3_ALPN, H3_ERR_NO_ERROR, H3_FRAME_CANCEL_PUSH, H3_FRAME_DATA, H3_FRAME_GOAWAY,
    H3_FRAME_HEADERS, H3_FRAME_MAX_PUSH_ID, H3_FRAME_PUSH_PROMISE, H3_FRAME_SETTINGS,
    H3_QPACK_STATIC_ONLY, H3_SETTINGS_MAX_FIELD_SECTION_SIZE, H3_SETTINGS_QPACK_BLOCKED_STREAMS,
    H3_SETTINGS_QPACK_MAX_TABLE_CAPACITY, Http3Client, Http3Server, decode_h3_frame,
    decode_h3_settings, decode_qpack_headers, encode_h3_frame, encode_h3_goaway,
    encode_h3_settings_static_qpack, encode_qpack_headers,
};
#[cfg(not(target_arch = "wasm32"))]
pub use policy::{
    CidrBlock, IpAddress, NetworkInterfaceInfo, NetworkPolicy, SocketAddress,
    current_network_policy, global_network_policy, list_network_interfaces,
    set_global_network_policy,
};
#[cfg(not(target_arch = "wasm32"))]
pub use pool::{ActiveSlotGuard, CheckedOutStream, ConnectionPool, PoolConfig, PoolKey, PoolStats};
#[cfg(not(target_arch = "wasm32"))]
pub use tcp_udp::{MAX_UDP_DATAGRAM_BYTES, TcpConnection, TcpServer, UdpEndpoint, is_private_ip};
#[cfg(not(target_arch = "wasm32"))]
pub use tls::{
    AsyncTlsListener, AsyncTlsStream, NetStream, TlsClientConfig, TlsMinVersion, TlsPeerCertInfo,
    TlsServerConfig, ensure_tls_provider, generate_self_signed_cert, inspect_der_cert,
};
#[cfg(not(target_arch = "wasm32"))]
pub use transport::{
    AsyncDatagram, AsyncStream, Connection, ConnectionState, Listener, ResourceLimits,
    SecureStream, SocketConfig, read_exact_stream, read_some_stream, run_with_timeout_and_cancel,
    split_host_port, write_all_stream,
};
#[cfg(not(target_arch = "wasm32"))]
pub use websocket::{
    DEFAULT_MAX_WS_MESSAGE_BYTES, WS_OP_BINARY, WS_OP_CLOSE, WS_OP_CONTINUATION, WS_OP_PING,
    WS_OP_PONG, WS_OP_TEXT, WebSocketConnection, WebSocketReconnector, WebSocketRoomRegistry,
    WebSocketServer, WsConfig, WsFrame, WsMessage, compute_websocket_accept,
    generate_websocket_key, is_valid_close_code, ws_permessage_deflate_compress,
    ws_permessage_deflate_decompress,
};
