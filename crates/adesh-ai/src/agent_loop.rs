//! Bounded multi-step agent execution with checkpoints and cancellation.

use crate::agent_runtime::{
    AgentBudgets, AgentIdentity, AgentSession, AgentState, clip_tool_output, record_event,
};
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
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub tool_calls: u32,
    #[serde(default)]
    pub parent_id: Option<String>,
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
            state: AgentState::Idle.as_str().into(),
            tool_calls: 0,
            parent_id: None,
        }
    };
    save_checkpoint(&runtime.paths, &checkpoint)?;
    logging::log(
        &runtime.paths,
        "info",
        "agent.start",
        &format!("{} {}", checkpoint.id, agent.id),
    )?;

    let budgets = AgentBudgets::from_config(&runtime.config.budgets);
    let mut session = AgentSession::new(
        AgentIdentity {
            id: checkpoint.id.clone(),
            role: agent.id.clone(),
            parent_id: checkpoint.parent_id.clone(),
            task_id: checkpoint.id.clone(),
            depth: 0,
        },
        budgets,
    );
    session.transition(AgentState::Planning)?;
    checkpoint.state = session.state.as_str().into();
    record_event(&runtime.paths, &session.event("start", task))?;
    let max_steps = runtime.config.budgets.max_iterations.max(1);
    let deadline = session.budgets.max_duration;
    let started = std::time::Instant::now();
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

    session.transition(AgentState::Executing)?;
    while checkpoint.step < max_steps {
        if started.elapsed() > deadline {
            checkpoint.status = "failed".into();
            checkpoint.state = AgentState::Failed.as_str().into();
            checkpoint.report = "agent stopped after reaching the configured time budget".into();
            save_checkpoint(&runtime.paths, &checkpoint)?;
            return Err(AiError::Timeout("agent".into()));
        }
        let latest = load_checkpoint(&runtime.paths, &checkpoint.id)?;
        if latest.status == "cancelled" {
            return Err(AiError::Cancelled);
        }
        checkpoint.step += 1;
        session.iterations = checkpoint.step;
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
            session.transition(AgentState::Validating)?;
            session.transition(AgentState::Completed)?;
            checkpoint.status = "completed".into();
            checkpoint.state = session.state.as_str().into();
            checkpoint.report = response.content;
            record_event(
                &runtime.paths,
                &session.event("complete", &checkpoint.report),
            )?;
            save_checkpoint(&runtime.paths, &checkpoint)?;
            return Ok(checkpoint);
        }
        session.transition(AgentState::WaitingForTool)?;
        checkpoint.state = session.state.as_str().into();
        let ctx = ToolContext {
            paths: &runtime.paths,
            project_root: &runtime.project_root,
            compiler: runtime.compiler.clone(),
            assume_yes,
            allowed_tools: &agent.tools,
        };
        let mut tool_notes = Vec::new();
        for call in calls {
            session.tool_calls += 1;
            checkpoint.tool_calls = session.tool_calls;
            if session.tool_calls > session.budgets.max_tool_calls {
                tool_notes.push("tool-call budget exhausted".into());
                break;
            }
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
                match session.begin_delegation(target, subtask) {
                    Ok(_) => match Box::pin(run_agent(runtime, target, subtask, assume_yes, None))
                        .await
                    {
                        Ok(sub) => tool_notes.push(format!("delegate {target}: {}", sub.report)),
                        Err(err) => tool_notes.push(format!("delegate {target} failed: {err}")),
                    },
                    Err(err) => tool_notes.push(format!("delegate {target} refused: {err}")),
                }
                continue;
            }
            match tools::execute_tool(&ctx, &call) {
                Ok(result) => {
                    let clipped = clip_tool_output(&result.output, session.budgets.max_tool_output);
                    tool_notes.push(format!("{} ok:\n{}", result.name, clipped));
                }
                Err(AiError::ApprovalRequired(reason)) => {
                    session.transition(AgentState::WaitingForApproval)?;
                    checkpoint.state = session.state.as_str().into();
                    tool_notes.push(format!("{} needs approval: {reason}", call.name));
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
        session.transition(AgentState::Executing)?;
        checkpoint.state = session.state.as_str().into();
        save_checkpoint(&runtime.paths, &checkpoint)?;
    }
    checkpoint.status = "failed".into();
    checkpoint.state = AgentState::Failed.as_str().into();
    checkpoint.report = "agent stopped after reaching the configured iteration budget".into();
    save_checkpoint(&runtime.paths, &checkpoint)?;
    Err(AiError::msg(checkpoint.report.clone()))
}
