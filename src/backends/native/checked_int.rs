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
    FunctionLoweringContext, eval_const_expr, is_scalar_number_type,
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

fn reg(r: VirtualRegister) -> MachineOperand {
    MachineOperand::Register(MachineRegister::Virtual(r))
}

impl FunctionLoweringContext<'_> {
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
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });

        let first = self.func.blocks.len();
        self.current_block_id = self.func.create_block(&dynamic_lbl);
        let l = self.wrap_vreg_to_handle(lhs.0, lhs.1);
        let r = self.wrap_vreg_to_handle(rhs.0, rhs.1);
        self.emit_dynamic_arith(op, l, r, out);
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        self.cold_blocks
            .extend(self.func.blocks[first..].iter().map(|b| b.id));
        self.current_block_id = self.func.create_block(&done_lbl);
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
        self.emit(MachineInstruction::Branch {
            target: done_lbl.clone(),
        });
        let first = self.func.blocks.len();
        self.current_block_id = self.func.create_block(&dynamic_lbl);
        let l = self.wrap_vreg_to_handle(lhs.0, lhs.1);
        let r = self.wrap_vreg_to_handle(rhs.0, rhs.1);
        self.emit_dynamic_arith(op, l, r, out);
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
        let l = self.wrap_vreg_to_handle(lhs.0, lhs.1);
        let r = self.wrap_vreg_to_handle(rhs.0, rhs.1);
        self.emit_call_with_args("aot_value_compare", &[l, r]);
        self.emit_index_error_check();
        let order = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(order),
            src: MachineOperand::Register(MachineRegister::Physical(self.return_reg())),
        });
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
