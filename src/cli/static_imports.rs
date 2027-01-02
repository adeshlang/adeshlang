//! Static module linking shared by native JIT, native codegen and WebAssembly.
//!
//! Resolve bindings before backend lowering, rather than teaching each backend
//! that an arbitrary receiver named `math` is a module. Internal symbols have
//! module-unique names; dependencies are retained on demand, including private
//! helpers. Scalar constants are substituted without evaluating language code.
use crate::parsing::ast::{ClassDecl, Expr, ExprKind, Function, Pattern, Stmt, StmtKind};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, PartialEq)]
enum Binding {
    Namespace(usize),
    Symbol(usize, String),
    /// A whole standard module, by its path.
    Standard(String),
    /// One member of a standard module.
    StandardMember(String, String),
}

#[derive(Default)]
struct Module {
    declarations: BTreeMap<String, Stmt>,
    exports: BTreeMap<String, String>,
    imports: HashMap<String, Binding>,
    /// Class whose static methods the interpreter also exposes on this module
    /// (`Env.get`, `Path.basename`, `IO.println`).
    facade_class: Option<String>,
    static_methods: HashMap<String, HashSet<String>>,
}

#[derive(Default)]
struct Linker {
    modules: Vec<Module>,
    paths: HashMap<PathBuf, usize>,
    emitted: HashSet<(usize, String)>,
    constants: HashSet<(usize, String)>,
    declarations: Vec<Stmt>,
    initializers: Vec<Stmt>,
    pending_initializers: Vec<(usize, Stmt)>,
    /// Standard modules that linked code uses, with the members of those that
    /// named imports were checked against.
    standard: BTreeMap<String, Option<BTreeSet<String>>>,
    /// Path.adesh and Env.adesh call `fs.exists` with no import. The
    /// interpreter injects the filesystem namespace into those modules.
    needs_fs: bool,
}

/// Interpreter loads these imports from the shipped `.adesh` class modules.
/// Lowercase `std:path`, `std:io`, and `std:time` stay on the C ABI modules
/// that Phase 19.7 links. `time` / `std:time` are the native time namespace.
fn class_stdlib(path: &str) -> Option<(&'static str, &'static str, &'static str)> {
    let raw = path
        .strip_prefix("std:")
        .or_else(|| path.strip_prefix("std::"))
        .unwrap_or(path);
    // Lowercase `std:` spellings are the Phase 19.7 C ABI modules.
    if path.starts_with("std:") || path.starts_with("std::") {
        return match raw {
            "Path" => Some((
                "Path",
                include_str!("../stdlib/Path.adesh"),
                "Path",
            )),
            "IO" => Some(("IO", include_str!("../stdlib/IO.adesh"), "IO")),
            "Env" => Some(("Env", include_str!("../stdlib/Env.adesh"), "Env")),
            "Time" => Some(("Time", include_str!("../stdlib/Time.adesh"), "Time")),
            "Process" => Some((
                "Process",
                include_str!("../stdlib/Process.adesh"),
                "Process",
            )),
            _ => None,
        };
    }
    match raw {
        "Path" | "path" => Some(("Path", include_str!("../stdlib/Path.adesh"), "Path")),
        "IO" | "io" => Some(("IO", include_str!("../stdlib/IO.adesh"), "IO")),
        "Env" | "env" => Some(("Env", include_str!("../stdlib/Env.adesh"), "Env")),
        "Time" => Some(("Time", include_str!("../stdlib/Time.adesh"), "Time")),
        "Process" | "process" => Some((
            "Process",
            include_str!("../stdlib/Process.adesh"),
            "Process",
        )),
        _ => None,
    }
}

/// The input must already have passed decorator/ownership/RAII checks.
/// Imported files pass the same gates once, before any of their code is used.
pub fn link_ast(ast: Vec<Stmt>, base_dir: &Path) -> Result<Vec<Stmt>, String> {
    if !ast.iter().any(|s| {
        matches!(
            &s.kind,
            StmtKind::Import { .. } | StmtKind::ImportDefault { .. } | StmtKind::ImportNames { .. }
        )
    }) {
        return Ok(ast);
    }
    let mut linker = Linker::default();
    linker.modules.push(Module::default());
    linker.index(0, &ast)?;
    linker.imports(0, &ast, base_dir)?;
    // Resolve initializer bodies only after the entire graph's bindings exist,
    // including back-edges in cyclic graphs.
    for (id, mut stmt) in std::mem::take(&mut linker.pending_initializers) {
        linker.stmt(id, &mut stmt, &mut Vec::new())?;
        linker.initializers.push(stmt);
    }
    let mut root = ast;
    root.retain(|s| match &s.kind {
        StmtKind::Import { path, .. } | StmtKind::ImportDefault { path, .. } => {
            is_virtual_module(path) && class_stdlib(path).is_none()
        }
        // Their uses become members of the whole module.
        StmtKind::ImportNames { .. } => false,
        StmtKind::ExportDefault(_) => false,
        _ => true,
    });
    linker.block(0, &mut root, &mut Vec::new(), false)?;
    let mut result: Vec<Stmt> = linker
        .standard
        .keys()
        .map(|path| Stmt {
            kind: StmtKind::Import {
                path: path.clone(),
                alias: standard_alias(path),
            },
            span: Default::default(),
        })
        .collect();
    result.extend(linker.declarations);
    result.extend(linker.initializers);
    result.extend(root);
    if linker.needs_fs
        && !result.iter().any(|s| {
            matches!(
                &s.kind,
                StmtKind::Import { path, .. } | StmtKind::ImportDefault { path, .. }
                    if path == "fs" || path == "FS" || path == "std:fs"
            )
        })
    {
        result.insert(
            0,
            Stmt {
                kind: StmtKind::Import {
                    path: "fs".to_string(),
                    alias: "fs".to_string(),
                },
                span: Default::default(),
            },
        );
    }
    Ok(result)
}

/// The name that linked code has for a standard module. Nothing in a program can
/// hide it.
fn standard_alias(path: &str) -> String {
    let name = path.strip_prefix("std:").unwrap_or(path);
    format!(
        "__std_{}",
        name.replace(|c: char| !c.is_alphanumeric(), "_")
    )
}

pub(crate) fn is_virtual_module(path: &str) -> bool {
    let path = path.trim();
    path == "std"
        || path.starts_with("std:")
        || path.starts_with("std::")
        || matches!(
            path,
            // Concurrency / collections / SIMD
            "Parallel"
                | "parallel"
                | "Collections"
                | "collections"
                | "Simd"
                | "simd"
                | "thread"
                | "Thread"
                | "concurrency"
                // Filesystem / path / IO / process / env
                | "fs"
                | "FS"
                | "Path"
                | "path"
                | "IO"
                | "io"
                | "Env"
                | "env"
                | "Process"
                | "process"
                // Math / time / random / regex / encoding / JSON
                | "Math"
                | "math"
                | "cmath"
                | "Time"
                | "time"
                | "Random"
                | "random"
                | "Regex"
                | "regex"
                | "Encoding"
                | "encoding"
                | "JSON"
                | "json"
                | "Crypto"
                | "crypto"
                | "Compression"
                | "compression"
                | "String"
                | "string"
                // Networking (also covered by std: prefixes above)
                | "Net"
                | "net"
                | "DNS"
                | "dns"
                | "TLS"
                | "tls"
                | "HTTP"
                | "http"
                | "Http"
                | "WebSocket"
                | "websocket"
                | "URL"
                | "url"
                | "Url"
                | "ATP"
                | "atp"
                | "Atp"
                | "Async"
                | "async"
                | "Sync"
                | "sync"
                | "Channel"
                | "channel"
                | "System"
                | "system"
        )
}

fn is_import(s: &Stmt) -> bool {
    matches!(
        &s.kind,
        StmtKind::Import { .. }
            | StmtKind::ImportDefault { .. }
            | StmtKind::ImportNames { .. }
            | StmtKind::ExportDefault(_)
    )
}

fn declaration(s: &Stmt) -> Option<(&str, bool)> {
    match &s.kind {
        StmtKind::Function(f, export) => Some((&f.name, *export)),
        StmtKind::ExportDefaultFunction(f) => Some((&f.name, false)),
        StmtKind::Class(c, export) => Some((&c.name, *export)),
        StmtKind::ExportDefaultClass(c) => Some((&c.name, false)),
        StmtKind::Let(name, _, _, export, _, _) => Some((name, *export)),
        StmtKind::Struct(d, export) => Some((&d.name, *export)),
        StmtKind::Enum(d, export) => Some((&d.name, *export)),
        StmtKind::TypeAlias(d, export) => Some((&d.name, *export)),
        _ => None,
    }
}

impl Linker {
    fn index(&mut self, id: usize, ast: &[Stmt]) -> Result<(), String> {
        let module = &mut self.modules[id];
        for s in ast {
            if let Some((name, export)) = declaration(s) {
                if module
                    .declarations
                    .insert(name.to_owned(), s.clone())
                    .is_some()
                {
                    return Err(format!("duplicate module declaration '{name}'"));
                }
                if export {
                    module.exports.insert(name.to_owned(), name.to_owned());
                }
            }
            if let StmtKind::Class(c, _) | StmtKind::ExportDefaultClass(c) = &s.kind {
                module.static_methods.insert(
                    c.name.clone(),
                    c.static_methods.iter().map(|m| m.name.clone()).collect(),
                );
            }
            let default = match &s.kind {
                StmtKind::ExportDefaultFunction(f) => Some(&f.name),
                StmtKind::ExportDefaultClass(c) => Some(&c.name),
                StmtKind::ExportDefault(name) => Some(name),
                _ => None,
            };
            if let Some(name) = default {
                if module
                    .exports
                    .insert("default".into(), name.clone())
                    .is_some()
                {
                    return Err("module has multiple default exports".into());
                }
            }
        }
        Ok(())
    }

    fn load_class_stdlib(&mut self, path: &str) -> Result<usize, String> {
        let (key, source, facade) = class_stdlib(path).ok_or_else(|| {
            format!("'{path}' is not a class standard library module")
        })?;
        let file = PathBuf::from(format!("/__adesh_stdlib__/{key}.adesh"));
        if let Some(id) = self.paths.get(&file) {
            return Ok(*id);
        }
        if source.contains("fs.") {
            self.needs_fs = true;
        }
        // The interpreter executes these shipped modules without the user-module
        // type and ownership gates. Those gates reject long-standing `return null`
        // signatures the class stdlibs already run.
        let tokens = crate::parsing::lexer::Lexer::new(source)
            .tokenize()
            .map_err(|e| format!("import '{path}': {e}"))?;
        let mut parser =
            crate::parsing::parser::Parser::new(tokens, Some(file.to_string_lossy().into_owned()));
        let mut ast = parser
            .parse_program()
            .map_err(|e| format!("import '{path}': {e:?}"))?;
        crate::parsing::decorator_compile::execute_compile_time_phases(&mut ast)
            .map_err(|e| format!("import '{path}': {e}"))?;
        let id = self.modules.len();
        self.paths.insert(file.clone(), id);
        self.modules.push(Module {
            facade_class: Some(facade.to_string()),
            ..Module::default()
        });
        self.index(id, &ast)?;
        self.imports(id, &ast, Path::new("/__adesh_stdlib__"))?;
        // The interpreter injects these namespaces into the shipped modules.
        // Path.adesh and Env.adesh call `fs`, and Time.adesh calls `time`,
        // with no import of their own.
        if source.contains("fs.") {
            self.bind_injected_stdlib(id, "fs", "fs")?;
            self.bind_injected_stdlib(id, "FS", "fs")?;
        }
        if key == "Time" {
            self.bind_injected_stdlib(id, "time", "time")?;
        }
        for s in ast {
            match &s.kind {
                StmtKind::Let(name, Some(init), ..) if !potential_scalar_constant(init) => {
                    return Err(format!(
                        "module binding '{name}' requires runtime initialization, which static imports do not yet support"
                    ));
                }
                StmtKind::ShareDeclaration(..)
                | StmtKind::StrongDeclaration(..)
                | StmtKind::WeakDeclaration(..) => {
                    return Err(
                        "managed module-level bindings are not yet supported by static imports"
                            .into(),
                    );
                }
                _ => {}
            }
            if declaration(&s).is_none() && !is_import(&s) {
                self.pending_initializers.push((id, s));
            }
        }
        Ok(id)
    }

    fn load(&mut self, path: &str, base: &Path) -> Result<usize, String> {
        let mut candidate = base.join(path);
        if candidate.extension().is_none() && !candidate.is_file() {
            for extension in ["adesh", "adl"] {
                let probe = candidate.with_extension(extension);
                if probe.is_file() {
                    candidate = probe;
                    break;
                }
            }
        }
        if !candidate.is_file() {
            let std_candidate = Path::new("src/stdlib").join(path);
            if std_candidate.is_file() {
                candidate = std_candidate;
            } else {
                for extension in ["adesh", "adl"] {
                    let probe = std_candidate.with_extension(extension);
                    if probe.is_file() {
                        candidate = probe;
                        break;
                    }
                }
            }
        }
        let file = candidate.canonicalize().map_err(|e| {
            format!(
                "cannot resolve import '{path}' from '{}': {e}",
                base.display()
            )
        })?;
        if let Some(id) = self.paths.get(&file) {
            return Ok(*id);
        }
        let source = std::fs::read_to_string(&file)
            .map_err(|e| format!("cannot read import '{}': {e}", file.display()))?;
        crate::types::type_system::check_module_in(&source, Some(&file.to_string_lossy()))
            .map_err(|e| format!("import '{}': {e}", file.display()))?;
        let (ast, _) = crate::cli::parsing::check_ownership_and_parse_in(
            &source,
            &Default::default(),
            Some(&file.to_string_lossy()),
        )?;
        let id = self.modules.len();
        self.paths.insert(file.clone(), id);
        self.modules.push(Module::default());
        self.index(id, &ast)?;
        self.imports(id, &ast, file.parent().unwrap_or(base))?;
        for s in ast {
            match &s.kind {
                StmtKind::Let(name, Some(init), ..) if !potential_scalar_constant(init) => {
                    return Err(format!(
                        "module binding '{name}' requires runtime initialization, which static imports do not yet support"
                    ));
                }
                StmtKind::ShareDeclaration(..)
                | StmtKind::StrongDeclaration(..)
                | StmtKind::WeakDeclaration(..) => {
                    return Err(
                        "managed module-level bindings are not yet supported by static imports"
                            .into(),
                    );
                }
                _ => {}
            }
            if declaration(&s).is_none() && !is_import(&s) {
                self.pending_initializers.push((id, s));
            }
        }
        Ok(id)
    }

    fn imports(&mut self, id: usize, ast: &[Stmt], base: &Path) -> Result<(), String> {
        for s in ast {
            let mut bindings = Vec::new();
            match &s.kind {
                StmtKind::Import { path, alias } | StmtKind::ImportDefault { path, alias }
                    if class_stdlib(path).is_some() =>
                {
                    let target = self.load_class_stdlib(path)?;
                    bindings.push((alias.clone(), Binding::Namespace(target)));
                }
                StmtKind::ImportNames { path, names } if class_stdlib(path).is_some() => {
                    let target = self.load_class_stdlib(path)?;
                    for name in names {
                        let local = self.export_or_static(target, name)?;
                        bindings.push((name.clone(), Binding::Symbol(target, local)));
                    }
                }
                StmtKind::Import { path, alias } | StmtKind::ImportDefault { path, alias }
                    if is_virtual_module(path) =>
                {
                    // `Math` means the same everywhere. Another name could be
                    // hidden by a variable, and the import of a linked file is
                    // dropped with the rest of it.
                    let module = path.strip_prefix("std:").unwrap_or(path);
                    if id != 0 || alias != module {
                        self.standard.entry(path.clone()).or_default();
                        bindings.push((alias.clone(), Binding::Standard(path.clone())));
                    }
                }
                StmtKind::ImportNames { path, names } if is_virtual_module(path) => {
                    for name in names {
                        bindings.push((name.clone(), self.standard_member(path, name)?));
                    }
                }
                StmtKind::Import { path, alias } => {
                    let target = self.load(path, base)?;
                    bindings.push((alias.clone(), Binding::Namespace(target)));
                }
                StmtKind::ImportDefault { path, alias } => {
                    let target = self.load(path, base)?;
                    let name = self.export(target, "default")?;
                    bindings.push((alias.clone(), Binding::Symbol(target, name)));
                }
                StmtKind::ImportNames { path, names } => {
                    let target = self.load(path, base)?;
                    for name in names {
                        let local = self.export(target, name)?;
                        bindings.push((name.clone(), Binding::Symbol(target, local)));
                    }
                }
                _ => {}
            }
            for (name, binding) in bindings {
                // The same module may be imported twice, and a declaration replaces
                // a whole module of its name, as in the interpreter.
                let declared = self.modules[id].declarations.contains_key(&name);
                let repeated = match &binding {
                    Binding::Standard(_) => declared,
                    Binding::StandardMember(..) => {
                        self.modules[id].imports.get(&name) == Some(&binding)
                    }
                    _ => false,
                };
                if repeated {
                    continue;
                }
                if self.modules[id].declarations.contains_key(&name)
                    || self.modules[id]
                        .imports
                        .insert(name.clone(), binding)
                        .is_some()
                {
                    return Err(format!("duplicate import binding '{name}'"));
                }
            }
        }
        Ok(())
    }

    fn bind_injected_stdlib(&mut self, id: usize, local: &str, path: &str) -> Result<(), String> {
        self.standard.entry(path.to_string()).or_default();
        if self.modules[id].declarations.contains_key(local) {
            return Ok(());
        }
        match self.modules[id].imports.get(local) {
            Some(Binding::Standard(existing)) if existing == path => Ok(()),
            Some(_) => Err(format!(
                "standard library module cannot bind '{local}' over an existing import"
            )),
            None => {
                self.modules[id]
                    .imports
                    .insert(local.to_string(), Binding::Standard(path.to_string()));
                Ok(())
            }
        }
    }

    /// What `import { name } from "path"` binds for a standard module.
    fn standard_member(&mut self, path: &str, name: &str) -> Result<Binding, String> {
        let members = self
            .standard
            .entry(path.to_string())
            .or_default()
            .get_or_insert_with(|| {
                crate::execution::language_catalog::module_members(path).unwrap_or_default()
            });
        // No members means that they are not known here.
        if members.is_empty() || members.contains(name) {
            return Ok(Binding::StandardMember(path.to_string(), name.to_string()));
        }
        let module = path.strip_prefix("std:").unwrap_or(path);
        if name.eq_ignore_ascii_case(module) {
            return Ok(Binding::Standard(path.to_string()));
        }
        Err(format!("module '{path}' has no export named '{name}'"))
    }

    fn export(&self, id: usize, name: &str) -> Result<String, String> {
        self.modules[id]
            .exports
            .get(name)
            .cloned()
            .ok_or_else(|| format!("module does not export '{name}'"))
    }

    /// Named import of a facade static method (`get` from `Env`) binds the class,
    /// and the caller rewrites the use to `Env.get`.
    fn export_or_static(&self, id: usize, name: &str) -> Result<String, String> {
        if let Ok(exported) = self.export(id, name) {
            return Ok(exported);
        }
        if let Some(class) = self.facade_static(id, name) {
            return Ok(class);
        }
        Err(format!("module does not export '{name}'"))
    }

    fn facade_static(&self, id: usize, name: &str) -> Option<String> {
        let class = self.modules[id].facade_class.as_ref()?;
        self.modules[id]
            .static_methods
            .get(class)
            .is_some_and(|methods| methods.contains(name))
            .then(|| class.clone())
    }

    /// Whether the type `name` of module `id` is linked under its own name, which
    /// the program can print. Nothing else in the program may have that name.
    fn keeps_name(&self, id: usize, name: &str, declaration: &Stmt) -> bool {
        let is_type = matches!(
            declaration.kind,
            StmtKind::Class(..) | StmtKind::ExportDefaultClass(_) | StmtKind::Enum(..)
        );
        let means_another = |(module, other): (usize, &Module)| {
            (module != id && other.declarations.contains_key(name))
                || match other.imports.get(name) {
                    Some(Binding::Symbol(target, symbol)) => {
                        (*target, symbol.as_str()) != (id, name)
                    }
                    Some(_) => true,
                    None => false,
                }
        };
        is_type
            && !crate::parsing::user_functions::is_built_in(name)
            && crate::parsing::error_classes::find(name).is_none()
            && !matches!(name, "Option" | "Result")
            && !self.modules.iter().enumerate().any(means_another)
    }

    /// Fails if a variable has the name that an imported type is linked with.
    fn is_visible(linked: &Expr, scopes: &[HashSet<String>]) -> Result<(), String> {
        match &linked.kind {
            ExprKind::Variable(name) if shadowed(name, scopes) => Err(format!(
                "the variable '{name}' hides the imported type of that name; rename the variable"
            )),
            _ => Ok(()),
        }
    }

    fn symbol(
        &mut self,
        id: usize,
        name: &str,
        span: &crate::parsing::ast::Span,
    ) -> Result<Expr, String> {
        let key = (id, name.to_owned());
        let mut stmt = self.modules[id]
            .declarations
            .get(name)
            .cloned()
            .ok_or_else(|| format!("unresolved module symbol '{name}'"))?;
        if let StmtKind::Let(_, init, _, _, is_const, _) = &stmt.kind {
            if !is_const {
                return Err(format!(
                    "native import of mutable module variable '{name}' is not supported"
                ));
            }
            let mut init = init
                .clone()
                .ok_or_else(|| format!("constant '{name}' has no initializer"))?;
            if !self.constants.insert(key.clone()) {
                return Err(format!("cyclic module constant '{name}'"));
            }
            self.expr(id, &mut init, &mut Vec::new())?;
            self.constants.remove(&key);
            if !scalar_constant(&init) {
                return Err(format!(
                    "module constant '{name}' requires runtime initialization, which is not supported by static imports"
                ));
            }
            return Ok(init);
        }
        let linked_name = if self.keeps_name(id, name, &stmt) {
            name.to_string()
        } else {
            format!("__module_{id}_{name}")
        };
        if self.emitted.insert(key) {
            match &mut stmt.kind {
                StmtKind::Function(f, _) | StmtKind::ExportDefaultFunction(f) => {
                    self.function(id, f, &mut Vec::new())?;
                    f.name = linked_name.clone();
                    stmt.kind = StmtKind::Function(f.clone(), false);
                }
                StmtKind::Class(c, _) | StmtKind::ExportDefaultClass(c) => {
                    self.class(id, c, &mut Vec::new())?;
                    c.name = linked_name.clone();
                    stmt.kind = StmtKind::Class(c.clone(), false);
                }
                StmtKind::Struct(d, _) => {
                    d.name = linked_name.clone();
                    for (_, ty) in &mut d.fields {
                        self.ty(id, ty)?;
                    }
                }
                StmtKind::Enum(d, _) => {
                    d.name = linked_name.clone();
                    for (_, ty) in &mut d.variants {
                        if let Some(ty) = ty {
                            self.ty(id, ty)?;
                        }
                    }
                }
                StmtKind::TypeAlias(d, _) => {
                    d.name = linked_name.clone();
                    for (_, _, ty) in &mut d.fields {
                        self.ty(id, ty)?;
                    }
                }
                _ => return Err(format!("unsupported native import declaration '{name}'")),
            }
            self.declarations.push(stmt);
        }
        Ok(Expr {
            kind: ExprKind::Variable(linked_name),
            span: span.clone(),
        })
    }

    fn resolve(
        &mut self,
        id: usize,
        name: &str,
        span: &crate::parsing::ast::Span,
    ) -> Result<Option<Expr>, String> {
        match self.modules[id].imports.get(name).cloned() {
            Some(Binding::Symbol(target, symbol)) => Ok(Some(self.symbol(target, &symbol, span)?)),
            Some(Binding::Standard(path)) => Ok(Some(Expr {
                kind: ExprKind::Variable(standard_alias(&path)),
                span: span.clone(),
            })),
            Some(Binding::StandardMember(path, member)) => Ok(Some(Expr {
                kind: ExprKind::Get(
                    Box::new(Expr {
                        kind: ExprKind::Variable(standard_alias(&path)),
                        span: span.clone(),
                    }),
                    member,
                ),
                span: span.clone(),
            })),
            Some(Binding::Namespace(target)) => {
                // A type annotation `Path` names the facade class of that module.
                if let Some(class) = self.modules[target].facade_class.clone() {
                    Ok(Some(self.symbol(target, &class, span)?))
                } else {
                    Err(format!(
                        "module namespace '{name}' must be accessed through an exported member"
                    ))
                }
            }
            None if id != 0 && self.modules[id].declarations.contains_key(name) => {
                Ok(Some(self.symbol(id, name, span)?))
            }
            None => Ok(None),
        }
    }

    fn ty(&mut self, id: usize, ty: &mut String) -> Result<(), String> {
        let trimmed = ty.trim().to_string();
        if trimmed.ends_with('?') {
            let mut inner = trimmed[..trimmed.len() - 1].to_string();
            self.ty(id, &mut inner)?;
            *ty = format!("{}?", inner);
            return Ok(());
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let inner_str = &trimmed[1..trimmed.len() - 1];
            if let Some((elem, size)) = inner_str.split_once(';') {
                let mut elem_ty = elem.trim().to_string();
                self.ty(id, &mut elem_ty)?;
                *ty = format!("[{}; {}]", elem_ty, size.trim());
            } else {
                let mut elem_ty = inner_str.trim().to_string();
                self.ty(id, &mut elem_ty)?;
                *ty = format!("[{}]", elem_ty);
            }
            return Ok(());
        }
        if let Some(open) = trimmed.find('<') {
            if trimmed.ends_with('>') {
                let base = &trimmed[..open];
                let mut resolved_base = base.trim().to_string();
                if let Some(expr) = self.resolve(id, &resolved_base, &Default::default())? {
                    if let ExprKind::Variable(name) = expr.kind {
                        resolved_base = name;
                    }
                }
                let inner = &trimmed[open + 1..trimmed.len() - 1];
                let mut resolved_args = Vec::new();
                for arg in inner.split(',') {
                    let mut arg_ty = arg.trim().to_string();
                    self.ty(id, &mut arg_ty)?;
                    resolved_args.push(arg_ty);
                }
                *ty = format!("{}<{}>", resolved_base, resolved_args.join(", "));
                return Ok(());
            }
        }
        if let Some(expr) = self.resolve(id, ty, &Default::default())? {
            if let ExprKind::Variable(name) = expr.kind {
                *ty = name;
            }
        }
        Ok(())
    }

    fn function(
        &mut self,
        id: usize,
        f: &mut Function,
        scopes: &mut Vec<HashSet<String>>,
    ) -> Result<(), String> {
        for decorator in &mut f.decorators {
            self.expr(id, decorator, scopes)?;
        }
        scopes.push(f.params.iter().map(|p| p.0.clone()).collect());
        for (_, default, ty) in &mut f.params {
            if let Some(e) = default {
                self.expr(id, e, scopes)?;
            }
            if let Some(ty) = ty {
                self.ty(id, ty)?;
            }
        }
        if let Some(ty) = &mut f.ret_type {
            self.ty(id, ty)?;
        }
        self.block(id, Arc::make_mut(&mut f.body).as_mut_slice(), scopes, true)?;
        scopes.pop();
        Ok(())
    }

    fn class(
        &mut self,
        id: usize,
        c: &mut ClassDecl,
        scopes: &mut Vec<HashSet<String>>,
    ) -> Result<(), String> {
        if let Some(base) = &mut c.extends {
            self.ty(id, base)?;
        }
        for d in &mut c.decorators {
            self.expr(id, d, scopes)?;
        }
        for f in c.methods.iter_mut().chain(c.static_methods.iter_mut()) {
            self.function(id, f, scopes)?;
        }
        for (_, value, decorators) in &mut c.static_properties {
            self.expr(id, value, scopes)?;
            for d in decorators {
                self.expr(id, d, scopes)?;
            }
        }
        for (_, ty, _, decorators, init) in &mut c.fields {
            self.ty(id, ty)?;
            for d in decorators {
                self.expr(id, d, scopes)?;
            }
            if let Some(e) = init {
                self.expr(id, e, scopes)?;
            }
        }
        Ok(())
    }

    fn block(
        &mut self,
        id: usize,
        stmts: &mut [Stmt],
        scopes: &mut Vec<HashSet<String>>,
        local: bool,
    ) -> Result<(), String> {
        if local {
            let mut names = HashSet::new();
            for s in stmts.iter() {
                local_names(s, &mut names);
            }
            scopes.push(names);
        }
        for s in stmts {
            self.stmt(id, s, scopes)?;
        }
        if local {
            scopes.pop();
        }
        Ok(())
    }

    fn stmt(
        &mut self,
        id: usize,
        s: &mut Stmt,
        scopes: &mut Vec<HashSet<String>>,
    ) -> Result<(), String> {
        match &mut s.kind {
            StmtKind::Let(_, init, ty, ..) => {
                if let Some(e) = init {
                    self.expr(id, e, scopes)?;
                }
                if let Some(ty) = ty {
                    self.ty(id, ty)?;
                }
            }
            StmtKind::LetTuple(_, _, init, ..)
            | StmtKind::LetObject(_, init, ..)
            | StmtKind::Return(init) => {
                if let Some(e) = init {
                    self.expr(id, e, scopes)?;
                }
            }
            StmtKind::ShareDeclaration(d, _) => self.expr(id, &mut d.expr, scopes)?,
            StmtKind::StrongDeclaration(d, _) => self.expr(id, &mut d.expr, scopes)?,
            StmtKind::WeakDeclaration(d, _) => self.expr(id, &mut d.expr, scopes)?,
            StmtKind::ExprStmt(e) | StmtKind::Jump(e) => self.expr(id, e, scopes)?,
            StmtKind::Block(body) => self.block(id, body, scopes, true)?,
            StmtKind::Function(f, _) | StmtKind::ExportDefaultFunction(f) => {
                self.function(id, f, scopes)?
            }
            StmtKind::Class(c, _) | StmtKind::ExportDefaultClass(c) => self.class(id, c, scopes)?,
            StmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.expr(id, cond, scopes)?;
                self.stmt(id, then_branch, scopes)?;
                if let Some(s) = else_branch {
                    self.stmt(id, s, scopes)?;
                }
            }
            StmtKind::While { cond, body } => {
                self.expr(id, cond, scopes)?;
                self.stmt(id, body, scopes)?;
            }
            StmtKind::ForIn { name, iter, body } => {
                self.expr(id, iter, scopes)?;
                scopes.push(HashSet::from([name.clone()]));
                self.stmt(id, body, scopes)?;
                scopes.pop();
            }
            StmtKind::TryCatch {
                try_block,
                err_name,
                catch_block,
            } => {
                self.stmt(id, try_block, scopes)?;
                scopes.push(HashSet::from([err_name.clone()]));
                self.stmt(id, catch_block, scopes)?;
                scopes.pop();
            }
            StmtKind::Region { body, .. } | StmtKind::UnsafeBlock(body) | StmtKind::Defer(body) => {
                self.stmt(id, body, scopes)?
            }
            StmtKind::Extend(_, target, _, methods, _) => {
                self.ty(id, target)?;
                for method in methods {
                    self.function(id, method, scopes)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Give the enums that `pattern` names the names that they are linked with.
    fn pattern(
        &mut self,
        id: usize,
        pattern: &mut Pattern,
        scopes: &[HashSet<String>],
    ) -> Result<(), String> {
        match pattern {
            Pattern::EnumVariant(name, parts) => {
                if let Some((owner, variant)) = name.rsplit_once('.')
                    && !shadowed(owner, scopes)
                    && let Some(linked) = self.resolve(id, owner, &Default::default())?
                    && let ExprKind::Variable(linked) = linked.kind
                {
                    *name = format!("{linked}.{variant}");
                }
                for part in parts {
                    self.pattern(id, part, scopes)?;
                }
            }
            Pattern::Or(a, b) => {
                self.pattern(id, a, scopes)?;
                self.pattern(id, b, scopes)?;
            }
            Pattern::Variable(_) | Pattern::Literal(_) | Pattern::Wildcard => {}
        }
        Ok(())
    }

    fn expr(
        &mut self,
        id: usize,
        e: &mut Expr,
        scopes: &mut Vec<HashSet<String>>,
    ) -> Result<(), String> {
        // Resolve namespace members before walking the receiver as a variable.
        if let ExprKind::Get(target, field) = &e.kind {
            if let ExprKind::Variable(alias) = &target.kind {
                if !shadowed(alias, scopes) {
                    if let Some(Binding::Namespace(target_id)) =
                        self.modules[id].imports.get(alias).cloned()
                    {
                        if let Ok(symbol) = self.export(target_id, field) {
                            *e = self.symbol(target_id, &symbol, &e.span)?;
                        } else if let Some(class) = self.facade_static(target_id, field) {
                            let class_expr = self.symbol(target_id, &class, &e.span)?;
                            *e = Expr {
                                kind: ExprKind::Get(Box::new(class_expr), field.clone()),
                                span: e.span.clone(),
                            };
                        } else {
                            return Err(format!("module does not export '{field}'"));
                        }
                        return Self::is_visible(e, scopes);
                    }
                }
            }
        }
        if let ExprKind::Call(target, _, _) = &mut e.kind {
            if let ExprKind::Variable(alias) = &target.kind {
                if !shadowed(alias, scopes) {
                    if let Some(Binding::Namespace(target_id)) =
                        self.modules[id].imports.get(alias).cloned()
                    {
                        let symbol = self.export(target_id, "default")?;
                        **target = self.symbol(target_id, &symbol, &target.span)?;
                    }
                }
            }
        }
        match &mut e.kind {
            ExprKind::Variable(name) => {
                if !shadowed(name, scopes) {
                    if let Some(replacement) = self.resolve(id, name, &e.span)? {
                        Self::is_visible(&replacement, scopes)?;
                        *e = replacement;
                    }
                }
            }
            ExprKind::Assign(name, value) => {
                if !shadowed(name, scopes)
                    && (self.modules[id].imports.contains_key(name)
                        || (id != 0 && self.modules[id].declarations.contains_key(name)))
                {
                    return Err(format!("cannot assign to static module binding '{name}'"));
                }
                self.expr(id, value, scopes)?;
            }
            ExprKind::New(callee, args) => {
                // `new Path(p)` inside Env.adesh names the imported module.
                // The interpreter constructs the facade class of that module.
                if let ExprKind::Variable(alias) = &callee.kind
                    && !shadowed(alias, scopes)
                    && let Some(Binding::Namespace(target_id)) =
                        self.modules[id].imports.get(alias).cloned()
                    && let Some(class) = self.modules[target_id].facade_class.clone()
                {
                    **callee = self.symbol(target_id, &class, &callee.span)?;
                } else {
                    self.expr(id, callee, scopes)?;
                }
                for arg in args {
                    self.expr(id, arg, scopes)?;
                }
            }
            ExprKind::Call(callee, args, _) | ExprKind::OptCall(callee, args, _) => {
                self.expr(id, callee, scopes)?;
                for arg in args {
                    self.expr(id, arg, scopes)?;
                }
            }
            ExprKind::Binary(a, _, b)
            | ExprKind::Logical(a, _, b)
            | ExprKind::AssignOp(a, _, b)
            | ExprKind::Index(a, b)
            | ExprKind::Range(a, b, _) => {
                self.expr(id, a, scopes)?;
                self.expr(id, b, scopes)?;
            }
            ExprKind::Unary(_, a)
            | ExprKind::Grouping(a)
            | ExprKind::Await(a)
            | ExprKind::Spawn(a)
            | ExprKind::Throw(a)
            | ExprKind::Spread(a)
            | ExprKind::NonNull(a)
            | ExprKind::Try(a)
            | ExprKind::Update(_, _, a)
            | ExprKind::Format(a, _)
            | ExprKind::Cast(a, _)
            | ExprKind::Get(a, _)
            | ExprKind::OptGet(a, _)
            | ExprKind::AssignTuple(_, a)
            | ExprKind::AssignObject(_, a) => self.expr(id, a, scopes)?,
            ExprKind::Set(target, _, value) => {
                self.expr(id, target, scopes)?;
                self.expr(id, value, scopes)?;
            }
            ExprKind::Conditional(a, b, c) => {
                self.expr(id, a, scopes)?;
                self.expr(id, b, scopes)?;
                self.expr(id, c, scopes)?;
            }
            ExprKind::Array(elements)
            | ExprKind::Tuple(elements)
            | ExprKind::SetLiteral(elements) => {
                for e in elements {
                    self.expr(id, e, scopes)?;
                }
            }
            ExprKind::Object(fields) => {
                for (_, e) in fields {
                    self.expr(id, e, scopes)?;
                }
            }
            ExprKind::StructLiteral(name, fields) => {
                self.ty(id, name)?;
                for (_, e) in fields {
                    self.expr(id, e, scopes)?;
                }
            }
            ExprKind::Fn(params, body, _) => {
                scopes.push(params.iter().map(|p| p.0.clone()).collect());
                for (_, default, _) in params {
                    if let Some(e) = default {
                        self.expr(id, e, scopes)?;
                    }
                }
                self.block(id, Arc::make_mut(body).as_mut_slice(), scopes, true)?;
                scopes.pop();
            }
            ExprKind::Match(target, arms) => {
                self.expr(id, target, scopes)?;
                for (pattern, value) in arms {
                    self.pattern(id, pattern, scopes)?;
                    let mut names = HashSet::new();
                    pattern_names(pattern, &mut names);
                    scopes.push(names);
                    self.expr(id, value, scopes)?;
                    scopes.pop();
                }
            }
            ExprKind::Literal(_) => {}
        }
        Ok(())
    }
}

fn shadowed(name: &str, scopes: &[HashSet<String>]) -> bool {
    scopes.iter().rev().any(|s| s.contains(name))
}

fn local_names(stmt: &Stmt, names: &mut HashSet<String>) {
    if let Some((name, _)) = declaration(stmt) {
        names.insert(name.to_owned());
    }
    match &stmt.kind {
        StmtKind::LetTuple(items, ..) => names.extend(items.iter().cloned()),
        StmtKind::LetObject(items, ..) => {
            names.extend(
                items
                    .iter()
                    .map(|(key, alias)| alias.as_ref().unwrap_or(key).clone()),
            );
        }
        StmtKind::ShareDeclaration(d, _) => {
            names.insert(d.name.clone());
        }
        StmtKind::StrongDeclaration(d, _) => {
            names.insert(d.name.clone());
        }
        StmtKind::WeakDeclaration(d, _) => {
            names.insert(d.name.clone());
        }
        _ => {}
    }
}

fn pattern_names(pattern: &Pattern, names: &mut HashSet<String>) {
    match pattern {
        Pattern::Variable(name) => {
            names.insert(name.clone());
        }
        Pattern::Or(a, b) => {
            pattern_names(a, names);
            pattern_names(b, names);
        }
        Pattern::EnumVariant(_, args) => {
            for arg in args {
                pattern_names(arg, names);
            }
        }
        _ => {}
    }
}

fn scalar_constant(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Literal(_) => true,
        ExprKind::Grouping(a) | ExprKind::Unary(_, a) | ExprKind::Cast(a, _) => scalar_constant(a),
        ExprKind::Binary(a, _, b) | ExprKind::Logical(a, _, b) => {
            scalar_constant(a) && scalar_constant(b)
        }
        ExprKind::Conditional(a, b, c) => {
            scalar_constant(a) && scalar_constant(b) && scalar_constant(c)
        }
        _ => false,
    }
}

fn potential_scalar_constant(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Variable(_) => true,
        ExprKind::Get(target, _) => matches!(target.kind, ExprKind::Variable(_)),
        ExprKind::Grouping(a) | ExprKind::Unary(_, a) | ExprKind::Cast(a, _) => {
            potential_scalar_constant(a)
        }
        ExprKind::Binary(a, _, b) | ExprKind::Logical(a, _, b) => {
            potential_scalar_constant(a) && potential_scalar_constant(b)
        }
        ExprKind::Conditional(a, b, c) => {
            potential_scalar_constant(a)
                && potential_scalar_constant(b)
                && potential_scalar_constant(c)
        }
        _ => scalar_constant(e),
    }
}
