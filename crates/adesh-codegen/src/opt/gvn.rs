//! Global value numbering and CSE for two-address Machine IR.
//!
//! Machine IR is not SSA: arithmetic redefines its destination in place. A
//! key therefore uses the current value number of the destination (the
//! implicit left operand) and source, rather than virtual-register numbers.

use crate::error::CodegenError;
use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, VirtualRegister,
};
use crate::opt::dominance::DominatorTree;
use crate::opt::memory_effects::MemoryEffect;
use crate::opt::pass::MachinePass;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GlobalExprKey {
    Binary {
        op: &'static str,
        lhs: u64,
        rhs: u64,
    },
    Shift {
        op: &'static str,
        value: u64,
        amount: i64,
    },
}

/// Operands stay in order: it decides which NaN a result carries.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct FloatKey {
    op: &'static str,
    size: u8,
    lhs: u64,
    rhs: u64,
}

/// The block and the index where a float value is made.
type Site = (u32, usize);

/// A float value, where it was made and in which register.
#[derive(Debug, Clone, Copy)]
struct FloatValue {
    number: u64,
    site: Site,
    made: VirtualRegister,
}

/// Registers that keep a float value from where it is made: the next operation
/// usually overwrites the one it is made in.
type Kept = HashMap<Site, (VirtualRegister, VirtualRegister)>;

fn float_reg(reg: VirtualRegister) -> MachineOperand {
    MachineOperand::Register(MachineRegister::Virtual(reg))
}

/// What `inst` computes, if that is float arithmetic between registers.
fn float_shape(
    inst: &MachineInstruction,
) -> Option<(&'static str, VirtualRegister, VirtualRegister, u8)> {
    let (op, dst, src, size) = match inst {
        MachineInstruction::FAdd { dst, src, size } => ("fadd", dst, src, size),
        MachineInstruction::FSub { dst, src, size } => ("fsub", dst, src, size),
        MachineInstruction::FMul { dst, src, size } => ("fmul", dst, src, size),
        MachineInstruction::FDiv { dst, src, size } => ("fdiv", dst, src, size),
        _ => return None,
    };
    match (dst, src) {
        (
            MachineOperand::Register(MachineRegister::Virtual(dst)),
            MachineOperand::Register(MachineRegister::Virtual(src)),
        ) => Some((op, *dst, *src, *size)),
        _ => None,
    }
}

#[derive(Debug, Clone, Default)]
struct ValueState {
    next_value: u64,
    values: HashMap<VirtualRegister, u64>,
    leaves: HashMap<String, u64>,
    expressions: HashMap<GlobalExprKey, (u64, VirtualRegister)>,
    floats: HashMap<FloatKey, FloatValue>,
}

impl ValueState {
    fn fresh(&mut self) -> u64 {
        let value = self.next_value;
        self.next_value = self.next_value.wrapping_add(1);
        value
    }

    fn leaf(&mut self, operand: &MachineOperand) -> Option<u64> {
        let key = match operand {
            MachineOperand::Immediate(value) => format!("i:{value}"),
            MachineOperand::FloatImmediate(value) => format!("f:{}", value.to_bits()),
            // A stack slot is memory: its value changes with every store, so
            // it has no fixed number.
            MachineOperand::Symbol(symbol) => format!("sym:{symbol}"),
            _ => return None,
        };
        if let Some(value) = self.leaves.get(&key) {
            return Some(*value);
        }
        let value = self.fresh();
        self.leaves.insert(key, value);
        Some(value)
    }

    fn operand(&mut self, operand: &MachineOperand) -> Option<u64> {
        match operand {
            MachineOperand::Register(MachineRegister::Virtual(vreg)) => {
                if let Some(value) = self.values.get(vreg) {
                    Some(*value)
                } else {
                    let value = self.fresh();
                    self.values.insert(*vreg, value);
                    Some(value)
                }
            }
            _ => self.leaf(operand),
        }
    }

    fn set_register(&mut self, vreg: VirtualRegister, value: u64) {
        self.values.insert(vreg, value);
    }
}

pub struct GVNPass;

impl Default for GVNPass {
    fn default() -> Self {
        Self::new()
    }
}

impl GVNPass {
    pub fn new() -> Self {
        Self
    }
}

fn binary_key(op: &'static str, lhs: u64, rhs: u64, commutative: bool) -> GlobalExprKey {
    if commutative && rhs < lhs {
        GlobalExprKey::Binary {
            op,
            lhs: rhs,
            rhs: lhs,
        }
    } else {
        GlobalExprKey::Binary { op, lhs, rhs }
    }
}

fn arithmetic_shape(inst: &MachineInstruction) -> Option<(&'static str, bool, Option<i64>)> {
    match inst {
        MachineInstruction::Add { .. } => Some(("add", true, None)),
        MachineInstruction::Sub { .. } => Some(("sub", false, None)),
        MachineInstruction::Mul { .. } => Some(("mul", true, None)),
        MachineInstruction::And { .. } => Some(("and", true, None)),
        MachineInstruction::Or { .. } => Some(("or", true, None)),
        MachineInstruction::Xor { .. } => Some(("xor", true, None)),
        MachineInstruction::Shl {
            src: MachineOperand::Immediate(amount),
            ..
        } => Some(("shl", false, Some(*amount))),
        MachineInstruction::Shr {
            src: MachineOperand::Immediate(amount),
            ..
        } => Some(("shr", false, Some(*amount))),
        MachineInstruction::Sar {
            src: MachineOperand::Immediate(amount),
            ..
        } => Some(("sar", false, Some(*amount))),
        _ => None,
    }
}

/// Facts about the function that stay fixed while the tree is walked.
struct Context {
    /// Registers with more than one static definition.
    redefined: HashSet<VirtualRegister>,
    flags_live: HashMap<u32, Vec<bool>>,
}

fn visit_block(
    block_id: u32,
    func: &mut MachineFunction,
    dom: &DominatorTree,
    context: &Context,
    mut state: ValueState,
    kept: &mut Kept,
    changed: &mut bool,
) {
    let Some(block_index) = func.blocks.iter().position(|block| block.id == block_id) else {
        return;
    };
    // The dominator's state describes the end of the dominator block. Unless
    // control comes straight from there, a register with several definitions may
    // have been changed on the way.
    if func.blocks[block_index].predecessors != [dom.idom[&block_id]] {
        state.values.retain(|v, _| !context.redefined.contains(v));
        // Calls on the way would force a kept value into memory.
        state.floats.clear();
    }
    let instructions = std::mem::take(&mut func.blocks[block_index].instructions);
    let mut rewritten = Vec::with_capacity(instructions.len());

    for (inst_index, mut inst) in instructions.into_iter().enumerate() {
        let mut rewritten_binary = false;
        let flags_dead = !context.flags_live[&block_id][inst_index];

        if let Some((op, commutative, shift_amount)) = arithmetic_shape(&inst)
            && let Some(dst) = inst.defs().into_iter().find_map(|reg| match reg {
                MachineRegister::Virtual(vreg) => Some(vreg),
                MachineRegister::Physical(_) => None,
            })
            && let Some(lhs) =
                state.operand(&MachineOperand::Register(MachineRegister::Virtual(dst)))
            && let Some(src) = match &inst {
                MachineInstruction::Add { src, .. }
                | MachineInstruction::Sub { src, .. }
                | MachineInstruction::Mul { src, .. }
                | MachineInstruction::And { src, .. }
                | MachineInstruction::Or { src, .. }
                | MachineInstruction::Xor { src, .. }
                | MachineInstruction::Shl { src, .. }
                | MachineInstruction::Shr { src, .. }
                | MachineInstruction::Sar { src, .. } => state.operand(src),
                _ => None,
            }
        {
            let key = if let Some(amount) = shift_amount {
                GlobalExprKey::Shift {
                    op,
                    value: lhs,
                    amount,
                }
            } else {
                binary_key(op, lhs, src, commutative)
            };
            if let Some((value, representative)) = state.expressions.get(&key).copied()
                && representative != dst
                // The representative must still hold the value...
                && state.values.get(&representative) == Some(&value)
                // ...the move must copy all of it...
                && func.is_full_copy(dst, representative)
                // ...and nobody may need the flags of the replaced operation.
                && flags_dead
            {
                inst = MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                    src: MachineOperand::Register(MachineRegister::Virtual(representative)),
                };
                state.set_register(dst, value);
                rewritten_binary = true;
                *changed = true;
            } else {
                let value = state.fresh();
                state.set_register(dst, value);
                state.expressions.insert(key, (value, dst));
                rewritten_binary = true;
            }
        }

        if let Some((op, dst, src, size)) = float_shape(&inst)
            && let Some(lhs) = state.operand(&float_reg(dst))
            && let Some(rhs) = state.operand(&float_reg(src))
        {
            let key = FloatKey { op, size, lhs, rhs };
            let number = if let Some(&FloatValue { number, site, made }) = state.floats.get(&key) {
                let (_, copy) = *kept.entry(site).or_insert_with(|| {
                    let copy = func.alloc_fp_vreg();
                    if let Some(&width) = func.vreg_widths.get(&made) {
                        func.vreg_widths.insert(copy, width);
                    }
                    (made, copy)
                });
                inst = MachineInstruction::Move {
                    dst: float_reg(dst),
                    src: float_reg(copy),
                };
                *changed = true;
                number
            } else {
                let number = state.fresh();
                let site = (block_id, inst_index);
                let made = dst;
                state.floats.insert(key, FloatValue { number, site, made });
                number
            };
            state.set_register(dst, number);
            rewritten_binary = true;
        }

        if !rewritten_binary {
            match &inst {
                MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                    src,
                } => {
                    let same_value = match src {
                        MachineOperand::Register(MachineRegister::Virtual(src)) => {
                            func.is_full_copy(*dst, *src)
                        }
                        _ => true,
                    };
                    let value = same_value
                        .then(|| state.operand(src))
                        .flatten()
                        .unwrap_or_else(|| state.fresh());
                    state.set_register(*dst, value);
                }
                _ => {
                    for reg in inst.uses() {
                        if let MachineRegister::Virtual(vreg) = reg {
                            let _ = state
                                .operand(&MachineOperand::Register(MachineRegister::Virtual(vreg)));
                        }
                    }
                    for vreg in inst.clobbered_vregs() {
                        let value = state.fresh();
                        state.set_register(vreg, value);
                    }
                }
            }
        }

        if MemoryEffect::of_instruction(&inst).may_write() {
            state.expressions.clear();
            state.floats.clear();
        }
        rewritten.push(inst);
    }
    func.blocks[block_index].instructions = rewritten;

    let children = dom
        .dom_tree_children
        .get(&block_id)
        .cloned()
        .unwrap_or_default();
    for child in children {
        visit_block(child, func, dom, context, state.clone(), kept, changed);
    }
}

impl MachinePass for GVNPass {
    fn name(&self) -> &'static str {
        "GlobalValueNumbering"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        if func.blocks.is_empty() {
            return Ok(false);
        }
        let dom = DominatorTree::compute(func);
        let mut defined = HashSet::default();
        let mut redefined = HashSet::default();
        for inst in func.blocks.iter().flat_map(|b| &b.instructions) {
            for v in inst.clobbered_vregs() {
                if !defined.insert(v) {
                    redefined.insert(v);
                }
            }
        }
        let context = Context {
            redefined,
            flags_live: func
                .blocks
                .iter()
                .map(|b| b.id)
                .zip(func.flags_live_after())
                .collect(),
        };
        let mut changed = false;
        let mut kept = Kept::default();
        visit_block(
            dom.entry_id,
            func,
            &dom,
            &context,
            ValueState::default(),
            &mut kept,
            &mut changed,
        );
        let mut kept: Vec<_> = kept.into_iter().collect();
        // From the end, so that the other indices stay valid.
        kept.sort_unstable_by_key(|&(site, _)| std::cmp::Reverse(site));
        for ((block, at), (made, copy)) in kept {
            if let Some(block) = func.blocks.iter_mut().find(|b| b.id == block) {
                block.instructions.insert(
                    at + 1,
                    MachineInstruction::Move {
                        dst: float_reg(copy),
                        src: float_reg(made),
                    },
                );
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vreg(v: VirtualRegister) -> MachineOperand {
        MachineOperand::Register(MachineRegister::Virtual(v))
    }

    #[test]
    fn gvn_reuses_equal_two_address_values_without_collapsing_recurrences() {
        let mut func = MachineFunction::new("gvn_two_address");
        let a = func.alloc_vreg();
        let b = func.alloc_vreg();
        let x = func.alloc_vreg();
        let y = func.alloc_vreg();
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Move {
            dst: vreg(a),
            src: MachineOperand::Immediate(10),
        });
        block.push(MachineInstruction::Move {
            dst: vreg(b),
            src: MachineOperand::Immediate(2),
        });
        block.push(MachineInstruction::Move {
            dst: vreg(x),
            src: vreg(a),
        });
        block.push(MachineInstruction::Add {
            dst: vreg(x),
            src: vreg(b),
        });
        block.push(MachineInstruction::Move {
            dst: vreg(y),
            src: vreg(a),
        });
        block.push(MachineInstruction::Add {
            dst: vreg(y),
            src: vreg(b),
        });
        block.push(MachineInstruction::Add {
            dst: vreg(y),
            src: vreg(b),
        });

        let mut pass = GVNPass::new();
        assert!(pass.run_on_function(&mut func).unwrap());
        assert!(matches!(
            func.blocks[0].instructions[5],
            MachineInstruction::Move { .. }
        ));
        assert!(matches!(
            func.blocks[0].instructions[6],
            MachineInstruction::Add { .. }
        ));
    }

    fn float_products(between: Vec<MachineInstruction>) -> (bool, Vec<MachineInstruction>) {
        let mut func = MachineFunction::new("gvn_floats");
        let (x, a, b) = (
            func.alloc_fp_vreg(),
            func.alloc_fp_vreg(),
            func.alloc_fp_vreg(),
        );
        let copy = |dst, src| MachineInstruction::Move {
            dst: vreg(dst),
            src: vreg(src),
        };
        let square = |dst| MachineInstruction::FMul {
            dst: vreg(dst),
            src: vreg(x),
            size: 8,
        };
        let block = func.entry_block_mut();
        block.push(copy(a, x));
        block.push(square(a));
        // The register that holds the product is used for the sum.
        block.push(MachineInstruction::FAdd {
            dst: vreg(a),
            src: vreg(x),
            size: 8,
        });
        between.into_iter().for_each(|inst| block.push(inst));
        block.push(copy(b, x));
        block.push(square(b));
        block.push(MachineInstruction::Return);
        let changed = GVNPass::new().run_on_function(&mut func).unwrap();
        (changed, func.blocks.remove(0).instructions)
    }

    #[test]
    fn a_float_value_is_kept_when_its_register_is_overwritten() {
        let (changed, insts) = float_products(vec![]);
        assert!(changed);
        let products = |insts: &[MachineInstruction]| {
            (insts.iter())
                .filter(|i| matches!(i, MachineInstruction::FMul { .. }))
                .count()
        };
        assert_eq!(products(&insts), 1);
        let MachineInstruction::Move { dst: kept, src } = &insts[2] else {
            panic!("no copy after the product: {insts:?}");
        };
        assert_eq!(*src, MachineOperand::reg(1));
        assert!(insts[3..].contains(&MachineInstruction::Move {
            dst: MachineOperand::reg(2),
            src: kept.clone(),
        }));

        // Another value of the operand makes another product.
        let (_, insts) = float_products(vec![MachineInstruction::Move {
            dst: MachineOperand::reg(0),
            src: MachineOperand::FloatImmediate(3.0),
        }]);
        assert_eq!(products(&insts), 2);
    }
}
