//! Removal of instructions whose results nothing reads.

use crate::error::CodegenError;
use crate::fast_hash::HashMap;
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, PhysicalRegister,
    VirtualRegister,
};
use crate::opt::pass::MachinePass;

type Inst = MachineInstruction;

/// Follows which registers are still read, unlike
/// [`DeadCodeElimination`](super::DeadCodeElimination), which only sees
/// registers that nothing reads anywhere.
#[derive(Default)]
pub struct DeadValuePass;

/// One bit for each virtual register.
#[derive(Clone, PartialEq)]
pub(super) struct Set(Vec<u64>);

impl Set {
    fn new(registers: usize) -> Self {
        Self(vec![0; registers.div_ceil(64)])
    }
    pub(super) fn has(&self, reg: VirtualRegister) -> bool {
        self.0[reg.0 as usize / 64] >> (reg.0 % 64) & 1 != 0
    }
    fn add(&mut self, reg: VirtualRegister) {
        self.0[reg.0 as usize / 64] |= 1 << (reg.0 % 64);
    }
    fn remove(&mut self, reg: VirtualRegister) {
        self.0[reg.0 as usize / 64] &= !(1 << (reg.0 % 64));
    }
    fn add_all(&mut self, other: &Self) {
        for (to, from) in self.0.iter_mut().zip(&other.0) {
            *to |= from;
        }
    }
}

/// The register that an instruction does nothing but set, apart from the
/// condition flags.
fn only_result(inst: &Inst) -> Option<VirtualRegister> {
    let dst = match inst {
        // The x87 stack is emptied by reading this register after a call.
        Inst::Move {
            src: MachineOperand::Register(MachineRegister::Physical(reg)),
            ..
        } if *reg == PhysicalRegister::xmm(0) => return None,
        Inst::Move { dst, .. }
        | Inst::Load { dst, .. }
        | Inst::Add { dst, .. }
        | Inst::Sub { dst, .. }
        | Inst::Mul { dst, .. }
        | Inst::Neg { dst }
        | Inst::Not { dst }
        | Inst::And { dst, .. }
        | Inst::Or { dst, .. }
        | Inst::Xor { dst, .. }
        | Inst::Shl { dst, .. }
        | Inst::Shr { dst, .. }
        | Inst::Sar { dst, .. }
        | Inst::SetCc { dst, .. }
        | Inst::CMov { dst, .. }
        | Inst::FAdd { dst, .. }
        | Inst::FSub { dst, .. }
        | Inst::FMul { dst, .. }
        | Inst::FDiv { dst, .. }
        | Inst::FNeg { dst, .. }
        | Inst::FCvtIntToFloat { dst, .. }
        | Inst::FCvtFloatToFloat { dst, .. } => dst,
        _ => return None,
    };
    match dst {
        MachineOperand::Register(MachineRegister::Virtual(reg)) => Some(*reg),
        _ => None,
    }
}

fn step(inst: &Inst, live: &mut Set) {
    for reg in inst.defs() {
        if let MachineRegister::Virtual(reg) = reg {
            live.remove(reg);
        }
    }
    for reg in inst.uses() {
        if let MachineRegister::Virtual(reg) = reg {
            live.add(reg);
        }
    }
}

fn rename(op: &mut MachineOperand, from: VirtualRegister, to: VirtualRegister) {
    let change = |reg: &mut MachineRegister| {
        if *reg == MachineRegister::Virtual(from) {
            *reg = MachineRegister::Virtual(to);
        }
    };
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

/// The operands of the instructions that a value may be renamed in.
fn operands(inst: &mut Inst) -> Option<[Option<&mut MachineOperand>; 2]> {
    Some(match inst {
        Inst::Move { dst, src }
        | Inst::Load { dst, src, .. }
        | Inst::Store { dst, src, .. }
        | Inst::Add { dst, src }
        | Inst::Sub { dst, src }
        | Inst::Mul { dst, src }
        | Inst::UMulHigh { dst, src }
        | Inst::And { dst, src }
        | Inst::Or { dst, src }
        | Inst::Xor { dst, src }
        | Inst::Shl { dst, src }
        | Inst::Shr { dst, src }
        | Inst::Sar { dst, src }
        | Inst::FAdd { dst, src, .. }
        | Inst::FSub { dst, src, .. }
        | Inst::FMul { dst, src, .. }
        | Inst::FDiv { dst, src, .. }
        | Inst::FCvtIntToFloat { dst, src, .. }
        | Inst::Compare { lhs: dst, rhs: src } => [Some(dst), Some(src)],
        Inst::Neg { dst } | Inst::Not { dst } | Inst::SetCc { dst, .. } => [Some(dst), None],
        Inst::Nop => [None, None],
        _ => return None,
    })
}

/// Compute a value where it ends up: `t = a; t += 1; b = t` becomes
/// `b = a; b += 1` if nothing reads `t` later, or `b` in between.
fn rename_copies(func: &mut MachineFunction, index: usize, mut live: Set) -> bool {
    let mut insts = std::mem::take(&mut func.blocks[index].instructions);
    let mut changed = false;
    let mut at = insts.len();
    while at > 0 {
        at -= 1;
        let copy = match &insts[at] {
            Inst::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(to)),
                src: MachineOperand::Register(MachineRegister::Virtual(from)),
            } if to != from && !live.has(*from) && func.is_full_copy(*to, *from) => {
                Some((*to, *from))
            }
            _ => None,
        };
        if let Some((to, from)) = copy
            && let Some(start) = start_of_value(&insts[..at], to, from)
        {
            for inst in &mut insts[start..at] {
                let operands = operands(inst).expect("checked");
                for op in operands.into_iter().flatten() {
                    rename(op, from, to);
                }
            }
            insts[at] = Inst::Nop;
            // `b = b` is left if the value came from there.
            let is_same = |inst: &Inst| matches!(inst, Inst::Move { dst, src } if dst == src);
            if is_same(&insts[start]) {
                insts[start] = Inst::Nop;
            }
            changed = true;
        }
        step(&insts[at], &mut live);
    }
    if changed {
        insts.retain(|inst| !matches!(inst, Inst::Nop));
    }
    func.blocks[index].instructions = insts;
    changed
}

/// Where `from` gets the value it has at the end of `insts`, if `to` could
/// have it from there on.
fn start_of_value(insts: &[Inst], to: VirtualRegister, from: VirtualRegister) -> Option<usize> {
    let (from, to) = (MachineRegister::Virtual(from), MachineRegister::Virtual(to));
    for (at, inst) in insts.iter().enumerate().rev() {
        operands(&mut inst.clone())?;
        let (uses, defs) = (inst.uses(), inst.defs());
        if defs.contains(&to) {
            return None;
        }
        if defs.contains(&from) && !uses.contains(&from) {
            // Reading `to` here is fine: it happens before the change.
            return matches!(
                inst,
                Inst::Move { .. } | Inst::Load { .. } | Inst::SetCc { .. }
            )
            .then_some(at);
        }
        if uses.contains(&to) {
            return None;
        }
    }
    None
}

/// Join blocks that always follow each other, but leave the start of those
/// called `kept`. True if there were any.
pub(super) fn join_blocks(func: &mut MachineFunction, kept: &[&str]) -> bool {
    super::array_headers::ArrayHeaderPass::end_blocks(func);
    func.rebuild_cfg();
    let blocks = func.blocks.iter().enumerate();
    let mut positions: HashMap<String, usize> =
        blocks.map(|(i, block)| (block.label.clone(), i)).collect();
    let mut gone = vec![false; func.blocks.len()];
    let mut changed = false;
    for index in 0..func.blocks.len() {
        while !gone[index] {
            let block = &func.blocks[index];
            let Some(Inst::Branch { target }) = block.instructions.last() else {
                break;
            };
            let Some(&next) = positions.get(target) else {
                break;
            };
            let after = &func.blocks[next];
            let is_only = block.successors == [after.id] && after.predecessors.len() == 1;
            let has_pads = block.eh_landing_pad.is_some() || after.eh_landing_pad.is_some();
            if !is_only
                || next == index
                || next == 0
                || kept.contains(&after.label.as_str())
                || has_pads
                || after.is_landing_pad
                || block.is_cold != after.is_cold
            {
                break;
            }
            positions.remove(&func.blocks[next].label);
            let insts = std::mem::take(&mut func.blocks[next].instructions);
            let successors = std::mem::take(&mut func.blocks[next].successors);
            gone[next] = true;
            let block = &mut func.blocks[index];
            // Both ways of a condition may lead there.
            let is_jump = |inst: &Inst| matches!(inst, Inst::Branch { .. } | Inst::BranchCc { .. });
            while block.instructions.last().is_some_and(is_jump) {
                block.instructions.pop();
            }
            block.instructions.extend(insts);
            block.successors = successors;
            changed = true;
        }
    }
    if changed {
        let mut gone = gone.into_iter();
        func.blocks.retain(|_| !gone.next().expect("one for each"));
        for (id, block) in func.blocks.iter_mut().enumerate() {
            block.id = id as u32;
        }
    }
    func.rebuild_cfg();
    changed
}

/// What is read after each block. The control flow graph must be up to date.
pub(super) fn live_after(func: &MachineFunction) -> Vec<Set> {
    let blocks = func.blocks.iter().enumerate();
    let positions: HashMap<u32, usize> = blocks.map(|(i, block)| (block.id, i)).collect();
    let empty = Set::new(func.vreg_count as usize);
    let mut starts = vec![empty.clone(); func.blocks.len()];
    let end = |starts: &[Set], index: usize| {
        let mut live = empty.clone();
        for id in &func.blocks[index].successors {
            live.add_all(&starts[positions[id]]);
        }
        live
    };
    loop {
        let mut changed = false;
        for index in (0..func.blocks.len()).rev() {
            let mut live = end(&starts, index);
            for inst in func.blocks[index].instructions.iter().rev() {
                step(inst, &mut live);
            }
            if live != starts[index] {
                starts[index] = live;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    (0..func.blocks.len()).map(|i| end(&starts, i)).collect()
}

impl MachinePass for DeadValuePass {
    fn name(&self) -> &'static str {
        "DeadValues"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        func.rebuild_cfg();
        let ends = live_after(func);
        let mut changed = false;
        for (index, live) in ends.iter().enumerate() {
            changed |= rename_copies(func, index, live.clone());
        }
        let flags = func.flags_live_after();
        for (index, flags) in flags.iter().enumerate() {
            let mut live = ends[index].clone();
            let insts = std::mem::take(&mut func.blocks[index].instructions);
            let mut kept = Vec::with_capacity(insts.len());
            for (inst, flags) in insts.into_iter().zip(flags).rev() {
                let is_dead = only_result(&inst).is_some_and(|reg| !live.has(reg))
                    && (inst.preserves_flags() || !flags);
                if is_dead {
                    changed = true;
                    continue;
                }
                step(&inst, &mut live);
                kept.push(inst);
            }
            kept.reverse();
            func.blocks[index].instructions = kept;
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::{ConditionCode, MachineBlock};

    type Op = MachineOperand;

    fn mov(dst: u32, src: Op) -> Inst {
        Inst::Move {
            dst: Op::reg(dst),
            src,
        }
    }
    fn add(dst: u32, src: Op) -> Inst {
        Inst::Add {
            dst: Op::reg(dst),
            src,
        }
    }
    /// The function returns register `reg`.
    fn give(reg: u32) -> [Inst; 2] {
        let dst = Op::Register(MachineRegister::Physical(PhysicalRegister(0)));
        let src = Op::reg(reg);
        [Inst::Move { dst, src }, Inst::Return]
    }
    fn jump(target: &str) -> Inst {
        Inst::Branch {
            target: target.into(),
        }
    }

    fn function(blocks: Vec<(&str, Vec<Inst>)>) -> MachineFunction {
        let mut func = MachineFunction::new("f");
        for _ in 0..8 {
            func.alloc_vreg();
        }
        func.blocks.clear();
        for (id, (label, insts)) in blocks.into_iter().enumerate() {
            let mut block = MachineBlock::new(id as u32, label);
            block.instructions = insts;
            func.blocks.push(block);
        }
        func.rebuild_cfg();
        func
    }

    fn after(insts: Vec<Inst>) -> Vec<Inst> {
        let mut func = function(vec![("entry", insts)]);
        while DeadValuePass.run_on_function(&mut func).unwrap() {}
        func.blocks.remove(0).instructions
    }

    #[test]
    fn a_value_that_is_replaced_before_it_is_read_is_removed() {
        let [give, ret] = give(1);
        let insts = vec![
            mov(1, Op::imm(5)),
            mov(1, Op::imm(6)),
            give.clone(),
            ret.clone(),
        ];
        assert_eq!(after(insts), [mov(1, Op::imm(6)), give, ret]);
    }

    #[test]
    fn flags_that_are_read_keep_their_instruction() {
        let [give, ret] = give(1);
        let check = Inst::BranchCc {
            cc: ConditionCode::Overflow,
            target: "entry".into(),
        };
        let insts = vec![add(2, Op::imm(1)), check, give, ret];
        assert_eq!(after(insts.clone()), insts);
    }

    #[test]
    fn a_value_for_the_next_round_is_kept() {
        let [give, ret] = give(1);
        let mut func = function(vec![
            (
                "entry",
                vec![mov(1, Op::imm(0)), mov(2, Op::imm(0)), jump("loop")],
            ),
            (
                "loop",
                vec![
                    add(1, Op::reg(2)),
                    add(2, Op::imm(1)),
                    Inst::Compare {
                        lhs: Op::reg(3),
                        rhs: Op::imm(9),
                    },
                    Inst::BranchCc {
                        cc: ConditionCode::LessThan,
                        target: "loop".into(),
                    },
                    jump("end"),
                ],
            ),
            ("end", vec![give, ret]),
        ]);
        let before = format!("{:?}", func.blocks);
        assert!(!DeadValuePass.run_on_function(&mut func).unwrap());
        assert_eq!(format!("{:?}", func.blocks), before);
    }

    #[test]
    fn a_copy_is_computed_in_place_unless_something_reads_the_old_value() {
        let [give, ret] = give(1);
        let step = |between: Option<Inst>| {
            let mut insts = vec![mov(4, Op::reg(2)), add(4, Op::imm(1))];
            insts.extend(between);
            insts.extend([mov(1, Op::reg(4)), give.clone(), ret.clone()]);
            insts
        };
        let expected = [
            mov(1, Op::reg(2)),
            add(1, Op::imm(1)),
            give.clone(),
            ret.clone(),
        ];
        assert_eq!(after(step(None)), expected);
        // The sum still needs the old value of the register it ends up in.
        let reads = step(Some(add(4, Op::reg(1))));
        assert_eq!(after(reads.clone()), reads);
    }

    #[test]
    fn joined_blocks_keep_what_they_do_and_what_is_named() {
        let [give, ret] = give(1);
        let both_ways = Inst::BranchCc {
            cc: ConditionCode::Equal,
            target: "next".into(),
        };
        let func = function(vec![
            ("entry", vec![mov(1, Op::imm(5)), both_ways, jump("next")]),
            ("next", vec![give.clone(), ret.clone()]),
        ]);
        let mut joined = func.clone();
        assert!(join_blocks(&mut joined, &[]));
        assert_eq!(joined.blocks.len(), 1);
        assert_eq!(
            joined.blocks[0].instructions,
            [mov(1, Op::imm(5)), give, ret]
        );
        let mut kept = func.clone();
        assert!(!join_blocks(&mut kept, &["next"]));
        assert_eq!(kept.blocks.len(), 2);
    }
}
