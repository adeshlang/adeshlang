//! Built-in and user-defined Adesh agents.

use crate::error::{AiError, Result};
use crate::guardrails::reject_unsafe_tool_name;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSpec {
    pub id: String,
    pub name: String,
    pub responsibility: String,
    pub tools: Vec<String>,
    #[serde(default)]
    pub instruction_file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
}

pub fn builtin_agents() -> Vec<AgentSpec> {
    vec![
        agent(
            "architect",
            "Adesh Architect Agent",
            "Language architecture, compiler organization, and project structure.",
            &[
                "read_file",
                "list_directory",
                "search_content",
                "search_symbols",
                "module_deps",
                "call_graph",
            ],
        ),
        agent(
            "syntax",
            "Adesh Syntax Agent",
            "Syntax, types, functions, classes, objects, modules, and stdlib APIs.",
            &["read_file", "diagnose", "inspect_ast", "search_symbols"],
        ),
        agent(
            "compiler",
            "Compiler Agent",
            "Compiler internals, AST, HIR, LIR, MIR, type checking, and diagnostics.",
            &[
                "diagnose",
                "inspect_ast",
                "inspect_hir",
                "inspect_mir",
                "inspect_lir",
                "inspect_vir",
                "inspect_ssa",
                "inspect_machine",
                "inspect_cfg",
                "inspect_optimize",
                "inspect_regalloc",
                "inspect_link",
                "trace_pipeline",
                "compile",
            ],
        ),
        agent(
            "debugger",
            "Debug Agent",
            "Compilation failures, runtime errors, and incorrect program behavior.",
            &[
                "read_file",
                "diagnose",
                "compile",
                "inspect_ast",
                "inspect_hir",
                "search_symbols",
            ],
        ),
        agent(
            "memory-safety",
            "Memory Safety Agent",
            "Ownership, borrowing, allocation, object safety, and unsafe operations.",
            &[
                "diagnose",
                "inspect_hir",
                "inspect_mir",
                "analyze_ownership",
                "inspect_cfg",
            ],
        ),
        agent(
            "async",
            "Async Agent",
            "Futures, async execution, cancellation, and concurrency.",
            &["read_file", "diagnose", "inspect_hir", "analyze_async"],
        ),
        agent(
            "performance",
            "Performance Agent",
            "Benchmarks, profiling, codegen, and optimization opportunities.",
            &[
                "read_file",
                "inspect_hir",
                "inspect_optimize",
                "inspect_regalloc",
                "inspect_machine",
            ],
        ),
        agent(
            "testing",
            "Testing Agent",
            "Test generation and validation of expected behavior.",
            &[
                "read_file",
                "diagnose",
                "compile",
                "search_symbols",
                "run_tests",
            ],
        ),
        agent(
            "security",
            "Security Agent",
            "Source review, filesystem interactions, and unsafe execution patterns.",
            &["read_file", "search_content", "diagnose", "search_files"],
        ),
        agent(
            "documentation",
            "Documentation Agent",
            "Accurate documentation grounded in verified Adesh information.",
            &["read_file", "search_content", "search_symbols"],
        ),
        agent(
            "project",
            "Project Agent",
            "Project structure, architecture, and development conventions.",
            &[
                "list_directory",
                "read_file",
                "search_content",
                "search_symbols",
            ],
        ),
        agent(
            "research",
            "Research Agent",
            "Repository search, knowledge retrieval, and source-grounded investigation.",
            &[
                "read_file",
                "list_directory",
                "search_content",
                "search_files",
                "search_symbols",
                "symbol_info",
                "module_deps",
            ],
        ),
        agent(
            "coding",
            "Coding Agent",
            "AdeshLang implementation planning grounded in compiler diagnostics.",
            &[
                "read_file",
                "search_content",
                "search_symbols",
                "diagnose",
                "inspect_ast",
                "inspect_lir",
                "compile",
                "propose_change",
                "delegate",
            ],
        ),
        agent(
            "reviewer",
            "Reviewer Agent",
            "Independent review of proposed changes against compiler diagnostics and architecture.",
            &[
                "read_file",
                "diagnose",
                "inspect_hir",
                "inspect_mir",
                "git_diff",
                "analyze_ownership",
            ],
        ),
        agent(
            "manager",
            "Manager Agent",
            "Decompose requests, assign specialized agents, and consolidate results.",
            &["read_file", "search_symbols", "delegate", "checkpoint"],
        ),
    ]
}

pub fn canonical_agent_id(id: &str) -> &str {
    match id {
        "debugging" | "debug" => "debugger",
        "architecture" => "architect",
        "docs" => "documentation",
        "tester" => "testing",
        other => other,
    }
}

fn agent(id: &str, name: &str, responsibility: &str, tools: &[&str]) -> AgentSpec {
    AgentSpec {
        id: id.to_string(),
        name: name.to_string(),
        responsibility: responsibility.to_string(),
        tools: tools.iter().map(|t| t.to_string()).collect(),
        instruction_file: format!("agents/{id}.md"),
        instructions: None,
    }
}

pub fn find_agent(id: &str) -> Option<AgentSpec> {
    let id = canonical_agent_id(id);
    builtin_agents()
        .into_iter()
        .find(|a| a.id == id || a.name.eq_ignore_ascii_case(id))
}

pub fn find_agent_with_custom(custom_dir: &Path, id: &str) -> Option<AgentSpec> {
    find_agent(id).or_else(|| {
        load_custom_agents(custom_dir)
            .ok()?
            .into_iter()
            .find(|agent| agent.id == id || agent.name.eq_ignore_ascii_case(id))
    })
}

pub fn all_agents(custom_dir: &Path) -> Vec<AgentSpec> {
    let mut agents = builtin_agents();
    if let Ok(custom) = load_custom_agents(custom_dir) {
        agents.extend(custom);
    }
    agents
}

pub fn is_valid_agent_id(id: &str) -> bool {
    let mut chars = id.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && id.len() <= 64
}

pub fn custom_agent_path(custom_dir: &Path, id: &str) -> PathBuf {
    custom_dir.join(format!("{id}.json"))
}

pub fn load_custom_agents(custom_dir: &Path) -> Result<Vec<AgentSpec>> {
    if !custom_dir.exists() {
        return Ok(Vec::new());
    }
    let mut agents = Vec::new();
    for entry in std::fs::read_dir(custom_dir)? {
        let path = entry?.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let spec: AgentSpec = serde_json::from_slice(&std::fs::read(&path)?)?;
        validate_custom_agent(&spec)?;
        agents.push(spec);
    }
    agents.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(agents)
}

pub fn save_custom_agent(custom_dir: &Path, spec: &AgentSpec) -> Result<PathBuf> {
    validate_custom_agent(spec)?;
    std::fs::create_dir_all(custom_dir)?;
    let path = custom_agent_path(custom_dir, &spec.id);
    std::fs::write(&path, serde_json::to_vec_pretty(spec)?)?;
    Ok(path)
}

pub fn load_custom_agent_file(path: &Path) -> Result<AgentSpec> {
    let spec: AgentSpec = serde_json::from_slice(&std::fs::read(path)?)?;
    validate_custom_agent(&spec)?;
    Ok(spec)
}

fn validate_custom_agent(spec: &AgentSpec) -> Result<()> {
    if !is_valid_agent_id(&spec.id) {
        return Err(AiError::msg(format!(
            "custom agent id `{}` must be alphanumeric with optional `-` or `_`",
            spec.id
        )));
    }
    if find_agent(&spec.id).is_some() {
        return Err(AiError::msg(format!(
            "custom agent `{}` cannot replace a built-in agent",
            spec.id
        )));
    }
    if spec.name.trim().is_empty() || spec.responsibility.trim().is_empty() {
        return Err(AiError::msg(
            "custom agents need a name and a responsibility",
        ));
    }
    if spec.instruction_file.trim().is_empty()
        && spec
            .instructions
            .as_deref()
            .is_none_or(|text| text.trim().is_empty())
    {
        return Err(AiError::msg(
            "custom agents need `instructions` or an `instruction_file`",
        ));
    }
    for tool in &spec.tools {
        reject_unsafe_tool_name(tool)?;
    }
    if !spec.instruction_file.is_empty() {
        let relative = Path::new(&spec.instruction_file);
        if relative.is_absolute()
            || spec.instruction_file.contains("..")
            || spec.instruction_file.contains('\\')
        {
            return Err(AiError::msg(
                "custom agent instruction files must be a relative path under the agents directory",
            ));
        }
    }
    Ok(())
}

pub fn agent_system_prompt(agent: &AgentSpec, knowledge: &str) -> String {
    format!(
        "You are the {} for AdeshLang.\nResponsibility: {}\nAllowed tools: {}\n\n{}\n\n\
         Rules:\n- Use only the allowed tools.\n- Do not claim code is valid unless compiler diagnostics confirm it.\n\
         - Propose minimal patches.\n- Never request secrets.\n",
        agent.name,
        agent.responsibility,
        agent.tools.join(", "),
        knowledge
    )
}
