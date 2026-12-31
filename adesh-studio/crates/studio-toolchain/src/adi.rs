use std::path::Path;
use std::process::Command;
use studio_core::{
    StudioError, StudioResult,
    contracts::{AdiActionRequest, AdiActionResult, AdiAgentInfo},
};

pub fn builtin_agents() -> Vec<AdiAgentInfo> {
    vec![
        AdiAgentInfo {
            id: "architect".into(),
            name: "Architect".into(),
            responsibility: "Language architecture, compiler organization, and project structure.".into(),
        },
        AdiAgentInfo {
            id: "syntax".into(),
            name: "Syntax".into(),
            responsibility: "Syntax, types, functions, classes, objects, modules, and stdlib APIs.".into(),
        },
        AdiAgentInfo {
            id: "compiler".into(),
            name: "Compiler".into(),
            responsibility: "Compiler internals: AST, HIR, MIR, LIR, VIR, SSA, optimize, regalloc, link.".into(),
        },
        AdiAgentInfo {
            id: "debugger".into(),
            name: "Debugger".into(),
            responsibility: "Compilation failures, runtime errors, and incorrect program behavior.".into(),
        },
        AdiAgentInfo {
            id: "memory-safety".into(),
            name: "Memory Safety".into(),
            responsibility: "Ownership, borrowing, allocation, ARC, and unsafe operations.".into(),
        },
        AdiAgentInfo {
            id: "async".into(),
            name: "Async".into(),
            responsibility: "Futures, async execution, cancellation, channels, and concurrency.".into(),
        },
    ]
}

fn build_adi_args(req: &AdiActionRequest) -> StudioResult<Vec<String>> {
    let mut args = vec!["ai".to_string()];
    let prompt = req.prompt.trim();
    let file = req.file_path.as_deref().map(str::trim).filter(|s| !s.is_empty());

    match req.kind.as_str() {
        "status" => args.push("status".into()),
        "current" => args.push("current".into()),
        "mode" => {
            args.push("mode".into());
            if let Some(m) = req.mode.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                args.push(m.into());
            }
        }
        "setup" => {
            args.push("setup".into());
            if let Some(p) = req.provider.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                args.push("--provider".into());
                args.push(p.into());
            }
            if let Some(m) = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                args.push("--model".into());
                args.push(m.into());
            }
            if let Some(url) = req.base_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                args.push("--base-url".into());
                args.push(url.into());
            }
            if let Some(env_name) = req.api_key_env.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                if !env_name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    return Err(StudioError::new("invalid_request", "API key environment variable name must contain only letters, digits, and underscores."));
                }
                args.push("--api-key-env".into());
                args.push(env_name.into());
            }
        }
        "chat" | "generate" => {
            if prompt.is_empty() {
                return Err(StudioError::new("invalid_request", "Enter a prompt for ADI."));
            }
            args.push("generate".into());
            args.push(prompt.into());
        }
        "explain" | "diagnose" | "fix" | "review" | "optimize" | "refactor" | "document" => {
            let f = file.ok_or_else(|| StudioError::new("invalid_request", format!("Open a file in the editor before running `adesh ai {}`.", req.kind)))?;
            args.push(req.kind.clone());
            args.push(f.into());
        }
        "agent" => {
            let agent = req.agent.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("syntax");
            if !builtin_agents().iter().any(|a| a.id == agent) {
                return Err(StudioError::new("invalid_request", format!("Unknown ADI agent: {agent}")));
            }
            if prompt.is_empty() {
                return Err(StudioError::new("invalid_request", "Enter a task or question for the ADI agent."));
            }
            args.push("agent".into());
            args.push("exec".into());
            args.push(agent.into());
            args.push(prompt.into());
        }
        "intel" => {
            let sub = req.subcommand.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("explain");
            let allowed = ["explain", "ownership", "ir", "trace", "async", "backends", "memory"];
            if !allowed.contains(&sub) {
                return Err(StudioError::new("invalid_request", format!("Unsupported intel subcommand: {sub}")));
            }
            args.push("intel".into());
            args.push(sub.into());
            if sub == "ir" {
                let stage = req.stage.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("hir");
                let allowed_stages = ["ast", "hir", "mir", "lir", "vir", "ssa", "machine", "optimize", "regalloc", "link"];
                if !allowed_stages.contains(&stage) {
                    return Err(StudioError::new("invalid_request", format!("Unsupported IR stage: {stage}")));
                }
                args.push(stage.into());
            }
            if let Some(f) = file {
                args.push(f.into());
            } else if matches!(sub, "explain" | "ownership" | "ir" | "trace") {
                return Err(StudioError::new("invalid_request", format!("Open a file before running `adesh ai intel {sub}`.")));
            }
        }
        "security_scan" => {
            args.push("security".into());
            args.push("scan".into());
            if let Some(f) = file {
                args.push(f.into());
            }
        }
        "project_analyze" => {
            args.push("project".into());
            args.push("analyze".into());
        }
        "knowledge_status" => {
            args.push("knowledge".into());
            args.push("status".into());
        }
        "memory_show" => {
            args.push("memory".into());
            args.push("show".into());
        }
        "index_status" => {
            args.push("index".into());
            args.push("status".into());
        }
        "sessions_list" => {
            args.push("sessions".into());
            args.push("list".into());
        }
        "dashboard" => args.push("dashboard".into()),
        "agent_list" => { args.push("agent".into()); args.push("list".into()); }
        "agent_checkpoints" => { args.push("agent".into()); args.push("checkpoints".into()); }
        "workflow_list" => { args.push("workflow".into()); args.push("list".into()); }
        "workflow_run" => {
            if prompt.is_empty() { return Err(StudioError::new("invalid_request", "Enter a workflow task.")); }
            let wf = req.subcommand.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("engineer");
            args.push("workflow".into()); args.push("run".into()); args.push(wf.into()); args.push(prompt.into());
        }
        "orchestrate" => {
            if prompt.is_empty() { return Err(StudioError::new("invalid_request", "Enter a task to orchestrate.")); }
            args.push("orchestrate".into()); args.push(prompt.into());
        }
        "project_map" => { args.push("project".into()); args.push("map".into()); }
        "project_understand" => { args.push("project".into()); args.push("understand".into()); }
        "project_plan" => { args.push("project".into()); args.push("plan".into()); }
        "knowledge_index" => { args.push("knowledge".into()); args.push("index".into()); }
        "knowledge_search" => {
            if prompt.is_empty() { return Err(StudioError::new("invalid_request", "Enter a knowledge search query.")); }
            args.push("knowledge".into()); args.push("search".into()); args.push(prompt.into());
        }
        "rag_status" => { args.push("rag".into()); args.push("status".into()); }
        "rag_index" => { args.push("rag".into()); args.push("index".into()); }
        "rag_search" => {
            if prompt.is_empty() { return Err(StudioError::new("invalid_request", "Enter a RAG search query.")); }
            args.push("rag".into()); args.push("search".into()); args.push(prompt.into());
        }
        "memory_stats" => { args.push("memory".into()); args.push("stats".into()); }
        "memory_search" => {
            if prompt.is_empty() { return Err(StudioError::new("invalid_request", "Enter a memory search query.")); }
            args.push("memory".into()); args.push("search".into()); args.push(prompt.into());
        }
        "index_update" => { args.push("index".into()); args.push("update".into()); }
        "index_deps" => { args.push("index".into()); args.push("deps".into()); }
        "index_calls" => { args.push("index".into()); args.push("calls".into()); }
        "index_search" => {
            if prompt.is_empty() { return Err(StudioError::new("invalid_request", "Enter a symbol or code index query.")); }
            args.push("index".into()); args.push("search".into()); args.push(prompt.into());
        }
        "permissions_show" => { args.push("permissions".into()); args.push("show".into()); }
        "change_list" => { args.push("change".into()); args.push("list".into()); }
        "audit" => args.push("audit".into()),
        "stats" => args.push("stats".into()),
        "usage" => args.push("usage".into()),
        "cost" => args.push("cost".into()),
        "bench" => args.push("bench".into()),
        "providers_list" => { args.push("providers".into()); args.push("list".into()); }
        "models_list" => { args.push("models".into()); args.push("list".into()); }
        "mcp_list" => { args.push("mcp".into()); args.push("list".into()); }
        "a2a_card" => { args.push("a2a".into()); args.push("card".into()); }
        other => {
            return Err(StudioError::new("invalid_request", format!("Unsupported ADI action: {other}")));
        }
    }
    Ok(args)
}

pub fn run_adi(adesh_bin: &Path, workspace_root: &Path, req: &AdiActionRequest) -> StudioResult<AdiActionResult> {
    let args = build_adi_args(req)?;
    let command_display = format!("adesh {}", args.join(" "));
    let output = Command::new(adesh_bin)
        .args(&args)
        .current_dir(workspace_root)
        .output()
        .map_err(|e| StudioError::new("process_error", format!("Failed to invoke adesh ai: {e}")))?;

    let mut combined = String::new();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !stdout.is_empty() { combined.push_str(&stdout); }
    if !stderr.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') { combined.push('\n'); }
        combined.push_str(&stderr);
    }
    Ok(AdiActionResult {
        command: command_display,
        exit_code: output.status.code(),
        ok: output.status.success(),
        output: combined,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(kind: &str) -> AdiActionRequest {
        AdiActionRequest {
            kind: kind.into(),
            prompt: String::new(),
            file_path: None,
            agent: None,
            subcommand: None,
            stage: None,
            mode: None,
            provider: None,
            model: None,
            base_url: None,
            api_key_env: None,
        }
    }

    #[test]
    fn builds_safe_adi_arguments_for_agents_intel_and_setup() {
        let mut agent_req = req("agent");
        agent_req.agent = Some("compiler".into());
        agent_req.prompt = "check main.adesh".into();
        let args = build_adi_args(&agent_req).unwrap();
        assert_eq!(args, vec!["ai", "agent", "exec", "compiler", "check main.adesh"]);

        let mut intel_req = req("intel");
        intel_req.subcommand = Some("ir".into());
        intel_req.stage = Some("ssa".into());
        intel_req.file_path = Some("main.adesh".into());
        let args2 = build_adi_args(&intel_req).unwrap();
        assert_eq!(args2, vec!["ai", "intel", "ir", "ssa", "main.adesh"]);

        let mut setup_req = req("setup");
        setup_req.provider = Some("openai".into());
        setup_req.model = Some("gpt-4.1".into());
        setup_req.api_key_env = Some("BAD;ENV".into());
        assert!(build_adi_args(&setup_req).is_err());

        setup_req.api_key_env = Some("OPENAI_API_KEY".into());
        let args3 = build_adi_args(&setup_req).unwrap();
        assert!(args3.contains(&"OPENAI_API_KEY".to_string()));
    }

    #[test]
    fn rejects_unknown_agents_and_missing_file_for_diagnose() {
        let mut bad_agent = req("agent");
        bad_agent.agent = Some("evil-agent".into());
        bad_agent.prompt = "hi".into();
        assert!(build_adi_args(&bad_agent).is_err());
        assert!(build_adi_args(&req("diagnose")).is_err());
    }
}
