//! Function and decorator lowering
//!
//! This module handles lowering of HIR functions, decorators, class definitions,
//! and lambda capture analysis.

use super::super::{LirFunction, LirInst, LirModule, LirType};
use super::checked_int::declared_int;
use super::core::{LowerCtx, is_block_terminated};
use super::expressions::lower_expr;
use super::memory::{emit_all_defers, emit_defers_of_exception, record_var_kind};
use super::statements::lower_stmt;
use super::types::{hir_type_to_lir, is_joined_by_add, is_untyped};
use crate::parsing::drop_insertion::DropPlan;
use crate::parsing::hir::{HirClass, HirExpr, HirFunction, HirStmt, HirType};
use std::collections::HashSet;

/// Names that appear as assignment targets (`x = ...`) anywhere in `body`.
/// A place in the program that gives a variable a value.
pub(super) enum Assigned<'a> {
    Value(&'a str, &'a HirExpr),
    /// By `let`.
    Declared(&'a str, &'a HirExpr),
    /// `n++` and the like.
    Updated(&'a str),
    /// By a loop over values.
    Loop(&'a str),
    /// By taking a value apart.
    Unpacked(&'a str),
}

fn collect_assigned_names(body: &[HirStmt]) -> HashSet<String> {
    let mut assigned = HashSet::new();
    for stmt in body {
        collect_assigned_from_stmt(stmt, &mut |target| {
            if let Assigned::Value(name, _) | Assigned::Updated(name) = target {
                assigned.insert(name.to_string());
            }
        });
    }
    assigned
}

pub(super) fn collect_assigned_from_stmt(stmt: &HirStmt, assigned: &mut dyn FnMut(Assigned)) {
    match stmt {
        HirStmt::Assign { target, value, .. } => {
            if let HirExpr::LoadVar(name) = target {
                assigned(Assigned::Value(name, value));
            }
            collect_assigned_from_expr(value, assigned);
            collect_assigned_from_expr(target, assigned);
        }
        HirStmt::Let {
            name,
            init: Some(e),
            ..
        } => {
            assigned(Assigned::Declared(name, e));
            collect_assigned_from_expr(e, assigned);
        }
        HirStmt::LetTuple { init: Some(e), .. } => {
            collect_assigned_from_expr(e, assigned);
        }
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            collect_assigned_from_expr(cond, assigned);
            collect_assigned_from_stmt(then_branch, assigned);
            if let Some(else_stmt) = else_branch {
                collect_assigned_from_stmt(else_stmt, assigned);
            }
        }
        HirStmt::While { cond, body, .. } => {
            collect_assigned_from_expr(cond, assigned);
            collect_assigned_from_stmt(body, assigned);
        }
        HirStmt::ForIn {
            var, iter, body, ..
        } => {
            assigned(Assigned::Loop(var));
            collect_assigned_from_expr(iter, assigned);
            collect_assigned_from_stmt(body, assigned);
        }
        HirStmt::Block(stmts) => {
            for s in stmts {
                collect_assigned_from_stmt(s, assigned);
            }
        }
        HirStmt::Unsafe(inner) | HirStmt::Defer(inner) | HirStmt::Region { body: inner, .. } => {
            collect_assigned_from_stmt(inner, assigned);
        }
        HirStmt::Expr(e) | HirStmt::Return(Some(e)) | HirStmt::Throw(e) | HirStmt::Jump(e) => {
            collect_assigned_from_expr(e, assigned);
        }
        HirStmt::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_assigned_from_stmt(try_block, assigned);
            collect_assigned_from_stmt(catch_block, assigned);
        }
        HirStmt::FunctionDef { body, .. } => {
            for s in body.iter() {
                collect_assigned_from_stmt(s, assigned);
            }
        }
        _ => {}
    }
}

fn collect_assigned_from_expr(expr: &HirExpr, assigned: &mut dyn FnMut(Assigned)) {
    match expr {
        HirExpr::Lambda(_, body, _) => {
            for s in body.iter() {
                collect_assigned_from_stmt(s, assigned);
            }
        }
        HirExpr::StoreVar(name, value) => {
            assigned(Assigned::Value(name, value));
            collect_assigned_from_expr(value, assigned);
        }
        HirExpr::Update(target, _, _) => {
            if let HirExpr::LoadVar(name) = target.as_ref() {
                assigned(Assigned::Updated(name));
            }
            collect_assigned_from_expr(target, assigned);
        }
        HirExpr::Call(callee, args, _) => {
            collect_assigned_from_expr(callee, assigned);
            for a in args {
                collect_assigned_from_expr(a, assigned);
            }
        }
        HirExpr::BinaryOp(l, _, r)
        | HirExpr::Index(l, r)
        | HirExpr::Range(l, r, _)
        | HirExpr::SetMember(l, _, r) => {
            collect_assigned_from_expr(l, assigned);
            collect_assigned_from_expr(r, assigned);
        }
        HirExpr::MemberAccess(inner, _)
        | HirExpr::UnaryOp(_, inner)
        | HirExpr::Await(inner)
        | HirExpr::Spawn(inner)
        | HirExpr::Spread(inner)
        | HirExpr::OptionalGet(inner, _)
        | HirExpr::NonNull(inner)
        | HirExpr::Format(inner, _)
        | HirExpr::Borrow(inner, _)
        | HirExpr::BorrowImmut(inner)
        | HirExpr::BorrowMut(inner)
        | HirExpr::Deref(inner)
        | HirExpr::Share(inner)
        | HirExpr::Downgrade(inner)
        | HirExpr::Free(inner)
        | HirExpr::Move(inner)
        | HirExpr::Cast(inner, _) => collect_assigned_from_expr(inner, assigned),
        HirExpr::MethodCall(obj, _, args) => {
            collect_assigned_from_expr(obj, assigned);
            for a in args {
                collect_assigned_from_expr(a, assigned);
            }
        }
        HirExpr::Match(scrut, arms) => {
            collect_assigned_from_expr(scrut, assigned);
            for (_, arm) in arms {
                collect_assigned_from_expr(arm, assigned);
            }
        }
        HirExpr::ArrayLiteral(elems)
        | HirExpr::TupleLiteral(elems)
        | HirExpr::SetLiteral(elems) => {
            for e in elems {
                collect_assigned_from_expr(e, assigned);
            }
        }
        HirExpr::DictLiteral(entries) => {
            for (k, v) in entries {
                collect_assigned_from_expr(k, assigned);
                collect_assigned_from_expr(v, assigned);
            }
        }
        HirExpr::ObjectLiteral(entries) | HirExpr::StructLiteral(_, entries) => {
            for (_, v) in entries {
                collect_assigned_from_expr(v, assigned);
            }
        }
        HirExpr::Conditional(c, t, e) => {
            collect_assigned_from_expr(c, assigned);
            collect_assigned_from_expr(t, assigned);
            collect_assigned_from_expr(e, assigned);
        }
        HirExpr::NewInstance(_, args) => {
            for a in args {
                collect_assigned_from_expr(a, assigned);
            }
        }
        HirExpr::AssignTuple(names, inner) => {
            for name in names {
                assigned(Assigned::Unpacked(name));
            }
            collect_assigned_from_expr(inner, assigned);
        }
        HirExpr::AssignObject(names, inner) => {
            for (key, name) in names {
                assigned(Assigned::Unpacked(name.as_ref().unwrap_or(key)));
            }
            collect_assigned_from_expr(inner, assigned);
        }
        HirExpr::Alloc(_, size) => collect_assigned_from_expr(size, assigned),
        _ => {}
    }
}

type LambdaInfo = (Vec<(String, Option<HirType>)>, std::sync::Arc<Vec<HirStmt>>);

fn collect_lambdas_from_stmt(stmt: &HirStmt, out: &mut Vec<LambdaInfo>) {
    match stmt {
        HirStmt::Expr(e) | HirStmt::Return(Some(e)) | HirStmt::Throw(e) | HirStmt::Jump(e) => {
            collect_lambdas_from_expr(e, out);
        }
        HirStmt::Assign { target, value, .. } => {
            collect_lambdas_from_expr(target, out);
            collect_lambdas_from_expr(value, out);
        }
        HirStmt::Let { init: Some(e), .. } | HirStmt::LetTuple { init: Some(e), .. } => {
            collect_lambdas_from_expr(e, out);
        }
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            collect_lambdas_from_expr(cond, out);
            collect_lambdas_from_stmt(then_branch, out);
            if let Some(e) = else_branch {
                collect_lambdas_from_stmt(e, out);
            }
        }
        HirStmt::While { cond, body, .. } => {
            collect_lambdas_from_expr(cond, out);
            collect_lambdas_from_stmt(body, out);
        }
        HirStmt::ForIn { iter, body, .. } => {
            collect_lambdas_from_expr(iter, out);
            collect_lambdas_from_stmt(body, out);
        }
        HirStmt::Block(stmts) => {
            for s in stmts {
                collect_lambdas_from_stmt(s, out);
            }
        }
        HirStmt::Unsafe(inner) | HirStmt::Defer(inner) | HirStmt::Region { body: inner, .. } => {
            collect_lambdas_from_stmt(inner, out);
        }
        HirStmt::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_lambdas_from_stmt(try_block, out);
            collect_lambdas_from_stmt(catch_block, out);
        }
        HirStmt::FunctionDef { body, .. } => {
            for s in body.iter() {
                collect_lambdas_from_stmt(s, out);
            }
        }
        _ => {}
    }
}

fn collect_lambdas_from_expr(expr: &HirExpr, out: &mut Vec<LambdaInfo>) {
    match expr {
        HirExpr::Lambda(params, body, _) => {
            out.push((params.clone(), body.clone()));
            for s in body.iter() {
                collect_lambdas_from_stmt(s, out);
            }
        }
        HirExpr::Call(callee, args, _) => {
            collect_lambdas_from_expr(callee, out);
            for a in args {
                collect_lambdas_from_expr(a, out);
            }
        }
        HirExpr::BinaryOp(l, _, r)
        | HirExpr::Index(l, r)
        | HirExpr::Range(l, r, _)
        | HirExpr::SetMember(l, _, r) => {
            collect_lambdas_from_expr(l, out);
            collect_lambdas_from_expr(r, out);
        }
        HirExpr::MemberAccess(inner, _)
        | HirExpr::UnaryOp(_, inner)
        | HirExpr::Await(inner)
        | HirExpr::Spawn(inner)
        | HirExpr::Spread(inner)
        | HirExpr::OptionalGet(inner, _)
        | HirExpr::NonNull(inner)
        | HirExpr::Format(inner, _)
        | HirExpr::Borrow(inner, _)
        | HirExpr::BorrowImmut(inner)
        | HirExpr::BorrowMut(inner)
        | HirExpr::Deref(inner)
        | HirExpr::Share(inner)
        | HirExpr::Downgrade(inner)
        | HirExpr::Free(inner)
        | HirExpr::Move(inner)
        | HirExpr::Cast(inner, _)
        | HirExpr::StoreVar(_, inner)
        | HirExpr::Update(inner, _, _)
        | HirExpr::AssignTuple(_, inner)
        | HirExpr::AssignObject(_, inner) => collect_lambdas_from_expr(inner, out),
        HirExpr::MethodCall(obj, _, args) => {
            collect_lambdas_from_expr(obj, out);
            for a in args {
                collect_lambdas_from_expr(a, out);
            }
        }
        HirExpr::Match(scrut, arms) => {
            collect_lambdas_from_expr(scrut, out);
            for (_, arm) in arms {
                collect_lambdas_from_expr(arm, out);
            }
        }
        HirExpr::ArrayLiteral(elems)
        | HirExpr::TupleLiteral(elems)
        | HirExpr::SetLiteral(elems) => {
            for e in elems {
                collect_lambdas_from_expr(e, out);
            }
        }
        HirExpr::DictLiteral(entries) => {
            for (k, v) in entries {
                collect_lambdas_from_expr(k, out);
                collect_lambdas_from_expr(v, out);
            }
        }
        HirExpr::ObjectLiteral(entries) | HirExpr::StructLiteral(_, entries) => {
            for (_, v) in entries {
                collect_lambdas_from_expr(v, out);
            }
        }
        HirExpr::Conditional(c, t, e) => {
            collect_lambdas_from_expr(c, out);
            collect_lambdas_from_expr(t, out);
            collect_lambdas_from_expr(e, out);
        }
        HirExpr::NewInstance(_, args) => {
            for a in args {
                collect_lambdas_from_expr(a, out);
            }
        }
        HirExpr::Alloc(_, size) => collect_lambdas_from_expr(size, out),
        _ => {}
    }
}

/// Put a parameter in a cell if closures share it. `passed` is the variable
/// that has its value.
pub(super) fn share_parameter(func: &mut LirFunction, ctx: &LowerCtx, name: &str, passed: &str) {
    if !ctx.boxed_vars.contains(name) {
        return;
    }
    // Only the variable has the value, also after a default was assigned.
    let value = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::LoadVar(value, passed.to_string()),
    );
    let cell = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(cell, "make_cell".to_string(), vec![value]),
    );
    func.push_to_block(ctx.current_block, LirInst::StoreVar(name.to_string(), cell));
    func.set_var(name.to_string(), cell);
}

/// Locals that must be heap-cell boxed: captured by a nested lambda/IIFE and
/// mutated either in the enclosing function or inside that lambda.
pub(super) fn compute_boxed_vars(body: &[HirStmt]) -> HashSet<String> {
    let assigned_in_fn = collect_assigned_names(body);
    let mut lambdas = Vec::new();
    for stmt in body {
        collect_lambdas_from_stmt(stmt, &mut lambdas);
    }
    let mut boxed = HashSet::new();
    for (params, lambda_body) in lambdas {
        let free = collect_free_vars(&params, lambda_body.as_slice());
        let mutated_in_lambda = collect_assigned_names(lambda_body.as_slice());
        for v in free {
            if mutated_in_lambda.contains(&v) || assigned_in_fn.contains(&v) {
                boxed.insert(v);
            }
        }
    }
    boxed
}

/// Collect free variables from a lambda body
/// Returns variables that are used but not defined locally or as parameters
pub(super) fn collect_free_vars(
    params: &[(String, Option<HirType>)],
    body: &[HirStmt],
) -> Vec<String> {
    let mut defined: HashSet<String> = HashSet::new();
    let mut used: HashSet<String> = HashSet::new();

    // Parameters are defined
    for (name, _) in params {
        defined.insert(name.clone());
    }

    // Collect used and defined variables from body
    for stmt in body {
        collect_vars_from_stmt(stmt, &mut defined, &mut used);
    }

    // Free vars = used - defined - builtins
    let builtins: HashSet<&str> = [
        "print",
        "println",
        "len",
        "input",
        "type",
        "str",
        "int",
        "float",
        "bool",
        "abs",
        "sqrt",
        "pow",
        "min",
        "max",
        "floor",
        "ceil",
        "push",
        "pop",
        "map",
        "filter",
        "reduce",
        "range",
        "clock",
        "Promise",
        "setTimeout",
        "sleep",
        "Math",
        "Date",
        "Time",
        "JSON",
        "File",
        "System",
    ]
    .into_iter()
    .collect();

    let result: Vec<String> = used
        .into_iter()
        .filter(|v| !defined.contains(v) && !builtins.contains(v.as_str()))
        .collect();

    result
}

fn collect_vars_from_stmt(
    stmt: &HirStmt,
    defined: &mut HashSet<String>,
    used: &mut HashSet<String>,
) {
    match stmt {
        HirStmt::Let { name, init, .. } => {
            if let Some(expr) = init {
                collect_vars_from_expr(expr, used);
            }
            defined.insert(name.clone());
        }
        HirStmt::LetTuple { names, init, .. } => {
            if let Some(expr) = init {
                collect_vars_from_expr(expr, used);
            }
            for name in names {
                defined.insert(name.clone());
            }
        }
        HirStmt::Assign { target, value, .. } => {
            collect_vars_from_expr(target, used);
            collect_vars_from_expr(value, used);
        }
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
            ..
        } => {
            collect_vars_from_expr(cond, used);
            collect_vars_from_stmt(then_branch, defined, used);
            if let Some(else_stmt) = else_branch {
                collect_vars_from_stmt(else_stmt, defined, used);
            }
        }
        HirStmt::While { cond, body, .. } => {
            collect_vars_from_expr(cond, used);
            collect_vars_from_stmt(body, defined, used);
        }
        HirStmt::ForIn {
            var, iter, body, ..
        } => {
            collect_vars_from_expr(iter, used);
            defined.insert(var.clone());
            collect_vars_from_stmt(body, defined, used);
        }
        HirStmt::Block(stmts) => {
            for s in stmts {
                collect_vars_from_stmt(s, defined, used);
            }
        }
        HirStmt::Return(Some(expr)) => {
            collect_vars_from_expr(expr, used);
        }
        HirStmt::Expr(expr) => {
            collect_vars_from_expr(expr, used);
        }
        HirStmt::FunctionDef {
            name, body, params, ..
        } => {
            defined.insert(name.clone());
            // Recursively check function body for captures
            let mut inner_defined: HashSet<String> =
                params.iter().map(|(n, _, _)| n.clone()).collect();
            for s in body.iter() {
                collect_vars_from_stmt(s, &mut inner_defined, used);
            }
        }
        HirStmt::TryCatch {
            try_block,
            error_name,
            catch_block,
        } => {
            collect_vars_from_stmt(try_block, defined, used);
            defined.insert(error_name.clone());
            collect_vars_from_stmt(catch_block, defined, used);
        }
        HirStmt::Throw(expr) => {
            collect_vars_from_expr(expr, used);
        }
        _ => {}
    }
}

pub(super) fn collect_vars_from_expr(expr: &HirExpr, used: &mut HashSet<String>) {
    match expr {
        HirExpr::LoadVar(name) => {
            used.insert(name.clone());
        }
        HirExpr::BinaryOp(left, _, right) => {
            collect_vars_from_expr(left, used);
            collect_vars_from_expr(right, used);
        }
        HirExpr::UnaryOp(_, inner) => {
            collect_vars_from_expr(inner, used);
        }
        HirExpr::Call(callee, args, _) => {
            collect_vars_from_expr(callee, used);
            for arg in args {
                collect_vars_from_expr(arg, used);
            }
        }
        HirExpr::MethodCall(obj, _, args) => {
            collect_vars_from_expr(obj, used);
            for arg in args {
                collect_vars_from_expr(arg, used);
            }
        }
        HirExpr::ArrayLiteral(elements)
        | HirExpr::SetLiteral(elements)
        | HirExpr::TupleLiteral(elements) => {
            for elem in elements {
                collect_vars_from_expr(elem, used);
            }
        }
        HirExpr::ObjectLiteral(fields) => {
            for (_, value) in fields {
                collect_vars_from_expr(value, used);
            }
        }
        HirExpr::StructLiteral(_, fields) => {
            for (_, value) in fields {
                collect_vars_from_expr(value, used);
            }
        }
        HirExpr::DictLiteral(entries) => {
            for (k, v) in entries {
                collect_vars_from_expr(k, used);
                collect_vars_from_expr(v, used);
            }
        }
        HirExpr::Index(target, index) => {
            collect_vars_from_expr(target, used);
            collect_vars_from_expr(index, used);
        }
        HirExpr::MemberAccess(obj, _) => {
            collect_vars_from_expr(obj, used);
        }
        HirExpr::SetMember(obj, _, value) => {
            collect_vars_from_expr(obj, used);
            collect_vars_from_expr(value, used);
        }
        HirExpr::Conditional(cond, then_expr, else_expr) => {
            collect_vars_from_expr(cond, used);
            collect_vars_from_expr(then_expr, used);
            collect_vars_from_expr(else_expr, used);
        }
        HirExpr::StoreVar(_, value) => {
            collect_vars_from_expr(value, used);
        }
        HirExpr::Lambda(params, body, _) => {
            // Collect free variables from the lambda body
            // This is needed for higher-order functions: nested lambdas may reference outer scope
            let lambda_free_vars = collect_free_vars(params, body);
            for var in lambda_free_vars {
                used.insert(var);
            }
        }
        HirExpr::NewInstance(_, args) => {
            for arg in args {
                collect_vars_from_expr(arg, used);
            }
        }
        HirExpr::Await(inner) => {
            collect_vars_from_expr(inner, used);
        }
        HirExpr::Spawn(inner) => {
            collect_vars_from_expr(inner, used);
        }
        HirExpr::Range(start, end, _) => {
            collect_vars_from_expr(start, used);
            collect_vars_from_expr(end, used);
        }
        HirExpr::Spread(inner) => {
            collect_vars_from_expr(inner, used);
        }
        HirExpr::OptionalGet(inner, _) => {
            collect_vars_from_expr(inner, used);
        }
        HirExpr::NonNull(inner) => {
            collect_vars_from_expr(inner, used);
        }
        HirExpr::Update(target, _, _) => {
            collect_vars_from_expr(target, used);
        }
        _ => {}
    }
}

/// Insert exception check after a call if inside try/catch.
///
/// On the exception edge, try-scoped defers are inlined before jumping to
/// catch — matching Interpreter / AOT EH order. Jumping straight to catch
/// previously skipped `defer` bodies registered inside the `try` block
/// (Cranelift NJIT try-defer gap).
pub(super) fn insert_exception_check(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
) -> Result<(), String> {
    // Defer bodies inlined during throw/return unwind must run to completion
    // even though `__throw` already armed CURRENT_EXCEPTION.
    if ctx.suppress_exception_checks {
        return Ok(());
    }

    let has_exc = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(has_exc, "__has_exception".to_string(), vec![]),
    );

    if let Some(catch_target) = ctx.catch_block {
        let continue_block = func.create_block("call_continue".to_string());
        let cleanup_block = func.create_block("call_exc_cleanup".to_string());
        func.push_to_block(
            ctx.current_block,
            LirInst::JumpIf(has_exc, cleanup_block, continue_block),
        );

        ctx.current_block = cleanup_block;
        let target_depth = ctx.try_defer_depths.last().copied().unwrap_or(0);
        if !ctx.try_defer_depths.is_empty() {
            emit_defers_of_exception(lir, func, ctx, target_depth, "call.exc", None)?;
        }
        // Also release Shared/Weak/Owned locals bound inside the try (DropPlan
        // only keys drops by statement location; call sites have no events).
        super::memory::emit_live_drops_until_depth(func, ctx, target_depth);
        func.push_to_block(ctx.current_block, LirInst::Jump(catch_target));

        ctx.current_block = continue_block;
    } else {
        let exit_block = func.create_block("unhandled_exception_exit".to_string());
        let continue_block = func.create_block("call_continue".to_string());
        func.push_to_block(
            ctx.current_block,
            LirInst::JumpIf(has_exc, exit_block, continue_block),
        );
        ctx.current_block = exit_block;
        emit_defers_of_exception(lir, func, ctx, 0, "call.unhandled", None)?;
        super::memory::emit_live_drops_until_depth(func, ctx, 0);
        func.push_to_block(ctx.current_block, LirInst::Return(None));
        ctx.current_block = continue_block;
    }
    Ok(())
}

/// Apply decorators to a function
/// This generates code to:
/// 1. Load the original (mangled) function
/// 2. Create a metadata object
/// 3. Call each decorator in reverse order with (target, meta)
/// 4. Store the final result as the function's real name
pub(super) fn lower_decorator_application(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    hir_func: &HirFunction,
) -> Result<(), String> {
    let original_name = format!("__decorated_original_{}", hir_func.name);

    // Bind the original (mangled) function as a callable ConstFunc value.
    // LoadVar alone yields 0 here: the mangled fn exists in the LIR module but
    // was never StoreVar'd into the top-level wrapper's locals.
    let mut current_fn = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::ConstFunc(current_fn, original_name, vec![], false),
    );

    // Create metadata object
    let meta_obj = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(meta_obj, "make_object".to_string(), vec![]),
    );

    // Add name field
    let name_key = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::ConstString(name_key, "name".to_string()),
    );
    let name_val = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::ConstString(name_val, hir_func.name.clone()),
    );
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(
            meta_obj,
            "set_field".to_string(),
            vec![meta_obj, name_key, name_val],
        ),
    );

    // Add type field
    let type_key = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::ConstString(type_key, "type".to_string()),
    );
    let type_val = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::ConstString(type_val, "function".to_string()),
    );
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(
            meta_obj,
            "set_field".to_string(),
            vec![meta_obj, type_key, type_val],
        ),
    );

    // Add params field as an array
    let params_key = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::ConstString(params_key, "params".to_string()),
    );
    let mut param_vals = Vec::new();
    for (param_name, param_type, _) in &hir_func.params {
        let pv = func.alloc_value();
        if let Some(ty) = param_type {
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstString(pv, format!("{}: {:?}", param_name, ty)),
            );
        } else {
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstString(pv, param_name.clone()),
            );
        }
        param_vals.push(pv);
    }
    let params_arr = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(params_arr, "make_array".to_string(), param_vals),
    );
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(
            meta_obj,
            "set_field".to_string(),
            vec![meta_obj, params_key, params_arr],
        ),
    );

    // Apply decorators in reverse order (innermost first)
    for decorator in hir_func.decorators.iter().rev() {
        // Evaluate the decorator expression (could be a variable like `log` or a call like `memoize(maxSize: 100)`).
        // Bare LoadVar names that refer to LIR functions must become ConstFunc:
        // decorator defs are top-level Function statements that run *after*
        // decorator application in `__top_level_wrapper`, so LoadVar("log")
        // would otherwise be an uninitialized 0 and jit_call_closure fails.
        let decorator_fn = match decorator {
            crate::parsing::hir::HirExpr::LoadVar(name)
                if lir.functions.iter().any(|f| f.name == *name) =>
            {
                let v = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstFunc(v, name.clone(), vec![], false),
                );
                v
            }
            _ => lower_expr(lir, func, ctx, decorator)?,
        };

        // Call decorator(current_fn, meta) using call_indirect
        let result = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::CallBuiltin(
                result,
                "call_indirect".to_string(),
                vec![decorator_fn, current_fn, meta_obj],
            ),
        );

        current_fn = result;
    }

    // Store the decorated function with its real name
    func.push_to_block(
        ctx.current_block,
        LirInst::StoreVar(hir_func.name.clone(), current_fn),
    );
    func.set_var(hir_func.name.clone(), current_fn);

    Ok(())
}

fn kept_locals(lir: &LirModule, function: &HirFunction) -> HashSet<String> {
    let params: Vec<_> = function.params.iter().map(|(name, ..)| name).collect();
    let params: Vec<_> = params.into_iter().map(String::as_str).collect();
    lir.kept_values.locals_of(&function.body, &params)
}

pub(super) fn lower_hir_function(
    lir: &mut LirModule,
    hir_func: &HirFunction,
    drop_plan: Option<&DropPlan>,
) -> Result<LirFunction, String> {
    // Detect rest param from original HIR names (before stripping prefix)
    let has_rest_param = hir_func
        .params
        .last()
        .map_or(false, |(name, _, _)| name.starts_with("..."));

    // Rest parameters are named "...name" in HIR; the ABI passes the packed
    // rest array as a single argument, and the body references the stripped
    // name. Strip the prefix so binding and body lookups agree.
    let params: Vec<(String, LirType)> = hir_func
        .params
        .iter()
        .enumerate()
        .map(|(index, (name, ty, _default))| {
            (
                name.trim_start_matches("...").to_string(),
                if has_rest_param && index + 1 == hir_func.params.len() {
                    LirType::Ptr
                } else {
                    hir_type_to_lir(ty.as_ref())
                },
            )
        })
        .collect();

    let ret_type = hir_type_to_lir(hir_func.ret_type.as_ref());
    let mut func = if hir_func.is_async {
        LirFunction::new_async(hir_func.name.clone(), params.clone(), ret_type)
    } else {
        LirFunction::new(hir_func.name.clone(), params.clone(), ret_type)
    };
    func.has_rest_param = has_rest_param;
    func.is_string_return = matches!(hir_func.ret_type.as_ref(), Some(HirType::String));
    func.int_return = matches!(hir_func.ret_type.as_ref(), Some(HirType::Int));
    for (name, ty, _) in &hir_func.params {
        if matches!(ty.as_ref(), Some(HirType::String)) {
            func.string_params
                .insert(name.trim_start_matches("...").to_string());
        }
    }

    // Mark function as exported if it's marked as exported in HIR
    if hir_func.is_exported {
        func.is_exported = true;
    }
    let entry_block = func.entry_block;

    // Bind parameters to value IDs
    for (name, _ty) in &params {
        let param_val = func.alloc_value();
        func.push_to_block(entry_block, LirInst::LoadVar(param_val, name.clone()));
        func.set_var(name.clone(), param_val);
    }

    let mut enum_map = super::core::default_enum_variants();
    for (k, v) in &lir.enum_variants {
        enum_map.insert(k.clone(), v.clone());
    }

    // Set up context for lowering
    let mut ctx = LowerCtx {
        current_block: entry_block,
        loop_exit: None,
        loop_cond: None,
        loop_idx_var: None,
        loop_cond_block: None,
        catch_block: None,
        decorated_fn_names: HashSet::new(),
        enum_variants: enum_map,
        value_types: std::collections::HashMap::new(),
        var_types: std::collections::HashMap::new(),
        ptr_elem_sizes: std::collections::HashMap::new(),
        var_ptr_elem_sizes: std::collections::HashMap::new(),
        drop_kinds: std::collections::HashMap::new(),
        kept_locals: kept_locals(lir, hir_func),
        in_unsafe_context: false,
        defer_scopes: vec![Vec::new()],
        drop_scopes: vec![Vec::new()],
        loop_defer_depths: Vec::new(),
        try_defer_depths: Vec::new(),
        suppress_exception_checks: false,
        boxed_vars: HashSet::new(),
        int_vars: std::collections::HashMap::new(),
        big_values: std::collections::HashSet::new(),
        big_vars: std::collections::HashSet::new(),
        readers: Default::default(),
        loop_vars: Default::default(),
        int_values: std::collections::HashMap::new(),
    };
    ctx.boxed_vars = compute_boxed_vars(&hir_func.body);

    // Track parameter types
    for (param_name, param_type, _) in &hir_func.params {
        if is_untyped(param_type.as_ref()) {
            ctx.var_types.insert(param_name.clone(), LirType::Ptr);
        } else if let Some(ty) = param_type {
            record_var_kind(&mut ctx, param_name, ty);
            if is_joined_by_add(Some(ty)) {
                ctx.var_types.insert(param_name.clone(), LirType::Ptr);
            }
            // An instance is a handle, also for the caller of a function that
            // returns it.
            if let HirType::Instance(class) | HirType::Class(class) = ty
                && lir.class_names.contains(class)
            {
                ctx.var_types.insert(param_name.clone(), LirType::Ptr);
            }
            // In its cell, a value that is no scalar stays a handle.
            let is_scalar = declared_int(ty).is_some()
                || matches!(
                    ty,
                    HirType::Float | HirType::F64 | HirType::F32 | HirType::Bool | HirType::Char
                );
            if !is_scalar && ctx.boxed_vars.contains(param_name) {
                ctx.var_types.insert(param_name.clone(), LirType::Ptr);
            }
            if let Some(int) = declared_int(ty) {
                ctx.int_vars.insert(param_name.clone(), int);
            }
        }
    }
    if has_rest_param {
        if let Some((name, _, _)) = hir_func.params.last() {
            ctx.var_types
                .insert(name.trim_start_matches("...").to_string(), LirType::Ptr);
        }
    }

    // Apply default values for parameters that are null
    for (name, _ty, default) in &hir_func.params {
        if let Some(default_expr) = default {
            // Generate: if param == null { param = default }
            let param_val = func.get_var(name).unwrap_or_else(|| func.alloc_value());
            let is_null = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(is_null, "is_null".to_string(), vec![param_val]),
            );

            // Create blocks for default assignment and after
            let default_block = func.create_block("default".to_string());
            let after_default = func.create_block("after_default".to_string());

            func.push_to_block(
                ctx.current_block,
                LirInst::JumpIf(is_null, default_block, after_default),
            );

            // Default block - assign default value
            ctx.current_block = default_block;
            let default_val = lower_expr(lir, &mut func, &mut ctx, default_expr)?;
            func.push_to_block(
                ctx.current_block,
                LirInst::StoreVar(name.clone(), default_val),
            );
            func.set_var(name.clone(), default_val);
            func.push_to_block(ctx.current_block, LirInst::Jump(after_default));

            ctx.current_block = after_default;
        }
    }

    for (name, ..) in &hir_func.params {
        let name = name.trim_start_matches("...");
        share_parameter(&mut func, &ctx, name, name);
    }

    let escaping = std::cell::OnceCell::new();
    for (idx, stmt) in hir_func.body.iter().enumerate() {
        let loc = format!("fn.{}", idx);
        lower_stmt(lir, &mut func, &mut ctx, stmt, &loc, drop_plan)?;
        // A synchronous closure confined to this frame borrows its ARC
        // words. Retaining them would change visible strong/weak counts.
        if let HirStmt::Let {
            name,
            init: Some(HirExpr::Lambda(_, _, false)),
            ..
        } = stmt
            && let Some(id) = func.get_var(name)
            && func.arc_captures.contains_key(&id)
            && !ctx.kept_locals.contains(name)
            && !escaping
                .get_or_init(|| {
                    crate::backends::native::lower::compute_escaping_vars(&hir_func.body)
                })
                .contains(name)
        {
            func.arc_captures.remove(&id);
        }
    }
    // Untyped functions still need an ABI return type that distinguishes
    // runtime handles (arrays/objects) from unboxed integers. Infer it when
    // every explicit return has a known, matching LIR type.
    if func.ret_type == LirType::Void {
        let mut inferred_type = None;
        let mut can_infer = true;
        let mut has_unknown = false;
        for block in &func.blocks {
            if block.label == "unhandled_exception_exit" {
                continue;
            }
            for inst in &block.instructions {
                match inst {
                    LirInst::Return(Some(value)) => {
                        if let Some(value_type) = ctx.value_types.get(value) {
                            inferred_type = Some(match inferred_type {
                                Some(current) => super::types::join_types(current, *value_type),
                                None => *value_type,
                            });
                        } else {
                            has_unknown = true;
                        }
                    }
                    LirInst::Return(None) => can_infer = false,
                    _ => {}
                }
            }
        }
        if can_infer {
            // A handle can carry the values of unknown type, a raw scalar
            // cannot.
            if let Some(value_type) = inferred_type
                && (!has_unknown || value_type == LirType::Ptr)
            {
                func.ret_type = value_type;
            }
        }
    }

    // Emit all remaining defers before function end (compile-time inlining).
    // Only emit if the current block is not already terminated (avoids dead code).
    if !is_block_terminated(&func, ctx.current_block) {
        emit_all_defers(lir, &mut func, &mut ctx, "fn.end", drop_plan)?;
        super::memory::emit_drops_for_location(&mut func, &mut ctx, drop_plan, "fn.exit");
    }
    // Clear all defer scopes to release memory (scopes are no longer needed)
    ctx.defer_scopes.clear();
    func.static_types = ctx.value_types.iter().map(|(id, ty)| (*id, *ty)).collect();

    // An early return on another branch does not terminate this path.
    if !is_block_terminated(&func, ctx.current_block) {
        func.push_to_block(ctx.current_block, LirInst::Return(None));
    }

    Ok(func)
}

/// Lower a class definition to create a class object stored as a variable
pub(super) fn lower_class_def(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    class: &HirClass,
) -> Result<(), String> {
    // Record inheritance before lowering methods so `super(...)` inside
    // constructors/methods can resolve to `{Parent}___ctor__` / `{Parent}_{m}`.
    lir.class_names.insert(class.name.clone());
    if let Some(parent) = &class.extends {
        lir.class_parents.insert(class.name.clone(), parent.clone());
        lir.class_names.insert(parent.clone());
    }
    if class
        .methods
        .iter()
        .any(|m| m.name == "__ctor__" || m.name == "constructor" || m.name == class.name)
    {
        lir.class_ctors.insert(class.name.clone());
    }

    // Create a class object with the class name for instanceof checks
    let class_obj_val = func.alloc_value();
    // Store class as an object with name property: { __type__: "class", name: "ClassName" }
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(class_obj_val, "__make_class_object".to_string(), vec![]),
    );
    // Store the class name
    let name_val = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::ConstString(name_val, class.name.clone()),
    );

    // We must track the current class handle because runtime setters might return a NEW handle
    // (if they use remove_value/store_value logic).
    let mut current_class_hand = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(
            current_class_hand,
            "__set_class_name".to_string(),
            vec![class_obj_val, name_val],
        ),
    );

    // Lower methods
    for method in &class.methods {
        let mangled_name = format!("{}_{}", class.name, method.name);

        // Create HirFunction from HirMethod
        let mut fn_params = Vec::new();
        // Add implicit 'this' parameter
        fn_params.push((
            "this".to_string(),
            Some(HirType::Instance(class.name.clone())),
            None, // No default value
        ));

        let is_ctor = matches!(method.name.as_str(), "__ctor__" | "constructor" | "init")
            || method.name == class.name;
        for (pname, ptype) in &method.params {
            let eff_ty = if is_ctor && ptype.is_none() {
                Some(HirType::Any)
            } else {
                ptype.clone()
            };
            fn_params.push((pname.clone(), eff_ty, None));
        }

        let hir_func = HirFunction {
            name: mangled_name.clone(),
            params: fn_params,
            body: method.body.clone(),
            ret_type: method.ret_type.clone(),
            is_async: method.is_async,
            decorators: Vec::new(),
            is_exported: false,
            move_params: Vec::new(),
            is_test: false,
            test_ignore: false,
            test_expect_fail: false,
            test_timeout: None,
            is_unsafe: method.is_unsafe,
            generic: None,
        };

        // Lower the function
        let lir_func = lower_hir_function(lir, &hir_func, None)?;
        lir.add_function(lir_func);

        // Register method on class object
        let method_val = func.alloc_value();
        // Use ConstString to store the mangled name which will be used for lookup
        func.push_to_block(
            ctx.current_block,
            LirInst::ConstString(method_val, mangled_name.clone()),
        );

        let method_name_val = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::ConstString(method_name_val, method.name.clone()),
        );

        let next_class_hand = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::CallBuiltin(
                next_class_hand,
                "set_field".to_string(),
                vec![current_class_hand, method_name_val, method_val],
            ),
        );
        current_class_hand = next_class_hand;
    }

    // Link subclass → parent class object so `__call_method` / `jit_get_method`
    // can walk inherited methods (`emp.getAge()`, `this.toString()`, …).
    if let Some(parent) = &class.extends {
        let parent_val = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::LoadVar(parent_val, parent.clone()),
        );
        let parent_key = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::ConstString(parent_key, "__parent__".to_string()),
        );
        let linked = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::CallBuiltin(
                linked,
                "set_field".to_string(),
                vec![current_class_hand, parent_key, parent_val],
            ),
        );
        current_class_hand = linked;
    }

    // Store the updated class object (latest handle)
    func.push_to_block(
        ctx.current_block,
        LirInst::StoreVar(class.name.clone(), current_class_hand),
    );
    func.set_var(class.name.clone(), current_class_hand);
    Ok(())
}
