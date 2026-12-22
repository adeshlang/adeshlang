//! Structured ADI runtime logs. Secrets are redacted before persistence.

use crate::error::Result;
use crate::paths::AdiPaths;
use crate::redact::redact;
use chrono::Utc;
use serde::Serialize;
use std::io::Write;

#[derive(Debug, Serialize)]
pub struct LogEvent<'a> {
    pub ts: String,
    pub level: &'a str,
    pub event: &'a str,
    pub detail: String,
}

pub fn log(paths: &AdiPaths, level: &str, event: &str, detail: &str) -> Result<()> {
    paths.ensure()?;
    let record = LogEvent {
        ts: Utc::now().to_rfc3339(),
        level,
        event,
        detail: redact(detail),
    };
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.runtime_log)?;
    writeln!(file, "{}", serde_json::to_string(&record)?)?;
    Ok(())
}
