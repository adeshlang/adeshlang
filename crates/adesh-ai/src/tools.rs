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

pub fn parse_tool_calls(response_content: &str, native: &[ToolCall]) -> Result<Vec<ToolCall>> {
    if !native.is_empty() {
        for call in native {
            validate_tool_call_id(&call.id)?;
            parse_arguments(&call.arguments)?;
        }
        return Ok(native.to_vec());
    }
    let mut calls = Vec::new();
    for line in response_content.lines() {
        let trimmed = line.trim();
        if let Some(json) = trimmed.strip_prefix("TOOL ") {
            let value = serde_json::from_str::<Value>(json)
                .map_err(|err| AiError::msg(format!("malformed TOOL JSON was rejected: {err}")))?;
            calls.push(tool_from_value(&value)?);
        }
    }
    if calls.is_empty()
        && let Some(start) = response_content.find("```tool")
        && let Some(rest) = response_content.get(start + 7..)
        && let Some(end) = rest.find("```")
    {
        let value = serde_json::from_str::<Value>(rest[..end].trim()).map_err(|err| {
            AiError::msg(format!("malformed tool block JSON was rejected: {err}"))
        })?;
        if let Some(arr) = value.as_array() {
            for item in arr {
                calls.push(tool_from_value(item)?);
            }
        } else {
            calls.push(tool_from_value(&value)?);
        }
    }
    Ok(calls)
}

fn tool_from_value(value: &Value) -> Result<ToolCall> {
    let id = value
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("call")
        .to_string();
    validate_tool_call_id(&id)?;
    let name = value
        .get("name")
        .or_else(|| value.get("tool"))
        .and_then(|v| v.as_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| AiError::msg("tool call is missing a name"))?
        .to_string();
    let arguments = match value.get("arguments").or_else(|| value.get("args")) {
        Some(Value::String(text)) => {
            parse_arguments(text)?;
            text.clone()
        }
        Some(other) if other.is_object() => other.to_string(),
        Some(_) => {
            return Err(AiError::msg("tool arguments must be a JSON object"));
        }
        None => "{}".into(),
    };
    Ok(ToolCall {
        id,
        name,
        arguments,
    })
}

pub fn parse_arguments(raw: &str) -> Result<Value> {
    let value: Value = serde_json::from_str(raw)
        .map_err(|err| AiError::msg(format!("malformed tool arguments were rejected: {err}")))?;
    if !value.is_object() {
        return Err(AiError::msg("tool arguments must be a JSON object"));
    }
    Ok(value)
}

fn validate_tool_call_id(id: &str) -> Result<()> {
    if id.is_empty() || id.len() > 128 {
        return Err(AiError::msg("tool call id is missing or too long"));
    }
    if !id
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':'))
    {
        return Err(AiError::msg("tool call id contains unsupported characters"));
    }
    Ok(())
}

pub fn execute_tool(ctx: &ToolContext<'_>, call: &ToolCall) -> Result<ToolResult> {
    reject_unsafe_tool_name(&call.name)?;
    validate_tool_call_id(&call.id)?;
    if !ctx.allowed_tools.is_empty() && !ctx.allowed_tools.iter().any(|t| t == &call.name) {
        return Err(AiError::Permission(format!(
            "agent is not allowed to call `{}`",
            call.name
        )));
    }
    let args = parse_arguments(&call.arguments)?;
    let registry = crate::registry::ToolRegistry::builtin();
    let _descriptor = registry.validate_call(&call.name, &args, ctx.allowed_tools)?;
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
        "inspect_lir" => inspect(ctx, &sandbox, &args, InspectKind::Lir)?,
        "inspect_vir" => inspect(ctx, &sandbox, &args, InspectKind::Vir)?,
        "inspect_ssa" => inspect(ctx, &sandbox, &args, InspectKind::Ssa)?,
        "inspect_machine" => inspect(ctx, &sandbox, &args, InspectKind::Machine)?,
        "inspect_cfg" => inspect(ctx, &sandbox, &args, InspectKind::Cfg)?,
        "inspect_optimize" => inspect(ctx, &sandbox, &args, InspectKind::Optimize)?,
        "inspect_regalloc" => inspect(ctx, &sandbox, &args, InspectKind::Regalloc)?,
        "inspect_link" => inspect(ctx, &sandbox, &args, InspectKind::Link)?,
        "trace_pipeline" => {
            let path = required_str(&args, "path")?;
            let source = sandbox.read_file(path)?;
            ctx.compiler
                .trace_pipeline(Some(path), &source)
                .map_err(AiError::msg)?
        }
        "analyze_ownership" => {
            let path = required_str(&args, "path")?;
            let source = sandbox.read_file(path)?;
            ctx.compiler
                .analyze_ownership(Some(path), &source)
                .map_err(AiError::msg)?
        }
        "analyze_async" => {
            let path = required_str(&args, "path")?;
            let source = sandbox.read_file(path)?;
            ctx.compiler
                .analyze_async(Some(path), &source)
                .map_err(AiError::msg)?
        }
        "compare_files" => {
            let left = sandbox.read_file(required_str(&args, "left")?)?;
            let right = sandbox.read_file(required_str(&args, "right")?)?;
            crate::patches::unified_diff("compare", &left, &right)
        }
        "diff_file" => {
            let path = required_str(&args, "path")?;
            let original = if sandbox.resolve(path)?.exists() {
                sandbox.read_file(path)?
            } else {
                String::new()
            };
            let contents = required_str(&args, "contents")?;
            crate::patches::unified_diff(path, &original, contents)
        }
        "propose_change" => {
            let change = crate::changes::propose(
                ctx.paths,
                &sandbox,
                "agent",
                "tool",
                required_str(&args, "path")?,
                required_str(&args, "contents")?,
                optional_str(&args, "reason").unwrap_or("agent proposal"),
            )?;
            change.preview()
        }
        "create_directory" => {
            return Err(AiError::ApprovalRequired(
                "directory creation requires an approved CLI apply path".into(),
            ));
        }
        "git_status" => git_in_workspace(ctx.project_root, &["status", "--porcelain"])?,
        "git_diff" => git_in_workspace(ctx.project_root, &["diff", "--stat"])?,
        "run_tests" => {
            if !ctx.assume_yes {
                return Err(AiError::ApprovalRequired(
                    "running tests requires --yes".into(),
                ));
            }
            run_approved_tests(ctx.project_root, required_str(&args, "command")?)?
        }
        "memory_save" => {
            let store = crate::store::MemoryStore::open(ctx.paths)?;
            let layer = crate::memory_layers::MemoryLayer::parse(
                optional_str(&args, "layer").unwrap_or("working"),
            )
            .unwrap_or(crate::memory_layers::MemoryLayer::Working);
            let project = crate::memory_layers::project_id(ctx.project_root);
            let record = crate::memory_layers::save_layer_for_project(
                &store,
                layer,
                None,
                required_str(&args, "content")?,
                "tool",
                Some(&project),
            )?;
            record.id
        }
        "memory_search" => {
            let store = crate::store::MemoryStore::open(ctx.paths)?;
            let project = crate::memory_layers::project_id(ctx.project_root);
            let hits = crate::memory_layers::retrieve_for_project(
                &store,
                required_str(&args, "query")?,
                None,
                None,
                Some(&project),
                8,
            )?;
            hits.into_iter()
                .map(|hit| format!("{:.3} {} {}", hit.score, hit.layer, hit.record.content))
                .collect::<Vec<_>>()
                .join("\n")
        }
        "memory_delete" => {
            let store = crate::store::MemoryStore::open(ctx.paths)?;
            store.delete(required_str(&args, "id")?)?;
            "deleted".into()
        }
        "mcp_list" => {
            let config = crate::mcp::load_mcp_config(ctx.paths, ctx.project_root)?;
            let server = required_str(&args, "server")?;
            match config.servers.get(server) {
                Some(entry) => serde_json::to_string_pretty(entry)?,
                None => {
                    return Err(AiError::msg(format!(
                        "MCP server `{server}` is not registered"
                    )));
                }
            }
        }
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
        output: format!(
            "tool={} id={} provenance=registry\n{}",
            call.name, call.id, output
        ),
    })
}

enum InspectKind {
    Ast,
    Hir,
    Mir,
    Lir,
    Vir,
    Ssa,
    Machine,
    Cfg,
    Optimize,
    Regalloc,
    Link,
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
        InspectKind::Lir => ctx.compiler.inspect_lir(Some(path), &source),
        InspectKind::Vir => ctx.compiler.inspect_vir(Some(path), &source),
        InspectKind::Ssa => ctx.compiler.inspect_ssa(Some(path), &source),
        InspectKind::Machine => ctx.compiler.inspect_machine(Some(path), &source),
        InspectKind::Cfg => ctx.compiler.inspect_cfg(Some(path), &source),
        InspectKind::Optimize => ctx.compiler.inspect_optimize(Some(path), &source),
        InspectKind::Regalloc => ctx.compiler.inspect_regalloc(Some(path), &source),
        InspectKind::Link => ctx.compiler.inspect_link(Some(path), &source),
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
        format!("{}…", crate::agent_runtime::clip_utf8(text, MAX))
    }
}

pub fn tool_specs(allowed: &[String]) -> Vec<crate::types::ToolSpec> {
    let registry = crate::registry::ToolRegistry::builtin();
    allowed
        .iter()
        .map(|name| {
            if let Some(tool) = registry.get(name) {
                crate::types::ToolSpec {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    parameters: tool.parameters.clone(),
                }
            } else {
                crate::types::ToolSpec {
                    name: name.clone(),
                    description: format!("Unregistered tool `{name}` is not executable"),
                    parameters: serde_json::json!({
                        "type": "object",
                        "properties": {},
                        "additionalProperties": false
                    }),
                }
            }
        })
        .collect()
}

fn git_in_workspace(root: &Path, args: &[&str]) -> Result<String> {
    let output = run_with_timeout("git", args, root, std::time::Duration::from_secs(15))?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    if !output.status.success() {
        text.push_str(&String::from_utf8_lossy(&output.stderr));
    }
    Ok(text)
}

fn run_with_timeout(
    program: &str,
    args: &[&str],
    root: &Path,
    timeout: std::time::Duration,
) -> Result<std::process::Output> {
    let mut child = std::process::Command::new(program)
        .args(args)
        .current_dir(root)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()?;
    let started = std::time::Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            return Ok(child.wait_with_output()?);
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AiError::Timeout(format!("{program} {}", args.join(" "))));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

fn run_approved_tests(root: &Path, command: &str) -> Result<String> {
    if command.contains('|')
        || command.contains(';')
        || command.contains('&')
        || command.contains('>')
        || command.contains('<')
        || command.contains('`')
        || command.contains('\n')
    {
        return Err(AiError::Guardrail(
            "test commands may not use shell metacharacters".into(),
        ));
    }
    let mut parts = command.split_whitespace();
    let program = parts.next().unwrap_or("");
    let args: Vec<&str> = parts.collect();
    let allowed = matches!(program, "adesh" | "cargo")
        && args
            .first()
            .is_some_and(|arg| *arg == "test" || *arg == "check");
    if !allowed {
        return Err(AiError::Permission(
            "only `adesh test|check` and `cargo test|check` are approved".into(),
        ));
    }
    let output = run_with_timeout(program, &args, root, std::time::Duration::from_secs(30))?;
    Ok(format!(
        "status={}\n{}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ))
}
