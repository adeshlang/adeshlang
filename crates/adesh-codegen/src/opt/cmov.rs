//! Conditional Move (CMOV) and Branchless Selection Optimization.
//!
//! Recognizes simple branch triangles (`if cc { x = a }`) and diamonds
//! (`if cc { x = a } else { x = b }`) and transforms them into branchless
//! conditional moves (`CMov`), eliminating branch-misprediction stalls.

use crate::error::CodegenError;
use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, RegisterClass,
};
use crate::opt::pass::MachinePass;

pub struct ConditionalMovePass;

impl Default for ConditionalMovePass {
    fn default() -> Self {
        Self::new()
    }
}

impl ConditionalMovePass {
    pub fn new() -> Self {
        Self
    }

    fn is_gpr_reg(op: &MachineOperand, func: &MachineFunction) -> bool {
        match op {
            MachineOperand::Register(MachineRegister::Virtual(v)) => {
                func.vreg_class(*v) == RegisterClass::Gpr
            }
            MachineOperand::Register(MachineRegister::Physical(p)) => {
                p.class() == RegisterClass::Gpr
            }
            _ => false,
        }
    }

    /// Drop the blocks this pass emptied, and other empty blocks that nothing
    /// jumps to. An empty block that is a jump target must stay: control
    /// enters it and falls through to its successor.
    fn drop_empty_blocks(func: &mut MachineFunction, emptied: &HashSet<u32>) {
        let mut targets: HashSet<String> = func.eh_landing_pads.keys().cloned().collect();
        for inst in func.blocks.iter().flat_map(|b| &b.instructions) {
            if let MachineInstruction::Branch { target }
            | MachineInstruction::BranchCc { target, .. } = inst
            {
                targets.insert(target.clone());
            }
        }
        // The entry block may go only if its successor can take over the role:
        // the entry must not be a jump target.
        let next_is_target = func
            .blocks
            .get(1)
            .is_none_or(|next| targets.contains(&next.label));
        let last = func.blocks.len() - 1;
        let mut position = 0;
        func.blocks.retain(|b| {
            let here = position;
            position += 1;
            let removable = emptied.contains(&b.id)
                || (here != last && (here != 0 || !next_is_target) && !targets.contains(&b.label));
            !(b.instructions.is_empty() && removable)
        });
    }

    /// Whether evaluating `op` reads register `reg`, directly or as an address.
    fn mentions(op: &MachineOperand, reg: &MachineOperand) -> bool {
        reg.register_def()
            .is_some_and(|r| op.registers().contains(&r))
    }

    fn is_cmov_src(op: &MachineOperand, func: &MachineFunction) -> bool {
        match op {
            MachineOperand::Immediate(_) => true,
            _ => Self::is_gpr_reg(op, func),
        }
    }
}

impl MachinePass for ConditionalMovePass {
    fn name(&self) -> &'static str {
        "ConditionalMove"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let mut changed = false;
        // Blocks emptied here have no predecessors left.
        let mut emptied: HashSet<u32> = HashSet::default();

        loop {
            func.rebuild_cfg();
            let label_to_idx: HashMap<String, usize> = func
                .blocks
                .iter()
                .enumerate()
                .map(|(idx, b)| (b.label.clone(), idx))
                .collect();

            let mut applied_any = false;

            for a_idx in 0..func.blocks.len() {
                let len = func.blocks[a_idx].instructions.len();
                if len < 3 {
                    continue;
                }

                let (lhs, rhs, cc, then_lbl, else_lbl) = match (
                    &func.blocks[a_idx].instructions[len - 3],
                    &func.blocks[a_idx].instructions[len - 2],
                    &func.blocks[a_idx].instructions[len - 1],
                ) {
                    (
                        MachineInstruction::Compare { lhs, rhs },
                        MachineInstruction::BranchCc { cc, target },
                        MachineInstruction::Branch { target: fall_lbl },
                    ) => (
                        lhs.clone(),
                        rhs.clone(),
                        *cc,
                        target.clone(),
                        fall_lbl.clone(),
                    ),
                    _ => continue,
                };

                if then_lbl == else_lbl || then_lbl == func.blocks[a_idx].label {
                    continue;
                }

                let Some(&t_idx) = label_to_idx.get(&then_lbl) else {
                    continue;
                };
                if func.blocks[t_idx].predecessors.len() != 1
                    || func.blocks[t_idx].instructions.len() != 2
                {
                    continue;
                }
                let (t_dst, t_src, t_merge) = match (
                    &func.blocks[t_idx].instructions[0],
                    &func.blocks[t_idx].instructions[1],
                ) {
                    (
                        MachineInstruction::Move { dst, src },
                        MachineInstruction::Branch { target },
                    ) => (dst.clone(), src.clone(), target.clone()),
                    _ => continue,
                };

                if !Self::is_gpr_reg(&t_dst, func) || !Self::is_cmov_src(&t_src, func) {
                    continue;
                }

                // Pattern 1: Triangle (`if cc { dst = t_src }` then fallthrough directly to merge)
                if t_merge == else_lbl {
                    func.blocks[a_idx].instructions.truncate(len - 2);
                    func.blocks[a_idx]
                        .instructions
                        .push(MachineInstruction::CMov {
                            dst: t_dst,
                            src: t_src,
                            cc,
                        });
                    func.blocks[a_idx]
                        .instructions
                        .push(MachineInstruction::Branch { target: else_lbl });
                    func.blocks[t_idx].instructions.clear();
                    emptied.insert(func.blocks[t_idx].id);
                    applied_any = true;
                    changed = true;
                    break;
                }

                // Pattern 2: Diamond (`if cc { dst = t_src } else { dst = e_src }`)
                let Some(&e_idx) = label_to_idx.get(&else_lbl) else {
                    continue;
                };
                if e_idx == t_idx
                    || e_idx == a_idx
                    || func.blocks[e_idx].predecessors.len() != 1
                    || func.blocks[e_idx].instructions.len() != 2
                {
                    continue;
                }
                let (e_dst, e_src, e_merge) = match (
                    &func.blocks[e_idx].instructions[0],
                    &func.blocks[e_idx].instructions[1],
                ) {
                    (
                        MachineInstruction::Move { dst, src },
                        MachineInstruction::Branch { target },
                    ) => (dst.clone(), src.clone(), target.clone()),
                    _ => continue,
                };

                if e_merge != t_merge
                    || e_dst != t_dst
                    || !Self::is_cmov_src(&e_src, func)
                    // Ensure initializing `dst = e_src` before `Compare` cannot
                    // clobber `lhs`, `rhs`, or `t_src`.
                    || Self::mentions(&lhs, &t_dst)
                    || Self::mentions(&rhs, &t_dst)
                    || t_dst == t_src
                {
                    continue;
                }

                func.blocks[a_idx].instructions.truncate(len - 3);
                func.blocks[a_idx]
                    .instructions
                    .push(MachineInstruction::Move {
                        dst: t_dst.clone(),
                        src: e_src,
                    });
                func.blocks[a_idx]
                    .instructions
                    .push(MachineInstruction::Compare { lhs, rhs });
                func.blocks[a_idx]
                    .instructions
                    .push(MachineInstruction::CMov {
                        dst: t_dst,
                        src: t_src,
                        cc,
                    });
                func.blocks[a_idx]
                    .instructions
                    .push(MachineInstruction::Branch { target: t_merge });
                func.blocks[t_idx].instructions.clear();
                func.blocks[e_idx].instructions.clear();
                emptied.insert(func.blocks[t_idx].id);
                emptied.insert(func.blocks[e_idx].id);
                applied_any = true;
                changed = true;
                break;
            }

            if !applied_any {
                break;
            }
        }

        if changed {
            Self::drop_empty_blocks(func, &emptied);
            func.rebuild_cfg();
        }

        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::{ConditionCode, VirtualRegister};

    fn vreg(id: u32) -> MachineOperand {
        MachineOperand::Register(MachineRegister::Virtual(VirtualRegister(id)))
    }

    #[test]
    fn converts_triangle_branch_to_cmov() {
        let mut func = MachineFunction::new("cmov_triangle");
        let _ = func.alloc_vreg(); // v0
        let _ = func.alloc_vreg(); // v1
        let _ = func.alloc_vreg(); // v2

        let entry = func.create_block("entry");
        func.blocks[entry as usize].push(MachineInstruction::Compare {
            lhs: vreg(0),
            rhs: vreg(1),
        });
        func.blocks[entry as usize].push(MachineInstruction::BranchCc {
            cc: ConditionCode::GreaterThan,
            target: "then".to_string(),
        });
        func.blocks[entry as usize].push(MachineInstruction::Branch {
            target: "merge".to_string(),
        });

        let then_id = func.create_block("then");
        func.blocks[then_id as usize].push(MachineInstruction::Move {
            dst: vreg(2),
            src: vreg(0),
        });
        func.blocks[then_id as usize].push(MachineInstruction::Branch {
            target: "merge".to_string(),
        });

        let merge_id = func.create_block("merge");
        func.blocks[merge_id as usize].push(MachineInstruction::Return);

        let mut pass = ConditionalMovePass::new();
        assert!(pass.run_on_function(&mut func).unwrap());
        assert_eq!(func.blocks.len(), 2);
        assert!(matches!(
            func.blocks[0].instructions[1],
            MachineInstruction::CMov {
                cc: ConditionCode::GreaterThan,
                ..
            }
        ));
    }

    #[test]
    fn converts_diamond_branch_to_move_plus_cmov() {
        let mut func = MachineFunction::new("cmov_diamond");
        for _ in 0..5 {
            func.alloc_vreg();
        }

        let entry = func.create_block("entry");
        func.blocks[entry as usize].push(MachineInstruction::Compare {
            lhs: vreg(0),
            rhs: vreg(1),
        });
        func.blocks[entry as usize].push(MachineInstruction::BranchCc {
            cc: ConditionCode::LessThan,
            target: "then".to_string(),
        });
        func.blocks[entry as usize].push(MachineInstruction::Branch {
            target: "else".to_string(),
        });

        let then_id = func.create_block("then");
        func.blocks[then_id as usize].push(MachineInstruction::Move {
            dst: vreg(2),
            src: vreg(3),
        });
        func.blocks[then_id as usize].push(MachineInstruction::Branch {
            target: "merge".to_string(),
        });

        let else_id = func.create_block("else");
        func.blocks[else_id as usize].push(MachineInstruction::Move {
            dst: vreg(2),
            src: vreg(4),
        });
        func.blocks[else_id as usize].push(MachineInstruction::Branch {
            target: "merge".to_string(),
        });

        let merge_id = func.create_block("merge");
        func.blocks[merge_id as usize].push(MachineInstruction::Return);

        let mut pass = ConditionalMovePass::new();
        assert!(pass.run_on_function(&mut func).unwrap());
        assert_eq!(func.blocks.len(), 2);
        assert!(matches!(
            func.blocks[0].instructions[0],
            MachineInstruction::Move { .. }
        ));
        assert!(matches!(
            func.blocks[0].instructions[1],
            MachineInstruction::Compare { .. }
        ));
        assert!(matches!(
            func.blocks[0].instructions[2],
            MachineInstruction::CMov {
                cc: ConditionCode::LessThan,
                ..
            }
        ));
    }
}
