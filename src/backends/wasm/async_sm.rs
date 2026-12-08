//! WASM coroutine-style await state machines for `async fn`.
//!
//! Each `async fn` is lowered to a poll state machine that:
//! - allocates a frame in linear memory (state i32 + spilled locals + HTTP handle)
//! - resumes across await points via `br_table` / if-chain
//! - at host HTTP await: `request_start`, store handle, yield pending (or the
//!   driver loops until ready — sync main keeps blocking poll)
//!
//! OS reactor / `spawn` / `std:async` remain `WASM-ASYNC-E001`.

use crate::parsing::ast::{Expr, ExprKind, Stmt, StmtKind};

/// Frame header layout (bytes) in linear memory.
pub const FRAME_OFF_STATE: u32 = 0;
pub const FRAME_OFF_HANDLE: u32 = 4;
pub const FRAME_OFF_RESULT: u32 = 8;
pub const FRAME_OFF_FLAGS: u32 = 12;
pub const FRAME_HEADER_SIZE: u32 = 16;

pub const POLL_PENDING: i32 = 0;
pub const POLL_READY: i32 = 1;
pub const POLL_ERROR: i32 = -1;
pub const POLL_CANCELLED: i32 = -2;

pub const FRAME_FLAG_CANCELLED: i32 = 1;
pub const FRAME_FLAG_ERROR: i32 = 2;

/// Lifecycle state of a WASM future.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FutureState {
    Pending,
    Ready,
    Error(i32),
    Cancelled,
}

impl FutureState {
    pub fn from_poll_code(code: i32) -> Self {
        match code {
            0 => Self::Pending,
            1 => Self::Ready,
            -2 => Self::Cancelled,
            other => Self::Error(other),
        }
    }

    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Pending)
    }

    /// Transition to a new state, rejecting illegal transitions from terminal states.
    pub fn transition(self, next: Self) -> Result<Self, String> {
        if self.is_terminal() {
            return Err(format!(
                "WASM-ASYNC-E002: illegal future transition from terminal state {self:?} to {next:?}"
            ));
        }
        Ok(next)
    }
}

/// One await suspension discovered in an async body.
#[derive(Debug, Clone)]
pub struct AwaitSite {
    pub id: usize,
    /// Statement index in the flattened body where this await appears.
    pub stmt_index: usize,
    /// Locals that must be spilled across this await (best-effort AST liveness).
    pub live_locals: Vec<String>,
}

/// Plan for compiling one `async fn` body as a WASM state machine.
#[derive(Debug, Clone)]
pub struct WasmAsyncPlan {
    pub await_sites: Vec<AwaitSite>,
    /// All locals/params spilled into the frame (name → byte offset).
    pub frame_slots: Vec<(String, u32)>,
    pub frame_size: u32,
    /// Number of resume states (= await_sites.len() + 1 for the epilogue).
    pub state_count: usize,
}

/// Collect names assigned/declared before `before_stmt` that may still be live.
fn declared_before(body: &[Stmt], before_stmt: usize) -> Vec<String> {
    let mut names = Vec::new();
    for stmt in body.iter().take(before_stmt) {
        match &stmt.kind {
            StmtKind::Let(name, _, _, _, _, _) => {
                if !names.iter().any(|n| n == name) {
                    names.push(name.clone());
                }
            }
            _ => {}
        }
    }
    names
}

fn expr_is_await(e: &Expr) -> bool {
    matches!(e.kind, ExprKind::Await(_))
}

fn stmt_await_inner(stmt: &Stmt) -> Option<&Expr> {
    match &stmt.kind {
        StmtKind::Let(_, Some(init), _, _, _, _) => {
            if let ExprKind::Await(inner) = &init.kind {
                Some(inner)
            } else {
                None
            }
        }
        StmtKind::ExprStmt(e) => {
            if let ExprKind::Await(inner) = &e.kind {
                Some(inner)
            } else {
                None
            }
        }
        StmtKind::Return(Some(e)) => {
            if let ExprKind::Await(inner) = &e.kind {
                Some(inner)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Analyze an async function body for await suspension points.
///
/// Only **top-level** await statements become SM resume sites. Awaits nested
/// inside `while` / `if` / blocks are *not* sites: registering the enclosing
/// control-flow statement as a site caused the drive loop to re-enter the same
/// state forever (never advancing), which hung WASM parity tests. Nested
/// `await async_fn(...)` calls are self-driving and compile as ordinary calls
/// via `gen_stmt` / `emit_await_host_http`; nested host HTTP awaits use the
/// blocking poll path in that same emitter.
pub fn plan_wasm_async(
    params: &[(String, Option<Expr>, Option<String>)],
    body: &[Stmt],
) -> WasmAsyncPlan {
    let mut await_sites = Vec::new();
    for (stmt_index, stmt) in body.iter().enumerate() {
        if stmt_await_inner(stmt).is_some() {
            let mut live = declared_before(body, stmt_index);
            // Parameters are always candidates to spill.
            for (p, _, _) in params {
                let clean = p.trim_start_matches("...").to_string();
                if !live.iter().any(|n| n == &clean) {
                    live.push(clean);
                }
            }
            // Binding introduced by `let x = await ...` is NOT live across this await.
            await_sites.push(AwaitSite {
                id: await_sites.len(),
                stmt_index,
                live_locals: live,
            });
        }
    }

    // Dense packing must match wasm local representation: the compiler stores
    // i64 / untyped / f64 locals with 8-byte f64.store. Phase 27 packed unknown
    // slots as 4 bytes, so spilling `let a = await …` overwrote param `n` and
    // broke `pipeline(10)` (wasm printed 7 instead of 47).
    // Handle header slot is always reserved (async poll needs it).
    let mut frame_slots = Vec::new();
    let mut next = FRAME_HEADER_SIZE;
    let mut seen = std::collections::HashSet::new();
    let slot_width = |name: &str, ty_hint: Option<&str>| -> u32 {
        let t = ty_hint.unwrap_or("").to_ascii_lowercase();
        // Mirror compiler.rs `is_i32_type`: only true i32-ish types get 4 bytes.
        let is_i32ish = matches!(
            t.as_str(),
            "int" | "i32" | "i16" | "i8" | "u32" | "u16" | "u8" | "bool" | "string" | "String"
        ) || t.ends_with("_i32");
        if is_i32ish && !name.ends_with("_f64") {
            4
        } else {
            8 // i64 / u64 / f64 / number / unknown / await bindings
        }
    };
    let place = |name: String, w: u32, next: &mut u32, slots: &mut Vec<(String, u32)>| {
        if w == 8 {
            *next = (*next + 7) & !7; // natural align for f64.store
        }
        slots.push((name, *next));
        *next += w;
    };
    for (p, _, ty) in params {
        let clean = p.trim_start_matches("...").to_string();
        if seen.insert(clean.clone()) {
            let w = slot_width(&clean, ty.as_deref());
            place(clean, w, &mut next, &mut frame_slots);
        }
    }
    for site in &await_sites {
        for name in &site.live_locals {
            if seen.insert(name.clone()) {
                let w = slot_width(name, None);
                place(name.clone(), w, &mut next, &mut frame_slots);
            }
        }
    }
    // Also reserve slots for await result bindings (`let h = await ...`).
    for stmt in body {
        if let StmtKind::Let(name, Some(init), ty, _, _, _) = &stmt.kind {
            if expr_is_await(init) && seen.insert(name.clone()) {
                let w = slot_width(name, ty.as_deref());
                place(name.clone(), w, &mut next, &mut frame_slots);
            }
        }
    }

    let frame_size = (next + 15) & !15;
    let state_count = await_sites.len() + 1;
    WasmAsyncPlan {
        await_sites,
        frame_slots,
        frame_size,
        state_count,
    }
}

/// Retained for future loop-aware SM lowering / diagnostics (nested awaits are
/// intentionally not SM sites today — see `plan_wasm_async`).
#[allow(dead_code)]
fn stmt_contains_nested_await(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::Let(_, Some(init), _, _, _, _) => expr_contains_await(init),
        StmtKind::ExprStmt(e) | StmtKind::Return(Some(e)) => expr_contains_await(e),
        StmtKind::Block(stmts) => stmts.iter().any(stmt_contains_nested_await),
        StmtKind::If {
            then_branch,
            else_branch,
            cond,
            ..
        } => {
            expr_contains_await(cond)
                || stmt_contains_nested_await(then_branch)
                || else_branch
                    .as_ref()
                    .map(|s| stmt_contains_nested_await(s))
                    .unwrap_or(false)
        }
        StmtKind::While { cond, body, .. } => {
            expr_contains_await(cond) || stmt_contains_nested_await(body)
        }
        _ => false,
    }
}

#[allow(dead_code)]
fn expr_contains_await(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Await(_) => true,
        ExprKind::Binary(l, _, r) | ExprKind::Logical(l, _, r) => {
            expr_contains_await(l) || expr_contains_await(r)
        }
        ExprKind::Unary(_, i)
        | ExprKind::Grouping(i)
        | ExprKind::NonNull(i)
        | ExprKind::Spread(i) => expr_contains_await(i),
        ExprKind::Call(c, args, _) => {
            expr_contains_await(c) || args.iter().any(expr_contains_await)
        }
        ExprKind::Conditional(c, t, el) => {
            expr_contains_await(c) || expr_contains_await(t) || expr_contains_await(el)
        }
        ExprKind::Assign(_, r) | ExprKind::AssignOp(_, _, r) => expr_contains_await(r),
        _ => false,
    }
}

/// Split body into segments separated by top-level await statements.
/// Segment `i` runs when `state == i`, then hits await site `i` (except the last).
pub fn split_body_at_awaits(body: &[Stmt], plan: &WasmAsyncPlan) -> Vec<Vec<Stmt>> {
    if plan.await_sites.is_empty() {
        return vec![body.to_vec()];
    }
    let mut segments = Vec::new();
    let mut start = 0usize;
    for site in &plan.await_sites {
        let mut seg: Vec<Stmt> = body[start..site.stmt_index].to_vec();
        // Include the await statement itself in this segment (emitter handles suspend).
        seg.push(body[site.stmt_index].clone());
        segments.push(seg);
        start = site.stmt_index + 1;
    }
    segments.push(body[start..].to_vec());
    segments
}

pub fn frame_slot(plan: &WasmAsyncPlan, name: &str) -> Option<u32> {
    plan.frame_slots
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, off)| *off)
}
