//! Checked integer arithmetic.
//!
//! Integer results that do not fit their type raise `integer overflow`, and
//! a value that does not fit the declared type of its destination raises a
//! range error. The rules for operand types match the native backend, see
//! `backends/native/checked_int.rs`.

use super::super::{CheckedOp, LirFunction, LirInst, LirModule, LirType, ValueId};
use super::core::LowerCtx;
use super::functions::insert_exception_check;
use crate::parsing::hir::{BinOp, HirExpr, HirLiteral, HirType, UnaryOp};
use adesh_runtime::explicit_int::ExplicitIntOp;

/// Builtin behind the wrapping and saturating methods. Its last argument is
/// the constant from [`ExplicitIntOp::code`].
const EXPLICIT_INT_BUILTIN: &str = "__explicit_int_op";
/// The same for `u64`, whose results are printed and compared unsigned.
const EXPLICIT_U64_BUILTIN: &str = "__explicit_u64_op";

/// Smallest and largest value of an integer type of at most 64 bits.
fn int_range(ty: LirType) -> Option<(i128, i128)> {
    Some(match ty {
        LirType::I8 => (i8::MIN.into(), i8::MAX.into()),
        LirType::I16 => (i16::MIN.into(), i16::MAX.into()),
        LirType::I32 => (i32::MIN.into(), i32::MAX.into()),
        LirType::I64 => (i64::MIN.into(), i64::MAX.into()),
        LirType::U8 => (0, u8::MAX.into()),
        LirType::U16 => (0, u16::MAX.into()),
        LirType::U32 => (0, u32::MAX.into()),
        LirType::U64 => (0, u64::MAX.into()),
        _ => return None,
    })
}

fn contains(outer: LirType, inner: LirType) -> bool {
    match (int_range(outer), int_range(inner)) {
        (Some((ol, oh)), Some((il, ih))) => ol <= il && ih <= oh,
        _ => false,
    }
}

/// The checked integer type a type annotation asks for.
pub(super) fn declared_int(ty: &HirType) -> Option<LirType> {
    Some(match ty {
        HirType::Int | HirType::I64 => LirType::I64,
        HirType::I8 => LirType::I8,
        HirType::I16 => LirType::I16,
        HirType::I32 => LirType::I32,
        HirType::U8 => LirType::U8,
        HirType::U16 => LirType::U16,
        HirType::U32 => LirType::U32,
        HirType::U64 => LirType::U64,
        _ => return None,
    })
}

fn type_name(ty: LirType) -> &'static str {
    match ty {
        LirType::I8 => "i8",
        LirType::I16 => "i16",
        LirType::I32 => "i32",
        LirType::U8 => "u8",
        LirType::U16 => "u16",
        LirType::U32 => "u32",
        LirType::U64 => "u64",
        _ => "i64",
    }
}

/// An unsuffixed integer constant, which takes the type of the other operand.
fn constant(expr: &HirExpr) -> Option<i128> {
    match expr {
        HirExpr::Literal(HirLiteral::Int(n)) => Some(i128::from(*n)),
        HirExpr::UnaryOp(UnaryOp::Neg, inner) => constant(inner).map(|n| -n),
        _ => None,
    }
}

/// Whether `value` is known to be a raw integer.
pub(super) fn is_int(ctx: &LowerCtx, value: ValueId) -> bool {
    ctx.int_values.contains_key(&value)
        || ctx
            .value_types
            .get(&value)
            .is_some_and(|ty| int_range(*ty).is_some())
}

/// The declared integer type of a value. `value_types` is no help here: it
/// also holds the smallest type an untyped literal fits.
fn value_type(ctx: &LowerCtx, value: ValueId) -> LirType {
    ctx.int_values.get(&value).copied().unwrap_or(LirType::I64)
}

fn operand_type(ctx: &LowerCtx, (expr, value): (&HirExpr, ValueId)) -> LirType {
    match expr {
        HirExpr::Literal(HirLiteral::I8(_)) => LirType::I8,
        HirExpr::Literal(HirLiteral::I16(_)) => LirType::I16,
        HirExpr::Literal(HirLiteral::I32(_)) => LirType::I32,
        HirExpr::Literal(HirLiteral::U8(_)) => LirType::U8,
        HirExpr::Literal(HirLiteral::U16(_)) => LirType::U16,
        HirExpr::Literal(HirLiteral::U32(_)) => LirType::U32,
        HirExpr::Literal(HirLiteral::U64(_)) => LirType::U64,
        _ => value_type(ctx, value),
    }
}

fn result_type(ctx: &LowerCtx, l: (&HirExpr, ValueId), r: (&HirExpr, ValueId)) -> LirType {
    let fits = |n: i128, ty| int_range(ty).is_some_and(|(lo, hi)| lo <= n && n <= hi);
    match (constant(l.0), constant(r.0)) {
        (Some(_), Some(_)) => LirType::I64,
        (Some(n), None) if fits(n, operand_type(ctx, r)) => operand_type(ctx, r),
        (None, Some(n)) if fits(n, operand_type(ctx, l)) => operand_type(ctx, l),
        (None, None) => {
            let (a, b) = (operand_type(ctx, l), operand_type(ctx, r));
            if contains(a, b) {
                a
            } else if contains(b, a) {
                b
            } else {
                LirType::I64
            }
        }
        _ => LirType::I64,
    }
}

/// Raise `message` when `failed` is true.
pub(super) fn raise_if(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    failed: ValueId,
    message: String,
) -> Result<(), String> {
    let raise = func.create_block("int_error".to_string());
    let next = func.create_block("int_ok".to_string());
    func.push_to_block(ctx.current_block, LirInst::JumpIf(failed, raise, next));
    ctx.current_block = raise;
    let text = func.alloc_value();
    func.push_to_block(raise, LirInst::ConstString(text, message));
    let ignored = func.alloc_value();
    func.push_to_block(
        raise,
        LirInst::CallBuiltin(ignored, "__throw".to_string(), vec![text]),
    );
    insert_exception_check(lir, func, ctx)?;
    func.push_to_block(ctx.current_block, LirInst::Jump(next));
    ctx.current_block = next;
    Ok(())
}

/// `a op b` in type `ty`.
pub(super) fn emit_checked(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    op: CheckedOp,
    a: ValueId,
    b: ValueId,
    ty: LirType,
) -> Result<ValueId, String> {
    let dst = func.alloc_value();
    let overflow = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CheckedInt {
            op,
            dst,
            overflow,
            a,
            b,
            ty,
        },
    );
    ctx.value_types.insert(overflow, LirType::Bool);
    ctx.int_values.insert(dst, ty);
    spread_bigint(ctx, dst, &[a, b]);
    raise_if(lir, func, ctx, overflow, "integer overflow".to_string())?;
    Ok(dst)
}

/// Raise the errors of `left / right`: a zero divisor, and the smallest value
/// divided by -1. The machine instruction would trap. For `left % right` only
/// the first one is an error.
pub(super) fn check_division(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    left: (&HirExpr, ValueId),
    right: (&HirExpr, ValueId),
    remainder: bool,
) -> Result<(), String> {
    if constant(right.0).is_some_and(|n| n > 0) {
        return Ok(());
    }
    let equals = |func: &mut LirFunction, ctx: &mut LowerCtx, n: i64| {
        let constant = func.alloc_value();
        func.push_to_block(ctx.current_block, LirInst::ConstI64(constant, n));
        let equal = func.alloc_value();
        func.push_to_block(
            ctx.current_block,
            LirInst::CmpEqI64(equal, right.1, constant),
        );
        ctx.value_types.insert(equal, LirType::Bool);
        equal
    };
    let zero = equals(func, ctx, 0);
    raise_if(lir, func, ctx, zero, "Division by zero".to_string())?;
    let ty = result_type(ctx, left, right);
    if remainder || !int_range(ty).is_some_and(|(lo, _)| lo < 0) || !is_int(ctx, left.1) {
        return Ok(());
    }
    let minus_one = equals(func, ctx, -1);
    let negate = func.create_block("divide_by_minus_one".to_string());
    let divide = func.create_block("divide".to_string());
    func.push_to_block(
        ctx.current_block,
        LirInst::JumpIf(minus_one, negate, divide),
    );
    ctx.current_block = negate;
    // Multiplying by -1 overflows exactly when dividing by it does.
    emit_checked(lir, func, ctx, CheckedOp::Mul, left.1, right.1, ty)?;
    func.push_to_block(ctx.current_block, LirInst::Jump(divide));
    ctx.current_block = divide;
    Ok(())
}

/// Raise the errors of `left << right` and `left >> right`: the count has to be
/// less than the width of the left operand. The machine instruction would trap.
pub(super) fn check_shift(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    left: (&HirExpr, ValueId),
    right: (&HirExpr, ValueId),
) -> Result<(), String> {
    let width = match operand_type(ctx, left) {
        LirType::I8 | LirType::U8 => 8,
        LirType::I16 | LirType::U16 => 16,
        LirType::I32 | LirType::U32 => 32,
        _ => 64,
    };
    if constant(right.0).is_some_and(|n| (0..width).contains(&n)) {
        return Ok(());
    }
    let largest = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::ConstI64(largest, width as i64 - 1),
    );
    let too_large = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CmpGtI64(too_large, right.1, largest),
    );
    let zero = func.alloc_value();
    func.push_to_block(ctx.current_block, LirInst::ConstI64(zero, 0));
    let negative = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CmpLtI64(negative, right.1, zero),
    );
    for failed in [too_large, negative] {
        ctx.value_types.insert(failed, LirType::Bool);
        let message = adesh_runtime::native_abi::shift_error(width as u32);
        raise_if(lir, func, ctx, failed, message.to_string())?;
    }
    Ok(())
}

/// `left / right` or `left % right` if that is unsigned 64-bit arithmetic,
/// which differs from signed. `check_division` has checked the divisor.
pub(super) fn emit_unsigned_division(
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    left: (&HirExpr, ValueId),
    right: (&HirExpr, ValueId),
    remainder: bool,
) -> Option<ValueId> {
    if !is_unsigned_word(ctx, left, right) {
        return None;
    }
    let (dst, overflow) = (func.alloc_value(), func.alloc_value());
    let op = match remainder {
        true => CheckedOp::URem,
        false => CheckedOp::UDiv,
    };
    func.push_to_block(
        ctx.current_block,
        LirInst::CheckedInt {
            op,
            dst,
            overflow,
            a: left.1,
            b: right.1,
            ty: LirType::U64,
        },
    );
    ctx.value_types.insert(overflow, LirType::Bool);
    ctx.value_types.insert(dst, LirType::U64);
    ctx.int_values.insert(dst, LirType::U64);
    Some(dst)
}

/// Whether both operands are integers that are compared and divided as `u64`.
fn is_unsigned_word(ctx: &LowerCtx, left: (&HirExpr, ValueId), right: (&HirExpr, ValueId)) -> bool {
    is_int(ctx, left.1)
        && is_int(ctx, right.1)
        && matches!(result_type(ctx, left, right), LirType::U64)
}

/// The operands of a signed comparison that orders `left` and `right`. Two
/// `u64` have the order of their words with the top bit flipped.
pub(super) fn ordered_operands(
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    left: (&HirExpr, ValueId),
    right: (&HirExpr, ValueId),
) -> (ValueId, ValueId) {
    if !is_unsigned_word(ctx, left, right) {
        return (left.1, right.1);
    }
    let top = func.alloc_value();
    func.push_to_block(ctx.current_block, LirInst::ConstI64(top, i64::MIN));
    let mut flip = |value| {
        let flipped = func.alloc_value();
        func.push_to_block(ctx.current_block, LirInst::BitXor(flipped, value, top));
        ctx.value_types.insert(flipped, LirType::I64);
        flipped
    };
    (flip(left.1), flip(right.1))
}

/// `left op right` for two integer operands that are already lowered.
pub(super) fn emit_int_binary(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    op: &BinOp,
    left: (&HirExpr, ValueId),
    right: (&HirExpr, ValueId),
) -> Result<ValueId, String> {
    let ty = result_type(ctx, left, right);
    let op = match op {
        BinOp::Add => CheckedOp::Add,
        BinOp::Sub => CheckedOp::Sub,
        BinOp::Mul => CheckedOp::Mul,
        _ => return Err(format!("{op:?} is not checked integer arithmetic")),
    };
    emit_checked(lir, func, ctx, op, left.1, right.1, ty)
}

/// Arithmetic with a BigInt makes a BigInt.
pub(super) fn spread_bigint(ctx: &mut LowerCtx, result: ValueId, operands: &[ValueId]) {
    if operands.iter().any(|v| ctx.big_values.contains(v)) {
        ctx.big_values.insert(result);
    }
}

/// Note what the untyped variable `name` holds after a store of `value`.
pub(super) fn note_bigint_store(ctx: &mut LowerCtx, name: &str, value: ValueId) {
    // Other paths may have stored something else, so it is never taken back.
    if ctx.big_values.contains(&value) {
        ctx.big_vars.insert(name.to_string());
    }
}

/// Check that `value` fits the declared type of variable `name`.
pub(super) fn check_store(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    name: &str,
    value: ValueId,
) -> Result<(), String> {
    match ctx.int_vars.get(name).copied() {
        Some(ty) => check_fits(lir, func, ctx, value, ty),
        None => {
            note_bigint_store(ctx, name, value);
            Ok(())
        }
    }
}

/// Check that the integer `value` fits `ty`. Values that are not known to be
/// integers are left to the dynamic conversions.
pub(super) fn check_fits(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    value: ValueId,
    ty: LirType,
) -> Result<(), String> {
    let known = is_int(ctx, value);
    let Some((lo, hi)) = int_range(ty) else {
        return Ok(());
    };
    // A BigInt is not a word yet: the check turns it into one.
    let is_big = ctx.big_values.remove(&value);
    if !known || !is_big && contains(ty, value_type(ctx, value)) {
        return Ok(());
    }
    let failed = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::IntOutOfRange {
            overflow: failed,
            value,
            ty,
        },
    );
    ctx.value_types.insert(failed, LirType::Bool);
    let message = format!("value is out of range for {} ({lo}..{hi})", type_name(ty));
    raise_if(lir, func, ctx, failed, message)
}

/// A BigInt in a bit operation takes the type of the other operand.
pub(super) fn fit_large(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    left: (&HirExpr, ValueId),
    right: (&HirExpr, ValueId),
) -> Result<(), String> {
    let is_big = |value: &ValueId| ctx.big_values.contains(value);
    match (is_big(&left.1), is_big(&right.1)) {
        (true, false) => {
            let ty = operand_type(ctx, right);
            check_fits(lir, func, ctx, left.1, ty)
        }
        (false, true) => {
            let ty = operand_type(ctx, left);
            check_fits(lir, func, ctx, right.1, ty)
        }
        _ => Ok(()),
    }
}

/// Lower `left.wrapping_add(right)` and its relatives.
pub(super) fn emit_explicit(
    lir: &mut LirModule,
    func: &mut LirFunction,
    ctx: &mut LowerCtx,
    method: &str,
    operation: ExplicitIntOp,
    left: (&HirExpr, ValueId),
    right: ValueId,
) -> Result<ValueId, String> {
    if !is_int(ctx, left.1) || !is_int(ctx, right) {
        return Err(format!(
            "`{method}` needs operands with a static integer type"
        ));
    }
    let ty = operand_type(ctx, left);
    check_fits(lir, func, ctx, right, ty)?;
    let code = operation.code(type_name(ty)).expect("integer type");
    let code_value = func.alloc_value();
    func.push_to_block(ctx.current_block, LirInst::ConstI64(code_value, code));
    let builtin = match ty {
        LirType::U64 => EXPLICIT_U64_BUILTIN,
        _ => EXPLICIT_INT_BUILTIN,
    };
    let dst = func.alloc_value();
    func.push_to_block(
        ctx.current_block,
        LirInst::CallBuiltin(dst, builtin.to_string(), vec![left.1, right, code_value]),
    );
    ctx.int_values.insert(dst, ty);
    ctx.value_types.insert(dst, ty);
    Ok(dst)
}
