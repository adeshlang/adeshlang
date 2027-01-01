//! Which local variables hold a value that something else keeps.
//!
//! The JIT engines do not count the owners of a value: the scope that declares
//! a variable releases what it holds. That is wrong when a closure, a field, a
//! variable of the module, or the result of the function still refers to the
//! value, so such a variable must not be released.
//!
//! The analysis goes by name and errs on the side of keeping. Containers copy
//! what is put into them, so an element is not kept.

use crate::parsing::hir::{BinOp, HirClass, HirExpr, HirFunction, HirModule, HirStmt};
use std::collections::{HashMap, HashSet};

/// Which parameters the functions of a module keep, by position.
#[derive(Debug, Clone, Default)]
pub struct KeptValues {
    functions: HashMap<String, Vec<bool>>,
    factories: HashSet<String>,
    /// By the name of the method, for all classes together. Constructors are
    /// among them.
    methods: HashMap<String, Vec<bool>>,
}

/// The name of every constructor after parsing.
const CONSTRUCTOR: &str = "__ctor__";

struct Body<'a> {
    name: &'a str,
    is_method: bool,
    params: Vec<&'a str>,
    statements: &'a [HirStmt],
}

// An immediate catch returning its own freshly thrown instance transfers
// the exception owner to the caller. Don't infer ownership for other exits.
fn returns_caught_constructor(body: &[HirStmt]) -> bool {
    let [
        HirStmt::TryCatch {
            try_block,
            error_name,
            catch_block,
        },
    ] = body
    else {
        return false;
    };
    fn single(stmt: &HirStmt) -> Option<&HirStmt> {
        match stmt {
            HirStmt::Block(items) => match items.as_slice() {
                [only] => Some(only),
                _ => None,
            },
            other => Some(other),
        }
    }
    matches!(
        single(try_block),
        Some(HirStmt::Throw(HirExpr::NewInstance(..)))
    ) && matches!(single(catch_block), Some(HirStmt::Return(Some(HirExpr::LoadVar(name)))) if name == error_name)
}

impl KeptValues {
    pub fn returns_fresh(&self, expr: &HirExpr, shadowed: impl FnOnce(&str) -> bool) -> bool {
        matches!(expr, HirExpr::Call(callee, ..) if matches!(&**callee, HirExpr::LoadVar(name)
            if self.factories.contains(name) && !shadowed(name)))
    }

    pub fn of(module: &HirModule) -> Self {
        let mut bodies = Vec::new();
        for function in &module.functions {
            bodies.push(function_body(function, false));
        }
        for class in &module.classes {
            add_class(class, &mut bodies);
        }
        for statement in &module.statements {
            match statement {
                HirStmt::ClassDef(class) => add_class(class, &mut bodies),
                HirStmt::Extend { methods, .. } => {
                    bodies.extend(methods.iter().map(|method| function_body(method, true)));
                }
                _ => {}
            }
        }
        let mut kept = KeptValues::default();
        let mut seen = HashSet::new();
        for function in &module.functions {
            // An overloaded name or arbitrary return expression may alias a
            // caller's object. Transfer only a proven fresh instance.
            if !seen.insert(&function.name) {
                kept.factories.remove(&function.name);
            } else if !function.is_async
                && function.decorators.is_empty()
                && (matches!(
                    function.body.as_slice(),
                    [HirStmt::Return(Some(HirExpr::NewInstance(..)))]
                ) || returns_caught_constructor(&function.body))
            {
                kept.factories.insert(function.name.clone());
            }
        }
        for body in &bodies {
            // A call of a function that is known to keep nothing yet.
            kept.known(body.is_method)
                .entry(body.name.to_string())
                .or_default();
        }
        // Each round finds functions that pass a value on to those of the last.
        loop {
            let mut changed = false;
            for body in &bodies {
                let names = kept.names(body.statements, &body.params, true);
                let positions = kept
                    .known(body.is_method)
                    .get_mut(body.name)
                    .expect("inserted above");
                positions.resize(positions.len().max(body.params.len()), false);
                for (position, param) in positions.iter_mut().zip(&body.params) {
                    if !*position && names.contains(*param) {
                        *position = true;
                        changed = true;
                    }
                }
            }
            if !changed {
                return kept;
            }
        }
    }

    fn known(&mut self, is_method: bool) -> &mut HashMap<String, Vec<bool>> {
        if is_method {
            &mut self.methods
        } else {
            &mut self.functions
        }
    }

    /// The variables of a function that its scopes must not release. A plain
    /// `return x` is not a reason: that path leaves `x` alone by itself.
    pub fn locals_of(&self, statements: &[HirStmt], params: &[&str]) -> HashSet<String> {
        self.names(statements, params, false)
    }

    fn names(&self, statements: &[HirStmt], params: &[&str], returned: bool) -> HashSet<String> {
        let mut walk = Walk {
            values: self,
            locals: params.iter().map(|param| param.to_string()).collect(),
            closures: HashSet::new(),
            kept: HashSet::new(),
            holds: Vec::new(),
            returned,
            caught: HashSet::new(),
            assigned: HashSet::new(),
        };
        for statement in statements {
            declare(statement, &mut walk.locals, &mut walk.closures);
            caught_names(statement, &mut walk.caught);
        }
        for statement in statements {
            walk.statement(statement);
        }
        // The scope of a `catch` ends before those of the variables around it.
        // One inside of it that also holds the value ends with it.
        let mut caught = std::mem::take(&mut walk.caught);
        close_over(
            &mut caught,
            walk.holds.iter().map(|(holder, held)| (held, holder)),
        );
        let mut assigned = std::mem::take(&mut walk.assigned);
        close_over(
            &mut assigned,
            walk.holds.iter().map(|(holder, held)| (holder, held)),
        );
        walk.kept.extend(assigned.intersection(&caught).cloned());
        // What a kept variable holds is kept too.
        let holds = walk.holds.iter().map(|(holder, held)| (holder, held));
        close_over(&mut walk.kept, holds);
        walk.kept
    }
}

fn function_body(function: &HirFunction, is_method: bool) -> Body<'_> {
    let params = function.params.iter().map(|(name, ..)| name.as_str());
    Body {
        name: &function.name,
        is_method,
        // The receiver is not among the arguments of a call.
        params: params
            .filter(|name| !is_method || *name != "this")
            .collect(),
        statements: &function.body,
    }
}

fn add_class<'a>(class: &'a HirClass, bodies: &mut Vec<Body<'a>>) {
    for method in class.methods.iter().chain(&class.static_methods) {
        let params = method.params.iter().map(|(name, _)| name.as_str());
        let params: Vec<_> = params.filter(|name| *name != "this").collect();
        bodies.push(Body {
            name: &method.name,
            is_method: true,
            params,
            statements: &method.body,
        });
    }
}

struct Walk<'a> {
    values: &'a KeptValues,
    locals: HashSet<String>,
    /// Variables that hold a closure from their declaration on.
    closures: HashSet<String>,
    kept: HashSet<String>,
    /// A variable, and one whose value it may refer to.
    holds: Vec<(String, String)>,
    /// Whether the result of the function counts as keeping.
    returned: bool,
    /// Variables that hold what a `catch` got.
    caught: HashSet<String>,
    /// Variables whose value was assigned to another one after its declaration.
    assigned: HashSet<String>,
}

impl Walk<'_> {
    fn statement(&mut self, statement: &HirStmt) {
        match statement {
            HirStmt::Let {
                name,
                init: Some(init),
                ..
            } => self.assign(name, init),
            HirStmt::Assign { target, value, .. } => {
                self.place(target, value);
                self.expression(target);
                self.expression(value);
            }
            HirStmt::Return(Some(value)) => {
                match value {
                    // What it refers to leaves with it.
                    HirExpr::LoadVar(name) if !self.returned => {
                        let held = self.holds.iter().filter(|(holder, _)| holder == name);
                        let held: Vec<_> = held.map(|(_, held)| held.clone()).collect();
                        self.kept.extend(held);
                    }
                    _ => self.keep(value),
                }
                self.expression(value);
            }
            HirStmt::FunctionDef { body, .. } => {
                let mut names = HashSet::new();
                body.iter().for_each(|s| names_in_statement(s, &mut names));
                self.kept.extend(names);
            }
            _ => {
                for expression in expressions_of(statement) {
                    self.expression(expression);
                }
            }
        }
        for inner in statements_of(statement) {
            self.statement(inner);
        }
    }

    fn assign(&mut self, name: &str, value: &HirExpr) {
        for held in value_names(value) {
            self.holds.push((name.to_string(), held));
        }
        self.expression(value);
    }

    fn place(&mut self, target: &HirExpr, value: &HirExpr) {
        match target {
            HirExpr::LoadVar(name) if self.locals.contains(name) => {
                for held in value_names(value) {
                    self.assigned.insert(held.clone());
                    self.holds.push((name.clone(), held));
                }
            }
            HirExpr::Index(..) => self.keep_closures(value),
            _ => self.keep(value),
        }
    }

    fn keep(&mut self, value: &HirExpr) {
        self.kept.extend(value_names(value));
    }

    /// Put `value` into a container, which copies all but closures.
    fn keep_closures(&mut self, value: &HirExpr) {
        match value {
            HirExpr::LoadVar(name) if !self.closures.contains(name) => {}
            _ if matches!(value, HirExpr::LoadVar(_) | HirExpr::Lambda(..)) => self.keep(value),
            _ => {}
        }
    }

    fn arguments(&mut self, keeps: Option<&Vec<bool>>, is_unknown: bool, args: &[HirExpr]) {
        for (i, arg) in args.iter().enumerate() {
            let is_kept = keeps.map_or(is_unknown, |keeps| keeps.get(i) == Some(&true));
            if is_kept || matches!(arg, HirExpr::Spread(_)) && keeps.is_some() {
                self.keep(arg);
            }
        }
    }

    fn expression(&mut self, expression: &HirExpr) {
        match expression {
            HirExpr::Call(callee, args, _) => {
                let values = self.values;
                match &**callee {
                    HirExpr::Super => self.arguments(values.methods.get(CONSTRUCTOR), false, args),
                    HirExpr::LoadVar(name) if name == "super" => {
                        self.arguments(values.methods.get(CONSTRUCTOR), false, args);
                    }
                    HirExpr::LoadVar(name) if !self.locals.contains(name) => {
                        self.arguments(values.functions.get(name), false, args);
                    }
                    // A closure may keep anything.
                    _ => self.arguments(None, true, args),
                }
            }
            HirExpr::MethodCall(_, name, args) => {
                let keeps = self.values.methods.get(name);
                self.arguments(keeps, false, args);
                if keeps.is_none() {
                    // A container that gets a closure keeps it.
                    let adds =
                        matches!(name.as_str(), "push" | "add" | "append" | "insert" | "set");
                    args.iter()
                        .filter(|_| adds)
                        .for_each(|arg| self.keep_closures(arg));
                }
            }
            HirExpr::NewInstance(_, args) => {
                self.arguments(self.values.methods.get(CONSTRUCTOR), false, args);
            }
            HirExpr::SetMember(_, _, value) | HirExpr::Spawn(value) => {
                self.keep(value);
                if matches!(expression, HirExpr::Spawn(_)) {
                    let mut names = HashSet::new();
                    names_in(value, &mut names);
                    self.kept.extend(names);
                }
            }
            HirExpr::StoreVar(name, value) => {
                self.place(&HirExpr::LoadVar(name.clone()), value);
            }
            HirExpr::ArrayLiteral(_)
            | HirExpr::SetLiteral(_)
            | HirExpr::TupleLiteral(_)
            | HirExpr::DictLiteral(_)
            | HirExpr::ObjectLiteral(_)
            | HirExpr::StructLiteral(..) => {
                for element in children(expression) {
                    self.keep_closures(element);
                }
            }
            // What the closure itself does with its captures.
            HirExpr::Lambda(_, body, _) => body.iter().for_each(|s| self.statement(s)),
            _ => {}
        }
        for child in children(expression) {
            self.expression(child);
        }
    }
}

/// The variables whose value `expression` may evaluate to, or refer to.
fn value_names(expression: &HirExpr) -> Vec<String> {
    let mut names = Vec::new();
    add_value_names(expression, &mut names);
    names
}

fn add_value_names(expression: &HirExpr, names: &mut Vec<String>) {
    match expression {
        HirExpr::LoadVar(name) => names.push(name.clone()),
        HirExpr::Lambda(..) => {
            let mut captured = HashSet::new();
            names_in(expression, &mut captured);
            names.extend(captured);
        }
        HirExpr::Conditional(_, a, b)
        | HirExpr::BinaryOp(a, BinOp::And | BinOp::Or | BinOp::NullCoalesce, b) => {
            add_value_names(a, names);
            add_value_names(b, names);
        }
        HirExpr::Match(_, arms) => {
            for (_, arm) in arms {
                add_value_names(arm, names);
            }
        }
        HirExpr::Cast(inner, _)
        | HirExpr::Move(inner)
        | HirExpr::NonNull(inner)
        | HirExpr::Spread(inner)
        | HirExpr::StoreVar(_, inner)
        | HirExpr::Borrow(inner, _)
        | HirExpr::BorrowImmut(inner)
        | HirExpr::BorrowMut(inner)
        | HirExpr::Deref(inner) => add_value_names(inner, names),
        _ => {}
    }
}

pub(super) fn names_in(expression: &HirExpr, names: &mut HashSet<String>) {
    if let HirExpr::LoadVar(name) = expression {
        names.insert(name.clone());
    }
    if let HirExpr::Lambda(_, body, _) = expression {
        body.iter().for_each(|s| names_in_statement(s, names));
    }
    for child in children(expression) {
        names_in(child, names);
    }
}

fn names_in_statement(statement: &HirStmt, names: &mut HashSet<String>) {
    for expression in expressions_of(statement) {
        names_in(expression, names);
    }
    for inner in statements_of(statement) {
        names_in_statement(inner, names);
    }
}

fn declare(statement: &HirStmt, locals: &mut HashSet<String>, closures: &mut HashSet<String>) {
    match statement {
        HirStmt::Let { name, init, .. } => {
            locals.insert(name.clone());
            if matches!(init, Some(HirExpr::Lambda(..))) {
                closures.insert(name.clone());
            }
        }
        HirStmt::LetTuple { names, .. } => locals.extend(names.iter().cloned()),
        HirStmt::ForIn { var, .. } => {
            locals.insert(var.clone());
        }
        HirStmt::TryCatch { error_name, .. } => {
            locals.insert(error_name.clone());
        }
        _ => {}
    }
    for inner in statements_of(statement) {
        declare(inner, locals, closures);
    }
}

/// Add the second name of each pair whose first name is in `names`.
fn close_over<'a>(
    names: &mut HashSet<String>,
    pairs: impl Iterator<Item = (&'a String, &'a String)> + Clone,
) {
    loop {
        let before = names.len();
        for (from, to) in pairs.clone() {
            if names.contains(from) {
                names.insert(to.clone());
            }
        }
        if names.len() == before {
            return;
        }
    }
}

fn caught_names(statement: &HirStmt, names: &mut HashSet<String>) {
    if let HirStmt::TryCatch { error_name, .. } = statement {
        names.insert(error_name.clone());
    }
    for inner in statements_of(statement) {
        caught_names(inner, names);
    }
}

/// The statements directly inside `statement`.
pub(super) fn statements_of(statement: &HirStmt) -> Vec<&HirStmt> {
    match statement {
        HirStmt::If {
            then_branch,
            else_branch,
            ..
        } => std::iter::once(&**then_branch)
            .chain(else_branch.as_deref())
            .collect(),
        HirStmt::While { body, .. }
        | HirStmt::ForIn { body, .. }
        | HirStmt::Region { body, .. }
        | HirStmt::Defer(body)
        | HirStmt::Unsafe(body) => vec![body],
        HirStmt::Block(inner) => inner.iter().collect(),
        HirStmt::TryCatch {
            try_block,
            catch_block,
            ..
        } => vec![try_block, catch_block],
        HirStmt::FunctionDef { body, .. } => body.iter().collect(),
        _ => Vec::new(),
    }
}

/// The expressions directly inside `statement`.
pub(super) fn expressions_of(statement: &HirStmt) -> Vec<&HirExpr> {
    match statement {
        HirStmt::Let { init, .. } | HirStmt::LetTuple { init, .. } => init.iter().collect(),
        HirStmt::Assign { target, value, .. } => vec![target, value],
        HirStmt::Return(value) => value.iter().collect(),
        HirStmt::Expr(e) | HirStmt::Throw(e) | HirStmt::Jump(e) => vec![e],
        HirStmt::If { cond: e, .. }
        | HirStmt::While { cond: e, .. }
        | HirStmt::ForIn { iter: e, .. } => vec![e],
        _ => Vec::new(),
    }
}

/// The expressions directly inside `expression`. The body of a closure is not
/// among them.
pub(super) fn children(expression: &HirExpr) -> Vec<&HirExpr> {
    match expression {
        HirExpr::BinaryOp(a, _, b)
        | HirExpr::Index(a, b)
        | HirExpr::SetMember(a, _, b)
        | HirExpr::Range(a, b, _) => vec![a, b],
        HirExpr::Conditional(a, b, c) => vec![a, b, c],
        HirExpr::Call(callee, args, _) | HirExpr::MethodCall(callee, _, args) => {
            std::iter::once(&**callee).chain(args).collect()
        }
        HirExpr::ArrayLiteral(items)
        | HirExpr::SetLiteral(items)
        | HirExpr::TupleLiteral(items)
        | HirExpr::NewInstance(_, items) => items.iter().collect(),
        HirExpr::DictLiteral(entries) => entries.iter().flat_map(|(k, v)| [k, v]).collect(),
        HirExpr::ObjectLiteral(fields) | HirExpr::StructLiteral(_, fields) => {
            fields.iter().map(|(_, value)| value).collect()
        }
        HirExpr::Match(subject, arms) => std::iter::once(&**subject)
            .chain(arms.iter().map(|(_, arm)| arm))
            .collect(),
        HirExpr::UnaryOp(_, inner)
        | HirExpr::MemberAccess(inner, _)
        | HirExpr::OptionalGet(inner, _)
        | HirExpr::Format(inner, _)
        | HirExpr::Update(inner, _, _)
        | HirExpr::Borrow(inner, _)
        | HirExpr::Cast(inner, _)
        | HirExpr::Alloc(_, inner)
        | HirExpr::StoreVar(_, inner)
        | HirExpr::AssignTuple(_, inner)
        | HirExpr::AssignObject(_, inner)
        | HirExpr::Await(inner)
        | HirExpr::Spawn(inner)
        | HirExpr::Spread(inner)
        | HirExpr::NonNull(inner)
        | HirExpr::BorrowImmut(inner)
        | HirExpr::BorrowMut(inner)
        | HirExpr::Deref(inner)
        | HirExpr::Share(inner)
        | HirExpr::Downgrade(inner)
        | HirExpr::Free(inner)
        | HirExpr::Move(inner) => vec![inner],
        HirExpr::Literal(_)
        | HirExpr::LoadVar(_)
        | HirExpr::Lambda(..)
        | HirExpr::This
        | HirExpr::Super => Vec::new(),
    }
}
