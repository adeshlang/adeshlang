//! Memory Effects Modeling and Instruction Classification.
//!
//! Categorizes machine instructions based on their side-effects on memory (reads, writes, calls, barriers).

use crate::machine_ir::{MachineInstruction, MachineOperand};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryEffect {
    NoMemoryEffect,
    ReadOnly,
    WriteOnly,
    ReadWrite,
    Volatile,
    Atomic,
    Unknown,
}

impl MemoryEffect {
    /// Classify the memory effect of a given MachineInstruction.
    ///
    /// Exhaustive on purpose: a new instruction must be classified here before
    /// the memory optimizations may reason about it.
    pub fn of_instruction(inst: &MachineInstruction) -> Self {
        use MachineInstruction as I;
        match inst {
            I::Nop | I::Return | I::Branch { .. } | I::BranchCc { .. } => {
                MemoryEffect::NoMemoryEffect
            }

            // The destination is only written.
            I::Move { dst, src }
            | I::Load { dst, src, .. }
            | I::VectorLoad { dst, src, .. }
            | I::VectorBroadcast { dst, src, .. }
            | I::VectorReduceAdd { dst, src, .. }
            | I::FCvtIntToFloat { dst, src, .. }
            | I::FCvtFloatToInt { dst, src, .. }
            | I::FCvtFloatToFloat { dst, src, .. } => {
                let reads = is_memory(src) || matches!(inst, I::Load { .. } | I::VectorLoad { .. });
                Self::from_accesses(reads, is_memory(dst))
            }
            I::Store { src, .. } | I::VectorStore { src, .. } => {
                Self::from_accesses(is_memory(src), true)
            }
            I::SetCc { dst, .. } => Self::from_accesses(false, is_memory(dst)),

            // Two-address: the destination is read and written.
            I::Add { dst, src }
            | I::AddWithCarry { dst, src }
            | I::Sub { dst, src }
            | I::SubWithBorrow { dst, src }
            | I::Mul { dst, src }
            | I::UMulHigh { dst, src }
            | I::Div { dst, src }
            | I::UDiv { dst, src }
            | I::Mod { dst, src }
            | I::UMod { dst, src }
            | I::And { dst, src }
            | I::Or { dst, src }
            | I::Xor { dst, src }
            | I::Shl { dst, src }
            | I::Shr { dst, src }
            | I::Sar { dst, src }
            | I::CMov { dst, src, .. }
            | I::FAdd { dst, src, .. }
            | I::FSub { dst, src, .. }
            | I::FMul { dst, src, .. }
            | I::FDiv { dst, src, .. }
            | I::VectorAdd { dst, src, .. }
            | I::VectorSub { dst, src, .. }
            | I::VectorMul { dst, src, .. }
            | I::VectorDiv { dst, src, .. }
            | I::VectorAnd { dst, src, .. }
            | I::VectorOr { dst, src, .. }
            | I::VectorXor { dst, src, .. }
            | I::VectorShuffle { dst, src, .. }
            | I::VectorMin { dst, src, .. }
            | I::VectorMax { dst, src, .. }
            | I::VectorCmp { dst, src, .. }
            | I::VectorBlend { dst, src, .. }
            | I::VectorShiftLeft { dst, src, .. }
            | I::VectorShiftRight { dst, src, .. } => {
                Self::from_accesses(is_memory(src) || is_memory(dst), is_memory(dst))
            }
            I::VectorSelect { dst, src, mask, .. } => Self::from_accesses(
                is_memory(src) || is_memory(dst) || is_memory(mask),
                is_memory(dst),
            ),
            I::Neg { dst } | I::Not { dst } | I::FNeg { dst, .. } => {
                Self::from_accesses(is_memory(dst), is_memory(dst))
            }

            I::Compare { lhs, rhs }
            | I::CompareWithBorrow { lhs, rhs }
            | I::Test { lhs, rhs }
            | I::FCmp { lhs, rhs, .. } => {
                Self::from_accesses(is_memory(lhs) || is_memory(rhs), false)
            }

            I::ParallelMove { moves } => Self::from_accesses(
                moves.iter().any(|m| m.src.is_memory_or_stack()),
                moves.iter().any(|m| m.dst.is_memory_or_stack()),
            ),

            I::Push { src } => Self::from_accesses(is_memory(src), true),
            I::Pop { dst } => Self::from_accesses(true, is_memory(dst)),

            I::AtomicLoad { .. }
            | I::AtomicStore { .. }
            | I::AtomicFetchAdd { .. }
            | I::AtomicExchange { .. }
            | I::AtomicCompareExchange { .. } => MemoryEffect::Atomic,
            I::Barrier => MemoryEffect::Volatile,

            // Calls and opaque instructions may do anything; resolving a TLS
            // address may call into the loader.
            inst if inst.compares_stack_limit() => Self::from_accesses(false, false),
            I::Call { .. } | I::Custom { .. } | I::TlsAddress { .. } => MemoryEffect::Unknown,
        }
    }

    fn from_accesses(reads: bool, writes: bool) -> Self {
        match (reads, writes) {
            (true, true) => MemoryEffect::ReadWrite,
            (true, false) => MemoryEffect::ReadOnly,
            (false, true) => MemoryEffect::WriteOnly,
            (false, false) => MemoryEffect::NoMemoryEffect,
        }
    }

    #[inline]
    pub fn may_read(&self) -> bool {
        matches!(
            self,
            MemoryEffect::ReadOnly
                | MemoryEffect::ReadWrite
                | MemoryEffect::Volatile
                | MemoryEffect::Atomic
                | MemoryEffect::Unknown
        )
    }

    #[inline]
    pub fn may_write(&self) -> bool {
        matches!(
            self,
            MemoryEffect::WriteOnly
                | MemoryEffect::ReadWrite
                | MemoryEffect::Volatile
                | MemoryEffect::Atomic
                | MemoryEffect::Unknown
        )
    }
}

fn is_memory(op: &MachineOperand) -> bool {
    matches!(
        op,
        MachineOperand::Memory { .. } | MachineOperand::StackSlot(_)
    )
}
