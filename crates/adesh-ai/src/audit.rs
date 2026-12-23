//! Append-only audit log. Secrets are redacted before persistence.

use crate::error::Result;
use crate::paths::AdiPaths;
use crate::redact::redact;
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::io::Write;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub ts: String,
    pub kind: String,
    pub detail: String,
}

pub fn record(paths: &AdiPaths, kind: &str, detail: &str) -> Result<()> {
    paths.ensure()?;
    let event = AuditEvent {
        ts: Utc::now().to_rfc3339(),
        kind: kind.to_string(),
        detail: redact(detail),
    };
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.audit_log)?;
    writeln!(file, "{}", serde_json::to_string(&event)?)?;
    Ok(())
}

pub fn read_all(paths: &AdiPaths) -> Result<Vec<AuditEvent>> {
    if !paths.audit_log.exists() {
        return Ok(Vec::new());
    }
    let text = std::fs::read_to_string(&paths.audit_log)?;
    let mut events = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(event) = serde_json::from_str::<AuditEvent>(line) {
            events.push(event);
        }
    }
    Ok(events)
}
