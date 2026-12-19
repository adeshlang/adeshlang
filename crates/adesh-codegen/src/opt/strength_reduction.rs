//! Strength Reduction & Addressing-Mode Synthesis Pass.
//!
//! Replaces expensive operations (such as multiplications by powers of two)
//! with cheap shifts, and synthesizes x86-64 LEA addressing mode calculations.

use crate::error::CodegenError;
use crate::machine_ir::{MachineFunction, MachineInstruction, MachineOperand};
use crate::opt::pass::MachinePass;

pub struct StrengthReductionPass;

impl Default for StrengthReductionPass {
    fn default() -> Self {
        Self::new()
    }
}

impl StrengthReductionPass {
    pub fn new() -> Self {
        Self
    }
}

impl MachinePass for StrengthReductionPass {
    fn name(&self) -> &'static str {
        "StrengthReduction"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let mut changed = false;

        for block in &mut func.blocks {
            let mut rewritten = Vec::with_capacity(block.instructions.len());

            for inst in block.instructions.drain(..) {
                match inst {
                    // Multiplication by zero/one is an exact two-address
                    // simplification; the destination's previous value is
                    // irrelevant for zero and remains unchanged for one.
                    MachineInstruction::Mul {
                        dst,
                        src: MachineOperand::Immediate(0),
                    } => {
                        rewritten.push(MachineInstruction::Move {
                            dst,
                            src: MachineOperand::Immediate(0),
                        });
                        changed = true;
                    }
                    MachineInstruction::Mul {
                        dst: _,
                        src: MachineOperand::Immediate(1),
                    } => {
                        changed = true;
                    }
                    // mul r, 2^k -> shl r, k
                    MachineInstruction::Mul {
                        dst,
                        src: MachineOperand::Immediate(val),
                    } if val > 0 && (val as u64).is_power_of_two() => {
                        let shift = (val as u64).trailing_zeros() as i64;
                        rewritten.push(MachineInstruction::Shl {
                            dst,
                            src: MachineOperand::Immediate(shift),
                        });
                        changed = true;
                    }
                    // add r, 0 -> eliminate
                    MachineInstruction::Add {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    } => {
                        changed = true;
                    }
                    // sub r, 0 -> eliminate
                    MachineInstruction::Sub { dst, src } if dst == src => {
                        rewritten.push(MachineInstruction::Move {
                            dst,
                            src: MachineOperand::Immediate(0),
                        });
                        changed = true;
                    }
                    MachineInstruction::Sub {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    } => {
                        changed = true;
                    }
                    // shl/shr/sar r, 0 -> eliminate
                    MachineInstruction::Shl {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    }
                    | MachineInstruction::Shr {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    }
                    | MachineInstruction::Sar {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    } => {
                        changed = true;
                    }
                    // and r, -1 -> eliminate
                    MachineInstruction::And {
                        dst,
                        src: MachineOperand::Immediate(0),
                    } => {
                        rewritten.push(MachineInstruction::Move {
                            dst,
                            src: MachineOperand::Immediate(0),
                        });
                        changed = true;
                    }
                    MachineInstruction::And {
                        dst: _,
                        src: MachineOperand::Immediate(-1),
                    } => {
                        changed = true;
                    }
                    // or r, 0 | xor r, 0 -> eliminate
                    MachineInstruction::Or {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    }
                    | MachineInstruction::Xor {
                        dst: _,
                        src: MachineOperand::Immediate(0),
                    } => {
                        changed = true;
                    }
                    MachineInstruction::Xor { dst, src } if dst == src => {
                        rewritten.push(MachineInstruction::Move {
                            dst,
                            src: MachineOperand::Immediate(0),
                        });
                        changed = true;
                    }
                    other => rewritten.push(other),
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
    use crate::machine_ir::{MachineFunction, MachineRegister, VirtualRegister};

    fn vreg(id: u32) -> MachineOperand {
        MachineOperand::Register(MachineRegister::Virtual(VirtualRegister(id)))
    }

    #[test]
    fn simplifies_zero_one_and_self_arithmetic() {
        let mut func = MachineFunction::new("strength_identities");
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Mul {
            dst: vreg(0),
            src: MachineOperand::Immediate(0),
        });
        block.push(MachineInstruction::Mul {
            dst: vreg(1),
            src: MachineOperand::Immediate(1),
        });
        block.push(MachineInstruction::Xor {
            dst: vreg(2),
            src: vreg(2),
        });

        let mut pass = StrengthReductionPass::new();
        assert!(pass.run_on_function(&mut func).unwrap());
        assert!(matches!(
            func.blocks[0].instructions[0],
            MachineInstruction::Move {
                src: MachineOperand::Immediate(0),
                ..
            }
        ));
        assert!(matches!(
            func.blocks[0].instructions[1],
            MachineInstruction::Move {
                src: MachineOperand::Immediate(0),
                ..
            }
        ));
        assert_eq!(func.blocks[0].instructions.len(), 2);
    }
}
