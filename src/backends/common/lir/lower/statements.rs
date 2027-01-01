//! Statement lowering
//!
//! This module handles lowering of HIR statements to LIR instructions,
//! including control flow, variable binding, and exception handling.

use super::super::{CheckedOp, LirFunction, LirInst, LirModule, LirType, ValueId};
use super::checked_int::{check_fits, check_store, declared_int, emit_checked, note_bigint_store};
use super::core::{
    DropLoweringKind, LowerCtx, has_return, is_block_terminated, pop_defer_scope, push_defer_scope,
};
use super::core::{track_drop_var, untrack_drop_var};
use super::expressions::lower_expr;
use super::functions::{insert_exception_check, lower_class_def, lower_hir_function};
use super::memory::{
    emit_all_defers, emit_defers_of_exception, emit_defers_until_depth, emit_drops_for_location,
    emit_drops_for_location_except, emit_drops_for_location_only, emit_scope_defers,
    record_var_kind,
};
use super::types::{apply_type_conversion, hir_type_to_lir, is_joined_by_add, is_untyped};
use crate::backends::common::instance_readers;
use crate::parsing::drop_insertion::DropPlan;
use crate::parsing::hir::{BinOp, HirExpr, HirLiteral, HirStmt, HirType};
use crate::parsing::hir_lower::clean_type_name;
use std::collections::HashSet;

fn nonnegative_range_count(func: &mut LirFunction, ctx: &mut LowerCtx, count: ValueId) -> ValueId {
    // Closed-form accumulation must not treat a descending range as a
    // negative number of iterations.
    let zero = func.alloc_value();
    let positive = func.alloc_value();
    let result = func.alloc_value();
    func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
    func.push_to_block(ctx.current_block, LirInst::CmpGtI64(positive, count, zero));
    func.push_to_block(ctx.current_block, LirInst::MulI64(result, count, positive));
    ctx.value_types.insert(zero, LirType::I64);
    ctx.value_types.insert(positive, LirType::Bool);
    ctx.value_types.insert(result, LirType::I64);
    result
}

pub(super) fn lower_stmt(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    stmt: &HirStmt,
    loc: &str,
    drop_plan: Option<&DropPlan>,
) -> Result<(), String> {
    let parts = instance_readers::parts_of_statement(stmt, |_, method| {
        super::expressions::method_kind(lir, method)
    });
    if parts.is_empty() {
        return lower_stmt_parts(lir, func, ctx, stmt, loc, drop_plan);
    }
    ctx.readers.enter(&parts);
    let result = lower_stmt_parts(lir, func, ctx, stmt, loc, drop_plan);
    super::expressions::release_readers(func, ctx);
    result
}

fn lower_stmt_parts(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    stmt: &HirStmt,
    loc: &str,
    drop_plan: Option<&DropPlan>,
) -> Result<(), String> {
    match stmt {
        HirStmt::Let {
            name,
            init,
            ty,
            is_const: _,
            is_borrowed,
            is_atomic: _,
        } => {
            if let Some(hir_type) = ty {
                record_var_kind(ctx, name, hir_type);
            }
            // A new binding hides an outer one of the same name, but only
            // once its initializer has been evaluated.
            let declared = ty.as_ref().and_then(declared_int);
            if let Some(init_expr) = init {
                // Auto-detect and record ARC drop kinds when type annotations are missing
                match init_expr {
                    HirExpr::Share(_) => {
                        ctx.drop_kinds
                            .insert(name.clone(), DropLoweringKind::Shared);
                    }
                    HirExpr::Downgrade(_) => {
                        ctx.drop_kinds.insert(name.clone(), DropLoweringKind::Weak);
                    }
                    // `handle.upgrade()` produces a new strong clone — must be dropped at scope exit
                    HirExpr::MethodCall(_, method, _) if method == "upgrade" => {
                        ctx.drop_kinds
                            .insert(name.clone(), DropLoweringKind::Shared);
                    }
                    HirExpr::MethodCall(_, method, _)
                        if let Some((release, _)) =
                            adesh_runtime::weak_instance::mixed_ownership(method) =>
                    {
                        if !ctx.kept_locals.contains(name) {
                            ctx.drop_kinds
                                .insert(name.clone(), DropLoweringKind::Mixed(release));
                        }
                    }
                    HirExpr::ArrayLiteral(_)
                    | HirExpr::DictLiteral(_)
                    | HirExpr::ObjectLiteral(_)
                    | HirExpr::SetLiteral(_)
                    | HirExpr::StructLiteral { .. }
                    | HirExpr::NewInstance { .. }
                    | HirExpr::Call(_, _, _)
                    | HirExpr::MethodCall(_, _, _)
                    | HirExpr::TupleLiteral(_) => {
                        if !ctx.kept_locals.contains(name) {
                            ctx.drop_kinds.insert(name.clone(), DropLoweringKind::Owned);
                        }
                    }
                    _ => {}
                }

                // If this is a strong declaration, we want to emit ArcClone instead of ArcNew
                let val = if let HirExpr::Share(inner) = init_expr {
                    if is_borrowed == &Some(false) {
                        if matches!(inner.as_ref(), HirExpr::Call(..)) {
                            lower_expr(lir, func, ctx, inner)?
                        } else {
                            let inner_val = lower_expr(lir, func, ctx, inner)?;
                            let result = func.alloc_value();
                            func.push_to_block(
                                ctx.current_block,
                                LirInst::ArcClone(result, inner_val),
                            );
                            ctx.value_types.insert(result, LirType::Ptr);
                            result
                        }
                    } else {
                        lower_expr(lir, func, ctx, init_expr)?
                    }
                } else if matches!(ty, Some(HirType::Set(_)))
                    && matches!(init_expr, HirExpr::ObjectLiteral(entries) if entries.is_empty())
                {
                    let empty_set = HirExpr::SetLiteral(Vec::new());
                    lower_expr(lir, func, ctx, &empty_set)?
                } else {
                    lower_expr(lir, func, ctx, init_expr)?
                };

                // get_index transfers an instance owner. Raw pointer loads
                // produce integers, which must never be released as handles.
                if matches!(init_expr, HirExpr::Index(..))
                    && matches!(ctx.value_types.get(&val), Some(LirType::Ptr))
                    && matches!(ty, None | Some(HirType::Any))
                    && !ctx.kept_locals.contains(name)
                    && !ctx.boxed_vars.contains(name)
                {
                    ctx.drop_kinds.insert(
                        name.clone(),
                        DropLoweringKind::Mixed("aot_release_instance"),
                    );
                }
                let val = if matches!(ty, Some(HirType::F64 | HirType::Float))
                    && (super::checked_int::is_int(ctx, val) || ctx.big_values.contains(&val))
                {
                    let number = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::I64ToF64(number, val));
                    ctx.value_types.insert(number, LirType::F64);
                    number
                } else {
                    val
                };

                ctx.big_vars.remove(name);
                match declared {
                    Some(int) => {
                        check_fits(lir, func, ctx, val, int)?;
                        ctx.int_vars.insert(name.clone(), int);
                    }
                    None => {
                        note_bigint_store(ctx, name, val);
                        ctx.int_vars.remove(name);
                    }
                }

                // Apply type conversion if a type annotation is present
                let converted_val = if let Some(hir_type) = ty {
                    let converted = apply_type_conversion(func, ctx, val, hir_type)?;
                    if matches!(hir_type, HirType::Array(..)) {
                        // An element may not fit the declared type.
                        insert_exception_check(lir, func, ctx)?;
                    }
                    converted
                } else {
                    val
                };

                // Captured+mutated locals are stored as 1-element heap cells so
                // nested lambdas/IIFEs share a mutable binding.
                let stored_val = if ctx.boxed_vars.contains(name) {
                    let cell = func.alloc_value();
                    let (builtin, args) = if let Some(weak) = ctx.arc_kind(name) {
                        let kind = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::ConstI64(kind, i64::from(weak)),
                        );
                        ("aot_arc_cell_new", vec![converted_val, kind])
                    } else {
                        ("make_cell", vec![converted_val])
                    };
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(cell, builtin.into(), args),
                    );
                    cell
                } else {
                    converted_val
                };

                func.push_to_block(
                    ctx.current_block,
                    LirInst::StoreVar(name.clone(), stored_val),
                );
                func.set_var(name.clone(), stored_val);
                if let Some(elem) = ctx.ptr_elem_sizes.get(&converted_val).copied() {
                    ctx.var_ptr_elem_sizes.insert(name.clone(), elem);
                    ctx.var_types.insert(name.clone(), LirType::Ptr);
                }
                if ctx.drop_kinds.contains_key(name) {
                    track_drop_var(ctx, name);
                }

                // Track the variable's type for proper operation selection (e.g., SubF64 vs SubI64)
                // For boxed cells, remember the payload type (not the cell array).
                if let Some(value_type) = ctx.value_types.get(&converted_val) {
                    ctx.var_types.insert(name.clone(), *value_type);
                }
            } else if let Some(hir_type) = ty {
                // Typed `let x: dict;` / `let s: set;` without initializer — match
                // interpreter default-empty containers so Cranelift/Adesh don't
                // LoadVar an unbound null.
                let default_expr = match hir_type {
                    HirType::Dict(_, _) | HirType::Object => {
                        Some(HirExpr::ObjectLiteral(Vec::new()))
                    }
                    HirType::Set(_) => Some(HirExpr::SetLiteral(Vec::new())),
                    HirType::Array(_, _) => Some(HirExpr::ArrayLiteral(Vec::new())),
                    // Frontend often lowers `dict` / `set` annotations as Class("dict").
                    HirType::Class(name)
                        if matches!(
                            name.as_str(),
                            "dict" | "Dict" | "map" | "Map" | "object" | "Object"
                        ) =>
                    {
                        Some(HirExpr::ObjectLiteral(Vec::new()))
                    }
                    HirType::Class(name) if matches!(name.as_str(), "set" | "Set") => {
                        Some(HirExpr::SetLiteral(Vec::new()))
                    }
                    HirType::Class(name)
                        if matches!(name.as_str(), "array" | "Array" | "list" | "List") =>
                    {
                        Some(HirExpr::ArrayLiteral(Vec::new()))
                    }
                    HirType::String => Some(HirExpr::Literal(HirLiteral::String(String::new()))),
                    HirType::Bool => Some(HirExpr::Literal(HirLiteral::Bool(false))),
                    HirType::Int
                    | HirType::I64
                    | HirType::I32
                    | HirType::I16
                    | HirType::I8
                    | HirType::U64
                    | HirType::U32
                    | HirType::U16
                    | HirType::U8 => Some(HirExpr::Literal(HirLiteral::Int(0))),
                    HirType::Float | HirType::F64 | HirType::F32 => {
                        Some(HirExpr::Literal(HirLiteral::Float(0.0)))
                    }
                    _ => None,
                };
                if let Some(expr) = default_expr {
                    let val = lower_expr(lir, func, ctx, &expr)?;
                    if let Some(int) = declared {
                        ctx.int_vars.insert(name.clone(), int);
                    }
                    let converted_val = apply_type_conversion(func, ctx, val, hir_type)?;
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::StoreVar(name.clone(), converted_val),
                    );
                    func.set_var(name.clone(), converted_val);
                    if ctx.drop_kinds.contains_key(name) {
                        track_drop_var(ctx, name);
                    }
                    if let Some(value_type) = ctx.value_types.get(&converted_val) {
                        ctx.var_types.insert(name.clone(), *value_type);
                    }
                }
            }
            emit_drops_for_location(func, ctx, drop_plan, loc);
            Ok(())
        }

        HirStmt::LetTuple { names, init, .. } => {
            if let Some(init_expr) = init {
                let tuple_val = lower_expr(lir, func, ctx, init_expr)?;

                // Extract each element from the tuple by index
                for (i, name) in names.iter().enumerate() {
                    let idx_val = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(idx_val, i as i64));

                    let elem_val = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            elem_val,
                            "get_index".to_string(),
                            vec![tuple_val, idx_val],
                        ),
                    );

                    func.push_to_block(
                        ctx.current_block,
                        LirInst::StoreVar(name.clone(), elem_val),
                    );
                    func.set_var(name.clone(), elem_val);
                }
            }
            emit_drops_for_location(func, ctx, drop_plan, loc);
            Ok(())
        }

        HirStmt::Assign {
            target,
            value,
            is_move,
        } => {
            if *is_move {
                if let HirExpr::LoadVar(src) = value {
                    untrack_drop_var(ctx, src);
                }
            }
            match target {
                HirExpr::LoadVar(name) => {
                    let mut val = lower_expr(lir, func, ctx, value)?;
                    check_store(lir, func, ctx, name, val)?;
                    // A float variable holds no integers.
                    if matches!(ctx.var_types.get(name), Some(LirType::F64 | LirType::F32))
                        && (super::checked_int::is_int(ctx, val) || ctx.big_values.contains(&val))
                    {
                        let number = func.alloc_value();
                        func.push_to_block(ctx.current_block, LirInst::I64ToF64(number, val));
                        ctx.value_types.insert(number, LirType::F64);
                        val = number;
                    }
                    if let Some(elem) = ctx.ptr_elem_sizes.get(&val).copied() {
                        ctx.var_ptr_elem_sizes.insert(name.clone(), elem);
                    }
                    if ctx.boxed_vars.contains(name) {
                        let cell = func.alloc_value();
                        func.push_to_block(ctx.current_block, LirInst::LoadVar(cell, name.clone()));
                        if !ctx.arc_cell_store(func, name, value, cell, val)? {
                            let zero = func.alloc_value();
                            func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
                            let updated = func.alloc_value();
                            func.push_to_block(
                                ctx.current_block,
                                LirInst::CallBuiltin(
                                    updated,
                                    "set_index".to_string(),
                                    vec![cell, zero, val],
                                ),
                            );
                            // Keep the same cell binding; mutation is in-place.
                            let _ = updated;
                        }
                    } else {
                        let stored_val =
                            if matches!(ctx.drop_kinds.get(name), Some(DropLoweringKind::Shared)) {
                                let cloned = func.alloc_value();
                                func.push_to_block(
                                    ctx.current_block,
                                    LirInst::ArcClone(cloned, val),
                                );
                                ctx.value_types.insert(cloned, LirType::Ptr);
                                let old_val = func.alloc_value();
                                func.push_to_block(
                                    ctx.current_block,
                                    LirInst::LoadVar(old_val, name.clone()),
                                );
                                func.push_to_block(ctx.current_block, LirInst::ArcDrop(old_val));
                                cloned
                            } else {
                                val
                            };
                        let previous = if matches!(value, HirExpr::NewInstance(..))
                            && matches!(ctx.drop_kinds.get(name), Some(DropLoweringKind::Owned))
                            && !ctx.kept_locals.contains(name)
                            && !lir.globals.contains_key(name)
                        {
                            let old = func.alloc_value();
                            func.push_to_block(
                                ctx.current_block,
                                LirInst::LoadVar(old, name.clone()),
                            );
                            Some(old)
                        } else {
                            None
                        };
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::StoreVar(name.clone(), stored_val),
                        );
                        if let Some(old) = previous {
                            let unused = func.alloc_value();
                            func.push_to_block(
                                ctx.current_block,
                                LirInst::CallBuiltin(
                                    unused,
                                    "aot_release_instance".into(),
                                    vec![old],
                                ),
                            );
                        }
                        if func.var_map.contains_key(name) || !lir.globals.contains_key(name) {
                            func.set_var(name.clone(), stored_val);
                        }
                        // An unannotated variable takes the type of the value
                        // it holds now. Keeping the first literal's width made
                        // `sizeof` stay 1 after `loose = 300`.
                        if !ctx.int_vars.contains_key(name)
                            && let Some(value_type) = ctx.value_types.get(&stored_val)
                        {
                            ctx.var_types.insert(name.clone(), *value_type);
                        }
                    }
                }
                HirExpr::Deref(pointer) => {
                    let ptr_val = lower_expr(lir, func, ctx, pointer)?;
                    let val = lower_expr(lir, func, ctx, value)?;
                    let zero = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
                    func.push_to_block(ctx.current_block, LirInst::PtrStore(ptr_val, val, zero));
                    insert_exception_check(lir, func, ctx)?;
                }
                HirExpr::Index(obj, idx) => {
                    let val = lower_expr(lir, func, ctx, value)?;
                    let idx_val = lower_expr(lir, func, ctx, idx)?;
                    let mut root = obj.as_ref();
                    let mut indices = Vec::new();
                    while let HirExpr::Index(parent, index) = root {
                        indices.push(index.as_ref());
                        root = parent.as_ref();
                    }
                    let mut obj_val = lower_expr(lir, func, ctx, root)?;
                    let mut parents = Vec::new();
                    for index in indices.into_iter().rev() {
                        let index_val = lower_expr(lir, func, ctx, index)?;
                        let child = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(
                                child,
                                "get_index".to_string(),
                                vec![obj_val, index_val],
                            ),
                        );
                        insert_exception_check(lir, func, ctx)?;
                        parents.push((obj_val, index_val));
                        obj_val = child;
                    }
                    let mut updated_obj = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            updated_obj,
                            "set_index".to_string(),
                            vec![obj_val, idx_val, val],
                        ),
                    );
                    // The container has either retained the new instance
                    // or rejected the write. Both paths give up the temporary.
                    if matches!(value, HirExpr::NewInstance(..)) {
                        let unused = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(unused, "aot_release_instance".into(), vec![val]),
                        );
                    }
                    insert_exception_check(lir, func, ctx)?;
                    // Index reads return value copies, so rebuild every parent
                    // with the updated child before rebinding the root.
                    for (parent, index) in parents.into_iter().rev() {
                        let updated_parent = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(
                                updated_parent,
                                "set_index".to_string(),
                                vec![parent, index, updated_obj],
                            ),
                        );
                        insert_exception_check(lir, func, ctx)?;
                        // get_index made a copy. The rebuilt parent now
                        // owns its contents, so retire the intermediate handle.
                        let unused = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(
                                unused,
                                "aot_release_handle".into(),
                                vec![updated_obj],
                            ),
                        );
                        updated_obj = updated_parent;
                    }
                    if let HirExpr::LoadVar(name) = root {
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::StoreVar(name.clone(), updated_obj),
                        );
                        if func.var_map.contains_key(name) || !lir.globals.contains_key(name) {
                            func.set_var(name.clone(), updated_obj);
                        }
                    } else if let HirExpr::MemberAccess(parent_expr, field_name) = root {
                        let parent_val = lower_expr(lir, func, ctx, parent_expr)?;
                        let key_val = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::ConstString(key_val, field_name.clone()),
                        );
                        let set_res = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(
                                set_res,
                                "set_field".to_string(),
                                vec![parent_val, key_val, updated_obj],
                            ),
                        );
                        write_back_nested(lir, func, ctx, parent_expr, set_res)?;
                    }
                }
                HirExpr::MemberAccess(obj, field) => {
                    let val = lower_expr(lir, func, ctx, value)?;
                    let field_val = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::ConstString(field_val, field.clone()),
                    );
                    // `set_field` returns a new object handle (runtime remove+store).
                    // Rebind LoadVar targets and `this` so subsequent loads see the update.
                    let rebind_name: Option<String> = match obj.as_ref() {
                        HirExpr::LoadVar(name) => Some(name.clone()),
                        HirExpr::This => Some("this".to_string()),
                        _ => None,
                    };
                    let obj_val = lower_expr(lir, func, ctx, obj)?;
                    let updated_obj = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            updated_obj,
                            "set_field".to_string(),
                            vec![obj_val, field_val, val],
                        ),
                    );
                    if let Some(name) = rebind_name {
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::StoreVar(name.clone(), updated_obj),
                        );
                        if func.var_map.contains_key(&name) || !lir.globals.contains_key(&name) {
                            func.set_var(name, updated_obj);
                        }
                    } else {
                        write_back_nested(lir, func, ctx, obj, updated_obj)?;
                    }
                    if lir.narrow_fields.owners(field).is_some() {
                        insert_exception_check(lir, func, ctx)?;
                    }
                }
                _ => {
                    let val = lower_expr(lir, func, ctx, value)?;
                    let _ = val;
                }
            }
            emit_drops_for_location(func, ctx, drop_plan, loc);
            Ok(())
        }

        HirStmt::Expr(expr) => {
            let _ = lower_expr(lir, func, ctx, expr)?;
            emit_drops_for_location(func, ctx, drop_plan, loc);
            Ok(())
        }

        HirStmt::Return(expr) => {
            let skip_var = match expr.as_ref() {
                Some(HirExpr::LoadVar(name)) => Some(name.as_str()),
                _ => None,
            };
            let ret_val = expr
                .as_ref()
                .map(|e| lower_expr(lir, func, ctx, e))
                .transpose()?;
            if let Some(value) = ret_val {
                check_fits(lir, func, ctx, value, func.ret_type)?;
            }
            // Evaluate the return expression while its inputs are still live.
            emit_all_defers(lir, func, ctx, loc, drop_plan)?;
            // A literal loop's hidden array is also live on an early return.
            // Release it before the loop variable, which may still own an item.
            for owner in ctx
                .drop_scopes
                .iter()
                .flat_map(|scope| scope.iter())
                .filter(|name| name.starts_with("iter_owner$"))
                .rev()
            {
                let value = func.alloc_value();
                let unused = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::LoadVar(value, owner.clone()));
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(unused, "aot_release_handle".into(), vec![value]),
                );
            }
            emit_drops_for_location_except(func, ctx, drop_plan, loc, skip_var);
            func.push_to_block(ctx.current_block, LirInst::Return(ret_val));
            Ok(())
        }

        HirStmt::If {
            cond,
            then_branch,
            else_branch,
        } => {
            let cond_val = lower_expr(lir, func, ctx, cond)?;

            let then_block = func.create_block("then".to_string());
            let else_block = func.create_block("else".to_string());
            let merge_block = func.create_block("merge".to_string());

            func.push_to_block(
                ctx.current_block,
                LirInst::JumpIf(cond_val, then_block, else_block),
            );

            // Lower then branch — each branch is its own defer scope
            ctx.current_block = then_block;
            let then_loc = format!("{loc}.then");
            push_defer_scope(ctx);
            lower_stmt(lir, func, ctx, then_branch, &then_loc, drop_plan)?;
            if !is_block_terminated(func, ctx.current_block) {
                emit_scope_defers(lir, func, ctx, &then_loc, drop_plan)?;
                emit_drops_for_location(func, ctx, drop_plan, &format!("{then_loc}.exit"));
                func.push_to_block(ctx.current_block, LirInst::Jump(merge_block));
            } else {
                // Block terminated (e.g. by break/return) — pop the scope to keep stack balanced
                pop_defer_scope(ctx);
            }

            // Lower else branch — its own defer scope
            ctx.current_block = else_block;
            if let Some(else_stmt) = else_branch {
                let else_loc = format!("{loc}.else");
                push_defer_scope(ctx);
                lower_stmt(lir, func, ctx, else_stmt, &else_loc, drop_plan)?;
                if !is_block_terminated(func, ctx.current_block) {
                    emit_scope_defers(lir, func, ctx, &else_loc, drop_plan)?;
                    emit_drops_for_location(func, ctx, drop_plan, &format!("{else_loc}.exit"));
                } else {
                    pop_defer_scope(ctx);
                }
            }
            if !is_block_terminated(func, ctx.current_block) {
                func.push_to_block(ctx.current_block, LirInst::Jump(merge_block));
            }

            ctx.current_block = merge_block;
            Ok(())
        }

        HirStmt::While { cond, body } => {
            // OPTIMIZATION: Constant false while loop (eliminated)
            if let HirExpr::Literal(HirLiteral::Bool(false)) = cond {
                return Ok(());
            }

            let cond_block = func.create_block("while_cond".to_string());
            let body_block = func.create_block("while_body".to_string());
            let exit_block = func.create_block("while_exit".to_string());

            if let HirExpr::Literal(HirLiteral::Bool(true)) = cond {
                func.push_to_block(ctx.current_block, LirInst::Jump(body_block));

                let saved_loop = ctx.loop_exit;
                let saved_loop_cond = ctx.loop_cond;
                ctx.loop_exit = Some(exit_block);
                ctx.loop_cond = Some(body_block);
                let saved_loop_defer_depth = ctx.defer_scopes.len();
                ctx.loop_defer_depths.push(saved_loop_defer_depth);
                ctx.current_block = body_block;
                let loop_loc = format!("{loc}.loop");
                lower_stmt(lir, func, ctx, body, &loop_loc, drop_plan)?;
                if !is_block_terminated(func, ctx.current_block) {
                    emit_drops_for_location(func, ctx, drop_plan, loc);
                    func.push_to_block(ctx.current_block, LirInst::Jump(body_block));
                }
                ctx.loop_exit = saved_loop;
                ctx.loop_cond = saved_loop_cond;
                ctx.loop_defer_depths.pop();

                ctx.current_block = exit_block;
                return Ok(());
            }

            func.push_to_block(ctx.current_block, LirInst::Jump(cond_block));

            ctx.current_block = cond_block;
            let cond_val = lower_expr(lir, func, ctx, cond)?;
            func.push_to_block(
                ctx.current_block,
                LirInst::JumpIf(cond_val, body_block, exit_block),
            );

            let saved_loop = ctx.loop_exit;
            let saved_loop_cond = ctx.loop_cond;
            ctx.loop_exit = Some(exit_block);
            ctx.loop_cond = Some(cond_block);
            // Record the defer scope depth at loop body entry for break/continue unwinding
            let saved_loop_defer_depth = ctx.defer_scopes.len();
            ctx.loop_defer_depths.push(saved_loop_defer_depth);
            ctx.current_block = body_block;
            let loop_loc = format!("{loc}.loop");
            lower_stmt(lir, func, ctx, body, &loop_loc, drop_plan)?;
            if !is_block_terminated(func, ctx.current_block) {
                emit_drops_for_location(func, ctx, drop_plan, loc);
                func.push_to_block(ctx.current_block, LirInst::Jump(cond_block));
            }
            ctx.loop_exit = saved_loop;
            ctx.loop_cond = saved_loop_cond;
            ctx.loop_defer_depths.pop();

            ctx.current_block = exit_block;
            Ok(())
        }

        HirStmt::ForIn { var, iter, body } => {
            // OPTIMIZATION: Detect range-based for loops and compile without array materialization
            // Pattern: for(i in start..end) or for(i in start...end)
            let var_is_float = matches!(ctx.var_types.get(var), Some(LirType::F64 | LirType::F32))
                || lir.float_globals.contains(var);
            let integer_bounds = matches!(
                iter,
                HirExpr::Range(start, end, _)
                    if extract_hir_int(start).is_some() && extract_hir_int(end).is_some()
            );
            if let HirExpr::Range(start, end, inclusive) = iter
                && (!var_is_float || integer_bounds)
            {
                // Check if bounds are compile-time constants
                if !var_is_float
                    && let (Some(start_i), Some(end_i)) =
                        (extract_hir_int(start), extract_hir_int(end))
                {
                    let count = end_i
                        .saturating_sub(start_i)
                        .saturating_add(i64::from(*inclusive));
                    if count <= 0 {
                        // Zero iterations, dead loop elimination
                        return Ok(());
                    }
                    // Copies of the body have no loop to `continue` or `break`.
                    if count <= 8
                        && !crate::backends::native::scalar_structs::leaves_iteration(body)
                    {
                        let start_val =
                            super::expressions::lower_range_bound(lir, func, ctx, start)?;
                        let is_float = matches!(
                            ctx.value_types.get(&start_val),
                            Some(LirType::F64 | LirType::F32)
                        );
                        // Small fixed loop: fully unroll directly into current block
                        for idx in 0..count {
                            let curr_i = start_i + idx;
                            let val_inst = func.alloc_value();
                            if is_float {
                                func.push_to_block(
                                    ctx.current_block,
                                    LirInst::ConstF64(val_inst, curr_i as f64),
                                );
                                ctx.value_types.insert(val_inst, LirType::F64);
                                ctx.var_types.insert(var.clone(), LirType::F64);
                            } else {
                                func.push_to_block(
                                    ctx.current_block,
                                    LirInst::ConstI64(val_inst, curr_i),
                                );
                                ctx.value_types.insert(val_inst, LirType::I64);
                                ctx.var_types.insert(var.clone(), LirType::I64);
                            }
                            func.push_to_block(
                                ctx.current_block,
                                LirInst::StoreVar(var.clone(), val_inst),
                            );
                            func.set_var(var.clone(), val_inst);
                            // The drop planner visits the original body once.
                            // Each copy executes that same lexical cleanup.
                            let unroll_loc = format!("{loc}.loop");
                            lower_stmt(lir, func, ctx, body, &unroll_loc, drop_plan)?;
                            if is_block_terminated(func, ctx.current_block) {
                                break;
                            }
                        }
                        return Ok(());
                    }
                }

                // ULTRA FAST PATH: Detect accumulator & summation patterns (e.g. sum = sum + i, count = count + 1)
                if !var_is_float && let HirStmt::Block(stmts) = &**body {
                    if stmts.len() == 1 {
                        let assign_opt: Option<(&String, &HirExpr)> = match &stmts[0] {
                            HirStmt::Assign {
                                target: HirExpr::LoadVar(target_name),
                                value,
                                ..
                            } => Some((target_name, value)),
                            HirStmt::Expr(HirExpr::StoreVar(target_name, value)) => {
                                Some((target_name, value.as_ref()))
                            }
                            _ => None,
                        };
                        if let Some((target_name, rhs)) = assign_opt {
                            if let HirExpr::BinaryOp(lhs_bin, op, rhs_bin) = rhs {
                                if let HirExpr::LoadVar(lhs_name) = lhs_bin.as_ref() {
                                    if lhs_name == target_name {
                                        let is_add = *op == BinOp::Add;
                                        let is_sub = *op == BinOp::Sub;

                                        let is_float_target = matches!(
                                            ctx.var_types.get(target_name),
                                            Some(LirType::F64 | LirType::F32)
                                        );
                                        // A sum of floats rounds at every step, so it
                                        // has no closed form.
                                        // An overflow leaves the partial sum behind, so
                                        // nothing may be able to read it afterwards.
                                        let sum_is_private = ctx.try_defer_depths.is_empty()
                                            && !ctx.boxed_vars.contains(target_name)
                                            && !lir.globals.contains_key(target_name);
                                        if (is_add || is_sub) && !is_float_target && sum_is_private
                                        {
                                            let sum_type = ctx
                                                .int_vars
                                                .get(target_name)
                                                .copied()
                                                .unwrap_or(LirType::I64);
                                            let final_op = if is_add {
                                                CheckedOp::Add
                                            } else {
                                                CheckedOp::Sub
                                            };
                                            // Case 1: Accumulator with constant: target = target +/- K
                                            if let Some(lit_num) = extract_hir_int(rhs_bin.as_ref())
                                            {
                                                let raw_start =
                                                    super::expressions::lower_range_bound(
                                                        lir, func, ctx, start,
                                                    )?;
                                                let raw_end =
                                                    super::expressions::lower_range_bound(
                                                        lir, func, ctx, end,
                                                    )?;
                                                let start_val =
                                                    ensure_i64_val(func, ctx, raw_start);
                                                let end_val = ensure_i64_val(func, ctx, raw_end);

                                                let target_val = func.alloc_value();
                                                func.push_to_block(
                                                    ctx.current_block,
                                                    LirInst::LoadVar(
                                                        target_val,
                                                        target_name.clone(),
                                                    ),
                                                );
                                                ctx.value_types.insert(target_val, LirType::I64);

                                                let diff_val = func.alloc_value();
                                                func.push_to_block(
                                                    ctx.current_block,
                                                    LirInst::SubI64(diff_val, end_val, start_val),
                                                );
                                                ctx.value_types.insert(diff_val, LirType::I64);

                                                let mut count_val = diff_val;
                                                if *inclusive {
                                                    let one_val = func.alloc_value();
                                                    func.push_to_block(
                                                        ctx.current_block,
                                                        LirInst::ConstI64(one_val, 1),
                                                    );
                                                    ctx.value_types.insert(one_val, LirType::I64);
                                                    let inc_val = func.alloc_value();
                                                    func.push_to_block(
                                                        ctx.current_block,
                                                        LirInst::AddI64(inc_val, diff_val, one_val),
                                                    );
                                                    ctx.value_types.insert(inc_val, LirType::I64);
                                                    count_val = inc_val;
                                                }

                                                let count_val =
                                                    nonnegative_range_count(func, ctx, count_val);
                                                let scale_val = if lit_num == 1 {
                                                    count_val
                                                } else {
                                                    let lit_val = func.alloc_value();
                                                    func.push_to_block(
                                                        ctx.current_block,
                                                        LirInst::ConstI64(lit_val, lit_num),
                                                    );
                                                    ctx.value_types.insert(lit_val, LirType::I64);
                                                    let scaled = emit_checked(
                                                        lir,
                                                        func,
                                                        ctx,
                                                        CheckedOp::Mul,
                                                        count_val,
                                                        lit_val,
                                                        LirType::I64,
                                                    )?;
                                                    ctx.value_types.insert(scaled, LirType::I64);
                                                    scaled
                                                };

                                                let final_val = emit_checked(
                                                    lir, func, ctx, final_op, target_val,
                                                    scale_val, sum_type,
                                                )?;
                                                ctx.value_types.insert(final_val, LirType::I64);
                                                func.push_to_block(
                                                    ctx.current_block,
                                                    LirInst::StoreVar(
                                                        target_name.clone(),
                                                        final_val,
                                                    ),
                                                );
                                                func.set_var(target_name.clone(), final_val);
                                                return Ok(());
                                            }

                                            // Case 2: Summation of induction variable: target = target +/- var (or var * scale)
                                            let (is_var_term, scale_k) = match rhs_bin.as_ref() {
                                                HirExpr::LoadVar(vname) if vname == var => {
                                                    (true, 1i64)
                                                }
                                                HirExpr::BinaryOp(v1, BinOp::Mul, v2) => {
                                                    if let (HirExpr::LoadVar(vname), Some(k)) =
                                                        (v1.as_ref(), extract_hir_int(v2.as_ref()))
                                                    {
                                                        if vname == var {
                                                            (true, k)
                                                        } else {
                                                            (false, 1)
                                                        }
                                                    } else if let (
                                                        Some(k),
                                                        HirExpr::LoadVar(vname),
                                                    ) =
                                                        (extract_hir_int(v1.as_ref()), v2.as_ref())
                                                    {
                                                        if vname == var {
                                                            (true, k)
                                                        } else {
                                                            (false, 1)
                                                        }
                                                    } else {
                                                        (false, 1)
                                                    }
                                                }
                                                _ => (false, 1),
                                            };

                                            // With a negative start the running sum can
                                            // leave the type although the total fits. With
                                            // a large one, twice the start does not fit.
                                            let monotonic = extract_hir_int(start)
                                                .is_some_and(|n| (0..=1 << 61).contains(&n));
                                            if is_var_term && monotonic {
                                                // Formula for sum of range: N * (2*start + N - 1) / 2
                                                let raw_start =
                                                    super::expressions::lower_range_bound(
                                                        lir, func, ctx, start,
                                                    )?;
                                                let raw_end =
                                                    super::expressions::lower_range_bound(
                                                        lir, func, ctx, end,
                                                    )?;
                                                let start_val =
                                                    ensure_i64_val(func, ctx, raw_start);
                                                let end_val = ensure_i64_val(func, ctx, raw_end);

                                                let target_val = func.alloc_value();
                                                func.push_to_block(
                                                    ctx.current_block,
                                                    LirInst::LoadVar(
                                                        target_val,
                                                        target_name.clone(),
                                                    ),
                                                );
                                                ctx.value_types.insert(target_val, LirType::I64);

                                                let diff_val = func.alloc_value();
                                                func.push_to_block(
                                                    ctx.current_block,
                                                    LirInst::SubI64(diff_val, end_val, start_val),
                                                );
                                                ctx.value_types.insert(diff_val, LirType::I64);

                                                let mut n_val = diff_val;
                                                if *inclusive {
                                                    let one_val = func.alloc_value();
                                                    func.push_to_block(
                                                        ctx.current_block,
                                                        LirInst::ConstI64(one_val, 1),
                                                    );
                                                    ctx.value_types.insert(one_val, LirType::I64);
                                                    let inc_n = func.alloc_value();
                                                    func.push_to_block(
                                                        ctx.current_block,
                                                        LirInst::AddI64(inc_n, diff_val, one_val),
                                                    );
                                                    ctx.value_types.insert(inc_n, LirType::I64);
                                                    n_val = inc_n;
                                                }

                                                let n_val =
                                                    nonnegative_range_count(func, ctx, n_val);

                                                // 2 * start
                                                let two_val = func.alloc_value();
                                                func.push_to_block(
                                                    ctx.current_block,
                                                    LirInst::ConstI64(two_val, 2),
                                                );
                                                ctx.value_types.insert(two_val, LirType::I64);
                                                let two_start = func.alloc_value();
                                                func.push_to_block(
                                                    ctx.current_block,
                                                    LirInst::MulI64(two_start, start_val, two_val),
                                                );
                                                ctx.value_types.insert(two_start, LirType::I64);

                                                // N - 1
                                                let one_val = func.alloc_value();
                                                func.push_to_block(
                                                    ctx.current_block,
                                                    LirInst::ConstI64(one_val, 1),
                                                );
                                                ctx.value_types.insert(one_val, LirType::I64);
                                                let n_minus_1 = func.alloc_value();
                                                func.push_to_block(
                                                    ctx.current_block,
                                                    LirInst::SubI64(n_minus_1, n_val, one_val),
                                                );
                                                ctx.value_types.insert(n_minus_1, LirType::I64);

                                                // (2 * start + N - 1)
                                                let inner_term = func.alloc_value();
                                                func.push_to_block(
                                                    ctx.current_block,
                                                    LirInst::AddI64(
                                                        inner_term, two_start, n_minus_1,
                                                    ),
                                                );
                                                ctx.value_types.insert(inner_term, LirType::I64);

                                                // (N * inner_term) / 2 without an
                                                // intermediate that is larger than the
                                                // sum. One of the factors is even.
                                                let mut int_op = |inst: fn(
                                                    ValueId,
                                                    ValueId,
                                                    ValueId,
                                                )
                                                    -> LirInst,
                                                                  a: ValueId,
                                                                  b: ValueId| {
                                                    let result = func.alloc_value();
                                                    func.push_to_block(
                                                        ctx.current_block,
                                                        inst(result, a, b),
                                                    );
                                                    ctx.value_types.insert(result, LirType::I64);
                                                    result
                                                };
                                                let half_n =
                                                    int_op(LirInst::DivI64, n_val, two_val);
                                                let odd = int_op(LirInst::ModI64, n_val, two_val);
                                                let half_inner =
                                                    int_op(LirInst::DivI64, inner_term, two_val);
                                                let last = int_op(LirInst::MulI64, odd, half_inner);
                                                let pairs = emit_checked(
                                                    lir,
                                                    func,
                                                    ctx,
                                                    CheckedOp::Mul,
                                                    half_n,
                                                    inner_term,
                                                    LirType::I64,
                                                )?;
                                                let sum_i = emit_checked(
                                                    lir,
                                                    func,
                                                    ctx,
                                                    CheckedOp::Add,
                                                    pairs,
                                                    last,
                                                    LirType::I64,
                                                )?;
                                                ctx.value_types.insert(sum_i, LirType::I64);

                                                // Multiply by scale_k if scaled
                                                let scaled_sum = if scale_k == 1 {
                                                    sum_i
                                                } else {
                                                    let k_val = func.alloc_value();
                                                    func.push_to_block(
                                                        ctx.current_block,
                                                        LirInst::ConstI64(k_val, scale_k),
                                                    );
                                                    ctx.value_types.insert(k_val, LirType::I64);
                                                    let scaled = emit_checked(
                                                        lir,
                                                        func,
                                                        ctx,
                                                        CheckedOp::Mul,
                                                        sum_i,
                                                        k_val,
                                                        LirType::I64,
                                                    )?;
                                                    ctx.value_types.insert(scaled, LirType::I64);
                                                    scaled
                                                };

                                                let final_val = emit_checked(
                                                    lir, func, ctx, final_op, target_val,
                                                    scaled_sum, sum_type,
                                                )?;
                                                ctx.value_types.insert(final_val, LirType::I64);
                                                func.push_to_block(
                                                    ctx.current_block,
                                                    LirInst::StoreVar(
                                                        target_name.clone(),
                                                        final_val,
                                                    ),
                                                );
                                                func.set_var(target_name.clone(), final_val);
                                                return Ok(());
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                // Optimized path: direct integer loop (no array creation)
                let saved_float = if var_is_float {
                    Some(lower_expr(lir, func, ctx, &HirExpr::LoadVar(var.clone()))?)
                } else {
                    None
                };
                let ran_var = format!("__adesh_range_ran_{var}");
                if var_is_float {
                    let zero = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
                    ctx.value_types.insert(zero, LirType::I64);
                    func.push_to_block(ctx.current_block, LirInst::StoreVar(ran_var.clone(), zero));
                }
                let raw_start = super::expressions::lower_range_bound(lir, func, ctx, start)?;
                let raw_end = super::expressions::lower_range_bound(lir, func, ctx, end)?;
                let start_val = ensure_i64_val(func, ctx, raw_start);
                let end_val = ensure_i64_val(func, ctx, raw_end);

                let cond_block = func.create_block("range_cond".to_string());
                let body_block = func.create_block("range_body".to_string());
                let exit_block = func.create_block("range_exit".to_string());
                let increment_block = func.create_block("range_increment".to_string());

                // Initialize loop variable to start value
                func.push_to_block(ctx.current_block, LirInst::StoreVar(var.clone(), start_val));
                func.set_var(var.clone(), start_val);
                ctx.var_types.insert(var.clone(), LirType::I64);
                func.push_to_block(ctx.current_block, LirInst::Jump(cond_block));

                // Condition: check if var < end (or <= end if inclusive)
                ctx.current_block = cond_block;
                let loop_var_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::LoadVar(loop_var_val, var.clone()),
                );
                ctx.value_types.insert(loop_var_val, LirType::I64);
                let cond_val = func.alloc_value();
                if *inclusive {
                    // var <= end
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CmpLeI64(cond_val, loop_var_val, end_val),
                    );
                } else {
                    // var < end
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CmpLtI64(cond_val, loop_var_val, end_val),
                    );
                }
                ctx.value_types.insert(cond_val, LirType::Bool);
                func.push_to_block(
                    ctx.current_block,
                    LirInst::JumpIf(cond_val, body_block, exit_block),
                );

                // Body block
                ctx.current_block = body_block;
                if var_is_float {
                    let one = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(one, 1));
                    ctx.value_types.insert(one, LirType::I64);
                    func.push_to_block(ctx.current_block, LirInst::StoreVar(ran_var.clone(), one));
                }
                let saved_loop = ctx.loop_exit;
                let saved_loop_cond = ctx.loop_cond;
                let saved_loop_idx_var = ctx.loop_idx_var.clone();
                let saved_loop_cond_block = ctx.loop_cond_block;
                ctx.loop_exit = Some(exit_block);
                ctx.loop_cond = Some(increment_block);
                ctx.loop_idx_var = Some(var.clone());
                ctx.loop_cond_block = Some(cond_block);
                let saved_loop_defer_depth = ctx.defer_scopes.len();
                ctx.loop_defer_depths.push(saved_loop_defer_depth);
                let body_loc = format!("{loc}.loop");
                lower_stmt(lir, func, ctx, body, &body_loc, drop_plan)?;
                if !is_block_terminated(func, ctx.current_block) {
                    emit_drops_for_location(func, ctx, drop_plan, loc);
                    func.push_to_block(ctx.current_block, LirInst::Jump(increment_block));
                }
                ctx.loop_exit = saved_loop;
                ctx.loop_cond = saved_loop_cond;
                ctx.loop_idx_var = saved_loop_idx_var;
                ctx.loop_cond_block = saved_loop_cond_block;
                ctx.loop_defer_depths.pop();

                // Increment block: var = var + 1, then jump to cond_block
                ctx.current_block = increment_block;
                let current_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::LoadVar(current_val, var.clone()),
                );
                ctx.value_types.insert(current_val, LirType::I64);
                let one_val = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::ConstI64(one_val, 1));
                ctx.value_types.insert(one_val, LirType::I64);
                let next_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::AddI64(next_val, current_val, one_val),
                );
                ctx.value_types.insert(next_val, LirType::I64);
                func.push_to_block(ctx.current_block, LirInst::StoreVar(var.clone(), next_val));
                func.set_var(var.clone(), next_val);

                func.push_to_block(ctx.current_block, LirInst::Jump(cond_block));

                ctx.current_block = exit_block;
                if let Some(saved) = saved_float {
                    let ran = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::LoadVar(ran, ran_var.clone()));
                    ctx.value_types.insert(ran, LirType::I64);
                    let as_float = func.create_block("range_float".to_string());
                    let keep = func.create_block("range_keep_float".to_string());
                    let done = func.create_block("range_float_done".to_string());
                    func.push_to_block(ctx.current_block, LirInst::JumpIf(ran, as_float, keep));

                    ctx.current_block = as_float;
                    let index = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::LoadVar(index, var.clone()));
                    ctx.value_types.insert(index, LirType::I64);
                    let converted = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::I64ToF64(converted, index));
                    ctx.value_types.insert(converted, LirType::F64);
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::StoreVar(var.clone(), converted),
                    );
                    func.set_var(var.clone(), converted);
                    ctx.var_types.insert(var.clone(), LirType::F64);
                    func.push_to_block(ctx.current_block, LirInst::Jump(done));

                    ctx.current_block = keep;
                    func.push_to_block(ctx.current_block, LirInst::StoreVar(var.clone(), saved));
                    func.set_var(var.clone(), saved);
                    ctx.var_types.insert(var.clone(), LirType::F64);
                    func.push_to_block(ctx.current_block, LirInst::Jump(done));

                    ctx.current_block = done;
                }
                Ok(())
            } else {
                // Standard path: iterate over array/collection
                let raw_iter_val = lower_expr(lir, func, ctx, iter)?;
                let literal = matches!(iter, HirExpr::ArrayLiteral(_));
                let iter_val = if literal {
                    // An array already contains its iteration items.
                    raw_iter_val
                } else {
                    let items = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(items, "__iter_items".into(), vec![raw_iter_val]),
                    );
                    items
                };
                let owner = format!("iter_owner${}", func.blocks.len());
                if literal {
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::StoreVar(owner.clone(), iter_val),
                    );
                    func.set_var(owner.clone(), iter_val);
                    ctx.drop_kinds
                        .insert(owner.clone(), DropLoweringKind::Owned);
                    track_drop_var(ctx, &owner);
                }
                let own_item = literal
                    && !ctx.kept_locals.contains(var)
                    && !ctx.boxed_vars.contains(var)
                    && func.get_var(var).is_none()
                    && matches!(iter, HirExpr::ArrayLiteral(items) if !items.is_empty() && items.iter().all(|v| matches!(v,HirExpr::NewInstance(..))));
                if own_item {
                    let zero = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
                    func.push_to_block(ctx.current_block, LirInst::StoreVar(var.clone(), zero));
                    func.set_var(var.clone(), zero);
                    ctx.drop_kinds
                        .insert(var.clone(), DropLoweringKind::Mixed("aot_release_instance"));
                    track_drop_var(ctx, var);
                }
                ctx.value_types.insert(iter_val, LirType::Ptr);

                let cond_block = func.create_block("forin_cond".to_string());
                let body_block = func.create_block("forin_body".to_string());
                let exit_block = func.create_block("forin_exit".to_string());
                let increment_block = func.create_block("forin_increment".to_string());

                // Use a synthetic variable name for the loop index
                let idx_var = format!("__forin_idx_{}", func.blocks.len());

                let idx_init = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::ConstI64(idx_init, 0));
                func.push_to_block(
                    ctx.current_block,
                    LirInst::StoreVar(idx_var.clone(), idx_init),
                );

                let len_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(len_val, "length".to_string(), vec![iter_val]),
                );

                func.push_to_block(ctx.current_block, LirInst::Jump(cond_block));

                // Condition block: load idx, compare with len
                ctx.current_block = cond_block;
                let idx_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::LoadVar(idx_val, idx_var.clone()),
                );
                let cond_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CmpLtI64(cond_val, idx_val, len_val),
                );
                func.push_to_block(
                    ctx.current_block,
                    LirInst::JumpIf(cond_val, body_block, exit_block),
                );

                // Body block
                ctx.current_block = body_block;
                let idx_for_elem = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::LoadVar(idx_for_elem, idx_var.clone()),
                );
                let elem_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(
                        elem_val,
                        "get_index".to_string(),
                        vec![iter_val, idx_for_elem],
                    ),
                );
                if own_item {
                    let old = func.alloc_value();
                    let unused = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::LoadVar(old, var.clone()));
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(unused, "aot_release_instance".into(), vec![old]),
                    );
                }
                func.push_to_block(ctx.current_block, LirInst::StoreVar(var.clone(), elem_val));
                ctx.loop_vars.insert(var.clone());

                let saved_loop = ctx.loop_exit;
                let saved_loop_cond = ctx.loop_cond;
                let saved_loop_idx_var = ctx.loop_idx_var.clone();
                let saved_loop_cond_block = ctx.loop_cond_block;
                ctx.loop_exit = Some(exit_block);
                ctx.loop_cond = Some(increment_block);
                ctx.loop_idx_var = Some(idx_var.clone());
                ctx.loop_cond_block = Some(cond_block);
                let saved_loop_defer_depth = ctx.defer_scopes.len();
                ctx.loop_defer_depths.push(saved_loop_defer_depth);
                let body_loc = format!("{loc}.loop");
                lower_stmt(lir, func, ctx, body, &body_loc, drop_plan)?;
                if !is_block_terminated(func, ctx.current_block) {
                    emit_drops_for_location(func, ctx, drop_plan, loc);
                    func.push_to_block(ctx.current_block, LirInst::Jump(increment_block));
                }
                ctx.loop_exit = saved_loop;
                ctx.loop_cond = saved_loop_cond;
                ctx.loop_idx_var = saved_loop_idx_var;
                ctx.loop_cond_block = saved_loop_cond_block;
                ctx.loop_defer_depths.pop();

                // Increment block: index = index + 1, then jump to cond_block
                ctx.current_block = increment_block;
                let idx_current = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::LoadVar(idx_current, idx_var.clone()),
                );
                let one_val = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::ConstI64(one_val, 1));
                let new_idx = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::AddI64(new_idx, idx_current, one_val),
                );
                func.push_to_block(
                    ctx.current_block,
                    LirInst::StoreVar(idx_var.clone(), new_idx),
                );

                func.push_to_block(ctx.current_block, LirInst::Jump(cond_block));

                ctx.current_block = exit_block;
                if literal {
                    let unused = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(unused, "aot_release_handle".into(), vec![iter_val]),
                    );
                    untrack_drop_var(ctx, &owner);
                    ctx.drop_kinds.remove(&owner);
                }
                Ok(())
            }
        }

        HirStmt::Block(stmts) => {
            // Push a new defer scope for this block
            push_defer_scope(ctx);
            for (i, s) in stmts.iter().enumerate() {
                let inner_loc = format!("{loc}.b{}", i);
                lower_stmt(lir, func, ctx, s, &inner_loc, drop_plan)?;
                // If the current block is terminated (e.g. by a return), stop processing
                if is_block_terminated(func, ctx.current_block) {
                    break;
                }
            }
            // Emit this scope's defers in LIFO order (compile-time inlining, zero runtime overhead)
            if !is_block_terminated(func, ctx.current_block) {
                emit_scope_defers(lir, func, ctx, loc, drop_plan)?;
                emit_drops_for_location(func, ctx, drop_plan, loc);
            } else {
                // Block already terminated (e.g. return emitted all defers) — pop the scope
                pop_defer_scope(ctx);
            }
            Ok(())
        }

        HirStmt::FunctionDef {
            name,
            params,
            body,
            ret_type,
            is_async,
            ..
        } => {
            // Nested function definition - create a separate LIR function and store a reference
            // This allows nested async functions to be properly called

            // Collect free variables that need to be captured from the enclosing scope
            let param_names: Vec<(String, Option<HirType>)> = params
                .iter()
                .map(|(n, ty, _default)| (n.clone(), ty.clone()))
                .collect();
            let captured_vars =
                super::expressions::captured_vars(lir, func, ctx, &param_names, body);

            // Create LIR parameters - captured vars come first as hidden params
            let mut lir_params: Vec<(String, LirType)> = captured_vars
                .iter()
                .map(|cv| (format!("__capture_{}", cv), LirType::Ptr))
                .collect();
            lir_params.extend(
                params
                    .iter()
                    .map(|(pname, _, _)| (pname.clone(), LirType::Ptr)),
            );

            let fn_ret_type = hir_type_to_lir(ret_type.as_ref());

            // Create a new function for this nested definition
            let mut nested_func = if *is_async {
                LirFunction::new_async(name.clone(), lir_params.clone(), fn_ret_type)
            } else {
                LirFunction::new(name.clone(), lir_params.clone(), fn_ret_type)
            };
            nested_func.is_string_return = matches!(ret_type.as_ref(), Some(HirType::String));
            nested_func.int_return = matches!(ret_type.as_ref(), Some(HirType::Int));
            for (pname, pty, _) in params.iter() {
                if matches!(pty.as_ref(), Some(HirType::String)) {
                    nested_func.string_params.insert(pname.clone());
                }
            }
            let entry_block = nested_func.entry_block;

            // Set up captured variable mappings
            for cap_var in captured_vars.iter() {
                let param_val = nested_func.alloc_value();
                nested_func.push_to_block(
                    entry_block,
                    LirInst::LoadVar(param_val, format!("__capture_{}", cap_var)),
                );
                nested_func
                    .push_to_block(entry_block, LirInst::StoreVar(cap_var.clone(), param_val));
                nested_func.set_var(cap_var.clone(), param_val);
            }

            // Set up regular parameter mappings
            for (pname, _, _) in params.iter() {
                let param_val = nested_func.alloc_value();
                nested_func.push_to_block(entry_block, LirInst::LoadVar(param_val, pname.clone()));
                nested_func.set_var(pname.clone(), param_val);
            }

            // Handle default values for parameters
            let mut nested_ctx = LowerCtx {
                current_block: entry_block,
                loop_exit: None,
                loop_cond: None,
                loop_idx_var: None,
                loop_cond_block: None,
                catch_block: None,
                decorated_fn_names: HashSet::new(),
                enum_variants: ctx.enum_variants.clone(),
                value_types: std::collections::HashMap::new(),
                var_types: std::collections::HashMap::new(),
                ptr_elem_sizes: std::collections::HashMap::new(),
                var_ptr_elem_sizes: std::collections::HashMap::new(),
                drop_kinds: std::collections::HashMap::new(),
                kept_locals: Default::default(),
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

            for (pname, ty, default) in params {
                if is_untyped(ty.as_ref()) || is_joined_by_add(ty.as_ref()) {
                    nested_ctx.var_types.insert(pname.clone(), LirType::Ptr);
                }
                if let Some(default_expr) = default {
                    // Generate: if param == null { param = default }
                    let param_val = nested_func
                        .get_var(pname)
                        .unwrap_or_else(|| nested_func.alloc_value());
                    let is_null = nested_func.alloc_value();
                    nested_func.push_to_block(
                        nested_ctx.current_block,
                        LirInst::CallBuiltin(is_null, "is_null".to_string(), vec![param_val]),
                    );

                    let default_block = nested_func.create_block("default".to_string());
                    let after_default = nested_func.create_block("after_default".to_string());

                    nested_func.push_to_block(
                        nested_ctx.current_block,
                        LirInst::JumpIf(is_null, default_block, after_default),
                    );

                    nested_ctx.current_block = default_block;
                    let default_val =
                        lower_expr(lir, &mut nested_func, &mut nested_ctx, default_expr)?;
                    nested_func.push_to_block(
                        nested_ctx.current_block,
                        LirInst::StoreVar(pname.clone(), default_val),
                    );
                    nested_func.set_var(pname.clone(), default_val);
                    nested_func
                        .push_to_block(nested_ctx.current_block, LirInst::Jump(after_default));

                    nested_ctx.current_block = after_default;
                }
            }

            // Lower the function body
            for (i, stmt) in body.iter().enumerate() {
                let nested_loc = format!("{loc}.fn.{}", i);
                lower_stmt(
                    lir,
                    &mut nested_func,
                    &mut nested_ctx,
                    stmt,
                    &nested_loc,
                    None,
                )?;
            }

            // Emit all remaining defers before function exit (compile-time inlining)
            emit_all_defers(lir, &mut nested_func, &mut nested_ctx, "fn.end", None)?;

            // Ensure function has a return
            if !has_return(&nested_func) {
                nested_func.push_to_block(nested_ctx.current_block, LirInst::Return(None));
            }

            // Add the nested function to the module
            lir.add_function(nested_func);

            // Store a reference to the function in the current scope
            let func_ref = func.alloc_value();
            ctx.record_arc_captures(func, func_ref, &captured_vars);
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstFunc(func_ref, name.clone(), captured_vars, *is_async),
            );
            func.push_to_block(ctx.current_block, LirInst::StoreVar(name.clone(), func_ref));
            func.set_var(name.clone(), func_ref);
            emit_drops_for_location(func, ctx, drop_plan, loc);
            Ok(())
        }

        // Handle class definitions - store as a class object for instanceof checks
        HirStmt::ClassDef(class) => {
            let res = lower_class_def(lir, func, ctx, class);
            emit_drops_for_location(func, ctx, drop_plan, loc);
            res
        }

        // Handle try-catch with basic exception simulation
        // We use exception builtins to track thrown values
        HirStmt::TryCatch {
            try_block,
            error_name,
            catch_block,
        } => {
            // Create blocks for catch and after
            let catch_block_id = func.create_block("catch".to_string());
            let after_block = func.create_block("after_try".to_string());

            // Save previous catch block and set new one for nested try/catch
            let prev_catch = ctx.catch_block;
            ctx.catch_block = Some(catch_block_id);

            // Lower try block - if there's a throw, it will jump directly to catch
            let try_loc = format!("{loc}.try");
            ctx.try_defer_depths.push(ctx.defer_scopes.len());
            // Also in a defer, which waits for the end of its own exceptions.
            let suppressed = std::mem::take(&mut ctx.suppress_exception_checks);
            lower_stmt(lir, func, ctx, try_block, &try_loc, drop_plan)?;
            ctx.suppress_exception_checks = suppressed;
            ctx.try_defer_depths.pop();

            // Restore previous catch block
            ctx.catch_block = prev_catch;

            // After try block (if no throw), jump to after block
            if !is_block_terminated(func, ctx.current_block) {
                func.push_to_block(ctx.current_block, LirInst::Jump(after_block));
            }

            // Catch block
            ctx.current_block = catch_block_id;
            // Bind error to error_name
            let err_val = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(err_val, "__get_exception".to_string(), vec![]),
            );
            func.push_to_block(
                ctx.current_block,
                LirInst::StoreVar(error_name.clone(), err_val),
            );
            func.set_var(error_name.clone(), err_val);
            let kind = if ctx.kept_locals.contains(error_name) {
                DropLoweringKind::Unknown
            } else {
                DropLoweringKind::Caught
            };
            let hidden_kind = ctx.drop_kinds.insert(error_name.clone(), kind);
            // Clear exception
            let clear_val = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(clear_val, "__clear_exception".to_string(), vec![]),
            );

            let catch_loc = format!("{loc}.catch");
            lower_stmt(lir, func, ctx, catch_block, &catch_loc, drop_plan)?;
            if !is_block_terminated(func, ctx.current_block) {
                emit_drops_for_location_only(func, ctx, drop_plan, loc, error_name);
                func.push_to_block(ctx.current_block, LirInst::Jump(after_block));
            }
            match hidden_kind {
                Some(kind) => ctx.drop_kinds.insert(error_name.clone(), kind),
                None => ctx.drop_kinds.remove(error_name),
            };

            // Continue after try-catch
            ctx.current_block = after_block;
            emit_drops_for_location_except(func, ctx, drop_plan, loc, Some(error_name));
            Ok(())
        }

        // Handle throw - store exception value and jump to catch block
        HirStmt::Throw(expr) => {
            let exc_val = lower_expr(lir, func, ctx, expr)?;
            // The exception takes an owner over.
            let indexed = matches!(expr, HirExpr::Index(..))
                && matches!(ctx.value_types.get(&exc_val), Some(LirType::Ptr));
            let fresh = lir.kept_values.returns_fresh(expr, |name| {
                func.get_var(name).is_some() || lir.globals.contains_key(name)
            });
            if !indexed && !fresh && !instance_readers::gives_owner(expr) {
                let unused = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(unused, "aot_retain_instance".to_string(), vec![exc_val]),
                );
            }
            let throw_result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(throw_result, "__throw".to_string(), vec![exc_val]),
            );

            // If we're inside a try block, jump to catch block immediately
            if let Some(catch_target) = ctx.catch_block {
                // Emit defers from scopes inside the enclosing `try` block before jumping to catch
                let target_depth = ctx.try_defer_depths.last().copied().unwrap_or(0);
                emit_defers_of_exception(lir, func, ctx, target_depth, loc, drop_plan)?;
                emit_drops_for_location(func, ctx, drop_plan, loc);
                func.push_to_block(ctx.current_block, LirInst::Jump(catch_target));
            } else {
                // No try/catch - emit ALL defers then return null to exit the function
                emit_defers_of_exception(lir, func, ctx, 0, loc, drop_plan)?;
                emit_drops_for_location(func, ctx, drop_plan, loc);
                func.push_to_block(ctx.current_block, LirInst::Return(None));
            }
            Ok(())
        }

        HirStmt::Break => {
            if let Some(exit_block) = ctx.loop_exit {
                // Emit defers from all scopes up to the loop body scope (compile-time inlining)
                let target_depth = ctx.loop_defer_depths.last().copied().unwrap_or(0);
                emit_defers_until_depth(lir, func, ctx, target_depth, loc, drop_plan)?;
                emit_drops_for_location(func, ctx, drop_plan, loc);
                func.push_to_block(ctx.current_block, LirInst::Jump(exit_block));
            }
            Ok(())
        }

        HirStmt::Continue => {
            // Emit defers from all scopes up to the loop body scope (compile-time inlining)
            let target_depth = ctx.loop_defer_depths.last().copied().unwrap_or(0);
            emit_defers_until_depth(lir, func, ctx, target_depth, loc, drop_plan)?;
            emit_drops_for_location(func, ctx, drop_plan, loc);
            // Jump to loop condition block to re-evaluate the loop
            if let Some(cond_block) = ctx.loop_cond {
                func.push_to_block(ctx.current_block, LirInst::Jump(cond_block));
            }
            Ok(())
        }

        // Handle extend - add methods to an existing class
        HirStmt::Extend {
            target,
            implements,
            methods,
        } => {
            let clean_target_iface = clean_type_name(target).to_string();
            for iface in implements {
                let t_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstString(t_val, clean_target_iface.clone()),
                );
                let i_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstString(i_val, iface.clone()),
                );
                let reg_res = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(
                        reg_res,
                        "__register_interface".to_string(),
                        vec![t_val, i_val],
                    ),
                );
            }
            // Structs may not have a class object yet; ensure one exists so
            // `extend on Person { fn init() }` can register methods that
            // struct literals find via `__class__`.
            if !lir.globals.contains_key(target) && func.get_var(target).is_none() {
                let class_obj = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(class_obj, "__make_class_object".to_string(), vec![]),
                );
                let name_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstString(name_val, target.clone()),
                );
                let named = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(
                        named,
                        "__set_class_name".to_string(),
                        vec![class_obj, name_val],
                    ),
                );
                func.push_to_block(ctx.current_block, LirInst::StoreVar(target.clone(), named));
                func.set_var(target.clone(), named);
                lir.globals.insert(target.clone(), LirType::Ptr);
            }

            // For each method in the extension, we register it as a method on the target class
            for method in methods {
                // Lower like a class method: mangled `Target_name` with a leading
                // `this`, registered on the class object so instance method
                // lookup (which walks `__class__`) can find it.
                // Use the clean struct name (stripping __module_{id}_ prefix added
                // by link_ast for imported modules) so method names match the
                // __struct tag set in StructLiteral lowering.
                let clean_target = clean_type_name(&target);
                let mangled_name = format!("{}_{}", clean_target, method.name);
                let mut method_fn = method.clone();
                method_fn.name = mangled_name.clone();
                if method_fn.params.first().map(|p| p.0.as_str()) != Some("this") {
                    method_fn.params.insert(
                        0,
                        (
                            "this".to_string(),
                            Some(HirType::Instance(target.clone())),
                            None,
                        ),
                    );
                }
                let method_drop_plan =
                    crate::parsing::drop_insertion::DropPlanner::new().plan(&method_fn);
                let method_func = lower_hir_function(lir, &method_fn, Some(&method_drop_plan))?;
                lir.add_function(method_func);

                if lir.globals.contains_key(target) || func.get_var(target).is_some() {
                    let class_val = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::LoadVar(class_val, target.clone()),
                    );
                    let key_val = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::ConstString(key_val, method.name.clone()),
                    );
                    let mangled_val = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::ConstString(mangled_val, mangled_name.clone()),
                    );
                    let updated = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            updated,
                            "set_field".to_string(),
                            vec![class_val, key_val, mangled_val],
                        ),
                    );
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::StoreVar(target.clone(), updated),
                    );
                    func.set_var(target.clone(), updated);
                }

                // Register the method with the class using __extend_class builtin
                let class_name_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstString(class_name_val, target.clone()),
                );
                let method_name_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstString(method_name_val, method.name.clone()),
                );
                let result = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(
                        result,
                        "__extend_class".to_string(),
                        vec![class_name_val, method_name_val],
                    ),
                );
            }
            emit_drops_for_location(func, ctx, drop_plan, loc);
            Ok(())
        }

        // Handle imports - load module and bind to alias
        HirStmt::Import { path, alias } => {
            // Register import in module for resolution (used to lower `alias.method(..)`
            // to a direct call of the merged imported function). The namespace object
            // itself is bound as a prebound global by the backend, so no LoadModule
            // instruction is emitted here.
            lir.imports.insert(alias.clone(), path.clone());
            emit_drops_for_location(func, ctx, drop_plan, loc);
            Ok(())
        }

        HirStmt::ImportDefault { path, alias } => {
            lir.imports.insert(alias.clone(), path.clone());
            emit_drops_for_location(func, ctx, drop_plan, loc);
            Ok(())
        }

        HirStmt::ImportNames { path, names } => {
            // For named imports, register each name so it resolves to the merged
            // imported function. The namespace object is bound as a prebound global.
            let temp_alias = format!("__import_{}", path.replace(['/', '\\', '.'], "_"));
            lir.imports.insert(temp_alias.clone(), path.clone());
            for name in names {
                lir.imports.insert(name.clone(), path.clone());
            }
            emit_drops_for_location(func, ctx, drop_plan, loc);
            Ok(())
        }

        // Handle region blocks (arena-based allocation)
        HirStmt::Region { name, body } => {
            // Begin region
            let name_val = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstString(name_val, name.clone()),
            );
            let begin_res = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(begin_res, "region_begin".to_string(), vec![name_val]),
            );

            // Lower statements in region
            let region_loc = format!("{loc}.region");
            lower_stmt(lir, func, ctx, body, &region_loc, drop_plan)?;

            // End region - frees all region allocations (skip if block terminated by return/throw)
            if !is_block_terminated(func, ctx.current_block) {
                let end_res = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(end_res, "region_end".to_string(), vec![name_val]),
                );
                emit_drops_for_location(func, ctx, drop_plan, loc);
            }
            Ok(())
        }

        // Handle defer blocks - register for compile-time inlining at scope exit
        HirStmt::Defer(block) => {
            // Register the defer block in the current scope's defer list.
            // At scope exit (normal, return, break, continue), the defer blocks
            // are inlined in LIFO order — zero runtime overhead, no heap allocation.
            if let Some(scope) = ctx.defer_scopes.last_mut() {
                scope.push(block.clone());
            }
            Ok(())
        }

        // Handle unsafe blocks (opt-out of borrow checking)
        HirStmt::Unsafe(stmt) => {
            // Enter unsafe context for the duration of the nested statement
            let prev = ctx.in_unsafe_context;
            ctx.in_unsafe_context = true;
            let unsafe_loc = format!("{loc}.unsafe");
            let res = lower_stmt(lir, func, ctx, stmt, &unsafe_loc, drop_plan);
            ctx.in_unsafe_context = prev;
            if res.is_ok() {
                emit_drops_for_location(func, ctx, drop_plan, loc);
            }
            res
        }

        HirStmt::Jump(target) => {
            // Emit defers from all scopes up to the loop body scope (compile-time inlining)
            let target_depth = ctx.loop_defer_depths.last().copied().unwrap_or(0);
            emit_defers_until_depth(lir, func, ctx, target_depth, loc, drop_plan)?;
            emit_drops_for_location(func, ctx, drop_plan, loc);

            // Evaluate the jump target expression
            let target_val = lower_expr(lir, func, ctx, target)?;

            // If inside a for-in loop over an array/range, set the loop index
            // variable to the jump target and jump to the condition block to
            // re-evaluate (mirrors interpreter: i = n; then check i < len).
            if let (Some(idx_var), Some(cond_block)) = (&ctx.loop_idx_var, ctx.loop_cond_block) {
                func.push_to_block(
                    ctx.current_block,
                    LirInst::StoreVar(idx_var.clone(), target_val),
                );
                func.set_var(idx_var.clone(), target_val);
                func.push_to_block(ctx.current_block, LirInst::Jump(cond_block));
            }
            // Jump outside a for-in loop has no sensible target; treated as no-op
            // to match interpreter behavior.
            Ok(())
        }
    }
}

/// Helper function to extract integer value from HIR literal expression
fn extract_hir_int(expr: &HirExpr) -> Option<i64> {
    match expr {
        HirExpr::Literal(lit) => match lit {
            HirLiteral::Int(n) => Some(*n),
            HirLiteral::U8(n) => Some(*n as i64),
            HirLiteral::U16(n) => Some(*n as i64),
            HirLiteral::U32(n) => Some(*n as i64),
            HirLiteral::U64(n) => Some(*n as i64),
            HirLiteral::I8(n) => Some(*n as i64),
            HirLiteral::I16(n) => Some(*n as i64),
            HirLiteral::I32(n) => Some(*n as i64),
            HirLiteral::I64(n) => Some(*n),
            HirLiteral::Float(n) if n.fract().abs() < 1e-9 => Some(*n as i64),
            _ => None,
        },
        _ => None,
    }
}

/// Helper to ensure a value is typed as I64 for loop calculations
fn ensure_i64_val(func: &mut LirFunction, ctx: &mut LowerCtx, val: ValueId) -> ValueId {
    match ctx.value_types.get(&val).copied() {
        Some(LirType::F64 | LirType::F32) => {
            let conv = func.alloc_value();
            func.push_to_block(ctx.current_block, LirInst::F64ToI64(conv, val));
            ctx.value_types.insert(conv, LirType::I64);
            conv
        }
        _ => {
            ctx.value_types.insert(val, LirType::I64);
            val
        }
    }
}

/// Reading `target` gave a copy of a nested container, and `child` holds that
/// copy after a change. Store it back into the container it came from, and
/// that one into its own container, up to the variable.
pub(super) fn write_back_nested(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    target: &HirExpr,
    child: ValueId,
) -> Result<(), String> {
    if !is_stored_place(func, lir, target) {
        return Ok(());
    }
    let (parent, setter, key) = match target {
        HirExpr::MemberAccess(parent, field) => {
            let key = func.alloc_value();
            func.push_to_block(ctx.current_block, LirInst::ConstString(key, field.clone()));
            (parent, "set_field", key)
        }
        HirExpr::Index(parent, index) => (parent, "set_index", lower_expr(lir, func, ctx, index)?),
        _ => return Ok(()),
    };
    let parent_val = lower_expr(lir, func, ctx, parent)?;
    let updated = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(updated, setter.to_string(), vec![parent_val, key, child]),
    );
    insert_exception_check(lir, func, ctx)?;
    // Both setters change the parent in place, so its handle stays valid.
    write_back_nested(lir, func, ctx, parent, parent_val)
}

/// Whether `expr` names storage: a variable, or a field or element of one that
/// can be read twice without side effects.
fn is_stored_place(func: &LirFunction, lir: &LirModule, expr: &HirExpr) -> bool {
    match expr {
        HirExpr::This => true,
        HirExpr::LoadVar(name) => {
            name == "self" || func.var_map.contains_key(name) || lir.globals.contains_key(name)
        }
        HirExpr::MemberAccess(parent, _) => is_stored_place(func, lir, parent),
        HirExpr::Index(parent, index) => {
            is_stored_place(func, lir, parent) && index.is_repeatable()
        }
        _ => false,
    }
}
