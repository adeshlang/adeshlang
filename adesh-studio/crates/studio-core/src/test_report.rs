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
            let raw_status = item.get("status").and_then(|v| v.as_str()).unwrap_or("").to_ascii_lowercase();
            let status = match raw_status.as_str() {
                "pass" | "passed" | "ok" => { passed += 1; TestStatus::Passed }
                "fail" | "failed" | "error" => { failed += 1; TestStatus::Failed }
                "skip" | "skipped" | "ignored" => { skipped += 1; TestStatus::Skipped }
                _ => TestStatus::Unknown,
            };
            tests.push(TestCaseResult {
                name,
                status,
                duration_ms: item.get("duration_ms").and_then(|v| v.as_f64()),
                message: item.get("message").and_then(|v| v.as_str()).map(String::from),
                stack_trace: item.get("stack_trace").and_then(|v| v.as_str()).map(String::from),
                file: item.get("file").and_then(|v| v.as_str()).map(String::from),
                line: item.get("line").and_then(|v| v.as_u64()).and_then(|n| u32::try_from(n).ok()),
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
    fn rejects_malformed_or_missing_tests_array() {
        assert!(TestRunReport::parse_json(b"not json").is_err());
        assert!(TestRunReport::parse_json(b"{}").is_err());
    }
}
