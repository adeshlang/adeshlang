//! Overflow-checked integer arithmetic.
//!
//! The language reference makes checked arithmetic the default: a result that
//! does not fit the operands' type raises `integer overflow`. Integers live in
//! 64-bit words, sign- or zero-extended from their declared type, so a 64-bit
//! operation is checked through the CPU's flags (or sign tests where the target
//! has none) and a narrower one by testing the range of its result.

use adesh_codegen::machine_ir::{
    ConditionCode, MachineInstruction, MachineOperand, MachineRegister, VirtualRegister,
};
use adesh_object::Architecture;

use crate::backends::native::lower::{
    FunctionLoweringContext, eval_const_expr, is_scalar_number_type, is_word_int_type, word_kind,
};
use crate::parsing::hir::{BinOp, HirExpr, HirLiteral, HirType, UnaryOp};
use adesh_runtime::explicit_int::{ExplicitIntOp, IntOp};

pub const OVERFLOW_MESSAGE: &str = "integer overflow";

/// Inclusive value range of a fixed-width integer type.
pub fn int_range(ty: &HirType) -> Option<(i128, i128)> {
    Some(match ty {
        HirType::I8 => (i8::MIN as i128, i8::MAX as i128),
        HirType::I16 => (i16::MIN as i128, i16::MAX as i128),
        HirType::I32 => (i32::MIN as i128, i32::MAX as i128),
        HirType::I64 | HirType::Int => (i64::MIN as i128, i64::MAX as i128),
        HirType::U8 => (0, u8::MAX as i128),
        HirType::U16 => (0, u16::MAX as i128),
        HirType::U32 => (0, u32::MAX as i128),
        HirType::U64 => (0, u64::MAX as i128),
        _ => return None,
    })
}

fn contains(outer: &HirType, inner: &HirType) -> bool {
    match (int_range(outer), int_range(inner)) {
        (Some((ol, oh)), Some((il, ih))) => ol <= il && ih <= oh,
        _ => false,
    }
}

fn type_name(ty: &HirType) -> &'static str {
    match ty {
        HirType::I8 => "i8",
        HirType::I16 => "i16",
        HirType::I32 => "i32",
        HirType::U8 => "u8",
        HirType::U16 => "u16",
        HirType::U32 => "u32",
        HirType::U64 => "u64",
        _ => "i64",
    }
}

/// The type an operand brings to an integer operation.
#[derive(Clone)]
enum Operand {
    /// An unsuffixed constant takes the type of the other side if it fits.
    Constant(i128),
    Typed(HirType),
}

fn combine(l: Operand, r: Operand) -> HirType {
    let fits = |v: i128, ty: &HirType| int_range(ty).is_some_and(|(lo, hi)| lo <= v && v <= hi);
    match (l, r) {
        (Operand::Typed(a), Operand::Typed(b)) => {
            if contains(&a, &b) {
                a
            } else if contains(&b, &a) {
                b
            } else {
                HirType::I64
            }
        }
        (Operand::Typed(t), Operand::Constant(v)) | (Operand::Constant(v), Operand::Typed(t)) => {
            if fits(v, &t) {
                t
            } else {
                HirType::I64
            }
        }
        (Operand::Constant(_), Operand::Constant(_)) => HirType::I64,
    }
}

/// Whether `op` works on the bits of integers.
pub fn is_bitwise(op: &BinOp) -> bool {
    matches!(op, BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor) || is_shift(op)
}

fn is_shift(op: &BinOp) -> bool {
    matches!(op, BinOp::ShiftLeft | BinOp::ShiftRight)
}

/// The code of a bit operation in `adesh_runtime::words::arith`.
pub fn bitwise_code(op: BinOp, rhs: &HirExpr) -> u64 {
    use adesh_runtime::words::arith;
    match op {
        BinOp::BitAnd => arith::AND,
        BinOp::BitOr => arith::OR,
        // How `~x` is lowered.
        BinOp::BitXor if matches!(rhs, HirExpr::Literal(HirLiteral::Int(-1))) => arith::NOT,
        BinOp::BitXor => arith::XOR,
        BinOp::ShiftLeft => arith::SHL,
        BinOp::ShiftRight => arith::SHR,
        _ => unreachable!("not a dynamic arithmetic operation"),
    }
}

fn int_width(ty: &HirType) -> u32 {
    match ty {
        HirType::I8 | HirType::U8 => 8,
        HirType::I16 | HirType::U16 => 16,
        HirType::I32 | HirType::U32 => 32,
        _ => 64,
    }
}

fn reg(r: VirtualRegister) -> MachineOperand {
    MachineOperand::Register(MachineRegister::Virtual(r))
}

impl FunctionLoweringContext<'_> {
    /// Float casts truncate toward zero, saturate at the destination width
    /// and map NaN to zero. Compare powers of two, never a rounded i64::MAX.
    pub(super) fn saturating_float_cast(
        &mut self,
        value: VirtualRegister,
        single: bool,
        low: i128,
        high: i128,
    ) -> VirtualRegister {
        let src = if single {
            let wide = self.func.alloc_fp_vreg();
            self.emit(MachineInstruction::FCvtFloatToFloat {
                dst: reg(wide),
                src: reg(value),
                to_f64: true,
            });
            wide
        } else {
            value
        };
        let dst = self.func.alloc_vreg();
        let done = self.fresh_label("cast_done");
        let nan = self.fresh_label("cast_nan");
        let below = self.fresh_label("cast_low");
        let above = self.fresh_label("cast_high");
        self.emit(MachineInstruction::FCmp {
            lhs: reg(src),
            rhs: reg(src),
            size: 8,
        });
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::Parity,
            target: nan.clone(),
        });
        for (bound, cc, label) in [
            (low, ConditionCode::Below, &below),
            (high + 1, ConditionCode::AboveOrEqual, &above),
        ] {
            let limit = self.func.alloc_fp_vreg();
            self.emit(MachineInstruction::Move {
                dst: reg(limit),
                src: MachineOperand::FloatImmediate(bound as f64),
            });
            self.emit(MachineInstruction::FCmp {
                lhs: reg(src),
                rhs: reg(limit),
                size: 8,
            });
            self.emit(MachineInstruction::BranchCc {
                cc,
                target: label.clone(),
            });
        }
        self.emit(MachineInstruction::FCvtFloatToInt {
            dst: reg(dst),
            src: reg(src),
            is_f64: true,
            is_signed: high <= i64::MAX as i128,
        });
        self.emit(MachineInstruction::Branch {
            target: done.clone(),
        });
        for (label, result) in [(nan, 0), (below, low), (above, high)] {
            self.current_block_id = self.func.create_block(&label);
            self.emit(MachineInstruction::Move {
                dst: reg(dst),
                src: MachineOperand::Immediate(result as i64),
            });
            self.emit(MachineInstruction::Branch {
                target: done.clone(),
            });
        }
        self.current_block_id = self.func.create_block(&done);
        dst
    }

    /// Whether integer arithmetic is checked on this target. The others have
    /// no exceptions to raise, or split 64-bit values over several registers.
    pub fn checks_overflow(&self) -> bool {
        matches!(
            self.target.architecture,
            Architecture::X86_64 | Architecture::AArch64 | Architecture::RiscV64
        ) && self
            .target
            .arch_descriptor()
            .runtime_capabilities
            .exceptions
    }

    fn int_operand(&self, expr: &HirExpr) -> Operand {
        match expr {
            HirExpr::Literal(HirLiteral::Int(n)) => Operand::Constant(*n as i128),
            HirExpr::UnaryOp(UnaryOp::Neg, inner) => match self.int_operand(inner) {
                Operand::Constant(n) => Operand::Constant(-n),
                typed => typed,
            },
            HirExpr::BinaryOp(l, op, r)
                if matches!(
                    op,
                    BinOp::Add
                        | BinOp::Sub
                        | BinOp::Mul
                        | BinOp::Div
                        | BinOp::IntDiv
                        | BinOp::Mod
                        | BinOp::BitAnd
                        | BinOp::BitOr
                        | BinOp::BitXor
                ) =>
            {
                Operand::Typed(self.int_result_type(l, r))
            }
            HirExpr::LoadVar(name) if self.promoted_types.contains_key(name) => {
                Operand::Typed(self.promoted_types[name].clone())
            }
            _ => match self.infer_expr_type(expr) {
                Some(ty) if int_range(&ty).is_some() => Operand::Typed(ty),
                _ => Operand::Typed(HirType::I64),
            },
        }
    }

    /// The type in which `lhs op rhs` is evaluated.
    pub fn int_result_type(&self, lhs: &HirExpr, rhs: &HirExpr) -> HirType {
        combine(self.int_operand(lhs), self.int_operand(rhs))
    }

    /// Emit `dst = dst op src`, raising `integer overflow` if the result does
    /// not fit `ty`. `op` is `Add`, `Sub` or `Mul`.
    pub fn emit_int_arith(
        &mut self,
        op: BinOp,
        dst: VirtualRegister,
        src: MachineOperand,
        ty: &HirType,
    ) {
        let instruction = |dst, src| match op {
            BinOp::Add => MachineInstruction::Add { dst, src },
            BinOp::Sub => MachineInstruction::Sub { dst, src },
            BinOp::Mul => MachineInstruction::Mul { dst, src },
            _ => unreachable!("not a checked integer operation"),
        };
        if !self.checks_overflow() {
            self.emit(instruction(reg(dst), src));
            return;
        }
        match ty {
            HirType::I8
            | HirType::I16
            | HirType::I32
            | HirType::U8
            | HirType::U16
            | HirType::U32 => {
                // The exact result of a narrow operation always fits the word.
                self.emit(instruction(reg(dst), src));
                self.emit_range_test(dst, ty);
                self.emit_overflow_branch(ConditionCode::Above);
            }
            HirType::U64 if op == BinOp::Mul => {
                let high = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: reg(high),
                    src: reg(dst),
                });
                self.emit(MachineInstruction::UMulHigh {
                    dst: reg(high),
                    src: src.clone(),
                });
                self.emit(instruction(reg(dst), src));
                self.emit(MachineInstruction::Compare {
                    lhs: reg(high),
                    rhs: MachineOperand::Immediate(0),
                });
                self.emit_overflow_branch(ConditionCode::NotEqual);
            }
            HirType::U64 => {
                // Overflow shows as a sum below, or a difference above, `dst`.
                let before = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: reg(before),
                    src: reg(dst),
                });
                self.emit(instruction(reg(dst), src));
                self.emit(MachineInstruction::Compare {
                    lhs: reg(dst),
                    rhs: reg(before),
                });
                self.emit_overflow_branch(if op == BinOp::Add {
                    ConditionCode::Below
                } else {
                    ConditionCode::Above
                });
            }
            _ if self.target.architecture == Architecture::X86_64 => {
                self.emit(instruction(reg(dst), src));
                self.emit_overflow_branch(ConditionCode::Overflow);
            }
            _ => self.emit_signed_arith_with_sign_tests(op, dst, src),
        }
    }

    /// Signed 64-bit arithmetic for targets that expose no overflow flag.
    fn emit_signed_arith_with_sign_tests(
        &mut self,
        op: BinOp,
        dst: VirtualRegister,
        src: MachineOperand,
    ) {
        let copy = |ctx: &mut Self, src: MachineOperand| {
            let r = ctx.func.alloc_vreg();
            ctx.emit(MachineInstruction::Move { dst: reg(r), src });
            r
        };
        let a = copy(self, reg(dst));
        let b = copy(self, src);
        if op == BinOp::Mul {
            // Signed high half = unsigned high half - (a<0 ? b : 0) - (b<0 ? a : 0).
            let high = copy(self, reg(a));
            self.emit(MachineInstruction::UMulHigh {
                dst: reg(high),
                src: reg(b),
            });
            for (sign_of, other) in [(a, b), (b, a)] {
                let term = copy(self, reg(sign_of));
                self.emit(MachineInstruction::Sar {
                    dst: reg(term),
                    src: MachineOperand::Immediate(63),
                });
                self.emit(MachineInstruction::And {
                    dst: reg(term),
                    src: reg(other),
                });
                self.emit(MachineInstruction::Sub {
                    dst: reg(high),
                    src: reg(term),
                });
            }
            self.emit(MachineInstruction::Mul {
                dst: reg(dst),
                src: reg(b),
            });
            let sign = copy(self, reg(dst));
            self.emit(MachineInstruction::Sar {
                dst: reg(sign),
                src: MachineOperand::Immediate(63),
            });
            self.emit(MachineInstruction::Compare {
                lhs: reg(high),
                rhs: reg(sign),
            });
            self.emit_overflow_branch(ConditionCode::NotEqual);
            return;
        }
        // Add: both inputs differ in sign from the result.
        // Sub: the inputs differ in sign, and so do the result and `a`.
        let result_differs = copy(self, reg(a));
        let other = if op == BinOp::Add {
            self.emit(MachineInstruction::Add {
                dst: reg(dst),
                src: reg(b),
            });
            let other = copy(self, reg(b));
            self.emit(MachineInstruction::Xor {
                dst: reg(other),
                src: reg(dst),
            });
            other
        } else {
            self.emit(MachineInstruction::Sub {
                dst: reg(dst),
                src: reg(b),
            });
            let other = copy(self, reg(a));
            self.emit(MachineInstruction::Xor {
                dst: reg(other),
                src: reg(b),
            });
            other
        };
        self.emit(MachineInstruction::Xor {
            dst: reg(result_differs),
            src: reg(dst),
        });
        self.emit(MachineInstruction::And {
            dst: reg(result_differs),
            src: reg(other),
        });
        self.emit(MachineInstruction::Compare {
            lhs: reg(result_differs),
            rhs: MachineOperand::Immediate(0),
        });
        self.emit_overflow_branch(ConditionCode::LessThan);
    }

    /// Emit `out = out op rhs` where `out` already holds the left operand and at
    /// least one side is known to be a number.
    ///
    /// A side without a static type is a raw integer or a handle to any other
    /// value. The integer case stays inline; handles take a cold path through
    /// the dynamic operation.
    pub fn emit_scalar_arith(
        &mut self,
        op: BinOp,
        lhs: (&HirExpr, VirtualRegister),
        rhs: (&HirExpr, VirtualRegister),
        out: VirtualRegister,
    ) {
        let ty = self.int_result_type(lhs.0, rhs.0);
        let untyped: Vec<VirtualRegister> = [lhs, rhs]
            .into_iter()
            .filter(|(e, _)| !is_scalar_number_type(self.infer_expr_type(e).as_ref()))
            .map(|(_, r)| r)
            .collect();
        if untyped.is_empty() || !self.checks_overflow() {
            self.emit_int_arith(op, out, reg(rhs.1), &ty);
            return;
        }
        let dynamic_lbl = self.fresh_label("arith_dynamic");
        let done_lbl = self.fresh_label("arith_done");
        self.emit_handle_tests(untyped, &dynamic_lbl);
        self.emit_int_arith(op, out, reg(rhs.1), &ty);
        self.emit_untyped_result_test(out, &dynamic_lbl);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });

        let first = self.func.blocks.len();
        self.current_block_id = self.func.create_block(&dynamic_lbl);
        self.emit_dynamic_arith(op, lhs, rhs, out);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        self.cold_blocks
            .extend(self.func.blocks[first..].iter().map(|b| b.id));
        self.current_block_id = self.func.create_block(&done_lbl);
    }

    /// The type of a bit operation: `None` if this does not decide, `Some(None)`
    /// if only the values tell.
    pub fn bitwise_type(
        &self,
        (lhs, l): (&HirExpr, &Option<HirType>),
        op: &BinOp,
        (rhs, r): (&HirExpr, &Option<HirType>),
    ) -> Option<Option<HirType>> {
        let is_int = |ty: &Option<HirType>| ty.as_ref().is_some_and(is_word_int_type);
        if !is_bitwise(op) || self.is_bigint_expr(lhs) || self.is_bigint_expr(rhs) {
            return None;
        }
        if is_shift(op) {
            return if is_int(l) {
                Some(l.clone())
            } else {
                matches!(l, None | Some(HirType::Any)).then_some(None)
            };
        }
        let (typed, ty) = match (l, r) {
            (None | Some(HirType::Any), None | Some(HirType::Any)) => return Some(None),
            (None | Some(HirType::Any), ty) => (rhs, ty),
            (ty, None | Some(HirType::Any)) => (lhs, ty),
            _ => return None,
        };
        if !is_int(ty) {
            return None;
        }
        // The other side can be a `u64`, which only a mask brings into range.
        let is_mask = matches!(op, BinOp::BitAnd) && eval_const_expr(typed).is_some_and(|n| n >= 0);
        Some(match ty {
            Some(HirType::Int | HirType::I64) if !is_mask => None,
            ty => ty.clone(),
        })
    }

    /// `out = lhs op rhs` for a bit operation, where `out` already holds `lhs`.
    pub fn emit_int_bitwise(
        &mut self,
        op: BinOp,
        lhs: (&HirExpr, VirtualRegister),
        rhs: (&HirExpr, VirtualRegister),
        out: VirtualRegister,
    ) {
        let (l, r) = (self.infer_expr_type(lhs.0), self.infer_expr_type(rhs.0));
        let is_untyped = |ty: &Option<HirType>| !ty.as_ref().is_some_and(is_word_int_type);
        // A big integer takes the other operand's type when it fits, and is an
        // error when it does not. Its handle is not the integer word.
        if !is_shift(&op) && (self.is_bigint_expr(lhs.0) || self.is_bigint_expr(rhs.0)) {
            let ty = if l.as_ref().is_some_and(is_word_int_type) {
                l.clone().unwrap_or(HirType::I64)
            } else if r.as_ref().is_some_and(is_word_int_type) {
                r.clone().unwrap_or(HirType::I64)
            } else {
                HirType::I64
            };
            if self.is_bigint_expr(lhs.0) {
                let left = self.fit_bigint_operand(lhs, &ty);
                self.emit(MachineInstruction::Move {
                    dst: reg(out),
                    src: reg(left),
                });
            }
            let right = if self.is_bigint_expr(rhs.0) {
                self.fit_bigint_operand(rhs, &ty)
            } else {
                rhs.1
            };
            self.emit_bits(&op, out, reg(right));
            return;
        }
        let result = self.bitwise_type((lhs.0, &l), &op, (rhs.0, &r));
        if !matches!(result, Some(None)) {
            let ty = match (&result, is_shift(&op)) {
                (Some(Some(ty)), _) => ty.clone(),
                (_, true) => self.int_result_type(lhs.0, lhs.0),
                _ => self.int_result_type(lhs.0, rhs.0),
            };
            let mut right = rhs.1;
            if self.takes_dynamic(rhs.0) && is_untyped(&r) {
                let ty = if is_shift(&op) { &HirType::I64 } else { &ty };
                right = self.untyped_to_int(rhs, ty);
            }
            if self.takes_dynamic(lhs.0) && is_untyped(&l) {
                let left = self.untyped_to_int(lhs, &ty);
                self.emit(MachineInstruction::Move {
                    dst: reg(out),
                    src: reg(left),
                });
            }
            if is_shift(&op) {
                self.emit_int_shift(&op, out, (rhs.0, reg(right)), &ty);
            } else {
                self.emit_bits(&op, out, reg(right));
            }
            return;
        }
        let untyped: Vec<VirtualRegister> = [(lhs.1, &l), (rhs.1, &r)]
            .into_iter()
            .filter(|(_, ty)| is_untyped(ty))
            .map(|(value, _)| value)
            .collect();
        let dynamic_lbl = self.fresh_label("bits_dynamic");
        let done_lbl = self.fresh_label("bits_done");
        self.emit_handle_tests(untyped, &dynamic_lbl);
        if is_shift(&op) {
            let count = eval_const_expr(rhs.0);
            if !count.is_some_and(|n| (0..64).contains(&n)) {
                let ok = self.fresh_label("shift_ok");
                self.emit(MachineInstruction::Compare {
                    lhs: reg(rhs.1),
                    rhs: MachineOperand::Immediate(64),
                });
                self.emit(MachineInstruction::BranchCc {
                    cc: ConditionCode::AboveOrEqual,
                    target: dynamic_lbl.clone(),
                });
                self.emit(MachineInstruction::Branch { target: ok.clone() });
                self.current_block_id = self.func.create_block(&ok);
            }
            let (dst, src) = (reg(out), reg(rhs.1));
            self.emit(match op {
                BinOp::ShiftLeft => MachineInstruction::Shl { dst, src },
                _ => MachineInstruction::Sar { dst, src },
            });
        } else {
            self.emit_bits(&op, out, reg(rhs.1));
        }
        self.emit_untyped_result_test(out, &dynamic_lbl);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        let first = self.func.blocks.len();
        self.current_block_id = self.func.create_block(&dynamic_lbl);
        self.emit_dynamic_arith(op, lhs, rhs, out);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        self.cold_blocks
            .extend(self.func.blocks[first..].iter().map(|b| b.id));
        self.current_block_id = self.func.create_block(&done_lbl);
    }

    /// Whether `expr` can be a handle on this target.
    fn takes_dynamic(&self, expr: &HirExpr) -> bool {
        self.is_untyped_value(expr) || self.is_untyped_in_jit(expr)
    }

    fn emit_bits(&mut self, op: &BinOp, out: VirtualRegister, src: MachineOperand) {
        let dst = reg(out);
        self.emit(match op {
            BinOp::BitAnd => MachineInstruction::And { dst, src },
            BinOp::BitOr => MachineInstruction::Or { dst, src },
            _ => MachineInstruction::Xor { dst, src },
        });
    }

    /// `value`, which has no static type, for a runtime function. In the Adesh
    /// JIT a large integer can look like a handle, which this tells apart.
    pub fn jit_operand(&mut self, expr: &HirExpr, value: VirtualRegister) -> VirtualRegister {
        if self.counts_owners() {
            value
        } else {
            self.wrap_vreg_to_handle(expr, value)
        }
    }

    /// The word of `value`, which has no static type, as an integer of type `ty`.
    fn fit_bigint_operand(
        &mut self,
        (expr, value): (&HirExpr, VirtualRegister),
        ty: &HirType,
    ) -> VirtualRegister {
        let kind = word_kind(ty).unwrap_or(adesh_runtime::words::kind::INT);
        let owned = self.is_temporary(expr, value);
        let value = self.jit_operand(expr, value);
        let args = [
            value,
            self.emit_imm_vreg(kind as i64),
            self.emit_imm_vreg(i64::from(owned)),
        ];
        let word = self.call_for_word("aot_operand_to_int", &args);
        self.emit_index_error_check();
        word
    }

    fn untyped_to_int(
        &mut self,
        (expr, value): (&HirExpr, VirtualRegister),
        ty: &HirType,
    ) -> VirtualRegister {
        // A 64-bit mask or shift count takes the bits of a `u64` as well.
        let kind = match ty {
            HirType::Int | HirType::I64 => adesh_runtime::words::kind::BORROWED,
            ty => word_kind(ty).unwrap_or(adesh_runtime::words::kind::INT),
        };
        let owned = self.is_temporary(expr, value);
        let value = self.jit_operand(expr, value);
        let args = [
            value,
            self.emit_imm_vreg(kind as i64),
            self.emit_imm_vreg(i64::from(owned)),
        ];
        let word = self.call_for_word("aot_operand_to_int", &args);
        self.emit_index_error_check();
        word
    }

    /// `out = out op count`, where `out` is an integer of type `ty`. A count
    /// outside its width raises an exception.
    pub fn emit_int_shift(
        &mut self,
        op: &BinOp,
        out: VirtualRegister,
        (count, src): (&HirExpr, MachineOperand),
        ty: &HirType,
    ) {
        let width = int_width(ty);
        let known = eval_const_expr(count);
        if self.checks_overflow() && !known.is_some_and(|n| (0..i64::from(width)).contains(&n)) {
            let amount = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: reg(amount),
                src: src.clone(),
            });
            self.emit(MachineInstruction::Compare {
                lhs: reg(amount),
                rhs: MachineOperand::Immediate(i64::from(width)),
            });
            let message = adesh_runtime::native_abi::shift_error(width);
            self.emit_error_branch(ConditionCode::AboveOrEqual, message);
        }
        let dst = reg(out);
        let is_unsigned = matches!(ty, HirType::U8 | HirType::U16 | HirType::U32 | HirType::U64);
        match (op, is_unsigned) {
            (BinOp::ShiftLeft, _) => {
                self.emit(MachineInstruction::Shl { dst, src });
                self.emit_wrap(out, ty);
            }
            (_, true) => self.emit(MachineInstruction::Shr { dst, src }),
            _ => self.emit(MachineInstruction::Sar { dst, src }),
        }
    }

    /// Keep the bits of `value` that an integer of type `ty` has.
    pub fn emit_wrap(&mut self, value: VirtualRegister, ty: &HirType) {
        let unused = i64::from(64 - int_width(ty));
        if unused == 0 || !self.checks_overflow() {
            return;
        }
        let (dst, src) = (reg(value), MachineOperand::Immediate(unused));
        self.emit(MachineInstruction::Shl {
            dst: dst.clone(),
            src: src.clone(),
        });
        let is_unsigned = matches!(ty, HirType::U8 | HirType::U16 | HirType::U32);
        self.emit(if is_unsigned {
            MachineInstruction::Shr { dst, src }
        } else {
            MachineInstruction::Sar { dst, src }
        });
    }

    /// `out = lhs / rhs` or `lhs % rhs`, where `out` already holds `lhs`.
    /// Operands without a static type can be handles, which take the slow
    /// path through the runtime.
    pub fn emit_int_division(
        &mut self,
        op: BinOp,
        lhs: (&HirExpr, VirtualRegister),
        rhs: (&HirExpr, VirtualRegister),
        out: VirtualRegister,
    ) {
        let non_negative =
            |e: &HirExpr| matches!(e, HirExpr::Literal(HirLiteral::Int(v)) if *v >= 0);
        let (l_unsigned, r_unsigned) = (
            self.is_expr_unsigned_int(lhs.0),
            self.is_expr_unsigned_int(rhs.0),
        );
        let unsigned = (l_unsigned && (r_unsigned || non_negative(rhs.0)))
            || (r_unsigned && non_negative(lhs.0));
        let untyped: Vec<VirtualRegister> = [lhs, rhs]
            .into_iter()
            .filter(|(e, _)| !is_scalar_number_type(self.infer_expr_type(e).as_ref()))
            .map(|(_, r)| r)
            .collect();
        let dynamic = !untyped.is_empty() && self.checks_overflow();
        let dynamic_lbl = self.fresh_label("div_dynamic");
        let done_lbl = self.fresh_label("div_done");
        if dynamic {
            self.emit_handle_tests(untyped, &dynamic_lbl);
        }
        let mut divisor = rhs.1;
        if matches!(op, BinOp::Mod) && !unsigned && self.checks_overflow() {
            divisor = self.emit_remainder_divisor(rhs);
        } else {
            self.emit_int_div_guard(lhs.1, rhs.1, rhs.0, unsigned);
        }
        let (dst, src) = (reg(out), reg(divisor));
        self.emit(match (&op, unsigned) {
            (BinOp::Div, true) => MachineInstruction::UDiv { dst, src },
            (BinOp::Div, false) => MachineInstruction::Div { dst, src },
            (_, true) => MachineInstruction::UMod { dst, src },
            (_, false) => MachineInstruction::Mod { dst, src },
        });
        // The guard looks for the smallest word. In a narrower type only
        // `MIN / -1` leaves the range.
        let ty = self.int_result_type(lhs.0, rhs.0);
        if matches!(op, BinOp::Div)
            && !unsigned
            && !dynamic
            && self.checks_overflow()
            && matches!(ty, HirType::I8 | HirType::I16 | HirType::I32)
            && eval_const_expr(rhs.0).is_none_or(|c| c == -1)
        {
            self.emit_range_test(out, &ty);
            self.emit_overflow_branch(ConditionCode::Above);
        }
        if !dynamic {
            return;
        }
        self.emit_untyped_result_test(out, &dynamic_lbl);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        let first = self.func.blocks.len();
        self.current_block_id = self.func.create_block(&dynamic_lbl);
        self.emit_dynamic_arith(op, lhs, rhs, out);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        self.cold_blocks
            .extend(self.func.blocks[first..].iter().map(|b| b.id));
        self.current_block_id = self.func.create_block(&done_lbl);
    }

    /// Check the divisor of a signed `%`. The machine instruction traps on
    /// `MIN % -1`, so -1 is replaced by 1, which leaves the same remainder: 0.
    fn emit_remainder_divisor(
        &mut self,
        (expr, value): (&HirExpr, VirtualRegister),
    ) -> VirtualRegister {
        if eval_const_expr(expr).is_some_and(|c| c != 0 && c != -1) {
            return value;
        }
        self.emit(MachineInstruction::Compare {
            lhs: reg(value),
            rhs: MachineOperand::Immediate(0),
        });
        self.emit_error_branch(ConditionCode::Equal, adesh_runtime::ERR_DIVISION_BY_ZERO);
        let divisor = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(divisor),
            src: reg(value),
        });
        self.emit(MachineInstruction::Compare {
            lhs: reg(divisor),
            rhs: MachineOperand::Immediate(-1),
        });
        let ok = self.fresh_label("rem_ok");
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::NotEqual,
            target: ok.clone(),
        });
        self.emit(MachineInstruction::Move {
            dst: reg(divisor),
            src: MachineOperand::Immediate(1),
        });
        self.emit(MachineInstruction::Branch { target: ok.clone() });
        self.current_block_id = self.func.create_block(&ok);
        divisor
    }

    /// `a % b` for operands in float registers, both `f32` if `single`.
    pub fn emit_float_mod(
        &mut self,
        a: VirtualRegister,
        b: VirtualRegister,
        single: bool,
    ) -> VirtualRegister {
        let convert = |ctx: &mut Self, value, to_f64| {
            if !single {
                return value;
            }
            let converted = ctx.func.alloc_fp_vreg();
            ctx.emit(MachineInstruction::FCvtFloatToFloat {
                dst: reg(converted),
                src: reg(value),
                to_f64,
            });
            converted
        };
        let bits = [a, b].map(|value| {
            let value = convert(self, value, true);
            let slot = -(self.alloc_stack_slot(8) + 8);
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(slot),
                src: reg(value),
            });
            let bits = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: reg(bits),
                src: MachineOperand::StackSlot(slot),
            });
            bits
        });
        self.emit_call_with_args("aot_float_mod_bits", &bits);
        let result = self.func.alloc_vreg();
        let ret = self.return_reg();
        self.emit(MachineInstruction::Move {
            dst: reg(result),
            src: MachineOperand::Register(MachineRegister::Physical(ret)),
        });
        let result = self.bitcast_gpr_bits_to_fp(result);
        convert(self, result, false)
    }

    /// Lower `target.wrapping_add(arg)` and its relatives.
    pub fn lower_explicit_int_op(
        &mut self,
        operation: ExplicitIntOp,
        target: &HirExpr,
        arg: &HirExpr,
    ) -> VirtualRegister {
        let ty = self
            .infer_expr_type(target)
            .filter(|ty| int_range(ty).is_some());
        let out = self.func.alloc_vreg();
        let Some(ty) = ty.filter(|_| self.checks_overflow() && self.is_int_word(arg)) else {
            self.unsupported(
                "wrapping or saturating arithmetic on operands without a static integer type",
            );
            self.emit(MachineInstruction::Move {
                dst: reg(out),
                src: MachineOperand::Immediate(0),
            });
            return out;
        };
        let a = self.lower_expression(target);
        let b = self.lower_expression(arg);
        self.emit_int_store_check(arg, b, &ty);
        let word = matches!(ty, HirType::Int | HirType::I64 | HirType::U64);
        if word && !operation.saturating {
            self.emit(MachineInstruction::Move {
                dst: reg(out),
                src: reg(a),
            });
            let (dst, src) = (reg(out), reg(b));
            self.emit(match operation.op {
                IntOp::Add => MachineInstruction::Add { dst, src },
                IntOp::Sub => MachineInstruction::Sub { dst, src },
                IntOp::Mul => MachineInstruction::Mul { dst, src },
            });
            return out;
        }
        let code = operation.code(type_name(&ty)).expect("integer type");
        let code_reg = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(code_reg),
            src: MachineOperand::Immediate(code),
        });
        self.emit_call_with_args("aot_explicit_int_op", &[a, b, code_reg]);
        let ret = self.return_reg();
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: MachineOperand::Register(MachineRegister::Physical(ret)),
        });
        out
    }

    /// `MIN / -1` does not fit, and the machine instruction traps on it.
    pub fn emit_min_by_minus_one_check(&mut self, l: VirtualRegister, r: VirtualRegister) {
        let ok = self.fresh_label("div_ok");
        self.emit(MachineInstruction::Compare {
            lhs: reg(r),
            rhs: MachineOperand::Immediate(-1),
        });
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::NotEqual,
            target: ok.clone(),
        });
        let check = self.fresh_label("div_min");
        self.emit(MachineInstruction::Branch {
            target: check.clone(),
        });
        self.current_block_id = self.func.create_block(&check);
        let min = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(min),
            src: MachineOperand::Immediate(i64::MIN),
        });
        self.emit(MachineInstruction::Compare {
            lhs: reg(l),
            rhs: reg(min),
        });
        self.emit_overflow_branch(ConditionCode::Equal);
        self.emit(MachineInstruction::Branch { target: ok.clone() });
        self.current_block_id = self.func.create_block(&ok);
    }

    /// Go to `dynamic` if one of `values` is a handle.
    fn emit_handle_tests(&mut self, values: Vec<VirtualRegister>, dynamic: &str) {
        for value in values {
            let tag = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: reg(tag),
                src: reg(value),
            });
            self.emit(MachineInstruction::Shr {
                dst: reg(tag),
                src: MachineOperand::Immediate(62),
            });
            self.emit(MachineInstruction::Compare {
                lhs: reg(tag),
                rhs: MachineOperand::Immediate((adesh_runtime::HANDLE_TAG >> 62) as i64),
            });
            let raw_lbl = self.fresh_label("raw_word");
            self.emit(MachineInstruction::BranchCc {
                cc: ConditionCode::Equal,
                target: dynamic.to_string(),
            });
            self.emit(MachineInstruction::Branch {
                target: raw_lbl.clone(),
            });
            self.current_block_id = self.func.create_block(&raw_lbl);
        }
    }

    /// Leave a result that looks like a handle to the dynamic operation, which
    /// boxes it.
    fn emit_untyped_result_test(&mut self, out: VirtualRegister, dynamic: &str) {
        if self.counts_owners() {
            self.emit_handle_tests(vec![out], dynamic);
        }
    }

    /// Whether the integer `expr` may have a word that looks like a handle, so
    /// that a place without a static type needs [`Self::box_ambiguous`].
    pub fn may_be_ambiguous(&self, expr: &HirExpr) -> bool {
        self.counts_owners()
            && matches!(
                self.infer_expr_type(expr),
                Some(HirType::Int | HirType::I64)
            )
            && !self.is_bigint_expr(expr)
            && !eval_const_expr(expr).is_some_and(|n| !adesh_runtime::looks_like_handle(n as u64))
    }

    /// The word of the integer `value` in a place without a static type. The
    /// result is a new handle if the word looks like one.
    pub fn box_ambiguous(&mut self, expr: &HirExpr, value: VirtualRegister) -> VirtualRegister {
        if !self.may_be_ambiguous(expr)
            || self.func.vreg_class(value) == adesh_codegen::machine_ir::RegisterClass::Float
        {
            return value;
        }
        let out = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: reg(value),
        });
        let (box_lbl, done_lbl) = (self.fresh_label("box_int"), self.fresh_label("int_boxed"));
        self.emit_handle_tests(vec![value], &box_lbl);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        let first = self.func.blocks.len();
        self.current_block_id = self.func.create_block(&box_lbl);
        let handle = self.call_for_word("aot_make_i64", &[value]);
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: reg(handle),
        });
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        self.cold_blocks
            .extend(self.func.blocks[first..].iter().map(|b| b.id));
        self.current_block_id = self.func.create_block(&done_lbl);
        out
    }

    /// `ask(value)` for a value without static type that may be a handle, and
    /// `value` itself if it is an integer.
    pub(super) fn unless_integer(
        &mut self,
        value: VirtualRegister,
        ask: impl FnOnce(&mut Self) -> VirtualRegister,
    ) -> VirtualRegister {
        let out = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: reg(value),
        });
        let (ask_lbl, done_lbl) = (self.fresh_label("ask"), self.fresh_label("asked"));
        self.emit_handle_tests(vec![value], &ask_lbl);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        let first = self.func.blocks.len();
        self.current_block_id = self.func.create_block(&ask_lbl);
        let word = ask(self);
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: reg(word),
        });
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        self.cold_blocks
            .extend(self.func.blocks[first..].iter().map(|b| b.id));
        self.current_block_id = self.func.create_block(&done_lbl);
        out
    }

    /// Whether an operation on two values without static type may treat them
    /// as integers after a look at the words.
    pub(super) fn may_both_be_integers(&self, lhs: &HirExpr, rhs: &HirExpr) -> bool {
        let is_untyped = |e| matches!(self.infer_expr_type(e), None | Some(HirType::Any));
        self.counts_owners()
            && self.checks_overflow()
            && [lhs, rhs]
                .into_iter()
                .all(|e| is_untyped(e) && !self.is_bigint_expr(e))
    }

    /// The word that a function without result type returns for `value`, which
    /// the caller gets with its owner: an integer as it is, without the handle.
    pub fn returned_word(&mut self, value: VirtualRegister) -> VirtualRegister {
        let out = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: reg(value),
        });
        let (ask_lbl, done_lbl) = (self.fresh_label("unbox"), self.fresh_label("unboxed"));
        self.emit_handle_tests(vec![value], &ask_lbl);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        self.current_block_id = self.func.create_block(&ask_lbl);
        // Keep a fixed-width integer boxed. Unboxing it would make the caller
        // see only the numeric value, and `typeof(id(1u32))` would report `u8`.
        let word = self.call_for_word("aot_keep_typed_word", &[value]);
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: reg(word),
        });
        self.emit_call_with_args("aot_release_replaced", &[value, word]);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        self.current_block_id = self.func.create_block(&done_lbl);
        out
    }

    /// Whether a value without static type is true: a word that is not 0. The
    /// result is zero or not.
    pub fn truth_of_untyped(&mut self, value: VirtualRegister) -> VirtualRegister {
        let out = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: reg(value),
        });
        let (ask_lbl, done_lbl) = (self.fresh_label("truth"), self.fresh_label("truth_done"));
        self.emit_handle_tests(vec![value], &ask_lbl);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        self.current_block_id = self.func.create_block(&ask_lbl);
        let flag = self.call_for_word("aot_to_bool", &[value]);
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: reg(flag),
        });
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        self.current_block_id = self.func.create_block(&done_lbl);
        out
    }

    /// Release `value`, which is a handle only if [`Self::box_ambiguous`] made
    /// one.
    pub fn release_ambiguous(&mut self, value: VirtualRegister) {
        let (release_lbl, done_lbl) = (
            self.fresh_label("release_int"),
            self.fresh_label("int_released"),
        );
        self.emit_handle_tests(vec![value], &release_lbl);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        let first = self.func.blocks.len();
        self.current_block_id = self.func.create_block(&release_lbl);
        self.emit_call_with_args("aot_release_handle", &[value]);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        self.cold_blocks
            .extend(self.func.blocks[first..].iter().map(|b| b.id));
        self.current_block_id = self.func.create_block(&done_lbl);
    }

    /// Whether an operand of an ordering comparison may be something other
    /// than a raw number.
    pub fn compare_may_be_dynamic(&self, lhs: &HirExpr, rhs: &HirExpr) -> bool {
        self.checks_overflow()
            && [lhs, rhs]
                .iter()
                .any(|e| !is_scalar_number_type(self.infer_expr_type(e).as_ref()))
    }

    /// `out = lhs op rhs` for an ordering comparison of values that may be
    /// handles. Raw integers are compared inline.
    pub fn emit_dynamic_compare(
        &mut self,
        op: BinOp,
        lhs: (&HirExpr, VirtualRegister),
        rhs: (&HirExpr, VirtualRegister),
        out: VirtualRegister,
    ) {
        let dynamic_lbl = self.fresh_label("cmp_dynamic");
        let done_lbl = self.fresh_label("cmp_done");
        let types = [lhs, rhs].map(|(e, r)| (self.infer_expr_type(e), r));
        // A string is a pointer, not a tagged handle: nothing to test inline.
        let always_dynamic = types.iter().any(|(ty, _)| {
            !matches!(ty, None | Some(HirType::Any)) && !is_scalar_number_type(ty.as_ref())
        });
        if !always_dynamic {
            let untyped = types
                .iter()
                .filter(|(ty, _)| !is_scalar_number_type(ty.as_ref()))
                .map(|(_, r)| *r)
                .collect();
            self.emit_handle_tests(untyped, &dynamic_lbl);
            self.emit(MachineInstruction::Compare {
                lhs: reg(lhs.1),
                rhs: reg(rhs.1),
            });
            self.emit(MachineInstruction::SetCc {
                dst: reg(out),
                cc: match op {
                    BinOp::Lt => ConditionCode::LessThan,
                    BinOp::Le => ConditionCode::LessOrEqual,
                    BinOp::Gt => ConditionCode::GreaterThan,
                    _ => ConditionCode::GreaterOrEqual,
                },
            });
            self.emit(MachineInstruction::Branch {
                target: done_lbl.clone(),
            });
        } else {
            self.emit(MachineInstruction::Branch {
                target: dynamic_lbl.clone(),
            });
        }

        let first = self.func.blocks.len();
        self.current_block_id = self.func.create_block(&dynamic_lbl);
        let order = if self.counts_owners() {
            let (l, l_kind) = self.word_of_operand(lhs.0, lhs.1);
            let (r, r_kind) = self.word_of_operand(rhs.0, rhs.1);
            let l_kind = self.emit_imm_vreg(l_kind as i64);
            let r_kind = self.emit_imm_vreg(r_kind as i64);
            self.call_for_word("aot_words_compare", &[l, l_kind, r, r_kind])
        } else {
            let l = self.wrap_vreg_to_handle(lhs.0, lhs.1);
            let r = self.wrap_vreg_to_handle(rhs.0, rhs.1);
            self.call_for_word("aot_value_compare", &[l, r])
        };
        self.emit_index_error_check();
        self.emit_order_test(op, order, out);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        if !always_dynamic {
            self.cold_blocks
                .extend(self.func.blocks[first..].iter().map(|b| b.id));
        }
        self.current_block_id = self.func.create_block(&done_lbl);
    }

    /// Whether `value`, which `expr` was lowered to, is a 64-bit signed integer
    /// and never the handle of one.
    fn is_int_word_of(&self, expr: &HirExpr, value: VirtualRegister) -> bool {
        self.func.vreg_class(value) != adesh_codegen::machine_ir::RegisterClass::Float
            && !self.is_bigint_expr(expr)
            && matches!(
                self.infer_expr_type(expr),
                Some(HirType::Int | HirType::I64)
            )
    }

    /// `out = lhs == rhs` or `lhs != rhs` for values that may be handles. An
    /// integer is compared inline with a value that turns out to be one too.
    pub fn emit_dynamic_equality(
        &mut self,
        op: &BinOp,
        lhs: (&HirExpr, VirtualRegister),
        rhs: (&HirExpr, VirtualRegister),
        out: VirtualRegister,
    ) {
        let is_ne = matches!(op, BinOp::Ne | BinOp::StrictNe);
        let types = [lhs, rhs].map(|(e, _)| self.infer_expr_type(e));
        let is_integer = |ty: &Option<HirType>| matches!(ty, Some(HirType::Int | HirType::I64));
        let is_untyped = |ty: &Option<HirType>| matches!(ty, None | Some(HirType::Any));
        let untyped = match &types {
            [l, r] if is_integer(l) && is_untyped(r) => Some(rhs.1),
            [l, r] if is_integer(r) && is_untyped(l) => Some(lhs.1),
            _ => None,
        };
        if [lhs, rhs]
            .iter()
            .all(|&(e, value)| self.is_int_word_of(e, value))
        {
            self.emit(MachineInstruction::Compare {
                lhs: reg(lhs.1),
                rhs: reg(rhs.1),
            });
            self.emit(MachineInstruction::SetCc {
                dst: reg(out),
                cc: if is_ne {
                    ConditionCode::NotEqual
                } else {
                    ConditionCode::Equal
                },
            });
            return;
        }
        let dynamic_lbl = self.fresh_label("eq_dynamic");
        let done_lbl = self.fresh_label("eq_done");
        if let Some(untyped) = untyped {
            self.emit_handle_tests(vec![untyped], &dynamic_lbl);
            self.emit(MachineInstruction::Compare {
                lhs: reg(lhs.1),
                rhs: reg(rhs.1),
            });
            self.emit(MachineInstruction::SetCc {
                dst: reg(out),
                cc: if is_ne {
                    ConditionCode::NotEqual
                } else {
                    ConditionCode::Equal
                },
            });
            self.emit(MachineInstruction::Branch {
                target: done_lbl.clone(),
            });
        }
        let first = self.func.blocks.len();
        if untyped.is_some() {
            self.current_block_id = self.func.create_block(&dynamic_lbl);
        }
        let (l, l_kind) = self.word_of_operand(lhs.0, lhs.1);
        let (r, r_kind) = self.word_of_operand(rhs.0, rhs.1);
        let l_kind = self.emit_imm_vreg(l_kind as i64);
        let r_kind = self.emit_imm_vreg(r_kind as i64);
        let equal = self.call_for_word("aot_words_equal", &[l, l_kind, r, r_kind]);
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: reg(equal),
        });
        if is_ne {
            self.emit(MachineInstruction::Xor {
                dst: reg(out),
                src: MachineOperand::Immediate(1),
            });
        }
        if untyped.is_some() {
            self.emit(MachineInstruction::Branch {
                target: done_lbl.clone(),
            });
            self.cold_blocks
                .extend(self.func.blocks[first..].iter().map(|b| b.id));
            self.current_block_id = self.func.create_block(&done_lbl);
        }
    }

    /// `out` says whether `order`, a result of the runtime, satisfies `op`.
    pub(super) fn emit_order_test(
        &mut self,
        op: BinOp,
        order: VirtualRegister,
        out: VirtualRegister,
    ) {
        // -1, 0 or 1; 2 if the numbers are unordered.
        let (cc, bound) = match op {
            BinOp::Lt => (ConditionCode::LessThan, 0),
            BinOp::Le => (ConditionCode::LessOrEqual, 0),
            BinOp::Gt => (ConditionCode::Equal, 1),
            _ => (ConditionCode::BelowOrEqual, 1),
        };
        self.emit(MachineInstruction::Compare {
            lhs: reg(order),
            rhs: MachineOperand::Immediate(bound),
        });
        self.emit(MachineInstruction::SetCc { dst: reg(out), cc });
    }

    /// `++` and `--`.
    pub fn emit_step_by_one(&mut self, dst: VirtualRegister, target: &HirExpr, increment: bool) {
        let op = if increment { BinOp::Add } else { BinOp::Sub };
        let one = HirExpr::Literal(HirLiteral::Int(1));
        let ty = self.int_result_type(target, &one);
        self.emit_int_arith(op, dst, MachineOperand::Immediate(1), &ty);
    }

    /// Whether a constant result of `lhs op rhs` is one the checked operation
    /// would return.
    pub fn constant_fits_operands(
        &self,
        value: i64,
        op: &BinOp,
        lhs: &HirExpr,
        rhs: &HirExpr,
    ) -> bool {
        if !self.checks_overflow() || !matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul) {
            return true;
        }
        let (lo, hi) = int_range(&self.int_result_type(lhs, rhs)).expect("integer type");
        (lo..=hi).contains(&(value as i128))
    }

    /// Emit `dst = -dst`, raising `integer overflow` if it does not fit `ty`.
    pub fn emit_int_neg(&mut self, dst: VirtualRegister, ty: &HirType) {
        if !self.checks_overflow() {
            self.emit(MachineInstruction::Neg { dst: reg(dst) });
            return;
        }
        let value = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(value),
            src: reg(dst),
        });
        self.emit(MachineInstruction::Move {
            dst: reg(dst),
            src: MachineOperand::Immediate(0),
        });
        self.emit_int_arith(BinOp::Sub, dst, reg(value), ty);
    }

    /// Whether the integer computed by `expr` may not fit the declared `ty`.
    pub fn int_store_needs_check(&self, expr: &HirExpr, ty: &HirType) -> bool {
        let Some((lo, hi)) = int_range(ty) else {
            return false;
        };
        self.checks_overflow()
            && match self.int_operand(expr) {
                Operand::Constant(n) => !(lo..=hi).contains(&n),
                Operand::Typed(from) => !contains(ty, &from),
            }
    }

    /// Raise an error unless `value`, computed by `expr`, fits the declared
    /// type it is stored to. `value` must be a raw integer word if `expr` has
    /// an integer type.
    pub fn emit_int_store_check(&mut self, expr: &HirExpr, value: VirtualRegister, ty: &HirType) {
        let is_int = self
            .infer_expr_type(expr)
            .is_none_or(|t| int_range(&t).is_some());
        let is_known_int = is_int && self.is_int_word(expr);
        if !is_known_int
            || !self.int_store_needs_check(expr, ty)
            || self.is_expr_float(expr, value)
            || self.is_bigint_expr(expr)
        {
            return;
        }
        if matches!(ty, HirType::I64 | HirType::Int | HirType::U64) {
            // The two 64-bit types differ exactly in the values whose top bit
            // is set.
            self.emit(MachineInstruction::Compare {
                lhs: reg(value),
                rhs: MachineOperand::Immediate(0),
            });
            self.emit_error_branch(ConditionCode::LessThan, &range_message(ty));
        } else {
            self.emit_range_test(value, ty);
            self.emit_error_branch(ConditionCode::Above, &range_message(ty));
        }
    }

    /// Whether `expr` certainly evaluates to a raw integer word rather than a
    /// handle to a dynamic value.
    pub fn is_int_word(&self, expr: &HirExpr) -> bool {
        match expr {
            HirExpr::LoadVar(name) if self.promoted_types.contains_key(name) => true,
            _ => self
                .infer_expr_type(expr)
                .is_some_and(|t| int_range(&t).is_some()),
        }
    }

    /// Compare so that `Above` holds exactly when `value` is outside `ty`, a
    /// type narrower than the word.
    fn emit_range_test(&mut self, value: VirtualRegister, ty: &HirType) {
        let (lo, hi) = int_range(ty).expect("integer type");
        let biased = if lo == 0 {
            value
        } else {
            let biased = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: reg(biased),
                src: reg(value),
            });
            self.emit(MachineInstruction::Sub {
                dst: reg(biased),
                src: MachineOperand::Immediate(lo as i64),
            });
            biased
        };
        self.emit(MachineInstruction::Compare {
            lhs: reg(biased),
            rhs: MachineOperand::Immediate((hi - lo) as i64),
        });
    }

    fn emit_overflow_branch(&mut self, cc: ConditionCode) {
        self.emit_error_branch(cc, OVERFLOW_MESSAGE);
    }

    /// If `cc` holds, leave for a cold block that throws `message`.
    pub fn emit_error_branch(&mut self, cc: ConditionCode, message: &str) {
        let ok = self.fresh_label("int_ok");
        let (cold, is_new) = self.cold_error_label(message);
        self.emit(MachineInstruction::BranchCc {
            cc,
            target: cold.clone(),
        });
        self.emit(MachineInstruction::Branch { target: ok.clone() });
        if is_new {
            let first = self.func.blocks.len();
            self.current_block_id = self.func.create_block(&cold);
            for (slot, value) in self.promoted_slots.clone() {
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(slot),
                    src: reg(value),
                });
            }
            let error = self.lower_literal(&HirLiteral::String(message.to_string()));
            self.emit_throw(error, false);
            self.cold_blocks
                .extend(self.func.blocks[first..].iter().map(|b| b.id));
        }
        self.current_block_id = self.func.create_block(&ok);
    }

    /// Move error blocks out of the way of the code that normally runs.
    pub fn sink_cold_blocks(&mut self) {
        if self.cold_blocks.is_empty() {
            return;
        }
        let cold = std::mem::take(&mut self.cold_blocks);
        // Every block around a cold one ends in an explicit branch, so the
        // order carries no meaning.
        let (cold, mut blocks): (Vec<_>, Vec<_>) = std::mem::take(&mut self.func.blocks)
            .into_iter()
            .partition(|b| cold.contains(&b.id));
        blocks.extend(cold.into_iter().map(|mut block| {
            block.is_cold = true;
            block
        }));
        self.func.blocks = blocks;
    }
}

fn range_message(ty: &HirType) -> String {
    let (lo, hi) = int_range(ty).expect("integer type");
    format!("value is out of range for {} ({lo}..{hi})", type_name(ty))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_take_the_type_of_the_other_operand() {
        let u8_ = || Operand::Typed(HirType::U8);
        assert_eq!(combine(u8_(), Operand::Constant(1)), HirType::U8);
        assert_eq!(combine(u8_(), Operand::Constant(300)), HirType::I64);
        assert_eq!(combine(Operand::Constant(-1), u8_()), HirType::I64);
        assert_eq!(combine(u8_(), Operand::Typed(HirType::U32)), HirType::U32);
        assert_eq!(combine(u8_(), Operand::Typed(HirType::I8)), HirType::I64);
    }
}
