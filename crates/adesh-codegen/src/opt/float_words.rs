//! Doubles that lowering keeps in general registers.
//!
//! Values of unknown type are words, and so are elements that have just been
//! loaded. A word that is only moved between memory and float registers can
//! stay on the float side.

use crate::error::CodegenError;
use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, MoveLocation,
    RegisterClass, VirtualRegister,
};
use crate::opt::pass::MachinePass;

/// Only for targets that load, store and move doubles in either kind of
/// register.
#[derive(Default)]
pub struct FloatWordPass;

/// What one register is used for in code that is not cold.
#[derive(Default)]
struct Uses {
    /// Transfers that disappear in a float register, minus those that appear.
    gain: i32,
    /// Something needs the word in a general register.
    fixed: bool,
}

fn virtual_register(op: &MachineOperand) -> Option<VirtualRegister> {
    match op {
        MachineOperand::Register(MachineRegister::Virtual(reg)) => Some(*reg),
        _ => None,
    }
}

impl FloatWordPass {
    fn words(func: &MachineFunction) -> HashSet<VirtualRegister> {
        let class = |op: &MachineOperand| match op {
            MachineOperand::Register(MachineRegister::Virtual(reg)) => Some(func.vreg_class(*reg)),
            MachineOperand::Register(MachineRegister::Physical(reg)) => Some(reg.class()),
            _ => None,
        };
        let mut uses: HashMap<VirtualRegister, Uses> = HashMap::default();
        for block in &func.blocks {
            let weight = i32::from(!block.is_cold);
            for inst in &block.instructions {
                let mut free = Vec::new();
                match inst {
                    MachineInstruction::Move { dst, src } => {
                        for (reg, other) in [(dst, src), (src, dst)] {
                            let Some(reg) = virtual_register(reg) else {
                                continue;
                            };
                            free.push(reg);
                            uses.entry(reg).or_default().gain += match class(other) {
                                Some(RegisterClass::Float) => weight,
                                Some(_) => -weight,
                                None if matches!(other, MachineOperand::Immediate(_)) => -weight,
                                None => 0,
                            };
                        }
                    }
                    MachineInstruction::Load { dst, size: 8, .. } => {
                        free.extend(virtual_register(dst));
                    }
                    MachineInstruction::Store { src, size: 8, .. } => {
                        free.extend(virtual_register(src));
                    }
                    MachineInstruction::ParallelMove { moves } => {
                        for movement in moves {
                            if let MoveLocation::VirtualRegister(reg) = movement.src
                                && movement.size == 8
                            {
                                free.push(reg);
                                uses.entry(reg).or_default().gain -= weight;
                            }
                        }
                    }
                    _ => {}
                }
                let mut all = inst.clobbered_vregs();
                all.extend(inst.uses().into_iter().filter_map(|reg| match reg {
                    MachineRegister::Virtual(reg) => Some(reg),
                    MachineRegister::Physical(_) => None,
                }));
                for reg in all {
                    // A register may be the value and the address of a store.
                    let expected = free.iter().filter(|f| **f == reg).count();
                    if expected == 0 || addresses(inst, reg) {
                        uses.entry(reg).or_default().fixed = true;
                    }
                }
            }
        }
        uses.into_iter()
            .filter(|(reg, uses)| {
                !uses.fixed
                    && uses.gain > 0
                    && func.vreg_class(*reg) == RegisterClass::Gpr
                    && func.vreg_widths.get(reg).is_none_or(|width| *width == 8)
            })
            .map(|(reg, _)| reg)
            .collect()
    }
}

/// Whether `inst` uses `reg` in an address or defines it in a parallel move.
fn addresses(inst: &MachineInstruction, reg: VirtualRegister) -> bool {
    let reg = MachineRegister::Virtual(reg);
    let in_address = |base: &MachineRegister, index: &Option<(MachineRegister, u8)>| {
        *base == reg || index.is_some_and(|(index, _)| index == reg)
    };
    let operand = |op: &MachineOperand| matches!(op, MachineOperand::Memory { base, index, .. } if in_address(base, index));
    match inst {
        MachineInstruction::Move { dst, src }
        | MachineInstruction::Load { dst, src, .. }
        | MachineInstruction::Store { dst, src, .. } => operand(dst) || operand(src),
        MachineInstruction::ParallelMove { moves } => moves.iter().any(|m| {
            let place = |place: &MoveLocation| {
                matches!(place, MoveLocation::Memory { base, index, .. } if in_address(base, index))
            };
            place(&m.dst)
                || place(&m.src)
                || matches!(m.dst, MoveLocation::VirtualRegister(dst) if MachineRegister::Virtual(dst) == reg)
        }),
        _ => true,
    }
}

impl MachinePass for FloatWordPass {
    fn name(&self) -> &'static str {
        "FloatWords"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let words = Self::words(func);
        if words.is_empty() {
            return Ok(false);
        }
        // The arguments of calls are words still.
        let mut blocks = std::mem::take(&mut func.blocks);
        for block in &mut blocks {
            let mut out = Vec::with_capacity(block.instructions.len());
            for mut inst in block.instructions.drain(..) {
                if let MachineInstruction::ParallelMove { moves } = &mut inst {
                    for movement in moves {
                        if let MoveLocation::VirtualRegister(reg) = &mut movement.src
                            && words.contains(reg)
                        {
                            let word = func.alloc_vreg();
                            out.push(MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(word)),
                                src: MachineOperand::Register(MachineRegister::Virtual(*reg)),
                            });
                            *reg = word;
                        }
                    }
                }
                out.push(inst);
            }
            block.instructions = out;
        }
        func.blocks = blocks;
        for reg in words {
            func.vreg_classes.insert(reg, RegisterClass::Float);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::MoveOperation;

    type Inst = MachineInstruction;

    const WORD: VirtualRegister = VirtualRegister(0);
    const FLOAT: VirtualRegister = VirtualRegister(1);

    fn load() -> Inst {
        Inst::Load {
            dst: MachineOperand::reg(0),
            src: MachineOperand::StackSlot(-8),
            size: 8,
        }
    }

    fn to_float() -> Inst {
        Inst::Move {
            dst: MachineOperand::reg(1),
            src: MachineOperand::reg(0),
        }
    }

    fn run(insts: Vec<Inst>) -> MachineFunction {
        let mut func = MachineFunction::new("f");
        assert_eq!(func.alloc_vreg(), WORD);
        assert_eq!(func.alloc_fp_vreg(), FLOAT);
        func.alloc_vreg();
        func.blocks[0].instructions = insts;
        FloatWordPass.run_on_function(&mut func).unwrap();
        func
    }

    #[test]
    fn a_word_that_becomes_a_double_is_loaded_as_one() {
        let func = run(vec![load(), to_float(), Inst::Return]);
        assert_eq!(func.vreg_class(WORD), RegisterClass::Float);
    }

    #[test]
    fn a_call_still_gets_the_word() {
        let argument = Inst::ParallelMove {
            moves: vec![MoveOperation::new(
                MoveLocation::phys(7),
                MoveLocation::virt(0),
                8,
            )],
        };
        let func = run(vec![load(), to_float(), to_float(), argument, Inst::Return]);
        assert_eq!(func.vreg_class(WORD), RegisterClass::Float);
        let [.., _, Inst::ParallelMove { moves }, _] = &func.blocks[0].instructions[..] else {
            panic!("{:?}", func.blocks[0]);
        };
        let MoveLocation::VirtualRegister(word) = moves[0].src else {
            panic!("{moves:?}");
        };
        assert_eq!(func.vreg_class(word), RegisterClass::Gpr);
    }

    #[test]
    fn words_with_other_uses_stay() {
        let number = Inst::Add {
            dst: MachineOperand::reg(0),
            src: MachineOperand::Immediate(1),
        };
        let address = Inst::Store {
            dst: MachineOperand::Memory {
                base: MachineRegister::Virtual(WORD),
                offset: 0,
                index: None,
            },
            src: MachineOperand::reg(0),
            size: 8,
        };
        let narrow = Inst::Load {
            dst: MachineOperand::reg(0),
            src: MachineOperand::StackSlot(-8),
            size: 4,
        };
        for other in [number, address, narrow] {
            let func = run(vec![load(), other, to_float(), Inst::Return]);
            assert_eq!(func.vreg_class(WORD), RegisterClass::Gpr);
        }
        // No transfer to save.
        let func = run(vec![load(), Inst::Return]);
        assert_eq!(func.vreg_class(WORD), RegisterClass::Gpr);
    }
}
