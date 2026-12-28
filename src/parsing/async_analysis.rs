//! Phase 20.1 & 20.3: Async Semantic Verification, Suspension Point Analysis,
//! and Coroutine Frame Liveness Analysis.
//!
//! Enforces language-level async safety rules:
//! - `ASYNC-E001`: `await` used outside an `async` function/method/lambda
//!   (legacy `let t = spawn sync_fn(); await t;` OS thread joins remain allowed).
//! - `ASYNC-E002`: `await` inside a `defer` block (defer blocks are synchronous cleanup).
//! - `ASYNC-E003`: Borrowed reference (`&T` / `&mut T`) held live across an `await`
//!   suspension point.
//! - `ASYNC-E004`: Non-`Send` borrowed value passed across a `spawn` worker boundary.
//!
//! Computes liveness-pruned coroutine frame layouts for `async fn` lowering so dead
//! locals remain on the native stack (`stack_only_locals`) while live locals across
//! suspension points receive 8-byte slots in the heap coroutine frame.

use crate::parsing::hir::{HirExpr, HirFunction, HirModule, HirStmt, HirType};
use crate::parsing::hir_type_verify::HirTypeError;
use std::collections::{HashMap, HashSet};

/// One suspension point (`await`) discovered inside an `async fn`.
#[derive(Debug, Clone)]
pub struct SuspensionPoint {
    pub id: usize,
    pub live_vars: Vec<String>,
}

/// Complete static coroutine analysis for one `async fn`.
#[derive(Debug, Clone)]
pub struct CoroutineAnalysis {
    pub fn_name: String,
    pub suspension_points: Vec<SuspensionPoint>,
    /// Variables live across at least one suspension point (must be stored in heap frame).
    pub live_locals: Vec<String>,
    /// Variables never live across any suspension point (kept on native stack only).
    pub stack_only_locals: Vec<String>,
}

/// Verify all Phase 20.1 async semantic rules across an entire `HirModule`.
pub fn verify_async_semantics(module: &HirModule) -> Vec<HirTypeError> {
    let mut errors = Vec::new();
    let mut async_fns = HashSet::new();
    for f in &module.functions {
        if f.is_async {
            async_fns.insert(f.name.clone());
        }
    }
    for s in &module.statements {
        if let HirStmt::FunctionDef {
            name,
            is_async: true,
            ..
        } = s
        {
            async_fns.insert(name.clone());
        }
    }

    for func in &module.functions {
        check_function_async(func, &async_fns, &mut errors);
    }

    for class in &module.classes {
        for m in class.methods.iter().chain(class.static_methods.iter()) {
            let mut ctx = AsyncCheckCtx {
                fn_name: format!("{}::{}", class.name, m.name),
                in_async: m.is_async,
                in_defer: false,
                thread_handles: HashSet::new(),
                borrow_vars: HashMap::new(),
                async_fns: &async_fns,
                errors: &mut errors,
            };
            for (p, ty) in &m.params {
                if let Some(t) = ty
                    && is_borrow_type(t)
                {
                    ctx.borrow_vars.insert(p.clone(), t.clone());
                }
            }
            ctx.check_stmts(&m.body);
            if m.is_async && !ctx.borrow_vars.is_empty() {
                reject_borrows_across_await(
                    &format!("{}::{}", class.name, m.name),
                    &m.body,
                    &ctx.borrow_vars,
                    &mut errors,
                );
            }
        }
    }

    let mut top_ctx = AsyncCheckCtx {
        fn_name: "<top-level>".to_string(),
        in_async: false,
        in_defer: false,
        thread_handles: HashSet::new(),
        borrow_vars: HashMap::new(),
        async_fns: &async_fns,
        errors: &mut errors,
    };
    top_ctx.check_stmts(&module.statements);

    errors
}

fn is_borrow_type(ty: &HirType) -> bool {
    matches!(
        ty,
        HirType::Borrow(_, _) | HirType::BorrowImmut(_) | HirType::BorrowMut(_)
    )
}

fn check_function_async(
    func: &HirFunction,
    async_fns: &HashSet<String>,
    errors: &mut Vec<HirTypeError>,
) {
    let mut ctx = AsyncCheckCtx {
        fn_name: func.name.clone(),
        in_async: func.is_async,
        in_defer: false,
        thread_handles: HashSet::new(),
        borrow_vars: HashMap::new(),
        async_fns,
        errors,
    };
    for (p, ty, _) in &func.params {
        if let Some(t) = ty
            && is_borrow_type(t)
        {
            ctx.borrow_vars.insert(p.clone(), t.clone());
        }
    }
    ctx.check_stmts(&func.body);

    // Check borrows held live across suspension points inside async functions.
    if func.is_async && !ctx.borrow_vars.is_empty() {
        reject_borrows_across_await(&func.name, &func.body, &ctx.borrow_vars, ctx.errors);
    }
}

fn reject_borrows_across_await(
    fn_name: &str,
    body: &[HirStmt],
    borrow_vars: &HashMap<String, HirType>,
    errors: &mut Vec<HirTypeError>,
) {
    let normalized = HirFunction {
        name: fn_name.to_string(),
        params: Vec::new(),
        body: std::sync::Arc::new(body.to_vec()),
        ret_type: None,
        is_async: true,
        decorators: Vec::new(),
        is_exported: false,
        move_params: Vec::new(),
        is_test: false,
        test_ignore: false,
        test_expect_fail: false,
        test_timeout: None,
        is_unsafe: false,
        generic: None,
    };
    let analysis = analyze_async_function(&normalized);
    for live in &analysis.live_locals {
        if let Some(bty) = borrow_vars.get(live) {
            errors.push(HirTypeError {
                code: "ASYNC-E003",
                function: fn_name.to_string(),
                message: format!(
                    "borrowed local `{live}` of type `{bty:?}` cannot be held live across an `await` suspension point"
                ),
            });
        }
    }
}

struct AsyncCheckCtx<'a> {
    fn_name: String,
    in_async: bool,
    in_defer: bool,
    thread_handles: HashSet<String>,
    borrow_vars: HashMap<String, HirType>,
    async_fns: &'a HashSet<String>,
    errors: &'a mut Vec<HirTypeError>,
}

impl<'a> AsyncCheckCtx<'a> {
    fn check_stmts(&mut self, stmts: &[HirStmt]) {
        for stmt in stmts {
            self.check_stmt(stmt);
        }
    }

    fn check_stmt(&mut self, stmt: &HirStmt) {
        match stmt {
            HirStmt::Let {
                name,
                ty,
                init,
                is_borrowed,
                ..
            } => {
                if let Some(t) = ty
                    && is_borrow_type(t)
                {
                    self.borrow_vars.insert(name.clone(), t.clone());
                } else if let Some(is_mut) = is_borrowed {
                    let bty = HirType::Borrow(Box::new(HirType::Any), *is_mut);
                    self.borrow_vars.insert(name.clone(), bty);
                }
                if let Some(expr) = init {
                    if matches!(expr, HirExpr::Spawn(_)) {
                        self.thread_handles.insert(name.clone());
                    }
                    if matches!(
                        expr,
                        HirExpr::Borrow(_, _) | HirExpr::BorrowImmut(_) | HirExpr::BorrowMut(_)
                    ) {
                        self.borrow_vars
                            .entry(name.clone())
                            .or_insert_with(|| HirType::Borrow(Box::new(HirType::Any), false));
                    }
                    self.check_expr(expr);
                }
            }
            HirStmt::LetTuple { init, .. } => {
                if let Some(expr) = init {
                    self.check_expr(expr);
                }
            }
            HirStmt::Assign { target, value, .. } => {
                self.check_expr(target);
                self.check_expr(value);
            }
            HirStmt::Expr(expr) | HirStmt::Throw(expr) => self.check_expr(expr),
            HirStmt::Return(Some(expr)) => self.check_expr(expr),
            HirStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.check_expr(cond);
                self.check_stmt(then_branch);
                if let Some(eb) = else_branch {
                    self.check_stmt(eb);
                }
            }
            HirStmt::While { cond, body } => {
                self.check_expr(cond);
                self.check_stmt(body);
            }
            HirStmt::ForIn { iter, body, .. } => {
                self.check_expr(iter);
                self.check_stmt(body);
            }
            HirStmt::Block(stmts) => self.check_stmts(stmts),
            HirStmt::TryCatch {
                try_block,
                catch_block,
                ..
            } => {
                self.check_stmt(try_block);
                self.check_stmt(catch_block);
            }
            HirStmt::Defer(body) => {
                let prev = self.in_defer;
                self.in_defer = true;
                self.check_stmt(body);
                self.in_defer = prev;
            }
            HirStmt::Region { body, .. } | HirStmt::Unsafe(body) => self.check_stmt(body),
            HirStmt::FunctionDef {
                name,
                params,
                body,
                is_async,
                ..
            } => {
                let mut nested = AsyncCheckCtx {
                    fn_name: name.clone(),
                    in_async: *is_async,
                    in_defer: false,
                    thread_handles: HashSet::new(),
                    borrow_vars: HashMap::new(),
                    async_fns: self.async_fns,
                    errors: self.errors,
                };
                for (p, ty, _) in params {
                    if let Some(t) = ty
                        && is_borrow_type(t)
                    {
                        nested.borrow_vars.insert(p.clone(), t.clone());
                    }
                }
                nested.check_stmts(body);
                if *is_async && !nested.borrow_vars.is_empty() {
                    reject_borrows_across_await(name, body, &nested.borrow_vars, nested.errors);
                }
            }
            _ => {}
        }
    }

    fn check_expr(&mut self, expr: &HirExpr) {
        match expr {
            HirExpr::Await(inner) => {
                if self.in_defer {
                    self.errors.push(HirTypeError {
                        code: "ASYNC-E002",
                        function: self.fn_name.clone(),
                        message: "`await` is not permitted inside a `defer` block (defer runs synchronous cleanup)".to_string(),
                    });
                } else if !self.in_async {
                    let is_spawn_handle = match inner.as_ref() {
                        HirExpr::LoadVar(name) => self.thread_handles.contains(name),
                        HirExpr::Spawn(_) => true,
                        _ => false,
                    };
                    if !is_spawn_handle {
                        self.errors.push(HirTypeError {
                            code: "ASYNC-E001",
                            function: self.fn_name.clone(),
                            message: "`await` can only be used inside an `async fn` (or on a `spawn` join handle)".to_string(),
                        });
                    }
                }
                self.check_expr(inner);
            }
            HirExpr::Spawn(inner) => {
                // Reject non-Send borrowed references passed across worker thread boundaries.
                if spawn_captures_borrow(inner, &self.borrow_vars) {
                    self.errors.push(HirTypeError {
                        code: "ASYNC-E004",
                        function: self.fn_name.clone(),
                        message: "cannot pass a borrowed reference across a `spawn` worker boundary (value is not Send)".to_string(),
                    });
                }
                if let HirExpr::Call(_, args, _) = inner.as_ref() {
                    for arg in args {
                        if self.expr_is_borrow(arg) {
                            self.errors.push(HirTypeError {
                                code: "ASYNC-E004",
                                function: self.fn_name.clone(),
                                message: "cannot pass a borrowed reference across a `spawn` worker boundary (value is not Send)".to_string(),
                            });
                        }
                    }
                }
                if let HirExpr::MethodCall(receiver, _, _) = inner.as_ref() {
                    if matches!(receiver.as_ref(), HirExpr::This)
                        || matches!(receiver.as_ref(), HirExpr::LoadVar(name) if matches!(name.as_str(), "this" | "self" | "super"))
                        || self.expr_is_borrow(receiver)
                    {
                        self.errors.push(HirTypeError {
                            code: "ASYNC-E004",
                            function: self.fn_name.clone(),
                            message: "cannot spawn a method on a borrowed receiver across a worker boundary".to_string(),
                        });
                    }
                }
                self.check_expr(inner);
            }
            HirExpr::BinaryOp(l, _, r) | HirExpr::Index(l, r) | HirExpr::Range(l, r, _) => {
                self.check_expr(l);
                self.check_expr(r);
            }
            HirExpr::UnaryOp(_, e)
            | HirExpr::MemberAccess(e, _)
            | HirExpr::StoreVar(_, e)
            | HirExpr::Format(e, _)
            | HirExpr::Move(e)
            | HirExpr::Share(e)
            | HirExpr::Downgrade(e)
            | HirExpr::NonNull(e)
            | HirExpr::Spread(e)
            | HirExpr::OptionalGet(e, _)
            | HirExpr::Update(e, _, _)
            | HirExpr::Borrow(e, _)
            | HirExpr::BorrowImmut(e)
            | HirExpr::BorrowMut(e)
            | HirExpr::Deref(e) => self.check_expr(e),
            HirExpr::SetMember(o, _, v) => {
                self.check_expr(o);
                self.check_expr(v);
            }
            HirExpr::Call(callee, args, _) => {
                self.check_expr(callee);
                for a in args {
                    self.check_expr(a);
                }
            }
            HirExpr::MethodCall(target, _, args) => {
                self.check_expr(target);
                for a in args {
                    self.check_expr(a);
                }
            }
            HirExpr::NewInstance(_, args) => {
                for a in args {
                    self.check_expr(a);
                }
            }
            HirExpr::ArrayLiteral(es) | HirExpr::TupleLiteral(es) | HirExpr::SetLiteral(es) => {
                for e in es {
                    self.check_expr(e);
                }
            }
            HirExpr::DictLiteral(ps) => {
                for (k, v) in ps {
                    self.check_expr(k);
                    self.check_expr(v);
                }
            }
            HirExpr::ObjectLiteral(fs) | HirExpr::StructLiteral(_, fs) => {
                for (_, v) in fs {
                    self.check_expr(v);
                }
            }
            HirExpr::Conditional(c, t, e) => {
                self.check_expr(c);
                self.check_expr(t);
                self.check_expr(e);
            }
            HirExpr::Match(scrut, arms) => {
                self.check_expr(scrut);
                for (_, e) in arms {
                    self.check_expr(e);
                }
            }
            HirExpr::AssignTuple(_, v) | HirExpr::AssignObject(_, v) => self.check_expr(v),
            HirExpr::Lambda(params, body, is_async) => {
                let mut nested = AsyncCheckCtx {
                    fn_name: format!("{}::<lambda>", self.fn_name),
                    in_async: *is_async,
                    in_defer: false,
                    thread_handles: HashSet::new(),
                    borrow_vars: HashMap::new(),
                    async_fns: self.async_fns,
                    errors: self.errors,
                };
                for (p, ty) in params {
                    if let Some(t) = ty
                        && is_borrow_type(t)
                    {
                        nested.borrow_vars.insert(p.clone(), t.clone());
                    }
                }
                nested.check_stmts(body);
                if *is_async && !nested.borrow_vars.is_empty() {
                    let nested_name = nested.fn_name.clone();
                    reject_borrows_across_await(
                        &nested_name,
                        body,
                        &nested.borrow_vars,
                        nested.errors,
                    );
                }
            }
            _ => {}
        }
    }

    fn expr_is_borrow(&self, expr: &HirExpr) -> bool {
        match expr {
            HirExpr::Borrow(_, _) | HirExpr::BorrowImmut(_) | HirExpr::BorrowMut(_) => true,
            HirExpr::LoadVar(name) => self.borrow_vars.contains_key(name),
            _ => false,
        }
    }
}

fn spawn_captures_borrow(expr: &HirExpr, borrow_vars: &HashMap<String, HirType>) -> bool {
    match expr {
        HirExpr::Borrow(_, _) | HirExpr::BorrowImmut(_) | HirExpr::BorrowMut(_) | HirExpr::This => {
            true
        }
        HirExpr::LoadVar(name) => {
            matches!(name.as_str(), "this" | "self" | "super") || borrow_vars.contains_key(name)
        }
        HirExpr::Call(func, args, _) => {
            spawn_captures_borrow(func, borrow_vars)
                || args
                    .iter()
                    .any(|arg| spawn_captures_borrow(arg, borrow_vars))
        }
        HirExpr::MethodCall(obj, _, args) => {
            spawn_captures_borrow(obj, borrow_vars)
                || args
                    .iter()
                    .any(|arg| spawn_captures_borrow(arg, borrow_vars))
        }
        HirExpr::MemberAccess(obj, _)
        | HirExpr::Await(obj)
        | HirExpr::UnaryOp(_, obj)
        | HirExpr::Spawn(obj) => spawn_captures_borrow(obj, borrow_vars),
        HirExpr::Lambda(_, body, _) => body
            .iter()
            .any(|stmt| spawn_stmt_captures_borrow(stmt, borrow_vars)),
        _ => false,
    }
}

fn spawn_stmt_captures_borrow(stmt: &HirStmt, borrow_vars: &HashMap<String, HirType>) -> bool {
    match stmt {
        HirStmt::Expr(expr)
        | HirStmt::Return(Some(expr))
        | HirStmt::Let {
            init: Some(expr), ..
        }
        | HirStmt::Assign { value: expr, .. } => spawn_captures_borrow(expr, borrow_vars),
        HirStmt::Block(stmts) => stmts
            .iter()
            .any(|nested| spawn_stmt_captures_borrow(nested, borrow_vars)),
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
        } => {
            spawn_captures_borrow(cond, borrow_vars)
                || spawn_stmt_captures_borrow(then_branch, borrow_vars)
                || else_branch
                    .as_ref()
                    .is_some_and(|branch| spawn_stmt_captures_borrow(branch, borrow_vars))
        }
        HirStmt::While { cond, body } => {
            spawn_captures_borrow(cond, borrow_vars)
                || spawn_stmt_captures_borrow(body, borrow_vars)
        }
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Liveness & Suspension Point Analysis (Phase 20.3)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum LiveEvent {
    Def(String),
    Use(String),
    Await(usize),
    LoopStart,
    LoopEnd,
}

/// Analyze an `async fn` to identify suspension points and which locals must be
/// stored in the heap coroutine frame vs kept on the native stack.
pub fn analyze_async_function(func: &HirFunction) -> CoroutineAnalysis {
    let mut events = Vec::new();
    let mut all_locals = Vec::new();
    let mut seen_locals = HashSet::new();

    for (p, _, _) in &func.params {
        let name = p.trim_start_matches("...").to_string();
        if seen_locals.insert(name.clone()) {
            all_locals.push(name.clone());
        }
        events.push(LiveEvent::Def(name));
    }

    let mut next_await_id = 0usize;
    collect_events_stmts(
        &func.body,
        &mut events,
        &mut all_locals,
        &mut seen_locals,
        &mut next_await_id,
    );

    // Track loop intervals so any variable defined before or inside a loop that
    // contains an `await` and used anywhere inside that loop is marked live across
    // the loop's suspension points (back-edge liveness!).
    let mut loop_spans: Vec<(usize, usize)> = Vec::new();
    let mut loop_stack: Vec<usize> = Vec::new();
    for (idx, ev) in events.iter().enumerate() {
        match ev {
            LiveEvent::LoopStart => loop_stack.push(idx),
            LiveEvent::LoopEnd => {
                if let Some(start) = loop_stack.pop() {
                    loop_spans.push((start, idx));
                }
            }
            _ => {}
        }
    }

    // For each variable, compute its first definition index and last use index,
    // extended across any enclosing loop containing a use.
    let mut first_def: HashMap<String, usize> = HashMap::new();
    let mut last_use: HashMap<String, usize> = HashMap::new();
    for (idx, ev) in events.iter().enumerate() {
        match ev {
            LiveEvent::Def(n) => {
                first_def.entry(n.clone()).or_insert(idx);
            }
            LiveEvent::Use(n) => {
                let mut effective_end = idx;
                for &(ls, le) in &loop_spans {
                    if idx >= ls && idx <= le && le > effective_end {
                        effective_end = le;
                    }
                }
                let entry = last_use.entry(n.clone()).or_insert(effective_end);
                if effective_end > *entry {
                    *entry = effective_end;
                }
            }
            _ => {}
        }
    }

    // For each suspension point, collect all variables live across it.
    let mut suspension_points = Vec::new();
    let mut live_set = HashSet::new();
    for (idx, ev) in events.iter().enumerate() {
        if let LiveEvent::Await(id) = ev {
            let mut live_here = Vec::new();
            for var in &all_locals {
                let def_i = first_def.get(var).copied().unwrap_or(usize::MAX);
                let use_i = last_use.get(var).copied().unwrap_or(0);
                // Live if defined before the await and used after the await,
                // OR inside a loop spanning this await.
                let live_linear = def_i < idx && use_i > idx;
                let live_via_loop = loop_spans
                    .iter()
                    .any(|&(ls, le)| idx >= ls && idx <= le && def_i <= le && use_i >= ls);
                if live_linear || live_via_loop {
                    live_here.push(var.clone());
                    live_set.insert(var.clone());
                }
            }
            suspension_points.push(SuspensionPoint {
                id: *id,
                live_vars: live_here,
            });
        }
    }

    let mut live_locals = Vec::new();
    let mut stack_only_locals = Vec::new();
    for var in all_locals {
        if live_set.contains(&var) {
            live_locals.push(var);
        } else {
            stack_only_locals.push(var);
        }
    }

    CoroutineAnalysis {
        fn_name: func.name.clone(),
        suspension_points,
        live_locals,
        stack_only_locals,
    }
}

fn collect_events_stmts(
    stmts: &[HirStmt],
    out: &mut Vec<LiveEvent>,
    all_locals: &mut Vec<String>,
    seen: &mut HashSet<String>,
    next_await_id: &mut usize,
) {
    for stmt in stmts {
        collect_events_stmt(stmt, out, all_locals, seen, next_await_id);
    }
}

fn collect_events_stmt(
    stmt: &HirStmt,
    out: &mut Vec<LiveEvent>,
    all_locals: &mut Vec<String>,
    seen: &mut HashSet<String>,
    next_await_id: &mut usize,
) {
    match stmt {
        HirStmt::Let { name, init, .. } => {
            if let Some(expr) = init {
                collect_events_expr(expr, out, next_await_id);
            }
            if seen.insert(name.clone()) {
                all_locals.push(name.clone());
            }
            out.push(LiveEvent::Def(name.clone()));
        }
        HirStmt::LetTuple { names, init, .. } => {
            if let Some(expr) = init {
                collect_events_expr(expr, out, next_await_id);
            }
            for n in names {
                if seen.insert(n.clone()) {
                    all_locals.push(n.clone());
                }
                out.push(LiveEvent::Def(n.clone()));
            }
        }
        HirStmt::Assign { target, value, .. } => {
            collect_events_expr(value, out, next_await_id);
            if let HirExpr::LoadVar(name) = target {
                if seen.insert(name.clone()) {
                    all_locals.push(name.clone());
                }
                out.push(LiveEvent::Def(name.clone()));
            } else {
                collect_events_expr(target, out, next_await_id);
            }
        }
        HirStmt::Expr(e) | HirStmt::Throw(e) => collect_events_expr(e, out, next_await_id),
        HirStmt::Return(Some(e)) => collect_events_expr(e, out, next_await_id),
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_events_expr(cond, out, next_await_id);
            collect_events_stmt(then_branch, out, all_locals, seen, next_await_id);
            if let Some(eb) = else_branch {
                collect_events_stmt(eb, out, all_locals, seen, next_await_id);
            }
        }
        HirStmt::While { cond, body } => {
            out.push(LiveEvent::LoopStart);
            collect_events_expr(cond, out, next_await_id);
            collect_events_stmt(body, out, all_locals, seen, next_await_id);
            out.push(LiveEvent::LoopEnd);
        }
        HirStmt::ForIn { var, iter, body } => {
            collect_events_expr(iter, out, next_await_id);
            out.push(LiveEvent::LoopStart);
            if seen.insert(var.clone()) {
                all_locals.push(var.clone());
            }
            out.push(LiveEvent::Def(var.clone()));
            collect_events_stmt(body, out, all_locals, seen, next_await_id);
            out.push(LiveEvent::LoopEnd);
        }
        HirStmt::Block(stmts) => collect_events_stmts(stmts, out, all_locals, seen, next_await_id),
        HirStmt::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_events_stmt(try_block, out, all_locals, seen, next_await_id);
            collect_events_stmt(catch_block, out, all_locals, seen, next_await_id);
        }
        HirStmt::Defer(body) | HirStmt::Region { body, .. } | HirStmt::Unsafe(body) => {
            collect_events_stmt(body, out, all_locals, seen, next_await_id);
        }
        _ => {}
    }
}

fn collect_events_expr(expr: &HirExpr, out: &mut Vec<LiveEvent>, next_await_id: &mut usize) {
    match expr {
        HirExpr::LoadVar(name) => out.push(LiveEvent::Use(name.clone())),
        HirExpr::Await(inner) => {
            collect_events_expr(inner, out, next_await_id);
            let id = *next_await_id;
            *next_await_id += 1;
            out.push(LiveEvent::Await(id));
        }
        HirExpr::BinaryOp(l, _, r) | HirExpr::Index(l, r) | HirExpr::Range(l, r, _) => {
            collect_events_expr(l, out, next_await_id);
            collect_events_expr(r, out, next_await_id);
        }
        HirExpr::UnaryOp(_, e)
        | HirExpr::MemberAccess(e, _)
        | HirExpr::Spawn(e)
        | HirExpr::Format(e, _)
        | HirExpr::Move(e)
        | HirExpr::Share(e)
        | HirExpr::Downgrade(e)
        | HirExpr::NonNull(e)
        | HirExpr::Spread(e)
        | HirExpr::OptionalGet(e, _)
        | HirExpr::Update(e, _, _)
        | HirExpr::Borrow(e, _)
        | HirExpr::BorrowImmut(e)
        | HirExpr::BorrowMut(e)
        | HirExpr::Deref(e) => collect_events_expr(e, out, next_await_id),
        HirExpr::StoreVar(name, val) => {
            collect_events_expr(val, out, next_await_id);
            out.push(LiveEvent::Def(name.clone()));
        }
        HirExpr::SetMember(o, _, v) => {
            collect_events_expr(o, out, next_await_id);
            collect_events_expr(v, out, next_await_id);
        }
        HirExpr::Call(callee, args, _) => {
            collect_events_expr(callee, out, next_await_id);
            for a in args {
                collect_events_expr(a, out, next_await_id);
            }
        }
        HirExpr::MethodCall(target, _, args) => {
            collect_events_expr(target, out, next_await_id);
            for a in args {
                collect_events_expr(a, out, next_await_id);
            }
        }
        HirExpr::NewInstance(_, args) => {
            for a in args {
                collect_events_expr(a, out, next_await_id);
            }
        }
        HirExpr::ArrayLiteral(es) | HirExpr::TupleLiteral(es) | HirExpr::SetLiteral(es) => {
            for e in es {
                collect_events_expr(e, out, next_await_id);
            }
        }
        HirExpr::DictLiteral(ps) => {
            for (k, v) in ps {
                collect_events_expr(k, out, next_await_id);
                collect_events_expr(v, out, next_await_id);
            }
        }
        HirExpr::ObjectLiteral(fs) | HirExpr::StructLiteral(_, fs) => {
            for (_, v) in fs {
                collect_events_expr(v, out, next_await_id);
            }
        }
        HirExpr::Conditional(c, t, e) => {
            collect_events_expr(c, out, next_await_id);
            collect_events_expr(t, out, next_await_id);
            collect_events_expr(e, out, next_await_id);
        }
        HirExpr::Match(scrut, arms) => {
            collect_events_expr(scrut, out, next_await_id);
            for (_, e) in arms {
                collect_events_expr(e, out, next_await_id);
            }
        }
        HirExpr::AssignTuple(_, v) | HirExpr::AssignObject(_, v) => {
            collect_events_expr(v, out, next_await_id);
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsing::hir::{BinOp, HirLiteral};
    use std::sync::Arc;

    fn mk_fn(name: &str, is_async: bool, body: Vec<HirStmt>) -> HirFunction {
        HirFunction {
            name: name.to_string(),
            params: vec![],
            body: Arc::new(body),
            ret_type: Some(HirType::Int),
            is_async,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
            generic: None,
        }
    }

    #[test]
    fn test_rejects_await_outside_async_fn() {
        let mut m = HirModule::new();
        m.functions.push(mk_fn(
            "bad",
            false,
            vec![HirStmt::Expr(HirExpr::Await(Box::new(HirExpr::Literal(
                HirLiteral::Int(1),
            ))))],
        ));
        let errs = verify_async_semantics(&m);
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].code, "ASYNC-E001");
    }

    #[test]
    fn test_rejects_await_inside_defer() {
        let mut m = HirModule::new();
        m.functions.push(mk_fn(
            "bad_defer",
            true,
            vec![HirStmt::Defer(Box::new(HirStmt::Expr(HirExpr::Await(
                Box::new(HirExpr::Literal(HirLiteral::Int(1))),
            ))))],
        ));
        let errs = verify_async_semantics(&m);
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].code, "ASYNC-E002");
    }

    #[test]
    fn test_rejects_borrow_across_await() {
        let mut m = HirModule::new();
        let mut f = mk_fn(
            "bad_borrow",
            true,
            vec![
                HirStmt::Let {
                    name: "r".to_string(),
                    ty: Some(HirType::Borrow(Box::new(HirType::Int), false)),
                    init: Some(HirExpr::Borrow(
                        Box::new(HirExpr::LoadVar("x".to_string())),
                        false,
                    )),
                    is_const: false,
                    is_borrowed: Some(false),
                    is_atomic: false,
                },
                HirStmt::Expr(HirExpr::Await(Box::new(HirExpr::Literal(HirLiteral::Int(
                    0,
                ))))),
                HirStmt::Return(Some(HirExpr::Deref(Box::new(HirExpr::LoadVar(
                    "r".to_string(),
                ))))),
            ],
        );
        f.params = vec![("x".to_string(), Some(HirType::Int), None)];
        m.functions.push(f);
        let errs = verify_async_semantics(&m);
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].code, "ASYNC-E003");
    }

    #[test]
    fn test_allows_sync_spawn_join_for_backcompat() {
        let mut m = HirModule::new();
        m.functions.push(mk_fn(
            "sync_spawn",
            false,
            vec![
                HirStmt::Let {
                    name: "t".to_string(),
                    ty: None,
                    init: Some(HirExpr::Spawn(Box::new(HirExpr::Call(
                        Box::new(HirExpr::LoadVar("worker".to_string())),
                        vec![],
                        vec![],
                    )))),
                    is_const: false,
                    is_borrowed: None,
                    is_atomic: false,
                },
                HirStmt::Return(Some(HirExpr::Await(Box::new(HirExpr::LoadVar(
                    "t".to_string(),
                ))))),
            ],
        ));
        let errs = verify_async_semantics(&m);
        assert!(errs.is_empty(), "unexpected errors: {errs:?}");
    }

    #[test]
    fn test_liveness_separates_dead_and_live_locals() {
        let f = mk_fn(
            "live_check",
            true,
            vec![
                HirStmt::Let {
                    name: "dead".to_string(),
                    ty: Some(HirType::Int),
                    init: Some(HirExpr::Literal(HirLiteral::Int(10))),
                    is_const: false,
                    is_borrowed: None,
                    is_atomic: false,
                },
                HirStmt::Let {
                    name: "alive".to_string(),
                    ty: Some(HirType::Int),
                    init: Some(HirExpr::BinaryOp(
                        Box::new(HirExpr::LoadVar("dead".to_string())),
                        BinOp::Add,
                        Box::new(HirExpr::Literal(HirLiteral::Int(5))),
                    )),
                    is_const: false,
                    is_borrowed: None,
                    is_atomic: false,
                },
                HirStmt::Expr(HirExpr::Await(Box::new(HirExpr::Literal(HirLiteral::Int(
                    0,
                ))))),
                HirStmt::Return(Some(HirExpr::LoadVar("alive".to_string()))),
            ],
        );
        let a = analyze_async_function(&f);
        assert_eq!(a.suspension_points.len(), 1);
        assert!(a.live_locals.contains(&"alive".to_string()));
        assert!(a.stack_only_locals.contains(&"dead".to_string()));
    }
}
