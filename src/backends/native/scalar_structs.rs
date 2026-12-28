//! Replaces struct variables that never leave their function by one variable
//! for each field, and small arrays by one for each element.
//!
//! `let p = Point { x: 1, y: 2 }` becomes `let p.x: i64 = 1; let p.y: i64 = 2`,
//! and every `p.x` a use of that variable. A name with a dot cannot be written
//! in a program, so it hides nothing. The fields are then typed locals, checked
//! and optimized like any other.
//!
//! An array has to be made by a literal, and every index has to be one too. The
//! elements are named by their position.
//!
//! This is only done if nobody can tell: every use of the variable names one of
//! its fields, all fields are numbers or booleans, and no closure sees it.
//! Anything the pass does not know counts as a use of the whole variable.

use crate::parsing::hir::ArrayKind;
use crate::parsing::hir::{
    BinOp, HirClass, HirExpr, HirFunction, HirLiteral, HirModule, HirPattern, HirStmt, HirType,
    UnaryOp,
};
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
    let mut result: Option<HirModule> = None;
    for (i, function) in module.functions.iter().enumerate() {
        // The variables of an async function live in its frame.
        if function.is_async || !function.decorators.is_empty() {
            continue;
        }
        let params = function.params.iter().map(|(name, ty, _)| (name, ty));
        if let Some(body) = replace_in(params, &function.body, &structs) {
            result.get_or_insert_with(|| module.clone()).functions[i].body = Arc::new(body);
        }
    }
    for (i, class) in module.classes.iter().enumerate() {
        for (j, method) in class.methods.iter().enumerate() {
            if method.is_async {
                continue;
            }
            let params = method.params.iter().map(|(name, ty)| (name, ty));
            if let Some(body) = replace_in(params, &method.body, &structs) {
                let class = &mut result.get_or_insert_with(|| module.clone()).classes[i];
                class.methods[j].body = Arc::new(body);
            }
        }
    }
    result
}

/// The most elements that an array can have to be replaced.
const MAX_ELEMENTS: usize = 16;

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

fn replace_in<'p>(
    params: impl Iterator<Item = (&'p String, &'p Option<HirType>)>,
    body: &[HirStmt],
    structs: &HashMap<&str, &Fields>,
) -> Option<Vec<HirStmt>> {
    let mut body = body.to_vec();
    let mut search = Search {
        structs,
        found: HashMap::new(),
        rejected: HashSet::new(),
        numbers: HashMap::new(),
    };
    for (name, ty) in params {
        search.declare(name);
        search.note(name, ty.as_ref().filter(|_| !name.starts_with("...")));
    }
    body.iter_mut().for_each(|stmt| search.note_numbers(stmt));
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
    /// The variables that can only hold numbers of one type.
    numbers: HashMap<String, Option<HirType>>,
}

impl Search<'_> {
    fn declare(&mut self, name: &str) {
        self.rejected.insert(name.to_string());
    }

    /// There is a variable `name` of type `ty`. A second one of the name must
    /// have the same type.
    fn note(&mut self, name: &str, ty: Option<&HirType>) {
        let ty = match ty {
            Some(HirType::Int | HirType::I64) => Some(HirType::Int),
            Some(HirType::Float | HirType::F64) => Some(HirType::F64),
            _ => None,
        };
        let noted = self.numbers.entry(name.to_string()).or_insert(ty.clone());
        if *noted != ty {
            *noted = None;
        }
    }

    fn note_numbers(&mut self, stmt: &mut HirStmt) {
        match stmt {
            HirStmt::Let { name, ty, .. } => self.note(name, ty.as_ref()),
            HirStmt::ForIn {
                var,
                iter: HirExpr::Range(from, to, _),
                ..
            } if self.number(from) == Some(HirType::Int)
                && self.number(to) == Some(HirType::Int) =>
            {
                self.note(var, Some(&HirType::Int));
            }
            // Any other variable counts as unknown.
            _ => declared_names(stmt)
                .iter()
                .for_each(|name| self.note(name, None)),
        }
        each_part(stmt, &mut |part| match part {
            Part::Stmt(stmt) => self.note_numbers(stmt),
            Part::Expr(expr) => self.note_patterns(expr),
        });
    }

    fn note_patterns(&mut self, expr: &mut HirExpr) {
        if let HirExpr::Match(_, arms) = expr {
            let mut names = Vec::new();
            arms.iter().for_each(|(p, _)| pattern_names(p, &mut names));
            names.iter().for_each(|name| self.note(name, None));
        }
        each_operand(expr, &mut |operand| self.note_patterns(operand));
    }

    /// The type of a number, if it is certain without knowing the program.
    fn number(&self, expr: &HirExpr) -> Option<HirType> {
        match expr {
            HirExpr::Literal(HirLiteral::Float(_) | HirLiteral::F64(_)) => Some(HirType::F64),
            // Larger ones are big integers.
            HirExpr::Literal(HirLiteral::Int(n)) if n.unsigned_abs() < 1 << 53 => {
                Some(HirType::Int)
            }
            HirExpr::LoadVar(name) => self.numbers.get(name).cloned().flatten(),
            HirExpr::UnaryOp(UnaryOp::Neg, a) => self.number(a),
            HirExpr::BinaryOp(a, BinOp::Add | BinOp::Sub | BinOp::Mul, b) => {
                match (self.number(a)?, self.number(b)?) {
                    (HirType::Int, HirType::Int) => Some(HirType::Int),
                    _ => Some(HirType::F64),
                }
            }
            _ => None,
        }
    }

    /// The elements of an array of type `ty` made from `items`.
    fn elements(&self, ty: Option<&HirType>, items: &[HirExpr]) -> Option<Fields> {
        if items.is_empty() || items.len() > MAX_ELEMENTS {
            return None;
        }
        let element = match ty {
            Some(HirType::Array(element, ArrayKind::Dynamic)) => match &**element {
                HirType::Int | HirType::I64 | HirType::Float | HirType::F64 => (**element).clone(),
                _ => return None,
            },
            Some(_) => return None,
            None => self.number(&items[0])?,
        };
        let fits = |item: &HirExpr| match (self.number(item), &element) {
            (Some(HirType::Int), HirType::Int | HirType::I64) => true,
            (Some(HirType::F64), HirType::Float | HirType::F64) => true,
            _ => false,
        };
        items.iter().all(fits).then(|| {
            let names = (0..items.len()).map(|at| at.to_string());
            names.map(|name| (name, element.clone())).collect()
        })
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
        if let HirStmt::Let {
            name,
            ty,
            init: Some(HirExpr::ArrayLiteral(items)),
            is_borrowed: None | Some(false),
            is_atomic: false,
            ..
        } = stmt
            && !self.found.contains_key(name)
            && let Some(elements) = self.elements(ty.as_ref(), items)
        {
            items.iter_mut().for_each(|item| self.expr(item));
            self.found.insert(name.clone(), elements);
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
            if !self.fits(target, value) {
                let mut names = HashSet::new();
                mentioned_in(target, &mut names);
                self.rejected.extend(names);
            }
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
    fn is_field(&self, expr: &HirExpr) -> bool {
        self.found_field(expr).is_some()
    }

    fn found_field(&self, expr: &HirExpr) -> Option<&HirType> {
        let (name, field) = named_field(expr)?;
        let fields = self.found.get(name)?;
        let found = fields.iter().find(|(f, _)| *f == field);
        found.map(|(_, ty)| ty)
    }

    /// Whether `value` can be stored in `target` without a change to it that
    /// the array would not make. The fields of a struct are checked.
    fn fits(&self, target: &HirExpr, value: &HirExpr) -> bool {
        let is_element = matches!(target, HirExpr::Index(..));
        let ty = self.found_field(target);
        !is_element
            || match self.element_or_number(value) {
                Some(HirType::Int) => matches!(ty, Some(HirType::Int | HirType::I64)),
                Some(_) => matches!(ty, Some(HirType::Float | HirType::F64)),
                None => false,
            }
    }

    /// [`Self::number`] that knows the arrays, whose elements keep their type.
    fn element_or_number(&self, expr: &HirExpr) -> Option<HirType> {
        match expr {
            HirExpr::Index(..) => match self.found_field(expr)? {
                HirType::Int | HirType::I64 => Some(HirType::Int),
                _ => Some(HirType::F64),
            },
            HirExpr::BinaryOp(a, BinOp::Add | BinOp::Sub | BinOp::Mul, b) => {
                match (self.element_or_number(a)?, self.element_or_number(b)?) {
                    (HirType::Int, HirType::Int) => Some(HirType::Int),
                    _ => Some(HirType::F64),
                }
            }
            _ => self.number(expr),
        }
    }

    fn is_array(&self, name: &str) -> bool {
        self.found
            .get(name)
            .is_some_and(|fields| fields[0].0 == "0")
    }

    fn expr(&mut self, expr: &mut HirExpr) {
        if self.is_field(expr) || array_of_length(expr).is_some_and(|a| self.is_array(a)) {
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
        if let HirStmt::Let {
            name,
            init: Some(HirExpr::ArrayLiteral(items)),
            is_const,
            ..
        } = &mut stmt
            && let Some(elements) = self.found.get(name)
        {
            for ((at, ty), mut value) in elements.iter().zip(std::mem::take(items)) {
                self.expr(&mut value);
                out.push(HirStmt::Let {
                    name: variable(name, at),
                    ty: Some(ty.clone()),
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
        if let Some(elements) = array_of_length(expr).and_then(|name| self.found.get(name))
            && elements[0].0 == "0"
        {
            *expr = HirExpr::Literal(HirLiteral::Int(elements.len() as i64));
            return;
        }
        if let Some((name, field)) = named_field(expr)
            && self.found.contains_key(name)
        {
            *expr = HirExpr::LoadVar(variable(name, &field));
            return;
        }
        each_operand(expr, &mut |operand| self.expr(operand));
    }
}

/// The variable and the field of `variable.field` or `variable[0]`.
fn named_field(expr: &HirExpr) -> Option<(&str, String)> {
    let (object, field) = match expr {
        HirExpr::MemberAccess(object, field) => (object, field.clone()),
        HirExpr::Index(object, index) => match &**index {
            HirExpr::Literal(HirLiteral::Int(at)) if *at >= 0 => (object, at.to_string()),
            _ => return None,
        },
        _ => return None,
    };
    match &**object {
        HirExpr::LoadVar(name) => Some((name, field)),
        _ => None,
    }
}

/// The variable in `variable.length`.
fn array_of_length(expr: &HirExpr) -> Option<&str> {
    match expr {
        HirExpr::MemberAccess(object, field) if matches!(field.as_str(), "length" | "len") => {
            match &**object {
                HirExpr::LoadVar(name) => Some(name),
                _ => None,
            }
        }
        _ => None,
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

pub(crate) enum Part<'a> {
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
pub(crate) fn each_part(stmt: &mut HirStmt, visit: &mut dyn FnMut(Part)) {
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
/// `match`. An arm with a function or class that mentions one of them is left
/// as it is: the caller must cope.
pub(crate) fn rename_arm(pattern: &mut HirPattern, arm: &mut HirExpr, id: usize) {
    let mut names = Vec::new();
    pattern_names(pattern, &mut names);
    if names.is_empty() || names.iter().any(|name| names_in_lambda(arm, name)) {
        return;
    }
    let id = format!(".{id}");
    rename_pattern(pattern, &id);
    rename_uses(arm, &names, &id);
}

fn renamed(name: &str, id: &str) -> String {
    format!("{name}{id}")
}

fn rename_pattern(pattern: &mut HirPattern, id: &str) {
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

fn rename_uses(expr: &mut HirExpr, names: &[String], id: &str) {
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
        HirExpr::Lambda(params, body, _) => {
            params.iter_mut().for_each(|(name, _)| rename(name));
            for stmt in Arc::make_mut(body) {
                rename_everywhere(stmt, names, id);
            }
        }
        _ => {}
    }
    each_operand(expr, &mut |operand| rename_uses(operand, names, id));
}

/// Apply [`rename_hiding`] to all code of `module`.
pub(crate) fn rename_hiding_in_module(module: &mut HirModule) {
    let globals: HashSet<String> = module.statements.iter().flat_map(declared_names).collect();
    let method_code = |class: &mut HirClass, globals: &HashSet<String>| {
        for method in class.methods.iter_mut().chain(&mut class.static_methods) {
            let mut names = globals.clone();
            names.extend(method.params.iter().map(|(name, _)| name.clone()));
            rename_hiding(Arc::make_mut(&mut method.body).as_mut_slice(), &names);
        }
    };
    let function_code = |function: &mut HirFunction, globals: &HashSet<String>| {
        let mut names = globals.clone();
        names.extend(function.params.iter().map(|(name, ..)| name.clone()));
        rename_hiding(Arc::make_mut(&mut function.body).as_mut_slice(), &names);
    };
    for function in &mut module.functions {
        function_code(function, &globals);
    }
    for class in &mut module.classes {
        method_code(class, &globals);
    }
    for stmt in &mut module.statements {
        match stmt {
            HirStmt::ClassDef(class) => method_code(class, &globals),
            HirStmt::Extend { methods, .. } => {
                for method in methods {
                    function_code(method, &globals);
                }
            }
            HirStmt::FunctionDef { params, body, .. } => {
                let mut names = globals.clone();
                names.extend(params.iter().map(|(name, ..)| name.clone()));
                rename_hiding(Arc::make_mut(body).as_mut_slice(), &names);
            }
            _ => {}
        }
    }
    rename_hiding(&mut module.statements, &HashSet::new());
}

/// Give the variables of inner blocks that hide another one of the function
/// names of their own. For backends that keep one variable for each name.
/// `names` are the names around `stmts`, such as the parameters. The
/// declaration of a name that code of another function mentions stays.
fn rename_hiding(stmts: &mut [HirStmt], names: &HashSet<String>) {
    let mut names = names.clone();
    for stmt in stmts.iter() {
        names.extend(declared_names(stmt));
    }
    for stmt in stmts {
        rename_inside(stmt, &mut names);
    }
}

/// `names` are all names that the function has used so far.
fn rename_inside(stmt: &mut HirStmt, names: &mut HashSet<String>) {
    if is_opaque(stmt) {
        return;
    }
    // The variable of a `for` loop is an existing one of the name if there is.
    if let HirStmt::TryCatch {
        error_name,
        catch_block,
        ..
    } = stmt
    {
        rename_declared(error_name, &mut [&mut **catch_block], names);
    }
    if let HirStmt::Block(stmts) = stmt {
        for index in 0..stmts.len() {
            let (before, rest) = stmts.split_at_mut(index + 1);
            let mut rest: Vec<_> = rest.iter_mut().collect();
            match &mut before[index] {
                HirStmt::Let { name, .. } => rename_declared(name, &mut rest, names),
                HirStmt::LetTuple { names: parts, .. } => {
                    for name in parts.iter_mut().filter(|name| !name.starts_with("...")) {
                        rename_declared(name, &mut rest, names);
                    }
                }
                _ => {}
            }
            rename_inside(&mut before[index], names);
        }
        return;
    }
    each_part(stmt, &mut |part| match part {
        Part::Stmt(stmt) => rename_inside(stmt, names),
        Part::Expr(expr) => rename_in_lambdas(expr, names),
    });
}

fn rename_in_lambdas(expr: &mut HirExpr, names: &HashSet<String>) {
    if let HirExpr::Lambda(params, body, _) = expr {
        let mut names = names.clone();
        names.extend(params.iter().map(|(name, _)| name.clone()));
        rename_hiding(Arc::make_mut(body).as_mut_slice(), &names);
    }
    each_operand(expr, &mut |operand| rename_in_lambdas(operand, names));
}

/// Rename a variable whose declaration is `name` and that is visible in
/// `scope`, if the function has used the name before.
fn rename_declared(name: &mut String, scope: &mut [&mut HirStmt], names: &mut HashSet<String>) {
    if names.contains(name) && !scope.iter_mut().any(|stmt| names_in_opaque(stmt, name)) {
        let hiding = [name.clone()];
        let id = (1..)
            .map(|count| format!(":{count}"))
            .find(|id| !names.contains(&renamed(name, id)))
            .unwrap_or_default();
        *name = renamed(name, &id);
        for stmt in scope {
            rename_everywhere(stmt, &hiding, &id);
        }
    }
    names.insert(name.clone());
}

/// Whether a function or class inside of `stmt` mentions `name`.
fn names_in_opaque(stmt: &mut HirStmt, name: &str) -> bool {
    if is_opaque(stmt) {
        let mut names = HashSet::new();
        mentioned(stmt, &mut names);
        return names.contains(name);
    }
    let mut found = false;
    each_part(stmt, &mut |part| {
        found = found
            || match part {
                Part::Stmt(stmt) => names_in_opaque(stmt, name),
                Part::Expr(expr) => names_in_lambda(expr, name),
            };
    });
    found
}

fn names_in_lambda(expr: &mut HirExpr, name: &str) -> bool {
    let mut found = false;
    if let HirExpr::Lambda(_, body, _) = expr {
        let body = Arc::make_mut(body);
        found = body.iter_mut().any(|stmt| names_in_opaque(stmt, name));
    }
    each_operand(expr, &mut |operand| {
        found = found || names_in_lambda(operand, name)
    });
    found
}

/// Rename the uses of `names` in `stmt` and also their declarations, which
/// hide the renamed variable as they did before.
fn rename_everywhere(stmt: &mut HirStmt, names: &[String], id: &str) {
    let rename = |name: &mut String| {
        if names.contains(name) {
            *name = renamed(name, id);
        }
    };
    match stmt {
        HirStmt::Let { name, .. }
        | HirStmt::ForIn { var: name, .. }
        | HirStmt::TryCatch {
            error_name: name, ..
        } => rename(name),
        HirStmt::LetTuple { names, .. } => names.iter_mut().for_each(rename),
        _ => {}
    }
    each_part(stmt, &mut |part| match part {
        Part::Stmt(stmt) => rename_everywhere(stmt, names, id),
        Part::Expr(expr) => rename_uses(expr, names, id),
    });
}

/// The direct operands of an expression. The body of a lambda is not one.
pub(crate) fn each_operand(expr: &mut HirExpr, visit: &mut dyn FnMut(&mut HirExpr)) {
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
