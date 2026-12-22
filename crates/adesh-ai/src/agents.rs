//! Built-in Adesh agents.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSpec {
    pub id: String,
    pub name: String,
    pub responsibility: String,
    pub tools: Vec<String>,
    pub instruction_file: String,
}

pub fn builtin_agents() -> Vec<AgentSpec> {
    vec![
        agent(
            "architect",
            "Adesh Architect Agent",
            "Language architecture, compiler organization, and project structure.",
            &["read_file", "list_directory", "search_content"],
        ),
        agent(
            "syntax",
            "Adesh Syntax Agent",
            "Syntax, types, functions, classes, objects, modules, and stdlib APIs.",
            &["read_file", "diagnose", "inspect_ast"],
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
                "compile",
            ],
        ),
        agent(
            "debugger",
            "Debug Agent",
            "Compilation failures, runtime errors, and incorrect program behavior.",
            &["read_file", "diagnose", "compile"],
        ),
        agent(
            "memory-safety",
            "Memory Safety Agent",
            "Ownership, borrowing, allocation, object safety, and unsafe operations.",
            &["diagnose", "inspect_hir", "inspect_mir"],
        ),
        agent(
            "async",
            "Async Agent",
            "Futures, async execution, cancellation, and concurrency.",
            &["read_file", "diagnose", "inspect_hir"],
        ),
        agent(
            "performance",
            "Performance Agent",
            "Benchmarks, profiling, codegen, and optimization opportunities.",
            &["read_file", "inspect_hir"],
        ),
        agent(
            "testing",
            "Testing Agent",
            "Test generation and validation of expected behavior.",
            &["read_file", "diagnose", "compile"],
        ),
        agent(
            "security",
            "Security Agent",
            "Source review, filesystem interactions, and unsafe execution patterns.",
            &["read_file", "search_content", "diagnose"],
        ),
        agent(
            "documentation",
            "Documentation Agent",
            "Accurate documentation grounded in verified Adesh information.",
            &["read_file", "search_content"],
        ),
        agent(
            "project",
            "Project Agent",
            "Project structure, architecture, and development conventions.",
            &["list_directory", "read_file", "search_content"],
        ),
    ]
}

fn agent(id: &str, name: &str, responsibility: &str, tools: &[&str]) -> AgentSpec {
    AgentSpec {
        id: id.to_string(),
        name: name.to_string(),
        responsibility: responsibility.to_string(),
        tools: tools.iter().map(|t| t.to_string()).collect(),
        instruction_file: format!("agents/{id}.md"),
    }
}

pub fn find_agent(id: &str) -> Option<AgentSpec> {
    builtin_agents()
        .into_iter()
        .find(|a| a.id == id || a.name.eq_ignore_ascii_case(id))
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
