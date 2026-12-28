//! Loop variables that closures share.
//!
//! `for (x in items)` assigns `x` if there is a variable of that name. If a
//! closure made before has captured it, the closure has to see each item. The
//! backends know which variables to share from their assignments, so such a
//! loop gets a variable of its own, and assigns the other one from it.

use super::scalar_structs::{Part, each_operand, each_part, mentioned};
use crate::parsing::hir::*;
use std::collections::HashSet;
use std::sync::Arc;

/// Make the assignments of loops to captured variables explicit. `None` if
/// `module` has none.
pub(crate) fn assign_captured(module: &HirModule) -> Option<HirModule> {
    let mut module = module.clone();
    let mut search = Search::default();
    for function in &mut module.functions {
        search.function(function);
    }
    for class in &mut module.classes {
        search.class(class);
    }
    search.body(&[], &mut module.statements);
    search.found.then_some(module)
}

#[derive(Default)]
struct Search {
    /// The variables of the function and of those around it, by block.
    scopes: Vec<HashSet<String>>,
    /// Names that closures of these functions mention.
    captured: HashSet<String>,
    found: bool,
}

impl Search {
    fn function(&mut self, function: &mut HirFunction) {
        let params: Vec<_> = function.params.iter().map(|(name, ..)| name).collect();
        self.body(&params, Arc::make_mut(&mut function.body).as_mut_slice());
    }

    fn class(&mut self, class: &mut HirClass) {
        for method in class.methods.iter_mut().chain(&mut class.static_methods) {
            let params: Vec<_> = method.params.iter().map(|(name, _)| name).collect();
            self.body(&params, Arc::make_mut(&mut method.body).as_mut_slice());
        }
    }

    fn body(&mut self, params: &[&String], stmts: &mut [HirStmt]) {
        let outside = self.captured.clone();
        for stmt in stmts.iter_mut() {
            names_in_closures(stmt, &mut self.captured);
        }
        let params = params.iter().map(|name| name.trim_start_matches("..."));
        self.scopes.push(params.map(String::from).collect());
        self.block(stmts);
        self.scopes.pop();
        self.captured = outside;
    }

    fn block(&mut self, stmts: &mut [HirStmt]) {
        self.scopes.push(HashSet::new());
        stmts.iter_mut().for_each(|stmt| self.stmt(stmt));
        self.scopes.pop();
    }

    fn declare(&mut self, name: &str) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name.to_string());
        }
    }

    fn stmt(&mut self, stmt: &mut HirStmt) {
        match stmt {
            HirStmt::Block(stmts) => return self.block(stmts),
            HirStmt::FunctionDef { params, body, .. } => {
                let params: Vec<_> = params.iter().map(|(name, ..)| name).collect();
                return self.body(&params, Arc::make_mut(body).as_mut_slice());
            }
            HirStmt::ClassDef(class) => return self.class(class),
            HirStmt::Extend { methods, .. } => {
                methods.iter_mut().for_each(|method| self.function(method));
                return;
            }
            _ => {}
        }
        each_part(stmt, &mut |part| match part {
            Part::Stmt(stmt) => self.stmt(stmt),
            Part::Expr(expr) => self.expr(expr),
        });
        match stmt {
            HirStmt::Let { name, .. } => self.declare(name),
            HirStmt::LetTuple { names, .. } => {
                for name in names {
                    self.declare(name.trim_start_matches("..."));
                }
            }
            // The variable that a loop makes itself is left alone.
            HirStmt::ForIn { var, body, .. } => {
                let exists = self.scopes.iter().any(|scope| scope.contains(var));
                if exists && self.captured.contains(var) {
                    self.found = true;
                    let item = format!("{var}:item");
                    let target = HirExpr::LoadVar(std::mem::replace(var, item.clone()));
                    let assign = HirStmt::Assign {
                        target,
                        value: HirExpr::LoadVar(item),
                        is_move: false,
                    };
                    let rest = std::mem::replace(&mut **body, HirStmt::Break);
                    **body = HirStmt::Block(vec![assign, rest]);
                }
            }
            _ => {}
        }
    }

    fn expr(&mut self, expr: &mut HirExpr) {
        if let HirExpr::Lambda(params, body, _) = expr {
            let params: Vec<_> = params.iter().map(|(name, _)| name).collect();
            self.body(&params, Arc::make_mut(body).as_mut_slice());
        }
        each_operand(expr, &mut |operand| self.expr(operand));
    }
}

/// Collect the names that functions inside of `stmt` mention.
fn names_in_closures(stmt: &mut HirStmt, names: &mut HashSet<String>) {
    if let HirStmt::FunctionDef { .. } = stmt {
        return mentioned(stmt, names);
    }
    each_part(stmt, &mut |part| match part {
        Part::Stmt(stmt) => names_in_closures(stmt, names),
        Part::Expr(expr) => names_in_lambdas(expr, names),
    });
}

fn names_in_lambdas(expr: &mut HirExpr, names: &mut HashSet<String>) {
    if let HirExpr::Lambda(_, body, _) = expr {
        for stmt in Arc::make_mut(body) {
            mentioned(stmt, names);
        }
    }
    each_operand(expr, &mut |operand| names_in_lambdas(operand, names));
}
