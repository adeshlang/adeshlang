//! Array Optimizations & Bounds Check Elimination (BCE) for Adesh.
//!
//! Optimizes array layouts, contiguous slice indexing, constant-index bounds check
//! elimination, and vector loop lowering.

use crate::machine_ir::{
    ConditionCode, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
};

/// Array access representation in Machine IR.
#[derive(Debug, Clone, PartialEq)]
pub struct ArrayAccess {
    pub base_ptr: MachineOperand,
    pub index: MachineOperand,
    pub elem_size: u8,
    pub known_length: Option<u64>,
}

pub struct ArrayOptimizer;

impl Default for ArrayOptimizer {
    fn default() -> Self {
        Self::new()
    }
}

impl ArrayOptimizer {
    pub fn new() -> Self {
        Self
    }

    /// Optimize array accesses and eliminate redundant bounds checks when length and index are known.
    pub fn optimize_function(&self, func: &mut MachineFunction) -> usize {
        let mut eliminated_checks = 0;
        let flags_live = func.flags_live_after();

        for (block, flags_live) in func.blocks.iter_mut().zip(flags_live) {
            let mut flags_live = flags_live;
            let mut i = 0;
            while i < block.instructions.len() {
                // Look for pattern:
                // Compare { lhs: Immediate(idx), rhs: Immediate(len) } followed by BranchCc { cc: AboveOrEqual, target: "panic_bounds" }
                if i + 1 < block.instructions.len()
                    && let MachineInstruction::Compare {
                        lhs: MachineOperand::Immediate(idx),
                        rhs: MachineOperand::Immediate(len),
                    } = &block.instructions[i]
                    && *idx >= 0
                    && *idx < *len
                    && let MachineInstruction::BranchCc {
                        cc: ConditionCode::AboveOrEqual | ConditionCode::GreaterOrEqual,
                        ..
                    } = &block.instructions[i + 1]
                {
                    // Statically proven within bounds! Eliminate compare and branch.
                    // Keep the compare if something after the branch reads it.
                    let compare_needed = flags_live[i + 1];
                    block.instructions.remove(i + 1);
                    flags_live.remove(i + 1);
                    if compare_needed {
                        i += 1;
                    } else {
                        block.instructions.remove(i);
                        flags_live.remove(i);
                    }
                    eliminated_checks += 1;
                    continue;
                }

                // The lowerer commonly materializes a constant index into a
                // virtual register before the bounds check. Reuse that local
                // constant fact without widening the proof across blocks.
                if i + 1 < block.instructions.len()
                    && let MachineInstruction::Compare {
                        lhs: MachineOperand::Register(MachineRegister::Virtual(index_vreg)),
                        rhs: MachineOperand::Immediate(len),
                    } = &block.instructions[i]
                    && let Some(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(move_vreg)),
                        src: MachineOperand::Immediate(index),
                    }) = i
                        .checked_sub(1)
                        .and_then(|prev| block.instructions.get(prev))
                    && move_vreg == index_vreg
                    && *index >= 0
                    && *index < *len
                    && let MachineInstruction::BranchCc {
                        cc: ConditionCode::AboveOrEqual | ConditionCode::GreaterOrEqual,
                        ..
                    } = &block.instructions[i + 1]
                {
                    // Keep the compare if something after the branch reads it.
                    let compare_needed = flags_live[i + 1];
                    block.instructions.remove(i + 1);
                    flags_live.remove(i + 1);
                    if compare_needed {
                        i += 1;
                    } else {
                        block.instructions.remove(i);
                        flags_live.remove(i);
                    }
                    eliminated_checks += 1;
                    continue;
                }
                i += 1;
            }
        }

        if eliminated_checks > 0 {
            func.rebuild_cfg();
        }
        eliminated_checks
    }

    /// Lower array element address computation with scale factor (1, 2, 4, 8) into indexed memory operand.
    pub fn compute_element_address(
        base: MachineRegister,
        index: MachineRegister,
        elem_size: u8,
        offset: i32,
    ) -> MachineOperand {
        let scale = match elem_size {
            1 => 1,
            2 => 2,
            4 => 4,
            8 => 8,
            _ => 1,
        };

        MachineOperand::Memory {
            base,
            offset,
            index: Some((index, scale)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::VirtualRegister;

    #[test]
    fn eliminates_bounds_check_for_constant_in_virtual_register() {
        let mut func = MachineFunction::new("bce_constant_vreg");
        let index = VirtualRegister(0);
        func.entry_block_mut().instructions = vec![
            MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(index)),
                src: MachineOperand::Immediate(2),
            },
            MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(index)),
                rhs: MachineOperand::Immediate(4),
            },
            MachineInstruction::BranchCc {
                cc: ConditionCode::AboveOrEqual,
                target: "panic_bounds".into(),
            },
        ];

        let removed = ArrayOptimizer::new().optimize_function(&mut func);
        assert_eq!(removed, 1);
        assert_eq!(func.entry_block().instructions.len(), 1);
    }
}
