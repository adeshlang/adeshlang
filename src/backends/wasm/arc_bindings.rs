//! Scalar replacement of local ARC bindings in statically resolved closures.
//! Inline known calls, but leave binding updates and observer tests as WASM
//! locals and arithmetic. No pointers or host ARC handles cross the ABI.
//! An unmodeled operation declines the entire transformation.

use crate::execution::runtime_core::env::closure_names;
use crate::parsing::ast::{
    Expr, ExprKind as E, Function, Stmt, StmtKind as S, TokenKind as T, Value,
};
use crate::utils::collections::FastMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

type Scope = FastMap<String, Local>;

#[derive(Clone)]
enum Local {
    Binding(Rc<Slot>),
    Closure(Arc<Vec<Stmt>>, Rc<Scope>),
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
    fn emit(&mut self, kind: S) {
        self.output.push(Stmt {
            kind,
            span: Default::default(),
        });
    }

    fn temp(&mut self, value: Expr, boolean: bool) -> String {
        let prefix = if boolean { "@arc.bool." } else { "@arc.word." };
        let name = format!("{prefix}{}", self.output.len());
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
            E::Variable(name) => scope.get(name).cloned(),
            E::Grouping(inner) => self.eval(inner, scope),
            E::Binary(a, op, b) => {
                let left = self.scalar(a, scope)?;
                let right = self.scalar(b, scope)?;
                Some(Local::Scalar(binary(left, op.clone(), right)))
            }
            E::Fn(params, body, false) if params.is_empty() => {
                let names = closure_names(params, body)?;
                let captures = scope
                    .iter()
                    .filter(|(n, _)| names.contains(*n))
                    .map(|(n, v)| (n.clone(), v.clone()))
                    .collect();
                self.used_closure = true;
                Some(Local::Closure(body.clone(), Rc::new(captures)))
            }
            E::Call(callee, args, _) if args.is_empty() => {
                if let E::Get(receiver, method) = &callee.kind {
                    let target = binding(scope, receiver)?;
                    let result = match method.as_str() {
                        "is_alive" => binary(self.count(target, false)?, T::Greater, number(0)),
                        "strong_count" => self.count(target, false)?,
                        "weak_count" => self.count(target, true)?,
                        _ => return None,
                    };
                    return Some(Local::Scalar(result));
                }
                let name = variable(callee)?;
                let (body, inner) = match scope.get(name) {
                    Some(Local::Closure(body, captures)) => {
                        (body.clone(), captures.as_ref().clone())
                    }
                    None => {
                        let f = self.functions.get(name)?;
                        if f.is_async || !f.params.is_empty() {
                            return None;
                        }
                        (f.body.clone(), Scope::default())
                    }
                    _ => return None,
                };
                if self.depth >= 24 {
                    return None;
                }
                self.depth += 1;
                let result = self.block(&body, inner);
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

    fn block(&mut self, body: &[Stmt], mut scope: Scope) -> Option<Local> {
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
                        Local::Scalar(v) => Local::Scalar(self.snapshot(v)),
                        other => other,
                    };
                    (name, value)
                }
                S::Return(Some(e)) => {
                    return Some(match self.eval(e, &scope)? {
                        Local::Scalar(v) => Local::Scalar(self.snapshot(v)),
                        value => value,
                    });
                }
                S::ExprStmt(e) => {
                    match &e.kind {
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
                            let Local::Binding(dst) = scope.get(name)? else {
                                return None;
                            };
                            let src = binding(&scope, rhs)?;
                            if dst.weak != src.weak {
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
        Some(Local::Scalar(expr(E::Literal(Value::Null))))
    }
}

pub(super) fn lower(program: &mut [Stmt]) {
    let functions: FastMap<_, _> = program
        .iter()
        .filter_map(|s| match &s.kind {
            S::Function(f, _) => Some((f.name.clone(), f.clone())),
            _ => None,
        })
        .collect();
    if !functions.values().any(|f| {
        f.body
            .iter()
            .any(|s| matches!(s.kind, S::ShareDeclaration(..)))
    }) {
        return;
    }
    for stmt in program {
        let S::Function(f, _) = &mut stmt.kind else {
            continue;
        };
        if f.is_async
            || !f.params.is_empty()
            || f.body.iter().any(|s| matches!(s.kind, S::Return(_)))
        {
            continue;
        }
        let mut lower = Lower {
            functions: &functions,
            slots: Vec::new(),
            output: Vec::new(),
            depth: 0,
            budget: 4096,
            used_closure: false,
        };
        if lower.block(&f.body, Scope::default()).is_some()
            && lower.used_closure
            && !lower.slots.is_empty()
        {
            f.body = Arc::new(lower.output);
        }
    }
}
