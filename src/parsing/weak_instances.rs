//! Weak references to class instances in HIR.
//!
//! Both weak declarations and expressions observe class instances. Keep
//! known shared values on the ARC path. In mixed modules the runtime can
//! distinguish an instance from an ARC handle for an unknown receiver.

use crate::backends::native::scalar_structs::{Part, each_operand, each_part};
use crate::parsing::hir::{HirClass, HirExpr, HirFunction, HirLiteral, HirModule, HirStmt};
use adesh_runtime::weak_instance::{NEW, NEW_OR_ARC, UPGRADE, UPGRADE_OR_ARC, operation_for};
use std::collections::HashSet;
use std::sync::Arc;

/// The call that the parser makes of `weak value`.
const WEAK_CALL: &str = "__weak";

#[derive(Default)]
struct Found {
    has_share: bool,
    has_weak_call: bool,
    has_downgrade: bool,
    /// Methods that the program declares.
    methods: HashSet<String>,
}

trait Visit {
    fn body(&mut self, body: &mut [HirStmt]);
    fn block(&mut self, body: &mut [HirStmt]) {
        self.body(body);
    }
    fn binding(&mut self, _name: &str, _init: Option<&HirExpr>) {}
    fn statement(&mut self, _stmt: &mut HirStmt) {}
    fn expression(&mut self, expr: &mut HirExpr);
}

fn is_weak_call(expr: &HirExpr) -> bool {
    matches!(expr, HirExpr::Call(callee, args, _)
        if args.len() == 1 && matches!(&**callee, HirExpr::LoadVar(name) if name == WEAK_CALL))
}

impl Visit for Found {
    fn body(&mut self, body: &mut [HirStmt]) {
        for stmt in body {
            walk_stmt(stmt, self);
        }
    }

    fn expression(&mut self, expr: &mut HirExpr) {
        match expr {
            HirExpr::Share(_) => self.has_share = true,
            HirExpr::Downgrade(_) => self.has_downgrade = true,
            _ if is_weak_call(expr) => self.has_weak_call = true,
            _ => {}
        }
    }
}

struct Rewrite<'a> {
    found: &'a Found,
    arc_names: HashSet<String>,
    observers: HashSet<String>,
}

impl Rewrite<'_> {
    fn is_arc(&self, expr: &HirExpr) -> bool {
        matches!(expr, HirExpr::Share(_))
            || matches!(expr, HirExpr::LoadVar(name) if self.arc_names.contains(name))
    }
}

fn take(expr: &mut HirExpr) -> HirExpr {
    std::mem::replace(expr, HirExpr::Literal(HirLiteral::Null))
}

impl Visit for Rewrite<'_> {
    fn body(&mut self, body: &mut [HirStmt]) {
        // A local in a sibling function says nothing about this receiver.
        // Captures and parameters of unknown origin use runtime dispatch.
        let outer = std::mem::take(&mut self.arc_names);
        let observers = std::mem::take(&mut self.observers);
        for stmt in body {
            walk_stmt(stmt, self);
        }
        self.arc_names = outer;
        self.observers = observers;
    }

    fn block(&mut self, body: &mut [HirStmt]) {
        // Blocks inherit their enclosing bindings, but their declarations
        // must not change dispatch in the enclosing scope.
        let outer = self.arc_names.clone();
        let observers = self.observers.clone();
        for stmt in body {
            walk_stmt(stmt, self);
        }
        self.arc_names = outer;
        self.observers = observers;
    }

    fn binding(&mut self, name: &str, init: Option<&HirExpr>) {
        if matches!(init, Some(HirExpr::MethodCall(_, op, _)) if op == NEW || op == NEW_OR_ARC)
            || matches!(init, Some(HirExpr::LoadVar(other)) if self.observers.contains(other))
        {
            self.observers.insert(name.to_owned());
        } else {
            self.observers.remove(name);
        }
        let is_arc = match init {
            Some(HirExpr::Downgrade(_)) => true,
            Some(HirExpr::MethodCall(target, method, _)) if method == "upgrade" => {
                self.is_arc(target)
            }
            Some(expr) => self.is_arc(expr),
            None => false,
        };
        if is_arc {
            self.arc_names.insert(name.to_owned());
        } else {
            self.arc_names.remove(name);
        }
    }

    fn statement(&mut self, stmt: &mut HirStmt) {
        if self.found.has_share
            && let HirStmt::Let {
                init: Some(init), ..
            } = stmt
            && is_weak_call(init)
            && let HirExpr::Call(_, args, _) = init
            && matches!(&args[0], HirExpr::LoadVar(name) if self.arc_names.contains(name))
        {
            *init = HirExpr::Downgrade(Box::new(args.remove(0)));
            return;
        }
        if let HirStmt::Let {
            init: Some(init),
            ty,
            is_borrowed,
            ..
        } = stmt
            && let HirExpr::Downgrade(inner) = init
            && !self.is_arc(inner)
        {
            let target = take(inner);
            let operation = if self.found.has_share {
                NEW_OR_ARC
            } else {
                NEW
            };
            *init = HirExpr::MethodCall(Box::new(target), operation.to_string(), Vec::new());
            *ty = None;
            *is_borrowed = None;
        }
    }

    fn expression(&mut self, expr: &mut HirExpr) {
        if is_weak_call(expr) {
            if let HirExpr::Call(_, args, _) = expr {
                let target = args.remove(0);
                *expr = if !self.found.has_share {
                    HirExpr::MethodCall(Box::new(target), NEW.to_string(), Vec::new())
                } else {
                    HirExpr::MethodCall(Box::new(target), NEW_OR_ARC.to_string(), Vec::new())
                };
            }
            return;
        }
        let HirExpr::MethodCall(target, method, args) = expr else {
            return;
        };
        let observer = matches!(&**target, HirExpr::LoadVar(name) if self.observers.contains(name))
            || matches!(&**target, HirExpr::MethodCall(_, op, _) if op == NEW || op == NEW_OR_ARC);
        if !args.is_empty() || (!observer && self.found.methods.contains(method.as_str())) {
            return;
        }
        let Some(operation) = operation_for(method) else {
            return;
        };
        if self.found.has_share
            && matches!(&**target, HirExpr::LoadVar(name) if self.arc_names.contains(name))
        {
            return;
        }
        let operation = if self.found.has_share && operation == UPGRADE {
            UPGRADE_OR_ARC
        } else {
            operation
        };
        *method = operation.to_string();
    }
}

thread_local! {
    static SEEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(super) fn start_module() {
    SEEN.set(false);
}

/// The module that is being lowered has a weak reference.
pub(super) fn note() {
    SEEN.set(true);
}

pub fn rewrite(module: &mut HirModule) {
    if !SEEN.replace(false) {
        return;
    }
    let mut found = Found::default();
    for class in &module.classes {
        found
            .methods
            .extend(class.methods.iter().map(|method| method.name.clone()));
    }
    for stmt in &module.statements {
        match stmt {
            HirStmt::ClassDef(class) => found
                .methods
                .extend(class.methods.iter().map(|method| method.name.clone())),
            HirStmt::Extend { methods, .. } => found
                .methods
                .extend(methods.iter().map(|method| method.name.clone())),
            _ => {}
        }
    }
    walk_module(module, &mut found);
    if !(found.has_weak_call || found.has_downgrade) {
        return;
    }
    walk_module(
        module,
        &mut Rewrite {
            found: &found,
            arc_names: HashSet::new(),
            observers: HashSet::new(),
        },
    );
}

fn walk_module(module: &mut HirModule, visit: &mut dyn Visit) {
    for function in &mut module.functions {
        walk_function(function, visit);
    }
    for class in &mut module.classes {
        walk_class(class, visit);
    }
    for var in &mut module.tls_vars {
        if let Some(init) = &mut var.init {
            walk_expr(init, visit);
        }
    }
    for stmt in &mut module.statements {
        walk_stmt(stmt, visit);
    }
}

fn walk_function(function: &mut HirFunction, visit: &mut dyn Visit) {
    for default in function
        .params
        .iter_mut()
        .filter_map(|(_, _, d)| d.as_mut())
    {
        walk_expr(default, visit);
    }
    for decorator in &mut function.decorators {
        walk_expr(decorator, visit);
    }
    walk_body(&mut function.body, visit);
}

fn walk_class(class: &mut HirClass, visit: &mut dyn Visit) {
    for method in class.methods.iter_mut().chain(&mut class.static_methods) {
        for default in method.defaults.iter_mut().flatten() {
            walk_expr(default, visit);
        }
        walk_body(&mut method.body, visit);
    }
    for (_, default) in &mut class.fields {
        if let Some(default) = default {
            walk_expr(default, visit);
        }
    }
    for decorator in &mut class.decorators {
        walk_expr(decorator, visit);
    }
}

fn walk_body(body: &mut Arc<Vec<HirStmt>>, visit: &mut dyn Visit) {
    visit.body(Arc::make_mut(body).as_mut_slice());
}

fn walk_stmt(stmt: &mut HirStmt, visit: &mut dyn Visit) {
    match stmt {
        HirStmt::Block(body) => return visit.block(body),
        HirStmt::FunctionDef {
            params,
            body,
            decorators,
            ..
        } => {
            for default in params.iter_mut().filter_map(|(_, _, d)| d.as_mut()) {
                walk_expr(default, visit);
            }
            for decorator in decorators {
                walk_expr(decorator, visit);
            }
            walk_body(body, visit);
            return;
        }
        HirStmt::ClassDef(class) => return walk_class(class, visit),
        HirStmt::Extend { methods, .. } => {
            for method in methods {
                walk_function(method, visit);
            }
            return;
        }
        _ => {}
    }
    visit.statement(stmt);
    each_part(stmt, &mut |part| match part {
        Part::Stmt(stmt) => walk_stmt(stmt, visit),
        Part::Expr(expr) => walk_expr(expr, visit),
    });
    // The new name is visible only after evaluating its initializer.
    if let HirStmt::Let { name, init, .. } = stmt {
        visit.binding(name, init.as_ref());
    }
}

fn walk_expr(expr: &mut HirExpr, visit: &mut dyn Visit) {
    if let HirExpr::Lambda(_, body, _) = expr {
        walk_body(body, visit);
    } else {
        each_operand(expr, &mut |operand| walk_expr(operand, visit));
    }
    visit.expression(expr);
}
