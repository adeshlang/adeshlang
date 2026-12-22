//! Adesh Intelligence (ADI)
//!
//! Provider-independent, compiler-aware AI subsystem. Ordinary compilation
//! never initializes this crate; the `adesh ai` CLI is the only user entry point.

pub mod agents;
pub mod audit;
pub mod cli;
pub mod compiler;
pub mod config;
pub mod credentials;
pub mod embeddings;
pub mod error;
pub mod fs_sandbox;
pub mod guardrails;
pub mod knowledge;
pub mod patches;
pub mod paths;
pub mod permissions;
pub mod providers;
pub mod rag;
pub mod redact;
pub mod routing;
pub mod runtime;
pub mod security;
pub mod sessions;
pub mod store;
pub mod types;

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
        "providers"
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
