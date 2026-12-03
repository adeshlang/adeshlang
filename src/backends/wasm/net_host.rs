//! Phase 21.x Browser / WASI host networking ABI.
//!
//! Implements real Fetch and WebSocket via host imports — not stubs.
//! Sync-looking WASM calls complete through Worker + SharedArrayBuffer so
//! `fetch()` never runs on the WASM call stack; responses live in a host-side
//! handle table and are copied into caller-provided (alloc'd) linear memory.
//!
//! Async path (JSPI when available, else poll):
//! - `adesh_http_request_start` begins a non-blocking Fetch
//! - `adesh_http_poll` reports pending/ready/error
//! - `ExprKind::Await` on WASM emits a poll loop over host HTTP handles
//!
//! Streaming:
//! - `adesh_http_read_chunk` copies the next body chunk (UTF-8 validated on text paths)
//!
//! ## HTTP imports (`env`)
//!
//! | Import | Signature | Meaning |
//! |--------|-----------|---------|
//! | `adesh_http_request` | `(method_ptr,method_len,url_ptr,url_len,hdr_ptr,hdr_len,body_ptr,body_len,timeout_ms) -> handle` | Sync start+complete |
//! | `adesh_http_status` | `(handle) -> i32` | HTTP status code |
//! | `adesh_http_body_len` | `(handle) -> i32` | Response body byte length |
//! | `adesh_http_read_body` | `(handle,out_ptr,out_cap,offset) -> i32` | Copy body slice into WASM memory |
//! | `adesh_http_header_get` | `(handle,name_ptr,name_len,out_ptr,out_cap) -> i32` | Copy one response header value |
//! | `adesh_http_free` | `(handle) -> ()` | Drop handle / release host buffers |
//! | `adesh_http_cancel` | `(handle) -> ()` | Abort in-flight work |
//! | `adesh_http_request_start` | (same as request) `-> handle` | Non-blocking start (poll/JSPI) |
//! | `adesh_http_poll` | `(handle) -> i32` | `0` pending, `1` ready, `<0` error |
//! | `adesh_http_read_chunk` | `(handle,out_ptr,out_cap) -> i32` | Next stream chunk; `0` = EOF |
//!
//! ## WebSocket imports (`env`)
//!
//! | Import | Signature | Meaning |
//! |--------|-----------|---------|
//! | `adesh_ws_connect` | `(url_ptr,url_len) -> handle` | Connect (blocks via Worker until open) |
//! | `adesh_ws_send_text` | `(handle,ptr,len) -> i32` | Send text; `0` ok |
//! | `adesh_ws_recv_text` | `(handle,out_ptr,out_cap) -> i32` | Receive next text message length |
//! | `adesh_ws_close` | `(handle,code) -> ()` | Close socket and free handle |

/// Type-section index: `(i32)->i32` (alloc / status / body_len / ws_connect / poll).
pub const TYPE_I32_I32: u32 = 3;
/// Type-section index: `(i32,i32,i32,i32)->i32` (concat2 / read_body / send_text).
pub const TYPE_I32X4_I32: u32 = 4;
/// Type-section index: `(i32,i32)->i32`.
pub const TYPE_I32X2_I32: u32 = 5;
/// Type-section index: `(i32,i32,i32,i32)->()`.
pub const TYPE_I32X4_VOID: u32 = 6;

/// Extra types appended when the net host ABI is enabled (indices 9+).
pub const TYPE_HTTP_REQUEST: u32 = 9; // 9×i32 → i32
pub const TYPE_I32_VOID: u32 = 10; // (i32)->()
pub const TYPE_I32X2_VOID: u32 = 11; // (i32,i32)->()  ws_close(handle,code)
pub const TYPE_I32X5_I32: u32 = 12; // header_get / recv_text variants
/// `(i32,i32,i32)->i32` for `adesh_http_read_chunk`.
pub const TYPE_I32X3_I32: u32 = 13;

/// Number of `env` net imports emitted when `uses_http_host` is true.
pub const NET_IMPORT_COUNT: u32 = 14;

/// Names in import order (must match encoder + JS host).
pub const NET_IMPORT_NAMES: [&str; NET_IMPORT_COUNT as usize] = [
    "adesh_http_request",
    "adesh_http_status",
    "adesh_http_body_len",
    "adesh_http_read_body",
    "adesh_http_header_get",
    "adesh_http_free",
    "adesh_http_cancel",
    "adesh_ws_connect",
    "adesh_ws_send_text",
    "adesh_ws_recv_text",
    "adesh_ws_close",
    "adesh_http_request_start",
    "adesh_http_poll",
    "adesh_http_read_chunk",
];

/// Default max response body retained on the host (8 MiB).
pub const MAX_HTTP_BODY_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Copy, Debug, Default)]
pub struct NetHostIndices {
    pub http_request: u32,
    pub http_status: u32,
    pub http_body_len: u32,
    pub http_read_body: u32,
    pub http_header_get: u32,
    pub http_free: u32,
    pub http_cancel: u32,
    pub ws_connect: u32,
    pub ws_send_text: u32,
    pub ws_recv_text: u32,
    pub ws_close: u32,
    pub http_request_start: u32,
    pub http_poll: u32,
    pub http_read_chunk: u32,
}

impl NetHostIndices {
    /// Contiguous import indices starting at `base` (Env: after print/alloc/…;
    /// WASI hybrid: after `fd_write`).
    pub fn from_base(base: u32) -> Self {
        Self {
            http_request: base,
            http_status: base + 1,
            http_body_len: base + 2,
            http_read_body: base + 3,
            http_header_get: base + 4,
            http_free: base + 5,
            http_cancel: base + 6,
            ws_connect: base + 7,
            ws_send_text: base + 8,
            ws_recv_text: base + 9,
            ws_close: base + 10,
            http_request_start: base + 11,
            http_poll: base + 12,
            http_read_chunk: base + 13,
        }
    }
}

/// Stable poll return codes (host ↔ WASM).
pub mod poll {
    pub const PENDING: i32 = 0;
    pub const READY: i32 = 1;
}
