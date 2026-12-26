//! Memory management and drop handling
//!
//! This module handles memory safety, drop insertion, defer execution,
//! and reference counting logic during HIR to LIR lowering.

use super::super::{LirFunction, LirInst, LirModule};
use super::core::{DropLoweringKind, LowerCtx};
use super::statements::lower_stmt;
use super::types::hir_type_to_lir_type;
use crate::parsing::drop_insertion::DropPlan;
use crate::parsing::hir::HirType;

pub(super) fn drop_kind_from_hir_type(hir_type: &HirType) -> DropLoweringKind {
    match hir_type {
        HirType::Shared(_) => DropLoweringKind::Shared,
        HirType::Weak(_) => DropLoweringKind::Weak,
        HirType::BorrowImmut(_) | HirType::BorrowMut(_) | HirType::Borrow(_, _) => {
            DropLoweringKind::Borrow
        }
        HirType::Array(_, _)
        | HirType::Dict(_, _)
        | HirType::Set(_)
        | HirType::Tuple(_)
        | HirType::String
        | HirType::Object
        | HirType::Class(_)
        | HirType::Instance(_) => DropLoweringKind::Owned,
        _ => DropLoweringKind::Unknown,
    }
}

pub(super) fn record_var_kind(ctx: &mut LowerCtx, name: &str, hir_type: &HirType) {
    let lir_type = hir_type_to_lir_type(hir_type);
    ctx.var_types.insert(name.to_string(), lir_type);
    let kind = drop_kind_from_hir_type(hir_type);
    let is_kept = matches!(kind, DropLoweringKind::Owned) && ctx.kept_locals.contains(name);
    if !matches!(kind, DropLoweringKind::Unknown) && !is_kept {
        ctx.drop_kinds.insert(name.to_string(), kind);
    }
}

/// Run inlined defer bodies with exception checks suppressed so a pending
/// `__throw` cannot abort the remaining LIFO cleanup via `insert_exception_check`.
fn with_suppressed_exception_checks<R>(
    ctx: &mut LowerCtx,
    f: impl FnOnce(&mut LowerCtx) -> Result<R, String>,
) -> Result<R, String> {
    let prev = ctx.suppress_exception_checks;
    ctx.suppress_exception_checks = true;
    let result = f(ctx);
    ctx.suppress_exception_checks = prev;
    result
}

/// Emit defers for the current (top) scope in LIFO order, then pop the scope.
/// Called at normal block exit. This is compile-time inlining — zero runtime overhead.
pub(super) fn emit_scope_defers(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    loc: &str,
    drop_plan: Option<&DropPlan>,
) -> Result<(), String> {
    let defers = ctx.defer_scopes.pop().unwrap_or_default();
    let _ = ctx.drop_scopes.pop();
    // LIFO: iterate in reverse (last registered executes first)
    with_suppressed_exception_checks(ctx, |ctx| {
        for defer_block in defers.iter().rev() {
            let defer_loc = format!("{loc}.defer");
            lower_stmt(lir, func, ctx, defer_block, &defer_loc, drop_plan)?;
        }
        Ok(())
    })
}

/// Emit ALL defers from ALL active scopes in LIFO order (innermost scope first,
/// within each scope last-registered first). Used at `return` — all scopes unwind.
/// Clones the defer blocks so they remain available for other code paths (e.g.
/// the else branch of an if where one branch returns). Since return terminates
/// the current block, the duplicated defers in dead code are never executed.
pub(super) fn emit_all_defers(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    loc: &str,
    drop_plan: Option<&DropPlan>,
) -> Result<(), String> {
    // Iterate from innermost scope to outermost, each scope's defers in LIFO
    with_suppressed_exception_checks(ctx, |ctx| {
        for scope_idx in (0..ctx.defer_scopes.len()).rev() {
            let defers = ctx.defer_scopes[scope_idx].clone();
            for defer_block in defers.iter().rev() {
                let defer_loc = format!("{loc}.defer");
                lower_stmt(lir, func, ctx, defer_block, &defer_loc, drop_plan)?;
            }
        }
        Ok(())
    })
}

/// Emit defers from all scopes from the top down to `target_depth` (exclusive),
/// in LIFO order. Used at `break`/`continue` — unwinds scopes up to the loop body.
/// Clones the defer blocks instead of popping, so they remain available for the
/// normal exit path (end of loop body). Since break/continue jumps away, the
/// normal exit code is never reached — no double emission at runtime.
pub(super) fn emit_defers_until_depth(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    target_depth: usize,
    loc: &str,
    drop_plan: Option<&DropPlan>,
) -> Result<(), String> {
    with_suppressed_exception_checks(ctx, |ctx| {
        for scope_idx in (target_depth..ctx.defer_scopes.len()).rev() {
            let defers = ctx.defer_scopes[scope_idx].clone();
            for defer_block in defers.iter().rev() {
                let defer_loc = format!("{loc}.defer");
                lower_stmt(lir, func, ctx, defer_block, &defer_loc, drop_plan)?;
            }
        }
        Ok(())
    })
}

pub(super) fn emit_drops_for_location(
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    drop_plan: Option<&DropPlan>,
    loc: &str,
) {
    emit_drops_for_location_except(func, ctx, drop_plan, loc, None);
}

pub(super) fn emit_drops_for_location_except(
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    drop_plan: Option<&DropPlan>,
    loc: &str,
    skip_var: Option<&str>,
) {
    if let Some(plan) = drop_plan {
        for event in plan.events.iter().filter(|e| e.location == loc) {
            // Ownership-transfer / bookkeeping events are not frees.
            if matches!(
                event.reason,
                crate::parsing::drop_insertion::DropReason::MovedOut
                    | crate::parsing::drop_insertion::DropReason::ClosureCapture
            ) {
                continue;
            }
            if skip_var == Some(event.var.as_str()) {
                continue;
            }
            emit_drop_for_var_path(func, ctx, &event.var);
        }
    }
}

fn emit_drop_for_var_path(func: &mut LirFunction, ctx: &mut LowerCtx, var_path: &str) {
    let (lookup_name, field) = match var_path.split_once('.') {
        Some((base, field)) => (base, Some(field)),
        None => (var_path, None),
    };
    if func.get_var(lookup_name).is_none() {
        return;
    }
    // Load through `LoadVar` rather than reusing the raw `ValueId` from
    // `func.get_var`: the defining block (e.g. inside `try` or `if`) may
    // not dominate the drop site (e.g. `after_try` or `merge`), which
    // triggers a Cranelift dominance verifier error.
    let base_val = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::LoadVar(base_val, lookup_name.to_string()),
    );
    let val = if let Some(field_name) = field {
        let field_lit = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::ConstString(field_lit, field_name.to_string()),
        );
        let field_val = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::CallBuiltin(
                field_val,
                "get_field".to_string(),
                vec![base_val, field_lit],
            ),
        );
        field_val
    } else {
        base_val
    };

    let kind = ctx
        .drop_kinds
        .get(lookup_name)
        .copied()
        .unwrap_or(DropLoweringKind::Unknown);
    // Field residuals of owned aggregates are themselves owned handles.
    let kind =
        if field.is_some() && matches!(kind, DropLoweringKind::Owned | DropLoweringKind::Unknown) {
            DropLoweringKind::Owned
        } else {
            kind
        };
    match kind {
        DropLoweringKind::Shared => {
            func.push_to_block(ctx.current_block, LirInst::ArcDrop(val));
        }
        DropLoweringKind::Weak => {
            func.push_to_block(ctx.current_block, LirInst::WeakDrop(val));
        }
        DropLoweringKind::Borrow => {
            let tmp = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(tmp, "borrow_release".to_string(), vec![val]),
            );
        }
        DropLoweringKind::Owned => {
            let tmp = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(tmp, "aot_release_handle".to_string(), vec![val]),
            );
        }
        DropLoweringKind::Unknown => {}
    }
}

/// Emit Arc/Weak/owned drops for locals bound in scopes at or above `target_depth`.
/// Used on call-exception edges (DropPlan locations are statement-keyed and miss
/// mid-block call sites). Does not mutate `drop_scopes` so the normal path can
/// still plan ScopeExit drops.
pub(super) fn emit_live_drops_until_depth(
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    target_depth: usize,
) {
    let end = ctx.drop_scopes.len();
    if target_depth >= end {
        return;
    }
    for scope_idx in (target_depth..end).rev() {
        let names = ctx.drop_scopes[scope_idx].clone();
        for name in names.into_iter().rev() {
            if func.get_var(&name).is_some() {
                let kind = ctx
                    .drop_kinds
                    .get(&name)
                    .copied()
                    .unwrap_or(DropLoweringKind::Unknown);
                if matches!(kind, DropLoweringKind::Unknown) {
                    continue;
                }
                let val = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::LoadVar(val, name.clone()));
                match kind {
                    DropLoweringKind::Shared => {
                        func.push_to_block(ctx.current_block, LirInst::ArcDrop(val));
                    }
                    DropLoweringKind::Weak => {
                        func.push_to_block(ctx.current_block, LirInst::WeakDrop(val));
                    }
                    DropLoweringKind::Owned => {
                        let tmp = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(tmp, "aot_release_handle".to_string(), vec![val]),
                        );
                    }
                    DropLoweringKind::Borrow => {
                        let tmp = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(tmp, "borrow_release".to_string(), vec![val]),
                        );
                    }
                    DropLoweringKind::Unknown => {}
                }
            }
        }
    }
}
