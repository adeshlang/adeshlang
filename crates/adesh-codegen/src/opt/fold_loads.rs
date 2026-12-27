//! Loads as operands.
//!
//! An x86-64 instruction can take one operand from memory. A value that is
//! loaded for one instruction only does not need a register then.

use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    MachineBlock, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
    RegisterClass, VirtualRegister,
};
use crate::opt::memory_effects::MemoryEffect;
use crate::register_alloc::LivenessAnalysis;

/// A load that nothing after it has invalidated yet.
struct Pending {
    at: usize,
    src: MachineOperand,
    size: u8,
}

/// Move loads into the arithmetic that uses them. Only for x86-64, right before
/// registers are allocated: other passes look for loads of their own.
pub(crate) fn fold_loads(func: &mut MachineFunction) -> usize {
    let found: Vec<_> = (func.blocks.iter()).map(|b| foldable(func, b)).collect();
    if found.iter().all(Vec::is_empty) {
        return 0;
    }
    let liveness = LivenessAnalysis::compute(func);
    let mut folded = 0;
    for (block, found) in func.blocks.iter_mut().zip(found) {
        let Some(&(start, _)) = liveness.block_ranges.get(&block.id) else {
            continue;
        };
        let mut removed = HashSet::default();
        for (load, user) in found {
            let value = match &block.instructions[load] {
                MachineInstruction::Load { dst, src, .. }
                | MachineInstruction::Move { dst, src } => virtual_register(dst).zip(Some(src)),
                _ => None,
            };
            if let Some((reg, address)) = value
                && !liveness.live_after[start + user].contains(&MachineRegister::Virtual(reg))
                && let address = address.clone()
                && let Some((_, src, _)) = operands(&mut block.instructions[user])
            {
                *src = address;
                removed.insert(load);
            }
        }
        folded += removed.len();
        if !removed.is_empty() {
            let mut at = 0;
            block.instructions.retain(|_| {
                at += 1;
                !removed.contains(&(at - 1))
            });
        }
    }
    folded
}

/// The loads of `block`, each with the first instruction that reads its value,
/// if that one could load it instead.
fn foldable(func: &MachineFunction, block: &MachineBlock) -> Vec<(usize, usize)> {
    let is_float = |reg| func.vreg_class(reg) == RegisterClass::Float;
    let mut found = Vec::new();
    let mut pending: HashMap<VirtualRegister, Pending> = HashMap::default();
    for (at, inst) in block.instructions.iter().enumerate() {
        if !pending.is_empty() {
            if let Some((dst, src, size)) = operands(&mut inst.clone())
                && let Some(reg) = virtual_register(src)
                && virtual_register(dst).is_some_and(|dst| dst != reg)
                && let Some(load) = pending.get(&reg)
                && load.size == size
            {
                found.push((load.at, at));
            }
            // The allocator may need flags to compute the address of a load.
            if MemoryEffect::of_instruction(inst).may_write()
                || inst.overwrites_flags()
                || matches!(
                    inst,
                    MachineInstruction::Branch { .. } | MachineInstruction::BranchCc { .. }
                )
            {
                pending.clear();
            } else {
                let mut changed = inst.defs();
                changed.extend((inst.clobbered_vregs().into_iter()).map(MachineRegister::Virtual));
                let used = inst.uses();
                pending.retain(|reg, load| {
                    let reg = MachineRegister::Virtual(*reg);
                    !used.contains(&reg)
                        && !changed.contains(&reg)
                        && !load.src.registers().iter().any(|r| changed.contains(r))
                });
            }
        }
        let (dst, src, size) = match inst {
            MachineInstruction::Load { dst, src, size } => (dst, src, *size),
            MachineInstruction::Move { dst, src } => (dst, src, 8),
            _ => continue,
        };
        if let Some(reg) = virtual_register(dst)
            && matches!(src, MachineOperand::Memory { .. })
            && (size == 8 || size == 4 && is_float(reg))
        {
            let src = src.clone();
            pending.insert(reg, Pending { at, src, size });
        }
    }
    found
}

/// The operands of an instruction that can read `src` from memory, and how
/// many bytes it would read.
fn operands(inst: &mut MachineInstruction) -> Option<(&MachineOperand, &mut MachineOperand, u8)> {
    match inst {
        MachineInstruction::Add { dst, src }
        | MachineInstruction::Sub { dst, src }
        | MachineInstruction::Mul { dst, src }
        | MachineInstruction::And { dst, src }
        | MachineInstruction::Or { dst, src }
        | MachineInstruction::Xor { dst, src }
        | MachineInstruction::Compare { lhs: dst, rhs: src } => Some((dst, src, 8)),
        MachineInstruction::FAdd { dst, src, size }
        | MachineInstruction::FSub { dst, src, size }
        | MachineInstruction::FMul { dst, src, size }
        | MachineInstruction::FDiv { dst, src, size } => Some((dst, src, *size)),
        _ => None,
    }
}

fn virtual_register(op: &MachineOperand) -> Option<VirtualRegister> {
    match op {
        MachineOperand::Register(MachineRegister::Virtual(reg)) => Some(*reg),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg(id: u32) -> MachineOperand {
        MachineOperand::Register(MachineRegister::Virtual(VirtualRegister(id)))
    }

    fn memory(base: u32) -> MachineOperand {
        MachineOperand::Memory {
            base: MachineRegister::Virtual(VirtualRegister(base)),
            offset: 8,
            index: None,
        }
    }

    fn load(dst: u32, size: u8) -> MachineInstruction {
        MachineInstruction::Load {
            dst: reg(dst),
            src: memory(0),
            size,
        }
    }

    fn add(dst: u32, src: u32) -> MachineInstruction {
        MachineInstruction::Add {
            dst: reg(dst),
            src: reg(src),
        }
    }

    fn folds(code: Vec<MachineInstruction>) -> bool {
        let mut func = MachineFunction::new("fold");
        let before = code.len();
        func.blocks[0].instructions = code;
        let folded = fold_loads(&mut func);
        assert_eq!(func.blocks[0].instructions.len(), before - folded);
        if folded != 0 {
            let folded = MachineInstruction::Add {
                dst: reg(2),
                src: memory(0),
            };
            assert!(func.blocks[0].instructions.contains(&folded));
        }
        folded != 0
    }

    #[test]
    fn a_load_for_one_instruction_becomes_its_operand() {
        assert!(folds(vec![load(1, 8), add(2, 1)]));
        let copy = MachineInstruction::Move {
            dst: reg(3),
            src: reg(2),
        };
        assert!(folds(vec![load(1, 8), copy, add(2, 1)]));
    }

    #[test]
    fn a_load_stays_where_it_reads_the_right_value() {
        let store = MachineInstruction::Store {
            dst: memory(5),
            src: reg(2),
            size: 8,
        };
        let call = MachineInstruction::Call {
            target: MachineOperand::Symbol("f".into()),
            num_args: 0,
        };
        let new_base = MachineInstruction::Move {
            dst: reg(0),
            src: reg(4),
        };
        for between in [store, call, new_base] {
            assert!(!folds(vec![load(1, 8), between, add(2, 1)]));
        }
    }

    #[test]
    fn a_load_stays_if_its_value_is_used_again_or_is_shorter() {
        assert!(!folds(vec![load(1, 8), add(2, 1), add(3, 1)]));
        assert!(!folds(vec![load(1, 8), add(1, 1)]));
        assert!(!folds(vec![load(1, 4), add(2, 1)]));
        let mut func = MachineFunction::new("crossing");
        func.blocks[0].instructions = vec![load(1, 8), add(2, 1)];
        func.blocks
            .push(crate::machine_ir::MachineBlock::new(1, "next"));
        func.blocks[1].instructions = vec![add(3, 1)];
        func.blocks[0].push(MachineInstruction::Branch {
            target: "next".into(),
        });
        assert_eq!(fold_loads(&mut func), 0);
    }

    /// The versions of a loop use the same registers.
    #[test]
    fn a_register_may_be_loaded_again_elsewhere() {
        assert!(folds(vec![load(1, 8), add(3, 1), load(1, 8), add(2, 1)]));
    }
}
