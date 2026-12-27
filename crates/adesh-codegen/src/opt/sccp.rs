//! Conditional Constant Propagation (SCCP).
//!
//! Follows control flow from the entry block, tracks which virtual registers
//! hold a known constant, and resolves conditional branches whose outcome is
//! known. Only edges that can execute contribute, so a constant survives a join
//! whose other predecessor is unreachable.
//!
//! Machine IR is not SSA, so the lattice is kept per block entry (dense) and
//! not per definition (sparse). A block that is not in `entry` is `Top`; a
//! register missing from a reached block's map is `Bottom`.

use crate::error::CodegenError;
use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    ConditionCode, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
    RegisterClass, VirtualRegister,
};
use crate::opt::pass::MachinePass;
use std::collections::VecDeque;

type Constants = HashMap<VirtualRegister, i64>;

/// Operands of the comparison that last defined the flags, when known.
#[derive(Clone, Copy)]
struct KnownFlags {
    lhs: i64,
    rhs: i64,
    /// `Test` computes `lhs & rhs`; `Compare` computes `lhs - rhs`.
    is_test: bool,
    width: Option<u8>,
}

#[derive(Default)]
pub struct SCCPPass {
    /// Native register width in bytes, when the target is known. Registers
    /// without an explicit width have this size.
    word_bytes: Option<u8>,
}

impl SCCPPass {
    /// Without target information, a branch is resolved only when every
    /// register width agrees on its outcome.
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_word_bytes(word_bytes: Option<u8>) -> Self {
        Self { word_bytes }
    }

    fn width_of(&self, func: &MachineFunction, vreg: VirtualRegister) -> Option<u8> {
        func.vreg_widths.get(&vreg).copied().or(self.word_bytes)
    }

    fn operand_constant(op: &MachineOperand, known: &Constants) -> Option<i64> {
        match op {
            MachineOperand::Immediate(n) => Some(*n),
            MachineOperand::Register(MachineRegister::Virtual(v)) => known.get(v).copied(),
            _ => None,
        }
    }

    fn operand_width(&self, func: &MachineFunction, op: &MachineOperand) -> Option<u8> {
        match op {
            MachineOperand::Register(MachineRegister::Virtual(v)) => self.width_of(func, *v),
            _ => None,
        }
    }

    /// Outcome of `cc`, or `None` when it cannot be decided.
    fn evaluate(cc: ConditionCode, flags: KnownFlags) -> Option<bool> {
        match flags.width {
            Some(width) => evaluate_at_width(cc, flags, width),
            None => {
                let mut outcomes = [1u8, 2, 3, 4, 8]
                    .into_iter()
                    .map(|width| evaluate_at_width(cc, flags, width));
                let first = outcomes.next().flatten()?;
                outcomes.all(|o| o == Some(first)).then_some(first)
            }
        }
    }

    /// Apply `inst` to the known constants and flags.
    fn transfer(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
        known: &mut Constants,
        flags: &mut Option<KnownFlags>,
    ) {
        match inst {
            MachineInstruction::Compare { lhs, rhs } | MachineInstruction::Test { lhs, rhs } => {
                *flags = match (
                    Self::operand_constant(lhs, known),
                    Self::operand_constant(rhs, known),
                ) {
                    (Some(l), Some(r)) => {
                        let widths = (self.operand_width(func, lhs), self.operand_width(func, rhs));
                        Some(KnownFlags {
                            lhs: l,
                            rhs: r,
                            is_test: matches!(inst, MachineInstruction::Test { .. }),
                            width: match widths {
                                (Some(a), Some(b)) if a != b => None,
                                (a, b) => a.or(b),
                            },
                        })
                    }
                    _ => None,
                };
                return;
            }
            _ if !inst.preserves_flags() => *flags = None,
            _ => {}
        }

        let result = self.constant_result(func, inst, known);
        for v in inst.clobbered_vregs() {
            known.remove(&v);
        }
        if let Some((v, value)) = result {
            known.insert(v, value);
        }
    }

    /// The constant `inst` leaves in its destination, when computable.
    fn constant_result(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
        known: &Constants,
    ) -> Option<(VirtualRegister, i64)> {
        let vreg = |op: &MachineOperand| match op {
            MachineOperand::Register(MachineRegister::Virtual(v))
                if func.vreg_class(*v) == RegisterClass::Gpr =>
            {
                Some(*v)
            }
            _ => None,
        };
        if let MachineInstruction::Move { dst, src } = inst {
            let dst = vreg(dst)?;
            if let Some(src) = vreg(src)
                && !func.is_full_copy(dst, src)
            {
                return None;
            }
            return Some((dst, Self::operand_constant(src, known)?));
        }
        // These agree modulo 2^width for every width, so no truncation is
        // needed here; comparisons truncate when they read the value.
        let (dst, src, op): (_, _, fn(i64, i64) -> i64) = match inst {
            MachineInstruction::Add { dst, src } => (dst, src, i64::wrapping_add),
            MachineInstruction::Sub { dst, src } => (dst, src, i64::wrapping_sub),
            MachineInstruction::Mul { dst, src } => (dst, src, i64::wrapping_mul),
            MachineInstruction::And { dst, src } => (dst, src, |a, b| a & b),
            MachineInstruction::Or { dst, src } => (dst, src, |a, b| a | b),
            MachineInstruction::Xor { dst, src } => (dst, src, |a, b| a ^ b),
            _ => return None,
        };
        let dst = vreg(dst)?;
        let rhs = Self::operand_constant(src, known)?;
        Some((dst, op(known.get(&dst).copied()?, rhs)))
    }
}

/// Evaluate `cc` on `width`-byte operands, exactly as the CPU would.
fn evaluate_at_width(cc: ConditionCode, flags: KnownFlags, width: u8) -> Option<bool> {
    let bits = u32::from(width)
        .checked_mul(8)
        .filter(|b| (1..=64).contains(b))?;
    let shift = 64 - bits;
    let signed = |x: i64| (x << shift) >> shift;
    let unsigned = |x: i64| ((x as u64) << shift) >> shift;
    let (l, r) = if flags.is_test {
        // `test` clears carry and overflow, so it compares `a & b` with zero.
        (flags.lhs & flags.rhs, 0)
    } else {
        (flags.lhs, flags.rhs)
    };
    let (sl, sr, ul, ur) = (signed(l), signed(r), unsigned(l), unsigned(r));
    match cc {
        ConditionCode::Equal | ConditionCode::Zero => Some(ul == ur),
        ConditionCode::NotEqual | ConditionCode::NotZero => Some(ul != ur),
        ConditionCode::LessThan => Some(sl < sr),
        ConditionCode::LessOrEqual => Some(sl <= sr),
        ConditionCode::GreaterThan => Some(sl > sr),
        ConditionCode::GreaterOrEqual => Some(sl >= sr),
        ConditionCode::Below => Some(ul < ur),
        ConditionCode::BelowOrEqual => Some(ul <= ur),
        ConditionCode::Above => Some(ul > ur),
        ConditionCode::AboveOrEqual => Some(ul >= ur),
        // Parity depends on the low result byte on x86 and means "unordered"
        // after a float compare. Leave these branches alone.
        ConditionCode::Parity | ConditionCode::NotParity => None,
        // Known flags come from compares, never from the arithmetic these test.
        ConditionCode::Overflow | ConditionCode::NoOverflow => None,
    }
}

/// Registers referenced from more than one block. Only these can carry a fact
/// across a block boundary, which keeps the per-block maps small.
fn cross_block_vregs(func: &MachineFunction) -> HashSet<VirtualRegister> {
    let mut home: HashMap<VirtualRegister, usize> = HashMap::default();
    let mut crossing = HashSet::default();
    for (b, block) in func.blocks.iter().enumerate() {
        for inst in &block.instructions {
            for reg in inst.uses().into_iter().chain(inst.defs()) {
                if let MachineRegister::Virtual(v) = reg
                    && *home.entry(v).or_insert(b) != b
                {
                    crossing.insert(v);
                }
            }
        }
    }
    crossing
}

fn is_tail_jump(inst: &MachineInstruction) -> bool {
    matches!(inst, MachineInstruction::Custom { name, .. } if name == "tail_jmp")
}

impl MachinePass for SCCPPass {
    fn name(&self) -> &'static str {
        "SCCP"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        if func.blocks.is_empty() {
            return Ok(false);
        }
        let position: HashMap<&str, usize> = func
            .blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.label.as_str(), i))
            .collect();
        let crossing = cross_block_vregs(func);

        let mut entry: Vec<Option<Constants>> = vec![None; func.blocks.len()];
        entry[0] = Some(Constants::default());
        let mut worklist = VecDeque::from([0usize]);

        while let Some(b) = worklist.pop_front() {
            let Some(mut known) = entry[b].clone() else {
                continue;
            };
            let block = &func.blocks[b];
            let mut flags = None;
            let mut edges: Vec<(usize, Constants)> = Vec::new();
            let mut falls_through = true;
            let target_of = |label: &String| {
                position.get(label.as_str()).copied().ok_or_else(|| {
                    CodegenError::new("sccp", format!("unknown branch target '{label}'"))
                        .with_function(&func.name)
                })
            };

            if let Some(pad) = &block.eh_landing_pad {
                // Any call in the block can unwind, so nothing is known there.
                edges.push((target_of(pad)?, Constants::default()));
            }
            for inst in &block.instructions {
                match inst {
                    MachineInstruction::BranchCc { cc, target } => {
                        match flags.and_then(|f| Self::evaluate(*cc, f)) {
                            Some(false) => {}
                            Some(true) => {
                                edges.push((target_of(target)?, known.clone()));
                                falls_through = false;
                                break;
                            }
                            None => edges.push((target_of(target)?, known.clone())),
                        }
                    }
                    MachineInstruction::Branch { target } => {
                        edges.push((target_of(target)?, known.clone()));
                        falls_through = false;
                        break;
                    }
                    MachineInstruction::Return => {
                        falls_through = false;
                        break;
                    }
                    _ if is_tail_jump(inst) => {
                        falls_through = false;
                        break;
                    }
                    _ => self.transfer(func, inst, &mut known, &mut flags),
                }
            }
            if falls_through && b + 1 < func.blocks.len() {
                edges.push((b + 1, known));
            }

            for (succ, mut incoming) in edges {
                incoming.retain(|v, _| crossing.contains(v));
                match &mut entry[succ] {
                    // Meet: keep only constants both sides agree on.
                    Some(current) => {
                        let before = current.len();
                        current.retain(|v, c| incoming.get(v) == Some(c));
                        if current.len() != before {
                            worklist.push_back(succ);
                        }
                    }
                    slot @ None => {
                        *slot = Some(incoming);
                        worklist.push_back(succ);
                    }
                }
            }
        }

        // Rewrite with the fixed-point facts. Blocks never reached are left to
        // dead-code elimination.
        let mut changed = false;
        for (b, facts) in entry.into_iter().enumerate() {
            let Some(mut known) = facts else { continue };
            let mut flags = None;
            let mut decisions: Vec<(usize, bool)> = Vec::new();
            for (i, inst) in func.blocks[b].instructions.iter().enumerate() {
                match inst {
                    MachineInstruction::BranchCc { cc, .. } => {
                        if let Some(taken) = flags.and_then(|f| Self::evaluate(*cc, f)) {
                            decisions.push((i, taken));
                            if taken {
                                break;
                            }
                        }
                    }
                    MachineInstruction::Branch { .. } | MachineInstruction::Return => break,
                    _ => self.transfer(func, inst, &mut known, &mut flags),
                }
            }
            let instructions = &mut func.blocks[b].instructions;
            for (i, taken) in decisions.into_iter().rev() {
                changed = true;
                if taken {
                    if let MachineInstruction::BranchCc { target, .. } = &instructions[i] {
                        let target = target.clone();
                        instructions.truncate(i);
                        instructions.push(MachineInstruction::Branch { target });
                    }
                } else {
                    instructions.remove(i);
                }
            }
        }

        if changed {
            func.rebuild_cfg();
        }
        Ok(changed)
    }
}
