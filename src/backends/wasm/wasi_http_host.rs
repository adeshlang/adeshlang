//! Native Wasmtime host for the AdeshLang HTTP ABI (Phase 27).
//!
//! Provides a **memory-safe, no-Node** implementation of `env.adesh_http_*`
//! for core WASM modules under Wasmtime. Also documents the WASI Preview 2
//! `wasi:http@0.2.0` component path:
//!
//! | Path | Status |
//! |------|--------|
//! | Wasmtime core + `env.adesh_http_*` (this module) | Production host for tests/CLI |
//! | Component Model `wasi:http/outgoing-handler` | Imported by WIT world `adesh:http/http-client`; guest still lowers through the stable handle ABI above until full canonical ABI HTTP builders land |
//!
//! Design goals: bounded buffers (`MAX_HTTP_BODY_BYTES`), no panics across the
//! WASM boundary, explicit handle lifecycle, SSRF-aware URL policy hooks.

#![cfg(not(target_arch = "wasm32"))]

use super::net_host::{MAX_HTTP_BODY_BYTES, NET_IMPORT_NAMES};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Host-side response retained until `adesh_http_free`.
#[derive(Clone, Debug, Default)]
pub struct HttpResponse {
    pub status: i32,
    pub body: Vec<u8>,
    pub headers: HashMap<String, String>,
    pub chunk_offset: usize,
    pub cancelled: bool,
    pub ready: bool,
    pub error: i32,
}

#[derive(Default)]
pub struct HttpHostState {
    next: i32,
    table: HashMap<i32, HttpResponse>,
}

impl HttpHostState {
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&mut self, resp: HttpResponse) -> i32 {
        self.next = self.next.wrapping_add(1).max(1);
        let h = self.next;
        self.table.insert(h, resp);
        h
    }

    fn get(&self, h: i32) -> Option<&HttpResponse> {
        self.table.get(&h)
    }

    fn get_mut(&mut self, h: i32) -> Option<&mut HttpResponse> {
        self.table.get_mut(&h)
    }

    fn remove(&mut self, h: i32) {
        self.table.remove(&h);
    }
}

/// Shared store data for Wasmtime `Linker` registration.
pub type SharedHttpState = Arc<Mutex<HttpHostState>>;

pub fn new_shared_state() -> SharedHttpState {
    Arc::new(Mutex::new(HttpHostState::new()))
}

fn read_guest_bytes(
    memory: &wasmtime::Memory,
    store: &impl wasmtime::AsContext,
    ptr: i32,
    len: i32,
) -> Result<Vec<u8>, String> {
    if ptr < 0 || len < 0 {
        return Err("negative ptr/len".into());
    }
    let ptr = ptr as usize;
    let len = len as usize;
    if len > MAX_HTTP_BODY_BYTES {
        return Err("guest buffer exceeds host limit".into());
    }
    let data = memory.data(store);
    let end = ptr.checked_add(len).ok_or("ptr+len overflow")?;
    if end > data.len() {
        return Err("guest buffer OOB".into());
    }
    Ok(data[ptr..end].to_vec())
}

fn write_guest_bytes(
    memory: &wasmtime::Memory,
    store: &mut impl wasmtime::AsContextMut,
    ptr: i32,
    bytes: &[u8],
) -> Result<i32, String> {
    if ptr < 0 {
        return Err("negative ptr".into());
    }
    let ptr = ptr as usize;
    let data = memory.data_mut(store);
    let end = ptr.checked_add(bytes.len()).ok_or("write OOB")?;
    if end > data.len() {
        return Err("write OOB".into());
    }
    data[ptr..end].copy_from_slice(bytes);
    Ok(bytes.len() as i32)
}

fn memory_from_caller(
    caller: &mut wasmtime::Caller<'_, SharedHttpState>,
) -> Option<wasmtime::Memory> {
    match caller.get_export("memory") {
        Some(wasmtime::Extern::Memory(m)) => Some(m),
        _ => None,
    }
}

/// Perform a blocking HTTP/1.1 request with hard size/time bounds.
/// Supports `http://` and `data:` URLs. HTTPS is refused unless a TLS backend
/// is later wired — fail closed.
pub fn perform_http_request(
    method: &str,
    url: &str,
    headers: &str,
    body: &[u8],
    timeout_ms: i32,
) -> HttpResponse {
    if url.starts_with("data:") {
        return data_url_response(url);
    }
    if !url.starts_with("http://") {
        return HttpResponse {
            status: -1,
            error: -2, // unsupported scheme
            ready: true,
            ..Default::default()
        };
    }
    match http11_exchange(method, url, headers, body, timeout_ms) {
        Ok(r) => r,
        Err(code) => HttpResponse {
            status: -1,
            error: code,
            ready: true,
            ..Default::default()
        },
    }
}

fn data_url_response(url: &str) -> HttpResponse {
    // data:[<mediatype>][;base64],<data>
    let rest = url.strip_prefix("data:").unwrap_or("");
    let (meta, data) = rest.split_once(',').unwrap_or(("", rest));
    let body = if meta.contains(";base64") {
        // Minimal base64 decode without extra deps — reject on failure.
        match decode_base64(data) {
            Ok(b) => b,
            Err(_) => {
                return HttpResponse {
                    status: -1,
                    error: -3,
                    ready: true,
                    ..Default::default()
                };
            }
        }
    } else {
        percent_decode(data.as_bytes())
    };
    let mut headers = HashMap::new();
    let mime = meta.split(';').next().unwrap_or("text/plain");
    if !mime.is_empty() {
        headers.insert("content-type".into(), mime.into());
    }
    let mut body = body;
    if body.len() > MAX_HTTP_BODY_BYTES {
        body.truncate(MAX_HTTP_BODY_BYTES);
    }
    HttpResponse {
        status: 200,
        body,
        headers,
        ready: true,
        ..Default::default()
    }
}

fn http11_exchange(
    method: &str,
    url: &str,
    headers: &str,
    body: &[u8],
    timeout_ms: i32,
) -> Result<HttpResponse, i32> {
    let without = url.strip_prefix("http://").ok_or(-2)?;
    let (hostport, path) = match without.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (without, "/".to_string()),
    };
    let (host, port) = match hostport.split_once(':') {
        Some((h, p)) => (h, p.parse::<u16>().map_err(|_| -4)?),
        None => (hostport, 80u16),
    };
    // Basic SSRF guard: block obvious localhost/metadata unless feature enabled.
    #[cfg(not(feature = "allow_internal_network"))]
    {
        let h = host.to_ascii_lowercase();
        if h == "localhost"
            || h == "127.0.0.1"
            || h == "0.0.0.0"
            || h == "::1"
            || h.ends_with(".local")
            || h.starts_with("10.")
            || h.starts_with("192.168.")
            || h.starts_with("169.254.")
        {
            return Err(-5);
        }
    }
    let timeout = Duration::from_millis(timeout_ms.max(1) as u64);
    let mut stream =
        TcpStream::connect_timeout(&format!("{host}:{port}").parse().map_err(|_| -4)?, timeout)
            .map_err(|_| -6)?;
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(timeout)).ok();

    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for line in headers.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        // Refuse hop-by-hop / smuggling headers.
        let lower = line.to_ascii_lowercase();
        if lower.starts_with("content-length:")
            || lower.starts_with("transfer-encoding:")
            || lower.starts_with("host:")
        {
            continue;
        }
        req.push_str(line);
        req.push_str("\r\n");
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).map_err(|_| -7)?;
    if !body.is_empty() {
        stream.write_all(body).map_err(|_| -7)?;
    }

    let mut raw = Vec::new();
    stream
        .take(MAX_HTTP_BODY_BYTES as u64 + 64 * 1024)
        .read_to_end(&mut raw)
        .map_err(|_| -8)?;
    parse_http_response(&raw)
}

fn parse_http_response(raw: &[u8]) -> Result<HttpResponse, i32> {
    let sep = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or(-9)?;
    let head = std::str::from_utf8(&raw[..sep]).map_err(|_| -9)?;
    let body = raw[sep + 4..].to_vec();
    let mut lines = head.lines();
    let status_line = lines.next().ok_or(-9)?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    Ok(HttpResponse {
        status,
        body,
        headers,
        ready: true,
        ..Default::default()
    })
}

fn percent_decode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' && i + 2 < input.len() {
            if let (Some(a), Some(b)) = (from_hex(input[i + 1]), from_hex(input[i + 2])) {
                out.push((a << 4) | b);
                i += 3;
                continue;
            }
        }
        out.push(input[i]);
        i += 1;
    }
    out
}

fn from_hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_base64(s: &str) -> Result<Vec<u8>, ()> {
    fn val(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            b'=' => Some(0),
            _ => None,
        }
    }
    let bytes = s.as_bytes();
    if bytes.len() % 4 != 0 {
        return Err(());
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.as_chunks::<4>().0 {
        let (a, b, c, d) = (
            val(chunk[0]).ok_or(())?,
            val(chunk[1]).ok_or(())?,
            val(chunk[2]).ok_or(())?,
            val(chunk[3]).ok_or(())?,
        );
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            out.push((b << 4) | (c >> 2));
        }
        if chunk[3] != b'=' {
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

/// Register all `env.adesh_http_*` / WS stubs on a Wasmtime linker.
pub fn link_http_host(linker: &mut wasmtime::Linker<SharedHttpState>) -> Result<(), String> {
    // Ensure name list stays aligned with encoder.
    debug_assert_eq!(NET_IMPORT_NAMES[0], "adesh_http_request");

    linker
        .func_wrap(
            "env",
            "adesh_http_request",
            |mut caller: wasmtime::Caller<'_, SharedHttpState>,
             method_ptr: i32,
             method_len: i32,
             url_ptr: i32,
             url_len: i32,
             hdr_ptr: i32,
             hdr_len: i32,
             body_ptr: i32,
             body_len: i32,
             timeout_ms: i32|
             -> i32 {
                let Some(memory) = memory_from_caller(&mut caller) else {
                    return -1;
                };
                let method = read_guest_bytes(&memory, &caller, method_ptr, method_len)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_else(|| "GET".into());
                let url = read_guest_bytes(&memory, &caller, url_ptr, url_len)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_default();
                let headers = read_guest_bytes(&memory, &caller, hdr_ptr, hdr_len)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_default();
                let body =
                    read_guest_bytes(&memory, &caller, body_ptr, body_len).unwrap_or_default();
                let resp = perform_http_request(&method, &url, &headers, &body, timeout_ms);
                let mut state = caller.data().lock().unwrap_or_else(|e| e.into_inner());
                state.insert(resp)
            },
        )
        .map_err(|e| e.to_string())?;

    linker
        .func_wrap(
            "env",
            "adesh_http_request_start",
            |mut caller: wasmtime::Caller<'_, SharedHttpState>,
             method_ptr: i32,
             method_len: i32,
             url_ptr: i32,
             url_len: i32,
             hdr_ptr: i32,
             hdr_len: i32,
             body_ptr: i32,
             body_len: i32,
             timeout_ms: i32|
             -> i32 {
                // Sync completion for native host; poll immediately reports ready.
                let Some(memory) = memory_from_caller(&mut caller) else {
                    return -1;
                };
                let method = read_guest_bytes(&memory, &caller, method_ptr, method_len)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_else(|| "GET".into());
                let url = read_guest_bytes(&memory, &caller, url_ptr, url_len)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_default();
                let headers = read_guest_bytes(&memory, &caller, hdr_ptr, hdr_len)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_default();
                let body =
                    read_guest_bytes(&memory, &caller, body_ptr, body_len).unwrap_or_default();
                let resp = perform_http_request(&method, &url, &headers, &body, timeout_ms);
                let mut state = caller.data().lock().unwrap_or_else(|e| e.into_inner());
                state.insert(resp)
            },
        )
        .map_err(|e| e.to_string())?;

    linker
        .func_wrap(
            "env",
            "adesh_http_poll",
            |caller: wasmtime::Caller<'_, SharedHttpState>, h: i32| -> i32 {
                let state = caller.data().lock().unwrap_or_else(|e| e.into_inner());
                match state.get(h) {
                    Some(r) if r.cancelled => -2,
                    Some(r) if r.error != 0 => r.error,
                    Some(r) if r.ready => 1,
                    Some(_) => 0,
                    None => -1,
                }
            },
        )
        .map_err(|e| e.to_string())?;

    linker
        .func_wrap(
            "env",
            "adesh_http_status",
            |caller: wasmtime::Caller<'_, SharedHttpState>, h: i32| -> i32 {
                caller
                    .data()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(h)
                    .map(|r| r.status)
                    .unwrap_or(-1)
            },
        )
        .map_err(|e| e.to_string())?;

    linker
        .func_wrap(
            "env",
            "adesh_http_body_len",
            |caller: wasmtime::Caller<'_, SharedHttpState>, h: i32| -> i32 {
                caller
                    .data()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(h)
                    .map(|r| r.body.len() as i32)
                    .unwrap_or(-1)
            },
        )
        .map_err(|e| e.to_string())?;

    linker
        .func_wrap(
            "env",
            "adesh_http_read_body",
            |mut caller: wasmtime::Caller<'_, SharedHttpState>,
             h: i32,
             out_ptr: i32,
             out_cap: i32,
             offset: i32|
             -> i32 {
                let Some(memory) = memory_from_caller(&mut caller) else {
                    return -1;
                };
                let slice = {
                    let state = caller.data().lock().unwrap_or_else(|e| e.into_inner());
                    let Some(r) = state.get(h) else {
                        return -1;
                    };
                    if offset < 0 || out_cap < 0 {
                        return -1;
                    }
                    let off = offset as usize;
                    if off >= r.body.len() {
                        return 0;
                    }
                    let n = (out_cap as usize).min(r.body.len() - off);
                    r.body[off..off + n].to_vec()
                };
                write_guest_bytes(&memory, &mut caller, out_ptr, &slice).unwrap_or(-1)
            },
        )
        .map_err(|e| e.to_string())?;

    linker
        .func_wrap(
            "env",
            "adesh_http_header_get",
            |mut caller: wasmtime::Caller<'_, SharedHttpState>,
             h: i32,
             name_ptr: i32,
             name_len: i32,
             out_ptr: i32,
             out_cap: i32|
             -> i32 {
                let Some(memory) = memory_from_caller(&mut caller) else {
                    return -1;
                };
                let name = read_guest_bytes(&memory, &caller, name_ptr, name_len)
                    .ok()
                    .and_then(|b| String::from_utf8(b).ok())
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                let value = {
                    let state = caller.data().lock().unwrap_or_else(|e| e.into_inner());
                    state
                        .get(h)
                        .and_then(|r| r.headers.get(&name).cloned())
                        .unwrap_or_default()
                };
                if value.is_empty() {
                    return 0;
                }
                let bytes = value.as_bytes();
                let n = bytes.len().min(out_cap.max(0) as usize);
                write_guest_bytes(&memory, &mut caller, out_ptr, &bytes[..n]).unwrap_or(-1)
            },
        )
        .map_err(|e| e.to_string())?;

    linker
        .func_wrap(
            "env",
            "adesh_http_free",
            |caller: wasmtime::Caller<'_, SharedHttpState>, h: i32| {
                caller
                    .data()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(h);
            },
        )
        .map_err(|e| e.to_string())?;

    linker
        .func_wrap(
            "env",
            "adesh_http_cancel",
            |caller: wasmtime::Caller<'_, SharedHttpState>, h: i32| {
                if let Some(r) = caller
                    .data()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_mut(h)
                {
                    r.cancelled = true;
                }
            },
        )
        .map_err(|e| e.to_string())?;

    linker
        .func_wrap(
            "env",
            "adesh_http_read_chunk",
            |mut caller: wasmtime::Caller<'_, SharedHttpState>,
             h: i32,
             out_ptr: i32,
             out_cap: i32|
             -> i32 {
                let Some(memory) = memory_from_caller(&mut caller) else {
                    return -1;
                };
                let slice = {
                    let mut state = caller.data().lock().unwrap_or_else(|e| e.into_inner());
                    let Some(r) = state.get_mut(h) else {
                        return -1;
                    };
                    if r.chunk_offset >= r.body.len() || out_cap <= 0 {
                        return 0;
                    }
                    let n = (out_cap as usize).min(r.body.len() - r.chunk_offset);
                    let s = r.body[r.chunk_offset..r.chunk_offset + n].to_vec();
                    r.chunk_offset += n;
                    s
                };
                write_guest_bytes(&memory, &mut caller, out_ptr, &slice).unwrap_or(-1)
            },
        )
        .map_err(|e| e.to_string())?;

    // WebSocket stubs — refuse closed (native WS is a follow-on).
    for (name, arity_ret) in [
        ("adesh_ws_connect", "i32"),
        ("adesh_ws_send_text", "i32"),
        ("adesh_ws_recv_text", "i32"),
    ] {
        let _ = arity_ret;
        match name {
            "adesh_ws_connect" => {
                linker
                    .func_wrap(
                        "env",
                        name,
                        |_c: wasmtime::Caller<'_, SharedHttpState>, _p: i32, _l: i32| -> i32 { -1 },
                    )
                    .map_err(|e| e.to_string())?;
            }
            "adesh_ws_send_text" => {
                linker
                    .func_wrap(
                        "env",
                        name,
                        |_c: wasmtime::Caller<'_, SharedHttpState>,
                         _h: i32,
                         _p: i32,
                         _l: i32|
                         -> i32 { -1 },
                    )
                    .map_err(|e| e.to_string())?;
            }
            "adesh_ws_recv_text" => {
                linker
                    .func_wrap(
                        "env",
                        name,
                        |_c: wasmtime::Caller<'_, SharedHttpState>,
                         _h: i32,
                         _p: i32,
                         _cap: i32|
                         -> i32 { -1 },
                    )
                    .map_err(|e| e.to_string())?;
            }
            _ => {}
        }
    }
    linker
        .func_wrap(
            "env",
            "adesh_ws_close",
            |_c: wasmtime::Caller<'_, SharedHttpState>, _h: i32, _code: i32| {},
        )
        .map_err(|e| e.to_string())?;

    Ok(())
}

/// WIT world name that imports `wasi:http/outgoing-handler@0.2.0`.
pub const WASI_HTTP_WORLD: &str = "adesh:http/http-client";

/// True when a component WIT world is expected to pull wasi:http.
pub fn uses_wasi_http_world(world: &str) -> bool {
    world.contains("http-client") || world.contains("wasi:http")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_url_plain() {
        let r = perform_http_request("GET", "data:text/plain,hello", "", &[], 1000);
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"hello");
    }

    #[test]
    fn data_url_base64() {
        // "hi" = aGk=
        let r = perform_http_request("GET", "data:text/plain;base64,aGk=", "", &[], 1000);
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"hi");
    }

    #[test]
    fn rejects_https_without_tls() {
        let r = perform_http_request("GET", "https://example.com/", "", &[], 1000);
        assert!(r.error != 0 || r.status < 0);
    }
}
