//! Scalar replacement of local ARC bindings in closed callback graphs.
//! Inline known calls, but leave binding updates and observer tests as scalar
//! locals and arithmetic. No pointers or host ARC handles cross the ABI.
//! An unmodeled operation declines the entire transformation.

use crate::execution::runtime_core::env::closure_names;
use crate::parsing::ast::{
    Expr, ExprKind as E, Function, Stmt, StmtKind as S, TokenKind as T, Value,
};
use crate::utils::collections::FastMap;
use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;

type Scope = FastMap<String, Local>;

#[derive(Clone)]
enum Local {
    Binding(Rc<Slot>),
    Table(Rc<Vec<Local>>),
    CallbackSlot(Rc<RefCell<Local>>),
    Closure(Arc<Vec<Stmt>>, Rc<Scope>, Vec<String>),
    Scalar(Expr),
}

struct Slot {
    name: String,
    weak: bool,
}

struct Lower<'a> {
    functions: &'a FastMap<String, Function>,
    slots: Vec<Weak<Slot>>,
    output: Vec<Stmt>,
    depth: usize,
    budget: usize,
    used_closure: bool,
    next_temp: usize,
    incompatible: bool,
    path: std::slice::Iter<'a, bool>,
    split: Option<Expr>,
    in_branch: bool,
    guarded: bool,
    thrown: Option<Expr>,
}

fn expr(kind: E) -> Expr {
    Expr {
        kind,
        span: Default::default(),
    }
}

fn number(n: usize) -> Expr {
    expr(E::Literal(Value::Number(n as f64)))
}

fn binary(a: Expr, op: T, b: Expr) -> Expr {
    expr(E::Binary(Box::new(a), op, Box::new(b)))
}

fn variable(e: &Expr) -> Option<&str> {
    if let E::Variable(name) = &e.kind {
        Some(name)
    } else {
        None
    }
}

fn binding<'a>(scope: &'a Scope, e: &Expr) -> Option<&'a Slot> {
    match scope.get(variable(e)?)? {
        Local::Binding(slot) => Some(slot),
        _ => None,
    }
}

impl Lower<'_> {
    // A selection changes which lexical slots survive. Lower the continuation
    // separately for each choice, sharing all effects before the choice.
    fn choose(&mut self, cond: Expr) -> Option<bool> {
        if self.in_branch {
            return None;
        }
        if let Some(&taken) = self.path.next() {
            return Some(taken);
        }
        self.split = Some(cond);
        None
    }

    // Captures can themselves hold callbacks. Reject a back edge before
    // publishing it so the compiler never constructs a cyclic Rc graph.
    fn check_capture(
        &mut self,
        value: &Local,
        target: &Rc<RefCell<Local>>,
        depth: usize,
    ) -> Option<()> {
        self.budget = self.budget.checked_sub(1)?;
        let next = depth.checked_sub(1)?;
        match value {
            Local::CallbackSlot(slot) => {
                if Rc::ptr_eq(target, slot) {
                    return None;
                }
                self.check_capture(&slot.borrow(), target, next)?;
            }
            Local::Closure(_, captures, _) => {
                for item in captures.values() {
                    self.check_capture(item, target, next)?;
                }
            }
            Local::Table(items) => {
                for item in items.iter() {
                    self.check_capture(item, target, next)?;
                }
            }
            _ => {}
        }
        Some(())
    }

    fn emit(&mut self, kind: S) {
        self.output.push(Stmt {
            kind,
            span: Default::default(),
        });
    }

    fn temp(&mut self, value: Expr, boolean: bool) -> String {
        let prefix = if boolean { "@arc.bool." } else { "@arc.word." };
        let name = format!("{prefix}{}", self.next_temp);
        self.next_temp += 1;
        self.emit(S::Let(name.clone(), Some(value), None, false, false, false));
        name
    }

    fn slot(&mut self, init: Expr, weak: bool) -> Option<Local> {
        if self.slots.len() >= 256 {
            return None;
        }
        let slot = Rc::new(Slot {
            name: self.temp(init, false),
            weak,
        });
        self.slots.push(Rc::downgrade(&slot));
        Some(Local::Binding(slot))
    }

    // A lexical binding contributes one count however many sibling closures
    // name it. An escaped closure keeps only the slots it actually captures.
    fn count(&mut self, target: &Slot, weak: bool) -> Option<Expr> {
        self.budget = self.budget.checked_sub(self.slots.len())?;
        let mut sum = number(0);
        for slot in self
            .slots
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|s| s.weak == weak)
        {
            let same = binary(
                expr(E::Variable(slot.name.clone())),
                T::EqualEqual,
                expr(E::Variable(target.name.clone())),
            );
            sum = binary(sum, T::Plus, same);
        }
        Some(sum)
    }

    fn scalar(&mut self, e: &Expr, scope: &Scope) -> Option<Expr> {
        match self.eval(e, scope)? {
            Local::Scalar(value) => Some(value),
            _ => None,
        }
    }

    fn eval(&mut self, e: &Expr, scope: &Scope) -> Option<Local> {
        self.budget = self.budget.checked_sub(1)?;
        match &e.kind {
            E::Literal(Value::Number(_) | Value::Bool(_) | Value::Str(_)) => {
                Some(Local::Scalar(e.clone()))
            }
            E::Variable(name) => match scope.get(name)? {
                Local::CallbackSlot(slot) => Some(slot.borrow().clone()),
                value => Some(value.clone()),
            },
            E::Conditional(test, yes, no) => {
                let test = self.scalar(test, scope)?;
                let branch = if self.choose(test)? { yes } else { no };
                self.eval(branch, scope)
            }
            E::Array(items) => {
                let mut entries = Vec::new();
                for item in items {
                    entries.push(match self.eval(item, scope)? {
                        Local::Scalar(v) => Local::Scalar(self.snapshot(v)),
                        callback @ Local::Closure(..) => callback,
                        _ => return None,
                    });
                }
                Some(Local::Table(Rc::new(entries)))
            }
            E::Index(receiver, index) => {
                let Local::Table(entries) = self.eval(receiver, scope)? else {
                    return None;
                };
                // Each continuation has a concrete index after a runtime
                // choice. Never round, truncate or wrap an invalid subscript.
                let E::Literal(Value::Number(n)) = self.scalar(index, scope)?.kind else {
                    return None;
                };
                if n < 0.0 || n.fract() != 0.0 {
                    return None;
                }
                entries.get(n as usize).cloned()
            }
            E::Grouping(inner) => self.eval(inner, scope),
            // Implicit arithmetic or conversion failures need a real
            // exception handler. Only specialize explicit scalar throws.
            E::Binary(..) if self.guarded => None,
            E::Binary(a, op @ (T::AndAnd | T::OrOr | T::And | T::Or | T::NullCoalesce), b) => {
                let left = self.scalar(a, scope)?;
                let before = self.output.len();
                let right = self.scalar(b, scope)?;
                // Never hoist a conditional write into the eager prefix.
                (before == self.output.len())
                    .then(|| Local::Scalar(binary(left, op.clone(), right)))
            }
            E::Binary(a, op, b) => {
                let left = self.scalar(a, scope)?;
                // Lowering a call can emit writes to slots read by the left
                // operand. Evaluate those reads before inlining the call.
                let left = self.snapshot(left);
                let right = self.scalar(b, scope)?;
                Some(Local::Scalar(binary(left, op.clone(), right)))
            }
            E::Fn(params, body, false)
                if params
                    .iter()
                    .all(|(n, d, ty)| !n.starts_with("...") && d.is_none() && ty.is_none()) =>
            {
                let names = closure_names(params, body)?;
                let captures = scope
                    .iter()
                    .filter(|(n, _)| names.contains(*n))
                    .map(|(n, v)| (n.clone(), v.clone()))
                    .collect();
                self.used_closure = true;
                Some(Local::Closure(
                    body.clone(),
                    Rc::new(captures),
                    params.iter().map(|p| p.0.clone()).collect(),
                ))
            }
            E::Call(callee, args, _) => {
                if let E::Get(receiver, method) = &callee.kind {
                    if !args.is_empty() {
                        return None;
                    }
                    let target = binding(scope, receiver)?;
                    let result = match method.as_str() {
                        "is_alive" => binary(self.count(target, false)?, T::Greater, number(0)),
                        "strong_count" => self.count(target, false)?,
                        "weak_count" => self.count(target, true)?,
                        _ => return None,
                    };
                    return Some(Local::Scalar(result));
                }
                let (body, mut inner, params) = match variable(callee) {
                    Some(name) if !scope.contains_key(name) => {
                        let f = self.functions.get(name)?;
                        if f.is_async
                            || !f.decorators.is_empty()
                            || f.params
                                .iter()
                                .any(|(n, d, t)| n.starts_with("...") || d.is_some() || t.is_some())
                        {
                            return None;
                        }
                        (
                            f.body.clone(),
                            Scope::default(),
                            f.params.iter().map(|p| p.0.clone()).collect(),
                        )
                    }
                    _ => {
                        let Local::Closure(body, captures, params) = self.eval(callee, scope)?
                        else {
                            return None;
                        };
                        (body, captures.as_ref().clone(), params)
                    }
                };
                if params.len() != args.len() {
                    return None;
                }
                for (name, arg) in params.into_iter().zip(args) {
                    // A known callback carries the same lexical slots into
                    // the callee. A bare ARC argument needs ownership rules
                    // that this scalar pass does not model.
                    let input = match self.eval(arg, scope)? {
                        Local::Scalar(value) => Local::Scalar(self.snapshot(value)),
                        callback @ (Local::Closure(..) | Local::Table(_)) => callback,
                        Local::Binding(_) | Local::CallbackSlot(_) => return None,
                    };
                    inner.insert(name, input);
                }
                if self.depth >= 24 {
                    return None;
                }
                self.depth += 1;
                let result = self
                    .block(&body, inner)
                    .map(|ret| ret.unwrap_or_else(|| Local::Scalar(expr(E::Literal(Value::Null)))));
                self.depth -= 1;
                result
            }
            _ => None,
        }
    }

    fn snapshot(&mut self, value: Expr) -> Expr {
        let boolean = matches!(
            &value.kind,
            E::Binary(
                _,
                T::Greater
                    | T::Less
                    | T::EqualEqual
                    | T::BangEqual
                    | T::GreaterEqual
                    | T::LessEqual,
                _
            )
        );
        if matches!(&value.kind, E::Literal(_) | E::Variable(_)) {
            return value;
        }
        expr(E::Variable(self.temp(value, boolean)))
    }

    // Branches may update existing cells. A return from inside a branch
    // needs general control-flow lowering and cannot be flattened here.
    fn branch(&mut self, stmt: &Stmt, scope: &Scope) -> Option<Box<Stmt>> {
        let body = match &stmt.kind {
            S::Block(body) => body.as_slice(),
            _ => std::slice::from_ref(stmt),
        };
        if stmt.leaves_block() {
            return None;
        }
        let start = self.output.len();
        let previous = self.in_branch;
        self.in_branch = true;
        self.block(body, scope.clone())?;
        self.in_branch = previous;
        Some(Box::new(Stmt {
            kind: S::Block(self.output.split_off(start)),
            span: stmt.span.clone(),
        }))
    }

    fn block(&mut self, body: &[Stmt], mut scope: Scope) -> Option<Option<Local>> {
        for s in body {
            self.budget = self.budget.checked_sub(1)?;
            let (name, local) = match &s.kind {
                S::ShareDeclaration(d, false) if matches!(d.expr.kind, E::Literal(_)) => {
                    (&d.name, self.slot(number(self.slots.len() + 1), false)?)
                }
                S::WeakDeclaration(d, false) => {
                    let src = binding(&scope, &d.expr)?;
                    if src.weak {
                        return None;
                    }
                    (
                        &d.name,
                        self.slot(expr(E::Variable(src.name.clone())), true)?,
                    )
                }
                S::StrongDeclaration(d, false) => {
                    let src = binding(&scope, &d.expr)?;
                    if src.weak {
                        return None;
                    }
                    (
                        &d.name,
                        self.slot(expr(E::Variable(src.name.clone())), false)?,
                    )
                }
                S::Let(name, Some(init), ..) => {
                    let value = match self.eval(init, &scope)? {
                        callback @ Local::Closure(..) => {
                            Local::CallbackSlot(Rc::new(RefCell::new(callback)))
                        }
                        Local::Scalar(v) => Local::Scalar(self.snapshot(v)),
                        other => other,
                    };
                    (name, value)
                }
                S::Return(Some(e)) => {
                    return Some(Some(match self.eval(e, &scope)? {
                        Local::Scalar(v) => Local::Scalar(self.snapshot(v)),
                        value => value,
                    }));
                }
                S::TryCatch {
                    try_block,
                    err_name,
                    catch_block,
                } => {
                    let (S::Block(attempt), S::Block(handler)) =
                        (&try_block.kind, &catch_block.kind)
                    else {
                        return None;
                    };
                    // Lowering the protected body consumes its lexical scope.
                    // On a throw, drop those slots before lowering the handler.
                    // A declined transformation has no exception to consume.
                    let outer = self.guarded;
                    self.guarded = true;
                    let result = self.block(attempt, scope.clone());
                    self.guarded = outer;
                    let returned = if let Some(error) = self.thrown.take() {
                        let mut inner = scope.clone();
                        inner.insert(err_name.clone(), Local::Scalar(error));
                        self.block(handler, inner)?
                    } else {
                        result?
                    };
                    if returned.is_some() {
                        return Some(returned);
                    }
                    continue;
                }
                S::While { cond, body } => {
                    // Only lower tests which can be re-evaluated on the back
                    // edge without executing a hoisted effect.
                    let start = self.output.len();
                    let previous = self.in_branch;
                    self.in_branch = true;
                    let cond = self.scalar(cond, &scope)?;
                    self.in_branch = previous;
                    if start != self.output.len() {
                        return None;
                    }
                    let body = self.branch(body, &scope)?;
                    self.emit(S::While { cond, body });
                    continue;
                }
                S::If {
                    cond,
                    then_branch,
                    else_branch,
                } => {
                    let cond = self.scalar(cond, &scope)?;
                    if self.guarded
                        || (!self.in_branch
                            && scope.values().any(|v| matches!(v, Local::CallbackSlot(_))))
                        || then_branch.leaves_block()
                        || else_branch.as_ref().is_some_and(|b| b.leaves_block())
                    {
                        let selected = if self.choose(cond)? {
                            Some(then_branch)
                        } else {
                            else_branch.as_ref()
                        };
                        if let Some(stmt) = selected {
                            let body = match &stmt.kind {
                                S::Block(stmts) => stmts.as_slice(),
                                _ => std::slice::from_ref(stmt.as_ref()),
                            };
                            if let Some(value) = self.block(body, scope.clone())? {
                                return Some(Some(value));
                            }
                        }
                        continue;
                    }
                    let then_branch = self.branch(then_branch, &scope)?;
                    let else_branch = if let Some(other) = else_branch {
                        Some(self.branch(other, &scope)?)
                    } else {
                        None
                    };
                    self.emit(S::If {
                        cond,
                        then_branch,
                        else_branch,
                    });
                    continue;
                }
                S::ExprStmt(e) => {
                    match &e.kind {
                        E::Throw(value) if self.guarded && !self.in_branch => {
                            let value = self.scalar(value, &scope)?;
                            self.thrown = Some(self.snapshot(value));
                            return None;
                        }
                        E::Call(callee, args, _)
                            if matches!(variable(callee), Some("print" | "println")) =>
                        {
                            let mut values = Vec::new();
                            for arg in args {
                                let value = self.scalar(arg, &scope)?;
                                values.push(self.snapshot(value));
                            }
                            self.emit(S::ExprStmt(expr(E::Call(callee.clone(), values, vec![]))));
                        }
                        E::Call(..) => {
                            self.eval(e, &scope)?;
                        }
                        _ => {
                            let (name, rhs) = match &e.kind {
                                E::Assign(n, r) => (n.as_str(), r),
                                E::AssignOp(l, T::Equal, r) => (variable(l)?, r),
                                _ => return None,
                            };
                            if let Some(Local::CallbackSlot(slot)) = scope.get(name) {
                                if self.in_branch {
                                    return None;
                                }
                                let next @ Local::Closure(..) = self.eval(rhs, &scope)? else {
                                    return None;
                                };
                                self.check_capture(&next, slot, 48)?;
                                *slot.borrow_mut() = next;
                                continue;
                            }
                            let Local::Binding(dst) = scope.get(name)? else {
                                return None;
                            };
                            let src = binding(&scope, rhs)?;
                            if dst.weak != src.weak {
                                self.incompatible = true;
                                return None;
                            }
                            self.emit(S::ExprStmt(expr(E::AssignOp(
                                Box::new(expr(E::Variable(dst.name.clone()))),
                                T::Equal,
                                Box::new(expr(E::Variable(src.name.clone()))),
                            ))));
                        }
                    }
                    continue;
                }
                _ => return None,
            };
            if scope.insert(name.clone(), local).is_some() {
                return None;
            }
        }
        Some(None)
    }
}

/// Only replace a closed module when all executable entry statements
/// were lowered. In particular, never remove an exported function or
/// substitute a partial result for a call with unknown effects.
pub(crate) fn lower(program: &mut Vec<Stmt>) -> Result<bool, &'static str> {
    let changed = lower_closed(program, false)?;
    // The scalar backends cannot fall through to ordinary value captures:
    // doing so silently disconnects the original owner from the callback.
    if program.iter().any(|s| match &s.kind {
        S::Function(f, _) => f
            .body
            .iter()
            .any(|s| matches!(s.kind, S::ShareDeclaration(..) | S::WeakDeclaration(..))),
        S::ShareDeclaration(..) | S::WeakDeclaration(..) => true,
        _ => false,
    }) {
        let hir = crate::parsing::hir_lower::ast_to_hir(program, true)
            .map_err(|_| "cannot validate mutable ARC captures")?;
        if crate::backends::lir_lower::requires_arc_cells(&hir) {
            return Err("unresolved mutable ARC capture on scalar backend");
        }
    }
    Ok(changed)
}

pub(crate) fn lower_closed(
    program: &mut Vec<Stmt>,
    dynamic_only: bool,
) -> Result<bool, &'static str> {
    let mut functions = FastMap::default();
    let mut entry = Vec::new();
    let mut calls_main = false;
    let mut has_share = false;
    for stmt in program.iter() {
        match &stmt.kind {
            S::Function(f, false) if f.decorators.is_empty() => {
                has_share |= f
                    .body
                    .iter()
                    .any(|s| matches!(s.kind, S::ShareDeclaration(..)));
                if functions.insert(f.name.clone(), f.clone()).is_some() {
                    return Ok(false);
                }
            }
            S::Function(..) => return Ok(false),
            other => {
                calls_main |= matches!(other, S::ExprStmt(Expr { kind:E::Call(callee,_,_),.. }) if variable(callee)==Some("main"));
                has_share |= matches!(other, S::ShareDeclaration(..));
                entry.push(stmt.clone());
            }
        }
    }
    if !has_share {
        return Ok(false);
    }
    if !calls_main && functions.contains_key("main") {
        entry.push(Stmt {
            kind: S::ExprStmt(expr(E::Call(
                Box::new(expr(E::Variable("main".into()))),
                vec![],
                vec![],
            ))),
            span: Default::default(),
        });
    }
    if let Some(output) = specialize(
        &functions,
        &entry,
        &Scope::default(),
        &mut vec![],
        &mut 4096,
        dynamic_only,
    )? {
        let main = Function::new(
            "main".into(),
            vec![],
            vec![],
            Arc::new(output),
            None,
            None,
            false,
        );
        *program = vec![Stmt {
            kind: S::Function(main, false),
            span: Default::default(),
        }];
        return Ok(true);
    }
    // A module can contain classes, foreign code or typed functions that
    // cannot be inlined. Keep their ABI and specialize isolated regions
    // within each body. Only scalar parameters may cross this boundary.
    let mut changed = false;
    let mut budget = 4096;
    for stmt in program.iter_mut() {
        let S::Function(f, false) = &mut stmt.kind else {
            continue;
        };
        if f.is_async || !f.decorators.is_empty() || !f.type_params.is_empty() || f.is_test {
            continue;
        }
        let mut inputs = Scope::default();
        for (name, _, ty) in &f.params {
            if matches!(
                ty.as_deref(),
                Some("bool" | "int" | "i32" | "i64" | "float" | "f64")
            ) {
                inputs.insert(name.clone(), Local::Scalar(expr(E::Variable(name.clone()))));
            }
        }
        if inputs.len() != f.params.len() {
            continue;
        }
        // A suffix has no outgoing lexical uses. Never erase a return,
        // introduce an unbound local, or move effects past prior statements.
        for start in 0..f.body.len() {
            let tail = &f.body[start..];
            if budget == 0 || tail[0].leaves_block() {
                break;
            }
            if matches!(tail[0].kind, S::Let(..) | S::ShareDeclaration(..))
                && !tail.iter().any(Stmt::leaves_block)
                && let Some(output) = specialize(
                    &functions,
                    tail,
                    &inputs,
                    &mut vec![],
                    &mut budget,
                    dynamic_only,
                )?
            {
                let body = Arc::make_mut(&mut f.body);
                body.truncate(start);
                body.extend(output);
                changed = true;
                break;
            }
            match &tail[0].kind {
                S::ExprStmt(_) if inputs.is_empty() => (),
                S::Let(name, _, ..) if inputs.is_empty() && !functions.contains_key(name) => (),
                _ => break,
            }
        }
    }
    Ok(changed)
}

fn specialize(
    functions: &FastMap<String, Function>,
    entry: &[Stmt],
    inputs: &Scope,
    path: &mut Vec<bool>,
    budget: &mut usize,
    dynamic_only: bool,
) -> Result<Option<Vec<Stmt>>, &'static str> {
    let decisions = path.clone();
    let mut lower = Lower {
        functions,
        slots: vec![],
        output: vec![],
        depth: 0,
        budget: *budget,
        path: decisions.iter(),
        split: None,
        in_branch: false,
        guarded: false,
        thrown: None,
        used_closure: false,
        next_temp: 0,
        incompatible: false,
    };
    let complete = lower.block(entry, inputs.clone()).is_some();
    if lower.incompatible {
        return Err("incompatible assignment to mutable ARC capture");
    }
    *budget = lower.budget;
    let split = lower.split.take();
    let Some(cond) = split else {
        if dynamic_only {
            return Ok(None);
        }
        return Ok(
            (complete && lower.used_closure && !lower.slots.is_empty()).then_some(lower.output)
        );
    };
    if path.len() >= 12 {
        return Ok(None);
    }
    let mut branches = Vec::new();
    for taken in [true, false] {
        path.push(taken);
        let output = specialize(functions, entry, inputs, path, budget, false)?;
        path.pop();
        let Some(mut output) = output else {
            return Ok(None);
        };
        // Deterministic replay assigns identical temporaries up to this
        // condition. Keep the shared prefix once, even for effectful calls.
        branches.push(Box::new(Stmt {
            kind: S::Block(output.split_off(lower.output.len())),
            span: Default::default(),
        }));
    }
    let else_branch = branches.pop();
    lower.emit(S::If {
        cond,
        then_branch: branches.pop().unwrap(),
        else_branch,
    });
    Ok(Some(lower.output))
}

/// Keep the captures in the caller's frame when a fresh callback is
/// immediately consumed and returns one of its ARC bindings. The use of
/// the result can be arbitrarily far outside the scalar lowering region.
/// No environment is published and normal scope cleanup transfers the
/// returned binding exactly once.
pub(crate) fn localize_factories(program: &mut [Stmt]) -> bool {
    fn plain(f: &Function) -> bool {
        f.params.is_empty()
            && f.type_params.is_empty()
            && !f.is_async
            && f.decorators.is_empty()
            && !f.is_unsafe
            && !f.is_test
    }
    fn call_name(e: &Expr) -> Option<&str> {
        let E::Call(target, args, types) = &e.kind else {
            return None;
        };
        if !args.is_empty() || !types.is_empty() {
            return None;
        }
        variable(target)
    }
    fn local_body(consumer: &Function, functions: &FastMap<String, Function>) -> Option<Vec<Stmt>> {
        let [bind, tail] = consumer.body.as_slice() else {
            return None;
        };
        let S::Let(local, Some(init), None, false, ..) = &bind.kind else {
            return None;
        };
        let S::Return(Some(call)) = &tail.kind else {
            return None;
        };
        if call_name(call)? != local {
            return None;
        }
        let factory = functions.get(call_name(init)?)?;
        let (result, declarations) = factory.body.split_last()?;
        let S::Return(Some(Expr {
            kind: E::Fn(args, body, false),
            ..
        })) = &result.kind
        else {
            return None;
        };
        if !args.is_empty() || declarations.is_empty() || declarations.len() > 256 {
            return None;
        }
        let mut names = rustc_hash::FxHashSet::default();
        for stmt in declarations {
            let name = match &stmt.kind {
                S::ShareDeclaration(d, false) if matches!(d.expr.kind, E::Literal(_)) => &d.name,
                S::WeakDeclaration(d, false) if names.contains(variable(&d.expr)?) => &d.name,
                S::StrongDeclaration(d, false) if names.contains(variable(&d.expr)?) => &d.name,
                _ => return None,
            };
            if name == local || !names.insert(name.as_str()) {
                return None;
            }
        }
        let (ret, effects) = body.split_last()?;
        let S::Return(Some(value)) = &ret.kind else {
            return None;
        };
        if !names.contains(variable(value)?)
            || effects.is_empty()
            || effects.iter().any(|s| !matches!(s.kind, S::ExprStmt(_)))
            || closure_names(args, body)?.contains(local)
        {
            return None;
        }
        // Keep the call boundary (and therefore the exception and drop
        // behavior) but let the native return path take the captured result.
        let mut out = declarations.to_vec();
        let local_fn = expr(E::Fn(vec![], Arc::new(effects.to_vec()), false));
        out.push(Stmt {
            kind: S::Let(local.clone(), Some(local_fn), None, false, false, false),
            span: bind.span.clone(),
        });
        out.push(Stmt {
            kind: S::ExprStmt(call.clone()),
            span: tail.span.clone(),
        });
        out.push(ret.clone());
        Some(out)
    }
    let mut functions = FastMap::default();
    for stmt in program.iter() {
        match &stmt.kind {
            S::Function(f, false) if plain(f) => {
                if functions.insert(f.name.clone(), f.clone()).is_some() {
                    return false;
                }
            }
            S::Class(..) | S::ExprStmt(_) => {}
            _ => return false,
        }
    }
    let mut changed = false;
    for stmt in program {
        if let S::Function(f, false) = &mut stmt.kind
            && let Some(body) = local_body(f, &functions)
        {
            f.body = Arc::new(body);
            changed = true;
        }
    }
    changed
}
