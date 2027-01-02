//! Which variables a loop keeps in registers, and which as handles.
//!
//! The body of a loop is lowered once but runs many times. A variable without
//! annotation whose type changes in the body has to be a handle from the start,
//! because code before the assignment reads what the last iteration left. One
//! that always gets values of its own type stays a machine word.
//!
//! The assigned values mention variables that the body declares itself. They
//! have no slot yet, so this walks the body and keeps their types, by block. A
//! variable found to need a handle can make others need one: repeat until
//! nothing changes. What is not understood has no type, which means a handle.

use super::lower::{FunctionLoweringContext, is_float_type};
use crate::parsing::hir::*;
use std::collections::HashSet;
use std::fmt::Write;

/// Whether `module` asks for the type or the size of a value. Only then can it
/// tell an integer with the width of a word from another one.
pub(super) fn observes_widths(module: &HirModule) -> bool {
    /// Searches the debug form, which has every construct, without storing it.
    struct Search(bool);
    impl Write for Search {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            // A name or a variant is written in one piece.
            self.0 = ["Typeof", "sizeof", "sizeOf"]
                .iter()
                .any(|name| text.contains(name));
            if self.0 { Err(std::fmt::Error) } else { Ok(()) }
        }
    }
    let mut search = Search(false);
    let _ = write!(search, "{module:?}");
    search.0
}

/// A variable that the body declares, while its block is walked. Its type is in
/// `arm_names` of the function.
struct Inner {
    name: String,
    /// It only changes what is known about a variable of that name.
    is_known: bool,
    /// The declaration, if the variable can change its type.
    unannotated: Option<*const HirStmt>,
}

struct Walk<'a> {
    ctx: &'a FunctionLoweringContext<'a>,
    /// The variables in scope, innermost last.
    inner: Vec<Inner>,
    /// Variables around the loop that need handles, in the order found.
    outer_handles: Vec<String>,
    /// Declarations in the body whose variables need handles.
    inner_handles: HashSet<*const HirStmt>,
    changed: bool,
}

/// The variables declared before a loop around `body` that it has to keep as
/// handles. `items` is the variable of the loop and what it gets its values from.
pub(super) fn handles_of_loop(
    ctx: &FunctionLoweringContext<'_>,
    items: Option<(&str, &HirExpr)>,
    body: &HirStmt,
) -> Vec<String> {
    let mut walk = Walk {
        ctx,
        inner: Vec::new(),
        outer_handles: Vec::new(),
        inner_handles: HashSet::new(),
        changed: true,
    };
    let known = ctx.arm_names.borrow().len();
    while std::mem::take(&mut walk.changed) {
        for name in &walk.outer_handles {
            let handle = (name.clone(), Some(HirType::Any));
            ctx.arm_names.borrow_mut().push(handle);
        }
        match items {
            Some((var, iter)) => walk.for_loop(var, iter, body),
            None => walk.stmt(body),
        }
        walk.leave(0);
        ctx.arm_names.borrow_mut().truncate(known);
    }
    walk.outer_handles
}

impl Walk<'_> {
    fn declare(&mut self, name: &str, ty: Option<HirType>, unannotated: Option<*const HirStmt>) {
        let name = name.trim_start_matches("...").to_string();
        self.ctx.arm_names.borrow_mut().push((name.clone(), ty));
        self.inner.push(Inner {
            name,
            is_known: false,
            unannotated,
        });
    }

    /// Forget the variables after the first `count`.
    fn leave(&mut self, count: usize) {
        let gone = self.inner.len() - count;
        self.inner.truncate(count);
        let mut names = self.ctx.arm_names.borrow_mut();
        let rest = names.len() - gone;
        names.truncate(rest);
    }

    fn block(&mut self, stmts: &[HirStmt]) {
        let count = self.inner.len();
        stmts.iter().for_each(|stmt| self.stmt(stmt));
        self.leave(count);
    }

    fn stmt(&mut self, stmt: &HirStmt) {
        match stmt {
            HirStmt::Let { name, ty, init, .. } => {
                let id: *const HirStmt = stmt;
                let declared = if self.inner_handles.contains(&id) {
                    Some(HirType::Any)
                } else {
                    self.ctx.declaration_type(ty.as_ref(), init.as_ref())
                };
                self.declare(name, declared, ty.is_none().then_some(id));
            }
            HirStmt::LetTuple { names, init, .. } => {
                let types: Vec<_> = match init {
                    Some(HirExpr::TupleLiteral(items)) => {
                        items.iter().map(|e| self.ctx.infer_expr_type(e)).collect()
                    }
                    _ => Vec::new(),
                };
                for (i, name) in names.iter().enumerate() {
                    self.declare(name, types.get(i).cloned().flatten(), None);
                }
            }
            HirStmt::Assign {
                target: HirExpr::LoadVar(name),
                value,
                ..
            } => self.assign(name, value),
            HirStmt::Block(stmts) => self.block(stmts),
            HirStmt::If {
                then_branch,
                else_branch,
                ..
            } => {
                self.nested(then_branch);
                if let Some(else_branch) = else_branch {
                    self.nested(else_branch);
                }
            }
            HirStmt::While { body, .. } => self.nested(body),
            HirStmt::Unsafe(body) | HirStmt::Defer(body) | HirStmt::Region { body, .. } => {
                self.nested(body);
            }
            HirStmt::TryCatch {
                try_block,
                error_name,
                catch_block,
            } => {
                self.nested(try_block);
                let count = self.inner.len();
                self.declare(error_name, None, None);
                self.stmt(catch_block);
                self.leave(count);
            }
            HirStmt::ForIn { var, iter, body } => self.for_loop(var, iter, body),
            HirStmt::Expr(expr) => self.expr(expr),
            _ => {}
        }
    }

    fn for_loop(&mut self, var: &str, iter: &HirExpr, body: &HirStmt) {
        let item = self.item_type(iter);
        let is_new = !self.exists(var);
        let fits = self.fits_loop(var, item.as_ref());
        let count = self.inner.len();
        if is_new {
            self.declare(var, item, None);
        } else if !fits {
            self.forget(var);
        }
        self.stmt(body);
        self.leave(count);
        if !matches!(iter, HirExpr::Range(..)) {
            // It belongs to the block around the loop, where another
            // loop can give it another type.
            if is_new {
                self.declare(var, None, None);
            } else if !fits {
                self.forget(var);
            }
        }
    }

    fn nested(&mut self, stmt: &HirStmt) {
        let count = self.inner.len();
        self.stmt(stmt);
        self.leave(count);
    }

    /// The arms of a `match` that are blocks.
    fn expr(&mut self, expr: &HirExpr) {
        if let Some(body) = super::lower::block_expression(expr) {
            self.block(body);
        } else if let HirExpr::Match(_, arms) = expr {
            for (pattern, arm) in arms {
                let count = self.inner.len();
                let mut names = Vec::new();
                super::scalar_structs::pattern_names(pattern, &mut names);
                for name in &names {
                    self.declare(name, None, None);
                }
                self.expr(arm);
                self.leave(count);
            }
        }
    }

    /// What a loop over `iter` puts in its variable.
    fn item_type(&self, iter: &HirExpr) -> Option<HirType> {
        match iter {
            HirExpr::Range(..) => Some(HirType::Int),
            _ => match self.ctx.infer_expr_type(iter)? {
                HirType::Array(item, _) if *item != HirType::Any => Some(*item),
                _ => None,
            },
        }
    }

    fn exists(&self, name: &str) -> bool {
        self.inner.iter().any(|inner| inner.name == name)
            || self.ctx.local_vars.contains_key(name)
            || self.ctx.captured_vars.contains_key(name)
            || self.ctx.global_for(name).is_some()
    }

    /// Whether the variable `name`, which a loop assigns, keeps its type.
    fn fits_loop(&self, name: &str, item: Option<&HirType>) -> bool {
        let known = self.ctx.infer_expr_type(&HirExpr::LoadVar(name.into()));
        known.is_some() && known.as_ref() == item
    }

    /// Nothing is known about the variable `name` in the rest of this block.
    fn forget(&mut self, name: &str) {
        self.declare(name, None, None);
        if let Some(inner) = self.inner.last_mut() {
            inner.is_known = true;
        }
    }

    fn assign(&mut self, name: &str, value: &HirExpr) {
        let mut variables = self.inner.iter().filter(|inner| !inner.is_known);
        let inner = variables.rfind(|inner| inner.name == name);
        let declaration = match inner {
            Some(inner) => match inner.unannotated {
                Some(declaration) => Some(declaration),
                None => return,
            },
            None if self.ctx.unannotated_locals.contains(name)
                && self.ctx.local_vars.contains_key(name) =>
            {
                None
            }
            None => return,
        };
        let current = self
            .ctx
            .infer_expr_type(&HirExpr::LoadVar(name.to_string()));
        if matches!(current, None | Some(HirType::Any | HirType::Null)) {
            return;
        }
        let assigned = self.ctx.infer_expr_type(value);
        if self.keeps_type(current.as_ref(), assigned.as_ref(), value) {
            return;
        }
        self.changed |= match declaration {
            Some(declaration) => self.inner_handles.insert(declaration),
            None if self.outer_handles.iter().any(|known| known == name) => false,
            None => {
                self.outer_handles.push(name.to_string());
                true
            }
        };
    }

    fn keeps_type(
        &self,
        current: Option<&HirType>,
        assigned: Option<&HirType>,
        value: &HirExpr,
    ) -> bool {
        let is_word = |ty: Option<&HirType>| matches!(ty, Some(HirType::Int | HirType::I64));
        if is_word(current) && is_word(assigned) {
            return current == assigned || !self.ctx.scope.observes_widths;
        }
        if assigned != current {
            return false;
        }
        // The next iteration must not read a handle as the bits of a float.
        !(is_float_type(current)
            && matches!(value, HirExpr::BinaryOp(..))
            && self.may_hold_handle(value))
    }

    /// Whether an operand is a call that can return a boxed number.
    fn may_hold_handle(&self, expr: &HirExpr) -> bool {
        match expr {
            HirExpr::Call(..) | HirExpr::MethodCall(..) => !self.ctx.returns_plain_number(expr),
            HirExpr::BinaryOp(lhs, _, rhs) => {
                self.may_hold_handle(lhs) || self.may_hold_handle(rhs)
            }
            HirExpr::UnaryOp(_, inner) => self.may_hold_handle(inner),
            _ => false,
        }
    }
}
