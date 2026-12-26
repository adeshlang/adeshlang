//! Sums in loops that cannot overflow.
//!
//! In `for (i in 0..n) { total = total + (i & 3); }`, the facts at one point
//! say nothing about `total`: it grows in every round. But if a register only
//! ever gets something added in a loop, it ends up at most
//!
//!   its value before the loop + rounds * the largest number added
//!
//! which mostly fits when both are known. The rounds of a loop are bounded by
//! its counter: a register that only grows, by a constant at least once in each
//! round, has another value each time, all of them in its range.

use crate::machine_ir::{MachineFunction, MachineInstruction, VirtualRegister};
use crate::opt::dominance::DominatorTree;
use crate::opt::loop_analysis::{LoopInfo, NaturalLoop};
use crate::opt::ranges::{self, Facts, State};
use std::collections::{HashMap, HashSet};

/// The place of an instruction: the index of its block and its own.
pub(super) type Place = (usize, usize);

/// An addition to, or subtraction from, a register.
struct Growth {
    at: Place,
    /// What the register had before, and what is added.
    before: (i64, i64),
    by: (i128, i128),
    is_constant: bool,
}

/// The additions and subtractions whose result always fits in the register.
pub(super) fn that_fit(
    func: &MachineFunction,
    facts: &Facts,
    starts: &[Option<State>],
) -> HashSet<Place> {
    let mut found = HashSet::new();
    let dom = DominatorTree::compute(func);
    let loops = LoopInfo::analyze(func, &dom);
    if loops.loops.is_empty() || !ranges::is_reducible(func, &dom) {
        return found;
    }

    let mut growth: HashMap<VirtualRegister, Vec<Growth>> = HashMap::new();
    ranges::walk(func, facts, starts, |block, at, state| {
        let inst = &func.blocks[block].instructions[at];
        if let Some((reg, before, by)) = state.growth(inst, facts) {
            growth.entry(reg).or_default().push(Growth {
                at: (block, at),
                before,
                by,
                is_constant: by.0 == by.1,
            });
        }
    });
    // The blocks in which each register changes, once for each change.
    let mut changes: HashMap<VirtualRegister, Vec<u32>> = HashMap::new();
    for block in &func.blocks {
        for inst in &block.instructions {
            for reg in inst.clobbered_vregs() {
                if growth.contains_key(&reg) {
                    changes.entry(reg).or_default().push(block.id);
                }
            }
        }
    }

    let mut nested: Vec<&NaturalLoop> = loops.loops.values().collect();
    nested.sort_by_key(|l| (l.block_ids.len(), l.header_id));
    // A way into the middle of a loop starts no round.
    nested.retain(|l| {
        let mut blocks = l.block_ids.iter();
        blocks.all(|block| dom.dominates(l.header_id, *block))
    });
    let id = |place: Place| func.blocks[place.0].id;
    let around = |block: u32| nested.iter().filter(move |l| l.block_ids.contains(&block));
    let changes_in = |reg: &VirtualRegister, l: &NaturalLoop| {
        let blocks = changes[reg].iter();
        blocks.filter(|block| l.block_ids.contains(block)).count()
    };

    // The rounds each time control enters the loop.
    let mut rounds: HashMap<u32, i128> = HashMap::new();
    // Whether the register goes by a constant in the direction of `by`.
    let goes = |step: &Growth, by: i128| {
        let (low, high) = step.before;
        let fits = |from: i64| i64::try_from(i128::from(from) + step.by.0).is_ok();
        step.is_constant && step.by.0.signum() == by.signum() && fits(low) && fits(high)
    };
    for (reg, all) in &growth {
        for step in all.iter().filter(|step| step.is_constant && step.by.0 != 0) {
            let by = step.by.0;
            let block = id(step.at);
            let Some(l) = around(block).next() else {
                continue;
            };
            let is_each_round = l.latch_ids.iter().all(|latch| dom.dominates(block, *latch));
            let (low, high) = (i128::from(step.before.0), i128::from(step.before.1));
            let inside = all.iter().filter(|s| l.block_ids.contains(&id(s.at)));
            let steady = inside.filter(|s| goes(s, by)).count();
            if !is_each_round || !goes(step, by) || steady != changes_in(reg, l) {
                continue;
            }
            // The last round may end before the counter changes.
            let count = (high - low) / by.abs() + 2;
            let known = rounds.entry(l.header_id).or_insert(count);
            *known = count.min(*known);
        }
    }

    for (reg, all) in &growth {
        let mut tried = HashSet::new();
        for start in all {
            for l in around(id(start.at)) {
                let inside: Vec<&Growth> = all
                    .iter()
                    .filter(|step| l.block_ids.contains(&id(step.at)))
                    .collect();
                // Something else sets the register, also in every larger loop.
                if inside.len() != changes_in(reg, l) {
                    break;
                }
                if !tried.insert(l.header_id) {
                    continue;
                }
                let Some((mut low, mut high)) = before_loop(func, facts, starts, l, *reg) else {
                    continue;
                };
                for step in &inside {
                    let mut times: i128 = 1;
                    for inner in around(id(step.at)) {
                        let count = rounds.get(&inner.header_id);
                        times = times.saturating_mul(*count.unwrap_or(&i128::MAX));
                        if inner.header_id == l.header_id {
                            break;
                        }
                    }
                    low = low.saturating_add(times.saturating_mul(step.by.0.min(0)));
                    high = high.saturating_add(times.saturating_mul(step.by.1.max(0)));
                }
                if i64::try_from(low).is_ok() && i64::try_from(high).is_ok() {
                    found.extend(inside.iter().map(|step| step.at));
                }
            }
        }
    }
    found
}

/// The range of `reg` where control enters the loop.
fn before_loop(
    func: &MachineFunction,
    facts: &Facts,
    starts: &[Option<State>],
    l: &NaturalLoop,
    reg: VirtualRegister,
) -> Option<(i128, i128)> {
    let header = func.blocks.iter().position(|b| b.id == l.header_id)?;
    // Control also comes from nowhere: from the start, or an exception.
    if header == 0 || func.blocks[header].is_landing_pad {
        return None;
    }
    let mut found: Option<(i128, i128)> = None;
    for (index, block) in func.blocks.iter().enumerate() {
        if l.block_ids.contains(&block.id) {
            continue;
        }
        if block.eh_landing_pad.as_deref() == Some(func.blocks[header].label.as_str()) {
            return None;
        }
        let Some(state) = starts[index].clone() else {
            continue;
        };
        for (low, high) in ranges::ranges_into(func, facts, index, state, header, reg) {
            let (low, high) = (i128::from(low), i128::from(high));
            found = Some(match found {
                Some((from, to)) => (from.min(low), to.max(high)),
                None => (low, high),
            });
        }
    }
    found
}
