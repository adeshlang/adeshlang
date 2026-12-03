//! Cross-target networking capability matrix for Phase 21.x.
//!
//! Native OS sockets, browser host bridges (Fetch / WebSocket), and WASI
//! Preview 1/2 are modeled explicitly so unsupported operations never look
//! like generic I/O failures.

use crate::net::error::{NetResult, NetworkError, NetworkErrorKind};

/// Execution / deployment target for networking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NetTarget {
    Native,
    BrowserWasm,
    WasiPreview1,
    /// Reserved for Component Model / `wasi:http` / `wasi:sockets`.
    WasiPreview2,
}

/// Stable diagnostic codes (also surfaced in docs and CI matrices).
pub mod codes {
    pub const WASM_NET_E001: &str = "WASM-NET-E001"; // raw TCP/UDP/OS sockets in browser
    pub const WASM_NET_E002: &str = "WASM-NET-E002"; // raw UDP (alias clarity)
    pub const WASM_NET_E003: &str = "WASM-NET-E003"; // browser security policy (CORS/mixed content)
    pub const WASM_NET_E004: &str = "WASM-NET-E004"; // unsupported browser networking op
    pub const WASI_NET_E001: &str = "WASI-NET-E001"; // interface unavailable in this WASI runtime/ABI
    pub const WASI_NET_E002: &str = "WASI-NET-E002"; // capability/permission denied
    pub const WASI_NET_E003: &str = "WASI-NET-E003"; // requested interface unsupported by selected ABI
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapLevel {
    /// Fully available via the native runtime.
    Native,
    /// Available only through a host bridge (browser Fetch/WebSocket).
    HostBridge,
    /// Browser-managed (TLS, DNS) — no app-level control.
    BrowserManaged,
    /// Not available; must emit a structured diagnostic.
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetCapability {
    TcpClient,
    TcpServer,
    Udp,
    DnsResolver,
    CustomTls,
    HttpClient,
    HttpServer,
    Http2,
    Http3,
    WebSocketClient,
    WebSocketServer,
    Atp,
    FetchHost,
    WebSocketHost,
}

impl NetTarget {
    pub fn detect() -> Self {
        #[cfg(all(target_arch = "wasm32", target_os = "wasi"))]
        {
            return NetTarget::WasiPreview1;
        }
        #[cfg(all(target_arch = "wasm32", not(target_os = "wasi")))]
        {
            return NetTarget::BrowserWasm;
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            NetTarget::Native
        }
    }

    pub fn capability(self, cap: NetCapability) -> CapLevel {
        use CapLevel::*;
        use NetCapability::*;
        match self {
            NetTarget::Native => match cap {
                FetchHost | WebSocketHost => Unsupported,
                _ => Native,
            },
            NetTarget::BrowserWasm => match cap {
                FetchHost | HttpClient => HostBridge,
                WebSocketHost | WebSocketClient => HostBridge,
                CustomTls | DnsResolver => BrowserManaged,
                Http2 | Http3 => BrowserManaged, // opaque to Fetch
                TcpClient | TcpServer | Udp | HttpServer | WebSocketServer | Atp => Unsupported,
            },
            NetTarget::WasiPreview1 => match cap {
                // Preview 1 in this toolchain only guarantees fd_write adapters.
                _ => Unsupported,
            },
            NetTarget::WasiPreview2 => match cap {
                HttpClient | TcpClient | Udp | DnsResolver => HostBridge, // when wired
                _ => Unsupported,
            },
        }
    }

    pub fn unsupported_code(self, cap: NetCapability) -> &'static str {
        match self {
            NetTarget::BrowserWasm => match cap {
                NetCapability::Udp => codes::WASM_NET_E002,
                NetCapability::DnsResolver | NetCapability::CustomTls => codes::WASM_NET_E004,
                _ => codes::WASM_NET_E001,
            },
            NetTarget::WasiPreview1 | NetTarget::WasiPreview2 => match cap {
                NetCapability::HttpClient | NetCapability::HttpServer => codes::WASI_NET_E003,
                _ => codes::WASI_NET_E001,
            },
            NetTarget::Native => codes::WASM_NET_E004,
        }
    }

    pub fn ensure(self, cap: NetCapability, feature: &str) -> NetResult<()> {
        match self.capability(cap) {
            CapLevel::Native | CapLevel::HostBridge | CapLevel::BrowserManaged => Ok(()),
            CapLevel::Unsupported => {
                let code = self.unsupported_code(cap);
                let hint = match self {
                    NetTarget::BrowserWasm => {
                        " use host Fetch (`std:http`) or WebSocket (`std:websocket`) APIs instead of raw sockets"
                    }
                    NetTarget::WasiPreview1 => {
                        " this toolchain's WASI Preview 1 adapter does not expose sockets/HTTP; use Native or Browser WASM, or a future WASI Preview 2 build"
                    }
                    NetTarget::WasiPreview2 => {
                        " enable the matching wasi:http / wasi:sockets permission and runtime feature"
                    }
                    NetTarget::Native => "",
                };
                Err(NetworkError::new(
                    NetworkErrorKind::UnsupportedOperation,
                    format!("[{code}] {feature} is unavailable on {:?}.{hint}", self),
                ))
            }
        }
    }
}

/// Browser security-policy failure (CORS, mixed content, etc.).
pub fn browser_security_error(detail: impl Into<String>) -> NetworkError {
    NetworkError::new(
        NetworkErrorKind::UnsupportedOperation,
        format!(
            "[{}] browser security policy blocked the networking operation: {}",
            codes::WASM_NET_E003,
            detail.into()
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_allows_fetch_host_rejects_tcp() {
        let t = NetTarget::BrowserWasm;
        assert_eq!(t.capability(NetCapability::FetchHost), CapLevel::HostBridge);
        assert_eq!(
            t.capability(NetCapability::TcpClient),
            CapLevel::Unsupported
        );
        assert!(t.ensure(NetCapability::TcpClient, "tcp connect").is_err());
        let err = t
            .ensure(NetCapability::TcpClient, "tcp connect")
            .unwrap_err();
        assert!(err.message.contains(codes::WASM_NET_E001));
    }

    #[test]
    fn wasi_preview1_rejects_http_with_wasi_code() {
        let t = NetTarget::WasiPreview1;
        let err = t.ensure(NetCapability::HttpClient, "std:http").unwrap_err();
        assert!(err.message.contains(codes::WASI_NET_E003));
    }
}
