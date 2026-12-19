//! Local Common Subexpression Elimination (CSE) & Value Numbering.
//!
//! Eliminates redundant evaluations of identical expressions within basic blocks.

use crate::error::CodegenError;
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, VirtualRegister,
};
use crate::opt::memory_effects::MemoryEffect;
use crate::opt::pass::MachinePass;
use std::collections::HashMap;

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

        for block in &mut func.blocks {
            let mut available: HashMap<ExpressionKey, VirtualRegister> = HashMap::new();
            let mut rewritten = Vec::with_capacity(block.instructions.len());

            for inst in block.instructions.drain(..) {
                let key = match &inst {
                    MachineInstruction::Load {
                        dst: MachineOperand::Register(MachineRegister::Virtual(dst_v)),
                        src: MachineOperand::StackSlot(_) | MachineOperand::Symbol(_),
                        size,
                    } => Some((
                        ExpressionKey::Load {
                            src: match &inst {
                                MachineInstruction::Load { src, .. } => Self::op_key(src),
                                _ => unreachable!(),
                            },
                            size: *size,
                        },
                        *dst_v,
                    )),
                    _ => None,
                };

                let cse_hit = key.as_ref().and_then(|(key, dst_v)| {
                    available
                        .get(key)
                        .copied()
                        .filter(|prev_v| *prev_v != *dst_v)
                });
                if let Some(prev_v) = cse_hit {
                    let dst_v = key.as_ref().expect("CSE key exists").1;
                    changed = true;
                    rewritten.push(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(dst_v)),
                        src: MachineOperand::Register(MachineRegister::Virtual(prev_v)),
                    });
                } else {
                    if let Some((key, dst_v)) = key {
                        available.insert(key, dst_v);
                    }
                    rewritten.push(inst);
                }

                if MemoryEffect::of_instruction(rewritten.last().unwrap()).may_write() {
                    available.clear();
                }
            }

            block.instructions = rewritten;
        }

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
