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
    pub task: String,
    pub changed_files: Vec<String>,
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
                tasks.push(DashboardTask {
                    id: checkpoint.id,
                    agent: checkpoint.agent,
                    status: checkpoint.status,
                    task: checkpoint.task,
                    changed_files: checkpoint.changed_files,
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
            "- {} [{}] {} :: {}\n",
            task.id, task.status, task.agent, task.task
        ));
        if let Ok(events) = load_events(paths, &task.id) {
            out.push_str(&format!("  events: {}\n", events.len()));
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
