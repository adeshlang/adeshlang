//! Allowlisted tool execution with argument validation.

use crate::codeindex::CodeIndex;
use crate::compiler::CompilerHost;
use crate::error::{AiError, Result};
use crate::fs_sandbox::FsSandbox;
use crate::guardrails::reject_unsafe_tool_name;
use crate::paths::AdiPaths;
use crate::permissions::PermissionProfile;
use crate::types::ToolCall;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;

pub struct ToolContext<'a> {
    pub paths: &'a AdiPaths,
    pub project_root: &'a Path,
    pub compiler: Arc<dyn CompilerHost>,
    pub assume_yes: bool,
    pub allowed_tools: &'a [String],
}

#[derive(Debug, Clone)]
pub struct ToolResult {
    pub name: String,
    pub ok: bool,
    pub output: String,
}

pub fn parse_tool_calls(response_content: &str, native: &[ToolCall]) -> Vec<ToolCall> {
    if !native.is_empty() {
        return native.to_vec();
    }
    let mut calls = Vec::new();
    for line in response_content.lines() {
        let trimmed = line.trim();
        if let Some(json) = trimmed.strip_prefix("TOOL ")
            && let Ok(value) = serde_json::from_str::<Value>(json)
        {
            calls.push(tool_from_value(&value));
        }
    }
    if calls.is_empty()
        && let Some(start) = response_content.find("```tool")
        && let Some(rest) = response_content.get(start + 7..)
        && let Some(end) = rest.find("```")
        && let Ok(value) = serde_json::from_str::<Value>(rest[..end].trim())
    {
        if let Some(arr) = value.as_array() {
            for item in arr {
                calls.push(tool_from_value(item));
            }
        } else {
            calls.push(tool_from_value(&value));
        }
    }
    calls
}

fn tool_from_value(value: &Value) -> ToolCall {
    ToolCall {
        id: value
            .get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("call")
            .to_string(),
        name: value
            .get("name")
            .or_else(|| value.get("tool"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        arguments: value
            .get("arguments")
            .or_else(|| value.get("args"))
            .map(|v| {
                if let Some(s) = v.as_str() {
                    s.to_string()
                } else {
                    v.to_string()
                }
            })
            .unwrap_or_else(|| "{}".into()),
    }
}

pub fn execute_tool(ctx: &ToolContext<'_>, call: &ToolCall) -> Result<ToolResult> {
    reject_unsafe_tool_name(&call.name)?;
    if !ctx.allowed_tools.is_empty() && !ctx.allowed_tools.iter().any(|t| t == &call.name) {
        return Err(AiError::Permission(format!(
            "agent is not allowed to call `{}`",
            call.name
        )));
    }
    let args: Value =
        serde_json::from_str(&call.arguments).unwrap_or(Value::Object(Default::default()));
    let perms = PermissionProfile::load(&crate::paths::AdiPaths::project_permissions(
        ctx.project_root,
    ))?;
    let sandbox = FsSandbox::new(ctx.project_root.to_path_buf(), perms, false, ctx.assume_yes)?;
    let output = match call.name.as_str() {
        "read_file" => sandbox.read_file(required_str(&args, "path")?)?,
        "list_directory" => sandbox
            .list_directory(optional_str(&args, "path").unwrap_or("."))?
            .join("\n"),
        "search_content" => sandbox
            .search_content(required_str(&args, "query")?)?
            .join("\n"),
        "search_files" => sandbox
            .search_files(required_str(&args, "query")?)?
            .join("\n"),
        "file_metadata" => sandbox.file_metadata(required_str(&args, "path")?)?,
        "write_file" | "create_file" | "patch_file" => {
            return Err(AiError::ApprovalRequired(
                "file mutation tools require an explicit apply path with --yes".into(),
            ));
        }
        "delete_file" | "rename_file" => {
            return Err(AiError::Permission(
                "destructive file tools are blocked in the agent loop; use an approved CLI apply path".into(),
            ));
        }
        "diagnose" | "compile" => {
            let path = required_str(&args, "path")?;
            let source = sandbox.read_file(path)?;
            let report = ctx.compiler.diagnose_source(Some(path), &source);
            serde_json::to_string_pretty(&report)?
        }
        "inspect_ast" => inspect(ctx, &sandbox, &args, InspectKind::Ast)?,
        "inspect_hir" => inspect(ctx, &sandbox, &args, InspectKind::Hir)?,
        "inspect_mir" => inspect(ctx, &sandbox, &args, InspectKind::Mir)?,
        "search_symbols" => {
            let index = CodeIndex::open(ctx.paths)?;
            let hits = index.search(required_str(&args, "query")?, 20)?;
            hits.into_iter()
                .map(|h| format!("{} {} {}:{}", h.kind, h.name, h.path, h.line))
                .collect::<Vec<_>>()
                .join("\n")
        }
        "symbol_info" => {
            let index = CodeIndex::open(ctx.paths)?;
            let hits = index.search(required_str(&args, "name")?, 8)?;
            serde_json::to_string_pretty(
                &hits
                    .iter()
                    .map(|h| {
                        serde_json::json!({
                            "name": h.name,
                            "kind": h.kind,
                            "path": h.path,
                            "line": h.line,
                            "signature": h.signature,
                        })
                    })
                    .collect::<Vec<_>>(),
            )?
        }
        "module_deps" => {
            let index = CodeIndex::open(ctx.paths)?;
            index
                .deps(optional_str(&args, "path").unwrap_or(""))?
                .into_iter()
                .map(|(path, target)| format!("{path} -> {target}"))
                .collect::<Vec<_>>()
                .join("\n")
        }
        "call_graph" => {
            let index = CodeIndex::open(ctx.paths)?;
            index
                .calls(required_str(&args, "name")?)?
                .into_iter()
                .map(|(path, caller, callee, line)| format!("{path}:{line} {caller} -> {callee}"))
                .collect::<Vec<_>>()
                .join("\n")
        }
        "delegate" | "checkpoint" => {
            return Ok(ToolResult {
                name: call.name.clone(),
                ok: true,
                output: call.arguments.clone(),
            });
        }
        other => {
            return Err(AiError::Guardrail(format!(
                "tool `{other}` is not executable"
            )));
        }
    };
    validate_tool_output(&output)?;
    Ok(ToolResult {
        name: call.name.clone(),
        ok: true,
        output,
    })
}

enum InspectKind {
    Ast,
    Hir,
    Mir,
}

fn inspect(
    ctx: &ToolContext<'_>,
    sandbox: &FsSandbox,
    args: &Value,
    kind: InspectKind,
) -> Result<String> {
    let path = required_str(args, "path")?;
    let source = sandbox.read_file(path)?;
    let rendered = match kind {
        InspectKind::Ast => ctx.compiler.inspect_ast(Some(path), &source),
        InspectKind::Hir => ctx.compiler.inspect_hir(Some(path), &source),
        InspectKind::Mir => ctx.compiler.inspect_mir(Some(path), &source),
    }
    .map_err(AiError::msg)?;
    Ok(clip_output(&rendered))
}

fn required_str<'a>(args: &'a Value, key: &str) -> Result<&'a str> {
    args.get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| AiError::msg(format!("tool argument `{key}` is required")))
}

fn optional_str<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.as_str())
}

fn validate_tool_output(output: &str) -> Result<()> {
    if output.len() > 200_000 {
        return Err(AiError::Guardrail(
            "tool output exceeded the safety limit".into(),
        ));
    }
    Ok(())
}

fn clip_output(text: &str) -> String {
    const MAX: usize = 12_000;
    if text.len() <= MAX {
        text.to_string()
    } else {
        format!("{}…", &text[..MAX])
    }
}

pub fn tool_specs(allowed: &[String]) -> Vec<crate::types::ToolSpec> {
    allowed
        .iter()
        .map(|name| crate::types::ToolSpec {
            name: name.clone(),
            description: format!("ADI tool `{name}`"),
            parameters: serde_json::json!({
                "type": "object",
                "additionalProperties": true
            }),
        })
        .collect()
}
