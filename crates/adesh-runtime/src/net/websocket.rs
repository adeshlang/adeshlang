//! Phase 21 Async WebSocket Client & Server (RFC 6455, `std:websocket`).
//!
//! Features:
//! - Both `ws://` (TCP) and `wss://` (TLS) client and server support.
//! - RFC 6455 HTTP/1.1 Upgrade handshake (`Sec-WebSocket-Key` / SHA-1 + Base64 `Sec-WebSocket-Accept`).
//! - Client-to-server masking (cryptographically random 4-byte mask) and unmasked server validation.
//! - Multi-frame fragmentation & Continuation reassembly.
//! - Text (strict UTF-8 validated), Binary, Ping, Pong, and Close frames with RFC 6455 close codes.
//! - Configurable maximum message size, timeouts, cancellation, and optional reconnection helper.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use sha1::{Digest, Sha1};

use crate::async_rt::io::AsyncWriteExt;
use crate::async_rt::scope::AsyncCancellationToken;
use crate::async_rt::timer::sleep;
use crate::net::diagnostics::{NetTraceCategory, global_net_metrics};
use crate::net::dns::global_dns_resolver;
use crate::net::error::{NetResult, NetworkError, NetworkErrorKind};
use crate::net::http1::{
    HttpHeaders, ParsedUrl, StreamBufReader, parse_request_and_headers, parse_status_and_headers,
};
use crate::net::tcp_udp::{TcpConnection, TcpServer};
use crate::net::tls::{
    AsyncTlsListener, AsyncTlsStream, NetStream, TlsClientConfig, TlsServerConfig,
};
use crate::net::transport::{SocketConfig, run_with_timeout_and_cancel, write_all_stream};

/// RFC 6455 WebSocket GUID for `Sec-WebSocket-Accept`.
const WS_MAGIC_GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

/// Default maximum WebSocket message size (16 MiB).
pub const DEFAULT_MAX_WS_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// RFC 6455 opcodes.
pub const WS_OP_CONTINUATION: u8 = 0x0;
pub const WS_OP_TEXT: u8 = 0x1;
pub const WS_OP_BINARY: u8 = 0x2;
pub const WS_OP_CLOSE: u8 = 0x8;
pub const WS_OP_PING: u8 = 0x9;
pub const WS_OP_PONG: u8 = 0xA;

/// Compute the RFC 6455 `Sec-WebSocket-Accept` header value from `Sec-WebSocket-Key`.
pub fn compute_websocket_accept(key: &str) -> String {
    let mut hasher = Sha1::new();
    hasher.update(key.trim().as_bytes());
    hasher.update(WS_MAGIC_GUID.as_bytes());
    BASE64_STD.encode(hasher.finalize())
}

/// Generate a random 16-byte Base64 `Sec-WebSocket-Key` using rustls/ring's OS CSPRNG.
fn generate_ws_key() -> String {
    let mut bytes = [0u8; 16];
    let _ = rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut bytes);
    BASE64_STD.encode(bytes)
}

/// Generate a cryptographically random 4-byte masking key for RFC 6455 client frames.
fn generate_mask_key() -> [u8; 4] {
    let mut mask = [0u8; 4];
    let _ = rustls::crypto::ring::default_provider()
        .secure_random
        .fill(&mut mask);
    mask
}

/// Validate RFC 6455 §7.4 close status code.
pub fn is_valid_close_code(code: u16) -> bool {
    matches!(
        code,
        1000..=1003 | 1007..=1011 | 3000..=4999
    )
}

/// High-level WebSocket message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<(u16, String)>),
}

/// Raw RFC 6455 frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WsFrame {
    pub fin: bool,
    pub opcode: u8,
    pub masked: bool,
    pub mask_key: [u8; 4],
    pub payload: Vec<u8>,
}

impl WsFrame {
    /// Encode a WebSocket frame to wire bytes (masking payload if `self.masked`).
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(14 + self.payload.len());
        let b0 = (if self.fin { 0x80 } else { 0 }) | (self.opcode & 0x0F);
        out.push(b0);

        let mask_bit = if self.masked { 0x80 } else { 0 };
        let len = self.payload.len();
        if len < 126 {
            out.push(mask_bit | (len as u8));
        } else if len <= 65_535 {
            out.push(mask_bit | 126);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            out.push(mask_bit | 127);
            out.extend_from_slice(&(len as u64).to_be_bytes());
        }
        if self.masked {
            out.extend_from_slice(&self.mask_key);
            for (i, &b) in self.payload.iter().enumerate() {
                out.push(b ^ self.mask_key[i & 3]);
            }
        } else {
            out.extend_from_slice(&self.payload);
        }
        out
    }
}

/// Configuration for WebSocket clients and servers.
#[derive(Clone)]
pub struct WsConfig {
    pub max_message_size: usize,
    pub handshake_timeout: Option<Duration>,
    pub io_timeout: Option<Duration>,
    pub auto_pong: bool,
    pub tls: TlsClientConfig,
}

impl Default for WsConfig {
    fn default() -> Self {
        Self {
            max_message_size: DEFAULT_MAX_WS_MESSAGE_BYTES,
            handshake_timeout: Some(Duration::from_secs(15)),
            io_timeout: None,
            auto_pong: true,
            tls: TlsClientConfig::default(),
        }
    }
}

/// Active async WebSocket connection (either client-side or server-side).
pub struct WebSocketConnection {
    reader: StreamBufReader<NetStream>,
    is_client: bool,
    max_message_size: usize,
    io_timeout: Option<Duration>,
    auto_pong: bool,
    closed: bool,
    counted_active: bool,
}

impl WebSocketConnection {
    /// Connect a WebSocket client to a `ws://` or `wss://` URL.
    pub async fn connect(
        url_str: &str,
        extra_headers: &HttpHeaders,
        config: WsConfig,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<Self> {
        let started = Instant::now();
        let parsed = ParsedUrl::parse(url_str)?;
        if parsed.scheme != "ws" && parsed.scheme != "wss" {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                format!(
                    "WebSocket URL must use ws:// or wss:// scheme, got '{}'",
                    parsed.scheme
                ),
            ));
        }

        let fut = Self::connect_inner(&parsed, extra_headers, &config, cancel);
        let res = run_with_timeout_and_cancel(
            fut,
            config.handshake_timeout,
            NetworkErrorKind::ConnectionTimeout,
            cancel,
            "ws_connect",
        )
        .await;

        let elapsed_us = started.elapsed().as_micros() as u64;
        let metrics = global_net_metrics();
        match &res {
            Ok(_) => {
                metrics.record_trace(
                    NetTraceCategory::WebSocket,
                    "connect",
                    url_str,
                    elapsed_us,
                    "ok",
                );
            }
            Err(e) => {
                metrics.connection_errors.fetch_add(1, Ordering::Relaxed);
                metrics.record_trace(
                    NetTraceCategory::WebSocket,
                    "connect",
                    url_str,
                    elapsed_us,
                    e.code(),
                );
            }
        }
        res
    }

    async fn connect_inner(
        parsed: &ParsedUrl,
        extra_headers: &HttpHeaders,
        config: &WsConfig,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<Self> {
        let addrs = global_dns_resolver()
            .lookup_socket_addrs(&parsed.host, parsed.port, cancel)
            .await?;
        if addrs.is_empty() {
            return Err(NetworkError::new(
                NetworkErrorKind::ResolveFailed,
                format!("no addresses resolved for {}", parsed.host),
            ));
        }
        let mut last_err = None;
        let mut tcp_opt = None;
        for addr in addrs {
            match TcpConnection::connect_addr(addr, SocketConfig::default(), cancel).await {
                Ok(c) => {
                    tcp_opt = Some(c);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let tcp = match tcp_opt {
            Some(c) => c,
            None => {
                return Err(last_err.unwrap_or_else(|| {
                    NetworkError::new(
                        NetworkErrorKind::ConnectionRefused,
                        "WebSocket TCP connect failed",
                    )
                }));
            }
        };
        let mut stream = if parsed.is_tls() {
            let mut tls_cfg = config.tls.clone();
            tls_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
            let tls = AsyncTlsStream::connect_over_tcp(tcp, &parsed.host, &tls_cfg, cancel).await?;
            NetStream::Tls(Box::new(tls))
        } else {
            NetStream::Plain(tcp)
        };

        let key = generate_ws_key();
        let expected_accept = compute_websocket_accept(&key);

        let mut req = format!(
            "GET {} HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n",
            parsed.path_and_query(),
            parsed.host_header()
        );
        for (k, v) in extra_headers.iter() {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");

        write_all_stream(&mut stream, req.as_bytes()).await?;
        let _ = stream.flush().await;

        let mut reader = StreamBufReader::new(stream);
        let Some(head) = reader.read_header_block(32_768).await? else {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                "EOF waiting for WebSocket handshake response",
            ));
        };
        let (_ver, status, _reason, headers) = parse_status_and_headers(&head)?;
        if status != 101 {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                format!("WebSocket upgrade rejected with HTTP status {status}"),
            ));
        }
        let upgrade_ok = headers
            .get("upgrade")
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
        let accept_ok = headers
            .get("sec-websocket-accept")
            .is_some_and(|v| v.trim() == expected_accept);
        if !upgrade_ok || !accept_ok {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                "invalid WebSocket upgrade response headers or Sec-WebSocket-Accept mismatch",
            ));
        }

        let metrics = global_net_metrics();
        metrics
            .active_websocket_connections
            .fetch_add(1, Ordering::Relaxed);
        metrics
            .total_websocket_connections
            .fetch_add(1, Ordering::Relaxed);

        Ok(Self {
            reader,
            is_client: true,
            max_message_size: config.max_message_size,
            io_timeout: config.io_timeout,
            auto_pong: config.auto_pong,
            closed: false,
            counted_active: true,
        })
    }

    /// Perform server-side RFC 6455 HTTP Upgrade handshake on an accepted `NetStream`.
    pub async fn accept_server(stream: NetStream, config: &WsConfig) -> NetResult<Self> {
        let mut reader = StreamBufReader::new(stream);
        let Some(head) = reader.read_header_block(32_768).await? else {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                "EOF waiting for WebSocket client upgrade request",
            ));
        };
        let (method, _path, _query, _ver, headers) = parse_request_and_headers(&head)?;
        if method != "GET" {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                "WebSocket upgrade request must use GET",
            ));
        }
        let upgrade_ok = headers
            .get("upgrade")
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
        let ver_ok = headers
            .get("sec-websocket-version")
            .is_some_and(|v| v.trim() == "13");
        let Some(key) = headers.get("sec-websocket-key") else {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                "missing Sec-WebSocket-Key header",
            ));
        };
        if !upgrade_ok || !ver_ok {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                "invalid WebSocket upgrade request headers",
            ));
        }

        let accept = compute_websocket_accept(key);
        let resp = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        let mut inner = reader.into_inner();
        write_all_stream(&mut inner, resp.as_bytes()).await?;
        let _ = inner.flush().await;

        let metrics = global_net_metrics();
        metrics
            .active_websocket_connections
            .fetch_add(1, Ordering::Relaxed);
        metrics
            .total_websocket_connections
            .fetch_add(1, Ordering::Relaxed);

        Ok(Self {
            reader: StreamBufReader::new(inner),
            is_client: false,
            max_message_size: config.max_message_size,
            io_timeout: config.io_timeout,
            auto_pong: config.auto_pong,
            closed: false,
            counted_active: true,
        })
    }

    /// Send a single raw WebSocket frame (supports testing fragmentation directly).
    pub async fn send_frame(
        &mut self,
        fin: bool,
        opcode: u8,
        payload: Vec<u8>,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<()> {
        if self.closed && opcode != WS_OP_CLOSE {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                "cannot send on closed WebSocket connection",
            ));
        }
        if payload.len() > self.max_message_size {
            return Err(NetworkError::resource_limit(format!(
                "WebSocket payload {} exceeds max {}",
                payload.len(),
                self.max_message_size
            )));
        }
        let frame = WsFrame {
            fin,
            opcode,
            masked: self.is_client,
            mask_key: if self.is_client {
                generate_mask_key()
            } else {
                [0; 4]
            },
            payload,
        };
        let wire = frame.encode();
        let timeout = self.io_timeout;
        let inner = &mut self.reader;
        // Write directly onto the underlying stream via helper.
        run_with_timeout_and_cancel(
            async {
                // Access underlying stream via temporary wrapper:
                // StreamBufReader keeps stream private; use send_raw_bytes method below.
                inner.write_all_inner(&wire).await
            },
            timeout,
            NetworkErrorKind::WriteTimeout,
            cancel,
            "ws_send",
        )
        .await
    }

    pub async fn send_text(
        &mut self,
        text: &str,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<()> {
        self.send_frame(true, WS_OP_TEXT, text.as_bytes().to_vec(), cancel)
            .await
    }

    pub async fn send_binary(
        &mut self,
        data: &[u8],
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<()> {
        self.send_frame(true, WS_OP_BINARY, data.to_vec(), cancel)
            .await
    }

    pub async fn send_ping(
        &mut self,
        data: &[u8],
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<()> {
        if data.len() > 125 {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                "WebSocket control frame payload must be <= 125 bytes",
            ));
        }
        self.send_frame(true, WS_OP_PING, data.to_vec(), cancel)
            .await
    }

    pub async fn send_pong(
        &mut self,
        data: &[u8],
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<()> {
        if data.len() > 125 {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                "WebSocket control frame payload must be <= 125 bytes",
            ));
        }
        self.send_frame(true, WS_OP_PONG, data.to_vec(), cancel)
            .await
    }

    pub async fn close(
        &mut self,
        code: u16,
        reason: &str,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<()> {
        if !is_valid_close_code(code) {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                format!("invalid WebSocket close code {code}"),
            ));
        }
        let mut payload = Vec::with_capacity(2 + reason.len());
        payload.extend_from_slice(&code.to_be_bytes());
        payload.extend_from_slice(reason.as_bytes());
        if payload.len() > 125 {
            payload.truncate(125);
        }
        self.closed = true;
        let _ = self.send_frame(true, WS_OP_CLOSE, payload, cancel).await;
        Ok(())
    }

    /// Receive the next complete WebSocket message (reassembling fragmented frames
    /// and enforcing RFC 6455 masking, opcode, UTF-8, and size rules).
    pub async fn recv(&mut self, cancel: Option<&AsyncCancellationToken>) -> NetResult<WsMessage> {
        let mut frag_opcode: Option<u8> = None;
        let mut frag_buf: Vec<u8> = Vec::new();
        let timeout = self.io_timeout;

        loop {
            let frame = run_with_timeout_and_cancel(
                self.read_single_frame(),
                timeout,
                NetworkErrorKind::ReadTimeout,
                cancel,
                "ws_recv",
            )
            .await?;

            let is_control = (frame.opcode & 0x08) != 0;
            if is_control {
                if !frame.fin || frame.payload.len() > 125 {
                    return Err(NetworkError::new(
                        NetworkErrorKind::WebSocketError,
                        "RFC 6455 protocol error: fragmented or oversized control frame",
                    ));
                }
                match frame.opcode {
                    WS_OP_PING => {
                        if self.auto_pong {
                            let _ = self.send_pong(&frame.payload, cancel).await;
                        }
                        return Ok(WsMessage::Ping(frame.payload));
                    }
                    WS_OP_PONG => return Ok(WsMessage::Pong(frame.payload)),
                    WS_OP_CLOSE => {
                        let parsed_close = if frame.payload.is_empty() {
                            None
                        } else if frame.payload.len() == 1 {
                            return Err(NetworkError::new(
                                NetworkErrorKind::WebSocketError,
                                "RFC 6455 protocol error: 1-byte close payload",
                            ));
                        } else {
                            let code = u16::from_be_bytes([frame.payload[0], frame.payload[1]]);
                            if !is_valid_close_code(code) {
                                return Err(NetworkError::new(
                                    NetworkErrorKind::WebSocketError,
                                    format!("invalid WebSocket close code {code}"),
                                ));
                            }
                            let reason = std::str::from_utf8(&frame.payload[2..])
                                .map_err(|_| {
                                    NetworkError::new(
                                        NetworkErrorKind::WebSocketError,
                                        "invalid UTF-8 in WebSocket close reason",
                                    )
                                })?
                                .to_string();
                            Some((code, reason))
                        };
                        if !self.closed {
                            self.closed = true;
                            let reply_code = parsed_close.as_ref().map(|(c, _)| *c).unwrap_or(1000);
                            let _ = self.close(reply_code, "", cancel).await;
                        }
                        return Ok(WsMessage::Close(parsed_close));
                    }
                    other => {
                        return Err(NetworkError::new(
                            NetworkErrorKind::WebSocketError,
                            format!("invalid WebSocket control opcode {other:#x}"),
                        ));
                    }
                }
            }

            // Data frame (Text, Binary, or Continuation)
            match frame.opcode {
                WS_OP_TEXT | WS_OP_BINARY => {
                    if frag_opcode.is_some() {
                        return Err(NetworkError::new(
                            NetworkErrorKind::WebSocketError,
                            "RFC 6455 protocol error: new data frame while fragmented message open",
                        ));
                    }
                    if frame.fin {
                        if frame.opcode == WS_OP_TEXT {
                            let text = String::from_utf8(frame.payload).map_err(|_| {
                                NetworkError::new(
                                    NetworkErrorKind::WebSocketError,
                                    "invalid UTF-8 in WebSocket text frame",
                                )
                            })?;
                            return Ok(WsMessage::Text(text));
                        }
                        return Ok(WsMessage::Binary(frame.payload));
                    }
                    frag_opcode = Some(frame.opcode);
                    frag_buf.extend_from_slice(&frame.payload);
                }
                WS_OP_CONTINUATION => {
                    let Some(op) = frag_opcode else {
                        return Err(NetworkError::new(
                            NetworkErrorKind::WebSocketError,
                            "RFC 6455 protocol error: unexpected continuation frame",
                        ));
                    };
                    if frag_buf.len().saturating_add(frame.payload.len()) > self.max_message_size {
                        return Err(NetworkError::resource_limit(format!(
                            "fragmented WebSocket message exceeds limit {}",
                            self.max_message_size
                        )));
                    }
                    frag_buf.extend_from_slice(&frame.payload);
                    if frame.fin {
                        let data = std::mem::take(&mut frag_buf);
                        if op == WS_OP_TEXT {
                            let text = String::from_utf8(data).map_err(|_| {
                                NetworkError::new(
                                    NetworkErrorKind::WebSocketError,
                                    "invalid UTF-8 in reassembled WebSocket text message",
                                )
                            })?;
                            return Ok(WsMessage::Text(text));
                        }
                        return Ok(WsMessage::Binary(data));
                    }
                }
                other => {
                    return Err(NetworkError::new(
                        NetworkErrorKind::WebSocketError,
                        format!("invalid WebSocket opcode {other:#x}"),
                    ));
                }
            }
        }
    }

    async fn read_single_frame(&mut self) -> NetResult<WsFrame> {
        let head2 = self.reader.read_exact_vec(2).await?;
        let b0 = head2[0];
        let b1 = head2[1];
        // RSV1, RSV2, RSV3 must be 0 when no extensions are negotiated.
        if (b0 & 0x70) != 0 {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                "RFC 6455 protocol error: non-zero reserved bits",
            ));
        }
        let fin = (b0 & 0x80) != 0;
        let opcode = b0 & 0x0F;
        let masked = (b1 & 0x80) != 0;

        // RFC 6455 §5.1: client MUST mask frames sent to server; server MUST NOT mask frames sent to client.
        if self.is_client && masked {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                "RFC 6455 protocol error: received masked frame from server",
            ));
        }
        if !self.is_client && !masked {
            return Err(NetworkError::new(
                NetworkErrorKind::WebSocketError,
                "RFC 6455 protocol error: received unmasked frame from client",
            ));
        }

        let len7 = (b1 & 0x7F) as u64;
        let payload_len: usize = if len7 < 126 {
            len7 as usize
        } else if len7 == 126 {
            let ext = self.reader.read_exact_vec(2).await?;
            u16::from_be_bytes([ext[0], ext[1]]) as usize
        } else {
            let ext = self.reader.read_exact_vec(8).await?;
            let raw_len = u64::from_be_bytes([
                ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
            ]);
            if (raw_len & (1u64 << 63)) != 0 {
                return Err(NetworkError::new(
                    NetworkErrorKind::WebSocketError,
                    "RFC 6455 protocol error: MSB of 64-bit payload length must be 0",
                ));
            }
            usize::try_from(raw_len).map_err(|_| {
                NetworkError::resource_limit("WebSocket frame length overflows usize")
            })?
        };

        if payload_len > self.max_message_size {
            return Err(NetworkError::resource_limit(format!(
                "WebSocket frame size {payload_len} exceeds max {}",
                self.max_message_size
            )));
        }

        let mask_key = if masked {
            let mk = self.reader.read_exact_vec(4).await?;
            [mk[0], mk[1], mk[2], mk[3]]
        } else {
            [0u8; 4]
        };

        let mut payload = if payload_len > 0 {
            self.reader.read_exact_vec(payload_len).await?
        } else {
            Vec::new()
        };
        if masked {
            for (i, b) in payload.iter_mut().enumerate() {
                *b ^= mask_key[i & 3];
            }
        }

        Ok(WsFrame {
            fin,
            opcode,
            masked,
            mask_key,
            payload,
        })
    }
}

impl Drop for WebSocketConnection {
    fn drop(&mut self) {
        if self.counted_active {
            self.counted_active = false;
            global_net_metrics()
                .active_websocket_connections
                .fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Optional higher-level WebSocket reconnection helper with bounded exponential backoff.
pub struct WebSocketReconnector {
    pub url: String,
    pub headers: HttpHeaders,
    pub config: WsConfig,
    pub max_attempts: usize,
    pub initial_backoff: Duration,
    pub max_backoff: Duration,
}

impl WebSocketReconnector {
    pub fn new(url: impl Into<String>, config: WsConfig) -> Self {
        Self {
            url: url.into(),
            headers: HttpHeaders::new(),
            config,
            max_attempts: 5,
            initial_backoff: Duration::from_millis(100),
            max_backoff: Duration::from_secs(5),
        }
    }

    pub async fn connect_with_retry(
        &self,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<WebSocketConnection> {
        let mut backoff = self.initial_backoff;
        let mut last_err = None;
        for attempt in 0..self.max_attempts.max(1) {
            if let Some(tok) = cancel
                && tok.is_cancelled()
            {
                return Err(NetworkError::cancelled("ws_reconnect"));
            }
            match WebSocketConnection::connect(
                &self.url,
                &self.headers,
                self.config.clone(),
                cancel,
            )
            .await
            {
                Ok(conn) => return Ok(conn),
                Err(e) => {
                    last_err = Some(e);
                    if attempt + 1 < self.max_attempts {
                        sleep(backoff).await;
                        backoff = (backoff * 2).min(self.max_backoff);
                    }
                }
            }
        }
        Err(last_err.unwrap_or_else(|| {
            NetworkError::new(
                NetworkErrorKind::WebSocketError,
                "WebSocket reconnect exhausted",
            )
        }))
    }
}

enum WsServerListener {
    Plain(TcpServer),
    Tls(AsyncTlsListener),
}

/// Asynchronous multi-client WebSocket server supporting `ws://` and `wss://`.
pub struct WebSocketServer {
    listener: WsServerListener,
    config: WsConfig,
    shutdown: AsyncCancellationToken,
    stopped: AtomicBool,
}

impl WebSocketServer {
    pub fn bind(addr: SocketAddr, config: WsConfig) -> NetResult<Self> {
        let tcp = TcpServer::bind(addr, SocketConfig::default(), 1024)?;
        let shutdown = tcp.shutdown_token();
        Ok(Self {
            listener: WsServerListener::Plain(tcp),
            config,
            shutdown,
            stopped: AtomicBool::new(false),
        })
    }

    pub fn bind_tls(
        addr: SocketAddr,
        tls_cfg: &TlsServerConfig,
        config: WsConfig,
    ) -> NetResult<Self> {
        let tls = AsyncTlsListener::bind(addr, SocketConfig::default(), 1024, tls_cfg)?;
        let shutdown = tls.shutdown_token();
        Ok(Self {
            listener: WsServerListener::Tls(tls),
            config,
            shutdown,
            stopped: AtomicBool::new(false),
        })
    }

    pub fn local_addr(&self) -> NetResult<SocketAddr> {
        match &self.listener {
            WsServerListener::Plain(t) => t.local_addr(),
            WsServerListener::Tls(t) => t.local_addr(),
        }
    }

    pub fn initiate_shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        match &self.listener {
            WsServerListener::Plain(t) => t.initiate_shutdown(),
            WsServerListener::Tls(t) => t.initiate_shutdown(),
        }
    }

    /// Accept and upgrade the next WebSocket client connection.
    pub async fn accept(
        &self,
        timeout_dur: Option<Duration>,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<(WebSocketConnection, SocketAddr)> {
        if self.stopped.load(Ordering::Acquire) || self.shutdown.is_cancelled() {
            return Err(NetworkError::cancelled("ws_server_shutdown"));
        }
        let eff_cancel = cancel.unwrap_or(&self.shutdown);
        let (stream, peer) = match &self.listener {
            WsServerListener::Plain(t) => t
                .accept(timeout_dur, Some(eff_cancel))
                .await
                .map(|(c, p)| (NetStream::Plain(c), p))?,
            WsServerListener::Tls(t) => t
                .accept(timeout_dur, Some(eff_cancel))
                .await
                .map(|(c, p)| (NetStream::Tls(Box::new(c)), p))?,
        };
        let ws = WebSocketConnection::accept_server(stream, &self.config).await?;
        Ok((ws, peer))
    }
}
