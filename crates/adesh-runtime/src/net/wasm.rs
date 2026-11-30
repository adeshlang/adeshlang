//! WASM networking host-capability boundary.
//!
//! Raw OS sockets, raw DNS UDP sockets, and TCP/TLS servers are unsupported in
//! browser/sandboxed WASM environments and return explicit structured errors
//! (`NET-E020` / `WASM-NET-E001`). Host-bridged HTTP Fetch and WebSocket APIs
//! are wired via `crates/adesh-wasm` and `src/backends/wasm/`.

use crate::net::error::{NetResult, NetworkError, NetworkErrorKind};

pub const WASM_NET_UNSUPPORTED_CODE: &str = "WASM-NET-E001";

pub fn wasm_unsupported_op(feature: &str) -> NetworkError {
    NetworkError::new(
        NetworkErrorKind::UnsupportedOperation,
        format!(
            "[{WASM_NET_UNSUPPORTED_CODE}] {feature} is not available in the WASM sandbox; use host Fetch or WebSocket APIs where provided"
        ),
    )
}

pub fn ensure_native_networking(feature: &str) -> NetResult<()> {
    Err(wasm_unsupported_op(feature))
}
