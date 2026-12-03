//! Phase 21 First-Class Async HTTP/2 Client & Server (RFC 9113 + RFC 7541 HPACK).
//!
//! Features:
//! - True multiplexed concurrent streams over a single TCP (`h2c`) or TLS (ALPN `h2`) connection.
//! - Automatic ALPN negotiation with explicit HTTP/1.1 fallback (`Http2ConnectOutcome::FallbackHttp1`).
//! - Complete RFC 7541 HPACK static/dynamic table encoder & decoder (including Huffman decoding).
//! - Connection-level and per-stream flow control (`WINDOW_UPDATE`).
//! - Stream cancellation (`RST_STREAM`), `SETTINGS`, `PING`/`PING ACK`, and `GOAWAY` graceful shutdown.
//! - Protocol error detection (`PROTOCOL_ERROR`, `FRAME_SIZE_ERROR`, `FLOW_CONTROL_ERROR`).
//! - Built 100% on Phase 20 `AsyncRuntime` (zero Tokio dependency).

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use crate::async_rt::channel::{AsyncReceiver, AsyncSender, OneshotSender, bounded, oneshot};
use crate::async_rt::executor::global_runtime;
use crate::async_rt::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use crate::async_rt::scope::AsyncCancellationToken;
use crate::net::diagnostics::{NetTraceCategory, global_net_metrics};
use crate::net::error::{NetResult, NetworkError, NetworkErrorKind};
use crate::net::http1::{
    HttpHeaders, HttpResponse, HttpRouter, IncomingHttpRequest, ParsedUrl, default_reason_phrase,
    is_valid_header_value, is_valid_http_token,
};
use crate::net::tcp_udp::{TcpConnection, TcpServer};
use crate::net::tls::{
    AsyncTlsListener, AsyncTlsStream, NetStream, TlsClientConfig, TlsServerConfig,
};
use crate::net::transport::{
    SecureStream, SocketConfig, run_with_timeout_and_cancel, write_all_stream,
};

/// RFC 9113 HTTP/2 connection preface.
pub const HTTP2_PREFACE: &[u8; 24] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

/// HTTP/2 frame type codes (RFC 9113 §6).
pub const FRAME_DATA: u8 = 0x0;
pub const FRAME_HEADERS: u8 = 0x1;
pub const FRAME_PRIORITY: u8 = 0x2;
pub const FRAME_RST_STREAM: u8 = 0x3;
pub const FRAME_SETTINGS: u8 = 0x4;
pub const FRAME_PUSH_PROMISE: u8 = 0x5;
pub const FRAME_PING: u8 = 0x6;
pub const FRAME_GOAWAY: u8 = 0x7;
pub const FRAME_WINDOW_UPDATE: u8 = 0x8;
pub const FRAME_CONTINUATION: u8 = 0x9;

/// HTTP/2 frame flags.
pub const FLAG_ACK: u8 = 0x1;
pub const FLAG_END_STREAM: u8 = 0x1;
pub const FLAG_END_HEADERS: u8 = 0x4;
pub const FLAG_PADDED: u8 = 0x8;
pub const FLAG_PRIORITY: u8 = 0x20;

/// HTTP/2 error codes (RFC 9113 §7).
pub const H2_NO_ERROR: u32 = 0x0;
pub const H2_PROTOCOL_ERROR: u32 = 0x1;
pub const H2_FLOW_CONTROL_ERROR: u32 = 0x3;
pub const H2_FRAME_SIZE_ERROR: u32 = 0x6;
pub const H2_CANCEL: u32 = 0x8;
pub const H2_COMPRESSION_ERROR: u32 = 0x9;

/// Default RFC 9113 flow-control initial window and max frame size.
pub const DEFAULT_INITIAL_WINDOW_SIZE: u32 = 65_535;
pub const DEFAULT_MAX_FRAME_SIZE: usize = 16_384;
pub const MAX_ALLOWED_FRAME_SIZE: usize = 16_777_215;

/// Parsed HTTP/2 frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Http2Frame {
    pub frame_type: u8,
    pub flags: u8,
    pub stream_id: u32,
    pub payload: Vec<u8>,
}

impl Http2Frame {
    pub fn new(frame_type: u8, flags: u8, stream_id: u32, payload: Vec<u8>) -> Self {
        Self {
            frame_type,
            flags,
            stream_id: stream_id & 0x7FFF_FFFF,
            payload,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let len = self.payload.len() as u32;
        let mut out = Vec::with_capacity(9 + self.payload.len());
        out.push(((len >> 16) & 0xFF) as u8);
        out.push(((len >> 8) & 0xFF) as u8);
        out.push((len & 0xFF) as u8);
        out.push(self.frame_type);
        out.push(self.flags);
        out.extend_from_slice(&(self.stream_id & 0x7FFF_FFFF).to_be_bytes());
        out.extend_from_slice(&self.payload);
        out
    }

    /// Validate structural RFC 9113 frame invariants.
    pub fn validate(&self, max_frame_size: usize) -> NetResult<()> {
        if self.payload.len() > max_frame_size {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!(
                    "HTTP/2 FRAME_SIZE_ERROR: payload {} > max {}",
                    self.payload.len(),
                    max_frame_size
                ),
            ));
        }
        match self.frame_type {
            FRAME_DATA | FRAME_HEADERS | FRAME_RST_STREAM | FRAME_CONTINUATION => {
                if self.stream_id == 0 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        "HTTP/2 PROTOCOL_ERROR: stream frame on stream 0",
                    ));
                }
                if self.frame_type == FRAME_RST_STREAM && self.payload.len() != 4 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        "HTTP/2 FRAME_SIZE_ERROR: RST_STREAM must be 4 bytes",
                    ));
                }
            }
            FRAME_SETTINGS => {
                if self.stream_id != 0 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        "HTTP/2 PROTOCOL_ERROR: SETTINGS on non-zero stream",
                    ));
                }
                if (self.flags & FLAG_ACK) != 0 && !self.payload.is_empty() {
                    return Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        "HTTP/2 FRAME_SIZE_ERROR: SETTINGS ACK must be empty",
                    ));
                }
                if !self.payload.len().is_multiple_of(6) {
                    return Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        "HTTP/2 FRAME_SIZE_ERROR: SETTINGS payload length not multiple of 6",
                    ));
                }
            }
            FRAME_PING => {
                if self.stream_id != 0 || self.payload.len() != 8 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        "HTTP/2 PROTOCOL_ERROR: invalid PING frame",
                    ));
                }
            }
            FRAME_GOAWAY => {
                if self.stream_id != 0 || self.payload.len() < 8 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        "HTTP/2 PROTOCOL_ERROR: invalid GOAWAY frame",
                    ));
                }
            }
            FRAME_WINDOW_UPDATE => {
                if self.payload.len() != 4 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        "HTTP/2 FRAME_SIZE_ERROR: WINDOW_UPDATE must be 4 bytes",
                    ));
                }
                let inc = u32::from_be_bytes([
                    self.payload[0],
                    self.payload[1],
                    self.payload[2],
                    self.payload[3],
                ]) & 0x7FFF_FFFF;
                if inc == 0 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        "HTTP/2 PROTOCOL_ERROR: WINDOW_UPDATE increment of 0",
                    ));
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub fn settings(pairs: &[(u16, u32)]) -> Self {
        let mut p = Vec::with_capacity(pairs.len() * 6);
        for &(id, val) in pairs {
            p.extend_from_slice(&id.to_be_bytes());
            p.extend_from_slice(&val.to_be_bytes());
        }
        Self::new(FRAME_SETTINGS, 0, 0, p)
    }

    pub fn settings_ack() -> Self {
        Self::new(FRAME_SETTINGS, FLAG_ACK, 0, Vec::new())
    }

    pub fn ping(data: [u8; 8], ack: bool) -> Self {
        Self::new(FRAME_PING, if ack { FLAG_ACK } else { 0 }, 0, data.to_vec())
    }

    pub fn window_update(stream_id: u32, increment: u32) -> Self {
        Self::new(
            FRAME_WINDOW_UPDATE,
            0,
            stream_id,
            (increment & 0x7FFF_FFFF).to_be_bytes().to_vec(),
        )
    }

    pub fn rst_stream(stream_id: u32, error_code: u32) -> Self {
        Self::new(
            FRAME_RST_STREAM,
            0,
            stream_id,
            error_code.to_be_bytes().to_vec(),
        )
    }

    pub fn goaway(last_stream_id: u32, error_code: u32, debug: &[u8]) -> Self {
        let mut p = Vec::with_capacity(8 + debug.len());
        p.extend_from_slice(&(last_stream_id & 0x7FFF_FFFF).to_be_bytes());
        p.extend_from_slice(&error_code.to_be_bytes());
        p.extend_from_slice(debug);
        Self::new(FRAME_GOAWAY, 0, 0, p)
    }
}

// ============================================================================
// RFC 7541 HPACK Static + Dynamic Table Codec
// ============================================================================

const HPACK_STATIC_TABLE: &[(&str, &str)] = &[
    (":authority", ""),
    (":method", "GET"),
    (":method", "POST"),
    (":path", "/"),
    (":path", "/index.html"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "200"),
    (":status", "204"),
    (":status", "206"),
    (":status", "304"),
    (":status", "400"),
    (":status", "404"),
    (":status", "500"),
    ("accept-charset", ""),
    ("accept-encoding", "gzip, deflate"),
    ("accept-language", ""),
    ("accept-ranges", ""),
    ("accept", ""),
    ("access-control-allow-origin", ""),
    ("age", ""),
    ("allow", ""),
    ("authorization", ""),
    ("cache-control", ""),
    ("content-disposition", ""),
    ("content-encoding", ""),
    ("content-language", ""),
    ("content-length", ""),
    ("content-location", ""),
    ("content-range", ""),
    ("content-type", ""),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("expect", ""),
    ("expires", ""),
    ("from", ""),
    ("host", ""),
    ("if-match", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("if-range", ""),
    ("if-unmodified-since", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("max-forwards", ""),
    ("proxy-authenticate", ""),
    ("proxy-authorization", ""),
    ("range", ""),
    ("referer", ""),
    ("refresh", ""),
    ("retry-after", ""),
    ("server", ""),
    ("set-cookie", ""),
    ("strict-transport-security", ""),
    ("transfer-encoding", ""),
    ("user-agent", ""),
    ("vary", ""),
    ("via", ""),
    ("www-authenticate", ""),
];

/// Stateful RFC 7541 HPACK encoder/decoder with bounded dynamic table.
#[derive(Debug, Clone)]
pub struct HpackCodec {
    dynamic: VecDeque<(String, String)>,
    dynamic_size: usize,
    max_dynamic_size: usize,
}

impl HpackCodec {
    pub fn new(max_dynamic_size: usize) -> Self {
        Self {
            dynamic: VecDeque::new(),
            dynamic_size: 0,
            max_dynamic_size,
        }
    }

    pub fn set_max_dynamic_size(&mut self, max_size: usize) {
        self.max_dynamic_size = max_size;
        self.evict_to_limit();
    }

    fn entry_size(name: &str, value: &str) -> usize {
        name.len() + value.len() + 32
    }

    fn insert_dynamic(&mut self, name: String, value: String) {
        let sz = Self::entry_size(&name, &value);
        if sz > self.max_dynamic_size {
            self.dynamic.clear();
            self.dynamic_size = 0;
            return;
        }
        self.dynamic.push_front((name, value));
        self.dynamic_size += sz;
        self.evict_to_limit();
    }

    fn evict_to_limit(&mut self) {
        while self.dynamic_size > self.max_dynamic_size {
            if let Some((n, v)) = self.dynamic.pop_back() {
                self.dynamic_size -= Self::entry_size(&n, &v);
            } else {
                break;
            }
        }
    }

    fn get_indexed(&self, idx: usize) -> NetResult<(String, String)> {
        if idx == 0 {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "HPACK invalid index 0",
            ));
        }
        if idx <= HPACK_STATIC_TABLE.len() {
            let (n, v) = HPACK_STATIC_TABLE[idx - 1];
            return Ok((n.to_string(), v.to_string()));
        }
        let dyn_idx = idx - HPACK_STATIC_TABLE.len() - 1;
        self.dynamic.get(dyn_idx).cloned().ok_or_else(|| {
            NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("HPACK index {idx} out of bounds"),
            )
        })
    }

    /// Encode header list using HPACK static/dynamic indexing & incremental indexing.
    pub fn encode(&mut self, headers: &[(String, String)]) -> Vec<u8> {
        let mut out = Vec::with_capacity(headers.len() * 24);
        for (name, value) in headers {
            let lower_name = name.to_ascii_lowercase();
            // Exact match in static table?
            if let Some(pos) = HPACK_STATIC_TABLE
                .iter()
                .position(|&(n, v)| n == lower_name && v == value)
            {
                encode_hpack_int(&mut out, 0x80, 7, pos + 1);
                continue;
            }
            // Exact match in dynamic table?
            if let Some(pos) = self
                .dynamic
                .iter()
                .position(|(n, v)| n == &lower_name && v == value)
            {
                encode_hpack_int(&mut out, 0x80, 7, HPACK_STATIC_TABLE.len() + pos + 1);
                continue;
            }
            // Never index sensitive authorization/cookie headers (RFC 7541 §7.1.3).
            let never_index = matches!(
                lower_name.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "set-cookie"
            );
            let name_idx = HPACK_STATIC_TABLE
                .iter()
                .position(|&(n, _)| n == lower_name)
                .map(|p| p + 1);
            if never_index {
                match name_idx {
                    Some(idx) => encode_hpack_int(&mut out, 0x10, 4, idx),
                    None => {
                        out.push(0x10);
                        encode_hpack_str(&mut out, lower_name.as_bytes());
                    }
                }
                encode_hpack_str(&mut out, value.as_bytes());
            } else {
                match name_idx {
                    Some(idx) => encode_hpack_int(&mut out, 0x40, 6, idx),
                    None => {
                        out.push(0x40);
                        encode_hpack_str(&mut out, lower_name.as_bytes());
                    }
                }
                encode_hpack_str(&mut out, value.as_bytes());
                self.insert_dynamic(lower_name, value.clone());
            }
        }
        out
    }

    /// Decode an RFC 7541 HPACK header block.
    ///
    /// On any decode error the dynamic table is rolled back so a failed /
    /// truncated block cannot leave compression state half-updated.
    pub fn decode(&mut self, block: &[u8]) -> NetResult<Vec<(String, String)>> {
        let snapshot_dynamic = self.dynamic.clone();
        let snapshot_size = self.dynamic_size;
        let snapshot_max = self.max_dynamic_size;
        match self.decode_in_place(block) {
            Ok(headers) => Ok(headers),
            Err(err) => {
                self.dynamic = snapshot_dynamic;
                self.dynamic_size = snapshot_size;
                self.max_dynamic_size = snapshot_max;
                Err(err)
            }
        }
    }

    fn decode_in_place(&mut self, block: &[u8]) -> NetResult<Vec<(String, String)>> {
        let mut pos = 0usize;
        let mut headers = Vec::new();
        while pos < block.len() {
            let b = block[pos];
            if (b & 0x80) != 0 {
                // Indexed Header Field
                let idx = decode_hpack_int(block, &mut pos, 7)?;
                headers.push(self.get_indexed(idx)?);
            } else if (b & 0x40) != 0 {
                // Literal Header Field with Incremental Indexing
                let idx = decode_hpack_int(block, &mut pos, 6)?;
                let name = if idx == 0 {
                    decode_hpack_str(block, &mut pos)?
                } else {
                    self.get_indexed(idx)?.0
                };
                let value = decode_hpack_str(block, &mut pos)?;
                self.insert_dynamic(name.clone(), value.clone());
                headers.push((name, value));
            } else if (b & 0x20) != 0 {
                // Dynamic Table Size Update
                let new_size = decode_hpack_int(block, &mut pos, 5)?;
                self.set_max_dynamic_size(new_size);
            } else {
                // Literal without Indexing (0x00) or Never Indexed (0x10)
                let idx = decode_hpack_int(block, &mut pos, 4)?;
                let name = if idx == 0 {
                    decode_hpack_str(block, &mut pos)?
                } else {
                    self.get_indexed(idx)?.0
                };
                let value = decode_hpack_str(block, &mut pos)?;
                headers.push((name, value));
            }
        }
        Ok(headers)
    }
}

fn encode_hpack_int(out: &mut Vec<u8>, prefix_byte: u8, prefix_bits: u8, value: usize) {
    let max_prefix = (1usize << prefix_bits) - 1;
    if value < max_prefix {
        out.push(prefix_byte | (value as u8));
    } else {
        out.push(prefix_byte | (max_prefix as u8));
        let mut rem = value - max_prefix;
        while rem >= 128 {
            out.push(((rem & 0x7F) as u8) | 0x80);
            rem >>= 7;
        }
        out.push(rem as u8);
    }
}

fn decode_hpack_int(buf: &[u8], pos: &mut usize, prefix_bits: u8) -> NetResult<usize> {
    if *pos >= buf.len() {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "HPACK truncated integer",
        ));
    }
    let mask = ((1u16 << prefix_bits) - 1) as u8;
    let mut val = (buf[*pos] & mask) as usize;
    *pos += 1;
    if val < mask as usize {
        return Ok(val);
    }
    let mut shift = 0u32;
    loop {
        if *pos >= buf.len() {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "HPACK truncated varint",
            ));
        }
        let b = buf[*pos];
        *pos += 1;
        if shift >= 28 {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "HPACK integer overflow",
            ));
        }
        val += ((b & 0x7F) as usize) << shift;
        if (b & 0x80) == 0 {
            return Ok(val);
        }
        shift += 7;
    }
}

fn encode_hpack_str(out: &mut Vec<u8>, bytes: &[u8]) {
    encode_hpack_int(out, 0x00, 7, bytes.len());
    out.extend_from_slice(bytes);
}

fn decode_hpack_str(buf: &[u8], pos: &mut usize) -> NetResult<String> {
    if *pos >= buf.len() {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "HPACK truncated string",
        ));
    }
    let huffman = (buf[*pos] & 0x80) != 0;
    let len = decode_hpack_int(buf, pos, 7)?;
    if *pos + len > buf.len() {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "HPACK string exceeds header block length",
        ));
    }
    let raw = &buf[*pos..*pos + len];
    *pos += len;
    let decoded_bytes = if huffman {
        hpack_huffman_decode(raw)?
    } else {
        raw.to_vec()
    };
    String::from_utf8(decoded_bytes).map_err(|_| {
        NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "HPACK header string is not valid UTF-8",
        )
    })
}

/// Minimal RFC 7541 Appendix B Huffman decoder for interoperability with external HTTP/2 peers.
pub(crate) fn hpack_huffman_decode(input: &[u8]) -> NetResult<Vec<u8>> {
    // Full RFC 7541 Appendix B table for ASCII symbols (code, bit_len) covering 0..128.
    static TABLE: &[(u32, u8)] = &[
        (0x1ff8, 13),
        (0x7fffd8, 23),
        (0xfffffe2, 28),
        (0xfffffe3, 28),
        (0xfffffe4, 28),
        (0xfffffe5, 28),
        (0xfffffe6, 28),
        (0xfffffe7, 28),
        (0xfffffe8, 28),
        (0xffffea, 24),
        (0x3ffffffc, 30),
        (0xfffffe9, 28),
        (0xfffffea, 28),
        (0x3ffffffd, 30),
        (0xfffffeb, 28),
        (0xfffffec, 28),
        (0xfffffed, 28),
        (0xfffffee, 28),
        (0xfffffef, 28),
        (0xffffff0, 28),
        (0xffffff1, 28),
        (0xffffff2, 28),
        (0x3ffffffe, 30),
        (0xffffff3, 28),
        (0xffffff4, 28),
        (0xffffff5, 28),
        (0xffffff6, 28),
        (0xffffff7, 28),
        (0xffffff8, 28),
        (0xffffff9, 28),
        (0xffffffa, 28),
        (0xffffffb, 28),
        (0x14, 6),
        (0x3f8, 10),
        (0x3f9, 10),
        (0xffa, 12),
        (0x1ff9, 13),
        (0x15, 6),
        (0xf8, 8),
        (0x7fa, 11),
        (0x3fa, 10),
        (0x3fb, 10),
        (0xf9, 8),
        (0x7fb, 11),
        (0xfa, 8),
        (0x16, 6),
        (0x17, 6),
        (0x18, 6),
        (0x0, 5),
        (0x1, 5),
        (0x2, 5),
        (0x19, 6),
        (0x1a, 6),
        (0x1b, 6),
        (0x1c, 6),
        (0x1d, 6),
        (0x1e, 6),
        (0x1f, 6),
        (0x5c, 7),
        (0xfb, 8),
        (0x7ffc, 15),
        (0x20, 6),
        (0xffb, 12),
        (0x3fc, 10),
        (0x1ffa, 13),
        (0x21, 6),
        (0x5d, 7),
        (0x5e, 7),
        (0x5f, 7),
        (0x60, 7),
        (0x61, 7),
        (0x62, 7),
        (0x63, 7),
        (0x64, 7),
        (0x65, 7),
        (0x66, 7),
        (0x67, 7),
        (0x68, 7),
        (0x69, 7),
        (0x6a, 7),
        (0x6b, 7),
        (0x6c, 7),
        (0x6d, 7),
        (0x6e, 7),
        (0x6f, 7),
        (0x70, 7),
        (0x71, 7),
        (0x72, 7),
        (0xfc, 8),
        (0x73, 7),
        (0xfd, 8),
        (0x1ffb, 13),
        (0x7fff0, 19),
        (0x1ffc, 13),
        (0x3ffc, 14),
        (0x22, 6),
        (0x7ffd, 15),
        (0x3, 5),
        (0x23, 6),
        (0x4, 5),
        (0x24, 6),
        (0x5, 5),
        (0x25, 6),
        (0x26, 6),
        (0x27, 6),
        (0x6, 5),
        (0x74, 7),
        (0x75, 7),
        (0x28, 6),
        (0x29, 6),
        (0x2a, 6),
        (0x7, 5),
        (0x2b, 6),
        (0x76, 7),
        (0x2c, 6),
        (0x8, 5),
        (0x9, 5),
        (0x2d, 6),
        (0x77, 7),
        (0x78, 7),
        (0x79, 7),
        (0x7a, 7),
        (0x7b, 7),
        (0x7ffe, 15),
        (0x7fc, 11),
        (0x3ffd, 14),
        (0x1ffd, 13),
        (0xffffffc, 28),
    ];

    let mut out = Vec::with_capacity(input.len() * 2);
    let mut acc: u64 = 0;
    let mut bits: u8 = 0;
    for &byte in input {
        acc = (acc << 8) | (byte as u64);
        bits += 8;
        'outer: while bits >= 5 {
            for (sym, &(code, len)) in TABLE.iter().enumerate() {
                if len <= bits {
                    let shift = bits - len;
                    let candidate = ((acc >> shift) & ((1u64 << len) - 1)) as u32;
                    if candidate == code {
                        out.push(sym as u8);
                        bits -= len;
                        acc &= if bits == 0 { 0 } else { (1u64 << bits) - 1 };
                        continue 'outer;
                    }
                }
            }
            break;
        }
    }
    if bits > 7 || (bits > 0 && acc != ((1u64 << bits) - 1)) {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "invalid HPACK Huffman padding",
        ));
    }
    Ok(out)
}

/// Read one HTTP/2 frame cleanly from any `AsyncRead`.
async fn read_h2_frame<S: AsyncRead + Unpin>(
    stream: &mut S,
    max_frame_size: usize,
) -> NetResult<Option<Http2Frame>> {
    let mut hdr = [0u8; 9];
    let mut got = 0usize;
    while got < 9 {
        let n = stream
            .read(&mut hdr[got..])
            .await
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ReadError))?;
        if n == 0 {
            if got == 0 {
                return Ok(None);
            }
            return Err(NetworkError::new(
                NetworkErrorKind::UnexpectedEof,
                "unexpected EOF inside HTTP/2 frame header",
            ));
        }
        got += n;
    }
    let length = ((hdr[0] as usize) << 16) | ((hdr[1] as usize) << 8) | (hdr[2] as usize);
    let frame_type = hdr[3];
    let flags = hdr[4];
    let stream_id = u32::from_be_bytes([hdr[5], hdr[6], hdr[7], hdr[8]]) & 0x7FFF_FFFF;
    if length > max_frame_size {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            format!("HTTP/2 FRAME_SIZE_ERROR: frame length {length} exceeds max {max_frame_size}"),
        ));
    }
    let mut payload = vec![0u8; length];
    let mut pgot = 0usize;
    while pgot < length {
        let n = stream
            .read(&mut payload[pgot..])
            .await
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ReadError))?;
        if n == 0 {
            return Err(NetworkError::new(
                NetworkErrorKind::UnexpectedEof,
                "unexpected EOF inside HTTP/2 frame payload",
            ));
        }
        pgot += n;
    }
    let frame = Http2Frame {
        frame_type,
        flags,
        stream_id,
        payload,
    };
    frame.validate(max_frame_size)?;
    Ok(Some(frame))
}

/// Extract unpadded payload for `DATA` or `HEADERS` frames.
fn strip_h2_padding(frame: &Http2Frame) -> NetResult<&[u8]> {
    let mut slice = frame.payload.as_slice();
    let pad_len = if (frame.flags & FLAG_PADDED) != 0 {
        if slice.is_empty() {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "HTTP/2 padded frame missing pad length",
            ));
        }
        let p = slice[0] as usize;
        slice = &slice[1..];
        p
    } else {
        0
    };
    if frame.frame_type == FRAME_HEADERS && (frame.flags & FLAG_PRIORITY) != 0 {
        if slice.len() < 5 {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "HTTP/2 HEADERS PRIORITY fields truncated",
            ));
        }
        slice = &slice[5..];
    }
    if pad_len > slice.len() {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "HTTP/2 padding exceeds frame payload",
        ));
    }
    Ok(&slice[..slice.len() - pad_len])
}

/// Outcome of attempting an HTTPS HTTP/2 connection with ALPN negotiation.
pub enum Http2ConnectOutcome {
    Http2(Http2Client),
    /// Server negotiated `http/1.1` (or no ALPN) — caller can cleanly fall back to HTTP/1.1.
    FallbackHttp1(NetStream),
}

enum ClientCmd {
    Request {
        stream_id: u32,
        method: String,
        path: String,
        authority: String,
        scheme: String,
        headers: HttpHeaders,
        body: Vec<u8>,
        resp_tx: OneshotSender<NetResult<HttpResponse>>,
    },
    CancelStream(u32),
    Ping([u8; 8], OneshotSender<NetResult<[u8; 8]>>),
    GoAway,
}

struct PendingClientStream {
    status: Option<u16>,
    headers: HttpHeaders,
    body: Vec<u8>,
    header_block_buf: Vec<u8>,
    awaiting_continuation: bool,
    send_window: i64,
    pending_data: VecDeque<u8>,
    resp_tx: Option<OneshotSender<NetResult<HttpResponse>>>,
    started: Instant,
}

/// Multiplexed asynchronous HTTP/2 client sharing one connection across concurrent streams.
#[derive(Clone)]
pub struct Http2Client {
    cmd_tx: AsyncSender<ClientCmd>,
    next_stream_id: Arc<AtomicU32>,
    authority: String,
    scheme: String,
    closed: Arc<AtomicBool>,
}

impl Http2Client {
    /// Connect over TLS with ALPN `["h2", "http/1.1"]`.
    /// Returns `Http2ConnectOutcome::FallbackHttp1` if the server negotiates HTTP/1.1.
    pub async fn connect_tls(
        addr: SocketAddr,
        server_name: &str,
        mut tls_cfg: TlsClientConfig,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<Http2ConnectOutcome> {
        tls_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        let tcp = TcpConnection::connect_addr(addr, SocketConfig::default(), cancel).await?;
        let tls = AsyncTlsStream::connect_over_tcp(tcp, server_name, &tls_cfg, cancel).await?;
        let negotiated = tls.alpn_protocol();
        if negotiated.as_deref() != Some("h2") {
            return Ok(Http2ConnectOutcome::FallbackHttp1(NetStream::Tls(
                Box::new(tls),
            )));
        }
        let authority = if addr.port() == 443 {
            server_name.to_string()
        } else {
            format!("{server_name}:{}", addr.port())
        };
        let client = Self::from_stream(NetStream::Tls(Box::new(tls)), authority, "https").await?;
        Ok(Http2ConnectOutcome::Http2(client))
    }

    /// Connect cleartext HTTP/2 (`h2c`, prior knowledge).
    pub async fn connect_h2c(
        addr: SocketAddr,
        authority: &str,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<Self> {
        let tcp = TcpConnection::connect_addr(addr, SocketConfig::default(), cancel).await?;
        Self::from_stream(NetStream::Plain(tcp), authority.to_string(), "http").await
    }

    pub(crate) async fn from_stream(
        mut stream: NetStream,
        authority: String,
        scheme: &str,
    ) -> NetResult<Self> {
        // Send HTTP/2 client preface + initial SETTINGS.
        write_all_stream(&mut stream, HTTP2_PREFACE).await?;
        let init_settings = Http2Frame::settings(&[
            (0x2, 0),         // ENABLE_PUSH = 0
            (0x3, 128),       // MAX_CONCURRENT_STREAMS = 128
            (0x4, 1_048_576), // INITIAL_WINDOW_SIZE = 1 MiB
        ]);
        write_all_stream(&mut stream, &init_settings.encode()).await?;
        // Increase connection-level receive window as well.
        let conn_win = Http2Frame::window_update(0, 1_048_576 - DEFAULT_INITIAL_WINDOW_SIZE);
        write_all_stream(&mut stream, &conn_win.encode()).await?;
        let _ = stream.flush().await;

        let (cmd_tx, cmd_rx) = bounded::<ClientCmd>(256);
        let closed = Arc::new(AtomicBool::new(false));
        let closed_bg = Arc::clone(&closed);

        let _driver = global_runtime().spawn(async move {
            run_h2_client_driver(stream, cmd_rx, closed_bg).await;
        });

        Ok(Self {
            cmd_tx,
            next_stream_id: Arc::new(AtomicU32::new(1)),
            authority,
            scheme: scheme.to_string(),
            closed,
        })
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Send a multiplexed HTTP/2 request. Can be called concurrently from many tasks!
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        headers: HttpHeaders,
        body: Vec<u8>,
        timeout_dur: Option<Duration>,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<HttpResponse> {
        if self.is_closed() {
            return Err(NetworkError::new(
                NetworkErrorKind::BrokenPipe,
                "HTTP/2 connection is closed",
            ));
        }
        if !is_valid_http_token(method) {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("invalid HTTP/2 method: '{method}'"),
            ));
        }
        // Fail closed before allocating a stream / mutating HPACK state when the
        // caller already cancelled. Mid-flight cancel still goes through RST_STREAM.
        if let Some(tok) = cancel
            && tok.is_cancelled()
        {
            global_net_metrics()
                .cancelled_requests
                .fetch_add(1, Ordering::Relaxed);
            return Err(NetworkError::cancelled("http2_request"));
        }
        let stream_id = self.next_stream_id.fetch_add(2, Ordering::SeqCst);
        let (resp_tx, resp_rx) = oneshot();
        let cmd = ClientCmd::Request {
            stream_id,
            method: method.to_ascii_uppercase(),
            path: if path.is_empty() {
                "/".to_string()
            } else {
                path.to_string()
            },
            authority: self.authority.clone(),
            scheme: self.scheme.clone(),
            headers,
            body,
            resp_tx,
        };
        self.cmd_tx.send(cmd).await.map_err(|_| {
            NetworkError::new(NetworkErrorKind::BrokenPipe, "HTTP/2 client driver closed")
        })?;

        let res = run_with_timeout_and_cancel(
            async move {
                resp_rx.await.map_err(|_| {
                    NetworkError::new(
                        NetworkErrorKind::ConnectionReset,
                        "HTTP/2 stream aborted before response completed",
                    )
                })?
            },
            timeout_dur,
            NetworkErrorKind::ReadTimeout,
            cancel,
            "http2_request",
        )
        .await;

        if let Err(ref e) = res
            && (e.kind == NetworkErrorKind::Cancelled || e.kind == NetworkErrorKind::ReadTimeout)
        {
            let _ = self.cmd_tx.send(ClientCmd::CancelStream(stream_id)).await;
        }
        res
    }

    /// Send an HTTP/2 PING and await the peer's PING ACK.
    pub async fn ping(
        &self,
        payload: [u8; 8],
        timeout_dur: Option<Duration>,
    ) -> NetResult<[u8; 8]> {
        let (tx, rx) = oneshot();
        self.cmd_tx
            .send(ClientCmd::Ping(payload, tx))
            .await
            .map_err(|_| NetworkError::new(NetworkErrorKind::BrokenPipe, "HTTP/2 driver closed"))?;
        run_with_timeout_and_cancel(
            async move {
                rx.await.map_err(|_| {
                    NetworkError::new(NetworkErrorKind::ConnectionReset, "HTTP/2 PING dropped")
                })?
            },
            timeout_dur,
            NetworkErrorKind::ReadTimeout,
            None,
            "http2_ping",
        )
        .await
    }

    /// Send graceful `GOAWAY(NO_ERROR)` and shut down the HTTP/2 connection.
    pub async fn shutdown(&self) {
        self.closed.store(true, Ordering::Release);
        let _ = self.cmd_tx.send(ClientCmd::GoAway).await;
    }
}

/// Polls either inbound stream bytes OR an outbound client command without starving either direction.
enum DriverEvent {
    Cmd(Option<ClientCmd>),
    Read(std::io::Result<usize>),
}

struct PollDriverEvent<'a> {
    stream: &'a mut NetStream,
    read_buf: &'a mut [u8],
    cmd_rx: &'a AsyncReceiver<ClientCmd>,
    cmd_fut: Pin<Box<dyn Future<Output = Option<ClientCmd>> + Send + 'a>>,
}

impl<'a> PollDriverEvent<'a> {
    fn new(
        stream: &'a mut NetStream,
        read_buf: &'a mut [u8],
        cmd_rx: &'a AsyncReceiver<ClientCmd>,
    ) -> Self {
        let cmd_fut = Box::pin(async move { cmd_rx.recv().await });
        Self {
            stream,
            read_buf,
            cmd_rx,
            cmd_fut,
        }
    }
}

impl Future for PollDriverEvent<'_> {
    type Output = DriverEvent;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        let _ = this.cmd_rx;
        // Prioritize outbound commands first so concurrent callers never wait behind idle reads.
        if let Poll::Ready(cmd) = this.cmd_fut.as_mut().poll(cx) {
            return Poll::Ready(DriverEvent::Cmd(cmd));
        }
        if let Poll::Ready(res) = Pin::new(&mut *this.stream).poll_read(cx, this.read_buf) {
            return Poll::Ready(DriverEvent::Read(res));
        }
        Poll::Pending
    }
}

async fn run_h2_client_driver(
    mut stream: NetStream,
    cmd_rx: AsyncReceiver<ClientCmd>,
    closed: Arc<AtomicBool>,
) {
    let mut encoder = HpackCodec::new(4096);
    let mut decoder = HpackCodec::new(4096);
    let mut streams: HashMap<u32, PendingClientStream> = HashMap::new();
    // Header-block fragments for streams that were reset/cancelled locally before
    // the peer's in-flight HEADERS/CONTINUATION arrived. We must still feed them
    // through the HPACK decoder (RFC 9113 §4.3) to keep compression state synced.
    let mut orphan_header_blocks: HashMap<u32, Vec<u8>> = HashMap::new();
    // CancelStream that raced ahead of its Request: skip encoding that request.
    let mut pending_cancels: HashMap<u32, ()> = HashMap::new();
    let mut pending_pings: VecDeque<OneshotSender<NetResult<[u8; 8]>>> = VecDeque::new();
    let mut peer_max_frame_size = DEFAULT_MAX_FRAME_SIZE;
    let mut peer_initial_window = DEFAULT_INITIAL_WINDOW_SIZE as i64;
    let mut conn_send_window = DEFAULT_INITIAL_WINDOW_SIZE as i64;
    let mut rx_buf = Vec::<u8>::with_capacity(32_768);
    let mut tmp = [0u8; 16_384];

    'driver: loop {
        // First parse any complete frames already sitting in `rx_buf`.
        loop {
            match try_pop_frame(&mut rx_buf, DEFAULT_MAX_FRAME_SIZE.max(peer_max_frame_size)) {
                Ok(Some(frame)) => {
                    if let Err(err) = handle_client_inbound_frame(
                        frame,
                        &mut stream,
                        &mut decoder,
                        &mut streams,
                        &mut orphan_header_blocks,
                        &mut pending_pings,
                        &mut peer_max_frame_size,
                        &mut peer_initial_window,
                        &mut conn_send_window,
                    )
                    .await
                    {
                        fail_all_client_streams(&mut streams, &err);
                        let _ = write_all_stream(
                            &mut stream,
                            &Http2Frame::goaway(0, H2_PROTOCOL_ERROR, err.message.as_bytes())
                                .encode(),
                        )
                        .await;
                        break 'driver;
                    }
                    // Try flushing any flow-control-blocked DATA frames now that windows may have opened.
                    if flush_pending_client_data(
                        &mut stream,
                        &mut streams,
                        &mut conn_send_window,
                        peer_max_frame_size,
                    )
                    .await
                    .is_err()
                    {
                        break 'driver;
                    }
                }
                Ok(None) => break,
                Err(err) => {
                    fail_all_client_streams(&mut streams, &err);
                    let _ = write_all_stream(
                        &mut stream,
                        &Http2Frame::goaway(0, H2_PROTOCOL_ERROR, err.message.as_bytes()).encode(),
                    )
                    .await;
                    break 'driver;
                }
            }
        }

        // Wait for either an outbound command or inbound socket bytes.
        let ev = PollDriverEvent::new(&mut stream, &mut tmp, &cmd_rx).await;
        match ev {
            DriverEvent::Cmd(Some(ClientCmd::Request {
                stream_id,
                method,
                path,
                authority,
                scheme,
                headers,
                body,
                resp_tx,
            })) => {
                // Cancel raced ahead of this Request: do not encode/send (avoids
                // mutating the HPACK encoder for a stream that will never exist).
                if pending_cancels.remove(&stream_id).is_some() {
                    let _ = resp_tx.send(Err(NetworkError::cancelled("http2_stream")));
                    continue;
                }
                let mut hpack_headers = vec![
                    (":method".to_string(), method),
                    (":path".to_string(), path),
                    (":scheme".to_string(), scheme),
                    (":authority".to_string(), authority),
                ];
                for (k, v) in headers.iter() {
                    let lk = k.to_ascii_lowercase();
                    if matches!(
                        lk.as_str(),
                        "connection" | "keep-alive" | "transfer-encoding" | "upgrade" | "host"
                    ) {
                        continue;
                    }
                    hpack_headers.push((lk, v.to_string()));
                }
                let encoded = encoder.encode(&hpack_headers);
                let end_stream = body.is_empty();
                let flags = FLAG_END_HEADERS | if end_stream { FLAG_END_STREAM } else { 0 };
                let hdr_frame = Http2Frame::new(FRAME_HEADERS, flags, stream_id, encoded);
                if let Err(e) = write_all_stream(&mut stream, &hdr_frame.encode()).await {
                    let _ = resp_tx.send(Err(e));
                    break 'driver;
                }
                let mut st = PendingClientStream {
                    status: None,
                    headers: HttpHeaders::new(),
                    body: Vec::new(),
                    header_block_buf: Vec::new(),
                    awaiting_continuation: false,
                    send_window: peer_initial_window,
                    pending_data: VecDeque::from(body),
                    resp_tx: Some(resp_tx),
                    started: Instant::now(),
                };
                if !end_stream {
                    // Send as much as current flow-control window permits.
                    let send_ok = send_stream_data_windowed(
                        &mut stream,
                        stream_id,
                        &mut st,
                        &mut conn_send_window,
                        peer_max_frame_size,
                    )
                    .await;
                    if let Err(e) = send_ok {
                        if let Some(tx) = st.resp_tx.take() {
                            let _ = tx.send(Err(e));
                        }
                        break 'driver;
                    }
                }
                let _ = stream.flush().await;
                streams.insert(stream_id, st);
            }
            DriverEvent::Cmd(Some(ClientCmd::CancelStream(sid))) => {
                if let Some(mut st) = streams.remove(&sid) {
                    if let Some(tx) = st.resp_tx.take() {
                        let _ = tx.send(Err(NetworkError::cancelled("http2_stream")));
                    }
                    let _ = write_all_stream(
                        &mut stream,
                        &Http2Frame::rst_stream(sid, H2_CANCEL).encode(),
                    )
                    .await;
                    let _ = stream.flush().await;
                } else {
                    // Request not registered yet — remember so we skip HPACK encode.
                    pending_cancels.insert(sid, ());
                }
            }
            DriverEvent::Cmd(Some(ClientCmd::Ping(data, tx))) => {
                pending_pings.push_back(tx);
                if write_all_stream(&mut stream, &Http2Frame::ping(data, false).encode())
                    .await
                    .is_err()
                {
                    break 'driver;
                }
                let _ = stream.flush().await;
            }
            DriverEvent::Cmd(Some(ClientCmd::GoAway)) | DriverEvent::Cmd(None) => {
                let _ = write_all_stream(
                    &mut stream,
                    &Http2Frame::goaway(0, H2_NO_ERROR, b"").encode(),
                )
                .await;
                let _ = stream.shutdown_graceful().await;
                break 'driver;
            }
            DriverEvent::Read(Ok(0)) => {
                let err = NetworkError::new(
                    NetworkErrorKind::UnexpectedEof,
                    "HTTP/2 peer closed connection",
                );
                fail_all_client_streams(&mut streams, &err);
                break 'driver;
            }
            DriverEvent::Read(Ok(n)) => {
                rx_buf.extend_from_slice(&tmp[..n]);
            }
            DriverEvent::Read(Err(e)) => {
                let err = NetworkError::from_io(e, NetworkErrorKind::ReadError);
                fail_all_client_streams(&mut streams, &err);
                break 'driver;
            }
        }
    }

    closed.store(true, Ordering::Release);
    for tx in pending_pings {
        let _ = tx.send(Err(NetworkError::new(
            NetworkErrorKind::ConnectionReset,
            "HTTP/2 connection closed before PING ACK",
        )));
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_client_inbound_frame(
    frame: Http2Frame,
    stream: &mut NetStream,
    decoder: &mut HpackCodec,
    streams: &mut HashMap<u32, PendingClientStream>,
    orphan_header_blocks: &mut HashMap<u32, Vec<u8>>,
    pending_pings: &mut VecDeque<OneshotSender<NetResult<[u8; 8]>>>,
    peer_max_frame_size: &mut usize,
    peer_initial_window: &mut i64,
    conn_send_window: &mut i64,
) -> NetResult<()> {
    match frame.frame_type {
        FRAME_SETTINGS => {
            if (frame.flags & FLAG_ACK) == 0 {
                for chunk in frame.payload.as_chunks::<6>().0 {
                    let id = u16::from_be_bytes([chunk[0], chunk[1]]);
                    let val = u32::from_be_bytes([chunk[2], chunk[3], chunk[4], chunk[5]]);
                    match id {
                        0x4 => {
                            let delta = val as i64 - *peer_initial_window;
                            *peer_initial_window = val as i64;
                            for st in streams.values_mut() {
                                st.send_window += delta;
                            }
                        }
                        0x5 => {
                            if (DEFAULT_MAX_FRAME_SIZE..=MAX_ALLOWED_FRAME_SIZE)
                                .contains(&(val as usize))
                            {
                                *peer_max_frame_size = val as usize;
                            } else {
                                return Err(NetworkError::new(
                                    NetworkErrorKind::HttpProtocolError,
                                    "invalid peer SETTINGS_MAX_FRAME_SIZE",
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                write_all_stream(stream, &Http2Frame::settings_ack().encode()).await?;
                let _ = stream.flush().await;
            }
        }
        FRAME_PING => {
            let mut data = [0u8; 8];
            data.copy_from_slice(&frame.payload);
            if (frame.flags & FLAG_ACK) != 0 {
                if let Some(tx) = pending_pings.pop_front() {
                    let _ = tx.send(Ok(data));
                }
            } else {
                write_all_stream(stream, &Http2Frame::ping(data, true).encode()).await?;
                let _ = stream.flush().await;
            }
        }
        FRAME_WINDOW_UPDATE => {
            let inc = u32::from_be_bytes([
                frame.payload[0],
                frame.payload[1],
                frame.payload[2],
                frame.payload[3],
            ]) & 0x7FFF_FFFF;
            if frame.stream_id == 0 {
                *conn_send_window += inc as i64;
                if *conn_send_window > 0x7FFF_FFFF {
                    return Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        "HTTP/2 FLOW_CONTROL_ERROR: connection window overflow",
                    ));
                }
            } else if let Some(st) = streams.get_mut(&frame.stream_id) {
                st.send_window += inc as i64;
                if st.send_window > 0x7FFF_FFFF {
                    return Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        "HTTP/2 FLOW_CONTROL_ERROR: stream window overflow",
                    ));
                }
            }
        }
        FRAME_HEADERS | FRAME_CONTINUATION => {
            let end_headers = (frame.flags & FLAG_END_HEADERS) != 0;
            let end_stream =
                frame.frame_type == FRAME_HEADERS && (frame.flags & FLAG_END_STREAM) != 0;
            let frag = if frame.frame_type == FRAME_HEADERS {
                strip_h2_padding(&frame)?
            } else {
                frame.payload.as_slice()
            };
            if let Some(st) = streams.get_mut(&frame.stream_id) {
                st.header_block_buf.extend_from_slice(frag);
                st.awaiting_continuation = !end_headers;
                if end_headers {
                    let block = std::mem::take(&mut st.header_block_buf);
                    let decoded = decoder.decode(&block)?;
                    for (k, v) in decoded {
                        if k == ":status" {
                            let code: u16 = v.parse().map_err(|_| {
                                NetworkError::new(
                                    NetworkErrorKind::HttpProtocolError,
                                    format!("invalid HTTP/2 :status '{v}'"),
                                )
                            })?;
                            st.status = Some(code);
                        } else if !k.starts_with(':') {
                            st.headers.append(k, v)?;
                        }
                    }
                }
                if end_stream
                    && !st.awaiting_continuation
                    && let Some(done_st) = streams.remove(&frame.stream_id)
                {
                    complete_client_stream(done_st);
                }
            } else {
                // Stream already gone (local RST / completed): still consume the
                // header block so the connection HPACK decoder stays in sync with
                // the peer encoder (RFC 9113 §4.3 / RFC 7541).
                let buf = orphan_header_blocks.entry(frame.stream_id).or_default();
                buf.extend_from_slice(frag);
                if end_headers {
                    let block = orphan_header_blocks
                        .remove(&frame.stream_id)
                        .unwrap_or_default();
                    let _ = decoder.decode(&block)?;
                }
            }
        }
        FRAME_DATA => {
            let data = strip_h2_padding(&frame)?;
            let flow_len = frame.payload.len() as u32;
            if flow_len > 0 {
                // Replenish connection & stream receive windows proactively.
                write_all_stream(stream, &Http2Frame::window_update(0, flow_len).encode()).await?;
                write_all_stream(
                    stream,
                    &Http2Frame::window_update(frame.stream_id, flow_len).encode(),
                )
                .await?;
                let _ = stream.flush().await;
            }
            if let Some(st) = streams.get_mut(&frame.stream_id) {
                st.body.extend_from_slice(data);
                if (frame.flags & FLAG_END_STREAM) != 0
                    && let Some(done_st) = streams.remove(&frame.stream_id)
                {
                    complete_client_stream(done_st);
                }
            }
        }
        FRAME_RST_STREAM => {
            let code = u32::from_be_bytes([
                frame.payload[0],
                frame.payload[1],
                frame.payload[2],
                frame.payload[3],
            ]);
            orphan_header_blocks.remove(&frame.stream_id);
            if let Some(mut st) = streams.remove(&frame.stream_id)
                && let Some(tx) = st.resp_tx.take()
            {
                let kind = if code == H2_CANCEL {
                    NetworkErrorKind::Cancelled
                } else {
                    NetworkErrorKind::HttpProtocolError
                };
                let _ = tx.send(Err(NetworkError::new(
                    kind,
                    format!(
                        "HTTP/2 stream {} reset by peer (code {code})",
                        frame.stream_id
                    ),
                )));
            }
        }
        FRAME_GOAWAY => {
            let last_sid = u32::from_be_bytes([
                frame.payload[0],
                frame.payload[1],
                frame.payload[2],
                frame.payload[3],
            ]) & 0x7FFF_FFFF;
            let err_code = u32::from_be_bytes([
                frame.payload[4],
                frame.payload[5],
                frame.payload[6],
                frame.payload[7],
            ]);
            let aborted: Vec<u32> = streams
                .keys()
                .copied()
                .filter(|&sid| sid > last_sid || err_code != H2_NO_ERROR)
                .collect();
            for sid in aborted {
                if let Some(mut st) = streams.remove(&sid)
                    && let Some(tx) = st.resp_tx.take()
                {
                    let _ = tx.send(Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        format!("HTTP/2 peer sent GOAWAY (error code {err_code})"),
                    )));
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn complete_client_stream(mut st: PendingClientStream) {
    let status = st.status.unwrap_or(200);
    let elapsed_us = st.started.elapsed().as_micros() as u64;
    let metrics = global_net_metrics();
    metrics.record_http_status(status);
    metrics.record_trace(
        NetTraceCategory::Http2,
        "stream_complete",
        "",
        elapsed_us,
        &status.to_string(),
    );
    if let Some(tx) = st.resp_tx.take() {
        let _ = tx.send(Ok(HttpResponse {
            status,
            reason: default_reason_phrase(status).to_string(),
            version: "HTTP/2".to_string(),
            headers: st.headers,
            body: st.body,
            final_url: String::new(),
            redirect_count: 0,
            duration_us: elapsed_us,
        }));
    }
}

fn fail_all_client_streams(streams: &mut HashMap<u32, PendingClientStream>, err: &NetworkError) {
    for (_, mut st) in streams.drain() {
        if let Some(tx) = st.resp_tx.take() {
            let _ = tx.send(Err(err.clone()));
        }
    }
}

async fn send_stream_data_windowed(
    stream: &mut NetStream,
    stream_id: u32,
    st: &mut PendingClientStream,
    conn_send_window: &mut i64,
    max_frame_size: usize,
) -> NetResult<()> {
    while !st.pending_data.is_empty() {
        let avail = (*conn_send_window).min(st.send_window);
        if avail <= 0 {
            break;
        }
        let n = (avail as usize)
            .min(max_frame_size)
            .min(st.pending_data.len());
        let chunk: Vec<u8> = st.pending_data.drain(..n).collect();
        *conn_send_window -= n as i64;
        st.send_window -= n as i64;
        let flags = if st.pending_data.is_empty() {
            FLAG_END_STREAM
        } else {
            0
        };
        let frame = Http2Frame::new(FRAME_DATA, flags, stream_id, chunk);
        write_all_stream(stream, &frame.encode()).await?;
    }
    Ok(())
}

async fn flush_pending_client_data(
    stream: &mut NetStream,
    streams: &mut HashMap<u32, PendingClientStream>,
    conn_send_window: &mut i64,
    max_frame_size: usize,
) -> NetResult<()> {
    let ids: Vec<u32> = streams
        .iter()
        .filter(|(_, s)| !s.pending_data.is_empty())
        .map(|(&id, _)| id)
        .collect();
    for id in ids {
        if let Some(st) = streams.get_mut(&id) {
            send_stream_data_windowed(stream, id, st, conn_send_window, max_frame_size).await?;
        }
    }
    let _ = stream.flush().await;
    Ok(())
}

fn try_pop_frame(buf: &mut Vec<u8>, max_frame_size: usize) -> NetResult<Option<Http2Frame>> {
    if buf.len() < 9 {
        return Ok(None);
    }
    let len = ((buf[0] as usize) << 16) | ((buf[1] as usize) << 8) | (buf[2] as usize);
    if len > max_frame_size {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            format!("HTTP/2 FRAME_SIZE_ERROR: {len} > {max_frame_size}"),
        ));
    }
    if buf.len() < 9 + len {
        return Ok(None);
    }
    let frame_type = buf[3];
    let flags = buf[4];
    let stream_id = u32::from_be_bytes([buf[5], buf[6], buf[7], buf[8]]) & 0x7FFF_FFFF;
    let payload = buf[9..9 + len].to_vec();
    buf.drain(..9 + len);
    let frame = Http2Frame {
        frame_type,
        flags,
        stream_id,
        payload,
    };
    frame.validate(max_frame_size)?;
    Ok(Some(frame))
}

// ============================================================================
// Async HTTP/2 Server (`h2` over TLS ALPN and `h2c`)
// ============================================================================

enum H2ServerListener {
    Plain(TcpServer),
    Tls(AsyncTlsListener),
}

/// First-class multiplexed asynchronous HTTP/2 server.
pub struct Http2Server {
    listener: H2ServerListener,
    router: Arc<HttpRouter>,
    shutdown: AsyncCancellationToken,
    stopped: AtomicBool,
}

impl Http2Server {
    pub fn bind_h2c(addr: SocketAddr, router: HttpRouter) -> NetResult<Self> {
        let tcp = TcpServer::bind(addr, SocketConfig::default(), 1024)?;
        let shutdown = tcp.shutdown_token();
        Ok(Self {
            listener: H2ServerListener::Plain(tcp),
            router: Arc::new(router),
            shutdown,
            stopped: AtomicBool::new(false),
        })
    }

    pub fn bind_tls(
        addr: SocketAddr,
        mut tls_cfg: TlsServerConfig,
        router: HttpRouter,
    ) -> NetResult<Self> {
        if !tls_cfg.alpn_protocols.iter().any(|p| p == b"h2") {
            tls_cfg.alpn_protocols.insert(0, b"h2".to_vec());
        }
        let tls = AsyncTlsListener::bind(addr, SocketConfig::default(), 1024, &tls_cfg)?;
        let shutdown = tls.shutdown_token();
        Ok(Self {
            listener: H2ServerListener::Tls(tls),
            router: Arc::new(router),
            shutdown,
            stopped: AtomicBool::new(false),
        })
    }

    pub fn local_addr(&self) -> NetResult<SocketAddr> {
        match &self.listener {
            H2ServerListener::Plain(t) => t.local_addr(),
            H2ServerListener::Tls(t) => t.local_addr(),
        }
    }

    pub fn initiate_shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        match &self.listener {
            H2ServerListener::Plain(t) => t.initiate_shutdown(),
            H2ServerListener::Tls(t) => t.initiate_shutdown(),
        }
    }

    pub async fn run(&self) -> NetResult<()> {
        while !self.stopped.load(Ordering::Acquire) && !self.shutdown.is_cancelled() {
            let accepted: NetResult<(NetStream, SocketAddr)> = match &self.listener {
                H2ServerListener::Plain(t) => t
                    .accept(None, Some(&self.shutdown))
                    .await
                    .map(|(c, p)| (NetStream::Plain(c), p)),
                H2ServerListener::Tls(t) => t
                    .accept(None, Some(&self.shutdown))
                    .await
                    .map(|(c, p)| (NetStream::Tls(Box::new(c)), p)),
            };
            match accepted {
                Ok((stream, peer)) => {
                    let router = Arc::clone(&self.router);
                    let shutdown = self.shutdown.clone();
                    drop(global_runtime().spawn(async move {
                        let _ = serve_h2_connection(stream, peer, router, shutdown).await;
                    }));
                }
                Err(e) if e.kind == NetworkErrorKind::Cancelled => break,
                Err(_) => continue,
            }
        }
        Ok(())
    }
}

struct ServerInFlightStream {
    method: String,
    path: String,
    query: Option<String>,
    headers: HttpHeaders,
    body: Vec<u8>,
    header_block: Vec<u8>,
    headers_done: bool,
}

enum ServerOutMsg {
    Response { stream_id: u32, resp: HttpResponse },
}

enum ServerEvent {
    Out(Option<ServerOutMsg>),
    Read(std::io::Result<usize>),
}

struct PollServerEvent<'a> {
    stream: &'a mut NetStream,
    read_buf: &'a mut [u8],
    out_fut: Pin<Box<dyn Future<Output = Option<ServerOutMsg>> + Send + 'a>>,
}

impl Future for PollServerEvent<'_> {
    type Output = ServerEvent;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = &mut *self;
        if let Poll::Ready(msg) = this.out_fut.as_mut().poll(cx) {
            return Poll::Ready(ServerEvent::Out(msg));
        }
        if let Poll::Ready(res) = Pin::new(&mut *this.stream).poll_read(cx, this.read_buf) {
            return Poll::Ready(ServerEvent::Read(res));
        }
        Poll::Pending
    }
}

struct OutboundStreamData {
    remaining: VecDeque<u8>,
    send_window: i64,
}

pub(crate) async fn serve_h2_connection(
    mut stream: NetStream,
    peer: SocketAddr,
    router: Arc<HttpRouter>,
    shutdown: AsyncCancellationToken,
) -> NetResult<()> {
    // Verify 24-byte HTTP/2 client connection preface.
    let mut preface = [0u8; 24];
    let mut got = 0usize;
    while got < 24 {
        let n = stream
            .read(&mut preface[got..])
            .await
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ReadError))?;
        if n == 0 {
            return Ok(());
        }
        got += n;
    }
    if &preface != HTTP2_PREFACE {
        let _ = write_all_stream(
            &mut stream,
            &Http2Frame::goaway(0, H2_PROTOCOL_ERROR, b"invalid preface").encode(),
        )
        .await;
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "invalid HTTP/2 connection preface",
        ));
    }

    // Send server SETTINGS + connection WINDOW_UPDATE.
    let srv_settings = Http2Frame::settings(&[
        (0x3, 128),       // MAX_CONCURRENT_STREAMS
        (0x4, 1_048_576), // INITIAL_WINDOW_SIZE
    ]);
    write_all_stream(&mut stream, &srv_settings.encode()).await?;
    write_all_stream(
        &mut stream,
        &Http2Frame::window_update(0, 1_048_576 - DEFAULT_INITIAL_WINDOW_SIZE).encode(),
    )
    .await?;
    let _ = stream.flush().await;

    let (out_tx, out_rx) = bounded::<ServerOutMsg>(256);
    let mut encoder = HpackCodec::new(4096);
    let mut decoder = HpackCodec::new(4096);
    let mut in_streams: HashMap<u32, ServerInFlightStream> = HashMap::new();
    let mut out_data: HashMap<u32, OutboundStreamData> = HashMap::new();
    let mut cancelled_streams: HashMap<u32, ()> = HashMap::new();
    let mut peer_max_frame_size = DEFAULT_MAX_FRAME_SIZE;
    let mut peer_initial_window = DEFAULT_INITIAL_WINDOW_SIZE as i64;
    let mut conn_send_window = DEFAULT_INITIAL_WINDOW_SIZE as i64;
    let mut last_stream_id = 0u32;
    let mut rx_buf = Vec::<u8>::with_capacity(32_768);
    let mut tmp = [0u8; 16_384];

    loop {
        if shutdown.is_cancelled() {
            let _ = write_all_stream(
                &mut stream,
                &Http2Frame::goaway(last_stream_id, H2_NO_ERROR, b"shutdown").encode(),
            )
            .await;
            break;
        }

        // Parse any buffered frames.
        loop {
            match try_pop_frame(&mut rx_buf, DEFAULT_MAX_FRAME_SIZE.max(peer_max_frame_size)) {
                Ok(Some(frame)) => match frame.frame_type {
                    FRAME_SETTINGS => {
                        if (frame.flags & FLAG_ACK) == 0 {
                            for chunk in frame.payload.as_chunks::<6>().0 {
                                let id = u16::from_be_bytes([chunk[0], chunk[1]]);
                                let val =
                                    u32::from_be_bytes([chunk[2], chunk[3], chunk[4], chunk[5]]);
                                match id {
                                    0x4 => {
                                        let delta = val as i64 - peer_initial_window;
                                        peer_initial_window = val as i64;
                                        for od in out_data.values_mut() {
                                            od.send_window += delta;
                                        }
                                    }
                                    0x5 if (DEFAULT_MAX_FRAME_SIZE..=MAX_ALLOWED_FRAME_SIZE)
                                        .contains(&(val as usize)) =>
                                    {
                                        peer_max_frame_size = val as usize;
                                    }
                                    _ => {}
                                }
                            }
                            write_all_stream(&mut stream, &Http2Frame::settings_ack().encode())
                                .await?;
                            let _ = stream.flush().await;
                        }
                    }
                    FRAME_PING => {
                        if (frame.flags & FLAG_ACK) == 0 {
                            let mut data = [0u8; 8];
                            data.copy_from_slice(&frame.payload);
                            write_all_stream(&mut stream, &Http2Frame::ping(data, true).encode())
                                .await?;
                            let _ = stream.flush().await;
                        }
                    }
                    FRAME_WINDOW_UPDATE => {
                        let inc = u32::from_be_bytes([
                            frame.payload[0],
                            frame.payload[1],
                            frame.payload[2],
                            frame.payload[3],
                        ]) & 0x7FFF_FFFF;
                        if frame.stream_id == 0 {
                            conn_send_window += inc as i64;
                        } else if let Some(od) = out_data.get_mut(&frame.stream_id) {
                            od.send_window += inc as i64;
                        }
                        flush_server_out_data(
                            &mut stream,
                            &mut out_data,
                            &mut conn_send_window,
                            peer_max_frame_size,
                        )
                        .await?;
                    }
                    FRAME_RST_STREAM => {
                        in_streams.remove(&frame.stream_id);
                        out_data.remove(&frame.stream_id);
                        cancelled_streams.insert(frame.stream_id, ());
                    }
                    FRAME_GOAWAY => {
                        let _ = stream.shutdown_graceful().await;
                        return Ok(());
                    }
                    FRAME_HEADERS | FRAME_CONTINUATION => {
                        let sid = frame.stream_id;
                        if sid > last_stream_id {
                            last_stream_id = sid;
                        }
                        let end_headers = (frame.flags & FLAG_END_HEADERS) != 0;
                        let end_stream = frame.frame_type == FRAME_HEADERS
                            && (frame.flags & FLAG_END_STREAM) != 0;
                        let frag = if frame.frame_type == FRAME_HEADERS {
                            strip_h2_padding(&frame)?
                        } else {
                            frame.payload.as_slice()
                        };
                        let entry = in_streams
                            .entry(sid)
                            .or_insert_with(|| ServerInFlightStream {
                                method: String::new(),
                                path: String::new(),
                                query: None,
                                headers: HttpHeaders::new(),
                                body: Vec::new(),
                                header_block: Vec::new(),
                                headers_done: false,
                            });
                        entry.header_block.extend_from_slice(frag);
                        if end_headers {
                            let block = std::mem::take(&mut entry.header_block);
                            let decoded = decoder.decode(&block)?;
                            for (k, v) in decoded {
                                match k.as_str() {
                                    ":method" => entry.method = v,
                                    ":path" => {
                                        if let Some((p, q)) = v.split_once('?') {
                                            entry.path = p.to_string();
                                            entry.query = Some(q.to_string());
                                        } else {
                                            entry.path = v;
                                        }
                                    }
                                    ":scheme" | ":authority" => {
                                        if k == ":authority" {
                                            let _ = entry.headers.insert("host", v);
                                        }
                                    }
                                    _ if k.starts_with(':') => {
                                        return Err(NetworkError::new(
                                            NetworkErrorKind::HttpProtocolError,
                                            format!("invalid HTTP/2 pseudo-header '{k}'"),
                                        ));
                                    }
                                    _ => {
                                        if !is_valid_http_token(&k) || !is_valid_header_value(&v) {
                                            return Err(NetworkError::new(
                                                NetworkErrorKind::HttpProtocolError,
                                                format!("invalid HTTP/2 header '{k}'"),
                                            ));
                                        }
                                        entry.headers.append(k, v)?;
                                    }
                                }
                            }
                            if entry.method.is_empty() || entry.path.is_empty() {
                                return Err(NetworkError::new(
                                    NetworkErrorKind::HttpProtocolError,
                                    "HTTP/2 request missing :method or :path",
                                ));
                            }
                            entry.headers_done = true;
                        }
                        if end_stream
                            && in_streams.get(&sid).is_some_and(|s| s.headers_done)
                            && let Some(done) = in_streams.remove(&sid)
                        {
                            spawn_h2_route(sid, done, peer, Arc::clone(&router), out_tx.clone());
                        }
                    }
                    FRAME_DATA => {
                        let sid = frame.stream_id;
                        let data = strip_h2_padding(&frame)?;
                        let flow_len = frame.payload.len() as u32;
                        if flow_len > 0 {
                            write_all_stream(
                                &mut stream,
                                &Http2Frame::window_update(0, flow_len).encode(),
                            )
                            .await?;
                            write_all_stream(
                                &mut stream,
                                &Http2Frame::window_update(sid, flow_len).encode(),
                            )
                            .await?;
                            let _ = stream.flush().await;
                        }
                        if let Some(entry) = in_streams.get_mut(&sid) {
                            entry.body.extend_from_slice(data);
                            if (frame.flags & FLAG_END_STREAM) != 0
                                && let Some(done) = in_streams.remove(&sid)
                            {
                                spawn_h2_route(
                                    sid,
                                    done,
                                    peer,
                                    Arc::clone(&router),
                                    out_tx.clone(),
                                );
                            }
                        }
                    }
                    _ => {}
                },
                Ok(None) => break,
                Err(err) => {
                    let _ = write_all_stream(
                        &mut stream,
                        &Http2Frame::goaway(
                            last_stream_id,
                            H2_PROTOCOL_ERROR,
                            err.message.as_bytes(),
                        )
                        .encode(),
                    )
                    .await;
                    let _ = stream.shutdown_graceful().await;
                    return Err(err);
                }
            }
        }

        let ev = {
            let out_fut = Box::pin(async { out_rx.recv().await });
            PollServerEvent {
                stream: &mut stream,
                read_buf: &mut tmp,
                out_fut,
            }
            .await
        };

        match ev {
            ServerEvent::Out(Some(ServerOutMsg::Response { stream_id, resp })) => {
                if cancelled_streams.remove(&stream_id).is_some() {
                    continue;
                }
                let mut hpack_hdrs = vec![(":status".to_string(), resp.status.to_string())];
                for (k, v) in resp.headers.iter() {
                    let lk = k.to_ascii_lowercase();
                    if matches!(
                        lk.as_str(),
                        "connection" | "keep-alive" | "transfer-encoding" | "upgrade"
                    ) {
                        continue;
                    }
                    hpack_hdrs.push((lk, v.to_string()));
                }
                if resp.headers.get("content-length").is_none() {
                    hpack_hdrs.push(("content-length".to_string(), resp.body.len().to_string()));
                }
                let encoded = encoder.encode(&hpack_hdrs);
                let end_stream = resp.body.is_empty();
                let flags = FLAG_END_HEADERS | if end_stream { FLAG_END_STREAM } else { 0 };
                write_all_stream(
                    &mut stream,
                    &Http2Frame::new(FRAME_HEADERS, flags, stream_id, encoded).encode(),
                )
                .await?;
                if !end_stream {
                    out_data.insert(
                        stream_id,
                        OutboundStreamData {
                            remaining: VecDeque::from(resp.body),
                            send_window: peer_initial_window,
                        },
                    );
                    flush_server_out_data(
                        &mut stream,
                        &mut out_data,
                        &mut conn_send_window,
                        peer_max_frame_size,
                    )
                    .await?;
                }
                let _ = stream.flush().await;
            }
            ServerEvent::Out(None) | ServerEvent::Read(Ok(0)) => break,
            ServerEvent::Read(Ok(n)) => rx_buf.extend_from_slice(&tmp[..n]),
            ServerEvent::Read(Err(_)) => break,
        }
    }

    let _ = stream.shutdown_graceful().await;
    Ok(())
}

fn spawn_h2_route(
    stream_id: u32,
    st: ServerInFlightStream,
    peer: SocketAddr,
    router: Arc<HttpRouter>,
    out_tx: AsyncSender<ServerOutMsg>,
) {
    drop(global_runtime().spawn(async move {
        let resp = if let Some((handler, params)) = router.match_route(&st.method, &st.path) {
            let req = IncomingHttpRequest {
                method: st.method,
                path: st.path,
                query: st.query,
                version: "HTTP/2".to_string(),
                headers: st.headers,
                body: st.body,
                params,
                peer_addr: Some(peer),
            };
            handler(req).await
        } else {
            HttpResponse::text(404, "Not Found")
        };
        let _ = out_tx
            .send(ServerOutMsg::Response { stream_id, resp })
            .await;
    }));
}

async fn flush_server_out_data(
    stream: &mut NetStream,
    out_data: &mut HashMap<u32, OutboundStreamData>,
    conn_send_window: &mut i64,
    max_frame_size: usize,
) -> NetResult<()> {
    let mut finished = Vec::new();
    let ids: Vec<u32> = out_data.keys().copied().collect();
    for sid in ids {
        if let Some(od) = out_data.get_mut(&sid) {
            while !od.remaining.is_empty() {
                let avail = (*conn_send_window).min(od.send_window);
                if avail <= 0 {
                    break;
                }
                let n = (avail as usize).min(max_frame_size).min(od.remaining.len());
                let chunk: Vec<u8> = od.remaining.drain(..n).collect();
                *conn_send_window -= n as i64;
                od.send_window -= n as i64;
                let flags = if od.remaining.is_empty() {
                    FLAG_END_STREAM
                } else {
                    0
                };
                write_all_stream(
                    stream,
                    &Http2Frame::new(FRAME_DATA, flags, sid, chunk).encode(),
                )
                .await?;
            }
            if od.remaining.is_empty() {
                finished.push(sid);
            }
        }
    }
    for sid in finished {
        out_data.remove(&sid);
    }
    Ok(())
}

/// Convenience helper to execute a single HTTP/2 GET/POST against a parsed `https://` or `http://` URL.
pub async fn h2_request_url(
    method: &str,
    url_str: &str,
    body: Vec<u8>,
    tls_cfg: TlsClientConfig,
    timeout_dur: Option<Duration>,
    cancel: Option<&AsyncCancellationToken>,
) -> NetResult<HttpResponse> {
    let parsed = ParsedUrl::parse(url_str)?;
    let addrs = crate::net::dns::global_dns_resolver()
        .lookup_socket_addrs(&parsed.host, parsed.port, cancel)
        .await?;
    let addr = *addrs.first().ok_or_else(|| {
        NetworkError::new(
            NetworkErrorKind::ResolveFailed,
            format!("no addresses resolved for {}", parsed.host),
        )
    })?;

    let client = if parsed.is_tls() {
        match Http2Client::connect_tls(addr, &parsed.host, tls_cfg, cancel).await? {
            Http2ConnectOutcome::Http2(c) => c,
            Http2ConnectOutcome::FallbackHttp1(_) => {
                return Err(NetworkError::new(
                    NetworkErrorKind::HttpProtocolError,
                    "peer did not negotiate HTTP/2 via ALPN",
                ));
            }
        }
    } else {
        Http2Client::connect_h2c(addr, &parsed.host_header(), cancel).await?
    };

    let resp = client
        .request(
            method,
            &parsed.path_and_query(),
            HttpHeaders::new(),
            body,
            timeout_dur,
            cancel,
        )
        .await;
    client.shutdown().await;
    resp
}

#[allow(dead_code)]
async fn _unused_read_frame_guard<S: AsyncRead + Unpin>(
    s: &mut S,
) -> NetResult<Option<Http2Frame>> {
    read_h2_frame(s, DEFAULT_MAX_FRAME_SIZE).await
}
