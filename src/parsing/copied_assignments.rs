//! Assignments that copy a number, boolean or character.
//!
//! Lowering takes every assignment for a move. After `x = i` the checkers would
//! then reject any use of `i`, also where its value is a word that an
//! assignment copies. This pass finds those assignments.

use crate::parsing::hir::{HirClass, HirExpr, HirLiteral, HirModule, HirPattern, HirStmt, HirType};
use std::collections::HashSet;
use std::sync::Arc;

pub fn mark(module: &mut HirModule) {
    let functions = module.functions.iter();
    let copying = functions.filter(|f| f.ret_type.as_ref().is_some_and(is_copied));
    let mut walk = Walk {
        functions: copying.map(|f| f.name.clone()).collect(),
        variables: Vec::new(),
    };
    module.statements.iter_mut().for_each(|s| walk.stmt(s));
    // What the module declares is visible in all functions.
    for function in &mut module.functions {
        let params = function.params.iter();
        let params = params.map(|(name, ty, _)| (name.clone(), ty.as_ref().is_some_and(is_copied)));
        walk.body(params.collect(), &mut function.body);
    }
    module.classes.iter_mut().for_each(|c| walk.class(c));
}

fn is_copied(ty: &HirType) -> bool {
    matches!(
        ty,
        HirType::Int
            | HirType::Float
            | HirType::Bool
            | HirType::Char
            | HirType::I8
            | HirType::I16
            | HirType::I32
            | HirType::I64
            | HirType::I128
            | HirType::U8
            | HirType::U16
            | HirType::U32
            | HirType::U64
            | HirType::U128
            | HirType::F32
            | HirType::F64
    )
}

struct Walk {
    /// Functions of the module that return such a value.
    functions: HashSet<String>,
    /// The variables in scope, and whether they hold such a value.
    variables: Vec<(String, bool)>,
}

impl Walk {
    /// Whether `expr` is known to be such a value.
    fn copies(&self, expr: &HirExpr) -> bool {
        match expr {
            HirExpr::Literal(literal) => !matches!(
                literal,
                HirLiteral::String(_) | HirLiteral::BigInt(_) | HirLiteral::Null
            ),
            HirExpr::LoadVar(name) => {
                let found = self.variables.iter().rev().find(|(known, _)| known == name);
                found.is_some_and(|(_, is_copied)| *is_copied)
            }
            HirExpr::Cast(_, ty) => is_copied(ty),
            HirExpr::UnaryOp(_, inner) | HirExpr::Update(inner, ..) => self.copies(inner),
            HirExpr::BinaryOp(a, _, b) | HirExpr::Conditional(_, a, b) => {
                self.copies(a) && self.copies(b)
            }
            HirExpr::Call(callee, ..) => match &**callee {
                HirExpr::LoadVar(name) => {
                    self.functions.contains(name)
                        && !self.variables.iter().any(|(known, _)| known == name)
                }
                _ => false,
            },
            _ => false,
        }
    }

    fn bind(&mut self, name: &str, is_copied: bool) {
        self.variables.push((name.to_string(), is_copied));
    }

    fn body(&mut self, params: Vec<(String, bool)>, body: &mut Arc<Vec<HirStmt>>) {
        let mark = self.variables.len();
        self.variables.extend(params);
        self.block(Arc::make_mut(body).as_mut_slice());
        self.variables.truncate(mark);
    }

    fn class(&mut self, class: &mut HirClass) {
        for method in class.methods.iter_mut().chain(&mut class.static_methods) {
            let params = method.params.iter();
            let params =
                params.map(|(name, ty)| (name.clone(), ty.as_ref().is_some_and(is_copied)));
            self.body(params.collect(), &mut method.body);
        }
    }

    fn block(&mut self, stmts: &mut [HirStmt]) {
        let mark = self.variables.len();
        stmts.iter_mut().for_each(|stmt| self.stmt(stmt));
        self.variables.truncate(mark);
    }

    /// A statement that is a scope of its own.
    fn scoped(&mut self, stmt: &mut HirStmt) {
        self.block(std::slice::from_mut(stmt));
    }

    fn stmt(&mut self, stmt: &mut HirStmt) {
        match stmt {
            HirStmt::Let { name, ty, init, .. } => {
                if let Some(init) = init {
                    self.expr(init);
                }
                let is_copied = match ty {
                    Some(ty) => is_copied(ty),
                    None => init.as_ref().is_some_and(|init| self.copies(init)),
                };
                self.bind(name, is_copied);
            }
            HirStmt::LetTuple { names, init, .. } => {
                if let Some(init) = init {
                    self.expr(init);
                }
                names.iter().for_each(|name| self.bind(name, false));
            }
            HirStmt::Assign {
                target,
                value,
                is_move,
            } => {
                self.expr(target);
                self.expr(value);
                if self.copies(value) {
                    *is_move = false;
                }
            }
            HirStmt::Expr(e) | HirStmt::Return(Some(e)) | HirStmt::Jump(e) | HirStmt::Throw(e) => {
                self.expr(e);
            }
            HirStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.expr(cond);
                self.scoped(then_branch);
                if let Some(else_branch) = else_branch {
                    self.scoped(else_branch);
                }
            }
            HirStmt::While { cond, body } => {
                self.expr(cond);
                self.scoped(body);
            }
            HirStmt::ForIn { var, iter, body } => {
                self.expr(iter);
                let mark = self.variables.len();
                self.bind(var, matches!(iter, HirExpr::Range(..)));
                self.scoped(body);
                self.variables.truncate(mark);
            }
            HirStmt::Block(stmts) => self.block(stmts),
            HirStmt::FunctionDef {
                name, params, body, ..
            } => {
                self.bind(name, false);
                let params = params.iter();
                let params =
                    params.map(|(name, ty, _)| (name.clone(), ty.as_ref().is_some_and(is_copied)));
                self.body(params.collect(), body);
            }
            HirStmt::ClassDef(class) => self.class(class),
            HirStmt::TryCatch {
                try_block,
                error_name,
                catch_block,
            } => {
                self.scoped(try_block);
                let mark = self.variables.len();
                self.bind(error_name, false);
                self.scoped(catch_block);
                self.variables.truncate(mark);
            }
            HirStmt::Extend { methods, .. } => {
                for method in methods {
                    let params = method.params.iter();
                    let params = params
                        .map(|(name, ty, _)| (name.clone(), ty.as_ref().is_some_and(is_copied)));
                    self.body(params.collect(), &mut method.body);
                }
            }
            HirStmt::Region { body, .. } | HirStmt::Defer(body) | HirStmt::Unsafe(body) => {
                self.scoped(body);
            }
            HirStmt::Return(None)
            | HirStmt::Break
            | HirStmt::Continue
            | HirStmt::Import { .. }
            | HirStmt::ImportDefault { .. }
            | HirStmt::ImportNames { .. } => {}
        }
    }

    fn exprs(&mut self, exprs: &mut [HirExpr]) {
        exprs.iter_mut().for_each(|expr| self.expr(expr));
    }

    /// Closures in `expr` have statements too.
    fn expr(&mut self, expr: &mut HirExpr) {
        match expr {
            HirExpr::Literal(_) | HirExpr::This | HirExpr::Super | HirExpr::LoadVar(_) => {}
            HirExpr::Lambda(params, body, _) => {
                let params = params.iter();
                let params =
                    params.map(|(name, ty)| (name.clone(), ty.as_ref().is_some_and(is_copied)));
                self.body(params.collect(), body);
            }
            HirExpr::BinaryOp(a, _, b)
            | HirExpr::Index(a, b)
            | HirExpr::Range(a, b, _)
            | HirExpr::SetMember(a, _, b) => {
                self.expr(a);
                self.expr(b);
            }
            HirExpr::Call(callee, args, _) | HirExpr::MethodCall(callee, _, args) => {
                self.expr(callee);
                self.exprs(args);
            }
            HirExpr::ArrayLiteral(items)
            | HirExpr::SetLiteral(items)
            | HirExpr::TupleLiteral(items)
            | HirExpr::NewInstance(_, items) => self.exprs(items),
            HirExpr::DictLiteral(entries) => {
                for (key, value) in entries {
                    self.expr(key);
                    self.expr(value);
                }
            }
            HirExpr::ObjectLiteral(fields) | HirExpr::StructLiteral(_, fields) => {
                fields.iter_mut().for_each(|(_, value)| self.expr(value));
            }
            HirExpr::Conditional(a, b, c) => {
                self.expr(a);
                self.expr(b);
                self.expr(c);
            }
            HirExpr::Match(target, arms) => {
                self.expr(target);
                for (pattern, arm) in arms {
                    let mark = self.variables.len();
                    self.pattern(pattern);
                    self.expr(arm);
                    self.variables.truncate(mark);
                }
            }
            HirExpr::StoreVar(_, e)
            | HirExpr::AssignTuple(_, e)
            | HirExpr::AssignObject(_, e)
            | HirExpr::UnaryOp(_, e)
            | HirExpr::MemberAccess(e, _)
            | HirExpr::Await(e)
            | HirExpr::Spawn(e)
            | HirExpr::Spread(e)
            | HirExpr::OptionalGet(e, _)
            | HirExpr::NonNull(e)
            | HirExpr::Update(e, ..)
            | HirExpr::Format(e, _)
            | HirExpr::Borrow(e, _)
            | HirExpr::BorrowImmut(e)
            | HirExpr::BorrowMut(e)
            | HirExpr::Deref(e)
            | HirExpr::Share(e)
            | HirExpr::Downgrade(e)
            | HirExpr::Alloc(_, e)
            | HirExpr::Free(e)
            | HirExpr::Move(e)
            | HirExpr::Cast(e, _) => self.expr(e),
        }
    }

    fn pattern(&mut self, pattern: &HirPattern) {
        match pattern {
            HirPattern::Variable(name) => self.bind(name, false),
            HirPattern::EnumVariant(_, parts) => parts.iter().for_each(|part| self.pattern(part)),
            HirPattern::Or(a, b) => {
                self.pattern(a);
                self.pattern(b);
            }
            HirPattern::Literal(_) | HirPattern::Wildcard => {}
        }
    }
}
