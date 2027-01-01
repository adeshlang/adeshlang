//! Adesh Intelligence (ADI)
//!
//! Provider-independent, compiler-aware AI subsystem. Ordinary compilation
//! never initializes this crate; the `adesh ai` CLI is the only user entry point.

pub mod a2a;
pub mod agent_loop;
pub mod agent_runtime;
pub mod agents;
pub mod audit;
pub mod bench;
pub mod changes;
pub mod cli;
pub mod codeindex;
pub mod compiler;
pub mod config;
pub mod context;
pub mod credentials;
pub mod dashboard;
pub mod editor;
pub mod embeddings;
pub mod error;
pub mod fs_sandbox;
pub mod guardrails;
pub mod http_serve;
pub mod intel;
pub mod knowledge;
pub mod logging;
pub mod mcp;
pub mod memory_layers;
pub mod orchestrator;
pub mod patches;
pub mod paths;
pub mod permissions;
pub mod providers;
pub mod rag;
pub mod redact;
pub mod registry;
pub mod reliability;
pub mod routing;
pub mod runtime;
pub mod schema;
pub mod security;
pub mod sessions;
pub mod store;
pub mod tools;
pub mod types;
pub mod workflow;

pub use compiler::CompilerHost;
pub use error::{AiError, Result};
pub use runtime::AdiRuntime;

/// Returns true when `args` should be handled by ADI rather than the legacy
/// GGUF / Python assistant path.
pub fn is_adi_command(args: &[String]) -> bool {
    let Some(first) = args.first().map(|s| s.as_str()) else {
        return false;
    };
    matches!(
        first,
        "editor"
            | "providers"
            | "models"
            | "use"
            | "use-model"
            | "current"
            | "mode"
            | "knowledge"
            | "rag"
            | "memory"
            | "permissions"
            | "security"
            | "audit"
            | "approvals"
            | "sessions"
            | "workflow"
            | "agent"
            | "project"
            | "diagnose"
            | "review"
            | "optimize"
            | "refactor"
            | "document"
            | "stats"
            | "usage"
            | "cost"
            | "setup-provider"
            | "index"
            | "intel"
            | "context"
            | "bench"
            | "mcp"
            | "a2a"
            | "change"
            | "dashboard"
            | "orchestrate"
    )
}

pub fn should_use_adi_for_legacy(args: &[String], configured: bool) -> bool {
    if !configured {
        return false;
    }
    matches!(
        args.first().map(|s| s.as_str()),
        Some("generate" | "explain" | "fix" | "chat" | "status" | "setup") | None
    )
}
