//! WASM / WASI networking host-capability boundary (Phase 21.x).
//!
//! Browser WASM must use host Fetch / WebSocket bridges. WASI Preview 1/2 in
//! this toolchain expose HTTP/WS via the `env.*` host bridge (and P2 wasi:http
//! adapter); raw OS sockets remain unavailable. Raw OS networking always fails
//! with structured diagnostics — never with a silent stub success.

use crate::net::error::{NetResult, NetworkError};
use crate::net::target_caps::{CapLevel, NetCapability, NetTarget, browser_security_error, codes};

pub use crate::net::target_caps::codes::{
    WASI_NET_E001, WASI_NET_E002, WASI_NET_E003, WASM_NET_E001, WASM_NET_E002, WASM_NET_E003,
    WASM_NET_E004,
};

/// Legacy alias used by older call sites.
pub const WASM_NET_UNSUPPORTED_CODE: &str = codes::WASM_NET_E001;

pub fn wasm_unsupported_op(feature: &str) -> NetworkError {
    NetTarget::BrowserWasm
        .ensure(NetCapability::TcpClient, feature)
        .expect_err("tcp must be unsupported on browser wasm")
}

pub fn ensure_native_networking(feature: &str) -> NetResult<()> {
    NetTarget::detect().ensure(NetCapability::TcpClient, feature)
}

pub fn ensure_capability(cap: NetCapability, feature: &str) -> NetResult<()> {
    NetTarget::detect().ensure(cap, feature)
}

pub fn cors_blocked(detail: impl Into<String>) -> NetworkError {
    browser_security_error(detail)
}

/// JSON capability report for host tooling (`adesh_wasm_net_capabilities`).
pub fn capability_report_json(target: NetTarget) -> String {
    let fetch = matches!(
        target.capability(NetCapability::FetchHost),
        CapLevel::HostBridge | CapLevel::Native
    );
    let ws = matches!(
        target.capability(NetCapability::WebSocketHost),
        CapLevel::HostBridge | CapLevel::Native
    );
    format!(
        "{{\"target\":\"{target:?}\",\"http_fetch_host_bridge\":{fetch},\"websocket_host_bridge\":{ws},\"raw_tcp_sockets\":false,\"raw_udp_sockets\":false,\"raw_dns_resolver\":false,\"custom_tls_client\":false,\"server_listeners\":false,\"unsupported_error_code\":\"{code}\"}}",
        code = match target {
            NetTarget::WasiPreview1 | NetTarget::WasiPreview2 => codes::WASI_NET_E001,
            _ => codes::WASM_NET_E001,
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_browser_marks_host_bridges_true() {
        let j = capability_report_json(NetTarget::BrowserWasm);
        assert!(j.contains("\"http_fetch_host_bridge\":true"));
        assert!(j.contains("\"websocket_host_bridge\":true"));
        assert!(j.contains("\"raw_tcp_sockets\":false"));
    }

    #[test]
    fn report_wasi_p1_marks_host_http_bridge() {
        let j = capability_report_json(NetTarget::WasiPreview1);
        assert!(j.contains("\"http_fetch_host_bridge\":true"));
        assert!(j.contains("\"raw_tcp_sockets\":false"));
        assert!(j.contains(codes::WASI_NET_E001));
    }

    #[test]
    fn report_wasi_p2_marks_host_http_bridge() {
        let j = capability_report_json(NetTarget::WasiPreview2);
        assert!(j.contains("\"http_fetch_host_bridge\":true"));
        assert!(j.contains("\"websocket_host_bridge\":true"));
    }
}
