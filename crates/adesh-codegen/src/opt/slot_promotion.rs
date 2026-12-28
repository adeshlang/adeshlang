//! Keeps local variables in registers instead of the frame ("mem2reg").
//!
//! Lowering gives every variable a stack slot, which is loaded for each read
//! and written for each assignment. A slot that only plain loads and stores
//! touch is no different from a virtual register, so it becomes one. The
//! register allocator then decides which of them get a real register.
//!
//! Lowering has to name the slots it hands out as single words
//! ([`MachineFunction::scalar_slots`]). Everything else about them is checked
//! here:
//!
//! - no register holds the address of the slot, and no instruction reaches it
//!   through the frame pointer;
//! - every access is a load, store or move of the whole word;
//! - no code that runs after an exception reads it, since unwinding restores
//!   memory and callee-saved registers only.

use crate::error::CodegenError;
use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, PhysicalRegister,
    RegisterClass, VirtualRegister,
};
use crate::opt::pass::MachinePass;
use std::collections::BTreeSet;

const WORD: i32 = 8;

#[derive(Default)]
pub struct SlotPromotionPass {
    /// The register that addresses the frame; the pass does nothing without.
    frame_pointer: Option<PhysicalRegister>,
}

impl SlotPromotionPass {
    pub fn new(frame_pointer: Option<PhysicalRegister>) -> Self {
        Self { frame_pointer }
    }

    /// The slots that only loads and stores of the whole word touch.
    pub fn private_slots(&self, func: &MachineFunction) -> BTreeSet<i32> {
        let slots = self.candidates(func, &HashSet::default());
        slots.into_keys().collect()
    }

    /// The slots that only loads and stores of the whole word touch, with the
    /// class of the values, except those that the blocks in `after_unwinding`
    /// use.
    fn candidates(
        &self,
        func: &MachineFunction,
        after_unwinding: &HashSet<u32>,
    ) -> HashMap<i32, RegisterClass> {
        let Some(frame_pointer) = self.frame_pointer else {
            return HashMap::default();
        };
        let mut slots: HashMap<i32, Option<RegisterClass>> =
            func.scalar_slots.iter().map(|slot| (*slot, None)).collect();
        // Drop the slots that share a byte with the word at `offset`.
        fn drop_at(slots: &mut HashMap<i32, Option<RegisterClass>>, offset: i32) {
            slots.retain(|slot, _| (i64::from(*slot) - i64::from(offset)).abs() >= WORD.into());
        }
        for block in &func.blocks {
            for (index, inst) in block.instructions.iter().enumerate() {
                if let Some((slot, value)) = whole_word_access(func, inst) {
                    if after_unwinding.contains(&block.id) {
                        slots.remove(&slot);
                    } else {
                        // An access in the middle of another slot.
                        slots.retain(|other, _| {
                            *other == slot
                                || (i64::from(*other) - i64::from(slot)).abs() >= WORD.into()
                        });
                        if let Some(class) = slots.get_mut(&slot)
                            && let Some(value) = value
                            && *class != Some(RegisterClass::Float)
                        {
                            *class = Some(value);
                        }
                    }
                    continue;
                }
                for operand in operands(inst) {
                    match operand {
                        // Vectors can cover any number of words.
                        MachineOperand::StackSlot(slot) => {
                            let end = i64::from(slot) + 64;
                            slots.retain(|other, _| {
                                let other = i64::from(*other);
                                other + i64::from(WORD) <= i64::from(slot) || other >= end
                            });
                        }
                        MachineOperand::Memory {
                            base: MachineRegister::Physical(base),
                            offset,
                            index: None,
                        } if base == frame_pointer => drop_at(&mut slots, offset),
                        MachineOperand::Memory { base, index, .. }
                            if base == MachineRegister::Physical(frame_pointer)
                                || index.is_some_and(|(index, _)| {
                                    index == MachineRegister::Physical(frame_pointer)
                                }) =>
                        {
                            return HashMap::default();
                        }
                        MachineOperand::Register(MachineRegister::Physical(reg))
                            if reg == frame_pointer =>
                        {
                            match address_taken(inst, block.instructions.get(index + 1)) {
                                Some(offset) => drop_at(&mut slots, offset),
                                None => return HashMap::default(),
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        slots
            .into_iter()
            .filter_map(|(slot, class)| Some((slot, class?)))
            .collect()
    }
}

/// The slot that `inst` loads or stores as a whole, and the class of the
/// register on the other side.
fn whole_word_access(
    func: &MachineFunction,
    inst: &MachineInstruction,
) -> Option<(i32, Option<RegisterClass>)> {
    let (slot, value) = match inst {
        MachineInstruction::Load {
            dst: dst @ MachineOperand::Register(MachineRegister::Virtual(_)),
            src: MachineOperand::StackSlot(slot),
            size: 8,
        }
        | MachineInstruction::Move {
            dst: dst @ MachineOperand::Register(MachineRegister::Virtual(_)),
            src: MachineOperand::StackSlot(slot),
        } => (*slot, dst),
        MachineInstruction::Store {
            dst: MachineOperand::StackSlot(slot),
            src,
            size: 8,
        }
        | MachineInstruction::Move {
            dst: MachineOperand::StackSlot(slot),
            src,
        } => (*slot, src),
        _ => return None,
    };
    let class = match value {
        MachineOperand::Immediate(_) => Some(None),
        MachineOperand::Register(MachineRegister::Virtual(reg)) => {
            let is_word = func.vreg_widths.get(reg).is_none_or(|width| *width == 8)
                && !func.vreg_vector_types.contains_key(reg);
            is_word.then(|| Some(func.vreg_class(*reg)))
        }
        MachineOperand::Register(MachineRegister::Physical(reg)) => Some(Some(reg.class())),
        _ => None,
    };
    Some((slot, class?))
}

/// The frame offset that `inst`, which reads the frame pointer, and the
/// instruction after it compute: `v = fp; v -= n`.
fn address_taken(inst: &MachineInstruction, next: Option<&MachineInstruction>) -> Option<i32> {
    let MachineInstruction::Move {
        dst: address @ MachineOperand::Register(MachineRegister::Virtual(_)),
        ..
    } = inst
    else {
        return None;
    };
    let offset = match next? {
        MachineInstruction::Sub {
            dst,
            src: MachineOperand::Immediate(n),
        } if dst == address => n.checked_neg()?,
        MachineInstruction::Add {
            dst,
            src: MachineOperand::Immediate(n),
        } if dst == address => *n,
        _ => return None,
    };
    i32::try_from(offset).ok()
}

fn operands(inst: &MachineInstruction) -> Vec<MachineOperand> {
    if let MachineInstruction::ParallelMove { moves } = inst {
        return moves
            .iter()
            .flat_map(|movement| [&movement.src, &movement.dst])
            .map(crate::machine_ir::MoveLocation::to_operand)
            .collect();
    }
    crate::opt::lto::operands_mut(&mut inst.clone())
        .into_iter()
        .map(|operand| operand.clone())
        .collect()
}

/// The blocks that can run after an exception reached a landing pad here.
fn blocks_after_unwinding(func: &MachineFunction) -> HashSet<u32> {
    let mut pending: Vec<u32> = func
        .blocks
        .iter()
        .filter(|block| block.is_landing_pad || func.eh_landing_pads.contains_key(&block.label))
        .map(|block| block.id)
        .collect();
    let successors: HashMap<u32, &[u32]> = func
        .blocks
        .iter()
        .map(|block| (block.id, block.successors.as_slice()))
        .collect();
    let mut reached = HashSet::default();
    while let Some(id) = pending.pop() {
        if reached.insert(id) {
            pending.extend(successors.get(&id).into_iter().copied().flatten());
        }
    }
    reached
}

/// The registers that some path reads before it writes them.
fn read_before_written(
    func: &MachineFunction,
    registers: &HashSet<VirtualRegister>,
) -> Vec<VirtualRegister> {
    let mut live: HashMap<u32, HashSet<VirtualRegister>> = HashMap::default();
    loop {
        let mut changed = false;
        for block in func.blocks.iter().rev() {
            let mut now: HashSet<VirtualRegister> = block
                .successors
                .iter()
                .filter_map(|id| live.get(id))
                .flatten()
                .copied()
                .collect();
            for inst in block.instructions.iter().rev() {
                for reg in inst.defs() {
                    if let MachineRegister::Virtual(reg) = reg {
                        now.remove(&reg);
                    }
                }
                now.extend(inst.uses().into_iter().filter_map(|reg| match reg {
                    MachineRegister::Virtual(reg) if registers.contains(&reg) => Some(reg),
                    _ => None,
                }));
            }
            if live.get(&block.id) != Some(&now) {
                live.insert(block.id, now);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let entry = live.remove(&func.blocks[0].id).unwrap_or_default();
    let mut entry: Vec<_> = entry.into_iter().collect();
    entry.sort_unstable();
    entry
}

impl MachinePass for SlotPromotionPass {
    fn name(&self) -> &'static str {
        "SlotPromotion"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        if func.scalar_slots.is_empty() || func.blocks.is_empty() {
            return Ok(false);
        }
        func.rebuild_cfg();
        let mut slots: Vec<_> = self
            .candidates(func, &blocks_after_unwinding(func))
            .into_iter()
            .collect();
        func.scalar_slots.clear();
        if slots.is_empty() {
            return Ok(false);
        }
        slots.sort_unstable_by_key(|(slot, _)| *slot);
        let mut registers = HashMap::default();
        for (slot, class) in slots {
            let reg = if class == RegisterClass::Float {
                func.alloc_fp_vreg()
            } else {
                func.alloc_vreg()
            };
            registers.insert(slot, reg);
        }
        let operand = |reg| MachineOperand::Register(MachineRegister::Virtual(reg));
        let mut blocks = std::mem::take(&mut func.blocks);
        for block in &mut blocks {
            let mut rewritten = Vec::with_capacity(block.instructions.len());
            for inst in block.instructions.drain(..) {
                let inst = match inst {
                    MachineInstruction::Load {
                        dst,
                        src: MachineOperand::StackSlot(slot),
                        ..
                    }
                    | MachineInstruction::Move {
                        dst,
                        src: MachineOperand::StackSlot(slot),
                    } if registers.contains_key(&slot) => MachineInstruction::Move {
                        dst,
                        src: operand(registers[&slot]),
                    },
                    MachineInstruction::Store {
                        dst: MachineOperand::StackSlot(slot),
                        src,
                        ..
                    }
                    | MachineInstruction::Move {
                        dst: MachineOperand::StackSlot(slot),
                        src,
                    } if registers.contains_key(&slot) => {
                        let reg = registers[&slot];
                        let mut src = src;
                        if matches!(src, MachineOperand::Immediate(_))
                            && func.vreg_class(reg) == RegisterClass::Float
                        {
                            let bits = operand(func.alloc_vreg());
                            rewritten.push(MachineInstruction::Move {
                                dst: bits.clone(),
                                src,
                            });
                            src = bits;
                        }
                        MachineInstruction::Move {
                            dst: operand(reg),
                            src,
                        }
                    }
                    other => other,
                };
                rewritten.push(inst);
            }
            block.instructions = rewritten;
        }
        func.blocks = blocks;

        // The frame starts with whatever was there; a register needs a value.
        let all = registers.into_values().collect();
        for reg in read_before_written(func, &all) {
            let mut zero = MachineOperand::Immediate(0);
            let mut start = Vec::new();
            if func.vreg_class(reg) == RegisterClass::Float {
                let bits = operand(func.alloc_vreg());
                start.push(MachineInstruction::Move {
                    dst: bits.clone(),
                    src: zero,
                });
                zero = bits;
            }
            start.push(MachineInstruction::Move {
                dst: operand(reg),
                src: zero,
            });
            func.blocks[0].instructions.splice(0..0, start);
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::ConditionCode;

    const FP: PhysicalRegister = PhysicalRegister::gpr(5);

    fn v(n: u32) -> MachineOperand {
        MachineOperand::Register(MachineRegister::Virtual(VirtualRegister(n)))
    }

    fn phys(reg: PhysicalRegister) -> MachineOperand {
        MachineOperand::Register(MachineRegister::Physical(reg))
    }

    fn slot(offset: i32) -> MachineOperand {
        MachineOperand::StackSlot(offset)
    }

    fn load(dst: MachineOperand, src: MachineOperand) -> MachineInstruction {
        MachineInstruction::Load { dst, src, size: 8 }
    }

    fn store(dst: MachineOperand, src: MachineOperand) -> MachineInstruction {
        MachineInstruction::Store { dst, src, size: 8 }
    }

    fn mov(dst: MachineOperand, src: MachineOperand) -> MachineInstruction {
        MachineInstruction::Move { dst, src }
    }

    /// A function with the words -8 and -16 in its frame.
    fn function(body: Vec<MachineInstruction>) -> MachineFunction {
        let mut func = MachineFunction::new("f");
        func.vreg_count = 10;
        func.stack_size = 16;
        func.scalar_slots.extend([-8, -16]);
        func.blocks[0].instructions = body;
        func.blocks[0].instructions.push(MachineInstruction::Return);
        func.rebuild_cfg();
        func
    }

    fn run(func: &mut MachineFunction) {
        SlotPromotionPass::new(Some(FP))
            .run_on_function(func)
            .expect("the pass runs");
        crate::opt::MachineIRVerifier::verify(func).expect("valid afterwards");
    }

    /// Which of the two words the function still touches in memory.
    fn in_memory(func: &MachineFunction) -> Vec<i32> {
        let mut found: Vec<i32> = func
            .blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .flat_map(operands)
            .filter_map(|operand| match operand {
                MachineOperand::StackSlot(offset) => Some(offset),
                _ => None,
            })
            .collect();
        found.sort_unstable();
        found.dedup();
        found
    }

    #[test]
    fn plain_loads_and_stores_become_moves() {
        let mut func = function(vec![
            store(slot(-8), MachineOperand::Immediate(3)),
            mov(slot(-16), v(1)),
            load(v(2), slot(-8)),
            mov(v(3), slot(-16)),
        ]);
        run(&mut func);
        assert!(in_memory(&func).is_empty(), "{:?}", func.blocks);
    }

    #[test]
    fn nothing_moves_without_a_known_frame_pointer() {
        let mut func = function(vec![store(slot(-8), v(1)), load(v(2), slot(-8))]);
        let changed = SlotPromotionPass::new(None).run_on_function(&mut func);
        assert!(!changed.expect("the pass runs"));
        assert_eq!(in_memory(&func), [-8]);
    }

    #[test]
    fn a_slot_whose_address_is_taken_stays() {
        let mut func = function(vec![
            store(slot(-8), v(1)),
            store(slot(-16), v(1)),
            mov(v(4), phys(FP)),
            MachineInstruction::Sub {
                dst: v(4),
                src: MachineOperand::Immediate(16),
            },
            load(v(2), slot(-8)),
            load(v(3), slot(-16)),
        ]);
        run(&mut func);
        assert_eq!(in_memory(&func), [-16]);
    }

    #[test]
    fn an_address_that_is_not_understood_keeps_every_slot() {
        let mut func = function(vec![
            store(slot(-8), v(1)),
            mov(v(4), phys(FP)),
            MachineInstruction::Add {
                dst: v(4),
                src: v(5),
            },
            load(v(2), slot(-8)),
        ]);
        run(&mut func);
        assert_eq!(in_memory(&func), [-8]);
    }

    #[test]
    fn access_through_the_frame_pointer_keeps_the_slot() {
        let mut func = function(vec![
            store(slot(-8), v(1)),
            store(slot(-16), v(1)),
            load(
                v(2),
                MachineOperand::Memory {
                    base: MachineRegister::Physical(FP),
                    offset: -8,
                    index: None,
                },
            ),
            load(v(3), slot(-16)),
        ]);
        run(&mut func);
        assert_eq!(in_memory(&func), [-8]);
    }

    #[test]
    fn partial_and_overlapping_accesses_keep_the_slot() {
        for part in [
            MachineInstruction::Load {
                dst: v(2),
                src: slot(-8),
                size: 4,
            },
            // Covers the end of one word and the start of the other.
            load(v(2), slot(-12)),
        ] {
            let mut func = function(vec![store(slot(-8), v(1)), part, load(v(3), slot(-8))]);
            run(&mut func);
            assert!(in_memory(&func).contains(&-8), "{:?}", func.blocks);
        }
    }

    #[test]
    fn a_slot_read_after_unwinding_stays() {
        let mut func = function(vec![
            store(slot(-8), v(1)),
            store(slot(-16), v(1)),
            load(v(2), slot(-16)),
        ]);
        let pad = func.create_block("pad") as usize;
        func.blocks[pad].is_landing_pad = true;
        func.eh_landing_pads
            .insert("pad".to_string(), crate::machine_ir::MachineEhKind::Catch);
        func.blocks[pad].push(MachineInstruction::Branch {
            target: "after".to_string(),
        });
        // The slot is read in a block that the landing pad only leads to.
        let after = func.create_block("after") as usize;
        func.blocks[after].push(load(v(3), slot(-8)));
        func.blocks[after].push(MachineInstruction::Return);
        func.blocks[0].eh_landing_pad = Some("pad".to_string());
        run(&mut func);
        assert_eq!(in_memory(&func), [-8]);
    }

    #[test]
    fn a_word_read_before_it_is_written_has_a_value() {
        // Only one way to the end writes the slot.
        let mut func = function(vec![]);
        func.blocks[0].instructions = vec![
            MachineInstruction::Compare {
                lhs: v(1),
                rhs: MachineOperand::Immediate(0),
            },
            MachineInstruction::BranchCc {
                cc: ConditionCode::Equal,
                target: "end".to_string(),
            },
            MachineInstruction::Branch {
                target: "write".to_string(),
            },
        ];
        let write = func.create_block("write") as usize;
        func.blocks[write].push(store(slot(-8), v(1)));
        func.blocks[write].push(MachineInstruction::Branch {
            target: "end".to_string(),
        });
        let end = func.create_block("end") as usize;
        func.blocks[end].push(load(v(2), slot(-8)));
        func.blocks[end].push(MachineInstruction::Return);
        run(&mut func);
        assert!(in_memory(&func).is_empty());
        assert!(
            matches!(
                func.blocks[0].instructions[0],
                MachineInstruction::Move {
                    src: MachineOperand::Immediate(0),
                    ..
                }
            ),
            "{:?}",
            func.blocks[0]
        );
    }

    #[test]
    fn a_number_with_a_fraction_gets_a_register_for_those() {
        let mut func = function(vec![]);
        let float = func.alloc_fp_vreg();
        let float = MachineOperand::Register(MachineRegister::Virtual(float));
        func.blocks[0].instructions = vec![
            store(slot(-8), MachineOperand::Immediate(0)),
            store(slot(-8), float.clone()),
            load(float, slot(-8)),
            MachineInstruction::Return,
        ];
        run(&mut func);
        assert!(in_memory(&func).is_empty());
        for inst in &func.blocks[0].instructions {
            if let MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                src: MachineOperand::Immediate(_),
            } = inst
            {
                assert_eq!(func.vreg_class(*dst), RegisterClass::Gpr);
            }
        }
    }
}
