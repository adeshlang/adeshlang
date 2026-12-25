//! Machine Instruction Scheduling within Basic Blocks.
//!
//! Models instruction dependencies (RAW, WAR, WAW, Memory, Flags, Call/Barrier boundaries)
//! and applies priority-list scheduling using an architecture-aware latency table to reduce pipeline stalls.

use crate::error::CodegenError;
use crate::machine_ir::{
    MachineBlock, MachineFunction, MachineInstruction, MachineRegister, PhysicalRegister,
};
use crate::opt::memory_effects::MemoryEffect;
use std::collections::HashSet;

/// Latency model for machine instructions.
#[derive(Debug, Clone, Copy)]
pub struct LatencyModel;

impl LatencyModel {
    pub fn latency_of(inst: &MachineInstruction) -> usize {
        match inst {
            MachineInstruction::Load { .. } | MachineInstruction::VectorLoad { .. } => 3,
            MachineInstruction::Mul { .. }
            | MachineInstruction::FMul { .. }
            | MachineInstruction::VectorMul { .. } => 3,
            MachineInstruction::Div { .. }
            | MachineInstruction::UDiv { .. }
            | MachineInstruction::Mod { .. }
            | MachineInstruction::UMod { .. }
            | MachineInstruction::FDiv { .. }
            | MachineInstruction::VectorDiv { .. } => 15,
            MachineInstruction::FAdd { .. }
            | MachineInstruction::FSub { .. }
            | MachineInstruction::FCvtIntToFloat { .. }
            | MachineInstruction::FCvtFloatToInt { .. }
            | MachineInstruction::FCvtFloatToFloat { .. }
            | MachineInstruction::VectorAdd { .. }
            | MachineInstruction::VectorSub { .. } => 2,
            MachineInstruction::Call { .. }
            | MachineInstruction::AtomicFetchAdd { .. }
            | MachineInstruction::AtomicCompareExchange { .. } => 5,
            MachineInstruction::Barrier
            | MachineInstruction::Branch { .. }
            | MachineInstruction::BranchCc { .. }
            | MachineInstruction::Return => 1,
            _ => 1,
        }
    }
}

/// A node in the local Basic Block scheduling DAG.
#[derive(Debug, Clone)]
#[allow(dead_code)]
struct SchedNode {
    id: usize,
    inst: MachineInstruction,
    latency: usize,
    defs: HashSet<MachineRegister>,
    uses: HashSet<MachineRegister>,
    has_memory_read: bool,
    has_memory_write: bool,
    is_barrier: bool,
    predecessors: Vec<usize>, // Nodes that must execute BEFORE this node
    successors: Vec<usize>,   // Nodes that must execute AFTER this node
    depth: usize,
    height: usize,
}

impl SchedNode {
    fn new(id: usize, inst: MachineInstruction) -> Self {
        let defs: HashSet<MachineRegister> = inst.defs().into_iter().collect();
        let uses: HashSet<MachineRegister> = inst.uses().into_iter().collect();
        let latency = LatencyModel::latency_of(&inst);

        let effect = MemoryEffect::of_instruction(&inst);
        let has_mem_read = effect.may_read();
        let has_mem_write = effect.may_write();
        // Condition flags are implicit state that the DAG does not model, so
        // only instructions known to neither read nor write them may move.
        // Everything else, including any instruction added later, is a barrier.
        let is_barrier = !matches!(
            inst,
            MachineInstruction::Nop
                | MachineInstruction::Move { .. }
                | MachineInstruction::Load { .. }
                | MachineInstruction::Store { .. }
                | MachineInstruction::Not { .. }
                | MachineInstruction::FAdd { .. }
                | MachineInstruction::FSub { .. }
                | MachineInstruction::FMul { .. }
                | MachineInstruction::FDiv { .. }
                | MachineInstruction::FNeg { .. }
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
                | MachineInstruction::VectorShuffle { .. }
                | MachineInstruction::VectorReduceAdd { .. }
        );

        Self {
            id,
            inst,
            latency,
            defs,
            uses,
            has_memory_read: has_mem_read,
            has_memory_write: has_mem_write,
            is_barrier,
            predecessors: Vec::new(),
            successors: Vec::new(),
            depth: 0,
            height: latency,
        }
    }
}

/// The longest run of instructions that is scheduled as a whole.
const MAX_RUN: usize = 256;

/// Conservative Basic Block Instruction Scheduler.
#[derive(Default)]
pub struct BasicBlockScheduler {
    /// Registers that the encoder overwrites to expand an instruction, which
    /// the IR does not show.
    encoder_scratch: Vec<PhysicalRegister>,
}

impl BasicBlockScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// A scheduler for a target whose encoder uses `registers` as scratch. The
    /// allocator does not hand them out, but the moves before a call do hold
    /// arguments in them for a few instructions.
    pub fn with_encoder_scratch(registers: &[PhysicalRegister]) -> Self {
        Self {
            encoder_scratch: registers.to_vec(),
        }
    }

    /// Whether `inst` names a scratch register. Any other instruction may
    /// overwrite the register, so nothing may move past this one.
    fn names_scratch(&self, inst: &MachineInstruction) -> bool {
        !self.encoder_scratch.is_empty()
            && (inst.defs().iter().chain(&inst.uses())).any(
                |r| matches!(r, MachineRegister::Physical(p) if self.encoder_scratch.contains(p)),
            )
    }

    /// Schedule instructions inside all basic blocks of a function.
    pub fn schedule_function(&self, func: &mut MachineFunction) -> Result<usize, CodegenError> {
        let mut total_scheduled = 0;
        for block in &mut func.blocks {
            if block.instructions.len() > 2 {
                let reordered = self.schedule_block(block);
                block.instructions = reordered;
                total_scheduled += 1;
            }
        }
        Ok(total_scheduled)
    }

    /// Schedule instructions within a single basic block.
    pub fn schedule_block(&self, block: &MachineBlock) -> Vec<MachineInstruction> {
        let n = block.instructions.len();
        if n <= 2 {
            return block.instructions.clone();
        }

        // Nothing moves across a barrier, so each run between two of them is
        // scheduled alone. The time to schedule a run is quadratic.
        let mut scheduled = Vec::with_capacity(n);
        let mut run = Vec::new();
        for inst in &block.instructions {
            let mut node = SchedNode::new(run.len(), inst.clone());
            node.is_barrier |= self.names_scratch(inst);
            if node.is_barrier || run.len() == MAX_RUN {
                Self::schedule_run(std::mem::take(&mut run), &mut scheduled);
            }
            if node.is_barrier {
                scheduled.push(node.inst);
            } else {
                run.push(SchedNode {
                    id: run.len(),
                    ..node
                });
            }
        }
        Self::schedule_run(run, &mut scheduled);
        scheduled
    }

    /// Append `nodes`, none of them a barrier, to `scheduled` in a new order.
    fn schedule_run(mut nodes: Vec<SchedNode>, scheduled: &mut Vec<MachineInstruction>) {
        let n = nodes.len();
        // Build dependency DAG
        for i in 0..n {
            for j in (i + 1)..n {
                let mut has_dep = false;

                // 1. RAW (True dependency): i defines reg, j uses reg
                if !nodes[i].defs.is_empty()
                    && nodes[i].defs.iter().any(|r| nodes[j].uses.contains(r))
                {
                    has_dep = true;
                }
                // 2. WAR (Anti dependency): i uses reg, j defines reg
                if !nodes[i].uses.is_empty()
                    && nodes[i].uses.iter().any(|r| nodes[j].defs.contains(r))
                {
                    has_dep = true;
                }
                // 3. WAW (Output dependency): i defines reg, j defines reg
                if !nodes[i].defs.is_empty()
                    && nodes[i].defs.iter().any(|r| nodes[j].defs.contains(r))
                {
                    has_dep = true;
                }
                // 4. Memory dependencies (Store-Load, Load-Store, Store-Store)
                if (nodes[i].has_memory_write
                    && (nodes[j].has_memory_read || nodes[j].has_memory_write))
                    || (nodes[i].has_memory_read && nodes[j].has_memory_write)
                {
                    has_dep = true;
                }

                if has_dep {
                    nodes[i].successors.push(j);
                    nodes[j].predecessors.push(i);
                }
            }
        }

        // Compute heights from bottom up (longest path to sink)
        for i in (0..n).rev() {
            let max_succ_height = nodes[i]
                .successors
                .iter()
                .map(|&s| nodes[s].height)
                .max()
                .unwrap_or(0);
            nodes[i].height = nodes[i].latency + max_succ_height;
        }

        // Priority list scheduling
        let mut in_degree: Vec<usize> = nodes.iter().map(|nd| nd.predecessors.len()).collect();
        let mut ready: Vec<usize> = (0..n).filter(|&i| in_degree[i] == 0).collect();

        while !ready.is_empty() {
            // Pick ready node with highest critical-path height, break ties with original program order
            ready.sort_by(|&a, &b| {
                nodes[b]
                    .height
                    .cmp(&nodes[a].height)
                    .then_with(|| a.cmp(&b))
            });

            let best = ready.remove(0);
            scheduled.push(nodes[best].inst.clone());

            for &succ in &nodes[best].successors {
                in_degree[succ] -= 1;
                if in_degree[succ] == 0 {
                    ready.push(succ);
                }
            }
        }

        debug_assert!(in_degree.iter().all(|&d| d == 0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::MachineOperand;

    fn reg(n: u8) -> MachineOperand {
        MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(n)))
    }

    /// The encoder expands a store of a constant with R10. It must not end up
    /// between a move into R10 and the move that reads it.
    #[test]
    fn nothing_moves_into_the_life_of_a_scratch_register() {
        let mv = |dst, src| MachineInstruction::Move { dst, src };
        let mut block = MachineBlock::new(0, "entry");
        block.instructions = vec![
            mv(reg(10), reg(6)),
            mv(reg(6), reg(7)),
            mv(reg(7), reg(10)),
            mv(MachineOperand::StackSlot(-24), MachineOperand::Immediate(0)),
            MachineInstruction::FMul {
                dst: reg(33),
                src: reg(34),
                size: 8,
            },
        ];
        let is_store = |i: &MachineInstruction| {
            matches!(
                i,
                MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(_),
                    ..
                }
            )
        };
        let scheduler = BasicBlockScheduler::with_encoder_scratch(&[PhysicalRegister(10)]);
        let scheduled = scheduler.schedule_block(&block);
        assert_eq!(scheduled.len(), block.instructions.len());
        assert!(
            scheduled.iter().position(is_store) > Some(2),
            "{scheduled:?}"
        );
    }

    /// Runs move on their own: a long block costs as much as its runs do, and
    /// nothing crosses a barrier.
    #[test]
    fn runs_between_barriers_are_scheduled_alone() {
        let mut block = MachineBlock::new(0, "entry");
        for i in 0..20_000 {
            block.instructions.extend([
                MachineInstruction::Move {
                    dst: reg(1),
                    src: MachineOperand::Immediate(i),
                },
                MachineInstruction::FMul {
                    dst: reg(33),
                    src: reg(34),
                    size: 8,
                },
                MachineInstruction::Barrier,
            ]);
        }
        let scheduled = BasicBlockScheduler::new().schedule_block(&block);
        assert_eq!(scheduled.len(), block.instructions.len());
        for (i, run) in scheduled.chunks(3).enumerate() {
            assert!(matches!(run[0], MachineInstruction::FMul { .. }), "{i}");
            assert!(
                matches!(&run[1], MachineInstruction::Move { src: MachineOperand::Immediate(n), .. } if *n == i as i64)
            );
            assert!(matches!(run[2], MachineInstruction::Barrier));
        }
    }
}
