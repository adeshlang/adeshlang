//! Sums of integers over arrays, several elements at a time.
//!
//! `s = s + (a[i] & m)` raises an error as soon as the sum leaves its type. Two
//! halves of a register that each add up every other element reach other sums
//! on the way, so they cannot tell where that happens. They need not if no sum
//! can get that far: a chunk of [`CHUNK`] rounds over numbers of at most
//! [`SMALL`] bits moves the sum by less than 2^62.
//!
//! So the packed loop adds up one chunk and collects the bits of all numbers
//! that it added. If they were small, the chunk is done. If not, nothing was
//! written yet, and the loop that was there starts over with the same chunk. It
//! also does the last rounds, and everything after a large number.
//!
//! To see large numbers of both signs at once, [`BIAS`] is added to each of
//! them. That makes small ones positive with no bit above `SMALL`. The total
//! of it is known, and comes off at the end.

use crate::error::CodegenError;
use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    ConditionCode, MachineBlock, MachineFunction, MachineInstruction, MachineOperand,
    MachineRegister, RegisterClass, VirtualRegister,
};
use crate::opt::VectorType;
use crate::opt::dead_values::live_after;
use crate::opt::pack_loops::{Element, element, op, virtual_register};
use crate::opt::pass::MachinePass;

type Inst = MachineInstruction;
type Op = MachineOperand;
type Reg = VirtualRegister;
/// Makes the instruction for a destination and a source.
type Make = fn(Op, Op) -> Inst;

const LANES: i64 = 2;
/// Registers one after the other in one round of the packed loop.
const PARTS: i64 = 2;
/// Rounds of the old loop after which the packed one looks at what it did.
const CHUNK: i64 = 1024;
/// The fewest rounds that are worth a chunk.
const FEWEST: i64 = 16;
/// A small number plus [`BIAS`] has no bit from this one on.
const SMALL: i64 = 49;
const BIAS: i64 = 1 << (SMALL - 1);
/// The most sums and values from outside to keep in registers.
const MAX_OUTSIDE: usize = 4;
const MAX_SUMS: usize = 2;
const MAX_BODY: usize = 40;

/// For loops as rotation leaves them, which may only leave early because of an
/// overflow.
pub struct PackSumsPass;

enum Step {
    Load(Reg, Element),
    Move(Reg, Op),
    /// Bits of a value of this round. Cannot overflow.
    Bits(Make, Reg, Op),
    /// An addition or subtraction to a value of this round.
    Exact(Make, Reg, Op),
    /// The same to a sum over the rounds.
    Sum(Make, Reg, Op),
}

impl Step {
    fn reads(&self, reg: Reg) -> bool {
        match self {
            Step::Load(..) => false,
            Step::Move(_, src) => virtual_register(src) == Some(reg),
            Step::Bits(_, dst, src) | Step::Exact(_, dst, src) | Step::Sum(_, dst, src) => {
                *dst == reg || virtual_register(src) == Some(reg)
            }
        }
    }
}

macro_rules! packed {
    ($name:ident) => {{
        let make: Make = |dst, src| Inst::$name {
            dst,
            src,
            vec_type: VectorType::v2i64(),
        };
        make
    }};
}

struct Packable {
    counter: Reg,
    bound: Op,
    out: String,
    steps: Vec<Step>,
    outside: Vec<Op>,
    sums: Vec<Reg>,
    /// Positions of the blocks of the loop.
    blocks: Vec<usize>,
}

fn is_word(func: &MachineFunction, reg: Reg) -> bool {
    func.vreg_class(reg) == RegisterClass::Gpr
        && func.vreg_widths.get(&reg).is_none_or(|width| *width == 8)
}

impl Packable {
    /// The instructions of the loop that starts at the block `head`, without
    /// the exits for overflows, and the positions of its blocks.
    fn rounds(func: &MachineFunction, head: usize) -> Option<(Vec<&Inst>, Vec<usize>)> {
        let mut insts = Vec::new();
        let mut blocks = vec![head];
        loop {
            let at = *blocks.last()?;
            let block = &func.blocks[at];
            if block.is_landing_pad || block.eh_landing_pad.is_some() || insts.len() > MAX_BODY {
                return None;
            }
            let next = match &block.instructions[..] {
                [.., Inst::BranchCc { target, .. }, _] if *target == func.blocks[head].label => {
                    insts.extend(&block.instructions);
                    return Some((insts, blocks));
                }
                [
                    rest @ ..,
                    Inst::BranchCc {
                        cc: ConditionCode::Overflow,
                        ..
                    },
                    Inst::Branch { target },
                ] if matches!(rest.last(), Some(Inst::Add { .. } | Inst::Sub { .. })) => {
                    insts.extend(rest);
                    target
                }
                [rest @ .., Inst::Branch { target }] => {
                    insts.extend(rest);
                    target
                }
                _ => return None,
            };
            let next = func.blocks.iter().position(|block| block.label == *next)?;
            if blocks.contains(&next) || func.blocks[next].predecessors.len() != 1 {
                return None;
            }
            blocks.push(next);
        }
    }

    /// Also gives the registers that a round sets for itself.
    fn find(func: &MachineFunction, head: usize) -> Option<(Self, HashSet<Reg>)> {
        let (insts, blocks) = Self::rounds(func, head)?;
        let [
            body @ ..,
            Inst::Add {
                dst: counted,
                src: Op::Immediate(1),
            },
            Inst::Compare { lhs, rhs: bound },
            Inst::BranchCc {
                cc: ConditionCode::LessThan,
                ..
            },
            Inst::Branch { target: out },
        ] = &insts[..]
        else {
            return None;
        };
        let counter = virtual_register(counted)?;
        if counted != lhs || body.is_empty() || !is_word(func, counter) {
            return None;
        }
        if blocks.iter().any(|at| func.blocks[*at].label == *out) {
            return None;
        }
        let set: HashSet<Reg> = insts.iter().flat_map(|i| i.clobbered_vregs()).collect();
        if !matches!(bound, Op::Immediate(_)) {
            let bound = virtual_register(bound)?;
            if set.contains(&bound) || !is_word(func, bound) {
                return None;
            }
        }
        let mut this = Self {
            counter,
            bound: bound.clone(),
            out: out.clone(),
            steps: Vec::new(),
            outside: Vec::new(),
            sums: Vec::new(),
            blocks,
        };
        let mut made: HashSet<Reg> = HashSet::default();
        for inst in body {
            let step = match inst {
                Inst::Load { dst, src, size: 8 } => {
                    Step::Load(virtual_register(dst)?, element(src, counter)?)
                }
                Inst::Move { dst, src } => Step::Move(virtual_register(dst)?, src.clone()),
                Inst::And { dst, src } => {
                    Step::Bits(packed!(VectorAnd), virtual_register(dst)?, src.clone())
                }
                Inst::Or { dst, src } => {
                    Step::Bits(packed!(VectorOr), virtual_register(dst)?, src.clone())
                }
                Inst::Xor { dst, src } => {
                    Step::Bits(packed!(VectorXor), virtual_register(dst)?, src.clone())
                }
                Inst::Add { dst, src } | Inst::Sub { dst, src } => {
                    let dst = virtual_register(dst)?;
                    let make = match inst {
                        Inst::Add { .. } => packed!(VectorAdd),
                        _ => packed!(VectorSub),
                    };
                    if made.contains(&dst) {
                        Step::Exact(make, dst, src.clone())
                    } else {
                        // One step for each sum, so nothing reads what it is.
                        if dst == counter || this.sums.contains(&dst) {
                            return None;
                        }
                        this.sums.push(dst);
                        Step::Sum(make, dst, src.clone())
                    }
                }
                _ => return None,
            };
            let (Step::Load(dst, _)
            | Step::Move(dst, _)
            | Step::Bits(_, dst, _)
            | Step::Exact(_, dst, _)
            | Step::Sum(_, dst, _)) = &step;
            if *dst == counter || !is_word(func, *dst) {
                return None;
            }
            match &step {
                Step::Load(..) => {}
                Step::Move(_, src)
                | Step::Bits(_, _, src)
                | Step::Exact(_, _, src)
                | Step::Sum(_, _, src) => match virtual_register(src) {
                    Some(reg) if made.contains(&reg) => {}
                    // A sum, the counter, or a value of the round before.
                    Some(reg) if set.contains(&reg) || !is_word(func, reg) => return None,
                    None if !matches!(src, Op::Immediate(_)) => return None,
                    _ if !this.outside.contains(src) => this.outside.push(src.clone()),
                    _ => {}
                },
            }
            match step {
                Step::Load(dst, from) => {
                    if set.contains(&from.base) || !is_word(func, from.base) {
                        return None;
                    }
                    made.insert(dst);
                }
                Step::Move(dst, _) => {
                    made.insert(dst);
                }
                // Otherwise this is a value over the rounds.
                Step::Bits(_, dst, _) if !made.contains(&dst) => return None,
                _ => {}
            }
            this.steps.push(step);
        }
        let fits = !this.sums.is_empty()
            && this.sums.len() <= MAX_SUMS
            && this.outside.len() <= MAX_OUTSIDE
            && !this.sums.iter().any(|sum| made.contains(sum))
            && this.steps.iter().any(|step| matches!(step, Step::Load(..)));
        fits.then_some((this, made))
    }

    /// The blocks to put in front of the loop `label`.
    fn build(&self, func: &mut MachineFunction, label: &str, is_cold: bool) -> Vec<MachineBlock> {
        let first = func.blocks.iter().map(|b| b.id).max().unwrap_or(0) + 1;
        let names = ["enter", "chunk", "packed", "add", "rest"];
        let labels: Vec<String> = names
            .iter()
            .zip(first..)
            .map(|(name, id)| format!("{label}.sum_{name}{id}"))
            .collect();
        let [enter, chunk, packed, add, rest] = &labels[..] else {
            unreachable!("there are five names");
        };
        let mut blocks = Vec::new();
        // Each part of `code` up to an exit is a block, for control leaves one
        // only at its end.
        let mut close = |label: &str, code: Vec<Inst>, next: &str| {
            let parts: Vec<&[Inst]> = code
                .split_inclusive(|inst| matches!(inst, Inst::BranchCc { .. }))
                .collect();
            let name = |part: usize| match part {
                0 => label.to_string(),
                _ => format!("{label}_{part}"),
            };
            for (at, part) in parts.iter().enumerate() {
                let mut block = MachineBlock::new(0, name(at));
                block.is_cold = is_cold;
                block.instructions = part.to_vec();
                block.instructions.push(Inst::Branch {
                    target: if at + 1 < parts.len() {
                        name(at + 1)
                    } else {
                        next.to_string()
                    },
                });
                blocks.push(block);
            }
        };
        let copy = |dst: Reg, src: Op| Inst::Move { dst: op(dst), src };
        let give_up = |cc| Inst::BranchCc {
            cc,
            target: rest.clone(),
        };
        let compare = |lhs: Reg, rhs: Op| Inst::Compare { lhs: op(lhs), rhs };
        let broadcast = |func: &mut MachineFunction, code: &mut Vec<Inst>, value: Op| {
            let (word, float, both) = (
                func.alloc_vreg(),
                func.alloc_fp_vreg(),
                func.alloc_fp_vreg(),
            );
            code.extend([
                copy(word, value),
                copy(float, op(word)),
                Inst::VectorBroadcast {
                    dst: op(both),
                    src: op(float),
                    vec_type: VectorType::v2i64(),
                },
            ]);
            both
        };

        // What stays the same in all chunks.
        let (limit, far) = (func.alloc_vreg(), func.alloc_vreg());
        let mut code = vec![
            // Below this one there are enough rounds for a chunk.
            copy(far, self.bound.clone()),
            Inst::Sub {
                dst: op(far),
                src: Op::Immediate(FEWEST - 1),
            },
            give_up(ConditionCode::Overflow),
            compare(self.counter, op(far)),
            give_up(ConditionCode::GreaterOrEqual),
            // And below this one for a round of the packed loop.
            copy(limit, self.bound.clone()),
            Inst::Sub {
                dst: op(limit),
                src: Op::Immediate(LANES * PARTS - 1),
            },
        ];
        let bias = broadcast(func, &mut code, Op::Immediate(BIAS));
        let mut values: Vec<(Op, Reg)> = Vec::new();
        for outside in &self.outside {
            let both = broadcast(func, &mut code, outside.clone());
            values.push((outside.clone(), both));
        }
        close(enter, code, chunk);

        // The start of a chunk. The counter and the sums stay as they are.
        let (round, stop) = (func.alloc_vreg(), func.alloc_vreg());
        let mut code = vec![
            compare(self.counter, op(far)),
            give_up(ConditionCode::GreaterOrEqual),
            copy(stop, op(self.counter)),
            // Below `far`, which is that far from the largest integer only if
            // the chunk ends there.
            Inst::Add {
                dst: op(stop),
                src: Op::Immediate(CHUNK),
            },
            give_up(ConditionCode::Overflow),
            compare(stop, op(limit)),
            Inst::CMov {
                dst: op(stop),
                src: op(limit),
                cc: ConditionCode::GreaterThan,
            },
        ];
        for sum in &self.sums {
            // From -2^61 up to 2^61.
            let high = func.alloc_vreg();
            let middle = func.alloc_vreg();
            code.extend([
                copy(high, op(*sum)),
                copy(middle, Op::Immediate(1 << 61)),
                Inst::Add {
                    dst: op(high),
                    src: op(middle),
                },
                Inst::Shr {
                    dst: op(high),
                    src: Op::Immediate(62),
                },
                compare(high, Op::Immediate(0)),
                give_up(ConditionCode::NotEqual),
            ]);
        }
        let seen = broadcast(func, &mut code, Op::Immediate(0));
        let parts: Vec<Reg> = self
            .sums
            .iter()
            .map(|_| broadcast(func, &mut code, Op::Immediate(0)))
            .collect();
        code.push(copy(round, op(self.counter)));
        close(chunk, code, packed);

        // How many times a round adds the bias to each sum.
        let mut biased = vec![0i64; self.sums.len()];
        let mut code = Vec::new();
        let is_small = |value: &Op| matches!(value, Op::Immediate(n) if (-BIAS..BIAS).contains(n));
        for part in 0..PARTS {
            let mut made: HashMap<Reg, Reg> = HashMap::default();
            let value = |made: &HashMap<Reg, Reg>, of: &Op| {
                let inside = virtual_register(of).and_then(|reg| made.get(&reg).copied());
                let outside = || values.iter().find(|(value, _)| value == of);
                inside.unwrap_or_else(|| outside().expect("every value was found").1)
            };
            let look = |func: &mut MachineFunction, code: &mut Vec<Inst>, number: Reg| {
                let high = func.alloc_fp_vreg();
                code.extend([
                    copy(high, op(number)),
                    packed!(VectorAdd)(op(high), op(bias)),
                    packed!(VectorOr)(op(seen), op(high)),
                ]);
            };
            for (at, step) in self.steps.iter().enumerate() {
                match step {
                    Step::Load(dst, from) => {
                        let reg = func.alloc_fp_vreg();
                        made.insert(*dst, reg);
                        code.push(Inst::VectorLoad {
                            dst: op(reg),
                            src: Op::Memory {
                                base: MachineRegister::Virtual(from.base),
                                offset: from.offset + (part * LANES * 8) as i32,
                                index: Some((MachineRegister::Virtual(round), 8)),
                            },
                            vec_type: VectorType::v2i64(),
                        });
                    }
                    Step::Move(dst, src) => {
                        let src = value(&made, src);
                        let reg = func.alloc_fp_vreg();
                        made.insert(*dst, reg);
                        code.push(copy(reg, op(src)));
                    }
                    Step::Bits(make, dst, src) => {
                        let src = value(&made, src);
                        code.push(make(op(made[dst]), op(src)));
                    }
                    Step::Exact(make, dst, src) => {
                        let small = is_small(src);
                        let src = value(&made, src);
                        look(func, &mut code, made[dst]);
                        if !small {
                            look(func, &mut code, src);
                        }
                        code.push(make(op(made[dst]), op(src)));
                    }
                    Step::Sum(make, sum, src) => {
                        let small = is_small(src);
                        let index = self.sums.iter().position(|known| known == sum);
                        let index = index.expect("every sum was found");
                        let is_last = virtual_register(src).is_some_and(|reg| {
                            made.contains_key(&reg)
                                && !self.steps[at + 1..].iter().any(|step| step.reads(reg))
                        });
                        let src = value(&made, src);
                        let adds = matches!(make(op(src), op(src)), Inst::VectorAdd { .. });
                        if is_last && adds {
                            // Nobody needs the number itself any more.
                            code.extend([
                                make(op(src), op(bias)),
                                packed!(VectorOr)(op(seen), op(src)),
                            ]);
                            if part == 0 {
                                biased[index] += 1;
                            }
                        } else if !small {
                            look(func, &mut code, src);
                        }
                        code.push(make(op(parts[index]), op(src)));
                    }
                }
            }
        }
        code.extend([
            Inst::Add {
                dst: op(round),
                src: Op::Immediate(LANES * PARTS),
            },
            compare(round, op(stop)),
            Inst::BranchCc {
                cc: ConditionCode::LessThan,
                target: packed.clone(),
            },
        ]);
        close(packed, code, add);

        // Keep the chunk if all numbers in it were small.
        let mut code = Vec::new();
        let word_of = |func: &mut MachineFunction, code: &mut Vec<Inst>, float: Reg| {
            let word = func.alloc_vreg();
            code.push(copy(word, op(float)));
            word
        };
        let other = func.alloc_fp_vreg();
        code.extend([
            copy(other, op(seen)),
            // The two halves, exchanged.
            Inst::VectorShuffle {
                dst: op(other),
                src: op(other),
                mask: 0x4E,
                vec_type: VectorType::v2i64(),
            },
            packed!(VectorOr)(op(seen), op(other)),
        ]);
        let high = word_of(func, &mut code, seen);
        code.extend([
            Inst::Shr {
                dst: op(high),
                src: Op::Immediate(SMALL),
            },
            compare(high, Op::Immediate(0)),
            give_up(ConditionCode::NotEqual),
        ]);
        for ((sum, part), times) in self.sums.iter().zip(&parts).zip(&biased) {
            code.push(packed!(VectorReduceAdd)(op(*part), op(*part)));
            let total = word_of(func, &mut code, *part);
            if *times != 0 {
                let extra = func.alloc_vreg();
                code.extend([
                    copy(extra, op(round)),
                    Inst::Sub {
                        dst: op(extra),
                        src: op(self.counter),
                    },
                    Inst::Mul {
                        dst: op(extra),
                        src: Op::Immediate(*times),
                    },
                    Inst::Shl {
                        dst: op(extra),
                        src: Op::Immediate(SMALL - 1),
                    },
                    Inst::Sub {
                        dst: op(total),
                        src: op(extra),
                    },
                ]);
            }
            code.push(Inst::Add {
                dst: op(*sum),
                src: op(total),
            });
        }
        code.push(copy(self.counter, op(round)));
        close(add, code, chunk);

        let code = vec![
            compare(self.counter, self.bound.clone()),
            Inst::BranchCc {
                cc: ConditionCode::LessThan,
                target: label.to_string(),
            },
        ];
        close(rest, code, &self.out);
        for (block, id) in blocks.iter_mut().zip(first..) {
            block.id = id;
        }
        blocks
    }
}

impl MachinePass for PackSumsPass {
    fn name(&self) -> &'static str {
        "PackSums"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        func.rebuild_cfg();
        let mut changed = false;
        for index in (1..func.blocks.len()).rev() {
            let Some((found, made)) = Packable::find(func, index) else {
                continue;
            };
            // What a round makes must not be seen later.
            let end = *found.blocks.last().expect("a loop has blocks");
            let out = func
                .blocks
                .iter()
                .position(|block| block.label == found.out);
            let live = &live_after(func)[end];
            if out.is_none() || made.iter().any(|reg| live.has(*reg)) {
                continue;
            }
            let (label, is_cold) = (func.blocks[index].label.clone(), func.blocks[index].is_cold);
            let new = found.build(func, &label, is_cold);
            for (from, block) in func.blocks.iter_mut().enumerate() {
                for inst in &mut block.instructions {
                    if let Inst::Branch { target } | Inst::BranchCc { target, .. } = inst
                        && *target == label
                        && !found.blocks.contains(&from)
                    {
                        target.clone_from(&new[0].label);
                    }
                }
            }
            func.blocks.splice(index..index, new);
            func.rebuild_cfg();
            changed = true;
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COUNTER: u32 = 0;
    const BOUND: u32 = 1;
    const A: u32 = 2;
    const SUM: u32 = 3;
    const X: u32 = 4;

    fn load(size: u8) -> Inst {
        Inst::Load {
            dst: Op::reg(X),
            src: Op::Memory {
                base: MachineRegister::Virtual(VirtualRegister(A)),
                offset: 0,
                index: Some((MachineRegister::Virtual(VirtualRegister(COUNTER)), 8)),
            },
            size,
        }
    }

    fn add(dst: u32, src: Op) -> Inst {
        Inst::Add {
            dst: Op::reg(dst),
            src,
        }
    }

    fn read(reg: u32) -> Vec<Inst> {
        vec![Inst::Push { src: Op::reg(reg) }]
    }

    fn is_error(inst: &Inst) -> bool {
        matches!(inst, Inst::BranchCc { cc: ConditionCode::Overflow, target } if target == "error")
    }

    /// The function around a loop with this body, whose last instruction may
    /// overflow, if the loop is packed.
    fn pack(body: Vec<Inst>, after: Vec<Inst>) -> Option<MachineFunction> {
        let mut func = MachineFunction::new("f");
        for _ in COUNTER..=X {
            func.alloc_vreg();
        }
        let jump = |target: &str| Inst::Branch {
            target: target.into(),
        };
        let leave = |cc, target: &str| Inst::BranchCc {
            cc,
            target: target.into(),
        };
        let mut head = body;
        head.extend([leave(ConditionCode::Overflow, "error"), jump("again")]);
        let again = vec![
            add(COUNTER, Op::imm(1)),
            Inst::Compare {
                lhs: Op::reg(COUNTER),
                rhs: Op::reg(BOUND),
            },
            leave(ConditionCode::LessThan, "loop"),
            jump("out"),
        ];
        func.blocks[0].instructions = vec![jump("loop")];
        for (label, instructions) in [
            ("loop", head),
            ("again", again),
            ("out", [after, vec![Inst::Return]].concat()),
            ("error", vec![Inst::Return]),
        ] {
            let id = func.create_block(label);
            func.blocks[id as usize].instructions = instructions;
        }
        func.rebuild_cfg();
        let changed = PackSumsPass.run_on_function(&mut func).unwrap();
        crate::opt::MachineIRVerifier::verify(&func).unwrap();
        changed.then_some(func)
    }

    #[test]
    fn a_checked_sum_is_packed_in_front_of_its_loop() {
        let func = pack(vec![load(8), add(SUM, Op::reg(X))], read(SUM)).unwrap();
        let insts: Vec<_> = func.blocks.iter().flat_map(|b| &b.instructions).collect();
        assert!(insts.iter().any(|i| matches!(i, Inst::VectorAdd { .. })));
        // The old loop does what is left, and it alone can fail.
        assert!(insts.contains(&&add(SUM, Op::reg(X))));
        assert_eq!(insts.iter().filter(|inst| is_error(inst)).count(), 1);
    }

    #[test]
    fn other_loops_stay_as_they_are() {
        let sum = || add(SUM, Op::reg(X));
        // A value of the last round is read later, or elements are narrower.
        assert!(pack(vec![load(8), sum()], read(X)).is_none());
        assert!(pack(vec![load(4), sum()], read(SUM)).is_none());
        // The sum is a product too.
        let product = Inst::Mul {
            dst: Op::reg(SUM),
            src: Op::imm(3),
        };
        assert!(pack(vec![load(8), product, sum()], read(SUM)).is_none());
        // What is added depends on the sum so far.
        let feedback = Inst::Xor {
            dst: Op::reg(X),
            src: Op::reg(SUM),
        };
        assert!(pack(vec![load(8), feedback, sum()], read(SUM)).is_none());
    }
}
