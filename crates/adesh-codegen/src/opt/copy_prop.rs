//! Copy Propagation and Redundant Move Elimination Pass.
//!
//! Replaces uses of copied virtual registers directly with their original source operands,
//! reducing register pressure and eliminating useless copy instructions.

use crate::error::CodegenError;
use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, MoveLocation,
    VirtualRegister,
};
use crate::opt::lto::operands_mut;
use crate::opt::pass::MachinePass;
use std::collections::BTreeSet;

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

/// Copy propagation between blocks.
///
/// After `a = b`, `a` is read as `b` wherever every path from the start has
/// made this copy and changed neither since.
///
/// A register that only cold code reads need not be loaded on the usual path:
/// if it is a copy of a variable in the frame, the cold code loads it.
#[derive(Default)]
pub struct GlobalCopyPropagationPass {
    /// Frame slots that only loads and stores of the whole word touch.
    private_slots: BTreeSet<i32>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Source {
    Register(VirtualRegister),
    Slot(i32),
}

/// A set of copies, by their number.
type CopySet = Vec<u64>;

/// Work on more bits than this is not worth the time.
const MAX_BITS: usize = 1 << 26;

struct Copies {
    numbers: HashMap<(VirtualRegister, Source), usize>,
    list: Vec<(VirtualRegister, Source)>,
    /// The copies that a change of a register or slot ends.
    of_register: HashMap<VirtualRegister, Vec<usize>>,
    of_slot: HashMap<i32, Vec<usize>>,
}

impl Copies {
    fn number(&mut self, copy: (VirtualRegister, Source)) {
        let next = self.list.len();
        if *self.numbers.entry(copy).or_insert(next) != next {
            return;
        }
        self.list.push(copy);
        self.of_register.entry(copy.0).or_default().push(next);
        match copy.1 {
            Source::Register(reg) => self.of_register.entry(reg).or_default().push(next),
            Source::Slot(slot) => self.of_slot.entry(slot).or_default().push(next),
        }
    }

    /// Update `now` for what `inst` does.
    fn step(&self, now: &mut CopySet, inst: &MachineInstruction, copy: Option<usize>) {
        let mut end = |ended: Option<&Vec<usize>>| {
            for number in ended.into_iter().flatten() {
                now[number / 64] &= !(1 << (number % 64));
            }
        };
        for reg in inst.clobbered_vregs() {
            end(self.of_register.get(&reg));
        }
        if let MachineInstruction::Move {
            dst: MachineOperand::StackSlot(slot),
            ..
        }
        | MachineInstruction::Store {
            dst: MachineOperand::StackSlot(slot),
            ..
        } = inst
        {
            end(self.of_slot.get(slot));
        }
        if let Some(number) = copy {
            now[number / 64] |= 1 << (number % 64);
        }
    }

    /// What `reg` is a copy of now.
    fn source(&self, now: &CopySet, reg: VirtualRegister) -> Option<Source> {
        let of = self.of_register.get(&reg)?;
        let mut of = of.iter().filter(|n| self.list[**n].0 == reg);
        let number = of.find(|n| now[**n / 64] & (1 << (**n % 64)) != 0)?;
        Some(self.list[*number].1)
    }

    /// The register to read instead of `reg`.
    fn origin(&self, now: &CopySet, mut reg: VirtualRegister) -> VirtualRegister {
        while let Some(Source::Register(source)) = self.source(now, reg) {
            reg = source;
        }
        reg
    }
}

impl GlobalCopyPropagationPass {
    pub fn new(private_slots: BTreeSet<i32>) -> Self {
        Self { private_slots }
    }

    fn copy(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
    ) -> Option<(VirtualRegister, Source)> {
        let (MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
            src,
        }
        | MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
            src: src @ MachineOperand::StackSlot(_),
            size: 8,
        }) = inst
        else {
            return None;
        };
        let source = match src {
            MachineOperand::Register(MachineRegister::Virtual(src))
                if dst != src && func.is_full_copy(*dst, *src) =>
            {
                Source::Register(*src)
            }
            MachineOperand::StackSlot(slot)
                if self.private_slots.contains(slot)
                    && func.vreg_widths.get(dst).is_none_or(|width| *width == 8) =>
            {
                Source::Slot(*slot)
            }
            _ => return None,
        };
        Some((*dst, source))
    }

    /// The copies in the function, and those that hold at the start of each
    /// block.
    fn available(&self, func: &MachineFunction) -> Option<(Copies, Vec<CopySet>)> {
        let mut copies = Copies {
            numbers: HashMap::default(),
            list: Vec::new(),
            of_register: HashMap::default(),
            of_slot: HashMap::default(),
        };
        for inst in func.blocks.iter().flat_map(|block| &block.instructions) {
            if let Some(copy) = self.copy(func, inst) {
                copies.number(copy);
            }
        }
        if copies.list.is_empty() || copies.list.len() * func.blocks.len() > MAX_BITS {
            return None;
        }
        let words = copies.list.len().div_ceil(64);
        let (none, all) = (vec![0; words], vec![!0; words]);
        let positions: HashMap<u32, usize> = func
            .blocks
            .iter()
            .enumerate()
            .map(|(index, block)| (block.id, index))
            .collect();
        // Exceptions arrive from the middle of blocks.
        let pads: HashSet<&str> = func
            .blocks
            .iter()
            .filter_map(|block| block.eh_landing_pad.as_deref())
            .collect();
        let starts_empty = |index: usize| {
            let block = &func.blocks[index];
            index == 0 || block.predecessors.is_empty() || pads.contains(block.label.as_str())
        };
        // What each block does to a set: keep these, then add those.
        let effects: Vec<(CopySet, CopySet)> = func
            .blocks
            .iter()
            .map(|block| {
                let (mut kept, mut added) = (all.clone(), none.clone());
                for inst in &block.instructions {
                    let copy = self.copy(func, inst).map(|copy| copies.numbers[&copy]);
                    copies.step(&mut kept, inst, None);
                    copies.step(&mut added, inst, copy);
                }
                (kept, added)
            })
            .collect();
        let mut at_end = vec![all.clone(); func.blocks.len()];
        let mut at_start = vec![none.clone(); func.blocks.len()];
        let mut changed = true;
        while changed {
            changed = false;
            for (index, block) in func.blocks.iter().enumerate() {
                let mut now = if starts_empty(index) {
                    none.clone()
                } else {
                    let mut now = all.clone();
                    for id in &block.predecessors {
                        let before = &at_end[positions[id]];
                        now.iter_mut().zip(before).for_each(|(now, b)| *now &= b);
                    }
                    now
                };
                at_start[index].clone_from(&now);
                let (kept, added) = &effects[index];
                for ((now, kept), added) in now.iter_mut().zip(kept).zip(added) {
                    *now = *now & kept | added;
                }
                if at_end[index] != now {
                    at_end[index] = now;
                    changed = true;
                }
            }
        }
        // In blocks that nothing reaches, everything still seems to hold, also
        // registers that are copies of each other.
        let mut reached: Vec<bool> = (0..func.blocks.len()).map(starts_empty).collect();
        let mut changed = true;
        while changed {
            changed = false;
            for (index, block) in func.blocks.iter().enumerate() {
                let mut before = block.predecessors.iter();
                if !reached[index] && before.any(|id| reached[positions[id]]) {
                    reached[index] = true;
                    changed = true;
                }
            }
        }
        for (start, reached) in at_start.iter_mut().zip(reached) {
            if !reached {
                start.clone_from(&none);
            }
        }
        Some((copies, at_start))
    }

    /// The registers that are loaded once, on the usual path, and read by cold
    /// code only, where their slot still has the value.
    fn cold_loads(
        func: &MachineFunction,
        reads: &HashMap<VirtualRegister, bool>,
        copies: &Copies,
    ) -> HashMap<VirtualRegister, i32> {
        let mut loads: HashMap<VirtualRegister, Option<i32>> = HashMap::default();
        for block in &func.blocks {
            for reg in block.instructions.iter().flat_map(|i| i.clobbered_vregs()) {
                let of = copies.of_register.get(&reg).into_iter().flatten();
                let slot = of.copied().find_map(|number| match copies.list[number] {
                    (copy, Source::Slot(slot)) if copy == reg && !block.is_cold => Some(slot),
                    _ => None,
                });
                loads.entry(reg).and_modify(|s| *s = None).or_insert(slot);
            }
        }
        loads
            .into_iter()
            .filter(|(reg, _)| reads.get(reg) == Some(&true))
            .filter_map(|(reg, slot)| Some((reg, slot?)))
            .collect()
    }
}

/// The places in `inst` that only read a register.
fn read_registers(inst: &mut MachineInstruction) -> Vec<&mut VirtualRegister> {
    let written = inst.clobbered_vregs();
    match inst {
        MachineInstruction::ParallelMove { moves } => moves
            .iter_mut()
            .filter_map(|movement| match &mut movement.src {
                MoveLocation::VirtualRegister(reg) => Some(reg),
                _ => None,
            })
            .collect(),
        MachineInstruction::Custom { .. } => Vec::new(),
        _ => {
            let mut registers = Vec::new();
            for operand in operands_mut(inst) {
                match operand {
                    MachineOperand::Register(MachineRegister::Virtual(reg))
                        if !written.contains(reg) =>
                    {
                        registers.push(reg);
                    }
                    MachineOperand::Memory { base, index, .. } => {
                        let index = index.as_mut().map(|(index, _)| index);
                        for reg in [Some(base), index].into_iter().flatten() {
                            if let MachineRegister::Virtual(reg) = reg
                                && !written.contains(reg)
                            {
                                registers.push(reg);
                            }
                        }
                    }
                    _ => {}
                }
            }
            registers
        }
    }
}

impl MachinePass for GlobalCopyPropagationPass {
    fn name(&self) -> &'static str {
        "GlobalCopyPropagation"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        func.rebuild_cfg();
        let Some((copies, at_start)) = self.available(func) else {
            return Ok(false);
        };
        let mut changed = false;
        let mut blocks = std::mem::take(&mut func.blocks);
        // Whether all reads of a register are in cold code, from its slot.
        let mut reads: HashMap<VirtualRegister, bool> = HashMap::default();
        for (block, start) in blocks.iter_mut().zip(&at_start) {
            let mut now = start.clone();
            for inst in &mut block.instructions {
                // Reading another register changes nothing about the values.
                let copy = self.copy(func, inst).map(|copy| copies.numbers[&copy]);
                for reg in read_registers(inst) {
                    let origin = copies.origin(&now, *reg);
                    changed |= *reg != origin;
                    *reg = origin;
                }
                let replaceable: Vec<_> = read_registers(inst).into_iter().map(|r| *r).collect();
                for reg in inst.uses() {
                    if let MachineRegister::Virtual(reg) = reg {
                        let in_slot = matches!(copies.source(&now, reg), Some(Source::Slot(_)));
                        *reads.entry(reg).or_insert(true) &=
                            block.is_cold && in_slot && replaceable.contains(&reg);
                    }
                }
                copies.step(&mut now, inst, copy);
            }
        }
        func.blocks = blocks;

        let loads = Self::cold_loads(func, &reads, &copies);
        if loads.is_empty() {
            return Ok(changed);
        }
        let mut blocks = std::mem::take(&mut func.blocks);
        for block in &mut blocks {
            let mut insts = Vec::with_capacity(block.instructions.len());
            for mut inst in block.instructions.drain(..) {
                let mut fresh: HashMap<VirtualRegister, VirtualRegister> = HashMap::default();
                for reg in read_registers(&mut inst) {
                    let Some(slot) = loads.get(reg) else { continue };
                    let class = func.vreg_class(*reg);
                    let loaded = *fresh.entry(*reg).or_insert_with(|| {
                        let loaded = func.alloc_vreg_with_class(class);
                        insts.push(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(loaded)),
                            src: MachineOperand::StackSlot(*slot),
                        });
                        loaded
                    });
                    *reg = loaded;
                }
                insts.push(inst);
            }
            block.instructions = insts;
        }
        func.blocks = blocks;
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
            let mut copies: HashMap<VirtualRegister, VirtualRegister> = HashMap::default();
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
        GlobalCopyPropagationPass::default()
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

    /// Nothing says what the registers hold in a loop that is never entered,
    /// so they must not end up as copies of each other.
    #[test]
    fn a_loop_that_nothing_reaches_is_left_alone() {
        let mut func = MachineFunction::new("f");
        for _ in 0..4 {
            func.alloc_vreg();
        }
        func.blocks[0].instructions = vec![mov(0, v(1)), mov(1, v(0)), Inst::Return];
        func.create_block("dead");
        let dead = vec![
            add(2, 0),
            Inst::Branch {
                target: "dead".into(),
            },
        ];
        func.blocks[1].instructions.clone_from(&dead);
        func.rebuild_cfg();
        let (send, done) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            GlobalCopyPropagationPass::default()
                .run_on_function(&mut func)
                .unwrap();
            let _ = send.send(func);
        });
        let func = done.recv_timeout(std::time::Duration::from_secs(20));
        assert_eq!(func.expect("ends").blocks[1].instructions[0], dead[0]);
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
    }

    /// entry -> usual or rare -> end, with a load of the slot in the first.
    fn run_with_slot(usual: Vec<Inst>, rare: Vec<Inst>, end: Vec<Inst>) -> Vec<Vec<Inst>> {
        let mut func = MachineFunction::new("f");
        for _ in 0..4 {
            func.alloc_vreg();
        }
        let jump = |target: &str| Inst::Branch {
            target: target.into(),
        };
        func.blocks[0].instructions = vec![
            mov(1, MachineOperand::StackSlot(-8)),
            Inst::BranchCc {
                cc: crate::machine_ir::ConditionCode::Equal,
                target: "rare".into(),
            },
            jump("usual"),
        ];
        for (label, mut insts, last) in [
            ("usual", usual, jump("end")),
            ("rare", rare, jump("end")),
            ("end", end, Inst::Return),
        ] {
            let id = func.create_block(label) as usize;
            insts.push(last);
            func.blocks[id].instructions = insts;
            func.blocks[id].is_cold = label == "rare";
        }
        GlobalCopyPropagationPass::new(BTreeSet::from([-8]))
            .run_on_function(&mut func)
            .unwrap();
        let blocks = func.blocks.into_iter();
        blocks
            .map(|mut block| {
                block.instructions.pop();
                block.instructions
            })
            .collect()
    }

    #[test]
    fn a_copy_on_all_paths_is_known_where_they_meet() {
        let copy = || mov(2, v(0));
        let out = run_with_slot(vec![copy()], vec![copy()], vec![add(3, 2)]);
        assert_eq!(out[3], [add(3, 0)]);
        let out = run_with_slot(vec![copy()], vec![], vec![add(3, 2)]);
        assert_eq!(out[3], [add(3, 2)]);
    }

    #[test]
    fn cold_code_loads_what_only_it_reads() {
        let slot = MachineOperand::StackSlot(-8);
        let out = run_with_slot(vec![], vec![add(3, 1)], vec![]);
        assert_eq!(out[2], [mov(4, slot.clone()), add(3, 4)]);
        // The usual path reads it too.
        let out = run_with_slot(vec![add(3, 1)], vec![add(3, 1)], vec![]);
        assert_eq!(out[2], [add(3, 1)]);
        // The variable has another value by then.
        let change = Inst::Move {
            dst: slot,
            src: MachineOperand::Immediate(0),
        };
        let out = run_with_slot(vec![], vec![change.clone(), add(3, 1)], vec![]);
        assert_eq!(out[2], [change, add(3, 1)]);
    }
}
