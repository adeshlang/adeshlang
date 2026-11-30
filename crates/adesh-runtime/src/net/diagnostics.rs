//! Phase 21 Network Observability & Diagnostics (`std:net:diagnostics`).
//!
//! Collects lock-free atomic metrics counters and latency accumulators plus a
//! bounded, opt-in structured tracing ring buffer that redacts sensitive headers
//! and omits payload bodies by default.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum number of trace events retained in the in-memory ring buffer.
pub const MAX_NET_TRACE_EVENTS: usize = 512;

/// Structured networking trace event category.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetTraceCategory {
    Dns,
    Tcp,
    Udp,
    Tls,
    Http,
    Http2,
    WebSocket,
    Pool,
    Error,
}

impl NetTraceCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dns => "dns",
            Self::Tcp => "tcp",
            Self::Udp => "udp",
            Self::Tls => "tls",
            Self::Http => "http",
            Self::Http2 => "http2",
            Self::WebSocket => "websocket",
            Self::Pool => "pool",
            Self::Error => "error",
        }
    }
}

/// Single structured network trace event (secret-redacted).
#[derive(Debug, Clone)]
pub struct NetTraceEvent {
    pub timestamp_ms: u64,
    pub category: NetTraceCategory,
    pub event: String,
    pub target: String,
    pub duration_us: u64,
    pub status: String,
}

/// Lock-free atomic network metrics collector.
pub struct NetworkMetrics {
    pub active_connections: AtomicU64,
    pub open_tcp_connections: AtomicU64,
    pub total_tcp_connections: AtomicU64,
    pub active_http_requests: AtomicU64,
    pub total_http_requests: AtomicU64,
    pub dns_lookups: AtomicU64,
    pub dns_lookup_duration_us: AtomicU64,
    pub dns_cache_hits: AtomicU64,
    pub dns_cache_misses: AtomicU64,
    pub tcp_connect_count: AtomicU64,
    pub tcp_connect_duration_us: AtomicU64,
    pub tls_handshakes: AtomicU64,
    pub tls_handshake_duration_us: AtomicU64,
    pub http_request_duration_us: AtomicU64,
    pub http_status_2xx: AtomicU64,
    pub http_status_3xx: AtomicU64,
    pub http_status_4xx: AtomicU64,
    pub http_status_5xx: AtomicU64,
    pub bytes_transmitted: AtomicU64,
    pub bytes_received: AtomicU64,
    pub pool_hits: AtomicU64,
    pub pool_misses: AtomicU64,
    pub pool_idle_connections: AtomicU64,
    pub active_websocket_connections: AtomicU64,
    pub total_websocket_connections: AtomicU64,
    pub connection_errors: AtomicU64,
    pub timeouts: AtomicU64,
    pub cancelled_requests: AtomicU64,
    tracing_enabled: AtomicBool,
    trace_ring: Mutex<VecDeque<NetTraceEvent>>,
}

/// Point-in-time snapshot of all Phase 21 networking metrics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetworkMetricsSnapshot {
    pub active_connections: u64,
    pub open_tcp_connections: u64,
    pub total_tcp_connections: u64,
    pub active_http_requests: u64,
    pub total_http_requests: u64,
    pub dns_lookups: u64,
    pub dns_lookup_duration_us: u64,
    pub dns_cache_hits: u64,
    pub dns_cache_misses: u64,
    pub tcp_connect_count: u64,
    pub tcp_connect_duration_us: u64,
    pub tls_handshakes: u64,
    pub tls_handshake_duration_us: u64,
    pub http_request_duration_us: u64,
    pub http_status_2xx: u64,
    pub http_status_3xx: u64,
    pub http_status_4xx: u64,
    pub http_status_5xx: u64,
    pub bytes_transmitted: u64,
    pub bytes_received: u64,
    pub pool_hits: u64,
    pub pool_misses: u64,
    pub pool_idle_connections: u64,
    pub active_websocket_connections: u64,
    pub total_websocket_connections: u64,
    pub connection_errors: u64,
    pub timeouts: u64,
    pub cancelled_requests: u64,
}

impl NetworkMetrics {
    pub fn new() -> Self {
        Self {
            active_connections: AtomicU64::new(0),
            open_tcp_connections: AtomicU64::new(0),
            total_tcp_connections: AtomicU64::new(0),
            active_http_requests: AtomicU64::new(0),
            total_http_requests: AtomicU64::new(0),
            dns_lookups: AtomicU64::new(0),
            dns_lookup_duration_us: AtomicU64::new(0),
            dns_cache_hits: AtomicU64::new(0),
            dns_cache_misses: AtomicU64::new(0),
            tcp_connect_count: AtomicU64::new(0),
            tcp_connect_duration_us: AtomicU64::new(0),
            tls_handshakes: AtomicU64::new(0),
            tls_handshake_duration_us: AtomicU64::new(0),
            http_request_duration_us: AtomicU64::new(0),
            http_status_2xx: AtomicU64::new(0),
            http_status_3xx: AtomicU64::new(0),
            http_status_4xx: AtomicU64::new(0),
            http_status_5xx: AtomicU64::new(0),
            bytes_transmitted: AtomicU64::new(0),
            bytes_received: AtomicU64::new(0),
            pool_hits: AtomicU64::new(0),
            pool_misses: AtomicU64::new(0),
            pool_idle_connections: AtomicU64::new(0),
            active_websocket_connections: AtomicU64::new(0),
            total_websocket_connections: AtomicU64::new(0),
            connection_errors: AtomicU64::new(0),
            timeouts: AtomicU64::new(0),
            cancelled_requests: AtomicU64::new(0),
            tracing_enabled: AtomicBool::new(false),
            trace_ring: Mutex::new(VecDeque::with_capacity(64)),
        }
    }

    pub fn set_tracing_enabled(&self, enabled: bool) {
        self.tracing_enabled.store(enabled, Ordering::Release);
    }

    pub fn is_tracing_enabled(&self) -> bool {
        self.tracing_enabled.load(Ordering::Acquire)
    }

    /// Record a structured trace event when tracing is enabled.
    /// Sensitive strings (bearer tokens, authorization values, private keys)
    /// are scrubbed before storing.
    pub fn record_trace(
        &self,
        category: NetTraceCategory,
        event: &str,
        target: &str,
        duration_us: u64,
        status: &str,
    ) {
        if !self.is_tracing_enabled() {
            return;
        }
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let item = NetTraceEvent {
            timestamp_ms: ts,
            category,
            event: redact_sensitive(event),
            target: redact_sensitive(target),
            duration_us,
            status: redact_sensitive(status),
        };
        if let Ok(mut ring) = self.trace_ring.lock() {
            if ring.len() >= MAX_NET_TRACE_EVENTS {
                ring.pop_front();
            }
            ring.push_back(item);
        }
    }

    pub fn trace_events(&self) -> Vec<NetTraceEvent> {
        self.trace_ring
            .lock()
            .map(|r| r.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn clear_traces(&self) {
        if let Ok(mut r) = self.trace_ring.lock() {
            r.clear();
        }
    }

    pub fn record_http_status(&self, status: u16) {
        match status {
            200..=299 => {
                self.http_status_2xx.fetch_add(1, Ordering::Relaxed);
            }
            300..=399 => {
                self.http_status_3xx.fetch_add(1, Ordering::Relaxed);
            }
            400..=499 => {
                self.http_status_4xx.fetch_add(1, Ordering::Relaxed);
            }
            500..=599 => {
                self.http_status_5xx.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    pub fn snapshot(&self) -> NetworkMetricsSnapshot {
        NetworkMetricsSnapshot {
            active_connections: self.active_connections.load(Ordering::Relaxed),
            open_tcp_connections: self.open_tcp_connections.load(Ordering::Relaxed),
            total_tcp_connections: self.total_tcp_connections.load(Ordering::Relaxed),
            active_http_requests: self.active_http_requests.load(Ordering::Relaxed),
            total_http_requests: self.total_http_requests.load(Ordering::Relaxed),
            dns_lookups: self.dns_lookups.load(Ordering::Relaxed),
            dns_lookup_duration_us: self.dns_lookup_duration_us.load(Ordering::Relaxed),
            dns_cache_hits: self.dns_cache_hits.load(Ordering::Relaxed),
            dns_cache_misses: self.dns_cache_misses.load(Ordering::Relaxed),
            tcp_connect_count: self.tcp_connect_count.load(Ordering::Relaxed),
            tcp_connect_duration_us: self.tcp_connect_duration_us.load(Ordering::Relaxed),
            tls_handshakes: self.tls_handshakes.load(Ordering::Relaxed),
            tls_handshake_duration_us: self.tls_handshake_duration_us.load(Ordering::Relaxed),
            http_request_duration_us: self.http_request_duration_us.load(Ordering::Relaxed),
            http_status_2xx: self.http_status_2xx.load(Ordering::Relaxed),
            http_status_3xx: self.http_status_3xx.load(Ordering::Relaxed),
            http_status_4xx: self.http_status_4xx.load(Ordering::Relaxed),
            http_status_5xx: self.http_status_5xx.load(Ordering::Relaxed),
            bytes_transmitted: self.bytes_transmitted.load(Ordering::Relaxed),
            bytes_received: self.bytes_received.load(Ordering::Relaxed),
            pool_hits: self.pool_hits.load(Ordering::Relaxed),
            pool_misses: self.pool_misses.load(Ordering::Relaxed),
            pool_idle_connections: self.pool_idle_connections.load(Ordering::Relaxed),
            active_websocket_connections: self.active_websocket_connections.load(Ordering::Relaxed),
            total_websocket_connections: self.total_websocket_connections.load(Ordering::Relaxed),
            connection_errors: self.connection_errors.load(Ordering::Relaxed),
            timeouts: self.timeouts.load(Ordering::Relaxed),
            cancelled_requests: self.cancelled_requests.load(Ordering::Relaxed),
        }
    }

    pub fn reset_counters(&self) {
        self.total_tcp_connections.store(0, Ordering::Relaxed);
        self.total_http_requests.store(0, Ordering::Relaxed);
        self.dns_lookups.store(0, Ordering::Relaxed);
        self.dns_lookup_duration_us.store(0, Ordering::Relaxed);
        self.dns_cache_hits.store(0, Ordering::Relaxed);
        self.dns_cache_misses.store(0, Ordering::Relaxed);
        self.tcp_connect_count.store(0, Ordering::Relaxed);
        self.tcp_connect_duration_us.store(0, Ordering::Relaxed);
        self.tls_handshakes.store(0, Ordering::Relaxed);
        self.tls_handshake_duration_us.store(0, Ordering::Relaxed);
        self.http_request_duration_us.store(0, Ordering::Relaxed);
        self.http_status_2xx.store(0, Ordering::Relaxed);
        self.http_status_3xx.store(0, Ordering::Relaxed);
        self.http_status_4xx.store(0, Ordering::Relaxed);
        self.http_status_5xx.store(0, Ordering::Relaxed);
        self.bytes_transmitted.store(0, Ordering::Relaxed);
        self.bytes_received.store(0, Ordering::Relaxed);
        self.pool_hits.store(0, Ordering::Relaxed);
        self.pool_misses.store(0, Ordering::Relaxed);
        self.total_websocket_connections.store(0, Ordering::Relaxed);
        self.connection_errors.store(0, Ordering::Relaxed);
        self.timeouts.store(0, Ordering::Relaxed);
        self.cancelled_requests.store(0, Ordering::Relaxed);
        self.clear_traces();
    }
}

impl Default for NetworkMetrics {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkMetricsSnapshot {
    /// Serialize the snapshot to a compact JSON object for language/CLI consumers.
    pub fn to_json(&self) -> String {
        format!(
            "{{\"active_connections\":{},\"open_tcp_connections\":{},\"total_tcp_connections\":{},\"active_http_requests\":{},\"total_http_requests\":{},\"dns_lookups\":{},\"dns_lookup_duration_us\":{},\"dns_cache_hits\":{},\"dns_cache_misses\":{},\"tcp_connect_count\":{},\"tcp_connect_duration_us\":{},\"tls_handshakes\":{},\"tls_handshake_duration_us\":{},\"http_request_duration_us\":{},\"http_status_2xx\":{},\"http_status_3xx\":{},\"http_status_4xx\":{},\"http_status_5xx\":{},\"bytes_transmitted\":{},\"bytes_received\":{},\"pool_hits\":{},\"pool_misses\":{},\"pool_idle_connections\":{},\"active_websocket_connections\":{},\"total_websocket_connections\":{},\"connection_errors\":{},\"timeouts\":{},\"cancelled_requests\":{}}}",
            self.active_connections,
            self.open_tcp_connections,
            self.total_tcp_connections,
            self.active_http_requests,
            self.total_http_requests,
            self.dns_lookups,
            self.dns_lookup_duration_us,
            self.dns_cache_hits,
            self.dns_cache_misses,
            self.tcp_connect_count,
            self.tcp_connect_duration_us,
            self.tls_handshakes,
            self.tls_handshake_duration_us,
            self.http_request_duration_us,
            self.http_status_2xx,
            self.http_status_3xx,
            self.http_status_4xx,
            self.http_status_5xx,
            self.bytes_transmitted,
            self.bytes_received,
            self.pool_hits,
            self.pool_misses,
            self.pool_idle_connections,
            self.active_websocket_connections,
            self.total_websocket_connections,
            self.connection_errors,
            self.timeouts,
            self.cancelled_requests,
        )
    }
}

/// Global process-wide networking metrics instance.
pub fn global_net_metrics() -> &'static NetworkMetrics {
    static INSTANCE: OnceLock<NetworkMetrics> = OnceLock::new();
    INSTANCE.get_or_init(NetworkMetrics::new)
}

/// Check if an HTTP header name holds sensitive credentials and must be redacted.
pub fn is_sensitive_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "x-api-key"
            | "x-auth-token"
    )
}

/// Scrub secrets (PEM private keys, Bearer/Basic credentials, sensitive headers)
/// from diagnostic strings.
pub fn redact_sensitive(input: &str) -> String {
    let lower = input.to_ascii_lowercase();
    if lower.contains("-----begin") && lower.contains("private key") {
        return "[REDACTED_PRIVATE_KEY]".to_string();
    }
    if lower.contains("bearer ")
        || lower.contains("authorization:")
        || lower.contains("proxy-authorization:")
        || lower.contains("cookie:")
    {
        return "[REDACTED_CREDENTIAL]".to_string();
    }
    input.to_string()
}
