//! Phase 21 HTTP/3 & QUIC Transport (RFC 9000 / RFC 9114 / RFC 9204 QPACK).
//!
//! Built directly on `quinn-proto` (Sans-I/O QUIC) + Phase 20 `UdpEndpoint` + Phase 20
//! timers — zero Tokio dependency, 100% native async reactor!

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::BytesMut;
use quinn_proto::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn_proto::{
    ClientConfig as QuinnClientConfig, Connection as QuinnConnection, ConnectionHandle,
    DatagramEvent, Dir, Endpoint, EndpointConfig, Event as QuinnEvent,
    ServerConfig as QuinnServerConfig, StreamEvent, StreamId,
};

use crate::async_rt::scope::AsyncCancellationToken;
use crate::async_rt::timer::sleep;
use crate::net::diagnostics::{NetTraceCategory, global_net_metrics};
use crate::net::dns::global_dns_resolver;
use crate::net::error::{NetResult, NetworkError, NetworkErrorKind};
use crate::net::http1::{
    HttpHeaders, HttpRequest, HttpResponse, HttpRouter, IncomingHttpRequest, ParsedUrl,
    default_reason_phrase,
};
use crate::net::tcp_udp::UdpEndpoint;
use crate::net::tls::{TlsClientConfig, TlsServerConfig};
use crate::net::transport::SocketConfig;

/// HTTP/3 frame types (RFC 9114 §7.2).
pub const H3_FRAME_DATA: u64 = 0x00;
pub const H3_FRAME_HEADERS: u64 = 0x01;
pub const H3_FRAME_CANCEL_PUSH: u64 = 0x03;
pub const H3_FRAME_SETTINGS: u64 = 0x04;
pub const H3_FRAME_PUSH_PROMISE: u64 = 0x05;
pub const H3_FRAME_GOAWAY: u64 = 0x07;
pub const H3_FRAME_MAX_PUSH_ID: u64 = 0x0d;

/// HTTP/3 unidirectional stream types (RFC 9114 §6.2 / RFC 9204 §4.2).
pub const H3_STREAM_CONTROL: u64 = 0x00;
pub const H3_STREAM_PUSH: u64 = 0x01;
pub const H3_STREAM_QPACK_ENCODER: u64 = 0x02;
pub const H3_STREAM_QPACK_DECODER: u64 = 0x03;

/// HTTP/3 SETTINGS identifiers (RFC 9114 §7.2.4 / RFC 9204 §5).
pub const H3_SETTINGS_QPACK_MAX_TABLE_CAPACITY: u64 = 0x01;
pub const H3_SETTINGS_MAX_FIELD_SECTION_SIZE: u64 = 0x06;
pub const H3_SETTINGS_QPACK_BLOCKED_STREAMS: u64 = 0x07;

/// HTTP/3 error codes (RFC 9114 §8.1) — subset used by this stack.
pub const H3_ERR_NO_ERROR: u64 = 0x100;
pub const H3_ERR_GENERAL_PROTOCOL_ERROR: u64 = 0x101;
pub const H3_ERR_INTERNAL_ERROR: u64 = 0x102;
pub const H3_ERR_STREAM_CREATION_ERROR: u64 = 0x103;
pub const H3_ERR_CLOSED_CRITICAL_STREAM: u64 = 0x104;
pub const H3_ERR_FRAME_UNEXPECTED: u64 = 0x105;
pub const H3_ERR_FRAME_ERROR: u64 = 0x106;
pub const H3_ERR_EXCESSIVE_LOAD: u64 = 0x107;
pub const H3_ERR_ID_ERROR: u64 = 0x108;
pub const H3_ERR_SETTINGS_ERROR: u64 = 0x109;
pub const H3_ERR_MISSING_SETTINGS: u64 = 0x10a;
pub const H3_ERR_REQUEST_REJECTED: u64 = 0x10b;
pub const H3_ERR_REQUEST_CANCELLED: u64 = 0x10c;
pub const H3_ERR_REQUEST_INCOMPLETE: u64 = 0x10d;
pub const H3_ERR_MESSAGE_ERROR: u64 = 0x10e;
pub const H3_ERR_CONNECT_ERROR: u64 = 0x10f;
pub const H3_ERR_VERSION_FALLBACK: u64 = 0x110;

/// ALPN protocol identifier for HTTP/3 (RFC 9114).
pub const H3_ALPN: &[u8] = b"h3";

/// This implementation uses **static-table-only QPACK** (RFC 9204 §4.5 with
/// Required Insert Count = 0). Dynamic table capacity is advertised as 0 via
/// `SETTINGS_QPACK_MAX_TABLE_CAPACITY` so peers must not emit dynamic references.
pub const H3_QPACK_STATIC_ONLY: bool = true;

/// QPACK Static Table (RFC 9204 Appendix A) — subset used for fast static indexing + full lookup.
const QPACK_STATIC_TABLE: &[(&str, &str)] = &[
    (":authority", ""),
    (":path", "/"),
    ("age", "0"),
    ("content-disposition", ""),
    ("content-length", "0"),
    ("cookie", ""),
    ("date", ""),
    ("etag", ""),
    ("if-modified-since", ""),
    ("if-none-match", ""),
    ("last-modified", ""),
    ("link", ""),
    ("location", ""),
    ("referer", ""),
    ("set-cookie", ""),
    (":method", "CONNECT"),
    (":method", "DELETE"),
    (":method", "GET"),
    (":method", "HEAD"),
    (":method", "OPTIONS"),
    (":method", "POST"),
    (":method", "PUT"),
    (":scheme", "http"),
    (":scheme", "https"),
    (":status", "103"),
    (":status", "200"),
    (":status", "304"),
    (":status", "404"),
    (":status", "503"),
    ("accept", "*/*"),
    ("accept", "application/dns-message"),
    ("accept-encoding", "gzip, deflate, br"),
    ("accept-ranges", "bytes"),
    ("access-control-allow-headers", "cache-control"),
    ("access-control-allow-headers", "content-type"),
    ("access-control-allow-origin", "*"),
    ("cache-control", "max-age=0"),
    ("cache-control", "max-age=2592000"),
    ("cache-control", "max-age=604800"),
    ("cache-control", "no-cache"),
    ("cache-control", "no-store"),
    ("cache-control", "public, max-age=31536000"),
    ("content-encoding", "br"),
    ("content-encoding", "gzip"),
    ("content-type", "application/dns-message"),
    ("content-type", "application/javascript"),
    ("content-type", "application/json"),
    ("content-type", "application/x-www-form-urlencoded"),
    ("content-type", "image/gif"),
    ("content-type", "image/jpeg"),
    ("content-type", "image/png"),
    ("content-type", "text/css"),
    ("content-type", "text/html; charset=utf-8"),
    ("content-type", "text/plain"),
    ("content-type", "text/plain;charset=utf-8"),
    ("range", "bytes=0-"),
    ("strict-transport-security", "max-age=31536000"),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains",
    ),
    (
        "strict-transport-security",
        "max-age=31536000; includesubdomains; preload",
    ),
    ("vary", "accept-encoding"),
    ("vary", "origin"),
    ("x-content-type-options", "nosniff"),
    ("x-xss-protection", "1; mode=block"),
    (":status", "100"),
    (":status", "204"),
    (":status", "206"),
    (":status", "302"),
    (":status", "400"),
    (":status", "403"),
    (":status", "421"),
    (":status", "425"),
    (":status", "500"),
    ("accept-language", ""),
    ("access-control-allow-credentials", "FALSE"),
    ("access-control-allow-credentials", "TRUE"),
    ("access-control-allow-headers", "*"),
    ("access-control-allow-methods", "get"),
    ("access-control-allow-methods", "get, post, options"),
    ("access-control-allow-methods", "options"),
    ("access-control-expose-headers", "content-length"),
    ("access-control-request-headers", "content-type"),
    ("access-control-request-method", "get"),
    ("access-control-request-method", "post"),
    ("alt-svc", "clear"),
    ("authorization", ""),
    (
        "content-security-policy",
        "script-src 'none'; object-src 'none'; base-uri 'none'",
    ),
    ("early-data", "1"),
    ("expect-ct", ""),
    ("forwarded", ""),
    ("if-range", ""),
    ("origin", ""),
    ("purpose", "prefetch"),
    ("server", ""),
    ("timing-allow-origin", "*"),
    ("upgrade-insecure-requests", "1"),
    ("user-agent", ""),
    ("x-forwarded-for", ""),
    ("x-frame-options", "deny"),
    ("x-frame-options", "sameorigin"),
];

/// Encode a QUIC variable-length integer (RFC 9000 §16).
pub fn encode_quic_varint(val: u64, out: &mut Vec<u8>) -> NetResult<()> {
    if val < 64 {
        out.push(val as u8);
    } else if val < 16_384 {
        let v = (val as u16) | 0x4000;
        out.extend_from_slice(&v.to_be_bytes());
    } else if val < 1_073_741_824 {
        let v = (val as u32) | 0x8000_0000;
        out.extend_from_slice(&v.to_be_bytes());
    } else if val < 4_611_686_018_427_387_904 {
        let v = val | 0xC000_0000_0000_0000;
        out.extend_from_slice(&v.to_be_bytes());
    } else {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "QUIC varint overflow",
        ));
    }
    Ok(())
}

/// Decode a QUIC variable-length integer. Returns `(value, bytes_consumed)`.
pub fn decode_quic_varint(buf: &[u8]) -> Option<(u64, usize)> {
    let &first = buf.first()?;
    let prefix = first >> 6;
    let len = 1usize << prefix;
    if buf.len() < len {
        return None;
    }
    let mut v = u64::from(first & 0x3F);
    for &b in &buf[1..len] {
        v = (v << 8) | u64::from(b);
    }
    Some((v, len))
}

/// Encode an HTTP/3 frame `(type, payload)`.
pub fn encode_h3_frame(frame_type: u64, payload: &[u8]) -> NetResult<Vec<u8>> {
    let mut out = Vec::with_capacity(16 + payload.len());
    encode_quic_varint(frame_type, &mut out)?;
    encode_quic_varint(payload.len() as u64, &mut out)?;
    out.extend_from_slice(payload);
    Ok(out)
}

/// Encode HTTP/3 SETTINGS for static-only QPACK interoperability.
///
/// Advertises `QPACK_MAX_TABLE_CAPACITY=0`, `QPACK_BLOCKED_STREAMS=0`, and a
/// generous `MAX_FIELD_SECTION_SIZE` so peers never rely on dynamic QPACK state.
pub fn encode_h3_settings_static_qpack() -> NetResult<Vec<u8>> {
    let mut payload = Vec::with_capacity(24);
    encode_quic_varint(H3_SETTINGS_QPACK_MAX_TABLE_CAPACITY, &mut payload)?;
    encode_quic_varint(0, &mut payload)?;
    encode_quic_varint(H3_SETTINGS_QPACK_BLOCKED_STREAMS, &mut payload)?;
    encode_quic_varint(0, &mut payload)?;
    encode_quic_varint(H3_SETTINGS_MAX_FIELD_SECTION_SIZE, &mut payload)?;
    encode_quic_varint(65_536, &mut payload)?;
    encode_h3_frame(H3_FRAME_SETTINGS, &payload)
}

/// Encode an HTTP/3 GOAWAY frame carrying the largest processed push/request id.
pub fn encode_h3_goaway(id: u64) -> NetResult<Vec<u8>> {
    let mut payload = Vec::with_capacity(8);
    encode_quic_varint(id, &mut payload)?;
    encode_h3_frame(H3_FRAME_GOAWAY, &payload)
}

/// Decode SETTINGS payload into `(id, value)` pairs.
pub fn decode_h3_settings(payload: &[u8]) -> NetResult<Vec<(u64, u64)>> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset < payload.len() {
        let Some((id, n1)) = decode_quic_varint(&payload[offset..]) else {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "truncated HTTP/3 SETTINGS identifier",
            ));
        };
        offset += n1;
        let Some((val, n2)) = decode_quic_varint(&payload[offset..]) else {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "truncated HTTP/3 SETTINGS value",
            ));
        };
        offset += n2;
        out.push((id, val));
    }
    Ok(out)
}

/// Decode next HTTP/3 frame from `buf`. Returns `Ok(Some((type, payload, consumed)))` or `Ok(None)` if incomplete.
pub fn decode_h3_frame(buf: &[u8]) -> NetResult<Option<(u64, Vec<u8>, usize)>> {
    let Some((ftype, n1)) = decode_quic_varint(buf) else {
        return Ok(None);
    };
    let Some((flen, n2)) = decode_quic_varint(&buf[n1..]) else {
        return Ok(None);
    };
    let total = n1 + n2 + (flen as usize);
    if buf.len() < total {
        return Ok(None);
    }
    let payload = buf[n1 + n2..total].to_vec();
    Ok(Some((ftype, payload, total)))
}

fn encode_qpack_prefixed_int(prefix_bits: u8, high_mask: u8, mut val: usize, out: &mut Vec<u8>) {
    let max_prefix = (1usize << prefix_bits) - 1;
    if val < max_prefix {
        out.push(high_mask | (val as u8));
        return;
    }
    out.push(high_mask | (max_prefix as u8));
    val -= max_prefix;
    while val >= 128 {
        out.push(((val & 0x7F) as u8) | 0x80);
        val >>= 7;
    }
    out.push(val as u8);
}

fn decode_qpack_prefixed_int(buf: &[u8], prefix_bits: u8) -> NetResult<(usize, usize)> {
    if buf.is_empty() {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "truncated QPACK integer",
        ));
    }
    let mask = if prefix_bits >= 8 {
        0xFFu8
    } else {
        (1u8 << prefix_bits) - 1
    };
    let mut val = usize::from(buf[0] & mask);
    if val < usize::from(mask) {
        return Ok((val, 1));
    }
    let mut m = 0usize;
    let mut idx = 1usize;
    loop {
        if idx >= buf.len() {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "truncated QPACK multi-byte integer",
            ));
        }
        let b = buf[idx];
        idx += 1;
        val = val.checked_add(usize::from(b & 0x7F) << m).ok_or_else(|| {
            NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "QPACK integer overflow",
            )
        })?;
        m += 7;
        if b & 0x80 == 0 {
            return Ok((val, idx));
        }
        if m > 28 {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "QPACK integer too large",
            ));
        }
    }
}

fn decode_qpack_string(buf: &[u8], prefix_bits: u8) -> NetResult<(String, usize)> {
    if buf.is_empty() {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "truncated QPACK string",
        ));
    }
    let huffman_bit = 1u8 << prefix_bits;
    let is_huffman = (buf[0] & huffman_bit) != 0;
    let (len, hdr_len) = decode_qpack_prefixed_int(buf, prefix_bits)?;
    if buf.len() < hdr_len + len {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "truncated QPACK string payload",
        ));
    }
    let raw = &buf[hdr_len..hdr_len + len];
    let decoded = if is_huffman {
        let bytes = crate::net::http2::hpack_huffman_decode(raw)?;
        String::from_utf8(bytes).map_err(|_| {
            NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "invalid UTF-8 in QPACK Huffman string",
            )
        })?
    } else {
        String::from_utf8(raw.to_vec()).map_err(|_| {
            NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "invalid UTF-8 in QPACK literal string",
            )
        })?
    };
    Ok((decoded, hdr_len + len))
}

/// Encode HTTP/3 header section using QPACK static-table & literal field lines (zero dynamic state, RFC 9204 §4.5).
pub fn encode_qpack_headers(headers: &[(String, String)]) -> Vec<u8> {
    // Field section prefix: Required Insert Count = 0, Delta Base = 0.
    let mut out = vec![0x00, 0x00];
    for (name, value) in headers {
        let lower_name = name.to_ascii_lowercase();
        if let Some((idx, _)) = QPACK_STATIC_TABLE
            .iter()
            .enumerate()
            .find(|(_, (k, v))| *k == lower_name && *v == value)
        {
            // Indexed Field Line (1 | T=1 | Index(6))
            encode_qpack_prefixed_int(6, 0b1100_0000, idx, &mut out);
        } else if let Some((idx, _)) = QPACK_STATIC_TABLE
            .iter()
            .enumerate()
            .find(|(_, (k, _))| *k == lower_name)
        {
            // Literal Field Line With Name Reference (0 | 1 | N=0 | T=1 | NameIndex(4))
            encode_qpack_prefixed_int(4, 0b0101_0000, idx, &mut out);
            encode_qpack_prefixed_int(7, 0x00, value.len(), &mut out);
            out.extend_from_slice(value.as_bytes());
        } else {
            // Literal Field Line With Literal Name (0 | 0 | 1 | N=0 | H=0 | NameLen(3))
            encode_qpack_prefixed_int(3, 0b0010_0000, lower_name.len(), &mut out);
            out.extend_from_slice(lower_name.as_bytes());
            encode_qpack_prefixed_int(7, 0x00, value.len(), &mut out);
            out.extend_from_slice(value.as_bytes());
        }
    }
    out
}

/// Decode an HTTP/3 QPACK header block (RFC 9204 §4.5).
pub fn decode_qpack_headers(buf: &[u8]) -> NetResult<Vec<(String, String)>> {
    if buf.len() < 2 {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "QPACK header section missing prefix",
        ));
    }
    let (_ric, p1) = decode_qpack_prefixed_int(buf, 8)?;
    let (_delta_base, p2) = decode_qpack_prefixed_int(&buf[p1..], 7)?;
    let mut pos = p1 + p2;
    let mut headers = Vec::new();
    while pos < buf.len() {
        let first = buf[pos];
        if first & 0x80 != 0 {
            // Indexed Field Line: 1 | T | Index(6)
            let is_static = (first & 0x40) != 0;
            let (idx, consumed) = decode_qpack_prefixed_int(&buf[pos..], 6)?;
            pos += consumed;
            if !is_static {
                return Err(NetworkError::new(
                    NetworkErrorKind::HttpProtocolError,
                    "QPACK dynamic table entry referenced without dynamic capacity",
                ));
            }
            let (k, v) = QPACK_STATIC_TABLE.get(idx).ok_or_else(|| {
                NetworkError::new(
                    NetworkErrorKind::HttpProtocolError,
                    format!("QPACK static index out of bounds: {idx}"),
                )
            })?;
            headers.push(((*k).to_string(), (*v).to_string()));
        } else if first & 0x40 != 0 {
            // Literal Field Line With Name Reference: 0 | 1 | N | T | NameIndex(4)
            let is_static = (first & 0x10) != 0;
            let (idx, c1) = decode_qpack_prefixed_int(&buf[pos..], 4)?;
            pos += c1;
            if !is_static {
                return Err(NetworkError::new(
                    NetworkErrorKind::HttpProtocolError,
                    "QPACK dynamic name reference without dynamic capacity",
                ));
            }
            let (k, _) = QPACK_STATIC_TABLE.get(idx).ok_or_else(|| {
                NetworkError::new(
                    NetworkErrorKind::HttpProtocolError,
                    format!("QPACK static index out of bounds: {idx}"),
                )
            })?;
            let (v, c2) = decode_qpack_string(&buf[pos..], 7)?;
            pos += c2;
            headers.push(((*k).to_string(), v));
        } else if first & 0x20 != 0 {
            // Literal Field Line With Literal Name: 0 | 0 | 1 | N | H | NameLen(3)
            let (k, c1) = decode_qpack_string(&buf[pos..], 3)?;
            pos += c1;
            let (v, c2) = decode_qpack_string(&buf[pos..], 7)?;
            pos += c2;
            headers.push((k.to_ascii_lowercase(), v));
        } else {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("unsupported QPACK instruction prefix byte 0x{first:02x}"),
            ));
        }
    }
    Ok(headers)
}

fn build_h3_client_config(tls_cfg: &TlsClientConfig) -> NetResult<QuinnClientConfig> {
    let mut cfg = tls_cfg.clone();
    cfg.alpn_protocols = vec![b"h3".to_vec()];
    let rustls_cfg = cfg.build_rustls_config()?;
    let quic_crypto = QuicClientConfig::try_from(rustls_cfg).map_err(|e| {
        NetworkError::new(
            NetworkErrorKind::TlsError,
            format!("failed to build QUIC client crypto config: {e}"),
        )
    })?;
    Ok(QuinnClientConfig::new(Arc::new(quic_crypto)))
}

fn build_h3_server_config(tls_cfg: &TlsServerConfig) -> NetResult<QuinnServerConfig> {
    let mut cfg = tls_cfg.clone();
    cfg.alpn_protocols = vec![b"h3".to_vec()];
    let rustls_cfg = cfg.build_rustls_config()?;
    let quic_crypto = QuicServerConfig::try_from(rustls_cfg).map_err(|e| {
        NetworkError::new(
            NetworkErrorKind::TlsError,
            format!("failed to build QUIC server crypto config: {e}"),
        )
    })?;
    Ok(QuinnServerConfig::with_crypto(Arc::new(quic_crypto)))
}

enum Either2<A, B> {
    First(A),
    Second(B),
}

async fn select2<A, B, FA, FB>(fa: FA, fb: FB) -> Either2<A, B>
where
    FA: Future<Output = A>,
    FB: Future<Output = B>,
{
    let mut fa = std::pin::pin!(fa);
    let mut fb = std::pin::pin!(fb);
    std::future::poll_fn(|cx: &mut Context<'_>| {
        if let Poll::Ready(a) = fa.as_mut().poll(cx) {
            return Poll::Ready(Either2::First(a));
        }
        if let Poll::Ready(b) = fb.as_mut().poll(cx) {
            return Poll::Ready(Either2::Second(b));
        }
        Poll::Pending
    })
    .await
}

async fn flush_quinn_transmits(
    conn: &mut QuinnConnection,
    udp: &UdpEndpoint,
    now: Instant,
    buf: &mut Vec<u8>,
) -> NetResult<()> {
    while let Some(tx) = {
        buf.clear();
        conn.poll_transmit(now, 1, buf)
    } {
        let len = tx.size.min(buf.len());
        let _ = udp.send_to(&buf[..len], tx.destination, None, None).await?;
    }
    Ok(())
}

/// First-class Async HTTP/3 Client (QUIC + TLS 1.3 + QPACK, zero Tokio).
pub struct Http3Client {
    pub tls: TlsClientConfig,
    pub timeout: Duration,
}

impl Default for Http3Client {
    fn default() -> Self {
        Self {
            tls: TlsClientConfig::default().with_tls13_only(),
            timeout: Duration::from_secs(15),
        }
    }
}

impl Http3Client {
    pub fn new(tls: TlsClientConfig) -> Self {
        Self {
            tls,
            timeout: Duration::from_secs(15),
        }
    }

    pub async fn request(
        &self,
        req: &HttpRequest,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<HttpResponse> {
        let started = Instant::now();
        let parsed = ParsedUrl::parse(&req.url)?;
        if parsed.scheme != "https" {
            return Err(NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                format!("HTTP/3 requires https:// scheme, got '{}'", parsed.scheme),
            ));
        }

        let resolved = global_dns_resolver().lookup(&parsed.host, cancel).await?;
        let remote_ip = resolved.addresses.first().copied().ok_or_else(|| {
            NetworkError::new(
                NetworkErrorKind::ResolveFailed,
                format!("no IP resolved for '{}'", parsed.host),
            )
        })?;
        let remote_addr = SocketAddr::new(remote_ip, parsed.port);

        let bind_addr: SocketAddr = if remote_addr.is_ipv6() {
            "[::]:0".parse().expect("valid ipv6 addr")
        } else {
            "0.0.0.0:0".parse().expect("valid ipv4 addr")
        };
        let udp = UdpEndpoint::bind(bind_addr, SocketConfig::default())?;

        let mut endpoint = Endpoint::new(Arc::new(EndpointConfig::default()), None, false, None);
        let quinn_cfg = build_h3_client_config(&self.tls)?;
        let now = Instant::now();
        let (ch, mut conn) = endpoint
            .connect(now, quinn_cfg, remote_addr, &parsed.host)
            .map_err(|e| {
                NetworkError::new(
                    NetworkErrorKind::TlsError,
                    format!("QUIC connect error: {e}"),
                )
            })?;

        let mut tx_buf = Vec::with_capacity(1500);
        let mut rx_buf = vec![0u8; 65_536];
        let mut connected = false;
        let mut req_stream: Option<StreamId> = None;
        let mut resp_buf = Vec::new();
        let deadline = Instant::now() + self.timeout;

        loop {
            if let Some(tok) = cancel
                && tok.is_cancelled()
            {
                return Err(NetworkError::cancelled("http3 request cancelled"));
            }
            if Instant::now() > deadline {
                return Err(NetworkError::new(
                    NetworkErrorKind::ConnectionTimeout,
                    "HTTP/3 request timed out",
                ));
            }

            let now = Instant::now();
            while let Some(ev) = conn.poll_endpoint_events() {
                if let Some(cev) = endpoint.handle_event(ch, ev) {
                    conn.handle_event(cev);
                }
            }
            while let Some(ev) = conn.poll() {
                match ev {
                    QuinnEvent::Connected => {
                        connected = true;
                        // Open client control stream (RFC 9114 §6.2.1) with
                        // static-only QPACK SETTINGS (capacity = 0).
                        if let Some(ctrl) = conn.streams().open(Dir::Uni) {
                            let mut ctrl_bytes = Vec::new();
                            encode_quic_varint(H3_STREAM_CONTROL, &mut ctrl_bytes)?;
                            ctrl_bytes.extend_from_slice(&encode_h3_settings_static_qpack()?);
                            let _ = conn.send_stream(ctrl).write(&ctrl_bytes);
                        }
                        let sid = conn.streams().open(Dir::Bi).ok_or_else(|| {
                            NetworkError::new(
                                NetworkErrorKind::HttpProtocolError,
                                "QUIC failed to open bidirectional request stream",
                            )
                        })?;
                        let mut hdrs = vec![
                            (":method".to_string(), req.method.clone()),
                            (":scheme".to_string(), "https".to_string()),
                            (":authority".to_string(), parsed.host_header()),
                            (":path".to_string(), parsed.path_and_query()),
                        ];
                        for (k, v) in req.headers.iter() {
                            if !k.eq_ignore_ascii_case("host")
                                && !k.eq_ignore_ascii_case("connection")
                            {
                                hdrs.push((k.to_ascii_lowercase(), v.to_string()));
                            }
                        }
                        let qpack = encode_qpack_headers(&hdrs);
                        let mut wire = encode_h3_frame(H3_FRAME_HEADERS, &qpack)?;
                        if !req.body.is_empty() {
                            wire.extend_from_slice(&encode_h3_frame(H3_FRAME_DATA, &req.body)?);
                        }
                        let mut ss = conn.send_stream(sid);
                        let _ = ss.write(&wire);
                        let _ = ss.finish();
                        req_stream = Some(sid);
                    }
                    QuinnEvent::ConnectionLost { reason } => {
                        return Err(NetworkError::new(
                            NetworkErrorKind::TlsError,
                            format!("QUIC connection lost: {reason}"),
                        ));
                    }
                    QuinnEvent::Stream(StreamEvent::Opened { dir: Dir::Uni }) => {
                        while let Some(id) = conn.streams().accept(Dir::Uni) {
                            let mut rs = conn.recv_stream(id);
                            if let Ok(mut chunks) = rs.read(true) {
                                while let Ok(Some(_)) = chunks.next(16_384) {}
                                let _ = chunks.finalize();
                            }
                        }
                    }
                    QuinnEvent::Stream(StreamEvent::Readable { id }) => {
                        if Some(id) == req_stream {
                            let mut rs = conn.recv_stream(id);
                            if let Ok(mut chunks) = rs.read(true) {
                                loop {
                                    match chunks.next(65_536) {
                                        Ok(Some(chunk)) => resp_buf.extend_from_slice(&chunk.bytes),
                                        Ok(None) => {
                                            let _ = chunks.finalize();
                                            let resp = decode_h3_response(&resp_buf, &req.url)?;
                                            let elapsed_us = started.elapsed().as_micros() as u64;
                                            global_net_metrics().record_trace(
                                                NetTraceCategory::Http,
                                                "http3_request",
                                                &req.url,
                                                elapsed_us,
                                                "ok",
                                            );
                                            return Ok(resp);
                                        }
                                        Err(_) => {
                                            let _ = chunks.finalize();
                                            break;
                                        }
                                    }
                                }
                            }
                        } else if id.dir() == Dir::Uni {
                            // Drain peer control/QPACK uni stream.
                            let mut rs = conn.recv_stream(id);
                            if let Ok(mut chunks) = rs.read(true) {
                                while let Ok(Some(_)) = chunks.next(16_384) {}
                                let _ = chunks.finalize();
                            }
                        }
                    }
                    _ => {}
                }
            }

            if connected && let Some(sid) = req_stream {
                // Also try parsing if frames are complete and peer closed stream.
                let _ = sid;
            }

            flush_quinn_transmits(&mut conn, &udp, now, &mut tx_buf).await?;

            let wait_dur = conn
                .poll_timeout()
                .map(|t| t.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|| Duration::from_millis(20))
                .min(Duration::from_millis(50));

            let recv_fut = udp.recv_from(&mut rx_buf, None, cancel);
            let timer_fut = sleep(wait_dur);
            match select2(recv_fut, timer_fut).await {
                Either2::First(Ok((n, src))) => {
                    let data = BytesMut::from(&rx_buf[..n]);
                    let mut resp = Vec::new();
                    if let Some(ev) =
                        endpoint.handle(Instant::now(), src, None, None, data, &mut resp)
                    {
                        match ev {
                            DatagramEvent::ConnectionEvent(handle, cev) if handle == ch => {
                                conn.handle_event(cev);
                            }
                            DatagramEvent::Response(tx) => {
                                let len = tx.size.min(resp.len());
                                let _ = udp.send_to(&resp[..len], tx.destination, None, None).await;
                            }
                            _ => {}
                        }
                    }
                }
                Either2::First(Err(e)) => return Err(e),
                Either2::Second(()) => {
                    conn.handle_timeout(Instant::now());
                }
            }
        }
    }
}

fn decode_h3_response(raw: &[u8], final_url: &str) -> NetResult<HttpResponse> {
    let mut offset = 0usize;
    let mut status = 200u16;
    let mut headers = HttpHeaders::new();
    let mut body = Vec::new();

    while offset < raw.len() {
        let Some((ftype, payload, consumed)) = decode_h3_frame(&raw[offset..])? else {
            break;
        };
        offset += consumed;
        match ftype {
            H3_FRAME_HEADERS => {
                let decoded = decode_qpack_headers(&payload)?;
                for (k, v) in decoded {
                    if k == ":status" {
                        status = v.parse::<u16>().map_err(|_| {
                            NetworkError::new(
                                NetworkErrorKind::HttpProtocolError,
                                format!("invalid HTTP/3 :status '{v}'"),
                            )
                        })?;
                    } else if !k.starts_with(':') {
                        headers.insert(k, v)?;
                    }
                }
            }
            H3_FRAME_DATA => {
                body.extend_from_slice(&payload);
            }
            _ => {}
        }
    }

    Ok(HttpResponse {
        status,
        reason: default_reason_phrase(status).to_string(),
        version: "HTTP/3".to_string(),
        headers,
        body,
        final_url: final_url.to_string(),
        duration_us: 0,
        redirect_count: 0,
    })
}

fn decode_h3_request(raw: &[u8]) -> NetResult<Option<IncomingHttpRequest>> {
    let mut offset = 0usize;
    let mut method = None;
    let mut target = None;
    let mut headers = HttpHeaders::new();
    let mut body = Vec::new();
    let mut saw_headers = false;

    while offset < raw.len() {
        let Some((ftype, payload, consumed)) = decode_h3_frame(&raw[offset..])? else {
            return Ok(None);
        };
        offset += consumed;
        match ftype {
            H3_FRAME_HEADERS => {
                saw_headers = true;
                let decoded = decode_qpack_headers(&payload)?;
                for (k, v) in decoded {
                    match k.as_str() {
                        ":method" => method = Some(v),
                        ":path" => target = Some(v),
                        ":authority" => headers.insert("host", v)?,
                        ":scheme" => {}
                        _ if !k.starts_with(':') => headers.insert(k, v)?,
                        _ => {}
                    }
                }
            }
            H3_FRAME_DATA => body.extend_from_slice(&payload),
            _ => {}
        }
    }
    if !saw_headers {
        return Ok(None);
    }
    let full_target = target.unwrap_or_else(|| "/".to_string());
    let (path, query) = match full_target.split_once('?') {
        Some((p, q)) => (p.to_string(), Some(q.to_string())),
        None => (full_target, None),
    };
    Ok(Some(IncomingHttpRequest {
        method: method.unwrap_or_else(|| "GET".to_string()),
        path,
        query,
        version: "HTTP/3".to_string(),
        headers,
        body,
        params: HashMap::new(),
        peer_addr: None,
    }))
}

fn encode_h3_response(resp: &HttpResponse) -> NetResult<Vec<u8>> {
    let mut hdrs = vec![(":status".to_string(), resp.status.to_string())];
    for (k, v) in resp.headers.iter() {
        if !k.eq_ignore_ascii_case("connection") && !k.eq_ignore_ascii_case("transfer-encoding") {
            hdrs.push((k.to_ascii_lowercase(), v.to_string()));
        }
    }
    let qpack = encode_qpack_headers(&hdrs);
    let mut wire = encode_h3_frame(H3_FRAME_HEADERS, &qpack)?;
    if !resp.body.is_empty() {
        wire.extend_from_slice(&encode_h3_frame(H3_FRAME_DATA, &resp.body)?);
    }
    Ok(wire)
}

/// First-class Async HTTP/3 Server over Phase 20 `UdpEndpoint` + `quinn-proto`.
pub struct Http3Server {
    udp: UdpEndpoint,
    endpoint: Endpoint,
    shutdown: Arc<AtomicBool>,
}

impl Http3Server {
    pub async fn bind(addr: SocketAddr, tls: TlsServerConfig) -> NetResult<Self> {
        let udp = UdpEndpoint::bind(addr, SocketConfig::default())?;
        let server_cfg = build_h3_server_config(&tls)?;
        let endpoint = Endpoint::new(
            Arc::new(EndpointConfig::default()),
            Some(Arc::new(server_cfg)),
            false,
            None,
        );
        Ok(Self {
            udp,
            endpoint,
            shutdown: Arc::new(AtomicBool::new(false)),
        })
    }

    pub fn local_addr(&self) -> NetResult<SocketAddr> {
        self.udp.local_addr()
    }

    /// Signal graceful shutdown: emit GOAWAY on active connections and stop accepting.
    pub fn initiate_shutdown(&self) {
        self.shutdown.store(true, AtomicOrdering::SeqCst);
    }

    pub fn is_shutdown(&self) -> bool {
        self.shutdown.load(AtomicOrdering::SeqCst)
    }

    /// Shared shutdown flag for C-ABI handles that outlive `serve_*` consumption of `self`.
    pub fn shutdown_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.shutdown)
    }

    pub async fn serve_router(
        self,
        router: Arc<HttpRouter>,
        cancel: Option<AsyncCancellationToken>,
    ) -> NetResult<()> {
        self.serve_with_handler(
            move |mut req| {
                let r = router.clone();
                Box::pin(async move {
                    if let Some((handler, params)) = r.match_route(&req.method, &req.path) {
                        req.params = params;
                        handler(req).await
                    } else {
                        HttpResponse::text(404, "Not Found")
                    }
                })
            },
            cancel,
        )
        .await
    }

    pub async fn serve_with_handler<F>(
        mut self,
        handler: F,
        cancel: Option<AsyncCancellationToken>,
    ) -> NetResult<()>
    where
        F: Fn(IncomingHttpRequest) -> Pin<Box<dyn Future<Output = HttpResponse> + Send>>
            + Send
            + Sync
            + 'static,
    {
        let mut conns: HashMap<ConnectionHandle, QuinnConnection> = HashMap::new();
        let mut stream_bufs: HashMap<(ConnectionHandle, StreamId), Vec<u8>> = HashMap::new();
        let mut rx_buf = vec![0u8; 65_536];
        let mut tx_buf = Vec::with_capacity(1500);
        let mut ep_resp_buf = Vec::with_capacity(1500);
        let mut goaway_sent = false;

        loop {
            let shutting_down =
                self.is_shutdown() || cancel.as_ref().map(|t| t.is_cancelled()).unwrap_or(false);
            if shutting_down {
                if !goaway_sent {
                    for conn in conns.values_mut() {
                        if let Some(ctrl) = conn.streams().open(Dir::Uni) {
                            let mut ctrl_bytes = Vec::new();
                            let _ = encode_quic_varint(H3_STREAM_CONTROL, &mut ctrl_bytes);
                            if let Ok(goaway) = encode_h3_goaway(0) {
                                ctrl_bytes.extend_from_slice(&goaway);
                            }
                            let _ = conn.send_stream(ctrl).write(&ctrl_bytes);
                        }
                        conn.close(
                            Instant::now(),
                            quinn_proto::VarInt::from_u32(H3_ERR_NO_ERROR as u32),
                            bytes::Bytes::from_static(b"adesh-h3-goaway"),
                        );
                    }
                    goaway_sent = true;
                }
                if conns.is_empty() {
                    return Ok(());
                }
            }

            let now = Instant::now();
            let mut next_timeout = Duration::from_millis(50);

            let handles: Vec<ConnectionHandle> = conns.keys().copied().collect();
            for ch in handles {
                if let Some(conn) = conns.get_mut(&ch) {
                    while let Some(ev) = conn.poll_endpoint_events() {
                        if let Some(cev) = self.endpoint.handle_event(ch, ev) {
                            conn.handle_event(cev);
                        }
                    }
                    if conn.is_drained() {
                        conns.remove(&ch);
                    }
                }
                let Some(conn) = conns.get_mut(&ch) else {
                    continue;
                };
                let mut completed_requests: Vec<(StreamId, IncomingHttpRequest)> = Vec::new();
                while let Some(ev) = conn.poll() {
                    match ev {
                        QuinnEvent::Connected => {
                            if let Some(ctrl) = conn.streams().open(Dir::Uni) {
                                let mut ctrl_bytes = Vec::new();
                                let _ = encode_quic_varint(H3_STREAM_CONTROL, &mut ctrl_bytes);
                                if let Ok(settings) = encode_h3_settings_static_qpack() {
                                    ctrl_bytes.extend_from_slice(&settings);
                                }
                                let _ = conn.send_stream(ctrl).write(&ctrl_bytes);
                            }
                        }
                        QuinnEvent::Stream(StreamEvent::Opened { dir }) => {
                            while let Some(id) = conn.streams().accept(dir) {
                                if dir == Dir::Bi {
                                    let entry = stream_bufs.entry((ch, id)).or_default();
                                    let mut fin_seen = false;
                                    let mut rs = conn.recv_stream(id);
                                    if let Ok(mut chunks) = rs.read(true) {
                                        loop {
                                            match chunks.next(65_536) {
                                                Ok(Some(chunk)) => {
                                                    entry.extend_from_slice(&chunk.bytes)
                                                }
                                                Ok(None) => {
                                                    fin_seen = true;
                                                    let _ = chunks.finalize();
                                                    break;
                                                }
                                                Err(_) => {
                                                    let _ = chunks.finalize();
                                                    break;
                                                }
                                            }
                                        }
                                    }
                                    if fin_seen
                                        && let Some(raw) = stream_bufs.remove(&(ch, id))
                                        && let Ok(Some(req)) = decode_h3_request(&raw)
                                    {
                                        completed_requests.push((id, req));
                                    }
                                } else {
                                    let mut rs = conn.recv_stream(id);
                                    if let Ok(mut chunks) = rs.read(true) {
                                        while let Ok(Some(_)) = chunks.next(16_384) {}
                                        let _ = chunks.finalize();
                                    }
                                }
                            }
                        }
                        QuinnEvent::Stream(StreamEvent::Readable { id }) => {
                            if id.dir() == Dir::Bi {
                                let entry = stream_bufs.entry((ch, id)).or_default();
                                let mut fin_seen = false;
                                let mut rs = conn.recv_stream(id);
                                if let Ok(mut chunks) = rs.read(true) {
                                    loop {
                                        match chunks.next(65_536) {
                                            Ok(Some(chunk)) => {
                                                entry.extend_from_slice(&chunk.bytes)
                                            }
                                            Ok(None) => {
                                                fin_seen = true;
                                                let _ = chunks.finalize();
                                                break;
                                            }
                                            Err(_) => {
                                                let _ = chunks.finalize();
                                                break;
                                            }
                                        }
                                    }
                                }
                                if fin_seen
                                    && let Some(raw) = stream_bufs.remove(&(ch, id))
                                    && let Ok(Some(req)) = decode_h3_request(&raw)
                                {
                                    completed_requests.push((id, req));
                                }
                            } else {
                                let mut rs = conn.recv_stream(id);
                                if let Ok(mut chunks) = rs.read(true) {
                                    while let Ok(Some(_)) = chunks.next(16_384) {}
                                    let _ = chunks.finalize();
                                }
                            }
                        }
                        _ => {}
                    }
                }

                for (sid, req) in completed_requests {
                    let resp = handler(req).await;
                    if let Ok(wire) = encode_h3_response(&resp)
                        && let Some(conn_mut) = conns.get_mut(&ch)
                    {
                        let mut ss = conn_mut.send_stream(sid);
                        let _ = ss.write(&wire);
                        let _ = ss.finish();
                    }
                }

                if let Some(conn) = conns.get_mut(&ch) {
                    let _ = flush_quinn_transmits(conn, &self.udp, now, &mut tx_buf).await;
                    if let Some(t) = conn.poll_timeout() {
                        next_timeout = next_timeout.min(t.saturating_duration_since(now));
                    }
                }
            }

            let wait = next_timeout.max(Duration::from_millis(1));
            match select2(
                self.udp.recv_from(&mut rx_buf, None, cancel.as_ref()),
                sleep(wait),
            )
            .await
            {
                Either2::First(Ok((n, src))) => {
                    let data = BytesMut::from(&rx_buf[..n]);
                    ep_resp_buf.clear();
                    if let Some(ev) = self.endpoint.handle(
                        Instant::now(),
                        src,
                        None,
                        None,
                        data,
                        &mut ep_resp_buf,
                    ) {
                        match ev {
                            DatagramEvent::NewConnection(incoming) => {
                                ep_resp_buf.clear();
                                if let Ok((ch, mut conn)) = self.endpoint.accept(
                                    incoming,
                                    Instant::now(),
                                    &mut ep_resp_buf,
                                    None,
                                ) {
                                    let _ = flush_quinn_transmits(
                                        &mut conn,
                                        &self.udp,
                                        Instant::now(),
                                        &mut tx_buf,
                                    )
                                    .await;
                                    conns.insert(ch, conn);
                                }
                            }
                            DatagramEvent::ConnectionEvent(ch, cev) => {
                                if let Some(conn) = conns.get_mut(&ch) {
                                    conn.handle_event(cev);
                                }
                            }
                            DatagramEvent::Response(tx) => {
                                let len = tx.size.min(ep_resp_buf.len());
                                let _ = self
                                    .udp
                                    .send_to(&ep_resp_buf[..len], tx.destination, None, None)
                                    .await;
                            }
                        }
                    }
                }
                Either2::First(Err(e)) => return Err(e),
                Either2::Second(()) => {
                    let now = Instant::now();
                    for conn in conns.values_mut() {
                        conn.handle_timeout(now);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::async_rt::executor::global_runtime;
    use crate::net::tls::generate_self_signed_cert;

    #[test]
    fn settings_advertise_static_only_qpack() {
        let frame = encode_h3_settings_static_qpack().expect("settings");
        let (ftype, payload, used) = decode_h3_frame(&frame).expect("decode").expect("complete");
        assert_eq!(ftype, H3_FRAME_SETTINGS);
        assert_eq!(used, frame.len());
        let settings = decode_h3_settings(&payload).expect("settings pairs");
        assert!(settings.contains(&(H3_SETTINGS_QPACK_MAX_TABLE_CAPACITY, 0)));
        assert!(settings.contains(&(H3_SETTINGS_QPACK_BLOCKED_STREAMS, 0)));
        let goaway = encode_h3_goaway(7).expect("goaway");
        let (gt, gp, _) = decode_h3_frame(&goaway)
            .expect("decode goaway")
            .expect("complete");
        assert_eq!(gt, H3_FRAME_GOAWAY);
        let (id, _) = decode_quic_varint(&gp).expect("goaway id");
        assert_eq!(id, 7);
    }

    #[test]
    fn qpack_and_h3_frame_roundtrip() {
        let headers = vec![
            (":method".to_string(), "POST".to_string()),
            (":scheme".to_string(), "https".to_string()),
            (":authority".to_string(), "example.com".to_string()),
            (":path".to_string(), "/api/v1/echo".to_string()),
            ("content-type".to_string(), "application/json".to_string()),
            ("x-adesh-test".to_string(), "phase21".to_string()),
        ];
        let encoded = encode_qpack_headers(&headers);
        let decoded = decode_qpack_headers(&encoded).expect("decode qpack");
        assert_eq!(decoded, headers);

        let frame = encode_h3_frame(H3_FRAME_HEADERS, &encoded).expect("encode h3 frame");
        let (ftype, payload, used) = decode_h3_frame(&frame)
            .expect("decode h3 frame")
            .expect("complete");
        assert_eq!(ftype, H3_FRAME_HEADERS);
        assert_eq!(payload, encoded);
        assert_eq!(used, frame.len());
    }

    #[test]
    fn live_http3_quic_server_client_roundtrip() {
        let (cert_pem, key_pem) = generate_self_signed_cert(
            "localhost",
            &["localhost".to_string(), "127.0.0.1".to_string()],
        )
        .expect("self signed cert");

        global_runtime().block_on(async {
            let server_tls = TlsServerConfig::from_pem(cert_pem.clone(), key_pem);
            let server = Http3Server::bind("127.0.0.1:0".parse().unwrap(), server_tls)
                .await
                .expect("bind h3 server");
            let addr = server.local_addr().expect("local addr");

            let mut router = HttpRouter::new();
            router.route("GET", "/hello", |_req| async {
                HttpResponse::text(200, "hello-http3-quic")
            });
            let router = Arc::new(router);
            let cancel = AsyncCancellationToken::new();
            let cancel_srv = cancel.clone();

            global_runtime().spawn(async move {
                let _ = server.serve_router(router, Some(cancel_srv)).await;
            });

            let client_tls = TlsClientConfig::default()
                .with_custom_ca_pem(cert_pem)
                .with_tls13_only();
            let client = Http3Client::new(client_tls);
            let req = HttpRequest::new("GET", format!("https://127.0.0.1:{}/hello", addr.port()));
            let resp = client.request(&req, None).await.expect("h3 response");
            assert_eq!(resp.status, 200);
            assert_eq!(resp.version, "HTTP/3");
            assert_eq!(String::from_utf8_lossy(&resp.body), "hello-http3-quic");
            cancel.cancel();
        });
    }
}
