//! Checks of array headers, moved out of loops.
//!
//! Lowering keeps the address of the storage header that the array of a
//! variable had last. Each access first compares the handle in that header
//! with the variable and asks the runtime for the current header if they
//! differ:
//!
//! ```text
//!     h = H
//!     cmp a, [h + 48]
//!     jne stale          stale:  H = h = adesh_rt_array_view(a, code)
//! next:                          jmp next
//! ```
//!
//! Only a call into the runtime can make a header stale. A loop whose usual
//! path has no calls therefore needs one check before it, and one wherever a
//! path marked cold, which may have made calls, returns to the usual path. An
//! extra check is harmless: asking for the header of any word is allowed.
//!
//! The address of the elements only changes together with the header, so it is
//! kept in a register along with it.

use crate::error::CodegenError;
use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    ConditionCode, MachineBlock, MachineFunction, MachineInstruction, MachineOperand,
    MachineRegister, MoveLocation, MoveOperation, PhysicalRegister, VirtualRegister,
};
use crate::opt::dominance::DominatorTree;
use crate::opt::loop_analysis::LoopInfo;
use crate::opt::pass::MachinePass;
use std::collections::{BTreeMap, BTreeSet};

type Inst = MachineInstruction;
type Op = MachineOperand;

/// The runtime function that finds the header of an array.
const VIEW: &str = "adesh_rt_array_view";

/// Native lowering selects the compact ABI before these passes. Both views
/// return the same header prefix. Only a view may move out of a loop.
pub(super) fn is_array_view(name: &str) -> bool {
    matches!(name, VIEW | "aot_plain_array_view")
}

/// Growth also returns a header, but can resize the underlying storage.
pub(super) fn returns_array_header(name: &str) -> bool {
    is_array_view(name) || matches!(name, "adesh_rt_array_grow" | "aot_plain_array_grow")
}

// Fields of `adesh_runtime::typed_array::ArrayHeader`, as lowering uses them.
const DATA: i32 = 0;
const HANDLE: i32 = 48;
/// The handle in a header that belongs to no array.
const NO_HANDLE: i64 = -1;
/// The register with the result of a call.
const RESULT: PhysicalRegister = PhysicalRegister(0);
/// The most checks to add on the ways back from cold code of one loop.
const MAX_CHECKS: usize = 128;

/// Only for x86-64, where lowering makes checks of this form.
pub struct ArrayHeaderPass {
    frame_pointer: PhysicalRegister,
    /// Frame slots that only loads and stores of the whole word touch.
    private_slots: BTreeSet<i32>,
}

/// Where a program variable lives.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Place {
    Register(VirtualRegister),
    Slot(i32),
}

impl Place {
    fn operand(self) -> Op {
        match self {
            Self::Register(reg) => register(reg),
            Self::Slot(slot) => Op::StackSlot(slot),
        }
    }
}

fn register(reg: VirtualRegister) -> Op {
    Op::Register(MachineRegister::Virtual(reg))
}

fn virtual_register(op: &Op) -> Option<VirtualRegister> {
    match op {
        Op::Register(MachineRegister::Virtual(reg)) => Some(*reg),
        _ => None,
    }
}

fn field(header: VirtualRegister, offset: i32) -> Op {
    Op::Memory {
        base: MachineRegister::Virtual(header),
        offset,
        index: None,
    }
}

fn jump(target: &str) -> Inst {
    Inst::Branch {
        target: target.to_string(),
    }
}

/// One check, at the end of a block.
#[derive(Clone)]
struct Check {
    block: usize,
    /// The register that is compared with the handle.
    array: VirtualRegister,
    /// The register with the address of the header until the end of the access.
    header: VirtualRegister,
    /// The variable that keeps it between accesses.
    variable: VirtualRegister,
    stale: usize,
    /// The arguments of the call, and which of them is the array.
    arguments: Vec<MoveOperation>,
    array_argument: usize,
    call: Inst,
}

/// What a loop needs for one header variable.
struct Header {
    variable: VirtualRegister,
    array: Place,
    /// The address of the elements.
    data: VirtualRegister,
    checks: Vec<Check>,
}

/// Facts about the whole function.
struct Definitions {
    registers: HashMap<VirtualRegister, Vec<(usize, usize)>>,
    slots: HashMap<i32, Vec<usize>>,
    positions: HashMap<u32, usize>,
    labels: HashMap<String, usize>,
}

impl Definitions {
    fn new(func: &MachineFunction) -> Self {
        let mut registers: HashMap<_, Vec<_>> = HashMap::default();
        let mut slots: HashMap<_, Vec<_>> = HashMap::default();
        for (index, block) in func.blocks.iter().enumerate() {
            for (at, inst) in block.instructions.iter().enumerate() {
                for reg in inst.clobbered_vregs() {
                    registers.entry(reg).or_default().push((index, at));
                }
                if let Inst::Move {
                    dst: Op::StackSlot(slot),
                    ..
                }
                | Inst::Store {
                    dst: Op::StackSlot(slot),
                    ..
                } = inst
                {
                    slots.entry(*slot).or_default().push(index);
                }
            }
        }
        let blocks = || func.blocks.iter().enumerate();
        Self {
            registers,
            slots,
            positions: blocks().map(|(index, b)| (b.id, index)).collect(),
            labels: blocks().map(|(i, b)| (b.label.clone(), i)).collect(),
        }
    }

    fn of(&self, reg: VirtualRegister) -> &[(usize, usize)] {
        self.registers.get(&reg).map_or(&[], Vec::as_slice)
    }
}

/// A loop, by the positions of its blocks.
struct Loop {
    header: usize,
    blocks: BTreeSet<usize>,
}

/// Whether the runtime, or anything else that is not in view, may run.
pub(super) fn may_call(inst: &Inst) -> bool {
    match inst {
        Inst::Call { .. } => true,
        Inst::Custom { name, .. } => !matches!(name.as_str(), "fabs" | "fsqrt"),
        _ => false,
    }
}

impl ArrayHeaderPass {
    pub fn new(frame_pointer: PhysicalRegister, private_slots: BTreeSet<i32>) -> Self {
        Self {
            frame_pointer,
            private_slots,
        }
    }

    /// All blocks end with a jump or a return from here on.
    pub(super) fn end_blocks(func: &mut MachineFunction) {
        for index in 0..func.blocks.len().saturating_sub(1) {
            let ends = match func.blocks[index].instructions.last() {
                Some(Inst::Branch { .. } | Inst::Return) => true,
                Some(Inst::Custom { name, .. }) => name == "tail_jmp",
                _ => false,
            };
            if !ends {
                let next = jump(&func.blocks[index + 1].label);
                func.blocks[index].instructions.push(next);
            }
        }
    }

    fn check(func: &MachineFunction, defs: &Definitions, block: usize) -> Option<Check> {
        let insts = &func.blocks[block].instructions;
        let [
            before @ ..,
            Inst::Compare {
                lhs,
                rhs:
                    Op::Memory {
                        base: MachineRegister::Virtual(base),
                        offset: HANDLE,
                        index: None,
                    },
            },
            Inst::BranchCc {
                cc: ConditionCode::NotEqual,
                target: stale,
            },
            Inst::Branch { target: next },
        ] = &insts[..]
        else {
            return None;
        };
        let array = virtual_register(lhs)?;
        let stale = *defs.labels.get(stale)?;
        let path = &func.blocks[stale];
        if path.predecessors != [func.blocks[block].id] || path.eh_landing_pad.is_some() {
            return None;
        }

        // The path must do nothing but ask for the header.
        let at = path.instructions.iter().position(may_call)?;
        let (start, [call, finish @ ..]) = path.instructions.split_at(at) else {
            return None;
        };
        if !matches!(call, Inst::Call { target: Op::Symbol(name), .. } if is_array_view(name)) {
            return None;
        }
        let mut constants = HashMap::default();
        let mut arguments = None;
        for inst in start {
            match inst {
                Inst::Move {
                    dst,
                    src: Op::Immediate(value),
                } => {
                    constants.insert(virtual_register(dst)?, *value);
                }
                Inst::ParallelMove { moves } if arguments.is_none() => {
                    arguments = Some(moves.clone());
                }
                _ => return None,
            }
        }
        let mut arguments = arguments?;
        let mut array_argument = None;
        for (index, argument) in arguments.iter_mut().enumerate() {
            match argument.src {
                MoveLocation::VirtualRegister(reg) if constants.contains_key(&reg) => {
                    argument.src = MoveLocation::Immediate(constants[&reg]);
                }
                MoveLocation::VirtualRegister(_) if array_argument.is_none() => {
                    array_argument = Some(index);
                }
                MoveLocation::Immediate(_) => {}
                _ => return None,
            }
        }

        // Which registers have the result at the end?
        let mut results = Vec::new();
        let [moves @ .., Inst::Branch { target }] = finish else {
            return None;
        };
        for inst in moves {
            let Inst::Move { dst, src } = inst else {
                return None;
            };
            let is_result = match src {
                Op::Register(MachineRegister::Physical(reg)) => *reg == RESULT,
                _ => results.contains(&virtual_register(src)?),
            };
            if !is_result {
                return None;
            }
            results.push(virtual_register(dst)?);
        }
        if target != next {
            return None;
        }

        // `base` is the variable or a copy of it from this block.
        let written = before
            .iter()
            .rev()
            .find(|inst| inst.clobbered_vregs().contains(base));
        let variable = match written {
            Some(Inst::Move { src, .. }) => virtual_register(src)?,
            Some(_) => return None,
            None => *base,
        };
        if !results.contains(&variable) || !results.contains(base) {
            return None;
        }
        // The copy that the accesses after the check use.
        let copy = before.iter().rev().find_map(|inst| match inst {
            Inst::Move { dst, src } if *src == register(variable) => virtual_register(dst),
            _ => None,
        });
        let header = copy.filter(|copy| results.contains(copy)).unwrap_or(*base);
        // Whatever else the path sets must already have the same meaning here.
        let is_known = |reg: &VirtualRegister| {
            *reg == variable
                || *reg == header
                || defs.of(*reg).iter().all(|(block, _)| *block == stale)
        };
        if !results.iter().all(is_known) {
            return None;
        }
        Some(Check {
            block,
            array,
            header,
            variable,
            stale,
            arguments,
            array_argument: array_argument?,
            call: call.clone(),
        })
    }

    /// The variable that `reg` has the value of throughout the loop.
    fn resolve(
        &self,
        func: &MachineFunction,
        defs: &Definitions,
        within: &Loop,
        mut reg: VirtualRegister,
    ) -> Option<Place> {
        loop {
            let places = defs.of(reg);
            if places.iter().all(|(b, _)| !within.blocks.contains(b)) {
                return Some(Place::Register(reg));
            }
            let &[(block, at)] = places else {
                return None;
            };
            let (Inst::Move { src, .. } | Inst::Load { src, size: 8, .. }) =
                &func.blocks[block].instructions[at]
            else {
                return None;
            };
            if let Op::StackSlot(slot) = src {
                let written = defs.slots.get(slot).map_or(&[][..], Vec::as_slice);
                let is_constant = self.private_slots.contains(slot)
                    && !written.iter().any(|b| within.blocks.contains(b));
                return is_constant.then_some(Place::Slot(*slot));
            }
            reg = virtual_register(src)?;
        }
    }

    /// Set the header variables of inlined functions up once, at the start.
    /// The empty header they start with is only there to be replaced.
    fn set_up_early(
        &self,
        func: &mut MachineFunction,
        defs: &Definitions,
        loops: &LoopInfo,
        checks: &[Check],
    ) -> bool {
        if !func.blocks[0].predecessors.is_empty() {
            return false;
        }
        let variables: BTreeSet<_> = checks.iter().map(|check| check.variable).collect();
        let mut start = Vec::new();
        let mut removed = Vec::new();
        for variable in variables {
            for &(block, at) in defs.of(variable) {
                if block == 0 || !loops.is_in_loop(func.blocks[block].id) {
                    continue;
                }
                let insts = &func.blocks[block].instructions;
                let Inst::Move { src, .. } = &insts[at] else {
                    continue;
                };
                let Some(address) = virtual_register(src) else {
                    continue;
                };
                let &[(first_block, first), (second_block, second)] = defs.of(address) else {
                    continue;
                };
                let frame = Op::Register(MachineRegister::Physical(self.frame_pointer));
                let (
                    Inst::Move { src: base, .. },
                    Inst::Sub {
                        src: Op::Immediate(depth),
                        ..
                    },
                ) = (
                    &func.blocks[first_block].instructions[first],
                    &func.blocks[second_block].instructions[second],
                )
                else {
                    continue;
                };
                if *base != frame || first_block != second_block || second != first + 1 {
                    continue;
                }
                let Ok(handle) = i32::try_from(i64::from(HANDLE) - depth) else {
                    continue;
                };
                start.push((variable, *depth, handle));
                removed.push((block, at));
            }
        }
        if removed.is_empty() {
            return false;
        }
        removed.sort_unstable();
        for (block, at) in removed.into_iter().rev() {
            func.blocks[block].instructions.remove(at);
        }
        let mut insts = Vec::new();
        for (variable, depth, handle) in start {
            let address = func.alloc_vreg();
            insts.push(Inst::Move {
                dst: Op::StackSlot(handle),
                src: Op::Immediate(NO_HANDLE),
            });
            insts.push(Inst::Move {
                dst: register(address),
                src: Op::Register(MachineRegister::Physical(self.frame_pointer)),
            });
            insts.push(Inst::Sub {
                dst: register(address),
                src: Op::Immediate(depth),
            });
            insts.push(Inst::Move {
                dst: register(variable),
                src: register(address),
            });
        }
        // At the end of the first block, where the parameters have left their
        // registers, but not between a comparison and its branch.
        let live = &func.flags_live_after()[0];
        let entry = &mut func.blocks[0].instructions;
        let is_jump = |inst: &Inst| matches!(inst, Inst::Branch { .. } | Inst::BranchCc { .. });
        let mut at = entry.iter().position(is_jump).unwrap_or(entry.len());
        while at > 0 && live[at - 1] {
            at -= 1;
        }
        entry.splice(at..at, insts);
        true
    }

    /// The headers that stay the same on the usual path through the loop.
    fn headers(
        &self,
        func: &mut MachineFunction,
        defs: &Definitions,
        within: &Loop,
        checks: &[Check],
    ) -> Vec<Header> {
        let hot = |block: &usize| !func.blocks[*block].is_cold;
        if !hot(&within.header) {
            return Vec::new();
        }
        for &index in &within.blocks {
            let block = &func.blocks[index];
            // Exceptions do not take the ways back that get a check.
            let pad = block.eh_landing_pad.as_ref();
            let pad = pad.and_then(|label| defs.labels.get(label));
            if block.is_landing_pad || pad.is_some_and(|pad| within.blocks.contains(pad)) {
                return Vec::new();
            }
            if hot(&index) && block.instructions.iter().any(may_call) {
                return Vec::new();
            }
        }
        let mut by_variable: BTreeMap<VirtualRegister, Vec<Check>> = BTreeMap::new();
        for check in checks {
            if within.blocks.contains(&check.block) && hot(&check.block) {
                let list = by_variable.entry(check.variable).or_default();
                list.push(check.clone());
            }
        }
        let mut headers = Vec::new();
        for (variable, checks) in by_variable {
            let changes = |(block, _): &(usize, usize)| within.blocks.contains(block) && hot(block);
            if defs.of(variable).iter().any(changes) {
                continue;
            }
            let array = self.resolve(func, defs, within, checks[0].array);
            let Some(array) = array else { continue };
            let same = checks.iter().all(|check| {
                self.resolve(func, defs, within, check.array) == Some(array)
                    && check.call == checks[0].call
                    && check.array_argument == checks[0].array_argument
                    && check.arguments.len() == checks[0].arguments.len()
                    && check
                        .arguments
                        .iter()
                        .zip(&checks[0].arguments)
                        .enumerate()
                        .all(|(at, (a, b))| at == check.array_argument || a == b)
            });
            if same {
                headers.push((variable, array, checks));
            }
        }
        let headers = headers.into_iter();
        headers
            .map(|(variable, array, checks)| Header {
                variable,
                array,
                data: func.alloc_vreg(),
                checks,
            })
            .collect()
    }

    /// Blocks that check all `headers` and go on to `target`.
    fn new_checks(
        func: &mut MachineFunction,
        labels: &mut HashSet<String>,
        headers: &[Header],
        target: &str,
        is_cold: bool,
    ) -> (Vec<MachineBlock>, Vec<MachineBlock>) {
        let mut label = |kind: &str| {
            let mut number = labels.len();
            loop {
                let label = format!("array_{kind}_{number}");
                if labels.insert(label.clone()) {
                    return label;
                }
                number += 1;
            }
        };
        let mut path = vec![MachineBlock::new(0, label("check"))];
        let mut rare = Vec::new();
        for header in headers {
            let (stale, next) = (label("stale"), label("checked"));
            let array = func.alloc_vreg();
            let last = path.last_mut().expect("a block");
            last.instructions.extend([
                Inst::Move {
                    dst: register(array),
                    src: header.array.operand(),
                },
                Inst::Compare {
                    lhs: register(array),
                    rhs: field(header.variable, HANDLE),
                },
                Inst::BranchCc {
                    cc: ConditionCode::NotEqual,
                    target: stale.clone(),
                },
                jump(&next),
            ]);
            let check = &header.checks[0];
            let mut moves = check.arguments.clone();
            moves[check.array_argument].src = MoveLocation::VirtualRegister(array);
            let mut ask = MachineBlock::new(0, stale);
            ask.instructions = vec![
                Inst::ParallelMove { moves },
                check.call.clone(),
                Inst::Move {
                    dst: register(header.variable),
                    src: Op::Register(MachineRegister::Physical(RESULT)),
                },
                jump(&next),
            ];
            rare.push(ask);
            let mut next = MachineBlock::new(0, next);
            next.instructions.push(Inst::Load {
                dst: register(header.data),
                src: field(header.variable, DATA),
                size: 8,
            });
            path.push(next);
        }
        let last = path.last_mut().expect("a block");
        last.instructions.push(jump(target));
        for block in &mut path {
            block.is_cold = is_cold;
        }
        for block in &mut rare {
            block.is_cold = true;
        }
        (path, rare)
    }

    /// Read the address of the elements from its register after a check.
    fn use_data(func: &mut MachineFunction, defs: &Definitions, header: &Header) {
        for check in &header.checks {
            // Two registers have the header after the check; one was a copy.
            let mut names = vec![header.variable];
            let others = |(block, _): &&(usize, usize)| *block != check.stale;
            if defs.of(check.header).iter().filter(others).count() == 1 {
                names.push(check.header);
            }
            let mut pending = vec![check.block];
            while let Some(index) = pending.pop() {
                for inst in &mut func.blocks[index].instructions {
                    if let Inst::Load { dst, src, size: 8 } = inst
                        && names.iter().any(|name| *src == field(*name, DATA))
                    {
                        *inst = Inst::Move {
                            dst: dst.clone(),
                            src: register(header.data),
                        };
                    }
                }
                // Blocks that can only follow this one: no cold code between.
                let block = &func.blocks[index];
                for next in &block.successors {
                    let next = defs.positions[next];
                    let from = func.blocks[next].predecessors.iter();
                    let mut from = from.filter(|id| defs.positions[id] != check.stale);
                    if from.next() == Some(&block.id)
                        && from.next().is_none()
                        && !func.blocks[next].is_cold
                        && next != check.block
                    {
                        pending.push(next);
                    }
                }
            }
        }
    }

    /// Improve one loop. `done` has the labels of the loops seen before.
    fn improve(&self, func: &mut MachineFunction, done: &mut HashSet<String>) -> Option<bool> {
        func.rebuild_cfg();
        let defs = Definitions::new(func);
        let checks: Vec<Check> = (0..func.blocks.len())
            .filter_map(|block| Self::check(func, &defs, block))
            .collect();
        if checks.is_empty() {
            return None;
        }
        let dom = DominatorTree::compute(func);
        let info = LoopInfo::analyze(func, &dom);
        if self.set_up_early(func, &defs, &info, &checks) {
            return Some(true);
        }
        let mut loops: Vec<_> = info.loops.values().collect();
        loops.sort_unstable_by_key(|l| (l.nesting_depth, l.header_id));
        let next = loops.into_iter().find_map(|found| {
            let header = defs.positions[&found.header_id];
            let blocks = found.block_ids.iter().map(|id| defs.positions[id]);
            let within = Loop {
                header,
                blocks: blocks.collect(),
            };
            let is_new = done.insert(func.blocks[header].label.clone());
            is_new.then_some(within)
        })?;
        let headers = self.headers(func, &defs, &next, &checks);
        if headers.is_empty() {
            return Some(false);
        }

        let stale: BTreeSet<usize> = headers
            .iter()
            .flat_map(|header| header.checks.iter().map(|check| check.stale))
            .collect();
        // Ways into the loop, and from its cold code back to the usual path.
        let mut entries = Vec::new();
        let mut returns = Vec::new();
        for (index, block) in func.blocks.iter().enumerate() {
            if stale.contains(&index) {
                continue;
            }
            for id in &block.successors {
                let target = defs.positions[id];
                if !next.blocks.contains(&index) {
                    if target == next.header {
                        entries.push(index);
                    }
                } else if block.is_cold
                    && next.blocks.contains(&target)
                    && !func.blocks[target].is_cold
                {
                    returns.push((index, target));
                }
            }
        }
        let is_entry = next.header == 0;
        if is_entry || entries.is_empty() || returns.len() * headers.len() > MAX_CHECKS {
            return Some(false);
        }

        for header in &headers {
            Self::use_data(func, &defs, header);
            for check in &header.checks {
                let insts = &mut func.blocks[check.block].instructions;
                let end = insts.len();
                insts.drain(end - 3..end - 1);
            }
        }
        let mut labels: HashSet<String> = defs.labels.keys().cloned().collect();
        let mut added = Vec::new();
        for (from, target) in returns {
            let target = func.blocks[target].label.clone();
            let (path, rare) = Self::new_checks(func, &mut labels, &headers, &target, true);
            redirect(&mut func.blocks[from], &target, &path[0].label);
            added.extend(path);
            added.extend(rare);
        }
        let target = func.blocks[next.header].label.clone();
        let (before, rare) = Self::new_checks(func, &mut labels, &headers, &target, false);
        for from in entries {
            redirect(&mut func.blocks[from], &target, &before[0].label);
        }
        added.extend(rare);

        let mut before = Some(before);
        let blocks = std::mem::take(&mut func.blocks);
        for (index, block) in blocks.into_iter().enumerate() {
            if index == next.header {
                func.blocks.extend(before.take().into_iter().flatten());
            }
            if !stale.contains(&index) {
                func.blocks.push(block);
            }
        }
        func.blocks.extend(added);
        for (id, block) in func.blocks.iter_mut().enumerate() {
            block.id = id as u32;
        }
        Some(true)
    }
}

fn redirect(block: &mut MachineBlock, old: &str, new: &str) {
    for inst in &mut block.instructions {
        if let Inst::Branch { target } | Inst::BranchCc { target, .. } = inst
            && target == old
        {
            *target = new.to_string();
        }
    }
}

impl MachinePass for ArrayHeaderPass {
    fn name(&self) -> &'static str {
        "ArrayHeaders"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let is_view = |inst: &Inst| matches!(inst, Inst::Call { target: Op::Symbol(name), .. } if is_array_view(name));
        let mut insts = func.blocks.iter().flat_map(|block| &block.instructions);
        if !insts.any(is_view) {
            return Ok(false);
        }
        Self::end_blocks(func);
        let mut changed = false;
        let mut done = HashSet::default();
        while let Some(improved) = self.improve(func, &mut done) {
            changed |= improved;
        }
        func.rebuild_cfg();
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ARRAY: VirtualRegister = VirtualRegister(0);
    const HEADER: VirtualRegister = VirtualRegister(1);

    /// A loop that reads an element of an array, and calls `log` when the index
    /// is too large. `change` edits it before the pass runs.
    fn run(change: impl FnOnce(&mut MachineFunction)) -> MachineFunction {
        let mut func = MachineFunction::new("f");
        for _ in 0..7 {
            func.alloc_vreg();
        }
        let v = Op::reg;
        let mov = |dst: u32, src: Op| Inst::Move { dst: v(dst), src };
        let call = |name: &str| Inst::Call {
            target: Op::Symbol(name.into()),
            num_args: 2,
        };
        let branch = |cc, target: &str| Inst::BranchCc {
            cc,
            target: target.into(),
        };
        let argument = |to, from| MoveOperation::new(MoveLocation::phys(to), from, 8);
        func.blocks[0].instructions = vec![
            mov(0, Op::StackSlot(-8)),
            mov(1, Op::StackSlot(-16)),
            jump("loop"),
        ];
        let blocks = [
            (
                "loop",
                vec![
                    mov(2, v(0)),
                    mov(3, v(1)),
                    Inst::Compare {
                        lhs: v(2),
                        rhs: field(VirtualRegister(3), HANDLE),
                    },
                    branch(ConditionCode::NotEqual, "stale"),
                    jump("next"),
                ],
            ),
            (
                "next",
                vec![
                    Inst::Compare {
                        lhs: v(4),
                        rhs: field(VirtualRegister(3), 8),
                    },
                    branch(ConditionCode::AboveOrEqual, "slow"),
                    jump("load"),
                ],
            ),
            (
                "load",
                vec![
                    Inst::Load {
                        dst: v(5),
                        src: field(VirtualRegister(3), DATA),
                        size: 8,
                    },
                    jump("step"),
                ],
            ),
            (
                "step",
                vec![branch(ConditionCode::Equal, "end"), jump("loop")],
            ),
            ("end", vec![Inst::Return]),
            (
                "stale",
                vec![
                    mov(6, Op::Immediate(1)),
                    Inst::ParallelMove {
                        moves: vec![
                            argument(7, MoveLocation::virt(2)),
                            argument(6, MoveLocation::virt(6)),
                        ],
                    },
                    call(VIEW),
                    mov(1, Op::phys(0)),
                    mov(3, Op::phys(0)),
                    jump("next"),
                ],
            ),
            ("slow", vec![call("log"), jump("step")]),
        ];
        for (label, instructions) in blocks {
            let id = func.create_block(label);
            let block = &mut func.blocks[id as usize];
            block.instructions = instructions;
            block.is_cold = matches!(label, "stale" | "slow");
        }
        change(&mut func);
        let mut pass = ArrayHeaderPass::new(PhysicalRegister(5), BTreeSet::from([-8]));
        pass.run_on_function(&mut func).unwrap();
        func
    }

    /// How often the runtime is asked, and whether the loop checks each time.
    fn result(func: &MachineFunction) -> (usize, bool) {
        let insts = || func.blocks.iter().flat_map(|b| &b.instructions);
        let is_view =
            |i: &&Inst| matches!(i, Inst::Call { target: Op::Symbol(name), .. } if name == VIEW);
        let checks_handle = |i: &Inst| {
            matches!(
                i,
                Inst::Compare {
                    rhs: Op::Memory { offset: HANDLE, .. },
                    ..
                }
            )
        };
        let body = func.blocks.iter().find(|b| b.label == "loop").unwrap();
        (
            insts().filter(is_view).count(),
            body.instructions.iter().any(checks_handle),
        )
    }

    #[test]
    fn plain_array_view_moves_out_of_the_loop_without_changing_abi() {
        let func = run(|func| {
            for inst in func.blocks.iter_mut().flat_map(|b| &mut b.instructions) {
                if let Inst::Call {
                    target: Op::Symbol(name),
                    ..
                } = inst
                    && name == VIEW
                {
                    *name = "aot_plain_array_view".into();
                }
            }
        });
        assert!(!result(&func).1);
        let calls = func
            .blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .filter_map(|inst| match inst {
                Inst::Call {
                    target: Op::Symbol(name),
                    ..
                } if name != "log" => Some(name.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(calls, ["aot_plain_array_view"; 2]);
    }

    #[test]
    fn a_loop_checks_the_header_once() {
        let func = run(|_| {});
        // Before the loop, and after the call of `log`.
        assert_eq!(result(&func), (2, false));
        let find = |label: &str| func.blocks.iter().find(|b| b.label == label).unwrap();
        assert!(matches!(
            find("load").instructions[0],
            Inst::Move {
                src: Op::Register(_),
                ..
            }
        ));
        let Some(Inst::Branch { target }) = find("slow").instructions.last() else {
            panic!("no jump");
        };
        assert!(find(target).is_cold);
        assert_ne!(target, "step");
    }

    #[test]
    fn a_header_that_the_usual_path_changes_is_checked_each_time() {
        let changes: [fn(&mut Vec<Inst>); 3] = [
            // A call, another array, and another header.
            |insts| {
                insts.insert(
                    0,
                    Inst::Call {
                        target: Op::Symbol("log".into()),
                        num_args: 0,
                    },
                );
            },
            |insts| {
                insts.insert(
                    0,
                    Inst::Move {
                        dst: register(ARRAY),
                        src: Op::Immediate(0),
                    },
                );
            },
            |insts| {
                insts.insert(
                    0,
                    Inst::Move {
                        dst: register(HEADER),
                        src: Op::StackSlot(-16),
                    },
                );
            },
        ];
        for change in changes {
            let func = run(|func| {
                let step = func.blocks.iter_mut().find(|b| b.label == "step");
                change(&mut step.unwrap().instructions);
            });
            assert_eq!(result(&func), (1, true));
        }
    }

    #[test]
    fn a_variable_in_the_frame_must_not_change_either() {
        for (slot, written, expected) in [(-8, false, false), (-8, true, true), (-24, false, true)]
        {
            let func = run(|func| {
                let find = |b: &&mut MachineBlock| b.label == "loop";
                let body = func.blocks.iter_mut().find(find).unwrap();
                body.instructions[0] = Inst::Move {
                    dst: Op::reg(2),
                    src: Op::StackSlot(slot),
                };
                if written {
                    let step = func.blocks.iter_mut().find(|b| b.label == "step");
                    step.unwrap().instructions.insert(
                        0,
                        Inst::Move {
                            dst: Op::StackSlot(slot),
                            src: Op::Immediate(0),
                        },
                    );
                }
            });
            assert_eq!(result(&func).1, expected, "slot {slot}, written {written}");
        }
    }
}
