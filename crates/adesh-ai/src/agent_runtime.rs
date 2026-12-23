//! Agent identities, lifecycle state machine, budgets, and structured events.

use crate::error::{AiError, Result};
use crate::paths::AdiPaths;
use crate::redact::redact;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum AgentState {
    Idle,
    Planning,
    Executing,
    WaitingForTool,
    Validating,
    Completed,
    Paused,
    Cancelled,
    Failed,
    WaitingForApproval,
}

impl AgentState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "IDLE",
            Self::Planning => "PLANNING",
            Self::Executing => "EXECUTING",
            Self::WaitingForTool => "WAITING_FOR_TOOL",
            Self::Validating => "VALIDATING",
            Self::Completed => "COMPLETED",
            Self::Paused => "PAUSED",
            Self::Cancelled => "CANCELLED",
            Self::Failed => "FAILED",
            Self::WaitingForApproval => "WAITING_FOR_APPROVAL",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "IDLE" | "idle" => Some(Self::Idle),
            "PLANNING" | "planning" | "running" => Some(Self::Planning),
            "EXECUTING" | "executing" => Some(Self::Executing),
            "WAITING_FOR_TOOL" | "waiting_for_tool" => Some(Self::WaitingForTool),
            "VALIDATING" | "validating" => Some(Self::Validating),
            "COMPLETED" | "completed" => Some(Self::Completed),
            "PAUSED" | "paused" => Some(Self::Paused),
            "CANCELLED" | "cancelled" => Some(Self::Cancelled),
            "FAILED" | "failed" => Some(Self::Failed),
            "WAITING_FOR_APPROVAL" | "waiting_for_approval" => Some(Self::WaitingForApproval),
            _ => None,
        }
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }

    pub fn can_transition(self, next: Self) -> bool {
        if self == next {
            return true;
        }
        if self.is_terminal() {
            return false;
        }
        matches!(
            (self, next),
            (Self::Idle, Self::Planning)
                | (Self::Planning, Self::Executing)
                | (Self::Planning, Self::WaitingForApproval)
                | (Self::Executing, Self::WaitingForTool)
                | (Self::Executing, Self::Validating)
                | (Self::Executing, Self::WaitingForApproval)
                | (Self::WaitingForTool, Self::Executing)
                | (Self::WaitingForTool, Self::Validating)
                | (Self::Validating, Self::Completed)
                | (Self::Validating, Self::Executing)
                | (Self::WaitingForApproval, Self::Executing)
                | (Self::WaitingForApproval, Self::Planning)
                | (_, Self::Paused)
                | (_, Self::Cancelled)
                | (_, Self::Failed)
                | (Self::Paused, Self::Planning)
                | (Self::Paused, Self::Executing)
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentIdentity {
    pub id: String,
    pub role: String,
    pub parent_id: Option<String>,
    pub task_id: String,
    pub depth: u32,
}

impl AgentIdentity {
    pub fn root(role: impl Into<String>, task_id: impl Into<String>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            role: role.into(),
            parent_id: None,
            task_id: task_id.into(),
            depth: 0,
        }
    }

    pub fn child(&self, role: impl Into<String>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            role: role.into(),
            parent_id: Some(self.id.clone()),
            task_id: self.task_id.clone(),
            depth: self.depth + 1,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentBudgets {
    pub max_iterations: u32,
    pub max_delegated_agents: u32,
    pub max_delegation_depth: u32,
    pub max_duration: Duration,
    pub max_context_tokens: usize,
    pub max_tool_calls: u32,
    pub max_tool_output: usize,
}

impl AgentBudgets {
    pub fn from_config(budgets: &crate::config::BudgetConfig) -> Self {
        Self {
            max_iterations: budgets.max_iterations.max(1),
            max_delegated_agents: budgets.max_delegated_agents.max(1),
            max_delegation_depth: budgets.max_delegation_depth.max(1),
            max_duration: Duration::from_millis(budgets.timeout_ms.max(1)),
            max_context_tokens: budgets.context_tokens.max(256),
            max_tool_calls: budgets.max_tool_calls.max(1),
            max_tool_output: budgets.max_tool_output.max(1_024),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentEvent {
    pub ts: String,
    pub agent_id: String,
    pub task_id: String,
    pub kind: String,
    pub state: String,
    pub detail: String,
}

pub fn events_path(paths: &AdiPaths, task_id: &str) -> Result<PathBuf> {
    crate::sessions::safe_id(task_id)?;
    Ok(paths.events_dir.join(format!("{task_id}.jsonl")))
}

pub fn record_event(paths: &AdiPaths, event: &AgentEvent) -> Result<()> {
    paths.ensure()?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(events_path(paths, &event.task_id)?)?;
    let mut safe = event.clone();
    safe.detail = redact(&safe.detail);
    writeln!(file, "{}", serde_json::to_string(&safe)?)?;
    Ok(())
}

pub fn load_events(paths: &AdiPaths, task_id: &str) -> Result<Vec<AgentEvent>> {
    let path = events_path(paths, task_id)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(path)?;
    let mut events = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        events.push(serde_json::from_str(line)?);
    }
    Ok(events)
}

pub struct AgentSession {
    pub identity: AgentIdentity,
    pub state: AgentState,
    pub budgets: AgentBudgets,
    pub iterations: u32,
    pub tool_calls: u32,
    pub delegated: u32,
    pub started: Instant,
    pub ancestors: HashSet<String>,
}

impl AgentSession {
    pub fn new(identity: AgentIdentity, budgets: AgentBudgets) -> Self {
        Self {
            identity,
            state: AgentState::Idle,
            budgets,
            iterations: 0,
            tool_calls: 0,
            delegated: 0,
            started: Instant::now(),
            ancestors: HashSet::new(),
        }
    }

    pub fn transition(&mut self, next: AgentState) -> Result<()> {
        if !self.state.can_transition(next) {
            return Err(AiError::msg(format!(
                "illegal agent transition {} -> {}",
                self.state.as_str(),
                next.as_str()
            )));
        }
        self.state = next;
        Ok(())
    }

    pub fn check_limits(&self) -> Result<()> {
        if self.started.elapsed() > self.budgets.max_duration {
            return Err(AiError::Timeout("agent".into()));
        }
        if self.iterations > self.budgets.max_iterations {
            return Err(AiError::msg("agent iteration budget exhausted"));
        }
        if self.tool_calls > self.budgets.max_tool_calls {
            return Err(AiError::msg("agent tool-call budget exhausted"));
        }
        if self.delegated > self.budgets.max_delegated_agents {
            return Err(AiError::msg("agent delegation budget exhausted"));
        }
        if self.identity.depth > self.budgets.max_delegation_depth {
            return Err(AiError::msg("agent delegation depth exceeded"));
        }
        Ok(())
    }

    pub fn begin_delegation(&mut self, role: &str, task: &str) -> Result<AgentIdentity> {
        self.check_limits()?;
        if self.identity.depth + 1 > self.budgets.max_delegation_depth {
            return Err(AiError::msg("delegation depth exceeded"));
        }
        let key = format!("{role}:{task}");
        if self.ancestors.contains(&key) || self.identity.role == role {
            return Err(AiError::Guardrail(format!(
                "refusing recursive delegation to `{role}`"
            )));
        }
        self.delegated += 1;
        if self.delegated > self.budgets.max_delegated_agents {
            return Err(AiError::msg("delegation budget exhausted"));
        }
        let child = self.identity.child(role);
        Ok(child)
    }

    pub fn event(&self, kind: &str, detail: &str) -> AgentEvent {
        AgentEvent {
            ts: Utc::now().to_rfc3339(),
            agent_id: self.identity.id.clone(),
            task_id: self.identity.task_id.clone(),
            kind: kind.to_string(),
            state: self.state.as_str().to_string(),
            detail: detail.to_string(),
        }
    }
}

pub fn clip_tool_output(output: &str, max: usize) -> String {
    if output.len() <= max {
        output.to_string()
    } else {
        format!("{}…", &output[..max])
    }
}
