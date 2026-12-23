//! A2A 1.0 JSON-RPC client/server with 0.3 method-name compatibility.

use crate::compiler::CompilerHost;
use crate::error::{AiError, Result};
use crate::fs_sandbox::FsSandbox;
use crate::paths::AdiPaths;
use crate::permissions::PermissionProfile;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A2aRemote {
    pub name: String,
    pub url: String,
    #[serde(default)]
    pub token_env: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct A2aConfigFile {
    #[serde(default)]
    pub agents: BTreeMap<String, A2aRemote>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct A2aTask {
    pub id: String,
    pub context_id: String,
    pub state: String,
    pub input: String,
    pub output: String,
}

pub fn config_path(paths: &AdiPaths) -> PathBuf {
    paths.config_dir.join("a2a.json")
}

pub fn load_config(paths: &AdiPaths) -> Result<A2aConfigFile> {
    let path = config_path(paths);
    if !path.exists() {
        return Ok(A2aConfigFile::default());
    }
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

pub fn save_config(paths: &AdiPaths, config: &A2aConfigFile) -> Result<()> {
    paths.ensure()?;
    std::fs::write(config_path(paths), serde_json::to_vec_pretty(config)?)?;
    Ok(())
}

pub fn agent_card(url: &str) -> Value {
    json!({
        "name": "Adesh Intelligence",
        "description": "Compiler-aware AdeshLang engineering agent. MCP supplies tools; A2A delegates tasks.",
        "version": env!("CARGO_PKG_VERSION"),
        "supportedInterfaces": [{
            "url": url,
            "protocolBinding": "JSONRPC",
            "protocolVersion": "1.0"
        }],
        "capabilities": {
            "streaming": false,
            "pushNotifications": false
        },
        "defaultInputModes": ["text/plain"],
        "defaultOutputModes": ["text/plain"],
        "skills": [
            {"id": "diagnose", "name": "Compiler diagnostics", "description": "Run the Adesh compiler on a workspace file", "tags": ["compiler"]},
            {"id": "ownership", "name": "Ownership analysis", "description": "Explain ownership diagnostics from the compiler", "tags": ["memory"]},
            {"id": "research", "name": "Repository research", "description": "Inspect the authorized workspace", "tags": ["research"]}
        ]
    })
}

pub struct A2aServer {
    pub compiler: Arc<dyn CompilerHost>,
    pub project_root: PathBuf,
    pub paths: AdiPaths,
    tasks: BTreeMap<String, A2aTask>,
    cancel_flags: BTreeMap<String, Arc<AtomicBool>>,
}

impl A2aServer {
    pub fn new(compiler: Arc<dyn CompilerHost>, project_root: PathBuf, paths: AdiPaths) -> Self {
        let mut server = Self {
            compiler,
            project_root,
            paths,
            tasks: BTreeMap::new(),
            cancel_flags: BTreeMap::new(),
        };
        let _ = server.load_tasks();
        server
    }

    fn task_dir(&self) -> PathBuf {
        self.paths.home.join("a2a-tasks")
    }

    fn load_tasks(&mut self) -> Result<()> {
        let dir = self.task_dir();
        if !dir.exists() {
            return Ok(());
        }
        for entry in std::fs::read_dir(dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let task: A2aTask = serde_json::from_slice(&std::fs::read(path)?)?;
            self.tasks.insert(task.id.clone(), task);
        }
        Ok(())
    }

    fn persist_task(&self, task: &A2aTask) -> Result<()> {
        let dir = self.task_dir();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{}.json", task.id));
        let tmp = dir.join(format!("{}.{}.tmp", task.id, uuid::Uuid::new_v4()));
        std::fs::write(&tmp, serde_json::to_vec_pretty(task)?)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }

    pub fn handle(&mut self, request: &Value) -> Value {
        let id = request.get("id").cloned().unwrap_or(Value::Null);
        let method = request.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = request.get("params").cloned().unwrap_or(json!({}));
        match self.dispatch(method, &params) {
            Ok(result) => json!({"jsonrpc":"2.0","id": id, "result": result}),
            Err(err) => {
                json!({"jsonrpc":"2.0","id": id, "error": {"code": -32000, "message": err.to_string()}})
            }
        }
    }

    fn dispatch(&mut self, method: &str, params: &Value) -> Result<Value> {
        match method {
            "SendMessage" | "message/send" => self.send_message(params),
            "GetTask" | "tasks/get" => self.get_task(params),
            "CancelTask" | "tasks/cancel" => self.cancel_task(params),
            "ListTasks" | "tasks/list" => {
                Ok(json!({"tasks": self.tasks.values().cloned().collect::<Vec<_>>() }))
            }
            other => Err(AiError::msg(format!("unsupported A2A method `{other}`"))),
        }
    }

    pub fn begin_message(&mut self, request: &Value) -> Result<PreparedTask> {
        let params = request.get("params").cloned().unwrap_or(json!({}));
        let text = extract_text(&params);
        if text.trim().is_empty() {
            return Err(AiError::msg("A2A message text is required"));
        }
        let task_id = uuid::Uuid::new_v4().to_string();
        let context_id = params
            .pointer("/message/contextId")
            .and_then(|v| v.as_str())
            .unwrap_or(&task_id)
            .to_string();
        let flag = Arc::new(AtomicBool::new(false));
        self.cancel_flags.insert(task_id.clone(), flag.clone());
        let task = A2aTask {
            id: task_id.clone(),
            context_id,
            state: "TASK_STATE_WORKING".into(),
            input: text.clone(),
            output: String::new(),
        };
        self.persist_task(&task)?;
        self.tasks.insert(task_id.clone(), task);
        Ok(PreparedTask {
            request_id: request.get("id").cloned().unwrap_or(Value::Null),
            task_id,
            text,
            flag,
            compiler: self.compiler.clone(),
            project_root: self.project_root.clone(),
            paths: self.paths.clone(),
        })
    }

    pub fn finish_message(&mut self, prepared: PreparedTask, output: Result<String>) -> Value {
        let mut task = self
            .tasks
            .get(&prepared.task_id)
            .cloned()
            .unwrap_or(A2aTask {
                id: prepared.task_id.clone(),
                context_id: prepared.task_id.clone(),
                state: "TASK_STATE_WORKING".into(),
                input: prepared.text.clone(),
                output: String::new(),
            });
        if prepared.flag.load(Ordering::SeqCst) || task.state == "TASK_STATE_CANCELED" {
            task.state = "TASK_STATE_CANCELED".into();
            task.output = "task cancelled".into();
        } else {
            match output {
                Ok(text) => {
                    task.state = "TASK_STATE_COMPLETED".into();
                    task.output = text;
                }
                Err(err) => {
                    task.state = "TASK_STATE_FAILED".into();
                    task.output = err.to_string();
                }
            }
        }
        let _ = self.persist_task(&task);
        self.tasks.insert(task.id.clone(), task.clone());
        json!({"jsonrpc":"2.0","id": prepared.request_id, "result": task_json(&task)})
    }

    fn send_message(&mut self, params: &Value) -> Result<Value> {
        let request = json!({"params": params, "id": Value::Null});
        let prepared = self.begin_message(&request)?;
        let output = prepared.execute();
        let response = self.finish_message(prepared, output);
        Ok(response.get("result").cloned().unwrap_or(Value::Null))
    }

    fn get_task(&self, params: &Value) -> Result<Value> {
        let id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AiError::msg("task id is required"))?;
        let task = self
            .tasks
            .get(id)
            .ok_or_else(|| AiError::msg("task not found"))?;
        Ok(task_json(task))
    }

    fn cancel_task(&mut self, params: &Value) -> Result<Value> {
        let id = params
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AiError::msg("task id is required"))?;
        if let Some(flag) = self.cancel_flags.get(id) {
            flag.store(true, Ordering::SeqCst);
        }
        let task = self
            .tasks
            .get_mut(id)
            .ok_or_else(|| AiError::msg("task not found"))?;
        if matches!(
            task.state.as_str(),
            "TASK_STATE_COMPLETED"
                | "TASK_STATE_FAILED"
                | "TASK_STATE_CANCELED"
                | "TASK_STATE_REJECTED"
        ) {
            return Err(AiError::msg("task is already terminal"));
        }
        task.state = "TASK_STATE_CANCELED".into();
        let snapshot = task.clone();
        self.persist_task(&snapshot)?;
        Ok(task_json(&snapshot))
    }
}

fn execute_local(
    compiler: Arc<dyn CompilerHost>,
    project_root: &Path,
    paths: &AdiPaths,
    text: &str,
) -> Result<String> {
    let sandbox = FsSandbox::new(
        project_root.to_path_buf(),
        PermissionProfile::load(&AdiPaths::project_permissions(project_root))?,
        false,
        false,
    )?;
    if let Some(path) = extract_adesh_path(text) {
        let source = sandbox.read_file(&path)?;
        let report = compiler.diagnose_source(Some(&path), &source);
        let mut out = crate::intel::explain_report(&report, &source);
        if text.to_ascii_lowercase().contains("ownership") {
            out.push_str(&crate::intel::explain_ownership_from_report(&report));
        }
        return Ok(out);
    }
    let index = crate::codeindex::CodeIndex::open(paths)?;
    let hits = index.search(text, 8).unwrap_or_default();
    Ok(format!(
        "ADI accepted the A2A task and entered the local research path. No workspace `.adesh` path was present, so the compiler was not invoked.\nindexed hits: {}\nrequest: {text}",
        hits.len()
    ))
}

pub struct PreparedTask {
    request_id: Value,
    task_id: String,
    text: String,
    flag: Arc<AtomicBool>,
    compiler: Arc<dyn CompilerHost>,
    project_root: PathBuf,
    paths: AdiPaths,
}

impl PreparedTask {
    pub fn execute(&self) -> Result<String> {
        if self.flag.load(Ordering::SeqCst) {
            return Err(AiError::Cancelled);
        }
        execute_local(
            self.compiler.clone(),
            &self.project_root,
            &self.paths,
            &self.text,
        )
    }

    pub async fn execute_async(&self) -> Result<String> {
        if self.flag.load(Ordering::SeqCst) {
            return Err(AiError::Cancelled);
        }
        if extract_adesh_path(&self.text).is_some() {
            return self.execute();
        }
        match crate::runtime::AdiRuntime::open_at(
            self.compiler.clone(),
            self.paths.clone(),
            self.project_root.clone(),
        ) {
            Ok(runtime) if runtime.config.is_configured() => {
                if self.flag.load(Ordering::SeqCst) {
                    return Err(AiError::Cancelled);
                }
                let checkpoint =
                    crate::agent_loop::run_agent(&runtime, "research", &self.text, false, None)
                        .await?;
                if self.flag.load(Ordering::SeqCst) {
                    return Err(AiError::Cancelled);
                }
                Ok(format!(
                    "ADI entered the research agent runtime.\ncheckpoint={} state={}\n{}",
                    checkpoint.id, checkpoint.state, checkpoint.report
                ))
            }
            _ => self.execute(),
        }
    }
}

fn task_json(task: &A2aTask) -> Value {
    json!({
        "id": task.id,
        "contextId": task.context_id,
        "status": {"state": task.state},
        "artifacts": [{"artifactId": task.id, "name": "result", "parts": [{"text": task.output}]}],
        "history": [{"role": "ROLE_USER", "parts": [{"text": task.input}], "messageId": task.id}]
    })
}

fn extract_text(params: &Value) -> String {
    if let Some(parts) = params.pointer("/message/parts").and_then(|v| v.as_array()) {
        return parts
            .iter()
            .filter_map(|p| p.get("text").and_then(|v| v.as_str()))
            .collect::<Vec<_>>()
            .join("\n");
    }
    params
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn extract_adesh_path(text: &str) -> Option<String> {
    text.split_whitespace()
        .find(|token| token.ends_with(".adesh"))
        .map(|token| {
            token
                .trim_matches(|c| c == '`' || c == '"' || c == '\'')
                .to_string()
        })
}

pub async fn discover(url: &str) -> Result<Value> {
    let card_url = if url.ends_with("/.well-known/agent-card.json") {
        url.to_string()
    } else {
        format!("{}/.well-known/agent-card.json", url.trim_end_matches('/'))
    };
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| AiError::Http(e.to_string()))?;
    let response = client
        .get(&card_url)
        .send()
        .await
        .map_err(|e| AiError::Http(e.to_string()))?;
    let value = response
        .json::<Value>()
        .await
        .map_err(|e| AiError::Http(e.to_string()))?;
    if value.get("name").is_none() || value.get("supportedInterfaces").is_none() {
        return Err(AiError::msg("remote document is not an A2A Agent Card"));
    }
    Ok(value)
}

pub async fn send_message(url: &str, text: &str, token: Option<&str>) -> Result<Value> {
    let endpoint = if url.ends_with("/a2a") {
        url.to_string()
    } else {
        format!("{}/a2a", url.trim_end_matches('/'))
    };
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| AiError::Http(e.to_string()))?;
    let mut req = client
        .post(endpoint)
        .header("A2A-Version", "1.0")
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "SendMessage",
            "params": {
                "message": {
                    "messageId": uuid::Uuid::new_v4().to_string(),
                    "role": "ROLE_USER",
                    "parts": [{"text": text}]
                }
            }
        }));
    if let Some(token) = token {
        req = req.bearer_auth(token);
    }
    let response = req.send().await.map_err(|e| AiError::Http(e.to_string()))?;
    let value: Value = response
        .json()
        .await
        .map_err(|e| AiError::Http(e.to_string()))?;
    if let Some(error) = value.get("error") {
        return Err(AiError::msg(error.to_string()));
    }
    Ok(value.get("result").cloned().unwrap_or(value))
}

pub async fn serve(server: A2aServer, bind: &str, token: Option<String>) -> Result<()> {
    crate::http_serve::serve_a2a(server, bind, token).await
}

pub fn validate_remote_result(value: &Value) -> Result<()> {
    if value.get("status").is_none()
        && value.get("artifacts").is_none()
        && value.get("parts").is_none()
    {
        return Err(AiError::msg(
            "remote A2A result is missing status, artifacts, and message parts",
        ));
    }
    Ok(())
}

pub fn project_root_hint(root: &Path) -> String {
    root.display().to_string()
}
