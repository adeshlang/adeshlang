//! Loop optimizations on Cranelift IR before Cranelift compiles it.
//!
//! Integer arithmetic raises an error on overflow, so every addition comes
//! with a branch. [`optimize`] follows the ranges of integers and removes the
//! branches that are never taken, and then moves the test of a loop from its
//! start to its end, which saves a jump in every round. Cranelift itself does
//! neither.

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::entity::SecondaryMap;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::condcodes::{CondCode, IntCC};
use cranelift_codegen::ir::{
    Block, BlockArg, Function, Inst, InstBuilder, InstructionData, Opcode, Type, Value, ValueDef,
    types,
};
use cranelift_codegen::loop_analysis::{Loop, LoopAnalysis};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Functions with more values than this are left as they are.
const MAX_VALUES: usize = 50_000;
/// How often a range may grow before it jumps to the next limit.
const GROWTHS: u8 = 2;
/// Rounds over the function before the analysis gives up.
const MAX_ROUNDS: usize = 60;
/// How many dominating blocks are asked for conditions.
const MAX_CONDITIONS: usize = 64;
/// The most instructions a loop test may have to be copied to the end.
const MAX_TEST: usize = 8;

/// Removes overflow checks and comparisons whose result is known, and rotates
/// loops.
pub fn optimize(func: &mut Function) {
    if func.dfg.num_values() > MAX_VALUES {
        return;
    }
    func.dfg.resolve_all_aliases();
    remove_known_checks(func);
    rotate_loops(func);
}

/// The integers from `.0` to `.1`, both included. Wide enough that sums and
/// products of two ranges of 64-bit integers are exact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range(i128, i128);

impl Range {
    fn of_type(ty: Type) -> Self {
        let bits = ty.bits().clamp(1, 64);
        Self(-(1 << (bits - 1)), (1 << (bits - 1)) - 1)
    }
    fn join(self, other: Self) -> Self {
        Self(self.0.min(other.0), self.1.max(other.1))
    }
    /// The common part, or `self` if there is none: the code cannot run then.
    fn meet(self, other: Self) -> Self {
        let both = Self(self.0.max(other.0), self.1.min(other.1));
        if both.0 <= both.1 { both } else { self }
    }
    fn within(self, other: Self) -> bool {
        self.0 >= other.0 && self.1 <= other.1
    }
    fn plus(self, other: Self) -> Self {
        Self(
            self.0.saturating_add(other.0),
            self.1.saturating_add(other.1),
        )
    }
    fn minus(self, other: Self) -> Self {
        self.plus(Self(other.1.saturating_neg(), other.0.saturating_neg()))
    }
    fn times(self, other: Self) -> Self {
        let all = [
            self.0.saturating_mul(other.0),
            self.0.saturating_mul(other.1),
            self.1.saturating_mul(other.0),
            self.1.saturating_mul(other.1),
        ];
        Self(
            all.iter().copied().fold(i128::MAX, i128::min),
            all.iter().copied().fold(i128::MIN, i128::max),
        )
    }
    /// Whether `self cc other` is the same for all their numbers.
    fn compare(self, cc: IntCC, other: Self) -> Option<bool> {
        let decide = |yes, no| {
            if yes {
                Some(true)
            } else if no {
                Some(false)
            } else {
                None
            }
        };
        match cc {
            IntCC::SignedLessThan => decide(self.1 < other.0, self.0 >= other.1),
            IntCC::SignedLessThanOrEqual => decide(self.1 <= other.0, self.0 > other.1),
            IntCC::SignedGreaterThan => decide(self.0 > other.1, self.1 <= other.0),
            IntCC::SignedGreaterThanOrEqual => decide(self.0 >= other.1, self.1 < other.0),
            IntCC::Equal => decide(
                self.0 == self.1 && self == other,
                self.1 < other.0 || self.0 > other.1,
            ),
            IntCC::NotEqual => self.compare(IntCC::Equal, other).map(|same| !same),
            // For numbers that are not negative, both orders are the same.
            _ if self.0 >= 0 && other.0 >= 0 => match cc {
                IntCC::UnsignedLessThan => self.compare(IntCC::SignedLessThan, other),
                IntCC::UnsignedLessThanOrEqual => self.compare(IntCC::SignedLessThanOrEqual, other),
                IntCC::UnsignedGreaterThan => self.compare(IntCC::SignedGreaterThan, other),
                IntCC::UnsignedGreaterThanOrEqual => {
                    self.compare(IntCC::SignedGreaterThanOrEqual, other)
                }
                _ => None,
            },
            _ => None,
        }
    }
    /// The numbers of `self` for which `self cc other` can be true.
    fn assume(self, cc: IntCC, other: Self) -> Self {
        let allowed = match cc {
            IntCC::SignedLessThan => Self(i128::MIN, other.1 - 1),
            IntCC::SignedLessThanOrEqual => Self(i128::MIN, other.1),
            IntCC::SignedGreaterThan => Self(other.0 + 1, i128::MAX),
            IntCC::SignedGreaterThanOrEqual => Self(other.0, i128::MAX),
            IntCC::Equal => other,
            _ => return self,
        };
        self.meet(allowed)
    }
}

/// The number that an immediate stands for in an operation on `ty`: the bits
/// above the type do not count.
fn immediate(bits: i64, ty: Type) -> Range {
    let unused = 64 - ty.bits().clamp(1, 64);
    let number = i128::from((bits << unused) >> unused);
    Range(number, number)
}

/// What a value is, as far as ranges are concerned.
enum Shape {
    Add(Value, Value),
    Sub(Value, Value),
    Other,
}

fn shape(func: &Function, value: Value) -> Shape {
    if let ValueDef::Result(inst, 0) = func.dfg.value_def(value)
        && let InstructionData::Binary { opcode, args } = func.dfg.insts[inst]
    {
        match opcode {
            Opcode::Iadd | Opcode::SaddOverflow => return Shape::Add(args[0], args[1]),
            Opcode::Isub | Opcode::SsubOverflow => return Shape::Sub(args[0], args[1]),
            _ => {}
        }
    }
    Shape::Other
}

/// `.1 .0 .2` is true.
#[derive(Clone, Copy)]
struct Condition(IntCC, Side, Side);

struct Facts<'a> {
    func: &'a Function,
    cfg: ControlFlowGraph,
    dom: DominatorTree,
    order: Vec<Block>,
    ranges: SecondaryMap<Value, Option<Range>>,
    /// What is true in a block because of the only branch that leads there,
    /// and the next block above it that has such a condition.
    conditions: SecondaryMap<Block, Option<Condition>>,
    above: SecondaryMap<Block, Option<Block>>,
    /// The branches of reachable blocks that pass a value for a parameter:
    /// the block, the value, and what is true if the branch is taken. `None`
    /// if something else than a value is passed.
    passed: SecondaryMap<Value, Option<Vec<Passed>>>,
}

type Passed = (Block, Value, Option<Condition>);

impl<'a> Facts<'a> {
    fn new(func: &'a Function) -> Self {
        let cfg = ControlFlowGraph::with_function(func);
        let dom = DominatorTree::with_function(func, &cfg);
        let order: Vec<Block> = dom.cfg_rpo().copied().collect();
        let mut facts = Self {
            func,
            cfg,
            dom,
            order,
            ranges: SecondaryMap::new(),
            conditions: SecondaryMap::new(),
            above: SecondaryMap::new(),
            passed: SecondaryMap::new(),
        };
        for at in 0..facts.order.len() {
            let block = facts.order[at];
            let mut preds = facts.cfg.pred_iter(block);
            if let (Some(pred), None) = (preds.next(), preds.next()) {
                facts.conditions[block] = facts.taken(pred.inst, block);
            }
            // Dominators come earlier in this order.
            facts.above[block] = facts.dom.idom(block).and_then(|up| {
                let holds = facts.conditions[up].is_some();
                if holds { Some(up) } else { facts.above[up] }
            });
            for (num, &param) in func.dfg.block_params(block).iter().enumerate() {
                facts.passed[param] = facts.incoming(block, num);
            }
        }
        facts
    }

    /// What is true if the branch `inst` goes to `block`.
    fn taken(&self, inst: Inst, block: Block) -> Option<Condition> {
        let InstructionData::Brif { arg, blocks, .. } = &self.func.dfg.insts[inst] else {
            return None;
        };
        let lists = &self.func.dfg.value_lists;
        let (yes, no) = (blocks[0].block(lists), blocks[1].block(lists));
        if yes == no {
            return None;
        }
        let (mut condition, mut holds) = (*arg, yes == block);
        // Conditions are often compared with zero, more than once.
        for _ in 0..4 {
            let (cc, left, right) = self.comparison(condition)?;
            if let Side::Value(inner) = left
                && self.comparison(inner).is_some()
                && right == Side::Number(0)
                && matches!(cc, IntCC::Equal | IntCC::NotEqual)
            {
                holds = holds == (cc == IntCC::NotEqual);
                condition = inner;
                continue;
            }
            let cc = if holds { cc } else { cc.complement() };
            return Some(Condition(cc, left, right));
        }
        None
    }

    fn full(&self, value: Value) -> Range {
        Range::of_type(self.func.dfg.value_type(value))
    }

    fn range(&self, value: Value) -> Range {
        let full = self.full(value);
        self.ranges[value].unwrap_or(full)
    }

    fn incoming(&self, block: Block, num: usize) -> Option<Vec<Passed>> {
        let mut all: Vec<Passed> = Vec::new();
        for pred in self.cfg.pred_iter(block) {
            if !self.dom.is_reachable(pred.block) {
                continue;
            }
            let data = &self.func.dfg.insts[pred.inst];
            for call in
                data.branch_destination(&self.func.dfg.jump_tables, &self.func.dfg.exception_tables)
            {
                if call.block(&self.func.dfg.value_lists) != block {
                    continue;
                }
                let BlockArg::Value(value) = call.args(&self.func.dfg.value_lists).nth(num)? else {
                    return None;
                };
                if !all.iter().any(|(b, v, _)| (*b, *v) == (pred.block, value)) {
                    all.push((pred.block, value, self.taken(pred.inst, block)));
                }
            }
        }
        Some(all)
    }

    /// The range of `value` in `block`, with the conditions that led there.
    fn range_in(&self, value: Value, block: Block) -> Range {
        let mut range = self.range(value);
        if range.0 == range.1 {
            return range;
        }
        let mut at = Some(block);
        for _ in 0..MAX_CONDITIONS {
            let Some(here) = at else { break };
            if let Some(condition) = self.conditions[here] {
                range = self.assume(range, value, condition);
            }
            at = self.above[here];
        }
        range
    }

    /// `range` of `value` where `condition` is true.
    fn assume(&self, mut range: Range, value: Value, condition: Condition) -> Range {
        let Condition(cc, left, right) = condition;
        if left == Side::Value(value) {
            range = range.assume(cc, self.side(right));
        }
        if right == Side::Value(value) {
            range = range.assume(cc.swap_args(), self.side(left));
        }
        range
    }

    fn comparison(&self, value: Value) -> Option<(IntCC, Side, Side)> {
        let ValueDef::Result(inst, _) = self.func.dfg.value_def(value) else {
            return None;
        };
        match self.func.dfg.insts[inst] {
            InstructionData::IntCompare { cond, args, .. } => {
                Some((cond, self.known_side(args[0]), self.known_side(args[1])))
            }
            InstructionData::IntCompareImm { cond, arg, imm, .. } => {
                let number = immediate(imm.bits(), self.func.dfg.value_type(arg));
                Some((cond, Side::Value(arg), Side::Number(number.0)))
            }
            _ => None,
        }
    }

    fn known_side(&self, value: Value) -> Side {
        if let ValueDef::Result(inst, 0) = self.func.dfg.value_def(value)
            && let InstructionData::UnaryImm {
                opcode: Opcode::Iconst,
                imm,
            } = self.func.dfg.insts[inst]
        {
            let number = immediate(imm.bits(), self.func.dfg.value_type(value));
            return Side::Number(number.0);
        }
        Side::Value(value)
    }

    fn side(&self, side: Side) -> Range {
        match side {
            Side::Value(value) => self.range(value),
            Side::Number(number) => Range(number, number),
        }
    }

    /// The range of the first result of `inst` in `block`, from its operands.
    fn result(&self, inst: Inst, block: Block) -> Option<Range> {
        let dfg = &self.func.dfg;
        let value = *dfg.inst_results(inst).first()?;
        let ty = dfg.value_type(value);
        if !ty.is_int() || ty.bits() > 64 {
            return None;
        }
        let full = Range::of_type(ty);
        let of = |value| self.range_in(value, block);
        let fit = |range: Range| if range.within(full) { range } else { full };
        Some(match dfg.insts[inst] {
            InstructionData::UnaryImm {
                opcode: Opcode::Iconst,
                imm,
            } => immediate(imm.bits(), ty),
            InstructionData::IntCompare { .. } | InstructionData::IntCompareImm { .. } => {
                Range(0, 1)
            }
            InstructionData::Binary { opcode, args } => {
                let (a, b) = (args[0], args[1]);
                match opcode {
                    Opcode::Iadd | Opcode::SaddOverflow => fit(of(a).plus(of(b))),
                    Opcode::Isub | Opcode::SsubOverflow => fit(of(a).minus(of(b))),
                    Opcode::Imul | Opcode::SmulOverflow => fit(of(a).times(of(b))),
                    Opcode::Band => {
                        let (a, b) = (of(a), of(b));
                        match (a.0 >= 0, b.0 >= 0) {
                            (true, true) => Range(0, a.1.min(b.1)),
                            (true, false) => Range(0, a.1),
                            (false, true) => Range(0, b.1),
                            (false, false) => full,
                        }
                    }
                    Opcode::Bor | Opcode::Bxor => {
                        let (a, b) = (of(a), of(b));
                        if a.0 >= 0 && b.0 >= 0 {
                            // No bit above the highest one of either.
                            let most = a.1.max(b.1) as u128;
                            Range(0, (most + 1).next_power_of_two() as i128 - 1)
                        } else {
                            full
                        }
                    }
                    _ => full,
                }
            }
            InstructionData::BinaryImm64 { opcode, arg, imm } => {
                let number = immediate(imm.bits(), ty);
                match opcode {
                    Opcode::IaddImm => fit(of(arg).plus(number)),
                    Opcode::ImulImm => fit(of(arg).times(number)),
                    Opcode::BandImm if number.0 >= 0 => Range(0, number.1.max(0)).meet(full),
                    _ => full,
                }
            }
            InstructionData::Unary {
                opcode: Opcode::Sextend,
                arg,
            } => of(arg),
            InstructionData::Unary {
                opcode: Opcode::Uextend,
                arg,
            } if of(arg).0 >= 0 => of(arg),
            InstructionData::Unary {
                opcode: Opcode::Ireduce,
                arg,
            } => fit(of(arg)),
            InstructionData::Ternary {
                opcode: Opcode::Select,
                args,
            } => of(args[1]).join(of(args[2])),
            _ => full,
        })
    }

    /// The range of a block parameter, from what is passed for it. `None` if
    /// no block that was visited passes one.
    fn parameter(&self, param: Value, full: Range) -> Option<Range> {
        let Some(incoming) = &self.passed[param] else {
            return Some(full);
        };
        incoming
            .iter()
            .filter(|(_, value, _)| self.ranges[*value].is_some())
            .map(|(from, value, taken)| {
                let range = self.range_in(*value, *from);
                match taken {
                    Some(condition) => self.assume(range, *value, *condition),
                    None => range,
                }
            })
            .reduce(Range::join)
    }

    /// Finds a range for every integer. `false` if that took too long.
    fn solve(&mut self) -> bool {
        let func = self.func;
        let limits = self.limits();
        let mut position: SecondaryMap<Block, Option<usize>> = SecondaryMap::new();
        for (at, block) in self.order.iter().enumerate() {
            position[*block] = Some(at);
        }
        // Any cycle passes a block that an earlier or equal one follows.
        let widens: HashSet<Block> = (self.order.iter().copied())
            .filter(|block| {
                (self.cfg.pred_iter(*block)).any(|pred| position[pred.block] >= position[*block])
            })
            .collect();
        let mut growths: HashMap<Value, u8> = HashMap::new();
        let order = self.order.clone();
        let entry = func.layout.entry_block();
        // Ranges grow until nothing changes; then two rounds make those
        // smaller that jumped too far.
        let (mut round, mut narrowing) = (0, 0);
        while narrowing < 2 {
            round += 1;
            if round > MAX_ROUNDS {
                return false;
            }
            let mut changed = false;
            for &block in &order {
                for &param in func.dfg.block_params(block) {
                    let full = self.full(param);
                    let is_int = func.dfg.value_type(param).is_int();
                    let new = if Some(block) == entry || !is_int {
                        Some(full)
                    } else {
                        self.parameter(param, full)
                    };
                    let Some(mut new) = new else { continue };
                    let old = self.ranges[param];
                    if let (Some(old), 0) = (old, narrowing) {
                        new = new.join(old);
                        if new != old && widens.contains(&block) {
                            let count = growths.entry(param).or_default();
                            *count = count.saturating_add(1);
                            if *count > GROWTHS {
                                new = widen(old, new, &limits, full);
                            }
                        }
                    }
                    if old != Some(new) {
                        self.ranges[param] = Some(new);
                        changed = true;
                    }
                }
                for inst in func.layout.block_insts(block) {
                    let results = func.dfg.inst_results(inst);
                    for (num, &result) in results.iter().enumerate() {
                        let known = if num == 0 {
                            self.result(inst, block)
                        } else {
                            None
                        };
                        let mut new = known.unwrap_or_else(|| self.full(result));
                        let old = self.ranges[result];
                        if let (Some(old), 0) = (old, narrowing) {
                            new = new.join(old);
                        }
                        if old != Some(new) {
                            self.ranges[result] = Some(new);
                            changed = true;
                        }
                    }
                }
            }
            if narrowing > 0 || !changed {
                narrowing += 1;
            }
        }
        true
    }

    /// The numbers that ranges stop at: the constants of the function.
    fn limits(&self) -> BTreeSet<i128> {
        let mut limits = BTreeSet::new();
        for &block in &self.order {
            for inst in self.func.layout.block_insts(block) {
                let number = match self.func.dfg.insts[inst] {
                    InstructionData::UnaryImm { imm, .. }
                    | InstructionData::IntCompareImm { imm, .. } => i128::from(imm.bits()),
                    _ => continue,
                };
                if limits.len() < 32 {
                    limits.extend([number - 1, number, number + 1]);
                }
            }
        }
        limits
    }

    /// Whether the addition or subtraction `value` is exact by the ranges of
    /// its operands.
    fn is_exact(&self, value: Value) -> bool {
        let ValueDef::Result(inst, _) = self.func.dfg.value_def(value) else {
            return false;
        };
        let Some(block) = self.func.layout.inst_block(inst) else {
            return false;
        };
        let range = match shape(self.func, value) {
            Shape::Add(a, b) => self.range_in(a, block).plus(self.range_in(b, block)),
            Shape::Sub(a, b) => self.range_in(a, block).minus(self.range_in(b, block)),
            Shape::Other => return false,
        };
        range.within(self.full(value))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Value(Value),
    Number(i128),
}

fn widen(old: Range, new: Range, limits: &BTreeSet<i128>, full: Range) -> Range {
    let low = if new.0 < old.0 {
        let limit = limits.range(..=new.0).next_back();
        limit.copied().unwrap_or(full.0).max(full.0)
    } else {
        new.0
    };
    let high = if new.1 > old.1 {
        limits.range(new.1..).next().copied().unwrap_or(full.1)
    } else {
        new.1
    };
    Range(low, high.min(full.1))
}

/// Finds sums over the rounds of loops that always fit.
///
/// A parameter of a loop that starts in a known range, and that every round
/// changes by a bounded amount, stays in a range if the rounds are bounded.
/// The rounds are, if another parameter only moves in one direction and has a
/// range. None of the additions can be the first to overflow then.
struct Sums<'a> {
    facts: &'a Facts<'a>,
    loops: &'a LoopAnalysis,
    rounds: HashMap<Loop, Option<i128>>,
}

/// How far a value is from the parameter it started as.
struct Growth {
    /// The difference at the value asked for.
    now: Range,
    /// The differences on all ways there.
    any: Range,
    /// The additions passed.
    sums: Vec<Value>,
}

impl Sums<'_> {
    fn passed(&self, lp: Loop, num: usize) -> Option<(Vec<(Block, Value)>, Vec<(Block, Value)>)> {
        let header = self.loops.loop_header(lp);
        let param = *self.facts.func.dfg.block_params(header).get(num)?;
        let incoming = self.facts.passed[param].as_ref()?;
        let layout = &self.facts.func.layout;
        Some(
            (incoming.iter())
                .map(|(from, value, _)| (*from, *value))
                .partition(|(from, _)| self.facts.dom.dominates(header, *from, layout)),
        )
    }

    /// How much a round of `lp` changes parameter `num` of its header.
    fn each_round(&mut self, lp: Loop, num: usize, open: &mut Vec<Value>) -> Option<Growth> {
        let header = self.loops.loop_header(lp);
        let base = *self.facts.func.dfg.block_params(header).get(num)?;
        let (again, _) = self.passed(lp, num)?;
        let mut all: Option<Growth> = None;
        for (_, value) in again {
            let growth = self.growth(value, base, lp, open)?;
            all = Some(match all {
                None => growth,
                Some(all) => either(all, growth),
            });
        }
        all
    }

    fn growth(
        &mut self,
        value: Value,
        base: Value,
        lp: Loop,
        open: &mut Vec<Value>,
    ) -> Option<Growth> {
        if value == base {
            return Some(Growth {
                now: Range(0, 0),
                any: Range(0, 0),
                sums: Vec::new(),
            });
        }
        if open.contains(&value) || open.len() > 32 {
            return None;
        }
        open.push(value);
        let growth = self.growth_of(value, base, lp, open);
        open.pop();
        growth
    }

    fn growth_of(
        &mut self,
        value: Value,
        base: Value,
        lp: Loop,
        open: &mut Vec<Value>,
    ) -> Option<Growth> {
        let func = self.facts.func;
        match func.dfg.value_def(value) {
            ValueDef::Result(inst, 0) => {
                let block = func.layout.inst_block(inst)?;
                let (from, by) = match shape(func, value) {
                    Shape::Add(a, b) => match self.growth(a, base, lp, open) {
                        Some(from) => (from, self.facts.range_in(b, block)),
                        None => (
                            self.growth(b, base, lp, open)?,
                            self.facts.range_in(a, block),
                        ),
                    },
                    Shape::Sub(a, b) => (
                        self.growth(a, base, lp, open)?,
                        Range(0, 0).minus(self.facts.range_in(b, block)),
                    ),
                    Shape::Other => return None,
                };
                let now = from.now.plus(by);
                let mut sums = from.sums;
                sums.push(value);
                Some(Growth {
                    now,
                    any: from.any.join(now),
                    sums,
                })
            }
            ValueDef::Param(block, num) => {
                let facts = self.facts;
                let Some(inner) = self.loops.is_loop_header(block) else {
                    let mut all: Option<Growth> = None;
                    for (_, next, _) in facts.passed[value].as_ref()? {
                        let growth = self.growth(*next, base, lp, open)?;
                        all = Some(match all {
                            None => growth,
                            Some(all) => either(all, growth),
                        });
                    }
                    return all;
                };
                if inner == lp || !self.loops.is_child_loop(inner, lp) {
                    return None;
                }
                let (_, first) = self.passed(inner, num)?;
                let mut start: Option<Growth> = None;
                for (_, value) in first {
                    let growth = self.growth(value, base, lp, open)?;
                    start = Some(match start {
                        None => growth,
                        Some(all) => either(all, growth),
                    });
                }
                let start = start?;
                let round = self.each_round(inner, num, &mut Vec::new())?;
                let total = after_rounds(round.now, self.rounds(inner)?);
                let now = start.now.plus(total);
                let mut sums = start.sums;
                sums.extend(round.sums);
                Some(Growth {
                    now,
                    any: start.any.join(now.plus(round.any)),
                    sums,
                })
            }
            _ => None,
        }
    }

    /// The most often that the header of `lp` runs after it was entered.
    fn rounds(&mut self, lp: Loop) -> Option<i128> {
        if let Some(&known) = self.rounds.get(&lp) {
            return known;
        }
        // Until it is known, for loops in its own proof.
        self.rounds.insert(lp, None);
        let header = self.loops.loop_header(lp);
        let params = self.facts.func.dfg.block_params(header).to_vec();
        let mut best: Option<i128> = None;
        for (num, &param) in params.iter().enumerate() {
            if !self.facts.func.dfg.value_type(param).is_int() {
                continue;
            }
            let range = self.facts.range(param);
            if range == self.facts.full(param) {
                continue;
            }
            let Some(round) = self.each_round(lp, num, &mut Vec::new()) else {
                continue;
            };
            let step = if round.now.0 >= 1 {
                round.now.0
            } else if round.now.1 <= -1 {
                -round.now.1
            } else {
                continue;
            };
            if round.sums.iter().all(|sum| self.facts.is_exact(*sum)) {
                let rounds = (range.1 - range.0) / step + 1;
                best = Some(best.map_or(rounds, |best| best.min(rounds)));
            }
        }
        self.rounds.insert(lp, best);
        best
    }

    /// The additions to parameters of `lp` that always fit.
    fn exact(&mut self, lp: Loop, found: &mut HashSet<Value>) {
        let header = self.loops.loop_header(lp);
        let params = self.facts.func.dfg.block_params(header).to_vec();
        for (num, &param) in params.iter().enumerate() {
            if !self.facts.func.dfg.value_type(param).is_int() {
                continue;
            }
            let Some(round) = self.each_round(lp, num, &mut Vec::new()) else {
                continue;
            };
            if round.sums.iter().all(|sum| self.facts.is_exact(*sum)) {
                continue;
            }
            let Some(rounds) = self.rounds(lp) else {
                return;
            };
            let Some((_, first)) = self.passed(lp, num) else {
                continue;
            };
            let start = (first.into_iter())
                .map(|(from, value)| self.facts.range_in(value, from))
                .reduce(Range::join);
            let Some(start) = start else { continue };
            let all = start.plus(after_rounds(round.now, rounds)).plus(round.any);
            if all.within(self.facts.full(param)) {
                found.extend(round.sums);
            }
        }
    }
}

fn either(a: Growth, b: Growth) -> Growth {
    let mut sums = a.sums;
    sums.extend(b.sums);
    Growth {
        now: a.now.join(b.now),
        any: a.any.join(b.any),
        sums,
    }
}

/// The change after up to `rounds` rounds that each change by `each`.
fn after_rounds(each: Range, rounds: i128) -> Range {
    Range(
        each.0.min(0).saturating_mul(rounds),
        each.1.max(0).saturating_mul(rounds),
    )
}

fn remove_known_checks(func: &mut Function) {
    let mut facts = Facts::new(func);
    if !facts.solve() {
        return;
    }
    let mut loops = LoopAnalysis::new();
    loops.compute(func, &facts.cfg, &facts.dom);
    let mut fits = HashSet::new();
    let mut sums = Sums {
        facts: &facts,
        loops: &loops,
        rounds: HashMap::new(),
    };
    for lp in loops.loops() {
        sums.exact(lp, &mut fits);
    }

    // Instructions whose first result (`false`: overflow flag) is decided.
    let mut exact = Vec::new();
    let mut decided = Vec::new();
    for &block in &facts.order {
        for inst in func.layout.block_insts(block) {
            match func.dfg.insts[inst] {
                InstructionData::Binary { opcode, args } => {
                    let of = |value| facts.range_in(value, block);
                    let (plain, range) = match opcode {
                        Opcode::SaddOverflow => (Opcode::Iadd, of(args[0]).plus(of(args[1]))),
                        Opcode::SsubOverflow => (Opcode::Isub, of(args[0]).minus(of(args[1]))),
                        Opcode::SmulOverflow => (Opcode::Imul, of(args[0]).times(of(args[1]))),
                        _ => continue,
                    };
                    let value = func.dfg.first_result(inst);
                    if range.within(facts.full(value)) || fits.contains(&value) {
                        exact.push((inst, plain, args));
                    }
                }
                InstructionData::IntCompare { cond, args, .. } => {
                    let of = |value| facts.range_in(value, block);
                    if let Some(answer) = of(args[0]).compare(cond, of(args[1])) {
                        decided.push((inst, answer));
                    }
                }
                InstructionData::IntCompareImm { cond, arg, imm, .. } => {
                    let number = immediate(imm.bits(), func.dfg.value_type(arg));
                    if let Some(answer) = facts.range_in(arg, block).compare(cond, number) {
                        decided.push((inst, answer));
                    }
                }
                _ => {}
            }
        }
    }

    let mut known: HashMap<Value, bool> = HashMap::new();
    for (inst, answer) in decided {
        known.insert(func.dfg.first_result(inst), answer);
        func.dfg.replace(inst).iconst(types::I8, i64::from(answer));
    }
    for (inst, plain, args) in exact {
        let old = func.dfg.inst_results(inst).to_vec();
        let mut cursor = FuncCursor::new(func).at_inst(inst);
        let value = match plain {
            Opcode::Iadd => cursor.ins().iadd(args[0], args[1]),
            Opcode::Isub => cursor.ins().isub(args[0], args[1]),
            _ => cursor.ins().imul(args[0], args[1]),
        };
        let flag = cursor.ins().iconst(types::I8, 0);
        cursor.remove_inst();
        func.dfg.clear_results(inst);
        func.dfg.change_to_alias(old[0], value);
        func.dfg.change_to_alias(old[1], flag);
        known.insert(flag, false);
    }
    func.dfg.resolve_all_aliases();
    known_branches(func, &mut known);
}

/// Turns branches on known conditions into jumps. Cranelift drops the blocks
/// that nothing reaches any more.
fn known_branches(func: &mut Function, known: &mut HashMap<Value, bool>) {
    let blocks: Vec<Block> = func.layout.blocks().collect();
    // A comparison of a known condition with zero is known as well.
    for _ in 0..3 {
        for &block in &blocks {
            for inst in func.layout.block_insts(block) {
                if let InstructionData::IntCompareImm { cond, arg, imm, .. } = func.dfg.insts[inst]
                    && let Some(&value) = known.get(&arg)
                    && imm.bits() == 0
                    && matches!(cond, IntCC::Equal | IntCC::NotEqual)
                {
                    known.insert(
                        func.dfg.first_result(inst),
                        value == (cond == IntCC::NotEqual),
                    );
                }
            }
        }
    }
    for block in blocks {
        let Some(last) = func.layout.last_inst(block) else {
            continue;
        };
        let InstructionData::Brif { arg, blocks, .. } = func.dfg.insts[last] else {
            continue;
        };
        if let Some(&taken) = known.get(&arg) {
            func.dfg.insts[last] = InstructionData::Jump {
                opcode: Opcode::Jump,
                destination: blocks[usize::from(!taken)],
            };
        } else if let ValueDef::Result(inst, _) = func.dfg.value_def(condition_of(func, arg))
            && matches!(
                func.dfg.insts[inst].opcode(),
                Opcode::SaddOverflow | Opcode::SsubOverflow | Opcode::SmulOverflow
            )
        {
            // Overflow ends the usual path.
            let rare = blocks[0].block(&func.dfg.value_lists);
            func.layout.set_cold(rare);
        }
    }
}

/// The value that `condition` compares with zero, if that is all it does.
fn condition_of(func: &Function, condition: Value) -> Value {
    if let ValueDef::Result(inst, _) = func.dfg.value_def(condition)
        && let InstructionData::IntCompareImm {
            cond: IntCC::NotEqual,
            arg,
            imm,
            ..
        } = func.dfg.insts[inst]
        && imm.bits() == 0
    {
        return arg;
    }
    condition
}

/// Copies the test at the start of loops to their ends, so that a round takes
/// one branch instead of a branch and a jump.
fn rotate_loops(func: &mut Function) {
    let mut done = HashSet::new();
    // Each rotation changes the blocks, so everything is computed again.
    for _ in 0..32 {
        let cfg = ControlFlowGraph::with_function(func);
        let dom = DominatorTree::with_function(func, &cfg);
        let mut loops = LoopAnalysis::new();
        loops.compute(func, &cfg, &dom);
        let next = loops.loops().map(|lp| (lp, loops.loop_header(lp)));
        let Some((lp, header)) = next.into_iter().find(|(_, h)| !done.contains(h)) else {
            return;
        };
        done.insert(header);
        if let Some(body) = rotate(func, &cfg, &dom, &loops, lp, header) {
            // It is the header now.
            done.insert(body);
        }
    }
}

fn rotate(
    func: &mut Function,
    cfg: &ControlFlowGraph,
    dom: &DominatorTree,
    loops: &LoopAnalysis,
    lp: Loop,
    header: Block,
) -> Option<Block> {
    let last = func.layout.last_inst(header)?;
    let InstructionData::Brif { arg, blocks, .. } = func.dfg.insts[last] else {
        return None;
    };
    let sides = blocks.map(|call| call.block(&func.dfg.value_lists));
    let inside = sides.map(|block| loops.is_in_loop(block, lp));
    if sides[0] == sides[1] || inside[0] == inside[1] {
        return None;
    }
    let body = sides[usize::from(!inside[0])];
    if body == header || sides.iter().any(|side| cfg.pred_iter(*side).count() != 1) {
        return None;
    }
    let test: Vec<Inst> = func.layout.block_insts(header).collect();
    let test = &test[..test.len() - 1];
    let is_plain = |inst: &Inst| {
        let opcode = func.dfg.insts[*inst].opcode();
        !opcode.can_trap()
            && !opcode.can_load()
            && !opcode.can_store()
            && !opcode.is_call()
            && !opcode.other_side_effects()
            && !opcode.is_branch()
    };
    if test.len() > MAX_TEST || !test.iter().all(is_plain) {
        return None;
    }
    let mut ends = Vec::new();
    for pred in cfg.pred_iter(header) {
        if !dom.dominates(header, pred.block, &func.layout) {
            continue;
        }
        if !matches!(func.dfg.insts[pred.inst], InstructionData::Jump { .. }) {
            return None;
        }
        ends.push(pred.inst);
    }
    if ends.is_empty() || ends.len() > 2 {
        return None;
    }

    // What the header defines gets new names on both sides, where its value
    // comes from either copy of the test.
    let params = func.dfg.block_params(header).to_vec();
    let mut defined = params.clone();
    for inst in test {
        defined.extend_from_slice(func.dfg.inst_results(*inst));
    }
    let names: HashSet<Value> = defined.iter().copied().collect();
    let mut needed: [BTreeSet<Value>; 2] = Default::default();
    let mut users: Vec<(Inst, usize)> = Vec::new();
    for block in func.layout.blocks() {
        if block == header || !dom.is_reachable(block) {
            continue;
        }
        let side = sides
            .iter()
            .position(|side| dom.dominates(*side, block, &func.layout));
        for inst in func.layout.block_insts(block) {
            let used: Vec<Value> = func
                .dfg
                .inst_values(inst)
                .filter(|value| names.contains(value))
                .collect();
            if !used.is_empty() {
                // Reached from both sides: that would need a merge.
                let side = side?;
                needed[side].extend(used);
                users.push((inst, side));
            }
        }
    }
    let mut renamed: [HashMap<Value, Value>; 2] = Default::default();
    for side in 0..2 {
        for &value in &needed[side] {
            let ty = func.dfg.value_type(value);
            let param = func.dfg.append_block_param(sides[side], ty);
            renamed[side].insert(value, param);
        }
    }
    for (inst, side) in users {
        func.dfg.map_inst_values(inst, |value| {
            renamed[side].get(&value).copied().unwrap_or(value)
        });
    }
    let calls = blocks.map(|call| call.args(&func.dfg.value_lists).collect::<Vec<BlockArg>>());
    let branch = |func: &mut Function, last: Inst, names: &HashMap<Value, Value>| {
        let of = |value: Value| names.get(&value).copied().unwrap_or(value);
        let mut targets = blocks;
        for side in 0..2 {
            let args: Vec<BlockArg> = (calls[side].iter())
                .map(|arg| match arg {
                    BlockArg::Value(value) => BlockArg::Value(of(*value)),
                    other => *other,
                })
                .chain(needed[side].iter().map(|value| BlockArg::Value(of(*value))))
                .collect();
            targets[side] = func.dfg.block_call(sides[side], args.iter());
        }
        func.dfg.insts[last] = InstructionData::Brif {
            opcode: Opcode::Brif,
            arg: of(arg),
            blocks: targets,
        };
    };
    for end in &ends {
        // Read only now: what the jump passes may have a new name.
        let args = func.dfg.insts[*end]
            .branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables)
            .iter()
            .flat_map(|call| call.args(&func.dfg.value_lists))
            .filter_map(|arg| arg.as_value());
        let mut names: HashMap<Value, Value> = params.iter().copied().zip(args).collect();
        for inst in test {
            let copy = func.dfg.clone_inst(*inst);
            func.dfg
                .map_inst_values(copy, |value| names.get(&value).copied().unwrap_or(value));
            let results = func.dfg.inst_results(*inst).to_vec();
            names.extend(
                results
                    .into_iter()
                    .zip(func.dfg.inst_results(copy).to_vec()),
            );
            func.layout.insert_inst(copy, *end);
        }
        // The names of this round, as an end may pass a value of the header.
        branch(func, *end, &names);
    }
    branch(func, last, &HashMap::new());
    Some(body)
}
