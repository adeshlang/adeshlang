//! Task dashboard over checkpoints, change sets, and agent events.

use crate::agent_loop;
use crate::agent_runtime::load_events;
use crate::changes;
use crate::error::Result;
use crate::paths::AdiPaths;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct DashboardTask {
    pub id: String,
    pub agent: String,
    pub status: String,
    pub state: String,
    pub task: String,
    pub tool_calls: u32,
    pub parent_id: Option<String>,
    pub pending_approvals: Vec<String>,
    pub changed_files: Vec<String>,
    pub events: usize,
    pub last_event: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct Dashboard {
    pub tasks: Vec<DashboardTask>,
    pub pending_changes: Vec<String>,
    pub applied_changes: Vec<String>,
}

pub fn snapshot(paths: &AdiPaths) -> Result<Dashboard> {
    paths.ensure()?;
    let mut tasks = Vec::new();
    if paths.checkpoints_dir.exists() {
        for entry in std::fs::read_dir(&paths.checkpoints_dir)? {
            let path = entry?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(checkpoint) =
                serde_json::from_slice::<agent_loop::Checkpoint>(&std::fs::read(&path)?)
            {
                let events = load_events(paths, &checkpoint.id).unwrap_or_default();
                let last_event = events
                    .last()
                    .map(|event| format!("{} {} {}", event.kind, event.state, event.detail));
                tasks.push(DashboardTask {
                    id: checkpoint.id,
                    agent: checkpoint.agent,
                    status: checkpoint.status,
                    state: checkpoint.state,
                    task: checkpoint.task,
                    tool_calls: checkpoint.tool_calls,
                    parent_id: checkpoint.parent_id,
                    pending_approvals: checkpoint.pending_approvals,
                    changed_files: checkpoint.changed_files,
                    events: events.len(),
                    last_event,
                });
            }
        }
    }
    let mut pending_changes = Vec::new();
    let mut applied_changes = Vec::new();
    for change in changes::list_changes(paths)? {
        match change.approval {
            changes::ApprovalState::Proposed | changes::ApprovalState::Approved => {
                pending_changes.push(change.id);
            }
            changes::ApprovalState::Applied => applied_changes.push(change.id),
            _ => {}
        }
    }
    Ok(Dashboard {
        tasks,
        pending_changes,
        applied_changes,
    })
}

pub fn render(paths: &AdiPaths) -> Result<String> {
    let dash = snapshot(paths)?;
    let mut out = String::from("ADI task dashboard\n");
    if dash.tasks.is_empty() {
        out.push_str("no checkpoints\n");
    }
    for task in dash.tasks {
        out.push_str(&format!(
            "- {} [{} / {}] {} tools={} :: {}\n",
            task.id, task.status, task.state, task.agent, task.tool_calls, task.task
        ));
        out.push_str(&format!("  events: {}\n", task.events));
        if let Some(parent) = &task.parent_id {
            out.push_str(&format!("  parent: {parent}\n"));
        }
        if let Some(event) = &task.last_event {
            out.push_str(&format!("  last event: {event}\n"));
        }
        if !task.pending_approvals.is_empty() {
            out.push_str(&format!(
                "  waiting for approval: {}\n",
                task.pending_approvals.join("; ")
            ));
        }
        if !task.changed_files.is_empty() {
            out.push_str(&format!("  files: {}\n", task.changed_files.join(", ")));
        }
    }
    out.push_str(&format!(
        "pending approvals: {}\n",
        if dash.pending_changes.is_empty() {
            "(none)".into()
        } else {
            dash.pending_changes.join(", ")
        }
    ));
    Ok(out)
}
