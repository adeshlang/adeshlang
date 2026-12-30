//! Type conversion operations for Cranelift backend
//!
//! This module handles all type conversion instruction lowering, including:
//! - Integer to float conversions (I64ToF64)
//! - Float to integer conversions (F64ToI64)

use cranelift::prelude::*;
use cranelift_codegen::ir::InstBuilder;
use std::collections::HashMap;

use crate::backends::aot::cranelift::AotValueType;
use crate::backends::aot::lir::{LirInst, LirType, ValueId};

pub(crate) fn integer_result(ty: LirType) -> Result<AotValueType, String> {
    Ok(match ty {
        LirType::I8 => AotValueType::I8,
        LirType::I16 => AotValueType::I16,
        LirType::I32 => AotValueType::I32,
        LirType::I64 => AotValueType::I64,
        LirType::U8 => AotValueType::U8,
        LirType::U16 => AotValueType::U16,
        LirType::U32 => AotValueType::U32,
        LirType::U64 => AotValueType::U64,
        _ => return Err(format!("invalid float cast target {ty:?}")),
    })
}

/// Lower type conversion instructions
///
/// Returns Ok(true) if the instruction was handled, Ok(false) if it wasn't a conversion,
/// or Err if an error occurred.
pub(crate) fn lower_conversion_instruction(
    builder: &mut FunctionBuilder,
    value_map: &mut HashMap<ValueId, Value>,
    inst: &LirInst,
) -> Result<bool, String> {
    match inst {
        // Integer to float conversion
        LirInst::I64ToF64(dst, src) => {
            let vs = value_map
                .get(src)
                .copied()
                .ok_or_else(|| format!("Value {} not found", src))?;
            let v = builder.ins().fcvt_from_sint(types::F64, vs);
            value_map.insert(*dst, v);
            Ok(true)
        }

        LirInst::FloatToInt(dst, src, ty) => {
            let input = *value_map
                .get(src)
                .ok_or_else(|| format!("Value {src} not found"))?;
            let (min, max) = match ty {
                LirType::I8 => (i8::MIN as i64, i8::MAX as i64),
                LirType::I16 => (i16::MIN as i64, i16::MAX as i64),
                LirType::I32 => (i32::MIN as i64, i32::MAX as i64),
                LirType::U8 => (0, u8::MAX as i64),
                LirType::U16 => (0, u16::MAX as i64),
                LirType::U32 => (0, u32::MAX as i64),
                LirType::I64 | LirType::U64 => (i64::MIN, i64::MAX),
                _ => return Err(format!("invalid float cast target {ty:?}")),
            };
            // Only u64 needs the full unsigned range. All narrower results
            // fit in a signed word, including every u32.
            let mut v = if *ty == LirType::U64 {
                builder.ins().fcvt_to_uint_sat(types::I64, input)
            } else {
                builder.ins().fcvt_to_sint_sat(types::I64, input)
            };
            if min != i64::MIN {
                let low = builder.ins().iconst(types::I64, min);
                let high = builder.ins().iconst(types::I64, max);
                v = builder.ins().smax(v, low);
                v = builder.ins().smin(v, high);
            }
            value_map.insert(*dst, v);
            Ok(true)
        }
        // Float to integer conversion
        LirInst::F64ToI64(dst, src) => {
            let vs = value_map
                .get(src)
                .copied()
                .ok_or_else(|| format!("Value {} not found", src))?;
            let v = builder.ins().fcvt_to_sint_sat(types::I64, vs);
            value_map.insert(*dst, v);
            Ok(true)
        }

        _ => Ok(false), // Not a conversion instruction
    }
}
