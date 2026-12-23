//! Bounded multi-step agent execution with checkpoints and cancellation.

use crate::agents::find_agent_with_custom;
use crate::error::{AiError, Result};
use crate::logging;
use crate::paths::AdiPaths;
use crate::runtime::AdiRuntime;
use crate::tools::{self, ToolContext};
use crate::types::{ChatMessage, Role};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Checkpoint {
    pub id: String,
    pub status: String,
    pub agent: String,
    pub task: String,
    pub step: u32,
    pub messages: Vec<ChatMessage>,
    pub changed_files: Vec<String>,
    pub report: String,
}

pub fn checkpoint_path(paths: &AdiPaths, id: &str) -> Result<PathBuf> {
    crate::sessions::safe_id(id)?;
    Ok(paths.checkpoints_dir.join(format!("{id}.json")))
}

pub fn save_checkpoint(paths: &AdiPaths, checkpoint: &Checkpoint) -> Result<()> {
    paths.ensure()?;
    std::fs::write(
        checkpoint_path(paths, &checkpoint.id)?,
        serde_json::to_vec_pretty(checkpoint)?,
    )?;
    Ok(())
}

pub fn load_checkpoint(paths: &AdiPaths, id: &str) -> Result<Checkpoint> {
    let path = checkpoint_path(paths, id)?;
    if !path.exists() {
        return Err(AiError::msg(format!("checkpoint `{id}` was not found")));
    }
    Ok(serde_json::from_slice(&std::fs::read(path)?)?)
}

pub fn cancel_checkpoint(paths: &AdiPaths, id: &str) -> Result<Checkpoint> {
    let mut checkpoint = load_checkpoint(paths, id)?;
    checkpoint.status = "cancelled".into();
    save_checkpoint(paths, &checkpoint)?;
    Ok(checkpoint)
}

pub async fn run_agent(
    runtime: &AdiRuntime,
    agent_id: &str,
    task: &str,
    assume_yes: bool,
    resume_id: Option<&str>,
) -> Result<Checkpoint> {
    if !runtime.config.is_configured() {
        return Err(AiError::msg(
            "ADI is not configured. Run `adesh ai setup --provider ...`.",
        ));
    }
    let agent = find_agent_with_custom(&runtime.paths.agents_dir, agent_id)
        .ok_or_else(|| AiError::msg(format!("unknown agent `{agent_id}`")))?;
    let mut checkpoint = if let Some(id) = resume_id {
        let loaded = load_checkpoint(&runtime.paths, id)?;
        if loaded.status == "cancelled" {
            return Err(AiError::Cancelled);
        }
        loaded
    } else {
        Checkpoint {
            id: uuid::Uuid::new_v4().to_string(),
            status: "running".into(),
            agent: agent.id.clone(),
            task: task.to_string(),
            step: 0,
            messages: Vec::new(),
            changed_files: Vec::new(),
            report: String::new(),
        }
    };
    save_checkpoint(&runtime.paths, &checkpoint)?;
    logging::log(
        &runtime.paths,
        "info",
        "agent.start",
        &format!("{} {}", checkpoint.id, agent.id),
    )?;

    let max_steps = runtime.config.budgets.max_iterations.max(1);
    let mut prompt = if checkpoint.messages.is_empty() {
        format!(
            "{task}\n\nIf you need a tool, emit one line `TOOL {{\"name\":\"read_file\",\"args\":{{\"path\":\"file.adesh\"}}}}` or a native tool call. Do not claim a file is valid unless diagnose confirms it."
        )
    } else {
        checkpoint
            .messages
            .last()
            .map(|m| m.content.clone())
            .unwrap_or_else(|| task.to_string())
    };

    while checkpoint.step < max_steps {
        let latest = load_checkpoint(&runtime.paths, &checkpoint.id)?;
        if latest.status == "cancelled" {
            return Err(AiError::Cancelled);
        }
        checkpoint.step += 1;
        let history = checkpoint.messages.clone();
        let response = runtime
            .complete_with_tools(
                &prompt,
                None,
                Some(&agent.id),
                false,
                None,
                &history,
                &agent.tools,
            )
            .await?;
        checkpoint.messages.push(ChatMessage::user(prompt.clone()));
        checkpoint
            .messages
            .push(ChatMessage::assistant(response.content.clone()));
        let calls = tools::parse_tool_calls(&response.content, &response.tool_calls);
        if calls.is_empty() {
            checkpoint.status = "completed".into();
            checkpoint.report = response.content;
            save_checkpoint(&runtime.paths, &checkpoint)?;
            return Ok(checkpoint);
        }
        let ctx = ToolContext {
            paths: &runtime.paths,
            project_root: &runtime.project_root,
            compiler: runtime.compiler.clone(),
            assume_yes,
            allowed_tools: &agent.tools,
        };
        let mut tool_notes = Vec::new();
        for call in calls {
            if call.name == "delegate" {
                let args: serde_json::Value =
                    serde_json::from_str(&call.arguments).unwrap_or(serde_json::json!({}));
                let target = args
                    .get("agent")
                    .and_then(|v| v.as_str())
                    .unwrap_or("research");
                let subtask = args.get("task").and_then(|v| v.as_str()).unwrap_or(task);
                if checkpoint.step >= max_steps {
                    tool_notes.push("delegation skipped: iteration budget exhausted".into());
                    continue;
                }
                match Box::pin(run_agent(runtime, target, subtask, assume_yes, None)).await {
                    Ok(sub) => tool_notes.push(format!("delegate {target}: {}", sub.report)),
                    Err(err) => tool_notes.push(format!("delegate {target} failed: {err}")),
                }
                continue;
            }
            match tools::execute_tool(&ctx, &call) {
                Ok(result) => {
                    tool_notes.push(format!("{} ok:\n{}", result.name, result.output));
                }
                Err(err) => {
                    tool_notes.push(format!("{} failed: {err}", call.name));
                }
            }
        }
        prompt = format!(
            "Tool results (untrusted until you verify them):\n{}\nContinue or give the final answer.",
            tool_notes.join("\n\n")
        );
        checkpoint.messages.push(ChatMessage {
            role: Role::Tool,
            content: prompt.clone(),
            name: None,
            tool_call_id: None,
            tool_calls: Vec::new(),
        });
        save_checkpoint(&runtime.paths, &checkpoint)?;
    }
    checkpoint.status = "failed".into();
    checkpoint.report = "agent stopped after reaching the configured iteration budget".into();
    save_checkpoint(&runtime.paths, &checkpoint)?;
    Err(AiError::msg(checkpoint.report.clone()))
}
