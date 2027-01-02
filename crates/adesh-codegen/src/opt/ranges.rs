//! Checks that can never fail, removed.
//!
//! The pass follows the values that integer registers can have along every way
//! through a function, and three kinds of facts about them:
//!
//! - the smallest and the largest value of a register,
//! - that a register is another one plus a constant,
//! - that a register plus a constant is at most the length of an array.
//!
//! A conditional branch adds facts to both of its ways: after `i < n` was
//! true, `i` is not the largest integer, so `i + 1` does not overflow. A branch
//! that the facts decide is removed.
//!
//! Facts start out as strong as the first way into a block makes them and only
//! get weaker until nothing changes, so they hold on all ways, also around
//! loops. Registers are not in SSA form: a fact is dropped as soon as a
//! register it is about changes.
//!
//! The length of an array is a field of its storage header. Only the runtime
//! and stores to a field can change it, not stores to elements.

use crate::error::CodegenError;
use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    ConditionCode, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
    PhysicalRegister, RegisterClass, VirtualRegister,
};
use crate::opt::accumulators;
use crate::opt::dominance::DominatorTree;
use crate::opt::memory_effects::MemoryEffect;
use crate::opt::pass::MachinePass;
use std::collections::BTreeSet;

type Inst = MachineInstruction;
type Op = MachineOperand;
type Reg = VirtualRegister;

/// The length in `adesh_runtime::typed_array::ArrayHeader`.
pub(super) const LEN: i32 = 8;
/// The register with the result of a call.
const RESULT: PhysicalRegister = PhysicalRegister(0);
/// Changes of a block's facts after which they are only made weaker in large
/// steps.
const EXACT_VISITS: usize = 2;
/// How often facts are made more exact at the end.
const NARROWING: usize = 2;
/// With more limits than this, finding the ranges could take long.
const MAX_LIMITS: usize = 32;
/// Larger functions are left alone.
const MAX_BLOCKS: usize = 4000;

/// What a sum starts from.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Root {
    /// Zero.
    Constant,
    /// The value that the register has now.
    Register(Reg),
}

/// A root plus a constant, without overflow.
type Sum = (Root, i64);
/// The smallest and the largest value.
type Range = (i64, i64);
const ANY: Range = (i64::MIN, i64::MAX);

/// One side of a comparison.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Term {
    reg: Option<Reg>,
    range: Range,
    sum: Option<Sum>,
    /// The header, if this is the length in it.
    length_of: Option<Reg>,
}

impl Term {
    /// All the sums that the value is.
    fn sums(&self) -> impl Iterator<Item = Sum> + use<> {
        let (low, high) = self.range;
        let constant = (low == high).then_some((Root::Constant, low));
        let other = self.sum.filter(|(root, _)| *root != Root::Constant);
        constant.into_iter().chain(other)
    }

    fn constant(&self) -> Option<i64> {
        (self.range.0 == self.range.1).then_some(self.range.0)
    }
}

/// What the condition flags are about.
#[derive(Clone, PartialEq, Debug)]
enum Flags {
    Compare(Term, Term),
    /// The exact result of an operation on `reg`, which may not fit.
    Result {
        reg: Reg,
        range: (i128, i128),
        sum: Option<Sum>,
    },
}

/// A small map in one piece of memory: the facts are copied for every way out
/// of a block, and changed much less often.
#[derive(Clone, PartialEq, Debug)]
struct Sorted<K, V>(Vec<(K, V)>);

impl<K, V> Default for Sorted<K, V> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<K: Ord + Copy, V: Copy> Sorted<K, V> {
    fn find(&self, key: &K) -> Result<usize, usize> {
        self.0.binary_search_by(|(known, _)| known.cmp(key))
    }
    fn get(&self, key: &K) -> Option<&V> {
        self.find(key).ok().map(|at| &self.0[at].1)
    }
    fn insert(&mut self, key: K, value: V) {
        match self.find(&key) {
            Ok(at) => self.0[at].1 = value,
            Err(at) => self.0.insert(at, (key, value)),
        }
    }
    fn remove(&mut self, key: &K) {
        if let Ok(at) = self.find(key) {
            self.0.remove(at);
        }
    }
    fn retain(&mut self, mut keep: impl FnMut(&K, &mut V) -> bool) {
        self.0.retain_mut(|(key, value)| keep(key, value));
    }
    fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.0.iter().map(|(key, value)| (key, value))
    }
    fn clear(&mut self) {
        self.0.clear();
    }
}

/// Registers, one bit each.
#[derive(Clone, PartialEq, Default)]
struct RegSet(Vec<u64>);

impl RegSet {
    fn with_room(registers: usize) -> Self {
        Self(vec![0; registers.div_ceil(64)])
    }
    fn contains(&self, reg: Reg) -> bool {
        let word = self.0.get(reg.0 as usize / 64);
        word.is_some_and(|word| word >> (reg.0 % 64) & 1 != 0)
    }
    fn insert(&mut self, reg: Reg) {
        self.0[reg.0 as usize / 64] |= 1 << (reg.0 % 64);
    }
    fn remove(&mut self, reg: Reg) {
        self.0[reg.0 as usize / 64] &= !(1 << (reg.0 % 64));
    }
}

/// The facts at one point.
#[derive(Clone, PartialEq, Debug, Default)]
pub(super) struct State {
    ranges: Sorted<Reg, Range>,
    sums: Sorted<Reg, Sum>,
    /// `(root, header) -> k`: `root + k` is at most the length.
    lengths: Sorted<(Root, Reg), i64>,
    flags: Option<Flags>,
}

fn register(op: &Op) -> Option<Reg> {
    match op {
        Op::Register(MachineRegister::Virtual(reg)) => Some(*reg),
        _ => None,
    }
}

fn narrow(range: (i128, i128)) -> Option<Range> {
    Some((range.0.try_into().ok()?, range.1.try_into().ok()?))
}

impl State {
    pub(super) fn range(&self, reg: Reg) -> Range {
        self.ranges.get(&reg).copied().unwrap_or(ANY)
    }

    pub(super) fn sum(&self, reg: Reg) -> Sum {
        let (low, high) = self.range(reg);
        if low == high {
            return (Root::Constant, low);
        }
        self.symbol(reg)
    }

    /// The sum in terms of a register, also if the value is known: it may not
    /// be in the next round of a loop.
    fn symbol(&self, reg: Reg) -> Sum {
        let own = (Root::Register(reg), 0);
        self.sums.get(&reg).copied().unwrap_or(own)
    }

    fn term(&self, op: &Op, facts: &Facts) -> Term {
        let mut term = Term {
            reg: None,
            range: ANY,
            sum: None,
            length_of: None,
        };
        match op {
            Op::Immediate(value) => {
                term.range = (*value, *value);
                term.sum = Some((Root::Constant, *value));
            }
            Op::Register(MachineRegister::Virtual(reg)) if facts.is_word(*reg) => {
                term.reg = Some(*reg);
                term.range = self.range(*reg);
                term.sum = Some(self.symbol(*reg));
            }
            _ => {
                if let Some(header) = facts.length(op) {
                    term.range = (0, i64::MAX);
                    term.length_of = Some(self.header(header));
                }
            }
        }
        term
    }

    /// The register that stands for this header and its copies.
    pub(super) fn header(&self, reg: Reg) -> Reg {
        match self.sums.get(&reg) {
            Some((Root::Register(root), 0)) => *root,
            _ => reg,
        }
    }

    /// `reg` gets a new value.
    fn define(&mut self, reg: Reg, range: Range, sum: Option<Sum>) {
        // Its old value is the new one less `step`.
        let step = match sum {
            Some((Root::Register(root), step)) if root == reg => Some(step),
            _ => None,
        };
        let shift = |k: i64| k.checked_sub(step?);
        let own = Root::Register(reg);
        self.sums.remove(&reg);
        self.sums
            .retain(|_, (root, k)| *root != own || shift(*k).map(|shifted| *k = shifted).is_some());
        self.lengths.retain(|(root, header), k| {
            *header != reg && (*root != own || shift(*k).map(|shifted| *k = shifted).is_some())
        });
        if let Some(flags) = &self.flags {
            let about = |term: &Term| {
                term.reg == Some(reg)
                    || term.length_of == Some(reg)
                    || term.sum.is_some_and(|(root, _)| root == own)
            };
            let changed = match flags {
                Flags::Compare(lhs, rhs) => about(lhs) || about(rhs),
                Flags::Result { reg: of, sum, .. } => {
                    *of == reg || sum.is_some_and(|(root, _)| root == own)
                }
            };
            if changed {
                self.flags = None;
            }
        }
        if let Some(sum) = sum
            && step.is_none()
            // The range says so already.
            && sum.0 != Root::Constant
        {
            self.sums.insert(reg, sum);
        }
        if range == ANY {
            self.ranges.remove(&reg);
        } else {
            self.ranges.insert(reg, range);
        }
    }

    fn unknown(&mut self, reg: Reg) {
        self.define(reg, ANY, None);
    }

    /// Only what is known in both states. With `limits`, which are in order, a
    /// range that grows grows up to the next of them, or as far as possible.
    fn join(&mut self, other: &State, limits: Option<&[i64]>) -> bool {
        let widen = limits.is_some();
        let before = self.clone();
        self.ranges.retain(|reg, range| {
            let Some(&(low, high)) = other.ranges.get(reg) else {
                return false;
            };
            if low < range.0 {
                let next = |limits: &[i64]| {
                    let below = limits.partition_point(|limit| *limit <= low);
                    below.checked_sub(1).map_or(i64::MIN, |at| limits[at])
                };
                range.0 = limits.map_or(low, next);
            }
            if high > range.1 {
                let next = |limits: &[i64]| {
                    let below = limits.partition_point(|limit| *limit < high);
                    limits.get(below).copied().unwrap_or(i64::MAX)
                };
                range.1 = limits.map_or(high, next);
            }
            *range != ANY
        });
        self.sums
            .retain(|reg, sum| other.sums.get(reg) == Some(sum));
        self.lengths.retain(|key, k| {
            let Some(&found) = other.lengths.get(key) else {
                return false;
            };
            let is_weaker = found < *k;
            *k = found.min(*k);
            !(widen && is_weaker)
        });
        self.flags = None;
        *self != before
    }

    /// Whether `term + extra` is at most the length in `header`.
    fn fits(&self, term: &Term, extra: i64, header: Reg) -> bool {
        let known = |root: Root| match self.lengths.get(&(root, header)) {
            Some(k) => Some(*k),
            None => (root == Root::Constant).then_some(0),
        };
        let is_within = |(root, k): Sum| {
            known(root).is_some_and(|most| i128::from(k) + i128::from(extra) <= i128::from(most))
        };
        term.sum.is_some_and(is_within) || is_within((Root::Constant, term.range.1))
    }

    fn limit(&mut self, term: &Term, low: i128, high: i128) -> bool {
        let clamp = |v: i128| v.clamp(i64::MIN.into(), i64::MAX.into()) as i64;
        let mut apply = |reg: Reg, low: i64, high: i64| {
            let old = self.range(reg);
            let new = (old.0.max(low), old.1.min(high));
            if new.0 > new.1 {
                return false;
            }
            if new != ANY {
                self.ranges.insert(reg, new);
            }
            true
        };
        if let Some((Root::Register(root), k)) = term.sum
            && term.reg != Some(root)
            && !apply(
                root,
                clamp(low - i128::from(k)),
                clamp(high - i128::from(k)),
            )
        {
            return false;
        }
        match term.reg {
            Some(reg) => apply(reg, clamp(low), clamp(high)),
            None => i128::from(term.range.0) <= high && low <= i128::from(term.range.1),
        }
    }

    /// Add `a + gap <= b`. False if that cannot be.
    fn assume(&mut self, a: &Term, gap: i64, b: &Term) -> bool {
        let wide = i128::from;
        if let Some(header) = a.length_of
            && self.fits(b, 1 - gap, header)
        {
            return false;
        }
        // From here on `a + gap + slack` is at most the length in `header`.
        let mut bounds = Vec::new();
        if let Some(header) = b.length_of {
            bounds.push((header, 0));
        }
        for (root, k) in b.sums() {
            for (&(known, header), &most) in self.lengths.iter() {
                if known == root
                    && let Some(slack) = most.checked_sub(k)
                {
                    bounds.push((header, slack));
                }
            }
        }
        for (root, k) in a.sums() {
            for &(header, slack) in &bounds {
                let most = k.checked_add(gap).and_then(|k| k.checked_add(slack));
                if let Some(most) = most {
                    let old = self.lengths.get(&(root, header));
                    let best = old.map_or(most, |old| most.max(*old));
                    self.lengths.insert((root, header), best);
                }
            }
        }
        self.limit(a, wide(i64::MIN), wide(b.range.1) - wide(gap))
            && self.limit(b, wide(a.range.0) + wide(gap), wide(i64::MAX))
    }

    /// The facts where `cc` holds; `None` where it cannot hold.
    fn when(&self, cc: ConditionCode) -> Option<State> {
        use ConditionCode as C;
        let mut state = self.clone();
        let possible = match state.flags.take() {
            None => true,
            Some(Flags::Result { reg, range, sum }) => {
                let fits = narrow(range).is_some();
                let clamp = |v: i128| v.clamp(i64::MIN.into(), i64::MAX.into()) as i64;
                match cc {
                    C::Overflow => !fits,
                    C::NoOverflow => {
                        // `reg` has the exact result, which is in both ranges.
                        let limits = (clamp(range.0), clamp(range.1));
                        let known = i128::from(limits.0) >= range.0
                            && i128::from(limits.1) <= range.1
                            && limits.0 <= limits.1;
                        // What fits is known already.
                        if known && !fits {
                            state.define(reg, limits, sum);
                        }
                        known
                    }
                    _ => true,
                }
            }
            Some(Flags::Compare(a, b)) => {
                let positive = |term: &Term| term.range.0 >= 0;
                match cc {
                    C::LessThan => state.assume(&a, 1, &b),
                    C::LessOrEqual => state.assume(&a, 0, &b),
                    C::GreaterThan => state.assume(&b, 1, &a),
                    C::GreaterOrEqual => state.assume(&b, 0, &a),
                    C::Equal | C::Zero => state.assume(&a, 0, &b) && state.assume(&b, 0, &a),
                    C::NotEqual | C::NotZero => state.differ(&a, &b),
                    // Unsigned: a value below a positive one is positive too.
                    C::Below if positive(&b) => {
                        state.limit(&a, 0, i64::MAX.into()) && state.assume(&a, 1, &b)
                    }
                    C::BelowOrEqual if positive(&b) => {
                        state.limit(&a, 0, i64::MAX.into()) && state.assume(&a, 0, &b)
                    }
                    C::Above if positive(&a) => {
                        state.limit(&b, 0, i64::MAX.into()) && state.assume(&b, 1, &a)
                    }
                    C::AboveOrEqual if positive(&a) => {
                        state.limit(&b, 0, i64::MAX.into()) && state.assume(&b, 0, &a)
                    }
                    _ => true,
                }
            }
        };
        // The next branch may test the same flags.
        state.flags = match &self.flags {
            Some(Flags::Result { .. }) => None,
            other => other.clone(),
        };
        possible.then_some(state)
    }

    fn differ(&mut self, a: &Term, b: &Term) -> bool {
        for (this, other) in [(a, b), (b, a)] {
            let (value, high) = other.range;
            if value != high {
                continue;
            }
            let (mut low, mut high) = (i128::from(this.range.0), i128::from(this.range.1));
            if low == value.into() {
                low += 1;
            }
            if high == value.into() {
                high -= 1;
            }
            if low > high || !self.limit(this, low, high) {
                return false;
            }
        }
        true
    }

    /// If `inst` adds to a register: which one, its range before, and that of
    /// what is added.
    pub(super) fn growth(&self, inst: &Inst, facts: &Facts) -> Option<(Reg, Range, (i128, i128))> {
        let (Inst::Add { dst, src } | Inst::Sub { dst, src }) = inst else {
            return None;
        };
        let reg = register(dst).filter(|reg| facts.is_word(*reg) && register(src) != Some(*reg))?;
        let (low, high) = self.term(src, facts).range;
        let (low, high) = (i128::from(low), i128::from(high));
        let by = match inst {
            Inst::Add { .. } => (low, high),
            _ => (-high, -low),
        };
        Some((reg, self.range(reg), by))
    }

    /// The value after an operation whose exact result is known.
    fn result(&mut self, reg: Reg, range: (i128, i128), sum: Option<Sum>, sets_flags: bool) {
        match narrow(range) {
            Some(range) => self.define(reg, range, sum),
            None => self.unknown(reg),
        }
        if sets_flags {
            // After the change, a sum that starts from `reg` means nothing.
            let sum = sum.filter(|(root, _)| *root != Root::Register(reg));
            self.flags = Some(Flags::Result { reg, range, sum });
        }
    }

    fn step(&mut self, inst: &Inst, facts: &Facts) {
        if !inst.preserves_flags() {
            self.flags = None;
        }
        if facts.may_change_lengths(inst) {
            // A comparison with an old length says nothing about the new one.
            self.lengths.clear();
            self.flags = None;
        }
        let wide = |(low, high): Range| (i128::from(low), i128::from(high));
        let word = |op: &Op| register(op).filter(|reg| facts.is_word(*reg));
        match inst {
            Inst::Move { dst, src } | Inst::Load { dst, src, size: 8 } if word(dst).is_some() => {
                let reg = word(dst).expect("checked");
                let term = self.term(src, facts);
                if register(src) == Some(reg) {
                    return;
                }
                self.define(reg, term.range, term.sum);
                if let Some(header) = term.length_of.filter(|header| *header != reg) {
                    self.lengths.insert((Root::Register(reg), header), 0);
                }
                return;
            }
            Inst::Add { dst, src } | Inst::Sub { dst, src } if word(dst).is_some() => {
                let reg = word(dst).expect("checked");
                let (a, b) = (self.term(dst, facts), self.term(src, facts));
                let ((low, high), (from, to)) = (wide(a.range), wide(b.range));
                let is_add = matches!(inst, Inst::Add { .. });
                let range = match is_add {
                    true => (low + from, high + to),
                    false => (low - to, high - from),
                };
                let sum = match (a.sum, b.constant()) {
                    (Some((root, k)), Some(by)) => match is_add {
                        true => k.checked_add(by),
                        false => k.checked_sub(by),
                    }
                    .map(|k| (root, k)),
                    _ => match (a.constant(), b.sum) {
                        (Some(by), Some((root, k))) if is_add => {
                            k.checked_add(by).map(|k| (root, k))
                        }
                        _ => None,
                    },
                };
                self.result(reg, range, sum, true);
                return;
            }
            Inst::Mul { dst, src } if word(dst).is_some() => {
                let reg = word(dst).expect("checked");
                let (a, b) = (self.term(dst, facts), self.term(src, facts));
                let ((a, b), (c, d)) = (wide(a.range), wide(b.range));
                let corners = [a * c, a * d, b * c, b * d];
                let low = corners.into_iter().min().expect("four");
                let high = corners.into_iter().max().expect("four");
                self.result(reg, (low, high), None, true);
                return;
            }
            _ => {}
        }
        let mut found = None;
        if let Inst::And { dst, src }
        | Inst::Div { dst, src }
        | Inst::UDiv { dst, src }
        | Inst::Mod { dst, src }
        | Inst::UMod { dst, src }
        | Inst::Shr { dst, src }
        | Inst::Sar { dst, src } = inst
            && let Some(reg) = word(dst)
            && let (by, high) = self.term(src, facts).range
            && by == high
        {
            let (low, high) = self.range(reg);
            let range = match inst {
                Inst::And { .. } if by >= 0 => Some((0, if low >= 0 { by.min(high) } else { by })),
                Inst::Div { .. } if by > 0 => Some((low / by, high / by)),
                Inst::UDiv { .. } if by > 0 && low >= 0 => Some((low / by, high / by)),
                Inst::Mod { .. } | Inst::UMod { .. } if by > 0 && low >= 0 => {
                    Some((0, high.min(by - 1)))
                }
                Inst::Mod { .. } if by > 0 => Some((low.max(1 - by), high.clamp(0, by - 1))),
                Inst::UMod { .. } if by > 0 => Some((0, by - 1)),
                Inst::Shr { .. } if (1..64).contains(&by) && low < 0 => {
                    Some((0, (u64::MAX >> by) as i64))
                }
                Inst::Shr { .. } | Inst::Sar { .. } if (0..64).contains(&by) => {
                    Some((low >> by, high >> by))
                }
                _ => None,
            };
            found = range.map(|range| (reg, range));
        }
        // Neither OR nor XOR can set a bit above both operands. Their
        // numerical maximum alone is not a bound (8 | 7 is 15).
        if let Inst::Or { dst, src } | Inst::Xor { dst, src } = inst
            && let Some(reg) = word(dst)
            && let (low, high) = self.range(reg)
            && let (from, to) = self.term(src, facts).range
            && low >= 0
            && from >= 0
        {
            let bits = i64::BITS - high.max(to).leading_zeros();
            found = Some((reg, (0, ((1u64 << bits) - 1) as i64)));
        }
        if let Inst::SetCc { dst, .. } = inst
            && let Some(reg) = word(dst)
        {
            found = Some((reg, (0, 1)));
        }
        for reg in inst.clobbered_vregs() {
            self.unknown(reg);
        }
        if let Some((reg, range)) = found {
            self.define(reg, range, None);
        }
        if let Inst::Compare { lhs, rhs } | Inst::Test { lhs, rhs } = inst {
            let is_test = matches!(inst, Inst::Test { .. });
            let (a, mut b) = (self.term(lhs, facts), self.term(rhs, facts));
            if is_test {
                // `test r, r` sets the flags like `cmp r, 0`.
                if lhs != rhs || a.reg.is_none() {
                    return;
                }
                b = self.term(&Op::Immediate(0), facts);
            }
            let is_known = |term: &Term| term.sum.is_some() || term.length_of.is_some();
            if is_known(&a) && is_known(&b) {
                self.flags = Some(Flags::Compare(a, b));
            }
        }
    }
}

/// What holds everywhere in the function.
pub(super) struct Facts {
    /// Registers that have only part of a word, or no integer.
    others: RegSet,
    /// Registers that always have the address of an array header.
    pub(super) headers: HashSet<Reg>,
    /// Registers that occur in only one block.
    local: RegSet,
}

impl Facts {
    pub(super) fn new(func: &MachineFunction, frame_pointer: PhysicalRegister) -> Self {
        let classes = func.vreg_classes.iter();
        let not_integers = classes.filter(|(_, class)| **class != RegisterClass::Gpr);
        let widths = func.vreg_widths.iter();
        let parts = widths.filter(|(_, width)| **width != 8);
        let vectors = func.vreg_vector_types.keys();
        let others = not_integers.map(|(reg, _)| reg);
        let others = others.chain(parts.map(|(reg, _)| reg)).chain(vectors);

        let mut room = 0;
        for block in &func.blocks {
            for inst in &block.instructions {
                let all = virtual_uses(inst).chain(inst.clobbered_vregs());
                room = all.fold(room, |room, reg| room.max(reg.0 as usize + 1));
            }
        }
        // The block that each register was seen in, plus one.
        let mut blocks: Vec<usize> = vec![0; room];
        let mut local = RegSet::with_room(room);
        for (index, block) in func.blocks.iter().enumerate() {
            for inst in &block.instructions {
                for reg in virtual_uses(inst).chain(inst.clobbered_vregs()) {
                    let seen = &mut blocks[reg.0 as usize];
                    if *seen == 0 {
                        *seen = index + 1;
                        local.insert(reg);
                    } else if *seen != index + 1 {
                        local.remove(reg);
                    }
                }
            }
        }
        let mut not_words = RegSet::with_room(room);
        for reg in others.filter(|reg| (reg.0 as usize) < room) {
            not_words.insert(*reg);
        }
        Self {
            others: not_words,
            headers: headers(func, frame_pointer),
            local,
        }
    }

    /// The registers that something may still read, for the start of every
    /// block.
    fn live(&self, func: &MachineFunction, next: &[Vec<usize>], order: &[usize]) -> Vec<RegSet> {
        let words = self.local.0.len();
        // What a block reads before it sets it, and what it sets.
        let blocks: Vec<(RegSet, RegSet)> = (func.blocks.iter())
            .map(|block| {
                let mut reads = RegSet(vec![0; words]);
                let mut sets = RegSet(vec![0; words]);
                for inst in &block.instructions {
                    for reg in virtual_uses(inst).filter(|reg| !sets.contains(*reg)) {
                        reads.insert(reg);
                    }
                    for reg in inst.defs() {
                        if let MachineRegister::Virtual(reg) = reg
                            && (reg.0 as usize) < words * 64
                        {
                            sets.insert(reg);
                        }
                    }
                }
                (reads, sets)
            })
            .collect();
        let mut live: Vec<RegSet> = blocks.iter().map(|(reads, _)| reads.clone()).collect();
        let mut last_first: Vec<usize> = (0..func.blocks.len()).collect();
        last_first.sort_by_key(|index| std::cmp::Reverse(order[*index]));
        let mut changed = true;
        while changed {
            changed = false;
            for &index in &last_first {
                for word in 0..words {
                    let after = next[index]
                        .iter()
                        .fold(0, |all, to| all | live[*to].0[word]);
                    let new = live[index].0[word] | after & !blocks[index].1.0[word];
                    changed |= new != live[index].0[word];
                    live[index].0[word] = new;
                }
            }
        }
        live
    }

    fn is_word(&self, reg: Reg) -> bool {
        !self.others.contains(reg)
    }

    /// The header that `op` is the length of.
    pub(super) fn length(&self, op: &Op) -> Option<Reg> {
        match op {
            Op::Memory {
                base: MachineRegister::Virtual(base),
                offset: LEN,
                index: None,
            } => self.headers.contains(base).then_some(*base),
            _ => None,
        }
    }

    pub(super) fn may_change_lengths(&self, inst: &Inst) -> bool {
        if let Inst::Store { dst, .. } | Inst::Move { dst, .. } = inst {
            return match dst {
                Op::Register(_) | Op::StackSlot(_) => false,
                // Elements.
                Op::Memory { index: Some(_), .. } => false,
                Op::Memory {
                    base: MachineRegister::Virtual(base),
                    offset,
                    ..
                } => *offset == LEN || !self.headers.contains(base),
                _ => true,
            };
        }
        MemoryEffect::of_instruction(inst).may_write()
    }

    /// Forget what no other block can ask for.
    fn leave_block(&self, state: &mut State, live: &RegSet) {
        let is_local = |root: &Root| matches!(root, Root::Register(r) if self.local.contains(*r));
        state.ranges.retain(|reg, _| live.contains(*reg));
        // A register that nothing reads may still have the value of a sum that
        // is needed later.
        (state.sums).retain(|reg, (root, _)| !self.local.contains(*reg) && !is_local(root));
        // A register that is still read may be a copy of `header`.
        (state.lengths)
            .retain(|(root, header), _| !is_local(root) && !self.local.contains(*header));
        state.flags = None;
    }
}

/// The virtual registers that an instruction reads.
fn virtual_uses(inst: &Inst) -> impl Iterator<Item = Reg> + use<> {
    inst.uses().into_iter().filter_map(|reg| match reg {
        MachineRegister::Virtual(reg) => Some(reg),
        MachineRegister::Physical(_) => None,
    })
}

/// Where a register gets its value from.
#[derive(Clone, Copy, PartialEq)]
enum Source {
    /// A header that the runtime returned.
    Runtime,
    /// The empty header in the frame.
    Frame,
    Copy(Reg),
}

/// The registers that only ever get the address of an array header: from the
/// runtime, from each other, or that of the empty header in the frame.
fn headers(func: &MachineFunction, frame_pointer: PhysicalRegister) -> HashSet<Reg> {
    let physical = |reg| Op::Register(MachineRegister::Physical(reg));
    let (frame, result) = (physical(frame_pointer), physical(RESULT));
    let is_source = |inst: &Inst| matches!(inst, Inst::Call { target: Op::Symbol(name), .. } if super::array_headers::returns_array_header(name));
    // `None` if there is any other kind of source.
    let mut sources: HashMap<Reg, Option<Vec<Source>>> = HashMap::default();
    for block in &func.blocks {
        let insts = &block.instructions;
        for (at, inst) in insts.iter().enumerate() {
            let previous = at.checked_sub(1).map(|at| &insts[at]);
            for reg in inst.clobbered_vregs() {
                let own = Op::Register(MachineRegister::Virtual(reg));
                // `reg = frame; reg -= depth`, seen at either of the two.
                let is_empty_header = |first: Option<&Inst>, second: Option<&Inst>| {
                    matches!(first, Some(Inst::Move { dst, src }) if *dst == own && *src == frame)
                        && matches!(second, Some(Inst::Sub { dst, src: Op::Immediate(_) })
                            if *dst == own)
                };
                let source = match inst {
                    Inst::Move { src, .. } if *src == result && previous.is_some_and(is_source) => {
                        Some(Source::Runtime)
                    }
                    Inst::Move { src, .. } if register(src).is_some() => {
                        register(src).map(Source::Copy)
                    }
                    _ => (is_empty_header(Some(inst), insts.get(at + 1))
                        || is_empty_header(previous, Some(inst)))
                    .then_some(Source::Frame),
                };
                let list = sources.entry(reg).or_insert_with(|| Some(Vec::new()));
                match (list.as_mut(), source) {
                    (Some(list), Some(source)) => list.push(source),
                    _ => *list = None,
                }
            }
        }
    }
    let mut possible: HashMap<Reg, Vec<Source>> = sources
        .into_iter()
        .filter_map(|(reg, sources)| Some((reg, sources?)))
        .collect();
    loop {
        let known: HashSet<Reg> = possible.keys().copied().collect();
        possible.retain(|_, sources| {
            let is_address = |source: &Source| match source {
                Source::Copy(from) => known.contains(from),
                _ => true,
            };
            sources.iter().all(is_address)
        });
        if possible.len() == known.len() {
            break;
        }
    }
    // Other variables in the frame also have addresses. A header variable is
    // one that the runtime sets, too.
    let mut found: HashSet<Reg> = HashSet::default();
    loop {
        let before = found.len();
        for (reg, sources) in &possible {
            let is_header = |source: &Source| match source {
                Source::Runtime => true,
                Source::Copy(from) => found.contains(from),
                Source::Frame => false,
            };
            if sources.iter().any(is_header) {
                found.insert(*reg);
            }
        }
        if found.len() == before {
            return found;
        }
    }
}

/// Use comparison bounds and nonnegative masks as widening thresholds.
/// A mask lets a bitwise recurrence converge without losing its high bits.
fn limits(func: &MachineFunction) -> Vec<i64> {
    let mut found = BTreeSet::from([0]);
    for inst in func.blocks.iter().flat_map(|block| &block.instructions) {
        if let Inst::Compare {
            rhs: Op::Immediate(limit),
            ..
        } = inst
        {
            found.insert(*limit);
        }
        if let Inst::And {
            src: Op::Immediate(mask),
            ..
        } = inst
            && *mask >= 0
        {
            found.insert(*mask);
        }
        if found.len() > MAX_LIMITS {
            return vec![0];
        }
    }
    found.into_iter().collect()
}

/// The facts at the start of every block that can be reached.
pub(super) fn analyze(func: &MachineFunction, facts: &Facts) -> Option<Vec<Option<State>>> {
    if func.blocks.is_empty() || func.blocks.len() > MAX_BLOCKS {
        return None;
    }
    let labels = labels(func);
    // Nothing is known where control comes from the middle of a block.
    let pads: HashSet<&str> = func
        .blocks
        .iter()
        .filter_map(|block| block.eh_landing_pad.as_deref())
        .collect();
    let mut starts: Vec<Option<State>> = vec![None; func.blocks.len()];
    let mut visits = vec![0usize; func.blocks.len()];
    let order = order(func, &labels);
    let limits = limits(func);
    let next: Vec<Vec<usize>> = (0..func.blocks.len())
        .map(|index| successors(func, &labels, index))
        .collect();
    let live = facts.live(func, &next, &order);
    // Blocks whose facts may have been made weaker than they have to be.
    let mut weak = vec![false; func.blocks.len()];
    // The blocks to visit, by their place in the order.
    let mut queue = BTreeSet::from([(order[0], 0)]);
    starts[0] = Some(State::default());
    for (index, block) in func.blocks.iter().enumerate() {
        if index != 0 && (block.is_landing_pad || pads.contains(block.label.as_str())) {
            starts[index] = Some(State::default());
            queue.insert((order[index], index));
        }
    }
    while let Some((_, index)) = queue.pop_first() {
        let state = starts[index].clone()?;
        for (target, mut state) in edges(func, &labels, facts, index, state) {
            facts.leave_block(&mut state, &live[target]);
            let changed = match &mut starts[target] {
                Some(known) => {
                    // Every way around a loop goes back in the order once.
                    let is_back = order[target] <= order[index];
                    let widen = is_back && visits[target] > EXACT_VISITS;
                    weak[target] |= widen;
                    known.join(&state, widen.then_some(&limits))
                }
                empty => {
                    *empty = Some(state);
                    true
                }
            };
            if changed {
                visits[target] += 1;
                queue.insert((order[target], target));
            }
        }
    }
    // A limit that is tested at the end of a loop was passed in large steps.
    // What is known where control can come from holds where it goes, so one
    // more look at the ways into every block only finds more.
    let mut sources: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); func.blocks.len()];
    for (index, targets) in next.iter().enumerate() {
        for &target in targets {
            sources[target].insert(index);
        }
    }
    let mut sorted: Vec<usize> = (0..func.blocks.len()).collect();
    sorted.sort_by_key(|index| order[*index]);
    for _ in 0..NARROWING {
        for &index in &sorted {
            let block = &func.blocks[index];
            let is_entry = index == 0 || block.is_landing_pad;
            if !std::mem::take(&mut weak[index])
                || is_entry
                || pads.contains(block.label.as_str())
                || starts[index].is_none()
            {
                continue;
            }
            let mut better: Option<State> = None;
            for &source in &sources[index] {
                let Some(state) = starts[source].clone() else {
                    continue;
                };
                for (target, mut state) in edges(func, &labels, facts, source, state) {
                    if target != index {
                        continue;
                    }
                    facts.leave_block(&mut state, &live[index]);
                    match &mut better {
                        Some(known) => {
                            known.join(&state, None);
                        }
                        empty => *empty = Some(state),
                    }
                }
            }
            if starts[index] != better {
                starts[index] = better;
                for &target in &next[index] {
                    weak[target] = true;
                }
            }
        }
    }
    Some(starts)
}

fn labels(func: &MachineFunction) -> HashMap<&str, usize> {
    let blocks = func.blocks.iter().enumerate();
    blocks.map(|(i, b)| (b.label.as_str(), i)).collect()
}

/// Where control can go from a block, also by an exception.
fn successors(func: &MachineFunction, labels: &HashMap<&str, usize>, index: usize) -> Vec<usize> {
    let block = &func.blocks[index];
    let targets = block.instructions.iter().filter_map(|inst| match inst {
        Inst::Branch { target } | Inst::BranchCc { target, .. } => Some(target.as_str()),
        _ => None,
    });
    let targets = targets.chain(block.eh_landing_pad.as_deref());
    let mut next: Vec<usize> = targets.filter_map(|l| labels.get(l).copied()).collect();
    let last = block.instructions.last();
    if !matches!(last, Some(Inst::Branch { .. } | Inst::Return)) && index + 1 < func.blocks.len() {
        next.push(index + 1);
    }
    next
}

/// The place of every block in an order in which blocks come after those that
/// lead to them, except for the ways back in loops.
fn order(func: &MachineFunction, labels: &HashMap<&str, usize>) -> Vec<usize> {
    let next = |index: usize| successors(func, labels, index);
    let mut seen = vec![false; func.blocks.len()];
    let mut finished = Vec::new();
    for start in 0..func.blocks.len() {
        if std::mem::replace(&mut seen[start], true) {
            continue;
        }
        let mut path = vec![(start, next(start))];
        while let Some((index, rest)) = path.last_mut() {
            match rest.pop() {
                Some(to) => {
                    if !std::mem::replace(&mut seen[to], true) {
                        path.push((to, next(to)));
                    }
                }
                None => {
                    finished.push(*index);
                    path.pop();
                }
            }
        }
    }
    let mut order = vec![0; func.blocks.len()];
    for (place, index) in finished.into_iter().rev().enumerate() {
        order[index] = place;
    }
    order
}

/// Whether every cycle goes through the start of a loop, so that a block runs
/// at most once in each round of the innermost loop around it.
pub(super) fn is_reducible(func: &MachineFunction, dom: &DominatorTree) -> bool {
    let labels = labels(func);
    let order = order(func, &labels);
    func.blocks.iter().enumerate().all(|(index, block)| {
        let next = successors(func, &labels, index);
        next.into_iter()
            .filter(|to| order[*to] <= order[index])
            .all(|to| dom.dominates(func.blocks[to].id, block.id))
    })
}

/// Calls `each` with the facts on every way from one block to another.
pub(super) fn ways(
    func: &MachineFunction,
    facts: &Facts,
    starts: &[Option<State>],
    mut each: impl FnMut(usize, usize, State),
) {
    let labels = labels(func);
    for (from, state) in starts.iter().enumerate() {
        if let Some(state) = state {
            for (to, state) in edges(func, &labels, facts, from, state.clone()) {
                each(from, to, state);
            }
        }
    }
}

/// Where control goes from a block, with the facts there.
fn edges(
    func: &MachineFunction,
    labels: &HashMap<&str, usize>,
    facts: &Facts,
    index: usize,
    mut state: State,
) -> Vec<(usize, State)> {
    let mut found = Vec::new();
    for inst in &func.blocks[index].instructions {
        match inst {
            Inst::Branch { target } => {
                found.extend(labels.get(target.as_str()).map(|at| (*at, state)));
                return found;
            }
            Inst::BranchCc { cc, target } => {
                if let (Some(at), Some(state)) = (labels.get(target.as_str()), state.when(*cc)) {
                    found.push((*at, state));
                }
                match state.when(super::BranchOptimizationPass::invert_cc(*cc)) {
                    Some(next) => state = next,
                    None => return found,
                }
            }
            Inst::Return => return found,
            Inst::Custom { name, .. } if name == "tail_jmp" => return found,
            _ => state.step(inst, facts),
        }
    }
    if index + 1 < func.blocks.len() {
        found.push((index + 1, state));
    }
    found
}

/// Runs `visit` on every instruction that can be reached, with the facts
/// before it.
pub(super) fn walk(
    func: &MachineFunction,
    facts: &Facts,
    starts: &[Option<State>],
    mut visit: impl FnMut(usize, usize, &State),
) {
    for (index, start) in starts.iter().enumerate() {
        let Some(mut state) = start.clone() else {
            continue;
        };
        for (at, inst) in func.blocks[index].instructions.iter().enumerate() {
            visit(index, at, &state);
            match inst {
                Inst::BranchCc { cc, .. } => {
                    match state.when(super::BranchOptimizationPass::invert_cc(*cc)) {
                        Some(next) => state = next,
                        None => break,
                    }
                }
                Inst::Branch { .. } | Inst::Return => break,
                _ => state.step(inst, facts),
            }
        }
    }
}

/// Only for 64-bit targets whose arithmetic sets the overflow flag: x86-64.
pub struct RangePass {
    frame_pointer: PhysicalRegister,
}

impl RangePass {
    pub fn new(frame_pointer: PhysicalRegister) -> Self {
        Self { frame_pointer }
    }
}

enum Change {
    Remove,
    Replace(Inst),
    /// The branch is always taken.
    Jump(String),
}

impl MachinePass for RangePass {
    fn name(&self) -> &'static str {
        "Ranges"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let facts = Facts::new(func, self.frame_pointer);
        let Some(starts) = analyze(func, &facts) else {
            return Ok(false);
        };
        let live = func.flags_live_after();
        let sums = accumulators::that_fit(func, &facts, &starts);
        // Whether the flags that a branch reads are those of such a sum.
        let fits = |block: usize, at: usize| {
            let mut before = func.blocks[block].instructions[..at].iter();
            let last = before.rposition(|inst| !inst.preserves_flags());
            last.is_some_and(|last| sums.contains(&(block, last)))
        };
        let mut changes: Vec<(usize, usize, Change)> = Vec::new();
        walk(func, &facts, &starts, |block, at, state| {
            let change = match &func.blocks[block].instructions[at] {
                Inst::BranchCc { cc, target } => {
                    let inverse = super::BranchOptimizationPass::invert_cc(*cc);
                    if state.when(*cc).is_none()
                        || *cc == ConditionCode::Overflow && fits(block, at)
                    {
                        Some(Change::Remove)
                    } else if state.when(inverse).is_none() {
                        Some(Change::Jump(target.clone()))
                    } else {
                        None
                    }
                }
                // Division of positive numbers is simpler without signs.
                Inst::Div {
                    dst,
                    src: Op::Immediate(by),
                } if is_positive(state, dst, &facts) && *by > 0 => {
                    Some(Change::Replace(Inst::UDiv {
                        dst: dst.clone(),
                        src: Op::Immediate(*by),
                    }))
                }
                Inst::Mod {
                    dst,
                    src: Op::Immediate(by),
                } if is_positive(state, dst, &facts) && *by > 0 => {
                    Some(Change::Replace(Inst::UMod {
                        dst: dst.clone(),
                        src: Op::Immediate(*by),
                    }))
                }
                inst @ (Inst::Add { dst, src } | Inst::Sub { dst, src })
                    if !live[block][at] && matches!(src, Op::Immediate(_)) =>
                {
                    register(dst)
                        .filter(|reg| facts.is_word(*reg))
                        .and_then(|reg| same_value(state, inst, reg, &facts))
                        .map(|from| {
                            Change::Replace(Inst::Move {
                                dst: dst.clone(),
                                src: Op::Register(MachineRegister::Virtual(from)),
                            })
                        })
                }
                _ => None,
            };
            changes.extend(change.map(|change| (block, at, change)));
        });
        if changes.is_empty() {
            return Ok(false);
        }
        let mut touched = BTreeSet::new();
        for (block, at, change) in changes.into_iter().rev() {
            let insts = &mut func.blocks[block].instructions;
            match change {
                Change::Remove => {
                    insts.remove(at);
                    touched.insert(block);
                }
                Change::Jump(target) => {
                    insts.truncate(at);
                    insts.push(Inst::Branch { target });
                    touched.insert(block);
                }
                Change::Replace(inst) => insts[at] = inst,
            }
        }
        // Comparisons that nothing reads any more.
        let live = func.flags_live_after();
        for block in touched {
            let mut live = live[block].iter();
            func.blocks[block].instructions.retain(|inst| {
                let is_read = *live.next().expect("one for each");
                is_read || !matches!(inst, Inst::Compare { .. } | Inst::Test { .. })
            });
        }
        func.rebuild_cfg();
        Ok(true)
    }
}

fn is_positive(state: &State, op: &Op, facts: &Facts) -> bool {
    register(op).is_some_and(|reg| facts.is_word(reg) && state.range(reg).0 >= 0)
}

/// Another register that already has the result of `inst`.
fn same_value(state: &State, inst: &Inst, reg: Reg, facts: &Facts) -> Option<Reg> {
    let mut after = state.clone();
    after.step(inst, facts);
    // The sum is that of the values before, which others are compared with.
    let mut fresh = state.clone();
    let (root, k) = state.symbol(reg);
    let (Inst::Add {
        src: Op::Immediate(by),
        ..
    }
    | Inst::Sub {
        src: Op::Immediate(by),
        ..
    }) = inst
    else {
        return None;
    };
    let by = match inst {
        Inst::Add { .. } => *by,
        _ => by.checked_neg()?,
    };
    // Only if the sum did not overflow.
    if !matches!(&after.flags, Some(Flags::Result { range, .. }) if narrow(*range).is_some()) {
        return None;
    }
    let wanted = (root, k.checked_add(by)?);
    if matches!(wanted.0, Root::Constant) || by == 0 {
        return None;
    }
    fresh.sums.remove(&reg);
    let copy = fresh.sums.iter().find(|(_, sum)| **sum == wanted);
    let copy = copy.map(|(other, _)| *other);
    let root = match wanted {
        (Root::Register(root), 0) if root != reg => Some(root),
        _ => None,
    };
    copy.or(root).filter(|other| facts.is_word(*other))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::MachineBlock;

    const FRAME: PhysicalRegister = PhysicalRegister(5);
    /// The header of an array; the other registers are free.
    const HEADER: u32 = 0;

    fn mov(dst: u32, src: Op) -> Inst {
        Inst::Move {
            dst: Op::reg(dst),
            src,
        }
    }
    fn add(dst: u32, by: i64) -> Inst {
        Inst::Add {
            dst: Op::reg(dst),
            src: Op::imm(by),
        }
    }
    fn cmp(lhs: u32, rhs: Op) -> Inst {
        Inst::Compare {
            lhs: Op::reg(lhs),
            rhs,
        }
    }
    fn branch(cc: ConditionCode, target: &str) -> Inst {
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
    fn length() -> Op {
        Op::Memory {
            base: MachineRegister::Virtual(VirtualRegister(HEADER)),
            offset: LEN,
            index: None,
        }
    }
    /// A bounds check that leaves for `fail<n>`.
    fn check(index: u32, n: u32) -> [Inst; 2] {
        [
            cmp(index, length()),
            branch(ConditionCode::AboveOrEqual, &format!("fail{n}")),
        ]
    }
    fn store(base: u32, offset: i32, index: Option<u32>) -> Inst {
        Inst::Store {
            dst: Op::Memory {
                base: MachineRegister::Virtual(VirtualRegister(base)),
                offset,
                index: index.map(|index| (MachineRegister::Virtual(VirtualRegister(index)), 8)),
            },
            src: Op::reg(9),
            size: 8,
        }
    }

    /// The branches that are left in a function that starts with an array
    /// header in register 0. Every `fail<n>` returns.
    fn left(blocks: Vec<(&str, Vec<Inst>)>) -> Vec<String> {
        let mut func = MachineFunction::new("f");
        for _ in 0..12 {
            func.alloc_vreg();
        }
        func.blocks[0].instructions = vec![
            Inst::Call {
                target: Op::Symbol("adesh_rt_array_view".into()),
                num_args: 0,
            },
            mov(HEADER, Op::Register(MachineRegister::Physical(RESULT))),
            jump(blocks[0].0),
        ];
        for (label, insts) in blocks {
            let mut block = MachineBlock::new(0, label);
            block.instructions = insts;
            func.blocks.push(block);
        }
        for n in 0..9 {
            let mut block = MachineBlock::new(0, format!("fail{n}"));
            block.instructions = vec![Inst::Return];
            func.blocks.push(block);
        }
        for (id, block) in func.blocks.iter_mut().enumerate() {
            block.id = id as u32;
        }
        func.split_side_exits();
        func.rebuild_cfg();
        RangePass::new(FRAME).run_on_function(&mut func).unwrap();
        let insts = func.blocks.iter().flat_map(|block| &block.instructions);
        insts
            .filter_map(|inst| match inst {
                Inst::BranchCc { target, .. } => Some(target.clone()),
                _ => None,
            })
            .collect()
    }

    fn straight(insts: impl IntoIterator<Item = Vec<Inst>>) -> Vec<String> {
        let mut insts: Vec<Inst> = insts.into_iter().flatten().collect();
        insts.push(Inst::Return);
        left(vec![("body", insts)])
    }

    #[test]
    fn plain_array_sources_identify_headers_but_not_ordinary_calls() {
        for (name, expected) in [
            ("aot_plain_array_view", true),
            ("aot_plain_array_grow", true),
            ("aot_plain_array_push", false),
        ] {
            let mut func = MachineFunction::new("f");
            let header = func.alloc_vreg();
            func.blocks[0].instructions = vec![
                Inst::Call {
                    target: Op::Symbol(name.into()),
                    num_args: 2,
                },
                mov(header.0, Op::Register(MachineRegister::Physical(RESULT))),
                Inst::Return,
            ];
            assert_eq!(headers(&func, FRAME).contains(&header), expected, "{name}");
        }
    }

    #[test]
    fn a_check_is_not_repeated() {
        let twice = straight([
            check(1, 0).into(),
            vec![store(2, 0, Some(1))],
            check(1, 1).into(),
        ]);
        assert_eq!(twice, ["fail0"]);
    }

    #[test]
    fn a_smaller_index_needs_its_own_check_unless_it_is_positive() {
        // `i + 1` is within the array, which says nothing about a negative `i`.
        let next = vec![
            mov(2, Op::reg(1)),
            add(2, 1),
            branch(ConditionCode::Overflow, "fail2"),
        ];
        let unknown = straight([next.clone(), check(2, 0).into(), check(1, 1).into()]);
        assert_eq!(unknown, ["fail2", "fail0", "fail1"]);
        let sign = vec![cmp(1, Op::imm(0)), branch(ConditionCode::LessThan, "fail3")];
        let positive = straight([sign, next.clone(), check(2, 0).into(), check(1, 1).into()]);
        assert_eq!(positive, ["fail3", "fail2", "fail0"]);
        // The other way round, `i + 1` may be the length.
        let larger = straight([check(1, 1).into(), next, check(2, 0).into()]);
        assert_eq!(larger, ["fail1", "fail0"]);
    }

    #[test]
    fn what_may_change_the_length_ends_what_is_known() {
        for change in [
            store(HEADER, LEN, None),
            store(3, 16, None),
            Inst::Call {
                target: Op::Symbol("push".into()),
                num_args: 0,
            },
        ] {
            let checks = straight([check(1, 0).into(), vec![change], check(1, 1).into()]);
            assert_eq!(checks, ["fail0", "fail1"]);
        }
        // Another index, and another array.
        let index = straight([check(1, 0).into(), vec![add(1, 1)], check(1, 1).into()]);
        assert_eq!(index, ["fail0", "fail1"]);
        let source = [
            Inst::Call {
                target: Op::Symbol("adesh_rt_array_view".into()),
                num_args: 0,
            },
            mov(HEADER, Op::Register(MachineRegister::Physical(RESULT))),
        ];
        let array = straight([check(1, 0).into(), source.into(), check(1, 1).into()]);
        assert_eq!(array, ["fail0", "fail1"]);
    }

    /// `for (i = first; i < limit; i += step) { body }`
    fn counted(first: Op, limit: Op, step: i64, body: Vec<Inst>) -> Vec<String> {
        let mut body = body;
        body.extend([
            add(1, step),
            branch(ConditionCode::Overflow, "fail8"),
            jump("loop"),
        ]);
        left(vec![
            (
                "before",
                vec![mov(1, first), mov(4, length()), jump("loop")],
            ),
            (
                "loop",
                vec![
                    cmp(1, limit),
                    branch(ConditionCode::GreaterOrEqual, "fail7"),
                    jump("body"),
                ],
            ),
            ("body", body),
        ])
    }

    #[test]
    fn a_loop_up_to_the_length_needs_no_checks() {
        assert_eq!(
            counted(Op::imm(0), Op::reg(4), 1, check(1, 0).into()),
            ["fail7"]
        );
        // The index may start below zero, or goes past the limit.
        assert_eq!(
            counted(Op::reg(6), Op::reg(4), 1, check(1, 0).into()),
            ["fail7", "fail0"]
        );
        let next = [vec![mov(2, Op::reg(1)), add(2, 1)], check(2, 0).into()].concat();
        assert_eq!(counted(Op::imm(0), Op::reg(4), 1, next), ["fail7", "fail0"]);
        // The limit is another number.
        assert_eq!(
            counted(Op::imm(0), Op::reg(5), 1, check(1, 0).into()),
            ["fail7", "fail0"]
        );
        // The array may become shorter on the way.
        let shrink = [check(1, 0).into(), vec![store(HEADER, LEN, None)]].concat();
        assert_eq!(
            counted(Op::imm(0), Op::reg(4), 1, shrink),
            ["fail7", "fail0"]
        );
    }

    fn masked(mask: i64) -> Vec<Inst> {
        let and = Inst::And {
            dst: Op::reg(3),
            src: Op::imm(mask),
        };
        vec![mov(3, Op::reg(7)), and]
    }

    #[test]
    fn a_mask_bounds_a_growing_value_at_a_loop_join() {
        let checks = |mask| {
            left(vec![
                (
                    "before",
                    vec![mov(2, Op::imm(1)), mov(3, Op::imm(3)), jump("loop")],
                ),
                (
                    "loop",
                    vec![
                        Inst::Add {
                            dst: Op::reg(2),
                            src: Op::reg(3),
                        },
                        branch(ConditionCode::Overflow, "fail1"),
                        Inst::And {
                            dst: Op::reg(2),
                            src: Op::imm(mask),
                        },
                        Inst::Xor {
                            dst: Op::reg(3),
                            src: Op::reg(2),
                        },
                        jump("loop"),
                    ],
                ),
            ])
        };
        assert!(checks(65535).is_empty());
        assert_eq!(checks(i64::MAX), ["fail1"]);
    }

    #[test]
    fn bitwise_bounds_keep_the_first_possible_overflow() {
        for op in [
            Inst::Xor {
                dst: Op::reg(3),
                src: Op::reg(4),
            },
            Inst::Or {
                dst: Op::reg(3),
                src: Op::reg(4),
            },
        ] {
            let checks = |mask, by| {
                straight([
                    masked(8),
                    vec![
                        mov(4, Op::reg(6)),
                        Inst::And {
                            dst: Op::reg(4),
                            src: Op::imm(mask),
                        },
                        op.clone(),
                        add(3, by),
                        branch(ConditionCode::Overflow, "fail1"),
                    ],
                ])
            };
            // 8 and 7 can set all four low bits together.
            assert!(checks(7, i64::MAX - 15).is_empty());
            assert_eq!(checks(7, i64::MAX - 14), ["fail1"]);
            assert_eq!(checks(-1, 1), ["fail1"]);
            assert_eq!(checks(i64::MAX, 1), ["fail1"]);
        }
    }

    #[test]
    fn a_sum_of_small_numbers_in_a_bounded_loop_fits() {
        let start = |insts: Vec<Inst>, limit: Op, mask: i64, extra: Vec<Inst>| {
            let mut body = masked(mask);
            body.push(Inst::Add {
                dst: Op::reg(2),
                src: Op::reg(3),
            });
            body.push(branch(ConditionCode::Overflow, "fail1"));
            body.extend(extra);
            body.extend([
                add(1, 1),
                branch(ConditionCode::Overflow, "fail8"),
                jump("loop"),
            ]);
            let mut before = insts;
            before.extend([mov(1, Op::imm(0)), jump("loop")]);
            let head = vec![
                cmp(1, limit),
                branch(ConditionCode::GreaterOrEqual, "fail7"),
                jump("body"),
            ];
            left(vec![("before", before), ("loop", head), ("body", body)])
        };
        let zero = || vec![mov(2, Op::imm(0))];
        assert_eq!(start(zero(), Op::imm(1000), 3, vec![]), ["fail7"]);
        // It is unknown before the loop.
        assert_eq!(start(vec![], Op::imm(1000), 3, vec![]), ["fail7", "fail1"]);
        // The rounds are not known, or the numbers are too large.
        assert_eq!(start(zero(), Op::reg(5), 3, vec![]), ["fail7", "fail1"]);
        assert_eq!(
            start(zero(), Op::imm(1000), i64::MAX, vec![]),
            ["fail7", "fail1"]
        );
        // It starts too close to the end.
        let close = vec![mov(2, Op::imm(i64::MAX - 2000))];
        assert_eq!(start(close, Op::imm(1000), 3, vec![]), ["fail7", "fail1"]);
        // Something else happens to it, or to the counter.
        let other = vec![mov(2, Op::reg(6))];
        assert_eq!(start(zero(), Op::imm(1000), 3, other), ["fail7", "fail1"]);
        let back = vec![mov(1, Op::reg(6))];
        assert_eq!(
            start(zero(), Op::imm(1000), 3, back),
            ["fail7", "fail1", "fail8"]
        );
    }

    /// As the lowering unrolls a loop, with the test at its end.
    #[test]
    fn a_loop_with_several_steps_in_each_round_is_bounded() {
        let unrolled = |last: i64, second: i64| {
            let sum = || {
                let add = Inst::Add {
                    dst: Op::reg(2),
                    src: Op::reg(3),
                };
                let mut insts = masked(3);
                insts.extend([add, branch(ConditionCode::Overflow, "fail1")]);
                insts
            };
            let next = vec![
                mov(5, Op::reg(1)),
                add(5, 7),
                branch(ConditionCode::Overflow, "fail2"),
            ];
            let test = vec![
                cmp(1, Op::imm(last)),
                branch(ConditionCode::LessOrEqual, "loop"),
                jump("fail7"),
            ];
            let body = [
                sum(),
                next,
                vec![add(1, 1)],
                sum(),
                vec![add(1, second)],
                test,
            ];
            left(vec![
                (
                    "before",
                    vec![mov(2, Op::imm(0)), mov(1, Op::imm(0)), jump("loop")],
                ),
                ("loop", body.concat()),
            ])
        };
        assert_eq!(unrolled(996, 1), ["loop"]);
        // The counter ends every round at zero, so they do not end.
        assert_eq!(unrolled(996, -1), ["fail1", "fail1"]);
        assert_eq!(
            unrolled(i64::MAX - 1, 1),
            ["fail1", "fail2", "fail1", "loop"]
        );
    }

    #[test]
    fn a_sum_in_nested_loops_counts_the_rounds_of_both() {
        let nested = |outer: i64, inner: i64, mask: i64| {
            let mut body = masked(mask);
            body.push(Inst::Add {
                dst: Op::reg(2),
                src: Op::reg(3),
            });
            body.extend([
                branch(ConditionCode::Overflow, "fail1"),
                add(4, 1),
                jump("inner"),
            ]);
            let test = |reg: u32, limit: i64, out: &str, next: &str| {
                vec![
                    cmp(reg, Op::imm(limit)),
                    branch(ConditionCode::GreaterOrEqual, out),
                    jump(next),
                ]
            };
            left(vec![
                (
                    "before",
                    vec![mov(2, Op::imm(0)), mov(1, Op::imm(0)), jump("outer")],
                ),
                ("outer", test(1, outer, "fail7", "start")),
                ("start", vec![mov(4, Op::imm(0)), jump("inner")]),
                ("inner", test(4, inner, "next", "body")),
                ("body", body),
                ("next", vec![add(1, 1), jump("outer")]),
            ])
        };
        assert_eq!(nested(4500, 4500, 1), ["fail7", "next"]);
        // The sum of either loop alone would fit.
        let large = 1 << 31;
        assert_eq!(nested(large, large, 1), ["fail7", "next"]);
        assert_eq!(nested(large, large, 7), ["fail7", "next", "fail1"]);
    }

    #[test]
    fn counters_overflow_only_with_larger_steps() {
        assert_eq!(counted(Op::imm(0), Op::reg(5), 1, vec![]), ["fail7"]);
        assert_eq!(
            counted(Op::imm(0), Op::reg(5), 2, vec![]),
            ["fail7", "fail8"]
        );
        assert_eq!(counted(Op::imm(0), Op::imm(1000), 2, vec![]), ["fail7"]);
    }

    #[test]
    fn unsigned_comparisons_with_unknown_numbers_say_little() {
        // `i` below `n` as unsigned numbers: `i` may be anything.
        let checks = straight([
            vec![
                cmp(1, Op::reg(2)),
                branch(ConditionCode::AboveOrEqual, "fail0"),
            ],
            vec![cmp(1, Op::imm(0)), branch(ConditionCode::LessThan, "fail1")],
        ]);
        assert_eq!(checks, ["fail0", "fail1"]);
    }

    #[test]
    fn a_result_that_overflowed_is_unknown() {
        // Without a check, the sum wraps around.
        let checks = straight([
            vec![cmp(1, Op::imm(0)), branch(ConditionCode::LessThan, "fail0")],
            vec![
                add(1, 1),
                cmp(1, Op::imm(0)),
                branch(ConditionCode::LessThan, "fail1"),
            ],
        ]);
        assert_eq!(checks, ["fail0", "fail1"]);
    }
}
