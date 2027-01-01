//! Arithmetic instruction lowering for Cranelift AOT backend
//!
//! This module handles translation of LIR arithmetic instructions into Cranelift IR.
//! Supports integer arithmetic, floating-point operations, logical operations,
//! and bitwise operations.
//!
//! # Supported Operations
//!
//! ## Integer Arithmetic (I64)
//! - `AddI64`, `SubI64`, `MulI64`, `DivI64`, `ModI64`
//! - `NegI64`
//!
//! ## Floating-Point Arithmetic (F64)
//! - `AddF64`, `SubF64`, `MulF64`, `DivF64`
//! - `NegF64`
//!
//! ## Logical Operations (Boolean)
//! - `And`, `Or`, `Not`
//!
//! ## Bitwise Operations
//! - `BitAnd`, `BitOr`, `BitXor`
//! - `Shl` (Shift Left), `Shr` (Shift Right)
//!
//! Fixed-width integer operands keep their lane width: results are masked
//! (unsigned) or sign-extended (signed), `Shr` selects the arithmetic or
//! logical native instruction from operand signedness, and out-of-range shift
//! counts trap instead of relying on undefined native shift behavior.

use cranelift::prelude::*;
use std::collections::HashMap;

use crate::backends::aot::cranelift::AotValueType;
use crate::backends::aot::lir::{LirInst, ValueId};
use crate::backends::common::lir::{CheckedOp, LirType};

/// Fixed-width lane info for native bitwise lowering: `(bits, is_signed)`.
///
/// `None` for 128-bit and untracked values, which keep the legacy 64-bit path.
fn native_width(ty: Option<&AotValueType>) -> Option<(u32, bool)> {
    match ty? {
        AotValueType::U8 => Some((8, false)),
        AotValueType::U16 => Some((16, false)),
        AotValueType::U32 => Some((32, false)),
        AotValueType::U64 => Some((64, false)),
        AotValueType::I8 => Some((8, true)),
        AotValueType::I16 => Some((16, true)),
        AotValueType::I32 => Some((32, true)),
        AotValueType::I64 | AotValueType::Int => Some((64, true)),
        _ => None,
    }
}

/// Mask a value to its fixed width (no-op on 64-bit lanes).
fn mask_to_width(builder: &mut FunctionBuilder, v: Value, width: u32) -> Value {
    if width >= 64 {
        v
    } else {
        let m = builder
            .ins()
            .iconst(types::I64, ((1u64 << width) - 1) as i64);
        builder.ins().band(v, m)
    }
}

/// Sign-extend the low `width` bits into the full 64-bit lane (no-op at 64).
fn sign_extend(builder: &mut FunctionBuilder, v: Value, width: u32) -> Value {
    if width >= 64 {
        v
    } else {
        let up = builder.ins().iconst(types::I64, (64 - width) as i64);
        let shifted = builder.ins().ishl(v, up);
        builder.ins().sshr(shifted, up)
    }
}

/// The full 64-bit lane of an integer, which can be in a narrower register.
fn to_lane(builder: &mut FunctionBuilder, v: Value, ty: Option<&AotValueType>) -> Value {
    let class = builder.func.dfg.value_type(v);
    if !class.is_int() || class.bits() >= 64 {
        v
    } else if native_width(ty).is_some_and(|(_, signed)| signed) {
        builder.ins().sextend(types::I64, v)
    } else {
        builder.ins().uextend(types::I64, v)
    }
}

/// Out-of-range shift counts trap instead of producing undefined native shifts.
fn trap_shift_overflow(builder: &mut FunctionBuilder, count: Value, width: u32) {
    let limit = builder.ins().iconst(types::I64, width as i64);
    let overflow = builder.ins().icmp(
        cranelift_codegen::ir::condcodes::IntCC::UnsignedGreaterThanOrEqual,
        count,
        limit,
    );
    builder
        .ins()
        .trapnz(overflow, cranelift_codegen::ir::TrapCode::INTEGER_OVERFLOW);
}

/// Helper to convert integer or float values to f64 for float IR instructions.
/// Respects unsigned integer type tag if provided (`U8`, `U16`, `U32`, `U64`, `U128`).
fn to_f64_typed(
    builder: &mut FunctionBuilder,
    val: Value,
    val_type: Option<&AotValueType>,
) -> Value {
    let ty = builder.func.dfg.value_type(val);
    if ty == types::F64 {
        val
    } else if ty == types::F32 {
        builder.ins().fpromote(types::F64, val)
    } else if ty.is_int() {
        let is_unsigned = matches!(
            val_type,
            Some(
                AotValueType::U8
                    | AotValueType::U16
                    | AotValueType::U32
                    | AotValueType::U64
                    | AotValueType::U128
            )
        );
        if is_unsigned {
            builder.ins().fcvt_from_uint(types::F64, val)
        } else {
            builder.ins().fcvt_from_sint(types::F64, val)
        }
    } else {
        val
    }
}

/// Lower arithmetic instructions to Cranelift IR
///
/// # Arguments
///
/// * `builder` - Cranelift function builder for emitting instructions
/// * `value_map` - Map from LIR ValueId to Cranelift Value
/// * `value_types` - Map from LIR ValueId to runtime type information
/// * `inst` - The LIR instruction to lower
///
/// # Returns
///
/// * `Ok(true)` - Instruction was an arithmetic operation and was successfully handled
/// * `Ok(false)` - Instruction is not an arithmetic operation
/// * `Err(String)` - An error occurred during lowering
fn ensure_i64(builder: &mut FunctionBuilder, val: Value) -> Value {
    let ty = builder.func.dfg.value_type(val);
    if ty == types::I64 {
        val
    } else if ty.is_int() {
        if ty.bits() < 64 {
            builder.ins().sextend(types::I64, val)
        } else {
            builder.ins().ireduce(types::I64, val)
        }
    } else if ty == types::F64 {
        // Convert float to signed int for integer arithmetic ops (e.g. ModI64, DivI64)
        builder.ins().fcvt_to_sint(types::I64, val)
    } else {
        val
    }
}

/// Smallest and largest value of a narrow type, as 64-bit words.
fn narrow_range(ty: LirType) -> Option<(i64, i64)> {
    Some(match ty {
        LirType::I8 => (i8::MIN.into(), i8::MAX.into()),
        LirType::I16 => (i16::MIN.into(), i16::MAX.into()),
        LirType::I32 => (i32::MIN.into(), i32::MAX.into()),
        LirType::U8 => (0, u8::MAX.into()),
        LirType::U16 => (0, u16::MAX.into()),
        LirType::U32 => (0, u32::MAX.into()),
        _ => return None,
    })
}

/// Whether the 64-bit word `v` lies outside `lo..=hi`.
fn outside_range(builder: &mut FunctionBuilder, v: Value, (lo, hi): (i64, i64)) -> Value {
    let from_lo = builder.ins().iadd_imm(v, lo.wrapping_neg());
    builder.ins().icmp_imm(
        cranelift_codegen::ir::condcodes::IntCC::UnsignedGreaterThan,
        from_lo,
        hi.wrapping_sub(lo),
    )
}

/// Bitwise width of two operands. A 64-bit mask or sign bit must not be cut
/// down to the other operand's width: `7u8 as i32` sign-extends with
/// `xor 0x80000000`, and that constant is a 64-bit word.
fn bitwise_width(
    left: Option<&AotValueType>,
    right: Option<&AotValueType>,
) -> (u32, bool, AotValueType) {
    let declared = |ty: Option<&AotValueType>| match ty {
        Some(
            tag @ (AotValueType::U8
            | AotValueType::U16
            | AotValueType::U32
            | AotValueType::U64
            | AotValueType::I8
            | AotValueType::I16
            | AotValueType::I32
            | AotValueType::I64),
        ) => native_width(Some(tag)).map(|(width, signed)| (width, signed, tag.clone())),
        _ => None,
    };
    // A declared width wins over an untyped operand. `~` of a `u8` is the
    // complement in 8 bits, and `u64 ^` a large literal stays unsigned.
    // A 64-bit mask used by a cast is itself `i64`, so both sides stay 64-bit.
    match (declared(left), declared(right)) {
        (Some(left), Some(right)) if left.0 < 64 && right.0 == 64 => right,
        (Some(left), Some(right)) if right.0 < 64 && left.0 == 64 => left,
        (Some(left), Some(right)) if !left.1 || !right.1 => {
            if left.0 >= right.0 {
                (left.0, false, if left.1 { right.2 } else { left.2 })
            } else {
                (right.0, false, if right.1 { left.2 } else { right.2 })
            }
        }
        (Some(left), _) => left,
        (_, Some(right)) => right,
        _ => (64, true, AotValueType::I64),
    }
}

/// Integer operand as a 64-bit word that holds its value.
fn int_word(builder: &mut FunctionBuilder, val: Value, ty: Option<&AotValueType>) -> Value {
    let unsigned = matches!(native_width(ty), Some((_, false)));
    let clif = builder.func.dfg.value_type(val);
    if unsigned && clif.is_int() && clif.bits() < 64 {
        builder.ins().uextend(types::I64, val)
    } else {
        ensure_i64(builder, val)
    }
}

fn lower_checked_int(
    builder: &mut FunctionBuilder,
    op: CheckedOp,
    a: Value,
    b: Value,
    ty: LirType,
) -> (Value, Value) {
    if let Some(range) = narrow_range(ty) {
        // Products of 32-bit values fit 64 bits. The product of two `u32`
        // values can have the top bit set, which the range check also rejects.
        let v = match op {
            CheckedOp::Add => builder.ins().iadd(a, b),
            CheckedOp::Sub => builder.ins().isub(a, b),
            CheckedOp::Mul => builder.ins().imul(a, b),
            CheckedOp::UDiv => builder.ins().udiv(a, b),
            CheckedOp::URem => builder.ins().urem(a, b),
        };
        return (v, outside_range(builder, v, range));
    }
    match (op, ty == LirType::U64) {
        (CheckedOp::Add, false) => builder.ins().sadd_overflow(a, b),
        (CheckedOp::Sub, false) => builder.ins().ssub_overflow(a, b),
        (CheckedOp::Mul, false) => builder.ins().smul_overflow(a, b),
        (CheckedOp::Add, true) => builder.ins().uadd_overflow(a, b),
        (CheckedOp::Sub, true) => builder.ins().usub_overflow(a, b),
        (CheckedOp::Mul, true) => builder.ins().umul_overflow(a, b),
        (CheckedOp::UDiv | CheckedOp::URem, _) => {
            let value = match op {
                CheckedOp::UDiv => builder.ins().udiv(a, b),
                _ => builder.ins().urem(a, b),
            };
            (value, builder.ins().iconst(types::I8, 0))
        }
    }
}

pub fn lower_arithmetic_instruction(
    builder: &mut FunctionBuilder,
    value_map: &mut HashMap<ValueId, Value>,
    value_types: &mut HashMap<ValueId, AotValueType>,
    inst: &LirInst,
) -> Result<bool, String> {
    match inst {
        LirInst::CheckedInt {
            op,
            dst,
            overflow,
            a,
            b,
            ty,
        } => {
            let va = *value_map
                .get(a)
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = *value_map
                .get(b)
                .ok_or_else(|| format!("Value {} not found", b))?;
            let va = int_word(builder, va, value_types.get(a));
            let vb = int_word(builder, vb, value_types.get(b));
            let (v, failed) = lower_checked_int(builder, *op, va, vb, *ty);
            value_map.insert(*dst, v);
            let result_ty = match ty {
                LirType::U64 => AotValueType::U64,
                _ => AotValueType::I64,
            };
            value_types.insert(*dst, result_ty);
            value_map.insert(*overflow, failed);
            value_types.insert(*overflow, AotValueType::Bool);
            Ok(true)
        }

        LirInst::IntOutOfRange {
            overflow,
            value,
            ty,
        } => {
            let v = *value_map
                .get(value)
                .ok_or_else(|| format!("Value {} not found", value))?;
            let v = int_word(builder, v, value_types.get(value));
            // Between `i64` and `u64` only the words with the top bit set
            // have a different value.
            let range = narrow_range(*ty).unwrap_or((0, i64::MAX));
            let failed = outside_range(builder, v, range);
            value_map.insert(*overflow, failed);
            value_types.insert(*overflow, AotValueType::Bool);
            Ok(true)
        }

        // Integer arithmetic
        LirInst::AddI64(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let va = ensure_i64(builder, va);
            let vb = ensure_i64(builder, vb);
            let v = builder.ins().iadd(va, vb);
            value_map.insert(*dst, v);
            value_types.insert(*dst, AotValueType::I64);
            Ok(true)
        }

        LirInst::SubI64(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let va = ensure_i64(builder, va);
            let vb = ensure_i64(builder, vb);
            let v = builder.ins().isub(va, vb);
            value_map.insert(*dst, v);
            value_types.insert(*dst, AotValueType::I64);
            Ok(true)
        }

        LirInst::MulI64(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let va = ensure_i64(builder, va);
            let vb = ensure_i64(builder, vb);
            let v = builder.ins().imul(va, vb);
            value_map.insert(*dst, v);
            value_types.insert(*dst, AotValueType::I64);
            Ok(true)
        }

        LirInst::DivI64(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let va = ensure_i64(builder, va);
            let vb = ensure_i64(builder, vb);
            let v = builder.ins().sdiv(va, vb);
            value_map.insert(*dst, v);
            value_types.insert(*dst, AotValueType::I64);
            Ok(true)
        }

        LirInst::ModI64(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let va = ensure_i64(builder, va);
            let vb = ensure_i64(builder, vb);
            let v = builder.ins().srem(va, vb);
            value_map.insert(*dst, v);
            value_types.insert(*dst, AotValueType::I64);
            Ok(true)
        }

        LirInst::NegI64(dst, src) => {
            let vs = value_map
                .get(src)
                .copied()
                .ok_or_else(|| format!("Value {} not found", src))?;
            let ty = builder.func.dfg.value_type(vs);
            let (v, kind) = if ty.is_float() {
                let kind = if ty == types::F32 {
                    AotValueType::F32
                } else {
                    AotValueType::F64
                };
                (builder.ins().fneg(vs), kind)
            } else {
                (builder.ins().ineg(vs), AotValueType::I64)
            };
            value_map.insert(*dst, v);
            value_types.insert(*dst, kind);
            Ok(true)
        }

        // Float arithmetic
        LirInst::AddF64(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let fa = to_f64_typed(builder, va, value_types.get(a));
            let fb = to_f64_typed(builder, vb, value_types.get(b));
            let v = builder.ins().fadd(fa, fb);
            value_map.insert(*dst, v);
            value_types.insert(*dst, AotValueType::F64);
            Ok(true)
        }

        LirInst::SubF64(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let fa = to_f64_typed(builder, va, value_types.get(a));
            let fb = to_f64_typed(builder, vb, value_types.get(b));
            let v = builder.ins().fsub(fa, fb);
            value_map.insert(*dst, v);
            value_types.insert(*dst, AotValueType::F64);
            Ok(true)
        }

        LirInst::MulF64(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let fa = to_f64_typed(builder, va, value_types.get(a));
            let fb = to_f64_typed(builder, vb, value_types.get(b));
            let v = builder.ins().fmul(fa, fb);
            value_map.insert(*dst, v);
            value_types.insert(*dst, AotValueType::F64);
            Ok(true)
        }

        LirInst::DivF64(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let fa = to_f64_typed(builder, va, value_types.get(a));
            let fb = to_f64_typed(builder, vb, value_types.get(b));
            let v = builder.ins().fdiv(fa, fb);
            value_map.insert(*dst, v);
            value_types.insert(*dst, AotValueType::F64);
            Ok(true)
        }

        LirInst::NegF64(dst, src) => {
            let vs = value_map
                .get(src)
                .copied()
                .ok_or_else(|| format!("Value {} not found", src))?;
            let fs = to_f64_typed(builder, vs, value_types.get(src));
            let v = builder.ins().fneg(fs);
            value_map.insert(*dst, v);
            value_types.insert(*dst, AotValueType::F64);
            Ok(true)
        }

        // Boolean operations
        LirInst::Not(dst, src) => {
            let vs = value_map
                .get(src)
                .copied()
                .ok_or_else(|| format!("Value {} not found", src))?;
            let v = builder
                .ins()
                .icmp_imm(cranelift::codegen::ir::condcodes::IntCC::Equal, vs, 0);
            value_map.insert(*dst, v);
            value_types.insert(*dst, AotValueType::Bool);
            Ok(true)
        }

        LirInst::And(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let v = builder.ins().band(va, vb);
            value_map.insert(*dst, v);
            value_types.insert(*dst, AotValueType::Bool);
            Ok(true)
        }

        LirInst::Or(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let v = builder.ins().bor(va, vb);
            value_map.insert(*dst, v);
            value_types.insert(*dst, AotValueType::Bool);
            Ok(true)
        }

        // Bitwise operations. Lowered directly to native AND/OR/XOR/shift
        // instructions; lanes narrower than 64 bits are masked (unsigned) or
        // sign-extended (signed) so results keep the operand width.
        LirInst::BitAnd(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let va = to_lane(builder, va, value_types.get(a));
            let vb = to_lane(builder, vb, value_types.get(b));
            let (width, signed, tag) = bitwise_width(value_types.get(a), value_types.get(b));
            let v = builder.ins().band(va, vb);
            let v = if signed {
                let masked = mask_to_width(builder, v, width);
                sign_extend(builder, masked, width)
            } else {
                mask_to_width(builder, v, width)
            };
            value_map.insert(*dst, v);
            value_types.insert(*dst, tag);
            Ok(true)
        }

        LirInst::BitOr(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let va = to_lane(builder, va, value_types.get(a));
            let vb = to_lane(builder, vb, value_types.get(b));
            let (width, signed, tag) = bitwise_width(value_types.get(a), value_types.get(b));
            let v = builder.ins().bor(va, vb);
            let v = if signed {
                let masked = mask_to_width(builder, v, width);
                sign_extend(builder, masked, width)
            } else {
                mask_to_width(builder, v, width)
            };
            value_map.insert(*dst, v);
            value_types.insert(*dst, tag);
            Ok(true)
        }

        LirInst::BitXor(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let va = to_lane(builder, va, value_types.get(a));
            let vb = to_lane(builder, vb, value_types.get(b));
            let (width, signed, tag) = bitwise_width(value_types.get(a), value_types.get(b));
            let v = builder.ins().bxor(va, vb);
            let v = if signed {
                let masked = mask_to_width(builder, v, width);
                sign_extend(builder, masked, width)
            } else {
                mask_to_width(builder, v, width)
            };
            value_map.insert(*dst, v);
            value_types.insert(*dst, tag);
            Ok(true)
        }

        LirInst::Shl(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let va = to_lane(builder, va, value_types.get(a));
            let vb = to_lane(builder, vb, value_types.get(b));
            let (width, signed) = native_width(value_types.get(a)).unwrap_or((64, true));
            let tag = value_types.get(a).cloned().unwrap_or(AotValueType::I64);
            trap_shift_overflow(builder, vb, width);
            let v = builder.ins().ishl(va, vb);
            let v = if signed {
                let masked = mask_to_width(builder, v, width);
                sign_extend(builder, masked, width)
            } else {
                mask_to_width(builder, v, width)
            };
            value_map.insert(*dst, v);
            value_types.insert(*dst, tag);
            Ok(true)
        }

        LirInst::Shr(dst, a, b) => {
            let va = value_map
                .get(a)
                .copied()
                .ok_or_else(|| format!("Value {} not found", a))?;
            let vb = value_map
                .get(b)
                .copied()
                .ok_or_else(|| format!("Value {} not found", b))?;
            let va = to_lane(builder, va, value_types.get(a));
            let vb = to_lane(builder, vb, value_types.get(b));
            let (width, signed) = native_width(value_types.get(a)).unwrap_or((64, true));
            let tag = value_types.get(a).cloned().unwrap_or(AotValueType::I64);
            trap_shift_overflow(builder, vb, width);
            let v = if signed {
                // Arithmetic shift: sign-extend narrow lanes so the sign bit
                // sits at bit 63, then shift.
                let sx = sign_extend(builder, va, width);
                builder.ins().sshr(sx, vb)
            } else {
                // Logical shift; narrow lanes mask afterwards to drop any
                // garbage pulled in from above the lane width.
                let shifted = builder.ins().ushr(va, vb);
                mask_to_width(builder, shifted, width)
            };
            value_map.insert(*dst, v);
            value_types.insert(*dst, tag);
            Ok(true)
        }

        // Not an arithmetic instruction
        _ => Ok(false),
    }
}
