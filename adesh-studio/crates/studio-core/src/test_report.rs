use crate::{StudioError, StudioResult};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

pub const MAX_TEST_REPORT_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TestStatus {
    Passed,
    Failed,
    Skipped,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct TestCaseResult {
    pub name: String,
    pub status: TestStatus,
    pub duration_ms: Option<f64>,
    pub message: Option<String>,
    pub stack_trace: Option<String>,
    /// Always None unless the upstream report supplies a verified file/line location.
    pub file: Option<String>,
    pub line: Option<u32>,
    /// One entry per backend the runner used.
    pub backends: Vec<TestBackendResult>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct TestBackendResult {
    pub backend: String,
    pub status: TestStatus,
    pub duration_ms: Option<f64>,
    pub message: Option<String>,
}

fn parse_status(raw: &serde_json::Value) -> TestStatus {
    match raw["status"].as_str().unwrap_or("").to_ascii_lowercase().as_str() {
        "pass" | "passed" | "ok" => TestStatus::Passed,
        // A panic or a timeout is a failing test, not an unknown one.
        "fail" | "failed" | "error" | "panic" | "timeout" => TestStatus::Failed,
        "skip" | "skipped" | "ignored" => TestStatus::Skipped,
        _ => TestStatus::Unknown,
    }
}

fn text(raw: &serde_json::Value, key: &str) -> Option<String> {
    raw[key].as_str().filter(|s| !s.is_empty()).map(String::from)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct TestRunReport {
    pub schema_version: Option<String>,
    pub total: u32,
    pub passed: u32,
    pub failed: u32,
    pub skipped: u32,
    pub tests: Vec<TestCaseResult>,
}

impl TestRunReport {
    /// Parses machine-readable JSON emitted by `adesh test --format json`.
    /// Never invents source locations or schema versions when absent upstream.
    pub fn parse_json(raw: &[u8]) -> StudioResult<Self> {
        if raw.len() > MAX_TEST_REPORT_BYTES {
            return Err(StudioError::new("resource_limit", "Test report exceeds the 4 MiB limit."));
        }
        let value: serde_json::Value = serde_json::from_slice(raw)
            .map_err(|_| StudioError::new("invalid_test_report", "Test runner JSON output could not be parsed."))?;
        let schema_version = value.get("schema_version").and_then(|v| v.as_str()).map(String::from);
        let items = value
            .get("tests")
            .and_then(|v| v.as_array())
            .ok_or_else(|| StudioError::new("invalid_test_report", "Test runner JSON is missing the `tests` array."))?;

        let mut tests = Vec::with_capacity(items.len().min(5000));
        let mut passed = 0u32;
        let mut failed = 0u32;
        let mut skipped = 0u32;
        for item in items.iter().take(5000) {
            let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("<unnamed>").to_string();
            let status = parse_status(item);
            match status {
                TestStatus::Passed => passed += 1,
                TestStatus::Failed => failed += 1,
                TestStatus::Skipped => skipped += 1,
                TestStatus::Unknown => {}
            }
            let results = item["backends"].as_object();
            let backends: Vec<TestBackendResult> = results.into_iter().flatten().map(|(backend, result)| TestBackendResult {
                backend: backend.clone(),
                status: parse_status(result),
                duration_ms: result["duration_ms"].as_f64(),
                message: text(result, "message"),
            }).collect();
            // `adesh test` reports time, message and trace per backend only.
            let failing = results.and_then(|all| all.values().find(|r| parse_status(r) == TestStatus::Failed));
            let measured: Vec<f64> = backends.iter().filter_map(|b| b.duration_ms).collect();
            tests.push(TestCaseResult {
                name,
                status,
                duration_ms: item["duration_ms"].as_f64().or_else(|| (!measured.is_empty()).then(|| measured.iter().sum())),
                message: text(item, "message").or_else(|| failing.and_then(|r| text(r, "message"))),
                stack_trace: text(item, "stack_trace").or_else(|| failing.and_then(|r| text(r, "stack_trace"))),
                file: text(item, "file"),
                line: item.get("line").and_then(|v| v.as_u64()).and_then(|n| u32::try_from(n).ok()),
                backends,
            });
        }
        Ok(Self {
            schema_version,
            total: tests.len() as u32,
            passed,
            failed,
            skipped,
            tests,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_adesh_test_json_without_inventing_locations_or_schema() {
        let raw = br#"{
            "tests": [
                {"name": "adds", "status": "passed", "duration_ms": 1.2},
                {"name": "div_zero", "status": "failed", "message": "boom", "stack_trace": "line 4"}
            ]
        }"#;
        let report = TestRunReport::parse_json(raw).unwrap();
        assert_eq!(report.schema_version, None);
        assert_eq!(report.total, 2);
        assert_eq!(report.passed, 1);
        assert_eq!(report.failed, 1);
        assert_eq!(report.tests[1].file, None);
        assert_eq!(report.tests[1].line, None);
        assert_eq!(report.tests[1].message.as_deref(), Some("boom"));
    }

    #[test]
    fn reads_per_backend_results_and_counts_panics_and_timeouts_as_failures() {
        // Shape written by `to_json_report` in src/testing/mod.rs.
        let raw = br#"{"summary": {"total": 3}, "tests": [
            {"name": "ok", "status": "PASS", "backends": {
                "Interpreter": {"status": "PASS", "duration_ms": 2, "message": null, "stack_trace": null},
                "NativeJit": {"status": "PASS", "duration_ms": 3, "message": null, "stack_trace": null}}},
            {"name": "boom", "status": "PANIC", "backends": {
                "Interpreter": {"status": "PASS", "duration_ms": 1, "message": null, "stack_trace": null},
                "NativeJit": {"status": "PANIC", "duration_ms": 1, "message": "index 4", "stack_trace": "at f"}}},
            {"name": "slow", "status": "TIMEOUT", "backends": {}}
        ]}"#;
        let report = TestRunReport::parse_json(raw).unwrap();
        assert_eq!((report.passed, report.failed, report.skipped), (1, 2, 0));
        assert_eq!(report.tests[0].duration_ms, Some(5.0));
        assert_eq!(report.tests[1].message.as_deref(), Some("index 4"));
        assert_eq!(report.tests[1].stack_trace.as_deref(), Some("at f"));
        assert_eq!(report.tests[1].backends[1].status, TestStatus::Failed);
        assert_eq!(report.tests[2].duration_ms, None);
    }

    #[test]
    fn rejects_malformed_or_missing_tests_array() {
        assert!(TestRunReport::parse_json(b"not json").is_err());
        assert!(TestRunReport::parse_json(b"{}").is_err());
    }
}
