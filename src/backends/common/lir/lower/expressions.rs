//! Expression lowering
//!
//! This module handles lowering of HIR expressions to LIR instructions,
//! including literals, operators, function calls, and complex expressions.

use super::super::{CheckedOp, LirFunction, LirInst, LirModule, LirType, ValueId};
use super::checked_int::{check_store, emit_checked, emit_int_binary, raise_if, spread_bigint};
use super::core::{LowerCtx, has_return, is_builtin, is_namespace, next_lambda_name};
use super::functions::{collect_free_vars, insert_exception_check};
use super::statements::lower_stmt;
use super::types::{elem_size_from_hir_type, hir_type_to_lir, is_untyped, join_types};
use crate::backends::common::instance_readers::{self, Method};
use crate::backends::common::stack_checks::{CHECK_STACK, overflow_message};
use crate::parsing::hir::{BinOp, HirExpr, HirLiteral, HirPattern, HirStmt, HirType, UnaryOp};
use crate::parsing::hir_lower::clean_type_name;
use std::collections::HashSet;

pub(super) fn unwrap_hir_expr(expr: &HirExpr) -> &HirExpr {
    match expr {
        HirExpr::Share(e) | HirExpr::Downgrade(e) | HirExpr::Move(e) | HirExpr::NonNull(e) => {
            unwrap_hir_expr(e)
        }
        other => other,
    }
}

/// Element width when `expr` is raw memory from `alloc`.
fn raw_pointer_elem(ctx: &LowerCtx, expr: &HirExpr, value: ValueId) -> Option<i64> {
    if let Some(elem) = ctx.ptr_elem_sizes.get(&value) {
        return Some(*elem);
    }
    if let HirExpr::LoadVar(name) = unwrap_hir_expr(expr)
        && let Some(elem) = ctx.var_ptr_elem_sizes.get(name)
    {
        return Some(*elem);
    }
    None
}

fn is_super_expr(expr: &HirExpr) -> bool {
    match unwrap_hir_expr(expr) {
        HirExpr::Super => true,
        HirExpr::LoadVar(n) if n == "super" => true,
        _ => false,
    }
}

/// Longest class-name prefix of `func_name` (`Employee___ctor__` → `Employee`).
fn enclosing_class_name(lir: &LirModule, func_name: &str) -> Option<String> {
    let mut best: Option<String> = None;
    let mut consider = |cls: &str| {
        let prefix = format!("{cls}_");
        if func_name.starts_with(&prefix)
            && best.as_ref().map(|b| cls.len() > b.len()).unwrap_or(true)
        {
            best = Some(cls.to_string());
        }
    };
    for cls in &lir.class_names {
        consider(cls);
    }
    for cls in lir.class_parents.keys() {
        consider(cls);
    }
    for cls in lir.class_parents.values() {
        consider(cls);
    }
    best
}

/// `super(args)` → `{Parent}___ctor__(this, args)`; `super.m(args)` → `{Parent}_m(this, args)`.
fn lower_super_call(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    method_name: &str,
    args: &[HirExpr],
) -> Result<ValueId, String> {
    let cls = enclosing_class_name(lir, &func.name)
        .ok_or_else(|| "`super(...)` / `super.method(...)` outside a class method".to_string())?;
    let no_parent = || format!("`super(...)` in class '{cls}' which has no parent");
    let mut parent = lir.class_parents.get(&cls).ok_or_else(no_parent)?;
    // The parent can have the method from a class that it extends.
    let declares = |class: &String| {
        let methods = lir.class_methods.get(class);
        methods.is_none_or(|methods| methods.contains(method_name))
    };
    while !declares(parent)
        && let Some(next) = lir.class_parents.get(parent)
    {
        parent = next;
    }
    let symbol = format!("{parent}_{method_name}");
    // No class above has a constructor.
    let is_plain = method_name == "__ctor__" && !declares(parent);

    let this_val = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::LoadVar(this_val, "this".to_string()),
    );

    let mut call_args = vec![this_val];
    for arg in args {
        call_args.push(lower_expr(lir, func, ctx, arg)?);
    }

    let result = func.alloc_value();
    let call = if is_plain {
        LirInst::ConstNull(result)
    } else {
        LirInst::Call(result, symbol, call_args)
    };
    func.push_to_block(ctx.current_block, call);
    if method_name.starts_with("__ctor__") || method_name == "constructor" {
        let mark = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::CallBuiltin(mark, "jit_mark_parent_complete".to_string(), vec![this_val]),
        );
    }
    insert_exception_check(lir, func, ctx)?;
    Ok(result)
}

/// Expand call arguments for spread handling: a spread of an array literal is
/// expanded into its elements (known at compile time). Dynamic spreads are
/// kept as-is and handled by rest packing.
fn expand_call_args(args: &[HirExpr]) -> Vec<&HirExpr> {
    let mut out: Vec<&HirExpr> = Vec::new();
    for arg in args {
        if let HirExpr::Spread(inner) = arg {
            if let HirExpr::ArrayLiteral(elements) = inner.as_ref() {
                for elem in elements {
                    out.push(elem);
                }
                continue;
            }
        }
        out.push(arg);
    }
    out
}

/// Lower call arguments for a callee whose last parameter is a rest parameter
/// (`...name`). Fixed parameters receive the first `fixed` arguments; all
/// remaining arguments are packed into a single array passed as the final
/// argument (matching the interpreter's rest-binding semantics).
fn lower_call_args_with_rest(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    args: &[HirExpr],
    fixed: usize,
) -> Result<Vec<ValueId>, String> {
    let expanded = expand_call_args(args);

    let mut out: Vec<ValueId> = Vec::new();
    for arg in expanded.iter().take(fixed) {
        out.push(lower_expr(lir, func, ctx, arg)?);
    }
    // Pad missing fixed arguments with null
    while out.len() < fixed {
        let null_val = func.alloc_value();
        func.push_to_block(ctx.current_block, LirInst::ConstNull(null_val));
        out.push(null_val);
    }

    // Pack the remaining arguments into the rest array. If there is a single
    // dynamic spread (e.g. `sum(...numbers)`), use the spread result directly
    // as the rest array instead of wrapping it in another array.
    let rest_args: Vec<&HirExpr> = expanded.iter().skip(fixed).cloned().collect();
    let rest_arr = func.alloc_value();

    if rest_args.len() == 1 {
        if let HirExpr::Spread(inner) = &rest_args[0] {
            if !matches!(inner.as_ref(), HirExpr::ArrayLiteral(_)) {
                let spread_val = lower_expr(lir, func, ctx, inner)?;
                func.push_to_block(ctx.current_block, LirInst::Copy(rest_arr, spread_val));
                ctx.value_types.insert(rest_arr, LirType::Ptr);
                out.push(rest_arr);
                return Ok(out);
            }
        }
    }

    let mut rest_vals: Vec<ValueId> = Vec::new();
    for arg in rest_args {
        rest_vals.push(lower_expr(lir, func, ctx, arg)?);
    }
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(rest_arr, "make_array".to_string(), rest_vals),
    );
    ctx.value_types.insert(rest_arr, LirType::Ptr);
    out.push(rest_arr);
    Ok(out)
}

fn lower_enum_construct(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    enum_name: &str,
    variant_name: &str,
    args: &[HirExpr],
) -> Result<ValueId, String> {
    let result = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(result, "make_object".to_string(), vec![]),
    );

    let tag_key = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::ConstString(tag_key, "tag".to_string()),
    );
    let tag_val = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::ConstString(tag_val, variant_name.to_string()),
    );
    let obj1 = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(
            obj1,
            "set_field".to_string(),
            vec![result, tag_key, tag_val],
        ),
    );

    let mut current_obj = obj1;
    if !enum_name.is_empty() {
        let enum_key = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::ConstString(enum_key, "__enum".to_string()),
        );
        let enum_val = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::ConstString(enum_val, enum_name.to_string()),
        );
        let obj2 = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::CallBuiltin(
                obj2,
                "set_field".to_string(),
                vec![current_obj, enum_key, enum_val],
            ),
        );
        current_obj = obj2;
    }

    if !args.is_empty() {
        let val_key = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::ConstString(val_key, "value".to_string()),
        );

        let payload_val = if args.len() == 1 {
            lower_expr(lir, func, ctx, &args[0])?
        } else {
            let mut elem_vals = Vec::new();
            for a in args {
                elem_vals.push(lower_expr(lir, func, ctx, a)?);
            }
            let arr_val = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(arr_val, "make_array".to_string(), elem_vals),
            );
            arr_val
        };

        let obj3 = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::CallBuiltin(
                obj3,
                "set_field".to_string(),
                vec![current_obj, val_key, payload_val],
            ),
        );
        current_obj = obj3;
    }

    Ok(current_obj)
}

/// Get the return type of a known builtin function
/// Used for type inference when lowering expressions
fn builtin_return_type(name: &str) -> LirType {
    let name = name.strip_prefix("std:").unwrap_or(name);
    match name {
        // Timing/performance builtins that return f64
        "clock" => LirType::F64,

        // Math functions that return f64
        "sqrt" | "pow" | "abs" | "floor" | "ceil" | "round" | "sin" | "cos" | "tan" | "asin"
        | "acos" | "atan" | "atan2" | "exp" | "log" | "log10" | "log2" | "trunc" | "sign"
        | "Math.PI" | "Math.E" | "Math.TAU" | "Math.SQRT2" | "Math.LN2" | "Math.LN10"
        | "Math.random" | "Math.floor" | "Math.ceil" | "Math.round" | "Math.abs" | "Math.sqrt"
        | "Math.pow" | "Math.sin" | "Math.cos" | "Math.tan" | "Math.asin" | "Math.acos"
        | "Math.atan" | "Math.atan2" | "Math.exp" | "Math.log" | "Math.log10" | "Math.log2"
        | "Math.trunc" | "Math.sign" | "div" => LirType::F64,

        // Functions that return integers
        "len" | "length" | "int" | "argc" | "argsCount" | "int_div" | "Math.randomInt"
        | "sizeof" | "capacity" | "metadata_size" | "first" | "last" => LirType::I64,

        // Functions that return booleans
        "bool" | "is_null" | "eq" | "ne" | "strict_eq" | "strict_ne" | "in" | "instanceof"
        | "hasKey" | "fs.exists" | "fs.isFile" | "fs.isDir" | "fs.mkdir" | "fs.delete"
        | "fs.write" | "fs.copy" | "fs.move" | "Regex.test" | "Regex.isMatch"
        | "Regex.fullMatch" => LirType::Bool,

        // Functions that return strings
        "str" | "type" | "typeof" | "envGet" | "envFileGet" | "execName" | "substr" | "concat"
        | "format" | "fs.read" | "fs.path.basename" | "fs.path.dirname" | "fs.path.extname"
        | "fs.path.join" | "Regex.escape" | "Regex.replace" | "Regex.replaceAll" => LirType::Ptr,

        // Default to generic pointer type for other builtins
        _ => LirType::Ptr,
    }
}

/// Whether a function of the standard library always gives a float. The others
/// have the type of their arguments, or no number.
fn is_float_function(name: &str) -> bool {
    name.starts_with("Math.")
        && !matches!(name, "Math.abs" | "Math.sign")
        && builtin_return_type(name) == LirType::F64
}

/// The type of what a standard library function returns. `Ptr` is a value that
/// knows its own type: an integer, a float or anything else.
fn namespace_result_type(name: &str) -> LirType {
    if is_float_function(name) {
        LirType::F64
    } else if matches!(name, "Math.abs" | "Math.sign") {
        LirType::Ptr
    } else {
        builtin_return_type(name)
    }
}

/// An operator on values whose type only shows when the program runs.
fn emit_dynamic_operation(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    operation: &str,
    operands: [ValueId; 2],
) -> Result<ValueId, String> {
    let result = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(result, operation.to_string(), operands.to_vec()),
    );
    ctx.value_types.insert(result, LirType::Ptr);
    insert_exception_check(lir, func, ctx)?;
    Ok(result)
}

fn normalize_stdlib_namespace(path: &str) -> Option<String> {
    let raw = path
        .strip_prefix("std:")
        .or_else(|| path.strip_prefix("std::"))
        .unwrap_or(path);
    if is_namespace(raw) {
        // Canonicalize common lowercase aliases to the registry spellings.
        Some(match raw {
            "random" => "Random".to_string(),
            "encoding" => "Encoding".to_string(),
            "crypto" => "Crypto".to_string(),
            "compression" => "Compression".to_string(),
            "process" => "Process".to_string(),
            "env" => "Env".to_string(),
            "io" => "IO".to_string(),
            "http" => "HTTP".to_string(),
            "path" => "Path".to_string(),
            "fs" => "fs".to_string(),
            "parallel" => "Parallel".to_string(),
            "collections" => "Collections".to_string(),
            "simd" => "Simd".to_string(),
            "channel" => "channel".to_string(),
            "async" => "async".to_string(),
            "sync" => "sync".to_string(),
            other => other.to_string(),
        })
    } else {
        None
    }
}

/// `std:http` and the other phase 20/21 modules are not the OOP `HTTP` object.
/// Cranelift used to fold both spellings onto `HTTP`, so `http.server_new()`
/// missed the C-ABI namespace the interpreter loads for `std:http`.
fn phase_stdlib_namespace(path: &str) -> Option<String> {
    let raw = path
        .strip_prefix("std:")
        .or_else(|| path.strip_prefix("std::"))?;
    let low = raw.to_ascii_lowercase();
    matches!(
        low.as_str(),
        "async"
            | "sync"
            | "channel"
            | "net"
            | "http"
            | "websocket"
            | "atp"
            | "net:dns"
            | "crypto:tls"
            | "net:diagnostics"
    )
    .then(|| format!("std:{low}"))
}

fn resolve_namespace_prefix(
    expr: &HirExpr,
    imports: &crate::utils::collections::FastMap<String, String>,
) -> Option<String> {
    match expr {
        HirExpr::LoadVar(name) => {
            if let Some(imported_path) = imports.get(name)
                && let Some(ns) = phase_stdlib_namespace(imported_path)
            {
                Some(ns)
            } else if let Some(ns) = normalize_stdlib_namespace(name) {
                Some(ns)
            } else if let Some(imported_path) = imports.get(name) {
                normalize_stdlib_namespace(imported_path)
            } else {
                None
            }
        }
        HirExpr::MemberAccess(target, field) => {
            if let Some(parent) = resolve_namespace_prefix(target, imports) {
                Some(format!("{}.{}", parent, field))
            } else {
                None
            }
        }
        _ => None,
    }
}

/// The default values of the fields of `class`, those of its ancestors first.
fn inherited_defaults(lir: &LirModule, class: &str) -> Vec<(String, HirExpr)> {
    let mut chain = vec![class];
    while let Some(parent) = lir.class_parents.get(chain[chain.len() - 1])
        && !chain.contains(&parent.as_str())
    {
        chain.push(parent);
    }
    let defaults = chain
        .iter()
        .rev()
        .filter_map(|name| lir.field_defaults.get(*name));
    defaults.flatten().cloned().collect()
}

/// What is known about the methods called `method`.
pub(super) fn method_kind(lir: &LirModule, method: &str) -> Method {
    let mut classes = lir.class_methods.values();
    if classes.any(|names| names.contains(method)) {
        Method::Declared
    } else {
        Method::BuiltIn
    }
}

/// Give the instances up that [`instance_readers`] noted for this expression or
/// statement.
pub(super) fn release_readers(func: &mut LirFunction, ctx: &mut LowerCtx) {
    for (value, symbol) in ctx.readers.leave() {
        let unused = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::CallBuiltin(unused, symbol.to_string(), vec![value]),
        );
    }
}

/// The variables around a function literal that it uses. The functions of the
/// module are none, unless a variable hides them.
pub(super) fn captured_vars(
    lir: &LirModule,
    func: &LirFunction,
    ctx: &LowerCtx,
    params: &[(String, Option<HirType>)],
    body: &[HirStmt],
) -> Vec<String> {
    let mut found = collect_free_vars(params, body);
    let is_top_level = func.name == "__top_level_wrapper";
    found.retain(|name| {
        !lir.function_names.contains(name)
            || ctx.boxed_vars.contains(name)
            || ctx.loop_vars.contains(name)
            || lir.globals.contains_key(name)
            || !is_top_level
                && (func.get_var(name).is_some()
                    || func.params.iter().any(|(param, _)| param == name)
                    || ctx.var_types.contains_key(name))
    });
    found
}

pub(super) fn lower_expr(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    expr: &HirExpr,
) -> Result<ValueId, String> {
    let parts = instance_readers::parts_of(expr, |_, method| method_kind(lir, method));
    let has_parts = !parts.is_empty();
    if has_parts {
        ctx.readers.enter(&parts);
    }
    let value = lower_expr_parts(lir, func, ctx, expr);
    if let Ok(value) = value {
        if instance_readers::reads_part(expr) {
            let unused = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(unused, "aot_retain_instance".to_string(), vec![value]),
            );
        }
        ctx.readers.note(expr, value);
    }
    if has_parts {
        release_readers(func, ctx);
    }
    value
}

fn lower_expr_parts(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    expr: &HirExpr,
) -> Result<ValueId, String> {
    match expr {
        HirExpr::Cast(inner, target_ty) => {
            let src = lower_expr(lir, func, ctx, inner)?;
            // An explicit integer cast wraps. A BigInt is a handle whose word
            // is not the number, and `__to_integer` range-checks a declared
            // type. Take the low word so `300n as u8` is 44.
            let src = if ctx.big_values.contains(&src)
                && !matches!(
                    target_ty,
                    HirType::F32 | HirType::F64 | HirType::Float | HirType::Bool
                ) {
                let word = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(word, "__bigint_low_word".to_string(), vec![src]),
                );
                ctx.value_types.insert(word, LirType::I64);
                ctx.int_values.insert(word, LirType::I64);
                ctx.big_values.remove(&src);
                word
            } else {
                src
            };
            let src = match crate::backends::native::cast_kind(target_ty) {
                Some(kind) => untyped_to_number(lir, func, ctx, src, kind)?,
                None => src,
            };
            let dst = func.alloc_value();

            let to_lir_ty = match target_ty {
                HirType::Int | HirType::I64 | HirType::I32 | HirType::I16 | HirType::I8 => {
                    LirType::I64
                }
                HirType::U8 | HirType::U16 | HirType::U32 | HirType::U64 | HirType::U128 => {
                    LirType::U64
                }
                HirType::Float | HirType::F64 | HirType::F32 => LirType::F64,
                HirType::Bool => LirType::Bool,
                _ => LirType::Ptr,
            };

            let from_lir_ty = ctx.value_types.get(&src).cloned().unwrap_or(LirType::I64);
            let from_is_fp = matches!(from_lir_ty, LirType::F64 | LirType::F32);
            let target = super::types::hir_type_to_lir_type(target_ty);
            if from_is_fp
                && matches!(
                    target,
                    LirType::I8
                        | LirType::I16
                        | LirType::I32
                        | LirType::I64
                        | LirType::U8
                        | LirType::U16
                        | LirType::U32
                        | LirType::U64
                )
            {
                func.push_to_block(ctx.current_block, LirInst::FloatToInt(dst, src, target));
                ctx.value_types.insert(dst, target);
                return Ok(dst);
            }
            let to_is_fp = matches!(to_lir_ty, LirType::F64);

            let int_base = if from_is_fp && !to_is_fp {
                let tmp = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::F64ToI64(tmp, src));
                tmp
            } else {
                src
            };

            if !from_is_fp && to_is_fp {
                func.push_to_block(ctx.current_block, LirInst::I64ToF64(dst, src));
            } else if from_is_fp && to_is_fp {
                func.push_to_block(ctx.current_block, LirInst::Copy(dst, src));
            } else {
                // Narrow integer targets must truncate (unsigned) or sign-extend (signed)
                // to preserve exact two's-complement width semantics across backends.
                let mask_and_sign: Option<(i64, Option<i64>)> = match target_ty {
                    HirType::U8 => Some((0xFF_i64, None)),
                    HirType::U16 => Some((0xFFFF_i64, None)),
                    HirType::U32 => Some((0xFFFF_FFFF_i64, None)),
                    HirType::I8 => Some((0xFF_i64, Some(0x80_i64))),
                    HirType::I16 => Some((0xFFFF_i64, Some(0x8000_i64))),
                    HirType::I32 => Some((0xFFFF_FFFF_i64, Some(0x8000_0000_i64))),
                    _ => None,
                };
                if let Some((mask, sign_bit_opt)) = mask_and_sign {
                    let mask_val = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(mask_val, mask));
                    // Bitwise lowering keeps the operand width. The mask and
                    // the sign bit are 64-bit, so a `u8` source must not
                    // truncate `xor 0x80000000` down to 8 bits.
                    ctx.value_types.insert(mask_val, LirType::I64);
                    if let Some(sign_bit) = sign_bit_opt {
                        let masked = func.alloc_value();
                        let sign_val = func.alloc_value();
                        let xored = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::BitAnd(masked, int_base, mask_val),
                        );
                        ctx.value_types.insert(masked, LirType::I64);
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::ConstI64(sign_val, sign_bit),
                        );
                        ctx.value_types.insert(sign_val, LirType::I64);
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::BitXor(xored, masked, sign_val),
                        );
                        ctx.value_types.insert(xored, LirType::I64);
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::SubI64(dst, xored, sign_val),
                        );
                    } else {
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::BitAnd(dst, int_base, mask_val),
                        );
                    }
                } else {
                    func.push_to_block(ctx.current_block, LirInst::Copy(dst, int_base));
                }
            }

            let final_lir_ty = match target_ty {
                HirType::U8
                | HirType::U16
                | HirType::U32
                | HirType::U64
                | HirType::U128
                | HirType::I8
                | HirType::I16
                | HirType::I32
                | HirType::I64
                | HirType::I128
                | HirType::Int
                | HirType::Bool
                | HirType::F32
                | HirType::F64
                | HirType::Float => super::types::hir_type_to_lir_type(target_ty),
                _ => to_lir_ty,
            };
            ctx.value_types.insert(dst, final_lir_ty);
            Ok(dst)
        }
        HirExpr::Literal(lit) => {
            let val = func.alloc_value();
            match lit {
                HirLiteral::Int(n) => {
                    let ty = if *n >= 0 {
                        if *n <= u8::MAX as i64 {
                            LirType::U8
                        } else if *n <= u16::MAX as i64 {
                            LirType::U16
                        } else if *n <= u32::MAX as i64 {
                            LirType::U32
                        } else {
                            LirType::U64
                        }
                    } else if *n >= i8::MIN as i64 {
                        LirType::I8
                    } else if *n >= i16::MIN as i64 {
                        LirType::I16
                    } else if *n >= i32::MIN as i64 {
                        LirType::I32
                    } else {
                        LirType::I64
                    };
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(val, *n));
                    ctx.value_types.insert(val, ty);
                }
                HirLiteral::Float(n) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstF64(val, *n));
                    ctx.value_types.insert(val, LirType::F64);
                }
                HirLiteral::Bool(b) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstBool(val, *b));
                    ctx.value_types.insert(val, LirType::Bool);
                }
                HirLiteral::String(s) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstString(val, s.clone()));
                    ctx.value_types.insert(val, LirType::Ptr);
                }
                HirLiteral::Char(c) => {
                    let char_str = c.to_string();
                    let str_val = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstString(str_val, char_str));
                    ctx.value_types.insert(str_val, LirType::Ptr);
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(val, "char".to_string(), vec![str_val]),
                    );
                    ctx.value_types.insert(val, LirType::Ptr);
                }
                HirLiteral::BigInt(bi) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstBigInt(val, bi.clone()));
                    ctx.value_types.insert(val, LirType::I64);
                    ctx.big_values.insert(val);
                }
                HirLiteral::Null => {
                    func.push_to_block(ctx.current_block, LirInst::ConstNull(val));
                    ctx.value_types.insert(val, LirType::Ptr);
                }
                // Fixed-width integer types (unsigned) - use proper LIR instructions
                HirLiteral::U8(n) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstU8(val, *n));
                    ctx.value_types.insert(val, LirType::U8);
                    ctx.int_values.insert(val, LirType::U8);
                }
                HirLiteral::U16(n) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstU16(val, *n));
                    ctx.value_types.insert(val, LirType::U16);
                    ctx.int_values.insert(val, LirType::U16);
                }
                HirLiteral::U32(n) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstU32(val, *n));
                    ctx.value_types.insert(val, LirType::U32);
                    ctx.int_values.insert(val, LirType::U32);
                }
                HirLiteral::U64(n) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstU64(val, *n));
                    ctx.value_types.insert(val, LirType::U64);
                    ctx.int_values.insert(val, LirType::U64);
                }
                HirLiteral::U128(n) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstU128(val, *n));
                    ctx.value_types.insert(val, LirType::U128);
                }
                // Fixed-width integer types (signed) - use proper LIR instructions
                HirLiteral::I8(n) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI8(val, *n));
                    ctx.value_types.insert(val, LirType::I8);
                    ctx.int_values.insert(val, LirType::I8);
                }
                HirLiteral::I16(n) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI16(val, *n));
                    ctx.value_types.insert(val, LirType::I16);
                    ctx.int_values.insert(val, LirType::I16);
                }
                HirLiteral::I32(n) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI32(val, *n));
                    ctx.value_types.insert(val, LirType::I32);
                    ctx.int_values.insert(val, LirType::I32);
                }
                HirLiteral::I64(n) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(val, *n));
                    ctx.value_types.insert(val, LirType::I64);
                    ctx.int_values.insert(val, LirType::I64);
                }
                HirLiteral::I128(n) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI128(val, *n));
                    ctx.value_types.insert(val, LirType::I128);
                }
                // Fixed-width float types - use proper LIR instructions
                HirLiteral::F32(n) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstF32(val, *n));
                    ctx.value_types.insert(val, LirType::F32);
                }
                HirLiteral::F64(n) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstF64(val, *n));
                    ctx.value_types.insert(val, LirType::F64);
                }
            }
            Ok(val)
        }

        HirExpr::LoadVar(name) => {
            if let Some((e_name, v_name)) = ctx.enum_variants.get(name).cloned() {
                return lower_enum_construct(lir, func, ctx, &e_name, &v_name, &[]);
            }
            // Function referenced as a value (e.g. passed into a decorator):
            // emit ConstFunc so Cranelift gets a callable name pointer instead of
            // an uninitialized LoadVar (0) — top-level `fn`s are not StoreVar'd.
            if !ctx.var_types.contains_key(name)
                && !ctx.boxed_vars.contains(name)
                && func.get_var(name).is_none()
                && (lir.function_names.contains(name)
                    || lir.functions.iter().any(|f| f.name == *name))
            {
                let v = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstFunc(v, name.clone(), vec![], false),
                );
                return Ok(v);
            }
            // Always emit LoadVar to ensure we get the latest value (important for loops)
            let cell_or_val = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::LoadVar(cell_or_val, name.clone()),
            );
            let val = if ctx.boxed_vars.contains(name) {
                if ctx.arc_kind(name).is_some() {
                    let word = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(word, "aot_arc_cell_load".into(), vec![cell_or_val]),
                    );
                    ctx.value_types.insert(word, LirType::Ptr);
                    return Ok(word);
                }
                // Unbox heap cell: payload lives at index 0 as a runtime handle.
                let zero = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
                let handle = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(handle, "get_index".to_string(), vec![cell_or_val, zero]),
                );
                // Scalar locals are stored as boxed runtime values; unwrap to
                // raw words so Cranelift arithmetic/returns match Int typing.
                // Strings/objects stay as handles (unwrap is a no-op identity
                // only for numeric payloads).
                match ctx.var_types.get(name).copied() {
                    Some(LirType::F32) | Some(LirType::F64) => {
                        let raw = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(raw, "unwrap_f64".to_string(), vec![handle]),
                        );
                        raw
                    }
                    Some(LirType::I8) | Some(LirType::I16) | Some(LirType::I32)
                    | Some(LirType::I64) | Some(LirType::U8) | Some(LirType::U16)
                    | Some(LirType::U32) | Some(LirType::U64) | Some(LirType::Bool) => {
                        let raw = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(raw, "unwrap_i64".to_string(), vec![handle]),
                        );
                        raw
                    }
                    // Ptr (strings/objects) and unknown: keep the runtime handle.
                    _ => handle,
                }
            } else {
                cell_or_val
            };
            if let Some(declared) = ctx.int_vars.get(name) {
                ctx.int_values.insert(val, *declared);
            }
            if ctx.big_vars.contains(name) {
                ctx.big_values.insert(val);
            }
            // Track the type of this loaded value if we know the variable's type
            if let Some(var_type) = ctx.var_types.get(name) {
                ctx.value_types.insert(val, *var_type);
            } else if lir.float_globals.contains(name)
                && func.get_var(name).is_none()
                && !ctx.boxed_vars.contains(name)
            {
                ctx.value_types.insert(val, LirType::F64);
            }
            Ok(val)
        }

        HirExpr::StoreVar(name, value) => {
            let val = lower_expr(lir, func, ctx, value)?;
            check_store(lir, func, ctx, name, val)?;
            if ctx.boxed_vars.contains(name) {
                let cell = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::LoadVar(cell, name.clone()));
                if ctx.arc_cell_store(func, name, value, cell, val)? {
                    return Ok(val);
                }
                let zero = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
                let updated = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(updated, "set_index".to_string(), vec![cell, zero, val]),
                );
                let _ = updated;
            } else {
                func.push_to_block(ctx.current_block, LirInst::StoreVar(name.clone(), val));
                func.set_var(name.clone(), val);
            }
            // Track the type of this variable based on the stored value
            if let Some(value_type) = ctx.value_types.get(&val) {
                ctx.var_types.insert(name.clone(), *value_type);
            }
            Ok(val)
        }

        HirExpr::BinaryOp(left, op, right) => {
            if matches!(op, BinOp::And | BinOp::Or) {
                let left_val = lower_expr(lir, func, ctx, left)?;
                let tmp_id = func.alloc_value();
                let tmp_var = format!("__sc_{tmp_id}");
                let rhs_block = func.create_block(format!("sc_rhs_{tmp_id}"));
                let merge_block = func.create_block(format!("sc_merge_{tmp_id}"));
                // The result is the operand that decided it, not a boolean.
                func.push_to_block(
                    ctx.current_block,
                    LirInst::StoreVar(tmp_var.clone(), left_val),
                );
                if matches!(op, BinOp::And) {
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::JumpIf(left_val, rhs_block, merge_block),
                    );
                } else {
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::JumpIf(left_val, merge_block, rhs_block),
                    );
                }

                ctx.current_block = rhs_block;
                let right_val = lower_expr(lir, func, ctx, right)?;
                func.push_to_block(
                    ctx.current_block,
                    LirInst::StoreVar(tmp_var.clone(), right_val),
                );
                func.push_to_block(ctx.current_block, LirInst::Jump(merge_block));

                ctx.current_block = merge_block;
                let result = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::LoadVar(result, tmp_var));
                if let (Some(&l), Some(&r)) = (
                    ctx.value_types.get(&left_val),
                    ctx.value_types.get(&right_val),
                ) {
                    ctx.value_types.insert(result, join_types(l, r));
                }
                return Ok(result);
            }

            let left_val = lower_expr(lir, func, ctx, left)?;
            let right_val = lower_expr(lir, func, ctx, right)?;
            let result = func.alloc_value();

            // Get the type of the left operand to determine operation type
            let left_type = ctx
                .value_types
                .get(&left_val)
                .copied()
                .unwrap_or(LirType::I64);
            let right_type = ctx
                .value_types
                .get(&right_val)
                .copied()
                .unwrap_or(LirType::I64);
            let is_float = matches!(left_type, LirType::F32 | LirType::F64)
                || matches!(right_type, LirType::F32 | LirType::F64);

            let inst = match op {
                BinOp::Add => {
                    // For addition, we need to handle both numeric and string concatenation
                    // At LIR level, we don't have full type information, so we check:
                    // 1. If either operand is a String literal -> use str_concat
                    // 2. If left type is marked as Ptr (could be string) -> use str_concat
                    // 3. Otherwise assume numeric
                    let is_string_or_unknown =
                        matches!(left.as_ref(), HirExpr::Literal(HirLiteral::String(_)))
                            || matches!(right.as_ref(), HirExpr::Literal(HirLiteral::String(_)))
                            || matches!(left_type, LirType::Ptr)
                            || matches!(right_type, LirType::Ptr);

                    if is_string_or_unknown {
                        // Use polymorphic str_concat builtin for string concatenation
                        // This also handles numeric values by converting them to strings
                        return emit_dynamic_operation(
                            lir,
                            func,
                            ctx,
                            "add",
                            [left_val, right_val],
                        );
                    }

                    if !is_float {
                        let result = emit_int_binary(
                            lir,
                            func,
                            ctx,
                            op,
                            (left, left_val),
                            (right, right_val),
                        )?;
                        // Two constant untyped integers take the narrowest type
                        // that holds the sum. Keeping the left operand's `u8`
                        // made `typeof(200 + 100)` report `u8` for 300.
                        let sum_ty = match (left.as_ref(), right.as_ref()) {
                            (
                                HirExpr::Literal(HirLiteral::Int(a)),
                                HirExpr::Literal(HirLiteral::Int(b)),
                            ) => a.checked_add(*b).map(literal_int_type),
                            _ => None,
                        };
                        // Untyped variables can add past the left width, so
                        // `typeof` has to read the sum. A declared width stays.
                        let untyped_sum = sum_ty.is_none()
                            && matches!(
                                left_type,
                                LirType::U8 | LirType::U16 | LirType::I8 | LirType::I16
                            )
                            && matches!(
                                (left.as_ref(), right.as_ref()),
                                (HirExpr::LoadVar(_), _) | (_, HirExpr::LoadVar(_))
                            );
                        if let Some(sum_ty) = sum_ty {
                            ctx.value_types.insert(result, sum_ty);
                        } else if !untyped_sum {
                            ctx.value_types.insert(result, left_type);
                        }
                        return Ok(result);
                    }
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::AddF64(result, left_val, right_val),
                    );
                    ctx.value_types.insert(result, LirType::F64);
                    return Ok(result);
                }
                BinOp::Sub => {
                    if matches!(left_type, LirType::Ptr) || matches!(right_type, LirType::Ptr) {
                        return emit_dynamic_operation(
                            lir,
                            func,
                            ctx,
                            "sub",
                            [left_val, right_val],
                        );
                    }
                    if !is_float {
                        let result = emit_int_binary(
                            lir,
                            func,
                            ctx,
                            op,
                            (left, left_val),
                            (right, right_val),
                        )?;
                        ctx.value_types.insert(result, left_type);
                        return Ok(result);
                    }
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::SubF64(result, left_val, right_val),
                    );
                    ctx.value_types.insert(result, LirType::F64);
                    return Ok(result);
                }
                BinOp::Mul => {
                    if ctx.big_values.contains(&left_val) || ctx.big_values.contains(&right_val) {
                        let result = emit_dynamic_operation(
                            lir,
                            func,
                            ctx,
                            "mul",
                            [left_val, right_val],
                        )?;
                        ctx.big_values.insert(result);
                        return Ok(result);
                    }
                    if matches!(left_type, LirType::Ptr) || matches!(right_type, LirType::Ptr) {
                        return emit_dynamic_operation(
                            lir,
                            func,
                            ctx,
                            "mul",
                            [left_val, right_val],
                        );
                    }
                    if !is_float {
                        let result = emit_int_binary(
                            lir,
                            func,
                            ctx,
                            op,
                            (left, left_val),
                            (right, right_val),
                        )?;
                        ctx.value_types.insert(result, left_type);
                        return Ok(result);
                    }
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::MulF64(result, left_val, right_val),
                    );
                    ctx.value_types.insert(result, LirType::F64);
                    return Ok(result);
                }
                BinOp::Div => {
                    // The interpreter keeps `int / int` integral (truncating), so
                    // only fall back to float division when an operand's type is
                    // unknown or floating-point.
                    let is_int = |v: &ValueId| {
                        matches!(
                            ctx.value_types.get(v),
                            Some(
                                LirType::I8
                                    | LirType::I16
                                    | LirType::I32
                                    | LirType::I64
                                    | LirType::U8
                                    | LirType::U16
                                    | LirType::U32
                                    | LirType::U64
                            )
                        )
                    };
                    if is_int(&left_val) && is_int(&right_val) {
                        super::checked_int::check_division(
                            lir,
                            func,
                            ctx,
                            (left, left_val),
                            (right, right_val),
                            false,
                        )?;
                        if let Some(value) = super::checked_int::emit_unsigned_division(
                            func,
                            ctx,
                            (left, left_val),
                            (right, right_val),
                            false,
                        ) {
                            return Ok(value);
                        }
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::DivI64(result, left_val, right_val),
                        );
                        spread_bigint(ctx, result, &[left_val, right_val]);
                        ctx.value_types.insert(result, LirType::I64);
                        return Ok(result);
                    }
                    if !is_float {
                        return emit_dynamic_operation(
                            lir,
                            func,
                            ctx,
                            "__dynamic_div",
                            [left_val, right_val],
                        );
                    }
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(result, "div".to_string(), vec![left_val, right_val]),
                    );
                    ctx.value_types.insert(result, LirType::F64);
                    return Ok(result);
                }
                BinOp::IntDiv => {
                    // Integer division: floor(a / b)
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            result,
                            "int_div".to_string(),
                            vec![left_val, right_val],
                        ),
                    );
                    ctx.value_types.insert(result, LirType::I64);
                    return Ok(result);
                }
                BinOp::Mod if is_float => {
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            result,
                            "__float_mod".to_string(),
                            vec![left_val, right_val],
                        ),
                    );
                    ctx.value_types.insert(result, LirType::F64);
                    return Ok(result);
                }
                BinOp::Mod
                    if matches!(left_type, LirType::Ptr) || matches!(right_type, LirType::Ptr) =>
                {
                    return emit_dynamic_operation(
                        lir,
                        func,
                        ctx,
                        "__dynamic_mod",
                        [left_val, right_val],
                    );
                }
                BinOp::Mod => {
                    if super::checked_int::is_int(ctx, right_val) {
                        super::checked_int::check_division(
                            lir,
                            func,
                            ctx,
                            (left, left_val),
                            (right, right_val),
                            true,
                        )?;
                    }
                    if let Some(value) = super::checked_int::emit_unsigned_division(
                        func,
                        ctx,
                        (left, left_val),
                        (right, right_val),
                        true,
                    ) {
                        return Ok(value);
                    }
                    let inst = LirInst::ModI64(result, left_val, right_val);
                    func.push_to_block(ctx.current_block, inst);
                    spread_bigint(ctx, result, &[left_val, right_val]);
                    ctx.value_types.insert(result, LirType::I64);
                    return Ok(result);
                }
                BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge | BinOp::Eq | BinOp::Ne
                    if matches!(left_type, LirType::Ptr) || matches!(right_type, LirType::Ptr) =>
                {
                    let bname = match op {
                        BinOp::Lt => "lt",
                        BinOp::Le => "le",
                        BinOp::Gt => "gt",
                        BinOp::Ge => "ge",
                        BinOp::Eq => "eq",
                        BinOp::Ne => "ne",
                        _ => unreachable!(),
                    };
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(result, bname.to_string(), vec![left_val, right_val]),
                    );
                    ctx.value_types.insert(result, LirType::Bool);
                    if !matches!(op, BinOp::Eq | BinOp::Ne) {
                        insert_exception_check(lir, func, ctx)?;
                    }
                    return Ok(result);
                }
                BinOp::Lt => {
                    let inst = if is_float {
                        LirInst::CmpLtF64(result, left_val, right_val)
                    } else {
                        let (l, r) = super::checked_int::ordered_operands(
                            func,
                            ctx,
                            (left, left_val),
                            (right, right_val),
                        );
                        LirInst::CmpLtI64(result, l, r)
                    };
                    func.push_to_block(ctx.current_block, inst);
                    ctx.value_types.insert(result, LirType::Bool);
                    return Ok(result);
                }
                BinOp::Le => {
                    let inst = if is_float {
                        LirInst::CmpLeF64(result, left_val, right_val)
                    } else {
                        let (l, r) = super::checked_int::ordered_operands(
                            func,
                            ctx,
                            (left, left_val),
                            (right, right_val),
                        );
                        LirInst::CmpLeI64(result, l, r)
                    };
                    func.push_to_block(ctx.current_block, inst);
                    ctx.value_types.insert(result, LirType::Bool);
                    return Ok(result);
                }
                BinOp::Gt => {
                    let inst = if is_float {
                        LirInst::CmpGtF64(result, left_val, right_val)
                    } else {
                        let (l, r) = super::checked_int::ordered_operands(
                            func,
                            ctx,
                            (left, left_val),
                            (right, right_val),
                        );
                        LirInst::CmpGtI64(result, l, r)
                    };
                    func.push_to_block(ctx.current_block, inst);
                    ctx.value_types.insert(result, LirType::Bool);
                    return Ok(result);
                }
                BinOp::Ge => {
                    let inst = if is_float {
                        LirInst::CmpGeF64(result, left_val, right_val)
                    } else {
                        let (l, r) = super::checked_int::ordered_operands(
                            func,
                            ctx,
                            (left, left_val),
                            (right, right_val),
                        );
                        LirInst::CmpGeI64(result, l, r)
                    };
                    func.push_to_block(ctx.current_block, inst);
                    ctx.value_types.insert(result, LirType::Bool);
                    return Ok(result);
                }
                BinOp::Eq => {
                    let inst = if is_float {
                        LirInst::CmpEqF64(result, left_val, right_val)
                    } else {
                        LirInst::CmpEqI64(result, left_val, right_val)
                    };
                    func.push_to_block(ctx.current_block, inst);
                    ctx.value_types.insert(result, LirType::Bool);
                    return Ok(result);
                }
                BinOp::Ne => {
                    let inst = if is_float {
                        LirInst::CmpNeF64(result, left_val, right_val)
                    } else {
                        LirInst::CmpNeI64(result, left_val, right_val)
                    };
                    func.push_to_block(ctx.current_block, inst);
                    ctx.value_types.insert(result, LirType::Bool);
                    return Ok(result);
                }
                BinOp::StrictEq => {
                    // Strict equality: type and value must match
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            result,
                            "strict_eq".to_string(),
                            vec![left_val, right_val],
                        ),
                    );
                    ctx.value_types.insert(result, LirType::Bool);
                    return Ok(result);
                }
                BinOp::StrictNe => {
                    // Strict inequality: type or value differs
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            result,
                            "strict_ne".to_string(),
                            vec![left_val, right_val],
                        ),
                    );
                    ctx.value_types.insert(result, LirType::Bool);
                    return Ok(result);
                }
                BinOp::And => LirInst::And(result, left_val, right_val),
                BinOp::Or => LirInst::Or(result, left_val, right_val),
                BinOp::NullCoalesce => {
                    // Null coalescing: return left if not null, otherwise right
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            result,
                            "null_coalesce".to_string(),
                            vec![left_val, right_val],
                        ),
                    );
                    return Ok(result);
                }
                BinOp::In => {
                    // Membership test: value in container
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(result, "in".to_string(), vec![left_val, right_val]),
                    );
                    return Ok(result);
                }
                BinOp::Instanceof => {
                    // Check if value is instance of type/class
                    let rhs_val = if let HirExpr::LoadVar(name) = right.as_ref() {
                        if !lir.globals.contains_key(name) && func.get_var(name).is_none() {
                            let s = func.alloc_value();
                            func.push_to_block(
                                ctx.current_block,
                                LirInst::ConstString(s, name.clone()),
                            );
                            s
                        } else {
                            right_val
                        }
                    } else {
                        right_val
                    };
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            result,
                            "instanceof".to_string(),
                            vec![left_val, rhs_val],
                        ),
                    );
                    ctx.value_types.insert(result, LirType::Bool);
                    return Ok(result);
                }
                BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => {
                    super::checked_int::fit_large(
                        lir,
                        func,
                        ctx,
                        (left, left_val),
                        (right, right_val),
                    )?;
                    match op {
                        BinOp::BitAnd => LirInst::BitAnd(result, left_val, right_val),
                        BinOp::BitOr => LirInst::BitOr(result, left_val, right_val),
                        _ => LirInst::BitXor(result, left_val, right_val),
                    }
                }
                BinOp::ShiftLeft | BinOp::ShiftRight => {
                    super::checked_int::check_shift(
                        lir,
                        func,
                        ctx,
                        (left.as_ref(), left_val),
                        (right.as_ref(), right_val),
                    )?;
                    if matches!(op, BinOp::ShiftLeft) {
                        LirInst::Shl(result, left_val, right_val)
                    } else {
                        LirInst::Shr(result, left_val, right_val)
                    }
                }
                BinOp::Pow => {
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            result,
                            "pow_operator".to_string(),
                            vec![left_val, right_val],
                        ),
                    );
                    ctx.value_types.insert(result, LirType::Ptr);
                    return Ok(result);
                }
            };

            func.push_to_block(ctx.current_block, inst);
            Ok(result)
        }

        HirExpr::UnaryOp(op, operand) => {
            let operand_val = lower_expr(lir, func, ctx, operand)?;
            if matches!(op, UnaryOp::Neg)
                && matches!(
                    ctx.int_values.get(&operand_val),
                    Some(LirType::I8 | LirType::I16 | LirType::I32 | LirType::I64)
                )
            {
                let ty = ctx.int_values[&operand_val];
                let zero = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
                return emit_checked(lir, func, ctx, CheckedOp::Sub, zero, operand_val, ty);
            }
            let result = func.alloc_value();
            if matches!(op, UnaryOp::Neg)
                && matches!(ctx.value_types.get(&operand_val), Some(LirType::Ptr))
            {
                let minus_one = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::ConstI64(minus_one, -1));
                return emit_dynamic_operation(lir, func, ctx, "mul", [operand_val, minus_one]);
            }
            if matches!(op, UnaryOp::Neg) {
                spread_bigint(ctx, result, &[operand_val]);
            }

            let inst = match op {
                UnaryOp::Neg => LirInst::NegI64(result, operand_val),
                UnaryOp::Not => LirInst::Not(result, operand_val),
                UnaryOp::BitNot => {
                    let neg_one = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(neg_one, -1));
                    LirInst::BitXor(result, operand_val, neg_one)
                }
                UnaryOp::Typeof => {
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(result, "typeof".to_string(), vec![operand_val]),
                    );
                    return Ok(result);
                }
            };

            func.push_to_block(ctx.current_block, inst);
            Ok(result)
        }

        HirExpr::Call(callee, args, type_args) => {
            let result = func.alloc_value();

            use crate::backends::native::struct_params;
            if let Some(argument) = struct_params::copied_argument(&callee, &args) {
                let argument = lower_expr(lir, func, ctx, argument)?;
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(result, struct_params::COPY.to_string(), vec![argument]),
                );
                if let Some(ty) = ctx.value_types.get(&argument).cloned() {
                    ctx.value_types.insert(result, ty);
                }
                return Ok(result);
            }

            // Constructor chaining: `super(args)` → Parent___ctor__(this, args)
            if is_super_expr(callee.as_ref()) {
                return lower_super_call(lir, func, ctx, "__ctor__", args);
            }

            if let HirExpr::MemberAccess(target, method) = unwrap_hir_expr(callee.as_ref()) {
                // `super.method(args)` via Call(MemberAccess(...))
                if is_super_expr(target) {
                    return lower_super_call(lir, func, ctx, method, args);
                }
                if let HirExpr::LoadVar(name) = unwrap_hir_expr(target) {
                    let qualified = format!("{}::{}", name, method);
                    if let Some((e_name, v_name)) = ctx.enum_variants.get(&qualified).cloned() {
                        return lower_enum_construct(lir, func, ctx, &e_name, &v_name, args);
                    }
                }
            }

            if let HirExpr::LoadVar(name) = unwrap_hir_expr(callee.as_ref()) {
                if let Some((e_name, v_name)) = ctx.enum_variants.get(name).cloned() {
                    return lower_enum_construct(lir, func, ctx, &e_name, &v_name, args);
                }
                // `Set()` / `Set(arr)` / `makeSet(arr)` (also with type args).
                if name == "Set" || name == "makeSet" || name == "make_set" {
                    let result = func.alloc_value();
                    if args.is_empty() {
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(result, "make_set".to_string(), vec![]),
                        );
                    } else if args.len() == 1 {
                        let arr_val = lower_expr(lir, func, ctx, &args[0])?;
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(
                                result,
                                "make_set_from".to_string(),
                                vec![arr_val],
                            ),
                        );
                    } else {
                        let arg_vals: Result<Vec<_>, _> =
                            args.iter().map(|a| lower_expr(lir, func, ctx, a)).collect();
                        let arg_vals = arg_vals?;
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(result, "make_set".to_string(), arg_vals),
                        );
                    }
                    ctx.value_types.insert(result, LirType::Ptr);
                    insert_exception_check(lir, func, ctx)?;
                    return Ok(result);
                }
                // `Array(...)` / `List(...)` constructors (optionally generic).
                if name == "Array" || name == "List" || name == "array" || name == "list" {
                    let result = func.alloc_value();
                    let arg_vals: Result<Vec<_>, _> =
                        args.iter().map(|a| lower_expr(lir, func, ctx, a)).collect();
                    let arg_vals = arg_vals?;
                    // `Array([a,b,c])` → use the array arg directly; `Array(a,b)` packs args.
                    if arg_vals.len() == 1 {
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(result, "array_from".to_string(), arg_vals),
                        );
                    } else {
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(result, "make_array".to_string(), arg_vals),
                        );
                    }
                    ctx.value_types.insert(result, LirType::Ptr);
                    insert_exception_check(lir, func, ctx)?;
                    return Ok(result);
                }
                // `Dict()` / `dict()` / `Map()` → empty dict; one-arg copy/from.
                if name == "Dict"
                    || name == "dict"
                    || name == "Map"
                    || name == "map"
                    || name == "makeDict"
                    || name == "make_dict"
                {
                    let result = func.alloc_value();
                    if args.is_empty() {
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(result, "make_dict".to_string(), vec![]),
                        );
                    } else {
                        let src = lower_expr(lir, func, ctx, &args[0])?;
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(result, "make_dict_from".to_string(), vec![src]),
                        );
                    }
                    ctx.value_types.insert(result, LirType::Ptr);
                    insert_exception_check(lir, func, ctx)?;
                    return Ok(result);
                }
                // Special handling for Promise(executor)
                if name == "Promise" && args.len() == 1 {
                    if let HirExpr::Lambda(params, body, _is_async) = &args[0] {
                        // Generate unique function name for the executor
                        let executor_name = next_lambda_name();

                        // Collect free variables that need to be captured
                        let captured_vars = captured_vars(lir, func, ctx, params, body);

                        // Create LIR parameters - captured vars come first as hidden params
                        let mut lir_params: Vec<(String, LirType)> = captured_vars
                            .iter()
                            .map(|name| (format!("__capture_{}", name), LirType::Ptr))
                            .collect();
                        lir_params.extend(
                            params
                                .iter()
                                .map(|(pname, _ty)| (pname.clone(), LirType::Ptr)),
                        );

                        // Create the executor function
                        let mut executor_func =
                            LirFunction::new(executor_name.clone(), lir_params, LirType::Ptr);
                        let entry_block = executor_func.entry_block;

                        // Set up captured variable mappings
                        for cap_var in captured_vars.iter() {
                            let param_val = executor_func.alloc_value();
                            executor_func.push_to_block(
                                entry_block,
                                LirInst::LoadVar(param_val, format!("__capture_{}", cap_var)),
                            );
                            executor_func.push_to_block(
                                entry_block,
                                LirInst::StoreVar(cap_var.clone(), param_val),
                            );
                            executor_func.set_var(cap_var.clone(), param_val);
                        }

                        // Set up regular parameter mappings
                        for (pname, _) in params.iter() {
                            let param_val = executor_func.alloc_value();
                            executor_func.set_var(pname.clone(), param_val);
                        }

                        // Lower the body statements
                        let mut executor_ctx = LowerCtx {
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
                            drop_kinds: captured_vars
                                .iter()
                                .filter_map(|name| {
                                    ctx.arc_kind(name)?;
                                    Some((name.clone(), ctx.drop_kinds[name]))
                                })
                                .collect(),
                            kept_locals: Default::default(),
                            in_unsafe_context: false,
                            defer_scopes: vec![Vec::new()],
                            drop_scopes: vec![Vec::new()],
                            loop_defer_depths: Vec::new(),
                            try_defer_depths: Vec::new(),
                            suppress_exception_checks: false,
                            boxed_vars: captured_vars
                                .iter()
                                .filter(|v| ctx.boxed_vars.contains(*v))
                                .cloned()
                                .collect(),
                            int_vars: std::collections::HashMap::new(),
                            big_values: std::collections::HashSet::new(),
                            big_vars: std::collections::HashSet::new(),
                            readers: Default::default(),
                            loop_vars: Default::default(),
                            int_values: std::collections::HashMap::new(),
                        };

                        for stmt in body.iter() {
                            lower_stmt(
                                lir,
                                &mut executor_func,
                                &mut executor_ctx,
                                stmt,
                                "executor",
                                None,
                            )?;
                        }

                        // Ensure function has a return
                        if !has_return(&executor_func) {
                            executor_func
                                .push_to_block(executor_ctx.current_block, LirInst::Return(None));
                        }

                        // Add the executor function to the module
                        lir.add_function(executor_func);

                        // Now generate instructions to:
                        // 1. Capture current values of free variables
                        // 2. Create the promise
                        // 3. Create resolve/reject callbacks bound to this promise
                        // 4. Call the executor with captured vars + resolve/reject

                        // Load captured variable values from current scope
                        let mut captured_vals = Vec::new();
                        for cap_var in &captured_vars {
                            let cap_val = func.alloc_value();
                            func.push_to_block(
                                ctx.current_block,
                                LirInst::LoadVar(cap_val, cap_var.clone()),
                            );
                            captured_vals.push(cap_val);
                        }

                        // Create the promise - callbuiltin Promise.new returns Promise(id)
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(result, "Promise.new".to_string(), vec![]),
                        );

                        // Create resolve callback (stores promise id internally)
                        let resolve_val = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(
                                resolve_val,
                                "__make_resolve".to_string(),
                                vec![result],
                            ),
                        );

                        // Create reject callback
                        let reject_val = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(
                                reject_val,
                                "__make_reject".to_string(),
                                vec![result],
                            ),
                        );

                        // Call the executor with captured vars + resolve, reject
                        let mut call_args = captured_vals;
                        call_args.push(resolve_val);
                        call_args.push(reject_val);
                        let _call_result = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::Call(_call_result, executor_name, call_args),
                        );

                        // Check if executor threw an exception and reject the promise if so
                        let check_exc_result = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(
                                check_exc_result,
                                "__check_executor_exception".to_string(),
                                vec![result],
                            ),
                        );

                        return Ok(result);
                    }
                }

                // Regular builtin or function call
                let arg_vals: Result<Vec<_>, _> =
                    args.iter().map(|a| lower_expr(lir, func, ctx, a)).collect();
                let arg_vals = arg_vals?;

                // Special handling for memory operations: alloc(size), free(ptr)
                if let (CHECK_STACK, [HirExpr::Literal(HirLiteral::String(function))]) =
                    (name.as_str(), args.as_slice())
                {
                    let is_low = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(is_low, CHECK_STACK.to_string(), vec![]),
                    );
                    raise_if(lir, func, ctx, is_low, overflow_message(function))?;
                    func.push_to_block(ctx.current_block, LirInst::ConstNull(result));
                    return Ok(result);
                }

                if name == "alloc" || name == "__alloc" {
                    // Check unsafe context
                    if !ctx.in_unsafe_context {
                        return Err(format!(
                            "Memory operation '{}' requires unsafe block. Use: unsafe {{ alloc(...) }}",
                            name
                        ));
                    }

                    // Emit LIR::Alloc instruction instead of CallBuiltin
                    if arg_vals.len() != 1 {
                        return Err(format!(
                            "alloc() expects exactly 1 argument (size), got {}",
                            arg_vals.len()
                        ));
                    }
                    func.push_to_block(ctx.current_block, LirInst::Alloc(result, arg_vals[0]));
                    ctx.value_types.insert(result, LirType::Ptr);
                    insert_exception_check(lir, func, ctx)?;
                    ctx.ptr_elem_sizes.insert(result, 1);
                    return Ok(result);
                }

                if name == "free" || name == "__free" {
                    // Check unsafe context
                    if !ctx.in_unsafe_context {
                        return Err(format!(
                            "Memory operation '{}' requires unsafe block. Use: unsafe {{ free(...) }}",
                            name
                        ));
                    }

                    // Emit LIR::Free instruction
                    if arg_vals.len() != 1 {
                        return Err(format!(
                            "free() expects exactly 1 argument (pointer), got {}",
                            arg_vals.len()
                        ));
                    }
                    // free() returns null in LIR
                    func.push_to_block(ctx.current_block, LirInst::Free(arg_vals[0]));
                    func.push_to_block(ctx.current_block, LirInst::ConstNull(result));
                    return Ok(result);
                }

                if is_builtin(name) {
                    // Check if this is a generic builtin call (like input<u8>())
                    if !type_args.is_empty() {
                        // Use CallBuiltinGeneric with the first type argument
                        let generic_type = type_args[0].clone();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltinGeneric(
                                result,
                                name.clone(),
                                arg_vals,
                                generic_type,
                            ),
                        );
                    } else {
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(result, name.clone(), arg_vals),
                        );
                    }
                    // Track return types for known builtins
                    let return_type = builtin_return_type(name);
                    ctx.value_types.insert(result, return_type);
                    insert_exception_check(lir, func, ctx)?;
                    return Ok(result);
                }

                // Check if this is a variable (parameter, local variable, or decorated function)
                // rather than a statically declared function. If so, use call_indirect
                // because the function is stored in a variable containing a function reference/lambda.
                let is_var = ctx.decorated_fn_names.contains(name)
                    || func.params.iter().any(|(p, _)| p == name)
                    || func.get_var(name).is_some()
                    || ctx.var_types.contains_key(name)
                    || ctx.loop_vars.contains(name)
                    || lir.globals.contains_key(name) && !lir.class_names.contains(name);

                if is_var {
                    let callee_val = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::LoadVar(callee_val, name.clone()),
                    );
                    let mut call_indirect_args = vec![callee_val];
                    call_indirect_args.extend(arg_vals);
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            result,
                            "call_indirect".to_string(),
                            call_indirect_args,
                        ),
                    );
                    insert_exception_check(lir, func, ctx)?;
                } else {
                    // If the callee's last parameter is a rest parameter
                    // ("...name"), pack the extra arguments into an array so
                    // the call matches the callee's ABI (fixed args + rest
                    // array), mirroring the interpreter's binding semantics.
                    let rest_fixed = lir
                        .functions
                        .iter()
                        .find(|f| f.name == *name)
                        .filter(|f| f.has_rest_param)
                        .map(|f| f.params.len() - 1);

                    let mut final_args = if let Some(fixed) = rest_fixed {
                        lower_call_args_with_rest(lir, func, ctx, args, fixed)?
                    } else {
                        arg_vals
                    };

                    let mut arc_temp_args = Vec::new();
                    for (idx, arg_expr) in args.iter().enumerate() {
                        if idx < final_args.len()
                            && let HirExpr::LoadVar(var_name) = arg_expr
                            && ctx.drop_kinds.get(var_name)
                                == Some(&super::core::DropLoweringKind::Shared)
                        {
                            let cloned = func.alloc_value();
                            func.push_to_block(
                                ctx.current_block,
                                LirInst::ArcClone(cloned, final_args[idx]),
                            );
                            ctx.value_types.insert(cloned, LirType::Ptr);
                            final_args[idx] = cloned;
                            arc_temp_args.push(cloned);
                        }
                    }

                    let target_name = if name == "main"
                        && lir.functions.iter().any(|f| f.name == "__user_main")
                    {
                        "__user_main".to_string()
                    } else {
                        name.clone()
                    };

                    func.push_to_block(
                        ctx.current_block,
                        LirInst::Call(result, target_name, final_args),
                    );
                    for cloned in arc_temp_args {
                        func.push_to_block(ctx.current_block, LirInst::ArcDrop(cloned));
                    }
                    if lir.joined_results.contains(name) {
                        ctx.value_types.insert(result, LirType::Ptr);
                    } else if lir.float_results.contains(name) {
                        ctx.value_types.insert(result, LirType::F64);
                    }
                    insert_exception_check(lir, func, ctx)?;
                }
            } else if let HirExpr::MemberAccess(target, method) = callee.as_ref() {
                // Stdlib namespace calls (`Encoding.base64Encode(...)`, `JSON.parse(...)`)
                // lower to qualified builtin names so every backend shares one dispatch
                // path via `create_stdlib()` / the JIT builtin registry.
                if let Some(ns_prefix) = resolve_namespace_prefix(target, &lir.imports) {
                    let builtin_name = format!("{}.{}", ns_prefix, method);
                    let arg_vals: Result<Vec<_>, _> =
                        args.iter().map(|a| lower_expr(lir, func, ctx, a)).collect();
                    let arg_vals = arg_vals?;
                    ctx.value_types
                        .insert(result, namespace_result_type(&builtin_name));
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(result, builtin_name, arg_vals),
                    );
                    insert_exception_check(lir, func, ctx)?;
                    return Ok(result);
                }

                let target_val = lower_expr(lir, func, ctx, target)?;
                match method.as_str() {
                    "metadata_size" => {
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(
                                result,
                                "metadata_size".to_string(),
                                vec![target_val],
                            ),
                        );
                        ctx.value_types.insert(result, LirType::I64);
                    }
                    "capacity" => {
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(result, "capacity".to_string(), vec![target_val]),
                        );
                        ctx.value_types.insert(result, LirType::I64);
                    }
                    "len" => {
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(result, "length".to_string(), vec![target_val]),
                        );
                        ctx.value_types.insert(result, LirType::I64);
                    }
                    "first" => {
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(result, "first".to_string(), vec![target_val]),
                        );
                    }
                    "last" => {
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(result, "last".to_string(), vec![target_val]),
                        );
                    }
                    _ => {
                        let arg_vals: Result<Vec<_>, _> =
                            args.iter().map(|a| lower_expr(lir, func, ctx, a)).collect();
                        let arg_vals = arg_vals?;

                        // If this is a namespaced call on an imported module alias
                        // (e.g. `math.add(2, 3)` where `math` was imported), lower it to
                        // a direct native call to the merged imported function. Imported
                        // modules are compiled into the same module as `main`, so the
                        // function name resolves directly with no interpreter fallback.
                        let is_module_call = matches!(target.as_ref(), HirExpr::LoadVar(name)
                            if lir.imports.contains_key(name))
                            && lir.functions.iter().any(|f| f.name == *method);
                        if is_module_call {
                            func.push_to_block(
                                ctx.current_block,
                                LirInst::Call(result, method.clone(), arg_vals),
                            );
                            insert_exception_check(lir, func, ctx)?;
                        } else {
                            let method_val = func.alloc_value();
                            func.push_to_block(
                                ctx.current_block,
                                LirInst::ConstString(method_val, method.clone()),
                            );
                            let mut call_method_args = vec![target_val, method_val];
                            call_method_args.extend(arg_vals);
                            func.push_to_block(
                                ctx.current_block,
                                LirInst::CallBuiltin(
                                    result,
                                    "__call_method".to_string(),
                                    call_method_args,
                                ),
                            );
                            insert_exception_check(lir, func, ctx)?;
                        }
                    }
                }
            } else {
                // Indirect call - callee is an expression (e.g., m.modAdd, obj.method, fn_var)
                // We need to include the callee value as the first argument to call_indirect
                let callee_val = lower_expr(lir, func, ctx, callee)?;
                let arg_vals: Result<Vec<_>, _> =
                    args.iter().map(|a| lower_expr(lir, func, ctx, a)).collect();
                let arg_vals = arg_vals?;

                // Prepend callee to arguments for call_indirect
                let mut call_indirect_args = vec![callee_val];
                call_indirect_args.extend(arg_vals);
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(result, "call_indirect".to_string(), call_indirect_args),
                );
                insert_exception_check(lir, func, ctx)?;
            }

            Ok(result)
        }

        HirExpr::ArrayLiteral(elements) => {
            // Check if any element is a spread expression
            let has_spread = elements.iter().any(|e| matches!(e, HirExpr::Spread(_)));

            if has_spread {
                // Use spread-aware array construction
                let mut all_vals = Vec::new();
                for elem in elements {
                    if let HirExpr::Spread(inner) = elem {
                        // For spread, get the array value and mark it for spreading
                        let inner_val = lower_expr(lir, func, ctx, inner)?;
                        let marker = func.alloc_value();
                        func.push_to_block(ctx.current_block, LirInst::ConstBool(marker, true));
                        all_vals.push(inner_val);
                        all_vals.push(marker);
                    } else {
                        let elem_val = lower_expr(lir, func, ctx, elem)?;
                        let marker = func.alloc_value();
                        func.push_to_block(ctx.current_block, LirInst::ConstBool(marker, false));
                        all_vals.push(elem_val);
                        all_vals.push(marker);
                    }
                }
                let result = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(result, "make_array_spread".to_string(), all_vals),
                );
                ctx.value_types.insert(result, LirType::Ptr);
                Ok(result)
            } else {
                let elem_vals: Result<Vec<_>, _> = elements
                    .iter()
                    .map(|e| lower_expr(lir, func, ctx, e))
                    .collect();
                let elem_vals = elem_vals?;

                let result = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(result, "make_array".to_string(), elem_vals),
                );
                ctx.value_types.insert(result, LirType::Ptr);
                Ok(result)
            }
        }

        HirExpr::ObjectLiteral(fields) => {
            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "make_object".to_string(), vec![]),
            );
            ctx.value_types.insert(result, LirType::Ptr);

            // Populate the object with fields
            let mut current_obj = result;
            for (key, value) in fields {
                if key == "..." {
                    let spread_expr = match value {
                        HirExpr::Spread(inner) => inner.as_ref(),
                        other => other,
                    };
                    let spread_val = lower_expr(lir, func, ctx, spread_expr)?;
                    let new_obj = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            new_obj,
                            "spread_object".to_string(),
                            vec![current_obj, spread_val],
                        ),
                    );
                    ctx.value_types.insert(new_obj, LirType::Ptr);
                    current_obj = new_obj;
                    continue;
                }

                let key_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstString(key_val, key.clone()),
                );
                let val_val = lower_expr(lir, func, ctx, value)?;
                let new_obj = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(
                        new_obj,
                        "set_field".to_string(),
                        vec![current_obj, key_val, val_val],
                    ),
                );
                ctx.value_types.insert(new_obj, LirType::Ptr);
                current_obj = new_obj;
            }

            Ok(current_obj)
        }

        HirExpr::StructLiteral(name, fields) => {
            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "make_object".to_string(), vec![]),
            );

            // Attach `__struct` so struct instances carry a plain string type
            // tag (`__struct: "Person"`) matching the interpreter and Adesh
            // Native JIT. This keeps `sizeof` and object printing identical
            // across all three engines.
            //
            // Method resolution for `extend on Struct { fn m() }` is handled by
            // `find_method_name` in `runtime_bridge.rs`, which falls back to
            // `__struct` → `{struct}_{method}` mangled lookup (the same mangling
            // `HirStmt::Extend` uses when it compiles `Struct_method`).
            let mut current_obj = result;
            if !name.is_empty() {
                // Use the clean (unmangled) struct name for __struct so that
                // sizeof and printing are identical regardless of whether the
                // struct is defined in the main module or an imported module.
                // link_ast mangles imported struct names to __module_{id}_{name},
                // but __struct should carry the original name.
                // The tag goes on first so a field store can see the declared
                // type. It is moved after the fields once they are stored.
                let clean_name = clean_type_name(&name);
                let struct_key = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstString(struct_key, "__struct".to_string()),
                );
                let struct_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstString(struct_val, clean_name.to_string()),
                );
                let tagged = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(
                        tagged,
                        "set_field".to_string(),
                        vec![current_obj, struct_key, struct_val],
                    ),
                );
                current_obj = tagged;
            }

            // Populate the object with fields
            for (key, value) in fields {
                let key_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstString(key_val, key.clone()),
                );
                let val_val = lower_expr(lir, func, ctx, value)?;
                let new_obj = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(
                        new_obj,
                        "set_field".to_string(),
                        vec![current_obj, key_val, val_val],
                    ),
                );
                current_obj = new_obj;
            }

            if !name.is_empty() {
                let finished = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(finished, "finish_struct".to_string(), vec![current_obj]),
                );
                current_obj = finished;
            }

            Ok(current_obj)
        }

        HirExpr::Index(target, index) => {
            let target_val = lower_expr(lir, func, ctx, target)?;
            let index_val = lower_expr(lir, func, ctx, index)?;
            let result = func.alloc_value();

            // Check if target is a pointer: if target_val's type is Ptr and has elem_size metadata, emit PtrLoad
            let is_ptr = raw_pointer_elem(ctx, target, target_val).is_some();

            if is_ptr {
                // Pointer indexing: use PtrLoad(result, ptr, index)
                func.push_to_block(
                    ctx.current_block,
                    LirInst::PtrLoad(result, target_val, index_val),
                );
                ctx.value_types.insert(result, LirType::I64);
                insert_exception_check(lir, func, ctx)?;
            } else {
                // Regular array/object indexing: use get_index builtin
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(
                        result,
                        "get_index".to_string(),
                        vec![target_val, index_val],
                    ),
                );
                ctx.value_types.insert(result, LirType::Ptr);
                insert_exception_check(lir, func, ctx)?;
            }
            Ok(result)
        }

        HirExpr::MemberAccess(target, field) => {
            if let HirExpr::LoadVar(name) = unwrap_hir_expr(target) {
                let qualified = format!("{}::{}", name, field);
                if let Some((e_name, v_name)) = ctx.enum_variants.get(&qualified).cloned() {
                    return lower_enum_construct(lir, func, ctx, &e_name, &v_name, &[]);
                }
            }
            // Check if this is a namespace member access (e.g., Math.PI, Date.now)
            if let Some(ns_prefix) = resolve_namespace_prefix(target, &lir.imports) {
                let builtin_name = format!("{}.{}", ns_prefix, field);
                let result = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(result, builtin_name.clone(), vec![]),
                );
                ctx.value_types
                    .insert(result, builtin_return_type(&builtin_name));
                return Ok(result);
            }

            // Check if field is an ARC method called as property/member
            let target_val = lower_expr(lir, func, ctx, target)?;
            match field.as_str() {
                "len" | "length" | "capacity" | "metadata_size" if lir.has_count_fields => {
                    use adesh_runtime::native_abi::count;
                    let query = func.alloc_value();
                    let code = match field.as_str() {
                        "capacity" => count::CAPACITY,
                        "metadata_size" => count::METADATA_SIZE,
                        _ => count::LENGTH,
                    };
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(query, code as i64));
                    let name = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::ConstString(name, field.clone()),
                    );
                    let result = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            result,
                            "count_or_field".to_string(),
                            vec![target_val, name, query],
                        ),
                    );
                    ctx.value_types.insert(result, LirType::Ptr);
                    return Ok(result);
                }
                "len" | "length" => {
                    let result = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(result, "length".to_string(), vec![target_val]),
                    );
                    ctx.value_types.insert(result, LirType::I64);
                    return Ok(result);
                }
                "capacity" => {
                    let result = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(result, "capacity".to_string(), vec![target_val]),
                    );
                    ctx.value_types.insert(result, LirType::I64);
                    return Ok(result);
                }
                "metadata_size" => {
                    let result = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(result, "metadata_size".to_string(), vec![target_val]),
                    );
                    ctx.value_types.insert(result, LirType::I64);
                    return Ok(result);
                }
                "strong_count" => {
                    let result = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::ArcStrongCount(result, target_val),
                    );
                    ctx.value_types.insert(result, LirType::I64);
                    return Ok(result);
                }
                "weak_count" => {
                    let result = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::ArcWeakCount(result, target_val),
                    );
                    ctx.value_types.insert(result, LirType::I64);
                    return Ok(result);
                }
                "is_alive" => {
                    let sc = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ArcStrongCount(sc, target_val));
                    let zero = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
                    let result = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::CmpGtI64(result, sc, zero));
                    ctx.value_types.insert(result, LirType::Bool);
                    return Ok(result);
                }
                _ => {}
            }

            let field_val = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstString(field_val, field.clone()),
            );

            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "get_field".to_string(), vec![target_val, field_val]),
            );
            ctx.value_types.insert(result, LirType::Ptr);

            Ok(result)
        }

        HirExpr::Conditional(cond, then_expr, else_expr) => {
            let cond_val = lower_expr(lir, func, ctx, cond)?;

            let then_block = func.create_block("cond_then".to_string());
            let else_block = func.create_block("cond_else".to_string());
            let merge_block = func.create_block("cond_merge".to_string());

            func.push_to_block(
                ctx.current_block,
                LirInst::JumpIf(cond_val, then_block, else_block),
            );

            ctx.current_block = then_block;
            let then_val = lower_expr(lir, func, ctx, then_expr)?;
            let then_end_block = ctx.current_block;
            func.push_to_block(ctx.current_block, LirInst::Jump(merge_block));

            ctx.current_block = else_block;
            let else_val = lower_expr(lir, func, ctx, else_expr)?;
            let else_end_block = ctx.current_block;
            func.push_to_block(ctx.current_block, LirInst::Jump(merge_block));

            ctx.current_block = merge_block;
            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::Phi(
                    result,
                    vec![(then_end_block, then_val), (else_end_block, else_val)],
                ),
            );
            if let (Some(&then_ty), Some(&else_ty)) = (
                ctx.value_types.get(&then_val),
                ctx.value_types.get(&else_val),
            ) {
                ctx.value_types.insert(result, join_types(then_ty, else_ty));
            }

            Ok(result)
        }

        HirExpr::Lambda(params, body, is_async) => {
            // Generate unique function name for this lambda
            let lambda_name = next_lambda_name();

            // Collect free variables that need to be captured
            // Variables of the module have one place, which every function
            // reads and writes.
            let is_top_level = func.name == "__top_level_wrapper";
            let captured = captured_vars(lir, func, ctx, params, body);
            let (captured_vars, module_vars): (Vec<_>, Vec<_>) =
                captured.into_iter().partition(|name| {
                    !lir.globals.contains_key(name)
                        || ctx.boxed_vars.contains(name)
                        || !is_top_level && func.get_var(name).is_some()
                });

            // Create LIR parameters - captured vars come first as hidden params
            let mut lir_params: Vec<(String, LirType)> = captured_vars
                .iter()
                .map(|name| (format!("__capture_{}", name), LirType::Ptr))
                .collect();
            // The variable of a shared parameter has the cell, so the value
            // needs another name.
            let shared = super::functions::compute_boxed_vars(body);
            let passed_as = |name: &String| {
                if shared.contains(name) {
                    format!("__passed_{name}")
                } else {
                    name.clone()
                }
            };
            lir_params.extend(
                params
                    .iter()
                    .map(|(name, _ty)| (passed_as(name), LirType::Ptr)),
            );

            // Create a new function for this lambda
            let mut lambda_func =
                LirFunction::new(lambda_name.clone(), lir_params.clone(), LirType::Ptr);
            let entry_block = lambda_func.entry_block;

            // Set up captured variable mappings - load from hidden params and store to regular names.
            // Float captures travel boxed, so unbox them once to their outer type.
            let mut capture_types = Vec::new();
            for cap_var in captured_vars.iter() {
                let param_val = lambda_func.alloc_value();
                lambda_func.push_to_block(
                    entry_block,
                    LirInst::LoadVar(param_val, format!("__capture_{}", cap_var)),
                );
                let float_ty = if ctx.boxed_vars.contains(cap_var) {
                    None
                } else {
                    match ctx.var_types.get(cap_var) {
                        Some(LirType::F64) => Some(("f64", LirType::F64)),
                        Some(LirType::F32) => Some(("f32", LirType::F32)),
                        _ => None,
                    }
                };
                let bound = if let Some((cast, ty)) = float_ty {
                    let unboxed = lambda_func.alloc_value();
                    lambda_func.push_to_block(
                        entry_block,
                        LirInst::CallBuiltin(unboxed, cast.to_string(), vec![param_val]),
                    );
                    capture_types.push((cap_var.clone(), unboxed, ty));
                    unboxed
                } else {
                    param_val
                };
                lambda_func.push_to_block(entry_block, LirInst::StoreVar(cap_var.clone(), bound));
                lambda_func.set_var(cap_var.clone(), bound);
            }

            // Set up regular parameter mappings
            for (name, _) in params.iter() {
                let param_val = lambda_func.alloc_value();
                lambda_func.set_var(name.clone(), param_val);
            }

            // Lower the body statements
            let mut lambda_ctx = LowerCtx {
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
                drop_kinds: captured_vars
                    .iter()
                    .filter_map(|name| {
                        ctx.arc_kind(name)?;
                        Some((name.clone(), ctx.drop_kinds[name]))
                    })
                    .collect(),
                kept_locals: Default::default(),
                in_unsafe_context: false,
                defer_scopes: vec![Vec::new()],
                drop_scopes: vec![Vec::new()],
                loop_defer_depths: Vec::new(),
                try_defer_depths: Vec::new(),
                suppress_exception_checks: false,
                // Captured cells must keep unboxing/assignment semantics inside
                // the lambda (the capture param is the cell handle). So must
                // what this lambda shares with those inside it.
                boxed_vars: captured_vars
                    .iter()
                    .filter(|v| ctx.boxed_vars.contains(*v))
                    .cloned()
                    .chain(shared.iter().cloned())
                    .collect(),
                int_vars: std::collections::HashMap::new(),
                big_values: std::collections::HashSet::new(),
                big_vars: std::collections::HashSet::new(),
                readers: Default::default(),
                loop_vars: Default::default(),
                int_values: std::collections::HashMap::new(),
            };
            for (name, value, ty) in capture_types {
                lambda_ctx.value_types.insert(value, ty);
                lambda_ctx.var_types.insert(name, ty);
            }
            // The place holds the bits of a float, so its type matters here too.
            for name in module_vars {
                if let Some(ty @ (LirType::F64 | LirType::F32)) = ctx.var_types.get(&name) {
                    lambda_ctx.var_types.insert(name, *ty);
                }
            }
            for (name, ty) in params.iter() {
                let ty = match ty.as_ref() {
                    ty if is_untyped(ty) => LirType::Ptr,
                    ty => hir_type_to_lir(ty),
                };
                lambda_ctx.var_types.insert(name.clone(), ty);
                super::functions::share_parameter(
                    &mut lambda_func,
                    &lambda_ctx,
                    name,
                    &passed_as(name),
                );
            }

            // If the body is a single expression statement, capture its value as the return
            // value instead of discarding it (HirStmt::Expr drops the result).
            let single_expr_ret = if body.len() == 1 {
                if let HirStmt::Expr(expr) = &body[0] {
                    Some(lower_expr(lir, &mut lambda_func, &mut lambda_ctx, expr)?)
                } else {
                    None
                }
            } else {
                None
            };

            for (i, stmt) in body.iter().enumerate() {
                let lambda_loc = format!("lambda.{}", i);
                if single_expr_ret.is_some() && matches!(stmt, HirStmt::Expr(_)) {
                    continue;
                }
                lower_stmt(
                    lir,
                    &mut lambda_func,
                    &mut lambda_ctx,
                    stmt,
                    &lambda_loc,
                    None,
                )?;
            }

            // Ensure function has a return
            if !has_return(&lambda_func) {
                match single_expr_ret {
                    Some(val) => {
                        lambda_func
                            .push_to_block(lambda_ctx.current_block, LirInst::Return(Some(val)));
                    }
                    None => {
                        lambda_func.push_to_block(lambda_ctx.current_block, LirInst::Return(None));
                    }
                }
            }

            // Add the lambda function to the module
            lir.add_function(lambda_func);

            // Return a reference to the function with captured variable names and async flag
            let result = func.alloc_value();
            ctx.record_arc_captures(func, result, &captured_vars);
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstFunc(result, lambda_name, captured_vars, *is_async),
            );
            Ok(result)
        }

        // Handle new HIR expressions
        HirExpr::MethodCall(obj, method, args) => {
            if adesh_runtime::weak_instance::is_operation(method) {
                let receiver = lower_expr(lir, func, ctx, obj)?;
                let name = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstString(name, method.clone()),
                );
                let result = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(result, "__call_method".to_string(), vec![receiver, name]),
                );
                ctx.value_types.insert(result, LirType::Ptr);
                if let HirExpr::MethodCall(_, inner, _) = &**obj
                    && let Some((release, _)) = adesh_runtime::weak_instance::mixed_ownership(inner)
                {
                    let unused = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(unused, release.to_string(), vec![receiver]),
                    );
                }
                insert_exception_check(lir, func, ctx)?;
                return Ok(result);
            }
            // `super.method(args)` → Parent_method(this, args)
            if is_super_expr(obj) {
                return lower_super_call(lir, func, ctx, method, args);
            }
            if let HirExpr::LoadVar(name) = unwrap_hir_expr(obj) {
                let symbol = format!("{name}__static_{method}");
                if lir.static_methods.contains(&symbol) {
                    let callee = Box::new(HirExpr::LoadVar(symbol));
                    let call = HirExpr::Call(callee, args.clone(), Vec::new());
                    return lower_expr(lir, func, ctx, &call);
                }
                let qualified = format!("{}::{}", name, method);
                if let Some((e_name, v_name)) = ctx.enum_variants.get(&qualified).cloned() {
                    return lower_enum_construct(lir, func, ctx, &e_name, &v_name, args);
                }
                if let Some((e_name, v_name)) = ctx.enum_variants.get(method).cloned() {
                    return lower_enum_construct(lir, func, ctx, &e_name, &v_name, args);
                }
            }
            if method == "mock" {
                let is_ns = match obj.as_ref() {
                    HirExpr::LoadVar(v) => v == "input" || v == "Input",
                    _ => false,
                };
                let arg_vals: Result<Vec<_>, _> =
                    args.iter().map(|a| lower_expr(lir, func, ctx, a)).collect();
                let arg_vals = arg_vals?;
                let dummy = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(dummy, "input.mock".to_string(), arg_vals),
                );
                if is_ns {
                    let null_val = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstNull(null_val));
                    return Ok(null_val);
                } else {
                    return lower_expr(lir, func, ctx, obj);
                }
            }

            // Check if this is a namespace method call (e.g., Math.random(), Math.floor(x))
            if let Some(ns_prefix) = resolve_namespace_prefix(obj, &lir.imports) {
                let builtin_name = format!("{}.{}", ns_prefix, method);
                let arg_vals: Result<Vec<_>, _> =
                    args.iter().map(|a| lower_expr(lir, func, ctx, a)).collect();
                let arg_vals = arg_vals?;

                let result = func.alloc_value();
                ctx.value_types
                    .insert(result, namespace_result_type(&builtin_name));
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(result, builtin_name, arg_vals),
                );
                insert_exception_check(lir, func, ctx)?;
                return Ok(result);
            }

            // Regular object method call
            let obj_val = lower_expr(lir, func, ctx, obj)?;
            if let (Some(operation), [arg]) = (
                adesh_runtime::explicit_int::ExplicitIntOp::from_method(method),
                args.as_slice(),
            ) && (super::checked_int::is_int(ctx, obj_val)
                || !lir
                    .functions
                    .iter()
                    .any(|f| f.name.ends_with(&format!("_{method}"))))
            {
                let arg_val = lower_expr(lir, func, ctx, arg)?;
                return super::checked_int::emit_explicit(
                    lir,
                    func,
                    ctx,
                    method,
                    operation,
                    (obj, obj_val),
                    arg_val,
                );
            }
            // Check for array and ARC handle builtin methods
            match method.as_str() {
                "strong_count" | "weak_count" | "is_alive" | "upgrade"
                    if matches!(method_kind(lir, method), Method::Declared)
                        && !matches!(&**obj, HirExpr::LoadVar(name) if ctx.arc_kind(name).is_some()) =>
                    {}
                "metadata_size" => {
                    let result = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(result, "metadata_size".to_string(), vec![obj_val]),
                    );
                    ctx.value_types.insert(result, LirType::I64);
                    return Ok(result);
                }
                "capacity" => {
                    let result = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(result, "capacity".to_string(), vec![obj_val]),
                    );
                    ctx.value_types.insert(result, LirType::I64);
                    return Ok(result);
                }
                "len" => {
                    let result = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(result, "length".to_string(), vec![obj_val]),
                    );
                    ctx.value_types.insert(result, LirType::I64);
                    return Ok(result);
                }
                "first" => {
                    let result = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(result, "first".to_string(), vec![obj_val]),
                    );
                    return Ok(result);
                }
                "last" => {
                    let result = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(result, "last".to_string(), vec![obj_val]),
                    );
                    return Ok(result);
                }
                "strong_count" => {
                    let result = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ArcStrongCount(result, obj_val));
                    ctx.value_types.insert(result, LirType::I64);
                    return Ok(result);
                }
                "weak_count" => {
                    let result = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ArcWeakCount(result, obj_val));
                    ctx.value_types.insert(result, LirType::I64);
                    return Ok(result);
                }
                "is_alive" => {
                    let sc = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ArcStrongCount(sc, obj_val));
                    let zero = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
                    let result = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::CmpGtI64(result, sc, zero));
                    ctx.value_types.insert(result, LirType::Bool);
                    return Ok(result);
                }
                "upgrade" => {
                    let result = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ArcClone(result, obj_val));
                    ctx.value_types.insert(result, LirType::Ptr);
                    return Ok(result);
                }
                _ => {}
            }

            let arg_vals: Vec<ValueId> = match method.as_str() {
                "map" | "filter" => {
                    if let Some(cb) = args.get(0) {
                        let cb_val = lower_expr(lir, func, ctx, cb)?;
                        vec![cb_val]
                    } else {
                        let null_fn = func.alloc_value();
                        func.push_to_block(ctx.current_block, LirInst::ConstNull(null_fn));
                        vec![null_fn]
                    }
                }
                "reduce" => {
                    let cb_val = if let Some(cb) = args.get(0) {
                        lower_expr(lir, func, ctx, cb)?
                    } else {
                        let null_fn = func.alloc_value();
                        func.push_to_block(ctx.current_block, LirInst::ConstNull(null_fn));
                        null_fn
                    };
                    let init_val = if let Some(init) = args.get(1) {
                        lower_expr(lir, func, ctx, init)?
                    } else {
                        let zero = func.alloc_value();
                        func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
                        zero
                    };
                    vec![cb_val, init_val]
                }
                _ => {
                    let vals: Result<Vec<_>, _> =
                        args.iter().map(|a| lower_expr(lir, func, ctx, a)).collect();
                    vals?
                }
            };

            let result = func.alloc_value();

            // Use __call_method which will check for extended methods first, then builtin methods
            let method_name_val = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstString(method_name_val, method.clone()),
            );
            let mut method_call_args = vec![obj_val, method_name_val];
            method_call_args.extend(arg_vals);
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "__call_method".to_string(), method_call_args),
            );
            ctx.value_types.insert(result, LirType::Ptr);
            insert_exception_check(lir, func, ctx)?;
            // `jit_call_method` / `aot_call_method` already update the receiver
            // handle in place for mutating array methods while returning a
            // fresh handle, so rebinding `var_name = result` would alias `a`
            // and `b` in `let b = a.insert(...); b.remove(...)`.
            super::statements::write_back_nested(lir, func, ctx, obj, obj_val)?;
            Ok(result)
        }

        HirExpr::DictLiteral(entries) => {
            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "make_dict".to_string(), vec![]),
            );
            for (key, val) in entries {
                let key_val = lower_expr(lir, func, ctx, key)?;
                let val_val = lower_expr(lir, func, ctx, val)?;
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(
                        result,
                        "dict_set".to_string(),
                        vec![result, key_val, val_val],
                    ),
                );
            }
            Ok(result)
        }

        HirExpr::SetLiteral(elements) => {
            let elem_vals: Result<Vec<_>, _> = elements
                .iter()
                .map(|e| lower_expr(lir, func, ctx, e))
                .collect();
            let elem_vals = elem_vals?;

            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "make_set".to_string(), elem_vals),
            );
            Ok(result)
        }

        HirExpr::TupleLiteral(elements) => {
            let elem_vals: Result<Vec<_>, _> = elements
                .iter()
                .map(|e| lower_expr(lir, func, ctx, e))
                .collect();
            let elem_vals = elem_vals?;

            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "make_tuple".to_string(), elem_vals),
            );
            Ok(result)
        }

        HirExpr::SetMember(obj, field, value) => {
            let obj_val = lower_expr(lir, func, ctx, obj)?;
            let val_val = lower_expr(lir, func, ctx, value)?;
            let field_val = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstString(field_val, field.clone()),
            );

            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(
                    result,
                    "set_field".to_string(),
                    vec![obj_val, field_val, val_val],
                ),
            );

            // Store the modified object back to the variable if obj is a simple variable
            if let HirExpr::LoadVar(var_name) = obj.as_ref() {
                let name = var_name.clone();
                func.push_to_block(ctx.current_block, LirInst::StoreVar(name.clone(), result));
                func.set_var(name, result);
            } else {
                super::statements::write_back_nested(lir, func, ctx, obj, result)?;
            }
            if lir.narrow_fields.owners(field).is_some() {
                insert_exception_check(lir, func, ctx)?;
            }

            Ok(val_val)
        }

        HirExpr::NewInstance(class_name, args) => {
            let normalized = class_name.replace('.', "::");
            if let Some((e_name, v_name)) = ctx
                .enum_variants
                .get(&normalized)
                .or_else(|| ctx.enum_variants.get(class_name))
                .cloned()
            {
                return lower_enum_construct(lir, func, ctx, &e_name, &v_name, args);
            }

            let arg_vals: Result<Vec<_>, _> =
                args.iter().map(|a| lower_expr(lir, func, ctx, a)).collect();
            let arg_vals = arg_vals?;

            let is_net_builtin = !lir.exports.classes.contains_key(class_name)
                && crate::backends::common::builtins::net_bridge::is_net_or_url_class_name(
                    class_name,
                );

            // Add the class name as first argument
            let class_name_val = func.alloc_value();

            // For Date and built-in net/URL classes, emit the class name string directly
            if class_name == "Date" || is_net_builtin {
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstString(class_name_val, class_name.clone()),
                );
            } else {
                // For user classes, load the class object from the variable
                func.push_to_block(
                    ctx.current_block,
                    LirInst::LoadVar(class_name_val, class_name.clone()),
                );
            }

            let result = func.alloc_value();
            // Try specific constructor first (like __new_Date), fall back to generic
            let builtin_name = if class_name == "Date" {
                "__new_Date".to_string()
            } else if is_net_builtin {
                "__new_net_class".to_string()
            } else {
                "__new_class".to_string()
            };

            if builtin_name == "__new_Date" {
                // Date doesn't need class name
                let mut all_args = vec![class_name_val];
                all_args.extend(arg_vals);
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(result, builtin_name, all_args[1..].to_vec()),
                );
            } else if is_net_builtin {
                let mut all_args = vec![class_name_val];
                all_args.extend(arg_vals);
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(result, builtin_name, all_args),
                );
            } else {
                // User class: allocate instance, then call `{Class}___ctor__(this, args)`
                // so Cranelift/LIR engines match Interpreter/Adesh constructor semantics.
                // `__new_class` only receives the class handle (no ctor args).
                //
                // Emit the ctor call even when the mangled function is not yet in
                // `lir.functions` (e.g. `fn main` is lowered before class bodies):
                // the Cranelift/native backends resolve all module functions later.
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(result, builtin_name, vec![class_name_val]),
                );
                for (field, value) in inherited_defaults(lir, class_name) {
                    let value = lower_expr(lir, func, ctx, &value)?;
                    let is_narrow = lir.narrow_fields.kind_in(class_name, &field).is_some();
                    let key = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstString(key, field));
                    // Changes the new instance in place.
                    let updated = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            updated,
                            "set_field".to_string(),
                            vec![result, key, value],
                        ),
                    );
                    if is_narrow {
                        insert_exception_check(lir, func, ctx)?;
                    }
                }
                let ctor_candidates = [
                    format!("{class_name}___ctor__"),
                    format!("{class_name}_constructor"),
                    format!("{class_name}_{class_name}"),
                    format!("{class_name}_init"),
                ];
                let ctor = ctor_candidates
                    .iter()
                    .find(|c| lir.functions.iter().any(|f| f.name == **c))
                    .cloned()
                    .or_else(|| {
                        // `fn main` may lower before class methods are appended;
                        // still emit the standard mangled ctor when metadata
                        // says this class declares one.
                        if lir.class_ctors.contains(class_name) {
                            Some(format!("{class_name}___ctor__"))
                        } else {
                            None
                        }
                    });
                if let Some(ctor) = ctor {
                    let ctor_ret = func.alloc_value();
                    let mut ctor_args = vec![result];
                    ctor_args.extend(arg_vals);
                    func.push_to_block(ctx.current_block, LirInst::Call(ctor_ret, ctor, ctor_args));
                    let abort_ret = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            abort_ret,
                            "jit_abort_class_if_exception".to_string(),
                            vec![result],
                        ),
                    );
                    insert_exception_check(lir, func, ctx)?;
                } else {
                    let finish_ret = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            finish_ret,
                            "jit_finish_class".to_string(),
                            vec![result],
                        ),
                    );
                }
            }
            Ok(result)
        }

        HirExpr::This => {
            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::LoadVar(result, "this".to_string()),
            );
            ctx.value_types.insert(result, LirType::Ptr);
            Ok(result)
        }

        HirExpr::Super => {
            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::LoadVar(result, "super".to_string()),
            );
            Ok(result)
        }

        HirExpr::Await(inner) => {
            // Lower the inner expression first (should evaluate to a Promise)
            let promise_val = lower_expr(lir, func, ctx, inner)?;

            // Call the await builtin which blocks until the promise is settled
            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "await".to_string(), vec![promise_val]),
            );

            // If we're inside a try block, check for exception and jump to catch if needed
            if let Some(catch_target) = ctx.catch_block {
                let has_exc = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(has_exc, "__has_exception".to_string(), vec![]),
                );

                // Create a continuation block for when there's no exception
                let continue_block = func.create_block("await_continue".to_string());
                func.push_to_block(
                    ctx.current_block,
                    LirInst::JumpIf(has_exc, catch_target, continue_block),
                );
                ctx.current_block = continue_block;
            }

            Ok(result)
        }

        HirExpr::Spawn(inner) => {
            // Lower the inner expression (should be a function call)
            let task_val = lower_expr(lir, func, ctx, inner)?;

            // Call the spawn builtin which creates a new task
            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "spawn".to_string(), vec![task_val]),
            );
            Ok(result)
        }

        HirExpr::Range(start, end, inclusive) => {
            let start_val = lower_range_bound(lir, func, ctx, start)?;
            let end_val = lower_range_bound(lir, func, ctx, end)?;
            let inclusive_val = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstBool(inclusive_val, *inclusive),
            );

            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(
                    result,
                    "range".to_string(),
                    vec![start_val, end_val, inclusive_val],
                ),
            );
            Ok(result)
        }

        HirExpr::Spread(inner) => {
            let inner_val = lower_expr(lir, func, ctx, inner)?;

            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "spread".to_string(), vec![inner_val]),
            );
            Ok(result)
        }

        HirExpr::OptionalGet(inner, field) => {
            let inner_val = lower_expr(lir, func, ctx, inner)?;

            // Register the field name as a string constant
            let field_val = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstString(field_val, field.clone()),
            );

            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(
                    result,
                    "optional_get".to_string(),
                    vec![inner_val, field_val],
                ),
            );
            Ok(result)
        }

        HirExpr::NonNull(inner) => {
            let inner_val = lower_expr(lir, func, ctx, inner)?;

            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "nonnull".to_string(), vec![inner_val]),
            );
            Ok(result)
        }

        HirExpr::Update(target, is_increment, is_prefix)
            if !matches!(**target, HirExpr::LoadVar(_)) =>
        {
            let Some(store) = target.step(*is_increment) else {
                return Err("`++` and `--` of this expression are not supported".to_string());
            };
            let old = lower_expr(lir, func, ctx, target)?;
            super::statements::lower_stmt(lir, func, ctx, &store, "", None)?;
            if *is_prefix {
                lower_expr(lir, func, ctx, target)
            } else {
                Ok(old)
            }
        }

        HirExpr::Update(target, is_increment, is_prefix) => {
            // Get the current value of the target
            let target_val = lower_expr(lir, func, ctx, target)?;

            // Create the increment/decrement amount
            let one_val = func.alloc_value();
            func.push_to_block(ctx.current_block, LirInst::ConstI64(one_val, 1));

            let op = if *is_increment {
                CheckedOp::Add
            } else {
                CheckedOp::Sub
            };
            let is_float = matches!(
                ctx.value_types.get(&target_val),
                Some(LirType::F32 | LirType::F64)
            );
            let new_val = if is_float {
                let result = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    match op {
                        CheckedOp::Add => LirInst::AddF64(result, target_val, one_val),
                        _ => LirInst::SubF64(result, target_val, one_val),
                    },
                );
                ctx.value_types.insert(result, LirType::F64);
                result
            } else if ctx.value_types.get(&target_val) == Some(&LirType::Ptr) {
                // Any value, as in `x + 1`.
                let name = if *is_increment { "add" } else { "sub" };
                emit_dynamic_operation(lir, func, ctx, name, [target_val, one_val])?
            } else {
                let ty = ctx
                    .int_values
                    .get(&target_val)
                    .copied()
                    .unwrap_or(LirType::I64);
                emit_checked(lir, func, ctx, op, target_val, one_val, ty)?
            };

            // Store back to the variable (if target is a variable)
            if let HirExpr::LoadVar(var_name) = target.as_ref() {
                if ctx.boxed_vars.contains(var_name) {
                    let cell = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::LoadVar(cell, var_name.clone()));
                    let zero = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
                    let updated = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            updated,
                            "set_index".to_string(),
                            vec![cell, zero, new_val],
                        ),
                    );
                    let _ = updated;
                } else {
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::StoreVar(var_name.clone(), new_val),
                    );
                    func.set_var(var_name.clone(), new_val);
                }
            }

            // Return the appropriate value based on prefix/postfix
            if *is_prefix {
                Ok(new_val)
            } else {
                Ok(target_val)
            }
        }

        HirExpr::Match(scrutinee, arms) => lower_match_expr(lir, func, ctx, scrutinee, arms),

        HirExpr::Format(inner, spec) => {
            // Format expressions: evaluate inner value and apply format spec
            let inner_val = lower_expr(lir, func, ctx, inner)?;
            let spec_val = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstString(spec_val, spec.clone()),
            );
            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "format".to_string(), vec![inner_val, spec_val]),
            );
            Ok(result)
        }

        // Memory model expressions
        HirExpr::BorrowImmut(inner) => {
            // Borrow immutable: enforce via builtin
            let inner_val = lower_expr(lir, func, ctx, inner)?;
            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "borrow_immut".to_string(), vec![inner_val]),
            );
            ctx.value_types.insert(result, LirType::Ptr);
            Ok(result)
        }

        // Variables hold values here, so a write through the borrow would
        // change a copy. The native backend passes the variable's address.
        HirExpr::BorrowMut(_) | HirExpr::Borrow(_, true) => Err(
            "mutable borrows are not supported by the Cranelift engine; \
             use `adesh run --adesh-njit` or `adesh build`"
                .to_string(),
        ),

        HirExpr::Borrow(inner, false) => {
            let inner_val = lower_expr(lir, func, ctx, inner)?;
            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(result, "borrow_immut".to_string(), vec![inner_val]),
            );
            ctx.value_types.insert(result, LirType::Ptr);
            Ok(result)
        }

        HirExpr::Deref(ptr) => {
            let ptr_val = lower_expr(lir, func, ctx, ptr)?;
            if raw_pointer_elem(ctx, ptr, ptr_val).is_some() {
                let zero = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
                ctx.value_types.insert(zero, LirType::I64);
                let result = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::PtrLoad(result, ptr_val, zero));
                ctx.value_types.insert(result, LirType::I64);
                insert_exception_check(lir, func, ctx)?;
                return Ok(result);
            }
            // A borrow is the value it names.
            Ok(ptr_val)
        }

        HirExpr::Share(inner) => {
            // Create shared reference (ARC)
            let inner_val = lower_expr(lir, func, ctx, inner)?;
            let result = func.alloc_value();
            func.push_to_block(ctx.current_block, LirInst::ArcNew(result, inner_val));
            ctx.value_types.insert(result, LirType::Ptr);
            Ok(result)
        }

        HirExpr::Downgrade(shared) => {
            // Create weak reference from shared reference
            let shared_val = lower_expr(lir, func, ctx, shared)?;
            let result = func.alloc_value();
            func.push_to_block(ctx.current_block, LirInst::WeakNew(result, shared_val));
            ctx.value_types.insert(result, LirType::Ptr);
            Ok(result)
        }

        HirExpr::Alloc(elem_ty, size) => {
            // Allocate `size` elements, not `size` bytes.  The heap ABI takes
            // total bytes plus the element width used by pointer indexing.
            let size_val = lower_expr(lir, func, ctx, size)?;
            let elem_size = elem_size_from_hir_type(elem_ty)? as i64;
            let total_size = if elem_size == 1 {
                size_val
            } else {
                let width = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::ConstI64(width, elem_size));
                emit_checked(
                    lir,
                    func,
                    ctx,
                    CheckedOp::Mul,
                    size_val,
                    width,
                    LirType::I64,
                )?
            };
            let result = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::AllocTyped(result, total_size, elem_size),
            );
            ctx.value_types.insert(result, LirType::Ptr);
            insert_exception_check(lir, func, ctx)?;
            // Track the element size for this pointer value for later use in Index lowering
            ctx.ptr_elem_sizes.insert(result, elem_size);
            Ok(result)
        }

        HirExpr::Free(ptr) => {
            // Free allocated memory with unsafe block
            let ptr_val = lower_expr(lir, func, ctx, ptr)?;
            func.push_to_block(ctx.current_block, LirInst::Free(ptr_val));
            let result = func.alloc_value();
            func.push_to_block(ctx.current_block, LirInst::ConstNull(result));
            Ok(result)
        }

        HirExpr::Move(inner) => {
            // Move expression - evaluate inner (ownership transfer)
            lower_expr(lir, func, ctx, inner)
        }

        HirExpr::AssignTuple(names, target) => {
            if let HirExpr::TupleLiteral(elems) = target.as_ref() {
                // Evaluate all RHS elements before storing so `x, y = y, x` swaps cleanly.
                let mut vals = Vec::with_capacity(elems.len());
                for elem in elems {
                    vals.push(lower_expr(lir, func, ctx, elem)?);
                }
                let mut last_val = vals.last().copied().unwrap_or_else(|| {
                    let v = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstNull(v));
                    v
                });
                for (name, &val) in names.iter().zip(vals.iter()) {
                    if ctx.boxed_vars.contains(name) {
                        let cell_val = if let Some(v) = func.get_var(name) {
                            v
                        } else {
                            let v = func.alloc_value();
                            func.push_to_block(
                                ctx.current_block,
                                LirInst::LoadVar(v, name.clone()),
                            );
                            v
                        };
                        let idx_zero = func.alloc_value();
                        func.push_to_block(ctx.current_block, LirInst::ConstI64(idx_zero, 0));
                        let dummy = func.alloc_value();
                        func.push_to_block(
                            ctx.current_block,
                            LirInst::CallBuiltin(
                                dummy,
                                "set_index".to_string(),
                                vec![cell_val, idx_zero, val],
                            ),
                        );
                    } else {
                        func.push_to_block(ctx.current_block, LirInst::StoreVar(name.clone(), val));
                        func.set_var(name.clone(), val);
                    }
                    last_val = val;
                }
                Ok(last_val)
            } else {
                let tuple_val = lower_expr(lir, func, ctx, target)?;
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
                Ok(tuple_val)
            }
        }

        HirExpr::AssignObject(properties, target) => {
            let val = lower_expr(lir, func, ctx, target)?;
            for (name, alias) in properties {
                let target_var = alias.as_ref().unwrap_or(name);
                func.push_to_block(
                    ctx.current_block,
                    LirInst::StoreVar(target_var.clone(), val),
                );
            }
            Ok(val)
        }
    }
}

/// Give variables the value and type back that they had before an arm of a
/// `match` used their names.
fn restore_hidden(
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    hidden: &[(String, ValueId, Option<LirType>)],
) {
    for (name, value, ty) in hidden {
        func.push_to_block(ctx.current_block, LirInst::StoreVar(name.clone(), *value));
        func.set_var(name.clone(), *value);
        match ty {
            Some(ty) => ctx.var_types.insert(name.clone(), *ty),
            None => ctx.var_types.remove(name),
        };
    }
}

fn lower_match_expr(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    scrutinee: &HirExpr,
    arms: &[(HirPattern, HirExpr)],
) -> Result<ValueId, String> {
    let scrut_val = lower_expr(lir, func, ctx, scrutinee)?;

    if arms.is_empty() {
        let result = func.alloc_value();
        func.push_to_block(ctx.current_block, LirInst::ConstNull(result));
        return Ok(result);
    }

    let merge_block = func.create_block("match_merge".to_string());
    let mut phi_sources: Vec<(super::super::BlockId, ValueId)> = Vec::with_capacity(arms.len() + 1);
    let mut arm_types: Vec<Option<LirType>> = Vec::with_capacity(arms.len());

    for (idx, arm) in arms.iter().enumerate() {
        let (mut pattern, mut arm_expr) = arm.clone();
        let arm_body_block = func.create_block(format!("match_arm_{}", idx));
        crate::backends::native::scalar_structs::rename_arm(
            &mut pattern,
            &mut arm_expr,
            arm_body_block as usize,
        );
        let next_check_block = func.create_block(format!("match_next_{}", idx));

        // An arm that could not be renamed keeps its names, so that what they
        // hide has to be put back.
        let mut names = Vec::new();
        crate::backends::native::scalar_structs::pattern_names(&pattern, &mut names);
        let mut hidden = Vec::new();
        for name in names {
            if func.get_var(&name).is_some() {
                let value = func.alloc_value();
                func.push_to_block(ctx.current_block, LirInst::LoadVar(value, name.clone()));
                let ty = ctx.var_types.get(&name).copied();
                if let Some(ty) = ty {
                    ctx.value_types.insert(value, ty);
                }
                hidden.push((name, value, ty));
            }
        }

        lower_pattern_match(
            func,
            ctx,
            scrut_val,
            &pattern,
            arm_body_block,
            next_check_block,
        )?;

        ctx.current_block = arm_body_block;
        let arm_val = lower_expr(lir, func, ctx, &arm_expr)?;
        restore_hidden(func, ctx, &hidden);
        let arm_end_block = ctx.current_block;
        func.push_to_block(ctx.current_block, LirInst::Jump(merge_block));
        phi_sources.push((arm_end_block, arm_val));
        arm_types.push(ctx.value_types.get(&arm_val).copied());

        ctx.current_block = next_check_block;
        restore_hidden(func, ctx, &hidden);
    }

    // Fallback when no arm matched at runtime
    let nothing = func.alloc_value();
    func.push_to_block(ctx.current_block, LirInst::ConstNull(nothing));
    let default_val = if is_exhaustive(ctx, arms) {
        nothing
    } else {
        // The null is a value like those of the arms, not a constant that
        // leaves the type of the result to them.
        let null = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::CallBuiltin(null, "optional_get".to_string(), vec![nothing, nothing]),
        );
        ctx.value_types.insert(null, LirType::Ptr);
        arm_types.push(Some(LirType::Ptr));
        null
    };
    let default_end_block = ctx.current_block;
    func.push_to_block(ctx.current_block, LirInst::Jump(merge_block));
    phi_sources.push((default_end_block, default_val));

    // Place the merge block after every arm block in layout order. Backends
    // compile blocks in layout order and infer a phi's type from its already
    // compiled sources; the merge block was created before the arms, so
    // without this the phi would be typed before any source was seen.
    if let Some(pos) = func.blocks.iter().position(|b| b.id == merge_block) {
        let block = func.blocks.remove(pos);
        func.blocks.push(block);
    }

    ctx.current_block = merge_block;
    let result = func.alloc_value();
    func.push_to_block(ctx.current_block, LirInst::Phi(result, phi_sources));
    // Give the phi the joined type of its arms so consumers (print,
    // let-bindings) do not misinterpret e.g. string pointers as integers.
    if let Some(ty) = arm_types
        .iter()
        .copied()
        .reduce(|a, b| Some(join_types(a?, b?)))
        .flatten()
    {
        ctx.value_types.insert(result, ty);
    }
    Ok(result)
}

/// Whether some arm is taken for every value of the type that `arms` match.
fn is_exhaustive(ctx: &LowerCtx, arms: &[(HirPattern, HirExpr)]) -> bool {
    let accepts_all =
        |pattern: &HirPattern| matches!(pattern, HirPattern::Wildcard | HirPattern::Variable(_));
    let mut covered = HashSet::new();
    let mut enum_name = None;
    for (pattern, _) in arms {
        match pattern {
            HirPattern::Wildcard | HirPattern::Variable(_) => return true,
            HirPattern::EnumVariant(name, parts) if parts.iter().all(accepts_all) => {
                let variant = name.rsplit([':', '.']).next().unwrap_or(name);
                let owner = name[..name.len() - variant.len()].trim_end_matches([':', '.']);
                if *enum_name.get_or_insert(owner) != owner {
                    return false;
                }
                covered.insert(variant);
            }
            _ => {}
        }
    }
    let Some(owner) = enum_name else { return false };
    let all: HashSet<_> = ctx
        .enum_variants
        .values()
        .filter(|(name, _)| name == owner)
        .map(|(_, variant)| variant.as_str())
        .collect();
    !all.is_empty() && all.is_subset(&covered)
}

/// Emit semantic value equality for pattern matching.
///
/// Pattern checks must not use raw `CmpEqI64`: scrutinees are often tagged
/// runtime handles (boxed ints, strings from `get_field`, enum tags) while
/// pattern literals are raw constants / C-string pointers. Routing through
/// the `eq` builtin matches interpreter `ops::equals` / `runtime_eq`.
fn emit_pattern_value_eq(
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    left: ValueId,
    right: ValueId,
) -> ValueId {
    let cond = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(cond, "eq".to_string(), vec![left, right]),
    );
    ctx.value_types.insert(cond, LirType::Bool);
    cond
}

fn lower_pattern_match(
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    scrut_val: ValueId,
    pattern: &HirPattern,
    on_match: super::super::BlockId,
    on_fail: super::super::BlockId,
) -> Result<(), String> {
    match pattern {
        HirPattern::Wildcard => {
            func.push_to_block(ctx.current_block, LirInst::Jump(on_match));
            Ok(())
        }
        HirPattern::Variable(name) => {
            func.push_to_block(
                ctx.current_block,
                LirInst::StoreVar(name.clone(), scrut_val),
            );
            func.set_var(name.clone(), scrut_val);
            match ctx.value_types.get(&scrut_val) {
                Some(&ty) => ctx.var_types.insert(name.clone(), ty),
                None => ctx.var_types.remove(name),
            };
            func.push_to_block(ctx.current_block, LirInst::Jump(on_match));
            Ok(())
        }
        HirPattern::Literal(lit) => {
            let lit_val = func.alloc_value();
            match lit {
                HirLiteral::Int(i) | HirLiteral::I64(i) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(lit_val, *i));
                }
                HirLiteral::I8(i) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(lit_val, *i as i64));
                }
                HirLiteral::I16(i) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(lit_val, *i as i64));
                }
                HirLiteral::I32(i) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(lit_val, *i as i64));
                }
                HirLiteral::U8(u) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(lit_val, *u as i64));
                }
                HirLiteral::U16(u) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(lit_val, *u as i64));
                }
                HirLiteral::U32(u) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(lit_val, *u as i64));
                }
                HirLiteral::U64(u) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(lit_val, *u as i64));
                }
                HirLiteral::I128(v) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI128(lit_val, *v));
                }
                HirLiteral::U128(v) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstU128(lit_val, *v));
                }
                HirLiteral::Float(f) | HirLiteral::F64(f) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstF64(lit_val, *f));
                }
                HirLiteral::F32(f) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstF32(lit_val, *f));
                }
                HirLiteral::Bool(b) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstBool(lit_val, *b));
                }
                HirLiteral::String(s) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstString(lit_val, s.clone()));
                }
                HirLiteral::Char(c) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(lit_val, *c as i64));
                }
                HirLiteral::Null => {
                    func.push_to_block(ctx.current_block, LirInst::ConstNull(lit_val));
                }
                HirLiteral::BigInt(b) => {
                    func.push_to_block(ctx.current_block, LirInst::ConstBigInt(lit_val, b.clone()));
                }
            }
            let cond = emit_pattern_value_eq(func, ctx, scrut_val, lit_val);
            func.push_to_block(ctx.current_block, LirInst::JumpIf(cond, on_match, on_fail));
            Ok(())
        }
        HirPattern::Or(left, right) => {
            let try_right = func.create_block("match_or_right".to_string());
            lower_pattern_match(func, ctx, scrut_val, left, on_match, try_right)?;
            ctx.current_block = try_right;
            lower_pattern_match(func, ctx, scrut_val, right, on_match, on_fail)
        }
        HirPattern::EnumVariant(name, sub_pats) => {
            let (expected_enum, expected_variant) = if let Some((e, v)) = name.split_once("::") {
                (Some(e), v)
            } else if let Some((e, v)) = name.split_once('.') {
                (Some(e), v)
            } else {
                (None, name.as_str())
            };

            if let Some(enum_name) = expected_enum {
                let enum_key = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstString(enum_key, "__enum".to_string()),
                );
                let actual_enum = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::CallBuiltin(
                        actual_enum,
                        "get_field".to_string(),
                        vec![scrut_val, enum_key],
                    ),
                );
                let expected_enum_val = func.alloc_value();
                func.push_to_block(
                    ctx.current_block,
                    LirInst::ConstString(expected_enum_val, enum_name.to_string()),
                );
                let enum_eq = emit_pattern_value_eq(func, ctx, actual_enum, expected_enum_val);
                let check_tag_block = func.create_block("match_enum_tag".to_string());
                func.push_to_block(
                    ctx.current_block,
                    LirInst::JumpIf(enum_eq, check_tag_block, on_fail),
                );
                ctx.current_block = check_tag_block;
            }

            let tag_key = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstString(tag_key, "tag".to_string()),
            );
            let actual_tag = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(
                    actual_tag,
                    "get_field".to_string(),
                    vec![scrut_val, tag_key],
                ),
            );
            let expected_tag_val = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstString(expected_tag_val, expected_variant.to_string()),
            );
            let tag_eq = emit_pattern_value_eq(func, ctx, actual_tag, expected_tag_val);

            if sub_pats.is_empty() {
                func.push_to_block(
                    ctx.current_block,
                    LirInst::JumpIf(tag_eq, on_match, on_fail),
                );
                return Ok(());
            }

            let payload_block = func.create_block("match_enum_payload".to_string());
            func.push_to_block(
                ctx.current_block,
                LirInst::JumpIf(tag_eq, payload_block, on_fail),
            );
            ctx.current_block = payload_block;

            let val_key = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::ConstString(val_key, "value".to_string()),
            );
            let payload_val = func.alloc_value();
            func.push_to_block(
                ctx.current_block,
                LirInst::CallBuiltin(
                    payload_val,
                    "get_field".to_string(),
                    vec![scrut_val, val_key],
                ),
            );
            // It can be a value of any type.
            ctx.value_types.insert(payload_val, LirType::Ptr);

            if sub_pats.len() == 1 {
                lower_pattern_match(func, ctx, payload_val, &sub_pats[0], on_match, on_fail)
            } else {
                for (i, sub_pat) in sub_pats.iter().enumerate() {
                    let idx_val = func.alloc_value();
                    func.push_to_block(ctx.current_block, LirInst::ConstI64(idx_val, i as i64));
                    let elem_val = func.alloc_value();
                    func.push_to_block(
                        ctx.current_block,
                        LirInst::CallBuiltin(
                            elem_val,
                            "get_index".to_string(),
                            vec![payload_val, idx_val],
                        ),
                    );
                    ctx.value_types.insert(elem_val, LirType::Ptr);
                    let next_elem_block = if i + 1 == sub_pats.len() {
                        on_match
                    } else {
                        func.create_block(format!("match_enum_elem_{}", i + 1))
                    };
                    lower_pattern_match(func, ctx, elem_val, sub_pat, next_elem_block, on_fail)?;
                    if i + 1 < sub_pats.len() {
                        ctx.current_block = next_elem_block;
                    }
                }
                Ok(())
            }
        }
    }
}

/// Narrowest integer type that holds an untyped literal, matching `typeof`.
fn literal_int_type(n: i64) -> LirType {
    if n >= 0 {
        if n <= u8::MAX as i64 {
            LirType::U8
        } else if n <= u16::MAX as i64 {
            LirType::U16
        } else if n <= u32::MAX as i64 {
            LirType::U32
        } else {
            LirType::U64
        }
    } else if n >= i8::MIN as i64 {
        LirType::I8
    } else if n >= i16::MIN as i64 {
        LirType::I16
    } else if n >= i32::MIN as i64 {
        LirType::I32
    } else {
        LirType::I64
    }
}

/// The number that `value` holds, converted to `how`; see
/// [`adesh_runtime::native_abi::aot_to_number`]. A value whose type is known
/// stays as it is.
fn untyped_to_number(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    value: ValueId,
    how: u64,
) -> Result<ValueId, String> {
    use adesh_runtime::words::kind;
    // A parameter without annotation counts as an integer here, but may hold
    // anything. The next stage looks at what is known about the word.
    let may_be_untyped = match ctx.value_types.get(&value) {
        None | Some(LirType::Ptr) => true,
        Some(LirType::I64) => !ctx.int_values.contains_key(&value),
        _ => false,
    };
    if !may_be_untyped {
        return Ok(value);
    }
    let how_val = func.alloc_value();
    func.push_to_block(ctx.current_block, LirInst::ConstI64(how_val, how as i64));
    let is_float = matches!(how, kind::F64 | kind::F32);
    let name = if is_float { "to_float" } else { "to_integer" };
    let word = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(word, format!("__{name}"), vec![value, how_val]),
    );
    let ty = if is_float { LirType::F64 } else { LirType::I64 };
    ctx.value_types.insert(word, ty);
    insert_exception_check(lir, func, ctx)?;
    Ok(word)
}

/// The bound of a range, as a whole number if it has no static type.
pub(super) fn lower_range_bound(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    bound: &HirExpr,
) -> Result<ValueId, String> {
    use adesh_runtime::{native_abi::RANGE_BOUND, words::kind};
    let value = lower_expr(lir, func, ctx, bound)?;
    untyped_to_number(lir, func, ctx, value, kind::INT | RANGE_BOUND)
}
