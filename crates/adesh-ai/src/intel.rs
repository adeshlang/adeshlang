//! Compiler-grounded AdeshLang explanations. Diagnostics come from CompilerHost.

use crate::compiler::CompilerHost;
use crate::error::{AiError, Result};
use crate::knowledge;
use std::path::Path;
use std::sync::Arc;

pub fn explain_file(compiler: &Arc<dyn CompilerHost>, path: &Path) -> Result<String> {
    let source = std::fs::read_to_string(path)?;
    let report = compiler.diagnose_source(Some(&path.display().to_string()), &source);
    Ok(explain_report(&report, &source))
}

pub fn explain_report(report: &crate::types::CompilerReport, source: &str) -> String {
    let mut out = String::new();
    out.push_str("compiler fact:\n");
    out.push_str(&format!("compiler result: {}\n", report.summary));
    if report.ok {
        out.push_str("The compiler accepted this source. ADI does not add extra language rules.\n");
        return out;
    }
    for diag in &report.diagnostics {
        out.push_str(&format!(
            "- [{}:{}] {}\n",
            diag.phase, diag.severity, diag.message
        ));
        if let (Some(line), Some(col)) = (diag.start_line, diag.start_col) {
            out.push_str(&format!("  location: {line}:{col}\n"));
            if let Some(src_line) = source.lines().nth(line.saturating_sub(1)) {
                out.push_str(&format!("  source: {}\n", src_line.trim()));
            }
        }
        out.push_str(&format!(
            "  explanation (not a compiler diagnostic): {}\n",
            phase_note(&diag.phase, &diag.message)
        ));
        for help in &diag.helps {
            out.push_str(&format!("  help: {help}\n"));
        }
    }
    out
}

pub fn explain_ownership(compiler: &Arc<dyn CompilerHost>, path: &Path) -> Result<String> {
    let source = std::fs::read_to_string(path)?;
    let report = compiler.diagnose_source(Some(&path.display().to_string()), &source);
    let mut out = explain_report(&report, &source);
    out.push_str("\nOwnership analysis uses the compiler memory-safety gate. ");
    out.push_str("Relevant diagnostics are those whose phase is `ownership` or whose message mentions ownership, borrow, move, share, unique, or weak.\n");
    out.push_str(&explain_ownership_from_report(&report));
    Ok(out)
}

pub fn explain_ownership_from_report(report: &crate::types::CompilerReport) -> String {
    let hits: Vec<_> = report
        .diagnostics
        .iter()
        .filter(|d| {
            let msg = d.message.to_ascii_lowercase();
            d.phase == "ownership"
                || msg.contains("own")
                || msg.contains("borrow")
                || msg.contains("move")
                || msg.contains("share")
                || msg.contains("weak")
        })
        .collect();
    if hits.is_empty() {
        "No ownership-related compiler diagnostics were reported for this file.\n".into()
    } else {
        format!(
            "{} ownership-related compiler diagnostic(s) were reported.\n",
            hits.len()
        )
    }
}

pub fn inspect_ir(compiler: &Arc<dyn CompilerHost>, path: &Path, stage: &str) -> Result<String> {
    let source = std::fs::read_to_string(path)?;
    let rendered = match stage {
        "ast" => compiler.inspect_ast(Some(&path.display().to_string()), &source),
        "hir" => compiler.inspect_hir(Some(&path.display().to_string()), &source),
        "mir" => compiler.inspect_mir(Some(&path.display().to_string()), &source),
        "lir" => compiler.inspect_lir(Some(&path.display().to_string()), &source),
        "vir" => compiler.inspect_vir(Some(&path.display().to_string()), &source),
        "ssa" => compiler.inspect_ssa(Some(&path.display().to_string()), &source),
        "machine" | "mir-machine" => {
            compiler.inspect_machine(Some(&path.display().to_string()), &source)
        }
        "cfg" => compiler.inspect_cfg(Some(&path.display().to_string()), &source),
        "optimize" => compiler.inspect_optimize(Some(&path.display().to_string()), &source),
        "regalloc" => compiler.inspect_regalloc(Some(&path.display().to_string()), &source),
        "link" => compiler.inspect_link(Some(&path.display().to_string()), &source),
        "trace" => compiler.trace_pipeline(Some(&path.display().to_string()), &source),
        other => {
            return Err(AiError::msg(format!(
                "unknown IR stage `{other}`; use ast, hir, mir, lir, vir, ssa, machine, cfg, optimize, regalloc, link, or trace"
            )));
        }
    }
    .map_err(AiError::msg)?;
    Ok(format!(
        "compiler fact: IR stage `{stage}` from the current compiler:\n{}",
        clip(&rendered, 8_000)
    ))
}

pub fn backend_notes(project_root: &Path) -> String {
    let mut out = String::from(
        "Active backends documented by the toolchain: Interpreter (default), Native JIT (`njit`), AOT, and WASM. Feature coverage is not identical across backends. Legacy `--bytecode` / `--vm` flags were removed.\n",
    );
    let notes = project_root.join(".agents/runtime/backends.md");
    if let Ok(text) = std::fs::read_to_string(&notes) {
        out.push_str("\nRepository note:\n");
        out.push_str(&text);
    } else if let Some(bundled) = knowledge::bundled_agents_dir() {
        let path = bundled.join("runtime/backends.md");
        if let Ok(text) = std::fs::read_to_string(path) {
            out.push_str("\nBundled note:\n");
            out.push_str(&text);
        }
    }
    out
}

pub fn scan_memory_patterns(source: &str) -> Vec<String> {
    let mut findings = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.contains("unsafe") {
            findings.push(format!(
                "line {}: `unsafe` appears; the compiler remains the authority on whether this is accepted",
                idx + 1
            ));
        }
        if trimmed.contains("share ") || trimmed.contains("Share(") || trimmed.contains("Arc(") {
            findings.push(format!(
                "line {}: shared ownership construct; check compiler diagnostics for lifetime and aliasing rules",
                idx + 1
            ));
        }
        if trimmed.contains("weak ") || trimmed.contains("Weak(") {
            findings.push(format!(
                "line {}: weak reference construct; validity depends on the compiler safety gate",
                idx + 1
            ));
        }
    }
    findings
}

fn phase_note(phase: &str, message: &str) -> &'static str {
    let lower = message.to_ascii_lowercase();
    if phase == "lexer" {
        "The lexer rejected a token. Fix the source text; ADI does not invent tokens."
    } else if phase == "parser" {
        "The parser could not build an AST from this source. Compare with working examples and compiler syntax."
    } else if phase == "typecheck" {
        "The type checker rejected this program. Use the diagnostic message as the source of truth."
    } else if phase == "ownership" || lower.contains("borrow") || lower.contains("own") {
        "The memory-safety gate reported an ownership or borrow problem. Re-run `adesh check` after any edit."
    } else {
        "This diagnostic was produced by the current compiler host."
    }
}

fn clip(text: &str, max: usize) -> String {
    if text.len() <= max {
        text.to_string()
    } else {
        format!("{}…", crate::agent_runtime::clip_utf8(text, max))
    }
}
