//! Versioned tool registry. Models may invoke only registered, schema-checked tools.

use crate::error::{AiError, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDescriptor {
    pub id: String,
    pub name: String,
    pub description: String,
    pub version: String,
    pub parameters: Value,
    pub permissions: Vec<String>,
    pub timeout_ms: u64,
    pub mutating: bool,
    #[serde(default)]
    pub output_schema: Value,
    #[serde(default)]
    pub risk: String,
    #[serde(default)]
    pub approval_required: bool,
    #[serde(default)]
    pub executes_commands: bool,
}

impl ToolDescriptor {
    pub fn new(
        name: &str,
        description: &str,
        parameters: Value,
        permissions: &[&str],
        mutating: bool,
    ) -> Self {
        Self {
            id: format!("adesh.tool.{name}"),
            name: name.to_string(),
            description: description.to_string(),
            version: "2.0.0".into(),
            parameters,
            permissions: permissions.iter().map(|p| p.to_string()).collect(),
            timeout_ms: 30_000,
            mutating,
            output_schema: serde_json::json!({ "type": "string" }),
            risk: if mutating { "high" } else { "low" }.into(),
            approval_required: mutating,
            executes_commands: name == "run_tests" || name == "git_status" || name == "git_diff",
        }
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms.max(1))
    }
}

#[derive(Debug, Default, Clone)]
pub struct ToolRegistry {
    tools: BTreeMap<String, ToolDescriptor>,
}

impl ToolRegistry {
    pub fn builtin() -> Self {
        let mut registry = Self::default();
        for tool in builtin_tools() {
            registry
                .register(tool)
                .expect("builtin tool names are unique");
        }
        registry
    }

    pub fn register(&mut self, tool: ToolDescriptor) -> Result<()> {
        crate::guardrails::reject_unsafe_tool_name(&tool.name)?;
        if self.tools.contains_key(&tool.name) {
            return Err(AiError::msg(format!(
                "tool `{}` is already registered",
                tool.name
            )));
        }
        self.tools.insert(tool.name.clone(), tool);
        Ok(())
    }

    pub fn get(&self, name: &str) -> Option<&ToolDescriptor> {
        self.tools.get(name)
    }

    pub fn list(&self) -> Vec<&ToolDescriptor> {
        self.tools.values().collect()
    }

    pub fn validate_call(
        &self,
        name: &str,
        arguments: &Value,
        allowed: &[String],
    ) -> Result<&ToolDescriptor> {
        crate::guardrails::reject_unsafe_tool_name(name)?;
        let tool = self
            .get(name)
            .ok_or_else(|| AiError::Guardrail(format!("tool `{name}` is not registered")))?;
        if !allowed.is_empty() && !allowed.iter().any(|item| item == name) {
            return Err(AiError::Permission(format!(
                "agent is not allowed to call `{name}`"
            )));
        }
        validate_arguments(&tool.parameters, arguments)?;
        Ok(tool)
    }
}

pub fn validate_arguments(schema: &Value, arguments: &Value) -> Result<()> {
    if !arguments.is_object() {
        return Err(AiError::msg("tool arguments must be a JSON object"));
    }
    let args = arguments
        .as_object()
        .ok_or_else(|| AiError::msg("tool arguments must be a JSON object"))?;
    let props = schema.get("properties").and_then(|v| v.as_object());
    let additional = schema
        .get("additionalProperties")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !additional {
        for key in args.keys() {
            if props.is_none_or(|known| !known.contains_key(key)) {
                return Err(AiError::msg(format!(
                    "tool argument `{key}` is not allowed by the schema"
                )));
            }
        }
    }
    if let Some(required) = schema.get("required").and_then(|v| v.as_array()) {
        for key in required {
            let Some(name) = key.as_str() else { continue };
            let present = args
                .get(name)
                .is_some_and(|v| !v.is_null() && v.as_str() != Some(""));
            if !present {
                return Err(AiError::msg(format!("tool argument `{name}` is required")));
            }
        }
    }
    if let Some(props) = props {
        for (key, value) in args {
            let Some(prop) = props.get(key) else { continue };
            if let Some(expected) = prop.get("type").and_then(|v| v.as_str())
                && !type_matches(expected, value)
            {
                return Err(AiError::msg(format!(
                    "tool argument `{key}` must be of type {expected}"
                )));
            }
            if let Some(min) = prop.get("minLength").and_then(|v| v.as_u64())
                && value.as_str().is_some_and(|text| (text.len() as u64) < min)
            {
                return Err(AiError::msg(format!(
                    "tool argument `{key}` is shorter than {min}"
                )));
            }
            if let Some(max) = prop.get("maxLength").and_then(|v| v.as_u64())
                && value.as_str().is_some_and(|text| (text.len() as u64) > max)
            {
                return Err(AiError::msg(format!(
                    "tool argument `{key}` is longer than {max}"
                )));
            }
            if let Some(allowed) = prop.get("enum").and_then(|v| v.as_array())
                && !allowed.iter().any(|item| item == value)
            {
                return Err(AiError::msg(format!(
                    "tool argument `{key}` is not one of the allowed values"
                )));
            }
        }
    }
    Ok(())
}

fn type_matches(expected: &str, value: &Value) -> bool {
    match expected {
        "string" => value.is_string(),
        "integer" => value.as_i64().is_some() || value.as_u64().is_some(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        _ => false,
    }
}

fn object_schema(required: &[&str], properties: &[(&str, &str)]) -> Value {
    let mut props = serde_json::Map::new();
    for (name, ty) in properties {
        props.insert((*name).to_string(), serde_json::json!({ "type": ty }));
    }
    serde_json::json!({
        "type": "object",
        "properties": props,
        "required": required,
        "additionalProperties": false
    })
}

fn builtin_tools() -> Vec<ToolDescriptor> {
    let path = object_schema(&["path"], &[("path", "string")]);
    let query = object_schema(&["query"], &[("query", "string")]);
    vec![
        ToolDescriptor::new(
            "read_file",
            "Read a workspace file",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "list_directory",
            "List a workspace directory",
            object_schema(&[], &[("path", "string")]),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "search_content",
            "Search workspace file contents",
            query.clone(),
            &["search_project"],
            false,
        ),
        ToolDescriptor::new(
            "search_files",
            "Search workspace file names",
            query.clone(),
            &["search_project"],
            false,
        ),
        ToolDescriptor::new(
            "file_metadata",
            "Inspect workspace file metadata",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "compare_files",
            "Compare two workspace files",
            object_schema(
                &["left", "right"],
                &[("left", "string"), ("right", "string")],
            ),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "diff_file",
            "Show a unified diff against proposed content",
            object_schema(
                &["path", "contents"],
                &[("path", "string"), ("contents", "string")],
            ),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "write_file",
            "Write a workspace file after approval",
            object_schema(
                &["path", "contents"],
                &[("path", "string"), ("contents", "string")],
            ),
            &["modify_files"],
            true,
        ),
        ToolDescriptor::new(
            "create_file",
            "Create a workspace file after approval",
            object_schema(
                &["path", "contents"],
                &[("path", "string"), ("contents", "string")],
            ),
            &["create_files"],
            true,
        ),
        ToolDescriptor::new(
            "patch_file",
            "Apply a patch after approval",
            object_schema(&["path", "contents"], &[("path", "string")]),
            &["modify_files"],
            true,
        ),
        ToolDescriptor::new(
            "delete_file",
            "Delete a workspace file after approval",
            path.clone(),
            &["delete_files"],
            true,
        ),
        ToolDescriptor::new(
            "rename_file",
            "Rename a workspace file after approval",
            object_schema(&["from", "to"], &[("from", "string"), ("to", "string")]),
            &["modify_files"],
            true,
        ),
        ToolDescriptor::new(
            "create_directory",
            "Create a workspace directory after approval",
            path.clone(),
            &["create_files"],
            true,
        ),
        ToolDescriptor::new(
            "propose_change",
            "Record a proposed file change without writing",
            object_schema(
                &["path", "contents", "reason"],
                &[
                    ("path", "string"),
                    ("contents", "string"),
                    ("reason", "string"),
                ],
            ),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "diagnose",
            "Run compiler diagnostics",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "compile",
            "Run compiler diagnostics",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "inspect_ast",
            "Dump the compiler AST",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "inspect_hir",
            "Dump the compiler HIR",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "inspect_mir",
            "Dump the compiler MIR",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "inspect_lir",
            "Dump the compiler LIR",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "inspect_vir",
            "Dump the compiler VIR",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "inspect_ssa",
            "Dump VIR SSA phi nodes from the compiler",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "inspect_machine",
            "Dump native Machine IR",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "inspect_optimize",
            "Run the native optimization pipeline and report pass facts",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "inspect_regalloc",
            "Run native register allocation and report assignment facts",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "inspect_link",
            "Emit and link a native object, reporting linker facts without executing it",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "inspect_cfg",
            "Dump MIR control-flow and dominators",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "trace_pipeline",
            "Trace SOURCE through compiler stages",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "analyze_ownership",
            "Run compiler ownership and borrow analysis",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "analyze_async",
            "Inspect async functions and await-related MIR",
            path.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "search_symbols",
            "Search the code index",
            query.clone(),
            &["search_project"],
            false,
        ),
        ToolDescriptor::new(
            "symbol_info",
            "Look up an indexed symbol",
            object_schema(&["name"], &[("name", "string")]),
            &["search_project"],
            false,
        ),
        ToolDescriptor::new(
            "module_deps",
            "List indexed module dependencies",
            object_schema(&[], &[("path", "string")]),
            &["search_project"],
            false,
        ),
        ToolDescriptor::new(
            "call_graph",
            "List indexed call-graph edges",
            object_schema(&["name"], &[("name", "string")]),
            &["search_project"],
            false,
        ),
        ToolDescriptor::new(
            "git_status",
            "Show workspace git status",
            object_schema(&[], &[]),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "git_diff",
            "Show workspace git diff",
            object_schema(&[], &[]),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "run_tests",
            "Run an approved compiler or cargo test command",
            object_schema(&["command"], &[("command", "string")]),
            &["execute_shell"],
            true,
        ),
        ToolDescriptor::new(
            "memory_save",
            "Save a memory record",
            object_schema(&["content"], &[("content", "string"), ("layer", "string")]),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "memory_search",
            "Search layered memory",
            query.clone(),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "memory_delete",
            "Delete a memory record",
            object_schema(&["id"], &[("id", "string")]),
            &["read_project"],
            true,
        ),
        ToolDescriptor::new(
            "mcp_list",
            "List tools from a registered MCP server",
            object_schema(&["server"], &[("server", "string")]),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "delegate",
            "Delegate a subtask to another agent",
            object_schema(
                &["agent", "task"],
                &[("agent", "string"), ("task", "string")],
            ),
            &["read_project"],
            false,
        ),
        ToolDescriptor::new(
            "checkpoint",
            "Write an agent checkpoint",
            object_schema(&[], &[]),
            &["read_project"],
            false,
        ),
    ]
}

pub fn mcp_input_schema(tool: &ToolDescriptor) -> Value {
    tool.parameters.clone()
}
