//! `adesh trace`: run a `.adesh` file on the interpreter and emit a detailed
//! step-by-step execution trace + full memory intelligence report as JSON.

use crate::debugger::trace::{self, DEFAULT_MAX_STEPS, HARD_MAX_STEPS};
use crate::execution::runtime_core::{Interpreter, ModuleLoader, set_program_args};
use crate::parsing::{lexer::Lexer, parser::Parser};
use std::path::PathBuf;

const USAGE: &str = "Usage: adesh trace [--format json] [--max-steps <N>] <file.adesh> [-- <args...>]";

struct Options {
    max_steps: usize,
    file: PathBuf,
    program_args: Vec<String>,
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut max_steps = DEFAULT_MAX_STEPS;
    let mut file = None;
    let mut program_args = Vec::new();
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            program_args.extend(iter.cloned());
            break;
        }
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
            "--format" => {
                let fmt = value()?;
                if fmt != "json" {
                    return Err(format!("unsupported format '{fmt}'; use json"));
                }
            }
            "--max-steps" => {
                let raw = value()?;
                let n: usize = raw
                    .parse()
                    .map_err(|_| format!("invalid --max-steps '{raw}'"))?;
                max_steps = n.clamp(10, HARD_MAX_STEPS);
            }
            _ if flag.starts_with('-') => return Err(format!("unknown option '{flag}'")),
            _ if file.is_none() => file = Some(PathBuf::from(arg)),
            _ => program_args.push(arg.clone()),
        }
    }
    Ok(Options {
        max_steps,
        file: file.ok_or("no input file specified")?,
        program_args,
    })
}

pub fn execute_trace(args: &[String]) {
    let options = match parse_options(args) {
        Ok(o) => o,
        Err(msg) => {
            eprintln!("Error: {msg}\n{USAGE}");
            std::process::exit(1);
        }
    };
    let source = match std::fs::read_to_string(&options.file) {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Error: cannot read {}: {err}", options.file.display());
            std::process::exit(1);
        }
    };
    let body = super::directives::strip_compile_directive(&source);
    let file_str = options
        .file
        .canonicalize()
        .unwrap_or_else(|_| options.file.clone())
        .to_string_lossy()
        .to_string();
    let file_clean = file_str.strip_prefix(r"\\?\").unwrap_or(&file_str).to_string();

    let tokens = match Lexer::new(&body).tokenize() {
        Ok(t) => t,
        Err(err) => {
            eprintln!("Error: lexer: {err}");
            std::process::exit(1);
        }
    };
    let program = match Parser::new(tokens, Some(file_clean.clone())).parse_program() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("Error: parser: {err}");
            std::process::exit(1);
        }
    };

    set_program_args(options.program_args, Some(file_clean.clone()));
    let mut interp = Interpreter::new();
    let mut loader = ModuleLoader::new(options.file.parent().unwrap_or(std::path::Path::new(".")));

    trace::begin(file_clean.clone(), &source, options.max_steps);
    let result = interp.run_module_ast(&program, &mut loader, Some(file_clean));
    let stats = interp.get_memory_stats();
    let (exit_code, run_err) = match result {
        Ok(()) => (0, None),
        Err(err) => (1, Some(err)),
    };
    let report = trace::finish(&source, &stats, exit_code, run_err);
    println!("{report}");
}
