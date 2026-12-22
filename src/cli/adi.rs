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
