//! Native Coroutine / State-Machine Transformation (Phase 20.3).
//!
//! Transforms `async fn` HIR bodies into a normalized form suitable for direct
//! state-machine Machine IR lowering:
//!
//! 1. **ForIn desugaring**: Any `for x in iter { ... await ... }` loop whose body
//!    contains a suspension point is lowered to an explicit `while` loop with
//!    named iteration variables so loop indices survive across suspension points.
//! 2. **ANF await hoisting**: Nested `HirExpr::Await(inner)` expressions inside
//!    compound expressions (`(await a()) + (await b())`, `foo(await a())`,
//!    `return await f()`, `while await cond() { ... }`, short-circuit `&&`/`||`,
//!    conditionals) are hoisted into statement-level bindings
//!    `let __coro_await_N = await <inner>;`. This guarantees zero live temporary
//!    virtual registers across any suspension point.
//! 3. **Liveness-pruned frame layout**: Runs `analyze_async_function` on the
//!    normalized body so only parameters and variables genuinely live across at
//!    least one suspension point receive 8-byte slots in the heap coroutine frame
//!    (`CoroFrameHeader` @ 0..64, payload @ 64..frame_size). Dead locals remain
//!    on the native stack frame (`stack_only_locals`).

use crate::parsing::async_analysis::{CoroutineAnalysis, analyze_async_function};
use crate::parsing::hir::{BinOp, HirExpr, HirFunction, HirLiteral, HirStmt, UnaryOp};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// Byte offsets matching `adesh_runtime::async_rt::future::CoroFrameHeader`.
pub const CORO_OFF_STATE: i32 = 0;
pub const CORO_OFF_POLL_FN: i32 = 8;
pub const CORO_OFF_DROP_FN: i32 = 16;
pub const CORO_OFF_RESULT: i32 = 24;
pub const CORO_OFF_CHILD_FUTURE: i32 = 32;
pub const CORO_OFF_ERROR_CODE: i32 = 40;
pub const CORO_OFF_FLAGS: i32 = 48;
pub const CORO_OFF_FRAME_SIZE: i32 = 56;
pub const CORO_HEADER_SIZE: i32 = 64;

/// Poll status constants matching `adesh_runtime::async_rt::future`.
pub const CORO_POLL_PENDING: i64 = 0;
pub const CORO_POLL_READY: i64 = 1;
pub const CORO_POLL_CANCELLED: i64 = 2;
pub const CORO_POLL_PANICKED: i64 = 3;

/// Frame state discriminators.
pub const CORO_STATE_INIT: i64 = 0;
pub const CORO_STATE_COMPLETED: i64 = -1;
pub const CORO_STATE_CANCELLED: i64 = -2;
pub const CORO_STATE_PANICKED: i64 = -3;

/// Complete lowering plan for one `async fn`.
#[derive(Debug, Clone)]
pub struct CoroutinePlan {
    /// Normalized body (ForIn desugared + nested awaits hoisted).
    pub prepared_body: Vec<HirStmt>,
    /// Liveness and suspension point analysis over `prepared_body`.
    pub analysis: CoroutineAnalysis,
    /// Ordered list of `(var_name, byte_offset_in_frame)` for all parameters and
    /// all locals live across at least one suspension point.
    pub frame_slots: Vec<(String, i32)>,
    /// Fast lookup `var_name -> byte_offset_in_frame`.
    pub frame_slot_map: HashMap<String, i32>,
    /// Locals proven dead across all suspension points (kept on native stack).
    pub stack_only_locals: Vec<String>,
    /// Total number of `await` suspension points in `prepared_body`.
    pub suspension_count: usize,
    /// Total heap frame allocation size (16-byte aligned, >= 64).
    pub frame_size_bytes: u64,
}

/// Prepare and analyze an `async fn` into a `CoroutinePlan`.
pub fn plan_coroutine(hir_func: &HirFunction) -> CoroutinePlan {
    let mut normalizer = CoroNormalizer { counter: 0 };
    let prepared_body = normalizer.normalize_stmts(&hir_func.body);

    let mut normalized_fn = hir_func.clone();
    normalized_fn.body = Arc::new(prepared_body.clone());
    normalized_fn.is_async = true;

    let analysis = analyze_async_function(&normalized_fn);
    let suspension_count = count_awaits_in_stmts(&prepared_body);

    // Build deterministic frame slot list:
    // 1. All parameters first (so constructor stores them for state==0).
    // 2. All non-parameter locals live across at least one suspension point.
    let mut frame_slots = Vec::new();
    let mut frame_slot_map = HashMap::new();
    let mut seen = HashSet::new();
    let mut next_offset = CORO_HEADER_SIZE;

    for (p_name, _, _) in &hir_func.params {
        let bind = p_name.trim_start_matches("...").to_string();
        if seen.insert(bind.clone()) {
            frame_slots.push((bind.clone(), next_offset));
            frame_slot_map.insert(bind, next_offset);
            next_offset += 8;
        }
    }

    for live in &analysis.live_locals {
        if seen.insert(live.clone()) {
            frame_slots.push((live.clone(), next_offset));
            frame_slot_map.insert(live.clone(), next_offset);
            next_offset += 8;
        }
    }

    // Use-liveness can mark an owned local dead after its last read, but the
    // value still has to survive a suspension so scope exit can destroy it.
    // Keep every declared local in the frame rather than abandoning it on the
    // poll stack when the coroutine returns Pending.
    for declared in declared_locals(&prepared_body) {
        if seen.insert(declared.clone()) {
            frame_slots.push((declared.clone(), next_offset));
            frame_slot_map.insert(declared, next_offset);
            next_offset += 8;
        }
    }

    let stack_only_locals: Vec<String> = analysis
        .stack_only_locals
        .iter()
        .filter(|n| !seen.contains(*n))
        .cloned()
        .collect();

    // 16-byte aligned heap frame size.
    let raw_size = next_offset as u64;
    let frame_size_bytes = (raw_size + 15) & !15;

    CoroutinePlan {
        prepared_body,
        analysis,
        frame_slots,
        frame_slot_map,
        stack_only_locals,
        suspension_count,
        frame_size_bytes,
    }
}

fn declared_locals(stmts: &[HirStmt]) -> Vec<String> {
    let mut names = Vec::new();
    collect_declared_locals(stmts, &mut names);
    names
}

fn collect_declared_locals(stmts: &[HirStmt], names: &mut Vec<String>) {
    for stmt in stmts {
        collect_declared_local(stmt, names);
    }
}

fn collect_declared_local(stmt: &HirStmt, names: &mut Vec<String>) {
    match stmt {
        HirStmt::Let { name, .. } => names.push(name.clone()),
        HirStmt::LetTuple {
            names: tuple_names, ..
        } => {
            names.extend(tuple_names.iter().cloned());
        }
        HirStmt::ForIn { var, body, .. } => {
            names.push(var.clone());
            collect_declared_local(body, names);
        }
        HirStmt::While { body, .. } | HirStmt::Unsafe(body) | HirStmt::Defer(body) => {
            collect_declared_local(body, names);
        }
        HirStmt::Block(body) => collect_declared_locals(body, names),
        HirStmt::If {
            then_branch,
            else_branch,
            ..
        } => {
            collect_declared_local(then_branch, names);
            if let Some(branch) = else_branch {
                collect_declared_local(branch, names);
            }
        }
        HirStmt::TryCatch {
            try_block,
            error_name,
            catch_block,
        } => {
            collect_declared_local(try_block, names);
            names.push(error_name.clone());
            collect_declared_local(catch_block, names);
        }
        _ => {}
    }
}

struct CoroNormalizer {
    counter: usize,
}

impl CoroNormalizer {
    fn fresh(&mut self, prefix: &str) -> String {
        let id = self.counter;
        self.counter += 1;
        format!("__coro_{prefix}_{id}")
    }

    fn normalize_stmts(&mut self, stmts: &[HirStmt]) -> Vec<HirStmt> {
        let mut out = Vec::with_capacity(stmts.len());
        for stmt in stmts {
            self.normalize_stmt(stmt, &mut out);
        }
        out
    }

    fn normalize_stmt(&mut self, stmt: &HirStmt, out: &mut Vec<HirStmt>) {
        match stmt {
            HirStmt::Let {
                name,
                ty,
                init,
                is_const,
                is_borrowed,
                is_atomic,
            } => {
                let new_init = match init {
                    Some(HirExpr::Await(inner)) => {
                        // Hoist any nested await inside `inner`, keep top-level Await right here.
                        let hoisted_inner = self.hoist_expr(inner, out);
                        Some(HirExpr::Await(Box::new(hoisted_inner)))
                    }
                    Some(expr) => Some(self.hoist_expr(expr, out)),
                    None => None,
                };
                out.push(HirStmt::Let {
                    name: name.clone(),
                    ty: ty.clone(),
                    init: new_init,
                    is_const: *is_const,
                    is_borrowed: *is_borrowed,
                    is_atomic: *is_atomic,
                });
            }
            HirStmt::LetTuple {
                names,
                init,
                is_const,
            } => {
                let new_init = init.as_ref().map(|e| self.hoist_expr(e, out));
                out.push(HirStmt::LetTuple {
                    names: names.clone(),
                    init: new_init,
                    is_const: *is_const,
                });
            }
            HirStmt::Assign {
                target,
                value,
                is_move,
            } => {
                let new_target = self.hoist_expr(target, out);
                let new_val = self.hoist_expr(value, out);
                out.push(HirStmt::Assign {
                    target: new_target,
                    value: new_val,
                    is_move: *is_move,
                });
            }
            HirStmt::Expr(HirExpr::Await(inner)) => {
                let hoisted_inner = self.hoist_expr(inner, out);
                out.push(HirStmt::Expr(HirExpr::Await(Box::new(hoisted_inner))));
            }
            HirStmt::Expr(expr) => {
                let new_expr = self.hoist_expr(expr, out);
                out.push(HirStmt::Expr(new_expr));
            }
            HirStmt::Return(Some(expr)) => {
                let new_expr = self.hoist_expr(expr, out);
                out.push(HirStmt::Return(Some(new_expr)));
            }
            HirStmt::Return(None) => out.push(HirStmt::Return(None)),
            HirStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let new_cond = self.hoist_expr(cond, out);
                let new_then = Box::new(self.normalize_as_block(then_branch));
                let new_else = else_branch
                    .as_ref()
                    .map(|eb| Box::new(self.normalize_as_block(eb)));
                out.push(HirStmt::If {
                    cond: new_cond,
                    then_branch: new_then,
                    else_branch: new_else,
                });
            }
            HirStmt::While { cond, body } => {
                if expr_contains_await(cond) {
                    let mut loop_body = Vec::new();
                    let cond_val = self.hoist_expr(cond, &mut loop_body);
                    loop_body.push(HirStmt::If {
                        cond: HirExpr::UnaryOp(UnaryOp::Not, Box::new(cond_val)),
                        then_branch: Box::new(HirStmt::Break),
                        else_branch: None,
                    });
                    self.normalize_stmt_into_vec(body, &mut loop_body);
                    out.push(HirStmt::While {
                        cond: HirExpr::Literal(HirLiteral::Bool(true)),
                        body: Box::new(HirStmt::Block(loop_body)),
                    });
                } else {
                    let new_body = Box::new(self.normalize_as_block(body));
                    out.push(HirStmt::While {
                        cond: cond.clone(),
                        body: new_body,
                    });
                }
            }
            HirStmt::ForIn { var, iter, body } => {
                let hoisted_iter = self.hoist_expr(iter, out);
                if stmt_contains_await(body) {
                    // Desugar to an explicit `while` loop with named locals so the
                    // loop counter survives across suspension points.
                    let idx_name = self.fresh("for_idx");
                    let end_name = self.fresh("for_end");
                    match hoisted_iter {
                        HirExpr::Range(start, end, inclusive) => {
                            out.push(HirStmt::Let {
                                name: idx_name.clone(),
                                ty: None,
                                init: Some(*start),
                                is_const: false,
                                is_borrowed: None,
                                is_atomic: false,
                            });
                            out.push(HirStmt::Let {
                                name: end_name.clone(),
                                ty: None,
                                init: Some(*end),
                                is_const: false,
                                is_borrowed: None,
                                is_atomic: false,
                            });
                            let cmp_op = if inclusive { BinOp::Le } else { BinOp::Lt };
                            let mut while_body = Vec::new();
                            while_body.push(HirStmt::Let {
                                name: var.clone(),
                                ty: None,
                                init: Some(HirExpr::LoadVar(idx_name.clone())),
                                is_const: false,
                                is_borrowed: None,
                                is_atomic: false,
                            });
                            while_body.push(HirStmt::Assign {
                                target: HirExpr::LoadVar(idx_name.clone()),
                                value: HirExpr::BinaryOp(
                                    Box::new(HirExpr::LoadVar(idx_name.clone())),
                                    BinOp::Add,
                                    Box::new(HirExpr::Literal(HirLiteral::Int(1))),
                                ),
                                is_move: false,
                            });
                            self.normalize_stmt_into_vec(body, &mut while_body);
                            out.push(HirStmt::While {
                                cond: HirExpr::BinaryOp(
                                    Box::new(HirExpr::LoadVar(idx_name)),
                                    cmp_op,
                                    Box::new(HirExpr::LoadVar(end_name)),
                                ),
                                body: Box::new(HirStmt::Block(while_body)),
                            });
                        }
                        other_iter => {
                            let iter_name = self.fresh("for_iter");
                            out.push(HirStmt::Let {
                                name: iter_name.clone(),
                                ty: None,
                                init: Some(other_iter),
                                is_const: false,
                                is_borrowed: None,
                                is_atomic: false,
                            });
                            out.push(HirStmt::Let {
                                name: end_name.clone(),
                                ty: None,
                                init: Some(HirExpr::Call(
                                    Box::new(HirExpr::LoadVar("len".to_string())),
                                    vec![HirExpr::LoadVar(iter_name.clone())],
                                    Vec::new(),
                                )),
                                is_const: false,
                                is_borrowed: None,
                                is_atomic: false,
                            });
                            out.push(HirStmt::Let {
                                name: idx_name.clone(),
                                ty: None,
                                init: Some(HirExpr::Literal(HirLiteral::Int(0))),
                                is_const: false,
                                is_borrowed: None,
                                is_atomic: false,
                            });
                            let mut while_body = Vec::new();
                            while_body.push(HirStmt::Let {
                                name: var.clone(),
                                ty: None,
                                init: Some(HirExpr::Index(
                                    Box::new(HirExpr::LoadVar(iter_name)),
                                    Box::new(HirExpr::LoadVar(idx_name.clone())),
                                )),
                                is_const: false,
                                is_borrowed: None,
                                is_atomic: false,
                            });
                            while_body.push(HirStmt::Assign {
                                target: HirExpr::LoadVar(idx_name.clone()),
                                value: HirExpr::BinaryOp(
                                    Box::new(HirExpr::LoadVar(idx_name.clone())),
                                    BinOp::Add,
                                    Box::new(HirExpr::Literal(HirLiteral::Int(1))),
                                ),
                                is_move: false,
                            });
                            self.normalize_stmt_into_vec(body, &mut while_body);
                            out.push(HirStmt::While {
                                cond: HirExpr::BinaryOp(
                                    Box::new(HirExpr::LoadVar(idx_name)),
                                    BinOp::Lt,
                                    Box::new(HirExpr::LoadVar(end_name)),
                                ),
                                body: Box::new(HirStmt::Block(while_body)),
                            });
                        }
                    }
                } else {
                    out.push(HirStmt::ForIn {
                        var: var.clone(),
                        iter: hoisted_iter,
                        body: body.clone(),
                    });
                }
            }
            HirStmt::Block(stmts) => {
                out.push(HirStmt::Block(self.normalize_stmts(stmts)));
            }
            HirStmt::TryCatch {
                try_block,
                error_name,
                catch_block,
            } => {
                out.push(HirStmt::TryCatch {
                    try_block: Box::new(self.normalize_as_block(try_block)),
                    error_name: error_name.clone(),
                    catch_block: Box::new(self.normalize_as_block(catch_block)),
                });
            }
            HirStmt::Throw(expr) => {
                let new_expr = self.hoist_expr(expr, out);
                out.push(HirStmt::Throw(new_expr));
            }
            HirStmt::Defer(body) => {
                out.push(HirStmt::Defer(body.clone()));
            }
            other => out.push(other.clone()),
        }
    }

    fn normalize_stmt_into_vec(&mut self, stmt: &HirStmt, out: &mut Vec<HirStmt>) {
        if let HirStmt::Block(stmts) = stmt {
            for s in stmts {
                self.normalize_stmt(s, out);
            }
        } else {
            self.normalize_stmt(stmt, out);
        }
    }

    fn normalize_as_block(&mut self, stmt: &HirStmt) -> HirStmt {
        let mut stmts = Vec::new();
        self.normalize_stmt_into_vec(stmt, &mut stmts);
        HirStmt::Block(stmts)
    }

    fn hoist_expr(&mut self, expr: &HirExpr, out: &mut Vec<HirStmt>) -> HirExpr {
        if !expr_contains_await(expr) {
            return expr.clone();
        }
        match expr {
            HirExpr::Await(inner) => {
                let hoisted_inner = self.hoist_expr(inner, out);
                let tmp = self.fresh("await");
                out.push(HirStmt::Let {
                    name: tmp.clone(),
                    ty: None,
                    init: Some(HirExpr::Await(Box::new(hoisted_inner))),
                    is_const: false,
                    is_borrowed: None,
                    is_atomic: false,
                });
                HirExpr::LoadVar(tmp)
            }
            HirExpr::BinaryOp(lhs, op @ (BinOp::And | BinOp::Or), rhs)
                if expr_contains_await(rhs) =>
            {
                // Preserve short-circuiting semantics when RHS contains `await`.
                let l_val = self.hoist_expr(lhs, out);
                let tmp = self.fresh("sc");
                out.push(HirStmt::Let {
                    name: tmp.clone(),
                    ty: None,
                    init: Some(l_val),
                    is_const: false,
                    is_borrowed: None,
                    is_atomic: false,
                });
                let mut rhs_stmts = Vec::new();
                let r_val = self.hoist_expr(rhs, &mut rhs_stmts);
                rhs_stmts.push(HirStmt::Assign {
                    target: HirExpr::LoadVar(tmp.clone()),
                    value: r_val,
                    is_move: false,
                });
                let cond = if *op == BinOp::And {
                    HirExpr::LoadVar(tmp.clone())
                } else {
                    HirExpr::UnaryOp(UnaryOp::Not, Box::new(HirExpr::LoadVar(tmp.clone())))
                };
                out.push(HirStmt::If {
                    cond,
                    then_branch: Box::new(HirStmt::Block(rhs_stmts)),
                    else_branch: None,
                });
                HirExpr::LoadVar(tmp)
            }
            HirExpr::BinaryOp(lhs, op, rhs) => {
                let l = self.hoist_expr(lhs, out);
                let r = self.hoist_expr(rhs, out);
                HirExpr::BinaryOp(Box::new(l), *op, Box::new(r))
            }
            HirExpr::UnaryOp(op, inner) => {
                let i = self.hoist_expr(inner, out);
                HirExpr::UnaryOp(*op, Box::new(i))
            }
            HirExpr::Call(callee, args, type_args) => {
                let c = self.hoist_expr(callee, out);
                let new_args = args.iter().map(|a| self.hoist_expr(a, out)).collect();
                HirExpr::Call(Box::new(c), new_args, type_args.clone())
            }
            HirExpr::MethodCall(target, method, args) => {
                let t = self.hoist_expr(target, out);
                let new_args = args.iter().map(|a| self.hoist_expr(a, out)).collect();
                HirExpr::MethodCall(Box::new(t), method.clone(), new_args)
            }
            HirExpr::ArrayLiteral(elems) => {
                HirExpr::ArrayLiteral(elems.iter().map(|e| self.hoist_expr(e, out)).collect())
            }
            HirExpr::TupleLiteral(elems) => {
                HirExpr::TupleLiteral(elems.iter().map(|e| self.hoist_expr(e, out)).collect())
            }
            HirExpr::SetLiteral(elems) => {
                HirExpr::SetLiteral(elems.iter().map(|e| self.hoist_expr(e, out)).collect())
            }
            HirExpr::DictLiteral(pairs) => HirExpr::DictLiteral(
                pairs
                    .iter()
                    .map(|(k, v)| (self.hoist_expr(k, out), self.hoist_expr(v, out)))
                    .collect(),
            ),
            HirExpr::ObjectLiteral(fields) => HirExpr::ObjectLiteral(
                fields
                    .iter()
                    .map(|(k, v)| (k.clone(), self.hoist_expr(v, out)))
                    .collect(),
            ),
            HirExpr::StructLiteral(name, fields) => HirExpr::StructLiteral(
                name.clone(),
                fields
                    .iter()
                    .map(|(k, v)| (k.clone(), self.hoist_expr(v, out)))
                    .collect(),
            ),
            HirExpr::Index(obj, idx) => {
                let o = self.hoist_expr(obj, out);
                let i = self.hoist_expr(idx, out);
                HirExpr::Index(Box::new(o), Box::new(i))
            }
            HirExpr::MemberAccess(obj, field) => {
                let o = self.hoist_expr(obj, out);
                HirExpr::MemberAccess(Box::new(o), field.clone())
            }
            HirExpr::SetMember(obj, field, val) => {
                let o = self.hoist_expr(obj, out);
                let v = self.hoist_expr(val, out);
                HirExpr::SetMember(Box::new(o), field.clone(), Box::new(v))
            }
            HirExpr::Conditional(cond, then_e, else_e) => {
                let c = self.hoist_expr(cond, out);
                let tmp = self.fresh("cond");
                out.push(HirStmt::Let {
                    name: tmp.clone(),
                    ty: None,
                    init: Some(HirExpr::Literal(HirLiteral::Int(0))),
                    is_const: false,
                    is_borrowed: None,
                    is_atomic: false,
                });
                let mut then_stmts = Vec::new();
                let tv = self.hoist_expr(then_e, &mut then_stmts);
                then_stmts.push(HirStmt::Assign {
                    target: HirExpr::LoadVar(tmp.clone()),
                    value: tv,
                    is_move: false,
                });
                let mut else_stmts = Vec::new();
                let ev = self.hoist_expr(else_e, &mut else_stmts);
                else_stmts.push(HirStmt::Assign {
                    target: HirExpr::LoadVar(tmp.clone()),
                    value: ev,
                    is_move: false,
                });
                out.push(HirStmt::If {
                    cond: c,
                    then_branch: Box::new(HirStmt::Block(then_stmts)),
                    else_branch: Some(Box::new(HirStmt::Block(else_stmts))),
                });
                HirExpr::LoadVar(tmp)
            }
            HirExpr::StoreVar(name, val) => {
                let v = self.hoist_expr(val, out);
                HirExpr::StoreVar(name.clone(), Box::new(v))
            }
            HirExpr::Spawn(inner) => {
                let i = self.hoist_expr(inner, out);
                HirExpr::Spawn(Box::new(i))
            }
            HirExpr::Range(s, e, inc) => {
                let ns = self.hoist_expr(s, out);
                let ne = self.hoist_expr(e, out);
                HirExpr::Range(Box::new(ns), Box::new(ne), *inc)
            }
            HirExpr::Format(inner, spec) => {
                let i = self.hoist_expr(inner, out);
                HirExpr::Format(Box::new(i), spec.clone())
            }
            HirExpr::Move(inner) => HirExpr::Move(Box::new(self.hoist_expr(inner, out))),
            HirExpr::Share(inner) => HirExpr::Share(Box::new(self.hoist_expr(inner, out))),
            HirExpr::Downgrade(inner) => HirExpr::Downgrade(Box::new(self.hoist_expr(inner, out))),
            HirExpr::NonNull(inner) => HirExpr::NonNull(Box::new(self.hoist_expr(inner, out))),
            HirExpr::Spread(inner) => HirExpr::Spread(Box::new(self.hoist_expr(inner, out))),
            HirExpr::OptionalGet(inner, f) => {
                HirExpr::OptionalGet(Box::new(self.hoist_expr(inner, out)), f.clone())
            }
            other => other.clone(),
        }
    }
}

/// Returns true if `stmt` contains an `HirExpr::Await` (not entering nested functions/lambdas).
pub fn stmt_contains_await(stmt: &HirStmt) -> bool {
    match stmt {
        HirStmt::Let { init, .. } | HirStmt::LetTuple { init, .. } => {
            init.as_ref().is_some_and(expr_contains_await)
        }
        HirStmt::Assign { target, value, .. } => {
            expr_contains_await(target) || expr_contains_await(value)
        }
        HirStmt::Expr(e) | HirStmt::Throw(e) => expr_contains_await(e),
        HirStmt::Return(Some(e)) => expr_contains_await(e),
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_contains_await(cond)
                || stmt_contains_await(then_branch)
                || else_branch.as_deref().is_some_and(stmt_contains_await)
        }
        HirStmt::While { cond, body } => expr_contains_await(cond) || stmt_contains_await(body),
        HirStmt::ForIn { iter, body, .. } => expr_contains_await(iter) || stmt_contains_await(body),
        HirStmt::Block(stmts) => stmts.iter().any(stmt_contains_await),
        HirStmt::TryCatch {
            try_block,
            catch_block,
            ..
        } => stmt_contains_await(try_block) || stmt_contains_await(catch_block),
        HirStmt::FunctionDef { .. } | HirStmt::ClassDef(_) | HirStmt::Defer(_) => false,
        _ => false,
    }
}

/// Returns true if `expr` contains an `HirExpr::Await` (not entering nested lambdas).
pub fn expr_contains_await(expr: &HirExpr) -> bool {
    match expr {
        HirExpr::Await(_) => true,
        HirExpr::BinaryOp(l, _, r) | HirExpr::Index(l, r) | HirExpr::Range(l, r, _) => {
            expr_contains_await(l) || expr_contains_await(r)
        }
        HirExpr::UnaryOp(_, e)
        | HirExpr::MemberAccess(e, _)
        | HirExpr::StoreVar(_, e)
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
        | HirExpr::Deref(e) => expr_contains_await(e),
        HirExpr::SetMember(o, _, v) => expr_contains_await(o) || expr_contains_await(v),
        HirExpr::Call(c, args, _) => expr_contains_await(c) || args.iter().any(expr_contains_await),
        HirExpr::MethodCall(t, _, args) => {
            expr_contains_await(t) || args.iter().any(expr_contains_await)
        }
        HirExpr::ArrayLiteral(es) | HirExpr::TupleLiteral(es) | HirExpr::SetLiteral(es) => {
            es.iter().any(expr_contains_await)
        }
        HirExpr::DictLiteral(ps) => ps
            .iter()
            .any(|(k, v)| expr_contains_await(k) || expr_contains_await(v)),
        HirExpr::ObjectLiteral(fs) | HirExpr::StructLiteral(_, fs) => {
            fs.iter().any(|(_, v)| expr_contains_await(v))
        }
        HirExpr::Conditional(c, t, e) => {
            expr_contains_await(c) || expr_contains_await(t) || expr_contains_await(e)
        }
        HirExpr::Match(scrut, arms) => {
            expr_contains_await(scrut) || arms.iter().any(|(_, e)| expr_contains_await(e))
        }
        HirExpr::AssignTuple(_, v) | HirExpr::AssignObject(_, v) => expr_contains_await(v),
        HirExpr::Lambda(..) => false,
        _ => false,
    }
}

/// Count exact `HirExpr::Await` nodes in normalized statements (matching emission order).
pub fn count_awaits_in_stmts(stmts: &[HirStmt]) -> usize {
    stmts.iter().map(count_awaits_in_stmt).sum()
}

fn count_awaits_in_stmt(stmt: &HirStmt) -> usize {
    match stmt {
        HirStmt::Let { init, .. } | HirStmt::LetTuple { init, .. } => {
            init.as_ref().map_or(0, count_awaits_in_expr)
        }
        HirStmt::Assign { target, value, .. } => {
            count_awaits_in_expr(target) + count_awaits_in_expr(value)
        }
        HirStmt::Expr(e) | HirStmt::Throw(e) => count_awaits_in_expr(e),
        HirStmt::Return(Some(e)) => count_awaits_in_expr(e),
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
        } => {
            count_awaits_in_expr(cond)
                + count_awaits_in_stmt(then_branch)
                + else_branch.as_deref().map_or(0, count_awaits_in_stmt)
        }
        HirStmt::While { cond, body } => count_awaits_in_expr(cond) + count_awaits_in_stmt(body),
        HirStmt::ForIn { iter, body, .. } => {
            count_awaits_in_expr(iter) + count_awaits_in_stmt(body)
        }
        HirStmt::Block(stmts) => count_awaits_in_stmts(stmts),
        HirStmt::TryCatch {
            try_block,
            catch_block,
            ..
        } => count_awaits_in_stmt(try_block) + count_awaits_in_stmt(catch_block),
        _ => 0,
    }
}

fn count_awaits_in_expr(expr: &HirExpr) -> usize {
    match expr {
        HirExpr::Await(inner) => 1 + count_awaits_in_expr(inner),
        HirExpr::BinaryOp(l, _, r) | HirExpr::Index(l, r) | HirExpr::Range(l, r, _) => {
            count_awaits_in_expr(l) + count_awaits_in_expr(r)
        }
        HirExpr::UnaryOp(_, e)
        | HirExpr::MemberAccess(e, _)
        | HirExpr::StoreVar(_, e)
        | HirExpr::Spawn(e)
        | HirExpr::Format(e, _)
        | HirExpr::Move(e)
        | HirExpr::Share(e)
        | HirExpr::Downgrade(e)
        | HirExpr::NonNull(e)
        | HirExpr::Spread(e)
        | HirExpr::OptionalGet(e, _) => count_awaits_in_expr(e),
        HirExpr::Call(c, args, _) => {
            count_awaits_in_expr(c) + args.iter().map(count_awaits_in_expr).sum::<usize>()
        }
        HirExpr::MethodCall(t, _, args) => {
            count_awaits_in_expr(t) + args.iter().map(count_awaits_in_expr).sum::<usize>()
        }
        HirExpr::ArrayLiteral(es) | HirExpr::TupleLiteral(es) | HirExpr::SetLiteral(es) => {
            es.iter().map(count_awaits_in_expr).sum()
        }
        HirExpr::Conditional(c, t, e) => {
            count_awaits_in_expr(c) + count_awaits_in_expr(t) + count_awaits_in_expr(e)
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsing::hir::HirType;

    fn test_async_fn(
        name: &str,
        params: Vec<(String, Option<HirType>, Option<HirExpr>)>,
        body: Vec<HirStmt>,
    ) -> HirFunction {
        HirFunction {
            name: name.to_string(),
            params,
            body: Arc::new(body),
            ret_type: Some(HirType::Int),
            is_async: true,
            decorators: vec![],
            is_exported: false,
            move_params: vec![],
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: false,
        }
    }

    #[test]
    fn test_anf_hoisting_and_liveness_pruning() {
        let func = test_async_fn(
            "compute",
            vec![("x".to_string(), Some(HirType::Int), None)],
            vec![
                HirStmt::Let {
                    name: "dead_local".to_string(),
                    ty: Some(HirType::Int),
                    init: Some(HirExpr::BinaryOp(
                        Box::new(HirExpr::LoadVar("x".to_string())),
                        BinOp::Mul,
                        Box::new(HirExpr::Literal(HirLiteral::Int(2))),
                    )),
                    is_const: false,
                    is_borrowed: None,
                    is_atomic: false,
                },
                HirStmt::Let {
                    name: "kept_local".to_string(),
                    ty: Some(HirType::Int),
                    init: Some(HirExpr::BinaryOp(
                        Box::new(HirExpr::LoadVar("dead_local".to_string())),
                        BinOp::Add,
                        Box::new(HirExpr::Literal(HirLiteral::Int(1))),
                    )),
                    is_const: false,
                    is_borrowed: None,
                    is_atomic: false,
                },
                HirStmt::Return(Some(HirExpr::BinaryOp(
                    Box::new(HirExpr::Await(Box::new(HirExpr::Call(
                        Box::new(HirExpr::LoadVar("f1".to_string())),
                        vec![HirExpr::LoadVar("kept_local".to_string())],
                        vec![],
                    )))),
                    BinOp::Add,
                    Box::new(HirExpr::Await(Box::new(HirExpr::Call(
                        Box::new(HirExpr::LoadVar("f2".to_string())),
                        vec![HirExpr::LoadVar("kept_local".to_string())],
                        vec![],
                    )))),
                ))),
            ],
        );

        let plan = plan_coroutine(&func);
        assert_eq!(plan.suspension_count, 2);
        assert!(plan.frame_slot_map.contains_key("x"));
        assert!(plan.frame_slot_map.contains_key("kept_local"));
        assert!(plan.frame_slot_map.contains_key("__coro_await_0"));
        // Unused locals still occupy a frame slot so an owned value survives
        // suspension until the coroutine scope destroys it.
        assert!(plan.frame_slot_map.contains_key("dead_local"));
        assert!(!plan.stack_only_locals.contains(&"dead_local".to_string()));
        assert_eq!(plan.frame_size_bytes % 16, 0);
        assert!(plan.frame_size_bytes >= 64);
    }

    #[test]
    fn test_for_in_with_await_desugars_to_while() {
        let func = test_async_fn(
            "loop_sum",
            vec![],
            vec![HirStmt::ForIn {
                var: "i".to_string(),
                iter: HirExpr::Range(
                    Box::new(HirExpr::Literal(HirLiteral::Int(0))),
                    Box::new(HirExpr::Literal(HirLiteral::Int(5))),
                    false,
                ),
                body: Box::new(HirStmt::Expr(HirExpr::Await(Box::new(HirExpr::Call(
                    Box::new(HirExpr::LoadVar("step".to_string())),
                    vec![HirExpr::LoadVar("i".to_string())],
                    vec![],
                ))))),
            }],
        );

        let plan = plan_coroutine(&func);
        assert_eq!(plan.suspension_count, 1);
        assert!(
            plan.prepared_body
                .iter()
                .any(|s| matches!(s, HirStmt::While { .. }))
        );
        assert!(plan.frame_slot_map.contains_key("__coro_for_idx_0"));
        assert!(plan.frame_slot_map.contains_key("__coro_for_end_1"));
    }
}
