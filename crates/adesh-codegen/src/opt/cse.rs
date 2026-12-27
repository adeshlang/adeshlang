//! Local Common Subexpression Elimination (CSE) & Value Numbering.
//!
//! Eliminates redundant evaluations of identical expressions within basic blocks.

use crate::error::CodegenError;
use crate::fast_hash::HashMap;
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, VirtualRegister,
};
use crate::opt::memory_effects::MemoryEffect;
use crate::opt::pass::MachinePass;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ExpressionKey {
    BinOp {
        op: &'static str,
        lhs: String,
        rhs: String,
    },
    UnOp {
        op: &'static str,
        src: String,
    },
    Load {
        src: String,
        size: u8,
    },
}

pub struct LocalCSEPass;

impl Default for LocalCSEPass {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalCSEPass {
    pub fn new() -> Self {
        Self
    }

    fn op_key(op: &MachineOperand) -> String {
        match op {
            MachineOperand::Register(MachineRegister::Virtual(v)) => format!("v{}", v.0),
            MachineOperand::Register(MachineRegister::Physical(p)) => format!("p{}", p.0),
            MachineOperand::Immediate(n) => format!("i{}", n),
            MachineOperand::FloatImmediate(f) => format!("f{}", f.to_bits()),
            MachineOperand::StackSlot(s) => format!("s{}", s),
            MachineOperand::Symbol(sym) => format!("sym:{}", sym),
            _ => "unknown".to_string(),
        }
    }
}

impl MachinePass for LocalCSEPass {
    fn name(&self) -> &'static str {
        "LocalCSE"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let mut changed = false;
        // Detach the blocks so register metadata stays readable meanwhile.
        let mut blocks = std::mem::take(&mut func.blocks);

        for block in &mut blocks {
            let mut available: HashMap<ExpressionKey, VirtualRegister> = HashMap::default();

            for inst in &mut block.instructions {
                let loaded = match &*inst {
                    MachineInstruction::Load {
                        dst: MachineOperand::Register(MachineRegister::Virtual(dst_v)),
                        src: src @ (MachineOperand::StackSlot(_) | MachineOperand::Symbol(_)),
                        size,
                    } => Some((
                        ExpressionKey::Load {
                            src: Self::op_key(src),
                            size: *size,
                        },
                        *dst_v,
                    )),
                    _ => None,
                };

                if let Some((key, dst_v)) = &loaded
                    && let Some(&prev_v) = available.get(key)
                    && prev_v != *dst_v
                    && func.is_full_copy(*dst_v, prev_v)
                {
                    *inst = MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(*dst_v)),
                        src: MachineOperand::Register(MachineRegister::Virtual(prev_v)),
                    };
                    changed = true;
                }

                // Any redefinition of a register ends the validity of the
                // loaded value it was remembered for.
                let clobbered = inst.clobbered_vregs();
                available.retain(|_, holder| !clobbered.contains(holder));
                if MemoryEffect::of_instruction(inst).may_write() {
                    available.clear();
                }
                if let Some((key, dst_v)) = loaded {
                    available.entry(key).or_insert(dst_v);
                }
            }
        }
        func.blocks = blocks;

        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eliminates_redundant_stack_load_without_rewriting_two_address_arithmetic() {
        let mut func = MachineFunction::new("local_load_cse");
        let first = func.alloc_vreg();
        let second = func.alloc_vreg();
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(first)),
            src: MachineOperand::StackSlot(-8),
            size: 8,
        });
        block.push(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(second)),
            src: MachineOperand::StackSlot(-8),
            size: 8,
        });
        block.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(first)),
            src: MachineOperand::Immediate(1),
        });
        block.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(first)),
            src: MachineOperand::Immediate(1),
        });

        let mut pass = LocalCSEPass::new();
        assert!(pass.run_on_function(&mut func).unwrap());
        assert!(matches!(
            func.blocks[0].instructions[1],
            MachineInstruction::Move { .. }
        ));
        assert!(matches!(
            func.blocks[0].instructions[3],
            MachineInstruction::Add { .. }
        ));
    }
}
