//! Bounded multi-step agent execution with checkpoints and cancellation.

use crate::agent_runtime::{
    AgentBudgets, AgentIdentity, AgentSession, AgentState, SharedBudget, clip_tool_output,
    record_event,
};
use crate::agents::find_agent_with_custom;
use crate::error::{AiError, Result};
use crate::logging;
use crate::paths::AdiPaths;
use crate::runtime::AdiRuntime;
use crate::tools::{self, ToolContext};
use crate::types::{ChatMessage, Role};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::time::Duration;

const CHECKPOINT_VERSION: u32 = 2;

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
    #[serde(default = "checkpoint_version")]
    pub version: u32,
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub pending_approvals: Vec<String>,
    #[serde(default)]
    pub executed_calls: Vec<String>,
    #[serde(default)]
    pub checksum: String,
}

fn checkpoint_version() -> u32 {
    1
}

pub fn checkpoint_path(paths: &AdiPaths, id: &str) -> Result<PathBuf> {
    crate::sessions::safe_id(id)?;
    Ok(paths.checkpoints_dir.join(format!("{id}.json")))
}

pub fn save_checkpoint(paths: &AdiPaths, checkpoint: &Checkpoint) -> Result<()> {
    paths.ensure()?;
    let mut stored = checkpoint.clone();
    stored.version = CHECKPOINT_VERSION;
    stored.checksum.clear();
    stored.checksum = checksum_of(&stored)?;
    let path = checkpoint_path(paths, &stored.id)?;
    let tmp = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(&stored)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn load_checkpoint(paths: &AdiPaths, id: &str) -> Result<Checkpoint> {
    let path = checkpoint_path(paths, id)?;
    if !path.exists() {
        return Err(AiError::msg(format!("checkpoint `{id}` was not found")));
    }
    let checkpoint: Checkpoint = serde_json::from_slice(&std::fs::read(&path)?)
        .map_err(|err| AiError::msg(format!("checkpoint `{id}` is corrupted: {err}")))?;
    if checkpoint.id != id {
        return Err(AiError::msg("checkpoint identity does not match its file"));
    }
    if checkpoint.version >= CHECKPOINT_VERSION {
        let mut copy = checkpoint.clone();
        let expected = copy.checksum.clone();
        copy.checksum.clear();
        if checksum_of(&copy)? != expected {
            return Err(AiError::msg(format!(
                "checkpoint `{id}` failed checksum validation"
            )));
        }
    }
    if let Some(parent) = &checkpoint.parent_id {
        crate::sessions::safe_id(parent)?;
    }
    Ok(checkpoint)
}

fn checksum_of(checkpoint: &Checkpoint) -> Result<String> {
    let bytes = serde_json::to_vec(checkpoint)?;
    Ok(hex::encode(Sha256::digest(bytes)))
}

pub fn cancel_checkpoint(paths: &AdiPaths, id: &str) -> Result<Checkpoint> {
    let mut checkpoint = load_checkpoint(paths, id)?;
    checkpoint.status = "cancelled".into();
    checkpoint.state = AgentState::Cancelled.as_str().into();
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
    let budgets = AgentBudgets::from_config(&runtime.config.budgets);
    run_agent_shared(
        runtime,
        agent_id,
        task,
        assume_yes,
        resume_id,
        SharedBudget::new(budgets),
        None,
        0,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_agent_shared(
    runtime: &AdiRuntime,
    agent_id: &str,
    task: &str,
    assume_yes: bool,
    resume_id: Option<&str>,
    shared: SharedBudget,
    parent_id: Option<String>,
    depth: u32,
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
        if loaded.agent != agent.id {
            return Err(AiError::msg(
                "checkpoint agent identity does not match the requested agent",
            ));
        }
        if loaded.status == "cancelled" {
            return Err(AiError::Cancelled);
        }
        if loaded.status == "completed" {
            return Ok(loaded);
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
            parent_id: parent_id.clone(),
            version: CHECKPOINT_VERSION,
            session_id: String::new(),
            pending_approvals: Vec::new(),
            executed_calls: Vec::new(),
            checksum: String::new(),
        }
    };
    if checkpoint.session_id.is_empty() {
        checkpoint.session_id = checkpoint.id.clone();
    }
    save_checkpoint(&runtime.paths, &checkpoint)?;
    logging::log(
        &runtime.paths,
        "info",
        "agent.start",
        &format!("{} {}", checkpoint.id, agent.id),
    )?;

    let budgets = shared.limits().clone();
    let mut session = AgentSession::with_shared(
        AgentIdentity {
            id: checkpoint.id.clone(),
            role: agent.id.clone(),
            parent_id: checkpoint.parent_id.clone(),
            task_id: checkpoint.session_id.clone(),
            depth,
        },
        budgets,
        shared,
    );
    session.transition(AgentState::Planning)?;
    checkpoint.state = session.state.as_str().into();
    record_event(&runtime.paths, &session.event("start", task))?;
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
    loop {
        session.check_limits()?;
        let latest = load_checkpoint(&runtime.paths, &checkpoint.id)?;
        if latest.status == "cancelled" {
            session.cancel();
            return Err(AiError::Cancelled);
        }
        checkpoint.step += 1;
        session.note_iteration()?;
        let history = checkpoint.messages.clone();
        let response = complete_cancellable(
            runtime,
            &session,
            &prompt,
            &agent.id,
            &history,
            &agent.tools,
        )
        .await?;
        let tokens = u64::from(response.usage.prompt_tokens.unwrap_or(0))
            + u64::from(response.usage.completion_tokens.unwrap_or(0));
        if tokens > 0 {
            session.note_tokens(tokens)?;
        }
        checkpoint.messages.push(ChatMessage::user(prompt.clone()));
        checkpoint
            .messages
            .push(ChatMessage::assistant(response.content.clone()));
        let calls = tools::parse_tool_calls(&response.content, &response.tool_calls)?;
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
            session.check_limits()?;
            let call_key = format!("{}:{}", call.id, call.name);
            if checkpoint
                .executed_calls
                .iter()
                .any(|seen| seen == &call_key)
            {
                tool_notes.push(format!(
                    "{} skipped: this tool call already ran before recovery",
                    call.name
                ));
                continue;
            }
            session.note_tool_call()?;
            checkpoint.tool_calls = session.tool_calls;
            if call.name == "delegate" {
                let args = tools::parse_arguments(&call.arguments)?;
                let target = args
                    .get("agent")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| AiError::msg("delegate requires `agent`"))?;
                let subtask = args
                    .get("task")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| AiError::msg("delegate requires `task`"))?;
                match session.begin_delegation(target, subtask) {
                    Ok(child) => {
                        match Box::pin(run_agent_shared(
                            runtime,
                            target,
                            subtask,
                            assume_yes,
                            None,
                            session.shared.clone(),
                            Some(session.identity.id.clone()),
                            child.depth,
                        ))
                        .await
                        {
                            Ok(sub) => {
                                tool_notes.push(format!("delegate {target}: {}", sub.report))
                            }
                            Err(err) => tool_notes.push(format!("delegate {target} failed: {err}")),
                        }
                    }
                    Err(err) => tool_notes.push(format!("delegate {target} refused: {err}")),
                }
                checkpoint.executed_calls.push(call_key);
                continue;
            }
            match tools::execute_tool(&ctx, &call) {
                Ok(result) => {
                    let clipped = clip_tool_output(&result.output, session.budgets.max_tool_output);
                    tool_notes.push(format!("{} ok:\n{}", result.name, clipped));
                    checkpoint.executed_calls.push(call_key);
                }
                Err(AiError::ApprovalRequired(reason)) => {
                    session.transition(AgentState::WaitingForApproval)?;
                    checkpoint.state = session.state.as_str().into();
                    checkpoint.pending_approvals.push(reason.clone());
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
}

async fn complete_cancellable(
    runtime: &AdiRuntime,
    session: &AgentSession,
    prompt: &str,
    agent_id: &str,
    history: &[ChatMessage],
    tools: &[String],
) -> Result<crate::types::ChatResponse> {
    let fut =
        runtime.complete_with_tools(prompt, None, Some(agent_id), false, None, history, tools);
    tokio::pin!(fut);
    loop {
        tokio::select! {
            result = &mut fut => return result,
            _ = tokio::time::sleep(Duration::from_millis(50)) => {
                if session.shared.is_cancelled() {
                    return Err(AiError::Cancelled);
                }
                if session.started.elapsed() > session.budgets.max_duration {
                    return Err(AiError::Timeout("agent".into()));
                }
            }
        }
    }
}
