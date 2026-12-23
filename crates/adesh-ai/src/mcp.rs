//! MCP client and dual-era server (2025-11-25 initialize + 2026-07-28 discover).

use crate::compiler::CompilerHost;
use crate::error::{AiError, Result};
use crate::fs_sandbox::FsSandbox;
use crate::paths::AdiPaths;
use crate::permissions::PermissionProfile;
use crate::registry::{ToolRegistry, mcp_input_schema};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub const PROTOCOL_MODERN: &str = "2026-07-28";
pub const PROTOCOL_LEGACY: &str = "2025-11-25";
pub const SUPPORTED_VERSIONS: &[&str] =
    &[PROTOCOL_MODERN, PROTOCOL_LEGACY, "2025-03-26", "2024-11-05"];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub transport: String,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpConfigFile {
    #[serde(default)]
    pub servers: BTreeMap<String, McpServerConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    #[serde(default)]
    pub id: Option<Value>,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

pub fn user_mcp_config(paths: &AdiPaths) -> PathBuf {
    paths.config_dir.join("mcp.json")
}

pub fn project_mcp_config(project_root: &Path) -> PathBuf {
    project_root.join(".adesh").join("mcp.json")
}

pub fn load_mcp_config(paths: &AdiPaths, project_root: &Path) -> Result<McpConfigFile> {
    let mut merged = McpConfigFile::default();
    for path in [user_mcp_config(paths), project_mcp_config(project_root)] {
        if path.exists() {
            let file: McpConfigFile = serde_json::from_slice(&std::fs::read(&path)?)?;
            for (name, server) in file.servers {
                merged.servers.insert(name, server);
            }
        }
    }
    Ok(merged)
}

pub fn save_mcp_config(path: &Path, config: &McpConfigFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_vec_pretty(config)?)?;
    Ok(())
}

pub fn add_server(
    paths: &AdiPaths,
    project_root: &Path,
    server: McpServerConfig,
    project: bool,
) -> Result<()> {
    let path = if project {
        project_mcp_config(project_root)
    } else {
        user_mcp_config(paths)
    };
    let mut config = if path.exists() {
        serde_json::from_slice(&std::fs::read(&path)?)?
    } else {
        McpConfigFile::default()
    };
    config.servers.insert(server.name.clone(), server);
    save_mcp_config(&path, &config)
}

pub fn remove_server(paths: &AdiPaths, project_root: &Path, name: &str) -> Result<()> {
    for path in [user_mcp_config(paths), project_mcp_config(project_root)] {
        if !path.exists() {
            continue;
        }
        let mut config: McpConfigFile = serde_json::from_slice(&std::fs::read(&path)?)?;
        if config.servers.remove(name).is_some() {
            save_mcp_config(&path, &config)?;
            return Ok(());
        }
    }
    Err(AiError::msg(format!("MCP server `{name}` was not found")))
}

pub struct McpServer {
    pub compiler: Arc<dyn CompilerHost>,
    pub project_root: PathBuf,
    pub paths: AdiPaths,
    pub allow_writes: bool,
    initialized: bool,
    era: &'static str,
    session_id: String,
}

impl McpServer {
    pub fn new(
        compiler: Arc<dyn CompilerHost>,
        project_root: PathBuf,
        paths: AdiPaths,
        allow_writes: bool,
    ) -> Self {
        Self {
            compiler,
            project_root,
            paths,
            allow_writes,
            initialized: false,
            era: "unknown",
            session_id: uuid::Uuid::new_v4().to_string(),
        }
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn handle(&mut self, raw: &str) -> Result<Option<Value>> {
        let request: JsonRpcRequest = serde_json::from_str(raw)?;
        if request.jsonrpc != "2.0" {
            return Ok(Some(rpc_error(request.id, -32600, "jsonrpc must be 2.0")));
        }
        if request.method == "notifications/initialized" || request.id.is_none() {
            if request.method == "notifications/initialized" {
                self.initialized = true;
            }
            return Ok(None);
        }
        let id = request.id.clone();
        match self.dispatch(&request) {
            Ok(result) => Ok(Some(json!({"jsonrpc":"2.0","id": id,"result": result}))),
            Err(err) => Ok(Some(rpc_error(id, err.0, &err.1))),
        }
    }

    fn dispatch(&mut self, request: &JsonRpcRequest) -> std::result::Result<Value, (i64, String)> {
        match request.method.as_str() {
            "server/discover" => {
                self.era = "modern";
                self.initialized = true;
                Ok(discover_result())
            }
            "initialize" => {
                self.era = "legacy";
                let requested = request
                    .params
                    .get("protocolVersion")
                    .and_then(|v| v.as_str())
                    .unwrap_or(PROTOCOL_LEGACY);
                let version = if SUPPORTED_VERSIONS.contains(&requested) {
                    requested
                } else {
                    PROTOCOL_LEGACY
                };
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": server_capabilities(),
                    "serverInfo": {"name": "adesh-ai", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": "Adesh Intelligence MCP server. Tools are confined to the project workspace. Mutating tools stay disabled unless the operator starts the server with --yes."
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" | "tools/call" | "resources/list" | "resources/read" | "prompts/list"
            | "prompts/get"
                if !self.initialized =>
            {
                Err((
                    -32002,
                    "MCP server is not initialized; complete server/discover or initialize plus notifications/initialized".into(),
                ))
            }
            "tools/list" => Ok(json!({"tools": list_tools()})),
            "tools/call" => self.call_tool(&request.params),
            "resources/list" => Ok(json!({"resources": list_resources()})),
            "resources/read" => self.read_resource(&request.params),
            "prompts/list" => Ok(json!({"prompts": list_prompts()})),
            "prompts/get" => get_prompt(&request.params),
            other => Err((-32601, format!("method `{other}` is not supported"))),
        }
    }

    fn call_tool(&self, params: &Value) -> std::result::Result<Value, (i64, String)> {
        let name = params
            .get("name")
            .and_then(|v| v.as_str())
            .ok_or((-32602, "tool name is required".into()))?;
        let arguments = params.get("arguments").cloned().unwrap_or(json!({}));
        match execute_mcp_tool(
            self.compiler.clone(),
            &self.project_root,
            &self.paths,
            name,
            &arguments,
            self.allow_writes,
        ) {
            Ok(text) => Ok(json!({
                "content": [{"type": "text", "text": text}],
                "isError": false
            })),
            Err(err) => Ok(json!({
                "content": [{"type": "text", "text": err.to_string()}],
                "isError": true
            })),
        }
    }

    fn read_resource(&self, params: &Value) -> std::result::Result<Value, (i64, String)> {
        let uri = params
            .get("uri")
            .and_then(|v| v.as_str())
            .ok_or((-32602, "resource uri is required".into()))?;
        let text = read_named_resource(self.compiler.clone(), &self.project_root, uri)
            .map_err(|e| (-32000, e.to_string()))?;
        Ok(json!({
            "contents": [{"uri": uri, "mimeType": "text/plain", "text": text}]
        }))
    }
}

fn discover_result() -> Value {
    json!({
        "resultType": "complete",
        "supportedVersions": SUPPORTED_VERSIONS,
        "capabilities": server_capabilities(),
        "instructions": "Adesh Intelligence exposes compiler diagnostics, IR inspection, and sandboxed project tools.",
        "ttlMs": 3_600_000,
        "cacheScope": "private",
        "_meta": {
            "io.modelcontextprotocol/serverInfo": {
                "name": "adesh-ai",
                "version": env!("CARGO_PKG_VERSION")
            }
        }
    })
}

fn server_capabilities() -> Value {
    json!({
        "tools": {"listChanged": false},
        "resources": {"subscribe": false, "listChanged": false},
        "prompts": {"listChanged": false},
        "logging": {}
    })
}

fn list_tools() -> Vec<Value> {
    let registry = ToolRegistry::builtin();
    registry
        .list()
        .into_iter()
        .filter(|tool| {
            matches!(
                tool.name.as_str(),
                "diagnose"
                    | "inspect_ast"
                    | "inspect_hir"
                    | "inspect_mir"
                    | "inspect_lir"
                    | "inspect_vir"
                    | "inspect_ssa"
                    | "inspect_machine"
                    | "inspect_cfg"
                    | "inspect_optimize"
                    | "inspect_regalloc"
                    | "inspect_link"
                    | "trace_pipeline"
                    | "analyze_ownership"
                    | "analyze_async"
                    | "search_symbols"
                    | "read_file"
                    | "list_directory"
                    | "search_content"
                    | "git_status"
                    | "git_diff"
            )
        })
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": mcp_input_schema(tool)
            })
        })
        .collect()
}

fn list_resources() -> Vec<Value> {
    vec![
        json!({"uri": "adesh://compiler/backends", "name": "backends", "mimeType": "text/plain"}),
        json!({"uri": "adesh://project/root", "name": "project-root", "mimeType": "text/plain"}),
    ]
}

fn list_prompts() -> Vec<Value> {
    vec![
        json!({"name": "diagnose", "description": "Diagnose an Adesh source file", "arguments": [{"name": "path", "required": true}]}),
        json!({"name": "ownership", "description": "Explain ownership diagnostics", "arguments": [{"name": "path", "required": true}]}),
    ]
}

fn get_prompt(params: &Value) -> std::result::Result<Value, (i64, String)> {
    let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let path = params
        .pointer("/arguments/path")
        .and_then(|v| v.as_str())
        .unwrap_or("main.adesh");
    match name {
        "diagnose" | "ownership" => Ok(json!({
            "description": format!("{name} {path}"),
            "messages": [{
                "role": "user",
                "content": {"type": "text", "text": format!("Use compiler diagnostics for `{path}`. Do not invent language rules.")}
            }]
        })),
        _ => Err((-32602, format!("unknown prompt `{name}`"))),
    }
}

fn read_named_resource(
    compiler: Arc<dyn CompilerHost>,
    project_root: &Path,
    uri: &str,
) -> Result<String> {
    match uri {
        "adesh://compiler/backends" => Ok(crate::intel::backend_notes(project_root)),
        "adesh://project/root" => Ok(project_root.display().to_string()),
        other if other.starts_with("adesh://file/") => {
            let rel = other.trim_start_matches("adesh://file/");
            let sandbox = sandbox(project_root, false)?;
            sandbox.read_file(rel)
        }
        other if other.starts_with("adesh://diagnose/") => {
            let rel = other.trim_start_matches("adesh://diagnose/");
            let sandbox = sandbox(project_root, false)?;
            let source = sandbox.read_file(rel)?;
            Ok(serde_json::to_string_pretty(
                &compiler.diagnose_source(Some(rel), &source),
            )?)
        }
        _ => Err(AiError::msg(format!("unknown resource `{uri}`"))),
    }
}

pub fn execute_mcp_tool(
    compiler: Arc<dyn CompilerHost>,
    project_root: &Path,
    paths: &AdiPaths,
    name: &str,
    arguments: &Value,
    allow_writes: bool,
) -> Result<String> {
    let registry = ToolRegistry::builtin();
    let args_text = arguments.to_string();
    registry.validate_call(name, arguments, &[])?;
    if matches!(
        name,
        "write_file" | "create_file" | "delete_file" | "rename_file" | "run_tests"
    ) && !allow_writes
    {
        return Err(AiError::Permission(
            "MCP server refuses mutating tools unless started with --yes".into(),
        ));
    }
    let allowed = registry
        .list()
        .iter()
        .map(|t| t.name.clone())
        .collect::<Vec<_>>();
    let ctx = crate::tools::ToolContext {
        paths,
        project_root,
        compiler,
        assume_yes: allow_writes,
        allowed_tools: &allowed,
    };
    let result = crate::tools::execute_tool(
        &ctx,
        &crate::types::ToolCall {
            id: "mcp".into(),
            name: name.to_string(),
            arguments: args_text,
        },
    )?;
    Ok(result.output)
}

fn sandbox(project_root: &Path, assume_yes: bool) -> Result<FsSandbox> {
    FsSandbox::new(
        project_root.to_path_buf(),
        PermissionProfile::load(&AdiPaths::project_permissions(project_root))?,
        false,
        assume_yes,
    )
}

fn rpc_error(id: Option<Value>, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id": id, "error": {"code": code, "message": message}})
}

pub async fn serve_stdio(mut server: McpServer) -> Result<()> {
    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = server.handle(&line)? {
            let mut encoded = serde_json::to_string(&response)?;
            encoded.push('\n');
            stdout.write_all(encoded.as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}

pub async fn serve_http(server: McpServer, bind: &str, token: Option<String>) -> Result<()> {
    crate::http_serve::serve_mcp(server, bind, token).await
}

pub async fn client_stdio_request(
    command: &str,
    args: &[String],
    method: &str,
    params: Value,
) -> Result<Value> {
    match tokio::time::timeout(
        std::time::Duration::from_secs(30),
        client_stdio_request_inner(command, args, method, params),
    )
    .await
    {
        Ok(result) => result,
        Err(_) => Err(AiError::Timeout("mcp stdio".into())),
    }
}

async fn client_stdio_request_inner(
    command: &str,
    args: &[String],
    method: &str,
    params: Value,
) -> Result<Value> {
    use tokio::process::Command;
    let mut child = Command::new(command)
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| AiError::msg("mcp stdin missing"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| AiError::msg("mcp stdout missing"))?;
    let mut reader = BufReader::new(stdout);
    // Dual-era probe.
    write_rpc(&mut stdin, 1, "server/discover", json!({
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": PROTOCOL_MODERN,
            "io.modelcontextprotocol/clientInfo": {"name": "adesh-ai", "version": env!("CARGO_PKG_VERSION")},
            "io.modelcontextprotocol/clientCapabilities": {}
        }
    })).await?;
    let discover = read_rpc(&mut reader).await?;
    if discover.get("error").is_some() {
        write_rpc(
            &mut stdin,
            2,
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_LEGACY,
                "capabilities": {},
                "clientInfo": {"name": "adesh-ai", "version": env!("CARGO_PKG_VERSION")}
            }),
        )
        .await?;
        let _ = read_rpc(&mut reader).await?;
        write_rpc_notify(&mut stdin, "notifications/initialized").await?;
    }
    write_rpc(&mut stdin, 3, method, params).await?;
    let response = read_rpc(&mut reader).await?;
    let _ = child.kill().await;
    if let Some(error) = response.get("error") {
        return Err(AiError::msg(error.to_string()));
    }
    Ok(response.get("result").cloned().unwrap_or(Value::Null))
}

pub async fn client_http_request(
    url: &str,
    method: &str,
    params: Value,
    token: Option<&str>,
) -> Result<Value> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| AiError::Http(e.to_string()))?;
    // Probe modern discover first.
    let discover = post_http(&client, url, 1, "server/discover", json!({
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": PROTOCOL_MODERN,
            "io.modelcontextprotocol/clientInfo": {"name": "adesh-ai", "version": env!("CARGO_PKG_VERSION")},
            "io.modelcontextprotocol/clientCapabilities": {}
        }
    }), token).await;
    if discover
        .as_ref()
        .ok()
        .and_then(|v| v.get("error"))
        .is_some()
        || discover.is_err()
    {
        let _ = post_http(
            &client,
            url,
            2,
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_LEGACY,
                "capabilities": {},
                "clientInfo": {"name": "adesh-ai", "version": env!("CARGO_PKG_VERSION")}
            }),
            token,
        )
        .await?;
        post_http_notify(&client, url, "notifications/initialized", token).await?;
    }
    let response = post_http(&client, url, 3, method, params, token).await?;
    if let Some(error) = response.get("error") {
        return Err(AiError::msg(error.to_string()));
    }
    Ok(response.get("result").cloned().unwrap_or(Value::Null))
}

async fn post_http_notify(
    client: &reqwest::Client,
    url: &str,
    method: &str,
    token: Option<&str>,
) -> Result<()> {
    let mut req = client
        .post(url)
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL_LEGACY)
        .json(&json!({"jsonrpc":"2.0","method": method}));
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    let response = req.send().await.map_err(|e| AiError::Http(e.to_string()))?;
    if !response.status().is_success() && response.status().as_u16() != 202 {
        return Err(AiError::Http(format!(
            "MCP notification `{method}` failed with {}",
            response.status()
        )));
    }
    Ok(())
}

async fn post_http(
    client: &reqwest::Client,
    url: &str,
    id: i64,
    method: &str,
    params: Value,
    token: Option<&str>,
) -> Result<Value> {
    let mut req = client
        .post(url)
        .header("Accept", "application/json, text/event-stream")
        .header("MCP-Protocol-Version", PROTOCOL_MODERN)
        .json(&json!({"jsonrpc":"2.0","id": id, "method": method, "params": params}));
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    let response = req.send().await.map_err(|e| AiError::Http(e.to_string()))?;
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let body = response
        .text()
        .await
        .map_err(|e| AiError::Http(e.to_string()))?;
    if content_type.contains("text/event-stream") {
        for line in body.lines() {
            if let Some(data) = line.strip_prefix("data:") {
                let value: Value = serde_json::from_str(data.trim())?;
                if value.get("id") == Some(&json!(id)) {
                    return Ok(value);
                }
            }
        }
        return Err(AiError::msg(
            "MCP SSE stream did not include the request id",
        ));
    }
    Ok(serde_json::from_str(&body)?)
}

async fn write_rpc(
    stdin: &mut tokio::process::ChildStdin,
    id: i64,
    method: &str,
    params: Value,
) -> Result<()> {
    let mut line = serde_json::to_string(
        &json!({"jsonrpc":"2.0","id": id, "method": method, "params": params}),
    )?;
    line.push('\n');
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await?;
    Ok(())
}

async fn write_rpc_notify(stdin: &mut tokio::process::ChildStdin, method: &str) -> Result<()> {
    let mut line = serde_json::to_string(&json!({"jsonrpc":"2.0","method": method}))?;
    line.push('\n');
    stdin.write_all(line.as_bytes()).await?;
    stdin.flush().await?;
    Ok(())
}

async fn read_rpc(reader: &mut BufReader<tokio::process::ChildStdout>) -> Result<Value> {
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    Ok(serde_json::from_str(line.trim())?)
}

pub fn inspect_status(paths: &AdiPaths, project_root: &Path) -> Result<String> {
    let config = load_mcp_config(paths, project_root)?;
    let mut out = format!("mcp servers: {}\n", config.servers.len());
    for (name, server) in config.servers {
        out.push_str(&format!(
            "- {name} transport={} enabled={} command={:?} url={:?}\n",
            if server.transport.is_empty() {
                "stdio"
            } else {
                &server.transport
            },
            server.enabled,
            server.command,
            server.url
        ));
    }
    Ok(out)
}
