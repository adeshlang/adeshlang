//! Deterministic source-level security heuristics.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityFinding {
    pub severity: String,
    pub kind: String,
    pub message: String,
    pub verified: bool,
}

pub fn scan_source(path: &str, source: &str) -> Vec<SecurityFinding> {
    let mut findings = Vec::new();
    let lower = source.to_ascii_lowercase();
    if crate::redact::contains_secret(source) {
        findings.push(SecurityFinding {
            severity: "high".into(),
            kind: "secret-exposure".into(),
            message: format!("{path} appears to contain a secret"),
            verified: true,
        });
    }
    if lower.contains("../") || lower.contains("..\\") {
        findings.push(SecurityFinding {
            severity: "medium".into(),
            kind: "path-traversal".into(),
            message: format!("{path} contains parent-directory path fragments"),
            verified: false,
        });
    }
    if lower.contains("unsafe") {
        findings.push(SecurityFinding {
            severity: "medium".into(),
            kind: "unsafe".into(),
            message: format!("{path} mentions unsafe operations"),
            verified: false,
        });
    }
    if lower.contains("eval(") || lower.contains("exec(") {
        findings.push(SecurityFinding {
            severity: "high".into(),
            kind: "injection".into(),
            message: format!("{path} may execute dynamic input"),
            verified: false,
        });
    }
    findings
}
