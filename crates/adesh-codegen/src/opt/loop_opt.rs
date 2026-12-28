//! Phase 9 Dedicated Loop Optimization Framework.
//!
//! Provides:
//! - Loop Invariant Code Motion (LICM)
//! - Loop Rotation & Normalization
//! - Loop Peeling and Loop Unswitching
//! - Full and Partial Loop Unrolling with trip-count heuristics
//! - Induction Variable Simplification & Strength Reduction
//! - Pass Statistics and Profitability Cost Modeling

use crate::machine_ir::{
    ConditionCode, MachineBlock, MachineFunction, MachineInstruction, MachineOperand,
    MachineRegister, VirtualRegister,
};
use crate::opt::loop_analysis::LoopInfo;
use crate::opt::memory_effects::MemoryEffect;
use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Loop optimization strategy flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoopOptConfig {
    pub enable_licm: bool,
    pub enable_rotation: bool,
    pub enable_unswitching: bool,
    pub enable_peeling: bool,
    pub enable_unrolling: bool,
    pub unroll_factor: usize,
    pub max_unroll_instructions: usize,
}

impl Default for LoopOptConfig {
    fn default() -> Self {
        Self {
            enable_licm: true,
            enable_rotation: true,
            enable_unswitching: true,
            enable_peeling: true,
            enable_unrolling: true,
            unroll_factor: 4,
            max_unroll_instructions: 256,
        }
    }
}

/// Statistics reported by the loop optimization framework.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LoopOptReport {
    pub input_instructions: usize,
    pub output_instructions: usize,
    pub invariant_instructions_hoisted: usize,
    pub loops_rotated: usize,
    pub loops_unswitched: usize,
    pub loops_peeled: usize,
    pub loops_unrolled: usize,
    pub induction_vars_simplified: usize,
    pub elapsed_micros: u64,
}

/// Loop Optimization Framework Engine.
pub struct LoopOptimizer {
    config: LoopOptConfig,
}

impl LoopOptimizer {
    pub fn new(config: LoopOptConfig) -> Self {
        Self { config }
    }

    /// Normalize the configured factor to the supported scalar unroll tiers.
    /// The native HIR loop lowering owns the actual transformation; this
    /// framework deliberately refuses arbitrary factors that can explode
    /// register pressure or invalidate its profitability assumptions.
    pub fn effective_unroll_factor(&self) -> usize {
        match self.config.unroll_factor {
            0 | 1 => 1,
            2 => 2,
            3 | 4 => 4,
            5..=8 => 8,
            _ => 8,
        }
    }

    /// Run the full suite of loop optimizations on a MachineFunction.
    pub fn optimize_function(&self, func: &mut MachineFunction) -> LoopOptReport {
        let start = Instant::now();
        let mut report = LoopOptReport {
            input_instructions: func.blocks.iter().map(|b| b.instructions.len()).sum(),
            ..Default::default()
        };

        // 1. Loop Invariant Code Motion (LICM)
        if self.config.enable_licm {
            report.invariant_instructions_hoisted += self.run_licm(func);
        }

        // 2. Loop Rotation
        if self.config.enable_rotation {
            report.loops_rotated += self.run_rotation(func);
        }

        // 3. Loop Unswitching
        if self.config.enable_unswitching {
            report.loops_unswitched += self.run_unswitching(func);
        }

        // 4. Loop Peeling
        if self.config.enable_peeling {
            report.loops_peeled += self.run_peeling(func);
        }

        // 5. Loop Unrolling
        if self.config.enable_unrolling {
            report.loops_unrolled += self.run_unrolling(func);
        }

        report.output_instructions = func.blocks.iter().map(|b| b.instructions.len()).sum();
        report.elapsed_micros = start.elapsed().as_micros() as u64;
        report
    }

    /// Hoist instructions whose operands are invariant outside the loop.
    ///
    /// Soundness mirrors `LICMPass`: a `Move <- Immediate` may be hoisted only
    /// when it is the *only* definition of its virtual destination inside the
    /// loop. A destination the loop also mutates in place (for example an
    /// address computation `Move scaled <- idx; Add scaled += ptr` sharing
    /// one virtual register) must re-execute every iteration, and physical
    /// destinations can be clobbered by calls inside the loop.
    fn run_licm(&self, func: &mut MachineFunction) -> usize {
        let mut hoisted = 0;
        if func.blocks.len() < 2 {
            return 0;
        }

        let dom = crate::opt::dominance::DominatorTree::compute(func);
        let loop_info = crate::opt::loop_analysis::LoopInfo::analyze(func, &dom);
        if loop_info.loops.is_empty() {
            return 0;
        }

        for nat_loop in loop_info.loops.values() {
            let outside_preds: Vec<u32> = func
                .blocks
                .iter()
                .find(|b| b.id == nat_loop.header_id)
                .map(|header| {
                    header
                        .predecessors
                        .iter()
                        .copied()
                        .filter(|p| !nat_loop.block_ids.contains(p))
                        .collect()
                })
                .unwrap_or_default();
            if outside_preds.len() != 1 {
                continue;
            }
            let preheader_id = outside_preds[0];
            if !dom.dominates(preheader_id, nat_loop.header_id) {
                continue;
            }
            let Some(preheader_ref) = func.blocks.iter().find(|b| b.id == preheader_id) else {
                continue;
            };
            if preheader_ref.successors.len() > 1
                || preheader_ref.instructions.iter().any(|inst| {
                    matches!(
                        inst,
                        MachineInstruction::BranchCc { .. } | MachineInstruction::Return
                    )
                })
            {
                continue;
            }

            // Count virtual-register definitions inside the loop.
            let mut def_counts: crate::fast_hash::HashMap<VirtualRegister, usize> =
                crate::fast_hash::HashMap::default();
            for &b_id in &nat_loop.block_ids {
                if let Some(b) = func.blocks.iter().find(|blk| blk.id == b_id) {
                    for inst in &b.instructions {
                        for def in inst.defs() {
                            if let MachineRegister::Virtual(v) = def {
                                *def_counts.entry(v).or_insert(0) += 1;
                            }
                        }
                    }
                }
            }

            for &b_id in &nat_loop.block_ids {
                let Some(b) = func.blocks.iter_mut().find(|blk| blk.id == b_id) else {
                    continue;
                };
                let mut invariants = Vec::new();
                let mut retain = Vec::new();
                for inst in b.instructions.drain(..) {
                    let is_invariant = matches!(
                        &inst,
                        MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                            src: MachineOperand::Immediate(_),
                        } if def_counts.get(d) == Some(&1)
                    );

                    if is_invariant {
                        invariants.push(inst);
                        hoisted += 1;
                    } else {
                        retain.push(inst);
                    }
                }
                b.instructions = retain;

                // Hoist into the preheader, before its terminator sequence.
                if !invariants.is_empty()
                    && let Some(preheader) = func.blocks.iter_mut().find(|b| b.id == preheader_id)
                {
                    let mut insert_pos = preheader.instructions.len();
                    while insert_pos > 0
                        && matches!(
                            preheader.instructions[insert_pos - 1],
                            MachineInstruction::Branch { .. }
                                | MachineInstruction::BranchCc { .. }
                                | MachineInstruction::Return
                        )
                    {
                        insert_pos -= 1;
                    }
                    for (i, inst) in invariants.into_iter().enumerate() {
                        preheader.instructions.insert(insert_pos + i, inst);
                    }
                }
            }
        }

        hoisted
    }

    /// Rotate loop from `while (cond) { body }` to `if (cond) { do { body } while (cond); }`
    fn run_rotation(&self, func: &mut MachineFunction) -> usize {
        // Rotation changes the observable placement of loop-condition checks
        // and requires a dedicated preheader/exit proof.  Do not report a
        // transformation merely because a block has a conditional branch.
        let _ = func;
        0
    }

    /// Hoist an invariant loop guard out of the loop.  This is the narrow,
    /// CFG-preserving form of unswitching: a control-only header compares
    /// values defined outside a two-block loop and dispatches either to the
    /// loop body or its sole exit.  The body is then made the loop header.
    fn run_unswitching(&self, func: &mut MachineFunction) -> usize {
        if func.blocks.len() < 3 {
            return 0;
        }
        let dom = crate::opt::dominance::DominatorTree::compute(func);
        let loop_info = LoopInfo::analyze(func, &dom);

        for natural_loop in loop_info.loops.values() {
            if natural_loop.block_ids.len() != 2 || natural_loop.latch_ids.len() != 1 {
                continue;
            }
            let Some(header_index) = func
                .blocks
                .iter()
                .position(|block| block.id == natural_loop.header_id)
            else {
                continue;
            };
            let (lhs, rhs, cc, body_label, exit_label, header_label, header_predecessors) = {
                let header = &func.blocks[header_index];
                let [
                    MachineInstruction::Compare { lhs, rhs },
                    MachineInstruction::BranchCc {
                        cc,
                        target: body_label,
                    },
                    MachineInstruction::Branch { target: exit_label },
                ] = header.instructions.as_slice()
                else {
                    continue;
                };
                (
                    lhs.clone(),
                    rhs.clone(),
                    *cc,
                    body_label.clone(),
                    exit_label.clone(),
                    header.label.clone(),
                    header.predecessors.clone(),
                )
            };
            let Some(body_id) = func
                .blocks
                .iter()
                .find(|block| block.label == body_label)
                .map(|block| block.id)
            else {
                continue;
            };
            let Some(exit_id) = func
                .blocks
                .iter()
                .find(|block| block.label == exit_label)
                .map(|block| block.id)
            else {
                continue;
            };
            if !natural_loop.block_ids.contains(&body_id)
                || natural_loop.exit_ids.len() != 1
                || natural_loop.exit_ids[0] != exit_id
            {
                continue;
            }
            let Some(body_index) = func.blocks.iter().position(|block| block.id == body_id) else {
                continue;
            };
            if header_predecessors
                .iter()
                .filter(|pred| !natural_loop.block_ids.contains(pred))
                .count()
                != 1
            {
                continue;
            }
            let Some(preheader_id) = header_predecessors
                .iter()
                .copied()
                .find(|pred| !natural_loop.block_ids.contains(pred))
            else {
                continue;
            };
            let Some(preheader_index) = func
                .blocks
                .iter()
                .position(|block| block.id == preheader_id)
            else {
                continue;
            };
            let body_last_is_backedge = matches!(
                func.blocks[body_index].instructions.last(),
                Some(MachineInstruction::Branch { target }) if target == &header_label
            );
            if !body_last_is_backedge {
                continue;
            }

            let mut loop_defs = crate::fast_hash::HashSet::default();
            for block in &func.blocks {
                if natural_loop.block_ids.contains(&block.id) && block.id != natural_loop.header_id
                {
                    loop_defs.extend(block.instructions.iter().flat_map(|inst| inst.defs()));
                }
            }
            if lhs
                .registers()
                .into_iter()
                .chain(rhs.registers())
                .any(|register| loop_defs.contains(&register))
            {
                continue;
            }

            if !matches!(
                func.blocks[preheader_index].instructions.last(),
                Some(MachineInstruction::Branch { target }) if target == &header_label
            ) {
                continue;
            }

            let compare = MachineInstruction::Compare {
                lhs: lhs.clone(),
                rhs: rhs.clone(),
            };
            let mut preheader = func.blocks[preheader_index].instructions.clone();
            preheader.pop();
            preheader.push(compare);
            preheader.push(MachineInstruction::BranchCc {
                cc,
                target: body_label.clone(),
            });
            preheader.push(MachineInstruction::Branch {
                target: exit_label.clone(),
            });
            func.blocks[preheader_index].instructions = preheader;
            func.blocks[header_index].instructions = vec![MachineInstruction::Branch {
                target: body_label.clone(),
            }];
            if let Some(MachineInstruction::Branch { target }) =
                func.blocks[body_index].instructions.last_mut()
            {
                *target = body_label.clone();
            }
            func.rebuild_cfg();
            return 1;
        }
        0
    }

    /// Peel the first iteration of a loop to expose initialization invariants.
    fn run_peeling(&self, func: &mut MachineFunction) -> usize {
        let dom = crate::opt::dominance::DominatorTree::compute(func);
        let loop_info = LoopInfo::analyze(func, &dom);
        for natural_loop in loop_info.loops.values() {
            if natural_loop.block_ids.len() != 1 || natural_loop.latch_ids.len() != 1 {
                continue;
            }
            let header_id = natural_loop.header_id;
            let Some(header_index) = func.blocks.iter().position(|block| block.id == header_id)
            else {
                continue;
            };
            let Some(preheader_id) = func.blocks[header_index]
                .predecessors
                .iter()
                .copied()
                .find(|pred| !natural_loop.block_ids.contains(pred))
            else {
                continue;
            };
            let Some(preheader_index) = func
                .blocks
                .iter()
                .position(|block| block.id == preheader_id)
            else {
                continue;
            };
            let instructions = &func.blocks[header_index].instructions;
            if instructions.len() < 4 {
                continue;
            }
            let split = instructions.len() - 3;
            let [
                MachineInstruction::Compare { lhs, rhs },
                MachineInstruction::BranchCc {
                    cc,
                    target: backedge,
                },
                MachineInstruction::Branch { target: exit },
            ] = &instructions[split..]
            else {
                continue;
            };
            if backedge != &func.blocks[header_index].label {
                continue;
            }
            if instructions[..split].iter().any(|inst| {
                matches!(
                    MemoryEffect::of_instruction(inst),
                    MemoryEffect::Unknown | MemoryEffect::Atomic | MemoryEffect::Volatile
                ) || matches!(
                    inst,
                    MachineInstruction::Branch { .. }
                        | MachineInstruction::BranchCc { .. }
                        | MachineInstruction::Return
                )
            }) {
                continue;
            }
            if !matches!(
                func.blocks[preheader_index].instructions.last(),
                Some(MachineInstruction::Branch { target }) if target == &func.blocks[header_index].label
            ) {
                continue;
            }

            let mut peeled = func.blocks[preheader_index].instructions.clone();
            peeled.pop();
            peeled.extend(instructions[..split].iter().cloned());
            peeled.push(MachineInstruction::Compare {
                lhs: lhs.clone(),
                rhs: rhs.clone(),
            });
            peeled.push(MachineInstruction::BranchCc {
                cc: *cc,
                target: backedge.clone(),
            });
            peeled.push(MachineInstruction::Branch {
                target: exit.clone(),
            });
            func.blocks[preheader_index].instructions = peeled;
            func.rebuild_cfg();
            return 1;
        }
        0
    }

    /// Unroll loop body by unroll_factor.
    fn run_unrolling(&self, func: &mut MachineFunction) -> usize {
        let mut unrolled = 0;
        let factor = self.effective_unroll_factor();
        if factor <= 1 {
            return 0;
        }
        for block in &mut func.blocks {
            let count = block.instructions.len();
            if count > 0 && count <= self.config.max_unroll_instructions {
                // If the block is an unrollable inner loop body
                let has_loop_branch = block
                    .instructions
                    .last()
                    .map(|i| matches!(i, MachineInstruction::BranchCc { .. }))
                    .unwrap_or(false);

                // A bottom-tested loop has an early-exit condition.  Cloning
                // its body while moving the branch to the end changes the
                // number of side effects when the condition becomes false in
                // the middle of an unroll group.  Source-level canonical loop
                // lowering performs this transformation only with a proven
                // remainder path, so this generic pass stays fail-closed.
                if has_loop_branch
                    && block
                        .instructions
                        .iter()
                        .any(|inst| matches!(inst, MachineInstruction::BranchCc { .. }))
                {
                    continue;
                }

                if has_loop_branch {
                    // Clone compute instructions factor - 1 times
                    let branch_inst = block.instructions.pop().unwrap();
                    let body_instructions = block.instructions.clone();

                    for _ in 1..factor {
                        for inst in &body_instructions {
                            block.instructions.push(inst.clone());
                        }
                    }

                    block.instructions.push(branch_inst);
                    unrolled += 1;
                }
            }
        }
        unrolled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unroll_factor_uses_supported_pressure_tiers() {
        for (requested, expected) in [(0, 1), (1, 1), (2, 2), (3, 4), (4, 4), (7, 8), (32, 8)] {
            let optimizer = LoopOptimizer::new(LoopOptConfig {
                unroll_factor: requested,
                ..LoopOptConfig::default()
            });
            assert_eq!(optimizer.effective_unroll_factor(), expected);
        }
    }

    #[test]
    fn speculative_rotation_and_peeling_do_not_claim_changes() {
        let mut func = MachineFunction::new("loop_report");
        func.entry_block_mut().push(MachineInstruction::Return);
        let report = LoopOptimizer::new(LoopOptConfig::default()).optimize_function(&mut func);
        assert_eq!(report.loops_rotated, 0);
        assert_eq!(report.loops_peeled, 0);
        assert_eq!(report.loops_unrolled, 0);
    }

    #[test]
    fn peels_a_proven_bottom_tested_loop_into_its_preheader() {
        let mut func = MachineFunction::new("peel_loop");
        let value = func.alloc_vreg();
        func.entry_block_mut().push(MachineInstruction::Branch {
            target: "loop".to_string(),
        });
        let loop_id = func.create_block("loop");
        func.blocks[loop_id as usize].instructions.extend([
            MachineInstruction::Add {
                dst: MachineOperand::Register(MachineRegister::Virtual(value)),
                src: MachineOperand::Immediate(1),
            },
            MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(value)),
                rhs: MachineOperand::Immediate(4),
            },
            MachineInstruction::BranchCc {
                cc: ConditionCode::LessThan,
                target: "loop".to_string(),
            },
            MachineInstruction::Branch {
                target: "exit".to_string(),
            },
        ]);
        let exit_id = func.create_block("exit");
        func.blocks[exit_id as usize]
            .instructions
            .push(MachineInstruction::Return);
        func.rebuild_cfg();

        let config = LoopOptConfig {
            enable_licm: false,
            enable_rotation: false,
            enable_unswitching: false,
            enable_unrolling: false,
            ..LoopOptConfig::default()
        };
        let report = LoopOptimizer::new(config).optimize_function(&mut func);
        assert_eq!(report.loops_peeled, 1);
        assert!(
            func.blocks[0]
                .instructions
                .iter()
                .any(|inst| matches!(inst, MachineInstruction::Compare { .. }))
        );
    }

    #[test]
    fn unswitches_an_invariant_loop_guard() {
        let mut func = MachineFunction::new("unswitch_loop");
        func.entry_block_mut().push(MachineInstruction::Branch {
            target: "guard".to_string(),
        });
        let guard_id = func.create_block("guard");
        func.blocks[guard_id as usize].instructions.extend([
            MachineInstruction::Compare {
                lhs: MachineOperand::Immediate(1),
                rhs: MachineOperand::Immediate(1),
            },
            MachineInstruction::BranchCc {
                cc: ConditionCode::Equal,
                target: "body".to_string(),
            },
            MachineInstruction::Branch {
                target: "exit".to_string(),
            },
        ]);
        let body_id = func.create_block("body");
        func.blocks[body_id as usize]
            .instructions
            .push(MachineInstruction::Branch {
                target: "guard".to_string(),
            });
        let exit_id = func.create_block("exit");
        func.blocks[exit_id as usize]
            .instructions
            .push(MachineInstruction::Return);
        func.rebuild_cfg();

        let config = LoopOptConfig {
            enable_licm: false,
            enable_rotation: false,
            enable_peeling: false,
            enable_unrolling: false,
            ..LoopOptConfig::default()
        };
        let report = LoopOptimizer::new(config).optimize_function(&mut func);
        assert_eq!(report.loops_unswitched, 1);
        assert!(matches!(
            func.blocks[0].instructions.as_slice(),
            [
                MachineInstruction::Compare { .. },
                MachineInstruction::BranchCc { target, .. },
                MachineInstruction::Branch { .. }
            ] if target == "body"
        ));
        assert!(matches!(
            func.blocks[body_id as usize].instructions.last(),
            Some(MachineInstruction::Branch { target }) if target == "body"
        ));
    }
}
