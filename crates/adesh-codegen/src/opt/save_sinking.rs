//! Moves saves of registers to where they are needed.
//!
//! The register allocator saves a value that has to survive a call right
//! where the value is computed. That is too early if only some of the ways
//! from there lead to a call: a recursive function saves its arguments before
//! it finds out that it is done, and a loop saves in every round what only the
//! code after it needs.
//!
//! This pass delays every save for as long as the register keeps the value and
//! nothing reads the slot, and drops it on the ways that never do. No way
//! through the function saves more often than before.

use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    MachineBlock, MachineFunction, MachineInstruction as Inst, MachineOperand as Op,
    MachineRegister, PhysicalRegister,
};

/// Saves that have not been made yet: the slot and the register to store.
type Delayed = Vec<(i32, PhysicalRegister)>;

const WORD: i32 = 8;
/// The largest vector.
const LARGEST: i32 = 64;
/// RBP: this pass is for x86-64.
const FRAME_POINTER: PhysicalRegister = PhysicalRegister(5);
/// The encoder uses these as it needs them, also for instructions that do not
/// name them, so what they hold cannot wait.
const SCRATCH: [PhysicalRegister; 4] = [
    PhysicalRegister(10),
    PhysicalRegister(11),
    PhysicalRegister::xmm(14),
    PhysicalRegister::xmm(15),
];

/// Sinks the saves to slots below `locals_end`, which are those of the
/// allocator: no address of them exists. Returns whether anything changed.
pub fn sink_saves(func: &mut MachineFunction, locals_end: i32) -> bool {
    let slots = whole_slots(func, locals_end);
    if slots.is_empty() || !func.blocks.iter().all(branches_are_last) {
        return false;
    }
    func.rebuild_cfg();
    let index: HashMap<u32, usize> = (0..).zip(&func.blocks).map(|(i, b)| (b.id, i)).collect();
    let successors: Vec<Vec<usize>> = (func.blocks.iter())
        .map(|block| block.successors.iter().map(|id| index[id]).collect())
        .collect();
    let labels: HashMap<&str, usize> = (0..)
        .zip(&func.blocks)
        .map(|(i, block)| (block.label.as_str(), i))
        .collect();
    let pads: Vec<Option<usize>> = (func.blocks.iter())
        .map(|block| labels.get(block.eh_landing_pad.as_deref()?).copied())
        .collect();

    // Which slots are still read after the start of each block.
    let mut live: Vec<HashSet<i32>> = vec![HashSet::default(); func.blocks.len()];
    let mut changed = true;
    while changed {
        changed = false;
        for (at, block) in func.blocks.iter().enumerate().rev() {
            let mut now = live_after(&live, &successors[at]);
            for inst in block.instructions.iter().rev() {
                live_before(inst, &slots, pads[at].map(|pad| &live[pad]), &mut now);
            }
            if now.len() != live[at].len() {
                live[at] = now;
                changed = true;
            }
        }
    }

    // What is delayed at both ends of each block. It starts as whatever comes
    // in and only shrinks from there.
    let mut starts: Vec<Option<Delayed>> = vec![None; func.blocks.len()];
    let mut ends: Vec<Option<Delayed>> = vec![None; func.blocks.len()];
    let mut stopped: Vec<HashSet<i32>> = vec![HashSet::default(); func.blocks.len()];
    starts[0] = Some(Delayed::new());
    for (at, block) in func.blocks.iter().enumerate() {
        if block.is_landing_pad || pads.contains(&Some(at)) {
            starts[at] = Some(Delayed::new());
        }
    }
    let fixed: Vec<bool> = starts.iter().map(Option::is_some).collect();
    let mut changed = true;
    while changed {
        changed = false;
        for at in 0..func.blocks.len() {
            let Some(mut delayed) = starts[at].clone() else {
                continue;
            };
            for inst in &func.blocks[at].instructions {
                step(inst, &slots, &mut delayed);
            }
            // A successor that also starts from elsewhere, without the save.
            for &next in &successors[at] {
                if let Some(start) = &starts[next] {
                    for save in &delayed {
                        if live[next].contains(&save.0) && !start.contains(save) {
                            changed |= stopped[at].insert(save.0);
                        }
                    }
                }
            }
            delayed.retain(|(slot, _)| !stopped[at].contains(slot));
            if ends[at].as_ref() != Some(&delayed) {
                ends[at] = Some(delayed.clone());
                changed = true;
            }
            for &next in &successors[at] {
                if fixed[next] {
                    continue;
                }
                let start = starts[next].get_or_insert_with(|| {
                    changed = true;
                    delayed.clone()
                });
                let before = start.len();
                start.retain(|save| delayed.contains(save));
                changed |= start.len() != before;
            }
        }
    }

    let mut any = false;
    for at in 0..func.blocks.len() {
        let Some(mut delayed) = starts[at].take() else {
            continue;
        };
        // What is live after each instruction.
        let mut now = live_after(&live, &successors[at]);
        let block = &mut func.blocks[at];
        let mut needed = Vec::with_capacity(block.instructions.len());
        for inst in block.instructions.iter().rev() {
            live_before(inst, &slots, pads[at].map(|pad| &live[pad]), &mut now);
            needed.push(now.clone());
        }
        let end = ends[at].take().unwrap_or_default();
        let old = std::mem::take(&mut block.instructions);
        let branches = old.len() - old.iter().rev().take_while(|inst| is_branch(inst)).count();
        let mut new = Vec::with_capacity(old.len());
        for (position, inst) in old.iter().enumerate() {
            if position == branches {
                make(
                    &mut new,
                    delayed.extract_if(.., |save| !end.contains(save)),
                    |slot| live_after(&live, &successors[at]).contains(&slot),
                );
            }
            let before = &needed[old.len() - 1 - position];
            let made = step(inst, &slots, &mut delayed);
            make(&mut new, made.into_iter(), |slot| before.contains(&slot));
            if save_of(inst, &slots).is_none() {
                new.push(inst.clone());
            }
        }
        if branches == old.len() {
            make(
                &mut new,
                delayed.extract_if(.., |save| !end.contains(save)),
                |slot| live_after(&live, &successors[at]).contains(&slot),
            );
        }
        any |= new != old;
        block.instructions = new;
    }
    any
}

/// Adds those of `saves` that are needed, before a comparison that belongs to
/// the branch after it.
fn make(
    code: &mut Vec<Inst>,
    saves: impl Iterator<Item = (i32, PhysicalRegister)>,
    is_needed: impl Fn(i32) -> bool,
) {
    let at = match code.last() {
        Some(Inst::Compare { .. } | Inst::Test { .. }) => code.len() - 1,
        _ => code.len(),
    };
    for (slot, reg) in saves.filter(|(slot, _)| is_needed(*slot)) {
        let save = Inst::Store {
            dst: Op::StackSlot(slot),
            src: Op::Register(MachineRegister::Physical(reg)),
            size: WORD as u8,
        };
        code.insert(at, save);
    }
}

/// Removes from `delayed` what has to be saved before `inst`, and returns it.
/// If `inst` is a save itself, it is delayed now.
fn step(inst: &Inst, slots: &HashSet<i32>, delayed: &mut Delayed) -> Delayed {
    if let Some((slot, reg)) = save_of(inst, slots) {
        delayed.retain(|(other, _)| *other != slot);
        delayed.push((slot, reg));
        return Delayed::new();
    }
    if delayed.is_empty() || is_branch(inst) {
        return Delayed::new();
    }
    if !is_simple(inst) {
        return std::mem::take(delayed);
    }
    let defined = inst.defs();
    let mut mentioned = Vec::new();
    mentions(inst, |slot| mentioned.push(slot));
    delayed
        .extract_if(.., |(slot, reg)| {
            mentioned.contains(slot) || defined.contains(&MachineRegister::Physical(*reg))
        })
        .collect()
}

fn live_after(live: &[HashSet<i32>], successors: &[usize]) -> HashSet<i32> {
    let all = successors.iter().flat_map(|next| &live[*next]);
    all.copied().collect()
}

fn live_before(
    inst: &Inst,
    slots: &HashSet<i32>,
    pad: Option<&HashSet<i32>>,
    live: &mut HashSet<i32>,
) {
    if let Some((slot, _)) = save_of(inst, slots) {
        live.remove(&slot);
        return;
    }
    if matches!(inst, Inst::Call { .. }) {
        live.extend(pad.into_iter().flatten());
    }
    mentions(inst, |slot| {
        if slots.contains(&slot) {
            live.insert(slot);
        }
    });
}

fn save_of(inst: &Inst, slots: &HashSet<i32>) -> Option<(i32, PhysicalRegister)> {
    match inst {
        Inst::Store {
            dst: Op::StackSlot(slot),
            src: Op::Register(MachineRegister::Physical(reg)),
            ..
        } if slots.contains(slot) => Some((*slot, *reg)),
        _ => None,
    }
}

fn is_branch(inst: &Inst) -> bool {
    matches!(inst, Inst::Branch { .. } | Inst::BranchCc { .. })
}

fn branches_are_last(block: &MachineBlock) -> bool {
    let first = block.instructions.iter().position(is_branch);
    first.is_none_or(|at| block.instructions[at..].iter().all(is_branch))
}

/// Instructions that change no register but those they name. Saves are made
/// before any other.
pub(crate) fn is_simple(inst: &Inst) -> bool {
    match inst {
        Inst::Nop
        | Inst::Move { .. }
        | Inst::Load { .. }
        | Inst::Store { .. }
        | Inst::Add { .. }
        | Inst::Sub { .. }
        | Inst::Mul { .. }
        | Inst::Neg { .. }
        | Inst::Not { .. }
        | Inst::And { .. }
        | Inst::Or { .. }
        | Inst::Xor { .. }
        | Inst::Compare { .. }
        | Inst::Test { .. }
        | Inst::FAdd { .. }
        | Inst::FSub { .. }
        | Inst::FMul { .. }
        | Inst::FDiv { .. }
        | Inst::FCmp { .. } => true,
        Inst::Shl { src, .. } | Inst::Shr { src, .. } | Inst::Sar { src, .. } => {
            matches!(src, Op::Immediate(_))
        }
        _ => false,
    }
}

/// Calls `found` with the frame offsets that `inst` names.
fn mentions(inst: &Inst, mut found: impl FnMut(i32)) {
    for op in crate::opt::lto::operands_mut(&mut inst.clone()) {
        if let Op::StackSlot(slot) = op {
            found(*slot);
        }
    }
}

/// The slots of the allocator that are only used as whole words.
fn whole_slots(func: &MachineFunction, locals_end: i32) -> HashSet<i32> {
    let mut saved = HashSet::default();
    let mut from_scratch = HashSet::default();
    // Where each access starts, and how many bytes it has at most.
    let mut accesses: HashSet<(i32, i32)> = HashSet::default();
    for inst in func.blocks.iter().flat_map(|block| &block.instructions) {
        let size = match inst {
            Inst::ParallelMove { .. } => return HashSet::default(),
            Inst::Load { size, .. } | Inst::Store { size, .. } => i32::from(*size),
            _ if is_simple(inst) => WORD,
            _ => LARGEST,
        };
        if let Inst::Store {
            dst: Op::StackSlot(slot),
            src: Op::Register(MachineRegister::Physical(reg)),
            ..
        } = inst
        {
            saved.insert(*slot);
            if SCRATCH.contains(reg) {
                from_scratch.insert(*slot);
            }
        }
        mentions(inst, |slot| {
            accesses.insert((slot, size));
        });
        for op in crate::opt::lto::operands_mut(&mut inst.clone()) {
            if let Op::Memory { base, offset, .. } = op
                && *base == MachineRegister::Physical(FRAME_POINTER)
            {
                accesses.insert((*offset, LARGEST));
            }
        }
    }
    saved
        .into_iter()
        .filter(|slot| {
            *slot + WORD <= -locals_end
                && !from_scratch.contains(slot)
                && accesses.iter().all(|&(at, size)| {
                    (at, size) == (*slot, WORD) || at + size <= *slot || *slot + WORD <= at
                })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::ConditionCode;

    fn reg(n: u8) -> Op {
        Op::Register(MachineRegister::Physical(PhysicalRegister(n)))
    }
    fn save(slot: i32, n: u8) -> Inst {
        Inst::Store {
            dst: Op::StackSlot(slot),
            src: reg(n),
            size: 8,
        }
    }
    fn load(n: u8, slot: i32) -> Inst {
        Inst::Load {
            dst: reg(n),
            src: Op::StackSlot(slot),
            size: 8,
        }
    }
    fn compare(n: u8) -> Inst {
        Inst::Compare {
            lhs: reg(n),
            rhs: Op::Immediate(2),
        }
    }
    fn add(n: u8) -> Inst {
        Inst::Add {
            dst: reg(n),
            src: Op::Immediate(1),
        }
    }
    fn call() -> Inst {
        Inst::Call {
            target: Op::Symbol("f".into()),
            num_args: 0,
        }
    }
    fn to(target: &str) -> Inst {
        Inst::Branch {
            target: target.into(),
        }
    }
    fn when(target: &str) -> Inst {
        Inst::BranchCc {
            cc: ConditionCode::LessThan,
            target: target.into(),
        }
    }
    fn function(blocks: &[(&str, &[Inst])]) -> MachineFunction {
        let mut func = MachineFunction::new("f");
        func.blocks = (0..)
            .zip(blocks)
            .map(|(id, (label, code))| {
                let mut block = MachineBlock::new(id, *label);
                block.instructions = code.to_vec();
                block
            })
            .collect();
        func
    }
    fn saves(func: &MachineFunction, block: usize) -> usize {
        let code = &func.blocks[block].instructions;
        code.iter()
            .filter(|i| matches!(i, Inst::Store { .. }))
            .count()
    }

    #[test]
    fn an_early_return_saves_nothing() {
        let mut func = function(&[
            ("entry", &[save(-8, 7), compare(7), when("done")]),
            ("more", &[add(7), call(), load(1, -8), Inst::Return]),
            ("done", &[Inst::Return]),
        ]);
        assert!(sink_saves(&mut func, 0));
        assert_eq!([0, 1, 2].map(|b| saves(&func, b)), [0, 1, 0]);
        // Before the register changes.
        assert_eq!(func.blocks[1].instructions[..2], [save(-8, 7), add(7)]);
    }

    #[test]
    fn a_loop_saves_once_after_it() {
        let mut func = function(&[
            ("entry", &[save(-8, 1)]),
            ("loop", &[add(1), save(-8, 1), compare(2), when("loop")]),
            ("after", &[call(), load(1, -8), Inst::Return]),
        ]);
        assert!(sink_saves(&mut func, 0));
        assert_eq!([0, 1, 2].map(|b| saves(&func, b)), [0, 0, 1]);
        assert_eq!(func.blocks[2].instructions[0], save(-8, 1));
    }

    #[test]
    fn a_save_stays_where_the_slot_is_read_or_the_register_changes() {
        let mut func = function(&[
            (
                "entry",
                &[save(-8, 1), load(2, -8), add(1), call(), load(1, -8)],
            ),
            ("next", &[save(-16, 1), load(1, -16), Inst::Return]),
        ]);
        let before = func.blocks.clone();
        sink_saves(&mut func, 0);
        assert_eq!(func.blocks[0].instructions, before[0].instructions);
        assert_eq!(func.blocks[1].instructions, before[1].instructions);
    }

    #[test]
    fn ways_that_meet_with_different_registers_save_before_they_do() {
        let mut func = function(&[
            ("entry", &[compare(3), when("right")]),
            ("left", &[save(-8, 1), to("both")]),
            ("right", &[save(-8, 2), to("both")]),
            ("both", &[call(), load(1, -8), Inst::Return]),
        ]);
        sink_saves(&mut func, 0);
        assert_eq!([0, 1, 2, 3].map(|b| saves(&func, b)), [0, 1, 1, 0]);
    }

    #[test]
    fn a_landing_pad_finds_what_was_saved_before_the_call() {
        let mut func = function(&[
            ("entry", &[save(-8, 1), call(), Inst::Return]),
            ("pad", &[load(1, -8), Inst::Return]),
        ]);
        func.blocks[0].eh_landing_pad = Some("pad".into());
        func.blocks[1].is_landing_pad = true;
        sink_saves(&mut func, 0);
        assert_eq!(func.blocks[0].instructions[..2], [save(-8, 1), call()]);
    }

    #[test]
    fn other_slots_are_left_alone() {
        // A local, a slot that is read in parts, and one that is never read.
        let mut func = function(&[(
            "entry",
            &[
                save(-8, 1),
                save(-24, 1),
                Inst::Load {
                    dst: reg(2),
                    src: Op::StackSlot(-20),
                    size: 4,
                },
                save(-32, 1),
                Inst::Return,
            ],
        )]);
        assert!(sink_saves(&mut func, 16));
        assert_eq!(saves(&func, 0), 2);
    }

    /// `mov [slot], 7` goes through r10, which it does not name.
    #[test]
    fn scratch_registers_are_saved_at_once() {
        let mut func = function(&[(
            "entry",
            &[
                save(-8, 10),
                save(-16, 1),
                add(3),
                call(),
                load(1, -8),
                load(2, -16),
                Inst::Return,
            ],
        )]);
        sink_saves(&mut func, 0);
        assert_eq!(func.blocks[0].instructions[0], save(-8, 10));
        assert_ne!(func.blocks[0].instructions[1], save(-16, 1));
    }
}
