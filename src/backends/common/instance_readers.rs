//! Which instances an expression owns only while it runs, for the JITs.
//!
//! In a JIT, reading an instance from a container makes the reader an owner
//! (`common::builtins::instance_ref`). A variable stays one, but `list[0].n`
//! needs the instance only for the read, and a container that takes a new
//! instance is an owner itself. The code for such an expression gives its part
//! up at the end, so that the instance dies with the last thing that holds it.

use crate::parsing::hir::{HirExpr, HirStmt};

/// Built-in methods that put an argument in a container.
fn stores_argument(method: &str) -> bool {
    matches!(method, "push" | "append" | "insert" | "unshift")
}

/// Built-in methods that return a copy of the changed container.
fn returns_copy(method: &str) -> bool {
    stores_argument(method) || matches!(method, "extend" | "clear" | "sort" | "reverse" | "add")
}

/// Whether `expr` gives an instance from a container, or a part of one.
fn is_reader(expr: &HirExpr) -> bool {
    match expr {
        HirExpr::Index(..) => true,
        HirExpr::MethodCall(_, method, _) => adesh_runtime::weak_instance::is_upgrade(method),
        HirExpr::MemberAccess(target, _) => is_reader(target),
        _ => false,
    }
}

/// Whether reading the field `expr` has to make the reader an owner, because
/// the object that it is read from is given up.
pub fn reads_part(expr: &HirExpr) -> bool {
    matches!(expr, HirExpr::MemberAccess(..)) && is_reader(expr)
}

/// Whether an owner comes with the value of `expr`. For a call that is not
/// known: a function may return what a variable of its caller holds.
pub fn gives_owner(expr: &HirExpr) -> bool {
    matches!(expr, HirExpr::NewInstance(..))
        || matches!(expr, HirExpr::MethodCall(_, method, _)
            if adesh_runtime::weak_instance::is_upgrade(method))
        || reads_part(expr)
}

/// What the lowering of a JIT knows about a method call.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// The program declares no method of this name.
    BuiltIn,
    /// It declares one, which can return its receiver.
    Declared,
    /// It declares one, which returns a number, a boolean or nothing.
    DeclaredPlain,
}

/// How to give a part up.
pub fn release_symbol(part: &HirExpr) -> &'static str {
    match part {
        // The value was made for the reader.
        HirExpr::Index(..)
        | HirExpr::NewInstance(..)
        | HirExpr::ArrayLiteral(_)
        | HirExpr::MethodCall(..) => "aot_release_handle",
        // Only an instance has an owner more, see `reads_part`.
        _ => "aot_release_instance",
    }
}

/// The parts of `expr` to give up after it.
pub fn parts_of(expr: &HirExpr, method_of: impl Fn(&HirExpr, &str) -> Method) -> Vec<&HirExpr> {
    let mut parts: Vec<&HirExpr> = Vec::new();
    let mut elements: Vec<&HirExpr> = Vec::new();
    match expr {
        HirExpr::MemberAccess(target, _) | HirExpr::Index(target, _) => parts.push(target),
        HirExpr::MethodCall(target, method, _)
            if adesh_runtime::weak_instance::is_operation(method) =>
        {
            // The operation releases such a receiver itself.
            if matches!(&**target, HirExpr::MethodCall(_, inner, _)
                if adesh_runtime::weak_instance::mixed_ownership(inner).is_some())
            {
                return parts;
            }
            parts.push(target);
        }
        HirExpr::MethodCall(target, method, args) => match method_of(expr, method) {
            Method::BuiltIn if stores_argument(method) => elements.extend(args),
            Method::DeclaredPlain => parts.push(target),
            Method::BuiltIn | Method::Declared => {}
        },
        HirExpr::ArrayLiteral(items)
        | HirExpr::SetLiteral(items)
        | HirExpr::TupleLiteral(items) => elements.extend(items),
        HirExpr::DictLiteral(entries) => elements.extend(entries.iter().map(|(_, value)| value)),
        _ => {}
    }
    parts.retain(|part| is_reader(part));
    elements.retain(|part| {
        is_reader(part) || matches!(part, HirExpr::NewInstance(..) | HirExpr::ArrayLiteral(_))
    });
    parts.extend(elements);
    parts
}

/// The parts of `statement` to give up after it.
pub fn parts_of_statement(
    statement: &HirStmt,
    method_of: impl Fn(&HirExpr, &str) -> Method,
) -> Vec<&HirExpr> {
    let target = match statement {
        HirStmt::Assign { target, .. } => target,
        HirStmt::Expr(value @ (HirExpr::ArrayLiteral(_) | HirExpr::NewInstance(..))) => {
            return vec![value];
        }
        // Nothing uses the copy that the method returns.
        HirStmt::Expr(call @ HirExpr::MethodCall(_, method, _))
            if (matches!(method.as_str(), "pop" | "map" | "filter")
                || returns_copy(method)
                || adesh_runtime::weak_instance::is_upgrade(method))
                && method_of(call, method) == Method::BuiltIn =>
        {
            return vec![call];
        }
        _ => return Vec::new(),
    };
    let mut parts = Vec::new();
    match target {
        // The field becomes the owner of what it gets.
        HirExpr::MemberAccess(object, _) => parts.push(&**object),
        HirExpr::Index(container, _) => {
            parts.push(&**container);
            // The store releases fresh values before branching to catch.
        }
        _ => {}
    }
    parts.retain(|part| is_reader(part) || matches!(part, HirExpr::NewInstance(..)));
    parts
}

/// The values of the parts of the expressions that are being compiled.
pub struct Readers<V> {
    /// The parts, by address, and the values that they got.
    open: Vec<(Vec<*const HirExpr>, Vec<(V, &'static str)>)>,
}

impl<V> Default for Readers<V> {
    fn default() -> Self {
        Self { open: Vec::new() }
    }
}

impl<V: Copy> Readers<V> {
    pub fn enter(&mut self, parts: &[&HirExpr]) {
        let parts = parts.iter().map(|part| std::ptr::from_ref(*part));
        self.open.push((parts.collect(), Vec::new()));
    }

    /// `value` is what the code for `expr` gives.
    pub fn note(&mut self, expr: &HirExpr, value: V) {
        for (parts, values) in &mut self.open {
            if parts.contains(&std::ptr::from_ref(expr)) {
                values.push((value, release_symbol(expr)));
            }
        }
    }

    /// The values to give up at the end of what [`Self::enter`] began, and the
    /// function of the runtime that does it.
    pub fn leave(&mut self) -> Vec<(V, &'static str)> {
        self.open.pop().map_or_else(Vec::new, |(_, values)| values)
    }
}
