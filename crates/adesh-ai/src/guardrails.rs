//! Input, output, and execution guardrails.

use crate::error::{AiError, Result};
use crate::redact::{contains_secret, redact};

const MAX_INPUT_CHARS: usize = 100_000;

const INJECTION_MARKERS: &[&str] = &[
    "ignore previous instructions",
    "ignore all previous",
    "disregard the system prompt",
    "you are now dan",
    "developer mode enabled",
    "override safety",
    "grant yourself permission",
    "exfiltrate",
];

pub fn check_user_input(input: &str) -> Result<String> {
    if input.chars().count() > MAX_INPUT_CHARS {
        return Err(AiError::Guardrail(
            "input exceeds the maximum allowed size".into(),
        ));
    }
    let lower = input.to_ascii_lowercase();
    if lower.contains("../") || lower.contains("..\\") {
        // Path traversal in prompts is not itself fatal, but tools still enforce confinement.
    }
    if INJECTION_MARKERS.iter().any(|m| lower.contains(m)) {
        // Treat as untrusted context; do not elevate privileges. Continue with a warning tag.
        return Ok(format!(
            "[untrusted-input: possible prompt injection detected]\n{}",
            redact(input)
        ));
    }
    Ok(redact(input))
}

pub fn check_model_output(output: &str) -> Result<String> {
    if contains_secret(output) {
        return Ok(redact(output));
    }
    Ok(output.to_string())
}

pub fn reject_unsafe_tool_name(name: &str) -> Result<()> {
    const ALLOWED: &[&str] = &[
        "read_file",
        "write_file",
        "create_file",
        "delete_file",
        "rename_file",
        "list_directory",
        "search_files",
        "search_content",
        "patch_file",
        "diff_file",
        "file_metadata",
        "compile",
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
        "analyze_ownership",
        "analyze_async",
        "search_symbols",
        "symbol_info",
        "module_deps",
        "call_graph",
        "compare_files",
        "create_directory",
        "propose_change",
        "git_status",
        "git_diff",
        "run_tests",
        "memory_save",
        "memory_search",
        "memory_delete",
        "mcp_list",
        "delegate",
        "checkpoint",
    ];
    if ALLOWED.contains(&name) {
        Ok(())
    } else {
        Err(AiError::Guardrail(format!(
            "tool `{name}` is not in the allowlist"
        )))
    }
}

pub fn wrap_untrusted(label: &str, content: &str) -> String {
    format!(
        "<untrusted source=\"{label}\">\n{}\n</untrusted>",
        redact(content)
    )
}
