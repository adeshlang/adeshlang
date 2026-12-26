//! Replaces struct variables that never leave their function by one variable
//! for each field.
//!
//! `let p = Point { x: 1, y: 2 }` becomes `let p.x: i64 = 1; let p.y: i64 = 2`,
//! and every `p.x` a use of that variable. A name with a dot cannot be written
//! in a program, so it hides nothing. The fields are then typed locals, checked
//! and optimized like any other.
//!
//! This is only done if nobody can tell: every use of the variable names one of
//! its fields, all fields are numbers or booleans, and no closure sees it.
//! Anything the pass does not know counts as a use of the whole variable.

use crate::parsing::hir::{HirExpr, HirFunction, HirModule, HirPattern, HirStmt, HirType};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

type Fields = Vec<(String, HirType)>;

/// `module` with the variables replaced, or `None` if there are none.
pub fn replace_local_structs(module: &HirModule) -> Option<HirModule> {
    let structs: HashMap<&str, &Fields> = module
        .structs
        .iter()
        .filter(|s| !s.fields.is_empty() && s.fields.iter().all(|(_, ty)| is_scalar(ty)))
        .map(|s| (s.name.as_str(), &s.fields))
        .collect();
    if structs.is_empty() {
        return None;
    }
    let mut result: Option<HirModule> = None;
    for (i, function) in module.functions.iter().enumerate() {
        // The variables of an async function live in its frame.
        if function.is_async || !function.decorators.is_empty() {
            continue;
        }
        if let Some(body) = replace_in(function, &structs) {
            result.get_or_insert_with(|| module.clone()).functions[i].body = Arc::new(body);
        }
    }
    result
}

fn is_scalar(ty: &HirType) -> bool {
    matches!(
        ty,
        HirType::Int
            | HirType::I64
            | HirType::I32
            | HirType::I16
            | HirType::I8
            | HirType::U32
            | HirType::U16
            | HirType::U8
            | HirType::Float
            | HirType::F64
            | HirType::Bool
    )
}

fn replace_in(function: &HirFunction, structs: &HashMap<&str, &Fields>) -> Option<Vec<HirStmt>> {
    let mut body = function.body.as_ref().clone();
    let mut search = Search {
        structs,
        found: HashMap::new(),
        rejected: function.params.iter().map(|(p, ..)| p.clone()).collect(),
    };
    body.iter_mut().for_each(|stmt| search.stmt(stmt));
    let Search {
        found, rejected, ..
    } = search;
    let found: HashMap<_, _> = found
        .into_iter()
        .filter(|(name, _)| !rejected.contains(name))
        .collect();
    if found.is_empty() {
        return None;
    }
    let replace = Replace { found: &found };
    let mut out = Vec::with_capacity(body.len());
    for stmt in body {
        replace.stmt(stmt, &mut out);
    }
    Some(out)
}

fn variable(name: &str, field: &str) -> String {
    format!("{name}.{field}")
}

/// Finds the variables. It changes nothing.
struct Search<'a> {
    structs: &'a HashMap<&'a str, &'a Fields>,
    found: HashMap<String, Fields>,
    rejected: HashSet<String>,
}

impl Search<'_> {
    fn declare(&mut self, name: &str) {
        self.rejected.insert(name.to_string());
    }

    fn stmt(&mut self, stmt: &mut HirStmt) {
        if let HirStmt::Let {
            name,
            ty,
            init: Some(HirExpr::StructLiteral(kind, values)),
            is_borrowed: None | Some(false),
            is_atomic: false,
            ..
        } = stmt
        {
            values.iter_mut().for_each(|(_, value)| self.expr(value));
            let named = match ty {
                None => true,
                Some(HirType::Class(declared)) => declared == kind,
                Some(_) => false,
            };
            match self.structs.get(kind.as_str()) {
                Some(fields)
                    if named
                        && !self.found.contains_key(name)
                        && fields.len() == values.len()
                        && fields
                            .iter()
                            .all(|(field, _)| values.iter().any(|(given, _)| given == field)) =>
                {
                    self.found.insert(name.clone(), (*fields).clone());
                }
                _ => self.declare(name),
            }
            return;
        }
        for name in declared_names(stmt) {
            self.declare(&name);
        }
        if is_opaque(stmt) {
            // Code that runs elsewhere, or that is not known here.
            let mut names = HashSet::new();
            mentioned(stmt, &mut names);
            self.rejected.extend(names);
            return;
        }
        if let HirStmt::Assign { target, value, .. } = stmt
            && self.is_field(target)
        {
            self.expr(value);
            return;
        }
        if let HirStmt::Expr(expr) = stmt
            && let Some((place, value)) = field_store(expr)
            && self.is_field(&place)
        {
            self.expr(value);
            return;
        }
        each_part(stmt, &mut |part| match part {
            Part::Stmt(stmt) => self.stmt(stmt),
            Part::Expr(expr) => self.expr(expr),
        });
    }

    /// Whether `expr` is a field of a variable. The type checker has already
    /// refused fields that do not exist, but it does not hurt to look.
    fn is_field(&mut self, expr: &HirExpr) -> bool {
        let HirExpr::MemberAccess(object, field) = expr else {
            return false;
        };
        let HirExpr::LoadVar(name) = &**object else {
            return false;
        };
        self.found
            .get(name)
            .is_some_and(|fields| fields.iter().any(|(f, _)| f == field))
    }

    fn expr(&mut self, expr: &mut HirExpr) {
        if self.is_field(expr) {
            return;
        }
        match expr {
            HirExpr::LoadVar(name) => self.declare(&name.clone()),
            HirExpr::StoreVar(name, _) => self.declare(&name.clone()),
            HirExpr::AssignTuple(names, _) => names.iter().for_each(|n| self.declare(n)),
            HirExpr::AssignObject(names, _) => {
                for (field, name) in names {
                    self.declare(name.as_ref().unwrap_or(field));
                }
            }
            HirExpr::Match(_, arms) => {
                let mut names = Vec::new();
                arms.iter().for_each(|(p, _)| pattern_names(p, &mut names));
                names.iter().for_each(|n| self.declare(n));
            }
            HirExpr::Lambda(params, body, _) => {
                params.iter().for_each(|(name, _)| self.declare(name));
                let mut names = HashSet::new();
                body.iter().for_each(|stmt| mentioned(stmt, &mut names));
                self.rejected.extend(names);
                return;
            }
            // Needs the place, not only the value.
            HirExpr::Update(operand, ..)
            | HirExpr::Borrow(operand, _)
            | HirExpr::BorrowImmut(operand)
            | HirExpr::BorrowMut(operand)
            | HirExpr::Share(operand)
            | HirExpr::Move(operand) => {
                let mut names = HashSet::new();
                mentioned_in(operand, &mut names);
                self.rejected.extend(names);
            }
            _ => {}
        }
        each_operand(expr, &mut |operand| self.expr(operand));
    }
}

/// Rewrites the declarations and uses of the variables that were found.
struct Replace<'a> {
    found: &'a HashMap<String, Fields>,
}

impl Replace<'_> {
    fn stmt(&self, mut stmt: HirStmt, out: &mut Vec<HirStmt>) {
        if let HirStmt::Let {
            name,
            init: Some(HirExpr::StructLiteral(_, values)),
            is_const,
            ..
        } = &mut stmt
            && let Some(fields) = self.found.get(name)
        {
            // In the order of the literal: that is the order of evaluation.
            for (field, mut value) in std::mem::take(values) {
                self.expr(&mut value);
                let ty = fields.iter().find(|(f, _)| *f == field);
                out.push(HirStmt::Let {
                    name: variable(name, &field),
                    ty: ty.map(|(_, ty)| ty.clone()),
                    init: Some(value),
                    is_const: *is_const,
                    is_borrowed: None,
                    is_atomic: false,
                });
            }
            return;
        }
        if let HirStmt::Block(stmts) = stmt {
            let mut inner = Vec::with_capacity(stmts.len());
            stmts.into_iter().for_each(|s| self.stmt(s, &mut inner));
            out.push(HirStmt::Block(inner));
            return;
        }
        if let HirStmt::Expr(expr) = &mut stmt
            && let Some((mut target, value)) = field_store(expr)
        {
            self.expr(&mut target);
            if matches!(target, HirExpr::LoadVar(_)) {
                self.expr(value);
                out.push(HirStmt::Assign {
                    target,
                    value: std::mem::replace(value, HirExpr::This),
                    is_move: false,
                });
                return;
            }
        }
        each_part(&mut stmt, &mut |part| match part {
            Part::Expr(expr) => self.expr(expr),
            Part::Stmt(stmt) => {
                let mut inner = Vec::new();
                self.stmt(std::mem::replace(stmt, HirStmt::Break), &mut inner);
                *stmt = match inner.len() {
                    1 => inner.remove(0),
                    _ => HirStmt::Block(inner),
                };
            }
        });
        out.push(stmt);
    }

    fn expr(&self, expr: &mut HirExpr) {
        let found = |object: &HirExpr| match object {
            HirExpr::LoadVar(name) if self.found.contains_key(name) => Some(name.clone()),
            _ => None,
        };
        if let HirExpr::MemberAccess(object, field) = expr
            && let Some(name) = found(object)
        {
            *expr = HirExpr::LoadVar(variable(&name, field));
            return;
        }
        each_operand(expr, &mut |operand| self.expr(operand));
    }
}

/// The place and value of `object.field = value`.
fn field_store(expr: &mut HirExpr) -> Option<(HirExpr, &mut HirExpr)> {
    match expr {
        HirExpr::SetMember(object, field, value) => Some((
            HirExpr::MemberAccess(object.clone(), field.clone()),
            &mut **value,
        )),
        _ => None,
    }
}

pub(super) enum Part<'a> {
    Stmt(&'a mut HirStmt),
    Expr(&'a mut HirExpr),
}

/// Statements that hold code of other functions or modules.
pub(super) fn is_opaque(stmt: &HirStmt) -> bool {
    matches!(
        stmt,
        HirStmt::FunctionDef { .. }
            | HirStmt::ClassDef(_)
            | HirStmt::Extend { .. }
            | HirStmt::Import { .. }
            | HirStmt::ImportDefault { .. }
            | HirStmt::ImportNames { .. }
    )
}

fn declared_names(stmt: &HirStmt) -> Vec<String> {
    match stmt {
        HirStmt::Let { name, .. } => vec![name.clone()],
        HirStmt::LetTuple { names, .. } => names.clone(),
        HirStmt::ForIn { var, .. } => vec![var.clone()],
        HirStmt::TryCatch { error_name, .. } => vec![error_name.clone()],
        HirStmt::FunctionDef { name, .. } => vec![name.clone()],
        HirStmt::ClassDef(class) => vec![class.name.clone()],
        HirStmt::Import { alias, .. } | HirStmt::ImportDefault { alias, .. } => {
            vec![alias.clone()]
        }
        HirStmt::ImportNames { names, .. } => names.clone(),
        HirStmt::Extend { target, .. } => vec![target.clone()],
        HirStmt::Assign { .. }
        | HirStmt::Expr(_)
        | HirStmt::Return(_)
        | HirStmt::If { .. }
        | HirStmt::While { .. }
        | HirStmt::Block(_)
        | HirStmt::Break
        | HirStmt::Continue
        | HirStmt::Jump(_)
        | HirStmt::Throw(_)
        | HirStmt::Region { .. }
        | HirStmt::Defer(_)
        | HirStmt::Unsafe(_) => Vec::new(),
    }
}

pub(crate) fn pattern_names(pattern: &HirPattern, names: &mut Vec<String>) {
    match pattern {
        HirPattern::Literal(_) | HirPattern::Wildcard => {}
        HirPattern::Variable(name) => names.push(name.clone()),
        HirPattern::Or(a, b) => {
            pattern_names(a, names);
            pattern_names(b, names);
        }
        HirPattern::EnumVariant(_, parts) => parts.iter().for_each(|p| pattern_names(p, names)),
    }
}

/// The direct parts of a statement that is not [`is_opaque`].
pub(super) fn each_part(stmt: &mut HirStmt, visit: &mut dyn FnMut(Part)) {
    match stmt {
        HirStmt::Let { init, .. } | HirStmt::LetTuple { init, .. } => {
            if let Some(init) = init {
                visit(Part::Expr(init));
            }
        }
        HirStmt::Assign { target, value, .. } => {
            visit(Part::Expr(target));
            visit(Part::Expr(value));
        }
        HirStmt::Expr(expr) | HirStmt::Jump(expr) | HirStmt::Throw(expr) => {
            visit(Part::Expr(expr));
        }
        HirStmt::Return(expr) => {
            if let Some(expr) = expr {
                visit(Part::Expr(expr));
            }
        }
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
        } => {
            visit(Part::Expr(cond));
            visit(Part::Stmt(then_branch));
            if let Some(else_branch) = else_branch {
                visit(Part::Stmt(else_branch));
            }
        }
        HirStmt::While { cond, body } => {
            visit(Part::Expr(cond));
            visit(Part::Stmt(body));
        }
        HirStmt::ForIn { iter, body, .. } => {
            visit(Part::Expr(iter));
            visit(Part::Stmt(body));
        }
        HirStmt::Block(stmts) => stmts.iter_mut().for_each(|s| visit(Part::Stmt(s))),
        HirStmt::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            visit(Part::Stmt(try_block));
            visit(Part::Stmt(catch_block));
        }
        HirStmt::Region { body, .. } | HirStmt::Defer(body) | HirStmt::Unsafe(body) => {
            visit(Part::Stmt(body));
        }
        HirStmt::Break | HirStmt::Continue => {}
        HirStmt::FunctionDef { .. }
        | HirStmt::ClassDef(_)
        | HirStmt::Extend { .. }
        | HirStmt::Import { .. }
        | HirStmt::ImportDefault { .. }
        | HirStmt::ImportNames { .. } => {}
    }
}

/// Whether `stmt` may end an iteration of a loop around it early. A `break` of
/// a loop inside of it counts too.
pub(crate) fn leaves_iteration(stmt: &HirStmt) -> bool {
    fn search(stmt: &mut HirStmt) -> bool {
        let mut found = matches!(stmt, HirStmt::Break | HirStmt::Continue | HirStmt::Jump(_));
        each_part(stmt, &mut |part| {
            if let Part::Stmt(stmt) = part {
                found = found || search(stmt);
            }
        });
        found
    }
    search(&mut stmt.clone())
}

/// Give the names that `pattern` binds names of their own, in the pattern and
/// in its arm, so that binding them does not touch the variables around the
/// `match`. An arm that declares one of the names again in a lambda is left as
/// it is: the caller must cope.
pub(crate) fn rename_arm(pattern: &mut HirPattern, arm: &mut HirExpr, id: usize) {
    let mut names = Vec::new();
    pattern_names(pattern, &mut names);
    if names.is_empty() || lambda_declares(arm, &names) {
        return;
    }
    rename_pattern(pattern, id);
    rename_uses(arm, &names, id);
}

fn renamed(name: &str, id: usize) -> String {
    format!("{name}.{id}")
}

/// Whether a lambda in `expr` declares one of `names`, or has code in which
/// that is not known.
fn lambda_declares(expr: &mut HirExpr, names: &[String]) -> bool {
    fn in_stmt(stmt: &mut HirStmt, names: &[String]) -> bool {
        let mut found = is_opaque(stmt) || declared_names(stmt).iter().any(|n| names.contains(n));
        each_part(stmt, &mut |part| {
            found = found
                || match part {
                    Part::Stmt(stmt) => in_stmt(stmt, names),
                    Part::Expr(expr) => lambda_declares(expr, names),
                };
        });
        found
    }
    let mut found = false;
    if let HirExpr::Lambda(params, body, _) = expr {
        found = params.iter().any(|(name, _)| names.contains(name))
            || std::sync::Arc::make_mut(body)
                .iter_mut()
                .any(|stmt| in_stmt(stmt, names));
    }
    each_operand(expr, &mut |operand| {
        found = found || lambda_declares(operand, names)
    });
    found
}

fn rename_pattern(pattern: &mut HirPattern, id: usize) {
    match pattern {
        HirPattern::Literal(_) | HirPattern::Wildcard => {}
        HirPattern::Variable(name) => *name = renamed(name, id),
        HirPattern::Or(a, b) => {
            rename_pattern(a, id);
            rename_pattern(b, id);
        }
        HirPattern::EnumVariant(_, parts) => parts.iter_mut().for_each(|p| rename_pattern(p, id)),
    }
}

fn rename_uses(expr: &mut HirExpr, names: &[String], id: usize) {
    let rename = |name: &mut String| {
        if names.contains(name) {
            *name = renamed(name, id);
        }
    };
    match expr {
        HirExpr::LoadVar(name) | HirExpr::StoreVar(name, _) => rename(name),
        HirExpr::AssignTuple(targets, _) => targets.iter_mut().for_each(rename),
        HirExpr::AssignObject(targets, _) => {
            for (field, target) in targets {
                rename(target.get_or_insert_with(|| field.clone()));
            }
        }
        HirExpr::Match(scrutinee, arms) => {
            rename_uses(scrutinee, names, id);
            for (pattern, arm) in arms {
                let mut hidden = Vec::new();
                pattern_names(pattern, &mut hidden);
                let visible: Vec<_> = names
                    .iter()
                    .filter(|name| !hidden.contains(name))
                    .cloned()
                    .collect();
                rename_uses(arm, &visible, id);
            }
            return;
        }
        // It declares none of the names itself, see `lambda_declares`.
        HirExpr::Lambda(_, body, _) => {
            for stmt in std::sync::Arc::make_mut(body) {
                rename_in_stmt(stmt, names, id);
            }
        }
        _ => {}
    }
    each_operand(expr, &mut |operand| rename_uses(operand, names, id));
}

fn rename_in_stmt(stmt: &mut HirStmt, names: &[String], id: usize) {
    each_part(stmt, &mut |part| match part {
        Part::Stmt(stmt) => rename_in_stmt(stmt, names, id),
        Part::Expr(expr) => rename_uses(expr, names, id),
    });
}

/// The direct operands of an expression. The body of a lambda is not one.
pub(super) fn each_operand(expr: &mut HirExpr, visit: &mut dyn FnMut(&mut HirExpr)) {
    match expr {
        HirExpr::Literal(_)
        | HirExpr::LoadVar(_)
        | HirExpr::This
        | HirExpr::Super
        | HirExpr::Lambda(..) => {}
        HirExpr::BinaryOp(a, _, b) | HirExpr::Index(a, b) | HirExpr::Range(a, b, _) => {
            visit(a);
            visit(b);
        }
        HirExpr::UnaryOp(_, a)
        | HirExpr::AssignTuple(_, a)
        | HirExpr::AssignObject(_, a)
        | HirExpr::MemberAccess(a, _)
        | HirExpr::StoreVar(_, a)
        | HirExpr::Await(a)
        | HirExpr::Spawn(a)
        | HirExpr::Spread(a)
        | HirExpr::OptionalGet(a, _)
        | HirExpr::NonNull(a)
        | HirExpr::Update(a, ..)
        | HirExpr::Format(a, _)
        | HirExpr::Borrow(a, _)
        | HirExpr::BorrowImmut(a)
        | HirExpr::BorrowMut(a)
        | HirExpr::Deref(a)
        | HirExpr::Share(a)
        | HirExpr::Downgrade(a)
        | HirExpr::Alloc(_, a)
        | HirExpr::Free(a)
        | HirExpr::Move(a)
        | HirExpr::Cast(a, _) => visit(a),
        HirExpr::SetMember(a, _, b) => {
            visit(a);
            visit(b);
        }
        HirExpr::Conditional(a, b, c) => {
            visit(a);
            visit(b);
            visit(c);
        }
        HirExpr::Call(callee, args, _) => {
            visit(callee);
            args.iter_mut().for_each(visit);
        }
        HirExpr::MethodCall(object, _, args) => {
            visit(object);
            args.iter_mut().for_each(visit);
        }
        HirExpr::ArrayLiteral(items)
        | HirExpr::SetLiteral(items)
        | HirExpr::TupleLiteral(items)
        | HirExpr::NewInstance(_, items) => items.iter_mut().for_each(visit),
        HirExpr::DictLiteral(entries) => {
            for (key, value) in entries {
                visit(key);
                visit(value);
            }
        }
        HirExpr::ObjectLiteral(fields) | HirExpr::StructLiteral(_, fields) => {
            fields.iter_mut().for_each(|(_, value)| visit(value));
        }
        HirExpr::Match(scrutinee, arms) => {
            visit(scrutinee);
            arms.iter_mut().for_each(|(_, body)| visit(body));
        }
    }
}

/// Every identifier in the code of `stmt`, whatever it stands for.
pub(super) fn mentioned(stmt: &HirStmt, names: &mut HashSet<String>) {
    // The debug form names every variable as a quoted string, including in
    // constructs added later. Extra names only prevent a replacement.
    quoted(&format!("{stmt:?}"), names);
}

pub(super) fn mentioned_in(expr: &HirExpr, names: &mut HashSet<String>) {
    quoted(&format!("{expr:?}"), names);
}

fn quoted(text: &str, names: &mut HashSet<String>) {
    names.extend(text.split('"').map(str::to_string));
}
