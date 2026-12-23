//! Manager/orchestrator: structured planning, shared budgets, and independent review.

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
    #[serde(default)]
    pub objective: String,
    #[serde(default)]
    pub expected_output: String,
    #[serde(default)]
    pub required_tools: Vec<String>,
    #[serde(default)]
    pub risk: String,
    #[serde(default)]
    pub completion_criteria: String,
    #[serde(default)]
    pub validation: String,
    #[serde(default)]
    pub read_only: bool,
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
        sub(
            "research",
            "research",
            task,
            &[],
            true,
            "Inspect the repository and collect evidence",
        ),
        sub(
            "architect",
            "architect",
            task,
            &["research"],
            true,
            "Design the change from the research evidence",
        ),
        sub(
            "compiler",
            "compiler",
            task,
            &["research"],
            true,
            "Inspect compiler diagnostics and IR for the task",
        ),
    ];
    if mentions_memory(&lower) {
        plan.push(sub(
            "memory",
            "memory-safety",
            task,
            &["research"],
            true,
            "Analyze ownership, borrows, and destruction",
        ));
    }
    if mentions_async(&lower) {
        plan.push(sub(
            "async",
            "async",
            task,
            &["research"],
            true,
            "Analyze async scheduling and cancellation",
        ));
    }
    plan.push(sub(
        "coding",
        "coding",
        task,
        &["architect", "compiler"],
        false,
        "Propose implementation changes without writing files directly",
    ));
    plan.push(sub(
        "security",
        "security",
        task,
        &["coding"],
        true,
        "Review the proposed change for security issues",
    ));
    plan.push(sub(
        "testing",
        "testing",
        task,
        &["coding"],
        true,
        "Identify tests and report whether they actually ran",
    ));
    plan.push(sub(
        "review",
        "reviewer",
        task,
        &["coding", "security", "testing"],
        true,
        "Independently review diffs, diagnostics, and test evidence",
    ));
    plan
}

fn mentions_memory(lower: &str) -> bool {
    ["own", "borrow", "lifetime", "arc", "weak", "drop", "move"]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn mentions_async(lower: &str) -> bool {
    ["async", "await", "spawn", "future", "cancel"]
        .iter()
        .any(|needle| lower.contains(needle))
}

fn sub(
    id: &str,
    agent: &str,
    task: &str,
    depends: &[&str],
    read_only: bool,
    objective: &str,
) -> Subtask {
    Subtask {
        id: id.into(),
        agent: agent.into(),
        task: task.into(),
        depends_on: depends.iter().map(|s| s.to_string()).collect(),
        files: Vec::new(),
        objective: objective.into(),
        expected_output: "evidence-backed report".into(),
        required_tools: vec!["read_file".into(), "diagnose".into()],
        risk: if read_only { "low" } else { "medium" }.into(),
        completion_criteria: "report cites files, diagnostics, or an explicit skip reason".into(),
        validation: "reviewer inspects the collected evidence".into(),
        read_only,
    }
}

pub fn validate_plan(plan: &[Subtask]) -> Result<()> {
    let ids: BTreeSet<_> = plan.iter().map(|task| task.id.as_str()).collect();
    if ids.len() != plan.len() {
        return Err(AiError::msg(
            "orchestration plan contains duplicate task ids",
        ));
    }
    for task in plan {
        if task.agent.trim().is_empty() || task.objective.trim().is_empty() {
            return Err(AiError::msg(
                "orchestration task is missing an agent or objective",
            ));
        }
        for dep in &task.depends_on {
            if !ids.contains(dep.as_str()) {
                return Err(AiError::msg(format!(
                    "task `{}` depends on unknown task `{dep}`",
                    task.id
                )));
            }
        }
    }
    ready_batches(plan)?;
    Ok(())
}

pub fn parse_model_plan(raw: &str, fallback_task: &str) -> Result<Vec<Subtask>> {
    let value: serde_json::Value = serde_json::from_str(raw)?;
    let items = value
        .as_array()
        .or_else(|| value.get("tasks").and_then(|v| v.as_array()))
        .ok_or_else(|| AiError::msg("model plan must be a JSON array of tasks"))?;
    let mut plan = Vec::new();
    for item in items {
        let mut task: Subtask = serde_json::from_value(item.clone())?;
        if task.task.trim().is_empty() {
            task.task = fallback_task.to_string();
        }
        plan.push(task);
    }
    validate_plan(&plan)?;
    Ok(plan)
}

pub fn file_conflicts(plan: &[Subtask]) -> Vec<String> {
    let mut owners: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for task in plan {
        if task.read_only {
            continue;
        }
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

pub async fn plan_for(runtime: &AdiRuntime, task: &str) -> Vec<Subtask> {
    if runtime.config.is_configured() {
        let prompt = format!(
            "Return only JSON: {{\"tasks\":[{{\"id\":\"research\",\"agent\":\"research\",\"task\":\"...\",\"depends_on\":[],\"files\":[],\"objective\":\"...\",\"expected_output\":\"...\",\"required_tools\":[\"read_file\"],\"risk\":\"low\",\"completion_criteria\":\"...\",\"validation\":\"...\",\"read_only\":true}}]}} for this engineering request. Use only known agents. Request: {task}"
        );
        if let Ok(response) = runtime
            .complete_with_tools(&prompt, None, Some("manager"), false, None, &[], &[])
            .await
            && let Ok(plan) = parse_model_plan(response.content.trim(), task)
        {
            return plan;
        }
    }
    plan_request(task)
}

pub async fn run(
    runtime: &AdiRuntime,
    task: &str,
    assume_yes: bool,
) -> Result<OrchestrationReport> {
    let task_id = uuid::Uuid::new_v4().to_string();
    let plan = plan_for(runtime, task).await;
    validate_plan(&plan)?;
    let conflicts = file_conflicts(&plan);
    if !conflicts.is_empty() {
        return Ok(OrchestrationReport {
            task_id,
            plan,
            results: BTreeMap::new(),
            conflicts,
            review: "orchestration stopped because multiple writers claimed the same file".into(),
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
    let mut manager = AgentSession::new(AgentIdentity::root("manager", &task_id), budgets);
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
            let parallel = batch.iter().all(|task| task.read_only) && batch.len() > 1;
            if parallel {
                let mut joins = Vec::new();
                for sub in &batch {
                    let child = manager.child_session(manager.identity.child(&sub.agent))?;
                    record_event(&runtime.paths, &child.event("assign", &sub.task))?;
                    let runtime_ref = runtime;
                    let agent = sub.agent.clone();
                    let work = assigned_task(sub, &results);
                    let shared = manager.shared.clone();
                    let parent = manager.identity.id.clone();
                    let depth = child.identity.depth;
                    joins.push(async move {
                        let outcome = agent_loop::run_agent_shared(
                            runtime_ref,
                            &agent,
                            &work,
                            assume_yes,
                            None,
                            shared,
                            Some(parent),
                            depth,
                        )
                        .await;
                        (sub.id.clone(), outcome)
                    });
                }
                for (id, outcome) in futures_util::future::join_all(joins).await {
                    record_outcome(&mut results, &mut skipped, id, outcome);
                }
            } else {
                for sub in batch {
                    let child = manager.child_session(manager.identity.child(&sub.agent))?;
                    record_event(&runtime.paths, &child.event("assign", &sub.task))?;
                    let work = if sub.agent == "reviewer" {
                        reviewer_task(task, &results, &skipped)
                    } else {
                        assigned_task(&sub, &results)
                    };
                    let outcome = agent_loop::run_agent_shared(
                        runtime,
                        &sub.agent,
                        &work,
                        assume_yes,
                        None,
                        manager.shared.clone(),
                        Some(manager.identity.id.clone()),
                        child.identity.depth,
                    )
                    .await;
                    record_outcome(&mut results, &mut skipped, sub.id, outcome);
                }
            }
            manager.check_limits()?;
        }
    }

    manager.transition(AgentState::Validating)?;
    let evidence = reviewer_task(task, &results, &skipped);
    let review = results.get("review").cloned().unwrap_or_else(|| {
        format!("reviewer did not return a report; collected evidence:\n{evidence}")
    });
    let rejected = review.to_ascii_lowercase().contains("reject");
    let status = if skipped.iter().any(|s| s.contains("failed")) || rejected {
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

fn assigned_task(sub: &Subtask, results: &BTreeMap<String, String>) -> String {
    let mut text = format!(
        "Objective: {}\nTask: {}\nExpected output: {}\nCompletion: {}\n",
        sub.objective, sub.task, sub.expected_output, sub.completion_criteria
    );
    if !sub.depends_on.is_empty() {
        text.push_str("Prior evidence:\n");
        for dep in &sub.depends_on {
            if let Some(result) = results.get(dep) {
                text.push_str(&format!("- {dep}: {result}\n"));
            }
        }
    }
    text
}

fn reviewer_task(task: &str, results: &BTreeMap<String, String>, skipped: &[String]) -> String {
    let mut text = format!(
        "Independently review this request. Do not trust earlier agent claims without evidence.\nRequest: {task}\n"
    );
    for (id, result) in results {
        text.push_str(&format!("## {id}\n{result}\n"));
    }
    if !skipped.is_empty() {
        text.push_str("Skipped or failed stages:\n");
        for item in skipped {
            text.push_str(&format!("- {item}\n"));
        }
    }
    text.push_str(
        "Require file paths, diffs, compiler diagnostics, and actual test output. Say reject if evidence is missing.\n",
    );
    text
}

fn record_outcome(
    results: &mut BTreeMap<String, String>,
    skipped: &mut Vec<String>,
    id: String,
    outcome: Result<Checkpoint>,
) {
    match outcome {
        Ok(checkpoint) => {
            results.insert(id, checkpoint.report);
        }
        Err(err) => {
            skipped.push(format!("{id} failed: {err}"));
            results.insert(id, format!("failed: {err}"));
        }
    }
}

pub fn summarize_checkpoint(checkpoint: &Checkpoint) -> String {
    format!(
        "{} {} step={} {}",
        checkpoint.agent, checkpoint.status, checkpoint.step, checkpoint.report
    )
}
