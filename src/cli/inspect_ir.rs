//! `adesh inspect-ir`: export one intermediate representation without running the program.
//!
//! `adesh run --dump-*` prints an IR and then executes the source. Editors need
//! the IR of a file they must not execute, so this command returns as soon as
//! the requested stage is serialized. The JSON envelope is the contract in
//! `adesh-studio/docs/COMPILER_LAB_SCHEMA.md`.

use crate::ir::hir::HirModule;
use crate::parsing::ast::{Stmt, StmtKind};
use crate::parsing::cfg_borrow::cfg::{CfgBuilder, ControlFlowGraph};
use serde_json::{Value, json};
use std::path::PathBuf;

pub const SCHEMA_VERSION: &str = "1.0.0";
const STAGES: &str = "ast, hir, cfg, mir, vir, lir, mlir";

const USAGE: &str = "Usage: adesh inspect-ir --stage <ast|hir|cfg|mir|vir|lir|mlir> [--format json|text] <file.adesh>";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Ast,
    Hir,
    Cfg,
    Mir,
    Vir,
    Lir,
    Mlir,
}

impl Stage {
    fn parse(name: &str) -> Result<Self, String> {
        Ok(match name {
            "ast" => Self::Ast,
            "hir" => Self::Hir,
            "cfg" => Self::Cfg,
            "mir" => Self::Mir,
            "vir" => Self::Vir,
            "lir" => Self::Lir,
            "mlir" => Self::Mlir,
            other => {
                return Err(format!(
                    "unsupported IR stage '{other}'; supported stages: {STAGES}"
                ));
            }
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Ast => "ast",
            Self::Hir => "hir",
            Self::Cfg => "cfg",
            Self::Mir => "mir",
            Self::Vir => "vir",
            Self::Lir => "lir",
            Self::Mlir => "mlir",
        }
    }
}

struct Options {
    stage: Stage,
    json: bool,
    file: PathBuf,
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut stage = None;
    let mut json = false;
    let mut file = None;
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| iter.next().cloned())
                .ok_or_else(|| format!("{flag} requires a value"))
        };
        match flag {
            "--stage" => stage = Some(Stage::parse(&value()?)?),
            "--format" => {
                json = match value()?.as_str() {
                    "json" => true,
                    "text" => false,
                    other => return Err(format!("unknown format '{other}'; use json or text")),
                }
            }
            _ if flag.starts_with('-') => return Err(format!("unknown option '{flag}'")),
            _ if file.is_none() => file = Some(PathBuf::from(arg)),
            _ => return Err(format!("unexpected argument '{arg}'")),
        }
    }
    Ok(Options {
        stage: stage.ok_or("--stage is required")?,
        json,
        file: file.ok_or("no input file specified")?,
    })
}

/// Runs the command and exits the process with a failure code on any error.
pub fn execute_inspect_ir(args: &[String]) {
    let options = match parse_options(args) {
        Ok(options) => options,
        Err(message) => fail(&format!("{message}\n{USAGE}")),
    };
    let source = match std::fs::read_to_string(&options.file) {
        Ok(source) => source,
        Err(error) => fail(&format!("cannot read {}: {error}", options.file.display())),
    };
    match export(&source, options.stage) {
        Ok(envelope) if options.json => println!("{envelope}"),
        Ok(envelope) => println!("{}", envelope["text"].as_str().unwrap_or_default()),
        Err(message) => fail(&message),
    }
}

fn fail(message: &str) -> ! {
    eprintln!("Error: {message}");
    std::process::exit(1);
}

fn export(source: &str, stage: Stage) -> Result<Value, String> {
    use crate::parsing::{lexer::Lexer, parser::Parser};

    let body = super::directives::strip_compile_directive(source);
    let tokens = Lexer::new(&body)
        .tokenize()
        .map_err(|error| format!("lexer: {error}"))?;
    let ast = Parser::new(tokens, None)
        .parse_program()
        .map_err(|error| format!("parser: {error}"))?;

    let mut diagnostics = Vec::new();
    let mut cfg = Value::Array(Vec::new());
    let text = if stage == Stage::Ast {
        format!("{ast:#?}")
    } else {
        // Only this file is lowered. Say so instead of presenting a module with
        // unresolved imports as the whole program.
        if ast.iter().any(is_import) {
            diagnostics.push("Imported modules are not linked into this export.".to_string());
        }
        let hir = crate::parsing::hir_lower::ast_to_hir(&ast, false)
            .map_err(|error| format!("HIR lowering: {error}"))?;
        match stage {
            Stage::Cfg => {
                if !hir.statements.is_empty() {
                    diagnostics.push(
                        "Top-level statements have no control-flow graph; only functions do."
                            .to_string(),
                    );
                }
                let graphs: Vec<_> = hir.functions.iter().map(CfgBuilder::build).collect();
                cfg = graphs.iter().map(cfg_json).collect();
                graphs
                    .iter()
                    .map(super::ir_utils::format_cfg_to_string)
                    .collect::<Vec<_>>()
                    .join("\n\n")
            }
            _ => lower(&hir, stage)?,
        }
    };

    Ok(json!({
        "schema_version": SCHEMA_VERSION,
        "compiler_version": env!("CARGO_PKG_VERSION"),
        "target_triple": target_lexicon::Triple::host().to_string(),
        "source_fingerprint": blake3::hash(source.as_bytes()).to_hex().to_string(),
        "stage": stage.name(),
        "completeness": if diagnostics.is_empty() { "complete" } else { "partial" },
        "build_options": [],
        "pass_id": null,
        "text": text,
        "cfg": cfg,
        "diagnostics": diagnostics,
    }))
}

fn lower(hir: &HirModule, stage: Stage) -> Result<String, String> {
    use crate::ir::{mir::MirModule, vir::VirModule};

    match stage {
        Stage::Hir => return Ok(format!("{hir:#?}")),
        Stage::Lir => {
            return crate::backends::lir_lower::hir_to_lir(hir)
                .map(|lir| format!("{lir:#?}"))
                .map_err(|error| format!("LIR lowering: {error}"));
        }
        _ => {}
    }
    let mir = MirModule::from_hir(hir).map_err(|error| format!("MIR lowering: {error}"))?;
    if stage == Stage::Mir {
        return Ok(format!("{mir:#?}"));
    }
    let vir = VirModule::from_mir(&mir).map_err(|error| format!("VIR lowering: {error}"))?;
    if stage == Stage::Vir {
        return Ok(vir.to_string());
    }
    let config = crate::backends::mlir::MlirConfig {
        enable_gpu: false,
        opt_level: 0,
        enable_vector: true,
        target_triple: None,
        ..Default::default()
    };
    crate::backends::mlir::lowering::lower_module(&vir, &config)
        .map_err(|error| format!("MLIR lowering: {error}"))
}

fn is_import(statement: &Stmt) -> bool {
    matches!(
        statement.kind,
        StmtKind::Import { .. } | StmtKind::ImportDefault { .. } | StmtKind::ImportNames { .. }
    )
}

fn cfg_json(graph: &ControlFlowGraph) -> Value {
    let mut variables: Vec<_> = graph.variables.iter().collect();
    variables.sort_by_key(|(name, _)| name.as_str());
    json!({
        "function_name": graph.function_name,
        "entry": graph.entry,
        "exits": graph.exits,
        "blocks": graph.blocks.iter().map(|block| json!({
            "id": block.id,
            "kind": snake_case(&format!("{:?}", block.kind)),
            "label": block.label,
            "predecessors": block.predecessors,
            "successors": block.successors,
            "statement_count": block.statements.len(),
            "statements": block.statements.iter().map(summary).collect::<Vec<_>>(),
            // The builder records no source span for blocks.
            "span": null,
        })).collect::<Vec<_>>(),
        "variables": variables.into_iter().map(|(name, state)| json!({
            "name": name,
            "initial_state": snake_case(&variant_name(state)),
        })).collect::<Vec<_>>(),
    })
}

/// One line of a statement's debug form, bounded so large literals stay readable.
fn summary(statement: &impl std::fmt::Debug) -> String {
    const LIMIT: usize = 160;
    let text = format!("{statement:?}");
    match text.char_indices().nth(LIMIT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

fn variant_name(value: &impl std::fmt::Debug) -> String {
    let text = format!("{value:?}");
    text.split(|c: char| !c.is_alphanumeric())
        .next()
        .unwrap_or_default()
        .to_string()
}

fn snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (index, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() && index > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}
