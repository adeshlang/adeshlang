//! Gives a function its own copy of a struct argument that it changes or passes
//! on.
//!
//! A struct is a value: what a function does to its parameter must not reach
//! the caller. Compiled code passes the caller's handle, so a function that
//! could change the struct, or let it live on under another name, begins with
//! `p = copy(p)`. A parameter without a type may hold a struct as well; anything
//! else comes back from the copy as it is.
//!
//! What the pass does not know counts as a change. Reading a field, comparing,
//! and passing the parameter to another function do not: that one copies it.

use super::scalar_structs::{Part, each_operand, each_part, is_opaque, mentioned, mentioned_in};
use crate::parsing::hir::{HirClass, HirExpr, HirModule, HirStmt, HirType};
use std::collections::HashSet;
use std::sync::Arc;

/// The function that the pass calls. No program can declare this name.
pub(crate) const COPY: &str = "struct.copy";

/// The argument of a call that this pass made.
pub(crate) fn copied_argument<'a>(callee: &HirExpr, args: &'a [HirExpr]) -> Option<&'a HirExpr> {
    matches!(callee, HirExpr::LoadVar(name) if name == COPY)
        .then(|| args.first())
        .flatten()
}

type Param = (String, Option<HirType>, Option<HirExpr>);

/// `module` with the copies, or `None` if it has no structs.
pub(crate) fn copy_changed_structs(module: &HirModule) -> Option<HirModule> {
    if module.structs.is_empty() {
        return None;
    }
    let mut result = module.clone();
    let types = Types {
        structs: module.structs.iter().map(|s| s.name.clone()).collect(),
        classes: (module.classes.iter().map(|c| c.name.clone()))
            .chain(module.enums.iter().map(|e| e.name.clone()))
            .collect(),
    };
    for function in &mut result.functions {
        types.function(&function.params, &mut function.body);
    }
    for class in &mut result.classes {
        types.class(class);
    }
    for stmt in &mut result.statements {
        types.inside(stmt);
    }
    Some(result)
}

struct Types {
    structs: HashSet<String>,
    /// Types that are certainly no structs.
    classes: HashSet<String>,
}

impl Types {
    fn may_be_struct(&self, ty: Option<&HirType>) -> bool {
        match ty {
            None | Some(HirType::Any) => true,
            Some(HirType::Class(name) | HirType::Instance(name)) => {
                self.structs.contains(name) || !(self.classes.contains(name) || name.contains('*'))
            }
            _ => false,
        }
    }

    fn class(&self, class: &mut HirClass) {
        for method in class.methods.iter_mut().chain(&mut class.static_methods) {
            let params = method.params.iter().map(|(name, ty)| (name, ty.as_ref()));
            self.body(params, &mut method.body);
        }
    }

    fn function(&self, params: &[Param], body: &mut Arc<Vec<HirStmt>>) {
        let params = params.iter().map(|(name, ty, _)| (name, ty.as_ref()));
        self.body(params, body);
    }

    fn body<'a>(
        &self,
        params: impl Iterator<Item = (&'a String, Option<&'a HirType>)>,
        body: &mut Arc<Vec<HirStmt>>,
    ) {
        let candidates: Vec<_> = params
            .filter(|(name, ty)| {
                !matches!(name.as_str(), "this" | "self")
                    && !name.starts_with("...")
                    && self.may_be_struct(*ty)
            })
            .map(|(name, _)| name)
            .collect();
        let stmts = Arc::make_mut(body);
        let mut changed = HashSet::new();
        if !candidates.is_empty() {
            for stmt in &mut *stmts {
                changes(stmt, &mut changed);
            }
        }
        stmts.iter_mut().for_each(|stmt| self.inside(stmt));
        let copies = candidates
            .into_iter()
            .filter(|name| changed.contains(*name))
            .map(|name| HirStmt::Assign {
                target: HirExpr::LoadVar(name.clone()),
                value: HirExpr::Call(
                    Box::new(HirExpr::LoadVar(COPY.to_string())),
                    vec![HirExpr::LoadVar(name.clone())],
                    Vec::new(),
                ),
                is_move: false,
            });
        stmts.splice(0..0, copies);
    }

    /// The functions that are declared inside of `stmt`.
    fn inside(&self, stmt: &mut HirStmt) {
        match stmt {
            HirStmt::FunctionDef { params, body, .. } => self.function(params, body),
            HirStmt::ClassDef(class) => self.class(class),
            HirStmt::Extend { methods, .. } => {
                for method in methods {
                    self.function(&method.params, &mut method.body);
                }
            }
            stmt if is_opaque(stmt) => {}
            stmt => each_part(stmt, &mut |part| match part {
                Part::Stmt(stmt) => self.inside(stmt),
                Part::Expr(expr) => self.inside_expr(expr),
            }),
        }
    }

    fn inside_expr(&self, expr: &mut HirExpr) {
        if let HirExpr::Lambda(params, body, _) = expr {
            self.body(params.iter().map(|(name, ty)| (name, ty.as_ref())), body);
        }
        each_operand(expr, &mut |operand| self.inside_expr(operand));
    }
}

/// Collect the variables that `stmt` changes, or whose value it gives a second
/// name.
fn changes(stmt: &mut HirStmt, found: &mut HashSet<String>) {
    match stmt {
        stmt if is_opaque(stmt) => mentioned(stmt, found),
        HirStmt::Assign { target, value, .. } => {
            place(target, found);
            uses(value, found);
        }
        stmt => each_part(stmt, &mut |part| match part {
            Part::Stmt(stmt) => changes(stmt, found),
            Part::Expr(expr) => uses(expr, found),
        }),
    }
}

/// `expr` is assigned to.
fn place(expr: &mut HirExpr, found: &mut HashSet<String>) {
    match expr {
        // The variable gets another value.
        HirExpr::LoadVar(_) => {}
        HirExpr::MemberAccess(object, _) => part_of(object, found),
        HirExpr::Index(object, index) => {
            part_of(object, found);
            reads(index, found);
        }
        expr => uses(expr, found),
    }
}

/// Something in `expr` changes.
fn part_of(expr: &mut HirExpr, found: &mut HashSet<String>) {
    match expr {
        HirExpr::MemberAccess(object, _) | HirExpr::OptionalGet(object, _) => {
            part_of(object, found);
        }
        HirExpr::Index(object, index) => {
            part_of(object, found);
            reads(index, found);
        }
        expr => uses(expr, found),
    }
}

/// `expr` is only looked at.
fn reads(expr: &mut HirExpr, found: &mut HashSet<String>) {
    if !matches!(expr, HirExpr::LoadVar(_)) {
        uses(expr, found);
    }
}

/// `expr` goes somewhere that is not known.
fn uses(expr: &mut HirExpr, found: &mut HashSet<String>) {
    match expr {
        HirExpr::LoadVar(name) => {
            found.insert(name.clone());
        }
        HirExpr::Lambda(..) => mentioned_in(expr, found),
        HirExpr::MemberAccess(..)
        | HirExpr::OptionalGet(..)
        | HirExpr::Index(..)
        | HirExpr::BinaryOp(..)
        | HirExpr::UnaryOp(..)
        | HirExpr::Format(..)
        | HirExpr::NewInstance(..) => each_operand(expr, &mut |operand| reads(operand, found)),
        HirExpr::Call(callee, args, _) => {
            // A method may change its receiver.
            place(callee, found);
            args.iter_mut().for_each(|arg| reads(arg, found));
        }
        HirExpr::MethodCall(object, _, args) => {
            part_of(object, found);
            args.iter_mut().for_each(|arg| reads(arg, found));
        }
        HirExpr::SetMember(object, _, value) => {
            part_of(object, found);
            uses(value, found);
        }
        HirExpr::Update(target, ..) => place(target, found),
        expr => each_operand(expr, &mut |operand| uses(operand, found)),
    }
}
