//! Removal of comparisons that nothing reads, or that set the condition flags
//! to what they already are.

use crate::error::CodegenError;
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, RegisterClass,
    VirtualRegister,
};
use crate::opt::pass::MachinePass;

type Inst = MachineInstruction;
type Op = MachineOperand;

/// Only for targets where `and`, `or` and `xor` set all flags as a comparison
/// of the result with zero does, like x86-64. Those of additions do not: they
/// tell of overflow.
#[derive(Default)]
pub struct KnownFlagsPass;

fn word(func: &MachineFunction, op: &Op) -> Option<VirtualRegister> {
    match op {
        Op::Register(MachineRegister::Virtual(reg))
            if func.vreg_class(*reg) == RegisterClass::Gpr
                && func.vreg_widths.get(reg).is_none_or(|width| *width == 8) =>
        {
            Some(*reg)
        }
        _ => None,
    }
}

impl MachinePass for KnownFlagsPass {
    fn name(&self) -> &'static str {
        "KnownFlags"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let live = func.flags_live_after();
        let mut changed = false;
        for (index, live) in live.iter().enumerate() {
            // The register that the flags compare with zero.
            let mut known = None;
            let mut keep = Vec::with_capacity(live.len());
            for (inst, live) in func.blocks[index].instructions.iter().zip(live) {
                let compared = match inst {
                    Inst::Compare {
                        lhs,
                        rhs: Op::Immediate(0),
                    } => word(func, lhs),
                    Inst::Test { lhs, rhs } if lhs == rhs => word(func, lhs),
                    _ => None,
                };
                let is_test = matches!(inst, Inst::Compare { .. } | Inst::Test { .. });
                let is_known = compared.is_some() && compared == known;
                keep.push(!(is_test && (!live || is_known)));
                if compared.is_some() {
                    known = compared;
                } else if let Inst::And { dst, .. } | Inst::Or { dst, .. } | Inst::Xor { dst, .. } =
                    inst
                {
                    known = word(func, dst);
                } else if !inst.preserves_flags()
                    || known.is_some_and(|reg| inst.clobbered_vregs().contains(&reg))
                {
                    known = None;
                }
            }
            changed |= keep.contains(&false);
            let mut keep = keep.into_iter();
            let insts = &mut func.blocks[index].instructions;
            insts.retain(|_| keep.next().expect("one for each"));
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::ConditionCode;

    fn and(reg: u32) -> Inst {
        Inst::And {
            dst: Op::reg(reg),
            src: Op::imm(1),
        }
    }

    fn compare(reg: u32, with: i64) -> Inst {
        Inst::Compare {
            lhs: Op::reg(reg),
            rhs: Op::imm(with),
        }
    }

    fn set(reg: u32) -> Inst {
        Inst::SetCc {
            dst: Op::reg(reg),
            cc: ConditionCode::Equal,
        }
    }

    fn copy(dst: u32, src: u32) -> Inst {
        Inst::Move {
            dst: Op::reg(dst),
            src: Op::reg(src),
        }
    }

    fn tests_left(insts: Vec<Inst>) -> usize {
        let mut func = MachineFunction::new("f");
        for _ in 0..4 {
            func.alloc_vreg();
        }
        func.blocks[0].instructions = insts;
        func.blocks[0].instructions.push(Inst::Return);
        KnownFlagsPass.run_on_function(&mut func).unwrap();
        let insts = func.blocks[0].instructions.iter();
        insts
            .filter(|inst| matches!(inst, Inst::Compare { .. }))
            .count()
    }

    #[test]
    fn a_result_is_not_compared_with_zero_again() {
        assert_eq!(tests_left(vec![and(0), compare(0, 0), set(1)]), 0);
        let between = vec![and(0), copy(2, 3), compare(0, 0), set(1)];
        assert_eq!(tests_left(between), 0);
        // Another number, register, or value.
        assert_eq!(tests_left(vec![and(0), compare(0, 1), set(1)]), 1);
        assert_eq!(tests_left(vec![and(0), compare(2, 0), set(1)]), 1);
        let changed = vec![and(0), copy(0, 2), compare(0, 0), set(1)];
        assert_eq!(tests_left(changed), 1);
        // The flags of a sum tell of overflow.
        let add = Inst::Add {
            dst: Op::reg(0),
            src: Op::imm(1),
        };
        assert_eq!(tests_left(vec![and(0), add, compare(0, 0), set(1)]), 1);
    }

    #[test]
    fn a_comparison_that_nothing_reads_is_removed() {
        assert_eq!(tests_left(vec![compare(0, 5)]), 0);
        assert_eq!(tests_left(vec![compare(0, 5), compare(1, 5), set(1)]), 1);
    }
}
