//! Where code is: the parser records it while a program is being debugged.

use crate::parsing::ast::{Stmt, StmtKind};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Default)]
struct Map {
    /// The file of each function, by the address of its body.
    functions: HashMap<usize, Arc<str>>,
    /// The lines of each file on which a statement begins.
    lines: HashMap<Arc<str>, BTreeSet<usize>>,
    /// Module ids and the files that they name.
    files: HashMap<String, Option<Arc<str>>>,
}

static MAP: Mutex<Option<Map>> = Mutex::new(None);

fn with<T>(run: impl FnOnce(&mut Map) -> T) -> T {
    let mut map: MutexGuard<'_, _> = MAP.lock().unwrap_or_else(PoisonError::into_inner);
    run(map.get_or_insert_with(Map::default))
}

/// One spelling for each file, which is what a client gets and sends back.
pub fn canonical(path: &str) -> Option<Arc<str>> {
    let path = std::fs::canonicalize(Path::new(path)).ok()?;
    let text = path.is_file().then(|| path.to_string_lossy())?;
    // Windows gives `\\?\C:\…`, which editors do not use.
    Some(Arc::from(text.strip_prefix(r"\\?\").unwrap_or(&text)))
}

/// The file of the module `id`. The modules of the language have none.
pub fn file_of_module(id: &str) -> Option<Arc<str>> {
    with(|map| {
        if let Some(file) = map.files.get(id) {
            return file.clone();
        }
        let file = canonical(id);
        map.files.insert(id.to_string(), file.clone());
        file
    })
}

pub fn file_of_function(body: *const Vec<Stmt>) -> Option<Arc<str>> {
    with(|map| map.functions.get(&(body as usize)).cloned())
}

pub fn lines_of(file: &str) -> Option<BTreeSet<usize>> {
    with(|map| map.lines.get(file).cloned())
}

/// Called by the parser for the body of each function of `module`.
pub fn record_function(module: &str, body: &Arc<Vec<Stmt>>) {
    let Some(file) = file_of_module(module) else {
        return;
    };
    with(|map| {
        map.functions
            .insert(Arc::as_ptr(body) as usize, file.clone());
    });
    for statement in body.iter() {
        record_statement(module, statement);
    }
}

/// Called by the parser for each statement of `module`.
pub fn record_statement(module: &str, statement: &Stmt) {
    if !is_step(&statement.kind) || statement.span.line == 0 {
        return;
    }
    if let Some(file) = file_of_module(module) {
        with(|map| {
            map.lines
                .entry(file)
                .or_default()
                .insert(statement.span.line)
        });
    }
}

/// Whether the program can stop at such a statement. Blocks contain the ones
/// that matter, and most declarations run before the program does.
pub fn is_step(kind: &StmtKind) -> bool {
    !matches!(
        kind,
        StmtKind::Block(_)
            | StmtKind::UnsafeBlock(_)
            | StmtKind::Function(..)
            | StmtKind::ExportDefaultFunction(_)
            | StmtKind::Class(..)
            | StmtKind::ExportDefaultClass(_)
            | StmtKind::ExportDefault(_)
            | StmtKind::Struct(..)
            | StmtKind::Enum(..)
            | StmtKind::Interface(..)
            | StmtKind::TypeAlias(..)
            | StmtKind::Extend(..)
            | StmtKind::Decorator(..)
            | StmtKind::ExternFunction(_)
            | StmtKind::ExternBlock { .. }
            | StmtKind::HeaderImport { .. }
    )
}
