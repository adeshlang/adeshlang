//! Loops over arrays that do the same to every element, several at a time.
//!
//! `a[i] = a[i] + b[i] * k` needs nothing from the round before, so that two
//! rounds fit in the two halves of every register. The packed loop does four
//! rounds at a time and leaves the last ones to the loop that was there.
//!
//! Every element gets the same operations in the same order as before, so the
//! results are the same bits. Sums stay as they are: adding floats in another
//! order gives another result.
//!
//! Two arrays could overlap in memory. A question in front of the packed loop
//! sends that case, and the same array under two names, to the old loop.

use crate::error::CodegenError;
use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    ConditionCode, MachineBlock, MachineFunction, MachineInstruction, MachineOperand,
    MachineRegister, RegisterClass, VirtualRegister,
};
use crate::opt::VectorType;
use crate::opt::dead_values::live_after;
use crate::opt::pass::MachinePass;

type Inst = MachineInstruction;
type Op = MachineOperand;
type Reg = VirtualRegister;
/// Makes the instruction for a destination and a source.
type Make = fn(Op, Op) -> Inst;

/// Rounds in one register.
const LANES: i64 = 2;
/// Registers one after the other in one round of the packed loop.
const PARTS: i64 = 2;
/// Bytes that the packed loop writes to one array in one round.
const SPAN: i64 = LANES * PARTS * 8;
/// The most values from outside the loop to keep in registers.
const MAX_OUTSIDE: usize = 6;
/// The most questions about two arrays.
const MAX_PAIRS: usize = 4;
/// The most instructions of a loop that is packed.
const MAX_BODY: usize = 40;

/// For loops of one block, as rotation leaves them.
pub struct PackLoopsPass;

pub(super) fn op(reg: Reg) -> Op {
    Op::Register(MachineRegister::Virtual(reg))
}

pub(super) fn virtual_register(op: &Op) -> Option<Reg> {
    match op {
        Op::Register(MachineRegister::Virtual(reg)) => Some(*reg),
        _ => None,
    }
}

/// An access to `base[counter]`.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Element {
    pub(super) base: Reg,
    pub(super) offset: i32,
}

/// What a round does, in order.
enum Step {
    Load(Reg, Element),
    Store(Element, Op),
    Move(Reg, Op),
    /// The instruction for two lanes, with its operands.
    Compute(Make, Reg, Op),
}

struct Packable {
    counter: Reg,
    bound: Op,
    out: String,
    steps: Vec<Step>,
    /// Values from outside that need a register with two copies.
    outside: Vec<Op>,
    /// Different arrays of which one is written, and how far the second access
    /// is from the first if both start at the same address.
    pairs: Vec<(Reg, Reg, i64)>,
}

pub(super) fn element(address: &Op, counter: Reg) -> Option<Element> {
    match address {
        Op::Memory {
            base: MachineRegister::Virtual(base),
            offset,
            index: Some((MachineRegister::Virtual(index), 8)),
        } if *index == counter && *base != counter => Some(Element {
            base: *base,
            offset: *offset,
        }),
        _ => None,
    }
}

fn packed(inst: &Inst) -> Option<(Make, &Op, &Op)> {
    macro_rules! packed {
        ($name:ident, $dst:expr, $src:expr) => {{
            let make: Make = |dst, src| Inst::$name {
                dst,
                src,
                vec_type: VectorType::v2f64(),
            };
            Some((make, $dst, $src))
        }};
    }
    match inst {
        Inst::FAdd { dst, src, size: 8 } => packed!(VectorAdd, dst, src),
        Inst::FSub { dst, src, size: 8 } => packed!(VectorSub, dst, src),
        Inst::FMul { dst, src, size: 8 } => packed!(VectorMul, dst, src),
        Inst::FDiv { dst, src, size: 8 } => packed!(VectorDiv, dst, src),
        _ => None,
    }
}

impl Packable {
    /// Also gives the registers that a round sets.
    fn find(func: &MachineFunction, block: &MachineBlock) -> Option<(Self, HashSet<Reg>)> {
        let [
            body @ ..,
            Inst::Add {
                dst: counted,
                src: Op::Immediate(1),
            },
            Inst::Compare { lhs, rhs: bound },
            Inst::BranchCc {
                cc: ConditionCode::LessThan,
                target,
            },
            Inst::Branch { target: out },
        ] = &block.instructions[..]
        else {
            return None;
        };
        let counter = virtual_register(counted)?;
        if counted != lhs
            || *target != block.label
            || *out == block.label
            || body.is_empty()
            || body.len() > MAX_BODY
            || block.is_landing_pad
            || block.eh_landing_pad.is_some()
            || !Self::is_word(func, counter)
        {
            return None;
        }
        let set: HashSet<Reg> = block
            .instructions
            .iter()
            .flat_map(|inst| inst.clobbered_vregs())
            .collect();
        match bound {
            Op::Immediate(_) => {}
            _ => {
                let bound = virtual_register(bound)?;
                if set.contains(&bound) || !Self::is_word(func, bound) {
                    return None;
                }
            }
        }
        let mut this = Self {
            counter,
            bound: bound.clone(),
            out: out.clone(),
            steps: Vec::new(),
            outside: Vec::new(),
            pairs: Vec::new(),
        };
        // Values made in this round so far.
        let mut made: HashSet<Reg> = HashSet::default();
        for inst in body {
            let step = match inst {
                Inst::Load { dst, src, size: 8 } if element(src, counter).is_some() => {
                    Step::Load(virtual_register(dst)?, element(src, counter)?)
                }
                Inst::Store { dst, src, size: 8 } => {
                    Step::Store(element(dst, counter)?, src.clone())
                }
                Inst::Move { dst, src } => {
                    let dst = virtual_register(dst)?;
                    let is_float = func.vreg_class(dst) == RegisterClass::Float;
                    if !Self::is_word(func, dst)
                        || is_float && matches!(src, Op::Immediate(bits) if *bits != 0)
                    {
                        return None;
                    }
                    Step::Move(dst, src.clone())
                }
                _ => {
                    let (make, dst, src) = packed(inst)?;
                    let dst = virtual_register(dst)?;
                    // Otherwise this is a sum over the rounds.
                    if !made.contains(&dst) || virtual_register(src).is_none() {
                        return None;
                    }
                    Step::Compute(make, dst, src.clone())
                }
            };
            if let Step::Store(_, value) | Step::Move(_, value) | Step::Compute(_, _, value) = &step
            {
                match virtual_register(value) {
                    Some(reg) if made.contains(&reg) => {}
                    // From the round before, or the counter.
                    Some(reg) if set.contains(&reg) || !Self::is_word(func, reg) => return None,
                    None if !matches!(value, Op::Immediate(_)) => return None,
                    _ if !this.outside.contains(value) => this.outside.push(value.clone()),
                    _ => {}
                }
            }
            if let Step::Load(dst, _) | Step::Move(dst, _) = step {
                if dst == counter {
                    return None;
                }
                made.insert(dst);
            }
            this.steps.push(step);
        }
        let elements: Vec<(Element, bool)> = this
            .steps
            .iter()
            .filter_map(|step| match step {
                Step::Load(_, from) => Some((*from, false)),
                Step::Store(to, _) => Some((*to, true)),
                _ => None,
            })
            .collect();
        let writes = || elements.iter().filter(|(_, is_write)| *is_write);
        if this.outside.len() > MAX_OUTSIDE || writes().next().is_none() {
            return None;
        }
        for (to, _) in writes() {
            for (other, _) in &elements {
                if set.contains(&other.base) || !Self::is_word(func, other.base) {
                    return None;
                }
                if to.base == other.base {
                    // Another element of the array that changes.
                    if to.offset != other.offset {
                        return None;
                    }
                    continue;
                }
                let distance = i64::from(other.offset) - i64::from(to.offset);
                let pair = (to.base, other.base, distance);
                let reversed = (other.base, to.base, -distance);
                if !this.pairs.contains(&pair) && !this.pairs.contains(&reversed) {
                    this.pairs.push(pair);
                }
            }
        }
        (this.pairs.len() <= MAX_PAIRS).then_some((this, made))
    }

    fn is_word(func: &MachineFunction, reg: Reg) -> bool {
        func.vreg_widths.get(&reg).is_none_or(|width| *width == 8)
    }

    /// The questions, the packed loop, and what follows it, for the loop
    /// `label`.
    fn build(&self, func: &mut MachineFunction, label: &str, is_cold: bool) -> Vec<MachineBlock> {
        let mut id = func.blocks.iter().map(|b| b.id).max().unwrap_or(0);
        let mut block = |name: &str, instructions| {
            id += 1;
            let mut block = MachineBlock::new(id, format!("{label}.{name}{id}"));
            block.is_cold = is_cold;
            block.instructions = instructions;
            block
        };
        let old = |cc| Inst::BranchCc {
            cc,
            target: label.to_string(),
        };
        let copy = |dst: Reg, src: &Op| Inst::Move {
            dst: op(dst),
            src: src.clone(),
        };

        // In front: at least one packed round, and no arrays that overlap.
        let limit = func.alloc_vreg();
        let mut code = vec![
            copy(limit, &self.bound),
            Inst::Sub {
                dst: op(limit),
                src: Op::Immediate(LANES * PARTS - 1),
            },
            old(ConditionCode::Overflow),
            Inst::Compare {
                lhs: op(self.counter),
                rhs: op(limit),
            },
            old(ConditionCode::GreaterOrEqual),
        ];
        for (first, second, distance) in &self.pairs {
            let apart = func.alloc_vreg();
            code.extend([
                copy(apart, &op(*second)),
                Inst::Sub {
                    dst: op(apart),
                    src: op(*first),
                },
                Inst::Add {
                    dst: op(apart),
                    src: Op::Immediate(distance + SPAN - 1),
                },
                // Closer than a round of the packed loop, in any direction.
                Inst::Compare {
                    lhs: op(apart),
                    rhs: Op::Immediate(2 * (SPAN - 1)),
                },
                old(ConditionCode::BelowOrEqual),
            ]);
        }
        let mut values: Vec<(Op, Reg)> = Vec::new();
        for outside in &self.outside {
            let both = func.alloc_fp_vreg();
            let is_float = virtual_register(outside)
                .is_some_and(|reg| func.vreg_class(reg) == RegisterClass::Float);
            let one = if is_float {
                outside.clone()
            } else {
                let word = func.alloc_vreg();
                let float = func.alloc_fp_vreg();
                code.push(copy(word, outside));
                code.push(copy(float, &op(word)));
                op(float)
            };
            code.push(Inst::VectorBroadcast {
                dst: op(both),
                src: one,
                vec_type: VectorType::v2f64(),
            });
            values.push((outside.clone(), both));
        }
        // A block ends where it may be left.
        let mut blocks: Vec<MachineBlock> = Vec::new();
        let is_exit = |inst: &Inst| matches!(inst, Inst::BranchCc { .. });
        for part in code.split_inclusive(is_exit) {
            blocks.push(block("pack", part.to_vec()));
        }
        let mut code = Vec::new();
        for part in 0..PARTS {
            let mut made: HashMap<Reg, Reg> = HashMap::default();
            let at = |place: &Element| Op::Memory {
                base: MachineRegister::Virtual(place.base),
                offset: place.offset + (part * LANES * 8) as i32,
                index: Some((MachineRegister::Virtual(self.counter), 8)),
            };
            let value = |made: &HashMap<Reg, Reg>, of: &Op| {
                let inside = virtual_register(of).and_then(|reg| made.get(&reg).copied());
                let outside = || values.iter().find(|(value, _)| value == of);
                op(inside.unwrap_or_else(|| outside().expect("every value was found").1))
            };
            for step in &self.steps {
                code.push(match step {
                    Step::Load(dst, from) => {
                        let reg = func.alloc_fp_vreg();
                        made.insert(*dst, reg);
                        Inst::VectorLoad {
                            dst: op(reg),
                            src: at(from),
                            vec_type: VectorType::v2f64(),
                        }
                    }
                    Step::Store(to, src) => Inst::VectorStore {
                        dst: at(to),
                        src: value(&made, src),
                        vec_type: VectorType::v2f64(),
                    },
                    Step::Move(dst, src) => {
                        let src = value(&made, src);
                        let reg = func.alloc_fp_vreg();
                        made.insert(*dst, reg);
                        Inst::Move { dst: op(reg), src }
                    }
                    Step::Compute(make, dst, src) => {
                        make(value(&made, &op(*dst)), value(&made, src))
                    }
                });
            }
        }
        code.extend([
            Inst::Add {
                dst: op(self.counter),
                src: Op::Immediate(LANES * PARTS),
            },
            Inst::Compare {
                lhs: op(self.counter),
                rhs: op(limit),
            },
            Inst::BranchCc {
                cc: ConditionCode::LessThan,
                target: String::new(),
            },
        ]);
        blocks.push(block("packed", code));
        let rest = vec![
            Inst::Compare {
                lhs: op(self.counter),
                rhs: self.bound.clone(),
            },
            old(ConditionCode::LessThan),
            Inst::Branch {
                target: self.out.clone(),
            },
        ];
        blocks.push(block("rest", rest));
        // The loop, and the way from each block to the next.
        let labels: Vec<String> = blocks.iter().map(|block| block.label.clone()).collect();
        let packed = blocks.len() - 2;
        if let Some(Inst::BranchCc { target, .. }) = blocks[packed].instructions.last_mut() {
            target.clone_from(&labels[packed]);
        }
        for (block, next) in blocks.iter_mut().zip(&labels[1..]) {
            block.instructions.push(Inst::Branch {
                target: next.clone(),
            });
        }
        blocks
    }
}

impl MachinePass for PackLoopsPass {
    fn name(&self) -> &'static str {
        "PackLoops"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        func.rebuild_cfg();
        let mut changed = false;
        for index in (1..func.blocks.len()).rev() {
            let block = &func.blocks[index];
            let Some((found, made)) = Packable::find(func, block) else {
                continue;
            };
            // What a round makes must not be seen later.
            let live = &live_after(func)[index];
            if made.iter().any(|reg| live.has(*reg)) {
                continue;
            }
            let (label, is_cold) = (block.label.clone(), block.is_cold);
            let new = found.build(func, &label, is_cold);
            for (from, block) in func.blocks.iter_mut().enumerate() {
                for inst in &mut block.instructions {
                    if let Inst::Branch { target } | Inst::BranchCc { target, .. } = inst
                        && *target == label
                        && from != index
                    {
                        target.clone_from(&new[0].label);
                    }
                }
            }
            // A block that runs on into the loop now runs into the questions.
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
    const B: u32 = 3;
    /// Floats: one from outside, and two of the loop.
    const K: u32 = 4;
    const X: u32 = 5;
    const Y: u32 = 6;

    fn at(base: u32, offset: i32) -> Op {
        Op::Memory {
            base: MachineRegister::Virtual(VirtualRegister(base)),
            offset,
            index: Some((MachineRegister::Virtual(VirtualRegister(COUNTER)), 8)),
        }
    }

    fn load(dst: u32, src: Op) -> Inst {
        Inst::Load {
            dst: Op::reg(dst),
            src,
            size: 8,
        }
    }

    fn store(dst: Op, src: u32) -> Inst {
        Inst::Store {
            dst,
            src: Op::reg(src),
            size: 8,
        }
    }

    fn mul(dst: u32, src: u32) -> Inst {
        Inst::FMul {
            dst: Op::reg(dst),
            src: Op::reg(src),
            size: 8,
        }
    }

    fn block(id: u32, label: &str, instructions: Vec<Inst>) -> MachineBlock {
        let mut block = MachineBlock::new(id, label);
        block.instructions = instructions;
        block
    }

    /// The function around a loop with this body, if the loop is packed.
    fn pack(body: Vec<Inst>, after: Vec<Inst>) -> Option<MachineFunction> {
        let mut func = MachineFunction::new("f");
        for _ in COUNTER..=B {
            func.alloc_vreg();
        }
        for _ in K..=Y {
            func.alloc_fp_vreg();
        }
        let jump = |target: &str| Inst::Branch {
            target: target.into(),
        };
        func.blocks[0].instructions = vec![jump("loop")];
        let mut code = body;
        code.extend([
            Inst::Add {
                dst: Op::reg(COUNTER),
                src: Op::imm(1),
            },
            Inst::Compare {
                lhs: Op::reg(COUNTER),
                rhs: Op::reg(BOUND),
            },
            Inst::BranchCc {
                cc: ConditionCode::LessThan,
                target: "loop".into(),
            },
            jump("out"),
        ]);
        func.blocks.push(block(1, "loop", code));
        let mut code = after;
        code.push(Inst::Return);
        func.blocks.push(block(2, "out", code));
        func.rebuild_cfg();
        let changed = PackLoopsPass.run_on_function(&mut func).unwrap();
        crate::opt::MachineIRVerifier::verify(&func).unwrap();
        changed.then_some(func)
    }

    fn count(func: &MachineFunction, is: fn(&Inst) -> bool) -> usize {
        let insts = func.blocks.iter().flat_map(|block| &block.instructions);
        insts.filter(|inst| is(inst)).count()
    }

    #[test]
    fn loops_over_elements_are_packed() {
        let one = pack(
            vec![load(X, at(A, 0)), mul(X, K), store(at(A, 0), X)],
            vec![],
        )
        .unwrap();
        assert_eq!(count(&one, |i| matches!(i, Inst::VectorMul { .. })), 2);
        // The remainder keeps the old loop, and one array cannot overlap.
        assert_eq!(count(&one, |i| matches!(i, Inst::FMul { .. })), 1);
        let is_question = |inst: &Inst| matches!(inst, Inst::BranchCc { cc, .. } if *cc == ConditionCode::BelowOrEqual);
        assert_eq!(count(&one, is_question), 0);

        let body = || vec![load(X, at(B, 8)), mul(X, X), store(at(A, 0), X)];
        let two = pack(body(), vec![]).unwrap();
        assert_eq!(count(&two, is_question), 1);
        // A copy of words needs no arithmetic.
        assert!(pack(vec![load(X, at(B, 0)), store(at(A, 0), X)], vec![]).is_some());
        assert!(pack(vec![store(at(A, 0), K)], vec![]).is_some());
    }

    #[test]
    fn loops_that_need_the_round_before_stay() {
        // A product over all elements.
        let product = vec![load(X, at(A, 0)), mul(Y, X), store(at(A, 0), Y)];
        assert!(pack(product, vec![]).is_none());
        // `a[i + 1] = a[i] * k`, and the other way round.
        let next = |to, from| vec![load(X, at(A, from)), mul(X, K), store(at(A, to), X)];
        assert!(pack(next(8, 0), vec![]).is_none());
        assert!(pack(next(0, 8), vec![]).is_none());
        // The last element is read after the loop.
        let keep = vec![load(X, at(A, 0)), mul(X, K), store(at(A, 0), X)];
        assert!(pack(keep, vec![store(at(B, 0), X)]).is_none());
        // A value of the round before.
        let late = vec![store(at(A, 0), X), load(X, at(B, 0))];
        assert!(pack(late, vec![]).is_none());
        // Nothing is stored, or a value has four bytes.
        assert!(pack(vec![load(X, at(A, 0))], vec![]).is_none());
        let narrow = Inst::Load {
            dst: Op::reg(X),
            src: at(B, 0),
            size: 4,
        };
        assert!(pack(vec![narrow, store(at(A, 0), X)], vec![]).is_none());
        // The counter as a value.
        let counter = vec![Inst::Store {
            dst: at(A, 0),
            src: Op::reg(COUNTER),
            size: 8,
        }];
        assert!(pack(counter, vec![]).is_none());
        // The array is another one in each round.
        let moved = vec![
            load(X, at(A, 0)),
            store(at(B, 0), X),
            Inst::Add {
                dst: Op::reg(B),
                src: Op::imm(8),
            },
        ];
        assert!(pack(moved, vec![]).is_none());
    }
}
