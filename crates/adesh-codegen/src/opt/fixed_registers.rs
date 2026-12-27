//! Computes arguments in the registers that calls take them in, and uses
//! results where calls leave them.
//!
//! The code that is lowered computes a value and copies it to the register of
//! the argument. The allocator cannot always give both the same register: the
//! value that an argument is computed from may be there. Computed in place,
//! `v1 = v0; v1 -= 1; rdi = v1` needs no register for `v1`.

use crate::error::CodegenError;
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, MoveLocation,
    PhysicalRegister, RegisterClass, VirtualRegister,
};
use crate::opt::lto::operands_mut;
use crate::opt::pass::MachinePass;

pub struct FixedRegisterPass;

type Inst = MachineInstruction;

fn operand(reg: MachineRegister) -> MachineOperand {
    MachineOperand::Register(reg)
}

fn mentions(inst: &Inst, reg: MachineRegister) -> bool {
    inst.uses().contains(&reg) || inst.defs().contains(&reg)
}

/// The destination and source of an instruction that computes its destination
/// from the two and touches no other register.
fn arithmetic(inst: &Inst) -> Option<(&MachineOperand, &MachineOperand)> {
    match inst {
        Inst::Add { dst, src }
        | Inst::Sub { dst, src }
        | Inst::And { dst, src }
        | Inst::Or { dst, src }
        | Inst::Xor { dst, src } => Some((dst, src)),
        _ => None,
    }
}

/// How many instructions mention each register.
fn count_mentions(func: &MachineFunction) -> Vec<u32> {
    let mut counts = vec![0; func.vreg_count as usize];
    for inst in func.blocks.iter().flat_map(|block| &block.instructions) {
        let mut regs = inst.uses();
        regs.extend(inst.defs());
        // Not all operands of these are in either list.
        regs.extend(
            inst.clobbered_vregs()
                .into_iter()
                .map(MachineRegister::Virtual),
        );
        regs.sort_unstable();
        regs.dedup();
        for reg in regs {
            if let MachineRegister::Virtual(reg) = reg
                && let Some(count) = counts.get_mut(reg.0 as usize)
            {
                *count += 1;
            }
        }
    }
    counts
}

/// Where the computation of `value` starts that `code` ends with, if it can
/// happen in `fixed`. `count` instructions mention `value`, with its copy.
///
/// Values computed in between must not be given `fixed`. That needs a use of
/// it that keeps it live, which there is if `kept_live`.
fn start_of_value(
    code: &[Inst],
    value: VirtualRegister,
    fixed: PhysicalRegister,
    count: u32,
    kept_live: bool,
) -> Option<usize> {
    let value = operand(MachineRegister::Virtual(value));
    let fixed = MachineRegister::Physical(fixed);
    let mut found = 1;
    for (at, inst) in code.iter().enumerate().rev().take(8) {
        if mentions(inst, fixed) {
            return None;
        }
        match inst {
            Inst::Move { dst, src } if *dst == value => {
                let simple = matches!(
                    src,
                    MachineOperand::Register(MachineRegister::Virtual(_))
                        | MachineOperand::Immediate(_)
                        | MachineOperand::StackSlot(_)
                );
                return (simple && *src != value && found + 1 == count).then_some(at);
            }
            Inst::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(_)),
                src,
            } if kept_live && *src != value && !matches!(src, MachineOperand::Memory { .. }) => {}
            _ => {
                let (dst, src) = arithmetic(inst)?;
                let other = matches!(dst, MachineOperand::Register(MachineRegister::Virtual(_)))
                    && *dst != value;
                if kept_live && other && *src != value {
                    continue;
                }
                let simple = matches!(
                    src,
                    MachineOperand::Register(MachineRegister::Virtual(_))
                        | MachineOperand::Immediate(_)
                );
                if *dst != value || *src == value || !simple {
                    return None;
                }
                found += 1;
            }
        }
    }
    None
}

fn is_word(func: &MachineFunction, reg: VirtualRegister) -> bool {
    func.vreg_class(reg) == RegisterClass::Gpr
        && func.vreg_widths.get(&reg).is_none_or(|width| *width == 8)
}

fn rename(code: &mut [Inst], from: MachineRegister, to: MachineRegister) {
    for place in code.iter_mut().flat_map(operands_mut) {
        if *place == operand(from) {
            *place = operand(to);
        }
    }
}

/// Compute the arguments that the parallel move at `at` copies in the
/// registers it copies them to. It then copies these to themselves, so that
/// they stay live.
fn compute_in_place(
    func: &mut MachineFunction,
    block: usize,
    at: usize,
    count_of: &impl Fn(VirtualRegister) -> u32,
) -> bool {
    let mut changed = false;
    let mut next = 0;
    loop {
        let (before, rest) = func.blocks[block].instructions.split_at(at);
        let Inst::ParallelMove { moves } = &rest[0] else {
            return changed;
        };
        let Some(copy) = moves.get(next) else {
            return changed;
        };
        next += 1;
        let (MoveLocation::PhysicalRegister(fixed), MoveLocation::VirtualRegister(value)) =
            (copy.dst, copy.src)
        else {
            continue;
        };
        let (from, to) = (
            MachineRegister::Virtual(value),
            MachineRegister::Physical(fixed),
        );
        let times_copied = moves.iter().filter(|other| other.src == copy.src).count();
        let in_address = moves.iter().any(|other| match &other.src {
            MoveLocation::Memory { base, index, .. } => {
                *base == from || index.is_some_and(|(index, _)| index == from)
            }
            _ => false,
        });
        if copy.size != 8
            || !fixed.is_gpr()
            || !is_word(func, value)
            || times_copied != 1
            || in_address
            || rest[0].uses().contains(&to)
        {
            continue;
        }
        let Some(start) = start_of_value(before, value, fixed, count_of(value), true) else {
            continue;
        };
        let code = &mut func.blocks[block].instructions;
        rename(&mut code[start..at], from, to);
        if let Inst::ParallelMove { moves } = &mut code[at] {
            moves[next - 1].src = MoveLocation::PhysicalRegister(fixed);
        }
        changed = true;
    }
}

impl MachinePass for FixedRegisterPass {
    fn name(&self) -> &'static str {
        "FixedRegisters"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let counts = count_mentions(func);
        let count_of = |reg: VirtualRegister| counts.get(reg.0 as usize).copied().unwrap_or(0);
        let mut changed = false;
        for block in 0..func.blocks.len() {
            for at in 0..func.blocks[block].instructions.len() {
                changed |= compute_in_place(func, block, at, &count_of);
            }
        }
        for index in 0..func.blocks.len() {
            let mut at = 0;
            while at < func.blocks[index].instructions.len() {
                let code = &func.blocks[index].instructions;
                let Inst::Move {
                    dst: MachineOperand::Register(dst),
                    src: MachineOperand::Register(src),
                } = code[at]
                else {
                    at += 1;
                    continue;
                };
                match (dst, src) {
                    (MachineRegister::Physical(fixed), MachineRegister::Virtual(value))
                        if fixed.is_gpr() && is_word(func, value) =>
                    {
                        let count = count_of(value);
                        let start = start_of_value(&code[..at], value, fixed, count, false);
                        if let Some(start) = start {
                            let code = &mut func.blocks[index].instructions;
                            rename(&mut code[start..at], src, dst);
                            code.remove(at);
                            changed = true;
                            continue;
                        }
                    }
                    // Nothing else may use the register in between, so only
                    // the next instruction can take the result.
                    (MachineRegister::Virtual(value), MachineRegister::Physical(fixed))
                        if fixed == PhysicalRegister::gpr(0)
                            && is_word(func, value)
                            && count_of(value) == 2 =>
                    {
                        let reads = code.get(at + 1).is_some_and(|next| match next {
                            Inst::Compare { lhs, rhs } => {
                                *lhs == operand(dst) && matches!(rhs, MachineOperand::Immediate(_))
                            }
                            next => arithmetic(next).is_some_and(|(to, from)| {
                                *from == operand(dst)
                                    && matches!(
                                        to,
                                        MachineOperand::Register(MachineRegister::Virtual(to))
                                            if *to != value
                                    )
                            }),
                        });
                        if reads {
                            let code = &mut func.blocks[index].instructions;
                            rename(&mut code[at + 1..at + 2], dst, src);
                            code.remove(at);
                            changed = true;
                            continue;
                        }
                    }
                    _ => {}
                }
                at += 1;
            }
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(reg: u32) -> MachineOperand {
        operand(MachineRegister::Virtual(VirtualRegister(reg)))
    }

    fn p(reg: u8) -> MachineOperand {
        operand(MachineRegister::Physical(PhysicalRegister(reg)))
    }

    fn mov(dst: MachineOperand, src: MachineOperand) -> Inst {
        Inst::Move { dst, src }
    }

    fn sub(dst: MachineOperand, src: MachineOperand) -> Inst {
        Inst::Sub { dst, src }
    }

    fn call() -> Inst {
        Inst::Call {
            target: MachineOperand::Symbol("g".into()),
            num_args: 1,
        }
    }

    fn run(code: Vec<Inst>) -> Vec<Inst> {
        let mut func = MachineFunction::new("f");
        for _ in 0..4 {
            func.alloc_vreg();
        }
        func.blocks[0].instructions = code;
        FixedRegisterPass.run_on_function(&mut func).unwrap();
        func.blocks.remove(0).instructions
    }

    #[test]
    fn arguments_are_computed_in_their_register() {
        let one = MachineOperand::Immediate(1);
        let code = vec![
            mov(v(1), v(0)),
            sub(v(1), one.clone()),
            mov(p(7), v(1)),
            call(),
        ];
        assert_eq!(run(code), [mov(p(7), v(0)), sub(p(7), one), call()]);
    }

    #[test]
    fn arguments_stay_live_until_the_call() {
        use crate::machine_ir::MoveOperation;
        let copy = |dst, src| MoveOperation::new(MoveLocation::phys(dst), src, 8);
        let from = |reg| MoveLocation::VirtualRegister(VirtualRegister(reg));
        let one = MachineOperand::Immediate(1);
        let both = |first, second| Inst::ParallelMove {
            moves: vec![copy(7, first), copy(6, second)],
        };
        let code = |first, second, moves| {
            let (a, b): (MachineOperand, MachineOperand) = (first, second);
            vec![
                mov(a.clone(), v(0)),
                sub(a, one.clone()),
                mov(b.clone(), v(3)),
                sub(b, v(0)),
                moves,
                call(),
            ]
        };
        assert_eq!(
            run(code(v(1), v(2), both(from(1), from(2)))),
            code(
                p(7),
                p(6),
                both(MoveLocation::phys(7), MoveLocation::phys(6))
            )
        );
        // The second argument is what the register of the first one holds.
        let swapped = code(v(1), v(2), both(from(1), MoveLocation::phys(7)));
        assert_eq!(run(swapped.clone()), swapped);
        let same = code(v(1), v(2), both(from(1), from(1)));
        assert_eq!(run(same.clone()), same);
    }

    #[test]
    fn values_with_other_uses_keep_their_register() {
        let one = MachineOperand::Immediate(1);
        let used_later = vec![mov(v(1), v(0)), mov(p(7), v(1)), call(), sub(v(2), v(1))];
        assert_eq!(run(used_later.clone()), used_later);
        // The register holds another argument already, or a part of the sum.
        let taken = vec![mov(v(1), p(7)), sub(v(1), one.clone()), mov(p(7), v(1))];
        assert_eq!(run(taken.clone()), taken);
        let between = vec![mov(v(1), v(0)), call(), mov(p(7), v(1))];
        assert_eq!(run(between.clone()), between);
        // Without its first value, this is not all of the computation.
        let half = vec![sub(v(1), one), mov(p(7), v(1))];
        assert_eq!(run(half.clone()), half);
    }

    #[test]
    fn results_are_used_where_they_are() {
        let code = vec![call(), mov(v(1), p(0)), sub(v(2), v(1))];
        assert_eq!(run(code), [call(), sub(v(2), p(0))]);
        let twice = vec![call(), mov(v(1), p(0)), sub(v(1), v(1))];
        assert_eq!(run(twice.clone()), twice);
        let later = vec![call(), mov(v(1), p(0)), sub(v(2), v(3)), sub(v(2), v(1))];
        assert_eq!(run(later.clone()), later);
    }
}
