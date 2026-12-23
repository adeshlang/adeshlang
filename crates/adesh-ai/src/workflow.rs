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
    #[serde(default)]
    pub stages: Vec<String>,
    #[serde(default)]
    pub skipped: Vec<String>,
    #[serde(default)]
    pub security: String,
    #[serde(default)]
    pub performance: String,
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
            stages: vec![
                "REQUIREMENT ANALYSIS".into(),
                "ARCHITECTURE PLANNING".into(),
            ],
            skipped: vec![
                "IMPLEMENT skipped: approval required".into(),
                "COMPILATION skipped: approval required".into(),
                "TEST EXECUTION skipped: approval required".into(),
                "SECURITY REVIEW skipped: approval required".into(),
                "CODE REVIEW skipped: approval required".into(),
            ],
            security: "not run; approval required".into(),
            performance: "not run; approval required".into(),
        });
    }
    let mut stages = vec![
        "REQUIREMENT ANALYSIS".into(),
        "ARCHITECTURE PLANNING".into(),
        "TASK DECOMPOSITION".into(),
        "REPOSITORY RESEARCH".into(),
    ];
    let mut skipped = Vec::new();
    let checkpoint = if runtime.config.is_configured() {
        stages.push("AGENT ASSIGNMENT".into());
        stages.push("IMPLEMENTATION".into());
        agent_loop::run_agent(runtime, "coding", task, assume_yes, None).await?
    } else {
        skipped.push("IMPLEMENTATION skipped: ADI is not configured".into());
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
            state: "COMPLETED".into(),
            tool_calls: 0,
            parent_id: None,
            version: 2,
            session_id: "offline".into(),
            pending_approvals: Vec::new(),
            executed_calls: Vec::new(),
            checksum: String::new(),
        }
    };
    stages.push("FILE CHANGE VALIDATION".into());
    if checkpoint.changed_files.is_empty() {
        skipped.push(
            "no files were modified; write operations stay on the approved change/apply path"
                .into(),
        );
    }
    stages.push("COMPILATION".into());
    let compile = compile_changed(runtime, &checkpoint.changed_files)?;
    stages.push("TEST EXECUTION".into());
    let tests = match approved_test_command(task) {
        Some(command) => crate::tools::execute_tool(
            &crate::tools::ToolContext {
                paths: &runtime.paths,
                project_root: &runtime.project_root,
                compiler: runtime.compiler.clone(),
                assume_yes: true,
                allowed_tools: &["run_tests".into()],
            },
            &crate::types::ToolCall {
                id: "tests".into(),
                name: "run_tests".into(),
                arguments: serde_json::json!({"command": command}).to_string(),
            },
        )
        .map(|result| result.output)
        .unwrap_or_else(|err| format!("test command failed: {err}")),
        None => {
            skipped.push(
                "TEST EXECUTION skipped: the operator did not name an approved test command".into(),
            );
            "No automatic test runner is invoked unless the operator names a test command. Compiler diagnostics are the default gate.".into()
        }
    };
    stages.push("SECURITY REVIEW".into());
    let security = security_review(runtime);
    stages.push("CODE REVIEW".into());
    let review = if runtime.config.is_configured() {
        match agent_loop::run_agent(runtime, "reviewer", task, assume_yes, None).await {
            Ok(reviewed) => reviewed.report,
            Err(err) => {
                skipped.push(format!("CODE REVIEW skipped: {err}"));
                checkpoint.report.clone()
            }
        }
    } else {
        skipped.push("CODE REVIEW skipped: ADI is not configured".into());
        checkpoint.report.clone()
    };
    stages.push("PERFORMANCE REVIEW".into());
    let performance = crate::intel::backend_notes(&runtime.project_root);
    stages.push("FINAL REPORT".into());
    let status = if !skipped.is_empty() && compile.contains("compiler rejected") {
        "needs-review"
    } else if compile.contains("compiler accepted") || checkpoint.changed_files.is_empty() {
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
        stages,
        skipped,
        security,
        performance,
    })
}

fn security_review(runtime: &AdiRuntime) -> String {
    let mut findings = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&runtime.project_root) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("adesh") {
                continue;
            }
            if let Ok(source) = std::fs::read_to_string(&path) {
                let display = path.display().to_string();
                findings.extend(crate::security::scan_source(&display, &source));
                let report = runtime.compiler.diagnose_source(Some(&display), &source);
                if !report.ok {
                    findings.push(crate::security::SecurityFinding {
                        severity: "error".into(),
                        kind: "compiler".into(),
                        message: format!("{display}: {}", report.summary),
                        verified: true,
                    });
                }
            }
        }
    }
    if findings.is_empty() {
        "security scan reported no findings in top-level .adesh files".into()
    } else {
        findings
            .into_iter()
            .map(|f| format!("[{}] {} {}", f.severity, f.kind, f.message))
            .collect::<Vec<_>>()
            .join("\n")
    }
}

fn approved_test_command(task: &str) -> Option<String> {
    for token in ["adesh test", "adesh check", "cargo test", "cargo check"] {
        if task.contains(token) {
            return Some(token.to_string());
        }
    }
    None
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
