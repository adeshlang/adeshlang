//! Alias Analysis, Dead-Store Elimination (DSE), and Load-Store Forwarding.
//!
//! Provides progressive alias queries (stack slots, immutable globals, base+offset disjoint ranges)
//! and optimizations to eliminate redundant memory operations.

use crate::error::CodegenError;
use crate::fast_hash::HashMap;
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, RegisterClass,
    VirtualRegister,
};
use crate::opt::memory_effects::MemoryEffect;
use crate::opt::pass::MachinePass;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AliasResult {
    NoAlias,
    MayAlias,
    MustAlias,
    /// The provenance or range information is insufficient to make a safe
    /// aliasing claim. Optimizations must treat this as potentially aliasing.
    Unknown,
}

pub struct AliasAnalysis;

impl AliasAnalysis {
    /// Determine aliasing between two memory operands.
    pub fn alias(op1: &MachineOperand, op2: &MachineOperand) -> AliasResult {
        match (op1, op2) {
            // Level 1: Distinct stack slots never alias
            (MachineOperand::StackSlot(s1), MachineOperand::StackSlot(s2)) => {
                if s1 == s2 {
                    AliasResult::MustAlias
                } else {
                    AliasResult::NoAlias
                }
            }

            // Level 2 & 3: Memory operands with base and offset
            (
                MachineOperand::Memory {
                    base: b1,
                    offset: off1,
                    index: idx1,
                    ..
                },
                MachineOperand::Memory {
                    base: b2,
                    offset: off2,
                    index: idx2,
                    ..
                },
            ) => {
                if b1 == b2 && idx1 == idx2 {
                    if off1 == off2 {
                        AliasResult::MustAlias
                    } else {
                        // Without access widths, different offsets from the
                        // same base are not provably disjoint.
                        AliasResult::MayAlias
                    }
                } else {
                    AliasResult::Unknown
                }
            }

            // Stack slot vs non-stack memory
            (MachineOperand::StackSlot(_), MachineOperand::Memory { base, .. })
            | (MachineOperand::Memory { base, .. }, MachineOperand::StackSlot(_)) => {
                // A register identity does not prove provenance. A non-stack
                // pointer may still point into a stack object or an aliased
                // global, so this must remain conservative.
                let _ = base;
                AliasResult::Unknown
            }

            (MachineOperand::Symbol(a), MachineOperand::Symbol(b)) if a == b => {
                AliasResult::MustAlias
            }
            (MachineOperand::Symbol(_), MachineOperand::Symbol(_)) => AliasResult::NoAlias,
            _ => AliasResult::Unknown,
        }
    }
}

/// Dead-Store Elimination Pass (DSE).
/// Removes stores that are immediately overwritten without an intervening read or aliasing call.
pub struct DeadStoreEliminationPass;

impl Default for DeadStoreEliminationPass {
    fn default() -> Self {
        Self::new()
    }
}

impl DeadStoreEliminationPass {
    pub fn new() -> Self {
        Self
    }

    fn covers(new_slot: i32, new_size: u8, old_slot: i32, old_size: u8) -> bool {
        let new_start = i64::from(new_slot);
        let new_end = new_start + i64::from(new_size);
        let old_start = i64::from(old_slot);
        let old_end = old_start + i64::from(old_size);
        new_start <= old_start && new_end >= old_end
    }

    fn overlaps(a_slot: i32, a_size: u8, b_slot: i32, b_size: u8) -> bool {
        let a_start = i64::from(a_slot);
        let a_end = a_start + i64::from(a_size);
        let b_start = i64::from(b_slot);
        let b_end = b_start + i64::from(b_size);
        a_start < b_end && b_start < a_end
    }
}

impl MachinePass for DeadStoreEliminationPass {
    fn name(&self) -> &'static str {
        "DeadStoreElimination"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let mut changed = false;

        for block in &mut func.blocks {
            #[derive(Clone, Copy)]
            struct PendingStore {
                slot: i32,
                size: u8,
                index: usize,
            }

            let mut live_stores = Vec::<PendingStore>::new();
            let mut dead_indices = Vec::new();

            for (idx, inst) in block.instructions.iter().enumerate() {
                let effect = MemoryEffect::of_instruction(inst);
                match inst {
                    MachineInstruction::Load {
                        src: MachineOperand::StackSlot(slot),
                        size,
                        ..
                    } => {
                        live_stores
                            .retain(|store| !Self::overlaps(*slot, *size, store.slot, store.size));
                    }
                    MachineInstruction::Store {
                        dst: MachineOperand::StackSlot(slot),
                        src,
                        size,
                    } => {
                        // The source is read before the destination is written.
                        match src {
                            MachineOperand::StackSlot(_) | MachineOperand::Memory { .. } => {
                                live_stores.clear();
                            }
                            _ => {}
                        }
                        let mut retained = Vec::with_capacity(live_stores.len());
                        for store in live_stores.drain(..) {
                            if Self::covers(*slot, *size, store.slot, store.size) {
                                // The previous store was fully overwritten
                                // without an intervening read.
                                dead_indices.push(store.index);
                                changed = true;
                            } else {
                                retained.push(store);
                            }
                        }
                        live_stores = retained;
                        live_stores.push(PendingStore {
                            slot: *slot,
                            size: *size,
                            index: idx,
                        });
                    }
                    _ if effect == MemoryEffect::NoMemoryEffect => {}
                    _ => {
                        // Calls, atomics, barriers, and unknown memory
                        // effects may observe or overwrite every pending store.
                        live_stores.clear();
                    }
                }
            }

            // One store can end several earlier ones, so the indices are not
            // necessarily collected in order.
            dead_indices.sort_unstable();
            for &dead_idx in dead_indices.iter().rev() {
                block.instructions.remove(dead_idx);
            }
        }

        Ok(changed)
    }
}

/// Load-Store Forwarding Pass.
/// If a value is stored to a stack slot and subsequently loaded with no intervening write/call,
/// forward the register directly instead of performing the redundant memory load.
pub struct LoadStoreForwardingPass;

impl Default for LoadStoreForwardingPass {
    fn default() -> Self {
        Self::new()
    }
}

impl LoadStoreForwardingPass {
    pub fn new() -> Self {
        Self
    }
}

/// Whether `value`, stored with `size` bytes, can replace a load of the same
/// bytes into `dst`: the register must hold exactly those bytes.
fn forwards_exactly(
    func: &MachineFunction,
    dst: &MachineOperand,
    value: &MachineOperand,
    size: u8,
) -> bool {
    let MachineOperand::Register(MachineRegister::Virtual(dst)) = dst else {
        return false;
    };
    let whole = match func.vreg_widths.get(dst) {
        Some(width) => *width == size,
        // Loads narrower than the register extend; stores truncate.
        None => size == 8,
    };
    whole
        && !func.vreg_vector_types.contains_key(dst)
        && match value {
            MachineOperand::Register(MachineRegister::Virtual(src)) => {
                func.is_full_copy(*dst, *src)
            }
            MachineOperand::Immediate(_) => func.vreg_class(*dst) == RegisterClass::Gpr,
            _ => false,
        }
}

impl MachinePass for LoadStoreForwardingPass {
    fn name(&self) -> &'static str {
        "LoadStoreForwarding"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let mut changed = false;
        // Detach the blocks so register metadata stays readable meanwhile.
        let mut blocks = std::mem::take(&mut func.blocks);

        for block in &mut blocks {
            // Slot -> (size, value) for the latest store to exactly that slot.
            let mut store_map: HashMap<i32, (u8, MachineOperand)> = HashMap::default();

            for inst in &mut block.instructions {
                if let MachineInstruction::Load {
                    dst,
                    src: MachineOperand::StackSlot(slot),
                    size,
                } = &*inst
                    && let Some((stored_size, value)) = store_map.get(slot)
                    && stored_size == size
                    && forwards_exactly(func, dst, value, *size)
                {
                    *inst = MachineInstruction::Move {
                        dst: dst.clone(),
                        src: value.clone(),
                    };
                    changed = true;
                }

                match &*inst {
                    MachineInstruction::Store {
                        dst: MachineOperand::StackSlot(slot),
                        src,
                        size,
                    } => {
                        store_map.retain(|other, (other_size, _)| {
                            !DeadStoreEliminationPass::overlaps(*slot, *size, *other, *other_size)
                        });
                        // Physical registers are clobbered implicitly by calls
                        // and divisions, so they are never remembered.
                        if matches!(
                            src,
                            MachineOperand::Register(MachineRegister::Virtual(_))
                                | MachineOperand::Immediate(_)
                        ) {
                            store_map.insert(*slot, (*size, src.clone()));
                        }
                    }
                    other if MemoryEffect::of_instruction(other).may_write() => store_map.clear(),
                    _ => {}
                }
                let clobbered: Vec<VirtualRegister> = inst.clobbered_vregs();
                store_map.retain(|_, (_, value)| {
                    !matches!(value, MachineOperand::Register(MachineRegister::Virtual(v))
                        if clobbered.contains(v))
                });
            }
        }
        func.blocks = blocks;

        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dse_tracks_stack_slots_across_unrelated_loads() {
        let mut func = MachineFunction::new("dse_unrelated_stack");
        let value = func.alloc_vreg();
        let loaded = func.alloc_vreg();
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Store {
            dst: MachineOperand::StackSlot(-8),
            src: MachineOperand::Register(MachineRegister::Virtual(value)),
            size: 8,
        });
        block.push(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(loaded)),
            src: MachineOperand::StackSlot(-16),
            size: 8,
        });
        block.push(MachineInstruction::Store {
            dst: MachineOperand::StackSlot(-8),
            src: MachineOperand::Register(MachineRegister::Virtual(loaded)),
            size: 8,
        });

        let mut pass = DeadStoreEliminationPass::new();
        assert!(pass.run_on_function(&mut func).unwrap());
        assert_eq!(
            func.blocks[0]
                .instructions
                .iter()
                .filter(|inst| matches!(inst, MachineInstruction::Store { .. }))
                .count(),
            1
        );
    }

    #[test]
    fn load_forwarding_requires_matching_width() {
        let mut func = MachineFunction::new("forward_width");
        let value = func.alloc_vreg();
        let loaded = func.alloc_vreg();
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Store {
            dst: MachineOperand::StackSlot(-8),
            src: MachineOperand::Register(MachineRegister::Virtual(value)),
            size: 8,
        });
        block.push(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(loaded)),
            src: MachineOperand::StackSlot(-8),
            size: 4,
        });

        let mut pass = LoadStoreForwardingPass::new();
        assert!(!pass.run_on_function(&mut func).unwrap());
        assert!(matches!(
            func.blocks[0].instructions[1],
            MachineInstruction::Load { .. }
        ));
    }
}
