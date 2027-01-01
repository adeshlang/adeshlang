use crate::{EventSink, process::ManagedChild};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, atomic::{AtomicU64, AtomicBool, Ordering}},
    time::Duration,
};
use studio_core::{StudioError, StudioResult, contracts::{Diagnostic, DocumentSnapshot, LanguageInfo, StudioEvent, SymbolLocation, WorkspaceSymbolItem}};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader},
    process::ChildStdin,
    sync::{Mutex as AsyncMutex, oneshot, watch},
};

const MAX_MESSAGE: usize = 8 * 1024 * 1024;
/// The server's own diagnostics per file. Quick fixes are derived from their
/// `code` and `data`, which the editor never sees, so they are sent back verbatim.
type RawDiagnostics = Arc<Mutex<HashMap<PathBuf, Vec<Value>>>>;
type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<StudioResult<Value>>>>>;

pub struct LanguageSession {
    pub info: LanguageInfo,
    writer: Arc<AsyncMutex<ChildStdin>>,
    pending: Pending,
    raw_diagnostics: RawDiagnostics,
    sequence: AtomicU64,
    stop: watch::Sender<bool>,
    stopped: Arc<AtomicBool>,
}

fn transport_error() -> StudioError {
    StudioError::new("language_server_stopped", "ALS transport closed. Restart the language server to reconnect.")
}

pub fn file_uri(path: &Path) -> StudioResult<String> {
    url::Url::from_file_path(dunce::simplified(path)).map(String::from)
        .map_err(|_| StudioError::new("invalid_uri", "File path cannot be represented as an LSP URI."))
}

fn uri_path(uri: &str) -> Option<PathBuf> {
    let parsed = url::Url::parse(uri).ok().filter(|u| u.scheme() == "file")?;
    Some(dunce::simplified(&parsed.to_file_path().ok()?).to_path_buf())
}

pub fn uri_to_relative(root: &Path, uri: &str) -> Option<String> {
    let target = uri_path(uri)?;
    let base = dunce::simplified(root);
    let rel = target.strip_prefix(base).ok()?;
    let text = rel.to_string_lossy().replace('\\', "/");
    if text.is_empty() || text.starts_with('/') { None } else { Some(text) }
}

pub fn parse_locations(root: &Path, data: &Value) -> Vec<SymbolLocation> {
    let mut out = Vec::new();
    let push_loc = |item: &Value, out: &mut Vec<SymbolLocation>| {
        if let Some(uri) = item["uri"].as_str().or_else(|| item["targetUri"].as_str())
            && let Some(path) = uri_to_relative(root, uri)
        {
            let range = if item["range"].is_object() { &item["range"] } else { &item["targetSelectionRange"] };
            let start = &range["start"];
            let end = &range["end"];
            if let (Some(line), Some(character)) = (start["line"].as_u64(), start["character"].as_u64()) {
                out.push(SymbolLocation {
                    path,
                    line: line as u32,
                    character: character as u32,
                    end_line: end["line"].as_u64().unwrap_or(line) as u32,
                    end_character: end["character"].as_u64().unwrap_or(character) as u32,
                });
            }
        }
    };
    if let Some(items) = data.as_array() {
        for item in items.iter().take(500) { push_loc(item, &mut out); }
    } else if data.is_object() {
        push_loc(data, &mut out);
    }
    out
}

fn symbol_kind_label(kind: u64) -> &'static str {
    match kind {
        2..=4 => "mod",
        5 => "class",
        6 | 12 => "fn",
        10 => "enum",
        11 => "trait",
        13 | 14 => "val",
        23 => "struct",
        _ => "sym",
    }
}

pub fn parse_workspace_symbols(root: &Path, data: &Value) -> Vec<WorkspaceSymbolItem> {
    let Some(items) = data.as_array() else { return Vec::new(); };
    items.iter().take(200).filter_map(|item| {
        let name = item["name"].as_str()?.to_string();
        let kind = symbol_kind_label(item["kind"].as_u64().unwrap_or(0)).to_string();
        let loc = &item["location"];
        let uri = loc["uri"].as_str()?;
        let path = uri_to_relative(root, uri)?;
        let start = &loc["range"]["start"];
        Some(WorkspaceSymbolItem {
            name,
            kind,
            path,
            line: start["line"].as_u64().unwrap_or(0) as u32,
            character: start["character"].as_u64().unwrap_or(0) as u32,
        })
    }).collect()
}

/// What to show when the server answers with an error: its own words when it
/// explains why it will not do what was asked.
fn refusal(error: &Value) -> String {
    const INVALID_PARAMS: i64 = -32602;
    const REQUEST_FAILED: i64 = -32803;
    let explains = matches!(error["code"].as_i64(), Some(INVALID_PARAMS | REQUEST_FAILED));
    error["message"].as_str()
        .filter(|text| explains && !text.trim().is_empty())
        .map(|text| text.chars().filter(|c| !c.is_control()).take(400).collect())
        .unwrap_or_else(|| "ALS rejected this request.".to_string())
}

impl LanguageSession {
    pub async fn connect(executable: &Path, root: &Path, sink: EventSink) -> StudioResult<Self> {
        let mut process = ManagedChild::spawn(executable, root, &[]).await?;
        let writer = Arc::new(AsyncMutex::new(process.child.stdin.take().expect("piped stdin")));
        let stdout = process.child.stdout.take().expect("piped stdout");
        let mut stderr = process.child.stderr.take().expect("piped stderr");
        let (stop, mut stop_rx) = watch::channel(false);
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let id = uuid::Uuid::new_v4().to_string();
        let stopped = Arc::new(AtomicBool::new(false));
        let raw_diagnostics: RawDiagnostics = Arc::default();
        let read_diagnostics = raw_diagnostics.clone();
        let read_pending = pending.clone();
        let read_writer = writer.clone();
        let read_sink = sink.clone();
        let read_id = id.clone();
        let read_stop = stop.clone();
        let mut reader = tokio::spawn(async move {
            let mut reader = BufReader::new(stdout);
            while let Ok(message) = read_frame(&mut reader).await {
                if message.get("method").is_none() {
                    if let Some(id) = message["id"].as_u64() {
                        let sender = read_pending.lock().expect("pending lock").remove(&id);
                        if let Some(sender) = sender {
                            let response = if message.get("error").is_some() {
                                Err(StudioError::new("language_error", refusal(&message["error"])))
                            } else { Ok(message["result"].clone()) };
                            let _ = sender.send(response);
                        }
                    }
                } else if message.get("id").is_some() {
                    let reply = json!({"jsonrpc":"2.0","id":message["id"],"error":{"code":-32601,"message":"Studio does not support this server request."}});
                    if write_frame(&read_writer, &reply).await.is_err() { break; }
                } else if message["method"] == "textDocument/publishDiagnostics" {
                    let params = &message["params"];
                    let Some(uri) = params["uri"].as_str().filter(|s| s.len() <= 16_384) else { continue; };
                    let Some(items) = params["diagnostics"].as_array() else { continue; };
                    if let Some(path) = uri_path(uri) {
                        read_diagnostics.lock().expect("diagnostics lock").insert(path, items.iter().take(2000).cloned().collect());
                    }
                    let diagnostics = items.iter().take(2000).filter_map(|v| serde_json::from_value::<Diagnostic>(v.clone()).ok())
                        .map(|mut d| { if d.message.len() > 4096 { d.message = d.message.chars().take(1024).collect(); } d }).collect();
                    read_sink(StudioEvent::Diagnostics {
                        session_id: read_id.clone(), uri: uri.into(),
                        version: params["version"].as_u64().and_then(|n| u32::try_from(n).ok()), diagnostics,
                    });
                }
            }
            let _ = read_stop.send(true);
        });
        let mut errors = tokio::spawn(async move {
            // Stderr is drained but not persisted: a language server can print private source.
            let mut bytes = [0; 4096];
            while let Ok(n) = stderr.read(&mut bytes).await { if n == 0 { break; } }
        });
        let monitor_pending = pending.clone();
        let monitor_stopped = stopped.clone();
        let monitor_id = id.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = process.child.wait() => {},
                _ = stop_rx.changed() => {},
            }
            process.kill_tree();
            let _ = tokio::time::timeout(Duration::from_secs(2), process.child.wait()).await;
            for task in [&mut reader, &mut errors] {
                if tokio::time::timeout(Duration::from_secs(1), &mut *task).await.is_err() { task.abort(); }
            }
            for (_, sender) in monitor_pending.lock().expect("pending lock").drain() {
                let _ = sender.send(Err(transport_error()));
            }
            monitor_stopped.store(true, Ordering::Release);
            sink(StudioEvent::LanguageStopped { session_id: monitor_id, message: "ALS stopped. Your editor buffers are unchanged.".into() });
        });
        let mut session = Self {
            info: LanguageInfo { session_id: id, name: "ALS".into(), version: None, sync_kind: 0, capabilities: json!({}) },
            writer, pending, raw_diagnostics, sequence: AtomicU64::new(1), stop, stopped,
        };
        let initialized = session.request("initialize", json!({
            "processId":std::process::id(), "rootUri":file_uri(root)?,
            "capabilities":{"general":{"positionEncodings":["utf-16"]},"textDocument":{
                "hover":{"contentFormat":["plaintext","markdown"]},
                "completion":{"completionItem":{"snippetSupport":true,"documentationFormat":["markdown","plaintext"]}},
                "publishDiagnostics":{"versionSupport":true}
            }},
            "initializationOptions":{"codeLens":{"enabled":false}},
            "clientInfo":{"name":"Adesh Studio","version":env!("CARGO_PKG_VERSION")}
        })).await?;
        let sync = &initialized["capabilities"]["textDocumentSync"];
        session.info.sync_kind = sync.as_u64().or_else(|| sync["change"].as_u64()).unwrap_or(0) as u32;
        if !matches!(session.info.sync_kind, 1 | 2) {
            return Err(StudioError::new("unsupported_capability", "ALS does not advertise supported document synchronization."));
        }
        if let Some(encoding) = initialized["capabilities"]["positionEncoding"].as_str()
            && encoding != "utf-16"
        {
            return Err(StudioError::new("unsupported_capability", "ALS selected an unsupported position encoding."));
        }
        session.info.name = initialized["serverInfo"]["name"].as_str().unwrap_or("ALS").chars().take(128).collect();
        session.info.version = initialized["serverInfo"]["version"].as_str().map(|s| s.chars().take(128).collect());
        session.info.capabilities = initialized["capabilities"].clone();
        session.notify("initialized", json!({})).await?;
        Ok(session)
    }

    pub fn is_stopped(&self) -> bool { self.stopped.load(Ordering::Acquire) }

    pub async fn request(&self, method: &str, params: Value) -> StudioResult<Value> {
        if self.is_stopped() { return Err(transport_error()); }
        let id = self.sequence.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        {
            let mut pending = self.pending.lock().expect("pending lock");
            if pending.len() >= 32 { return Err(StudioError::new("resource_limit", "Too many pending language requests.")); }
            pending.insert(id, sender);
        }
        let result = async {
            self.write(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})).await?;
            tokio::time::timeout(Duration::from_secs(5), receiver).await
                .map_err(|_| StudioError::new("language_timeout", "ALS did not answer within five seconds."))?
                .map_err(|_| transport_error())?
        }.await;
        self.pending.lock().expect("pending lock").remove(&id);
        result
    }

    async fn write(&self, message: &Value) -> StudioResult<()> {
        let result = tokio::time::timeout(Duration::from_secs(3), write_frame(&self.writer, message)).await;
        match result {
            Ok(Ok(())) => Ok(()),
            _ => { let _ = self.stop.send(true); Err(transport_error()) }
        }
    }

    async fn notify(&self, method: &str, params: Value) -> StudioResult<()> {
        self.write(&json!({"jsonrpc":"2.0","method":method,"params":params})).await
    }

    pub async fn open(&self, path: &Path, document: &DocumentSnapshot) -> StudioResult<()> {
        self.notify("textDocument/didOpen", json!({"textDocument":{
            "uri":file_uri(path)?,"languageId":if path.extension().is_some_and(|e| e == "adl") { "adl" } else { "adesh" },"version":document.version,"text":document.text
        }})).await
    }

    pub async fn change(&self, path: &Path, document: &DocumentSnapshot) -> StudioResult<()> {
        self.notify("textDocument/didChange", json!({"textDocument":{
            "uri":file_uri(path)?,"version":document.version
        },"contentChanges":[{"text":document.text}]})).await
    }

    pub async fn close(&self, path: &Path) -> StudioResult<()> {
        self.raw_diagnostics.lock().expect("diagnostics lock").remove(dunce::simplified(path));
        self.notify("textDocument/didClose", json!({"textDocument":{"uri":file_uri(path)?}})).await
    }

    pub async fn position_request(&self, method: &str, path: &Path, line: Option<(u32, u32)>) -> StudioResult<Value> {
        let mut params = json!({"textDocument":{"uri":file_uri(path)?}});
        if let Some((line, character)) = line { params["position"] = json!({"line":line,"character":character}); }
        self.request(method, params).await
    }

    pub async fn references_request(&self, path: &Path, line: u32, character: u32) -> StudioResult<Value> {
        self.request("textDocument/references", json!({
            "textDocument": { "uri": file_uri(path)? },
            "position": { "line": line, "character": character },
            "context": { "includeDeclaration": true }
        })).await
    }

    pub fn supports_capability(&self, key: &str) -> bool {
        let cap = &self.info.capabilities[key];
        match cap {
            Value::Bool(b) => *b,
            Value::Object(_) => true,
            _ => false,
        }
    }

    pub async fn workspace_symbols(&self, query: &str) -> StudioResult<Value> {
        self.request("workspace/symbol", json!({ "query": query })).await
    }

    pub async fn inlay_hints(&self, path: &Path, start_line: u32, end_line: u32) -> StudioResult<Value> {
        self.request("textDocument/inlayHint", json!({
            "textDocument": { "uri": file_uri(path)? },
            "range": {
                "start": { "line": start_line, "character": 0 },
                "end": { "line": end_line, "character": 0 }
            }
        })).await
    }

    pub async fn rename(&self, path: &Path, line: u32, character: u32, new_name: &str) -> StudioResult<Value> {
        self.request("textDocument/rename", json!({
            "textDocument": { "uri": file_uri(path)? },
            "position": { "line": line, "character": character },
            "newName": new_name
        })).await
    }

    fn diagnostics_in(&self, path: &Path, start_line: u32, end_line: u32) -> Value {
        let known = self.raw_diagnostics.lock().expect("diagnostics lock");
        known.get(dunce::simplified(path)).into_iter().flatten().filter(|d| {
            let (start, end) = (d["range"]["start"]["line"].as_u64(), d["range"]["end"]["line"].as_u64());
            start.is_some_and(|line| line <= end_line.into()) && end.is_some_and(|line| line >= start_line.into())
        }).cloned().collect()
    }

    pub async fn code_actions(
        &self,
        path: &Path,
        start_line: u32,
        start_character: u32,
        end_line: u32,
        end_character: u32,
    ) -> StudioResult<Value> {
        self.request("textDocument/codeAction", json!({
            "textDocument": { "uri": file_uri(path)? },
            "range": {
                "start": { "line": start_line, "character": start_character },
                "end": { "line": end_line, "character": end_character }
            },
            "context": { "diagnostics": self.diagnostics_in(path, start_line, end_line) }
        })).await
    }

    pub async fn shutdown(&self) {
        let _ = tokio::time::timeout(Duration::from_secs(1), self.request("shutdown", Value::Null)).await;
        let _ = self.notify("exit", Value::Null).await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let _ = self.stop.send(true);
    }
}

impl Drop for LanguageSession {
    fn drop(&mut self) { let _ = self.stop.send(true); }
}

pub(crate) async fn write_frame(writer: &AsyncMutex<ChildStdin>, message: &Value) -> StudioResult<()> {
    let bytes = serde_json::to_vec(message).map_err(|_| transport_error())?;
    if bytes.len() > MAX_MESSAGE { return Err(StudioError::new("resource_limit", "Language message is too large.")); }
    let mut writer = writer.lock().await;
    writer.write_all(format!("Content-Length: {}\r\n\r\n", bytes.len()).as_bytes()).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

pub(crate) async fn read_frame(reader: &mut (impl AsyncRead + Unpin)) -> StudioResult<Value> {
    let mut header = Vec::new();
    loop {
        header.push(reader.read_u8().await?);
        if header.ends_with(b"\r\n\r\n") { break; }
        if header.len() >= 8192 { return Err(transport_error()); }
    }
    let header = std::str::from_utf8(&header).map_err(|_| transport_error())?;
    let lengths: Vec<_> = header.split("\r\n").filter_map(|line| line.split_once(':'))
        .filter(|(key, _)| key.eq_ignore_ascii_case("Content-Length")).collect();
    if lengths.len() != 1 { return Err(transport_error()); }
    let length: usize = lengths[0].1.trim().parse().map_err(|_| transport_error())?;
    if length == 0 || length > MAX_MESSAGE { return Err(transport_error()); }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).await?;
    serde_json::from_slice(&body).map_err(|_| transport_error())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_request_says_why() {
        let said = json!({"code": -32803, "message": "`b` is already used\n in a.adesh"});
        assert_eq!(refusal(&said), "`b` is already used in a.adesh");
        for other in [json!({"code": -32603, "message": "stack trace"}), json!({"code": -32803}), json!(null)] {
            assert_eq!(refusal(&other), "ALS rejected this request.");
        }
    }

    #[tokio::test]
    async fn framing_rejects_duplicate_oversized_and_truncated_messages() {
        for bytes in [
            b"Content-Length: 2\r\nContent-Length: 2\r\n\r\n{}".as_slice(),
            b"Content-Length: 8388609\r\n\r\n",
            b"Content-Length: 2\r\n\r\n{",
            b"Other: 2\r\n\r\n{}",
        ] {
            assert!(read_frame(&mut &bytes[..]).await.is_err());
        }
        let bytes = b"Content-Length: 2\r\n\r\n{}";
        assert_eq!(read_frame(&mut &bytes[..]).await.unwrap(), json!({}));
    }

    #[test]
    fn maps_file_uris_inside_root_and_rejects_escapes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let inside = root.join("src").join("main.adesh");
        let uri = file_uri(&inside).unwrap();
        assert_eq!(uri_to_relative(&root, &uri).as_deref(), Some("src/main.adesh"));
        let outside = root.parent().unwrap().join("secret.adesh");
        let outside_uri = file_uri(&outside).unwrap();
        assert_eq!(uri_to_relative(&root, &outside_uri), None);
        let locs = parse_locations(&root, &json!([
            {"uri": uri, "range": {"start": {"line": 2, "character": 4}, "end": {"line": 2, "character": 9}}},
            {"uri": outside_uri, "range": {"start": {"line": 0, "character": 0}, "end": {"line": 0, "character": 1}}}
        ]));
        assert_eq!(locs.len(), 1);
        assert_eq!(locs[0].line, 2);
        assert_eq!(locs[0].character, 4);
    }

    #[tokio::test]
    #[ignore = "Requires the installed Windows ALS executable"]
    async fn installed_als_hover_full_sync_and_bounded_shutdown() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let server = LanguageSession::connect(Path::new("C:\\Program Files\\AdeshLang\\bin\\als.exe"), &root, Arc::new(|_| {})).await.unwrap();
        assert!(server.info.sync_kind > 0);
        let path = root.join("main.adesh");
        let mut document = DocumentSnapshot {
            document_id:"test".into(),relative_path:"main.adesh".into(),version:1,saved_version:1,
            text:"let value = 42;\nprint(value);\n".into(),newline:"lf".into(),has_bom:false,recovery_text:None,
        };
        server.open(&path, &document).await.unwrap();
        let hover = server.position_request("textDocument/hover", &path, Some((1, 7))).await.unwrap();
        assert!(hover.to_string().contains("value"));
        document.version = 2;
        document.text = "JSON.pa".into();
        server.change(&path, &document).await.unwrap();
        let completion = server.position_request("textDocument/completion", &path, Some((0, 7))).await.unwrap();
        assert!(completion.is_array() || completion.is_object() || completion.is_null());
        let started = std::time::Instant::now();
        server.shutdown().await;
        for _ in 0..50 {
            if server.is_stopped() { break; }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        assert!(server.is_stopped());
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
