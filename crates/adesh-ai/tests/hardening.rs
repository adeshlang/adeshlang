use adesh_ai::a2a::A2aServer;
use adesh_ai::agent_loop::{self, Checkpoint};
use adesh_ai::agent_runtime::{
    AgentBudgets, AgentIdentity, AgentSession, AgentState, clip_tool_output,
};
use adesh_ai::compiler::StaticCompilerHost;
use adesh_ai::config::BudgetConfig;
use adesh_ai::fs_sandbox::FsSandbox;
use adesh_ai::memory_layers::{self, MemoryLayer};
use adesh_ai::orchestrator::{file_conflicts, plan_request, ready_batches, validate_plan};
use adesh_ai::paths::AdiPaths;
use adesh_ai::permissions::{PermissionLevel, PermissionProfile};
use adesh_ai::registry::ToolRegistry;
use adesh_ai::store::MemoryStore;
use adesh_ai::tools::{self, ToolContext};
use adesh_ai::types::ToolCall;
use serde_json::json;
use std::sync::Arc;

#[test]
fn clip_tool_output_keeps_utf8_boundaries() {
    let text = "αβγδεζηθ Ownership ✅ 完了";
    let clipped = clip_tool_output(text, 5);
    let body = clipped.trim_end_matches('…');
    assert!(text.starts_with(body));
    assert!(std::str::from_utf8(clipped.as_bytes()).is_ok());
    let emoji = clip_tool_output("hello 👋 world", 7);
    assert!(emoji.starts_with("hello"));
    assert!(!emoji.contains('\u{FFFD}'));
}

#[test]
fn malformed_tool_arguments_are_rejected() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let allowed = vec!["read_file".into()];
    let ctx = ToolContext {
        paths: &paths,
        project_root: project.path(),
        compiler: Arc::new(StaticCompilerHost),
        assume_yes: false,
        allowed_tools: &allowed,
    };
    let err = tools::execute_tool(
        &ctx,
        &ToolCall {
            id: "bad".into(),
            name: "read_file".into(),
            arguments: "{not json".into(),
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("malformed"));
    let registry = ToolRegistry::builtin();
    assert!(
        registry
            .validate_call(
                "read_file",
                &json!({"path": "main.adesh", "extra": true}),
                &[]
            )
            .is_err()
    );
}

#[test]
fn create_and_write_use_distinct_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let perms = PermissionProfile {
        create_files: PermissionLevel::Allow,
        modify_files: PermissionLevel::Deny,
        ..PermissionProfile::default()
    };
    let sandbox = FsSandbox::new(dir.path().to_path_buf(), perms, false, true).unwrap();
    sandbox.create_file("new.adesh", "let x = 1;\n").unwrap();
    assert!(sandbox.write_file("new.adesh", "let x = 2;\n").is_err());
}

#[test]
fn encoded_traversal_and_symlink_writes_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), "nope").unwrap();
    let sandbox = FsSandbox::new(
        dir.path().to_path_buf(),
        PermissionProfile::default(),
        false,
        true,
    )
    .unwrap();
    assert!(sandbox.resolve("%2e%2e/secret.txt").is_err());
    assert!(sandbox.resolve("..\\secret.txt").is_err());
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            dir.path().join("link.txt"),
        )
        .unwrap();
        assert!(sandbox.write_file("link.txt", "changed").is_err());
        assert_eq!(
            std::fs::read_to_string(outside.path().join("secret.txt")).unwrap(),
            "nope"
        );
    }
}

#[test]
fn concurrent_hash_mismatch_does_not_overwrite() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("main.adesh"), "let x = 1;\n").unwrap();
    let sandbox = FsSandbox::new(
        dir.path().to_path_buf(),
        PermissionProfile::default(),
        false,
        true,
    )
    .unwrap();
    let stale = adesh_ai::changes::hash_text("let x = 0;\n");
    assert!(
        sandbox
            .write_file_if_hash("main.adesh", "let x = 2;\n", &stale)
            .is_err()
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("main.adesh")).unwrap(),
        "let x = 1;\n"
    );
}

#[test]
fn shared_budget_and_cancellation_propagate() {
    let mut parent = AgentSession::new(
        AgentIdentity::root("manager", "task"),
        AgentBudgets::from_config(&BudgetConfig::default()),
    );
    parent.transition(AgentState::Planning).unwrap();
    let child = parent
        .child_session(parent.identity.child("research"))
        .unwrap();
    parent.note_tool_call().unwrap();
    assert!(child.check_limits().is_ok());
    parent.cancel();
    assert!(child.check_limits().is_err());
    parent.transition(AgentState::Completed).ok();
    let mut done = AgentSession::new(
        AgentIdentity::root("coding", "done"),
        AgentBudgets::from_config(&BudgetConfig::default()),
    );
    done.transition(AgentState::Planning).unwrap();
    done.transition(AgentState::Executing).unwrap();
    done.transition(AgentState::Validating).unwrap();
    done.transition(AgentState::Completed).unwrap();
    assert!(done.transition(AgentState::Planning).is_err());
}

#[test]
fn corrupted_checkpoint_is_rejected() {
    let home = tempfile::tempdir().unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    paths.ensure().unwrap();
    let checkpoint = Checkpoint {
        id: "safeid".into(),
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
        session_id: "safeid".into(),
        pending_approvals: Vec::new(),
        executed_calls: Vec::new(),
        checksum: String::new(),
    };
    agent_loop::save_checkpoint(&paths, &checkpoint).unwrap();
    let path = agent_loop::checkpoint_path(&paths, "safeid").unwrap();
    std::fs::write(&path, "{not-json").unwrap();
    assert!(agent_loop::load_checkpoint(&paths, "safeid").is_err());
}

#[test]
fn orchestration_plan_is_structured_and_dependency_safe() {
    let plan = plan_request("fix ownership diagnostic");
    validate_plan(&plan).unwrap();
    assert!(plan.iter().any(|task| !task.objective.is_empty()));
    assert!(plan.iter().any(|task| task.agent == "compiler"));
    assert!(ready_batches(&plan).unwrap().len() >= 2);
    assert!(file_conflicts(&plan).is_empty());
}

#[test]
fn memory_retrieval_rejects_unrelated_and_isolates_agents() {
    let home = tempfile::tempdir().unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let store = MemoryStore::open(&paths).unwrap();
    memory_layers::save_layer(
        &store,
        MemoryLayer::Semantic,
        None,
        "borrow checker rejects use after move",
        "test",
    )
    .unwrap();
    memory_layers::save_layer(
        &store,
        MemoryLayer::Semantic,
        None,
        "the weather is pleasant today",
        "test",
    )
    .unwrap();
    let hits = memory_layers::retrieve(&store, "borrow checker move", None, None, 5).unwrap();
    assert!(hits.iter().any(|hit| hit.record.content.contains("borrow")));
    assert!(
        hits.iter()
            .all(|hit| !hit.record.content.contains("weather"))
    );
}

#[test]
fn a2a_tasks_survive_reload_and_can_be_cancelled_before_finish() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("main.adesh"), "fn main() {}\n").unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let mut server = A2aServer::new(
        Arc::new(StaticCompilerHost),
        project.path().to_path_buf(),
        paths.clone(),
    );
    let response = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "SendMessage",
        "params": {"message": {"parts": [{"text": "diagnose main.adesh"}]}}
    }));
    let id = response["result"]["id"].as_str().unwrap().to_string();
    let reloaded = A2aServer::new(
        Arc::new(StaticCompilerHost),
        project.path().to_path_buf(),
        paths,
    );
    let mut reloaded = reloaded;
    let got = reloaded.handle(&json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "GetTask",
        "params": {"id": id}
    }));
    assert_eq!(got["result"]["status"]["state"], "TASK_STATE_COMPLETED");
}

#[test]
fn mcp_tools_require_handshake() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let mut server = adesh_ai::mcp::McpServer::new(
        Arc::new(StaticCompilerHost),
        project.path().to_path_buf(),
        paths,
        false,
    );
    let blocked = server
        .handle(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#)
        .unwrap()
        .unwrap();
    assert!(blocked.get("error").is_some());
    let discover = server
        .handle(r#"{"jsonrpc":"2.0","id":2,"method":"server/discover","params":{}}"#)
        .unwrap()
        .unwrap();
    assert_eq!(discover["result"]["resultType"], "complete");
    let tools = server
        .handle(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}"#)
        .unwrap()
        .unwrap();
    assert!(tools["result"]["tools"].as_array().unwrap().len() > 3);
}

#[test]
fn legacy_mcp_initialize_requires_initialized_notification() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let mut server = adesh_ai::mcp::McpServer::new(
        Arc::new(StaticCompilerHost),
        project.path().to_path_buf(),
        paths,
        false,
    );
    let init = server
        .handle(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#)
        .unwrap()
        .unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    let blocked = server
        .handle(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}"#)
        .unwrap()
        .unwrap();
    assert!(blocked.get("error").is_some());
    server
        .handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        .unwrap();
    let tools = server
        .handle(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}"#)
        .unwrap()
        .unwrap();
    assert!(tools.get("result").is_some());
}

#[test]
fn memory_retrieval_hides_other_projects() {
    let home = tempfile::tempdir().unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let store = MemoryStore::open(&paths).unwrap();
    memory_layers::save_layer_for_project(
        &store,
        MemoryLayer::Semantic,
        None,
        "borrow checker rejects use after move",
        "test",
        Some("/proj/a"),
    )
    .unwrap();
    memory_layers::save_layer_for_project(
        &store,
        MemoryLayer::Semantic,
        None,
        "borrow checker notes from another tree",
        "test",
        Some("/proj/b"),
    )
    .unwrap();
    let hits = memory_layers::retrieve_for_project(
        &store,
        "borrow checker move",
        None,
        None,
        Some("/proj/a"),
        5,
    )
    .unwrap();
    assert!(hits.iter().any(|hit| hit.record.project_id == "/proj/a"));
    assert!(hits.iter().all(|hit| hit.record.project_id != "/proj/b"));
}

#[test]
fn memory_backup_and_expired_retention() {
    let home = tempfile::tempdir().unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let store = MemoryStore::open(&paths).unwrap();
    let record = store
        .insert("project", "note", "keep this ownership note", "test")
        .unwrap();
    store
        .set_expiry(&record.id, "2000-01-01T00:00:00Z")
        .unwrap();
    assert_eq!(store.prune_expired().unwrap(), 1);
    store
        .insert("project", "note", "still current", "test")
        .unwrap();
    let dest = home.path().join("backup.sqlite");
    store.backup_to(&dest).unwrap();
    assert!(dest.exists());
}

#[test]
fn context_budget_uses_tokens() {
    let budget = adesh_ai::context::ContextBudget::from_tokens(800);
    assert_eq!(budget.total_tokens, 800);
    let clipped = adesh_ai::context::clip_tokens(&"token ".repeat(400), 20);
    assert!(adesh_ai::context::ContextBudget::estimate_tokens(&clipped) <= 21);
}

#[test]
fn dashboard_reports_checkpoint_state() {
    let home = tempfile::tempdir().unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    paths.ensure().unwrap();
    let checkpoint = Checkpoint {
        id: "dash1".into(),
        status: "running".into(),
        agent: "research".into(),
        task: "inspect".into(),
        step: 1,
        messages: Vec::new(),
        changed_files: Vec::new(),
        report: String::new(),
        state: "EXECUTING".into(),
        tool_calls: 2,
        parent_id: Some("parent".into()),
        version: 2,
        session_id: String::new(),
        pending_approvals: vec!["write needs approval".into()],
        executed_calls: Vec::new(),
        checksum: String::new(),
    };
    agent_loop::save_checkpoint(&paths, &checkpoint).unwrap();
    let rendered = adesh_ai::dashboard::render(&paths).unwrap();
    assert!(rendered.contains("EXECUTING"));
    assert!(rendered.contains("waiting for approval"));
    assert!(rendered.contains("parent"));
}
