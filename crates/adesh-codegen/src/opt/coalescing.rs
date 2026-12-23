//! Conservative Move Coalescing Pass for Machine IR.
//!
//! Identifies non-interfering virtual register copy pairs (`mov v1, v2`)
//! and merges them into a single virtual register to eliminate unnecessary moves
//! and reduce register pressure before allocation.

use crate::error::CodegenError;
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, VirtualRegister,
};
use crate::opt::pass::MachinePass;
use crate::register_alloc::{LiveRange, LivenessAnalysis};
use std::collections::HashMap;

pub struct MoveCoalescingPass;

impl Default for MoveCoalescingPass {
    fn default() -> Self {
        Self::new()
    }
}

impl MoveCoalescingPass {
    pub fn new() -> Self {
        Self
    }

    /// Removes copies whose assigned source and destination are already the
    /// same physical register. Stack-slot self-copies are safe to remove too.
    pub fn eliminate_redundant_allocated_moves(func: &mut MachineFunction) -> usize {
        let mut removed = 0;
        for block in &mut func.blocks {
            block.instructions.retain(|inst| {
                let redundant = match inst {
                    MachineInstruction::Move { dst, src } => match (dst, src) {
                        (
                            MachineOperand::Register(MachineRegister::Physical(dst)),
                            MachineOperand::Register(MachineRegister::Physical(src)),
                        ) => dst == src,
                        (MachineOperand::StackSlot(dst), MachineOperand::StackSlot(src)) => {
                            dst == src
                        }
                        (
                            MachineOperand::Register(MachineRegister::Virtual(dst)),
                            MachineOperand::Register(MachineRegister::Virtual(src)),
                        ) => dst == src,
                        _ => false,
                    },
                    _ => false,
                };
                if redundant {
                    removed += 1;
                }
                !redundant
            });
        }
        removed
    }

    fn has_unsupported_reference(func: &MachineFunction, vreg: VirtualRegister) -> bool {
        func.blocks
            .iter()
            .flat_map(|block| &block.instructions)
            .any(|inst| {
                let references_vreg = inst
                    .uses()
                    .into_iter()
                    .chain(inst.defs())
                    .any(|reg| reg == MachineRegister::Virtual(vreg));
                references_vreg && !Self::rewrites_instruction_operands(inst)
            })
    }

    fn rewrites_instruction_operands(inst: &MachineInstruction) -> bool {
        matches!(
            inst,
            MachineInstruction::Move { .. }
                | MachineInstruction::Add { .. }
                | MachineInstruction::Sub { .. }
                | MachineInstruction::Mul { .. }
                | MachineInstruction::Div { .. }
                | MachineInstruction::UDiv { .. }
                | MachineInstruction::Mod { .. }
                | MachineInstruction::UMod { .. }
                | MachineInstruction::And { .. }
                | MachineInstruction::Or { .. }
                | MachineInstruction::Xor { .. }
                | MachineInstruction::Shl { .. }
                | MachineInstruction::Shr { .. }
                | MachineInstruction::Sar { .. }
                | MachineInstruction::FAdd { .. }
                | MachineInstruction::FSub { .. }
                | MachineInstruction::FMul { .. }
                | MachineInstruction::FDiv { .. }
                | MachineInstruction::Compare { .. }
                | MachineInstruction::Test { .. }
                | MachineInstruction::FCmp { .. }
                | MachineInstruction::Neg { .. }
                | MachineInstruction::Not { .. }
                | MachineInstruction::FNeg { .. }
                | MachineInstruction::SetCc { .. }
                | MachineInstruction::Push { .. }
                | MachineInstruction::Pop { .. }
                | MachineInstruction::VectorAdd { .. }
                | MachineInstruction::VectorSub { .. }
                | MachineInstruction::VectorMul { .. }
                | MachineInstruction::VectorDiv { .. }
                | MachineInstruction::VectorAnd { .. }
                | MachineInstruction::VectorOr { .. }
                | MachineInstruction::VectorXor { .. }
                | MachineInstruction::VectorLoad { .. }
                | MachineInstruction::VectorStore { .. }
                | MachineInstruction::VectorBroadcast { .. }
                | MachineInstruction::VectorReduceAdd { .. }
                | MachineInstruction::AtomicLoad { .. }
                | MachineInstruction::AtomicStore { .. }
                | MachineInstruction::AtomicFetchAdd { .. }
                | MachineInstruction::AtomicExchange { .. }
        )
    }

    fn overlaps_outside_copy(
        left: &crate::register_alloc::LiveRange,
        right: &crate::register_alloc::LiveRange,
        copy_position: usize,
    ) -> bool {
        left.segments.iter().any(|left_segment| {
            right.segments.iter().any(|right_segment| {
                let start = left_segment.start.max(right_segment.start);
                let end = left_segment.end.min(right_segment.end);
                start < end && (start < copy_position || end > copy_position + 1)
            })
        })
    }

    fn resolve_reg(
        merge_map: &HashMap<VirtualRegister, VirtualRegister>,
        mut reg: VirtualRegister,
    ) -> VirtualRegister {
        // Coalescing chains are short; the step cap only guards a corrupt cycle.
        for _ in 0..64 {
            match merge_map.get(&reg).copied() {
                Some(next) if next != reg => reg = next,
                _ => break,
            }
        }
        reg
    }

    fn class_members(
        merge_map: &HashMap<VirtualRegister, VirtualRegister>,
        interval_map: &HashMap<VirtualRegister, LiveRange>,
        root: VirtualRegister,
    ) -> Vec<VirtualRegister> {
        let mut members: Vec<VirtualRegister> = interval_map
            .keys()
            .copied()
            .filter(|vreg| Self::resolve_reg(merge_map, *vreg) == root)
            .collect();
        if !members.contains(&root) {
            members.push(root);
        }
        members
    }

    fn copy_positions_between(
        copy_positions: &HashMap<(VirtualRegister, VirtualRegister), Vec<usize>>,
        left: VirtualRegister,
        right: VirtualRegister,
    ) -> &[usize] {
        let key = if left.0 <= right.0 {
            (left, right)
        } else {
            (right, left)
        };
        copy_positions.get(&key).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Two values interfere unless every overlap is confined to a copy between them.
    fn interferes(left: &LiveRange, right: &LiveRange, copy_positions: &[usize]) -> bool {
        if !left.overlaps(right) {
            return false;
        }
        !copy_positions
            .iter()
            .any(|&pos| !Self::overlaps_outside_copy(left, right, pos))
    }
}

impl MachinePass for MoveCoalescingPass {
    fn name(&self) -> &'static str {
        "MoveCoalescing"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let liveness = LivenessAnalysis::compute(func);
        let intervals = liveness.build_live_ranges(func);

        let mut interval_map = HashMap::new();
        for interval in &intervals {
            interval_map.insert(interval.vreg, interval.clone());
        }

        let mut merge_map: HashMap<VirtualRegister, VirtualRegister> = HashMap::new();
        let mut coalesced_count = 0;
        let mut copy_positions: HashMap<(VirtualRegister, VirtualRegister), Vec<usize>> =
            HashMap::new();

        for block in &func.blocks {
            for (local_idx, inst) in block.instructions.iter().enumerate() {
                if let MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst_v)),
                    src: MachineOperand::Register(MachineRegister::Virtual(src_v)),
                } = inst
                    && dst_v != src_v
                {
                    let copy_position = liveness
                        .inst_index_map
                        .get(&(block.id, local_idx))
                        .copied()
                        .unwrap_or(usize::MAX);
                    let key = if dst_v.0 <= src_v.0 {
                        (*dst_v, *src_v)
                    } else {
                        (*src_v, *dst_v)
                    };
                    copy_positions.entry(key).or_default().push(copy_position);
                }
            }
        }

        for block in &func.blocks {
            for inst in block.instructions.iter() {
                if let MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst_v)),
                    src: MachineOperand::Register(MachineRegister::Virtual(src_v)),
                } = inst
                    && dst_v != src_v
                {
                    let root_dst = Self::resolve_reg(&merge_map, *dst_v);
                    let root_src = Self::resolve_reg(&merge_map, *src_v);
                    if root_dst == root_src {
                        continue;
                    }
                    let (Some(dst_iv), Some(src_iv)) =
                        (interval_map.get(&root_dst), interval_map.get(&root_src))
                    else {
                        continue;
                    };
                    if dst_iv.class != src_iv.class {
                        continue;
                    }

                    let dst_members = Self::class_members(&merge_map, &interval_map, root_dst);
                    let src_members = Self::class_members(&merge_map, &interval_map, root_src);
                    if dst_members
                        .iter()
                        .chain(src_members.iter())
                        .any(|vreg| Self::has_unsupported_reference(func, *vreg))
                    {
                        continue;
                    }

                    // A copy may name a temporary that was already merged into a
                    // loop-carried value. Recheck the whole coalesced classes so
                    // `h1 = temp; temp = h0` cannot collapse `h0` and `h1`.
                    let mut blocked = false;
                    for &left in &dst_members {
                        let Some(left_iv) = interval_map.get(&left) else {
                            blocked = true;
                            break;
                        };
                        for &right in &src_members {
                            let Some(right_iv) = interval_map.get(&right) else {
                                blocked = true;
                                break;
                            };
                            let positions =
                                Self::copy_positions_between(&copy_positions, left, right);
                            if Self::interferes(left_iv, right_iv, positions) {
                                blocked = true;
                                break;
                            }
                        }
                        if blocked {
                            break;
                        }
                    }
                    if blocked {
                        continue;
                    }

                    merge_map.insert(root_dst, root_src);
                    coalesced_count += 1;
                }
            }
        }

        if coalesced_count == 0 {
            return Ok(false);
        }

        // Apply coalesced mappings
        for block in &mut func.blocks {
            block.instructions.retain_mut(|inst| {
                if let MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst_v)),
                    src: MachineOperand::Register(MachineRegister::Virtual(src_v)),
                } = inst
                {
                    let d = Self::resolve_reg(&merge_map, *dst_v);
                    let s = Self::resolve_reg(&merge_map, *src_v);
                    if d == s {
                        return false; // Eliminate coalesced self-move!
                    }
                }

                // Rewrite virtual registers in operands
                let rewrite_op = |op: &mut MachineOperand| match op {
                    MachineOperand::Register(MachineRegister::Virtual(v)) => {
                        *v = Self::resolve_reg(&merge_map, *v);
                    }
                    MachineOperand::Memory { base, index, .. } => {
                        if let MachineRegister::Virtual(v) = base {
                            *base = MachineRegister::Virtual(Self::resolve_reg(&merge_map, *v));
                        }
                        if let Some((index_reg, _)) = index
                            && let MachineRegister::Virtual(v) = index_reg
                        {
                            *index_reg =
                                MachineRegister::Virtual(Self::resolve_reg(&merge_map, *v));
                        }
                    }
                    _ => {}
                };

                match inst {
                    MachineInstruction::Move { dst, src } => {
                        rewrite_op(dst);
                        rewrite_op(src);
                    }
                    MachineInstruction::Load { dst, src, .. }
                    | MachineInstruction::Store { dst, src, .. }
                    | MachineInstruction::VectorLoad { dst, src, .. }
                    | MachineInstruction::VectorStore { dst, src, .. }
                    | MachineInstruction::VectorBroadcast { dst, src, .. }
                    | MachineInstruction::VectorReduceAdd { dst, src, .. }
                    | MachineInstruction::AtomicLoad { dst, src, .. }
                    | MachineInstruction::AtomicStore { dst, src, .. }
                    | MachineInstruction::AtomicFetchAdd { dst, src, .. }
                    | MachineInstruction::AtomicExchange { dst, src, .. } => {
                        rewrite_op(dst);
                        rewrite_op(src);
                    }
                    MachineInstruction::Add { dst, src }
                    | MachineInstruction::Sub { dst, src }
                    | MachineInstruction::Mul { dst, src }
                    | MachineInstruction::Div { dst, src }
                    | MachineInstruction::UDiv { dst, src }
                    | MachineInstruction::Mod { dst, src }
                    | MachineInstruction::UMod { dst, src }
                    | MachineInstruction::And { dst, src }
                    | MachineInstruction::Or { dst, src }
                    | MachineInstruction::Xor { dst, src }
                    | MachineInstruction::Shl { dst, src }
                    | MachineInstruction::Shr { dst, src }
                    | MachineInstruction::Sar { dst, src }
                    | MachineInstruction::FAdd { dst, src, .. }
                    | MachineInstruction::FSub { dst, src, .. }
                    | MachineInstruction::FMul { dst, src, .. }
                    | MachineInstruction::FDiv { dst, src, .. } => {
                        rewrite_op(dst);
                        rewrite_op(src);
                    }
                    MachineInstruction::VectorAdd { dst, src, .. }
                    | MachineInstruction::VectorSub { dst, src, .. }
                    | MachineInstruction::VectorMul { dst, src, .. }
                    | MachineInstruction::VectorDiv { dst, src, .. }
                    | MachineInstruction::VectorAnd { dst, src, .. }
                    | MachineInstruction::VectorOr { dst, src, .. }
                    | MachineInstruction::VectorXor { dst, src, .. }
                    | MachineInstruction::VectorShuffle { dst, src, .. }
                    | MachineInstruction::VectorMin { dst, src, .. }
                    | MachineInstruction::VectorMax { dst, src, .. }
                    | MachineInstruction::VectorCmp { dst, src, .. }
                    | MachineInstruction::VectorBlend { dst, src, .. }
                    | MachineInstruction::VectorShiftLeft { dst, src, .. }
                    | MachineInstruction::VectorShiftRight { dst, src, .. } => {
                        rewrite_op(dst);
                        rewrite_op(src);
                    }
                    MachineInstruction::VectorSelect { dst, src, mask, .. } => {
                        rewrite_op(dst);
                        rewrite_op(src);
                        rewrite_op(mask);
                    }
                    MachineInstruction::Compare { lhs, rhs }
                    | MachineInstruction::Test { lhs, rhs }
                    | MachineInstruction::FCmp { lhs, rhs, .. } => {
                        rewrite_op(lhs);
                        rewrite_op(rhs);
                    }
                    MachineInstruction::Neg { dst }
                    | MachineInstruction::Not { dst }
                    | MachineInstruction::FNeg { dst, .. }
                    | MachineInstruction::SetCc { dst, .. }
                    | MachineInstruction::Push { src: dst }
                    | MachineInstruction::Pop { dst } => {
                        rewrite_op(dst);
                    }
                    _ => {}
                }

                true
            });
        }

        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::{MachineRegister, PhysicalRegister};

    #[test]
    fn removes_only_redundant_allocated_copies() {
        let mut func = MachineFunction::new("allocated_move_elimination");
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });
        block.push(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(-8),
            src: MachineOperand::StackSlot(-8),
        });
        block.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(1))),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        });

        assert_eq!(
            MoveCoalescingPass::eliminate_redundant_allocated_moves(&mut func),
            2
        );
        assert_eq!(func.blocks[0].instructions.len(), 1);
    }

    #[test]
    fn coalesces_copy_with_only_copy_position_interference() {
        let mut func = MachineFunction::new("virtual_copy_coalescing");
        let source = func.alloc_vreg();
        let destination = func.alloc_vreg();
        let entry = func.entry_block_mut();
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(source)),
            src: MachineOperand::Immediate(1),
        });
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(destination)),
            src: MachineOperand::Register(MachineRegister::Virtual(source)),
        });
        entry.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(destination)),
            src: MachineOperand::Immediate(2),
        });
        entry.push(MachineInstruction::Return);

        let mut pass = MoveCoalescingPass::new();
        assert!(pass.run_on_function(&mut func).unwrap());
        assert!(!func.blocks[0].instructions.iter().any(|inst| matches!(
            inst,
            MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(_)),
                src: MachineOperand::Register(MachineRegister::Virtual(_)),
            }
        )));
        assert!(func.blocks[0].instructions.iter().any(|inst| matches!(
            inst,
            MachineInstruction::Add {
                dst: MachineOperand::Register(MachineRegister::Virtual(v)),
                ..
            } if *v == source
        )));
    }

    #[test]
    fn refuses_coalescing_when_an_unsupported_instruction_uses_value() {
        let mut func = MachineFunction::new("unsafe_copy_coalescing_guard");
        let source = func.alloc_vreg();
        let destination = func.alloc_vreg();
        let entry = func.entry_block_mut();
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(source)),
            src: MachineOperand::Immediate(1),
        });
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(destination)),
            src: MachineOperand::Register(MachineRegister::Virtual(source)),
        });
        entry.push(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(destination)),
            src: MachineOperand::StackSlot(-8),
            size: 8,
        });
        entry.push(MachineInstruction::Return);

        let mut pass = MoveCoalescingPass::new();
        assert!(!pass.run_on_function(&mut func).unwrap());
        assert!(func.blocks[0].instructions.iter().any(|inst| matches!(
            inst,
            MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(_)),
                src: MachineOperand::Register(MachineRegister::Virtual(_)),
            }
        )));
    }

    #[test]
    fn refuses_to_merge_loop_carried_values_through_a_temporary() {
        // Recurrence step:
        //   next = h0 + h1
        //   tmp = h0
        //   h1 = tmp
        //   h0 = next
        // Coalescing `tmp` into `h0` is legal, but then coalescing `h1` into
        // `tmp` must not also rewrite `h1` to `h0`.
        let mut func = MachineFunction::new("loop_carried_copy_chain");
        let h0 = func.alloc_vreg();
        let h1 = func.alloc_vreg();
        let next = func.alloc_vreg();
        let tmp = func.alloc_vreg();
        let entry = func.entry_block_mut();
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(h0)),
            src: MachineOperand::Immediate(1),
        });
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(h1)),
            src: MachineOperand::Immediate(0),
        });
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(next)),
            src: MachineOperand::Register(MachineRegister::Virtual(h0)),
        });
        entry.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(next)),
            src: MachineOperand::Register(MachineRegister::Virtual(h1)),
        });
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(tmp)),
            src: MachineOperand::Register(MachineRegister::Virtual(h0)),
        });
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(h1)),
            src: MachineOperand::Register(MachineRegister::Virtual(tmp)),
        });
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(h0)),
            src: MachineOperand::Register(MachineRegister::Virtual(next)),
        });
        entry.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(h0)),
            src: MachineOperand::Register(MachineRegister::Virtual(h1)),
        });
        entry.push(MachineInstruction::Return);

        let mut pass = MoveCoalescingPass::new();
        let _ = pass.run_on_function(&mut func).unwrap();

        let last_add = func.blocks[0]
            .instructions
            .iter()
            .rev()
            .find_map(|inst| match inst {
                MachineInstruction::Add { dst, src } => Some((dst.clone(), src.clone())),
                _ => None,
            })
            .expect("final add");
        match last_add {
            (
                MachineOperand::Register(MachineRegister::Virtual(dst)),
                MachineOperand::Register(MachineRegister::Virtual(src)),
            ) => {
                assert_ne!(
                    dst, src,
                    "coalescing collapsed distinct loop-carried history values"
                );
            }
            other => panic!("expected register add, got {other:?}"),
        }
    }
}
