//! Manager/orchestrator: dependency-aware assignment of specialized agents.

use crate::agent_loop::{self, Checkpoint};
use crate::agent_runtime::{AgentBudgets, AgentIdentity, AgentSession, AgentState, record_event};
use crate::error::{AiError, Result};
use crate::runtime::AdiRuntime;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Subtask {
    pub id: String,
    pub agent: String,
    pub task: String,
    pub depends_on: Vec<String>,
    pub files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrchestrationReport {
    pub task_id: String,
    pub plan: Vec<Subtask>,
    pub results: BTreeMap<String, String>,
    pub conflicts: Vec<String>,
    pub review: String,
    pub status: String,
    pub skipped: Vec<String>,
}

pub fn plan_request(task: &str) -> Vec<Subtask> {
    let lower = task.to_ascii_lowercase();
    let mut plan = vec![
        sub("research", "research", task, &[], &[]),
        sub("architect", "architect", task, &["research"], &[]),
    ];
    if lower.contains("own")
        || lower.contains("memory")
        || lower.contains("borrow")
        || lower.contains("arc")
    {
        plan.push(sub("memory", "memory-safety", task, &["research"], &[]));
    }
    if lower.contains("async") || lower.contains("await") || lower.contains("spawn") {
        plan.push(sub("async", "async", task, &["research"], &[]));
    }
    if lower.contains("compile") || lower.contains("diagnostic") || lower.contains("error") {
        plan.push(sub("compiler", "compiler", task, &["research"], &[]));
    }
    plan.push(sub("coding", "coding", task, &["architect"], &[]));
    plan.push(sub("security", "security", task, &["coding"], &[]));
    plan.push(sub("testing", "testing", task, &["coding"], &[]));
    plan.push(sub(
        "review",
        "reviewer",
        task,
        &["coding", "security", "testing"],
        &[],
    ));
    plan
}

fn sub(id: &str, agent: &str, task: &str, depends: &[&str], files: &[&str]) -> Subtask {
    Subtask {
        id: id.into(),
        agent: agent.into(),
        task: task.into(),
        depends_on: depends.iter().map(|s| s.to_string()).collect(),
        files: files.iter().map(|s| s.to_string()).collect(),
    }
}

pub fn file_conflicts(plan: &[Subtask]) -> Vec<String> {
    let mut owners: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for task in plan {
        for file in &task.files {
            owners
                .entry(file.clone())
                .or_default()
                .push(task.id.clone());
        }
    }
    owners
        .into_iter()
        .filter(|(_, agents)| agents.len() > 1)
        .map(|(file, agents)| format!("{file} claimed by {}", agents.join(", ")))
        .collect()
}

pub fn ready_batches(plan: &[Subtask]) -> Result<Vec<Vec<Subtask>>> {
    let mut remaining: BTreeMap<String, Subtask> =
        plan.iter().cloned().map(|t| (t.id.clone(), t)).collect();
    let mut done = BTreeSet::new();
    let mut batches = Vec::new();
    while !remaining.is_empty() {
        let ready: Vec<Subtask> = remaining
            .values()
            .filter(|task| task.depends_on.iter().all(|dep| done.contains(dep)))
            .cloned()
            .collect();
        if ready.is_empty() {
            return Err(AiError::msg("orchestration plan has a dependency cycle"));
        }
        for task in &ready {
            remaining.remove(&task.id);
            done.insert(task.id.clone());
        }
        batches.push(ready);
    }
    Ok(batches)
}

pub async fn run(
    runtime: &AdiRuntime,
    task: &str,
    assume_yes: bool,
) -> Result<OrchestrationReport> {
    let task_id = uuid::Uuid::new_v4().to_string();
    let plan = plan_request(task);
    let conflicts = file_conflicts(&plan);
    if !conflicts.is_empty() {
        return Ok(OrchestrationReport {
            task_id,
            plan,
            results: BTreeMap::new(),
            conflicts,
            review: "orchestration stopped because multiple agents claimed the same file".into(),
            status: "conflict".into(),
            skipped: vec!["implementation".into()],
        });
    }
    if !assume_yes {
        return Ok(OrchestrationReport {
            task_id,
            plan,
            results: BTreeMap::new(),
            conflicts,
            review: "review the plan, then re-run with --yes".into(),
            status: "approval-required".into(),
            skipped: vec!["agent execution requires --yes".into()],
        });
    }

    let budgets = AgentBudgets::from_config(&runtime.config.budgets);
    let mut manager = AgentSession::new(AgentIdentity::root("manager", &task_id), budgets.clone());
    manager.transition(AgentState::Planning)?;
    record_event(&runtime.paths, &manager.event("plan", task))?;
    manager.transition(AgentState::Executing)?;

    let mut results = BTreeMap::new();
    let mut skipped = Vec::new();
    if !runtime.config.is_configured() {
        skipped.push("model execution skipped because ADI is not configured".into());
        let inspect = crate::codeindex::CodeIndex::open(&runtime.paths)?;
        let _ = inspect.index_tree(&runtime.project_root)?;
        results.insert(
            "research".into(),
            format!("{} indexed hits", inspect.search(task, 8)?.len()),
        );
    } else {
        for batch in ready_batches(&plan)? {
            // Independent research-style tasks can run sequentially here while
            // preserving isolated checkpoints. Parallel file mutation is refused
            // by the conflict detector above.
            for sub in batch {
                let mut child =
                    AgentSession::new(manager.identity.child(&sub.agent), budgets.clone());
                child.ancestors = manager.ancestors.clone();
                child
                    .ancestors
                    .insert(format!("{}:{}", manager.identity.role, task));
                record_event(&runtime.paths, &child.event("assign", &sub.task))?;
                match agent_loop::run_agent(runtime, &sub.agent, &sub.task, assume_yes, None).await
                {
                    Ok(checkpoint) => {
                        results.insert(sub.id, checkpoint.report);
                    }
                    Err(err) => {
                        skipped.push(format!("{} failed: {err}", sub.id));
                        results.insert(sub.id, format!("failed: {err}"));
                    }
                }
            }
        }
    }

    manager.transition(AgentState::Validating)?;
    let review = results
        .get("review")
        .cloned()
        .unwrap_or_else(|| "reviewer stage used collected agent reports".into());
    let status = if skipped.iter().any(|s| s.contains("failed")) {
        manager.transition(AgentState::Failed)?;
        "needs-review"
    } else {
        manager.transition(AgentState::Completed)?;
        "completed"
    };
    record_event(&runtime.paths, &manager.event("complete", status))?;
    Ok(OrchestrationReport {
        task_id,
        plan,
        results,
        conflicts,
        review,
        status: status.into(),
        skipped,
    })
}

pub fn summarize_checkpoint(checkpoint: &Checkpoint) -> String {
    format!(
        "{} {} step={} {}",
        checkpoint.agent, checkpoint.status, checkpoint.step, checkpoint.report
    )
}
