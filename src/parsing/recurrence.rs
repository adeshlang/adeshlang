//! Dependency analysis for pure numeric recursion. Each slot holds a result at
//! a known distance behind the current input. Read an entire row before shifting
//! any slots so mutually recursive functions see the same previous state.
use super::ast::{Expr, ExprKind as E, Function, Stmt, StmtKind as S, TokenKind as T, Value};
use std::{collections::HashMap, sync::Arc};

fn integer(v: &Value) -> Option<i64> {
    match v {
        Value::U8(x) => Some(*x as i64),
        Value::U16(x) => Some(*x as i64),
        Value::U32(x) => Some(*x as i64),
        Value::I32(x) => Some(*x as i64),
        Value::I64(x) => Some(*x),
        Value::Number(x) if x.fract() == 0. && x.abs() <= (1u64 << 53) as f64 => Some(*x as i64),
        _ => None,
    }
}

fn constant(e: &Expr) -> Option<i64> {
    if let E::Literal(v) = &e.kind {
        integer(v)
    } else {
        None
    }
}

enum Term {
    Input,
    Constant(i64),
    Prior(usize, usize),
    Op(Box<Term>, T, Box<Term>),
}

impl Term {
    fn parse(e: &Expr, p: &str, mut deps: Option<&mut Vec<String>>) -> Option<Self> {
        match &e.kind {
            E::Variable(v) if v == p => Some(Self::Input),
            E::Literal(v) => Some(Self::Constant(integer(v)?)),
            E::Grouping(x) => Self::parse(x, p, deps),
            E::Binary(
                a,
                op @ (T::Plus | T::Minus | T::Star | T::Ampersand | T::Pipe | T::Caret),
                b,
            ) => Some(Self::Op(
                Box::new(Self::parse(a, p, deps.as_deref_mut())?),
                *op,
                Box::new(Self::parse(b, p, deps)?),
            )),
            E::Call(target, args, types) if types.is_empty() => {
                let deps = deps?;
                let E::Variable(name) = &target.kind else {
                    return None;
                };
                if name == p {
                    return None;
                }
                let [arg] = args.as_slice() else { return None };
                let E::Binary(a, T::Minus, b) = &arg.kind else {
                    return None;
                };
                if !matches!(&a.kind,E::Variable(v) if v==p) {
                    return None;
                }
                let distance = usize::try_from(constant(b)?).ok()?.checked_sub(1)?;
                let id = deps.iter().position(|v| v == name).unwrap_or_else(|| {
                    deps.push(name.clone());
                    deps.len() - 1
                });
                Some(Self::Prior(id, distance))
            }
            _ => None,
        }
    }

    fn widths(&self, slots: &mut [usize]) {
        match self {
            Self::Prior(id, k) => slots[*id] = slots[*id].max(k + 1),
            Self::Op(a, _, b) => {
                a.widths(slots);
                b.widths(slots);
            }
            _ => {}
        }
    }

    fn eval(&self, x: i64, rows: &[Vec<i64>]) -> Option<i64> {
        Some(match self {
            Self::Input => x,
            Self::Constant(n) => *n,
            Self::Prior(i, k) => rows[*i][*k],
            Self::Op(a, op, b) => {
                let (a, b) = (a.eval(x, rows)?, b.eval(x, rows)?);
                match op {
                    T::Plus => a.checked_add(b)?,
                    T::Minus => a.checked_sub(b)?,
                    T::Star => a.checked_mul(b)?,
                    T::Ampersand => a & b,
                    T::Pipe => a | b,
                    T::Caret => a ^ b,
                    _ => unreachable!(),
                }
            }
        })
    }
}

// A full traversal of a cycle of translations adds a constant and reduces
// the argument by a fixed period. Derive the residual exits for any cycle size.
struct Cycle {
    delta: i64,
    exits: Vec<i64>,
}
impl Cycle {
    fn derive(rows: &[Row], limit: i64) -> Option<Self> {
        fn translation(t: &Term) -> Option<(usize, usize, i64)> {
            match t {
                Term::Prior(i, k) => Some((*i, k + 1, 0)),
                Term::Op(a, op @ (T::Plus | T::Minus), b) => {
                    if let Some((i, k, x)) = translation(a) {
                        let Term::Constant(y) = **b else { return None };
                        Some((
                            i,
                            k,
                            if *op == T::Plus {
                                x.checked_add(y)?
                            } else {
                                x.checked_sub(y)?
                            },
                        ))
                    } else if *op == T::Plus {
                        let Term::Constant(x) = **a else { return None };
                        let (i, k, y) = translation(b)?;
                        Some((i, k, x.checked_add(y)?))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        }
        let mut exits = Vec::new();
        let (mut id, mut delta) = (0, 0i64);
        for _ in rows {
            let (next, width, add) = translation(&rows[id].next)?;
            delta = delta.checked_add(add)?;
            for offset in (0..width).rev() {
                exits.push(
                    rows[next]
                        .base
                        .eval(limit - offset as i64, &[])?
                        .checked_add(delta)?,
                );
            }
            id = next;
            if id == 0 {
                return Some(Self { delta, exits });
            }
        }
        None
    }
}

struct Row {
    base: Term,
    next: Term,
    width: usize,
}
pub(crate) struct Plan {
    // Retain identity for interpreter lookups, even across module reloads.
    body: Arc<Vec<Stmt>>,
    limit: i64,
    dynamic: bool,
    rows: Vec<Row>,
    cycle: Option<Cycle>,
}

fn returned(s: &Stmt) -> Option<&Expr> {
    match &s.kind {
        S::Block(b) if b.len() == 1 => returned(&b[0]),
        S::Return(Some(e)) => Some(e),
        _ => None,
    }
}

impl Plan {
    fn analyze(root: &Function, defs: &HashMap<&str, Option<&Function>>) -> Option<Self> {
        let mut deps = vec![root.name.clone()];
        let mut rows = Vec::new();
        let mut limit = None;
        while rows.len() < deps.len() {
            let f = (*defs.get(deps[rows.len()].as_str())?)?;
            let [(param, None, ty)] = f.params.as_slice() else {
                return None;
            };
            if f.is_async
                || f.is_unsafe
                || !f.decorators.is_empty()
                || !f.type_params.is_empty()
                || ty != &f.ret_type
                || ty != &root.ret_type
                || !matches!(ty.as_deref(), None | Some("i64" | "int"))
            {
                return None;
            }
            let (head, tail) = f.body.split_first()?;
            let S::If {
                cond,
                then_branch,
                else_branch,
            } = &head.kind
            else {
                return None;
            };
            let step = match (tail, else_branch) {
                ([s], None) => returned(s)?,
                ([], Some(s)) => returned(s)?,
                _ => return None,
            };
            let E::Binary(a, op, b) = &cond.kind else {
                return None;
            };
            if !matches!(&a.kind,E::Variable(v) if v==param) {
                return None;
            }
            let bound = match op {
                T::LessEqual => constant(b)?,
                T::Less => constant(b)?.checked_sub(1)?,
                _ => return None,
            };
            if bound == i64::MAX
                || bound < 0
                || limit.replace(bound).is_some_and(|old| old != bound)
            {
                return None;
            }
            let base = Term::parse(returned(then_branch)?, param, None)?;
            let next = Term::parse(step, param, Some(&mut deps))?;
            rows.push(Row {
                base,
                next,
                width: 0,
            });
        }
        let mut widths = vec![0; rows.len()];
        for row in &rows {
            row.next.widths(&mut widths)
        }
        // Require recursive dependencies, and bound generated code size.
        if widths.contains(&0) || widths.iter().try_fold(0usize, |a, b| a.checked_add(*b))? > 64 {
            return None;
        }
        for (r, w) in rows.iter_mut().zip(widths) {
            r.width = w;
        }
        Some(Self {
            body: root.body.clone(),
            limit: limit?,
            cycle: Cycle::derive(&rows, limit?),
            rows,
            dynamic: root.ret_type.is_none(),
        })
    }

    pub(crate) fn evaluate(&self, args: &[Value]) -> Option<Value> {
        let [arg] = args else { return None };
        let n = integer(arg)?;
        if n <= self.limit {
            return None;
        }
        if let Some(cycle) = &self.cycle {
            let x = n - self.limit - 1;
            let period = cycle.exits.len() as i64;
            let result = (x / period)
                .checked_mul(cycle.delta)?
                .checked_add(cycle.exits[(x % period) as usize])?;
            return if self.dynamic {
                (result.unsigned_abs() <= 1 << 53).then_some(Value::Number(result as f64))
            } else {
                Some(Value::I64(result))
            };
        }
        let mut slots = Vec::new();
        for row in &self.rows {
            let mut values = Vec::with_capacity(row.width);
            for k in 0..row.width {
                values.push(row.base.eval(self.limit - k as i64, &[])?)
            }
            slots.push(values);
        }
        let mut next = vec![0; slots.len()];
        for x in self.limit + 1..=n {
            for (v, row) in next.iter_mut().zip(&self.rows) {
                *v = row.next.eval(x, &slots)?;
                if self.dynamic && v.unsigned_abs() > 1 << 53 {
                    return None;
                }
            }
            for (row, v) in slots.iter_mut().zip(&next) {
                row.rotate_right(1);
                row[0] = *v;
            }
        }
        let answer = slots[0][0];
        Some(if self.dynamic {
            Value::Number(answer as f64)
        } else {
            Value::I64(answer)
        })
    }
}

fn slot(i: usize, k: usize) -> String {
    format!("$history{i}_{k}")
}
fn emit(t: &Term, x: &Expr) -> Expr {
    let kind = match t {
        Term::Input => return x.clone(),
        Term::Constant(n) => E::Literal(Value::I64(*n)),
        Term::Prior(i, k) => E::Variable(slot(*i, *k)),
        Term::Op(a, op, b) => E::Binary(Box::new(emit(a, x)), *op, Box::new(emit(b, x))),
    };
    Expr {
        kind,
        span: x.span.clone(),
    }
}

fn lower(f: &Function, plan: &Plan) -> Vec<Stmt> {
    let span = &f.body[0].span;
    let expr = |kind| Expr {
        kind,
        span: span.clone(),
    };
    let stmt = |kind| Stmt {
        kind,
        span: span.clone(),
    };
    let load = |name: &str| expr(E::Variable(name.into()));
    let lit = |v| expr(E::Literal(Value::I64(v)));
    let bin = |a: Expr, op, b: Expr| expr(E::Binary(Box::new(a), op, Box::new(b)));
    let bind = |name: &str, e| stmt(S::Let(name.into(), Some(e), None, false, false, false));
    let set = |name: &str, e| stmt(S::ExprStmt(expr(E::Assign(name.into(), Box::new(e)))));
    let ret = |e| stmt(S::Return(Some(e)));
    let repeat = |cond, body| {
        stmt(S::While {
            cond,
            body: Box::new(stmt(S::Block(body))),
        })
    };
    let arg = || load(&f.params[0].0);
    let limit = || lit(plan.limit);
    let mut guard = f.body[0].clone();
    if let S::If { else_branch, .. } = &mut guard.kind {
        *else_branch = None;
    }
    let mut body = vec![guard];
    if let Some(cycle) = &plan.cycle {
        if !plan.dynamic {
            let period = cycle.exits.len() as i64;
            body.push(bind("$offset", bin(arg(), T::Minus, lit(plan.limit + 1))));
            let offset = || load("$offset");
            if period > 1 {
                body.push(bind("$residue", bin(offset(), T::Percent, lit(period))));
            }
            if cycle.delta != 0 {
                body.push(bind(
                    "$shift",
                    bin(
                        bin(offset(), T::TildeSlash, lit(period)),
                        T::Star,
                        lit(cycle.delta),
                    ),
                ));
            }
            for (i, &v) in cycle.exits.iter().enumerate() {
                let value = if cycle.delta == 0 {
                    lit(v)
                } else {
                    bin(load("$shift"), T::Plus, lit(v))
                };
                if i + 1 == cycle.exits.len() {
                    body.push(ret(value))
                } else {
                    body.push(stmt(S::If {
                        cond: bin(load("$residue"), T::Less, lit(i as i64 + 1)),
                        then_branch: Box::new(ret(value)),
                        else_branch: None,
                    }))
                }
            }
            return body;
        }
    }
    let index = "$index";
    let count = "$remaining";
    if plan.dynamic {
        // Descend to the actual boundary so fractional inputs keep their offset.
        body.push(bind(index, bin(arg(), T::Plus, lit(0))));
        body.push(bind(count, lit(0)));
        body.push(repeat(
            bin(load(index), T::Greater, limit()),
            vec![
                set(index, bin(load(index), T::Minus, lit(1))),
                set(count, bin(load(count), T::Plus, lit(1))),
            ],
        ));
    } else {
        body.push(bind(index, limit()));
        body.push(bind(count, bin(arg(), T::Minus, limit())));
    }
    let mut steps = vec![set(index, bin(load(index), T::Plus, lit(1)))];
    for (i, row) in plan.rows.iter().enumerate() {
        for k in 0..row.width {
            let x = bin(load(index), T::Minus, lit(k as i64));
            body.push(bind(&slot(i, k), emit(&row.base, &x)));
        }
        let value = emit(&row.next, &load(index));
        steps.push(bind(&format!("$next{i}"), bin(value, T::Plus, lit(0))));
    }
    for (i, row) in plan.rows.iter().enumerate() {
        for k in (1..row.width).rev() {
            steps.push(set(
                &slot(i, k),
                bin(load(&slot(i, k - 1)), T::Plus, lit(0)),
            ));
        }
        steps.push(set(&slot(i, 0), load(&format!("$next{i}"))));
    }
    steps.push(set(count, bin(load(count), T::Minus, lit(1))));
    body.push(repeat(bin(load(count), T::Greater, lit(0)), steps));
    body.push(ret(load(&slot(0, 0))));
    body
}

pub(crate) fn optimize(
    program: &[Stmt],
    mut cache: Option<&mut rustc_hash::FxHashMap<usize, Plan>>,
) -> Option<Vec<Stmt>> {
    let mut defs = HashMap::new();
    for stmt in program {
        if let S::Function(f, _) = &stmt.kind {
            defs.entry(f.name.as_str())
                .and_modify(|old| *old = None)
                .or_insert(Some(f));
        }
    }
    let mut out = None;
    for (i, s) in program.iter().enumerate() {
        let S::Function(f, _) = &s.kind else { continue };
        let body = if let Some(plan) = Plan::analyze(f, &defs) {
            if let Some(c) = cache.as_deref_mut() {
                c.insert(Arc::as_ptr(&plan.body) as usize, plan);
                continue;
            }
            lower(f, &plan)
        } else if let Some(body) = invariant_exit(f) {
            body
        } else if let Some(body) = unwind_loop(f) {
            body
        } else if let Some(body) = tail_graph(f, &defs, cache.is_some()) {
            body
        } else {
            continue;
        };
        let copy = out.get_or_insert_with(|| program.to_vec());
        if let S::Function(g, _) = &mut copy[i].kind {
            g.body = Arc::new(body);
        }
    }
    if let Some(stmts) = out.as_mut() {
        fold_projections(stmts);
    }
    out
}

// Collapse a tail-call graph into a single loop. Each original function keeps
// its public entry point. No assumptions about the direction of argument changes.
fn tail_graph<'a>(
    root: &'a Function,
    defs: &HashMap<&'a str, Option<&'a Function>>,
    interpreted: bool,
) -> Option<Vec<Stmt>> {
    struct Graph<'a, 'b> {
        defs: &'b HashMap<&'a str, Option<&'a Function>>,
        nodes: Vec<&'a Function>,
        back: bool,
        extended: bool,
    }
    impl Graph<'_, '_> {
        fn rename(&mut self, f: &Function, e: &mut Expr) -> Option<()> {
            match &mut e.kind {
                E::Variable(v) => {
                    let i = f.params.iter().position(|p| &p.0 == v)?;
                    v.clone_from(&self.nodes[0].params[i].0);
                }
                E::Get(obj, _) => {
                    self.extended = true;
                    self.rename(f, obj)?;
                }
                E::Index(obj, index) => {
                    self.extended = true;
                    self.rename(f, obj)?;
                    self.rename(f, index)?;
                }
                E::AssignOp(target, _, value)
                    if matches!(target.kind, E::Get(..) | E::Index(..)) =>
                {
                    self.extended = true;
                    self.rename(f, target)?;
                    self.rename(f, value)?;
                }
                E::Set(obj, _, value) => {
                    self.extended = true;
                    self.rename(f, obj)?;
                    self.rename(f, value)?;
                }
                E::Call(target, args, _) => {
                    self.extended = true;
                    match &target.kind {
                        E::Variable(name)
                            if !f
                                .params
                                .iter()
                                .chain(&self.nodes[0].params)
                                .any(|p| p.0 == *name)
                                && name != &f.name => {}
                        E::Get(_, _) => self.rename(f, target)?,
                        _ => return None,
                    }
                    for arg in args {
                        self.rename(f, arg)?;
                    }
                }
                E::Literal(_) => {}
                E::Grouping(a) | E::Unary(_, a) => self.rename(f, a)?,
                E::Binary(a, _, b) | E::Logical(a, _, b) => {
                    self.rename(f, a)?;
                    self.rename(f, b)?;
                }
                _ => return None,
            }
            Some(())
        }
        fn rewrite(&mut self, f: &Function, s: &mut Stmt) -> Option<bool> {
            let span = s.span.clone();
            let expr = |kind| Expr {
                kind,
                span: span.clone(),
            };
            let stmt = |kind| Stmt {
                kind,
                span: span.clone(),
            };
            let assign = |name, value| stmt(S::ExprStmt(expr(E::Assign(name, Box::new(value)))));
            match &mut s.kind {
                S::ExprStmt(e) => {
                    self.extended = true;
                    self.rename(f, e)?;
                    Some(false)
                }
                S::Block(block) => {
                    let mut exits = false;
                    for sub in block {
                        exits |= self.rewrite(f, sub)?;
                    }
                    Some(exits)
                }
                S::If {
                    cond,
                    then_branch,
                    else_branch,
                } => {
                    self.rename(f, cond)?;
                    let a = self.rewrite(f, then_branch)?;
                    let b = if let Some(other) = else_branch {
                        self.rewrite(f, other)?
                    } else {
                        false
                    };
                    Some(a && b)
                }
                S::Return(Some(e)) => {
                    let E::Call(target, args, types) = &mut e.kind else {
                        self.rename(f, e)?;
                        return Some(true);
                    };
                    let E::Variable(name) = &target.kind else {
                        return None;
                    };
                    if !self.defs.contains_key(name.as_str()) {
                        self.rename(f, e)?;
                        return Some(true);
                    }
                    if !types.is_empty()
                        || args.len() != f.params.len()
                        || f.params.iter().any(|p| p.0 == *name)
                    {
                        return None;
                    }
                    let peer = (*self.defs.get(name.as_str())?)?;
                    let id = if let Some(i) = self.nodes.iter().position(|n| n.name == peer.name) {
                        i
                    } else {
                        self.nodes.push(peer);
                        self.nodes.len() - 1
                    };
                    self.back |= id == 0;
                    let mut steps = Vec::new();
                    let mut stores = Vec::new();
                    for (i, mut arg) in args.drain(..).enumerate() {
                        self.rename(f, &mut arg)?;
                        let param = &self.nodes[0].params[i].0;
                        if matches!(&arg.kind,E::Variable(n) if n==param) {
                            continue;
                        }
                        // Objects passed unchanged stay in their original slots.
                        // Rebinding owned, explicitly non-scalar parameters may
                        // require cleanup or a fresh borrow at the call boundary.
                        if !matches!(f.params[i].2.as_deref(), None | Some("int" | "i64")) {
                            return None;
                        }
                        let tmp = format!("$transfer{i}");
                        steps.push(stmt(S::Let(
                            tmp.clone(),
                            Some(arg),
                            None,
                            false,
                            false,
                            false,
                        )));
                        stores.push(assign(param.clone(), expr(E::Variable(tmp))));
                    }
                    steps.extend(stores);
                    if id != 0 || self.nodes.len() > 1 || f.name != self.nodes[0].name {
                        steps.push(assign(
                            "$state".into(),
                            expr(E::Literal(Value::I64(id as i64))),
                        ));
                    }
                    steps.push(stmt(S::Continue));
                    s.kind = S::Block(steps);
                    Some(true)
                }
                _ => None,
            }
        }
    }
    let mut graph = Graph {
        defs,
        nodes: vec![root],
        back: false,
        extended: false,
    };
    let span = root.body.first()?.span.clone();
    let stmt = |kind| Stmt {
        kind,
        span: span.clone(),
    };
    let expr = |kind| Expr {
        kind,
        span: span.clone(),
    };
    let mut cases = Vec::new();
    while cases.len() < graph.nodes.len() {
        let i = cases.len();
        let f = graph.nodes[i];
        if f.is_async
            || f.is_unsafe
            || !f.decorators.is_empty()
            || !f.type_params.is_empty()
            || f.params.len() != root.params.len()
            || f.ret_type != root.ret_type
            || f.params
                .iter()
                .zip(&root.params)
                .any(|((p, d, ty), r)| d.is_some() || p.starts_with("...") || ty != &r.2)
        {
            return None;
        }
        let mut block = stmt(S::Block(f.body.as_ref().clone()));
        if !graph.rewrite(f, &mut block)? {
            return None;
        }
        if graph.nodes.len() == 1 && graph.back {
            // The interpreter trampoline preserves dynamic widths on rebind.
            if interpreted || (!graph.extended && root.params.iter().all(|p| p.2.is_some())) {
                return None;
            }
            // A final transfer can share the loop body scope.
            if let S::Block(statements) = &mut block.kind {
                if matches!(statements.last().map(|s|&s.kind),Some(S::Block(b)) if matches!(b.last().map(|s|&s.kind),Some(S::Continue)))
                {
                    if let Some(Stmt {
                        kind: S::Block(mut b),
                        ..
                    }) = statements.pop()
                    {
                        b.pop();
                        statements.extend(b);
                    }
                }
            }
            // The only successor is the current function. Omit dispatch.
            return Some(vec![stmt(S::While {
                cond: expr(E::Literal(Value::Bool(true))),
                body: Box::new(block),
            })]);
        }
        cases.push(stmt(S::If {
            cond: expr(E::Binary(
                Box::new(expr(E::Variable("$state".into()))),
                T::Less,
                Box::new(expr(E::Literal(Value::I64(i as i64 + 1)))),
            )),
            then_branch: Box::new(block),
            else_branch: None,
        }));
    }
    if !graph.back || graph.nodes.len() < 2 {
        return None;
    }
    Some(vec![
        stmt(S::Let(
            "$state".into(),
            Some(expr(E::Literal(Value::I64(0)))),
            None,
            false,
            false,
            false,
        )),
        stmt(S::While {
            cond: expr(E::Literal(Value::Bool(true))),
            body: Box::new(stmt(S::Block(cases))),
        }),
    ])
}

// For a reversible induction variable the suspended frames are represented by
// a depth and the current argument. Execute prefix effects on descent, then
// evaluate each right operand only when its recursive left operand has returned.
fn unwind_loop(f: &Function) -> Option<Vec<Stmt>> {
    let [(p, None, ty)] = f.params.as_slice() else {
        return None;
    };
    if f.is_async
        || f.is_unsafe
        || !f.decorators.is_empty()
        || !f.type_params.is_empty()
        || p == &f.name
        || ty.as_deref() != Some("i64")
        || f.ret_type != *ty
    {
        return None;
    }
    let [head, prefix @ .., last] = f.body.as_slice() else {
        return None;
    };
    let S::If {
        cond,
        then_branch,
        else_branch: None,
    } = &head.kind
    else {
        return None;
    };
    let base = returned(then_branch)?;
    let E::Binary(
        left,
        op @ (T::Plus | T::Minus | T::Star | T::Ampersand | T::Pipe | T::Caret),
        right,
    ) = &returned(last)?.kind
    else {
        return None;
    };
    let E::Call(target, args, types) = &left.kind else {
        return None;
    };
    let [arg] = args.as_slice() else { return None };
    let E::Binary(x, T::Minus, d) = &arg.kind else {
        return None;
    };
    if !types.is_empty()
        || !matches!(&target.kind,E::Variable(n) if n==&f.name)
        || !matches!(&x.kind,E::Variable(n) if n==p)
        || constant(d)? <= 0
    {
        return None;
    }
    fn scalar(e: &Expr) -> bool {
        match &e.kind {
            E::Variable(_) | E::Literal(_) => true,
            E::Grouping(a) | E::Unary(_, a) => scalar(a),
            E::Binary(a, _, b) => scalar(a) && scalar(b),
            _ => false,
        }
    }
    if !scalar(cond) || !scalar(base) || !scalar(right) {
        return None;
    }
    for stmt in prefix {
        match &stmt.kind {
            S::ExprStmt(Expr {
                kind: E::AssignOp(target, T::Equal, value),
                ..
            }) if matches!(&target.kind,E::Variable(name) if name!=p && name!=&f.name)
                && scalar(value) => {}
            S::ExprStmt(Expr {
                kind: E::Assign(name, value),
                ..
            }) if name != p && name != &f.name && scalar(value) => {}
            _ => return None,
        }
    }
    let expr = |kind| Expr {
        kind,
        span: left.span.clone(),
    };
    let stmt = |kind| Stmt {
        kind,
        span: last.span.clone(),
    };
    let var = |s: &str| expr(E::Variable(s.into()));
    let num = |n| expr(E::Literal(Value::I64(n)));
    let bin = |a: Expr, op, b: Expr| expr(E::Binary(Box::new(a), op, Box::new(b)));
    let set = |s: &str, v| stmt(S::ExprStmt(expr(E::Assign(s.into(), Box::new(v)))));
    let bind = |s: &str| stmt(S::Let(s.into(), Some(num(0)), None, false, false, false));
    let repeat = |cond, b| {
        stmt(S::While {
            cond,
            body: Box::new(stmt(S::Block(b))),
        })
    };
    let (depth, result) = ("$depth", "$result");
    let mut down = vec![stmt(S::If {
        cond: cond.clone(),
        then_branch: Box::new(stmt(S::Block(vec![
            set(result, bin(base.clone(), T::Plus, num(0))),
            stmt(S::Break),
        ]))),
        else_branch: None,
    })];
    down.extend_from_slice(prefix);
    down.push(set(p, arg.clone()));
    down.push(set(depth, bin(var(depth), T::Plus, num(1))));
    let up = vec![
        set(p, bin(var(p), T::Plus, *d.clone())),
        set(result, bin(var(result), *op, *right.clone())),
        set(depth, bin(var(depth), T::Minus, num(1))),
    ];
    Some(vec![
        bind(depth),
        bind(result),
        repeat(expr(E::Literal(Value::Bool(true))), down),
        repeat(bin(var(depth), T::Greater, num(0)), up),
        stmt(S::Return(Some(var(result)))),
    ])
}

// Eliminate dead induction work only when termination is provable and the
// sole observable operation is the exit expression on unchanged arguments.
fn invariant_exit(f: &Function) -> Option<Vec<Stmt>> {
    if f.is_async
        || f.is_unsafe
        || !f.decorators.is_empty()
        || !f.type_params.is_empty()
        || f.params
            .iter()
            .any(|(p, d, _)| p == &f.name || d.is_some() || p.starts_with("..."))
    {
        return None;
    }
    let [guard, tail] = f.body.as_slice() else {
        return None;
    };
    let S::If {
        cond,
        then_branch,
        else_branch: None,
    } = &guard.kind
    else {
        return None;
    };
    let E::Binary(x, T::LessEqual | T::Less, bound) = &cond.kind else {
        return None;
    };
    let E::Variable(counter) = &x.kind else {
        return None;
    };
    let E::Call(target, args, types) = &returned(tail)?.kind else {
        return None;
    };
    if !types.is_empty()
        || !matches!(&target.kind,E::Variable(name) if name==&f.name)
        || args.len() != f.params.len()
        || constant(bound)? < 0
    {
        return None;
    }
    let mut changes = false;
    for ((name, _, ty), arg) in f.params.iter().zip(args) {
        if name == counter {
            let E::Binary(a, T::Minus, d) = &arg.kind else {
                return None;
            };
            if ty.as_deref() != Some("i64")
                || !matches!(&a.kind,E::Variable(v) if v==counter)
                || constant(d)? <= 0
            {
                return None;
            }
            changes = true;
        } else if !matches!(&arg.kind,E::Variable(v) if v==name) {
            return None;
        }
    }
    fn independent(e: &Expr, p: &str) -> bool {
        match &e.kind {
            E::Literal(_) => true,
            E::Variable(v) => v != p,
            E::Get(a, _) | E::Grouping(a) | E::Unary(_, a) => independent(a, p),
            E::Index(a, b) | E::Binary(a, _, b) => independent(a, p) && independent(b, p),
            E::Call(target, args, _) => {
                independent(target, p) && args.iter().all(|a| independent(a, p))
            }
            _ => false,
        }
    }
    let exit = returned(then_branch)?;
    if !changes || !independent(exit, counter) {
        return None;
    }
    Some(vec![Stmt {
        kind: S::Return(Some(exit.clone())),
        span: guard.span.clone(),
    }])
}

// Propagate constant arguments through single-return projections left after
// recursion elimination. Reject unknown expressions rather than discarding
// their evaluation, and never bypass parameter conversions that can fail.
fn fold_projections(program: &mut [Stmt]) {
    let mut candidates = HashMap::new();
    let mut seen = std::collections::HashSet::new();
    for statement in program.iter() {
        match &statement.kind {
            S::Function(f, _) => {
                if f.name == "len" || !seen.insert(f.name.clone()) {
                    return;
                }
                if f.ret_type.is_some()
                    || f.is_async
                    || f.is_unsafe
                    || !f.decorators.is_empty()
                    || !f.type_params.is_empty()
                    || f.params
                        .iter()
                        .any(|(n, d, _)| n == "len" || d.is_some() || n.starts_with("..."))
                {
                    continue;
                }
                let [only] = f.body.as_slice() else { continue };
                let Some(Expr {
                    kind: E::Call(target, args, types),
                    ..
                }) = returned(only)
                else {
                    continue;
                };
                if !types.is_empty() || !matches!(&target.kind,E::Variable(n) if n=="len") {
                    continue;
                }
                let [arg] = args.as_slice() else { continue };
                let E::Variable(name) = &arg.kind else {
                    continue;
                };
                if let Some(index) = f
                    .params
                    .iter()
                    .position(|(n, _, ty)| n == name && ty.is_none())
                {
                    candidates.insert(f.name.clone(), (index, f.params.clone()));
                }
            }
            S::Let(n, _, _, _, _, _) if n != "len" && seen.insert(n.clone()) => {}
            S::Class(_, _) | S::Struct(_, _) => {}
            _ => return,
        }
    }
    for (callee, (index, params)) in candidates {
        // Require a statically bound callee. Check both declaration and
        // assignment sites before changing any calls in this module.
        let blocked = |n: &str| n == callee || n == "len";
        let mut changes = Vec::new();
        let mut safe = true;
        for (i, stmt) in program.iter().enumerate() {
            let S::Function(f, _) = &stmt.kind else {
                continue;
            };
            if f.params.iter().any(|(n, _, _)| blocked(n)) {
                safe = false;
                break;
            }
            let mut body = f.body.as_ref().clone();
            let mut changed = false;
            safe = visit_body(&mut body, &blocked, &mut |e| {
                let E::Call(target, args, types) = &e.kind else {
                    return;
                };
                if !types.is_empty()
                    || !matches!(&target.kind,E::Variable(v) if v==&callee)
                    || args.len() != params.len()
                {
                    return;
                }
                for (pos, (arg, (_, _, ty))) in args.iter().zip(&params).enumerate() {
                    // A forwarded operand is still evaluated once at the call site.
                    if pos == index && matches!(arg.kind, E::Variable(_)) {
                        continue;
                    }
                    if !matches!(arg.kind, E::Literal(_)) {
                        return;
                    }
                    match ty.as_deref() {
                        None => {}
                        Some("i64") if constant(arg).is_some() => {}
                        _ => return,
                    }
                }
                if matches!(args[index].kind, E::Variable(_)) {
                    // Preserve dynamic dispatch for variables, including collections.
                    let input = args[index].clone();
                    let builtin = Expr {
                        kind: E::Variable("len".into()),
                        span: target.span.clone(),
                    };
                    e.kind = E::Call(Box::new(builtin), vec![input], vec![]);
                    changed = true;
                } else if let E::Literal(Value::Str(s)) = &args[index].kind {
                    if !s.contains('\0') {
                        changed = true;
                        e.kind = E::Literal(Value::Number(s.len() as f64));
                    }
                }
            });
            if !safe {
                break;
            }
            if changed {
                changes.push((i, body));
            }
        }
        if safe {
            for (i, body) in changes {
                if let S::Function(f, _) = &mut program[i].kind {
                    f.body = Arc::new(body);
                }
            }
        }
    }
}

fn visit_body(
    stmts: &mut [Stmt],
    blocked: &impl Fn(&str) -> bool,
    visit: &mut impl FnMut(&mut Expr),
) -> bool {
    fn expr(
        e: &mut Expr,
        blocked: &impl Fn(&str) -> bool,
        visit: &mut impl FnMut(&mut Expr),
    ) -> bool {
        let safe = match &mut e.kind {
            E::Literal(_) | E::Variable(_) => true,
            E::Grouping(x) | E::Unary(_, x) | E::Get(x, _) => expr(x, blocked, visit),
            E::Binary(a, _, b) | E::Index(a, b) | E::Logical(a, _, b) | E::Set(a, _, b) => {
                expr(a, blocked, visit) && expr(b, blocked, visit)
            }
            E::Assign(name, x) => !blocked(name) && expr(x, blocked, visit),
            E::AssignOp(a, _, b) => {
                !matches!(&a.kind,E::Variable(n) if blocked(n))
                    && expr(a, blocked, visit)
                    && expr(b, blocked, visit)
            }
            E::Call(t, args, _) | E::New(t, args) => {
                expr(t, blocked, visit) && args.iter_mut().all(|x| expr(x, blocked, visit))
            }
            _ => false,
        };
        if safe {
            visit(e);
        }
        safe
    }
    fn stmt(
        s: &mut Stmt,
        blocked: &impl Fn(&str) -> bool,
        visit: &mut impl FnMut(&mut Expr),
    ) -> bool {
        match &mut s.kind {
            S::Block(b) => b.iter_mut().all(|s| stmt(s, blocked, visit)),
            S::Let(n, v, _, _, _, _) => {
                !blocked(n) && v.as_mut().is_none_or(|e| expr(e, blocked, visit))
            }
            S::Return(Some(e)) | S::ExprStmt(e) => expr(e, blocked, visit),
            S::If {
                cond,
                then_branch,
                else_branch,
            } => {
                expr(cond, blocked, visit)
                    && stmt(then_branch, blocked, visit)
                    && else_branch.as_mut().is_none_or(|b| stmt(b, blocked, visit))
            }
            S::While { cond, body } => expr(cond, blocked, visit) && stmt(body, blocked, visit),
            S::Continue | S::Break | S::Return(None) => true,
            _ => false,
        }
    }
    stmts.iter_mut().all(|s| stmt(s, blocked, visit))
}
