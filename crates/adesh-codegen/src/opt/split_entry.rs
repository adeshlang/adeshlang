//! Registers of their own for functions that often return at once.
//!
//! `if (n < 2) { return n; }` needs no frame, unless `n` lives in a register
//! that the function has to save first because `n` also survives calls further
//! down. Here the test and the return keep the value where it arrives, and the
//! rest of the function gets a copy.

use crate::machine_ir::{
    MachineBlock, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
    RegisterClass, VirtualRegister,
};
use crate::opt::dead_values::live_after;
use crate::opt::lto::operands_mut;
use crate::opt::save_sinking::is_simple;

type Inst = MachineInstruction;

/// The most instructions of the test, and of the return.
const MAX_CODE: usize = 8;

fn virtual_registers(insts: &[Inst]) -> impl Iterator<Item = VirtualRegister> {
    let registers = insts.iter().flat_map(|inst| inst.defs());
    registers.filter_map(|reg| match reg {
        MachineRegister::Virtual(reg) => Some(reg),
        MachineRegister::Physical(_) => None,
    })
}

fn rename(insts: &mut [Inst], old: VirtualRegister, new: VirtualRegister) {
    let change = |reg: &mut MachineRegister| {
        if *reg == MachineRegister::Virtual(old) {
            *reg = MachineRegister::Virtual(new);
        }
    };
    for op in insts.iter_mut().flat_map(operands_mut) {
        match op {
            MachineOperand::Register(reg) => change(reg),
            MachineOperand::Memory { base, index, .. } => {
                change(base);
                if let Some((index, _)) = index {
                    change(index);
                }
            }
            _ => {}
        }
    }
}

/// Splits the values of the first block. The rules are those of x86-64, whose
/// encoder leaves out the frame. Returns whether anything changed.
pub fn split_entry(func: &mut MachineFunction) -> bool {
    func.rebuild_cfg();
    let [first, second, ..] = func.blocks.as_slice() else {
        return false;
    };
    let is_branch = |inst: &Inst| matches!(inst, Inst::Branch { .. } | Inst::BranchCc { .. });
    let test = first.instructions.iter().position(is_branch);
    let test = test.unwrap_or(first.instructions.len());
    let targets = match &first.instructions[test..] {
        [Inst::BranchCc { target, .. }] => [target, &second.label],
        [
            Inst::BranchCc { target, .. },
            Inst::Branch { target: other },
        ] => [target, other],
        _ => return false,
    };
    let targets = targets.map(|label| func.blocks.iter().position(|b| b.label == *label));
    let [Some(yes), Some(no)] = targets else {
        return false;
    };
    let is_plain = |code: &[Inst]| code.len() <= MAX_CODE && code.iter().all(is_simple);
    let is_exit = |index: usize| {
        let block = &func.blocks[index];
        let code = block.instructions.strip_suffix(&[Inst::Return]);
        index != 0
            && !block.is_landing_pad
            && block.predecessors == [first.id]
            && code.is_some_and(is_plain)
    };
    let (exit, rest) = match (is_exit(yes), is_exit(no)) {
        _ if yes == no => return false,
        (true, false) => (yes, no),
        (false, true) => (no, yes),
        _ => return false,
    };
    let is_call = |inst: &Inst| matches!(inst, Inst::Call { .. });
    let mut insts = func.blocks.iter().flat_map(|block| &block.instructions);
    if rest == 0
        || !first.predecessors.is_empty()
        || !is_plain(&first.instructions[..test])
        || !insts.any(is_call)
    {
        return false;
    }

    // What the first block computes and the rest needs. Everything that is
    // live after the test comes from there.
    let live = &live_after(func)[0];
    let mut split: Vec<VirtualRegister> = virtual_registers(&first.instructions).collect();
    split.sort_unstable();
    split.dedup();
    split.retain(|reg| live.has(*reg) && !func.vreg_vector_types.contains_key(reg));
    if split.is_empty() {
        return false;
    }
    let mut copies = Vec::with_capacity(split.len());
    for old in split {
        let new = match func.vreg_class(old) {
            RegisterClass::Float => func.alloc_fp_vreg(),
            _ => func.alloc_vreg(),
        };
        if let Some(width) = func.vreg_widths.get(&old).copied() {
            func.vreg_widths.insert(new, width);
        }
        rename(&mut func.blocks[0].instructions, old, new);
        rename(&mut func.blocks[exit].instructions, old, new);
        copies.push(Inst::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(old)),
            src: MachineOperand::Register(MachineRegister::Virtual(new)),
        });
    }
    if func.blocks[rest].predecessors == [func.blocks[0].id] {
        func.blocks[rest].instructions.splice(0..0, copies);
        return true;
    }
    // Others go there as well, so the copies get a block on the way.
    let rest_label = func.blocks[rest].label.clone();
    let id = func.blocks.iter().map(|b| b.id).max().unwrap_or(0) + 1;
    let mut between = MachineBlock::new(id, format!("{rest_label}.values{id}"));
    copies.push(Inst::Branch {
        target: rest_label.clone(),
    });
    between.instructions = copies;
    if func.blocks[0].instructions.len() == test + 1 {
        let target = func.blocks[1].label.clone();
        func.blocks[0].push(Inst::Branch { target });
    }
    for inst in &mut func.blocks[0].instructions[test..] {
        if let Inst::Branch { target } | Inst::BranchCc { target, .. } = inst
            && *target == rest_label
        {
            target.clone_from(&between.label);
        }
    }
    func.blocks.insert(1, between);
    func.rebuild_cfg();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::ConditionCode;

    fn mov(dst: MachineOperand, src: MachineOperand) -> Inst {
        Inst::Move { dst, src }
    }

    /// `fn f(n) { if (n < 2) { return n; } f(n); ... return n; }`
    fn function(exit: Vec<Inst>, end: Inst) -> MachineFunction {
        let mut func = MachineFunction::new("f");
        let n = MachineOperand::reg(func.alloc_vreg().0);
        func.blocks[0].instructions = vec![
            mov(n.clone(), MachineOperand::phys(7)),
            Inst::Compare {
                lhs: n.clone(),
                rhs: MachineOperand::imm(2),
            },
            Inst::BranchCc {
                cc: ConditionCode::LessThan,
                target: "exit".into(),
            },
            Inst::Branch {
                target: "rest".into(),
            },
        ];
        let call = Inst::Call {
            target: MachineOperand::Symbol("f".into()),
            num_args: 1,
        };
        let mut rest = vec![mov(MachineOperand::phys(7), n.clone()), call];
        rest.push(mov(MachineOperand::phys(0), n.clone()));
        rest.push(end);
        for (id, label, code) in [(1, "rest", rest), (2, "exit", exit)] {
            let mut block = MachineBlock::new(id, label);
            block.instructions = code;
            func.blocks.push(block);
        }
        func.rebuild_cfg();
        func
    }

    fn exit() -> Vec<Inst> {
        let result = mov(MachineOperand::phys(0), MachineOperand::reg(0));
        vec![result, Inst::Return]
    }

    fn label(func: &MachineFunction, name: &str) -> String {
        let block = func.blocks.iter().find(|block| block.label == name);
        format!("{:?}", block.unwrap().instructions)
    }

    #[test]
    fn a_quick_return_gets_registers_of_its_own() {
        let mut func = function(exit(), Inst::Return);
        assert!(split_entry(&mut func));
        crate::opt::MachineIRVerifier::verify(&func).unwrap();
        let old = "VirtualRegister(0)";
        assert!(!label(&func, "exit").contains(old));
        assert!(!format!("{:?}", func.blocks[0].instructions).contains(old));
        // The rest starts with a copy.
        let copy = mov(MachineOperand::reg(0), MachineOperand::reg(1));
        assert_eq!(func.blocks[1].instructions[0], copy);
        assert_eq!(func.blocks.len(), 3);
    }

    #[test]
    fn a_loop_to_the_rest_does_not_copy_again() {
        let back = Inst::Branch {
            target: "rest".into(),
        };
        let mut func = function(exit(), back);
        assert!(split_entry(&mut func));
        crate::opt::MachineIRVerifier::verify(&func).unwrap();
        assert_eq!(func.blocks.len(), 4);
        let copy = mov(MachineOperand::reg(0), MachineOperand::reg(1));
        assert_ne!(
            func.blocks
                .iter()
                .find(|b| b.label == "rest")
                .unwrap()
                .instructions[0],
            copy
        );
    }

    #[test]
    fn a_return_that_does_more_keeps_the_registers() {
        let call = Inst::Call {
            target: MachineOperand::Symbol("g".into()),
            num_args: 1,
        };
        let mut func = function(vec![call, Inst::Return], Inst::Return);
        assert!(!split_entry(&mut func));
    }
}
