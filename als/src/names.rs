//! Names that nothing in reach declares, and assignments to constants.
//!
//! The runtime reports these only when the line runs. Scopes are followed the
//! way the runtime has them: every block is one. Order within a scope is
//! ignored, because functions may use what is declared after them, and a plain
//! assignment counts as a declaration, because the runtime accepts it as one.

use crate::catalog::catalog;
use adeshlang::parsing::ast::{Expr, ExprKind, Function, Pattern, Span, Stmt, StmtKind, TokenKind};
use std::collections::HashSet;

pub enum NameProblem {
    Undefined,
    ConstantAssigned,
}

pub struct NameFinding {
    pub problem: NameProblem,
    pub name: String,
    pub line: usize,
    pub col: usize,
}

type Params = [(String, Option<Expr>, Option<String>)];

#[derive(Default)]
struct Scope {
    names: HashSet<String>,
    constants: HashSet<String>,
}

#[derive(Default)]
struct Walker {
    scopes: Vec<Scope>,
    found: Vec<NameFinding>,
}

/// Returns nothing for a file whose names cannot all be known from here: one
/// with a C header import.
pub fn check_names(stmts: &[Stmt]) -> Vec<NameFinding> {
    if stmts
        .iter()
        .any(|s| matches!(s.kind, StmtKind::HeaderImport { .. }))
    {
        return Vec::new();
    }
    let mut walker = Walker::default();
    let mut assigned = HashSet::new();
    crate::type_utils::visit_exprs_in_stmts(stmts, &mut |expr| match &expr.kind {
        ExprKind::Assign(name, _) => {
            assigned.insert(name.clone());
        }
        ExprKind::AssignOp(target, TokenKind::Equal, _) => {
            if let ExprKind::Variable(name) = &target.kind {
                assigned.insert(name.clone());
            }
        }
        ExprKind::AssignTuple(names, _) => assigned.extend(names.iter().cloned()),
        ExprKind::AssignObject(pairs, _) => {
            assigned.extend(
                pairs
                    .iter()
                    .map(|(k, alias)| alias.as_ref().unwrap_or(k).clone()),
            );
        }
        _ => {}
    });
    walker.scopes.push(Scope {
        names: assigned,
        ..Scope::default()
    });
    walker.block(stmts);
    walker.found
}

fn declare(stmt: &Stmt, names: &mut HashSet<String>) {
    match &stmt.kind {
        StmtKind::Let(name, ..)
        | StmtKind::ThreadLocalLet(name, ..)
        | StmtKind::AtomicLet(name, ..)
        | StmtKind::Region {
            name: Some(name), ..
        } => {
            names.insert(name.clone());
        }
        StmtKind::LetTuple(all, ..) => names.extend(all.iter().cloned()),
        StmtKind::LetObject(pairs, ..) => {
            names.extend(
                pairs
                    .iter()
                    .map(|(k, alias)| alias.as_ref().unwrap_or(k).clone()),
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
        StmtKind::TypeAlias(d, _) => {
            names.insert(d.name.clone());
        }
        StmtKind::Function(f, _) | StmtKind::ExportDefaultFunction(f) => {
            names.insert(f.name.clone());
        }
        StmtKind::Class(c, _) | StmtKind::ExportDefaultClass(c) => {
            names.insert(c.name.clone());
        }
        StmtKind::Struct(d, _) => {
            names.insert(d.name.clone());
        }
        StmtKind::Enum(d, _) => {
            names.insert(d.name.clone());
        }
        StmtKind::Interface(d, _) => {
            names.insert(d.name.clone());
        }
        StmtKind::Decorator(d, _) => {
            names.insert(d.name.clone());
        }
        StmtKind::ExternFunction(d) => {
            names.insert(d.name.clone());
        }
        StmtKind::ExternBlock { functions, .. } => {
            names.extend(functions.iter().map(|d| d.name.clone()));
        }
        StmtKind::Import { alias, .. } | StmtKind::ImportDefault { alias, .. } => {
            names.insert(alias.clone());
        }
        StmtKind::ImportNames { names: all, .. } => names.extend(all.iter().cloned()),
        _ => {}
    }
}

fn bind_pattern(pattern: &Pattern, names: &mut HashSet<String>) {
    match pattern {
        Pattern::Variable(name) => {
            names.insert(name.clone());
        }
        Pattern::Or(a, b) => {
            bind_pattern(a, names);
            bind_pattern(b, names);
        }
        Pattern::EnumVariant(_, inner) => inner.iter().for_each(|p| bind_pattern(p, names)),
        Pattern::Literal(_) | Pattern::Wildcard => {}
    }
}

impl Walker {
    fn scoped(&mut self, names: HashSet<String>, body: impl FnOnce(&mut Self)) {
        self.scopes.push(Scope {
            names,
            ..Scope::default()
        });
        body(self);
        self.scopes.pop();
    }

    fn name(&mut self, name: &str, span: &Span) {
        let known = matches!(name, "this" | "self" | "super" | "_")
            // Names the parser makes up while it rewrites an expression.
            || name.starts_with("__")
            || self.scopes.iter().any(|scope| scope.names.contains(name))
            || catalog().globals.contains_key(name)
            || catalog().keywords.iter().any(|keyword| keyword == name);
        if !known {
            self.found.push(NameFinding {
                problem: NameProblem::Undefined,
                name: name.to_string(),
                line: span.line,
                col: span.col,
            });
        }
    }

    fn assigned(&mut self, name: &str, span: &Span) {
        let nearest = self.scopes.iter().rev().find(|s| s.names.contains(name));
        if nearest.is_some_and(|scope| scope.constants.contains(name)) {
            self.found.push(NameFinding {
                problem: NameProblem::ConstantAssigned,
                name: name.to_string(),
                line: span.line,
                col: span.col,
            });
        }
    }

    fn block(&mut self, stmts: &[Stmt]) {
        let mut names = HashSet::new();
        stmts.iter().for_each(|stmt| declare(stmt, &mut names));
        let constants = stmts
            .iter()
            .filter_map(|stmt| match &stmt.kind {
                StmtKind::Let(name, _, _, _, constant, readonly) if *constant || *readonly => {
                    Some(name.clone())
                }
                _ => None,
            })
            .collect();
        self.scoped(names, |w| {
            w.scopes.last_mut().expect("just pushed").constants = constants;
            stmts.iter().for_each(|stmt| w.stmt(stmt));
        });
    }

    fn callable(&mut self, params: &Params, body: &[Stmt]) {
        let names = params
            .iter()
            .map(|(name, ..)| name.trim_start_matches("...").to_string())
            .collect();
        self.scoped(names, |w| {
            for default in params.iter().filter_map(|(_, default, _)| default.as_ref()) {
                w.expr(default);
            }
            w.block(body);
        });
    }

    fn function(&mut self, f: &Function) {
        self.exprs(&f.decorators);
        self.callable(&f.params, &f.body);
    }

    fn exprs<'a>(&mut self, exprs: impl IntoIterator<Item = &'a Expr>) {
        exprs.into_iter().for_each(|expr| self.expr(expr));
    }

    fn stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let(_, init, ..)
            | StmtKind::LetTuple(_, _, init, ..)
            | StmtKind::LetObject(_, init, ..)
            | StmtKind::ThreadLocalLet(_, init, ..)
            | StmtKind::AtomicLet(_, init, ..) => self.exprs(init),
            StmtKind::ShareDeclaration(d, _) => self.expr(&d.expr),
            StmtKind::StrongDeclaration(d, _) => self.expr(&d.expr),
            StmtKind::WeakDeclaration(d, _) => self.expr(&d.expr),
            StmtKind::TypeAlias(d, _) => self.exprs(d.defaults.iter().map(|(_, e)| e)),
            StmtKind::ExprStmt(e) | StmtKind::Jump(e) => self.expr(e),
            StmtKind::Return(value) => self.exprs(value),
            StmtKind::Block(stmts) => self.block(stmts),
            StmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.expr(cond);
                self.body(then_branch);
                if let Some(otherwise) = else_branch {
                    self.body(otherwise);
                }
            }
            StmtKind::While { cond, body } => {
                self.expr(cond);
                self.body(body);
            }
            StmtKind::ForIn { name, iter, body } => {
                self.expr(iter);
                // `for (k, v in map)` keeps both names in one string.
                let names = name
                    .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect();
                self.scoped(names, |w| w.body(body));
            }
            StmtKind::TryCatch {
                try_block,
                err_name,
                catch_block,
            } => {
                self.body(try_block);
                self.scoped(HashSet::from([err_name.clone()]), |w| w.body(catch_block));
            }
            StmtKind::Region { body, .. } | StmtKind::UnsafeBlock(body) | StmtKind::Defer(body) => {
                self.body(body)
            }
            StmtKind::Function(f, _) | StmtKind::ExportDefaultFunction(f) => self.function(f),
            StmtKind::Extend(_, _, _, methods, _) => {
                methods.iter().for_each(|f| self.function(f));
            }
            StmtKind::Class(c, _) | StmtKind::ExportDefaultClass(c) => {
                self.exprs(&c.decorators);
                for (_, value, decorators) in &c.static_properties {
                    self.expr(value);
                    self.exprs(decorators);
                }
                for (_, _, _, decorators, default) in &c.fields {
                    self.exprs(decorators);
                    self.exprs(default);
                }
                for method in c.methods.iter().chain(&c.static_methods) {
                    self.function(method);
                }
            }
            StmtKind::Struct(d, _) => self.exprs(&d.decorators),
            StmtKind::Enum(d, _) => self.exprs(&d.decorators),
            StmtKind::Interface(d, _) => self.exprs(&d.decorators),
            // A decorator's phases see names the runtime supplies, such as
            // `target` and `args`, which are not recorded anywhere.
            StmtKind::Decorator(..)
            | StmtKind::Break
            | StmtKind::Continue
            | StmtKind::ExportDefault(_)
            | StmtKind::Import { .. }
            | StmtKind::ImportDefault { .. }
            | StmtKind::ImportNames { .. }
            | StmtKind::HeaderImport { .. }
            | StmtKind::ExternFunction(_)
            | StmtKind::ExternBlock { .. } => {}
        }
    }

    /// A branch or loop body, which is a scope even without braces.
    fn body(&mut self, stmt: &Stmt) {
        self.block(std::slice::from_ref(stmt));
    }

    fn expr(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Literal(_) => {}
            ExprKind::Variable(name) => self.name(name, &expr.span),
            ExprKind::StructLiteral(name, fields) => {
                self.name(name, &expr.span);
                self.exprs(fields.iter().map(|(_, value)| value));
            }
            ExprKind::Object(fields) => self.exprs(fields.iter().map(|(_, value)| value)),
            ExprKind::Fn(params, body, _) => self.callable(params, body),
            ExprKind::Match(subject, arms) => {
                self.expr(subject);
                for (pattern, value) in arms {
                    let mut names = HashSet::new();
                    bind_pattern(pattern, &mut names);
                    self.scoped(names, |w| w.expr(value));
                }
            }
            ExprKind::Assign(name, e) => {
                self.assigned(name, &expr.span);
                self.expr(e);
            }
            ExprKind::Update(_, _, e) => {
                if let ExprKind::Variable(name) = &e.kind {
                    self.assigned(name, &e.span);
                }
                self.expr(e);
            }
            ExprKind::AssignTuple(_, e)
            | ExprKind::AssignObject(_, e)
            | ExprKind::Unary(_, e)
            | ExprKind::Grouping(e)
            | ExprKind::Get(e, _)
            | ExprKind::OptGet(e, _)
            | ExprKind::Await(e)
            | ExprKind::Spawn(e)
            | ExprKind::Throw(e)
            | ExprKind::Spread(e)
            | ExprKind::NonNull(e)
            | ExprKind::Try(e)
            | ExprKind::Format(e, _)
            | ExprKind::Cast(e, _) => self.expr(e),
            ExprKind::AssignOp(a, _, b) => {
                if let ExprKind::Variable(name) = &a.kind {
                    self.assigned(name, &a.span);
                }
                self.expr(a);
                self.expr(b);
            }
            ExprKind::Binary(a, _, b)
            | ExprKind::Logical(a, _, b)
            | ExprKind::Set(a, _, b)
            | ExprKind::Range(a, b, _)
            | ExprKind::Index(a, b) => {
                self.expr(a);
                self.expr(b);
            }
            ExprKind::Conditional(a, b, c) => self.exprs([&**a, &**b, &**c]),
            ExprKind::Call(callee, args, _)
            | ExprKind::OptCall(callee, args, _)
            | ExprKind::New(callee, args) => {
                self.expr(callee);
                self.exprs(args);
            }
            ExprKind::Array(all) | ExprKind::Tuple(all) | ExprKind::SetLiteral(all) => {
                self.exprs(all);
            }
        }
    }
}
