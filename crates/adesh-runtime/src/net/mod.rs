//! Phase 21 Production Networking & Secure Web Ecosystem.
//!
//! Built directly on top of the Phase 20 Native Async Runtime (`crate::async_rt`)
//! with zero duplicate async runtime dependencies.

pub mod diagnostics;
pub mod error;

#[cfg(not(target_arch = "wasm32"))]
pub mod c_abi;
#[cfg(not(target_arch = "wasm32"))]
pub mod dns;
#[cfg(not(target_arch = "wasm32"))]
pub mod http1;
#[cfg(not(target_arch = "wasm32"))]
pub mod http2;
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

#[cfg(target_arch = "wasm32")]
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
    AsyncDnsResolver, DNS_CLASS_IN, DNS_TYPE_A, DNS_TYPE_AAAA, DNS_TYPE_CNAME, DnsConfig,
    DnsResolution, ParsedDnsResponse, encode_dns_query, global_dns_resolver, parse_dns_response,
    validate_hostname,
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
pub use pool::{CheckedOutStream, ConnectionPool, PoolConfig, PoolKey, PoolStats};
#[cfg(not(target_arch = "wasm32"))]
pub use tcp_udp::{MAX_UDP_DATAGRAM_BYTES, TcpConnection, TcpServer, UdpEndpoint, is_private_ip};
#[cfg(not(target_arch = "wasm32"))]
pub use tls::{
    AsyncTlsListener, AsyncTlsStream, NetStream, TlsClientConfig, TlsServerConfig,
    ensure_tls_provider,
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
    WS_OP_PONG, WS_OP_TEXT, WebSocketConnection, WebSocketReconnector, WebSocketServer, WsConfig,
    WsFrame, WsMessage, compute_websocket_accept, is_valid_close_code,
};
