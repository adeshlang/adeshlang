//! Phase 21 Production Networking & Secure Web Ecosystem.
//!
//! Built directly on top of the Phase 20 Native Async Runtime (`crate::async_rt`)
//! with zero duplicate async runtime dependencies.

pub mod diagnostics;
pub mod error;

#[cfg(not(target_arch = "wasm32"))]
pub mod dns;
#[cfg(not(target_arch = "wasm32"))]
pub mod tcp_udp;
#[cfg(not(target_arch = "wasm32"))]
pub mod tls;
#[cfg(not(target_arch = "wasm32"))]
pub mod transport;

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
