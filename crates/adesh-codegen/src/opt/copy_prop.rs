//! Copy Propagation and Redundant Move Elimination Pass.
//!
//! Replaces uses of copied virtual registers directly with their original source operands,
//! reducing register pressure and eliminating useless copy instructions.

use crate::error::CodegenError;
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, MoveLocation,
    VirtualRegister,
};
use crate::opt::lto::operands_mut;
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

/// Copy propagation between blocks, for registers that get one value ever.
///
/// `a = b` makes the two the same everywhere if this is the only definition of
/// `a`, and `b` is defined once in a block that never runs again. Were `b`
/// defined in a loop, `a` could still have its value from the round before.
#[derive(Default)]
pub struct SingleCopyPropagationPass;

impl SingleCopyPropagationPass {
    fn copies(func: &MachineFunction) -> HashMap<VirtualRegister, VirtualRegister> {
        // Where each register is defined, unless there are several places.
        let mut defined: HashMap<VirtualRegister, Option<usize>> = HashMap::new();
        let mut copies = HashMap::new();
        for (index, block) in func.blocks.iter().enumerate() {
            for inst in &block.instructions {
                for reg in inst.clobbered_vregs() {
                    defined
                        .entry(reg)
                        .and_modify(|place| *place = None)
                        .or_insert(Some(index));
                }
                if let MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                    src: MachineOperand::Register(MachineRegister::Virtual(src)),
                } = inst
                    && dst != src
                    && func.is_full_copy(*dst, *src)
                {
                    copies.insert(*dst, *src);
                }
                // Addresses in parallel moves are not rewritten.
                if let MachineInstruction::ParallelMove { moves } = inst {
                    for place in moves.iter().flat_map(|m| [&m.src, &m.dst]) {
                        if let MoveLocation::Memory { base, index, .. } = place {
                            let index = index.map(|(index, _)| index);
                            for reg in [Some(*base), index].into_iter().flatten() {
                                if let MachineRegister::Virtual(reg) = reg {
                                    defined.insert(reg, None);
                                }
                            }
                        }
                    }
                }
            }
        }
        if copies.is_empty() {
            return copies;
        }
        let place = |reg: &VirtualRegister| defined.get(reg).copied().flatten();
        let next = successors(func);
        let mut runs_once: HashMap<usize, bool> = HashMap::new();
        copies.retain(|dst, src| {
            place(dst).is_some()
                && place(src).is_some_and(|block| {
                    *runs_once
                        .entry(block)
                        .or_insert_with(|| !reaches_itself(&next, block))
                })
        });
        copies
    }
}

/// Where control can go from each block, exceptions included.
fn successors(func: &MachineFunction) -> Vec<Vec<usize>> {
    let ids: HashMap<u32, usize> = func
        .blocks
        .iter()
        .enumerate()
        .map(|(index, block)| (block.id, index))
        .collect();
    let labels: HashMap<&str, usize> = func
        .blocks
        .iter()
        .enumerate()
        .map(|(index, block)| (block.label.as_str(), index))
        .collect();
    func.blocks
        .iter()
        .map(|block| {
            let pad = block.eh_landing_pad.as_deref();
            let pad = pad.and_then(|label| labels.get(label));
            let successors = block.successors.iter().filter_map(|id| ids.get(id));
            successors.chain(pad).copied().collect()
        })
        .collect()
}

fn reaches_itself(next: &[Vec<usize>], block: usize) -> bool {
    let mut seen = vec![false; next.len()];
    let mut pending = next[block].clone();
    while let Some(at) = pending.pop() {
        if at == block {
            return true;
        }
        if !std::mem::replace(&mut seen[at], true) {
            pending.extend(&next[at]);
        }
    }
    false
}

impl MachinePass for SingleCopyPropagationPass {
    fn name(&self) -> &'static str {
        "SingleCopyPropagation"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        func.rebuild_cfg();
        let copies = Self::copies(func);
        if copies.is_empty() {
            return Ok(false);
        }
        let origin = |mut reg: VirtualRegister| {
            while let Some(&source) = copies.get(&reg) {
                reg = source;
            }
            reg
        };
        let sources = copies.keys().map(|copy| (*copy, origin(*copy))).collect();
        for block in &mut func.blocks {
            for inst in &mut block.instructions {
                if let MachineInstruction::ParallelMove { moves } = inst {
                    for movement in moves {
                        if let MoveLocation::VirtualRegister(reg) = &mut movement.src {
                            *reg = origin(*reg);
                        }
                    }
                    continue;
                }
                let is_copy = matches!(
                    inst,
                    MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                        ..
                    } if copies.contains_key(dst)
                );
                for (at, op) in operands_mut(inst).into_iter().enumerate() {
                    // All other places only read the copy.
                    if !(is_copy && at == 0) {
                        CopyPropagationPass::replace_reg_use(op, &sources);
                    }
                }
            }
            // Nothing reads the copies any more.
            block.instructions.retain(|inst| {
                !matches!(
                    inst,
                    MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                        ..
                    } if copies.contains_key(dst)
                )
            });
        }
        Ok(true)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::MoveOperation;

    type Inst = MachineInstruction;

    fn v(reg: u32) -> MachineOperand {
        MachineOperand::Register(MachineRegister::Virtual(VirtualRegister(reg)))
    }

    fn mov(dst: u32, src: MachineOperand) -> Inst {
        Inst::Move { dst: v(dst), src }
    }

    fn add(dst: u32, src: u32) -> Inst {
        Inst::Add {
            dst: v(dst),
            src: v(src),
        }
    }

    /// `entry` and then `body`, which repeats if `repeats`.
    fn run(entry: Vec<Inst>, body: Vec<Inst>, repeats: bool) -> Vec<Vec<Inst>> {
        let mut func = MachineFunction::new("f");
        for _ in 0..4 {
            func.alloc_vreg();
        }
        func.blocks[0].instructions = entry;
        func.create_block("body");
        func.blocks[1].instructions = body;
        func.blocks[1].instructions.push(if repeats {
            Inst::Branch {
                target: "body".into(),
            }
        } else {
            Inst::Return
        });
        SingleCopyPropagationPass
            .run_on_function(&mut func)
            .unwrap();
        let blocks = func.blocks.into_iter();
        blocks
            .map(|mut block| {
                if block.label == "body" {
                    block.instructions.pop();
                }
                block.instructions
            })
            .collect()
    }

    #[test]
    fn a_copy_is_read_from_its_source_in_other_blocks() {
        let one = MachineOperand::Immediate(1);
        let argument = |src| Inst::ParallelMove {
            moves: vec![MoveOperation::new(
                MoveLocation::phys(7),
                MoveLocation::virt(src),
                8,
            )],
        };
        for repeats in [false, true] {
            let out = run(
                vec![mov(0, one.clone()), mov(1, v(0)), mov(2, v(1))],
                vec![add(3, 2), argument(1)],
                repeats,
            );
            assert_eq!(out[0], [mov(0, one.clone())]);
            assert_eq!(out[1], [add(3, 0), argument(0)]);
        }
    }

    #[test]
    fn a_copy_of_a_value_that_changes_is_kept() {
        let one = MachineOperand::Immediate(1);
        // The source has a second value.
        let entry = vec![mov(0, one.clone()), mov(1, v(0))];
        let body = vec![add(0, 0), add(3, 1)];
        assert_eq!(run(entry.clone(), body.clone(), false), [entry, body]);
        // The copy does.
        let entry = vec![mov(0, one.clone()), mov(1, v(0))];
        let body = vec![mov(1, one.clone()), add(3, 1)];
        assert_eq!(run(entry.clone(), body.clone(), false), [entry, body]);
        // Each round reads the copy from the round before.
        let load = Inst::Load {
            dst: v(0),
            src: MachineOperand::StackSlot(-8),
            size: 8,
        };
        let body = vec![load, add(3, 1), mov(1, v(0))];
        assert_eq!(run(vec![], body.clone(), true)[1], body);
        assert_ne!(run(vec![], body.clone(), false)[1], body);
    }
}
