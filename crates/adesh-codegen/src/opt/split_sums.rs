//! Sums over several registers in unrolled loops.
//!
//! In `s += a; s += b; s += c; s += d;`, every addition waits for the one
//! before. With a register for each of them that is added to `s` after the
//! loop, the processor does them at the same time. Additions wrap, so their
//! order makes no difference, unless something looks at the numbers on the
//! way: at their flags, for a check for overflow, or at the register.

use crate::error::CodegenError;
use crate::fast_hash::HashSet;
use crate::machine_ir::{
    MachineBlock, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
    RegisterClass, VirtualRegister,
};
use crate::opt::pass::MachinePass;
use std::collections::BTreeMap;

type Inst = MachineInstruction;
type Op = MachineOperand;

/// How many registers the values of a loop may take. More could end up in
/// memory, which costs more than this gains.
const MAX_REGISTERS: usize = 10;

/// For loops of one block.
#[derive(Default)]
pub struct SplitSumsPass;

fn op(reg: VirtualRegister) -> Op {
    Op::Register(MachineRegister::Virtual(reg))
}

/// The registers that the block only adds to, and where, if that is more than
/// once.
fn sums(func: &MachineFunction, index: usize) -> BTreeMap<VirtualRegister, Vec<usize>> {
    let live = &func.flags_live_after()[index];
    let insts = &func.blocks[index].instructions;
    let mut found: BTreeMap<VirtualRegister, Vec<usize>> = BTreeMap::new();
    let mut others = HashSet::default();
    for (at, inst) in insts.iter().enumerate() {
        if let Inst::Add {
            dst: Op::Register(MachineRegister::Virtual(reg)),
            src,
        } = inst
            && *src != op(*reg)
            && !live[at]
            && func.vreg_class(*reg) == RegisterClass::Gpr
            && func.vreg_widths.get(reg).is_none_or(|width| *width == 8)
        {
            found.entry(*reg).or_default().push(at);
            others.extend(virtuals(inst).filter(|used| used != reg));
        } else {
            others.extend(virtuals(inst));
            others.extend(inst.clobbered_vregs());
        }
    }
    found.retain(|reg, places| {
        // Steps by constants are those of a counter; there is nothing to wait
        // for but the counter itself.
        let is_sum = places.iter().any(
            |at| matches!(&insts[*at], Inst::Add { src, .. } if !matches!(src, Op::Immediate(_))),
        );
        places.len() > 1 && is_sum && !others.contains(reg)
    });
    found
}

fn virtuals(inst: &Inst) -> impl Iterator<Item = VirtualRegister> + use<> {
    inst.uses().into_iter().filter_map(|reg| match reg {
        MachineRegister::Virtual(reg) => Some(reg),
        MachineRegister::Physical(_) => None,
    })
}

impl MachinePass for SplitSumsPass {
    fn name(&self) -> &'static str {
        "SplitSums"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let mut changed = false;
        for index in (1..func.blocks.len()).rev() {
            let block = &func.blocks[index];
            let [
                ..,
                Inst::BranchCc { target, .. },
                Inst::Branch { target: out },
            ] = &block.instructions[..]
            else {
                continue;
            };
            let branches = block.instructions.iter();
            let branches = branches.filter(|inst| matches!(inst, Inst::BranchCc { .. }));
            let is_call = |inst: &Inst| matches!(inst, Inst::Call { .. } | Inst::Custom { .. });
            if *target != block.label
                || *out == block.label
                || branches.count() != 1
                || block.is_landing_pad
                || block.eh_landing_pad.is_some()
                || block.instructions.iter().any(is_call)
            {
                continue;
            }
            let (label, out) = (block.label.clone(), out.clone());
            let insts = block.instructions.iter();
            let mut used: HashSet<VirtualRegister> = insts.flat_map(virtuals).collect();
            let mut zeros = Vec::new();
            let mut totals = Vec::new();
            for (reg, places) in sums(func, index) {
                let free = MAX_REGISTERS.saturating_sub(used.len());
                let ways = (free + 1).min(places.len()).min(4);
                let mut parts = vec![reg];
                for _ in 1..ways {
                    let part = func.alloc_vreg();
                    used.insert(part);
                    zeros.push(Inst::Move {
                        dst: op(part),
                        src: Op::Immediate(0),
                    });
                    parts.push(part);
                }
                for (way, at) in places.into_iter().enumerate() {
                    if let Inst::Add { dst, .. } = &mut func.blocks[index].instructions[at] {
                        *dst = op(parts[way % ways]);
                    }
                }
                totals.extend(parts[1..].iter().map(|part| Inst::Add {
                    dst: op(reg),
                    src: op(*part),
                }));
            }
            if zeros.is_empty() {
                continue;
            }
            changed = true;
            let id = func.blocks.iter().map(|b| b.id).max().unwrap_or(0) + 1;
            let mut before = MachineBlock::new(id, format!("{label}.sums{id}"));
            let mut after = MachineBlock::new(id + 1, format!("{label}.total{id}"));
            before.is_cold = func.blocks[index].is_cold;
            after.is_cold = before.is_cold;
            zeros.push(Inst::Branch {
                target: label.clone(),
            });
            totals.push(Inst::Branch { target: out });
            before.instructions = zeros;
            after.instructions = totals;
            for (from, block) in func.blocks.iter_mut().enumerate() {
                for inst in &mut block.instructions {
                    if let Inst::Branch { target } | Inst::BranchCc { target, .. } = inst
                        && *target == label
                        && from != index
                    {
                        target.clone_from(&before.label);
                    }
                }
            }
            if let Some(Inst::Branch { target }) = func.blocks[index].instructions.last_mut() {
                target.clone_from(&after.label);
            }
            // A block that runs on into the loop now runs into the zeros.
            func.blocks.insert(index + 1, after);
            func.blocks.insert(index, before);
        }
        if changed {
            func.rebuild_cfg();
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::ConditionCode;

    fn add(dst: u32, src: Op) -> Inst {
        Inst::Add {
            dst: Op::reg(dst),
            src,
        }
    }

    /// A loop around `body` that counts with register 0, and how many
    /// registers `body` adds to afterwards.
    fn split(body: Vec<Inst>) -> usize {
        let mut func = MachineFunction::new("f");
        for _ in 0..8 {
            func.alloc_vreg();
        }
        func.blocks[0].instructions = vec![Inst::Branch {
            target: "loop".into(),
        }];
        let mut block = MachineBlock::new(1, "loop");
        block.instructions = body;
        block.instructions.extend([
            add(0, Op::imm(1)),
            Inst::Compare {
                lhs: Op::reg(0),
                rhs: Op::imm(100),
            },
            Inst::BranchCc {
                cc: ConditionCode::LessThan,
                target: "loop".into(),
            },
            Inst::Branch {
                target: "out".into(),
            },
        ]);
        func.blocks.push(block);
        let mut out = MachineBlock::new(2, "out");
        out.instructions = vec![Inst::Return];
        func.blocks.push(out);
        func.rebuild_cfg();
        let changed = SplitSumsPass.run_on_function(&mut func).unwrap();
        crate::opt::MachineIRVerifier::verify(&func).unwrap();
        let block = func.blocks.iter().find(|b| b.label == "loop").unwrap();
        let sums: HashSet<_> = block
            .instructions
            .iter()
            .filter_map(|inst| match inst {
                Inst::Add { dst, src } if *src != Op::imm(1) => Some(format!("{dst:?}")),
                _ => None,
            })
            .collect();
        // Every part starts at zero and is added at the end.
        let count = |start: &str, is: fn(&Inst) -> bool| {
            let block = func.blocks.iter().find(|b| b.label.starts_with(start));
            block.map_or(0, |b| b.instructions.iter().filter(|i| is(i)).count())
        };
        let zeros = count("loop.sums", |i| matches!(i, Inst::Move { .. }));
        let totals = count("loop.total", |i| matches!(i, Inst::Add { .. }));
        assert_eq!((zeros, totals), (sums.len() - 1, sums.len() - 1));
        assert_eq!(changed, sums.len() > 1);
        sums.len()
    }

    #[test]
    fn additions_that_nothing_looks_at_are_split() {
        let sum = |src: u32| add(1, Op::reg(src));
        assert_eq!(split(vec![sum(2), sum(3)]), 2);
        assert_eq!(split(vec![sum(2), sum(3), sum(4), sum(5)]), 4);
        assert_eq!(split(vec![sum(2)]), 1);
        // The flags are read.
        let check = Inst::SetCc {
            dst: Op::reg(6),
            cc: ConditionCode::Overflow,
        };
        assert_eq!(split(vec![sum(2), check, sum(3)]), 1);
        // The sum is read, or something else sets it.
        let read = Inst::Move {
            dst: Op::reg(6),
            src: Op::reg(1),
        };
        assert_eq!(split(vec![sum(2), read, sum(3)]), 1);
        let set = Inst::Move {
            dst: Op::reg(1),
            src: Op::reg(6),
        };
        assert_eq!(split(vec![sum(2), set, sum(3)]), 1);
        let double = Inst::Add {
            dst: Op::reg(1),
            src: Op::reg(1),
        };
        assert_eq!(split(vec![sum(2), double, sum(3)]), 1);
    }
}
