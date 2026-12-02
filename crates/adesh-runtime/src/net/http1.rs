//! Phase 21 Production HTTP/1.1 Client, Hardened Parser, Streaming, Redirects & Server (`std:http`).
//!
//! Built directly on Phase 20's Native Async Runtime (`TcpConnection`, `AsyncTlsStream`,
//! `AsyncDnsResolver`, `ConnectionPool`) with strict RFC 9110 / RFC 9112 parser hardening.

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::async_rt::executor::global_runtime;
use crate::async_rt::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use crate::async_rt::scope::AsyncCancellationToken;
use crate::async_rt::timer::sleep;
use crate::net::diagnostics::{NetTraceCategory, global_net_metrics, is_sensitive_header};
use crate::net::dns::{AsyncDnsResolver, global_dns_resolver};
use crate::net::error::{NetResult, NetworkError, NetworkErrorKind};
use crate::net::http_ecosystem::{
    BudgetPolicy, CookieJar, HttpVersionPolicy, ResponseCache, RetryPolicy,
    maybe_decompress_response,
};
use crate::net::http2::{Http2Client, serve_h2_connection};
use crate::net::http3::Http3Client;
use crate::net::pool::{ActiveSlotGuard, ConnectionPool, PoolConfig, PoolKey};
use crate::net::tcp_udp::{TcpConnection, TcpServer};
use crate::net::tls::{
    AsyncTlsListener, AsyncTlsStream, NetStream, TlsClientConfig, TlsServerConfig,
};
use crate::net::transport::{
    ResourceLimits, SocketConfig, run_with_timeout_and_cancel, write_all_stream,
};

/// Validated parsed URL (`http`, `https`, `ws`, `wss`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub query: Option<String>,
}

impl ParsedUrl {
    pub fn parse(raw: &str) -> NetResult<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return Err(NetworkError::new(NetworkErrorKind::HttpError, "empty URL"));
        }
        if s.bytes().any(|b| b < 0x21 || b == 0x7F) {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "URL contains invalid control or whitespace characters",
            ));
        }
        let (scheme_raw, rest) = s.split_once("://").ok_or_else(|| {
            NetworkError::new(
                NetworkErrorKind::HttpError,
                format!("missing scheme in URL: {s}"),
            )
        })?;
        let scheme = scheme_raw.to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "http" | "ws" => 80,
            "https" | "wss" => 443,
            _ => {
                return Err(NetworkError::new(
                    NetworkErrorKind::HttpError,
                    format!("unsupported URL scheme '{scheme}'"),
                ));
            }
        };

        // Strip fragment (#...) before sending on wire.
        let rest = rest.split('#').next().unwrap_or(rest);
        let (authority, path_and_query) = match rest.find(['/', '?']) {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        if authority.is_empty() || authority.contains('@') {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "invalid URL authority (empty or embedded userinfo disallowed)",
            ));
        }

        let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
            let close = after_open.find(']').ok_or_else(|| {
                NetworkError::new(
                    NetworkErrorKind::InvalidAddress,
                    "unclosed IPv6 host bracket",
                )
            })?;
            let host = &after_open[..close];
            let tail = &after_open[close + 1..];
            let port = if tail.is_empty() {
                default_port
            } else if let Some(p) = tail.strip_prefix(':') {
                p.parse::<u16>().map_err(|_| {
                    NetworkError::new(NetworkErrorKind::InvalidAddress, "invalid URL port")
                })?
            } else {
                return Err(NetworkError::new(
                    NetworkErrorKind::InvalidAddress,
                    "invalid IPv6 URL authority",
                ));
            };
            (host.to_string(), port)
        } else if let Some((h, p)) = authority.rsplit_once(':') {
            let port = p.parse::<u16>().map_err(|_| {
                NetworkError::new(NetworkErrorKind::InvalidAddress, "invalid URL port")
            })?;
            (h.to_string(), port)
        } else {
            (authority.to_string(), default_port)
        };

        if host.is_empty() {
            return Err(NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                "empty host in URL",
            ));
        }

        let (path_raw, query) = match path_and_query.split_once('?') {
            Some((p, q)) => (if p.is_empty() { "/" } else { p }, Some(q.to_string())),
            None => (
                if path_and_query.is_empty() {
                    "/"
                } else {
                    path_and_query
                },
                None,
            ),
        };

        validate_percent_encoding(path_raw)?;
        if let Some(q) = &query {
            validate_percent_encoding(q)?;
        }

        Ok(Self {
            scheme,
            host,
            port,
            path: path_raw.to_string(),
            query,
        })
    }

    pub fn is_tls(&self) -> bool {
        self.scheme == "https" || self.scheme == "wss"
    }

    pub fn host_header(&self) -> String {
        let is_default = (self.scheme == "http" && self.port == 80)
            || (self.scheme == "https" && self.port == 443)
            || (self.scheme == "ws" && self.port == 80)
            || (self.scheme == "wss" && self.port == 443);
        let formatted_host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        if is_default {
            formatted_host
        } else {
            format!("{formatted_host}:{}", self.port)
        }
    }

    pub fn path_and_query(&self) -> String {
        match &self.query {
            Some(q) if !q.is_empty() => format!("{}?{q}", self.path),
            _ => self.path.clone(),
        }
    }

    pub fn origin_tuple(&self) -> (String, String, u16) {
        (
            self.scheme.clone(),
            self.host.to_ascii_lowercase(),
            self.port,
        )
    }

    pub fn resolve_redirect(&self, location: &str) -> NetResult<Self> {
        let loc = location.trim();
        if loc.starts_with("http://") || loc.starts_with("https://") {
            return Self::parse(loc);
        }
        if loc.starts_with("//") {
            return Self::parse(&format!("{}:{loc}", self.scheme));
        }
        let new_path = if loc.starts_with('/') {
            loc.to_string()
        } else {
            let base_dir = match self.path.rfind('/') {
                Some(idx) => &self.path[..=idx],
                None => "/",
            };
            format!("{base_dir}{loc}")
        };
        let host_hdr = self.host_header();
        Self::parse(&format!("{}://{host_hdr}{new_path}", self.scheme))
    }

    pub fn to_url_string(&self) -> String {
        format!(
            "{}://{}{}",
            self.scheme,
            self.host_header(),
            self.path_and_query()
        )
    }
}

/// Validate that every `%` in a URL path or query is followed by two hex digits.
pub fn validate_percent_encoding(input: &str) -> NetResult<()> {
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit()
            {
                return Err(NetworkError::new(
                    NetworkErrorKind::HttpProtocolError,
                    format!("invalid percent-encoding in URL: '{input}'"),
                ));
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    Ok(())
}

/// Percent-encode a form/query parameter component (RFC 3986 unreserved set).
pub fn url_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Validate RFC 9110 HTTP token (method names, header names).
pub fn is_valid_http_token(s: &str) -> bool {
    !s.is_empty()
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

/// Validate RFC 9110 HTTP header value (rejects CR, LF, NUL).
pub fn is_valid_header_value(v: &str) -> bool {
    v.bytes()
        .all(|b| b == b'\t' || (0x20..=0x7E).contains(&b) || b >= 0x80)
}

/// Ordered HTTP headers preserving multi-value entries and case-insensitive lookup.
#[derive(Debug, Clone, Default)]
pub struct HttpHeaders {
    entries: Vec<(String, String)>,
}

impl HttpHeaders {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    pub fn insert(&mut self, name: impl Into<String>, value: impl Into<String>) -> NetResult<()> {
        let name = name.into();
        let value = value.into();
        if !is_valid_http_token(&name) {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("invalid HTTP header name: '{name}'"),
            ));
        }
        if !is_valid_header_value(&value) {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("invalid HTTP header value for '{name}'"),
            ));
        }
        self.remove(&name);
        self.entries.push((name, value));
        Ok(())
    }

    pub fn append(&mut self, name: impl Into<String>, value: impl Into<String>) -> NetResult<()> {
        let name = name.into();
        let value = value.into();
        if !is_valid_http_token(&name) {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("invalid HTTP header name: '{name}'"),
            ));
        }
        if !is_valid_header_value(&value) {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("invalid HTTP header value for '{name}'"),
            ));
        }
        self.entries.push((name, value));
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn get_all(&self, name: &str) -> Vec<&str> {
        self.entries
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .collect()
    }

    pub fn remove(&mut self, name: &str) {
        self.entries.retain(|(k, _)| !k.eq_ignore_ascii_case(name));
    }

    pub fn strip_sensitive(&mut self) {
        self.entries.retain(|(k, _)| !is_sensitive_header(k));
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Redirect policy for `HttpClient`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RedirectPolicy {
    None,
    Limited(usize),
}

impl Default for RedirectPolicy {
    fn default() -> Self {
        Self::Limited(10)
    }
}

/// Outbound HTTP request.
#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: HttpHeaders,
    pub query_params: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub timeout: Option<Duration>,
    pub connect_timeout: Option<Duration>,
}

impl HttpRequest {
    pub fn new(method: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            method: method.into().to_ascii_uppercase(),
            url: url.into(),
            headers: HttpHeaders::new(),
            query_params: Vec::new(),
            body: Vec::new(),
            timeout: None,
            connect_timeout: None,
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> NetResult<Self> {
        self.headers.append(name, value)?;
        Ok(self)
    }

    pub fn query(mut self, key: &str, value: &str) -> Self {
        self.query_params.push((key.to_string(), value.to_string()));
        self
    }

    pub fn body_bytes(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }

    pub fn text(mut self, body: impl Into<String>) -> NetResult<Self> {
        self.headers
            .insert("Content-Type", "text/plain; charset=utf-8")?;
        self.body = body.into().into_bytes();
        Ok(self)
    }

    pub fn json(mut self, json_str: impl Into<String>) -> NetResult<Self> {
        self.headers.insert("Content-Type", "application/json")?;
        self.body = json_str.into().into_bytes();
        Ok(self)
    }

    pub fn form(mut self, pairs: &[(&str, &str)]) -> NetResult<Self> {
        self.headers
            .insert("Content-Type", "application/x-www-form-urlencoded")?;
        let encoded = pairs
            .iter()
            .map(|(k, v)| format!("{}={}", url_encode_component(k), url_encode_component(v)))
            .collect::<Vec<_>>()
            .join("&");
        self.body = encoded.into_bytes();
        Ok(self)
    }

    pub fn timeout(mut self, dur: Duration) -> Self {
        self.timeout = Some(dur);
        self
    }

    pub fn connect_timeout(mut self, dur: Duration) -> Self {
        self.connect_timeout = Some(dur);
        self
    }

    pub fn effective_url(&self) -> String {
        if self.query_params.is_empty() {
            return self.url.clone();
        }
        let encoded = self
            .query_params
            .iter()
            .map(|(k, v)| format!("{}={}", url_encode_component(k), url_encode_component(v)))
            .collect::<Vec<_>>()
            .join("&");
        if self.url.contains('?') {
            format!("{}&{encoded}", self.url)
        } else {
            format!("{}?{encoded}", self.url)
        }
    }
}

/// Completed HTTP response with metadata.
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub reason: String,
    pub version: String,
    pub headers: HttpHeaders,
    pub body: Vec<u8>,
    pub final_url: String,
    pub redirect_count: usize,
    pub duration_us: u64,
}

impl HttpResponse {
    pub fn new(status: u16, body: Vec<u8>) -> Self {
        Self {
            status,
            reason: default_reason_phrase(status).to_string(),
            version: "HTTP/1.1".to_string(),
            headers: HttpHeaders::new(),
            body,
            final_url: String::new(),
            redirect_count: 0,
            duration_us: 0,
        }
    }

    pub fn text(status: u16, text: impl Into<String>) -> Self {
        let mut resp = Self::new(status, text.into().into_bytes());
        let _ = resp
            .headers
            .insert("Content-Type", "text/plain; charset=utf-8");
        resp
    }

    pub fn json(status: u16, json: impl Into<String>) -> Self {
        let mut resp = Self::new(status, json.into().into_bytes());
        let _ = resp.headers.insert("Content-Type", "application/json");
        resp
    }

    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }

    pub fn content_type(&self) -> Option<&str> {
        self.headers.get("content-type")
    }

    pub fn content_length(&self) -> Option<usize> {
        self.headers
            .get("content-length")
            .and_then(|v| v.trim().parse().ok())
    }
}

/// Standard HTTP reason phrases.
pub fn default_reason_phrase(status: u16) -> &'static str {
    match status {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        426 => "Upgrade Required",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

/// Body framing mode derived strictly from validated RFC 9112 headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyFraming {
    None,
    ContentLength(usize),
    Chunked,
    UntilEof,
}

/// Validate Content-Length and Transfer-Encoding strictly to prevent HTTP request smuggling.
pub fn determine_body_framing(
    headers: &HttpHeaders,
    is_request: bool,
    status_code: Option<u16>,
    request_method: Option<&str>,
) -> NetResult<BodyFraming> {
    if !is_request {
        if let Some(m) = request_method
            && m.eq_ignore_ascii_case("HEAD")
        {
            return Ok(BodyFraming::None);
        }
        if let Some(st) = status_code
            && ((100..200).contains(&st) || st == 204 || st == 304)
        {
            return Ok(BodyFraming::None);
        }
    }

    let te_values = headers.get_all("transfer-encoding");
    let cl_values = headers.get_all("content-length");

    // Smuggling defense (RFC 9112 §6.3): NEVER allow both Transfer-Encoding and Content-Length.
    if !te_values.is_empty() && !cl_values.is_empty() {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "conflicting Transfer-Encoding and Content-Length headers rejected (smuggling protection)",
        ));
    }

    if !te_values.is_empty() {
        let joined = te_values.join(",").to_ascii_lowercase();
        let tokens: Vec<&str> = joined
            .split(',')
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.is_empty() || tokens.last() != Some(&"chunked") {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("unsupported or malformed Transfer-Encoding: '{joined}'"),
            ));
        }
        if tokens.iter().filter(|&&t| t == "chunked").count() > 1 {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "duplicate chunked Transfer-Encoding rejected",
            ));
        }
        return Ok(BodyFraming::Chunked);
    }

    if !cl_values.is_empty() {
        let mut parsed_len: Option<usize> = None;
        for raw in cl_values {
            for part in raw.split(',') {
                let trimmed = part.trim();
                if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        format!("invalid Content-Length value: '{raw}'"),
                    ));
                }
                let val: usize = trimmed.parse().map_err(|_| {
                    NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        format!("Content-Length overflow: '{raw}'"),
                    )
                })?;
                if let Some(prev) = parsed_len {
                    if prev != val {
                        return Err(NetworkError::new(
                            NetworkErrorKind::HttpProtocolError,
                            "conflicting duplicate Content-Length headers rejected",
                        ));
                    }
                } else {
                    parsed_len = Some(val);
                }
            }
        }
        return Ok(BodyFraming::ContentLength(parsed_len.unwrap_or(0)));
    }

    if is_request {
        Ok(BodyFraming::None)
    } else {
        Ok(BodyFraming::UntilEof)
    }
}

/// Parse an HTTP/1.1 header section strictly (rejecting obs-fold, whitespace before colon, bare CR/LF).
pub fn parse_header_lines(lines: &[&str]) -> NetResult<HttpHeaders> {
    let mut headers = HttpHeaders::new();
    for &line in lines {
        if line.is_empty() {
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "obsolete line folding (obs-fold) rejected",
            ));
        }
        let (name, val) = line.split_once(':').ok_or_else(|| {
            NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "malformed HTTP header line missing ':'",
            )
        })?;
        // RFC 9112 §5.1: no whitespace allowed between field-name and colon.
        if name.is_empty() || name.ends_with([' ', '\t']) || !is_valid_http_token(name) {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("invalid HTTP header name '{name}'"),
            ));
        }
        let trimmed_val = val.trim_matches([' ', '\t']);
        if !is_valid_header_value(trimmed_val) {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("invalid HTTP header value for '{name}'"),
            ));
        }
        headers.append(name, trimmed_val)?;
    }
    Ok(headers)
}

/// Buffered reader over an `AsyncRead` stream for incremental HTTP parsing and streaming.
pub struct StreamBufReader<S> {
    stream: S,
    buf: Vec<u8>,
    pos: usize,
}

impl<S: AsyncRead + Unpin> StreamBufReader<S> {
    pub fn new(stream: S) -> Self {
        Self {
            stream,
            buf: Vec::with_capacity(8192),
            pos: 0,
        }
    }

    pub fn into_inner(self) -> S {
        self.stream
    }

    pub fn buffered_len(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    pub async fn write_all_inner(&mut self, data: &[u8]) -> NetResult<()>
    where
        S: crate::async_rt::io::AsyncWrite + Unpin,
    {
        write_all_stream(&mut self.stream, data).await?;
        let _ = self.stream.flush().await;
        Ok(())
    }

    fn compact(&mut self) {
        if self.pos > 0 {
            if self.pos >= self.buf.len() {
                self.buf.clear();
                self.pos = 0;
            } else if self.pos >= 4096 {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
        }
    }

    /// Read bytes until `\r\n\r\n` with strict size cap (`max_header_bytes`) and bare-LF rejection.
    pub async fn read_header_block(
        &mut self,
        max_header_bytes: usize,
    ) -> NetResult<Option<Vec<u8>>> {
        loop {
            let unread = &self.buf[self.pos..];
            if let Some(end_idx) = find_subsequence(unread, b"\r\n\r\n") {
                let block = unread[..end_idx].to_vec();
                self.pos += end_idx + 4;
                self.compact();
                // Reject bare LF or bare CR inside header block.
                validate_crlf_only(&block)?;
                return Ok(Some(block));
            }
            if unread.len() > max_header_bytes {
                return Err(NetworkError::new(
                    NetworkErrorKind::HttpProtocolError,
                    format!("HTTP headers exceed maximum size ({max_header_bytes} bytes)"),
                ));
            }
            let mut tmp = [0u8; 4096];
            let n = self
                .stream
                .read(&mut tmp)
                .await
                .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ReadError))?;
            if n == 0 {
                if self.buffered_len() == 0 {
                    return Ok(None); // Clean idle EOF between keep-alive requests.
                }
                return Err(NetworkError::new(
                    NetworkErrorKind::UnexpectedEof,
                    "unexpected EOF while reading HTTP headers",
                ));
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }

    /// Read a CRLF-terminated line up to `max_len` bytes.
    pub async fn read_crlf_line(&mut self, max_len: usize) -> NetResult<Vec<u8>> {
        loop {
            let unread = &self.buf[self.pos..];
            if let Some(idx) = find_subsequence(unread, b"\r\n") {
                let line = unread[..idx].to_vec();
                self.pos += idx + 2;
                self.compact();
                if line.contains(&b'\r') || line.contains(&b'\n') {
                    return Err(NetworkError::new(
                        NetworkErrorKind::HttpProtocolError,
                        "bare CR/LF inside HTTP line",
                    ));
                }
                return Ok(line);
            }
            if unread.len() > max_len {
                return Err(NetworkError::new(
                    NetworkErrorKind::HttpProtocolError,
                    "HTTP line exceeded maximum length",
                ));
            }
            let mut tmp = [0u8; 4096];
            let n = self
                .stream
                .read(&mut tmp)
                .await
                .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ReadError))?;
            if n == 0 {
                return Err(NetworkError::new(
                    NetworkErrorKind::UnexpectedEof,
                    "unexpected EOF while reading CRLF line",
                ));
            }
            self.buf.extend_from_slice(&tmp[..n]);
        }
    }

    /// Read up to `max_bytes` bytes immediately available or from the stream (for streaming).
    pub async fn read_chunk(&mut self, max_bytes: usize) -> NetResult<Vec<u8>> {
        if self.pos < self.buf.len() {
            let avail = (self.buf.len() - self.pos).min(max_bytes);
            let out = self.buf[self.pos..self.pos + avail].to_vec();
            self.pos += avail;
            self.compact();
            return Ok(out);
        }
        let mut tmp = vec![0u8; max_bytes.clamp(1, 65_536)];
        let n = self
            .stream
            .read(&mut tmp)
            .await
            .map_err(|e| NetworkError::from_io(e, NetworkErrorKind::ReadError))?;
        tmp.truncate(n);
        Ok(tmp)
    }

    /// Read exactly `len` bytes.
    pub async fn read_exact_vec(&mut self, len: usize) -> NetResult<Vec<u8>> {
        let mut out = Vec::with_capacity(len.min(65_536));
        while out.len() < len {
            let remaining = len - out.len();
            let chunk = self.read_chunk(remaining).await?;
            if chunk.is_empty() {
                return Err(NetworkError::new(
                    NetworkErrorKind::UnexpectedEof,
                    "unexpected EOF while reading fixed-length HTTP body",
                ));
            }
            out.extend_from_slice(&chunk);
        }
        Ok(out)
    }

    /// Read a full HTTP body according to `BodyFraming` with strict `max_body_bytes` cap.
    pub async fn read_body(
        &mut self,
        framing: BodyFraming,
        max_body_bytes: usize,
    ) -> NetResult<Vec<u8>> {
        match framing {
            BodyFraming::None => Ok(Vec::new()),
            BodyFraming::ContentLength(len) => {
                if len > max_body_bytes {
                    return Err(NetworkError::resource_limit(format!(
                        "HTTP body size {len} exceeds limit {max_body_bytes}"
                    )));
                }
                self.read_exact_vec(len).await
            }
            BodyFraming::Chunked => {
                let mut body = Vec::new();
                loop {
                    let size_line = self.read_crlf_line(1024).await?;
                    let size_str = std::str::from_utf8(&size_line).map_err(|_| {
                        NetworkError::new(
                            NetworkErrorKind::HttpProtocolError,
                            "non-UTF8 chunk size line",
                        )
                    })?;
                    // Strip optional chunk extensions (`;ext=val`).
                    let hex_part = size_str.split(';').next().unwrap_or("").trim();
                    if hex_part.is_empty() || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
                        return Err(NetworkError::new(
                            NetworkErrorKind::HttpProtocolError,
                            format!("invalid chunk size: '{size_str}'"),
                        ));
                    }
                    let chunk_len = usize::from_str_radix(hex_part, 16).map_err(|_| {
                        NetworkError::new(
                            NetworkErrorKind::HttpProtocolError,
                            format!("chunk size overflow: '{hex_part}'"),
                        )
                    })?;
                    if chunk_len == 0 {
                        // Consume optional trailers up to empty CRLF line.
                        loop {
                            let trailer = self.read_crlf_line(4096).await?;
                            if trailer.is_empty() {
                                break;
                            }
                        }
                        break;
                    }
                    if body.len().saturating_add(chunk_len) > max_body_bytes {
                        return Err(NetworkError::resource_limit(format!(
                            "chunked HTTP body exceeds limit {max_body_bytes}"
                        )));
                    }
                    let chunk = self.read_exact_vec(chunk_len).await?;
                    body.extend_from_slice(&chunk);
                    let crlf = self.read_exact_vec(2).await?;
                    if crlf != b"\r\n" {
                        return Err(NetworkError::new(
                            NetworkErrorKind::HttpProtocolError,
                            "missing CRLF after HTTP chunk payload",
                        ));
                    }
                }
                Ok(body)
            }
            BodyFraming::UntilEof => {
                let mut body = Vec::new();
                loop {
                    let chunk = self.read_chunk(16_384).await?;
                    if chunk.is_empty() {
                        break;
                    }
                    if body.len().saturating_add(chunk.len()) > max_body_bytes {
                        return Err(NetworkError::resource_limit(format!(
                            "HTTP response body exceeds limit {max_body_bytes}"
                        )));
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(body)
            }
        }
    }
}

/// Incremental streaming HTTP/1.1 response reader (avoids buffering whole large responses).
pub struct StreamingHttpResponse {
    pub status: u16,
    pub reason: String,
    pub version: String,
    pub headers: HttpHeaders,
    pub final_url: String,
    reader: Option<StreamBufReader<NetStream>>,
    framing: BodyFraming,
    remaining: usize,
    chunk_remaining: usize,
    done: bool,
    keep_alive: bool,
    pool: Option<Arc<ConnectionPool>>,
    pool_key: Option<PoolKey>,
    created_at: Instant,
    slot_released: bool,
}

impl StreamingHttpResponse {
    /// Read the next incremental body chunk (`Ok(None)` signals clean end-of-body).
    pub async fn next_chunk(
        &mut self,
        max_bytes: usize,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<Option<Vec<u8>>> {
        if self.done {
            return Ok(None);
        }
        let max_bytes = max_bytes.clamp(1, 1024 * 1024);
        let fut = async {
            let Some(reader) = self.reader.as_mut() else {
                self.done = true;
                return Ok(None);
            };
            match self.framing {
                BodyFraming::None => {
                    self.done = true;
                    Ok(None)
                }
                BodyFraming::ContentLength(_) => {
                    if self.remaining == 0 {
                        self.done = true;
                        return Ok(None);
                    }
                    let want = self.remaining.min(max_bytes);
                    let chunk = reader.read_chunk(want).await?;
                    if chunk.is_empty() {
                        return Err(NetworkError::new(
                            NetworkErrorKind::UnexpectedEof,
                            "unexpected EOF during streaming Content-Length body",
                        ));
                    }
                    self.remaining -= chunk.len();
                    if self.remaining == 0 {
                        self.done = true;
                    }
                    Ok(Some(chunk))
                }
                BodyFraming::Chunked => {
                    if self.chunk_remaining == 0 {
                        let line = reader.read_crlf_line(1024).await?;
                        let size_str = std::str::from_utf8(&line).map_err(|_| {
                            NetworkError::new(
                                NetworkErrorKind::HttpProtocolError,
                                "non-UTF8 chunk size",
                            )
                        })?;
                        let hex = size_str.split(';').next().unwrap_or("").trim();
                        let len = usize::from_str_radix(hex, 16).map_err(|_| {
                            NetworkError::new(
                                NetworkErrorKind::HttpProtocolError,
                                format!("invalid chunk size '{size_str}'"),
                            )
                        })?;
                        if len == 0 {
                            loop {
                                let trailer = reader.read_crlf_line(4096).await?;
                                if trailer.is_empty() {
                                    break;
                                }
                            }
                            self.done = true;
                            return Ok(None);
                        }
                        self.chunk_remaining = len;
                    }
                    let want = self.chunk_remaining.min(max_bytes);
                    let chunk = reader.read_chunk(want).await?;
                    if chunk.is_empty() {
                        return Err(NetworkError::new(
                            NetworkErrorKind::UnexpectedEof,
                            "unexpected EOF inside HTTP chunk",
                        ));
                    }
                    self.chunk_remaining -= chunk.len();
                    if self.chunk_remaining == 0 {
                        let crlf = reader.read_exact_vec(2).await?;
                        if crlf != b"\r\n" {
                            return Err(NetworkError::new(
                                NetworkErrorKind::HttpProtocolError,
                                "missing CRLF terminator after chunk",
                            ));
                        }
                    }
                    Ok(Some(chunk))
                }
                BodyFraming::UntilEof => {
                    let chunk = reader.read_chunk(max_bytes).await?;
                    if chunk.is_empty() {
                        self.done = true;
                        Ok(None)
                    } else {
                        Ok(Some(chunk))
                    }
                }
            }
        };

        run_with_timeout_and_cancel(
            fut,
            None,
            NetworkErrorKind::ReadTimeout,
            cancel,
            "http_stream_chunk",
        )
        .await
    }

    /// Finish the stream and return the healthy connection to the pool when eligible.
    pub fn finish(mut self) {
        if let (true, true, Some(pool), Some(key), Some(reader)) = (
            self.done,
            self.keep_alive,
            self.pool.take(),
            self.pool_key.take(),
            self.reader.take(),
        ) {
            if !self.slot_released {
                self.slot_released = true;
                pool.release_active_slot();
            }
            let stream = reader.into_inner();
            pool.put_back(key, stream, self.created_at);
        } else if let Some(pool) = self.pool.take()
            && !self.slot_released
        {
            self.slot_released = true;
            pool.release_active_slot();
        }
    }
}

impl Drop for StreamingHttpResponse {
    fn drop(&mut self) {
        if let Some(pool) = self.pool.take()
            && !self.slot_released
        {
            self.slot_released = true;
            pool.release_active_slot();
        }
    }
}

/// Configuration for `HttpClient`.
#[derive(Clone)]
pub struct HttpClientConfig {
    pub default_timeout: Option<Duration>,
    pub connect_timeout: Option<Duration>,
    pub redirect_policy: RedirectPolicy,
    pub tls: TlsClientConfig,
    pub pool: PoolConfig,
    pub limits: ResourceLimits,
    pub user_agent: String,
    pub keep_alive: bool,
    pub version_policy: HttpVersionPolicy,
    pub cookie_jar: Option<CookieJar>,
    pub retry_policy: RetryPolicy,
    pub response_cache: Option<ResponseCache>,
    pub auto_decompress: bool,
    pub budget: BudgetPolicy,
}

impl Default for HttpClientConfig {
    fn default() -> Self {
        Self {
            default_timeout: Some(Duration::from_secs(30)),
            connect_timeout: Some(Duration::from_secs(15)),
            redirect_policy: RedirectPolicy::default(),
            tls: TlsClientConfig::default(),
            pool: PoolConfig::default(),
            limits: ResourceLimits::default(),
            user_agent: "AdeshLang-HTTP/21".to_string(),
            keep_alive: true,
            version_policy: HttpVersionPolicy::Auto,
            cookie_jar: None,
            retry_policy: RetryPolicy::none(),
            response_cache: None,
            auto_decompress: true,
            budget: BudgetPolicy::default(),
        }
    }
}

/// Asynchronous unified HTTP/1.1 + HTTP/2 (ALPN) + HTTP/3 (QUIC) client with DNS
/// resolution, TLS, redirect handling, cookies, retries, caching, compression, and pooling.
pub struct HttpClient {
    config: HttpClientConfig,
    pool: Arc<ConnectionPool>,
    dns: Option<Arc<AsyncDnsResolver>>,
    h2_sessions: Arc<Mutex<HashMap<PoolKey, Http2Client>>>,
}

impl HttpClient {
    pub fn new(config: HttpClientConfig) -> Self {
        let pool = Arc::new(ConnectionPool::new(config.pool.clone()));
        Self {
            config,
            pool,
            dns: None,
            h2_sessions: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn with_dns_resolver(mut self, resolver: Arc<AsyncDnsResolver>) -> Self {
        self.dns = Some(resolver);
        self
    }

    pub fn pool(&self) -> &Arc<ConnectionPool> {
        &self.pool
    }

    pub fn shutdown(&self) {
        self.pool.shutdown();
        if let Ok(mut guard) = self.h2_sessions.lock() {
            guard.clear();
        }
    }

    /// Execute an HTTP request with configured protocol policy, retries, cookies, cache,
    /// redirects, and transparent gzip/deflate decompression.
    pub async fn send(
        &self,
        request: HttpRequest,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<HttpResponse> {
        let started = Instant::now();
        if request.body.len() > self.config.budget.max_request_bytes {
            return Err(NetworkError::resource_limit(format!(
                "HTTP request body {} exceeds budget limit {}",
                request.body.len(),
                self.config.budget.max_request_bytes
            )));
        }

        let effective_url = request.effective_url();
        if let Some(ref cache) = self.config.response_cache
            && let Some(cached) = cache.get(&request.method, &effective_url)
        {
            return Ok(cached);
        }

        let metrics = global_net_metrics();
        metrics.active_http_requests.fetch_add(1, Ordering::Relaxed);
        metrics.total_http_requests.fetch_add(1, Ordering::Relaxed);

        struct ActiveGuard;
        impl Drop for ActiveGuard {
            fn drop(&mut self) {
                global_net_metrics()
                    .active_http_requests
                    .fetch_sub(1, Ordering::Relaxed);
            }
        }
        let _active_guard = ActiveGuard;

        let overall_timeout = request.timeout.or(self.config.default_timeout);
        let fut = self.send_with_retries(request, cancel, started);
        let res = run_with_timeout_and_cancel(
            fut,
            overall_timeout,
            NetworkErrorKind::ReadTimeout,
            cancel,
            "http_request",
        )
        .await;

        let elapsed_us = started.elapsed().as_micros() as u64;
        metrics
            .http_request_duration_us
            .fetch_add(elapsed_us, Ordering::Relaxed);
        match &res {
            Ok(resp) => {
                metrics.record_http_status(resp.status);
                metrics.record_trace(
                    NetTraceCategory::Http,
                    "request",
                    &resp.final_url,
                    elapsed_us,
                    &resp.status.to_string(),
                );
            }
            Err(e) => {
                metrics.record_trace(NetTraceCategory::Http, "request", "", elapsed_us, e.code());
            }
        }
        res
    }

    async fn send_with_retries(
        &self,
        request: HttpRequest,
        cancel: Option<&AsyncCancellationToken>,
        started: Instant,
    ) -> NetResult<HttpResponse> {
        let max_attempts = if self
            .config
            .retry_policy
            .is_method_retryable(&request.method)
        {
            self.config.retry_policy.max_retries + 1
        } else {
            1
        };
        let cache_key_url = request.effective_url();
        let req_method = request.method.clone();

        for attempt in 0..max_attempts {
            let res = self
                .send_with_redirects(request.clone(), cancel, started)
                .await;
            match res {
                Ok(mut resp) => {
                    if self
                        .config
                        .retry_policy
                        .retry_statuses
                        .contains(&resp.status)
                        && attempt + 1 < max_attempts
                    {
                        sleep(self.config.retry_policy.delay_for_attempt(attempt)).await;
                        continue;
                    }
                    if self.config.auto_decompress {
                        resp =
                            maybe_decompress_response(resp, self.config.limits.max_response_bytes)?;
                    }
                    if let Some(ref cache) = self.config.response_cache {
                        cache.put(&req_method, &cache_key_url, &resp);
                    }
                    return Ok(resp);
                }
                Err(err) => {
                    let retryable_err = matches!(
                        err.kind,
                        NetworkErrorKind::ConnectionTimeout
                            | NetworkErrorKind::ReadTimeout
                            | NetworkErrorKind::ConnectionReset
                            | NetworkErrorKind::UnexpectedEof
                    );
                    if retryable_err && attempt + 1 < max_attempts {
                        sleep(self.config.retry_policy.delay_for_attempt(attempt)).await;
                        continue;
                    }
                    return Err(err);
                }
            }
        }
        unreachable!("retry loop always returns")
    }

    /// Execute an HTTP/1.1 request and return an incremental `StreamingHttpResponse`.
    pub async fn send_streaming(
        &self,
        request: HttpRequest,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<StreamingHttpResponse> {
        if !is_valid_http_token(&request.method) {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("invalid HTTP method: '{}'", request.method),
            ));
        }
        let parsed = ParsedUrl::parse(&request.effective_url())?;
        let key = PoolKey::new(parsed.is_tls(), parsed.host.clone(), parsed.port);
        let (mut stream, created_at) = self
            .checkout_or_dial(&parsed, &key, request.connect_timeout, cancel)
            .await?;

        let wire = encode_http1_request(
            &request.method,
            &parsed,
            &request.headers,
            &request.body,
            &self.config.user_agent,
            self.config.keep_alive,
            false,
        );
        if let Err(e) = write_all_stream(&mut stream, &wire).await {
            self.pool.release_active_slot();
            return Err(e);
        }
        let _ = stream.flush().await;

        let mut reader = StreamBufReader::new(stream);
        let Some(head_bytes) = reader
            .read_header_block(self.config.limits.max_header_bytes)
            .await?
        else {
            self.pool.release_active_slot();
            return Err(NetworkError::new(
                NetworkErrorKind::UnexpectedEof,
                "server closed connection before sending HTTP status line",
            ));
        };
        let (version, status, reason, headers) = parse_status_and_headers(&head_bytes)?;
        let framing = determine_body_framing(&headers, false, Some(status), Some(&request.method))?;
        let keep_alive = self.config.keep_alive
            && !header_has_token(&headers, "connection", "close")
            && framing != BodyFraming::UntilEof;
        let remaining = match framing {
            BodyFraming::ContentLength(n) => n,
            _ => 0,
        };
        let done = framing == BodyFraming::None;

        Ok(StreamingHttpResponse {
            status,
            reason,
            version,
            headers,
            final_url: parsed.to_url_string(),
            reader: Some(reader),
            framing,
            remaining,
            chunk_remaining: 0,
            done,
            keep_alive,
            pool: Some(Arc::clone(&self.pool)),
            pool_key: Some(key),
            created_at,
            slot_released: false,
        })
    }

    /// Execute an HTTP/1.1 streaming upload using chunked transfer encoding from a list/iterator of chunks.
    pub async fn send_chunked_upload<I>(
        &self,
        mut request: HttpRequest,
        chunks: I,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<HttpResponse>
    where
        I: IntoIterator<Item = Vec<u8>>,
    {
        let started = Instant::now();
        if !is_valid_http_token(&request.method) {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("invalid HTTP method: '{}'", request.method),
            ));
        }
        request.headers.remove("content-length");
        let parsed = ParsedUrl::parse(&request.effective_url())?;
        let key = PoolKey::new(parsed.is_tls(), parsed.host.clone(), parsed.port);
        let (mut stream, created_at) = self
            .checkout_or_dial(&parsed, &key, request.connect_timeout, cancel)
            .await?;

        let head = encode_http1_request(
            &request.method,
            &parsed,
            &request.headers,
            &[],
            &self.config.user_agent,
            self.config.keep_alive,
            true,
        );
        if let Err(e) = write_all_stream(&mut stream, &head).await {
            self.pool.release_active_slot();
            return Err(e);
        }

        for chunk in chunks {
            if let Some(tok) = cancel
                && tok.is_cancelled()
            {
                self.pool.release_active_slot();
                return Err(NetworkError::cancelled("http_chunked_upload"));
            }
            if chunk.is_empty() {
                continue;
            }
            let prefix = format!("{:x}\r\n", chunk.len());
            if let Err(e) = write_all_stream(&mut stream, prefix.as_bytes()).await {
                self.pool.release_active_slot();
                return Err(e);
            }
            if let Err(e) = write_all_stream(&mut stream, &chunk).await {
                self.pool.release_active_slot();
                return Err(e);
            }
            if let Err(e) = write_all_stream(&mut stream, b"\r\n").await {
                self.pool.release_active_slot();
                return Err(e);
            }
        }
        if let Err(e) = write_all_stream(&mut stream, b"0\r\n\r\n").await {
            self.pool.release_active_slot();
            return Err(e);
        }
        let _ = stream.flush().await;

        let mut reader = StreamBufReader::new(stream);
        let Some(head_bytes) = reader
            .read_header_block(self.config.limits.max_header_bytes)
            .await?
        else {
            self.pool.release_active_slot();
            return Err(NetworkError::new(
                NetworkErrorKind::UnexpectedEof,
                "EOF waiting for upload response",
            ));
        };
        let (version, status, reason, headers) = parse_status_and_headers(&head_bytes)?;
        let framing = determine_body_framing(&headers, false, Some(status), Some(&request.method))?;
        let body = reader
            .read_body(framing, self.config.limits.max_response_bytes)
            .await?;
        let keep_alive = self.config.keep_alive
            && !header_has_token(&headers, "connection", "close")
            && framing != BodyFraming::UntilEof;
        self.pool.release_active_slot();
        if keep_alive {
            self.pool.put_back(key, reader.into_inner(), created_at);
        }

        Ok(HttpResponse {
            status,
            reason,
            version,
            headers,
            body,
            final_url: parsed.to_url_string(),
            redirect_count: 0,
            duration_us: started.elapsed().as_micros() as u64,
        })
    }

    async fn send_with_redirects(
        &self,
        mut req: HttpRequest,
        cancel: Option<&AsyncCancellationToken>,
        started: Instant,
    ) -> NetResult<HttpResponse> {
        if !is_valid_http_token(&req.method) {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("invalid HTTP method: '{}'", req.method),
            ));
        }

        let mut current_url = ParsedUrl::parse(&req.effective_url())?;
        req.query_params.clear();
        let mut redirect_count = 0usize;

        loop {
            let mut hop_headers = req.headers.clone();
            if self.config.auto_decompress && hop_headers.get("accept-encoding").is_none() {
                let _ = hop_headers.insert("accept-encoding", "gzip, deflate");
            }
            if let Some(ref jar) = self.config.cookie_jar
                && hop_headers.get("cookie").is_none()
                && let Some(cookie_str) = jar.cookie_header_for(&current_url)
            {
                let _ = hop_headers.insert("cookie", cookie_str);
            }

            let (resp, _reused) = self
                .execute_single_hop(
                    &req.method,
                    &current_url,
                    &hop_headers,
                    &req.body,
                    req.connect_timeout,
                    cancel,
                )
                .await?;

            if let Some(ref jar) = self.config.cookie_jar {
                jar.store_from_response(&current_url, &resp.headers);
            }

            let is_redirect = matches!(resp.status, 301 | 302 | 303 | 307 | 308);
            if !is_redirect {
                let mut final_resp = resp;
                final_resp.final_url = current_url.to_url_string();
                final_resp.redirect_count = redirect_count;
                final_resp.duration_us = started.elapsed().as_micros() as u64;
                return Ok(final_resp);
            }

            let max_redirects = match self.config.redirect_policy {
                RedirectPolicy::None => {
                    let mut final_resp = resp;
                    final_resp.final_url = current_url.to_url_string();
                    final_resp.redirect_count = redirect_count;
                    final_resp.duration_us = started.elapsed().as_micros() as u64;
                    return Ok(final_resp);
                }
                RedirectPolicy::Limited(n) => n,
            };

            let Some(location) = resp.headers.get("location") else {
                let mut final_resp = resp;
                final_resp.final_url = current_url.to_url_string();
                final_resp.redirect_count = redirect_count;
                final_resp.duration_us = started.elapsed().as_micros() as u64;
                return Ok(final_resp);
            };

            if redirect_count >= max_redirects {
                return Err(NetworkError::new(
                    NetworkErrorKind::HttpError,
                    format!("maximum redirect limit ({max_redirects}) exceeded"),
                ));
            }

            let next_url = current_url.resolve_redirect(location)?;
            // Security: strip sensitive credentials on cross-origin redirects!
            if next_url.origin_tuple() != current_url.origin_tuple() {
                req.headers.strip_sensitive();
            }

            // RFC 9110 §15.4 redirect method semantics:
            match resp.status {
                303 => {
                    if req.method != "GET" && req.method != "HEAD" {
                        req.method = "GET".to_string();
                        req.body.clear();
                        req.headers.remove("content-length");
                        req.headers.remove("content-type");
                    }
                }
                301 | 302 => {
                    if req.method == "POST" {
                        req.method = "GET".to_string();
                        req.body.clear();
                        req.headers.remove("content-length");
                        req.headers.remove("content-type");
                    }
                }
                307 | 308 => {
                    // Preserve method and body verbatim.
                }
                _ => {}
            }

            current_url = next_url;
            redirect_count += 1;
        }
    }

    async fn execute_single_hop(
        &self,
        method: &str,
        url: &ParsedUrl,
        headers: &HttpHeaders,
        body: &[u8],
        connect_timeout: Option<Duration>,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<(HttpResponse, bool)> {
        let key = PoolKey::new(url.is_tls(), url.host.clone(), url.port);

        // HTTP/3 (QUIC) path when requested by policy.
        if url.is_tls()
            && matches!(
                self.config.version_policy,
                HttpVersionPolicy::Http3Only | HttpVersionPolicy::Http3Preferred
            )
        {
            let h3_client = Http3Client::new(self.config.tls.clone());
            let mut h3_req =
                HttpRequest::new(method, url.to_url_string()).body_bytes(body.to_vec());
            h3_req.headers = headers.clone();
            match h3_client.request(&h3_req, cancel).await {
                Ok(resp) => return Ok((resp, false)),
                Err(e) if self.config.version_policy == HttpVersionPolicy::Http3Only => {
                    return Err(e);
                }
                Err(_) => {
                    // Http3Preferred: gracefully fall through to H2/H1.
                }
            }
        }

        // Check cached multiplexed HTTP/2 session when policy allows H2.
        if !matches!(
            self.config.version_policy,
            HttpVersionPolicy::Http1Only | HttpVersionPolicy::Http3Only
        ) {
            let cached_h2 = self
                .h2_sessions
                .lock()
                .ok()
                .and_then(|g| g.get(&key).filter(|c| !c.is_closed()).cloned());
            if let Some(h2) = cached_h2 {
                let resp = h2
                    .request(
                        method,
                        &url.path_and_query(),
                        headers.clone(),
                        body.to_vec(),
                        self.config.default_timeout,
                        cancel,
                    )
                    .await?;
                return Ok((resp, true));
            }
        }

        // Explicit Http2Only path (TLS ALPN `h2` or cleartext `h2c`).
        if self.config.version_policy == HttpVersionPolicy::Http2Only {
            let addrs = if let Some(custom_dns) = &self.dns {
                custom_dns
                    .lookup_socket_addrs(&url.host, url.port, cancel)
                    .await?
            } else {
                global_dns_resolver()
                    .lookup_socket_addrs(&url.host, url.port, cancel)
                    .await?
            };
            let addr = *addrs.first().ok_or_else(|| {
                NetworkError::new(
                    NetworkErrorKind::ResolveFailed,
                    format!("no IP address resolved for '{}'", url.host),
                )
            })?;
            let h2 = if url.is_tls() {
                match Http2Client::connect_tls(addr, &url.host, self.config.tls.clone(), cancel)
                    .await?
                {
                    crate::net::http2::Http2ConnectOutcome::Http2(c) => c,
                    crate::net::http2::Http2ConnectOutcome::FallbackHttp1(_) => {
                        return Err(NetworkError::new(
                            NetworkErrorKind::HttpProtocolError,
                            format!("server '{}' did not negotiate ALPN h2", url.host),
                        ));
                    }
                }
            } else {
                Http2Client::connect_h2c(addr, &url.host_header(), cancel).await?
            };
            if let Ok(mut g) = self.h2_sessions.lock() {
                g.insert(key.clone(), h2.clone());
            }
            let resp = h2
                .request(
                    method,
                    &url.path_and_query(),
                    headers.clone(),
                    body.to_vec(),
                    self.config.default_timeout,
                    cancel,
                )
                .await?;
            return Ok((resp, false));
        }

        // Retry once if a reused pooled connection was closed concurrently by the server.
        for attempt in 0..2 {
            let slot = ActiveSlotGuard::new(Arc::clone(&self.pool))?;
            let (mut stream, created_at, reused) = if attempt == 0 {
                if let Some(co) = self.pool.checkout(&key) {
                    (co.stream, co.created_at, true)
                } else {
                    self.pool.record_miss(&url.host);
                    match self.dial_stream(url, connect_timeout, cancel).await {
                        Ok(s) => (s, Instant::now(), false),
                        Err(e) => {
                            slot.release();
                            return Err(e);
                        }
                    }
                }
            } else {
                self.pool.record_miss(&url.host);
                match self.dial_stream(url, connect_timeout, cancel).await {
                    Ok(s) => (s, Instant::now(), false),
                    Err(e) => {
                        slot.release();
                        return Err(e);
                    }
                }
            };

            // If Auto policy negotiated ALPN `h2`, seamlessly upgrade to multiplexed HTTP/2!
            if self.config.version_policy == HttpVersionPolicy::Auto
                && stream.alpn_protocol().as_deref() == Some("h2")
            {
                slot.release();
                let scheme = if url.is_tls() { "https" } else { "http" };
                let h2 = Http2Client::from_stream(stream, url.host_header(), scheme).await?;
                if let Ok(mut g) = self.h2_sessions.lock() {
                    g.insert(key.clone(), h2.clone());
                }
                let resp = h2
                    .request(
                        method,
                        &url.path_and_query(),
                        headers.clone(),
                        body.to_vec(),
                        self.config.default_timeout,
                        cancel,
                    )
                    .await?;
                return Ok((resp, false));
            }

            let wire = encode_http1_request(
                method,
                url,
                headers,
                body,
                &self.config.user_agent,
                self.config.keep_alive,
                false,
            );
            let write_res = write_all_stream(&mut stream, &wire).await;
            if let Err(e) = write_res {
                slot.release();
                drop(stream);
                if reused && attempt == 0 {
                    continue;
                }
                return Err(e);
            }
            let _ = stream.flush().await;

            let mut reader = StreamBufReader::new(stream);
            let head_res = reader
                .read_header_block(self.config.limits.max_header_bytes)
                .await;
            let head_bytes = match head_res {
                Ok(Some(b)) => b,
                Ok(None) => {
                    slot.release();
                    drop(reader);
                    if reused && attempt == 0 {
                        continue;
                    }
                    return Err(NetworkError::new(
                        NetworkErrorKind::UnexpectedEof,
                        "connection closed before HTTP response headers",
                    ));
                }
                Err(e) => {
                    slot.release();
                    drop(reader);
                    if reused && attempt == 0 {
                        continue;
                    }
                    return Err(e);
                }
            };

            let (version, status, reason, resp_headers) =
                match parse_status_and_headers(&head_bytes) {
                    Ok(v) => v,
                    Err(e) => {
                        slot.release();
                        return Err(e);
                    }
                };
            let framing =
                match determine_body_framing(&resp_headers, false, Some(status), Some(method)) {
                    Ok(f) => f,
                    Err(e) => {
                        slot.release();
                        return Err(e);
                    }
                };
            let resp_body = match reader
                .read_body(framing, self.config.limits.max_response_bytes)
                .await
            {
                Ok(b) => b,
                Err(e) => {
                    slot.release();
                    return Err(e);
                }
            };

            let keep_alive = self.config.keep_alive
                && !header_has_token(&resp_headers, "connection", "close")
                && framing != BodyFraming::UntilEof
                && reader.buffered_len() == 0;

            slot.release();
            if keep_alive {
                self.pool.put_back(key, reader.into_inner(), created_at);
            }

            return Ok((
                HttpResponse {
                    status,
                    reason,
                    version,
                    headers: resp_headers,
                    body: resp_body,
                    final_url: String::new(),
                    redirect_count: 0,
                    duration_us: 0,
                },
                reused,
            ));
        }

        Err(NetworkError::new(
            NetworkErrorKind::ConnectionReset,
            "failed to execute HTTP request after stale connection retry",
        ))
    }

    async fn checkout_or_dial(
        &self,
        url: &ParsedUrl,
        key: &PoolKey,
        connect_timeout: Option<Duration>,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<(NetStream, Instant)> {
        // Slot is held by the caller via StreamingHttpResponse / send_chunked_upload
        // release paths; acquire here and only release on dial failure.
        self.pool.acquire_active_slot()?;
        if let Some(co) = self.pool.checkout(key) {
            return Ok((co.stream, co.created_at));
        }
        self.pool.record_miss(&url.host);
        match self.dial_stream(url, connect_timeout, cancel).await {
            Ok(s) => Ok((s, Instant::now())),
            Err(e) => {
                self.pool.release_active_slot();
                Err(e)
            }
        }
    }

    async fn dial_stream(
        &self,
        url: &ParsedUrl,
        connect_timeout: Option<Duration>,
        cancel: Option<&AsyncCancellationToken>,
    ) -> NetResult<NetStream> {
        let addrs = if let Some(custom_dns) = &self.dns {
            custom_dns
                .lookup_socket_addrs(&url.host, url.port, cancel)
                .await?
        } else {
            global_dns_resolver()
                .lookup_socket_addrs(&url.host, url.port, cancel)
                .await?
        };
        let sock_cfg = SocketConfig {
            connect_timeout: connect_timeout.or(self.config.connect_timeout),
            ..SocketConfig::default()
        };

        let mut last_err = None;
        let mut tcp = None;
        for addr in addrs {
            match TcpConnection::connect_addr(addr, sock_cfg.clone(), cancel).await {
                Ok(c) => {
                    tcp = Some(c);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let tcp = tcp.ok_or_else(|| {
            last_err.unwrap_or_else(|| {
                NetworkError::new(
                    NetworkErrorKind::ConnectionRefused,
                    format!("unable to connect to {}:{}", url.host, url.port),
                )
            })
        })?;

        if url.is_tls() {
            let mut tls_cfg = self.config.tls.clone();
            if matches!(
                self.config.version_policy,
                HttpVersionPolicy::Auto | HttpVersionPolicy::Http3Preferred
            ) && tls_cfg.alpn_protocols == vec![b"http/1.1".to_vec()]
            {
                tls_cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
            } else if self.config.version_policy == HttpVersionPolicy::Http1Only {
                tls_cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
            }
            let tls = AsyncTlsStream::connect_over_tcp(tcp, &url.host, &tls_cfg, cancel).await?;
            Ok(NetStream::Tls(Box::new(tls)))
        } else {
            Ok(NetStream::Plain(tcp))
        }
    }
}

/// Encode an HTTP/1.1 request wire buffer.
pub fn encode_http1_request(
    method: &str,
    url: &ParsedUrl,
    headers: &HttpHeaders,
    body: &[u8],
    user_agent: &str,
    keep_alive: bool,
    chunked: bool,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(256 + body.len());
    out.extend_from_slice(format!("{method} {} HTTP/1.1\r\n", url.path_and_query()).as_bytes());
    if headers.get("host").is_none() {
        out.extend_from_slice(format!("Host: {}\r\n", url.host_header()).as_bytes());
    }
    if headers.get("user-agent").is_none() {
        out.extend_from_slice(format!("User-Agent: {user_agent}\r\n").as_bytes());
    }
    if headers.get("connection").is_none() {
        let conn = if keep_alive { "keep-alive" } else { "close" };
        out.extend_from_slice(format!("Connection: {conn}\r\n").as_bytes());
    }
    for (k, v) in headers.iter() {
        if chunked && k.eq_ignore_ascii_case("content-length") {
            continue;
        }
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    if chunked {
        if headers.get("transfer-encoding").is_none() {
            out.extend_from_slice(b"Transfer-Encoding: chunked\r\n");
        }
        out.extend_from_slice(b"\r\n");
    } else {
        if headers.get("content-length").is_none()
            && (!body.is_empty() || matches!(method, "POST" | "PUT" | "PATCH"))
        {
            out.extend_from_slice(format!("Content-Length: {}\r\n", body.len()).as_bytes());
        }
        out.extend_from_slice(b"\r\n");
        out.extend_from_slice(body);
    }
    out
}

/// Parse HTTP/1.1 status line and header lines strictly.
pub fn parse_status_and_headers(
    head_bytes: &[u8],
) -> NetResult<(String, u16, String, HttpHeaders)> {
    let text = std::str::from_utf8(head_bytes).map_err(|_| {
        NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "HTTP response header block is not valid UTF-8",
        )
    })?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next().ok_or_else(|| {
        NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "missing HTTP status line",
        )
    })?;
    let mut parts = status_line.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    let code_str = parts.next().unwrap_or("");
    let reason = parts.next().unwrap_or("").to_string();
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            format!("invalid HTTP response version: '{version}'"),
        ));
    }
    if code_str.len() != 3 || !code_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            format!("invalid HTTP status code: '{code_str}'"),
        ));
    }
    let status: u16 = code_str.parse().map_err(|_| {
        NetworkError::new(NetworkErrorKind::HttpProtocolError, "invalid status code")
    })?;
    let header_lines: Vec<&str> = lines.collect();
    let headers = parse_header_lines(&header_lines)?;
    Ok((version.to_string(), status, reason, headers))
}

/// Inbound server HTTP request.
#[derive(Debug, Clone)]
pub struct IncomingHttpRequest {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    pub version: String,
    pub headers: HttpHeaders,
    pub body: Vec<u8>,
    pub params: HashMap<String, String>,
    pub peer_addr: Option<SocketAddr>,
}

/// Parse HTTP/1.1 request line and headers strictly.
pub fn parse_request_and_headers(
    head_bytes: &[u8],
) -> NetResult<(String, String, Option<String>, String, HttpHeaders)> {
    let text = std::str::from_utf8(head_bytes).map_err(|_| {
        NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "HTTP request header block is not valid UTF-8",
        )
    })?;
    let mut lines = text.split("\r\n");
    let req_line = lines.next().ok_or_else(|| {
        NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "missing HTTP request line",
        )
    })?;
    let parts: Vec<&str> = req_line.split(' ').collect();
    if parts.len() != 3 {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            format!("malformed HTTP request line: '{req_line}'"),
        ));
    }
    let method = parts[0];
    let target = parts[1];
    let version = parts[2];
    if !is_valid_http_token(method) {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            format!("invalid HTTP method: '{method}'"),
        ));
    }
    if target.is_empty() || target.bytes().any(|b| b < 0x21 || b == 0x7F) {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "invalid HTTP request target",
        ));
    }
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            format!("unsupported HTTP version: '{version}'"),
        ));
    }

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_string(), Some(q.to_string())),
        None => (target.to_string(), None),
    };
    validate_percent_encoding(&path)?;
    if let Some(q) = &query {
        validate_percent_encoding(q)?;
    }

    let header_lines: Vec<&str> = lines.collect();
    let headers = parse_header_lines(&header_lines)?;

    // RFC 9112 §3.2: HTTP/1.1 requests MUST include exactly one Host header.
    if version == "HTTP/1.1" && headers.get_all("host").len() != 1 {
        return Err(NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            "HTTP/1.1 request must contain exactly one Host header",
        ));
    }

    Ok((
        method.to_string(),
        path,
        query,
        version.to_string(),
        headers,
    ))
}

/// Encode an HTTP/1.1 response wire buffer.
pub fn encode_http1_response(resp: &HttpResponse, keep_alive: bool) -> Vec<u8> {
    let reason = if resp.reason.is_empty() {
        default_reason_phrase(resp.status)
    } else {
        resp.reason.as_str()
    };
    let mut out = Vec::with_capacity(256 + resp.body.len());
    out.extend_from_slice(format!("HTTP/1.1 {} {reason}\r\n", resp.status).as_bytes());
    if resp.headers.get("connection").is_none() {
        let conn = if keep_alive { "keep-alive" } else { "close" };
        out.extend_from_slice(format!("Connection: {conn}\r\n").as_bytes());
    }
    for (k, v) in resp.headers.iter() {
        out.extend_from_slice(format!("{k}: {v}\r\n").as_bytes());
    }
    if resp.headers.get("content-length").is_none()
        && resp.headers.get("transfer-encoding").is_none()
    {
        out.extend_from_slice(format!("Content-Length: {}\r\n", resp.body.len()).as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(&resp.body);
    out
}

/// Async route handler signature.
pub type AsyncHttpHandler = Arc<
    dyn Fn(IncomingHttpRequest) -> Pin<Box<dyn Future<Output = HttpResponse> + Send>> + Send + Sync,
>;

struct RouteEntry {
    method: String,
    pattern: String,
    handler: AsyncHttpHandler,
}

/// Simple pattern-matching HTTP router supporting exact paths, `:param` segments, and `*` prefixes.
#[derive(Clone, Default)]
pub struct HttpRouter {
    routes: Vec<Arc<RouteEntry>>,
}

impl HttpRouter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn route<F, Fut>(&mut self, method: &str, pattern: &str, handler: F)
    where
        F: Fn(IncomingHttpRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HttpResponse> + Send + 'static,
    {
        let wrapped: AsyncHttpHandler = Arc::new(move |req| Box::pin(handler(req)));
        self.routes.push(Arc::new(RouteEntry {
            method: method.to_ascii_uppercase(),
            pattern: pattern.to_string(),
            handler: wrapped,
        }));
    }

    pub fn get<F, Fut>(&mut self, pattern: &str, handler: F)
    where
        F: Fn(IncomingHttpRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HttpResponse> + Send + 'static,
    {
        self.route("GET", pattern, handler);
    }

    pub fn post<F, Fut>(&mut self, pattern: &str, handler: F)
    where
        F: Fn(IncomingHttpRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HttpResponse> + Send + 'static,
    {
        self.route("POST", pattern, handler);
    }

    pub fn put<F, Fut>(&mut self, pattern: &str, handler: F)
    where
        F: Fn(IncomingHttpRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HttpResponse> + Send + 'static,
    {
        self.route("PUT", pattern, handler);
    }

    pub fn delete<F, Fut>(&mut self, pattern: &str, handler: F)
    where
        F: Fn(IncomingHttpRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HttpResponse> + Send + 'static,
    {
        self.route("DELETE", pattern, handler);
    }

    pub fn patch<F, Fut>(&mut self, pattern: &str, handler: F)
    where
        F: Fn(IncomingHttpRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HttpResponse> + Send + 'static,
    {
        self.route("PATCH", pattern, handler);
    }

    pub fn any<F, Fut>(&mut self, pattern: &str, handler: F)
    where
        F: Fn(IncomingHttpRequest) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = HttpResponse> + Send + 'static,
    {
        self.route("*", pattern, handler);
    }

    pub async fn dispatch(&self, mut req: IncomingHttpRequest) -> HttpResponse {
        if let Some((handler, params)) = self.match_route(&req.method, &req.path) {
            req.params = params;
            handler(req).await
        } else {
            HttpResponse::text(404, "Not Found")
        }
    }

    pub fn match_route(
        &self,
        method: &str,
        path: &str,
    ) -> Option<(AsyncHttpHandler, HashMap<String, String>)> {
        for r in &self.routes {
            if r.method != "*" && !r.method.eq_ignore_ascii_case(method) {
                continue;
            }
            if let Some(params) = match_path_pattern(&r.pattern, path) {
                return Some((Arc::clone(&r.handler), params));
            }
        }
        None
    }
}

fn match_path_pattern(pattern: &str, path: &str) -> Option<HashMap<String, String>> {
    if pattern == "*" || pattern == path {
        return Some(HashMap::new());
    }
    if let Some(prefix) = pattern.strip_suffix("/*")
        && (path == prefix || path.starts_with(&format!("{prefix}/")))
    {
        return Some(HashMap::new());
    }
    let pat_segs: Vec<&str> = pattern.trim_matches('/').split('/').collect();
    let path_segs: Vec<&str> = path.trim_matches('/').split('/').collect();
    if pat_segs.len() != path_segs.len() {
        return None;
    }
    let mut params = HashMap::new();
    for (p, s) in pat_segs.iter().zip(path_segs.iter()) {
        if let Some(name) = p.strip_prefix(':') {
            params.insert(name.to_string(), (*s).to_string());
        } else if let Some(name) = p.strip_prefix('{').and_then(|rest| rest.strip_suffix('}')) {
            params.insert(name.to_string(), (*s).to_string());
        } else if p != s {
            return None;
        }
    }
    Some(params)
}

/// Configuration for `HttpServer`.
#[derive(Clone)]
pub struct HttpServerConfig {
    pub socket: SocketConfig,
    pub limits: ResourceLimits,
    pub request_timeout: Duration,
    pub keep_alive: bool,
    pub max_keep_alive_requests: usize,
}

impl Default for HttpServerConfig {
    fn default() -> Self {
        Self {
            socket: SocketConfig::default(),
            limits: ResourceLimits::default(),
            request_timeout: Duration::from_secs(30),
            keep_alive: true,
            max_keep_alive_requests: 100,
        }
    }
}

enum ServerListener {
    Plain(TcpServer),
    Tls(AsyncTlsListener),
}

/// Asynchronous HTTP/1.1 & HTTPS server with routing, keep-alive, limits, and graceful shutdown.
pub struct HttpServer {
    listener: ServerListener,
    config: HttpServerConfig,
    router: Arc<HttpRouter>,
    shutdown: AsyncCancellationToken,
    stopped: AtomicBool,
}

impl HttpServer {
    pub fn bind(addr: SocketAddr, config: HttpServerConfig, router: HttpRouter) -> NetResult<Self> {
        let tcp = TcpServer::bind(
            addr,
            config.socket.clone(),
            config.limits.max_open_connections,
        )?;
        let shutdown = tcp.shutdown_token();
        Ok(Self {
            listener: ServerListener::Plain(tcp),
            config,
            router: Arc::new(router),
            shutdown,
            stopped: AtomicBool::new(false),
        })
    }

    pub fn bind_tls(
        addr: SocketAddr,
        config: HttpServerConfig,
        tls: &TlsServerConfig,
        router: HttpRouter,
    ) -> NetResult<Self> {
        let tls_listener = AsyncTlsListener::bind(
            addr,
            config.socket.clone(),
            config.limits.max_open_connections,
            tls,
        )?;
        let shutdown = tls_listener.shutdown_token();
        Ok(Self {
            listener: ServerListener::Tls(tls_listener),
            config,
            router: Arc::new(router),
            shutdown,
            stopped: AtomicBool::new(false),
        })
    }

    pub fn local_addr(&self) -> NetResult<SocketAddr> {
        match &self.listener {
            ServerListener::Plain(t) => t.local_addr(),
            ServerListener::Tls(t) => t.local_addr(),
        }
    }

    pub fn shutdown_token(&self) -> AsyncCancellationToken {
        self.shutdown.clone()
    }

    pub fn initiate_shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        match &self.listener {
            ServerListener::Plain(t) => t.initiate_shutdown(),
            ServerListener::Tls(t) => t.initiate_shutdown(),
        }
    }

    /// Run the server accept loop until `initiate_shutdown()` or cancellation is triggered.
    pub async fn run(&self) -> NetResult<()> {
        while !self.stopped.load(Ordering::Acquire) && !self.shutdown.is_cancelled() {
            let accepted: NetResult<(NetStream, SocketAddr)> = match &self.listener {
                ServerListener::Plain(t) => t
                    .accept(None, Some(&self.shutdown))
                    .await
                    .map(|(c, p)| (NetStream::Plain(c), p)),
                ServerListener::Tls(t) => t
                    .accept(None, Some(&self.shutdown))
                    .await
                    .map(|(c, p)| (NetStream::Tls(Box::new(c)), p)),
            };

            match accepted {
                Ok((stream, peer)) => {
                    let router = Arc::clone(&self.router);
                    let cfg = self.config.clone();
                    let shutdown = self.shutdown.clone();
                    drop(global_runtime().spawn(async move {
                        if stream.alpn_protocol().as_deref() == Some("h2") {
                            let _ = serve_h2_connection(stream, peer, router, shutdown).await;
                        } else {
                            let _ =
                                serve_http1_connection(stream, peer, router, cfg, shutdown).await;
                        }
                    }));
                }
                Err(e) if e.kind == NetworkErrorKind::Cancelled => break,
                Err(_) => {
                    // Transient handshake or accept error: keep serving other clients.
                    continue;
                }
            }
        }
        Ok(())
    }
}

async fn serve_http1_connection(
    stream: NetStream,
    peer: SocketAddr,
    router: Arc<HttpRouter>,
    cfg: HttpServerConfig,
    shutdown: AsyncCancellationToken,
) -> NetResult<()> {
    let mut reader = StreamBufReader::new(stream);
    let mut handled = 0usize;

    while handled < cfg.max_keep_alive_requests && !shutdown.is_cancelled() {
        let head_opt = match run_with_timeout_and_cancel(
            reader.read_header_block(cfg.limits.max_header_bytes),
            Some(cfg.request_timeout),
            NetworkErrorKind::ReadTimeout,
            Some(&shutdown),
            "http_server_read_headers",
        )
        .await
        {
            Ok(Some(b)) => b,
            Ok(None) => break, // Clean EOF
            Err(e) => {
                let status = match e.kind {
                    NetworkErrorKind::ReadTimeout => 408,
                    NetworkErrorKind::HttpProtocolError if e.message.contains("exceed maximum") => {
                        431
                    }
                    NetworkErrorKind::HttpProtocolError => 400,
                    _ => break,
                };
                let err_resp = HttpResponse::text(status, e.message);
                let wire = encode_http1_response(&err_resp, false);
                let mut s = reader.into_inner();
                let _ = write_all_stream(&mut s, &wire).await;
                let _ = s.shutdown_graceful().await;
                return Ok(());
            }
        };

        let (method, path, query, version, headers) = match parse_request_and_headers(&head_opt) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = HttpResponse::text(400, e.message);
                let wire = encode_http1_response(&err_resp, false);
                let mut s = reader.into_inner();
                let _ = write_all_stream(&mut s, &wire).await;
                let _ = s.shutdown_graceful().await;
                return Ok(());
            }
        };

        let framing = match determine_body_framing(&headers, true, None, Some(&method)) {
            Ok(f) => f,
            Err(e) => {
                let err_resp = HttpResponse::text(400, e.message);
                let wire = encode_http1_response(&err_resp, false);
                let mut s = reader.into_inner();
                let _ = write_all_stream(&mut s, &wire).await;
                let _ = s.shutdown_graceful().await;
                return Ok(());
            }
        };

        let body = match run_with_timeout_and_cancel(
            reader.read_body(framing, cfg.limits.max_request_bytes),
            Some(cfg.request_timeout),
            NetworkErrorKind::ReadTimeout,
            Some(&shutdown),
            "http_server_read_body",
        )
        .await
        {
            Ok(b) => b,
            Err(e) => {
                let status = if e.kind == NetworkErrorKind::ResourceLimitExceeded {
                    413
                } else if e.kind == NetworkErrorKind::ReadTimeout {
                    408
                } else {
                    400
                };
                let err_resp = HttpResponse::text(status, e.message);
                let wire = encode_http1_response(&err_resp, false);
                let mut s = reader.into_inner();
                let _ = write_all_stream(&mut s, &wire).await;
                let _ = s.shutdown_graceful().await;
                return Ok(());
            }
        };

        let client_wants_close = header_has_token(&headers, "connection", "close")
            || (version == "HTTP/1.0" && !header_has_token(&headers, "connection", "keep-alive"));
        let keep_alive = cfg.keep_alive
            && !client_wants_close
            && handled + 1 < cfg.max_keep_alive_requests
            && !shutdown.is_cancelled();

        let resp = if let Some((handler, params)) = router.match_route(&method, &path) {
            let req = IncomingHttpRequest {
                method: method.clone(),
                path,
                query,
                version,
                headers,
                body,
                params,
                peer_addr: Some(peer),
            };
            handler(req).await
        } else {
            HttpResponse::text(404, "Not Found")
        };

        let wire = encode_http1_response(&resp, keep_alive);
        if write_all_stream(&mut reader.stream, &wire).await.is_err() {
            break;
        }
        let _ = reader.stream.flush().await;
        handled += 1;

        if !keep_alive {
            break;
        }
    }

    let mut s = reader.into_inner();
    let _ = s.shutdown_graceful().await;
    Ok(())
}

fn header_has_token(headers: &HttpHeaders, name: &str, token: &str) -> bool {
    headers.get_all(name).iter().any(|v| {
        v.split(',')
            .any(|part| part.trim().eq_ignore_ascii_case(token))
    })
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn validate_crlf_only(block: &[u8]) -> NetResult<()> {
    let mut i = 0;
    while i < block.len() {
        if block[i] == b'\r' {
            if i + 1 >= block.len() || block[i + 1] != b'\n' {
                return Err(NetworkError::new(
                    NetworkErrorKind::HttpProtocolError,
                    "bare CR inside HTTP headers rejected",
                ));
            }
            i += 2;
        } else if block[i] == b'\n' {
            return Err(NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                "bare LF inside HTTP headers rejected",
            ));
        } else {
            i += 1;
        }
    }
    Ok(())
}
