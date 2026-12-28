//! Finds functions that can never leave an exception pending.
//!
//! On targets without native unwinding a caller has to ask, after each call,
//! whether the callee threw. That question is only worth asking when the answer
//! can be yes.

use super::lower::is_number_type;
use crate::parsing::hir::{
    BinOp, HirExpr, HirFunction, HirLiteral, HirModule, HirStmt, HirType, UnaryOp,
};
use std::collections::{HashMap, HashSet};

/// Names of module functions that provably never throw.
///
/// Only constructs known not to raise are accepted; anything else, including
/// any construct added to the language later, counts as throwing.
pub fn non_throwing_functions(module: &HirModule) -> HashSet<String> {
    let signatures: HashMap<&str, &HirFunction> = module
        .functions
        .iter()
        .map(|f| (f.name.as_str(), f))
        .collect();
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
            if quiet.contains(&function.name) && !is_quiet(function, &quiet, &signatures) {
                quiet.remove(&function.name);
            }
        }
        if quiet.len() == before {
            return quiet;
        }
    }
}

fn is_quiet(
    function: &HirFunction,
    quiet: &HashSet<String>,
    signatures: &HashMap<&str, &HirFunction>,
) -> bool {
    let mut check = Check {
        quiet,
        signatures,
        locals: function
            .params
            .iter()
            .map(|(name, ty, _)| (name.clone(), ty.clone()))
            .collect(),
        result: function.ret_type.as_ref(),
        called: HashSet::new(),
    };
    function.params.iter().all(|(_, _, default)| default.is_none())
        && function.body.iter().all(|stmt| check.stmt(stmt))
        // A local of the same name may hold any callable.
        && check.called.iter().all(|name| !check.locals.contains_key(name))
}

struct Check<'a> {
    quiet: &'a HashSet<String>,
    signatures: &'a HashMap<&'a str, &'a HirFunction>,
    /// With the declared types.
    locals: HashMap<String, Option<HirType>>,
    result: Option<&'a HirType>,
    called: HashSet<String>,
}

impl Check<'_> {
    fn stmt(&mut self, stmt: &HirStmt) -> bool {
        match stmt {
            HirStmt::Let { name, ty, init, .. } => {
                let quiet = init
                    .as_ref()
                    .is_none_or(|e| self.expr(e) && self.fits(e, ty.as_ref()));
                // Two variables of one name can have different types.
                match self.locals.insert(name.clone(), ty.clone()) {
                    Some(old) => old == *ty && quiet,
                    None => quiet,
                }
            }
            HirStmt::Assign {
                target: HirExpr::LoadVar(name),
                value,
                ..
            } => {
                let Some(ty) = self.locals.get(name).cloned() else {
                    // A global, whose type is not known here.
                    return false;
                };
                self.expr(value) && self.fits(value, ty.as_ref())
            }
            HirStmt::Expr(e) => self.expr(e),
            HirStmt::Return(e) => e
                .as_ref()
                .is_none_or(|e| self.expr(e) && self.fits(e, self.result)),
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
            // Only numbers and strings have an order.
            HirExpr::BinaryOp(l, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge, r) => {
                self.is_number(l) && self.is_number(r) && self.expr(l) && self.expr(r)
            }
            HirExpr::BinaryOp(l, _, r) => self.expr(l) && self.expr(r),
            HirExpr::UnaryOp(_, e) => self.expr(e),
            HirExpr::Conditional(c, a, b) => self.expr(c) && self.expr(a) && self.expr(b),
            HirExpr::Call(callee, args, _) => {
                if super::struct_params::copied_argument(callee, args).is_some() {
                    return true;
                }
                let HirExpr::LoadVar(name) = &**callee else {
                    return false;
                };
                self.called.insert(name.clone());
                if !args.iter().all(|a| self.expr(a)) {
                    return false;
                }
                let Some(callee) = self.signatures.get(name.as_str()) else {
                    return name == "print";
                };
                self.quiet.contains(name)
                    && args
                        .iter()
                        .zip(&callee.params)
                        .all(|(arg, (_, ty, _))| self.fits(arg, ty.as_ref()))
            }
            _ => false,
        }
    }

    fn is_number(&self, expr: &HirExpr) -> bool {
        let ty = match expr {
            HirExpr::Literal(literal) => {
                return matches!(literal, HirLiteral::Int(_) | HirLiteral::Float(_));
            }
            HirExpr::LoadVar(name) => self.locals.get(name).and_then(Option::as_ref),
            HirExpr::Call(callee, ..) => match &**callee {
                HirExpr::LoadVar(name) => self
                    .signatures
                    .get(name.as_str())
                    .and_then(|function| function.ret_type.as_ref()),
                _ => None,
            },
            _ => None,
        };
        ty.is_some_and(is_number_type)
    }

    /// Whether storing `expr` in a place declared as `ty` certainly needs no
    /// check. Only numbers are checked.
    fn fits(&self, expr: &HirExpr, ty: Option<&HirType>) -> bool {
        let Some(ty) = ty.filter(|ty| is_number_type(ty)) else {
            return true;
        };
        match expr {
            HirExpr::Literal(HirLiteral::Int(n)) => {
                matches!(ty, HirType::Int | HirType::I64) || (0..=127).contains(n)
            }
            HirExpr::Literal(HirLiteral::Float(_)) => {
                matches!(ty, HirType::Float | HirType::F64 | HirType::F32)
            }
            HirExpr::LoadVar(name) => self
                .locals
                .get(name)
                .is_some_and(|declared| declared.as_ref() == Some(ty)),
            HirExpr::Conditional(_, a, b) => self.fits(a, Some(ty)) && self.fits(b, Some(ty)),
            HirExpr::Call(callee, ..) => match &**callee {
                HirExpr::LoadVar(name) => self
                    .signatures
                    .get(name.as_str())
                    .is_some_and(|f| f.ret_type.as_ref() == Some(ty)),
                _ => false,
            },
            _ => false,
        }
    }
}
