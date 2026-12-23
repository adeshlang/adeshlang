//! Glue between ADI and the real Adesh compiler.

use crate::cli::parsing::check_ownership_and_parse_in;
use crate::parsing::hir_lower::ast_to_hir;
use crate::parsing::lexer::Lexer;
use crate::parsing::parser::Parser;
use crate::toolchain::config::RuntimeConfig;
use crate::typesystem::type_system::check_module_in;
use adesh_ai::compiler::CompilerHost;
use adesh_ai::types::{CompilerDiagnostic, CompilerReport};

pub struct AdeshCompilerHost;

impl CompilerHost for AdeshCompilerHost {
    fn diagnose_source(&self, path: Option<&str>, source: &str) -> CompilerReport {
        let mut diagnostics = Vec::new();

        let mut lexer = Lexer::new(source);
        if let Some(file) = path {
            lexer.set_file(file.to_string());
        }
        let (tokens, lex_errors) = lexer.tokenize_recovering();
        for err in lex_errors {
            diagnostics.push(from_lang_error(&err, "lexer"));
        }

        let mut parser = Parser::new(tokens, path.map(|p| p.to_string()));
        let (ast, parse_errors) = parser.parse_program_recovering();
        for err in parse_errors {
            diagnostics.push(from_lang_error(&err, "parser"));
        }

        if let Err(err) = check_module_in(source, path) {
            diagnostics.extend(flatten_lang_error(&err, "typecheck"));
        }

        let config = RuntimeConfig::default();
        if let Err(err) = check_ownership_and_parse_in(source, &config, path) {
            diagnostics.push(CompilerDiagnostic {
                code: None,
                severity: "error".into(),
                message: err,
                file: path.map(|p| p.to_string()),
                start_line: None,
                start_col: None,
                end_line: None,
                end_col: None,
                related: Vec::new(),
                phase: "ownership".into(),
                notes: Vec::new(),
                helps: Vec::new(),
                backend: None,
            });
        }

        let _ = ast;
        let ok = diagnostics.iter().all(|d| d.severity != "error");
        CompilerReport {
            ok,
            summary: if ok {
                "compiler accepted the source".into()
            } else {
                format!("{} compiler diagnostic(s)", diagnostics.len())
            },
            diagnostics,
        }
    }

    fn inspect_ast(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let mut lexer = Lexer::new(source);
        if let Some(file) = path {
            lexer.set_file(file.to_string());
        }
        let tokens = lexer.tokenize().map_err(|e| e.to_string())?;
        let mut parser = Parser::new(tokens, path.map(|p| p.to_string()));
        let ast = parser.parse_program().map_err(|e| e.to_string())?;
        Ok(format!("{ast:#?}"))
    }

    fn inspect_hir(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let mut lexer = Lexer::new(source);
        if let Some(file) = path {
            lexer.set_file(file.to_string());
        }
        let tokens = lexer.tokenize().map_err(|e| e.to_string())?;
        let mut parser = Parser::new(tokens, path.map(|p| p.to_string()));
        let ast = parser.parse_program().map_err(|e| e.to_string())?;
        let hir = ast_to_hir(&ast, false)?;
        Ok(format!("{hir:#?}"))
    }

    fn inspect_mir(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let mut lexer = Lexer::new(source);
        if let Some(file) = path {
            lexer.set_file(file.to_string());
        }
        let tokens = lexer.tokenize().map_err(|e| e.to_string())?;
        let mut parser = Parser::new(tokens, path.map(|p| p.to_string()));
        let ast = parser.parse_program().map_err(|e| e.to_string())?;
        let hir = ast_to_hir(&ast, false)?;
        let mir = crate::ir::mir::lower::lower_hir_to_mir(&hir)?;
        Ok(format!("{mir:#?}"))
    }

    fn inspect_lir(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let hir = parse_hir(path, source)?;
        let lir = crate::backends::lir_lower::hir_to_lir(&hir)?;
        Ok(format!("{lir:#?}"))
    }

    fn inspect_vir(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let hir = parse_hir(path, source)?;
        let mir = crate::ir::mir::lower::lower_hir_to_mir(&hir)?;
        let vir = crate::ir::vir::lower::lower_mir_to_vir(&mir)?;
        Ok(vir.to_string())
    }

    fn inspect_machine(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let hir = parse_hir(path, source)?;
        let target = adesh_object::TargetDescriptor::host();
        let module = crate::backends::native::lower_hir_module(&hir, &target)
            .map_err(|err| format!("{err:?}"))?;
        let mut out = format!(
            "Machine IR module `{}` functions={} imports={} exports={}\n",
            module.name,
            module.functions.len(),
            module.imports.len(),
            module.exports.len()
        );
        for func in &module.functions {
            out.push_str(&format!(
                "fn {} blocks={} vregs={}\n",
                func.name,
                func.blocks.len(),
                func.vreg_count
            ));
        }
        out.push_str(&format!("{module:#?}"));
        Ok(out)
    }

    fn inspect_cfg(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let hir = parse_hir(path, source)?;
        let mir = crate::ir::mir::lower::lower_hir_to_mir(&hir)?;
        Ok(render_mir_cfg(&mir))
    }

    fn analyze_ownership(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let report = self.diagnose_source(path, source);
        let mut out = adesh_ai::intel::explain_report(&report, source);
        out.push_str(&adesh_ai::intel::explain_ownership_from_report(&report));
        let hir = parse_hir(path, source)?;
        match crate::ir::mir::lower::lower_hir_to_mir(&hir) {
            Ok(mir) => {
                out.push_str("MIR ownership graph:\n");
                out.push_str(&format!("{:#?}\n", mir.ownership));
                match crate::ir::mir::BorrowAnalysis::analyze_module(&mir) {
                    Ok(analysis) => {
                        out.push_str("MIR borrow analysis accepted the module.\n");
                        for func in &mir.functions {
                            for (idx, local) in func.locals.iter().enumerate() {
                                let local_id = idx as u32;
                                let name =
                                    local.name.clone().unwrap_or_else(|| format!("_{local_id}"));
                                if analysis.is_moved(&func.name, local_id) {
                                    out.push_str(&format!(
                                        "  {} local {} ({}) was moved\n",
                                        func.name, local_id, name
                                    ));
                                }
                                if analysis.is_borrowed(&func.name, local_id) {
                                    out.push_str(&format!(
                                        "  {} local {} ({}) is borrowed\n",
                                        func.name, local_id, name
                                    ));
                                }
                            }
                            if func.is_async {
                                out.push_str(&format!(
                                    "  {} is async; captured values: {}\n",
                                    func.name,
                                    func.captures.len()
                                ));
                            }
                        }
                    }
                    Err(err) => out.push_str(&format!("MIR borrow analysis: {err}\n")),
                }
            }
            Err(err) => out.push_str(&format!("MIR lowering for ownership analysis: {err}\n")),
        }
        Ok(out)
    }

    fn analyze_async(&self, path: Option<&str>, source: &str) -> Result<String, String> {
        let mut out = String::new();
        match parse_hir(path, source) {
            Ok(hir) => {
                for func in &hir.functions {
                    if func.is_async {
                        out.push_str(&format!("HIR async function `{}`\n", func.name));
                    }
                }
                match crate::ir::mir::lower::lower_hir_to_mir(&hir) {
                    Ok(mir) => {
                        for func in &mir.functions {
                            if func.is_async {
                                out.push_str(&format!(
                                    "MIR async function `{}` blocks={} captures={}\n",
                                    func.name,
                                    func.body.len(),
                                    func.captures.len()
                                ));
                            }
                        }
                    }
                    Err(err) => out.push_str(&format!("MIR lowering: {err}\n")),
                }
            }
            Err(err) => out.push_str(&format!("HIR lowering: {err}\n")),
        }
        if out.is_empty() {
            out.push_str("no async functions were present in HIR/MIR for this source\n");
        }
        let report = self.diagnose_source(path, source);
        out.push_str(&adesh_ai::intel::explain_report(&report, source));
        Ok(out)
    }
}

fn parse_hir(path: Option<&str>, source: &str) -> Result<crate::parsing::hir::HirModule, String> {
    let mut lexer = Lexer::new(source);
    if let Some(file) = path {
        lexer.set_file(file.to_string());
    }
    let tokens = lexer.tokenize().map_err(|e| e.to_string())?;
    let mut parser = Parser::new(tokens, path.map(|p| p.to_string()));
    let ast = parser.parse_program().map_err(|e| e.to_string())?;
    ast_to_hir(&ast, false)
}

fn render_mir_cfg(mir: &crate::ir::mir::MirModule) -> String {
    let mut out = String::new();
    for func in &mir.functions {
        out.push_str(&format!("function {} async={}\n", func.name, func.is_async));
        let mut succs: Vec<Vec<u32>> = vec![Vec::new(); func.body.len()];
        for block in &func.body {
            let edges = terminator_targets(&block.terminator);
            out.push_str(&format!(
                "  bb{} -> [{}] terminator={:?}\n",
                block.id,
                edges
                    .iter()
                    .map(|id| format!("bb{id}"))
                    .collect::<Vec<_>>()
                    .join(", "),
                block.terminator
            ));
            if let Some(slot) = succs.get_mut(block.id as usize) {
                *slot = edges;
            }
        }
        let doms = dominators(&succs);
        for (idx, dom) in doms.iter().enumerate() {
            out.push_str(&format!(
                "  dom(bb{idx}) = {{{}}}\n",
                dom.iter()
                    .map(|id| format!("bb{id}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    out
}

fn terminator_targets(term: &crate::ir::mir::MirTerminator) -> Vec<u32> {
    use crate::ir::mir::MirTerminator::*;
    match term {
        Return(_) | Unreachable => Vec::new(),
        Goto(target) => vec![*target],
        SwitchInt {
            targets, otherwise, ..
        } => {
            let mut out: Vec<u32> = targets.iter().map(|(_, id)| *id).collect();
            out.push(*otherwise);
            out
        }
        Call {
            destination,
            cleanup,
            ..
        } => {
            let mut out = Vec::new();
            if let Some((_, target)) = destination {
                out.push(*target);
            }
            if let Some(target) = cleanup {
                out.push(*target);
            }
            out
        }
        Drop { target, unwind, .. } => {
            let mut out = vec![*target];
            if let Some(unwind) = unwind {
                out.push(*unwind);
            }
            out
        }
    }
}

fn dominators(succs: &[Vec<u32>]) -> Vec<Vec<u32>> {
    let n = succs.len();
    if n == 0 {
        return Vec::new();
    }
    let mut doms: Vec<std::collections::BTreeSet<u32>> = (0..n)
        .map(|i| {
            if i == 0 {
                std::iter::once(0).collect()
            } else {
                (0..n as u32).collect()
            }
        })
        .collect();
    let mut preds = vec![Vec::new(); n];
    for (from, edges) in succs.iter().enumerate() {
        for to in edges {
            if let Some(slot) = preds.get_mut(*to as usize) {
                slot.push(from as u32);
            }
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for node in 1..n {
            let mut next: Option<std::collections::BTreeSet<u32>> = None;
            for pred in &preds[node] {
                let pred_dom = doms[*pred as usize].clone();
                next = Some(match next {
                    Some(current) => current.intersection(&pred_dom).copied().collect(),
                    None => pred_dom,
                });
            }
            let mut set = next.unwrap_or_default();
            set.insert(node as u32);
            if set != doms[node] {
                doms[node] = set;
                changed = true;
            }
        }
    }
    doms.into_iter()
        .map(|set| set.into_iter().collect())
        .collect()
}

fn flatten_lang_error(
    err: &crate::parsing::error::LangError,
    phase: &str,
) -> Vec<CompilerDiagnostic> {
    match &err.kind {
        crate::parsing::error::ErrorKind::Multiple(items) => items
            .iter()
            .flat_map(|item| flatten_lang_error(item, phase))
            .collect(),
        _ => vec![from_lang_error(err, phase)],
    }
}

fn from_lang_error(err: &crate::parsing::error::LangError, phase: &str) -> CompilerDiagnostic {
    CompilerDiagnostic {
        code: err.code.clone(),
        severity: err.severity.label().to_string(),
        message: err.message.clone(),
        file: err.file.clone(),
        start_line: Some(err.line),
        start_col: Some(err.col),
        end_line: Some(err.end_line),
        end_col: Some(err.end_col),
        related: err
            .related
            .iter()
            .map(|r| format!("{}: {}", r.clickable(), r.label))
            .collect(),
        phase: phase.to_string(),
        notes: err.notes.clone(),
        helps: err.hint.clone().into_iter().collect(),
        backend: None,
    }
}

pub fn execute_adi_command(args: &[String]) -> i32 {
    adesh_ai::cli::execute(args, std::sync::Arc::new(AdeshCompilerHost))
}

pub fn adi_configured() -> bool {
    let Ok(paths) = adesh_ai::paths::AdiPaths::discover() else {
        return false;
    };
    let cwd = std::env::current_dir().ok();
    let root = cwd
        .as_ref()
        .map(|p| adesh_ai::paths::discover_project_root(p));
    adesh_ai::config::AiConfig::load(&paths, root.as_deref())
        .map(|c| c.is_configured())
        .unwrap_or(false)
}
