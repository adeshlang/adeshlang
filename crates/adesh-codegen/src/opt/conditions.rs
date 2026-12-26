//! Branches on the condition itself.
//!
//! `if (a != b)` arrives as a comparison that makes a 0 or 1 and a second one
//! that tests it. The flags of the first are still there.

use crate::error::CodegenError;
use crate::machine_ir::{
    ConditionCode, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
};
use crate::opt::branch_opt::BranchOptimizationPass;
use crate::opt::pass::MachinePass;

/// Only for targets where a branch can test all conditions that `SetCc` can.
#[derive(Default)]
pub struct ConditionBranchPass;

/// Whether `inst` compares `reg` with zero.
fn tests(inst: &MachineInstruction, reg: &MachineOperand) -> bool {
    match inst {
        MachineInstruction::Compare { lhs, rhs } => {
            lhs == reg && *rhs == MachineOperand::Immediate(0)
        }
        MachineInstruction::Test { lhs, rhs } => lhs == reg && rhs == reg,
        _ => false,
    }
}

/// The branch at `at` and the condition that decides it.
fn direct(insts: &[MachineInstruction], at: usize) -> Option<ConditionCode> {
    let MachineInstruction::BranchCc { cc, .. } = &insts[at] else {
        return None;
    };
    let test = at.checked_sub(1)?;
    let (MachineInstruction::Compare { lhs: reg, .. } | MachineInstruction::Test { lhs: reg, .. }) =
        &insts[test]
    else {
        return None;
    };
    let MachineOperand::Register(MachineRegister::Virtual(vreg)) = reg else {
        return None;
    };
    if !tests(&insts[test], reg) {
        return None;
    }
    for inst in insts[..test].iter().rev() {
        if let MachineInstruction::SetCc { dst, cc: known } = inst
            && dst == reg
        {
            return match cc {
                ConditionCode::NotEqual | ConditionCode::NotZero => Some(*known),
                ConditionCode::Equal | ConditionCode::Zero => {
                    Some(BranchOptimizationPass::invert_cc(*known))
                }
                _ => None,
            };
        }
        if !inst.preserves_flags() || inst.clobbered_vregs().contains(vreg) {
            return None;
        }
    }
    None
}

impl MachinePass for ConditionBranchPass {
    fn name(&self) -> &'static str {
        "ConditionBranches"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let mut found = Vec::new();
        for (block, insts) in func.blocks.iter().map(|b| &b.instructions).enumerate() {
            found.extend((1..insts.len()).filter_map(|at| Some((block, at, direct(insts, at)?))));
        }
        if found.is_empty() {
            return Ok(false);
        }
        // The flags of the second comparison must have no other reader.
        let live = func.flags_live_after();
        let mut changed = false;
        for (block, at, condition) in found.into_iter().rev() {
            if live[block][at] {
                continue;
            }
            let insts = &mut func.blocks[block].instructions;
            if let MachineInstruction::BranchCc { cc, .. } = &mut insts[at] {
                *cc = condition;
            }
            insts.remove(at - 1);
            changed = true;
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Inst = MachineInstruction;

    fn run(between: Vec<Inst>, cc: ConditionCode, after: Vec<Inst>) -> Vec<Inst> {
        let mut func = MachineFunction::new("f");
        for _ in 0..3 {
            func.alloc_vreg();
        }
        let reg = MachineOperand::reg;
        let insts = &mut func.blocks[0].instructions;
        insts.push(Inst::FCmp {
            lhs: reg(0),
            rhs: reg(1),
            size: 8,
        });
        insts.push(Inst::SetCc {
            dst: reg(2),
            cc: ConditionCode::Above,
        });
        insts.extend(between);
        insts.push(Inst::Compare {
            lhs: reg(2),
            rhs: MachineOperand::Immediate(0),
        });
        insts.push(Inst::BranchCc {
            cc,
            target: "other".into(),
        });
        insts.extend(after);
        insts.push(Inst::Return);
        func.create_block("other");
        func.blocks[1].push(Inst::Return);
        ConditionBranchPass.run_on_function(&mut func).unwrap();
        func.blocks.remove(0).instructions
    }

    fn compares(insts: &[Inst]) -> bool {
        insts.iter().any(|i| matches!(i, Inst::Compare { .. }))
    }

    #[test]
    fn a_branch_uses_the_first_comparison() {
        for (cc, expected) in [
            (ConditionCode::NotEqual, ConditionCode::Above),
            (ConditionCode::Equal, ConditionCode::BelowOrEqual),
        ] {
            let out = run(vec![], cc, vec![]);
            assert!(!compares(&out));
            let branch = Inst::BranchCc {
                cc: expected,
                target: "other".into(),
            };
            assert!(out.contains(&branch), "{out:?}");
        }
    }

    #[test]
    fn a_second_comparison_that_is_needed_stays() {
        let reg = MachineOperand::reg;
        let add = Inst::Add {
            dst: reg(0),
            src: reg(1),
        };
        let set = Inst::Move {
            dst: reg(2),
            src: reg(0),
        };
        let flags = Inst::SetCc {
            dst: reg(0),
            cc: ConditionCode::Equal,
        };
        // Other flags, another value, a condition a bit does not have, and
        // another reader.
        for (between, cc, after) in [
            (vec![add], ConditionCode::NotEqual, vec![]),
            (vec![set], ConditionCode::NotEqual, vec![]),
            (vec![], ConditionCode::GreaterThan, vec![]),
            (vec![], ConditionCode::NotEqual, vec![flags]),
        ] {
            assert!(compares(&run(between, cc, after)));
        }
    }
}
