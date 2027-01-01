//! Drop Insertion Pass (Phase 3)
//!
//! Plans drop operations at lifetime boundaries based on ownership and
//! borrowing information. This provides a conservative plan which can be
//! enriched with finer-grained scope/lifetime info in follow-ups.

use crate::parsing::hir::{HirExpr, HirFunction, HirStmt};
use crate::stdlib::create_stdlib;
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropReason {
    ScopeExit,
    Return,
    RegionExit,
    /// Locals nested inside a loop when `break` exits the loop early.
    Break,
    /// Locals nested inside a loop body when `continue` starts the next iteration.
    Continue,
    /// Unwinding via `throw`: drop every still-owned local in open scopes
    /// (including partially initialized prefixes of a scope).
    Throw,
    /// Ownership transferred out of a local or field via an explicit move.
    MovedOut,
    /// Owned capture released when its enclosing closure value dies.
    ClosureCapture,
}

impl DropReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ScopeExit => "scope_exit",
            Self::Return => "return",
            Self::RegionExit => "region_exit",
            Self::Break => "break",
            Self::Continue => "continue",
            Self::Throw => "throw",
            Self::MovedOut => "moved_out",
            Self::ClosureCapture => "closure_capture",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropEvent {
    /// Local name, or `base.field` for field-level events.
    pub var: String,
    pub location: String,
    pub reason: DropReason,
}

/// Nested drop plan for a lambda/closure body, including owned captures that
/// must be released when the closure value itself is destroyed.
#[derive(Debug, Clone, Default)]
pub struct ClosureDropPlan {
    pub location: String,
    /// Outer locals whose ownership was moved into this closure.
    pub owned_captures: Vec<String>,
    pub body: DropPlan,
}

/// Drop order per scope level (LIFO within each scope)
#[derive(Debug, Clone, Default)]
pub struct ScopedDrops {
    pub drops_by_scope: Vec<Vec<String>>, // Stack of scope drop lists (LIFO within scope)
    /// Base local → fields that have already been moved out (partial moves).
    /// Residual aggregate drop still runs for the base name at scope exit
    /// when no typed layout is available.
    pub moved_fields: std::collections::HashMap<String, HashSet<String>>,
    /// Local → class/struct type name for typed residual field drops.
    pub local_types: std::collections::HashMap<String, String>,
    /// First scope abandoned by a throw caught in this function.
    pub try_scope_depths: Vec<usize>,
}

#[derive(Debug, Default, Clone)]
pub struct DropPlan {
    pub planned: usize,
    pub events: Vec<DropEvent>,
    /// Persisted nested plans for closures (no longer discarded).
    pub nested_closures: Vec<ClosureDropPlan>,
}

impl DropPlan {
    /// Generate a debug report showing drop order and reasons
    pub fn debug_report(&self) -> String {
        let mut report = String::from("=== Drop Plan Report ===\n");
        report.push_str(&format!("Total drops planned: {}\n\n", self.planned));

        for (idx, event) in self.events.iter().enumerate() {
            report.push_str(&format!(
                "[{}] {} at {} ({})\n",
                idx + 1,
                event.var,
                event.location,
                event.reason.as_str()
            ));
        }
        report
    }

    /// Check if a variable has a drop event
    pub fn has_drop(&self, var: &str) -> bool {
        self.events.iter().any(|e| e.var == var)
    }

    /// Get all drop events for a specific variable
    pub fn drops_for(&self, var: &str) -> Vec<&DropEvent> {
        self.events.iter().filter(|e| e.var == var).collect()
    }

    /// Get drops at a specific location
    pub fn drops_at_location(&self, loc: &str) -> Vec<&DropEvent> {
        self.events.iter().filter(|e| e.location == loc).collect()
    }
}

/// Drop planner: orchestrates drop event planning
#[derive(Debug, Default)]
#[allow(dead_code)]
pub struct DropPlanner {
    builtin_names: HashSet<String>,
    module_fn_names: HashSet<String>,
    /// Class/struct name → field names in declaration order (typed residual drops).
    struct_layouts: std::collections::HashMap<String, Vec<String>>,
}

impl DropPlanner {
    pub fn new() -> Self {
        let registry = create_stdlib();
        let builtin_names: HashSet<String> = registry
            .all_names()
            .into_iter()
            .map(|s| s.to_string())
            .collect();
        Self {
            builtin_names,
            module_fn_names: HashSet::new(),
            struct_layouts: std::collections::HashMap::new(),
        }
    }

    pub fn new_with_fn_names(fn_names: HashSet<String>) -> Self {
        let registry = create_stdlib();
        let builtin_names: HashSet<String> = registry
            .all_names()
            .into_iter()
            .map(|s| s.to_string())
            .collect();
        Self {
            builtin_names,
            module_fn_names: fn_names,
            struct_layouts: std::collections::HashMap::new(),
        }
    }

    /// Provide class/struct field layouts so partial moves can drop residual
    /// fields by name instead of only the whole aggregate.
    pub fn with_struct_layouts(
        mut self,
        layouts: std::collections::HashMap<String, Vec<String>>,
    ) -> Self {
        self.struct_layouts = layouts;
        self
    }

    /// Record typed residual / whole-local drop events for `var`.
    fn push_local_drop(
        &self,
        var: &str,
        loc: &str,
        reason: DropReason,
        scopes: &ScopedDrops,
        plan: &mut DropPlan,
    ) {
        if let Some(moved) = scopes.moved_fields.get(var) {
            if let Some(type_name) = scopes.local_types.get(var) {
                if let Some(fields) = self.struct_layouts.get(type_name) {
                    for field in fields.iter().rev() {
                        if moved.contains(field) {
                            continue;
                        }
                        plan.events.push(DropEvent {
                            var: format!("{var}.{field}"),
                            location: loc.to_string(),
                            reason,
                        });
                    }
                    return;
                }
            }
        }
        plan.events.push(DropEvent {
            var: var.to_string(),
            location: loc.to_string(),
            reason,
        });
    }

    /// Compute a drop plan for a given HIR function.
    ///
    /// This scan tracks owned locals introduced via `let` (when not
    /// marked as borrowed) and emits drop events when leaving scopes or
    /// returning. Moves detected in simple assignments discount the owner.
    pub fn plan(&self, func: &HirFunction) -> DropPlan {
        let mut plan = DropPlan::default();
        let mut scopes = ScopedDrops {
            drops_by_scope: vec![Vec::new()],
            moved_fields: std::collections::HashMap::new(),
            local_types: std::collections::HashMap::new(),
            try_scope_depths: Vec::new(),
        };
        let mut loop_frames = Vec::new();

        self.plan_block(
            "fn".to_string(),
            &func.body,
            &mut scopes,
            &mut loop_frames,
            &mut plan,
        );

        if let Some(fn_locals) = scopes.drops_by_scope.pop() {
            for var in fn_locals.into_iter().rev() {
                self.push_local_drop(&var, "fn.exit", DropReason::Return, &scopes, &mut plan);
            }
        }

        plan.planned = plan.events.len();
        plan
    }

    fn plan_block(
        &self,
        loc: String,
        block: &std::sync::Arc<Vec<HirStmt>>,
        scopes: &mut ScopedDrops,
        loop_frames: &mut Vec<usize>,
        plan: &mut DropPlan,
    ) {
        for (idx, stmt) in block.iter().enumerate() {
            let this_loc = format!("{loc}.{idx}");
            self.plan_stmt(this_loc, stmt, scopes, loop_frames, plan);
        }
    }

    /// Emit LIFO drops for every scope nested inside the current loop frame.
    /// Events are recorded without removing ownership from the planner state so
    /// normal loop-exit paths still plan their own drops.
    fn emit_loop_local_drops(
        &self,
        loc: &str,
        reason: DropReason,
        scopes: &ScopedDrops,
        loop_frames: &[usize],
        plan: &mut DropPlan,
    ) {
        let Some(&frame) = loop_frames.last() else {
            return;
        };
        if frame >= scopes.drops_by_scope.len() {
            return;
        }
        for scope_idx in (frame..scopes.drops_by_scope.len()).rev() {
            for var in scopes.drops_by_scope[scope_idx].iter().rev() {
                self.push_local_drop(var, loc, reason, scopes, plan);
            }
        }
    }

    fn plan_stmt(
        &self,
        loc: String,
        stmt: &HirStmt,
        scopes: &mut ScopedDrops,
        loop_frames: &mut Vec<usize>,
        plan: &mut DropPlan,
    ) {
        match stmt {
            HirStmt::Let {
                name,
                ty,
                init,
                is_borrowed,
                ..
            } => {
                let needs_drop = is_borrowed.is_none()
                    || init.as_ref().map_or(false, |e| {
                        matches!(e, HirExpr::Share(_) | HirExpr::Downgrade(_))
                    });
                if needs_drop {
                    if let Some(top) = scopes.drops_by_scope.last_mut() {
                        top.push(name.clone());
                    }
                    if let Some(t) = ty {
                        match t {
                            crate::parsing::hir::HirType::Class(n)
                            | crate::parsing::hir::HirType::Instance(n) => {
                                scopes.local_types.insert(name.clone(), n.clone());
                            }
                            _ => {}
                        }
                    }
                }
                if let Some(expr) = init {
                    self.visit_expr_moves(&loc, expr, scopes, plan);
                }
            }
            HirStmt::Assign {
                target,
                value,
                is_move,
            } => {
                // If moving from a local or field, discount ownership so it is
                // not double-dropped at scope exit.
                if *is_move {
                    match value {
                        HirExpr::LoadVar(src) => {
                            // Whole-local move: remove from drop set (destination owns it).
                            self.remove_from_scopes(src, scopes);
                            scopes.moved_fields.remove(src);
                        }
                        HirExpr::MemberAccess(base, field) => {
                            if let HirExpr::LoadVar(base_name) = base.as_ref() {
                                // Field move: record moved field; residual aggregate
                                // still drops at scope exit for the base local.
                                scopes
                                    .moved_fields
                                    .entry(base_name.clone())
                                    .or_default()
                                    .insert(field.clone());
                                plan.events.push(DropEvent {
                                    var: format!("{base_name}.{field}"),
                                    location: loc.clone(),
                                    reason: DropReason::MovedOut,
                                });
                            }
                        }
                        _ => {}
                    }
                }
                // Visiting both sides for nested moves/borrows indicator
                self.visit_expr_moves(&loc, target, scopes, plan);
                self.visit_expr_moves(&loc, value, scopes, plan);
            }
            HirStmt::Block(stmts) => {
                scopes.drops_by_scope.push(Vec::new());
                for (i, s) in stmts.iter().enumerate() {
                    let inner_loc = format!("{loc}.b{i}");
                    self.plan_stmt(inner_loc, s, scopes, loop_frames, plan);
                }
                // Scope exit: drop locals from this scope (LIFO).
                if let Some(locals) = scopes.drops_by_scope.pop() {
                    for v in locals.into_iter().rev() {
                        self.push_local_drop(&v, &loc, DropReason::ScopeExit, scopes, plan);
                    }
                }
            }
            HirStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.visit_expr_moves(&loc, cond, scopes, plan);
                let entry = scopes.clone();
                scopes.drops_by_scope.push(Vec::new());
                self.plan_stmt(
                    format!("{loc}.then"),
                    then_branch,
                    scopes,
                    loop_frames,
                    plan,
                );
                if let Some(locals) = scopes.drops_by_scope.pop() {
                    for v in locals.into_iter().rev() {
                        self.push_local_drop(
                            &v,
                            &format!("{loc}.then.exit"),
                            DropReason::ScopeExit,
                            scopes,
                            plan,
                        );
                    }
                }
                // Each arm starts with the same ownership state. A return or
                // throw in one arm must not consume the other arm's owners.
                *scopes = entry.clone();
                if let Some(else_b) = else_branch {
                    scopes.drops_by_scope.push(Vec::new());
                    self.plan_stmt(format!("{loc}.else"), else_b, scopes, loop_frames, plan);
                    if let Some(locals) = scopes.drops_by_scope.pop() {
                        for v in locals.into_iter().rev() {
                            self.push_local_drop(
                                &v,
                                &format!("{loc}.else.exit"),
                                DropReason::ScopeExit,
                                scopes,
                                plan,
                            );
                        }
                    }
                }
                *scopes = entry;
            }
            HirStmt::While { cond, body } => {
                self.visit_expr_moves(&loc, cond, scopes, plan);
                scopes.drops_by_scope.push(Vec::new());
                loop_frames.push(scopes.drops_by_scope.len() - 1);
                self.plan_stmt(format!("{loc}.loop"), body, scopes, loop_frames, plan);
                loop_frames.pop();
                if let Some(locals) = scopes.drops_by_scope.pop() {
                    for v in locals.into_iter().rev() {
                        self.push_local_drop(&v, &loc, DropReason::ScopeExit, scopes, plan);
                    }
                }
            }
            HirStmt::ForIn { var, iter, body } => {
                self.visit_expr_moves(&loc, iter, scopes, plan);
                // The final item remains visible after the loop. For a
                // literal of fresh instances, lowering releases the previous
                // item at replacement and the enclosing scope owns the last.
                let owns_items = matches!(iter, HirExpr::ArrayLiteral(items)
                    if !items.is_empty() && items.iter().all(|item| matches!(item, HirExpr::NewInstance(..))));
                if owns_items
                    && !scopes
                        .drops_by_scope
                        .iter()
                        .any(|scope| scope.contains(var))
                    && let Some(scope) = scopes.drops_by_scope.last_mut()
                {
                    scope.push(var.clone());
                }
                scopes.drops_by_scope.push(if owns_items {
                    Vec::new()
                } else {
                    vec![var.clone()]
                });
                loop_frames.push(scopes.drops_by_scope.len() - 1);
                // Use `.loop` so break/continue locs align with LIR lowering
                // (same suffix as `While`).
                self.plan_stmt(format!("{loc}.loop"), body, scopes, loop_frames, plan);
                loop_frames.pop();
                if let Some(locals) = scopes.drops_by_scope.pop() {
                    for v in locals.into_iter().rev() {
                        self.push_local_drop(&v, &loc, DropReason::ScopeExit, scopes, plan);
                    }
                }
            }
            HirStmt::LetTuple { names, init, .. } => {
                if let Some(expr) = init {
                    self.visit_expr_moves(&loc, expr, scopes, plan);
                }
                if let Some(top) = scopes.drops_by_scope.last_mut() {
                    for name in names {
                        top.push(name.clone());
                    }
                }
            }
            HirStmt::TryCatch {
                try_block,
                catch_block,
                error_name,
            } => {
                // Handle try block
                let entry = scopes.clone();
                scopes.try_scope_depths.push(scopes.drops_by_scope.len());
                scopes.drops_by_scope.push(Vec::new());
                self.plan_stmt(format!("{loc}.try"), try_block, scopes, loop_frames, plan);
                if let Some(locals) = scopes.drops_by_scope.pop() {
                    for v in locals.into_iter().rev() {
                        self.push_local_drop(&v, &loc, DropReason::ScopeExit, scopes, plan);
                    }
                }
                *scopes = entry.clone();
                // Handle catch block, which owns what was thrown. Drops go by
                // name, so one that hides another variable is left alive.
                let is_hiding = scopes
                    .drops_by_scope
                    .iter()
                    .flatten()
                    .any(|v| v == error_name);
                scopes.drops_by_scope.push(if is_hiding {
                    Vec::new()
                } else {
                    vec![error_name.clone()]
                });
                self.plan_stmt(
                    format!("{loc}.catch"),
                    catch_block,
                    scopes,
                    loop_frames,
                    plan,
                );
                if let Some(locals) = scopes.drops_by_scope.pop() {
                    for v in locals.into_iter().rev() {
                        self.push_local_drop(&v, &loc, DropReason::ScopeExit, scopes, plan);
                    }
                }
                *scopes = entry;
            }
            HirStmt::Region { body, .. } => {
                scopes.drops_by_scope.push(Vec::new());
                self.plan_stmt(format!("{loc}.region"), body, scopes, loop_frames, plan);
                if let Some(locals) = scopes.drops_by_scope.pop() {
                    for v in locals.into_iter().rev() {
                        self.push_local_drop(&v, &loc, DropReason::RegionExit, scopes, plan);
                    }
                }
            }
            HirStmt::Unsafe(inner) => {
                self.plan_stmt(format!("{loc}.unsafe"), inner, scopes, loop_frames, plan);
            }
            HirStmt::Return(expr) => {
                if let Some(expr) = expr {
                    self.visit_expr_moves(&loc, expr, scopes, plan);
                }
                self.emit_all_scope_drops(&loc, DropReason::Return, scopes, plan);
            }
            HirStmt::Throw(expr) => {
                self.visit_expr_moves(&loc, expr, scopes, plan);
                // Throw unwinds through open scopes; plan LIFO drops for every
                // local that was successfully bound (partial-init prefix stays).
                let first = scopes.try_scope_depths.last().copied().unwrap_or(0);
                for scope_locals in scopes.drops_by_scope[first..].iter().rev() {
                    for var in scope_locals.iter().rev() {
                        self.push_local_drop(var, &loc, DropReason::Throw, scopes, plan);
                    }
                }
            }
            HirStmt::Break => {
                self.emit_loop_local_drops(&loc, DropReason::Break, scopes, loop_frames, plan);
            }
            HirStmt::Continue => {
                self.emit_loop_local_drops(&loc, DropReason::Continue, scopes, loop_frames, plan);
            }
            HirStmt::Expr(e) => {
                self.visit_expr_moves(&loc, e, scopes, plan);
            }
            _ => {}
        }
    }

    /// Record cleanup on this exit edge without consuming other paths' state.
    fn emit_all_scope_drops(
        &self,
        loc: &str,
        reason: DropReason,
        scopes: &ScopedDrops,
        plan: &mut DropPlan,
    ) {
        for scope_locals in scopes.drops_by_scope.iter().rev() {
            for v in scope_locals.iter().rev() {
                self.push_local_drop(v, loc, reason, scopes, plan);
            }
        }
    }

    /// Track moves and usage through expressions
    fn visit_expr_moves(
        &self,
        loc: &str,
        expr: &HirExpr,
        scopes: &mut ScopedDrops,
        plan: &mut DropPlan,
    ) {
        match expr {
            HirExpr::Call(func, args, _) => {
                // If the function expression is a simple variable load (a function name),
                // treat it as a non-move use here (no warning) and don't traverse into it.
                if let HirExpr::LoadVar(_) = func.as_ref() {
                    // skip visiting the function identifier to avoid false-positive move warnings
                } else {
                    self.visit_expr_moves(loc, func, scopes, plan);
                }
                // In AdeshLang, function arguments are borrowed by default.
                // Local variables remain live in scope until explicit move or scope exit.
                for arg in args {
                    self.visit_expr_moves(loc, arg, scopes, plan);
                }
            }
            HirExpr::MethodCall(obj, _, args) => {
                self.visit_expr_moves(loc, obj, scopes, plan);
                for arg in args {
                    self.visit_expr_moves(loc, arg, scopes, plan);
                }
            }
            HirExpr::LoadVar(_name) => {
                // Read of local variable - variables are auto-managed and borrowed as needed
            }
            HirExpr::Lambda(params, body, _) => {
                // Persist a nested DropPlan for the closure body. Captures that
                // are moved out of the outer scope become owned by the closure
                // and are planned as ClosureCapture drops at closure death.
                let mut nested_scopes = ScopedDrops {
                    drops_by_scope: vec![Vec::new()],
                    moved_fields: std::collections::HashMap::new(),
                    local_types: std::collections::HashMap::new(),
                    try_scope_depths: Vec::new(),
                };
                let mut nested_loops = Vec::new();
                let mut body_plan = DropPlan::default();
                let param_names: HashSet<String> = params.iter().map(|(n, _)| n.clone()).collect();
                for (i, s) in body.iter().enumerate() {
                    self.plan_stmt(
                        format!("closure.{i}"),
                        s,
                        &mut nested_scopes,
                        &mut nested_loops,
                        &mut body_plan,
                    );
                }
                if let Some(locals) = nested_scopes.drops_by_scope.pop() {
                    for var in locals.into_iter().rev() {
                        self.push_local_drop(
                            &var,
                            "closure.exit",
                            DropReason::Return,
                            &nested_scopes,
                            &mut body_plan,
                        );
                    }
                }
                body_plan.planned = body_plan.events.len();

                let mut owned_captures = Vec::new();
                for ev in &body_plan.events {
                    if matches!(ev.reason, DropReason::MovedOut)
                        && !ev.var.contains('.')
                        && !param_names.contains(&ev.var)
                        && self.is_in_scopes(&ev.var, scopes)
                    {
                        owned_captures.push(ev.var.clone());
                        self.remove_from_scopes(&ev.var, scopes);
                    }
                }
                owned_captures.sort();
                owned_captures.dedup();

                // Closure death: owned captures drop with the closure value.
                for cap in &owned_captures {
                    plan.events.push(DropEvent {
                        var: cap.clone(),
                        location: format!("{loc}.closure_drop"),
                        reason: DropReason::ClosureCapture,
                    });
                }
                plan.nested_closures.push(ClosureDropPlan {
                    location: loc.to_string(),
                    owned_captures,
                    body: body_plan,
                });
            }
            _ => {
                // Fall through to general expression visitation
                self.visit_expr_generic(loc, expr, scopes, plan);
            }
        }
    }

    /// General expression visitation for nested structure traversal
    fn visit_expr_generic(
        &self,
        loc: &str,
        expr: &HirExpr,
        scopes: &mut ScopedDrops,
        plan: &mut DropPlan,
    ) {
        match expr {
            HirExpr::BinaryOp(l, _, r) => {
                self.visit_expr_moves(loc, l, scopes, plan);
                self.visit_expr_moves(loc, r, scopes, plan);
            }
            HirExpr::UnaryOp(_, e)
            | HirExpr::Await(e)
            | HirExpr::Spawn(e)
            | HirExpr::BorrowImmut(e)
            | HirExpr::BorrowMut(e)
            | HirExpr::Borrow(e, _)
            | HirExpr::Deref(e)
            | HirExpr::Move(e)
            | HirExpr::Cast(e, _)
            | HirExpr::Free(e)
            | HirExpr::Alloc(_, e)
            | HirExpr::Update(e, _, _)
            | HirExpr::StoreVar(_, e)
            | HirExpr::AssignTuple(_, e)
            | HirExpr::AssignObject(_, e)
            | HirExpr::NonNull(e)
            | HirExpr::Share(e)
            | HirExpr::Downgrade(e) => {
                self.visit_expr_moves(loc, e, scopes, plan);
            }
            HirExpr::ArrayLiteral(items)
            | HirExpr::SetLiteral(items)
            | HirExpr::TupleLiteral(items)
            | HirExpr::NewInstance(_, items) => {
                for it in items {
                    self.visit_expr_moves(loc, it, scopes, plan);
                }
            }
            HirExpr::ObjectLiteral(fields) | HirExpr::StructLiteral(_, fields) => {
                for (_, value) in fields {
                    self.visit_expr_moves(loc, value, scopes, plan);
                }
            }
            HirExpr::Match(subject, arms) => {
                self.visit_expr_moves(loc, subject, scopes, plan);
                for (_, body) in arms {
                    self.visit_expr_moves(loc, body, scopes, plan);
                }
            }
            HirExpr::DictLiteral(kvs) => {
                for (k, v) in kvs {
                    self.visit_expr_moves(loc, k, scopes, plan);
                    self.visit_expr_moves(loc, v, scopes, plan);
                }
            }
            HirExpr::Index(a, b) => {
                self.visit_expr_moves(loc, a, scopes, plan);
                self.visit_expr_moves(loc, b, scopes, plan);
            }
            HirExpr::MemberAccess(a, _) => {
                self.visit_expr_moves(loc, a, scopes, plan);
            }
            HirExpr::SetMember(a, _, b) => {
                self.visit_expr_moves(loc, a, scopes, plan);
                self.visit_expr_moves(loc, b, scopes, plan);
            }
            HirExpr::Conditional(a, b, c) => {
                self.visit_expr_moves(loc, a, scopes, plan);
                self.visit_expr_moves(loc, b, scopes, plan);
                self.visit_expr_moves(loc, c, scopes, plan);
            }
            HirExpr::Range(a, b, _) => {
                self.visit_expr_moves(loc, a, scopes, plan);
                self.visit_expr_moves(loc, b, scopes, plan);
            }
            HirExpr::Spread(a) => {
                self.visit_expr_moves(loc, a, scopes, plan);
            }
            HirExpr::OptionalGet(a, _) => {
                self.visit_expr_moves(loc, a, scopes, plan);
            }
            HirExpr::Format(a, _) => {
                self.visit_expr_moves(loc, a, scopes, plan);
            }
            _ => {}
        }
    }

    /// Remove a variable from the current scope's owned set
    #[allow(dead_code)]
    fn remove_from_scopes(&self, var: &str, scopes: &mut ScopedDrops) {
        for scope_locals in scopes.drops_by_scope.iter_mut().rev() {
            if let Some(pos) = scope_locals.iter().position(|v| v == var) {
                scope_locals.remove(pos);
                return;
            }
        }
    }

    /// Check if a variable is still owned in any active scope
    #[allow(dead_code)]
    fn is_in_scopes(&self, var: &str, scopes: &ScopedDrops) -> bool {
        scopes
            .drops_by_scope
            .iter()
            .any(|scope| scope.iter().any(|v| v == var))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsing::hir::{HirExpr, HirFunction, HirLiteral, HirStmt};

    #[test]
    fn conditional_exit_preserves_other_paths_cleanup() {
        let planner = DropPlanner::new();
        let mut scopes = ScopedDrops {
            drops_by_scope: vec![vec!["outer".into()]],
            ..ScopedDrops::default()
        };
        let mut plan = DropPlan::default();
        let branch = HirStmt::If {
            cond: HirExpr::Literal(HirLiteral::Bool(true)),
            then_branch: Box::new(HirStmt::Return(None)),
            else_branch: Some(Box::new(HirStmt::Throw(HirExpr::Literal(HirLiteral::Int(
                1,
            ))))),
        };
        planner.plan_stmt(
            "if".into(),
            &branch,
            &mut scopes,
            &mut Vec::new(),
            &mut plan,
        );
        planner.plan_stmt(
            "after".into(),
            &HirStmt::Return(None),
            &mut scopes,
            &mut Vec::new(),
            &mut plan,
        );
        for (location, reason) in [
            ("if.then", DropReason::Return),
            ("if.else", DropReason::Throw),
            ("after", DropReason::Return),
        ] {
            assert_eq!(
                plan.events
                    .iter()
                    .filter(|e| e.var == "outer" && e.location == location && e.reason == reason)
                    .count(),
                1
            );
        }
    }

    #[test]
    fn planner_smoke() {
        // Empty function → no drops
        let f = HirFunction {
            name: "f".into(),
            params: vec![],
            body: std::sync::Arc::new(vec![] as Vec<HirStmt>),
            ret_type: None,
            is_async: false,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
            generic: None,
        };
        let planner = DropPlanner::new();
        let plan = planner.plan(&f);
        assert_eq!(plan.planned, 0);
        assert!(plan.events.is_empty());
    }

    #[test]
    fn drop_simple_let_on_return() {
        // let x; return; → x should be dropped at return
        let body = vec![
            HirStmt::Let {
                name: "x".into(),
                ty: None,
                init: None,
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            },
            HirStmt::Return(None),
        ];
        let f = HirFunction {
            name: "g".into(),
            params: vec![],
            body: std::sync::Arc::new(body),
            ret_type: None,
            is_async: false,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
            generic: None,
        };
        let planner = DropPlanner::new();
        let plan = planner.plan(&f);
        assert!(plan.planned >= 1);
        assert!(
            plan.events
                .iter()
                .any(|e| e.var == "x" && matches!(e.reason, DropReason::Return))
        );
    }

    #[test]
    fn drop_move_excludes_variable() {
        // let x; let y = x (move); return; → only y should be dropped, not x
        let body = vec![
            HirStmt::Let {
                name: "x".into(),
                ty: None,
                init: None,
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            },
            HirStmt::Assign {
                target: HirExpr::LoadVar("y".to_string()),
                value: HirExpr::LoadVar("x".to_string()),
                is_move: true,
            },
            HirStmt::Return(None),
        ];
        let f = HirFunction {
            name: "h".into(),
            params: vec![],
            body: std::sync::Arc::new(body),
            ret_type: None,
            is_async: false,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
            generic: None,
        };
        let planner = DropPlanner::new();
        let plan = planner.plan(&f);
        // x should NOT have a drop (ownership moved to y)
        assert!(!plan.events.iter().any(|e| e.var == "x"));
    }

    #[test]
    fn drop_plan_diagnostics() {
        // Test diagnostic helpers
        let plan = DropPlan {
            planned: 2,
            events: vec![
                DropEvent {
                    var: "a".into(),
                    location: "fn.0".into(),
                    reason: DropReason::ScopeExit,
                },
                DropEvent {
                    var: "b".into(),
                    location: "fn.1".into(),
                    reason: DropReason::Return,
                },
            ],
            nested_closures: Vec::new(),
        };

        assert_eq!(plan.planned, 2);
        assert!(plan.has_drop("a"));
        assert!(!plan.has_drop("c"));
        assert_eq!(plan.drops_for("a").len(), 1);
        assert_eq!(plan.drops_at_location("fn.0").len(), 1);

        let report = plan.debug_report();
        assert!(report.contains("Total drops planned: 2"));
        assert!(report.contains("scope_exit"));
    }

    #[test]
    fn break_plans_drops_for_loop_locals() {
        // while { let x; break } → x must be dropped at the break location
        let loop_body = HirStmt::Block(vec![
            HirStmt::Let {
                name: "x".into(),
                ty: None,
                init: None,
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            },
            HirStmt::Break,
        ]);
        let body = vec![HirStmt::While {
            cond: HirExpr::Literal(crate::parsing::hir::HirLiteral::Bool(true)),
            body: Box::new(loop_body),
        }];
        let f = HirFunction {
            name: "loop_break".into(),
            params: vec![],
            body: std::sync::Arc::new(body),
            ret_type: None,
            is_async: false,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
            generic: None,
        };
        let plan = DropPlanner::new().plan(&f);
        let break_drops: Vec<_> = plan
            .events
            .iter()
            .filter(|e| e.var == "x" && matches!(e.reason, DropReason::Break))
            .collect();
        assert!(
            !break_drops.is_empty(),
            "break must plan drops for loop locals; plan={:?}",
            plan.events
        );
    }

    #[test]
    fn continue_plans_drops_for_loop_locals() {
        let loop_body = HirStmt::Block(vec![
            HirStmt::Let {
                name: "item".into(),
                ty: None,
                init: None,
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            },
            HirStmt::Continue,
        ]);
        let body = vec![HirStmt::While {
            cond: HirExpr::Literal(crate::parsing::hir::HirLiteral::Bool(true)),
            body: Box::new(loop_body),
        }];
        let f = HirFunction {
            name: "loop_continue".into(),
            params: vec![],
            body: std::sync::Arc::new(body),
            ret_type: None,
            is_async: false,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
            generic: None,
        };
        let plan = DropPlanner::new().plan(&f);
        assert!(
            plan.events
                .iter()
                .any(|e| e.var == "item" && matches!(e.reason, DropReason::Continue)),
            "continue must plan drops for loop locals; plan={:?}",
            plan.events
        );
    }

    #[test]
    fn break_does_not_drop_outer_locals() {
        let loop_body = HirStmt::Block(vec![HirStmt::Break]);
        let body = vec![
            HirStmt::Let {
                name: "outer".into(),
                ty: None,
                init: None,
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            },
            HirStmt::While {
                cond: HirExpr::Literal(crate::parsing::hir::HirLiteral::Bool(true)),
                body: Box::new(loop_body),
            },
        ];
        let f = HirFunction {
            name: "outer_preserved".into(),
            params: vec![],
            body: std::sync::Arc::new(body),
            ret_type: None,
            is_async: false,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
            generic: None,
        };
        let plan = DropPlanner::new().plan(&f);
        assert!(
            !plan
                .events
                .iter()
                .any(|e| e.var == "outer" && matches!(e.reason, DropReason::Break)),
            "break must not drop locals outside the loop; plan={:?}",
            plan.events
        );
        assert!(
            plan.events
                .iter()
                .any(|e| e.var == "outer" && matches!(e.reason, DropReason::Return)),
            "outer local should still drop at function exit; plan={:?}",
            plan.events
        );
    }

    #[test]
    fn throw_drops_partially_initialized_prefix() {
        let body = vec![
            HirStmt::Let {
                name: "a".into(),
                ty: Some(crate::parsing::hir::HirType::Shared(Box::new(
                    crate::parsing::hir::HirType::I32,
                ))),
                init: Some(HirExpr::Literal(HirLiteral::Int(1))),
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            },
            HirStmt::Let {
                name: "b".into(),
                ty: Some(crate::parsing::hir::HirType::Object),
                init: Some(HirExpr::Literal(HirLiteral::Null)),
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            },
            HirStmt::Throw(HirExpr::Literal(HirLiteral::Int(7))),
        ];
        let f = HirFunction {
            name: "partial".into(),
            params: vec![],
            body: std::sync::Arc::new(body),
            ret_type: None,
            is_async: false,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
            generic: None,
        };
        let plan = DropPlanner::new().plan(&f);
        let throw_vars: Vec<_> = plan
            .events
            .iter()
            .filter(|e| matches!(e.reason, DropReason::Throw))
            .map(|e| e.var.as_str())
            .collect();
        assert_eq!(
            throw_vars,
            vec!["b", "a"],
            "throw must drop initialized locals in LIFO order; plan={:?}",
            plan.events
        );
    }

    #[test]
    fn for_in_binding_is_planned_for_break_and_scope_exit() {
        let loop_body = HirStmt::Block(vec![
            HirStmt::Let {
                name: "tmp".into(),
                ty: None,
                init: None,
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            },
            HirStmt::Break,
        ]);
        let body = vec![HirStmt::ForIn {
            var: "item".into(),
            iter: HirExpr::ArrayLiteral(vec![]),
            body: Box::new(loop_body),
        }];
        let f = HirFunction {
            name: "for_in_drops".into(),
            params: vec![],
            body: std::sync::Arc::new(body),
            ret_type: None,
            is_async: false,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
            generic: None,
        };
        let plan = DropPlanner::new().plan(&f);
        assert!(
            plan.events
                .iter()
                .any(|e| e.var == "item" && matches!(e.reason, DropReason::Break)),
            "for-in binding must drop on break; plan={:?}",
            plan.events
        );
        assert!(
            plan.events
                .iter()
                .any(|e| e.var == "tmp" && matches!(e.reason, DropReason::Break)),
            "loop-local must drop on break; plan={:?}",
            plan.events
        );
    }

    #[test]
    fn field_move_records_moved_out_and_keeps_residual_base_drop() {
        let body = vec![
            HirStmt::Let {
                name: "s".into(),
                ty: Some(crate::parsing::hir::HirType::Object),
                init: Some(HirExpr::Literal(HirLiteral::Null)),
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            },
            HirStmt::Let {
                name: "x".into(),
                ty: None,
                init: Some(HirExpr::MemberAccess(
                    Box::new(HirExpr::LoadVar("s".into())),
                    "f".into(),
                )),
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            },
            // Simulate typed move of field via Assign { is_move: true }.
            HirStmt::Assign {
                target: HirExpr::LoadVar("x".into()),
                value: HirExpr::MemberAccess(Box::new(HirExpr::LoadVar("s".into())), "f".into()),
                is_move: true,
            },
            HirStmt::Return(None),
        ];
        let f = HirFunction {
            name: "field_move".into(),
            params: vec![],
            body: std::sync::Arc::new(body),
            ret_type: None,
            is_async: false,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
            generic: None,
        };
        let plan = DropPlanner::new().plan(&f);
        assert!(
            plan.events
                .iter()
                .any(|e| e.var == "s.f" && matches!(e.reason, DropReason::MovedOut)),
            "field move must record moved_out; plan={:?}",
            plan.events
        );
        assert!(
            plan.events
                .iter()
                .any(|e| e.var == "s" && matches!(e.reason, DropReason::Return)),
            "residual aggregate must still drop; plan={:?}",
            plan.events
        );
    }

    #[test]
    fn nested_closure_drop_plan_is_persisted() {
        let closure_body = vec![HirStmt::Let {
            name: "inner".into(),
            ty: None,
            init: Some(HirExpr::Literal(HirLiteral::Int(1))),
            is_const: false,
            is_borrowed: None,
            is_atomic: false,
        }];
        let body = vec![
            HirStmt::Let {
                name: "f".into(),
                ty: None,
                init: Some(HirExpr::Lambda(
                    vec![],
                    std::sync::Arc::new(closure_body),
                    false,
                )),
                is_const: false,
                is_borrowed: None,
                is_atomic: false,
            },
            HirStmt::Return(None),
        ];
        let f = HirFunction {
            name: "closure_plan".into(),
            params: vec![],
            body: std::sync::Arc::new(body),
            ret_type: None,
            is_async: false,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
            generic: None,
        };
        let plan = DropPlanner::new().plan(&f);
        assert_eq!(
            plan.nested_closures.len(),
            1,
            "closure body plan must be persisted; plan={:?}",
            plan.nested_closures
        );
        assert!(
            plan.nested_closures[0].body.has_drop("inner"),
            "nested plan must track closure locals; {:?}",
            plan.nested_closures[0].body.events
        );
    }

    #[test]
    fn let_tuple_bindings_are_planned() {
        let body = vec![
            HirStmt::LetTuple {
                names: vec!["x".into(), "y".into()],
                init: Some(HirExpr::TupleLiteral(vec![
                    HirExpr::Literal(HirLiteral::Int(1)),
                    HirExpr::Literal(HirLiteral::Int(2)),
                ])),
                is_const: false,
            },
            HirStmt::Return(None),
        ];
        let f = HirFunction {
            name: "tuple_drops".into(),
            params: vec![],
            body: std::sync::Arc::new(body),
            ret_type: None,
            is_async: false,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
            generic: None,
        };
        let plan = DropPlanner::new().plan(&f);
        let ret_vars: Vec<_> = plan
            .events
            .iter()
            .filter(|e| matches!(e.reason, DropReason::Return))
            .map(|e| e.var.as_str())
            .collect();
        assert!(
            ret_vars.contains(&"x") && ret_vars.contains(&"y"),
            "tuple bindings must drop on return; plan={:?}",
            plan.events
        );
    }
}
