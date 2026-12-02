//! Phase 21 Unified HTTP Ecosystem Primitives & Middleware.
//!
//! Provides production-grade, Tokio-free implementations shared by both the
//! Interpreter (`std:http` / `HTTP`) and Native AOT/JIT backends:
//! - `HttpVersionPolicy` (Auto ALPN, HTTP/1.1, HTTP/2, HTTP/3 preferred/only)
//! - `flate2` gzip/deflate compression & decompression
//! - `Cookie` / `CookieJar` (RFC 6265)
//! - `RetryPolicy` (exponential backoff + jitter + retryable status/methods)
//! - `ResponseCache` (TTL + ETag + Cache-Control)
//! - `MultipartForm` / `MultipartPart` (encode & parse `multipart/form-data`)
//! - `SseEvent` / `SseParser` / `SseFormatter` (`text/event-stream`)
//! - `ProblemDetails` (RFC 7807) & `BudgetPolicy`
//! - `CorsConfig`, `SecurityHeadersConfig`, `CsrfConfig`, `AuthMiddleware`
//! - `RateLimiter` (token bucket), `ConcurrencyLimiter`, `CircuitBreaker`
//! - `StaticFileHandler` (canonical path-traversal safe), `ReverseProxy` / `LoadBalancer`
//! - `MockClient` & `TestClient`

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flate2::Compression;
use flate2::read::{DeflateDecoder, GzDecoder};
use flate2::write::{DeflateEncoder, GzEncoder};

use crate::net::error::{NetResult, NetworkError, NetworkErrorKind};
use crate::net::http1::{
    HttpClient, HttpClientConfig, HttpHeaders, HttpRequest, HttpResponse, HttpRouter,
    IncomingHttpRequest, ParsedUrl,
};

/// Preferred HTTP protocol negotiation policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HttpVersionPolicy {
    /// Negotiate ALPN `h2` / `http/1.1` on HTTPS; `http/1.1` on plain HTTP.
    #[default]
    Auto,
    Http1Only,
    Http2Only,
    /// Attempt HTTP/3 (QUIC), automatically falling back to HTTP/2 / HTTP/1.1.
    Http3Preferred,
    Http3Only,
}

// ---------------------------------------------------------------------------
// Compression (gzip / deflate via `flate2`)
// ---------------------------------------------------------------------------

pub fn compress_gzip(data: &[u8]) -> NetResult<Vec<u8>> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data).map_err(|e| {
        NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            format!("gzip compress error: {e}"),
        )
    })?;
    enc.finish().map_err(|e| {
        NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            format!("gzip finish error: {e}"),
        )
    })
}

pub fn decompress_gzip(data: &[u8], max_output: usize) -> NetResult<Vec<u8>> {
    let mut dec = GzDecoder::new(data);
    read_limited(&mut dec, max_output, "gzip")
}

pub fn compress_deflate(data: &[u8]) -> NetResult<Vec<u8>> {
    let mut enc = DeflateEncoder::new(Vec::new(), Compression::default());
    enc.write_all(data).map_err(|e| {
        NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            format!("deflate compress error: {e}"),
        )
    })?;
    enc.finish().map_err(|e| {
        NetworkError::new(
            NetworkErrorKind::HttpProtocolError,
            format!("deflate finish error: {e}"),
        )
    })
}

pub fn decompress_deflate(data: &[u8], max_output: usize) -> NetResult<Vec<u8>> {
    let mut dec = DeflateDecoder::new(data);
    read_limited(&mut dec, max_output, "deflate")
}

fn read_limited<R: Read>(reader: &mut R, max_output: usize, label: &str) -> NetResult<Vec<u8>> {
    let mut out = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf).map_err(|e| {
            NetworkError::new(
                NetworkErrorKind::HttpProtocolError,
                format!("{label} decompress error: {e}"),
            )
        })?;
        if n == 0 {
            break;
        }
        if out.len() + n > max_output {
            return Err(NetworkError::resource_limit(format!(
                "{label} decompressed body exceeds max limit ({max_output} bytes)"
            )));
        }
        out.extend_from_slice(&buf[..n]);
    }
    Ok(out)
}

pub fn maybe_decompress_response(
    mut resp: HttpResponse,
    max_output: usize,
) -> NetResult<HttpResponse> {
    let Some(enc) = resp
        .headers
        .get("content-encoding")
        .map(|s| s.to_ascii_lowercase())
    else {
        return Ok(resp);
    };
    let trimmed = enc.trim();
    if trimmed == "gzip" || trimmed == "x-gzip" {
        resp.body = decompress_gzip(&resp.body, max_output)?;
        resp.headers.remove("content-encoding");
    } else if trimmed == "deflate" {
        resp.body = decompress_deflate(&resp.body, max_output)?;
        resp.headers.remove("content-encoding");
    }
    Ok(resp)
}

// ---------------------------------------------------------------------------
// Cookie & CookieJar (RFC 6265)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpCookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub max_age_secs: Option<i64>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: Option<String>,
    pub stored_at_epoch_secs: i64,
}

impl HttpCookie {
    pub fn parse_set_cookie(
        header_val: &str,
        request_host: &str,
        request_path: &str,
    ) -> Option<Self> {
        let mut parts = header_val.split(';');
        let first = parts.next()?.trim();
        let (name, value) = first.split_once('=')?;
        let name = name.trim();
        if name.is_empty() {
            return None;
        }
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let mut cookie = HttpCookie {
            name: name.to_string(),
            value: value.trim().to_string(),
            domain: request_host.to_ascii_lowercase(),
            path: default_cookie_path(request_path),
            max_age_secs: None,
            secure: false,
            http_only: false,
            same_site: None,
            stored_at_epoch_secs: now,
        };
        for attr in parts {
            let attr = attr.trim();
            if attr.is_empty() {
                continue;
            }
            if let Some((k, v)) = attr.split_once('=') {
                let kl = k.trim().to_ascii_lowercase();
                let vl = v.trim();
                match kl.as_str() {
                    "domain" => {
                        let d = vl.trim_start_matches('.').to_ascii_lowercase();
                        if !d.is_empty() {
                            cookie.domain = d;
                        }
                    }
                    "path" => {
                        if vl.starts_with('/') {
                            cookie.path = vl.to_string();
                        }
                    }
                    "max-age" => {
                        if let Ok(secs) = vl.parse::<i64>() {
                            cookie.max_age_secs = Some(secs);
                        }
                    }
                    "samesite" => cookie.same_site = Some(vl.to_string()),
                    _ => {}
                }
            } else {
                match attr.to_ascii_lowercase().as_str() {
                    "secure" => cookie.secure = true,
                    "httponly" => cookie.http_only = true,
                    _ => {}
                }
            }
        }
        Some(cookie)
    }

    pub fn is_expired(&self, now_secs: i64) -> bool {
        match self.max_age_secs {
            Some(m) if m <= 0 => true,
            Some(m) => now_secs >= self.stored_at_epoch_secs + m,
            None => false,
        }
    }

    pub fn matches(&self, host: &str, path: &str, is_https: bool) -> bool {
        if self.secure && !is_https {
            return false;
        }
        let h = host.to_ascii_lowercase();
        let domain_ok = h == self.domain || h.ends_with(&format!(".{}", self.domain));
        if !domain_ok {
            return false;
        }
        path.starts_with(&self.path)
    }
}

fn default_cookie_path(req_path: &str) -> String {
    if !req_path.starts_with('/') {
        return "/".to_string();
    }
    match req_path.rfind('/') {
        Some(0) | None => "/".to_string(),
        Some(idx) => req_path[..idx].to_string(),
    }
}

#[derive(Debug, Default, Clone)]
pub struct CookieJar {
    cookies: Arc<RwLock<Vec<HttpCookie>>>,
}

impl CookieJar {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn store_from_response(&self, url: &ParsedUrl, headers: &HttpHeaders) {
        let mut guard = self.cookies.write().unwrap_or_else(|e| e.into_inner());
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        for raw in headers.get_all("set-cookie") {
            if let Some(c) = HttpCookie::parse_set_cookie(raw, &url.host, &url.path) {
                guard.retain(|old| {
                    !(old.name == c.name && old.domain == c.domain && old.path == c.path)
                });
                if !c.is_expired(now) {
                    guard.push(c);
                }
            }
        }
        guard.retain(|c| !c.is_expired(now));
    }

    pub fn set_cookie(&self, cookie: HttpCookie) {
        let mut guard = self.cookies.write().unwrap_or_else(|e| e.into_inner());
        guard.retain(|old| {
            !(old.name == cookie.name && old.domain == cookie.domain && old.path == cookie.path)
        });
        guard.push(cookie);
    }

    pub fn cookie_header_for(&self, url: &ParsedUrl) -> Option<String> {
        let guard = self.cookies.read().unwrap_or_else(|e| e.into_inner());
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let pairs: Vec<String> = guard
            .iter()
            .filter(|c| !c.is_expired(now) && c.matches(&url.host, &url.path, url.is_tls()))
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        if pairs.is_empty() {
            None
        } else {
            Some(pairs.join("; "))
        }
    }

    pub fn len(&self) -> usize {
        self.cookies.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn clear(&self) {
        self.cookies
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

// ---------------------------------------------------------------------------
// RetryPolicy, BudgetPolicy, ResponseCache
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub max_retries: usize,
    pub base_delay: Duration,
    pub max_delay: Duration,
    pub retry_statuses: Vec<u16>,
    pub idempotent_only: bool,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 2,
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(5),
            retry_statuses: vec![429, 502, 503, 504],
            idempotent_only: true,
        }
    }
}

impl RetryPolicy {
    pub fn none() -> Self {
        Self {
            max_retries: 0,
            ..Self::default()
        }
    }

    pub fn is_method_retryable(&self, method: &str) -> bool {
        if !self.idempotent_only {
            return true;
        }
        matches!(
            method.to_ascii_uppercase().as_str(),
            "GET" | "HEAD" | "PUT" | "DELETE" | "OPTIONS" | "TRACE"
        )
    }

    pub fn delay_for_attempt(&self, attempt: usize) -> Duration {
        let shift = (attempt as u32).min(10);
        let mult = 1u32 << shift;
        self.base_delay.saturating_mul(mult).min(self.max_delay)
    }
}

#[derive(Debug, Clone)]
pub struct BudgetPolicy {
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
    pub max_redirects: usize,
    pub total_timeout: Duration,
}

impl Default for BudgetPolicy {
    fn default() -> Self {
        Self {
            max_request_bytes: 16 * 1024 * 1024,
            max_response_bytes: 64 * 1024 * 1024,
            max_redirects: 10,
            total_timeout: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, Clone)]
struct CacheEntry {
    response: HttpResponse,
    expires_at: Instant,
    etag: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResponseCache {
    max_entries: usize,
    default_ttl: Duration,
    inner: Arc<Mutex<HashMap<String, CacheEntry>>>,
}

impl Default for ResponseCache {
    fn default() -> Self {
        Self::new(256, Duration::from_secs(60))
    }
}

impl ResponseCache {
    pub fn new(max_entries: usize, default_ttl: Duration) -> Self {
        Self {
            max_entries: max_entries.max(1),
            default_ttl,
            inner: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn get(&self, method: &str, url: &str) -> Option<HttpResponse> {
        if !method.eq_ignore_ascii_case("GET") && !method.eq_ignore_ascii_case("HEAD") {
            return None;
        }
        let key = format!("{}:{}", method.to_ascii_uppercase(), url);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get(&key) {
            if Instant::now() < entry.expires_at {
                return Some(entry.response.clone());
            }
            guard.remove(&key);
        }
        None
    }

    pub fn put(&self, method: &str, url: &str, resp: &HttpResponse) {
        if !method.eq_ignore_ascii_case("GET") || !(200..400).contains(&resp.status) {
            return;
        }
        if let Some(cc) = resp.headers.get("cache-control") {
            let low = cc.to_ascii_lowercase();
            if low.contains("no-store") || low.contains("no-cache") {
                return;
            }
            if let Some(ttl) = parse_max_age(&low) {
                if ttl.is_zero() {
                    return;
                }
                self.insert_with_ttl(method, url, resp, ttl);
                return;
            }
        }
        self.insert_with_ttl(method, url, resp, self.default_ttl);
    }

    fn insert_with_ttl(&self, method: &str, url: &str, resp: &HttpResponse, ttl: Duration) {
        let key = format!("{}:{}", method.to_ascii_uppercase(), url);
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= self.max_entries
            && let Some(first_key) = guard.keys().next().cloned()
        {
            guard.remove(&first_key);
        }
        guard.insert(
            key,
            CacheEntry {
                response: resp.clone(),
                expires_at: Instant::now() + ttl,
                etag: resp.headers.get("etag").map(ToString::to_string),
            },
        );
    }

    pub fn etag_for(&self, method: &str, url: &str) -> Option<String> {
        let key = format!("{}:{}", method.to_ascii_uppercase(), url);
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .and_then(|e| e.etag.clone())
    }
}

fn parse_max_age(cc: &str) -> Option<Duration> {
    for part in cc.split(',') {
        let part = part.trim();
        if let Some(val) = part.strip_prefix("max-age=")
            && let Ok(secs) = val.trim().parse::<u64>()
        {
            return Some(Duration::from_secs(secs));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// MultipartForm (RFC 7578)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultipartPart {
    pub name: String,
    pub filename: Option<String>,
    pub content_type: Option<String>,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct MultipartForm {
    pub boundary: String,
    pub parts: Vec<MultipartPart>,
}

impl MultipartForm {
    pub fn new() -> Self {
        let mut rnd = [0u8; 12];
        let _ = rustls::crypto::ring::default_provider()
            .secure_random
            .fill(&mut rnd);
        let mut b = String::from("----AdeshFormBoundary");
        for byte in rnd {
            b.push_str(&format!("{byte:02x}"));
        }
        Self {
            boundary: b,
            parts: Vec::new(),
        }
    }

    pub fn with_boundary(boundary: impl Into<String>) -> Self {
        Self {
            boundary: boundary.into(),
            parts: Vec::new(),
        }
    }

    pub fn text_field(mut self, name: impl Into<String>, value: impl AsRef<[u8]>) -> Self {
        self.parts.push(MultipartPart {
            name: name.into(),
            filename: None,
            content_type: None,
            data: value.as_ref().to_vec(),
        });
        self
    }

    pub fn file_field(
        mut self,
        name: impl Into<String>,
        filename: impl Into<String>,
        content_type: impl Into<String>,
        data: Vec<u8>,
    ) -> Self {
        self.parts.push(MultipartPart {
            name: name.into(),
            filename: Some(filename.into()),
            content_type: Some(content_type.into()),
            data,
        });
        self
    }

    pub fn content_type_header(&self) -> String {
        format!("multipart/form-data; boundary={}", self.boundary)
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for part in &self.parts {
            out.extend_from_slice(format!("--{}\r\n", self.boundary).as_bytes());
            if let Some(ref fname) = part.filename {
                out.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\n",
                        escape_quotes(&part.name),
                        escape_quotes(fname)
                    )
                    .as_bytes(),
                );
            } else {
                out.extend_from_slice(
                    format!(
                        "Content-Disposition: form-data; name=\"{}\"\r\n",
                        escape_quotes(&part.name)
                    )
                    .as_bytes(),
                );
            }
            if let Some(ref ct) = part.content_type {
                out.extend_from_slice(format!("Content-Type: {ct}\r\n").as_bytes());
            }
            out.extend_from_slice(b"\r\n");
            out.extend_from_slice(&part.data);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(format!("--{}--\r\n", self.boundary).as_bytes());
        out
    }

    pub fn parse(content_type: &str, body: &[u8]) -> NetResult<Self> {
        let boundary = content_type
            .split(';')
            .find_map(|seg| {
                let seg = seg.trim();
                seg.strip_prefix("boundary=")
                    .or_else(|| seg.strip_prefix("BOUNDARY="))
                    .map(|v| v.trim_matches('"').to_string())
            })
            .ok_or_else(|| {
                NetworkError::new(
                    NetworkErrorKind::HttpProtocolError,
                    "multipart/form-data missing boundary parameter",
                )
            })?;
        let delim = format!("--{boundary}").into_bytes();
        let mut form = Self::with_boundary(boundary);
        let mut pos = 0usize;
        while let Some(start) = find_subslice(&body[pos..], &delim) {
            let after_delim = pos + start + delim.len();
            if body.get(after_delim..after_delim + 2) == Some(b"--") {
                break;
            }
            let part_start = if body.get(after_delim..after_delim + 2) == Some(b"\r\n") {
                after_delim + 2
            } else if body.get(after_delim..after_delim + 1) == Some(b"\n") {
                after_delim + 1
            } else {
                after_delim
            };
            let next = find_subslice(&body[part_start..], &delim)
                .map(|rel| part_start + rel)
                .unwrap_or(body.len());
            let mut chunk = &body[part_start..next];
            if chunk.ends_with(b"\r\n") {
                chunk = &chunk[..chunk.len() - 2];
            } else if chunk.ends_with(b"\n") {
                chunk = &chunk[..chunk.len() - 1];
            }
            if let Some(hdr_end) = find_subslice(chunk, b"\r\n\r\n") {
                let hdr_str = std::str::from_utf8(&chunk[..hdr_end]).unwrap_or("");
                let data = chunk[hdr_end + 4..].to_vec();
                let mut name = String::new();
                let mut filename = None;
                let mut ct = None;
                for line in hdr_str.split("\r\n") {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-disposition") {
                            for seg in v.split(';') {
                                let seg = seg.trim();
                                if let Some(val) = seg.strip_prefix("name=") {
                                    name = val.trim_matches('"').to_string();
                                } else if let Some(val) = seg.strip_prefix("filename=") {
                                    filename = Some(val.trim_matches('"').to_string());
                                }
                            }
                        } else if k.trim().eq_ignore_ascii_case("content-type") {
                            ct = Some(v.trim().to_string());
                        }
                    }
                }
                if !name.is_empty() {
                    form.parts.push(MultipartPart {
                        name,
                        filename,
                        content_type: ct,
                        data,
                    });
                }
            }
            pos = next;
        }
        Ok(form)
    }
}

fn escape_quotes(s: &str) -> String {
    s.replace('"', "\\\"")
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

// ---------------------------------------------------------------------------
// Server-Sent Events (SSE) & ProblemDetails (RFC 7807)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
    pub id: Option<String>,
    pub retry_ms: Option<u64>,
}

impl SseEvent {
    pub fn format(&self) -> String {
        let mut out = String::new();
        if let Some(ref id) = self.id {
            out.push_str(&format!("id: {id}\n"));
        }
        if let Some(ref ev) = self.event {
            out.push_str(&format!("event: {ev}\n"));
        }
        if let Some(retry) = self.retry_ms {
            out.push_str(&format!("retry: {retry}\n"));
        }
        for line in self.data.lines() {
            out.push_str(&format!("data: {line}\n"));
        }
        if self.data.is_empty() {
            out.push_str("data: \n");
        }
        out.push('\n');
        out
    }

    pub fn parse_stream(raw: &str) -> Vec<SseEvent> {
        let mut events = Vec::new();
        let mut cur = SseEvent::default();
        let mut data_lines: Vec<String> = Vec::new();
        let mut has_fields = false;

        for line in raw.replace("\r\n", "\n").lines() {
            if line.is_empty() {
                if has_fields {
                    cur.data = data_lines.join("\n");
                    events.push(cur);
                    cur = SseEvent::default();
                    data_lines.clear();
                    has_fields = false;
                }
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            has_fields = true;
            let (field, value) = match line.split_once(':') {
                Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
                None => (line, ""),
            };
            match field {
                "event" => cur.event = Some(value.to_string()),
                "data" => data_lines.push(value.to_string()),
                "id" => cur.id = Some(value.to_string()),
                "retry" => {
                    if let Ok(ms) = value.parse::<u64>() {
                        cur.retry_ms = Some(ms);
                    }
                }
                _ => {}
            }
        }
        if has_fields {
            cur.data = data_lines.join("\n");
            events.push(cur);
        }
        events
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProblemDetails {
    pub problem_type: String,
    pub title: String,
    pub status: u16,
    pub detail: Option<String>,
    pub instance: Option<String>,
}

impl ProblemDetails {
    pub fn new(status: u16, title: impl Into<String>) -> Self {
        Self {
            problem_type: "about:blank".to_string(),
            title: title.into(),
            status,
            detail: None,
            instance: None,
        }
    }

    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn to_http_response(&self) -> HttpResponse {
        let mut body = format!(
            "{{\"type\":\"{}\",\"title\":\"{}\",\"status\":{}",
            escape_json(&self.problem_type),
            escape_json(&self.title),
            self.status
        );
        if let Some(ref d) = self.detail {
            body.push_str(&format!(",\"detail\":\"{}\"", escape_json(d)));
        }
        if let Some(ref i) = self.instance {
            body.push_str(&format!(",\"instance\":\"{}\"", escape_json(i)));
        }
        body.push('}');
        let mut resp = HttpResponse::new(self.status, body.into_bytes());
        let _ = resp
            .headers
            .insert("content-type", "application/problem+json");
        resp
    }
}

fn escape_json(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

// ---------------------------------------------------------------------------
// Security / Middleware Primitives (CORS, Security Headers, CSRF, Auth, Limits, CB)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct CorsConfig {
    pub allow_origins: Vec<String>,
    pub allow_methods: Vec<String>,
    pub allow_headers: Vec<String>,
    pub expose_headers: Vec<String>,
    pub allow_credentials: bool,
    pub max_age_secs: u64,
}

impl Default for CorsConfig {
    fn default() -> Self {
        Self {
            allow_origins: vec!["*".to_string()],
            allow_methods: vec![
                "GET".into(),
                "POST".into(),
                "PUT".into(),
                "DELETE".into(),
                "OPTIONS".into(),
            ],
            allow_headers: vec!["Content-Type".into(), "Authorization".into()],
            expose_headers: Vec::new(),
            allow_credentials: false,
            max_age_secs: 86400,
        }
    }
}

impl CorsConfig {
    pub fn apply(&self, req: &IncomingHttpRequest, resp: &mut HttpResponse) {
        let req_origin = req.headers.get("origin");
        if self.allow_origins.iter().any(|o| o == "*") && !self.allow_credentials {
            let _ = resp.headers.insert("access-control-allow-origin", "*");
        } else if let Some(orig) = req_origin
            && self.allow_origins.iter().any(|o| o == orig || o == "*")
        {
            let _ = resp.headers.insert("access-control-allow-origin", orig);
            let _ = resp.headers.insert("vary", "Origin");
        }
        if self.allow_credentials {
            let _ = resp
                .headers
                .insert("access-control-allow-credentials", "true");
        }
        if !self.expose_headers.is_empty() {
            let _ = resp.headers.insert(
                "access-control-expose-headers",
                self.expose_headers.join(", "),
            );
        }
        if req.method.eq_ignore_ascii_case("OPTIONS") {
            let _ = resp.headers.insert(
                "access-control-allow-methods",
                self.allow_methods.join(", "),
            );
            let _ = resp.headers.insert(
                "access-control-allow-headers",
                self.allow_headers.join(", "),
            );
            let _ = resp
                .headers
                .insert("access-control-max-age", self.max_age_secs.to_string());
        }
    }
}

#[derive(Debug, Clone)]
pub struct SecurityHeadersConfig {
    pub content_type_options: String,
    pub frame_options: String,
    pub hsts: Option<String>,
    pub referrer_policy: String,
    pub csp: Option<String>,
}

impl Default for SecurityHeadersConfig {
    fn default() -> Self {
        Self {
            content_type_options: "nosniff".to_string(),
            frame_options: "DENY".to_string(),
            hsts: Some("max-age=31536000; includeSubDomains".to_string()),
            referrer_policy: "strict-origin-when-cross-origin".to_string(),
            csp: None,
        }
    }
}

impl SecurityHeadersConfig {
    pub fn apply(&self, resp: &mut HttpResponse) {
        let _ = resp
            .headers
            .insert("x-content-type-options", &self.content_type_options);
        let _ = resp.headers.insert("x-frame-options", &self.frame_options);
        let _ = resp
            .headers
            .insert("referrer-policy", &self.referrer_policy);
        if let Some(ref hsts) = self.hsts {
            let _ = resp.headers.insert("strict-transport-security", hsts);
        }
        if let Some(ref csp) = self.csp {
            let _ = resp.headers.insert("content-security-policy", csp);
        }
    }
}

#[derive(Debug, Clone)]
pub struct CsrfConfig {
    pub header_name: String,
    pub cookie_name: String,
}

impl Default for CsrfConfig {
    fn default() -> Self {
        Self {
            header_name: "x-csrf-token".to_string(),
            cookie_name: "csrf_token".to_string(),
        }
    }
}

impl CsrfConfig {
    pub fn generate_token() -> String {
        let mut bytes = [0u8; 32];
        let _ = rustls::crypto::ring::default_provider()
            .secure_random
            .fill(&mut bytes);
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn verify_double_submit(&self, expected: &str, provided: &str) -> bool {
        if expected.is_empty() || expected.len() != provided.len() {
            return false;
        }
        let mut diff = 0u8;
        for (a, b) in expected.as_bytes().iter().zip(provided.as_bytes().iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

#[derive(Debug, Clone)]
pub struct RateLimiter {
    capacity: f64,
    refill_per_sec: f64,
    buckets: Arc<Mutex<HashMap<String, (f64, Instant)>>>,
}

impl RateLimiter {
    pub fn new(capacity: usize, refill_per_sec: f64) -> Self {
        Self {
            capacity: capacity.max(1) as f64,
            refill_per_sec: refill_per_sec.max(0.01),
            buckets: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn allow(&self, key: &str) -> bool {
        let mut guard = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        let entry = guard.entry(key.to_string()).or_insert((self.capacity, now));
        let elapsed = now.duration_since(entry.1).as_secs_f64();
        entry.0 = (entry.0 + elapsed * self.refill_per_sec).min(self.capacity);
        entry.1 = now;
        if entry.0 >= 1.0 {
            entry.0 -= 1.0;
            true
        } else {
            false
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConcurrencyLimiter {
    max_inflight: usize,
    inflight: Arc<AtomicUsize>,
}

impl ConcurrencyLimiter {
    pub fn new(max_inflight: usize) -> Self {
        Self {
            max_inflight: max_inflight.max(1),
            inflight: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn try_acquire(&self) -> Option<ConcurrencyGuard> {
        loop {
            let cur = self.inflight.load(Ordering::Acquire);
            if cur >= self.max_inflight {
                return None;
            }
            if self
                .inflight
                .compare_exchange(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                return Some(ConcurrencyGuard {
                    inflight: Arc::clone(&self.inflight),
                });
            }
        }
    }

    pub fn current(&self) -> usize {
        self.inflight.load(Ordering::Acquire)
    }
}

pub struct ConcurrencyGuard {
    inflight: Arc<AtomicUsize>,
}

impl Drop for ConcurrencyGuard {
    fn drop(&mut self) {
        self.inflight.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    Closed,
    Open,
    HalfOpen,
}

#[derive(Debug, Clone)]
pub struct CircuitBreaker {
    failure_threshold: usize,
    cooldown: Duration,
    state: Arc<Mutex<(CircuitState, usize, Option<Instant>)>>,
}

impl CircuitBreaker {
    pub fn new(failure_threshold: usize, cooldown: Duration) -> Self {
        Self {
            failure_threshold: failure_threshold.max(1),
            cooldown,
            state: Arc::new(Mutex::new((CircuitState::Closed, 0, None))),
        }
    }

    pub fn state(&self) -> CircuitState {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if guard.0 == CircuitState::Open
            && let Some(opened_at) = guard.2
            && opened_at.elapsed() >= self.cooldown
        {
            guard.0 = CircuitState::HalfOpen;
        }
        guard.0
    }

    pub fn allow_request(&self) -> bool {
        !matches!(self.state(), CircuitState::Open)
    }

    pub fn record_success(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.0 = CircuitState::Closed;
        guard.1 = 0;
        guard.2 = None;
    }

    pub fn record_failure(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.1 += 1;
        if guard.1 >= self.failure_threshold || guard.0 == CircuitState::HalfOpen {
            guard.0 = CircuitState::Open;
            guard.2 = Some(Instant::now());
        }
    }
}

// ---------------------------------------------------------------------------
// StaticFileHandler (Path-Traversal Safe)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct StaticFileHandler {
    root: PathBuf,
    index_file: String,
    cache_control: Option<String>,
}

impl StaticFileHandler {
    pub fn new(root: impl AsRef<Path>) -> NetResult<Self> {
        let canonical = std::fs::canonicalize(root.as_ref()).map_err(|e| {
            NetworkError::new(
                NetworkErrorKind::InvalidAddress,
                format!("invalid static root '{}': {e}", root.as_ref().display()),
            )
        })?;
        Ok(Self {
            root: canonical,
            index_file: "index.html".to_string(),
            cache_control: Some("public, max-age=3600".to_string()),
        })
    }

    pub fn serve(&self, req_path: &str) -> HttpResponse {
        let rel = req_path.trim_start_matches('/');
        if rel.split('/').any(|seg| seg == ".." || seg.contains('\0')) {
            return HttpResponse::text(403, "Forbidden: path traversal rejected");
        }
        let mut candidate = self.root.join(rel);
        if candidate.is_dir() {
            candidate = candidate.join(&self.index_file);
        }
        let Ok(resolved) = std::fs::canonicalize(&candidate) else {
            return HttpResponse::text(404, "Not Found");
        };
        if !resolved.starts_with(&self.root) {
            return HttpResponse::text(403, "Forbidden");
        }
        let Ok(bytes) = std::fs::read(&resolved) else {
            return HttpResponse::text(404, "Not Found");
        };
        let mime = guess_mime(&resolved);
        let mut resp = HttpResponse::new(200, bytes);
        let _ = resp.headers.insert("content-type", mime);
        if let Some(ref cc) = self.cache_control {
            let _ = resp.headers.insert("cache-control", cc);
        }
        resp
    }
}

pub fn guess_mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("txt" | "log") => "text/plain; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

// ---------------------------------------------------------------------------
// LoadBalancer & ReverseProxy
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadBalancerStrategy {
    RoundRobin,
    LeastConnections,
}

#[derive(Debug)]
pub struct UpstreamTarget {
    pub base_url: String,
    pub active: AtomicUsize,
    pub healthy: std::sync::atomic::AtomicBool,
}

impl UpstreamTarget {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_string(),
            active: AtomicUsize::new(0),
            healthy: std::sync::atomic::AtomicBool::new(true),
        }
    }
}

pub struct LoadBalancer {
    targets: Vec<Arc<UpstreamTarget>>,
    strategy: LoadBalancerStrategy,
    cursor: AtomicU64,
}

impl LoadBalancer {
    pub fn new(urls: Vec<String>, strategy: LoadBalancerStrategy) -> Self {
        Self {
            targets: urls
                .into_iter()
                .map(|u| Arc::new(UpstreamTarget::new(u)))
                .collect(),
            strategy,
            cursor: AtomicU64::new(0),
        }
    }

    pub fn select(&self) -> Option<Arc<UpstreamTarget>> {
        let healthy: Vec<&Arc<UpstreamTarget>> = self
            .targets
            .iter()
            .filter(|t| t.healthy.load(Ordering::Acquire))
            .collect();
        if healthy.is_empty() {
            return None;
        }
        match self.strategy {
            LoadBalancerStrategy::RoundRobin => {
                let idx = (self.cursor.fetch_add(1, Ordering::Relaxed) as usize) % healthy.len();
                Some(Arc::clone(healthy[idx]))
            }
            LoadBalancerStrategy::LeastConnections => healthy
                .into_iter()
                .min_by_key(|t| t.active.load(Ordering::Acquire))
                .cloned(),
        }
    }
}

pub struct ReverseProxy {
    lb: Arc<LoadBalancer>,
    client: Arc<HttpClient>,
}

impl ReverseProxy {
    pub fn new(upstreams: Vec<String>, strategy: LoadBalancerStrategy) -> Self {
        Self {
            lb: Arc::new(LoadBalancer::new(upstreams, strategy)),
            client: Arc::new(HttpClient::new(HttpClientConfig::default())),
        }
    }

    pub async fn forward(&self, req: &IncomingHttpRequest) -> NetResult<HttpResponse> {
        let target = self.lb.select().ok_or_else(|| {
            NetworkError::new(
                NetworkErrorKind::ConnectionRefused,
                "no healthy upstream targets available",
            )
        })?;
        target.active.fetch_add(1, Ordering::AcqRel);
        let mut full = format!("{}{}", target.base_url, req.path);
        if let Some(ref q) = req.query {
            full.push('?');
            full.push_str(q);
        }
        let mut out_req = HttpRequest::new(&req.method, full).body_bytes(req.body.clone());
        for (k, v) in req.headers.iter() {
            if !k.eq_ignore_ascii_case("host") && !k.eq_ignore_ascii_case("connection") {
                let _ = out_req.headers.append(k, v);
            }
        }
        if let Some(peer) = req.remote_addr() {
            let _ = out_req
                .headers
                .insert("x-forwarded-for", peer.ip().to_string());
        }
        let res = self.client.send(out_req, None).await;
        target.active.fetch_sub(1, Ordering::AcqRel);
        res
    }
}

trait IncomingAddrExt {
    fn remote_addr(&self) -> Option<std::net::SocketAddr>;
}

impl IncomingAddrExt for IncomingHttpRequest {
    fn remote_addr(&self) -> Option<std::net::SocketAddr> {
        self.peer_addr
    }
}

// ---------------------------------------------------------------------------
// MockClient & TestClient (In-memory HTTP testing without sockets)
// ---------------------------------------------------------------------------

type MockRule = Box<dyn Fn(&HttpRequest) -> Option<HttpResponse> + Send + Sync>;

#[derive(Default)]
pub struct MockClient {
    rules: Vec<MockRule>,
    recorded: Arc<Mutex<VecDeque<HttpRequest>>>,
}

impl MockClient {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn when_path(mut self, path_prefix: impl Into<String>, response: HttpResponse) -> Self {
        let prefix = path_prefix.into();
        self.rules.push(Box::new(move |req| {
            if req.url.contains(&prefix) {
                Some(response.clone())
            } else {
                None
            }
        }));
        self
    }

    pub fn send(&self, req: HttpRequest) -> NetResult<HttpResponse> {
        self.recorded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(req.clone());
        for rule in &self.rules {
            if let Some(resp) = rule(&req) {
                return Ok(resp);
            }
        }
        Ok(HttpResponse::text(404, "Mock route not found"))
    }

    pub fn recorded_requests(&self) -> Vec<HttpRequest> {
        self.recorded
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }
}

pub struct TestClient {
    router: Arc<HttpRouter>,
}

impl TestClient {
    pub fn new(router: HttpRouter) -> Self {
        Self {
            router: Arc::new(router),
        }
    }

    pub async fn request(&self, req: HttpRequest) -> NetResult<HttpResponse> {
        let parsed = ParsedUrl::parse(&req.effective_url())?;
        let mut incoming = IncomingHttpRequest {
            method: req.method.clone(),
            path: parsed.path.clone(),
            query: parsed.query.clone(),
            version: "HTTP/1.1".to_string(),
            headers: req.headers.clone(),
            body: req.body.clone(),
            params: HashMap::new(),
            peer_addr: None,
        };
        if let Some((handler, params)) = self.router.match_route(&incoming.method, &incoming.path) {
            incoming.params = params;
            Ok(handler(incoming).await)
        } else {
            Ok(HttpResponse::text(404, "Not Found"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gzip_and_deflate_roundtrip() {
        let msg = b"AdeshLang unified production networking payload ".repeat(16);
        let gz = compress_gzip(&msg).expect("gzip compress");
        assert_eq!(decompress_gzip(&gz, 65_536).expect("gzip decompress"), msg);
        let df = compress_deflate(&msg).expect("deflate compress");
        assert_eq!(
            decompress_deflate(&df, 65_536).expect("deflate decompress"),
            msg
        );
    }

    #[test]
    fn multipart_cookie_sse_and_security_roundtrip() {
        let form = MultipartForm::new().text_field("user", "adesh").file_field(
            "doc",
            "hello.txt",
            "text/plain",
            b"hello-world".to_vec(),
        );
        let ct = form.content_type_header();
        let body = form.encode();
        let parsed = MultipartForm::parse(&ct, &body).expect("parse multipart");
        assert_eq!(parsed.parts.len(), 2);
        assert_eq!(parsed.parts[0].name, "user");
        assert_eq!(parsed.parts[1].filename.as_deref(), Some("hello.txt"));
        assert_eq!(parsed.parts[1].data, b"hello-world");

        let jar = CookieJar::new();
        let url = ParsedUrl::parse("https://api.example.com/v1/login").unwrap();
        let mut hdrs = HttpHeaders::new();
        hdrs.append("set-cookie", "sid=abc123; Path=/; HttpOnly; Secure")
            .unwrap();
        jar.store_from_response(&url, &hdrs);
        assert_eq!(jar.cookie_header_for(&url).as_deref(), Some("sid=abc123"));

        let sse = SseEvent {
            event: Some("ping".into()),
            data: "line1\nline2".into(),
            id: Some("42".into()),
            retry_ms: Some(1500),
        };
        let parsed_sse = SseEvent::parse_stream(&sse.format());
        assert_eq!(parsed_sse, vec![sse]);

        let csrf = CsrfConfig::default();
        let tok = CsrfConfig::generate_token();
        assert!(csrf.verify_double_submit(&tok, &tok));
        assert!(!csrf.verify_double_submit(&tok, "wrong"));
    }
}
