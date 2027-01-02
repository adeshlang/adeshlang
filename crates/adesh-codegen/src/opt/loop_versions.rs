//! A copy of a loop for the case that nothing unusual happens.
//!
//! The rare paths of a loop call the runtime and then go on with the usual
//! path, where nothing that was known before the call holds any more. Here
//! they go on in a second copy of the usual path instead. The first copy is
//! then only entered from before the loop, and what one round checks need not
//! be checked again.
//!
//! In front of the first copy goes a question that decides all checks of an
//! index at once: whether the last index is within the array. If not, the
//! second copy runs, which still has every check, so an error is raised at the
//! same access as before.
//!
//! What is asked is a guess. Whether checks can go is decided by the range
//! analysis alone; if it does not remove any, the loop stays as it was.

use super::array_headers::{ArrayHeaderPass, may_call};
use super::ranges::{Facts, RangePass, Root, State, analyze, walk};
use crate::error::CodegenError;
use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    ConditionCode, MachineBlock, MachineFunction, MachineInstruction, MachineOperand,
    MachineRegister, PhysicalRegister, VirtualRegister,
};
use crate::opt::branch_opt::BranchOptimizationPass;
use crate::opt::dominance::DominatorTree;
use crate::opt::loop_analysis::LoopInfo;
use crate::opt::pass::MachinePass;
use std::collections::BTreeSet;

type Inst = MachineInstruction;
type Op = MachineOperand;
type Reg = VirtualRegister;

/// The most instructions to copy for one loop.
const MAX_LOOP: usize = 160;
/// The most instructions a function may have for its loops to be copied.
const MAX_FUNCTION: usize = 6000;
/// The most questions in front of one loop.
const MAX_GUARDS: usize = 8;
/// The most instructions of a loop condition to copy to the end of the loop.
const MAX_CONDITION: usize = 6;

fn register(reg: Reg) -> Op {
    Op::Register(MachineRegister::Virtual(reg))
}

fn virtual_register(op: &Op) -> Option<Reg> {
    match op {
        Op::Register(MachineRegister::Virtual(reg)) => Some(*reg),
        _ => None,
    }
}

fn target_mut(inst: &mut Inst) -> Option<&mut String> {
    match inst {
        Inst::Branch { target } | Inst::BranchCc { target, .. } => Some(target),
        _ => None,
    }
}

fn redirect(block: &mut MachineBlock, change: impl Fn(&str) -> Option<String>) {
    for target in block.instructions.iter_mut().filter_map(target_mut) {
        if let Some(new) = change(target) {
            *target = new;
        }
    }
}

fn number_blocks(func: &mut MachineFunction) {
    for (id, block) in func.blocks.iter_mut().enumerate() {
        block.id = id as u32;
    }
    func.rebuild_cfg();
}

/// A question in front of a loop.
#[derive(Clone, PartialEq, Debug)]
enum Guard {
    /// `value + extra <= length`
    Fits { value: Op, extra: i64, header: Reg },
    /// `reg >= least`
    AtLeast { reg: Reg, least: i64 },
}

/// A loop without other loops in it, by the positions of its blocks.
struct Innermost {
    header: usize,
    /// The blocks of the usual path.
    usual: BTreeSet<usize>,
    /// All of its blocks.
    blocks: BTreeSet<usize>,
}

/// The register that counts the rounds of a loop.
struct Counter {
    reg: Reg,
    /// In every round, the counter is below this, which does not change.
    limit: Op,
    step: i64,
    /// Where it changes: right before the next round.
    change: (usize, usize),
    /// Whether an overflow check follows.
    is_checked: bool,
    /// Registers that change in the loop.
    changing: HashSet<Reg>,
    /// Registers that have their value before the loop.
    ready: HashSet<Reg>,
}

/// The check of an index that is linear in the counter.
struct Index {
    reg: Reg,
    length: Op,
    /// Where the comparison is. The branch follows.
    block: usize,
    at: usize,
    /// The instructions that calculate it in each round, in order.
    steps: Vec<(usize, usize)>,
    /// How much it grows with the counter, if that is a constant.
    growth: Option<i64>,
    multiplies: bool,
}

impl Index {
    fn calculation(&self, func: &MachineFunction) -> Vec<Inst> {
        let steps = self.steps.iter();
        steps
            .map(|(block, at)| func.blocks[*block].instructions[*at].clone())
            .collect()
    }
}

/// The two operands of an instruction that keeps a sum linear.
fn linear_operands(inst: &Inst) -> Option<(Reg, &Op)> {
    let (Inst::Move { dst, src }
    | Inst::Add { dst, src }
    | Inst::Sub { dst, src }
    | Inst::Mul { dst, src }) = inst
    else {
        return None;
    };
    let is_plain = matches!(src, Op::Immediate(_)) || virtual_register(src).is_some();
    virtual_register(dst)
        .filter(|_| is_plain)
        .map(|dst| (dst, src))
}

/// `inst` with new registers for its results. `names` has those of earlier
/// ones. Also whether it can overflow.
fn evaluate(func: &mut MachineFunction, inst: Inst, names: &mut HashMap<Reg, Op>) -> (Inst, bool) {
    let mut inst = inst;
    let is_move = matches!(inst, Inst::Move { .. });
    let (Inst::Move { dst, src }
    | Inst::Add { dst, src }
    | Inst::Sub { dst, src }
    | Inst::Mul { dst, src }) = &mut inst
    else {
        unreachable!("only linear instructions are collected");
    };
    if let Some(name) = virtual_register(src).and_then(|reg| names.get(&reg)) {
        *src = name.clone();
    }
    let reg = virtual_register(dst).expect("checked when collected");
    // Later instructions change the copy that the first one made.
    if is_move {
        names.insert(reg, register(func.alloc_vreg()));
    }
    *dst = names[&reg].clone();
    (inst, !is_move)
}

impl Counter {
    fn find(func: &MachineFunction, dom: &DominatorTree, this: &Innermost) -> Option<Self> {
        let mut changes: HashMap<Reg, Vec<(usize, usize)>> = HashMap::default();
        let mut ready = HashSet::default();
        let start = &func.blocks[this.header];
        for (index, block) in func.blocks.iter().enumerate() {
            for (at, inst) in block.instructions.iter().enumerate() {
                for reg in inst.clobbered_vregs() {
                    if this.blocks.contains(&index) {
                        changes.entry(reg).or_default().push((index, at));
                    } else if dom.dominates(block.id, start.id) {
                        ready.insert(reg);
                    }
                }
            }
        }
        // The loop starts with `if (!(counter < limit)) leave`.
        let [
            Inst::Compare { lhs, rhs: limit },
            Inst::BranchCc { cc, target },
            Inst::Branch { target: next },
        ] = &start.instructions[..]
        else {
            return None;
        };
        let within = |label: &String| this.blocks.iter().any(|i| func.blocks[*i].label == *label);
        let leaves = match cc {
            ConditionCode::GreaterOrEqual => !within(target) && within(next),
            ConditionCode::LessThan => within(target) && !within(next),
            _ => false,
        };
        let reg = virtual_register(lhs)?;
        let is_fixed = match limit {
            Op::Immediate(_) => true,
            _ => virtual_register(limit)
                .is_some_and(|limit| ready.contains(&limit) && !changes.contains_key(&limit)),
        };
        let &[change @ (block, at)] = changes.get(&reg)?.as_slice() else {
            return None;
        };
        let insts = &func.blocks[block].instructions;
        let Inst::Add {
            src: Op::Immediate(step @ 1..),
            ..
        } = &insts[at]
        else {
            return None;
        };
        // Only its overflow check may follow.
        let is_checked = matches!(
            insts.get(at + 1),
            Some(Inst::BranchCc { cc: ConditionCode::Overflow, target }) if !within(target)
        );
        let is_last = at + 2 + usize::from(is_checked) == insts.len()
            && matches!(insts.last(), Some(Inst::Branch { target }) if *target == start.label);
        (leaves && is_fixed && is_last && ready.contains(&reg)).then(|| Self {
            reg,
            limit: limit.clone(),
            step: *step,
            change,
            is_checked,
            changing: changes.into_keys().collect(),
            ready,
        })
    }

    /// The index that the check at this place is about.
    fn index(
        &self,
        func: &MachineFunction,
        this: &Innermost,
        facts: &Facts,
        block: usize,
        at: usize,
    ) -> Option<Index> {
        let insts = &func.blocks[block].instructions;
        let (
            Inst::Compare { lhs, rhs },
            Some(Inst::BranchCc {
                cc: ConditionCode::AboveOrEqual,
                target,
            }),
        ) = (&insts[at], insts.get(at + 1))
        else {
            return None;
        };
        let is_fixed = |reg: &Reg| self.ready.contains(reg) && !self.changing.contains(reg);
        let leaves = !this.blocks.iter().any(|i| func.blocks[*i].label == *target);
        // Nothing else may read the flags of the comparison.
        let is_last = matches!(insts.get(at + 2), Some(Inst::Branch { .. }));
        let reg = virtual_register(lhs)?;
        if !leaves || !is_last || !is_fixed(&facts.length(rhs)?) {
            return None;
        }

        // Go back from the check to where everything it needs is known.
        let mut needed = HashSet::from_iter([reg]);
        let mut steps = Vec::new();
        let (mut from, mut end) = (block, at);
        loop {
            let is_known = |reg: &Reg| *reg == self.reg || is_fixed(reg);
            needed.retain(|reg| !is_known(reg));
            if needed.is_empty() {
                break;
            }
            for place in (0..end).rev() {
                let inst = &func.blocks[from].instructions[place];
                let changed = inst.clobbered_vregs();
                if !changed.iter().any(|reg| needed.contains(reg)) {
                    continue;
                }
                let (dst, src) = linear_operands(inst)?;
                steps.push((from, place));
                if matches!(inst, Inst::Move { .. }) {
                    needed.remove(&dst);
                }
                needed.extend(virtual_register(src).filter(|reg| !is_known(reg)));
            }
            if needed.is_empty() {
                break;
            }
            let [before] = func.blocks[from].predecessors[..] else {
                return None;
            };
            let before = func.blocks.iter().position(|b| b.id == before)?;
            if !this.usual.contains(&before) || from == this.header {
                return None;
            }
            (from, end) = (before, func.blocks[before].instructions.len());
        }
        steps.reverse();

        // How the parts grow: `Some(0)` if they do not, `None` if by an amount
        // that is not a constant.
        let mut growths: HashMap<Reg, Option<i64>> = HashMap::from_iter([(self.reg, Some(1))]);
        let mut multiplies = false;
        for (block, at) in &steps {
            let inst = &func.blocks[*block].instructions[*at];
            let (dst, src) = linear_operands(inst)?;
            let growth = |reg: Reg| growths.get(&reg).copied().unwrap_or(Some(0));
            let other = virtual_register(src).map_or(Some(0), growth);
            let own = growth(dst);
            let new = match inst {
                Inst::Move { .. } => other,
                Inst::Add { .. } => own.zip(other).and_then(|(a, b)| a.checked_add(b)),
                Inst::Sub { .. } => own.zip(other).and_then(|(a, b)| a.checked_sub(b)),
                _ => {
                    multiplies = true;
                    match (own, other, src) {
                        (Some(own), Some(0), Op::Immediate(by)) => own.checked_mul(*by),
                        (Some(0), Some(0), _) => Some(0),
                        // Linear in the counter only if one side is fixed.
                        (_, Some(0), _) | (Some(0), _, _) => None,
                        _ => return None,
                    }
                }
            };
            growths.insert(dst, new);
        }
        Some(Index {
            reg,
            length: rhs.clone(),
            block,
            at,
            growth: growths.get(&reg).copied().unwrap_or(Some(0)),
            steps,
            multiplies,
        })
    }
}

/// Only for x86-64, like the range analysis.
pub struct LoopVersionPass {
    frame_pointer: PhysicalRegister,
}

impl LoopVersionPass {
    pub fn new(frame_pointer: PhysicalRegister) -> Self {
        Self { frame_pointer }
    }

    /// The innermost loops, inside out, that may be copied.
    fn loops(func: &MachineFunction, dom: &DominatorTree) -> Vec<Innermost> {
        let info = LoopInfo::analyze(func, dom);
        let positions: HashMap<u32, usize> = func
            .blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.id, i))
            .collect();
        let mut found = Vec::new();
        for this in info.loops.values() {
            let has_inner = info.loops.values().any(|other| {
                other.header_id != this.header_id && this.block_ids.contains(&other.header_id)
            });
            let header = positions[&this.header_id];
            let blocks: BTreeSet<usize> = this.block_ids.iter().map(|id| positions[id]).collect();
            let usual: BTreeSet<usize> = blocks
                .iter()
                .copied()
                .filter(|index| !func.blocks[*index].is_cold)
                .collect();
            let size: usize = usual
                .iter()
                .map(|i| func.blocks[*i].instructions.len())
                .sum();
            let is_plain = usual.iter().all(|index| {
                let block = &func.blocks[*index];
                !block.is_landing_pad
                    && block.eh_landing_pad.is_none()
                    && !block.instructions.iter().any(may_call)
            });
            if !has_inner && header != 0 && usual.contains(&header) && is_plain && size <= MAX_LOOP
            {
                found.push(Innermost {
                    header,
                    usual,
                    blocks,
                });
            }
        }
        found.sort_by_key(|found| found.header);
        found
    }

    /// Questions that would make checks of the usual path unnecessary.
    fn guards(
        &self,
        func: &MachineFunction,
        dom: &DominatorTree,
        within: &Innermost,
    ) -> Vec<Guard> {
        let facts = Facts::new(func, self.frame_pointer);
        let Some(starts) = analyze(func, &facts) else {
            return Vec::new();
        };
        let mut changed: HashSet<Reg> = HashSet::default();
        let mut defined: HashMap<Reg, Vec<usize>> = HashMap::default();
        for (index, block) in func.blocks.iter().enumerate() {
            for reg in block.instructions.iter().flat_map(Inst::clobbered_vregs) {
                defined.entry(reg).or_default().push(index);
                if within.usual.contains(&index) {
                    changed.insert(reg);
                }
            }
        }
        let start = func.blocks[within.header].id;
        // Whether the register has its value on every way to the loop.
        let is_ready = |reg: &Reg| {
            !changed.contains(reg)
                && defined.get(reg).is_some_and(|defs| {
                    let before = |index: &usize| {
                        !within.blocks.contains(index)
                            && dom.dominates(func.blocks[*index].id, start)
                    };
                    defs.iter().any(before)
                })
        };

        // `counter < limit` holds in the loop.
        let mut limits: Vec<(Root, i64, Op)> = Vec::new();
        // An index, with the header whose length it is compared with.
        let mut checks: Vec<(Root, i64, Reg)> = Vec::new();
        let sum_of = |state: &State, op: &Op| match op {
            Op::Immediate(value) => Some((Root::Constant, *value)),
            _ => virtual_register(op).map(|reg| state.sum(reg)),
        };
        walk(func, &facts, &starts, |block, at, state| {
            if !within.usual.contains(&block) {
                return;
            }
            let insts = &func.blocks[block].instructions;
            let (Inst::Compare { lhs, rhs }, Some(Inst::BranchCc { cc, .. })) =
                (&insts[at], insts.get(at + 1))
            else {
                return;
            };
            if let Some(header) = facts.length(rhs) {
                let header = state.header(header);
                if *cc == ConditionCode::AboveOrEqual
                    && let Some((root, k)) = sum_of(state, lhs)
                    && is_ready(&header)
                {
                    checks.push((root, k, header));
                }
            } else if block == within.header
                && matches!(cc, ConditionCode::GreaterOrEqual | ConditionCode::LessThan)
                && let Some((root @ Root::Register(_), k)) = sum_of(state, lhs)
            {
                let is_fixed = match rhs {
                    Op::Immediate(_) => true,
                    _ => virtual_register(rhs).is_some_and(|reg| is_ready(&reg)),
                };
                if is_fixed {
                    limits.push((root, k, rhs.clone()));
                }
            }
        });

        let mut guards: Vec<Guard> = Vec::new();
        let mut add = |guard: Guard| {
            if !guards.contains(&guard) {
                guards.push(guard);
            }
        };
        for (root, k, header) in checks {
            let fits = match root {
                Root::Constant => k.checked_add(1).map(|extra| Guard::Fits {
                    value: Op::Immediate(0),
                    extra,
                    header,
                }),
                Root::Register(reg) if is_ready(&reg) => {
                    add(Guard::AtLeast {
                        reg,
                        least: k.saturating_neg(),
                    });
                    k.checked_add(1).map(|extra| Guard::Fits {
                        value: register(reg),
                        extra,
                        header,
                    })
                }
                Root::Register(reg) => {
                    let limit = limits.iter().find(|(counter, ..)| *counter == root);
                    limit.and_then(|(_, by, limit)| {
                        let extra = k.checked_sub(*by)?;
                        add(Guard::AtLeast {
                            reg,
                            least: k.saturating_neg(),
                        });
                        Some(Guard::Fits {
                            value: limit.clone(),
                            extra,
                            header,
                        })
                    })
                }
            };
            if let Some(fits) = fits {
                add(fits);
            }
        }
        guards.truncate(MAX_GUARDS);
        guards
    }

    /// Copy the usual path of the loop, with `guards` in front of the first.
    ///
    /// The result names the start of the second copy, and a block in front of
    /// both that seems to lead to either. [`Self::check_ends`] adds more ways
    /// into the second copy, so until then nothing may be concluded from how
    /// it is reached. [`Self::close`] ends that.
    fn copy(func: &mut MachineFunction, within: &Innermost, guards: &[Guard]) -> [String; 2] {
        let taken: HashSet<String> = func.blocks.iter().map(|b| b.label.clone()).collect();
        let mut number = 0;
        let suffix = loop {
            let suffix = format!("_general{number}");
            let is_free = |label: &String| !label.ends_with(&suffix);
            if taken.iter().all(is_free) {
                break suffix;
            }
            number += 1;
        };
        let usual: HashSet<String> = within
            .usual
            .iter()
            .map(|index| func.blocks[*index].label.clone())
            .collect();
        let second = |label: &str| usual.contains(label).then(|| format!("{label}{suffix}"));

        let mut copies = Vec::new();
        for index in &within.usual {
            let mut block = func.blocks[*index].clone();
            block.label.push_str(&suffix);
            redirect(&mut block, second);
            copies.push(block);
        }
        let header = func.blocks[within.header].label.clone();
        let before = format!("{header}_before{suffix}");
        for (index, block) in func.blocks.iter_mut().enumerate() {
            if within.usual.contains(&index) {
                continue;
            }
            if within.blocks.contains(&index) {
                redirect(block, second);
            } else {
                redirect(block, |label| (label == header).then(|| before.clone()));
            }
        }

        let otherwise = format!("{header}{suffix}");
        let mut questions: Vec<MachineBlock> = Vec::new();
        let mut ask = |insts: Vec<Inst>, cc: ConditionCode| {
            let label = match questions.len() {
                0 => before.clone(),
                n => format!("{header}_ask{n}{suffix}"),
            };
            let mut block = MachineBlock::new(0, label);
            block.instructions = insts;
            let target = otherwise.clone();
            block.instructions.push(Inst::BranchCc { cc, target });
            questions.push(block);
        };
        // No analysis knows the parity of anything.
        ask(Vec::new(), ConditionCode::Parity);
        for guard in guards {
            match guard {
                Guard::AtLeast { reg, least } => ask(
                    vec![Inst::Compare {
                        lhs: register(*reg),
                        rhs: Op::Immediate(*least),
                    }],
                    ConditionCode::LessThan,
                ),
                Guard::Fits {
                    value,
                    extra,
                    header,
                } => {
                    let last = register(func.alloc_vreg());
                    let mut insts = vec![Inst::Move {
                        dst: last.clone(),
                        src: value.clone(),
                    }];
                    if *extra != 0 {
                        insts.push(Inst::Add {
                            dst: last.clone(),
                            src: Op::Immediate(*extra),
                        });
                        ask(std::mem::take(&mut insts), ConditionCode::Overflow);
                    }
                    insts.push(Inst::Compare {
                        lhs: last,
                        rhs: Op::Memory {
                            base: MachineRegister::Virtual(*header),
                            offset: super::ranges::LEN,
                            index: None,
                        },
                    });
                    ask(insts, ConditionCode::Above);
                }
            }
        }
        for index in 0..questions.len() {
            let next = questions.get(index + 1);
            let target = next.map_or(&header, |next| &next.label).clone();
            questions[index].instructions.push(Inst::Branch { target });
        }

        let at = within.header;
        func.blocks.splice(at..at, questions);
        func.blocks.extend(copies);
        number_blocks(func);
        [otherwise, before]
    }

    /// End what [`Self::copy`] made look possible.
    fn close(func: &mut MachineFunction, before: &str) {
        let block = func.blocks.iter_mut().find(|block| block.label == before);
        let block = block.expect("nothing removes or joins it");
        assert!(matches!(
            block.instructions.remove(0),
            Inst::BranchCc {
                cc: ConditionCode::Parity,
                ..
            }
        ));
        number_blocks(func);
    }

    /// Decide the checks of indexes that are linear in the counter of the loop,
    /// like `row * width + i`, in front of it. Such an index lies between its
    /// first and its last value, and so does every step of its calculation. If
    /// both ends are within the array, without any overflow on the way, so is
    /// the rest. Otherwise the general copy of the loop runs.
    ///
    /// This is the proof: these checks are removed right here.
    fn check_ends(&self, func: &mut MachineFunction, label: &str, otherwise: &str) {
        let dom = DominatorTree::compute(func);
        let loops = Self::loops(func, &dom);
        let this = loops.iter().find(|l| func.blocks[l.header].label == label);
        let Some(this) = this else { return };
        let facts = Facts::new(func, self.frame_pointer);
        let Some(counter) = Counter::find(func, &dom, this) else {
            return;
        };
        let insts = || {
            this.usual
                .iter()
                .flat_map(|i| &func.blocks[*i].instructions)
        };
        if this.usual != this.blocks || insts().any(|inst| facts.may_change_lengths(inst)) {
            return;
        }
        let mut found = Vec::new();
        for &block in &this.usual {
            for at in 0..func.blocks[block].instructions.len() {
                if found.len() < MAX_GUARDS
                    && let Some(index) = counter.index(func, this, &facts, block, at)
                {
                    found.push(index);
                }
            }
        }
        if found.is_empty() {
            return;
        }
        // The largest indexes first: what they show about the length often
        // answers the questions about the others.
        found.sort_by_key(|index| index.growth == Some(0));

        // The questions, and what the loop needs from before it.
        let mut asked: Vec<(Vec<Inst>, ConditionCode)> = Vec::new();
        let mut insts: Vec<Inst> = Vec::new();
        let last = register(func.alloc_vreg());
        insts.push(Inst::Move {
            dst: last.clone(),
            src: counter.limit.clone(),
        });
        insts.push(Inst::Sub {
            dst: last.clone(),
            src: Op::Immediate(1),
        });
        asked.push((std::mem::take(&mut insts), ConditionCode::Overflow));
        let mut removed: BTreeSet<(usize, usize)> = BTreeSet::new();
        if counter.is_checked {
            // The counter is at most the last one before it changes.
            let next = register(func.alloc_vreg());
            insts.push(Inst::Move {
                dst: next.clone(),
                src: last.clone(),
            });
            insts.push(Inst::Add {
                dst: next,
                src: Op::Immediate(counter.step),
            });
            asked.push((std::mem::take(&mut insts), ConditionCode::Overflow));
            removed.insert((counter.change.0, counter.change.1 + 1));
        }
        let mut replaced: Vec<(usize, usize, Inst)> = Vec::new();
        let mut steps: Vec<Inst> = Vec::new();
        for index in &found {
            let mut ends = Vec::new();
            for end in [last.clone(), register(counter.reg)] {
                let mut names = HashMap::from_iter([(counter.reg, end)]);
                for inst in index.calculation(func) {
                    let (inst, may_overflow) = evaluate(func, inst, &mut names);
                    insts.push(inst);
                    if may_overflow {
                        asked.push((std::mem::take(&mut insts), ConditionCode::Overflow));
                    }
                }
                let value = names.get(&index.reg).cloned();
                let value = value.unwrap_or_else(|| register(index.reg));
                insts.push(Inst::Compare {
                    lhs: value.clone(),
                    rhs: index.length.clone(),
                });
                asked.push((std::mem::take(&mut insts), ConditionCode::AboveOrEqual));
                ends.push(value);
            }
            removed.insert((index.block, index.at + 1));
            for (block, at) in &index.steps {
                let next = func.blocks[*block].instructions.get(at + 1);
                let checks_it = |inst: &Inst| {
                    matches!(
                        inst,
                        Inst::BranchCc {
                            cc: ConditionCode::Overflow,
                            ..
                        }
                    )
                };
                if next.is_some_and(checks_it) {
                    removed.insert((*block, at + 1));
                }
            }
            // Go on from the last index instead of multiplying again.
            let by = index
                .growth
                .and_then(|growth| growth.checked_mul(counter.step));
            match by.filter(|by| index.multiplies && i32::try_from(*by).is_ok()) {
                Some(by) => {
                    let running = register(func.alloc_vreg());
                    insts.push(Inst::Move {
                        dst: running.clone(),
                        src: ends[1].clone(),
                    });
                    steps.push(Inst::Add {
                        dst: running.clone(),
                        src: Op::Immediate(by),
                    });
                    let copy = Inst::Move {
                        dst: register(index.reg),
                        src: running,
                    };
                    replaced.push((index.block, index.at, copy));
                }
                None => {
                    removed.insert((index.block, index.at));
                }
            }
        }

        for (block, at, inst) in replaced {
            func.blocks[block].instructions[at] = inst;
        }
        for (block, at) in removed.into_iter().rev() {
            func.blocks[block].instructions.remove(at);
        }
        // Everything else of that block comes before the counter changes.
        let insts_of_latch = &mut func.blocks[counter.change.0].instructions;
        let end = insts_of_latch.len() - 1;
        insts_of_latch.splice(end..end, steps);

        let first = format!("{label}_ends");
        let count = asked.len();
        let mut questions = Vec::new();
        let ready = format!("{first}{count}");
        for (number, (mut insts, cc)) in asked.into_iter().enumerate() {
            let name = |n: usize| match n {
                0 => first.clone(),
                n => format!("{first}{n}"),
            };
            let target = otherwise.to_string();
            insts.push(Inst::BranchCc { cc, target });
            insts.push(Inst::Branch {
                target: name(number + 1),
            });
            let mut block = MachineBlock::new(0, name(number));
            block.instructions = insts;
            questions.push(block);
        }
        insts.push(Inst::Branch {
            target: label.to_string(),
        });
        let mut block = MachineBlock::new(0, ready);
        block.instructions = insts;
        questions.push(block);
        for (index, block) in func.blocks.iter_mut().enumerate() {
            if !this.blocks.contains(&index) {
                redirect(block, |target| (target == label).then(|| first.clone()));
            }
        }
        let at = this.header;
        func.blocks.splice(at..at, questions);
        number_blocks(func);
    }

    /// The checks left on the usual path of the loop that starts at `label`.
    fn checks(func: &MachineFunction, label: &str) -> usize {
        let dom = DominatorTree::compute(func);
        let loops = Self::loops(func, &dom);
        let this = loops
            .iter()
            .find(|this| func.blocks[this.header].label == label);
        let Some(this) = this else {
            return usize::MAX;
        };
        let insts = this.usual.iter().map(|i| &func.blocks[*i].instructions);
        let is_check = |inst: &&Inst| matches!(inst, Inst::BranchCc { .. });
        insts.flatten().filter(is_check).count()
    }
}

impl MachinePass for LoopVersionPass {
    fn name(&self) -> &'static str {
        "LoopVersions"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        if !func.blocks.iter().any(|block| block.is_cold) {
            return Ok(false);
        }
        ArrayHeaderPass::end_blocks(func);
        func.rebuild_cfg();
        let mut done = HashSet::default();
        let mut changed = false;
        loop {
            let size: usize = func.blocks.iter().map(|b| b.instructions.len()).sum();
            if size > MAX_FUNCTION {
                break;
            }
            let dom = DominatorTree::compute(func);
            let next = Self::loops(func, &dom).into_iter().find(|found| {
                let has_rare_path = found.usual.iter().any(|index| {
                    let targets = func.blocks[*index].successors.iter();
                    // Positions and ids are the same after `number_blocks`,
                    // but not before.
                    let mut targets =
                        targets.filter_map(|id| func.blocks.iter().find(|b| b.id == *id));
                    targets.any(|block| block.is_cold)
                });
                has_rare_path && done.insert(func.blocks[found.header].label.clone())
            });
            let Some(next) = next else { break };
            let label = func.blocks[next.header].label.clone();
            let mut best: Option<MachineFunction> = None;
            let mut least = Self::checks(func, &label);
            let guards = self.guards(func, &dom, &next);
            let mut attempts = vec![Vec::new()];
            if !guards.is_empty() {
                attempts.push(guards);
            }
            for guards in attempts {
                let mut attempt = func.clone();
                let [otherwise, before] = Self::copy(&mut attempt, &next, &guards);
                let mut ranges = RangePass::new(self.frame_pointer);
                ranges.run_on_function(&mut attempt)?;
                super::dead_values::join_blocks(&mut attempt, &[&otherwise, &before]);
                self.check_ends(&mut attempt, &label, &otherwise);
                Self::close(&mut attempt, &before);
                ranges.run_on_function(&mut attempt)?;
                let left = Self::checks(&attempt, &label);
                if left < least {
                    least = left;
                    best = Some(attempt);
                }
            }
            if let Some(better) = best {
                *func = better;
                // Not the general copies again.
                let labels = func.blocks.iter().map(|block| &block.label);
                done.extend(labels.filter(|label| label.contains("_general")).cloned());
                changed = true;
            }
        }
        Ok(changed)
    }
}

/// Tests the condition of a loop at the end of each round instead of jumping
/// back to a test at its start.
#[derive(Default)]
pub struct LoopRotationPass;

impl LoopRotationPass {
    /// The condition block as it is at the end of a round.
    fn condition(block: &MachineBlock) -> Option<Vec<Inst>> {
        let insts = &block.instructions;
        let [
            test @ ..,
            Inst::BranchCc { cc, target: leave },
            Inst::Branch { target: stay },
        ] = &insts[..]
        else {
            return None;
        };
        let is_plain = |inst: &Inst| {
            !may_call(inst) && !matches!(inst, Inst::BranchCc { .. } | Inst::Branch { .. })
        };
        if insts.len() > MAX_CONDITION || !test.iter().all(is_plain) || block.is_landing_pad {
            return None;
        }
        let mut insts = test.to_vec();
        insts.push(Inst::BranchCc {
            cc: BranchOptimizationPass::invert_cc(*cc),
            target: stay.clone(),
        });
        insts.push(Inst::Branch {
            target: leave.clone(),
        });
        Some(insts)
    }
}

impl MachinePass for LoopRotationPass {
    fn name(&self) -> &'static str {
        "LoopRotation"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        ArrayHeaderPass::end_blocks(func);
        func.rebuild_cfg();
        let dom = DominatorTree::compute(func);
        let info = LoopInfo::analyze(func, &dom);
        let mut loops: Vec<_> = info.loops.values().collect();
        loops.sort_unstable_by_key(|found| found.header_id);
        let mut new = Vec::new();
        for found in loops {
            let position = |id: u32| func.blocks.iter().position(|b| b.id == id);
            let Some(header) = position(found.header_id) else {
                continue;
            };
            let block = &func.blocks[header];
            let Some(condition) = Self::condition(block) else {
                continue;
            };
            // The first way must leave the loop, the second one stay in it.
            let within = |label: &str| {
                let target = func.blocks.iter().find(|b| b.label == label);
                target.is_some_and(|b| found.block_ids.contains(&b.id))
            };
            let [
                ..,
                Inst::BranchCc { target: stay, .. },
                Inst::Branch { target: leave },
            ] = &condition[..]
            else {
                continue;
            };
            if within(leave) || !within(stay) || *stay == block.label {
                continue;
            }
            for latch in &found.latch_ids {
                let Some(latch) = position(*latch) else {
                    continue;
                };
                let last = func.blocks[latch].instructions.last();
                // A call that may lead to a landing pad ends its block.
                let throws = func.blocks[latch].eh_landing_pad.is_some()
                    && func.blocks[latch].instructions.iter().any(may_call);
                if latch == header
                    || !matches!(last, Some(Inst::Branch { target }) if *target == block.label)
                {
                    continue;
                }
                let is_exit = |inst: &Inst| matches!(inst, Inst::BranchCc { .. });
                let leaves = func.blocks[latch].instructions.iter().any(is_exit);
                if leaves || !throws {
                    new.push((latch, leaves, condition.clone()));
                }
            }
        }
        // From the last block to the first, for some get another one behind.
        new.sort_by_key(|(latch, ..)| std::cmp::Reverse(*latch));
        let mut id = func.blocks.iter().map(|b| b.id).max().unwrap_or(0);
        for (latch, leaves, condition) in &new {
            let block = &mut func.blocks[*latch];
            block.instructions.pop();
            if !leaves {
                block.instructions.extend(condition.iter().cloned());
                continue;
            }
            // Control leaves a block only at its end, as for an overflow in the
            // last addition of a round.
            id += 1;
            let mut again = MachineBlock::new(id, format!("{}_again{id}", block.label));
            again.is_cold = block.is_cold;
            again.instructions.clone_from(condition);
            block.instructions.push(Inst::Branch {
                target: again.label.clone(),
            });
            func.blocks.insert(*latch + 1, again);
        }
        func.rebuild_cfg();
        Ok(!new.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::super::dead_values::DeadValuePass;
    use super::super::ranges::LEN;
    use super::*;

    use std::collections::BTreeMap;

    const FRAME: PhysicalRegister = PhysicalRegister(5);
    const RESULT: PhysicalRegister = PhysicalRegister(0);
    // The registers of the loops below.
    const HEADER: u32 = 0;
    const I: u32 = 1;
    const LIMIT: u32 = 2;
    const WIDTH: u32 = 3;
    const OFFSET: u32 = 4;
    const INDEX: u32 = 5;
    const SUM: u32 = 6;
    const DATA: u32 = 7;
    const ITEM: u32 = 8;

    /// Where the header and the items of the array are.
    const ARRAY: i64 = 1000;
    const ITEMS: i64 = 2000;

    #[derive(Default)]
    struct Flags {
        zero: bool,
        less: bool,
        below: bool,
        overflow: bool,
    }

    impl Flags {
        fn of(value: i64, overflow: bool) -> Self {
            Self {
                zero: value == 0,
                less: (value < 0) != overflow,
                below: false,
                overflow,
            }
        }

        fn hold(&self, cc: &ConditionCode) -> bool {
            match cc {
                ConditionCode::Equal => self.zero,
                ConditionCode::NotEqual => !self.zero,
                ConditionCode::LessThan => self.less,
                ConditionCode::GreaterOrEqual => !self.less,
                ConditionCode::LessOrEqual => self.less || self.zero,
                ConditionCode::GreaterThan => !(self.less || self.zero),
                ConditionCode::Below => self.below,
                ConditionCode::AboveOrEqual => !self.below,
                ConditionCode::BelowOrEqual => self.below || self.zero,
                ConditionCode::Above => !(self.below || self.zero),
                ConditionCode::Overflow => self.overflow,
                ConditionCode::NoOverflow => !self.overflow,
                other => panic!("{other:?} is not evaluated"),
            }
        }
    }

    /// A run that takes longer is given up.
    const MOST: usize = 20_000;

    /// What a run shows: where it ended, the sum and the memory.
    type Outcome = (String, i64, BTreeMap<i64, i64>);

    fn run(func: &MachineFunction, inputs: &[(u32, i64)], length: i64) -> Option<(Outcome, usize)> {
        let mut regs: HashMap<MachineRegister, i64> = HashMap::default();
        for (reg, value) in inputs {
            regs.insert(MachineRegister::Virtual(VirtualRegister(*reg)), *value);
        }
        let mut memory = BTreeMap::from([(ARRAY, ITEMS), (ARRAY + i64::from(LEN), length)]);
        for item in 0..length {
            memory.insert(ITEMS + item * 8, item * 7 + 1);
        }
        let mut flags = Flags::default();
        let mut block = &func.blocks[0];
        let mut count = 0;
        'blocks: loop {
            for inst in &block.instructions {
                count += 1;
                if count == MOST {
                    return None;
                }
                let address = |op: &Op, regs: &HashMap<MachineRegister, i64>| match op {
                    Op::Memory {
                        base,
                        offset,
                        index,
                    } => {
                        let index = index.map_or(0, |(reg, by)| regs[&reg] * i64::from(by));
                        Some(regs[base] + i64::from(*offset) + index)
                    }
                    _ => None,
                };
                let read = |op: &Op, regs: &HashMap<MachineRegister, i64>| match op {
                    Op::Immediate(value) => *value,
                    Op::Register(reg) => regs[reg],
                    _ => {
                        let at = address(op, regs).expect("memory");
                        *memory.get(&at).unwrap_or_else(|| panic!("reads {at}"))
                    }
                };
                match inst {
                    Inst::Call { .. } => {
                        regs.insert(MachineRegister::Physical(RESULT), ARRAY);
                    }
                    Inst::Move { dst, src } | Inst::Load { dst, src, .. } => {
                        let value = read(src, &regs);
                        let Op::Register(reg) = dst else {
                            panic!("{inst:?}")
                        };
                        regs.insert(*reg, value);
                    }
                    Inst::Store { dst, src, .. } => {
                        let at = address(dst, &regs).expect("memory");
                        let value = read(src, &regs);
                        assert!(memory.contains_key(&at), "writes to {at}");
                        memory.insert(at, value);
                    }
                    Inst::Add { dst, src } | Inst::Sub { dst, src } | Inst::Mul { dst, src } => {
                        let (a, b) = (read(dst, &regs), read(src, &regs));
                        let (value, overflow) = match inst {
                            Inst::Add { .. } => a.overflowing_add(b),
                            Inst::Sub { .. } => a.overflowing_sub(b),
                            _ => a.overflowing_mul(b),
                        };
                        flags = Flags::of(value, overflow);
                        let Op::Register(reg) = dst else {
                            panic!("{inst:?}")
                        };
                        regs.insert(*reg, value);
                    }
                    Inst::Compare { lhs, rhs } => {
                        let (a, b) = (read(lhs, &regs), read(rhs, &regs));
                        let (value, overflow) = a.overflowing_sub(b);
                        flags = Flags::of(value, overflow);
                        flags.below = (a as u64) < (b as u64);
                    }
                    Inst::Branch { target } | Inst::BranchCc { target, .. } => {
                        if let Inst::BranchCc { cc, .. } = inst
                            && !flags.hold(cc)
                        {
                            continue;
                        }
                        let next = func.blocks.iter().find(|b| b.label == *target);
                        block = next.expect("known label");
                        continue 'blocks;
                    }
                    Inst::Return => {
                        let sum = regs[&MachineRegister::Virtual(VirtualRegister(SUM))];
                        return Some(((block.label.clone(), sum, memory), count));
                    }
                    other => panic!("{other:?} is not evaluated"),
                }
            }
            panic!("{} has no end", block.label);
        }
    }

    fn mov(dst: u32, src: Op) -> Inst {
        Inst::Move {
            dst: Op::reg(dst),
            src,
        }
    }
    fn leave(cc: ConditionCode, target: &str) -> Inst {
        Inst::BranchCc {
            cc,
            target: target.into(),
        }
    }
    fn jump(target: &str) -> Inst {
        Inst::Branch {
            target: target.into(),
        }
    }
    fn at(base: u32, offset: i32, index: Option<u32>) -> Op {
        Op::Memory {
            base: MachineRegister::Virtual(VirtualRegister(base)),
            offset,
            index: index.map(|index| (MachineRegister::Virtual(VirtualRegister(index)), 8)),
        }
    }

    /// `for (i = I; i < LIMIT; i += step) { index = …; sum += a[index]; a[index] = i }`
    /// with every check the lowering makes.
    fn indexed_loop(index: &[Inst], step: i64) -> MachineFunction {
        let overflows = || leave(ConditionCode::Overflow, "overflow");
        let mut body = Vec::new();
        for inst in index {
            body.push(inst.clone());
            if !matches!(inst, Inst::Move { .. }) {
                body.push(overflows());
            }
        }
        body.extend([
            Inst::Compare {
                lhs: Op::reg(INDEX),
                rhs: at(HEADER, LEN, None),
            },
            leave(ConditionCode::AboveOrEqual, "bounds"),
            Inst::Load {
                dst: Op::reg(DATA),
                src: at(HEADER, 0, None),
                size: 8,
            },
            Inst::Load {
                dst: Op::reg(ITEM),
                src: at(DATA, 0, Some(INDEX)),
                size: 8,
            },
            Inst::Add {
                dst: Op::reg(SUM),
                src: Op::reg(ITEM),
            },
            overflows(),
            Inst::Store {
                dst: at(DATA, 0, Some(INDEX)),
                src: Op::reg(I),
                size: 8,
            },
            Inst::Add {
                dst: Op::reg(I),
                src: Op::imm(step),
            },
            overflows(),
            jump("head"),
        ]);
        let mut func = MachineFunction::new("f");
        for _ in 0..13 {
            func.alloc_vreg();
        }
        func.blocks[0].instructions = vec![
            Inst::Call {
                target: Op::Symbol("adesh_rt_array_view".into()),
                num_args: 0,
            },
            mov(HEADER, Op::Register(MachineRegister::Physical(RESULT))),
            mov(I, Op::reg(9)),
            mov(LIMIT, Op::reg(10)),
            mov(WIDTH, Op::reg(11)),
            mov(OFFSET, Op::reg(12)),
            mov(SUM, Op::imm(0)),
            jump("head"),
        ];
        let head = vec![
            Inst::Compare {
                lhs: Op::reg(I),
                rhs: Op::reg(LIMIT),
            },
            leave(ConditionCode::GreaterOrEqual, "end"),
            jump("body"),
        ];
        let end = |label| (label, vec![Inst::Return]);
        for (label, insts) in [
            ("head", head),
            ("body", body),
            end("end"),
            end("bounds"),
            end("overflow"),
        ] {
            let mut block = MachineBlock::new(0, label);
            block.is_cold = matches!(label, "bounds" | "overflow");
            block.instructions = insts;
            func.blocks.push(block);
        }
        number_blocks(&mut func);
        func.split_side_exits();
        func.rebuild_cfg();
        func
    }

    /// Check that `better` does what `plain` does for every combination of
    /// ordinary and extreme inputs.
    fn assert_same(plain: &MachineFunction, better: &MachineFunction) {
        let starts = [0, 1, -1, 3, i64::MAX - 1, i64::MIN];
        let limits = [0, 1, 4, 9, 12, -1, i64::MAX, i64::MIN];
        for start in starts {
            for limit in limits {
                for width in [1, 0, 2, -1, i64::MAX, i64::MIN] {
                    for offset in [0, 2, -1, 8, i64::MAX] {
                        for length in [0, 1, 9, 12] {
                            let inputs = [(9, start), (10, limit), (11, width), (12, offset)];
                            // Some loops take forever.
                            let Some((expected, _)) = run(plain, &inputs, length) else {
                                continue;
                            };
                            let (found, _) = run(better, &inputs, length).expect("ends too");
                            assert_eq!(found, expected, "{inputs:?} and {length} items");
                        }
                    }
                }
            }
        }
    }

    fn improve(func: &MachineFunction) -> MachineFunction {
        let mut better = func.clone();
        let changed = LoopVersionPass::new(FRAME)
            .run_on_function(&mut better)
            .unwrap();
        assert!(changed, "not improved: {:#?}", func.blocks);
        super::super::dead_values::join_blocks(&mut better, &[]);
        better.rebuild_cfg();
        assert_same(func, &better);
        LoopRotationPass.run_on_function(&mut better).unwrap();
        assert_same(func, &better);
        DeadValuePass.run_on_function(&mut better).unwrap();
        assert_same(func, &better);
        better
    }

    /// Instructions of an ordinary run.
    fn cost(func: &MachineFunction) -> usize {
        run(func, &[(9, 100), (10, 190), (11, 1), (12, 200)], 800)
            .expect("ends")
            .1
    }

    #[test]
    fn a_loop_over_an_array_keeps_its_behaviour() {
        for step in [1, 2, 5] {
            let plain = indexed_loop(&[mov(INDEX, Op::reg(I))], step);
            let better = improve(&plain);
            assert!(
                cost(&better) < cost(&plain),
                "{} {}",
                cost(&better),
                cost(&plain)
            );
        }
    }

    #[test]
    fn linear_indexes_keep_their_behaviour() {
        let add = |src| Inst::Add {
            dst: Op::reg(INDEX),
            src,
        };
        let mul = |src| Inst::Mul {
            dst: Op::reg(INDEX),
            src,
        };
        let sub = |src| Inst::Sub {
            dst: Op::reg(INDEX),
            src,
        };
        let indexes: [&[Inst]; 6] = [
            // offset * width + i
            &[
                mov(INDEX, Op::reg(OFFSET)),
                mul(Op::reg(WIDTH)),
                add(Op::reg(I)),
            ],
            // i * width + offset
            &[
                mov(INDEX, Op::reg(I)),
                mul(Op::reg(WIDTH)),
                add(Op::reg(OFFSET)),
            ],
            // i * 3 + offset
            &[
                mov(INDEX, Op::reg(I)),
                mul(Op::imm(3)),
                add(Op::reg(OFFSET)),
            ],
            // offset - i
            &[mov(INDEX, Op::reg(OFFSET)), sub(Op::reg(I))],
            // i - offset + i
            &[
                mov(INDEX, Op::reg(I)),
                sub(Op::reg(OFFSET)),
                add(Op::reg(I)),
            ],
            // i + 1
            &[mov(INDEX, Op::reg(I)), add(Op::imm(1))],
        ];
        for index in indexes {
            for step in [1, 3] {
                let plain = indexed_loop(index, step);
                let better = improve(&plain);
                assert!(cost(&better) < cost(&plain), "{index:?}");
            }
        }
    }

    /// The rare path is the only way into the general copy until the questions
    /// in front of the loop lead there too.
    #[test]
    fn an_access_that_is_seldom_reached_keeps_its_condition() {
        let mut plain = indexed_loop(&[mov(INDEX, Op::reg(I))], 1);
        let position = |func: &MachineFunction, label: &str| {
            let mut blocks = func.blocks.iter();
            blocks.position(|block| block.label == label).unwrap()
        };
        // if (i > 5) { … }
        let body = position(&plain, "body");
        plain.blocks[body].label = "access".into();
        let mut test = MachineBlock::new(0, "body");
        test.instructions = vec![
            Inst::Compare {
                lhs: Op::reg(I),
                rhs: Op::imm(5),
            },
            leave(ConditionCode::LessOrEqual, "step"),
            jump("access"),
        ];
        plain.blocks.insert(body, test);
        let mut step = MachineBlock::new(0, "step");
        // Everything from the change of the counter on.
        let counts = |inst: &Inst| matches!(inst, Inst::Add { dst, .. } if *dst == Op::reg(I));
        let mut blocks = plain.blocks.iter_mut();
        let last = blocks.find(|block| block.instructions.iter().any(counts));
        let last = last.unwrap();
        let at = last.instructions.iter().position(counts).unwrap();
        step.instructions = last.instructions.split_off(at);
        last.instructions.push(jump("step"));
        plain.blocks.push(step);
        // The rare path comes back, so the general copy is in use.
        let bounds = position(&plain, "bounds");
        plain.blocks[bounds].instructions = vec![
            Inst::Add {
                dst: Op::reg(SUM),
                src: Op::imm(1000),
            },
            jump("step"),
        ];
        number_blocks(&mut plain);
        plain.split_side_exits();
        plain.rebuild_cfg();
        improve(&plain);
    }

    #[test]
    fn the_condition_is_not_put_behind_a_call_that_may_throw() {
        let mut func = MachineFunction::new("f");
        func.alloc_vreg();
        func.blocks[0].instructions = vec![jump("head")];
        let condition = vec![
            Inst::Compare {
                lhs: Op::reg(0),
                rhs: Op::imm(3),
            },
            leave(ConditionCode::GreaterOrEqual, "end"),
            jump("body"),
        ];
        let call = Inst::Call {
            target: Op::Symbol("throws".into()),
            num_args: 0,
        };
        for (label, insts) in [
            ("head", condition),
            ("body", vec![call, jump("head")]),
            ("end", vec![Inst::Return]),
        ] {
            let mut block = MachineBlock::new(0, label);
            block.instructions = insts;
            func.blocks.push(block);
        }
        number_blocks(&mut func);
        let mut caught = func.clone();
        assert!(LoopRotationPass.run_on_function(&mut func).unwrap());
        caught.blocks[2].eh_landing_pad = Some("end".into());
        assert!(!LoopRotationPass.run_on_function(&mut caught).unwrap());
    }

    #[test]
    fn an_index_that_is_not_linear_keeps_its_check() {
        // i * i is between its ends only for some counters.
        let square = [
            mov(INDEX, Op::reg(I)),
            Inst::Mul {
                dst: Op::reg(INDEX),
                src: Op::reg(I),
            },
        ];
        let plain = indexed_loop(&square, 1);
        let mut better = plain.clone();
        LoopVersionPass::new(FRAME)
            .run_on_function(&mut better)
            .unwrap();
        assert_same(&plain, &better);
        let checks = |func: &MachineFunction| {
            let insts = func.blocks.iter().flat_map(|block| &block.instructions);
            insts
                .filter(|inst| matches!(inst, Inst::BranchCc { target, .. } if target == "bounds"))
                .count()
        };
        assert!(checks(&better) >= checks(&plain));
    }
}
