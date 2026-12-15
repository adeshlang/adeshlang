//! Demand-driven, cycle-safe compile-time memory safety verification for imported modules.
//!
//! Instead of blindly checking every declaration in every imported file (which is slow for large
//! libraries) or skipping imported files altogether, this pass builds a reachability graph from
//! the entry AST across all direct, cascading (transitive), and circular imports, and runs
//! compile-time memory safety verification (`check_ownership_on_ast_inner`) only on the
//! declarations and top-level statements that are actually reachable from the program.

use crate::cli::RuntimeConfig;
use crate::execution::runtime_core::interpreter_impl::utilities::resolve_path;
use crate::parsing::ast::{Expr, ExprKind, Function, Stmt, StmtKind};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::cell::Cell;
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

thread_local! {
    static IN_IMPORT_SAFETY: Cell<bool> = const { Cell::new(false) };
}

#[derive(Debug, Clone)]
enum ImportKind {
    /// `import "path" as alias;` or `import alias from "path";`
    Namespace(String),
    /// `import { a, b } from "path";`
    Named(Vec<String>),
}

#[derive(Debug, Clone)]
struct ImportEdge {
    target_path: PathBuf,
    kind: ImportKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ReachableTarget {
    /// Top-level executable statements and top-level variable initializers in the module.
    ModuleInit,
    /// A specific named declaration (function, class, struct, enum, global, etc.).
    Symbol(String),
    /// All exported declarations (fallback when a namespace alias is passed as a value).
    AllExports,
}

struct CachedModule {
    path_str: String,
    ast: Vec<Stmt>,
    imports: Vec<ImportEdge>,
    exports: HashSet<String>,
    /// Symbol name -> indices in `ast` that define or extend it.
    decls: HashMap<String, Vec<usize>>,
    /// Indices in `ast` that execute at module load time.
    init_indices: Vec<usize>,
}

#[derive(Default)]
struct RefSet {
    local_names: HashSet<String>,
    /// `(alias, member)` pairs from `alias.member` / `alias?.member` / `alias.member = ...`.
    qualified: Vec<(String, String)>,
    /// Identifiers used outside the base of a member access (e.g. passed as a value `f(alias)`).
    bare_names: HashSet<String>,
}

/// Verify memory safety of all reachable symbols across direct, cascading, and circular imports.
pub fn verify_imported_modules_memory_safety(
    entry_ast: &[Stmt],
    entry_file: &str,
    config: &RuntimeConfig,
) -> Result<(), String> {
    // Prevent re-entry when we invoke `check_ownership_on_ast_inner` on submodules.
    let already_running = IN_IMPORT_SAFETY.with(|flag| {
        if flag.get() {
            true
        } else {
            flag.set(true);
            false
        }
    });
    if already_running {
        return Ok(());
    }

    struct ResetGuard;
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            IN_IMPORT_SAFETY.with(|flag| flag.set(false));
        }
    }
    let _guard = ResetGuard;

    let entry_imports = extract_imports(entry_ast, entry_file);
    if entry_imports.is_empty() {
        return Ok(());
    }

    let mut module_cache: HashMap<PathBuf, CachedModule> = HashMap::default();
    let mut visited: HashSet<(PathBuf, ReachableTarget)> = HashSet::default();
    let mut used_indices: HashMap<PathBuf, BTreeSet<usize>> = HashMap::default();
    let mut module_order: Vec<PathBuf> = Vec::new();
    let mut worklist: VecDeque<(PathBuf, ReachableTarget)> = VecDeque::new();

    // Seed worklist from references in the entry AST.
    let mut entry_refs = RefSet::default();
    for stmt in entry_ast {
        collect_refs_in_stmt(stmt, &mut entry_refs);
    }
    enqueue_import_refs(&entry_imports, &entry_refs, &mut worklist);

    // Propagate reachability across transitive and circular dependencies.
    while let Some((mod_path, target)) = worklist.pop_front() {
        if !visited.insert((mod_path.clone(), target.clone())) {
            continue;
        }

        if !module_cache.contains_key(&mod_path) {
            let parsed = match load_and_index_module(&mod_path) {
                Ok(m) => m,
                Err(_) => continue,
            };
            module_cache.insert(mod_path.clone(), parsed);
            module_order.push(mod_path.clone());
        }

        let module = &module_cache[&mod_path];
        let mut newly_activated: Vec<usize> = Vec::new();
        let entry_set = used_indices.entry(mod_path.clone()).or_default();

        match &target {
            ReachableTarget::ModuleInit => {
                for &idx in &module.init_indices {
                    if entry_set.insert(idx) {
                        newly_activated.push(idx);
                    }
                }
            }
            ReachableTarget::Symbol(sym) => {
                if let Some(indices) = module.decls.get(sym) {
                    for &idx in indices {
                        if entry_set.insert(idx) {
                            newly_activated.push(idx);
                        }
                    }
                }
            }
            ReachableTarget::AllExports => {
                for sym in &module.exports {
                    if let Some(indices) = module.decls.get(sym) {
                        for &idx in indices {
                            if entry_set.insert(idx) {
                                newly_activated.push(idx);
                            }
                        }
                    }
                }
            }
        }

        if newly_activated.is_empty() {
            continue;
        }

        let mut refs = RefSet::default();
        for idx in newly_activated {
            collect_refs_in_stmt(&module.ast[idx], &mut refs);
        }

        // Propagate to local symbols within the same module.
        for local_name in &refs.local_names {
            if module.decls.contains_key(local_name) {
                worklist.push_back((
                    mod_path.clone(),
                    ReachableTarget::Symbol(local_name.clone()),
                ));
            }
        }

        // Propagate to cascading / circular imports.
        enqueue_import_refs(&module.imports, &refs, &mut worklist);
    }

    // Run compile-time memory safety verification on each reachable module's filtered AST.
    for mod_path in module_order {
        let Some(indices) = used_indices.get(&mod_path) else {
            continue;
        };
        if indices.is_empty() {
            continue;
        }
        let module = &module_cache[&mod_path];
        let filtered_ast: Vec<Stmt> = indices.iter().map(|&i| module.ast[i].clone()).collect();
        crate::cli::parsing::check_ownership_on_ast_with_warnings(
            filtered_ast,
            config,
            Some(&module.path_str),
            None,
            false,
        )?;
    }

    Ok(())
}

fn enqueue_import_refs(
    imports: &[ImportEdge],
    refs: &RefSet,
    worklist: &mut VecDeque<(PathBuf, ReachableTarget)>,
) {
    for imp in imports {
        // Any imported module runs its top-level initialization statements once on load.
        worklist.push_back((imp.target_path.clone(), ReachableTarget::ModuleInit));

        match &imp.kind {
            ImportKind::Namespace(alias) => {
                for (obj, member) in &refs.qualified {
                    if obj == alias {
                        worklist.push_back((
                            imp.target_path.clone(),
                            ReachableTarget::Symbol(member.clone()),
                        ));
                    }
                }
                if refs.bare_names.contains(alias) {
                    worklist.push_back((imp.target_path.clone(), ReachableTarget::AllExports));
                }
            }
            ImportKind::Named(names) => {
                for name in names {
                    if refs.local_names.contains(name) {
                        worklist.push_back((
                            imp.target_path.clone(),
                            ReachableTarget::Symbol(name.clone()),
                        ));
                    }
                }
            }
        }
    }
}

fn resolve_module_path(import_path: &str, current_file: &str) -> Option<PathBuf> {
    // Keep virtual-module classification in sync with the static linker. Bare
    // built-in names such as `Math` and `Parallel` are valid stdlib imports too;
    // treating them as file paths can recursively scan the workspace (including
    // `target/`) while doing ownership validation.
    if crate::cli::static_imports::is_virtual_module(import_path) {
        return None;
    }
    let resolved = resolve_path(import_path, current_file);
    let p = Path::new(&resolved);
    if !p.is_file() {
        return None;
    }
    Some(std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
}

fn extract_imports(ast: &[Stmt], current_file: &str) -> Vec<ImportEdge> {
    let mut edges = Vec::new();
    for stmt in ast {
        match &stmt.kind {
            StmtKind::Import { path, alias } => {
                if let Some(target_path) = resolve_module_path(path, current_file) {
                    edges.push(ImportEdge {
                        target_path,
                        kind: ImportKind::Namespace(alias.clone()),
                    });
                }
            }
            StmtKind::ImportDefault { path, alias } => {
                if let Some(target_path) = resolve_module_path(path, current_file) {
                    edges.push(ImportEdge {
                        target_path,
                        kind: ImportKind::Namespace(alias.clone()),
                    });
                }
            }
            StmtKind::ImportNames { path, names } => {
                if let Some(target_path) = resolve_module_path(path, current_file) {
                    edges.push(ImportEdge {
                        target_path,
                        kind: ImportKind::Named(names.clone()),
                    });
                }
            }
            _ => {}
        }
    }
    edges
}

fn load_and_index_module(path: &Path) -> Result<CachedModule, String> {
    use crate::parsing::lexer::Lexer;
    use crate::parsing::parser::Parser;

    let path_str = path.to_string_lossy().to_string();
    let raw_src = std::fs::read_to_string(path)
        .map_err(|e| format!("failed to read '{}': {}", path_str, e))?;
    let clean_src = crate::cli::directives::strip_compile_directive(&raw_src);

    let mut lexer = Lexer::new(&clean_src);
    lexer.set_file(path_str.clone());
    let tokens = lexer.tokenize().map_err(|e| e.to_string())?;
    let mut parser = Parser::new(tokens, Some(path_str.clone()));
    let ast = parser.parse_program().map_err(|e| e.to_string())?;

    let imports = extract_imports(&ast, &path_str);
    let mut exports: HashSet<String> = HashSet::default();
    let mut decls: HashMap<String, Vec<usize>> = HashMap::default();
    let mut init_indices: Vec<usize> = Vec::new();

    for (idx, stmt) in ast.iter().enumerate() {
        match &stmt.kind {
            StmtKind::Function(f, is_export) => {
                decls.entry(f.name.clone()).or_default().push(idx);
                if *is_export {
                    exports.insert(f.name.clone());
                }
            }
            StmtKind::ExportDefaultFunction(f) => {
                decls.entry(f.name.clone()).or_default().push(idx);
                exports.insert(f.name.clone());
            }
            StmtKind::Class(c, is_export) => {
                decls.entry(c.name.clone()).or_default().push(idx);
                if *is_export {
                    exports.insert(c.name.clone());
                }
            }
            StmtKind::ExportDefaultClass(c) => {
                decls.entry(c.name.clone()).or_default().push(idx);
                exports.insert(c.name.clone());
            }
            StmtKind::Struct(s, is_export) => {
                decls.entry(s.name.clone()).or_default().push(idx);
                if *is_export {
                    exports.insert(s.name.clone());
                }
            }
            StmtKind::Enum(e, is_export) => {
                decls.entry(e.name.clone()).or_default().push(idx);
                if *is_export {
                    exports.insert(e.name.clone());
                }
            }
            StmtKind::Interface(i, is_export) => {
                decls.entry(i.name.clone()).or_default().push(idx);
                if *is_export {
                    exports.insert(i.name.clone());
                }
            }
            StmtKind::TypeAlias(t, is_export) => {
                decls.entry(t.name.clone()).or_default().push(idx);
                if *is_export {
                    exports.insert(t.name.clone());
                }
            }
            StmtKind::Extend(_, target_type, _, _, is_export) => {
                decls.entry(target_type.clone()).or_default().push(idx);
                if *is_export {
                    exports.insert(target_type.clone());
                }
            }
            StmtKind::Let(name, _, _, is_export, _, _)
            | StmtKind::ThreadLocalLet(name, _, _, is_export)
            | StmtKind::AtomicLet(name, _, _, is_export) => {
                decls.entry(name.clone()).or_default().push(idx);
                if *is_export {
                    exports.insert(name.clone());
                }
                init_indices.push(idx);
            }
            StmtKind::LetTuple(names, _, _, is_export, _, _) => {
                for name in names {
                    decls.entry(name.clone()).or_default().push(idx);
                    if *is_export {
                        exports.insert(name.clone());
                    }
                }
                init_indices.push(idx);
            }
            StmtKind::LetObject(pairs, _, is_export, _, _) => {
                for (key, alias) in pairs {
                    let name = alias.as_ref().unwrap_or(key);
                    decls.entry(name.clone()).or_default().push(idx);
                    if *is_export {
                        exports.insert(name.clone());
                    }
                }
                init_indices.push(idx);
            }
            StmtKind::ShareDeclaration(s, is_export) => {
                decls.entry(s.name.clone()).or_default().push(idx);
                if *is_export {
                    exports.insert(s.name.clone());
                }
                init_indices.push(idx);
            }
            StmtKind::StrongDeclaration(s, is_export) => {
                decls.entry(s.name.clone()).or_default().push(idx);
                if *is_export {
                    exports.insert(s.name.clone());
                }
                init_indices.push(idx);
            }
            StmtKind::WeakDeclaration(w, is_export) => {
                decls.entry(w.name.clone()).or_default().push(idx);
                if *is_export {
                    exports.insert(w.name.clone());
                }
                init_indices.push(idx);
            }
            StmtKind::ExportDefault(name) => {
                exports.insert(name.clone());
            }
            StmtKind::Import { .. }
            | StmtKind::ImportDefault { .. }
            | StmtKind::ImportNames { .. }
            | StmtKind::HeaderImport { .. }
            | StmtKind::ExternFunction(_)
            | StmtKind::ExternBlock { .. }
            | StmtKind::Decorator(_, _) => {}
            _ => {
                init_indices.push(idx);
            }
        }
    }

    Ok(CachedModule {
        path_str,
        ast,
        imports,
        exports,
        decls,
        init_indices,
    })
}

fn collect_refs_in_function(f: &Function, refs: &mut RefSet) {
    for (_, default_expr, ty_ann) in &f.params {
        if let Some(e) = default_expr {
            collect_refs_in_expr(e, refs);
        }
        if let Some(ty) = ty_ann {
            refs.local_names.insert(ty.clone());
        }
    }
    if let Some(ret) = &f.ret_type {
        refs.local_names.insert(ret.clone());
    }
    for stmt in f.body.iter() {
        collect_refs_in_stmt(stmt, refs);
    }
}

fn collect_refs_in_stmt(stmt: &Stmt, refs: &mut RefSet) {
    match &stmt.kind {
        StmtKind::ShareDeclaration(s, _) => collect_refs_in_expr(&s.expr, refs),
        StmtKind::StrongDeclaration(s, _) => collect_refs_in_expr(&s.expr, refs),
        StmtKind::WeakDeclaration(w, _) => collect_refs_in_expr(&w.expr, refs),
        StmtKind::Let(_, init, ty, _, _, _)
        | StmtKind::ThreadLocalLet(_, init, ty, _)
        | StmtKind::AtomicLet(_, init, ty, _) => {
            if let Some(e) = init {
                collect_refs_in_expr(e, refs);
            }
            if let Some(t) = ty {
                refs.local_names.insert(t.clone());
            }
        }
        StmtKind::LetTuple(_, tys, init, _, _, _) => {
            if let Some(e) = init {
                collect_refs_in_expr(e, refs);
            }
            if let Some(ts) = tys {
                for t in ts {
                    refs.local_names.insert(t.clone());
                }
            }
        }
        StmtKind::LetObject(_, init, _, _, _) => {
            if let Some(e) = init {
                collect_refs_in_expr(e, refs);
            }
        }
        StmtKind::ExprStmt(e) | StmtKind::Jump(e) => collect_refs_in_expr(e, refs),
        StmtKind::Block(stmts) => {
            for s in stmts {
                collect_refs_in_stmt(s, refs);
            }
        }
        StmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_refs_in_expr(cond, refs);
            collect_refs_in_stmt(then_branch, refs);
            if let Some(eb) = else_branch {
                collect_refs_in_stmt(eb, refs);
            }
        }
        StmtKind::While { cond, body } => {
            collect_refs_in_expr(cond, refs);
            collect_refs_in_stmt(body, refs);
        }
        StmtKind::ForIn { iter, body, .. } => {
            collect_refs_in_expr(iter, refs);
            collect_refs_in_stmt(body, refs);
        }
        StmtKind::Function(f, _) | StmtKind::ExportDefaultFunction(f) => {
            collect_refs_in_function(f, refs);
        }
        StmtKind::Class(c, _) | StmtKind::ExportDefaultClass(c) => {
            if let Some(sup) = &c.extends {
                refs.local_names.insert(sup.clone());
            }
            for (_, ty, _, _, default_expr) in &c.fields {
                if !ty.is_empty() {
                    refs.local_names.insert(ty.clone());
                }
                if let Some(e) = default_expr {
                    collect_refs_in_expr(e, refs);
                }
            }
            for method in &c.methods {
                collect_refs_in_function(method, refs);
            }
        }
        StmtKind::Extend(_, _, _, methods, _) => {
            for method in methods {
                collect_refs_in_function(method, refs);
            }
        }
        StmtKind::Return(Some(e)) => collect_refs_in_expr(e, refs),
        StmtKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_refs_in_stmt(try_block, refs);
            collect_refs_in_stmt(catch_block, refs);
        }
        StmtKind::Region { body, .. } | StmtKind::UnsafeBlock(body) | StmtKind::Defer(body) => {
            collect_refs_in_stmt(body, refs)
        }
        StmtKind::ExportDefault(name) => {
            refs.local_names.insert(name.clone());
        }
        _ => {}
    }
}

fn collect_refs_in_expr(expr: &Expr, refs: &mut RefSet) {
    match &expr.kind {
        ExprKind::Variable(name) => {
            refs.local_names.insert(name.clone());
            refs.bare_names.insert(name.clone());
        }
        ExprKind::Assign(name, val) => {
            refs.local_names.insert(name.clone());
            collect_refs_in_expr(val, refs);
        }
        ExprKind::AssignOp(target, _, val) => {
            collect_refs_in_expr(target, refs);
            collect_refs_in_expr(val, refs);
        }
        ExprKind::AssignTuple(_, val) | ExprKind::AssignObject(_, val) => {
            collect_refs_in_expr(val, refs);
        }
        ExprKind::Unary(_, inner)
        | ExprKind::Grouping(inner)
        | ExprKind::Await(inner)
        | ExprKind::Spawn(inner)
        | ExprKind::Throw(inner)
        | ExprKind::Spread(inner)
        | ExprKind::NonNull(inner)
        | ExprKind::Try(inner)
        | ExprKind::Update(_, _, inner)
        | ExprKind::Format(inner, _) => collect_refs_in_expr(inner, refs),
        ExprKind::Cast(inner, ty) => {
            refs.local_names.insert(ty.clone());
            collect_refs_in_expr(inner, refs);
        }
        ExprKind::Binary(l, _, r)
        | ExprKind::Logical(l, _, r)
        | ExprKind::Range(l, r, _)
        | ExprKind::Index(l, r) => {
            collect_refs_in_expr(l, refs);
            collect_refs_in_expr(r, refs);
        }
        ExprKind::Call(callee, args, _) | ExprKind::OptCall(callee, args, _) => {
            collect_refs_in_expr(callee, refs);
            for arg in args {
                collect_refs_in_expr(arg, refs);
            }
        }
        ExprKind::New(callee, args) => {
            collect_refs_in_expr(callee, refs);
            for arg in args {
                collect_refs_in_expr(arg, refs);
            }
        }
        ExprKind::Array(elems) | ExprKind::Tuple(elems) | ExprKind::SetLiteral(elems) => {
            for e in elems {
                collect_refs_in_expr(e, refs);
            }
        }
        ExprKind::Object(fields) => {
            for (_, v) in fields {
                collect_refs_in_expr(v, refs);
            }
        }
        ExprKind::StructLiteral(name, fields) => {
            refs.local_names.insert(name.clone());
            for (_, v) in fields {
                collect_refs_in_expr(v, refs);
            }
        }
        ExprKind::Get(obj, member) | ExprKind::OptGet(obj, member) => {
            if let ExprKind::Variable(alias) = &obj.kind {
                refs.qualified.push((alias.clone(), member.clone()));
            } else {
                collect_refs_in_expr(obj, refs);
            }
        }
        ExprKind::Set(obj, member, val) => {
            if let ExprKind::Variable(alias) = &obj.kind {
                refs.qualified.push((alias.clone(), member.clone()));
            } else {
                collect_refs_in_expr(obj, refs);
            }
            collect_refs_in_expr(val, refs);
        }
        ExprKind::Fn(params, body, _) => {
            for (_, default_expr, ty) in params {
                if let Some(e) = default_expr {
                    collect_refs_in_expr(e, refs);
                }
                if let Some(t) = ty {
                    refs.local_names.insert(t.clone());
                }
            }
            for s in body.iter() {
                collect_refs_in_stmt(s, refs);
            }
        }
        ExprKind::Conditional(c, t, e) => {
            collect_refs_in_expr(c, refs);
            collect_refs_in_expr(t, refs);
            collect_refs_in_expr(e, refs);
        }
        ExprKind::Match(scrutinee, arms) => {
            collect_refs_in_expr(scrutinee, refs);
            for (_, body) in arms {
                collect_refs_in_expr(body, refs);
            }
        }
        ExprKind::Literal(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_module_path;

    #[test]
    fn builtin_stdlib_imports_are_not_resolved_as_files() {
        for import in [
            "Math",
            "Parallel",
            "Process",
            "Encoding",
            "Crypto",
            "Random",
            "JSON",
            "std:Math",
            "std::Parallel",
            "std",
        ] {
            assert!(
                resolve_module_path(import, "D:/workspace/main.adesh").is_none(),
                "virtual import {import:?} must bypass filesystem search"
            );
        }
    }
}
