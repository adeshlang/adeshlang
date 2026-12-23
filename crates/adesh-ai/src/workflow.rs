//! Controlled engineering workflow: plan, inspect, implement, compile, test, review, report.

use crate::agent_loop::{self, Checkpoint};
use crate::codeindex::CodeIndex;
use crate::error::Result;
use crate::intel;
use crate::runtime::AdiRuntime;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EngineeringReport {
    pub plan: Vec<String>,
    pub inspected: Vec<String>,
    pub changed_files: Vec<String>,
    pub compile: String,
    pub tests: String,
    pub review: String,
    pub status: String,
}

pub async fn run_engineering_workflow(
    runtime: &AdiRuntime,
    task: &str,
    assume_yes: bool,
) -> Result<EngineeringReport> {
    let plan = plan_task(runtime, task)?;
    let inspected = inspect_repo(runtime, task)?;
    if !assume_yes {
        return Ok(EngineeringReport {
            plan,
            inspected,
            changed_files: Vec::new(),
            compile: "not run; approval required".into(),
            tests: "not run; approval required".into(),
            review: "review the plan, then re-run with --yes".into(),
            status: "approval-required".into(),
        });
    }
    let checkpoint = if runtime.config.is_configured() {
        agent_loop::run_agent(runtime, "coding", task, assume_yes, None).await?
    } else {
        Checkpoint {
            id: "offline".into(),
            status: "completed".into(),
            agent: "coding".into(),
            task: task.to_string(),
            step: 0,
            messages: Vec::new(),
            changed_files: Vec::new(),
            report: "ADI is not configured; the workflow stopped after planning and inspection."
                .into(),
        }
    };
    let compile = compile_changed(runtime, &checkpoint.changed_files)?;
    let tests = "No automatic test runner is invoked unless the operator names a test command. Compiler diagnostics are the default gate.".into();
    let review = checkpoint.report.clone();
    let status = if compile.contains("compiler accepted") || checkpoint.changed_files.is_empty() {
        "completed"
    } else {
        "needs-review"
    };
    Ok(EngineeringReport {
        plan,
        inspected,
        changed_files: checkpoint.changed_files,
        compile,
        tests,
        review,
        status: status.into(),
    })
}

fn plan_task(runtime: &AdiRuntime, task: &str) -> Result<Vec<String>> {
    let index = CodeIndex::open(&runtime.paths)?;
    let _ = index.index_tree(&runtime.project_root)?;
    let mut plan = vec![
        format!("task: {task}"),
        "inspect repository symbols and compiler diagnostics".into(),
        "propose the smallest change that the compiler can re-check".into(),
        "do not modify files without --yes".into(),
    ];
    for hit in index.search(task, 5)? {
        plan.push(format!(
            "related symbol: {} {} {}:{}",
            hit.kind, hit.name, hit.path, hit.line
        ));
    }
    Ok(plan)
}

fn inspect_repo(runtime: &AdiRuntime, task: &str) -> Result<Vec<String>> {
    let index = CodeIndex::open(&runtime.paths)?;
    let mut notes = Vec::new();
    for hit in index.search(task, 8)? {
        notes.push(format!("{}:{} {}", hit.path, hit.line, hit.signature));
    }
    if notes.is_empty() {
        notes.push("no indexed symbols matched the task text".into());
    }
    Ok(notes)
}

fn compile_changed(runtime: &AdiRuntime, files: &[String]) -> Result<String> {
    if files.is_empty() {
        return Ok("no files were modified".into());
    }
    let mut out = String::new();
    for file in files {
        let path = runtime.project_root.join(file);
        if path.extension().and_then(|e| e.to_str()) == Some("adesh") {
            out.push_str(&intel::explain_file(&runtime.compiler, &path)?);
        }
    }
    Ok(out)
}
