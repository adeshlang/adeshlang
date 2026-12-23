//! Compiler host trait. The Adesh CLI implements this with real compiler APIs.

use crate::types::CompilerReport;

pub trait CompilerHost: Send + Sync {
    fn diagnose_source(&self, path: Option<&str>, source: &str) -> CompilerReport;
    fn inspect_ast(&self, path: Option<&str>, source: &str) -> Result<String, String>;
    fn inspect_hir(&self, path: Option<&str>, source: &str) -> Result<String, String>;
    fn inspect_mir(&self, path: Option<&str>, source: &str) -> Result<String, String>;
    fn inspect_lir(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let _ = (path, source);
        Err("LIR inspection is not available on this compiler host".into())
    }
    fn inspect_vir(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let _ = (path, source);
        Err("VIR inspection is not available on this compiler host".into())
    }
    fn inspect_machine(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let _ = (path, source);
        Err("Machine IR inspection is not available on this compiler host".into())
    }
    fn inspect_cfg(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let _ = (path, source);
        Err("CFG inspection is not available on this compiler host".into())
    }
    fn inspect_ssa(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let _ = (path, source);
        Err("SSA inspection is not available on this compiler host".into())
    }
    fn inspect_optimize(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let _ = (path, source);
        Err("optimization inspection is not available on this compiler host".into())
    }
    fn inspect_regalloc(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let _ = (path, source);
        Err("register allocation inspection is not available on this compiler host".into())
    }
    fn inspect_link(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let _ = (path, source);
        Err("linking inspection is not available on this compiler host".into())
    }
    fn analyze_ownership(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let report = self.diagnose_source(path, source);
        Ok(crate::intel::explain_ownership_from_report(&report))
    }
    fn analyze_async(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let _ = path;
        let mut notes = Vec::new();
        for (idx, line) in source.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.contains("async ")
                || trimmed.contains("await ")
                || trimmed.contains("spawn ")
            {
                notes.push(format!("line {}: {trimmed}", idx + 1));
            }
        }
        if notes.is_empty() {
            Ok("no async, await, or spawn constructs were found in this source".into())
        } else {
            Ok(notes.join("\n"))
        }
    }
    fn trace_pipeline(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let mut out = String::from("compiler pipeline trace\n");
        let report = self.diagnose_source(path, source);
        out.push_str(&format!("diagnose: {}\n", report.summary));
        for (stage, result) in [
            ("ast", self.inspect_ast(path, source)),
            ("hir", self.inspect_hir(path, source)),
            ("mir", self.inspect_mir(path, source)),
            ("lir", self.inspect_lir(path, source)),
            ("vir", self.inspect_vir(path, source)),
            ("ssa", self.inspect_ssa(path, source)),
            ("machine", self.inspect_machine(path, source)),
            ("optimize", self.inspect_optimize(path, source)),
            ("regalloc", self.inspect_regalloc(path, source)),
            ("link", self.inspect_link(path, source)),
        ] {
            match result {
                Ok(text) => out.push_str(&format!(
                    "{stage}: produced {} bytes from the current compiler\n",
                    text.len()
                )),
                Err(err) => out.push_str(&format!("{stage}: {err}\n")),
            }
        }
        Ok(out)
    }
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
