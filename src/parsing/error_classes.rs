//! The classes of errors that every program has.
//!
//! They are written in the language itself, so an error is an instance like any
//! other on every engine. The interpreter runs this source when it starts;
//! compiled programs get the classes that they use.

use crate::parsing::ast::{Stmt, StmtKind};
use crate::parsing::hir::HirModule;
use std::sync::OnceLock;

/// `Error(text)` without `new` makes an instance of this class.
pub const CALLED: &str = "UserError";

const SOURCE: &str = r#"
class Error {
    message: string;
    name: string;
    constructor(message = "Error") {
        this.message = str(message);
        this.name = "Error";
    }
}
class UserError extends Error { constructor(message = "Error") { super(message); } }
class LexicalError extends Error { constructor(message = "LexicalError") { super(message); this.name = "LexicalError"; } }
class ParseError extends Error { constructor(message = "ParseError") { super(message); this.name = "ParseError"; } }
class RuntimeError extends Error { constructor(message = "RuntimeError") { super(message); this.name = "RuntimeError"; } }
class TypeError extends Error { constructor(message = "TypeError") { super(message); this.name = "TypeError"; } }
class IoError extends Error { constructor(message = "IoError") { super(message); this.name = "IoError"; } }
"#;

/// The declarations of the classes, each after the class that it extends.
pub fn declarations() -> &'static [Stmt] {
    static DECLARATIONS: OnceLock<Vec<Stmt>> = OnceLock::new();
    DECLARATIONS.get_or_init(|| {
        let tokens = crate::parsing::lexer::Lexer::new(SOURCE).tokenize();
        let tokens = tokens.expect("the source is constant");
        let program = crate::parsing::parser::Parser::new(tokens, None).parse_program();
        program.expect("the source is constant")
    })
}

fn name(declaration: &Stmt) -> &str {
    match &declaration.kind {
        StmtKind::Class(class, _) => &class.name,
        _ => unreachable!("the source has only classes"),
    }
}

/// The class with this name, which has to be used as it is written here.
pub fn find(class: &str) -> Option<&'static str> {
    declarations().iter().map(name).find(|name| *name == class)
}

/// The declarations that `module` needs, and turn calls of `Error` into `new`.
pub(super) fn take_used(module: &mut HirModule) -> Result<Vec<&'static Stmt>, String> {
    let used = super::user_functions::use_error_classes(module)?;
    let is_used = |class: &str| used.contains(class) || (class == "Error" && !used.is_empty());
    let all = declarations().iter();
    Ok(all
        .filter(|declaration| is_used(name(declaration)))
        .collect())
}
