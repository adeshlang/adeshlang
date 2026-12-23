use adesh_ai::a2a::{A2aServer, agent_card, validate_remote_result};
use adesh_ai::agent_runtime::{AgentBudgets, AgentIdentity, AgentSession, AgentState};
use adesh_ai::changes::{self, ApprovalState};
use adesh_ai::compiler::StaticCompilerHost;
use adesh_ai::config::BudgetConfig;
use adesh_ai::fs_sandbox::FsSandbox;
use adesh_ai::mcp::McpServer;
use adesh_ai::memory_layers::{self, MemoryLayer};
use adesh_ai::orchestrator::{Subtask, file_conflicts, plan_request, ready_batches};
use adesh_ai::paths::AdiPaths;
use adesh_ai::permissions::PermissionProfile;
use adesh_ai::registry::ToolRegistry;
use adesh_ai::store::MemoryStore;
use serde_json::json;
use std::sync::Arc;

#[test]
fn agent_state_machine_rejects_illegal_jumps() {
    let mut session = AgentSession::new(
        AgentIdentity::root("coding", "task1"),
        AgentBudgets::from_config(&BudgetConfig::default()),
    );
    assert!(session.transition(AgentState::Completed).is_err());
    session.transition(AgentState::Planning).unwrap();
    session.transition(AgentState::Executing).unwrap();
    session.transition(AgentState::WaitingForTool).unwrap();
    session.transition(AgentState::Executing).unwrap();
    session.transition(AgentState::Validating).unwrap();
    session.transition(AgentState::Completed).unwrap();
}

#[test]
fn recursive_delegation_is_refused() {
    let mut session = AgentSession::new(
        AgentIdentity::root("coding", "task1"),
        AgentBudgets::from_config(&BudgetConfig::default()),
    );
    assert!(session.begin_delegation("coding", "again").is_err());
    session.begin_delegation("research", "look").unwrap();
}

#[test]
fn registry_rejects_unknown_tools_and_missing_args() {
    let registry = ToolRegistry::builtin();
    assert!(registry.validate_call("shell", &json!({}), &[]).is_err());
    assert!(
        registry
            .validate_call("diagnose", &json!({}), &["diagnose".into()])
            .is_err()
    );
    assert!(
        registry
            .validate_call(
                "diagnose",
                &json!({"path": "main.adesh"}),
                &["diagnose".into()]
            )
            .is_ok()
    );
}

#[test]
fn change_sets_preview_apply_and_rollback() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(project.path().join("main.adesh"), "let x = 1;\n").unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let sandbox = FsSandbox::new(
        project.path().to_path_buf(),
        PermissionProfile::default(),
        false,
        true,
    )
    .unwrap();
    let change = changes::propose(
        &paths,
        &sandbox,
        "coding",
        "task",
        "main.adesh",
        "let x = 2;\n",
        "update value",
    )
    .unwrap();
    assert!(change.preview().contains("update value"));
    assert!(changes::apply(&paths, &sandbox, &change.id, false).is_err());
    changes::approve(&paths, &change.id).unwrap();
    let applied = changes::apply(&paths, &sandbox, &change.id, true).unwrap();
    assert_eq!(applied.approval, ApprovalState::Applied);
    assert_eq!(
        std::fs::read_to_string(project.path().join("main.adesh")).unwrap(),
        "let x = 2;\n"
    );
    changes::rollback_change(&paths, &sandbox, &change.id, true).unwrap();
    assert_eq!(
        std::fs::read_to_string(project.path().join("main.adesh")).unwrap(),
        "let x = 1;\n"
    );
}

#[test]
fn layered_memory_isolates_agents_and_refuses_secrets() {
    let home = tempfile::tempdir().unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let store = MemoryStore::open(&paths).unwrap();
    memory_layers::save_layer(
        &store,
        MemoryLayer::Semantic,
        None,
        "ownership uses compile-time checks",
        "test",
    )
    .unwrap();
    memory_layers::save_layer(
        &store,
        MemoryLayer::Agent,
        Some("compiler"),
        "compiler agent note",
        "test",
    )
    .unwrap();
    let hits = memory_layers::retrieve(&store, "ownership compile", None, None, 5).unwrap();
    assert!(hits.iter().any(|h| h.record.content.contains("ownership")));
    assert!(
        memory_layers::save_layer(
            &store,
            MemoryLayer::Working,
            None,
            "api_key=sk-abcdefghijklmnopqrstuvwxyz",
            "test",
        )
        .is_err()
    );
}

#[test]
fn mcp_dual_era_discover_and_tools() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("main.adesh"),
        "fn main() { let x = 1; }\n",
    )
    .unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let mut server = McpServer::new(
        Arc::new(StaticCompilerHost),
        project.path().to_path_buf(),
        paths,
        false,
    );
    let discover = server
        .handle(r#"{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{}}"#)
        .unwrap()
        .unwrap();
    assert_eq!(discover["result"]["resultType"], "complete");
    assert!(
        discover["result"]["supportedVersions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v == "2026-07-28")
    );
    let init = server
        .handle(r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#)
        .unwrap()
        .unwrap();
    assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
    assert!(
        server
            .handle(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .unwrap()
            .is_none()
    );
    let tools = server
        .handle(r#"{"jsonrpc":"2.0","id":3,"method":"tools/list","params":{}}"#)
        .unwrap()
        .unwrap();
    let names: Vec<_> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"diagnose"));
    assert!(!names.contains(&"write_file"));
    let call = server
        .handle(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"diagnose","arguments":{"path":"main.adesh"}}}"#)
        .unwrap()
        .unwrap();
    assert_eq!(call["result"]["isError"], false);
}

#[test]
fn a2a_card_and_send_message() {
    let card = agent_card("http://127.0.0.1:8766/a2a");
    assert_eq!(card["supportedInterfaces"][0]["protocolVersion"], "1.0");
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("main.adesh"),
        "fn main() { let x = 1; }\n",
    )
    .unwrap();
    let paths = AdiPaths::from_home(home.path().to_path_buf()).unwrap();
    let mut server = A2aServer::new(
        Arc::new(StaticCompilerHost),
        project.path().to_path_buf(),
        paths,
    );
    let response = server.handle(&json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "SendMessage",
        "params": {
            "message": {
                "messageId": "m1",
                "role": "ROLE_USER",
                "parts": [{"text": "diagnose main.adesh"}]
            }
        }
    }));
    validate_remote_result(&response["result"]).unwrap();
    assert_eq!(
        response["result"]["status"]["state"],
        "TASK_STATE_COMPLETED"
    );
}

#[test]
fn orchestration_plan_is_dependency_safe() {
    let plan = plan_request("fix ownership diagnostic");
    assert!(plan.iter().any(|t| t.agent == "memory-safety"));
    assert!(ready_batches(&plan).unwrap().len() >= 2);
    let conflicted = vec![
        conflict_task("a", "coding", "main.adesh"),
        conflict_task("b", "architect", "main.adesh"),
    ];
    assert!(!file_conflicts(&conflicted).is_empty());
}

fn conflict_task(id: &str, agent: &str, file: &str) -> Subtask {
    Subtask {
        id: id.into(),
        agent: agent.into(),
        task: "x".into(),
        depends_on: vec![],
        files: vec![file.into()],
        objective: "edit".into(),
        expected_output: "diff".into(),
        required_tools: vec![],
        risk: "medium".into(),
        completion_criteria: "done".into(),
        validation: "review".into(),
        read_only: false,
    }
}
