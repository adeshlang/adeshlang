//! Copy Propagation and Redundant Move Elimination Pass.
//!
//! Replaces uses of copied virtual registers directly with their original source operands,
//! reducing register pressure and eliminating useless copy instructions.

use crate::error::CodegenError;
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, VirtualRegister,
};
use crate::opt::pass::MachinePass;
use std::collections::HashMap;

pub struct CopyPropagationPass;

impl Default for CopyPropagationPass {
    fn default() -> Self {
        Self::new()
    }
}

impl CopyPropagationPass {
    pub fn new() -> Self {
        Self
    }

    fn replace_reg_use(
        op: &mut MachineOperand,
        copies: &HashMap<VirtualRegister, VirtualRegister>,
    ) -> bool {
        match op {
            MachineOperand::Register(MachineRegister::Virtual(v)) => {
                if let Some(&orig) = copies.get(v) {
                    *op = MachineOperand::Register(MachineRegister::Virtual(orig));
                    return true;
                }
            }
            MachineOperand::Memory { base, index, .. } => {
                let mut modified = false;
                if let MachineRegister::Virtual(v) = base
                    && let Some(&orig) = copies.get(v)
                {
                    *base = MachineRegister::Virtual(orig);
                    modified = true;
                }
                if let Some((MachineRegister::Virtual(v), _)) = index
                    && let Some(&orig) = copies.get(v)
                {
                    *index = Some((MachineRegister::Virtual(orig), index.unwrap().1));
                    modified = true;
                }
                return modified;
            }
            _ => {}
        }
        false
    }
}

impl MachinePass for CopyPropagationPass {
    fn name(&self) -> &'static str {
        "CopyPropagation"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let mut changed = false;
        // Detach the blocks so register metadata stays readable meanwhile.
        let mut blocks = std::mem::take(&mut func.blocks);

        for block in &mut blocks {
            let mut copies: HashMap<VirtualRegister, VirtualRegister> = HashMap::new();
            let mut rewritten = Vec::with_capacity(block.instructions.len());

            for mut inst in block.instructions.drain(..) {
                // 1. Remove identity moves: mov x, x
                if let MachineInstruction::Move { dst, src } = &inst
                    && dst == src
                {
                    changed = true;
                    continue;
                }

                // 2. Substitute uses in inst using current copy map
                match &mut inst {
                    MachineInstruction::Move { dst: _, src } => {
                        if Self::replace_reg_use(src, &copies) {
                            changed = true;
                        }
                    }
                    MachineInstruction::Add { dst: _, src }
                    | MachineInstruction::Sub { dst: _, src }
                    | MachineInstruction::Mul { dst: _, src }
                    | MachineInstruction::Div { dst: _, src }
                    | MachineInstruction::UDiv { dst: _, src }
                    | MachineInstruction::Mod { dst: _, src }
                    | MachineInstruction::UMod { dst: _, src }
                    | MachineInstruction::And { dst: _, src }
                    | MachineInstruction::Or { dst: _, src }
                    | MachineInstruction::Xor { dst: _, src }
                    | MachineInstruction::Shl { dst: _, src }
                    | MachineInstruction::Shr { dst: _, src }
                    | MachineInstruction::Sar { dst: _, src }
                    | MachineInstruction::FAdd { dst: _, src, .. }
                    | MachineInstruction::FSub { dst: _, src, .. }
                    | MachineInstruction::FMul { dst: _, src, .. }
                    | MachineInstruction::FDiv { dst: _, src, .. } => {
                        if Self::replace_reg_use(src, &copies) {
                            changed = true;
                        }
                    }
                    MachineInstruction::Compare { lhs, rhs }
                    | MachineInstruction::Test { lhs, rhs } => {
                        if Self::replace_reg_use(lhs, &copies) {
                            changed = true;
                        }
                        if Self::replace_reg_use(rhs, &copies) {
                            changed = true;
                        }
                    }
                    MachineInstruction::FCmp { lhs, rhs, .. } => {
                        if Self::replace_reg_use(lhs, &copies) {
                            changed = true;
                        }
                        if Self::replace_reg_use(rhs, &copies) {
                            changed = true;
                        }
                    }
                    MachineInstruction::Load { src, .. } => {
                        if Self::replace_reg_use(src, &copies) {
                            changed = true;
                        }
                    }
                    // Both operands of a store are only read.
                    MachineInstruction::Store { dst, src, .. } => {
                        if Self::replace_reg_use(dst, &copies) {
                            changed = true;
                        }
                        if Self::replace_reg_use(src, &copies) {
                            changed = true;
                        }
                    }
                    MachineInstruction::Push { src } => {
                        if Self::replace_reg_use(src, &copies) {
                            changed = true;
                        }
                    }
                    MachineInstruction::Call { target, .. } => {
                        if Self::replace_reg_use(target, &copies) {
                            changed = true;
                        }
                    }
                    _ => {}
                }

                // 3. Any definition kills the register both as a copy and as
                // the source of other copies.
                for v in inst.clobbered_vregs() {
                    copies.remove(&v);
                    copies.retain(|_, &mut src| src != v);
                }

                // 4. Record the new copy. Moves between register classes are
                // bit casts, and moves between widths truncate or extend, so
                // neither may be propagated. `src` was already replaced by its
                // root in step 2.
                if let MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst_v)),
                    src: MachineOperand::Register(MachineRegister::Virtual(src_v)),
                } = &inst
                    && dst_v != src_v
                    && func.is_full_copy(*dst_v, *src_v)
                {
                    copies.insert(*dst_v, *src_v);
                }

                rewritten.push(inst);
            }

            block.instructions = rewritten;
        }
        func.blocks = blocks;

        Ok(changed)
    }
}
