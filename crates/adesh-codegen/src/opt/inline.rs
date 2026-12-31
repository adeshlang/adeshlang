//! Inlining of functions with any control flow.
//!
//! Functions are optimized callees first, so a callee is judged by the code it
//! really has, and its body already contains what it inlined itself. A cycle in
//! the call graph is cut where the walk first meets it, so recursion is never
//! unrolled without end.
//!
//! The body replaces the call in the middle of a block. Its first block joins
//! the code before the call, because the arguments arrive in physical
//! registers, and every return jumps to the code after it. Results cross that
//! edge in virtual registers: nothing here keeps a physical register alive
//! between blocks.

use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    ConditionCode, MachineBlock, MachineFunction, MachineInstruction, MachineOperand,
    MachineRegister, MoveLocation, NativeModule, PhysicalRegister, RegisterClass, VirtualRegister,
};
use crate::opt::lto::operands_mut;

/// Inlining stops once a function got this many instructions.
const MAX_GROWTH: usize = 1500;
/// Inlining stops once a frame got this many bytes. Deep recursion pays for
/// every byte at every level.
const MAX_FRAME_GROWTH: i64 = 2048;
/// The most usual instructions of a function that gets a copy of itself.
const MAX_RECURSIVE: usize = 40;

type Inst = MachineInstruction;
type Op = MachineOperand;

/// The order in which to optimize the functions of `module`: callees before
/// their callers.
pub fn bottom_up_order(module: &NativeModule) -> Vec<usize> {
    let index: HashMap<&str, usize> = module
        .functions
        .iter()
        .enumerate()
        .map(|(index, func)| (func.name.as_str(), index))
        .collect();
    let callees: Vec<Vec<usize>> = module
        .functions
        .iter()
        .map(|func| {
            let mut callees: Vec<usize> = func
                .blocks
                .iter()
                .flat_map(|block| &block.instructions)
                .filter_map(|inst| index.get(called(inst)?).copied())
                .collect();
            callees.dedup();
            callees
        })
        .collect();
    let mut order = Vec::with_capacity(callees.len());
    let mut seen = vec![false; callees.len()];
    for root in 0..callees.len() {
        if seen[root] {
            continue;
        }
        seen[root] = true;
        let mut path = vec![(root, 0)];
        while let Some((func, next)) = path.last_mut() {
            if let Some(&callee) = callees[*func].get(*next) {
                *next += 1;
                if !seen[callee] {
                    seen[callee] = true;
                    path.push((callee, 0));
                }
            } else {
                order.push(*func);
                path.pop();
            }
        }
    }
    order
}

/// The function that `inst` calls by name.
fn called(inst: &Inst) -> Option<&str> {
    match inst {
        Inst::Call {
            target: Op::Symbol(name),
            ..
        } => Some(name),
        _ => None,
    }
}

/// A function that can take the place of calls to it.
pub struct Candidate {
    func: MachineFunction,
    calls: bool,
    calls_itself: bool,
    size: usize,
}

impl Candidate {
    /// `func` if it is small enough and nothing in it depends on being a
    /// function of its own. `frame_pointer` addresses the frame.
    pub fn new(
        func: &MachineFunction,
        budget: usize,
        frame_pointer: PhysicalRegister,
    ) -> Option<Self> {
        Self::with_recursion(func, budget, frame_pointer).filter(|this| !this.calls_itself)
    }

    /// [`Self::new`], but `func` may also call itself.
    fn with_recursion(
        func: &MachineFunction,
        budget: usize,
        frame_pointer: PhysicalRegister,
    ) -> Option<Self> {
        let entry = &func.blocks.first()?.label;
        let size: usize = func
            .blocks
            .iter()
            .filter(|block| !block.is_cold)
            .map(|block| block.instructions.len())
            .sum();
        let total: usize = func.blocks.iter().map(|b| b.instructions.len()).sum();
        if size > budget
            || total > budget * 4
            || matches!(func.name.as_str(), "main" | "_start")
            || func.callee_pops_ret_bytes != 0
            || !func.eh_landing_pads.is_empty()
            || !func.vreg_vector_types.is_empty()
            || func.stack_size as i64 > MAX_FRAME_GROWTH
        {
            return None;
        }
        let mut calls = false;
        let mut calls_itself = false;
        let mut returns = false;
        for (index, block) in func.blocks.iter().enumerate() {
            if block.is_landing_pad || block.eh_landing_pad.is_some() {
                return None;
            }
            // Only the first block may expect something in a register.
            // A return says that it reads the result even if there is none.
            let before_return = block
                .instructions
                .split(|inst| matches!(inst, Inst::Return))
                .next()
                .unwrap_or_default();
            if index != 0 && !physical_reads(before_return, frame_pointer).is_empty() {
                return None;
            }
            for (at, inst) in block.instructions.iter().enumerate() {
                match inst {
                    Inst::Call { .. } => {
                        calls_itself |= called(inst) == Some(&func.name);
                        calls = true;
                    }
                    Inst::Return => returns = true,
                    // A loop to the entry would have to keep the arguments.
                    Inst::Branch { target } | Inst::BranchCc { target, .. } if target == entry => {
                        return None;
                    }
                    Inst::Push { .. } | Inst::Pop { .. } => return None,
                    // Arguments on the stack need an area of their own.
                    Inst::ParallelMove { moves } => {
                        let is_known = |place: &MoveLocation| match place {
                            MoveLocation::PhysicalRegister(reg) => *reg != frame_pointer,
                            MoveLocation::VirtualRegister(_)
                            | MoveLocation::Immediate(_)
                            | MoveLocation::FloatImmediate(_) => true,
                            MoveLocation::StackSlot { base, offset } => {
                                *base == frame_pointer && *offset < 0
                            }
                            MoveLocation::Memory { .. } => false,
                        };
                        if !moves.iter().all(|m| is_known(&m.src) && is_known(&m.dst)) {
                            return None;
                        }
                    }
                    // The copy checks the stack of the caller, which is as good.
                    inst if inst.compares_stack_limit() => {}
                    Inst::Custom { name, .. } if !matches!(name.as_str(), "fabs" | "fsqrt") => {
                        return None;
                    }
                    _ => {}
                }
                let frame = MachineRegister::Physical(frame_pointer);
                for op in operands_mut(&mut inst.clone()) {
                    match op {
                        Op::Label(_) => return None,
                        // Arguments on the stack.
                        Op::StackSlot(slot) if *slot >= 0 => return None,
                        Op::Memory { base, index, .. }
                            if matches!(base, MachineRegister::Physical(_))
                                || matches!(index, Some((MachineRegister::Physical(_), _))) =>
                        {
                            return None;
                        }
                        Op::Register(reg) if *reg == frame => {
                            let takes_address = matches!(
                                inst,
                                Inst::Move {
                                    dst: Op::Register(MachineRegister::Virtual(_)),
                                    ..
                                }
                            );
                            // Another instruction may follow, see `splice`.
                            if !takes_address || flags_are_read(&block.instructions[at + 1..]) {
                                return None;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        // A function that never returns runs once at most.
        returns.then(|| Self {
            func: func.clone(),
            calls,
            calls_itself,
            size: total,
        })
    }
}

/// Whether the flags at the start of `insts` matter.
fn flags_are_read(insts: &[Inst]) -> bool {
    for inst in insts {
        if inst.reads_flags() {
            return true;
        }
        if inst.overwrites_flags() {
            return false;
        }
    }
    false
}

/// The physical registers, other than the frame pointer, that `insts` read
/// before anything there writes them.
fn physical_reads(insts: &[Inst], frame_pointer: PhysicalRegister) -> Vec<PhysicalRegister> {
    let mut reads = Vec::new();
    let mut written = HashSet::default();
    for inst in insts {
        for reg in inst.uses() {
            if let MachineRegister::Physical(reg) = reg
                && reg != frame_pointer
                && !written.contains(&reg)
                && !reads.contains(&reg)
            {
                reads.push(reg);
            }
        }
        // What follows a call reads what the call returned.
        if matches!(inst, Inst::Call { .. } | Inst::Return) {
            break;
        }
        written.extend(inst.defs().into_iter().filter_map(|reg| match reg {
            MachineRegister::Physical(reg) => Some(reg),
            MachineRegister::Virtual(_) => None,
        }));
    }
    reads
}

fn physical_live_in(
    block: &MachineBlock,
    frame_pointer: PhysicalRegister,
) -> Vec<PhysicalRegister> {
    physical_reads(&block.instructions, frame_pointer)
}

fn physical(reg: PhysicalRegister) -> Op {
    Op::Register(MachineRegister::Physical(reg))
}

fn virtual_reg(reg: VirtualRegister) -> Op {
    Op::Register(MachineRegister::Virtual(reg))
}

/// Take out each comparison with the stack limit and the branch that uses it.
fn remove_stack_checks(insts: &mut Vec<Inst>) {
    while let Some(at) = insts.iter().position(Inst::compares_stack_limit) {
        let is_branch = |inst: &Inst| {
            matches!(
                inst,
                Inst::BranchCc {
                    cc: ConditionCode::Below,
                    ..
                }
            )
        };
        let rest = &insts[at + 1..];
        // Any other use of the flags: leave everything as it is.
        if !rest.first().is_some_and(is_branch) || flags_are_read(&rest[1..]) {
            return;
        }
        insts.drain(at..at + 2);
    }
}

/// Inline self calls once, or twice for a small branching function. Reuse
/// the original candidate so that the second round adds only one level.
pub fn inline_recursion(func: &mut MachineFunction, frame_pointer: PhysicalRegister) -> usize {
    let itself = Candidate::with_recursion(func, MAX_RECURSIVE, frame_pointer);
    let Some(mut itself) = itself.filter(|itself| itself.calls_itself) else {
        return 0;
    };
    // The check of the stack comes before each call of the function to itself:
    // where the copy goes, the stack was checked for this very frame.
    for block in &mut itself.func.blocks {
        remove_stack_checks(&mut block.instructions);
    }
    let name = func.name.clone();
    let expand_pair = itself.func.stack_size <= 128
        && itself
            .func
            .blocks
            .iter()
            .filter(|b| !b.is_cold)
            .flat_map(|b| &b.instructions)
            .filter(|inst| called(inst) == Some(name.as_str()))
            .count()
            == 2;
    let candidates = std::iter::once((name, itself)).collect();
    let first = inline(func, &candidates, frame_pointer, true);
    if expand_pair && first == 2 {
        first + inline(func, &candidates, frame_pointer, true)
    } else {
        first
    }
}

/// Replace the calls in `caller` to `candidates`. Returns how many.
pub fn inline_calls(
    caller: &mut MachineFunction,
    candidates: &HashMap<String, Candidate>,
    frame_pointer: PhysicalRegister,
) -> usize {
    inline(caller, candidates, frame_pointer, false)
}

/// `is_recursive` if the only candidate is the caller as it is.
fn inline(
    caller: &mut MachineFunction,
    candidates: &HashMap<String, Candidate>,
    frame_pointer: PhysicalRegister,
    is_recursive: bool,
) -> usize {
    let is_known = |inst: &Inst| called(inst).is_some_and(|name| candidates.contains_key(name));
    if !caller
        .blocks
        .iter()
        .any(|block| block.instructions.iter().any(is_known))
    {
        return 0;
    }
    // Results that one block leaves in a register for the next.
    let mut read_later: Vec<PhysicalRegister> = caller
        .blocks
        .iter()
        .skip(1)
        .filter(|block| !block.is_landing_pad)
        .flat_map(|block| physical_live_in(block, frame_pointer))
        .collect();
    read_later.sort_unstable_by_key(|reg| reg.0);
    read_later.dedup();
    // Calls between pushes run on a stack that a callee does not know.
    let pushes = caller
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .any(|inst| matches!(inst, Inst::Push { .. }));

    let mut splicer = Splicer {
        labels: caller.blocks.iter().map(|b| b.label.clone()).collect(),
        frame: (caller.stack_size as i64 + 15) & !15,
        frame_pointer,
        read_later,
        count: 0,
        cold: Vec::new(),
    };
    let first_frame = splicer.frame;
    let mut grown = 0;
    let mut blocks = Vec::with_capacity(caller.blocks.len());
    for mut block in std::mem::take(&mut caller.blocks) {
        let mut at = 0;
        while at < block.instructions.len() {
            let callee = called(&block.instructions[at])
                .filter(|_| !block.is_cold && !block.is_landing_pad)
                .and_then(|name| candidates.get(name))
                .filter(|callee| {
                    !(pushes && callee.calls)
                        && callee.calls_itself == is_recursive
                        && grown + callee.size <= MAX_GROWTH
                        && splicer.frame - first_frame + callee.func.stack_size as i64
                            <= MAX_FRAME_GROWTH
                });
            let Some(callee) = callee else {
                at += 1;
                continue;
            };
            grown += callee.size;
            let rest = splicer.splice(caller, &callee.func, block, at, &mut blocks);
            block = rest;
            at = 0;
        }
        blocks.push(block);
    }
    blocks.append(&mut splicer.cold);
    for (id, block) in blocks.iter_mut().enumerate() {
        block.id = id as u32;
    }
    caller.blocks = blocks;
    if splicer.count != 0 {
        caller.stack_size = splicer.frame as u64;
    }
    caller.rebuild_cfg();
    splicer.count
}

struct Splicer {
    labels: HashSet<String>,
    /// The size of the frame so far. The next callee's goes below it.
    frame: i64,
    frame_pointer: PhysicalRegister,
    /// Registers that blocks of the caller expect to hold a result.
    read_later: Vec<PhysicalRegister>,
    count: usize,
    /// Blocks that belong behind all others.
    cold: Vec<MachineBlock>,
}

impl Splicer {
    fn label(&mut self, name: &str) -> String {
        let mut label = format!("{name}_in{}", self.count);
        while !self.labels.insert(label.clone()) {
            label.push('_');
        }
        label
    }

    /// Put the body of `callee` in the place of the call at `at` in `block`.
    /// Everything up to the return goes to `blocks`; the code after the call is
    /// returned.
    fn splice(
        &mut self,
        caller: &mut MachineFunction,
        callee: &MachineFunction,
        mut block: MachineBlock,
        at: usize,
        blocks: &mut Vec<MachineBlock>,
    ) -> MachineBlock {
        self.count += 1;
        let mut rest = MachineBlock::new(0, self.label(&block.label));
        rest.instructions = block.instructions.split_off(at + 1);
        block.instructions.pop();
        rest.eh_landing_pad = block.eh_landing_pad.clone();

        let mut results = physical_reads(&rest.instructions, self.frame_pointer);
        for reg in &self.read_later {
            let is_replaced = rest.instructions.iter().any(|inst| {
                matches!(inst, Inst::Call { .. })
                    || inst.defs().contains(&MachineRegister::Physical(*reg))
            });
            if !is_replaced {
                results.retain(|result| result != reg);
                results.push(*reg);
            }
        }
        let results: Vec<(PhysicalRegister, VirtualRegister)> = results
            .into_iter()
            .map(|reg| {
                let value = match reg.class() {
                    RegisterClass::Float => caller.alloc_fp_vreg(),
                    _ => caller.alloc_vreg(),
                };
                (reg, value)
            })
            .collect();
        for (reg, value) in &results {
            let stays = self.read_later.contains(reg);
            take_result(caller, &mut rest.instructions, *reg, *value, stays);
        }

        let labels: HashMap<&str, String> = callee.blocks[1..]
            .iter()
            .map(|b| (b.label.as_str(), self.label(&b.label)))
            .collect();
        let mut renames = HashMap::default();
        let mut falls_into_next = true;
        for (index, source) in callee.blocks.iter().enumerate() {
            let mut body = Vec::with_capacity(source.instructions.len() + results.len());
            for (at, inst) in source.instructions.iter().enumerate() {
                if matches!(inst, Inst::Return) {
                    for (reg, value) in &results {
                        give_result(caller, &mut body, *reg, *value);
                    }
                    body.push(Inst::Branch {
                        target: rest.label.clone(),
                    });
                    break;
                }
                let mut inst = inst.clone();
                self.rename(caller, callee, &mut renames, &mut inst);
                match &mut inst {
                    Inst::Branch { target } | Inst::BranchCc { target, .. } => {
                        *target = labels[target.as_str()].clone();
                    }
                    Inst::Sub {
                        dst,
                        src: Op::Immediate(offset),
                    } if at > 0
                        && self.takes_frame_address(&source.instructions[at - 1])
                        && body.last().and_then(written) == Some(&*dst) =>
                    {
                        *offset += self.frame;
                    }
                    _ => {}
                }
                // The address of the callee's frame.
                let adjusted = matches!(
                    (written(&source.instructions[at]), source.instructions.get(at + 1)),
                    (Some(address), Some(Inst::Sub { dst, src: Op::Immediate(_) })) if address == dst
                );
                if self.takes_frame_address(&inst) && !adjusted {
                    caller.frame_address_taken = true;
                    let address = written(&inst).cloned();
                    body.push(inst);
                    body.extend(address.map(|dst| Inst::Sub {
                        dst,
                        src: Op::Immediate(self.frame),
                    }));
                } else {
                    caller.frame_address_taken |= self.takes_frame_address(&inst);
                    body.push(inst);
                }
            }

            let ends = matches!(body.last(), Some(Inst::Branch { .. }));
            if index == 0 {
                connect_arguments(caller, &mut block.instructions, &mut body);
                block.instructions.append(&mut body);
            } else {
                let mut copy = MachineBlock::new(0, labels[source.label.as_str()].clone());
                copy.instructions = body;
                copy.eh_landing_pad = block.eh_landing_pad.clone();
                copy.is_cold = source.is_cold;
                if copy.is_cold && ends && !falls_into_next {
                    self.cold.push(copy);
                    continue;
                }
                blocks.push(copy);
            }
            falls_into_next = !ends;
            if index == 0 {
                blocks.push(std::mem::replace(&mut block, {
                    let mut pad = MachineBlock::new(0, "");
                    pad.eh_landing_pad = rest.eh_landing_pad.clone();
                    pad
                }));
            }
        }

        let slots = callee.scalar_slots.iter();
        caller
            .scalar_slots
            .extend(slots.map(|slot| (i64::from(*slot) - self.frame) as i32));
        self.frame += (callee.stack_size as i64 + 15) & !15;
        rest
    }

    fn takes_frame_address(&self, inst: &Inst) -> bool {
        matches!(inst, Inst::Move { src, .. } if *src == physical(self.frame_pointer))
    }

    /// Give the registers and frame slots of `inst` their names in the caller.
    fn rename(
        &self,
        caller: &mut MachineFunction,
        callee: &MachineFunction,
        renames: &mut HashMap<VirtualRegister, VirtualRegister>,
        inst: &mut Inst,
    ) {
        let mut rename = |reg: &mut MachineRegister| {
            if let MachineRegister::Virtual(old) = reg {
                let new = *renames.entry(*old).or_insert_with(|| {
                    let new = caller.alloc_vreg_with_class(callee.vreg_class(*old));
                    match callee.vreg_widths.get(old) {
                        Some(width) => caller.set_vreg_width(new, *width),
                        None => {
                            caller.vreg_widths.remove(&new);
                        }
                    }
                    new
                });
                *reg = MachineRegister::Virtual(new);
            }
        };
        if let Inst::ParallelMove { moves } = inst {
            for place in moves.iter_mut().flat_map(|m| [&mut m.src, &mut m.dst]) {
                match place {
                    MoveLocation::VirtualRegister(old) => {
                        let mut reg = MachineRegister::Virtual(*old);
                        rename(&mut reg);
                        if let MachineRegister::Virtual(new) = reg {
                            *old = new;
                        }
                    }
                    MoveLocation::StackSlot { offset, .. } => {
                        *offset = (i64::from(*offset) - self.frame) as i32;
                    }
                    _ => {}
                }
            }
        }
        for op in operands_mut(inst) {
            match op {
                Op::Register(reg) => rename(reg),
                Op::Memory { base, index, .. } => {
                    rename(base);
                    if let Some((index, _)) = index {
                        rename(index);
                    }
                }
                Op::StackSlot(slot) => *slot = (i64::from(*slot) - self.frame) as i32,
                _ => {}
            }
        }
    }
}

/// The destination of a plain move.
fn written(inst: &Inst) -> Option<&Op> {
    match inst {
        Inst::Move { dst, .. } => Some(dst),
        _ => None,
    }
}

fn is_whole_word(func: &MachineFunction, op: &Op, class: RegisterClass) -> bool {
    match op {
        Op::Register(MachineRegister::Virtual(reg)) => {
            func.vreg_class(*reg) == class
                && func.vreg_widths.get(reg).is_none_or(|width| *width == 8)
        }
        _ => false,
    }
}

/// Let `body`, the start of a callee, read its arguments from where the caller
/// has them, if `before` ends with the moves to the argument registers and the
/// callee just moves them on.
fn connect_arguments(func: &MachineFunction, before: &mut Vec<Inst>, body: &mut [Inst]) {
    let Some(Inst::ParallelMove { moves }) = before.last() else {
        return;
    };
    let mut arguments = HashMap::default();
    for m in moves {
        let MoveLocation::PhysicalRegister(reg) = m.dst else {
            return;
        };
        let source = match m.src {
            MoveLocation::VirtualRegister(value)
                if m.size == 8 && is_whole_word(func, &virtual_reg(value), reg.class()) =>
            {
                virtual_reg(value)
            }
            MoveLocation::Immediate(value) if reg.class() == RegisterClass::Gpr => {
                Op::Immediate(value)
            }
            _ => return,
        };
        arguments.insert(reg, source);
    }
    let mut written = HashSet::default();
    let mut moved = Vec::new();
    for (at, inst) in body.iter().enumerate() {
        for reg in inst.uses() {
            let MachineRegister::Physical(reg) = reg else {
                continue;
            };
            let Some(source) = arguments.get(&reg).filter(|_| !written.contains(&reg)) else {
                continue;
            };
            match inst {
                Inst::Move { dst, src }
                    if *src == physical(reg) && is_whole_word(func, dst, reg.class()) =>
                {
                    moved.push((at, source.clone()));
                }
                _ => return,
            }
        }
        if matches!(inst, Inst::Call { .. }) {
            break;
        }
        written.extend(inst.defs().into_iter().filter_map(|reg| match reg {
            MachineRegister::Physical(reg) => Some(reg),
            MachineRegister::Virtual(_) => None,
        }));
    }
    for (at, source) in moved {
        if let Inst::Move { src, .. } = &mut body[at] {
            *src = source;
        }
    }
    before.pop();
}

/// Make `insts`, the code after a call, read the result `reg` from `value`. The
/// register itself holds it as well if a later block reads it there (`stays`).
fn take_result(
    func: &MachineFunction,
    insts: &mut Vec<Inst>,
    reg: PhysicalRegister,
    value: VirtualRegister,
    stays: bool,
) {
    let source = physical(reg);
    let reads = |inst: &Inst| inst.uses().contains(&MachineRegister::Physical(reg));
    if !stays
        && let Some(first) = insts.iter().position(reads)
        && !insts[first + 1..].iter().any(reads)
        && let Inst::Move { dst, src } = &mut insts[first]
        && *src == source
        && is_whole_word(func, dst, reg.class())
    {
        *src = virtual_reg(value);
        return;
    }
    insts.insert(
        0,
        Inst::Move {
            dst: source,
            src: virtual_reg(value),
        },
    );
}

/// Add to `body`, which returns, that the result `reg` goes to `value`.
fn give_result(
    func: &MachineFunction,
    body: &mut Vec<Inst>,
    reg: PhysicalRegister,
    value: VirtualRegister,
) {
    let result = physical(reg);
    if let Some(Inst::Move { dst, src }) = body.last_mut()
        && *dst == result
        && is_whole_word(func, src, reg.class())
    {
        *dst = virtual_reg(value);
        return;
    }
    body.push(Inst::Move {
        dst: virtual_reg(value),
        src: result,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::{COMPARE_STACK_LIMIT, MoveOperation};

    const FRAME: PhysicalRegister = PhysicalRegister(5);

    fn v(reg: u32) -> Op {
        virtual_reg(VirtualRegister(reg))
    }

    fn mov(dst: Op, src: Op) -> Inst {
        Inst::Move { dst, src }
    }

    fn call(name: &str) -> Inst {
        Inst::Call {
            target: Op::Symbol(name.to_string()),
            num_args: 1,
        }
    }

    fn function(name: &str, vregs: u32, blocks: Vec<(&str, Vec<Inst>)>) -> MachineFunction {
        let mut func = MachineFunction::new(name);
        func.blocks = blocks
            .into_iter()
            .enumerate()
            .map(|(id, (label, instructions))| {
                let mut block = MachineBlock::new(id as u32, label);
                block.instructions = instructions;
                block
            })
            .collect();
        for _ in 0..vregs {
            func.alloc_vreg();
        }
        func
    }

    /// `if (x == 0) { return 1; } return x;` with a word in its frame.
    fn choose() -> MachineFunction {
        let mut func = function(
            "choose",
            1,
            vec![
                (
                    "entry",
                    vec![
                        mov(v(0), Op::phys(7)),
                        mov(Op::StackSlot(-8), v(0)),
                        Inst::Compare {
                            lhs: v(0),
                            rhs: Op::Immediate(0),
                        },
                        Inst::BranchCc {
                            cc: ConditionCode::NotEqual,
                            target: "other".into(),
                        },
                    ],
                ),
                (
                    "zero",
                    vec![mov(Op::phys(0), Op::Immediate(1)), Inst::Return],
                ),
                ("other", vec![mov(Op::phys(0), v(0)), Inst::Return]),
            ],
        );
        func.stack_size = 8;
        func
    }

    fn calling(name: &str) -> MachineFunction {
        let mut func = function(
            "caller",
            2,
            vec![(
                "entry",
                vec![
                    Inst::ParallelMove {
                        moves: vec![MoveOperation::new(
                            MoveLocation::phys(7),
                            MoveLocation::virt(0),
                            8,
                        )],
                    },
                    call(name),
                    mov(v(1), Op::phys(0)),
                    mov(Op::phys(0), v(1)),
                    Inst::Return,
                ],
            )],
        );
        func.stack_size = 24;
        func
    }

    fn inlined(callee: &MachineFunction, caller: &mut MachineFunction) -> usize {
        let candidates = Candidate::new(callee, 80, FRAME)
            .map(|candidate| (callee.name.clone(), candidate))
            .into_iter()
            .collect();
        inline_calls(caller, &candidates, FRAME)
    }

    #[test]
    fn a_callee_with_branches_and_two_returns_is_inlined() {
        let mut caller = calling("choose");
        assert_eq!(inlined(&choose(), &mut caller), 1);
        crate::opt::MachineIRVerifier::verify(&caller).unwrap();
        let insts: Vec<&Inst> = caller.blocks.iter().flat_map(|b| &b.instructions).collect();
        assert!(
            !insts
                .iter()
                .any(|i| matches!(i, Inst::Call { .. } | Inst::ParallelMove { .. }))
        );
        // The argument is read where the caller has it, below the caller's frame.
        assert!(insts.contains(&&mov(v(3), v(0))), "{insts:?}");
        assert!(insts.contains(&&mov(Op::StackSlot(-40), v(3))), "{insts:?}");
        assert_eq!(caller.stack_size, 48);
        // Both returns reach the code after the call, with the result in one
        // register.
        let rest = caller.blocks.last().unwrap();
        assert_eq!(rest.predecessors.len(), 2);
        assert_eq!(rest.instructions[0], mov(v(1), v(2)));
        assert_eq!(
            insts.iter().filter(|i| matches!(i, Inst::Return)).count(),
            1
        );
    }

    #[test]
    fn code_after_a_call_that_reads_a_result_later_still_finds_it() {
        let mut caller = calling("choose");
        let tail = caller.blocks[0].instructions.split_off(2);
        let mut next = MachineBlock::new(1, "next");
        next.instructions = tail;
        caller.blocks.push(next);
        assert_eq!(inlined(&choose(), &mut caller), 1);
        let next = caller
            .blocks
            .iter()
            .position(|b| b.label == "next")
            .unwrap();
        assert_eq!(
            caller.blocks[next - 1].instructions,
            [mov(Op::phys(0), v(2))]
        );
    }

    #[test]
    fn calls_in_a_callee_keep_the_landing_pad_of_the_caller() {
        let callee = function(
            "callee",
            0,
            vec![("entry", vec![call("throws"), Inst::Return])],
        );
        let mut caller = calling("callee");
        caller.blocks[0].eh_landing_pad = Some("pad".into());
        assert_eq!(inlined(&callee, &mut caller), 1);
        let with_call = |b: &&MachineBlock| b.instructions.contains(&call("throws"));
        let block = caller.blocks.iter().find(with_call).unwrap();
        assert_eq!(block.eh_landing_pad.as_deref(), Some("pad"));
    }

    #[test]
    fn an_address_in_the_frame_of_the_callee_moves_with_it() {
        for after in [
            vec![Inst::Sub {
                dst: v(0),
                src: Op::Immediate(16),
            }],
            vec![],
        ] {
            let offset = 32 + 16 * after.len() as i64;
            let mut body = vec![mov(v(0), physical(FRAME))];
            body.extend(after);
            body.extend([mov(Op::phys(0), v(0)), Inst::Return]);
            let mut callee = function("callee", 1, vec![("entry", body)]);
            callee.stack_size = 16;
            let mut caller = calling("callee");
            assert_eq!(inlined(&callee, &mut caller), 1);
            assert!(caller.frame_address_taken);
            let insts = &caller.blocks[0].instructions;
            let at = insts
                .iter()
                .position(|i| *i == mov(v(3), physical(FRAME)))
                .unwrap();
            assert_eq!(
                insts[at + 1],
                Inst::Sub {
                    dst: v(3),
                    src: Op::Immediate(offset)
                }
            );
        }
    }

    #[test]
    fn the_copy_of_a_function_in_itself_does_not_check_the_stack() {
        let mut func = choose();
        let target = func.blocks[1].label.clone();
        let check = [
            Inst::Custom {
                name: COMPARE_STACK_LIMIT.to_string(),
                operands: vec![Op::Symbol("limit".to_string())],
            },
            Inst::BranchCc {
                cc: ConditionCode::Below,
                target,
            },
            Inst::Branch {
                target: "checked".to_string(),
            },
        ];
        let rest = std::mem::replace(&mut func.blocks[2].instructions, check.to_vec());
        func.create_block("checked");
        let checked = func.blocks.last_mut().unwrap();
        checked.instructions = std::iter::once(call("choose")).chain(rest).collect();
        assert_eq!(inline_recursion(&mut func, FRAME), 1);
        crate::opt::MachineIRVerifier::verify(&func).unwrap();
        let insts = func.blocks.iter().flat_map(|block| &block.instructions);
        assert_eq!(insts.filter(|i| i.compares_stack_limit()).count(), 1);
    }

    #[test]
    fn small_branching_recursion_has_bounded_expansion() {
        let mut func = choose();
        func.blocks[2]
            .instructions
            .splice(0..0, [call("choose"), call("choose")]);
        assert_eq!(inline_recursion(&mut func, FRAME), 6);
        crate::opt::MachineIRVerifier::verify(&func).unwrap();
        let calls = func
            .blocks
            .iter()
            .flat_map(|b| &b.instructions)
            .filter(|inst| called(inst) == Some("choose"))
            .count();
        assert_eq!(calls, 8);
    }

    #[test]
    fn a_function_gets_one_copy_of_itself() {
        let mut func = choose();
        func.blocks[2].instructions.insert(0, call("choose"));
        let calls = |func: &MachineFunction| {
            let insts = func.blocks.iter().flat_map(|block| &block.instructions);
            insts.filter(|inst| called(inst) == Some("choose")).count()
        };
        assert_eq!(inline_recursion(&mut func, FRAME), 1);
        crate::opt::MachineIRVerifier::verify(&func).unwrap();
        // The call in the copy is still there.
        assert_eq!(calls(&func), 1);
        assert_eq!(inline_recursion(&mut choose(), FRAME), 0);
    }

    #[test]
    fn functions_that_need_their_own_frame_or_call_themselves_are_kept() {
        let kept = |change: &dyn Fn(&mut MachineFunction)| {
            let mut callee = choose();
            change(&mut callee);
            Candidate::new(&callee, 80, FRAME).is_none()
        };
        assert!(!kept(&|_| {}));
        assert!(kept(&|f| f.blocks[2]
            .instructions
            .insert(0, call("choose"))));
        assert!(kept(&|f| f.blocks[0].instructions.insert(
            0,
            mov(
                v(0),
                Op::Memory {
                    base: MachineRegister::Physical(FRAME),
                    offset: 16,
                    index: None,
                }
            )
        )));
        assert!(kept(&|f| f.blocks[2].instructions[1] = Inst::Branch {
            target: "entry".into()
        }));
        assert!(kept(&|f| f.blocks[1]
            .instructions
            .insert(0, mov(v(0), Op::phys(7)))));
        assert!(kept(&|f| {
            f.eh_landing_pads
                .insert("other".into(), crate::machine_ir::MachineEhKind::Cleanup);
        }));
        assert!(kept(&|f| f.blocks[1]
            .instructions
            .insert(0, Inst::Push { src: v(0) })));
    }

    #[test]
    fn callees_come_before_their_callers() {
        let mut module = NativeModule::new("m");
        for (name, callee) in [("a", "b"), ("b", "c"), ("c", "b"), ("d", "a")] {
            let body = vec![("entry", vec![call(callee), Inst::Return])];
            module.add_function(function(name, 0, body));
        }
        assert_eq!(bottom_up_order(&module), [2, 1, 0, 3]);
    }
}
