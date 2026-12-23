//! Minimal localhost HTTP server for MCP Streamable HTTP and A2A JSON-RPC.

use crate::a2a::{A2aServer, agent_card};
use crate::error::{AiError, Result};
use crate::mcp::McpServer;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;

const MAX_HTTP_BYTES: usize = 1024 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);

pub async fn serve_mcp(server: McpServer, bind: &str, token: Option<String>) -> Result<()> {
    ensure_localhost(bind)?;
    let listener = TcpListener::bind(bind).await?;
    let server = Arc::new(Mutex::new(server));
    eprintln!("ADI MCP Streamable HTTP listening on http://{bind}/mcp");
    loop {
        let (stream, _) = listener.accept().await?;
        let server = server.clone();
        let token = token.clone();
        tokio::spawn(async move {
            if let Err(err) = handle_mcp_conn(server, stream, token.as_deref()).await {
                eprintln!("mcp http error: {err}");
            }
        });
    }
}

pub async fn serve_a2a(server: A2aServer, bind: &str, token: Option<String>) -> Result<()> {
    ensure_localhost(bind)?;
    let listener = TcpListener::bind(bind).await?;
    let server = Arc::new(Mutex::new(server));
    let bind = bind.to_string();
    eprintln!("ADI A2A server listening on http://{bind}");
    loop {
        let (stream, _) = listener.accept().await?;
        let server = server.clone();
        let token = token.clone();
        let bind = bind.clone();
        tokio::spawn(async move {
            if let Err(err) = handle_a2a_conn(server, stream, &bind, token.as_deref()).await {
                eprintln!("a2a http error: {err}");
            }
        });
    }
}

fn ensure_localhost(bind: &str) -> Result<()> {
    if bind.starts_with("127.0.0.1:")
        || bind.starts_with("[::1]:")
        || bind.starts_with("localhost:")
    {
        Ok(())
    } else {
        Err(AiError::Permission(
            "ADI protocol servers bind only to localhost".into(),
        ))
    }
}

async fn handle_mcp_conn(
    server: Arc<Mutex<McpServer>>,
    mut stream: TcpStream,
    token: Option<&str>,
) -> Result<()> {
    let req = tokio::time::timeout(HTTP_TIMEOUT, read_http(&mut stream))
        .await
        .map_err(|_| AiError::Timeout("mcp http".into()))??;
    if !origin_allowed(req.headers.get("origin").map(String::as_str)) {
        return write_http(
            &mut stream,
            403,
            "application/json",
            r#"{"error":"invalid origin"}"#,
        )
        .await;
    }
    if let Some(token) = token
        && req.headers.get("authorization").map(String::as_str) != Some(&format!("Bearer {token}"))
    {
        return write_http(
            &mut stream,
            401,
            "application/json",
            r#"{"error":"unauthorized"}"#,
        )
        .await;
    }
    if req.path != "/mcp" && req.path != "/" {
        return write_http(&mut stream, 404, "text/plain", "not found").await;
    }
    if req.method == "GET" {
        let accept = req.headers.get("accept").map(String::as_str).unwrap_or("");
        if !accept.contains("text/event-stream") {
            return write_http(
                &mut stream,
                405,
                "text/plain",
                "GET requires Accept: text/event-stream",
            )
            .await;
        }
        let session = req
            .headers
            .get("mcp-session-id")
            .cloned()
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let body = ": adesh mcp stream open\n\n";
        return write_http_session(&mut stream, 200, "text/event-stream", body, Some(&session))
            .await;
    }
    if req.method == "DELETE" {
        return write_http(&mut stream, 200, "application/json", r#"{"ok":true}"#).await;
    }
    if req.method != "POST" {
        return write_http(&mut stream, 405, "text/plain", "method not allowed").await;
    }
    let accept = req.headers.get("accept").map(String::as_str).unwrap_or("");
    if !accept.is_empty()
        && !accept.contains("application/json")
        && !accept.contains("text/event-stream")
        && !accept.contains("*/*")
    {
        return write_http(&mut stream, 406, "text/plain", "unsupported accept header").await;
    }
    let body = String::from_utf8(req.body).map_err(|_| AiError::msg("MCP body must be UTF-8"))?;
    let mut server = server.lock().await;
    match server.handle(&body)? {
        Some(response) => {
            let session = server.session_id().to_string();
            write_http_session(
                &mut stream,
                200,
                "application/json",
                &serde_json::to_string(&response)?,
                Some(&session),
            )
            .await
        }
        None => write_http(&mut stream, 202, "text/plain", "").await,
    }
}

async fn handle_a2a_conn(
    server: Arc<Mutex<A2aServer>>,
    mut stream: TcpStream,
    bind: &str,
    token: Option<&str>,
) -> Result<()> {
    let req = tokio::time::timeout(HTTP_TIMEOUT, read_http(&mut stream))
        .await
        .map_err(|_| AiError::Timeout("a2a http".into()))??;
    if !origin_allowed(req.headers.get("origin").map(String::as_str)) {
        return write_http(
            &mut stream,
            403,
            "application/json",
            r#"{"error":"invalid origin"}"#,
        )
        .await;
    }
    if req.path == "/.well-known/agent-card.json" {
        let card = agent_card(&format!("http://{bind}/a2a"));
        return write_http(
            &mut stream,
            200,
            "application/json",
            &serde_json::to_string_pretty(&card)?,
        )
        .await;
    }
    if let Some(token) = token
        && req.headers.get("authorization").map(String::as_str) != Some(&format!("Bearer {token}"))
    {
        return write_http(
            &mut stream,
            401,
            "application/json",
            r#"{"error":"unauthorized"}"#,
        )
        .await;
    }
    if req.method != "POST" || (req.path != "/a2a" && req.path != "/") {
        return write_http(&mut stream, 404, "text/plain", "not found").await;
    }
    let body: Value = serde_json::from_slice(&req.body)
        .map_err(|err| AiError::msg(format!("malformed A2A JSON was rejected: {err}")))?;
    let method = body.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let response = if method == "SendMessage" || method == "message/send" {
        let prepared = {
            let mut guard = server.lock().await;
            guard.begin_message(&body)?
        };
        let output = prepared.execute_async().await;
        let mut guard = server.lock().await;
        guard.finish_message(prepared, output)
    } else {
        let mut guard = server.lock().await;
        guard.handle(&body)
    };
    write_http(
        &mut stream,
        200,
        "application/json",
        &serde_json::to_string(&response)?,
    )
    .await
}

fn origin_allowed(origin: Option<&str>) -> bool {
    match origin {
        None => true,
        Some(value) => {
            let lower = value.to_ascii_lowercase();
            lower.starts_with("http://127.0.0.1")
                || lower.starts_with("http://localhost")
                || lower.starts_with("http://[::1]")
        }
    }
}

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

async fn read_http(stream: &mut TcpStream) -> Result<HttpRequest> {
    let mut buf = vec![0u8; 1024 * 64];
    let mut filled = 0;
    loop {
        let n = stream.read(&mut buf[filled..]).await?;
        if n == 0 {
            break;
        }
        filled += n;
        if let Some(header_end) = find_header_end(&buf[..filled]) {
            let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
            let mut lines = header_text.split("\r\n");
            let request_line = lines.next().unwrap_or("");
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or("GET").to_string();
            let path = parts.next().unwrap_or("/").to_string();
            let mut headers = HashMap::new();
            for line in lines {
                if let Some((k, v)) = line.split_once(':') {
                    headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                }
            }
            let content_length = headers
                .get("content-length")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(0);
            if content_length > MAX_HTTP_BYTES {
                return Err(AiError::msg("HTTP request exceeded size limit"));
            }
            let mut body = buf[header_end + 4..filled].to_vec();
            while body.len() < content_length {
                let n = stream.read(&mut buf[..]).await?;
                if n == 0 {
                    break;
                }
                body.extend_from_slice(&buf[..n]);
                if body.len() > MAX_HTTP_BYTES {
                    return Err(AiError::msg("HTTP request exceeded size limit"));
                }
            }
            if body.len() < content_length {
                return Err(AiError::msg("incomplete HTTP request body"));
            }
            body.truncate(content_length);
            return Ok(HttpRequest {
                method,
                path,
                headers,
                body,
            });
        }
        if filled == buf.len() {
            if buf.len() >= MAX_HTTP_BYTES {
                return Err(AiError::msg("HTTP request exceeded size limit"));
            }
            buf.resize(buf.len() * 2, 0);
        }
    }
    Err(AiError::msg("incomplete HTTP request"))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn write_http(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> Result<()> {
    write_http_session(stream, status, content_type, body, None).await
}

async fn write_http_session(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
    session: Option<&str>,
) -> Result<()> {
    let reason = match status {
        200 => "OK",
        202 => "Accepted",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        406 => "Not Acceptable",
        _ => "Error",
    };
    let session_header = session
        .map(|id| format!("MCP-Session-Id: {id}\r\n"))
        .unwrap_or_default();
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\n{session_header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

pub fn json_ok(value: Value) -> Value {
    json!({"ok": true, "value": value})
}
