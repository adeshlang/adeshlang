//! Finds functions that can never leave an exception pending.
//!
//! On targets without native unwinding a caller has to ask, after each call,
//! whether the callee threw. That question is only worth asking when the answer
//! can be yes.

use crate::parsing::hir::{BinOp, HirExpr, HirFunction, HirModule, HirStmt, UnaryOp};
use std::collections::HashSet;

/// Names of module functions that provably never throw.
///
/// Only constructs known not to raise are accepted; anything else, including
/// any construct added to the language later, counts as throwing.
pub fn non_throwing_functions(module: &HirModule) -> HashSet<String> {
    // Start from "nobody throws" and remove functions until nothing changes, so
    // recursive functions can qualify.
    let mut quiet: HashSet<String> = module
        .functions
        .iter()
        .filter(|f| !f.is_async && f.decorators.is_empty())
        .map(|f| f.name.clone())
        .collect();
    loop {
        let before = quiet.len();
        for function in &module.functions {
            if quiet.contains(&function.name) && !is_quiet(function, &quiet) {
                quiet.remove(&function.name);
            }
        }
        if quiet.len() == before {
            return quiet;
        }
    }
}

fn is_quiet(function: &HirFunction, quiet: &HashSet<String>) -> bool {
    let mut check = Check {
        quiet,
        locals: function
            .params
            .iter()
            .map(|(name, ..)| name.clone())
            .collect(),
        called: HashSet::new(),
    };
    function.params.iter().all(|(_, _, default)| default.is_none())
        && function.body.iter().all(|stmt| check.stmt(stmt))
        // A local of the same name may hold any callable.
        && check.called.is_disjoint(&check.locals)
}

struct Check<'a> {
    quiet: &'a HashSet<String>,
    locals: HashSet<String>,
    called: HashSet<String>,
}

impl Check<'_> {
    fn stmt(&mut self, stmt: &HirStmt) -> bool {
        match stmt {
            HirStmt::Let { name, init, .. } => {
                self.locals.insert(name.clone());
                init.as_ref().is_none_or(|e| self.expr(e))
            }
            HirStmt::Assign {
                target: HirExpr::LoadVar(name),
                value,
                ..
            } => {
                self.locals.insert(name.clone());
                self.expr(value)
            }
            HirStmt::Expr(e) => self.expr(e),
            HirStmt::Return(e) => e.as_ref().is_none_or(|e| self.expr(e)),
            HirStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.expr(cond)
                    && self.stmt(then_branch)
                    && else_branch.as_ref().is_none_or(|s| self.stmt(s))
            }
            HirStmt::While { cond, body } => self.expr(cond) && self.stmt(body),
            HirStmt::Block(stmts) => stmts.iter().all(|s| self.stmt(s)),
            HirStmt::Break | HirStmt::Continue => true,
            _ => false,
        }
    }

    fn expr(&mut self, expr: &HirExpr) -> bool {
        match expr {
            HirExpr::Literal(_) | HirExpr::LoadVar(_) => true,
            // Overflow and division by zero throw.
            HirExpr::BinaryOp(
                _,
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod,
                _,
            )
            | HirExpr::UnaryOp(UnaryOp::Neg, _) => false,
            HirExpr::BinaryOp(l, _, r) => self.expr(l) && self.expr(r),
            HirExpr::UnaryOp(_, e) | HirExpr::StoreVar(_, e) => self.expr(e),
            HirExpr::Conditional(c, a, b) => self.expr(c) && self.expr(a) && self.expr(b),
            HirExpr::Call(callee, args, _) => {
                let HirExpr::LoadVar(name) = &**callee else {
                    return false;
                };
                self.called.insert(name.clone());
                (self.quiet.contains(name) || name == "print") && args.iter().all(|a| self.expr(a))
            }
            _ => false,
        }
    }
}
