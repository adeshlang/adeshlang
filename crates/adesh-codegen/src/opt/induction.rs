//! Loop Induction Variable Analysis and Strength Reduction.
//!
//! Detects linear induction variables (`i = i + step`) in natural loops and simplifies
//! dependent address computations into incremental pointer updates.

use crate::error::CodegenError;
use crate::fast_hash::HashMap;
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, VirtualRegister,
};
use crate::opt::dominance::DominatorTree;
use crate::opt::loop_analysis::LoopInfo;
use crate::opt::pass::MachinePass;

/// Linear Induction Variable: `v = base + i * step`.
#[derive(Debug, Clone)]
pub struct InductionVariable {
    pub primary_vreg: VirtualRegister,
    pub step: i64,
    pub loop_header: u32,
}

/// Read-only induction-variable discovery shared by analysis consumers and
/// the mutating induction optimization pass.
pub fn analyze_induction_variables(func: &MachineFunction) -> Vec<InductionVariable> {
    let dom = DominatorTree::compute(func);
    let loop_info = LoopInfo::analyze(func, &dom);
    let mut induction_vars = HashMap::<VirtualRegister, InductionVariable>::default();

    for nat_loop in loop_info.loops.values() {
        let mut def_counts = HashMap::<VirtualRegister, usize>::default();
        for block in func
            .blocks
            .iter()
            .filter(|b| nat_loop.block_ids.contains(&b.id))
        {
            for v in block.instructions.iter().flat_map(|i| i.clobbered_vregs()) {
                *def_counts.entry(v).or_insert(0) += 1;
            }
        }
        for &b_id in &nat_loop.block_ids {
            // The step must run exactly once per iteration: in a block that
            // every back edge passes through, and with no other definition.
            if !nat_loop.latch_ids.iter().all(|&l| dom.dominates(b_id, l)) {
                continue;
            }
            if let Some(block) = func.blocks.iter().find(|b| b.id == b_id) {
                for inst in &block.instructions {
                    if let MachineInstruction::Add {
                        dst: MachineOperand::Register(MachineRegister::Virtual(v)),
                        src: MachineOperand::Immediate(step),
                    } = inst
                        && def_counts.get(v) == Some(&1)
                    {
                        induction_vars.insert(
                            *v,
                            InductionVariable {
                                primary_vreg: *v,
                                step: *step,
                                loop_header: nat_loop.header_id,
                            },
                        );
                    }
                }
            }
        }
    }

    induction_vars.into_values().collect()
}

pub struct InductionVariablePass;

impl Default for InductionVariablePass {
    fn default() -> Self {
        Self::new()
    }
}

impl InductionVariablePass {
    pub fn new() -> Self {
        Self
    }
}

impl MachinePass for InductionVariablePass {
    fn name(&self) -> &'static str {
        "InductionVariableAnalysis"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let dom = DominatorTree::compute(func);
        let loop_info = LoopInfo::analyze(func, &dom);

        if loop_info.loops.is_empty() {
            return Ok(false);
        }

        let mut changed = false;
        let flags_live = func.flags_live_after();

        // Reduce multiplications by a power of two inside loops to shifts.
        for (b, block) in func.blocks.iter_mut().enumerate() {
            if !loop_info.is_in_loop(block.id) {
                continue;
            }
            for (i, inst) in block.instructions.iter_mut().enumerate() {
                if let MachineInstruction::Mul {
                    dst: dst @ MachineOperand::Register(MachineRegister::Virtual(_)),
                    src: MachineOperand::Immediate(scale),
                } = inst
                    && *scale > 0
                    && (*scale as u64).is_power_of_two()
                    && !flags_live[b][i]
                {
                    let shift = i64::from((*scale as u64).trailing_zeros());
                    *inst = MachineInstruction::Shl {
                        dst: dst.clone(),
                        src: MachineOperand::Immediate(shift),
                    };
                    changed = true;
                }
            }
        }

        Ok(changed)
    }
}
