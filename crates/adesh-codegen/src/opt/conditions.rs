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

/// Whether the last value that `insts` give to `reg` is a constant or the
/// outcome of a comparison.
fn makes_condition(insts: &[MachineInstruction], reg: &MachineOperand) -> bool {
    let mut reg = reg;
    for inst in insts.iter().rev() {
        match inst {
            MachineInstruction::SetCc { dst, .. } if dst == reg => return true,
            MachineInstruction::Move { dst, src } if dst == reg => match src {
                MachineOperand::Immediate(_) => return true,
                MachineOperand::Register(MachineRegister::Virtual(_)) => reg = src,
                _ => return false,
            },
            _ => {
                if let MachineOperand::Register(MachineRegister::Virtual(vreg)) = reg
                    && inst.clobbered_vregs().contains(vreg)
                {
                    return false;
                }
            }
        }
    }
    false
}

/// Where paths that each make a condition meet only to branch on it, lets each
/// of them branch by itself. `a && b` and calls that were inlined look so.
fn branch_before_merge(func: &mut MachineFunction) -> bool {
    let mut copies = Vec::new();
    for (merge, block) in func.blocks.iter().enumerate().skip(1) {
        let insts = &block.instructions;
        let (MachineInstruction::Compare { lhs: reg, .. }
        | MachineInstruction::Test { lhs: reg, .. }) = (match insts.first() {
            Some(inst) => inst,
            None => continue,
        })
        else {
            continue;
        };
        if block.is_landing_pad || !tests(&insts[0], reg) {
            continue;
        }
        let otherwise = match &insts[1..] {
            [MachineInstruction::BranchCc { .. }] => {
                func.blocks.get(merge + 1).map(|next| next.label.clone())
            }
            [
                MachineInstruction::BranchCc { .. },
                MachineInstruction::Branch { target },
            ] => Some(target.clone()),
            _ => None,
        };
        let Some(target) = otherwise else {
            continue;
        };
        let mut copy = insts[..2].to_vec();
        copy.push(MachineInstruction::Branch { target });
        // Later blocks that come here are loops.
        for (from, before) in func.blocks[..merge].iter().enumerate() {
            if before.successors != [block.id] {
                continue;
            }
            let mut insts = before.instructions.as_slice();
            if let [rest @ .., MachineInstruction::Branch { target }] = insts {
                if *target != block.label {
                    continue;
                }
                insts = rest;
            } else if from + 1 != merge {
                continue;
            }
            let branches =
                |inst: &MachineInstruction| matches!(inst, MachineInstruction::BranchCc { .. });
            if !insts.iter().any(branches) && makes_condition(insts, reg) {
                copies.push((from, insts.len(), copy.clone()));
            }
        }
    }
    // A copy may itself end where another merge begins: leave those for the
    // next round.
    copies.dedup_by_key(|copy| copy.0);
    for (block, end, copy) in &copies {
        let insts = &mut func.blocks[*block].instructions;
        insts.truncate(*end);
        insts.extend_from_slice(copy);
    }
    if !copies.is_empty() {
        func.rebuild_cfg();
    }
    !copies.is_empty()
}

impl MachinePass for ConditionBranchPass {
    fn name(&self) -> &'static str {
        "ConditionBranches"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let threaded = branch_before_merge(func);
        let mut found = Vec::new();
        for (block, insts) in func.blocks.iter().map(|b| &b.instructions).enumerate() {
            found.extend((1..insts.len()).filter_map(|at| Some((block, at, direct(insts, at)?))));
        }
        if found.is_empty() {
            return Ok(threaded);
        }
        // The flags of the second comparison must have no other reader.
        let live = func.flags_live_after();
        let mut changed = threaded;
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

    /// `entry` branches on 0; `yes` leaves a comparison and goes to `merge`,
    /// `no` ends with `last` and falls into it.
    fn merged(last: Inst) -> MachineFunction {
        let reg = MachineOperand::reg;
        let zero = MachineOperand::Immediate(0);
        let to = |target: &str| Inst::Branch {
            target: target.into(),
        };
        let mut func = MachineFunction::new("f");
        for _ in 0..3 {
            func.alloc_vreg();
        }
        let test = |of| {
            [
                Inst::Compare {
                    lhs: reg(of),
                    rhs: zero.clone(),
                },
                Inst::BranchCc {
                    cc: ConditionCode::Equal,
                    target: if of == 0 { "no" } else { "other" }.into(),
                },
            ]
        };
        let entry = func.blocks[0].label.clone();
        assert!(!entry.is_empty());
        func.blocks[0].instructions.extend(test(0));
        for (label, insts) in [
            (
                "yes",
                vec![
                    Inst::Compare {
                        lhs: reg(0),
                        rhs: reg(1),
                    },
                    Inst::SetCc {
                        dst: reg(2),
                        cc: ConditionCode::LessThan,
                    },
                    to("merge"),
                ],
            ),
            ("no", vec![last]),
            ("merge", test(2).to_vec()),
            ("then", vec![Inst::Return]),
            ("other", vec![Inst::Return]),
        ] {
            func.create_block(label);
            func.blocks.last_mut().unwrap().instructions = insts;
        }
        func.rebuild_cfg();
        ConditionBranchPass.run_on_function(&mut func).unwrap();
        crate::opt::verifier::MachineIRVerifier::verify(&func).unwrap();
        func
    }

    #[test]
    fn paths_that_know_the_condition_branch_before_they_meet() {
        let reg = MachineOperand::reg;
        let known = Inst::Move {
            dst: reg(2),
            src: MachineOperand::Immediate(0),
        };
        let func = merged(known);
        // `!(a < b)` leaves, without a second comparison.
        assert_eq!(
            func.blocks[1].instructions[2..],
            [
                Inst::BranchCc {
                    cc: ConditionCode::GreaterOrEqual,
                    target: "other".into(),
                },
                Inst::Branch {
                    target: "then".into(),
                },
            ]
        );
        assert!(!func.blocks[2].successors.contains(&func.blocks[3].id));

        let unknown = Inst::Move {
            dst: reg(2),
            src: reg(0),
        };
        let func = merged(unknown);
        assert_eq!(func.blocks[2].instructions.len(), 1);
        assert_eq!(func.blocks[2].successors, [func.blocks[3].id]);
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
