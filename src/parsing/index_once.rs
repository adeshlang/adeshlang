//! Places whose indexes must not be evaluated twice.
//!
//! `m[next()].push(1)` reads a row of `m`, changes it, and may have to store it
//! back in the same place. If an index has an effect, or can be another one
//! the next time, all indexes get names: in front of the statement if nothing
//! else is evaluated before them, or else where they are used, as in
//! `match next() { index => m[index].push(1) }`.

use super::ast::{Expr, ExprKind};
use super::hir::{HirExpr, HirPattern, HirStmt};
use std::cell::RefCell;

#[derive(Default)]
struct Pending {
    names: Vec<(String, HirExpr)>,
    /// Whether nothing in the statement is evaluated before what is lowered
    /// now, which is evaluated exactly once.
    is_first: bool,
}

thread_local! {
    static PENDING: RefCell<Pending> = RefCell::default();
    static NEXT_NAME: RefCell<usize> = const { RefCell::new(0) };
}

/// The statements of one list. The statement around it keeps its names.
pub(super) struct StatementList(Pending);

impl StatementList {
    pub(super) fn start() -> Self {
        Self(PENDING.take())
    }

    /// Add a statement behind the names it needs.
    pub(super) fn push(&self, list: &mut Vec<HirStmt>, statement: HirStmt) {
        let names = PENDING.take().names.into_iter();
        list.extend(names.map(|(name, value)| HirStmt::Let {
            name,
            ty: None,
            init: Some(value),
            is_const: false,
            is_borrowed: None,
            is_atomic: false,
        }));
        list.push(statement);
    }
}

impl Drop for StatementList {
    fn drop(&mut self) {
        PENDING.set(std::mem::take(&mut self.0));
    }
}

fn set_first(is_first: bool) {
    PENDING.with_borrow_mut(|pending| pending.is_first = is_first);
}

/// Start a statement. `is_simple` if it evaluates its expression first, once.
pub(super) fn start_statement(is_simple: bool) {
    set_first(is_simple);
}

/// Note that something was lowered that is evaluated before what follows.
pub(super) fn evaluated() {
    set_first(false);
}

/// Builtin container methods that change their receiver.
pub(crate) fn changes_receiver(method: &str) -> bool {
    matches!(
        method,
        "push"
            | "append"
            | "pop"
            | "shift"
            | "unshift"
            | "insert"
            | "remove"
            | "clear"
            | "extend"
            | "sort"
            | "reverse"
            | "add"
            | "delete"
            | "set"
            | "set_index"
    )
}

/// Whether evaluating `expr` again gives the same and has no effect.
pub(crate) fn is_repeatable(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Literal(_) | ExprKind::Variable(_) => true,
        ExprKind::Get(a, _) | ExprKind::Unary(_, a) | ExprKind::Grouping(a) => is_repeatable(a),
        ExprKind::Cast(a, _) => is_repeatable(a),
        ExprKind::Binary(a, _, b) | ExprKind::Logical(a, _, b) | ExprKind::Index(a, b) => {
            is_repeatable(a) && is_repeatable(b)
        }
        _ => false,
    }
}

/// Whether `expr` is a part of a variable whose indexes need names.
pub(crate) fn needs_names(expr: &Expr) -> bool {
    let mut is_needed = false;
    let mut place = expr;
    loop {
        place = match &place.kind {
            ExprKind::Index(object, index) => {
                is_needed |= !is_repeatable(index);
                object
            }
            ExprKind::Get(object, _) | ExprKind::Grouping(object) => object,
            ExprKind::Variable(_) => return is_needed,
            _ => return false,
        };
    }
}

fn give_name(value: HirExpr) -> HirExpr {
    let number = NEXT_NAME.with_borrow_mut(|next| {
        *next += 1;
        *next
    });
    let name = format!("index:{number}");
    PENDING.with_borrow_mut(|pending| pending.names.push((name.clone(), value)));
    HirExpr::LoadVar(name)
}

/// Lower an expression that changes `place`, and bind the names it needs.
pub(super) fn with_names(
    place: &Expr,
    lower: impl FnOnce() -> Result<HirExpr, String>,
) -> Result<HirExpr, String> {
    if !needs_names(place) || PENDING.with_borrow(|pending| pending.is_first) {
        return lower();
    }
    let around = PENDING.with_borrow_mut(|pending| std::mem::take(&mut pending.names));
    let lowered = lower();
    let names = PENDING.with_borrow_mut(|pending| std::mem::replace(&mut pending.names, around));
    let bind = |body, (name, value)| {
        HirExpr::Match(Box::new(value), vec![(HirPattern::Variable(name), body)])
    };
    Ok(names.into_iter().rev().fold(lowered?, bind))
}

/// Lower a place that is about to change, inside [`with_names`]. The result
/// can be evaluated again if the place is a part of a variable.
pub(super) fn lower_place(
    place: &Expr,
    lower: &impl Fn(&Expr) -> Result<HirExpr, String>,
) -> Result<HirExpr, String> {
    if !needs_names(place) {
        return lower(place);
    }
    name_first(|| name_indexes(place, lower))
}

/// The value stored in a place that needs names. It is evaluated before them.
pub(super) fn lower_value(
    value: &Expr,
    lower: &impl Fn(&Expr) -> Result<HirExpr, String>,
) -> Result<HirExpr, String> {
    name_first(|| {
        let lowered = lower(value)?;
        Ok(match value.kind {
            ExprKind::Literal(_) => lowered,
            _ => give_name(lowered),
        })
    })
}

/// Lower something that ends up in names, which are evaluated in their order:
/// what follows is as much the first as before.
fn name_first<T>(lower: impl FnOnce() -> T) -> T {
    let is_first = PENDING.with_borrow(|pending| pending.is_first);
    let lowered = lower();
    set_first(is_first);
    lowered
}

fn name_indexes(
    place: &Expr,
    lower: &impl Fn(&Expr) -> Result<HirExpr, String>,
) -> Result<HirExpr, String> {
    match &place.kind {
        ExprKind::Grouping(inner) => name_indexes(inner, lower),
        ExprKind::Get(object, field) => Ok(HirExpr::MemberAccess(
            Box::new(name_indexes(object, lower)?),
            field.clone(),
        )),
        ExprKind::Index(object, index) => {
            let object = name_indexes(object, lower)?;
            let index = lower_value(index, lower)?;
            Ok(HirExpr::Index(Box::new(object), Box::new(index)))
        }
        _ => lower(place),
    }
}
