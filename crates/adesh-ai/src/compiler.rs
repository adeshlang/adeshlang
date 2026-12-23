//! Compiler host trait. The Adesh CLI implements this with real compiler APIs.

use crate::types::CompilerReport;

pub trait CompilerHost: Send + Sync {
    fn diagnose_source(&self, path: Option<&str>, source: &str) -> CompilerReport;
    fn inspect_ast(&self, path: Option<&str>, source: &str) -> Result<String, String>;
    fn inspect_hir(&self, path: Option<&str>, source: &str) -> Result<String, String>;
    fn inspect_mir(&self, path: Option<&str>, source: &str) -> Result<String, String>;
}

/// Deterministic host used by crate tests when the full compiler is unavailable.
pub struct StaticCompilerHost;

impl CompilerHost for StaticCompilerHost {
    fn diagnose_source(&self, path: Option<&str>, source: &str) -> CompilerReport {
        if source.contains("fn ") || source.contains("let ") {
            CompilerReport {
                ok: true,
                diagnostics: Vec::new(),
                summary: "static host: no diagnostics".into(),
            }
        } else {
            CompilerReport {
                ok: false,
                diagnostics: vec![crate::types::CompilerDiagnostic {
                    code: Some("ADTEST".into()),
                    severity: "error".into(),
                    message: "source does not look like Adesh".into(),
                    file: path.map(str::to_string),
                    start_line: Some(1),
                    start_col: Some(1),
                    end_line: Some(1),
                    end_col: Some(1),
                    related: Vec::new(),
                    phase: "parser".into(),
                    notes: Vec::new(),
                    helps: Vec::new(),
                    backend: None,
                }],
                summary: "static host: invalid source".into(),
            }
        }
    }

    fn inspect_ast(&self, _path: Option<&str>, source: &str) -> Result<String, String> {
        Ok(format!("AST preview ({} bytes)", source.len()))
    }

    fn inspect_hir(&self, _path: Option<&str>, source: &str) -> Result<String, String> {
        Ok(format!("HIR preview ({} bytes)", source.len()))
    }

    fn inspect_mir(&self, _path: Option<&str>, source: &str) -> Result<String, String> {
        Ok(format!("MIR preview ({} bytes)", source.len()))
    }
}
