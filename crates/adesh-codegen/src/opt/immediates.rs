//! Constants as operands.
//!
//! Lowering loads every constant into a register. An instruction that takes a
//! constant itself does not need that register, so one that would have to live
//! through a whole loop, or be spilled there, disappears.

use crate::error::CodegenError;
use crate::fast_hash::HashMap;
use crate::machine_ir::{
    ConditionCode, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
    MoveLocation, RegisterClass, VirtualRegister,
};
use crate::opt::pass::MachinePass;

/// Only for targets whose integer instructions all work on whole 64-bit
/// registers and extend the sign of 32-bit constants.
#[derive(Default)]
pub struct ImmediateOperandPass;

impl ImmediateOperandPass {
    /// The registers that hold one constant in the whole function.
    fn constants(func: &MachineFunction) -> HashMap<VirtualRegister, i64> {
        let mut values: HashMap<VirtualRegister, Option<i64>> = HashMap::default();
        for inst in func.blocks.iter().flat_map(|block| &block.instructions) {
            let constant = match inst {
                MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                    src: MachineOperand::Immediate(value),
                } if is_word(func, *dst) => Some(*value),
                _ => None,
            };
            for reg in inst.clobbered_vregs() {
                values
                    .entry(reg)
                    .and_modify(|value| *value = None)
                    .or_insert(constant);
            }
        }
        values
            .into_iter()
            .filter_map(|(reg, value)| Some((reg, value?)))
            .collect()
    }
}

fn is_word(func: &MachineFunction, reg: VirtualRegister) -> bool {
    func.vreg_class(reg) == RegisterClass::Gpr
        && func.vreg_widths.get(&reg).is_none_or(|width| *width == 8)
}

impl MachinePass for ImmediateOperandPass {
    fn name(&self) -> &'static str {
        "ImmediateOperands"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let constants = Self::constants(func);
        if constants.is_empty() {
            return Ok(false);
        }
        let constant = |op: &MachineOperand| match op {
            MachineOperand::Register(MachineRegister::Virtual(reg)) => constants.get(reg).copied(),
            _ => None,
        };
        let mut changed = false;
        let mut blocks = std::mem::take(&mut func.blocks);
        for inst in blocks.iter_mut().flat_map(|block| &mut block.instructions) {
            let replacement = match inst {
                MachineInstruction::Add { src, .. }
                | MachineInstruction::Sub { src, .. }
                | MachineInstruction::Mul { src, .. }
                | MachineInstruction::And { src, .. }
                | MachineInstruction::Or { src, .. }
                | MachineInstruction::Xor { src, .. }
                | MachineInstruction::Shl { src, .. }
                | MachineInstruction::Shr { src, .. }
                | MachineInstruction::Sar { src, .. }
                | MachineInstruction::Compare { rhs: src, .. }
                | MachineInstruction::Test { rhs: src, .. }
                | MachineInstruction::Store { src, size: 8, .. } => constant(src)
                    .filter(|value| i32::try_from(*value).is_ok())
                    .map(|value| (src, value)),
                // The guards for these divisors come before the instruction.
                MachineInstruction::Div { src, .. }
                | MachineInstruction::UDiv { src, .. }
                | MachineInstruction::Mod { src, .. }
                | MachineInstruction::UMod { src, .. } => constant(src)
                    .filter(|value| !matches!(value, 0 | -1) && i32::try_from(*value).is_ok())
                    .map(|value| (src, value)),
                MachineInstruction::Move {
                    dst: MachineOperand::Register(dst),
                    src,
                } => {
                    let is_word = match *dst {
                        MachineRegister::Virtual(dst) => is_word(func, dst),
                        MachineRegister::Physical(dst) => dst.class() == RegisterClass::Gpr,
                    };
                    constant(src).filter(|_| is_word).map(|value| (src, value))
                }
                MachineInstruction::ParallelMove { moves } => {
                    for movement in moves {
                        if let MoveLocation::VirtualRegister(reg) = movement.src
                            && let MoveLocation::PhysicalRegister(dst) = movement.dst
                            && movement.size == 8
                            && dst.class() == RegisterClass::Gpr
                            && let Some(value) = constants.get(&reg)
                        {
                            movement.src = MoveLocation::Immediate(*value);
                            changed = true;
                        }
                    }
                    None
                }
                _ => None,
            };
            if let Some((src, value)) = replacement {
                *src = MachineOperand::Immediate(value);
                changed = true;
            }
        }
        func.blocks = blocks;
        changed |= swap_comparisons(func, &constants);
        Ok(changed)
    }
}

/// `cmp constant, x` takes no immediate, but `cmp x, constant` does. The branch
/// after it asks the other way round then.
fn swap_comparisons(func: &mut MachineFunction, constants: &HashMap<VirtualRegister, i64>) -> bool {
    let is_constant = |op: &MachineOperand| match op {
        MachineOperand::Register(MachineRegister::Virtual(reg)) => constants
            .get(reg)
            .is_some_and(|value| i32::try_from(*value).is_ok()),
        _ => false,
    };
    let mut found = Vec::new();
    for (block, code) in func.blocks.iter().enumerate() {
        for (at, pair) in code.instructions.windows(2).enumerate() {
            if let [
                MachineInstruction::Compare { lhs, rhs },
                MachineInstruction::BranchCc { cc, .. },
            ] = pair
                && is_constant(lhs)
                && matches!(
                    rhs,
                    MachineOperand::Register(_) | MachineOperand::Memory { .. }
                )
                && let Some(cc) = mirrored(*cc)
            {
                found.push((block, at, cc));
            }
        }
    }
    if found.is_empty() {
        return false;
    }
    let is_read_later = func.flags_live_after();
    let mut changed = false;
    for (block, at, mirrored) in found {
        if is_read_later[block][at + 1] {
            continue;
        }
        let code = &mut func.blocks[block].instructions;
        if let MachineInstruction::Compare { lhs, rhs } = &mut code[at] {
            let value = match lhs {
                MachineOperand::Register(MachineRegister::Virtual(reg)) => constants[reg],
                _ => continue,
            };
            *lhs = std::mem::replace(rhs, MachineOperand::Immediate(value));
        }
        if let MachineInstruction::BranchCc { cc, .. } = &mut code[at + 1] {
            *cc = mirrored;
        }
        changed = true;
    }
    changed
}

/// What `a cc b` is for `b` and `a`.
fn mirrored(cc: ConditionCode) -> Option<ConditionCode> {
    use ConditionCode::*;
    Some(match cc {
        Equal | NotEqual | Zero | NotZero => cc,
        LessThan => GreaterThan,
        LessOrEqual => GreaterOrEqual,
        GreaterThan => LessThan,
        GreaterOrEqual => LessOrEqual,
        Below => Above,
        BelowOrEqual => AboveOrEqual,
        Above => Below,
        AboveOrEqual => BelowOrEqual,
        Parity | NotParity | Overflow | NoOverflow => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    type Inst = MachineInstruction;
    type Op = MachineOperand;

    fn run(vregs: u32, insts: Vec<Inst>, prepare: impl FnOnce(&mut MachineFunction)) -> Vec<Inst> {
        let mut func = MachineFunction::new("f");
        for _ in 0..vregs {
            func.alloc_vreg();
        }
        prepare(&mut func);
        func.blocks[0].instructions = insts;
        ImmediateOperandPass.run_on_function(&mut func).unwrap();
        func.blocks.remove(0).instructions
    }

    fn v(reg: u32) -> Op {
        Op::Register(MachineRegister::Virtual(VirtualRegister(reg)))
    }

    fn set(reg: u32, value: i64) -> Inst {
        Inst::Move {
            dst: v(reg),
            src: Op::Immediate(value),
        }
    }

    fn add(dst: u32, src: Op) -> Inst {
        Inst::Add { dst: v(dst), src }
    }

    #[test]
    fn a_constant_becomes_an_operand() {
        let compare = |rhs| Inst::Compare { lhs: v(1), rhs };
        let insts = vec![set(0, 7), add(1, v(0)), compare(v(0))];
        let out = run(2, insts, |_| {});
        assert_eq!(out[1], add(1, Op::Immediate(7)));
        assert_eq!(out[2], compare(Op::Immediate(7)));
    }

    #[test]
    fn a_constant_goes_to_the_right_of_a_comparison() {
        let branch = |cc| Inst::BranchCc {
            cc,
            target: "f_end".to_string(),
        };
        let length = Op::Memory {
            base: MachineRegister::Virtual(VirtualRegister(1)),
            offset: 8,
            index: None,
        };
        let code = |lhs: Op, rhs: Op, cc| vec![set(0, 7), Inst::Compare { lhs, rhs }, branch(cc)];
        for other in [length, v(1)] {
            for (asked, answered) in [
                (ConditionCode::AboveOrEqual, ConditionCode::BelowOrEqual),
                (ConditionCode::LessThan, ConditionCode::GreaterThan),
                (ConditionCode::Equal, ConditionCode::Equal),
            ] {
                let out = run(2, code(v(0), other.clone(), asked), |_| {});
                assert_eq!(out, code(other.clone(), Op::Immediate(7), answered));
            }
            // Two readers of the flags, of which one would get the wrong answer.
            let mut insts = code(v(0), other, ConditionCode::LessThan);
            insts.push(branch(ConditionCode::Equal));
            assert_eq!(run(2, insts.clone(), |_| {}), insts);
        }
    }

    #[test]
    fn a_register_with_a_second_value_is_no_constant() {
        for second in [set(0, 7), add(0, Op::Immediate(1))] {
            let insts = vec![set(0, 7), add(1, v(0)), second];
            assert_eq!(run(2, insts.clone(), |_| {}), insts);
        }
    }

    #[test]
    fn constants_that_no_instruction_takes_stay_in_registers() {
        let insts = vec![set(0, 1 << 40), add(1, v(0))];
        assert_eq!(run(2, insts.clone(), |_| {}), insts);
        // The guard for a division by zero has its own opinion on these.
        for divisor in [0, -1] {
            let div = Inst::Div {
                dst: v(1),
                src: v(0),
            };
            let insts = vec![set(0, divisor), div];
            assert_eq!(run(2, insts.clone(), |_| {}), insts);
        }
        // Less than a word: the rest of the register is not known.
        let insts = vec![set(0, 7), add(1, v(0))];
        let narrow = |func: &mut MachineFunction| func.set_vreg_width(VirtualRegister(0), 4);
        assert_eq!(run(2, insts.clone(), narrow), insts);
    }
}
