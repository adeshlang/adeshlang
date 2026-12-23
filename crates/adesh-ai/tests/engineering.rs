use adesh_ai::agent_loop::{self, Checkpoint};
use adesh_ai::agents::find_agent;
use adesh_ai::codeindex::CodeIndex;
use adesh_ai::compiler::{CompilerHost, StaticCompilerHost};
use adesh_ai::config::{AiConfig, ModelConfig, ProviderConfig};
use adesh_ai::context::{self, ContextBudget};
use adesh_ai::fs_sandbox::FsSandbox;
use adesh_ai::guardrails::reject_unsafe_tool_name;
use adesh_ai::intel;
use adesh_ai::logging;
use adesh_ai::paths::AdiPaths;
use adesh_ai::permissions::PermissionProfile;
use adesh_ai::providers::AiProvider;
use adesh_ai::reliability::{self, RateLimiter};
use adesh_ai::runtime::AdiRuntime;
use adesh_ai::sessions::{self, Session};
use adesh_ai::tools::{self, ToolContext};
use adesh_ai::types::{
    ChatMessage, ChatRequest, ChatResponse, EmbeddingRequest, EmbeddingResponse, ModelInfo,
    ProviderCapabilities, ProviderId, StreamChunk, ToolCall,
};
use adesh_ai::workflow;
use async_trait::async_trait;
use std::sync::{Arc, Mutex};

struct ScriptedProvider {
    replies: Mutex<Vec<ChatResponse>>,
}

#[async_trait]
impl AiProvider for ScriptedProvider {
    fn id(&self) -> ProviderId {
        ProviderId::new("scripted")
    }
    fn is_local(&self) -> bool {
        true
    }
    async fn capabilities(&self) -> adesh_ai::Result<ProviderCapabilities> {
        Ok(ProviderCapabilities::openai_like())
    }
    async fn list_models(&self) -> adesh_ai::Result<Vec<ModelInfo>> {
        Ok(Vec::new())
    }
    async fn chat(&self, _request: ChatRequest) -> adesh_ai::Result<ChatResponse> {
        let mut replies = self.replies.lock().unwrap();
        if replies.is_empty() {
            return Err(adesh_ai::AiError::msg("scripted provider has no replies"));
        }
        Ok(replies.remove(0))
    }
    async fn stream(
        &self,
        request: ChatRequest,
        on_chunk: &mut (dyn FnMut(StreamChunk) + Send),
    ) -> adesh_ai::Result<ChatResponse> {
        let response = self.chat(request).await?;
        on_chunk(StreamChunk {
            delta: response.content.clone(),
            tool_calls: Vec::new(),
            done: true,
            usage: None,
        });
        Ok(response)
    }
    async fn embed(&self, request: EmbeddingRequest) -> adesh_ai::Result<EmbeddingResponse> {
        Ok(EmbeddingResponse {
            vectors: Vec::new(),
            provider: "scripted".into(),
            model: request.model,
        })
    }
}

fn scripted_runtime(project: &std::path::Path, home: &std::path::Path) -> AdiRuntime {
    let paths = AdiPaths::from_home(home.to_path_buf()).unwrap();
    paths.ensure().unwrap();
    let mut config = AiConfig {
        enabled: true,
        ..AiConfig::default()
    };
    config.budgets.requests_per_minute = 6_000;
    config.providers.insert(
        "scripted".into(),
        ProviderConfig {
            kind: "openai-compatible".into(),
            base_url: Some("http://127.0.0.1:9".into()),
            api_key_env: None,
            api_key_file: None,
            local: Some(true),
            timeout_ms: 1_000,
            max_retries: 1,
        },
    );
    config.models.insert(
        "scripted".into(),
        ModelConfig {
            provider: "scripted".into(),
            model: "scripted".into(),
            coding: true,
            ..ModelConfig::default()
        },
    );
    config.defaults.general = Some("scripted".into());
    config.current_provider = Some("scripted".into());
    config.current_model = Some("scripted".into());
    config.save(&paths).unwrap();
    let mut runtime =
        AdiRuntime::open_at(Arc::new(StaticCompilerHost), paths, project.to_path_buf()).unwrap();
    runtime.registry.insert(Arc::new(ScriptedProvider {
        replies: Mutex::new(vec![
            ChatResponse {
                content: r#"TOOL {"name":"diagnose","args":{"path":"main.adesh"}}"#.into(),
                tool_calls: Vec::new(),
                usage: Default::default(),
                provider: "scripted".into(),
                model: "scripted".into(),
                finish_reason: Some("stop".into()),
            },
            ChatResponse {
                content: "compiler accepted the source".into(),
                tool_calls: Vec::new(),
                usage: Default::default(),
                provider: "scripted".into(),
                model: "scripted".into(),
                finish_reason: Some("stop".into()),
            },
        ]),
    }));
    runtime
}

#[test]
fn context_compaction_keeps_recent_turns() {
    let budget = ContextBudget::from_chars(2_000);
    let history = vec![
        ChatMessage::user("old question about ownership ".repeat(40)),
        ChatMessage::assistant("old answer ".repeat(40)),
        ChatMessage::user("latest question"),
        ChatMessage::assistant("latest answer"),
    ];
    let packet = context::assemble(
        &["policy".into()],
        &["snippet".into()],
        &history,
        "next",
        &budget,
    );
    assert!(packet.history.iter().any(|m| m.content.contains("latest")));
    assert!(packet.summary.is_some() || packet.history.len() <= history.len());
}

#[test]
fn code_index_finds_functions_and_updates_incrementally() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let file = project.path().join("main.adesh");
    std::fs::write(&file, "fn add(a, b) { return a + b; }\n").unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let index = CodeIndex::open(&paths).unwrap();
    assert_eq!(index.index_tree(project.path()).unwrap(), 1);
    let hits = index.search("add", 5).unwrap();
    assert!(hits.iter().any(|h| h.name == "add"));
    assert_eq!(index.index_tree(project.path()).unwrap(), 0);
    std::fs::write(
        &file,
        "fn add(a, b) { return a + b; }\nfn sub(a, b) { return a - b; }\n",
    )
    .unwrap();
    assert_eq!(index.index_tree(project.path()).unwrap(), 1);
    assert!(
        index
            .search("sub", 5)
            .unwrap()
            .iter()
            .any(|h| h.name == "sub")
    );
}

#[test]
fn specialized_agents_and_aliases_resolve() {
    assert!(find_agent("research").is_some());
    assert!(find_agent("coding").is_some());
    assert_eq!(find_agent("debugging").unwrap().id, "debugger");
    assert_eq!(find_agent("architecture").unwrap().id, "architect");
    assert!(find_agent("testing").is_some());
    assert!(find_agent("security").is_some());
    assert!(find_agent("documentation").is_some());
}

#[test]
fn tool_parser_and_mutation_block() {
    let calls = tools::parse_tool_calls(
        r#"TOOL {"name":"read_file","args":{"path":"main.adesh"}}"#,
        &[],
    )
    .unwrap();
    assert_eq!(calls[0].name, "read_file");
    let native = vec![ToolCall {
        id: "1".into(),
        name: "diagnose".into(),
        arguments: r#"{"path":"main.adesh"}"#.into(),
    }];
    assert_eq!(
        tools::parse_tool_calls("ignored", &native).unwrap()[0].name,
        "diagnose"
    );
    assert!(tools::parse_tool_calls("TOOL {not-json", &[]).is_err());

    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("main.adesh"),
        "fn main() { let x = 1; }\n",
    )
    .unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let allowed = vec!["write_file".into(), "diagnose".into(), "read_file".into()];
    let ctx = ToolContext {
        paths: &paths,
        project_root: project.path(),
        compiler: Arc::new(StaticCompilerHost),
        assume_yes: true,
        allowed_tools: &allowed,
    };
    let err = tools::execute_tool(
        &ctx,
        &ToolCall {
            id: "w".into(),
            name: "write_file".into(),
            arguments: r#"{"path":"main.adesh","contents":"nope"}"#.into(),
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("approval") || err.to_string().contains("apply"));
    assert!(reject_unsafe_tool_name("shell").is_err());
}

#[test]
fn path_and_symlink_escapes_are_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "secret-token").unwrap();
    let sandbox = FsSandbox::new(
        dir.path().to_path_buf(),
        PermissionProfile::default(),
        false,
        true,
    )
    .unwrap();
    assert!(sandbox.resolve("../../etc/passwd").is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            dir.path().join("link.txt"),
        )
        .unwrap();
        assert!(sandbox.read_file("link.txt").is_err());
        let hits = sandbox.search_content("secret-token").unwrap();
        assert!(hits.is_empty());
    }
}

#[test]
fn logs_redact_secrets() {
    let home = tempfile::tempdir().unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    logging::log(
        &paths,
        "info",
        "test",
        "api_key=sk-abcdefghijklmnopqrstuvwxyz",
    )
    .unwrap();
    let text = std::fs::read_to_string(&paths.runtime_log).unwrap();
    assert!(!text.contains("sk-abcdefghijklmnopqrstuvwxyz"));
    assert!(text.contains("[REDACTED]"));
}

#[test]
fn session_ids_cannot_traverse() {
    let home = tempfile::tempdir().unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    assert!(sessions::load(&paths, "../secret").is_err());
    let session = Session::new(None, None);
    sessions::save(&paths, &session).unwrap();
    let loaded = sessions::load(&paths, &session.id).unwrap();
    assert_eq!(loaded.id, session.id);
}

#[test]
fn retry_policy_classifies_timeouts() {
    assert!(reliability::is_retryable(&adesh_ai::AiError::Timeout(
        "ollama".into()
    )));
    assert!(!reliability::is_retryable(&adesh_ai::AiError::Auth(
        "openai".into()
    )));
    let mut limiter = RateLimiter::from_config(&AiConfig::default());
    assert!(limiter.reserve().is_zero());
}

#[test]
fn intel_explanations_use_compiler_report() {
    let host = Arc::new(StaticCompilerHost);
    let report = host.diagnose_source(Some("x.adesh"), "not source");
    let text = intel::explain_report(&report, "not source");
    assert!(text.contains("parser") || text.contains("compiler"));
    assert!(text.contains("source of truth") || text.contains("compiler"));
}

#[tokio::test]
async fn agent_loop_executes_tools_and_checkpoints() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("main.adesh"),
        "fn main() { let x = 1; }\n",
    )
    .unwrap();
    let runtime = scripted_runtime(project.path(), home.path());
    let checkpoint = agent_loop::run_agent(&runtime, "debugger", "check main.adesh", false, None)
        .await
        .unwrap();
    assert_eq!(checkpoint.status, "completed");
    assert!(checkpoint.report.contains("compiler accepted"));
    let loaded = agent_loop::load_checkpoint(&runtime.paths, &checkpoint.id).unwrap();
    assert_eq!(loaded.status, "completed");
}

#[tokio::test]
async fn engineering_workflow_requires_approval_and_does_not_write() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("main.adesh"),
        "fn main() { let x = 1; }\n",
    )
    .unwrap();
    let runtime = scripted_runtime(project.path(), home.path());
    let denied = workflow::run_engineering_workflow(&runtime, "inspect add", false)
        .await
        .unwrap();
    assert_eq!(denied.status, "approval-required");
    let original = std::fs::read_to_string(project.path().join("main.adesh")).unwrap();
    let approved = workflow::run_engineering_workflow(&runtime, "inspect main.adesh", true)
        .await
        .unwrap();
    assert_ne!(approved.status, "approval-required");
    let after = std::fs::read_to_string(project.path().join("main.adesh")).unwrap();
    assert_eq!(original, after);
}

#[test]
fn cancelled_checkpoint_roundtrip() {
    let home = tempfile::tempdir().unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let checkpoint = Checkpoint {
        id: "abc123".into(),
        status: "running".into(),
        agent: "coding".into(),
        task: "demo".into(),
        step: 1,
        messages: Vec::new(),
        changed_files: Vec::new(),
        report: String::new(),
        state: "EXECUTING".into(),
        tool_calls: 0,
        parent_id: None,
        version: 2,
        session_id: "abc123".into(),
        pending_approvals: Vec::new(),
        executed_calls: Vec::new(),
        checksum: String::new(),
    };
    agent_loop::save_checkpoint(&paths, &checkpoint).unwrap();
    let cancelled = agent_loop::cancel_checkpoint(&paths, "abc123").unwrap();
    assert_eq!(cancelled.status, "cancelled");
}
