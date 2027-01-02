//! Complete x86-64 Native Backend implementing `CodegenBackend`.
//!
//! Emits real x86-64 machine code (REX/ModR/M/SIB) from Machine IR with:
//! - proper frame layout (saved RBP, callee-saved save area, locals, spills),
//! - intra-function branch fixups resolved in a post-pass (forward branches
//!   no longer miscompile),
//! - `call rel32` + PC32 relocations, and symbol addresses materialized per
//!   object format — `mov reg, imm64` + ABS64 on PE/ELF, `lea reg, [rip+disp32]`
//!   + PC32 on Mach-O, where an absolute pointer in code has no legal fixup,
//! - loud `CodegenError` failures for unsupported instruction forms instead
//!   of silently dropping them.

pub mod asm_printer;
pub mod encoder;

use crate::backend::CodegenBackend;
use crate::calling_convention::{
    CallingConvention, ParallelMoveResolver, SystemVX64CallingConvention,
    WindowsX64CallingConvention,
};
use crate::error::CodegenError;
use crate::fast_hash::HashMap;
use crate::machine_ir::{
    COMPARE_STACK_LIMIT, ConditionCode, MachineFunction, MachineInstruction, MachineOperand,
    MachineRegister, NativeModule, PhysicalRegister, RegisterClass,
};
use crate::opt::pgo::{PgoConfig, PgoEngine, PgoMode, ProfileData};
use crate::opt::{OptLevel, OptimizationPipeline};
use crate::register_alloc::{LinearScanAllocator, RegisterFile};
use crate::targets::x86_64::encoder::X86_64Encoder;
use adesh_object::{
    AdobObject, AdobRelocation, AdobSection, AdobSymbol, Architecture, ObjectFormat,
    OperatingSystem, RelocationKind, SectionKind, SymbolBinding, SymbolKind, SymbolVisibility,
    TargetCapabilities, TargetDescriptor, section_flags,
};

/// Encoder scratch register for stack-slot arithmetic sequences (R10).
const SCRATCH: u8 = 10;
/// Second scratch register, used to preserve RCX around shift counts (R11).
const SCRATCH2: u8 = 11;
/// Encoder scratch register for floating-point operations (XMM15 = 31).
const FP_SCRATCH: u8 = 15;
/// Second encoder scratch register for floating-point operations (XMM14 = 30).
const FP_SCRATCH2: u8 = 14;

// ---------------------------------------------------------------- Register File

/// x86-64 Physical Register File definition.
///
/// RAX (0), R10, and R11 are reserved for the encoder and never allocated:
/// RAX is the implicit DIV/IDIV operand and the return-value register,
/// R10 backs stack-slot arithmetic sequences, and R11 preserves RCX around
/// shift-count transfers.
///
/// XMM14 (30) and XMM15 (31) are reserved for encoder floating-point scratch operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct X86_64RegisterFile {
    pub is_windows: bool,
}

impl Default for X86_64RegisterFile {
    fn default() -> Self {
        Self::sysv()
    }
}

impl X86_64RegisterFile {
    pub const fn sysv() -> Self {
        Self { is_windows: false }
    }

    pub const fn windows() -> Self {
        Self { is_windows: true }
    }

    pub fn for_os(os: OperatingSystem) -> Self {
        match os {
            OperatingSystem::Windows => Self::windows(),
            _ => Self::sysv(),
        }
    }
}

// 0: RAX, 1: RCX, 2: RDX, 3: RBX, 4: RSP, 5: RBP, 6: RSI, 7: RDI
// 8: R8, 9: R9, 10: R10, 11: R11, 12: R12, 13: R13, 14: R14, 15: R15
// 16: XMM0 .. 31: XMM15
const X86_64_ALL_REGS: [PhysicalRegister; 32] = [
    PhysicalRegister(0),
    PhysicalRegister(1),
    PhysicalRegister(2),
    PhysicalRegister(3),
    PhysicalRegister(4),
    PhysicalRegister(5),
    PhysicalRegister(6),
    PhysicalRegister(7),
    PhysicalRegister(8),
    PhysicalRegister(9),
    PhysicalRegister(10),
    PhysicalRegister(11),
    PhysicalRegister(12),
    PhysicalRegister(13),
    PhysicalRegister(14),
    PhysicalRegister(15),
    PhysicalRegister(16),
    PhysicalRegister(17),
    PhysicalRegister(18),
    PhysicalRegister(19),
    PhysicalRegister(20),
    PhysicalRegister(21),
    PhysicalRegister(22),
    PhysicalRegister(23),
    PhysicalRegister(24),
    PhysicalRegister(25),
    PhysicalRegister(26),
    PhysicalRegister(27),
    PhysicalRegister(28),
    PhysicalRegister(29),
    PhysicalRegister(30),
    PhysicalRegister(31),
];

const X86_64_ALLOCATABLE_GPR: [PhysicalRegister; 10] = [
    PhysicalRegister(1),  // RCX
    PhysicalRegister(3),  // RBX
    PhysicalRegister(6),  // RSI
    PhysicalRegister(7),  // RDI
    PhysicalRegister(8),  // R8
    PhysicalRegister(9),  // R9
    PhysicalRegister(12), // R12
    PhysicalRegister(13), // R13
    PhysicalRegister(14), // R14
    PhysicalRegister(15), // R15
];

const X86_64_CALLER_SAVED_GPR: [PhysicalRegister; 5] = [
    PhysicalRegister(1), // RCX
    PhysicalRegister(6), // RSI
    PhysicalRegister(7), // RDI
    PhysicalRegister(8), // R8
    PhysicalRegister(9), // R9
];

const X86_64_CALLEE_SAVED_GPR: [PhysicalRegister; 5] = [
    PhysicalRegister(3),  // RBX
    PhysicalRegister(12), // R12
    PhysicalRegister(13), // R13
    PhysicalRegister(14), // R14
    PhysicalRegister(15), // R15
];

const X86_64_RESERVED_GPR: [PhysicalRegister; 6] = [
    PhysicalRegister(0),  // RAX: DIV/IDIV implicit operand, return value
    PhysicalRegister(2),  // RDX: DIV/IDIV implicit operand (cqo/idiv clobber)
    PhysicalRegister(4),  // RSP: stack pointer
    PhysicalRegister(5),  // RBP: frame pointer
    PhysicalRegister(10), // R10: encoder scratch
    PhysicalRegister(11), // R11: encoder scratch (RCX preservation)
];

const X86_64_ALLOCATABLE_FP: [PhysicalRegister; 14] = [
    PhysicalRegister(16), // XMM0
    PhysicalRegister(17), // XMM1
    PhysicalRegister(18), // XMM2
    PhysicalRegister(19), // XMM3
    PhysicalRegister(20), // XMM4
    PhysicalRegister(21), // XMM5
    PhysicalRegister(22), // XMM6
    PhysicalRegister(23), // XMM7
    PhysicalRegister(24), // XMM8
    PhysicalRegister(25), // XMM9
    PhysicalRegister(26), // XMM10
    PhysicalRegister(27), // XMM11
    PhysicalRegister(28), // XMM12
    PhysicalRegister(29), // XMM13
];

const X86_64_CALLER_SAVED_FP_SYSV: [PhysicalRegister; 14] = [
    PhysicalRegister(16), // XMM0
    PhysicalRegister(17), // XMM1
    PhysicalRegister(18), // XMM2
    PhysicalRegister(19), // XMM3
    PhysicalRegister(20), // XMM4
    PhysicalRegister(21), // XMM5
    PhysicalRegister(22), // XMM6
    PhysicalRegister(23), // XMM7
    PhysicalRegister(24), // XMM8
    PhysicalRegister(25), // XMM9
    PhysicalRegister(26), // XMM10
    PhysicalRegister(27), // XMM11
    PhysicalRegister(28), // XMM12
    PhysicalRegister(29), // XMM13
];

const X86_64_CALLEE_SAVED_FP_SYSV: [PhysicalRegister; 0] = [];

const X86_64_CALLER_SAVED_FP_WIN: [PhysicalRegister; 6] = [
    PhysicalRegister(16), // XMM0
    PhysicalRegister(17), // XMM1
    PhysicalRegister(18), // XMM2
    PhysicalRegister(19), // XMM3
    PhysicalRegister(20), // XMM4
    PhysicalRegister(21), // XMM5
];

const X86_64_CALLEE_SAVED_FP_WIN: [PhysicalRegister; 8] = [
    PhysicalRegister(22), // XMM6
    PhysicalRegister(23), // XMM7
    PhysicalRegister(24), // XMM8
    PhysicalRegister(25), // XMM9
    PhysicalRegister(26), // XMM10
    PhysicalRegister(27), // XMM11
    PhysicalRegister(28), // XMM12
    PhysicalRegister(29), // XMM13
];

const X86_64_RESERVED_FP: [PhysicalRegister; 2] = [
    PhysicalRegister(30), // XMM14: FP scratch 2
    PhysicalRegister(31), // XMM15: FP scratch
];

/// The registers and distance of `lea dst, [src + distance]` if `first` copies
/// `src` and `second` adds a constant to the copy.
fn copy_and_add(first: &MachineInstruction, second: &MachineInstruction) -> Option<(u8, u8, i32)> {
    let MachineInstruction::Move { dst, src } = first else {
        return None;
    };
    let (sum, constant) = match second {
        MachineInstruction::Add {
            dst,
            src: MachineOperand::Immediate(constant),
        } => (dst, *constant),
        MachineInstruction::Sub {
            dst,
            src: MachineOperand::Immediate(constant),
        } => (dst, constant.checked_neg()?),
        _ => return None,
    };
    let (to, from) = (phys_reg(dst)?, phys_reg(src)?);
    (sum == dst && to < 16 && from < 16 && to != from).then_some((
        to,
        from,
        i32::try_from(constant).ok()?,
    ))
}

/// An LEA computing a neighbouring index need not delay a load or store.
/// Keep the LEA for other consumers and use the original index in the SIB
/// address. This changes neither the access order nor the branch conditions.
fn fold_index_displacements(func: &mut MachineFunction, flags: &[Vec<bool>]) {
    use MachineInstruction as I;
    use MachineOperand as Op;
    let targets: crate::fast_hash::HashSet<_> = func
        .blocks
        .iter()
        .flat_map(|b| &b.instructions)
        .filter_map(|inst| match inst {
            I::Branch { target } | I::BranchCc { target, .. } => Some(target.clone()),
            _ => None,
        })
        .collect();
    let mut index = None;
    for (block, live) in func.blocks.iter_mut().zip(flags) {
        // Only carry a fact along an uninterrupted fallthrough edge.
        if block.is_landing_pad || targets.contains(&block.label) {
            index = None;
        }
        let mut iter = block.instructions.iter_mut().zip(live).peekable();
        while let Some((inst, _)) = iter.next() {
            if let Some((next, false)) = iter.peek()
                && let Some((dst, src, distance)) = copy_and_add(inst, next)
                && !matches!(src, 4 | SCRATCH | SCRATCH2)
                && !matches!(dst, 4 | SCRATCH | SCRATCH2)
            {
                index = Some((dst, src, distance));
                iter.next();
                continue;
            }
            let Some((dst, src, distance)) = index else {
                continue;
            };
            let (address, overwritten) = match inst {
                I::Load { dst, src, .. } if phys_reg(dst).is_some() => (src, phys_reg(dst)),
                I::Store { dst, src, .. } if phys_reg(src).is_some() => (dst, None),
                I::Compare { lhs, rhs } if phys_reg(lhs).is_some() && phys_reg(rhs).is_some() => {
                    continue;
                }
                I::BranchCc { .. } | I::Nop => continue,
                _ => {
                    index = None;
                    continue;
                }
            };
            if let Op::Memory {
                offset,
                index: Some((MachineRegister::Physical(reg), scale)),
                ..
            } = address
                && reg.0 == dst
                && let Some(displacement) = distance
                    .checked_mul(i32::from(*scale))
                    .and_then(|delta| offset.checked_add(delta))
                && i8::try_from(displacement).is_ok()
            {
                reg.0 = src;
                *offset = displacement;
            }
            if overwritten == Some(dst) || overwritten == Some(src) {
                index = None;
            }
        }
    }
}

impl RegisterFile for X86_64RegisterFile {
    fn has_float_memory_operands(&self) -> bool {
        true
    }
    fn registers(&self) -> &[PhysicalRegister] {
        &X86_64_ALL_REGS
    }
    fn allocatable(&self) -> &[PhysicalRegister] {
        &X86_64_ALLOCATABLE_GPR
    }
    fn caller_saved(&self) -> &[PhysicalRegister] {
        &X86_64_CALLER_SAVED_GPR
    }
    fn callee_saved(&self) -> &[PhysicalRegister] {
        &X86_64_CALLEE_SAVED_GPR
    }
    fn reserved(&self) -> &[PhysicalRegister] {
        &X86_64_RESERVED_GPR
    }
    fn allocatable_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => &X86_64_ALLOCATABLE_GPR,
            RegisterClass::Float => &X86_64_ALLOCATABLE_FP,
        }
    }
    fn caller_saved_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => &X86_64_CALLER_SAVED_GPR,
            RegisterClass::Float => {
                if self.is_windows {
                    &X86_64_CALLER_SAVED_FP_WIN
                } else {
                    &X86_64_CALLER_SAVED_FP_SYSV
                }
            }
        }
    }
    fn callee_saved_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => &X86_64_CALLEE_SAVED_GPR,
            RegisterClass::Float => {
                if self.is_windows {
                    &X86_64_CALLEE_SAVED_FP_WIN
                } else {
                    &X86_64_CALLEE_SAVED_FP_SYSV
                }
            }
        }
    }
    fn reserved_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => &X86_64_RESERVED_GPR,
            RegisterClass::Float => &X86_64_RESERVED_FP,
        }
    }
}

// ------------------------------------------------------------ Operand helpers

fn phys_reg(op: &MachineOperand) -> Option<u8> {
    match op {
        MachineOperand::Register(MachineRegister::Physical(p)) => Some(p.0),
        _ => None,
    }
}

fn stack_slot(op: &MachineOperand) -> Option<i32> {
    match op {
        MachineOperand::StackSlot(slot) => Some(*slot),
        _ => None,
    }
}

type MemAddress = (u8, i32, Option<(u8, u8)>);

/// Decompose a memory operand into (base, offset, index) with physical
/// registers. Returns `None` if the base register is virtual.
fn mem_operand(op: &MachineOperand) -> Option<MemAddress> {
    if let MachineOperand::Memory {
        base,
        offset,
        index,
    } = op
    {
        let base = phys_reg(&MachineOperand::Register(*base))?;
        let index = match index {
            // The operand has the factor, the encoder takes its logarithm.
            Some((r, scale @ (1 | 2 | 4 | 8))) => Some((
                phys_reg(&MachineOperand::Register(*r))?,
                scale.trailing_zeros() as u8,
            )),
            Some(_) => return None,
            None => None,
        };
        Some((base, *offset, index))
    } else {
        None
    }
}

fn imm_fits_i32(v: i64) -> bool {
    (i32::MIN as i64..=i32::MAX as i64).contains(&v)
}

fn instruction_name(inst: &MachineInstruction) -> &'static str {
    match inst {
        MachineInstruction::Nop => "Nop",
        MachineInstruction::Return => "Return",
        MachineInstruction::Move { .. } => "Move",
        MachineInstruction::Load { .. } => "Load",
        MachineInstruction::Store { .. } => "Store",
        MachineInstruction::Add { .. } => "Add",
        MachineInstruction::AddWithCarry { .. } => "AddWithCarry",
        MachineInstruction::Sub { .. } => "Sub",
        MachineInstruction::SubWithBorrow { .. } => "SubWithBorrow",
        MachineInstruction::Mul { .. } => "Mul",
        MachineInstruction::UMulHigh { .. } => "UMulHigh",
        MachineInstruction::Div { .. } => "Div",
        MachineInstruction::UDiv { .. } => "UDiv",
        MachineInstruction::Mod { .. } => "Mod",
        MachineInstruction::UMod { .. } => "UMod",
        MachineInstruction::Neg { .. } => "Neg",
        MachineInstruction::Not { .. } => "Not",
        MachineInstruction::And { .. } => "And",
        MachineInstruction::Or { .. } => "Or",
        MachineInstruction::Xor { .. } => "Xor",
        MachineInstruction::Shl { .. } => "Shl",
        MachineInstruction::Shr { .. } => "Shr",
        MachineInstruction::Sar { .. } => "Sar",
        MachineInstruction::Compare { .. } => "Compare",
        MachineInstruction::CompareWithBorrow { .. } => "CompareWithBorrow",
        MachineInstruction::Test { .. } => "Test",
        MachineInstruction::SetCc { .. } => "SetCc",
        MachineInstruction::CMov { .. } => "CMov",
        MachineInstruction::Branch { .. } => "Branch",
        MachineInstruction::BranchCc { .. } => "BranchCc",
        MachineInstruction::Call { .. } => "Call",
        MachineInstruction::Push { .. } => "Push",
        MachineInstruction::Pop { .. } => "Pop",
        MachineInstruction::VectorAdd { .. } => "VectorAdd",
        MachineInstruction::VectorSub { .. } => "VectorSub",
        MachineInstruction::VectorMul { .. } => "VectorMul",
        MachineInstruction::VectorDiv { .. } => "VectorDiv",
        MachineInstruction::VectorAnd { .. } => "VectorAnd",
        MachineInstruction::VectorOr { .. } => "VectorOr",
        MachineInstruction::VectorXor { .. } => "VectorXor",
        MachineInstruction::VectorLoad { .. } => "VectorLoad",
        MachineInstruction::VectorStore { .. } => "VectorStore",
        MachineInstruction::VectorBroadcast { .. } => "VectorBroadcast",
        MachineInstruction::VectorShuffle { .. } => "VectorShuffle",
        MachineInstruction::VectorReduceAdd { .. } => "VectorReduceAdd",
        MachineInstruction::VectorMin { .. } => "VectorMin",
        MachineInstruction::VectorMax { .. } => "VectorMax",
        MachineInstruction::VectorCmp { .. } => "VectorCmp",
        MachineInstruction::VectorBlend { .. } => "VectorBlend",
        MachineInstruction::VectorSelect { .. } => "VectorSelect",
        MachineInstruction::VectorShiftLeft { .. } => "VectorShiftLeft",
        MachineInstruction::VectorShiftRight { .. } => "VectorShiftRight",
        MachineInstruction::AtomicLoad { .. } => "AtomicLoad",
        MachineInstruction::AtomicStore { .. } => "AtomicStore",
        MachineInstruction::AtomicFetchAdd { .. } => "AtomicFetchAdd",
        MachineInstruction::AtomicCompareExchange { .. } => "AtomicCompareExchange",
        MachineInstruction::AtomicExchange { .. } => "AtomicExchange",
        MachineInstruction::Barrier => "Barrier",
        MachineInstruction::ParallelMove { .. } => "ParallelMove",
        MachineInstruction::FAdd { .. } => "FAdd",
        MachineInstruction::FSub { .. } => "FSub",
        MachineInstruction::FMul { .. } => "FMul",
        MachineInstruction::FDiv { .. } => "FDiv",
        MachineInstruction::FNeg { .. } => "FNeg",
        MachineInstruction::FCmp { .. } => "FCmp",
        MachineInstruction::FCvtIntToFloat { .. } => "FCvtIntToFloat",
        MachineInstruction::FCvtFloatToInt { .. } => "FCvtFloatToInt",
        MachineInstruction::FCvtFloatToFloat { .. } => "FCvtFloatToFloat",
        MachineInstruction::Custom { .. } => "Custom",
        MachineInstruction::TlsAddress { .. } => "TlsAddress",
    }
}

/// Append every physical register referenced (read or written, including
/// memory base/index registers) by `inst` to `out`.
///
/// This is the single source of truth for "which physical registers does this
/// instruction touch" and backs both the frame layout (callee-saved usage) and
/// the assembly printer.
fn collect_instruction_registers(inst: &MachineInstruction, out: &mut Vec<u8>) {
    fn add_op(op: &MachineOperand, out: &mut Vec<u8>) {
        match op {
            MachineOperand::Register(MachineRegister::Physical(p)) => out.push(p.0),
            MachineOperand::Memory { base, index, .. } => {
                if let MachineRegister::Physical(p) = base {
                    out.push(p.0);
                }
                if let Some((MachineRegister::Physical(p), _)) = index {
                    out.push(p.0);
                }
            }
            _ => {}
        }
    }

    fn add_location(loc: &crate::machine_ir::MoveLocation, out: &mut Vec<u8>) {
        match loc {
            crate::machine_ir::MoveLocation::PhysicalRegister(p) => out.push(p.0),
            crate::machine_ir::MoveLocation::StackSlot { base, .. } => out.push(base.0),
            crate::machine_ir::MoveLocation::Memory { base, index, .. } => {
                if let MachineRegister::Physical(p) = base {
                    out.push(p.0);
                }
                if let Some((MachineRegister::Physical(p), _)) = index {
                    out.push(p.0);
                }
            }
            _ => {}
        }
    }

    match inst {
        MachineInstruction::Nop
        | MachineInstruction::Return
        | MachineInstruction::Branch { .. }
        | MachineInstruction::BranchCc { .. }
        | MachineInstruction::Barrier => {}
        MachineInstruction::ParallelMove { moves } => {
            for m in moves {
                add_location(&m.dst, out);
                add_location(&m.src, out);
            }
        }
        MachineInstruction::Move { dst, src }
        | MachineInstruction::Load { dst, src, .. }
        | MachineInstruction::Store { dst, src, .. }
        | MachineInstruction::Add { dst, src }
        | MachineInstruction::AddWithCarry { dst, src }
        | MachineInstruction::Sub { dst, src }
        | MachineInstruction::SubWithBorrow { dst, src }
        | MachineInstruction::Mul { dst, src }
        | MachineInstruction::UMulHigh { dst, src }
        | MachineInstruction::CMov { dst, src, .. }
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
        | MachineInstruction::FDiv { dst, src, .. }
        | MachineInstruction::FCmp {
            lhs: dst, rhs: src, ..
        }
        | MachineInstruction::FCvtIntToFloat { dst, src, .. }
        | MachineInstruction::FCvtFloatToInt { dst, src, .. }
        | MachineInstruction::FCvtFloatToFloat { dst, src, .. }
        | MachineInstruction::VectorAdd { dst, src, .. }
        | MachineInstruction::VectorSub { dst, src, .. }
        | MachineInstruction::VectorMul { dst, src, .. }
        | MachineInstruction::VectorDiv { dst, src, .. }
        | MachineInstruction::VectorAnd { dst, src, .. }
        | MachineInstruction::VectorOr { dst, src, .. }
        | MachineInstruction::VectorXor { dst, src, .. }
        | MachineInstruction::VectorLoad { dst, src, .. }
        | MachineInstruction::VectorStore { dst, src, .. }
        | MachineInstruction::VectorBroadcast { dst, src, .. }
        | MachineInstruction::VectorShuffle { dst, src, .. }
        | MachineInstruction::VectorReduceAdd { dst, src, .. }
        | MachineInstruction::VectorMin { dst, src, .. }
        | MachineInstruction::VectorMax { dst, src, .. }
        | MachineInstruction::VectorCmp { dst, src, .. }
        | MachineInstruction::VectorBlend { dst, src, .. }
        | MachineInstruction::VectorSelect { dst, src, .. }
        | MachineInstruction::VectorShiftLeft { dst, src, .. }
        | MachineInstruction::VectorShiftRight { dst, src, .. }
        | MachineInstruction::AtomicLoad { dst, src, .. }
        | MachineInstruction::AtomicStore { dst, src, .. }
        | MachineInstruction::AtomicExchange { dst, src, .. }
        | MachineInstruction::AtomicFetchAdd { dst, src, .. } => {
            add_op(dst, out);
            add_op(src, out);
        }
        MachineInstruction::AtomicCompareExchange {
            dst,
            expected,
            desired,
            ..
        } => {
            add_op(dst, out);
            add_op(expected, out);
            add_op(desired, out);
        }
        MachineInstruction::Compare { lhs, rhs }
        | MachineInstruction::CompareWithBorrow { lhs, rhs }
        | MachineInstruction::Test { lhs, rhs } => {
            add_op(lhs, out);
            add_op(rhs, out);
        }
        MachineInstruction::Neg { dst }
        | MachineInstruction::Not { dst }
        | MachineInstruction::FNeg { dst, .. }
        | MachineInstruction::SetCc { dst, .. }
        | MachineInstruction::Push { src: dst }
        | MachineInstruction::Pop { dst }
        | MachineInstruction::TlsAddress { dst, .. } => add_op(dst, out),
        MachineInstruction::Call { target, .. } => add_op(target, out),
        MachineInstruction::Custom { operands, .. } => {
            for op in operands {
                add_op(op, out);
            }
        }
    }
}

/// Every physical register touched by `func`, in a single pass over the
/// instruction stream.
fn collect_function_registers(func: &MachineFunction) -> crate::fast_hash::HashSet<u8> {
    let mut touched = Vec::new();
    for block in &func.blocks {
        for inst in &block.instructions {
            collect_instruction_registers(inst, &mut touched);
        }
    }
    touched.into_iter().collect()
}

/// Shared frame layout, computed identically for the binary encoder and the
/// assembly printer so the two paths cannot describe different frames.
pub struct FrameLayout {
    /// Callee-saved registers the function actually touches, ascending.
    pub used_callee_saved: Vec<u8>,
    /// Save-area offset from RBP for each used callee-saved register.
    pub callee_slots: HashMap<u8, i32>,
    /// Bytes of locals + register-spill area (8-byte aligned).
    pub locals_size: i32,
    /// Total frame allocation (16-byte aligned), including the save area.
    pub frame_size: i32,
}

/// Compute the frame layout for `func` under calling convention `conv`.
///
/// A single pass collects the physical registers the function touches; the
/// callee-saved subset determines the save area, which is laid out below the
/// locals/spill area at negative RBP offsets.
pub fn compute_frame_layout(func: &MachineFunction, conv: &dyn CallingConvention) -> FrameLayout {
    let touched = collect_function_registers(func);
    let mut used_callee_saved: Vec<u8> = conv
        .callee_saved_registers()
        .iter()
        .map(|r| r.0)
        .filter(|&r| r != 4 && r != 5)
        .filter(|r| touched.contains(r))
        .collect();
    used_callee_saved.sort_unstable();
    used_callee_saved.dedup();

    let locals_size = (func.stack_size as i32 + 7) & !7;
    let mut cur_offset = locals_size;
    let mut callee_slots = HashMap::default();
    for &r in &used_callee_saved {
        if r >= 16 {
            cur_offset = (cur_offset + 15) & !15;
            cur_offset += 16;
            callee_slots.insert(r, -cur_offset);
        } else {
            cur_offset += 8;
            callee_slots.insert(r, -cur_offset);
        }
    }
    let frame_size = (cur_offset + 15) & !15;

    FrameLayout {
        used_callee_saved,
        callee_slots,
        locals_size,
        frame_size,
    }
}

// ------------------------------------------------------------------ Binary ops

#[derive(Clone, Copy, PartialEq, Eq)]
enum BinOp {
    Add,
    Sub,
    And,
    Or,
    Xor,
    Cmp,
    Test,
}

impl BinOp {
    /// `op r64, r/m64` opcode: 03 ADD, 0B OR, 23 AND, 2B SUB, 33 XOR, 3B CMP,
    /// 85 TEST.
    fn reg_mem(self) -> u8 {
        match self {
            BinOp::Add => 0x03,
            BinOp::Or => 0x0B,
            BinOp::And => 0x23,
            BinOp::Sub => 0x2B,
            BinOp::Xor => 0x33,
            BinOp::Cmp => 0x3B,
            BinOp::Test => 0x85,
        }
    }

    /// `op r/m64, r64` opcode: 01 ADD, 09 OR, 21 AND, 29 SUB, 31 XOR, 39 CMP,
    /// 85 TEST.
    fn mem_reg(self) -> u8 {
        match self {
            BinOp::Add => 0x01,
            BinOp::Or => 0x09,
            BinOp::And => 0x21,
            BinOp::Sub => 0x29,
            BinOp::Xor => 0x31,
            BinOp::Cmp => 0x39,
            BinOp::Test => 0x85,
        }
    }

    /// `0x81 /x` extension digit for the imm32 form. TEST uses `F7 /0` and is
    /// special-cased at the call sites.
    fn imm_ext(self) -> u8 {
        match self {
            BinOp::Add => 0,
            BinOp::Or => 1,
            BinOp::And => 4,
            BinOp::Sub => 5,
            BinOp::Xor => 6,
            BinOp::Cmp => 7,
            BinOp::Test => 0,
        }
    }
}

#[derive(Clone, Copy)]
enum ShiftOp {
    Shl,
    Shr,
    Sar,
}

#[derive(Clone, Copy)]
enum UnOp {
    Neg,
    Not,
}

/// Scalar floating-point binary operation kind.
#[derive(Clone, Copy)]
enum FpOp {
    Add,
    Sub,
    Mul,
    Div,
}

// ------------------------------------------------------------ Function encoding

/// A pending branch/call fixup whose displacement is patched once all block
/// offsets are known. If the target never matches a block label, the fixup
/// becomes a PC-relative relocation against an external symbol.
struct BranchFixup {
    /// Buffer offset of the 4-byte displacement field.
    disp_offset: usize,
    /// Buffer offset of the instruction following the branch.
    next_offset: usize,
    /// Target block label (or external symbol name).
    target: String,
}

/// Per-function encoding state.
struct FunctionEncoding {
    enc: X86_64Encoder,
    /// The format of the image this function ends up in, taken from the target
    /// descriptor's `image_format`. Not the descriptor's `object_format`, which
    /// names the ADOB container and is always `Adob`. Mach-O forbids what PE
    /// and ELF allow; see the `Move { reg <- Symbol }` arm of
    /// `encode_instruction`.
    image_format: ObjectFormat,
    relocations: Vec<AdobRelocation>,
    branch_fixups: Vec<BranchFixup>,
    /// PGO counter symbols referenced by `pgo_inc` instrumentation in this
    /// function (Phase 4, `--pgo=generate`). Collected for `emit_object`,
    /// which materializes the counter storage and `__pgo_table`.
    pgo_counters: Vec<String>,
    block_offsets: HashMap<String, usize>,
    used_callee_saved: Vec<u8>,
    callee_slots: HashMap<u8, i32>,
    /// Bytes of locals + register-spill area (8-byte aligned).
    _locals_size: i32,
    /// Total frame allocation (16-byte aligned), including the callee-saved
    /// save area.
    frame_size: i32,
    /// Byte offset inside the function right after all callee-saved register
    /// spills in the prologue have completed.
    callee_saves_done_offset: u32,
    /// Win64 PE unwind metadata recorded directly from the emitted prologue.
    win64_prolog: Option<Win64PrologDetails>,
    /// Win64 PE pushed callee-saved GPRs (`< 16`) in prologue push order.
    win64_pushed_gprs: Vec<u8>,
    /// Win64 PE 8-byte alignment pad emitted after odd-count GPR pushes so
    /// RBP, EstablisherFrame, and XMM saves are always 16-byte aligned.
    win64_gpr_pad: i32,
    /// Win64 PE saved callee-saved XMMs (`>= 16`) in save order.
    win64_saved_xmms: Vec<u8>,
    /// Win64 PE byte size of the XMM save area (`16 * win64_saved_xmms.len()`).
    win64_xmm_area: i32,
    /// Win64 PE padded locals allocation below RBP/XMM area.
    win64_locals_padded: i32,
    saw_return: bool,
    /// True when the instruction being encoded, or a later one, reads flags
    /// that were set earlier. The `xor r, r` zero idiom would destroy them.
    flags_live: bool,
}

#[derive(Debug, Clone, Default)]
struct Win64PrologDetails {
    prolog_size: u8,
    frame_reg: u8,
    frame_reg_offset: u8,
    unwind_codes: Vec<u16>,
}

#[derive(Debug, Clone, Default)]
struct EncodedEhDetails {
    callee_saves_done_offset: u32,
    saved_gprs: Vec<(u8, i32)>,
    lsda_entries: Vec<(u32, u32, u32, u8)>,
    win64_prolog: Option<Win64PrologDetails>,
}

type EncodedFunctionWithEh = (Vec<u8>, Vec<AdobRelocation>, Vec<String>, EncodedEhDetails);

fn hw_gpr_to_dwarf(reg: u8) -> Option<u8> {
    match reg {
        0 => Some(0),        // RAX
        1 => Some(2),        // RCX -> DWARF 2
        2 => Some(1),        // RDX -> DWARF 1
        3 => Some(3),        // RBX
        4 => Some(7),        // RSP -> DWARF 7
        5 => Some(6),        // RBP -> DWARF 6
        6 => Some(4),        // RSI -> DWARF 4
        7 => Some(5),        // RDI -> DWARF 5
        8..=15 => Some(reg), // R8..R15 -> DWARF 8..15
        _ => None,
    }
}

fn push_win64_alloc_unwind(ops: &mut Vec<(u8, Vec<u16>)>, prolog_offset: u8, bytes: u32) {
    if bytes == 0 {
        return;
    }
    debug_assert_eq!(bytes % 8, 0);
    if bytes <= 128 {
        let info = ((bytes / 8) - 1) as u16;
        let code = (prolog_offset as u16) | (2u16 << 8) | (info << 12);
        ops.push((prolog_offset, vec![code]));
    } else if bytes <= 512 * 1024 - 8 {
        let code = (prolog_offset as u16) | (1u16 << 8);
        let scaled = (bytes / 8) as u16;
        ops.push((prolog_offset, vec![code, scaled]));
    } else {
        let code = (prolog_offset as u16) | (1u16 << 8) | (1u16 << 12);
        let lo = (bytes & 0xFFFF) as u16;
        let hi = (bytes >> 16) as u16;
        ops.push((prolog_offset, vec![code, lo, hi]));
    }
}

fn rewrite_win64_operand(op: &mut MachineOperand, pushed_gpr_bytes: i32, xmm_area: i32) {
    match op {
        MachineOperand::StackSlot(slot) => {
            if *slot < 0 {
                *slot -= xmm_area;
            }
        }
        MachineOperand::Memory {
            base: MachineRegister::Physical(p),
            offset,
            ..
        } if p.0 == 5 => {
            if *offset > 0 {
                *offset += pushed_gpr_bytes;
            } else if *offset < 0 {
                *offset -= xmm_area;
            }
        }
        _ => {}
    }
}

fn rewrite_win64_frame_operands(func: &mut MachineFunction, pushed_gpr_bytes: i32, xmm_area: i32) {
    if pushed_gpr_bytes == 0 && xmm_area == 0 {
        return;
    }
    for block in &mut func.blocks {
        // Track registers/spill-slots holding raw RBP (`Move dst, rbp`) so
        // stack-buffer address arithmetic (`sub dst, imm`) is shifted by
        // `xmm_area` in lockstep with `[rbp - offset]` memory operands.
        let mut rbp_reg_aliases = crate::fast_hash::HashSet::<u8>::default();
        let mut rbp_slot_aliases = crate::fast_hash::HashSet::<i32>::default();
        for inst in &mut block.instructions {
            if xmm_area != 0 {
                match inst {
                    MachineInstruction::Sub {
                        dst,
                        src: MachineOperand::Immediate(imm),
                    } => {
                        let is_alias = match dst {
                            MachineOperand::Register(MachineRegister::Physical(p)) => {
                                rbp_reg_aliases.remove(&p.0)
                            }
                            MachineOperand::StackSlot(s) => rbp_slot_aliases.remove(s),
                            _ => false,
                        };
                        if is_alias && *imm > 0 {
                            *imm += i64::from(xmm_area);
                        }
                    }
                    MachineInstruction::Add {
                        dst,
                        src: MachineOperand::Immediate(imm),
                    } => {
                        let is_alias = match dst {
                            MachineOperand::Register(MachineRegister::Physical(p)) => {
                                rbp_reg_aliases.remove(&p.0)
                            }
                            MachineOperand::StackSlot(s) => rbp_slot_aliases.remove(s),
                            _ => false,
                        };
                        if is_alias && *imm < 0 {
                            *imm -= i64::from(xmm_area);
                        }
                    }
                    MachineInstruction::Move { dst, src } => {
                        let src_is_rbp = match src {
                            MachineOperand::Register(MachineRegister::Physical(p)) => {
                                p.0 == 5 || rbp_reg_aliases.contains(&p.0)
                            }
                            MachineOperand::StackSlot(s) => rbp_slot_aliases.contains(s),
                            _ => false,
                        };
                        match dst {
                            MachineOperand::Register(MachineRegister::Physical(p)) if p.0 != 5 => {
                                if src_is_rbp {
                                    rbp_reg_aliases.insert(p.0);
                                } else {
                                    rbp_reg_aliases.remove(&p.0);
                                }
                            }
                            MachineOperand::StackSlot(s) => {
                                if src_is_rbp {
                                    rbp_slot_aliases.insert(*s);
                                } else {
                                    rbp_slot_aliases.remove(s);
                                }
                            }
                            _ => {}
                        }
                    }
                    MachineInstruction::ParallelMove { moves } => {
                        let old_regs = rbp_reg_aliases.clone();
                        let old_slots = rbp_slot_aliases.clone();
                        for m in moves.iter() {
                            let src_is_rbp = match &m.src {
                                crate::machine_ir::MoveLocation::PhysicalRegister(p) => {
                                    p.0 == 5 || old_regs.contains(&p.0)
                                }
                                crate::machine_ir::MoveLocation::StackSlot { base, offset }
                                    if base.0 == 5 =>
                                {
                                    old_slots.contains(offset)
                                }
                                _ => false,
                            };
                            match &m.dst {
                                crate::machine_ir::MoveLocation::PhysicalRegister(p)
                                    if p.0 != 5 =>
                                {
                                    if src_is_rbp {
                                        rbp_reg_aliases.insert(p.0);
                                    } else {
                                        rbp_reg_aliases.remove(&p.0);
                                    }
                                }
                                crate::machine_ir::MoveLocation::StackSlot { base, offset }
                                    if base.0 == 5 =>
                                {
                                    if src_is_rbp {
                                        rbp_slot_aliases.insert(*offset);
                                    } else {
                                        rbp_slot_aliases.remove(offset);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    MachineInstruction::Call { .. } => {
                        // Win64 caller-saved GPRs: RAX(0), RCX(1), RDX(2), R8(8), R9(9), R10(10), R11(11).
                        for r in [0u8, 1, 2, 8, 9, 10, 11] {
                            rbp_reg_aliases.remove(&r);
                        }
                    }
                    _ => {
                        for def in inst.defs() {
                            if let MachineRegister::Physical(p) = def {
                                rbp_reg_aliases.remove(&p.0);
                            }
                        }
                    }
                }
            }
            match inst {
                MachineInstruction::Nop
                | MachineInstruction::Return
                | MachineInstruction::Branch { .. }
                | MachineInstruction::BranchCc { .. }
                | MachineInstruction::Barrier => {}
                MachineInstruction::ParallelMove { moves } => {
                    for m in moves {
                        for loc in [&mut m.dst, &mut m.src] {
                            match loc {
                                crate::machine_ir::MoveLocation::StackSlot { base, offset }
                                    if base.0 == 5 =>
                                {
                                    if *offset > 0 {
                                        *offset += pushed_gpr_bytes;
                                    } else if *offset < 0 {
                                        *offset -= xmm_area;
                                    }
                                }
                                crate::machine_ir::MoveLocation::Memory {
                                    base: MachineRegister::Physical(p),
                                    offset,
                                    ..
                                } if p.0 == 5 => {
                                    if *offset > 0 {
                                        *offset += pushed_gpr_bytes;
                                    } else if *offset < 0 {
                                        *offset -= xmm_area;
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                MachineInstruction::Move { dst, src }
                | MachineInstruction::Load { dst, src, .. }
                | MachineInstruction::Store { dst, src, .. }
                | MachineInstruction::Add { dst, src }
                | MachineInstruction::AddWithCarry { dst, src }
                | MachineInstruction::Sub { dst, src }
                | MachineInstruction::SubWithBorrow { dst, src }
                | MachineInstruction::Mul { dst, src }
                | MachineInstruction::UMulHigh { dst, src }
                | MachineInstruction::CMov { dst, src, .. }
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
                | MachineInstruction::FDiv { dst, src, .. }
                | MachineInstruction::FCmp {
                    lhs: dst, rhs: src, ..
                }
                | MachineInstruction::FCvtIntToFloat { dst, src, .. }
                | MachineInstruction::FCvtFloatToInt { dst, src, .. }
                | MachineInstruction::FCvtFloatToFloat { dst, src, .. }
                | MachineInstruction::VectorAdd { dst, src, .. }
                | MachineInstruction::VectorSub { dst, src, .. }
                | MachineInstruction::VectorMul { dst, src, .. }
                | MachineInstruction::VectorDiv { dst, src, .. }
                | MachineInstruction::VectorAnd { dst, src, .. }
                | MachineInstruction::VectorOr { dst, src, .. }
                | MachineInstruction::VectorXor { dst, src, .. }
                | MachineInstruction::VectorLoad { dst, src, .. }
                | MachineInstruction::VectorStore { dst, src, .. }
                | MachineInstruction::VectorBroadcast { dst, src, .. }
                | MachineInstruction::VectorShuffle { dst, src, .. }
                | MachineInstruction::VectorReduceAdd { dst, src, .. }
                | MachineInstruction::VectorMin { dst, src, .. }
                | MachineInstruction::VectorMax { dst, src, .. }
                | MachineInstruction::VectorCmp { dst, src, .. }
                | MachineInstruction::VectorBlend { dst, src, .. }
                | MachineInstruction::VectorSelect { dst, src, .. }
                | MachineInstruction::VectorShiftLeft { dst, src, .. }
                | MachineInstruction::VectorShiftRight { dst, src, .. }
                | MachineInstruction::AtomicLoad { dst, src, .. }
                | MachineInstruction::AtomicStore { dst, src, .. }
                | MachineInstruction::AtomicExchange { dst, src, .. }
                | MachineInstruction::AtomicFetchAdd { dst, src, .. } => {
                    rewrite_win64_operand(dst, pushed_gpr_bytes, xmm_area);
                    rewrite_win64_operand(src, pushed_gpr_bytes, xmm_area);
                }
                MachineInstruction::AtomicCompareExchange {
                    dst,
                    expected,
                    desired,
                    ..
                } => {
                    rewrite_win64_operand(dst, pushed_gpr_bytes, xmm_area);
                    rewrite_win64_operand(expected, pushed_gpr_bytes, xmm_area);
                    rewrite_win64_operand(desired, pushed_gpr_bytes, xmm_area);
                }
                MachineInstruction::Compare { lhs, rhs }
                | MachineInstruction::CompareWithBorrow { lhs, rhs }
                | MachineInstruction::Test { lhs, rhs } => {
                    rewrite_win64_operand(lhs, pushed_gpr_bytes, xmm_area);
                    rewrite_win64_operand(rhs, pushed_gpr_bytes, xmm_area);
                }
                MachineInstruction::Neg { dst }
                | MachineInstruction::Not { dst }
                | MachineInstruction::FNeg { dst, .. }
                | MachineInstruction::SetCc { dst, .. }
                | MachineInstruction::Push { src: dst }
                | MachineInstruction::Pop { dst }
                | MachineInstruction::Call { target: dst, .. }
                | MachineInstruction::TlsAddress { dst, .. } => {
                    rewrite_win64_operand(dst, pushed_gpr_bytes, xmm_area);
                }
                MachineInstruction::Custom { operands, .. } => {
                    for op in operands {
                        rewrite_win64_operand(op, pushed_gpr_bytes, xmm_area);
                    }
                }
            }
        }
    }
}

impl FunctionEncoding {
    fn new(
        func: &MachineFunction,
        conv: &dyn CallingConvention,
        image_format: ObjectFormat,
    ) -> Self {
        // Frame layout (callee-saved save area) is shared with the assembly
        // printer so both describe the identical frame.
        let layout = compute_frame_layout(func, conv);
        let win64_pushed_gprs: Vec<u8> = layout
            .used_callee_saved
            .iter()
            .copied()
            .filter(|&r| r < 16)
            .collect();
        let win64_saved_xmms: Vec<u8> = layout
            .used_callee_saved
            .iter()
            .copied()
            .filter(|&r| r >= 16)
            .collect();
        let win64_xmm_area = (win64_saved_xmms.len() as i32) * 16;
        let win64_gpr_pad = if win64_pushed_gprs.len() % 2 == 1 {
            8
        } else {
            0
        };
        let win64_locals_padded = (layout.locals_size + 15) & !15;

        Self {
            enc: X86_64Encoder::new(),
            image_format,
            relocations: Vec::new(),
            branch_fixups: Vec::new(),
            pgo_counters: Vec::new(),
            block_offsets: HashMap::default(),
            used_callee_saved: layout.used_callee_saved,
            callee_slots: layout.callee_slots,
            _locals_size: layout.locals_size,
            frame_size: layout.frame_size,
            callee_saves_done_offset: 4,
            win64_prolog: None,
            win64_pushed_gprs,
            win64_gpr_pad,
            win64_saved_xmms,
            win64_xmm_area,
            win64_locals_padded,
            saw_return: false,
            flags_live: false,
        }
    }

    fn callee_slot(&self, reg: u8) -> i32 {
        self.callee_slots[&reg]
    }

    fn emit_prologue(&mut self) {
        if self.image_format == ObjectFormat::PeCoff {
            let mut ops: Vec<(u8, Vec<u16>)> = Vec::new();
            self.enc.push_reg64(5); // push rbp
            let off = self.enc.len() as u8;
            ops.push((off, vec![(off as u16) | (5u16 << 12)]));

            let pushed_gprs = self.win64_pushed_gprs.clone();
            for &gpr in &pushed_gprs {
                self.enc.push_reg64(gpr);
                let off = self.enc.len() as u8;
                ops.push((off, vec![(off as u16) | ((gpr as u16) << 12)]));
            }
            if self.win64_gpr_pad > 0 {
                self.enc.sub_r64_imm32(4, self.win64_gpr_pad);
                let off = self.enc.len() as u8;
                push_win64_alloc_unwind(&mut ops, off, self.win64_gpr_pad as u32);
            }

            let saved_xmms = self.win64_saved_xmms.clone();
            let xmm_area = self.win64_xmm_area;
            if xmm_area > 0 {
                self.enc.sub_r64_imm32(4, xmm_area);
                let off = self.enc.len() as u8;
                push_win64_alloc_unwind(&mut ops, off, xmm_area as u32);
                for (idx, &xmm) in saved_xmms.iter().enumerate() {
                    let stack_off = (idx as i32) * 16;
                    self.enc.movups_mem_xmm(4, stack_off, None, xmm - 16);
                    let off = self.enc.len() as u8;
                    let code = (off as u16) | (8u16 << 8) | (((xmm - 16) as u16) << 12);
                    ops.push((off, vec![code, idx as u16]));
                }
                self.enc.lea_r64_mem(5, 4, xmm_area, None);
                let off = self.enc.len() as u8;
                ops.push((off, vec![(off as u16) | (3u16 << 8)]));
            } else {
                self.enc.mov_r64_r64(5, 4); // mov rbp, rsp
                let off = self.enc.len() as u8;
                ops.push((off, vec![(off as u16) | (3u16 << 8)]));
            }

            if self.win64_locals_padded > 0 {
                self.enc.sub_r64_imm32(4, self.win64_locals_padded);
                let off = self.enc.len() as u8;
                push_win64_alloc_unwind(&mut ops, off, self.win64_locals_padded as u32);
            }

            let prolog_size = self.enc.len() as u8;
            ops.reverse();
            let mut unwind_codes = Vec::new();
            for (_, slots) in ops {
                unwind_codes.extend(slots);
            }
            let frame_reg_offset = (xmm_area / 16) as u8;
            self.win64_prolog = Some(Win64PrologDetails {
                prolog_size,
                frame_reg: 5,
                frame_reg_offset,
                unwind_codes,
            });
            self.callee_saves_done_offset = self.enc.len() as u32;
            return;
        }

        self.enc.push_reg64(5); // push rbp
        self.enc.mov_r64_r64(5, 4); // mov rbp, rsp
        if self.frame_size > 0 {
            self.enc.sub_r64_imm32(4, self.frame_size); // sub rsp, frame_size
        }
        let callee_saved = self.used_callee_saved.clone();
        for &reg in &callee_saved {
            let slot = self.callee_slot(reg);
            if reg < 16 {
                self.enc.mov_rbp_offset_r64(slot, reg);
            } else {
                // Win64 preserves the low 128 bits of XMM6-15; `movsd` only
                // saves 64 bits and would corrupt the caller's upper halves.
                // The slot is 16-byte aligned and 16 bytes wide (see
                // `compute_frame_layout`), so a full 128-bit save fits.
                self.enc.movups_mem_xmm(5, slot, None, reg - 16);
            }
        }
        self.callee_saves_done_offset = self.enc.len() as u32;
    }

    fn emit_epilogue(&mut self) {
        self.emit_frame_teardown();
        self.enc.ret();
    }

    /// Restore this function's frame without returning. Used by tail calls
    /// before emitting a direct `jmp` to the callee.
    fn emit_frame_teardown(&mut self) {
        if self.image_format == ObjectFormat::PeCoff {
            let saved_xmms = self.win64_saved_xmms.clone();
            let xmm_area = self.win64_xmm_area;
            for (idx, &xmm) in saved_xmms.iter().enumerate() {
                let slot = -xmm_area + (idx as i32) * 16;
                self.enc.movups_xmm_mem(xmm - 16, 5, slot, None);
            }
            self.enc.mov_r64_r64(4, 5); // mov rsp, rbp
            if self.win64_gpr_pad > 0 {
                self.enc.add_r64_imm32(4, self.win64_gpr_pad);
            }
            let pushed_gprs = self.win64_pushed_gprs.clone();
            for &gpr in pushed_gprs.iter().rev() {
                self.enc.pop_reg64(gpr);
            }
            self.enc.pop_reg64(5); // pop rbp
            return;
        }

        let callee_saved = self.used_callee_saved.clone();
        for &reg in &callee_saved {
            let slot = self.callee_slot(reg);
            if reg < 16 {
                self.enc.mov_r64_rbp_offset(reg, slot);
            } else {
                // Restore the full low 128 bits (see prologue comment).
                self.enc.movups_xmm_mem(reg - 16, 5, slot, None);
            }
        }
        self.enc.mov_r64_r64(4, 5); // mov rsp, rbp
        self.enc.pop_reg64(5); // pop rbp
    }

    fn unsupported(&self, inst: &MachineInstruction, func_name: &str, abi: &str) -> CodegenError {
        CodegenError::new(
            "x86_64",
            format!(
                "instruction form is not encodable by the x86-64 native backend: {}",
                instruction_name(inst)
            ),
        )
        .with_arch("x86_64")
        .with_abi(abi)
        .with_function(func_name)
        .with_instruction(instruction_name(inst))
        .with_suggestion(
            "The native x86-64 backend encodes 64-bit integer GPR forms and SSE2 scalar float forms only.",
        )
    }

    fn binop_reg_reg(&mut self, op: BinOp, d: u8, s: u8) {
        match op {
            BinOp::Add => self.enc.add_r64_r64(d, s),
            BinOp::Sub => self.enc.sub_r64_r64(d, s),
            BinOp::And => self.enc.and_r64_r64(d, s),
            BinOp::Or => self.enc.or_r64_r64(d, s),
            BinOp::Xor => self.enc.xor_r64_r64(d, s),
            BinOp::Cmp => self.enc.cmp_r64_r64(d, s),
            BinOp::Test => self.enc.test_r64_r64(d, s),
        }
    }

    fn binop_reg_imm(&mut self, op: BinOp, d: u8, imm: i32) {
        match op {
            BinOp::Test => self.enc.test_r64_imm32(d, imm),
            // The sign-extended 8-bit immediate form (`0x83 /x ib`) is one byte
            // shorter than `0x81 /x id` and encodes identically for -128..=127.
            _ if (-128..=127).contains(&imm) => self.enc.op_r64_imm8(op.imm_ext(), d, imm as i8),
            _ => self.enc.op_r64_imm32(op.imm_ext(), d, imm),
        }
    }

    /// Materialize a 64-bit integer constant into `reg`.
    ///
    /// Uses the 5-byte `mov r32, imm32` form whenever the zero-extension is
    /// value-preserving (value fits in `u32`); otherwise falls back to the
    /// 10-byte `mov r64, imm64`. Negative values keep the full 64-bit form:
    /// the 32-bit form would zero-extend instead of sign-extending.
    fn load_int_imm(&mut self, reg: u8, value: i64) {
        match u32::try_from(value) {
            Ok(u) => self.enc.mov_r32_imm32(reg, u as i32),
            Err(_) => self.enc.mov_r64_imm64(reg, value),
        }
    }

    /// Materialize an integer zero into a GPR.
    ///
    /// The 3-byte `xor r, r` idiom is preferred over `mov r64, 0` when EFLAGS
    /// are not live (a pending `Compare`/`Test`/`FCmp` may still be consumed by
    /// a later `SetCc`/`BranchCc`); otherwise the flag-preserving 5-byte
    /// `mov r32, 0` is used.
    fn zero_gpr(&mut self, reg: u8) {
        if self.flags_live {
            self.enc.mov_r32_imm32(reg, 0);
        } else {
            self.enc.xor_r64_r64(reg, reg);
        }
    }

    /// Materialize a raw 64-bit pattern into a GPR, using the short zero idiom
    /// for an all-zero pattern.
    fn materialize_bits(&mut self, reg: u8, bits: i64) {
        if bits == 0 {
            self.zero_gpr(reg);
        } else {
            self.load_int_imm(reg, bits);
        }
    }

    /// Emit `op dst, cl` for the given shift kind.
    fn emit_shift_by_cl(&mut self, op: ShiftOp, d: u8) {
        match op {
            ShiftOp::Shl => self.enc.shl_r64_cl(d),
            ShiftOp::Shr => self.enc.shr_r64_cl(d),
            ShiftOp::Sar => self.enc.sar_r64_cl(d),
        }
    }

    /// Transfer a shift count from `count` into CL and shift `d`, preserving
    /// RCX and the destination.
    ///
    /// `shl dst, cl` reads its count from CL, so the sequence has to borrow
    /// RCX. Two aliasing cases must be handled explicitly:
    /// - `d == RCX`: the destination value must be shifted *after* RCX is
    ///   overwritten with the count, and the result moved back into RCX (a
    ///   naive save/restore would discard the result).
    /// - `d == SCRATCH2`: the usual RCX save register is the destination, so a
    ///   different save register (RAX) is used.
    fn emit_shift_by_reg(&mut self, op: ShiftOp, d: u8, count: u8) {
        // Save register for RCX: the encoder scratch R11 unless the
        // destination or the count source already occupies it.
        let save = [SCRATCH2, 0, 2, 3]
            .into_iter()
            .find(|c| *c != d && *c != count && *c != 1)
            .unwrap_or(SCRATCH2);
        self.enc.mov_r64_r64(save, 1); // save rcx
        if d == 1 {
            // The destination is RCX: shift the saved copy, then move the
            // result back into RCX.
            self.enc.mov_r64_r64(1, count);
            self.emit_shift_by_cl(op, save);
            self.enc.mov_r64_r64(1, save);
        } else {
            self.enc.mov_r64_r64(1, count);
            self.emit_shift_by_cl(op, d);
            self.enc.mov_r64_r64(1, save);
        }
    }

    /// An encoder scratch register other than `reg`. A spilled operand arrives in
    /// R10 or R11, so the constant or value that goes with it needs the other.
    fn scratch_other_than(reg: u8) -> u8 {
        if reg == SCRATCH { SCRATCH2 } else { SCRATCH }
    }

    /// An address and a scratch register that it does not use. When both are part
    /// of the address, it is first computed into one of them.
    fn address_and_scratch(&mut self, (base, offset, index): MemAddress) -> (MemAddress, u8) {
        let uses = |reg| base == reg || index.is_some_and(|(i, _)| i == reg);
        if !uses(SCRATCH) {
            ((base, offset, index), SCRATCH)
        } else if !uses(SCRATCH2) {
            ((base, offset, index), SCRATCH2)
        } else {
            self.enc.lea_r64_mem(SCRATCH, base, offset, index);
            ((SCRATCH, 0, None), SCRATCH2)
        }
    }

    /// Encode a two-operand integer operation across register, immediate,
    /// stack-slot, and memory operand forms. Returns false when the operand
    /// combination has no encoding.
    fn encode_binop(&mut self, op: BinOp, dst: &MachineOperand, src: &MachineOperand) -> bool {
        // Register destination.
        if let Some(d) = phys_reg(dst) {
            if let Some(s) = phys_reg(src) {
                self.binop_reg_reg(op, d, s);
                return true;
            }
            if let MachineOperand::Immediate(v) = src {
                if imm_fits_i32(*v) {
                    self.binop_reg_imm(op, d, *v as i32);
                } else {
                    let tmp = Self::scratch_other_than(d);
                    self.load_int_imm(tmp, *v);
                    self.binop_reg_reg(op, d, tmp);
                }
                return true;
            }
            if let Some(slot) = stack_slot(src) {
                self.enc.op_r64_mem(op.reg_mem(), d, 5, slot, None);
                return true;
            }
            if let Some((b, off, idx)) = mem_operand(src) {
                self.enc.op_r64_mem(op.reg_mem(), d, b, off, idx);
                return true;
            }
            return false;
        }

        // Stack-slot destination: load into scratch, operate, store back.
        if let Some(slot) = stack_slot(dst) {
            if let Some(s) = phys_reg(src) {
                let tmp = Self::scratch_other_than(s);
                self.enc.mov_r64_rbp_offset(tmp, slot);
                self.binop_reg_reg(op, tmp, s);
                self.enc.mov_rbp_offset_r64(slot, tmp);
                return true;
            }
            if let MachineOperand::Immediate(v) = src {
                self.enc.mov_r64_rbp_offset(SCRATCH, slot);
                if imm_fits_i32(*v) {
                    self.binop_reg_imm(op, SCRATCH, *v as i32);
                } else {
                    self.load_int_imm(SCRATCH2, *v);
                    self.binop_reg_reg(op, SCRATCH, SCRATCH2);
                }
                self.enc.mov_rbp_offset_r64(slot, SCRATCH);
                return true;
            }
            if let Some(vs) = stack_slot(src) {
                self.enc.mov_r64_rbp_offset(SCRATCH, slot);
                self.enc.mov_r64_rbp_offset(SCRATCH2, vs);
                self.binop_reg_reg(op, SCRATCH, SCRATCH2);
                self.enc.mov_rbp_offset_r64(slot, SCRATCH);
                return true;
            }
            return false;
        }

        // Memory destination (`op [mem], r64`).
        if let (Some((b, off, idx)), Some(s)) = (mem_operand(dst), phys_reg(src)) {
            self.enc.op_mem_r64(op.mem_reg(), b, off, idx, s);
            return true;
        }
        if let (Some((b, off, idx)), MachineOperand::Immediate(value)) = (mem_operand(dst), src)
            && !matches!(op, BinOp::Test)
            && let Ok(value) = i32::try_from(*value)
        {
            self.enc.op_mem_imm(op.imm_ext(), b, off, idx, value);
            return true;
        }
        false
    }

    fn load_fp_operand_into_xmm(
        &mut self,
        src: &MachineOperand,
        xmm_scratch: u8,
        is_f64: bool,
    ) -> bool {
        if let Some(s) = phys_reg(src)
            && s >= 16
        {
            let s_xmm = s - 16;
            if s_xmm != xmm_scratch {
                if is_f64 {
                    self.enc.movsd_xmm_xmm(xmm_scratch, s_xmm);
                } else {
                    self.enc.movss_xmm_xmm(xmm_scratch, s_xmm);
                }
            }
            return true;
        }
        match src {
            MachineOperand::FloatImmediate(f) if f.to_bits() == 0 => {
                self.enc.xorps_xmm_xmm(xmm_scratch, xmm_scratch);
                true
            }
            MachineOperand::FloatImmediate(f) => {
                if is_f64 {
                    self.enc.mov_r64_imm64(SCRATCH, f.to_bits() as i64);
                    self.enc.movq_xmm_r64(xmm_scratch, SCRATCH);
                } else {
                    let bits = (*f as f32).to_bits() as i32;
                    self.enc.mov_r32_imm32(SCRATCH, bits);
                    self.enc.movd_xmm_r32(xmm_scratch, SCRATCH);
                }
                true
            }
            MachineOperand::Immediate(v) => {
                self.enc.mov_r64_imm64(SCRATCH, *v);
                if is_f64 {
                    self.enc.movq_xmm_r64(xmm_scratch, SCRATCH);
                } else {
                    self.enc.movd_xmm_r32(xmm_scratch, SCRATCH);
                }
                true
            }
            MachineOperand::StackSlot(slot) => {
                if is_f64 {
                    self.enc.movsd_xmm_mem(xmm_scratch, 5, *slot, None);
                } else {
                    self.enc.movss_xmm_mem(xmm_scratch, 5, *slot, None);
                }
                true
            }
            MachineOperand::Memory { .. } => {
                if let Some((b, off, idx)) = mem_operand(src) {
                    if is_f64 {
                        self.enc.movsd_xmm_mem(xmm_scratch, b, off, idx);
                    } else {
                        self.enc.movss_xmm_mem(xmm_scratch, b, off, idx);
                    }
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }

    fn encode_move(&mut self, dst: &MachineOperand, src: &MachineOperand) -> bool {
        // Register destination.
        if let Some(d) = phys_reg(dst) {
            if d >= 16 {
                // FP register destination (XMM d-16)
                let xd = d - 16;
                if let Some(s) = phys_reg(src) {
                    if s >= 16 {
                        // XMM to XMM
                        self.enc.movaps_xmm_xmm(xd, s - 16);
                        return true;
                    } else {
                        // GPR to XMM (bit transfer)
                        self.enc.movq_xmm_r64(xd, s);
                        return true;
                    }
                }
                match src {
                    // `-0.0` has other bits.
                    MachineOperand::FloatImmediate(f) if f.to_bits() == 0 => {
                        self.enc.xorps_xmm_xmm(xd, xd);
                        return true;
                    }
                    MachineOperand::FloatImmediate(f) => {
                        self.materialize_bits(SCRATCH, f.to_bits() as i64);
                        self.enc.movq_xmm_r64(xd, SCRATCH);
                        return true;
                    }
                    MachineOperand::Immediate(v) => {
                        self.materialize_bits(SCRATCH, *v);
                        self.enc.movq_xmm_r64(xd, SCRATCH);
                        return true;
                    }
                    MachineOperand::StackSlot(slot) => {
                        self.enc.movsd_xmm_mem(xd, 5, *slot, None);
                        return true;
                    }
                    MachineOperand::Memory { .. } => {
                        if let Some((b, off, idx)) = mem_operand(src) {
                            self.enc.movsd_xmm_mem(xd, b, off, idx);
                            return true;
                        }
                    }
                    _ => {}
                }
                return false;
            }

            // GPR register destination.
            if let Some(s) = phys_reg(src) {
                if s >= 16 {
                    // XMM to GPR (bit transfer)
                    self.enc.movq_r64_xmm(d, s - 16);
                    return true;
                } else {
                    self.enc.mov_r64_r64(d, s);
                    return true;
                }
            }
            match src {
                MachineOperand::Immediate(v) => {
                    self.materialize_bits(d, *v);
                    return true;
                }
                MachineOperand::FloatImmediate(f) => {
                    // Materialize the IEEE-754 double bit pattern into the GPR.
                    self.materialize_bits(d, f.to_bits() as i64);
                    return true;
                }
                MachineOperand::StackSlot(slot) => {
                    self.enc.mov_r64_rbp_offset(d, *slot);
                    return true;
                }
                MachineOperand::Memory { .. } => {
                    if let Some((b, off, idx)) = mem_operand(src) {
                        self.enc.mov_r64_mem(d, b, off, idx);
                        return true;
                    }
                }
                _ => {}
            }
            return false;
        }

        // Stack-slot destination.
        if let Some(slot) = stack_slot(dst) {
            if let Some(s) = phys_reg(src) {
                if s >= 16 {
                    self.enc.movsd_mem_xmm(5, slot, None, s - 16);
                    return true;
                } else {
                    self.enc.mov_rbp_offset_r64(slot, s);
                    return true;
                }
            }
            match src {
                MachineOperand::Immediate(v) => {
                    match i32::try_from(*v) {
                        Ok(imm) => self.enc.mov_rbp_offset_imm32(slot, imm),
                        Err(_) => {
                            self.materialize_bits(SCRATCH, *v);
                            self.enc.mov_rbp_offset_r64(slot, SCRATCH);
                        }
                    }
                    return true;
                }
                MachineOperand::FloatImmediate(f) => {
                    self.materialize_bits(SCRATCH, f.to_bits() as i64);
                    self.enc.mov_rbp_offset_r64(slot, SCRATCH);
                    return true;
                }
                MachineOperand::StackSlot(vs) => {
                    self.enc.mov_r64_rbp_offset(SCRATCH, *vs);
                    self.enc.mov_rbp_offset_r64(slot, SCRATCH);
                    return true;
                }
                MachineOperand::Memory { .. } => {
                    if let Some((b, off, idx)) = mem_operand(src) {
                        self.enc.mov_r64_mem(SCRATCH, b, off, idx);
                        self.enc.mov_rbp_offset_r64(slot, SCRATCH);
                        return true;
                    }
                }
                _ => {}
            }
            return false;
        }

        // Memory destination.
        if let Some((b, off, idx)) = mem_operand(dst) {
            if let Some(s) = phys_reg(src) {
                if s >= 16 {
                    self.enc.movsd_mem_xmm(b, off, idx, s - 16);
                    return true;
                } else {
                    self.enc.mov_mem_r64(b, off, idx, s);
                    return true;
                }
            }
            let ((b, off, idx), tmp) = match src {
                MachineOperand::Immediate(_)
                | MachineOperand::FloatImmediate(_)
                | MachineOperand::StackSlot(_) => self.address_and_scratch((b, off, idx)),
                _ => return false,
            };
            match src {
                MachineOperand::Immediate(v) => {
                    self.materialize_bits(tmp, *v);
                    self.enc.mov_mem_r64(b, off, idx, tmp);
                    return true;
                }
                MachineOperand::FloatImmediate(f) => {
                    self.materialize_bits(tmp, f.to_bits() as i64);
                    self.enc.mov_mem_r64(b, off, idx, tmp);
                    return true;
                }
                MachineOperand::StackSlot(vs) => {
                    self.enc.mov_r64_rbp_offset(tmp, *vs);
                    self.enc.mov_mem_r64(b, off, idx, tmp);
                    return true;
                }
                _ => {}
            }
        }
        false
    }

    fn encode_mul(&mut self, dst: &MachineOperand, src: &MachineOperand) -> bool {
        if let Some(d) = phys_reg(dst) {
            // `lea` and `shl` are cheaper than `imul` but do not report overflow.
            return match src {
                MachineOperand::Register(MachineRegister::Physical(s)) => {
                    self.enc.imul_r64_r64(d, s.0);
                    true
                }
                MachineOperand::Immediate(3) if d != 4 && !self.flags_live => {
                    self.enc.lea_r64_mem(d, d, 0, Some((d, 1)));
                    true
                }
                MachineOperand::Immediate(5) if d != 4 && !self.flags_live => {
                    self.enc.lea_r64_mem(d, d, 0, Some((d, 2)));
                    true
                }
                MachineOperand::Immediate(9) if d != 4 && !self.flags_live => {
                    self.enc.lea_r64_mem(d, d, 0, Some((d, 3)));
                    true
                }
                MachineOperand::Immediate(6) if d != 4 && !self.flags_live => {
                    self.enc.lea_r64_mem(d, d, 0, Some((d, 1)));
                    self.enc.shl_r64_imm8(d, 1);
                    true
                }
                MachineOperand::Immediate(10) if d != 4 && !self.flags_live => {
                    self.enc.lea_r64_mem(d, d, 0, Some((d, 2)));
                    self.enc.shl_r64_imm8(d, 1);
                    true
                }
                MachineOperand::Immediate(v) if imm_fits_i32(*v) => {
                    self.enc.imul_r64_r64_imm32(d, d, *v as i32);
                    true
                }
                MachineOperand::Immediate(v) => {
                    let tmp = Self::scratch_other_than(d);
                    self.load_int_imm(tmp, *v);
                    self.enc.imul_r64_r64(d, tmp);
                    true
                }
                MachineOperand::StackSlot(slot) => {
                    self.enc.imul_r64_mem(d, 5, *slot, None);
                    true
                }
                MachineOperand::Memory { .. } => match mem_operand(src) {
                    Some((b, off, idx)) => {
                        self.enc.imul_r64_mem(d, b, off, idx);
                        true
                    }
                    None => false,
                },
                _ => false,
            };
        }

        // Spilled destination: load into scratch, multiply, store back.
        if let Some(slot) = stack_slot(dst) {
            let tmp = phys_reg(src).map_or(SCRATCH, Self::scratch_other_than);
            let other = Self::scratch_other_than(tmp);
            self.enc.mov_r64_rbp_offset(tmp, slot);
            let src_reg = match src {
                MachineOperand::Register(MachineRegister::Physical(s)) => s.0,
                MachineOperand::Immediate(v) => {
                    self.load_int_imm(other, *v);
                    other
                }
                MachineOperand::StackSlot(vs) => {
                    self.enc.mov_r64_rbp_offset(other, *vs);
                    other
                }
                MachineOperand::Memory { .. } => match mem_operand(src) {
                    Some((b, off, idx)) => {
                        self.enc.mov_r64_mem(other, b, off, idx);
                        other
                    }
                    None => return false,
                },
                _ => return false,
            };
            self.enc.imul_r64_r64(tmp, src_reg);
            self.enc.mov_rbp_offset_r64(slot, tmp);
            return true;
        }
        false
    }

    /// Encode DIV (quotient) or MOD (remainder). RAX/RDX are implicit
    /// operands of IDIV; both are reserved scratch registers, so clobbering
    /// them is safe.
    ///
    /// A spilled destination is computed in a scratch register and stored back.
    fn encode_divmod(
        &mut self,
        is_mod: bool,
        is_unsigned: bool,
        dst: &MachineOperand,
        src: &MachineOperand,
    ) -> bool {
        let spilled = if phys_reg(src) == Some(SCRATCH2) {
            SCRATCH
        } else {
            SCRATCH2
        };
        let (d, d_slot) = if let Some(d) = phys_reg(dst) {
            (d, None)
        } else if let Some(slot) = stack_slot(dst) {
            // Load the dividend out of the spill slot first; the result is
            // computed in a scratch register and stored back.
            self.enc.mov_r64_rbp_offset(spilled, slot);
            (spilled, Some(slot))
        } else {
            return false;
        };
        let tmp = Self::scratch_other_than(d);
        let src_reg = match src {
            MachineOperand::Register(MachineRegister::Physical(s)) => s.0,
            MachineOperand::Immediate(v) => {
                self.load_int_imm(tmp, *v);
                tmp
            }
            MachineOperand::StackSlot(slot) => {
                self.enc.mov_r64_rbp_offset(tmp, *slot);
                tmp
            }
            MachineOperand::Memory { .. } => match mem_operand(src) {
                Some((b, off, idx)) => {
                    self.enc.mov_r64_mem(tmp, b, off, idx);
                    tmp
                }
                None => return false,
            },
            _ => return false,
        };
        let mut actual_src = src_reg;
        if actual_src == 0 || actual_src == 2 {
            self.enc.mov_r64_r64(tmp, actual_src);
            actual_src = tmp;
        }
        if d != 0 {
            self.enc.mov_r64_r64(0, d); // mov rax, dst
        }
        if is_unsigned {
            self.enc.xor_r32_r32(2, 2); // xor edx, edx
            self.enc.div_r64(actual_src);
        } else {
            self.enc.cqo();
            self.enc.idiv_r64(actual_src);
        }
        // Quotient lands in RAX, remainder in RDX.
        if is_mod {
            self.enc.mov_r64_r64(d, 2); // mov dst, rdx
        } else if d != 0 {
            self.enc.mov_r64_r64(d, 0); // mov dst, rax
        }
        if let Some(slot) = d_slot {
            self.enc.mov_rbp_offset_r64(slot, d);
        }
        true
    }

    /// Encode unsigned 64x64 -> 128 high-half multiply: `dst = ((dst * src) >> 64)`.
    fn encode_umul_high(&mut self, dst: &MachineOperand, src: &MachineOperand) -> bool {
        let spilled = if phys_reg(src) == Some(SCRATCH2) {
            SCRATCH
        } else {
            SCRATCH2
        };
        let (d, d_slot) = if let Some(d) = phys_reg(dst) {
            (d, None)
        } else if let Some(slot) = stack_slot(dst) {
            self.enc.mov_r64_rbp_offset(spilled, slot);
            (spilled, Some(slot))
        } else {
            return false;
        };
        let tmp = Self::scratch_other_than(d);
        let src_reg = match src {
            MachineOperand::Register(MachineRegister::Physical(s)) => s.0,
            MachineOperand::Immediate(v) => {
                self.load_int_imm(tmp, *v);
                tmp
            }
            MachineOperand::StackSlot(slot) => {
                self.enc.mov_r64_rbp_offset(tmp, *slot);
                tmp
            }
            MachineOperand::Memory { .. } => match mem_operand(src) {
                Some((b, off, idx)) => {
                    self.enc.mov_r64_mem(tmp, b, off, idx);
                    tmp
                }
                None => return false,
            },
            _ => return false,
        };
        let mut actual_src = src_reg;
        if actual_src == 0 || actual_src == 2 {
            self.enc.mov_r64_r64(tmp, actual_src);
            actual_src = tmp;
        }
        if d != 0 {
            self.enc.mov_r64_r64(0, d);
        }
        self.enc.mul_r64(actual_src);
        if d != 2 {
            self.enc.mov_r64_r64(d, 2);
        }
        if let Some(slot) = d_slot {
            self.enc.mov_rbp_offset_r64(slot, d);
        }
        true
    }

    /// Encode 64-bit add-with-carry (`adc`) or subtract-with-borrow (`sbb`).
    fn encode_carry_op(
        &mut self,
        is_sub: bool,
        dst: &MachineOperand,
        src: &MachineOperand,
    ) -> bool {
        let d = phys_reg(dst).or(phys_reg(src)).unwrap_or(SCRATCH2);
        let tmp = Self::scratch_other_than(d);
        let src_reg = match src {
            MachineOperand::Register(MachineRegister::Physical(s)) => s.0,
            MachineOperand::Immediate(v) => {
                self.load_int_imm(tmp, *v);
                tmp
            }
            MachineOperand::StackSlot(slot) => {
                self.enc.mov_r64_rbp_offset(tmp, *slot);
                tmp
            }
            _ => return false,
        };
        if let Some(d) = phys_reg(dst) {
            if is_sub {
                self.enc.sbb_r64_r64(d, src_reg);
            } else {
                self.enc.adc_r64_r64(d, src_reg);
            }
            true
        } else if let Some(slot) = stack_slot(dst) {
            let value = Self::scratch_other_than(src_reg);
            self.enc.mov_r64_rbp_offset(value, slot);
            if is_sub {
                self.enc.sbb_r64_r64(value, src_reg);
            } else {
                self.enc.adc_r64_r64(value, src_reg);
            }
            self.enc.mov_rbp_offset_r64(slot, value);
            true
        } else {
            false
        }
    }

    /// Encode conditional register move (`CMOVcc`), preserving CPU flags.
    fn encode_cmov(
        &mut self,
        cc: ConditionCode,
        dst: &MachineOperand,
        src: &MachineOperand,
    ) -> bool {
        let d = phys_reg(dst).or(phys_reg(src)).unwrap_or(SCRATCH2);
        let tmp = Self::scratch_other_than(d);
        let src_reg = match src {
            MachineOperand::Register(MachineRegister::Physical(s)) => s.0,
            MachineOperand::Immediate(v) => {
                self.load_int_imm(tmp, *v);
                tmp
            }
            MachineOperand::StackSlot(slot) => {
                self.enc.mov_r64_rbp_offset(tmp, *slot);
                tmp
            }
            _ => return false,
        };
        if let Some(d) = phys_reg(dst) {
            self.enc.cmovcc_r64_r64(cc, d, src_reg);
            true
        } else if let Some(slot) = stack_slot(dst) {
            let value = Self::scratch_other_than(src_reg);
            self.enc.mov_r64_rbp_offset(value, slot);
            self.enc.cmovcc_r64_r64(cc, value, src_reg);
            self.enc.mov_rbp_offset_r64(slot, value);
            true
        } else {
            false
        }
    }

    /// Encode a scalar FP binary operation (`addsd`/`addss`/...).
    ///
    /// A spilled destination is computed in FP_SCRATCH and stored back; the
    /// source then uses the *other* FP scratch register so it cannot clobber
    /// the destination.
    fn encode_fp_binop(
        &mut self,
        op: FpOp,
        dst: &MachineOperand,
        src: &MachineOperand,
        size: u8,
    ) -> bool {
        let is_f64 = size == 8;
        let (d_xmm, d_slot) = if let Some(d) = phys_reg(dst) {
            if d >= 16 {
                (d - 16, None)
            } else {
                return false;
            }
        } else if let Some(slot) = stack_slot(dst) {
            if is_f64 {
                self.enc.movsd_xmm_mem(FP_SCRATCH, 5, slot, None);
            } else {
                self.enc.movss_xmm_mem(FP_SCRATCH, 5, slot, None);
            }
            (FP_SCRATCH, Some(slot))
        } else {
            return false;
        };

        let src_scratch = if d_xmm == FP_SCRATCH {
            FP_SCRATCH2
        } else {
            FP_SCRATCH
        };
        let in_memory = match src {
            MachineOperand::StackSlot(slot) => Some((5, *slot, None)),
            _ => mem_operand(src),
        };
        if let Some((base, offset, index)) = in_memory {
            let emit = match (op, is_f64) {
                (FpOp::Add, true) => X86_64Encoder::addsd_xmm_mem,
                (FpOp::Sub, true) => X86_64Encoder::subsd_xmm_mem,
                (FpOp::Mul, true) => X86_64Encoder::mulsd_xmm_mem,
                (FpOp::Div, true) => X86_64Encoder::divsd_xmm_mem,
                (FpOp::Add, false) => X86_64Encoder::addss_xmm_mem,
                (FpOp::Sub, false) => X86_64Encoder::subss_xmm_mem,
                (FpOp::Mul, false) => X86_64Encoder::mulss_xmm_mem,
                (FpOp::Div, false) => X86_64Encoder::divss_xmm_mem,
            };
            emit(&mut self.enc, d_xmm, base, offset, index);
            match d_slot {
                Some(slot) if is_f64 => self.enc.movsd_mem_xmm(5, slot, None, d_xmm),
                Some(slot) => self.enc.movss_mem_xmm(5, slot, None, d_xmm),
                None => {}
            }
            return true;
        }
        let s_xmm = if let Some(s) = phys_reg(src) {
            if s >= 16 {
                s - 16
            } else {
                return false;
            }
        } else {
            if !self.load_fp_operand_into_xmm(src, src_scratch, is_f64) {
                return false;
            }
            src_scratch
        };

        if is_f64 {
            match op {
                FpOp::Add => self.enc.addsd_xmm_xmm(d_xmm, s_xmm),
                FpOp::Sub => self.enc.subsd_xmm_xmm(d_xmm, s_xmm),
                FpOp::Mul => self.enc.mulsd_xmm_xmm(d_xmm, s_xmm),
                FpOp::Div => self.enc.divsd_xmm_xmm(d_xmm, s_xmm),
            }
            if let Some(slot) = d_slot {
                self.enc.movsd_mem_xmm(5, slot, None, d_xmm);
            }
        } else {
            match op {
                FpOp::Add => self.enc.addss_xmm_xmm(d_xmm, s_xmm),
                FpOp::Sub => self.enc.subss_xmm_xmm(d_xmm, s_xmm),
                FpOp::Mul => self.enc.mulss_xmm_xmm(d_xmm, s_xmm),
                FpOp::Div => self.enc.divss_xmm_xmm(d_xmm, s_xmm),
            }
            if let Some(slot) = d_slot {
                self.enc.movss_mem_xmm(5, slot, None, d_xmm);
            }
        }
        true
    }

    /// Emit an unsigned 64-bit integer to scalar float conversion.
    ///
    /// `cvtsi2sd`/`cvtsi2ss` interpret their source as signed, so values with
    /// the top bit set are converted by the standard trick: the value is
    /// halved (arithmetic shift), rounded up with its low bit, converted, and
    /// the result doubled - `f = (x>>1) + (x>>1) + (x&1)`.
    ///
    /// The source is copied into the scratch registers first, so a source that
    /// already lives in a scratch register (spilled or immediate operand) is
    /// not destroyed.
    fn encode_unsigned_int_to_float(&mut self, dst_xmm: u8, src_gpr: u8, is_f64: bool) {
        self.enc.test_r64_r64(src_gpr, src_gpr);
        let jns_instr_offset = self.enc.len();
        self.enc.jcc_rel32(ConditionCode::GreaterOrEqual, 0);
        let jns_disp_offset = self.enc.len() - 4;

        self.enc.mov_r64_r64(SCRATCH, src_gpr);
        self.enc.mov_r64_r64(SCRATCH2, SCRATCH);
        self.enc.shr_r64_imm8(SCRATCH, 1);
        self.enc.op_r64_imm8(4, SCRATCH2, 1); // and scratch2, 1
        self.enc.or_r64_r64(SCRATCH, SCRATCH2);
        if is_f64 {
            self.enc.cvtsi2sd_xmm_r64(dst_xmm, SCRATCH);
            self.enc.addsd_xmm_xmm(dst_xmm, dst_xmm);
        } else {
            self.enc.cvtsi2ss_xmm_r64(dst_xmm, SCRATCH);
            self.enc.addss_xmm_xmm(dst_xmm, dst_xmm);
        }

        let jmp_instr_offset = self.enc.len();
        self.enc.jmp_rel32(0);
        let jmp_disp_offset = self.enc.len() - 4;

        let pos_offset = self.enc.len();
        if is_f64 {
            self.enc.cvtsi2sd_xmm_r64(dst_xmm, src_gpr);
        } else {
            self.enc.cvtsi2ss_xmm_r64(dst_xmm, src_gpr);
        }

        let end_offset = self.enc.len();

        let jns_disp = (pos_offset as i64 - (jns_instr_offset as i64 + 6)) as i32;
        self.enc.buffer[jns_disp_offset..jns_disp_offset + 4]
            .copy_from_slice(&jns_disp.to_le_bytes());

        let jmp_disp = (end_offset as i64 - (jmp_instr_offset as i64 + 5)) as i32;
        self.enc.buffer[jmp_disp_offset..jmp_disp_offset + 4]
            .copy_from_slice(&jmp_disp.to_le_bytes());
    }

    /// Encode a shift. The hardware count operand is either an imm8 (masked
    /// to 6 bits for 64-bit shifts) or the CL register.
    ///
    /// A spilled destination is shifted in SCRATCH and stored back.
    fn encode_shift(&mut self, op: ShiftOp, dst: &MachineOperand, src: &MachineOperand) -> bool {
        let (d, d_slot) = if let Some(d) = phys_reg(dst) {
            (d, None)
        } else if let Some(slot) = stack_slot(dst) {
            self.enc.mov_r64_rbp_offset(SCRATCH, slot);
            (SCRATCH, Some(slot))
        } else {
            return false;
        };
        let encoded = match src {
            MachineOperand::Immediate(v) => {
                let count = (*v as u64 & 63) as u8;
                match op {
                    ShiftOp::Shl => self.enc.shl_r64_imm8(d, count),
                    ShiftOp::Shr => self.enc.shr_r64_imm8(d, count),
                    ShiftOp::Sar => self.enc.sar_r64_imm8(d, count),
                }
                true
            }
            MachineOperand::Register(MachineRegister::Physical(s)) if s.0 == 1 => {
                // CL already holds the count.
                self.emit_shift_by_cl(op, d);
                true
            }
            MachineOperand::Register(MachineRegister::Physical(s)) => {
                // Shift counts live in CL only: transfer the value while
                // preserving RCX (and the destination, which may itself be
                // RCX). MOV does not touch flags, so a preceding Compare stays
                // valid.
                self.emit_shift_by_reg(op, d, s.0);
                true
            }
            MachineOperand::StackSlot(slot) => {
                // Load the count into a scratch first so RCX can be saved and
                // the destination is not disturbed by the count load.
                self.enc.mov_r64_rbp_offset(SCRATCH2, *slot);
                self.emit_shift_by_reg(op, d, SCRATCH2);
                true
            }
            _ => false,
        };
        if encoded && let Some(slot) = d_slot {
            self.enc.mov_rbp_offset_r64(slot, SCRATCH);
        }
        encoded
    }

    fn encode_unary(&mut self, op: UnOp, dst: &MachineOperand) -> bool {
        if let Some(d) = phys_reg(dst) {
            match op {
                UnOp::Neg => self.enc.neg_r64(d),
                UnOp::Not => self.enc.not_r64(d),
            }
            return true;
        }
        if let Some(slot) = stack_slot(dst) {
            self.enc.mov_r64_rbp_offset(SCRATCH, slot);
            match op {
                UnOp::Neg => self.enc.neg_r64(SCRATCH),
                UnOp::Not => self.enc.not_r64(SCRATCH),
            }
            self.enc.mov_rbp_offset_r64(slot, SCRATCH);
            return true;
        }
        false
    }

    fn encode_setcc(&mut self, cc: ConditionCode, dst: &MachineOperand) -> bool {
        if let Some(d) = phys_reg(dst) {
            self.enc.setcc_r8(cc, d);
            // SETcc writes only the low byte: zero-extend so the full register
            // holds a well-defined 0/1 value.
            self.enc.movzx_r64_r8(d, d);
            return true;
        }
        if let Some(slot) = stack_slot(dst) {
            self.enc.setcc_r8(cc, SCRATCH);
            self.enc.movzx_r64_r8(SCRATCH, SCRATCH);
            self.enc.mov_rbp_offset_r64(slot, SCRATCH);
            return true;
        }
        false
    }

    fn load_mem(&mut self, dst: u8, base: u8, offset: i32, index: Option<(u8, u8)>, size: u8) {
        // XMM destinations are used by the spill rewriter for spilled floats.
        if dst >= 16 {
            if size == 4 {
                self.enc.movss_xmm_mem(dst - 16, base, offset, index);
            } else if size == 16 {
                self.enc.movups_xmm_mem(dst - 16, base, offset, index);
            } else if size == 32 {
                self.enc.vmovdqu_ymm_mem(dst - 16, base, offset, index);
            } else {
                self.enc.movsd_xmm_mem(dst - 16, base, offset, index);
            }
            return;
        }
        match size {
            1 => self.enc.movzx_r64_mem8(dst, base, offset, index),
            2 => self.enc.movzx_r64_mem16(dst, base, offset, index),
            4 => self.enc.mov_r32_mem(dst, base, offset, index),
            _ => self.enc.mov_r64_mem(dst, base, offset, index),
        }
    }

    fn store_mem(&mut self, base: u8, offset: i32, index: Option<(u8, u8)>, src: u8, size: u8) {
        // XMM sources are used by the spill rewriter for spilled floats.
        if src >= 16 {
            if size == 4 {
                self.enc.movss_mem_xmm(base, offset, index, src - 16);
            } else if size == 16 {
                self.enc.movups_mem_xmm(base, offset, index, src - 16);
            } else if size == 32 {
                self.enc.vmovdqu_mem_ymm(base, offset, index, src - 16);
            } else {
                self.enc.movsd_mem_xmm(base, offset, index, src - 16);
            }
            return;
        }
        match size {
            1 => self.enc.mov_mem_r8(base, offset, index, src),
            2 => self.enc.mov_mem_r16(base, offset, index, src),
            4 => self.enc.mov_mem_r32(base, offset, index, src),
            _ => self.enc.mov_mem_r64(base, offset, index, src),
        }
    }

    /// Load a value from a stack slot or memory operand. `dst` may be a
    /// register or a stack slot.
    fn encode_load(&mut self, dst: &MachineOperand, src: &MachineOperand, size: u8) -> bool {
        let (target_reg, target_slot): (u8, Option<i32>) = if let Some(d) = phys_reg(dst) {
            (d, None)
        } else if let Some(s) = stack_slot(dst) {
            (SCRATCH, Some(s))
        } else {
            return false;
        };

        if (target_reg >= 16 && !matches!(size, 4 | 8 | 16))
            || (target_reg < 16 && !matches!(size, 1 | 2 | 4 | 8))
        {
            return false;
        }
        if let Some(slot) = stack_slot(src) {
            self.load_mem(target_reg, 5, slot, None, size);
        } else if let Some((b, off, idx)) = mem_operand(src) {
            self.load_mem(target_reg, b, off, idx, size);
        } else {
            return false;
        }

        if let Some(slot) = target_slot {
            self.enc.mov_rbp_offset_r64(slot, SCRATCH);
        }
        true
    }

    /// Store a value into a stack slot or memory operand. `dst` is the
    /// destination address, `src` the value.
    fn encode_store(&mut self, dst: &MachineOperand, src: &MachineOperand, size: u8) -> bool {
        let (base, off, idx): (u8, i32, Option<(u8, u8)>) = if let Some(s) = stack_slot(dst) {
            (5, s, None)
        } else if let Some((b, o, i)) = mem_operand(dst) {
            (b, o, i)
        } else {
            return false;
        };
        if size == 8
            && let MachineOperand::Immediate(value) = src
            && let Ok(value) = i32::try_from(*value)
        {
            self.enc.mov_mem_imm32(base, off, idx, value);
            return true;
        }

        let ((base, off, idx), tmp) = if phys_reg(src).is_some() {
            ((base, off, idx), SCRATCH)
        } else {
            self.address_and_scratch((base, off, idx))
        };
        let value_reg: u8 = if let Some(s) = phys_reg(src) {
            s
        } else if let MachineOperand::Immediate(v) = src {
            self.load_int_imm(tmp, *v);
            tmp
        } else if let Some(vs) = stack_slot(src) {
            self.enc.mov_r64_rbp_offset(tmp, vs);
            tmp
        } else if let Some((b2, o2, i2)) = mem_operand(src) {
            self.enc.mov_r64_mem(tmp, b2, o2, i2);
            tmp
        } else {
            return false;
        };

        if (value_reg >= 16 && !matches!(size, 4 | 8 | 16))
            || (value_reg < 16 && !matches!(size, 1 | 2 | 4 | 8))
        {
            return false;
        }
        self.store_mem(base, off, idx, value_reg, size);
        true
    }

    fn encode_push(&mut self, src: &MachineOperand) -> bool {
        match src {
            MachineOperand::Register(MachineRegister::Physical(r)) => {
                self.enc.push_reg64(r.0);
                true
            }
            MachineOperand::StackSlot(slot) => {
                self.enc.push_mem(5, *slot, None);
                true
            }
            MachineOperand::Immediate(v) if imm_fits_i32(*v) => {
                self.enc.push_imm32(*v as i32);
                true
            }
            MachineOperand::Immediate(v) => {
                self.load_int_imm(SCRATCH, *v);
                self.enc.push_reg64(SCRATCH);
                true
            }
            MachineOperand::Memory { .. } => match mem_operand(src) {
                Some((b, off, idx)) => {
                    self.enc.mov_r64_mem(SCRATCH, b, off, idx);
                    self.enc.push_reg64(SCRATCH);
                    true
                }
                None => false,
            },
            _ => false,
        }
    }

    fn encode_pop(&mut self, dst: &MachineOperand) -> bool {
        match dst {
            MachineOperand::Register(MachineRegister::Physical(r)) => {
                self.enc.pop_reg64(r.0);
                true
            }
            MachineOperand::StackSlot(slot) => {
                self.enc.pop_mem(5, *slot, None);
                true
            }
            _ => false,
        }
    }

    fn encode_instruction(
        &mut self,
        inst: &MachineInstruction,
        func_name: &str,
        abi: &str,
    ) -> Result<(), CodegenError> {
        match inst {
            MachineInstruction::Nop => self.enc.nop(),
            MachineInstruction::Return => {
                self.emit_epilogue();
                self.saw_return = true;
            }
            MachineInstruction::Move { dst, src } => {
                if let (
                    MachineOperand::Register(MachineRegister::Physical(d)),
                    MachineOperand::Symbol(name),
                ) = (dst, src)
                {
                    if self.image_format == ObjectFormat::MachO {
                        // Materialize a symbol address as `lea reg, [rip+disp32]`.
                        // The displacement is final at link time, so the image
                        // needs no dynamic fixup — which is the only option on
                        // Mach-O, where dyld rebases only `__DATA`/`__DATA_CONST`
                        // and `__TEXT` is mapped `r-x` with `maxprot r-x`. A
                        // `movabs` here would put the pointer in code and fail
                        // the link with LNK009.
                        self.enc.lea_r64_rip_rel(d.0, 0);
                        let disp_offset = self.enc.len() - 4;
                        self.relocations.push(AdobRelocation::new(
                            disp_offset as u64,
                            0,
                            name.clone(),
                            RelocationKind::PcRelative32,
                            -4,
                        ));
                    } else {
                        // Materialize a symbol address: mov reg, imm64 + ABS64
                        // relocation patched by the linker. PE and ELF carry
                        // their own record of an absolute address (a base
                        // relocation, or a non-PIE image), so the wide
                        // displacement-free form is correct there.
                        self.enc.mov_r64_imm64(d.0, 0);
                        let imm_offset = self.enc.len() - 8;
                        self.relocations.push(AdobRelocation::new(
                            imm_offset as u64,
                            0,
                            name.clone(),
                            RelocationKind::Absolute64,
                            0,
                        ));
                    }
                } else if !self.encode_move(dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Add { dst, src } => {
                if !self.encode_binop(BinOp::Add, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Sub { dst, src } => {
                if !self.encode_binop(BinOp::Sub, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::AddWithCarry { dst, src } => {
                if !self.encode_carry_op(false, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::SubWithBorrow { dst, src } => {
                if !self.encode_carry_op(true, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::CompareWithBorrow { .. } => {
                return Err(self.unsupported(inst, func_name, abi));
            }
            MachineInstruction::And { dst, src } => {
                if !self.encode_binop(BinOp::And, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Or { dst, src } => {
                if !self.encode_binop(BinOp::Or, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Xor { dst, src } => {
                if !self.encode_binop(BinOp::Xor, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Compare { lhs, rhs } => {
                if !self.encode_binop(BinOp::Cmp, lhs, rhs) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Test { lhs, rhs } => {
                if !self.encode_binop(BinOp::Test, lhs, rhs) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Mul { dst, src } => {
                if !self.encode_mul(dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::UMulHigh { dst, src } => {
                if !self.encode_umul_high(dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::CMov { dst, src, cc } => {
                if !self.encode_cmov(*cc, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Div { dst, src } => {
                if !self.encode_divmod(false, false, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::UDiv { dst, src } => {
                if !self.encode_divmod(false, true, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Mod { dst, src } => {
                if !self.encode_divmod(true, false, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::UMod { dst, src } => {
                if !self.encode_divmod(true, true, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Shl { dst, src } => {
                if !self.encode_shift(ShiftOp::Shl, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Shr { dst, src } => {
                if !self.encode_shift(ShiftOp::Shr, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Sar { dst, src } => {
                if !self.encode_shift(ShiftOp::Sar, dst, src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Neg { dst } => {
                if !self.encode_unary(UnOp::Neg, dst) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Not { dst } => {
                if !self.encode_unary(UnOp::Not, dst) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::SetCc { dst, cc } => {
                if !self.encode_setcc(*cc, dst) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Branch { target } => {
                let disp_offset = self.enc.len() + 1;
                self.enc.jmp_rel32(0);
                self.branch_fixups.push(BranchFixup {
                    disp_offset,
                    next_offset: self.enc.len(),
                    target: target.clone(),
                });
            }
            MachineInstruction::BranchCc { cc, target } => {
                let disp_offset = self.enc.len() + 2; // 0F 8x <rel32>
                self.enc.jcc_rel32(*cc, 0);
                self.branch_fixups.push(BranchFixup {
                    disp_offset,
                    next_offset: self.enc.len(),
                    target: target.clone(),
                });
            }
            MachineInstruction::Call { target, .. } => match target {
                MachineOperand::Register(MachineRegister::Physical(r)) => {
                    self.enc.call_r64(r.0);
                }
                MachineOperand::Symbol(name) => {
                    // call rel32 + PC32 relocation: the linker patches the
                    // displacement to the resolved symbol (or import thunk).
                    let disp_offset = self.enc.len() + 1;
                    self.enc.call_rel32(0);
                    self.relocations.push(AdobRelocation::new(
                        disp_offset as u64,
                        0,
                        name.clone(),
                        RelocationKind::PcRelative32,
                        -4,
                    ));
                }
                MachineOperand::Label(name) => {
                    // Direct call to a block label within this function.
                    let disp_offset = self.enc.len() + 1;
                    self.enc.call_rel32(0);
                    self.branch_fixups.push(BranchFixup {
                        disp_offset,
                        next_offset: self.enc.len(),
                        target: name.clone(),
                    });
                }
                MachineOperand::StackSlot(slot) => {
                    self.enc.mov_r64_rbp_offset(11, *slot);
                    self.enc.call_r64(11);
                }
                MachineOperand::Memory { .. } => {
                    if let Some((b, off, idx)) = mem_operand(target) {
                        self.enc.mov_r64_mem(11, b, off, idx);
                        self.enc.call_r64(11);
                    } else {
                        return Err(self.unsupported(inst, func_name, abi));
                    }
                }
                MachineOperand::Register(MachineRegister::Virtual(v)) => {
                    return Err(CodegenError::new(
                        "x86_64",
                        format!(
                            "call target is virtual register v{} that escaped register allocation",
                            v.0
                        ),
                    )
                    .with_arch("x86_64")
                    .with_abi(abi)
                    .with_function(func_name)
                    .with_instruction("Call")
                    .with_suggestion(
                        "Run the register allocator (lower_module) before code generation",
                    ));
                }
                _ => return Err(self.unsupported(inst, func_name, abi)),
            },
            MachineInstruction::Push { src } => {
                if !self.encode_push(src) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Pop { dst } => {
                if !self.encode_pop(dst) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Load { dst, src, size } => {
                if !self.encode_load(dst, src, *size) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Store { dst, src, size } => {
                if !self.encode_store(dst, src, *size) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::Barrier => self.enc.mfence(),
            MachineInstruction::FAdd { dst, src, size } => {
                if !self.encode_fp_binop(FpOp::Add, dst, src, *size) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::FSub { dst, src, size } => {
                if !self.encode_fp_binop(FpOp::Sub, dst, src, *size) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::FMul { dst, src, size } => {
                if !self.encode_fp_binop(FpOp::Mul, dst, src, *size) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::FDiv { dst, src, size } => {
                if !self.encode_fp_binop(FpOp::Div, dst, src, *size) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::FNeg { dst, size } => {
                let is_f64 = *size == 8;
                let (d_xmm, d_slot) = if let Some(d) = phys_reg(dst) {
                    if d >= 16 {
                        (d - 16, None)
                    } else {
                        return Err(self.unsupported(inst, func_name, abi));
                    }
                } else if let Some(slot) = stack_slot(dst) {
                    if is_f64 {
                        self.enc.movsd_xmm_mem(FP_SCRATCH, 5, slot, None);
                    } else {
                        self.enc.movss_xmm_mem(FP_SCRATCH, 5, slot, None);
                    }
                    (FP_SCRATCH, Some(slot))
                } else {
                    return Err(self.unsupported(inst, func_name, abi));
                };
                // The sign-bit mask must not overwrite the value being negated
                // (which lives in FP_SCRATCH when the destination is spilled).
                let mask_xmm = if d_xmm == FP_SCRATCH {
                    FP_SCRATCH2
                } else {
                    FP_SCRATCH
                };
                if is_f64 {
                    self.enc.mov_r64_imm64(
                        SCRATCH,
                        i64::from_ne_bytes(0x8000_0000_0000_0000u64.to_ne_bytes()),
                    );
                    self.enc.movq_xmm_r64(mask_xmm, SCRATCH);
                    self.enc.xorpd_xmm_xmm(d_xmm, mask_xmm);
                    if let Some(slot) = d_slot {
                        self.enc.movsd_mem_xmm(5, slot, None, d_xmm);
                    }
                } else {
                    self.enc.mov_r32_imm32(SCRATCH, 0x8000_0000u32 as i32);
                    self.enc.movd_xmm_r32(mask_xmm, SCRATCH);
                    self.enc.xorps_xmm_xmm(d_xmm, mask_xmm);
                    if let Some(slot) = d_slot {
                        self.enc.movss_mem_xmm(5, slot, None, d_xmm);
                    }
                }
            }
            MachineInstruction::FCmp { lhs, rhs, size } => {
                let is_f64 = *size == 8;
                let l_xmm = if let Some(l) = phys_reg(lhs) {
                    if l >= 16 {
                        l - 16
                    } else {
                        return Err(self.unsupported(inst, func_name, abi));
                    }
                } else if let Some(slot) = stack_slot(lhs) {
                    if is_f64 {
                        self.enc.movsd_xmm_mem(FP_SCRATCH, 5, slot, None);
                    } else {
                        self.enc.movss_xmm_mem(FP_SCRATCH, 5, slot, None);
                    }
                    FP_SCRATCH
                } else {
                    return Err(self.unsupported(inst, func_name, abi));
                };
                let r_xmm = if let Some(r) = phys_reg(rhs) {
                    if r >= 16 {
                        r - 16
                    } else {
                        return Err(self.unsupported(inst, func_name, abi));
                    }
                } else {
                    // Load the right-hand side into a scratch that is not the
                    // register already holding the left-hand side.
                    let rhs_scratch = if l_xmm == FP_SCRATCH {
                        FP_SCRATCH2
                    } else {
                        FP_SCRATCH
                    };
                    if !self.load_fp_operand_into_xmm(rhs, rhs_scratch, is_f64) {
                        return Err(self.unsupported(inst, func_name, abi));
                    }
                    rhs_scratch
                };
                if is_f64 {
                    self.enc.ucomisd_xmm_xmm(l_xmm, r_xmm);
                } else {
                    self.enc.ucomiss_xmm_xmm(l_xmm, r_xmm);
                }
            }
            MachineInstruction::FCvtIntToFloat {
                dst,
                src,
                is_f64,
                is_signed,
            } => {
                let (d_xmm, d_slot) = if let Some(d) = phys_reg(dst) {
                    if d >= 16 {
                        (d - 16, None)
                    } else {
                        return Err(self.unsupported(inst, func_name, abi));
                    }
                } else if let Some(slot) = stack_slot(dst) {
                    (FP_SCRATCH, Some(slot))
                } else {
                    return Err(self.unsupported(inst, func_name, abi));
                };
                let s_gpr = if let Some(s) = phys_reg(src) {
                    if s < 16 {
                        s
                    } else {
                        return Err(self.unsupported(inst, func_name, abi));
                    }
                } else if let Some(slot) = stack_slot(src) {
                    self.enc.mov_r64_rbp_offset(SCRATCH, slot);
                    SCRATCH
                } else if let MachineOperand::Immediate(v) = src {
                    self.enc.mov_r64_imm64(SCRATCH, *v);
                    SCRATCH
                } else {
                    return Err(self.unsupported(inst, func_name, abi));
                };

                // The conversion keeps the upper half of the register, so it
                // would wait for whatever wrote that last.
                self.enc.xorps_xmm_xmm(d_xmm, d_xmm);
                if *is_signed {
                    if *is_f64 {
                        self.enc.cvtsi2sd_xmm_r64(d_xmm, s_gpr);
                        if let Some(slot) = d_slot {
                            self.enc.movsd_mem_xmm(5, slot, None, d_xmm);
                        }
                    } else {
                        self.enc.cvtsi2ss_xmm_r64(d_xmm, s_gpr);
                        if let Some(slot) = d_slot {
                            self.enc.movss_mem_xmm(5, slot, None, d_xmm);
                        }
                    }
                } else {
                    self.encode_unsigned_int_to_float(d_xmm, s_gpr, *is_f64);
                    if let Some(slot) = d_slot {
                        if *is_f64 {
                            self.enc.movsd_mem_xmm(5, slot, None, d_xmm);
                        } else {
                            self.enc.movss_mem_xmm(5, slot, None, d_xmm);
                        }
                    }
                }
            }
            MachineInstruction::FCvtFloatToInt {
                dst,
                src,
                is_f64,
                is_signed,
            } => {
                let d_gpr = if let Some(d) = phys_reg(dst) {
                    if d < 16 {
                        d
                    } else {
                        return Err(self.unsupported(inst, func_name, abi));
                    }
                } else if let Some(_slot) = stack_slot(dst) {
                    SCRATCH
                } else {
                    return Err(self.unsupported(inst, func_name, abi));
                };
                let s_xmm = if let Some(s) = phys_reg(src) {
                    if s >= 16 {
                        s - 16
                    } else {
                        return Err(self.unsupported(inst, func_name, abi));
                    }
                } else if let Some(slot) = stack_slot(src) {
                    if *is_f64 {
                        self.enc.movsd_xmm_mem(FP_SCRATCH, 5, slot, None);
                    } else {
                        self.enc.movss_xmm_mem(FP_SCRATCH, 5, slot, None);
                    }
                    FP_SCRATCH
                } else {
                    return Err(self.unsupported(inst, func_name, abi));
                };

                if *is_signed {
                    if *is_f64 {
                        self.enc.cvttsd2si_r64_xmm(d_gpr, s_xmm);
                    } else {
                        self.enc.cvttss2si_r64_xmm(d_gpr, s_xmm);
                    }
                } else if *is_f64 {
                    // 2^63 as an f64: values at or above it must be biased by
                    // subtracting 2^63 before a signed conversion and adding
                    // 2^63 (the sign bit) back afterwards.
                    //
                    // Two XMM scratch registers are needed (the magic constant
                    // and the biased value); the source must never be the
                    // register holding the magic constant.
                    let magic_xmm = if s_xmm == FP_SCRATCH {
                        FP_SCRATCH2
                    } else {
                        FP_SCRATCH
                    };
                    let temp_xmm = if magic_xmm == FP_SCRATCH {
                        FP_SCRATCH2
                    } else {
                        FP_SCRATCH
                    };

                    self.enc.mov_r64_imm64(SCRATCH, 0x43E0_0000_0000_0000i64);
                    self.enc.movq_xmm_r64(magic_xmm, SCRATCH);

                    self.enc.ucomisd_xmm_xmm(s_xmm, magic_xmm);

                    let jge_instr_offset = self.enc.len();
                    self.enc.jcc_rel32(ConditionCode::AboveOrEqual, 0);
                    let jge_disp_offset = self.enc.len() - 4;

                    self.enc.cvttsd2si_r64_xmm(d_gpr, s_xmm);

                    let jmp_instr_offset = self.enc.len();
                    self.enc.jmp_rel32(0);
                    let jmp_disp_offset = self.enc.len() - 4;

                    let ge_offset = self.enc.len();
                    self.enc.movsd_xmm_xmm(temp_xmm, s_xmm);
                    self.enc.subsd_xmm_xmm(temp_xmm, magic_xmm);
                    self.enc.cvttsd2si_r64_xmm(d_gpr, temp_xmm);
                    // The biased result needs the sign bit added; the constant
                    // must not land in the destination register itself.
                    let add_temp = if d_gpr != SCRATCH { SCRATCH } else { SCRATCH2 };
                    self.enc.mov_r64_imm64(
                        add_temp,
                        i64::from_ne_bytes(0x8000_0000_0000_0000u64.to_ne_bytes()),
                    );
                    self.enc.add_r64_r64(d_gpr, add_temp);

                    let end_offset = self.enc.len();

                    let jge_disp = (ge_offset as i64 - (jge_instr_offset as i64 + 6)) as i32;
                    self.enc.buffer[jge_disp_offset..jge_disp_offset + 4]
                        .copy_from_slice(&jge_disp.to_le_bytes());

                    let jmp_disp = (end_offset as i64 - (jmp_instr_offset as i64 + 5)) as i32;
                    self.enc.buffer[jmp_disp_offset..jmp_disp_offset + 4]
                        .copy_from_slice(&jmp_disp.to_le_bytes());
                } else {
                    // No SSE2 instruction converts an unsigned 64-bit integer
                    // to a float32 directly; treat the value as signed like the
                    // scalar path above (CVTTSS2SI is signed).
                    self.enc.cvttss2si_r64_xmm(d_gpr, s_xmm);
                }

                if let Some(slot) = stack_slot(dst) {
                    self.enc.mov_rbp_offset_r64(slot, d_gpr);
                }
            }
            MachineInstruction::FCvtFloatToFloat { dst, src, to_f64 } => {
                let (d_xmm, d_slot) = if let Some(d) = phys_reg(dst) {
                    if d >= 16 {
                        (d - 16, None)
                    } else {
                        return Err(self.unsupported(inst, func_name, abi));
                    }
                } else if let Some(slot) = stack_slot(dst) {
                    (FP_SCRATCH, Some(slot))
                } else {
                    return Err(self.unsupported(inst, func_name, abi));
                };
                let src_scratch = if d_xmm == FP_SCRATCH {
                    FP_SCRATCH2
                } else {
                    FP_SCRATCH
                };
                let s_xmm = if let Some(s) = phys_reg(src) {
                    if s >= 16 {
                        s - 16
                    } else {
                        return Err(self.unsupported(inst, func_name, abi));
                    }
                } else if let Some(slot) = stack_slot(src) {
                    if *to_f64 {
                        self.enc.movss_xmm_mem(src_scratch, 5, slot, None);
                    } else {
                        self.enc.movsd_xmm_mem(src_scratch, 5, slot, None);
                    }
                    src_scratch
                } else {
                    return Err(self.unsupported(inst, func_name, abi));
                };
                if *to_f64 {
                    self.enc.cvtss2sd_xmm_xmm(d_xmm, s_xmm);
                    if let Some(slot) = d_slot {
                        self.enc.movsd_mem_xmm(5, slot, None, d_xmm);
                    }
                } else {
                    self.enc.cvtsd2ss_xmm_xmm(d_xmm, s_xmm);
                    if let Some(slot) = d_slot {
                        self.enc.movss_mem_xmm(5, slot, None, d_xmm);
                    }
                }
            }
            MachineInstruction::VectorAdd { dst, src, vec_type } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH2);
                let is_256 = vec_type.total_bits() == 256;
                if vec_type.is_floating_point() {
                    if vec_type.element_type == crate::opt::VectorElementType::F64 {
                        if is_256 {
                            self.enc.vaddpd_ymm(d_xmm, d_xmm, s_xmm);
                        } else {
                            self.enc.addpd_xmm_xmm(d_xmm, s_xmm);
                        }
                    } else if is_256 {
                        self.enc.vaddps_ymm(d_xmm, d_xmm, s_xmm);
                    } else {
                        self.enc.addps_xmm_xmm(d_xmm, s_xmm);
                    }
                } else if vec_type.element_type == crate::opt::VectorElementType::I64 {
                    if is_256 {
                        self.enc.vpaddq_ymm(d_xmm, d_xmm, s_xmm);
                    } else {
                        self.enc.paddq_xmm_xmm(d_xmm, s_xmm);
                    }
                } else if is_256 {
                    self.enc.vpaddd_ymm(d_xmm, d_xmm, s_xmm);
                } else {
                    self.enc.paddd_xmm_xmm(d_xmm, s_xmm);
                }
            }
            MachineInstruction::VectorSub { dst, src, vec_type } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH2);
                let is_256 = vec_type.total_bits() == 256;
                if vec_type.is_floating_point() {
                    if vec_type.element_type == crate::opt::VectorElementType::F64 {
                        if is_256 {
                            self.enc.vsubpd_ymm(d_xmm, d_xmm, s_xmm);
                        } else {
                            self.enc.subpd_xmm_xmm(d_xmm, s_xmm);
                        }
                    } else if is_256 {
                        self.enc.vsubps_ymm(d_xmm, d_xmm, s_xmm);
                    } else {
                        self.enc.subps_xmm_xmm(d_xmm, s_xmm);
                    }
                } else if vec_type.element_type == crate::opt::VectorElementType::I64 {
                    if is_256 {
                        self.enc.vpsubq_ymm(d_xmm, d_xmm, s_xmm);
                    } else {
                        self.enc.psubq_xmm_xmm(d_xmm, s_xmm);
                    }
                } else if is_256 {
                    self.enc.vpsubd_ymm(d_xmm, d_xmm, s_xmm);
                } else {
                    self.enc.psubd_xmm_xmm(d_xmm, s_xmm);
                }
            }
            MachineInstruction::VectorMul { dst, src, vec_type } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH2);
                let is_256 = vec_type.total_bits() == 256;
                if vec_type.is_floating_point() {
                    if vec_type.element_type == crate::opt::VectorElementType::F64 {
                        if is_256 {
                            self.enc.vmulpd_ymm(d_xmm, d_xmm, s_xmm);
                        } else {
                            self.enc.mulpd_xmm_xmm(d_xmm, s_xmm);
                        }
                    } else if is_256 {
                        self.enc.vmulps_ymm(d_xmm, d_xmm, s_xmm);
                    } else {
                        self.enc.mulps_xmm_xmm(d_xmm, s_xmm);
                    }
                } else if is_256 {
                    self.enc.vpmulld_ymm(d_xmm, d_xmm, s_xmm);
                } else {
                    self.enc.pmulld_xmm_xmm(d_xmm, s_xmm);
                }
            }
            MachineInstruction::VectorDiv { dst, src, vec_type } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH2);
                let is_256 = vec_type.total_bits() == 256;
                if vec_type.element_type == crate::opt::VectorElementType::F64 {
                    if is_256 {
                        self.enc.vdivpd_ymm(d_xmm, d_xmm, s_xmm);
                    } else {
                        self.enc.divpd_xmm_xmm(d_xmm, s_xmm);
                    }
                } else if is_256 {
                    self.enc.vdivps_ymm(d_xmm, d_xmm, s_xmm);
                } else {
                    self.enc.divps_xmm_xmm(d_xmm, s_xmm);
                }
            }
            MachineInstruction::VectorAnd { dst, src, vec_type } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH2);
                if vec_type.total_bits() == 256 {
                    self.enc.vpand_ymm(d_xmm, d_xmm, s_xmm);
                } else {
                    self.enc.andps_xmm_xmm(d_xmm, s_xmm);
                }
            }
            MachineInstruction::VectorOr { dst, src, vec_type } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH2);
                if vec_type.total_bits() == 256 {
                    self.enc.vpor_ymm(d_xmm, d_xmm, s_xmm);
                } else {
                    self.enc.orps_xmm_xmm(d_xmm, s_xmm);
                }
            }
            MachineInstruction::VectorXor { dst, src, vec_type } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH2);
                if vec_type.total_bits() == 256 {
                    self.enc.vpxor_ymm(d_xmm, d_xmm, s_xmm);
                } else {
                    self.enc.xorps_xmm_xmm(d_xmm, s_xmm);
                }
            }
            MachineInstruction::VectorLoad { dst, src, vec_type } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                if vec_type.total_bits() == 256 {
                    if let Some((b, off, idx)) = mem_operand(src) {
                        self.enc.vmovdqu_ymm_mem(d_xmm, b, off, idx);
                    } else if let Some(slot) = stack_slot(src) {
                        self.enc.vmovdqu_ymm_mem(d_xmm, 5, slot, None);
                    }
                } else if let Some((b, off, idx)) = mem_operand(src) {
                    // Arbitrary memory operands are not proven 16-byte aligned.
                    self.enc.movups_xmm_mem(d_xmm, b, off, idx);
                } else if let Some(slot) = stack_slot(src) {
                    // RBP is 16-byte aligned after prologue; only emit MOVAPS
                    // when the slot offset is also provably 16-byte aligned.
                    if slot % 16 == 0 {
                        self.enc.movaps_xmm_mem(d_xmm, 5, slot, None);
                    } else {
                        self.enc.movups_xmm_mem(d_xmm, 5, slot, None);
                    }
                }
            }
            MachineInstruction::VectorStore { dst, src, vec_type } => {
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH);
                if vec_type.total_bits() == 256 {
                    if let Some((b, off, idx)) = mem_operand(dst) {
                        self.enc.vmovdqu_mem_ymm(b, off, idx, s_xmm);
                    } else if let Some(slot) = stack_slot(dst) {
                        self.enc.vmovdqu_mem_ymm(5, slot, None, s_xmm);
                    }
                } else if let Some((b, off, idx)) = mem_operand(dst) {
                    // Arbitrary memory operands are not proven 16-byte aligned.
                    self.enc.movups_mem_xmm(b, off, idx, s_xmm);
                } else if let Some(slot) = stack_slot(dst) {
                    if slot % 16 == 0 {
                        self.enc.movaps_mem_xmm(5, slot, None, s_xmm);
                    } else {
                        self.enc.movups_mem_xmm(5, slot, None, s_xmm);
                    }
                }
            }
            MachineInstruction::VectorBroadcast { dst, src, vec_type } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                if let Some(s) = phys_reg(src) {
                    let s_xmm = if s >= 16 { s - 16 } else { s };
                    if d_xmm != s_xmm {
                        self.enc.movaps_xmm_xmm(d_xmm, s_xmm);
                    }
                    if matches!(
                        vec_type.element_type,
                        crate::opt::VectorElementType::F64 | crate::opt::VectorElementType::I64
                    ) {
                        self.enc.shufpd_xmm_xmm_imm8(d_xmm, d_xmm, 0x00);
                    } else {
                        self.enc.shufps_xmm_xmm_imm8(d_xmm, d_xmm, 0x00);
                    }
                }
            }
            MachineInstruction::VectorShuffle { dst, src, mask, .. } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH2);
                self.enc.shufps_xmm_xmm_imm8(d_xmm, s_xmm, *mask);
            }
            MachineInstruction::VectorReduceAdd { dst, src, vec_type } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH);
                let is_256 = vec_type.total_bits() == 256;
                if d_xmm != s_xmm {
                    if is_256 {
                        self.enc.vpor_ymm(d_xmm, s_xmm, s_xmm);
                    } else {
                        self.enc.movaps_xmm_xmm(d_xmm, s_xmm);
                    }
                }
                if !vec_type.is_floating_point() {
                    if is_256 {
                        self.enc.vextracti128_xmm_ymm_imm8(FP_SCRATCH, d_xmm, 1);
                        if vec_type.element_type == crate::opt::VectorElementType::I64 {
                            self.enc.paddq_xmm_xmm(d_xmm, FP_SCRATCH);
                        } else {
                            self.enc.paddd_xmm_xmm(d_xmm, FP_SCRATCH);
                        }
                    }
                    self.enc.movaps_xmm_xmm(FP_SCRATCH, d_xmm);
                    self.enc.pshufd_xmm_xmm_imm8(FP_SCRATCH, FP_SCRATCH, 0x4E);
                    if vec_type.element_type == crate::opt::VectorElementType::I64 {
                        self.enc.paddq_xmm_xmm(d_xmm, FP_SCRATCH);
                    } else {
                        self.enc.paddd_xmm_xmm(d_xmm, FP_SCRATCH);
                        self.enc.movaps_xmm_xmm(FP_SCRATCH, d_xmm);
                        self.enc.pshufd_xmm_xmm_imm8(FP_SCRATCH, FP_SCRATCH, 0xB1);
                        self.enc.paddd_xmm_xmm(d_xmm, FP_SCRATCH);
                    }
                } else if vec_type.element_type == crate::opt::VectorElementType::F64 {
                    if is_256 {
                        self.enc.vextractf128_xmm_ymm_imm8(FP_SCRATCH, d_xmm, 1);
                        self.enc.addpd_xmm_xmm(d_xmm, FP_SCRATCH);
                    }
                    self.enc.movaps_xmm_xmm(FP_SCRATCH, d_xmm);
                    self.enc.shufpd_xmm_xmm_imm8(FP_SCRATCH, FP_SCRATCH, 0x01);
                    self.enc.addpd_xmm_xmm(d_xmm, FP_SCRATCH);
                } else {
                    if is_256 {
                        self.enc.vextractf128_xmm_ymm_imm8(FP_SCRATCH, d_xmm, 1);
                        self.enc.addps_xmm_xmm(d_xmm, FP_SCRATCH);
                    }
                    self.enc.movaps_xmm_xmm(FP_SCRATCH, d_xmm);
                    self.enc.shufps_xmm_xmm_imm8(FP_SCRATCH, FP_SCRATCH, 0x4E);
                    self.enc.addps_xmm_xmm(d_xmm, FP_SCRATCH);
                    self.enc.movaps_xmm_xmm(FP_SCRATCH, d_xmm);
                    self.enc.shufps_xmm_xmm_imm8(FP_SCRATCH, FP_SCRATCH, 0xB1);
                    self.enc.addps_xmm_xmm(d_xmm, FP_SCRATCH);
                }
            }
            MachineInstruction::VectorMin { dst, src, vec_type } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH2);
                let is_256 = vec_type.total_bits() == 256;
                if vec_type.element_type == crate::opt::VectorElementType::F64 {
                    if is_256 {
                        self.enc.vminpd_ymm(d_xmm, d_xmm, s_xmm);
                    } else {
                        self.enc.minpd_xmm_xmm(d_xmm, s_xmm);
                    }
                } else if is_256 {
                    self.enc.vminps_ymm(d_xmm, d_xmm, s_xmm);
                } else {
                    self.enc.minps_xmm_xmm(d_xmm, s_xmm);
                }
            }
            MachineInstruction::VectorMax { dst, src, vec_type } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH2);
                let is_256 = vec_type.total_bits() == 256;
                if vec_type.element_type == crate::opt::VectorElementType::F64 {
                    if is_256 {
                        self.enc.vmaxpd_ymm(d_xmm, d_xmm, s_xmm);
                    } else {
                        self.enc.maxpd_xmm_xmm(d_xmm, s_xmm);
                    }
                } else if is_256 {
                    self.enc.vmaxps_ymm(d_xmm, d_xmm, s_xmm);
                } else {
                    self.enc.maxps_xmm_xmm(d_xmm, s_xmm);
                }
            }
            MachineInstruction::VectorCmp {
                dst,
                src,
                cc,
                vec_type,
            } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH2);
                let is_256 = vec_type.total_bits() == 256;
                if !vec_type.is_floating_point() {
                    let is_i64 = vec_type.element_type == crate::opt::VectorElementType::I64;
                    if is_256 {
                        let eq_ymm = |enc: &mut X86_64Encoder, d: u8, a: u8, b: u8| {
                            if is_i64 {
                                enc.vpcmpeqq_ymm(d, a, b);
                            } else {
                                enc.vpcmpeqd_ymm(d, a, b);
                            }
                        };
                        let gt_ymm = |enc: &mut X86_64Encoder, d: u8, a: u8, b: u8| {
                            if is_i64 {
                                enc.vpcmpgtq_ymm(d, a, b);
                            } else {
                                enc.vpcmpgtd_ymm(d, a, b);
                            }
                        };
                        match cc {
                            ConditionCode::Equal => eq_ymm(&mut self.enc, d_xmm, d_xmm, s_xmm),
                            ConditionCode::GreaterThan => {
                                gt_ymm(&mut self.enc, d_xmm, d_xmm, s_xmm)
                            }
                            ConditionCode::LessThan => {
                                // dst < src <=> src > dst
                                gt_ymm(&mut self.enc, d_xmm, s_xmm, d_xmm);
                            }
                            ConditionCode::NotEqual => {
                                eq_ymm(&mut self.enc, d_xmm, d_xmm, s_xmm);
                                self.enc.vpcmpeqd_ymm(FP_SCRATCH, FP_SCRATCH, FP_SCRATCH);
                                self.enc.vpxor_ymm(d_xmm, d_xmm, FP_SCRATCH);
                            }
                            ConditionCode::LessOrEqual => {
                                // dst <= src <=> !(dst > src)
                                gt_ymm(&mut self.enc, d_xmm, d_xmm, s_xmm);
                                self.enc.vpcmpeqd_ymm(FP_SCRATCH, FP_SCRATCH, FP_SCRATCH);
                                self.enc.vpxor_ymm(d_xmm, d_xmm, FP_SCRATCH);
                            }
                            ConditionCode::GreaterOrEqual => {
                                // dst >= src <=> !(src > dst)
                                gt_ymm(&mut self.enc, d_xmm, s_xmm, d_xmm);
                                self.enc.vpcmpeqd_ymm(FP_SCRATCH, FP_SCRATCH, FP_SCRATCH);
                                self.enc.vpxor_ymm(d_xmm, d_xmm, FP_SCRATCH);
                            }
                            _ => {
                                return Err(CodegenError::new(
                                    "x86_64",
                                    format!(
                                        "Unsupported integer VectorCmp predicate {:?} for {:?}",
                                        cc, vec_type
                                    ),
                                ));
                            }
                        }
                    } else {
                        let eq_xmm = |enc: &mut X86_64Encoder, d: u8, s: u8| {
                            if is_i64 {
                                enc.pcmpeqq_xmm_xmm(d, s);
                            } else {
                                enc.pcmpeqd_xmm_xmm(d, s);
                            }
                        };
                        let gt_xmm = |enc: &mut X86_64Encoder, d: u8, s: u8| {
                            if is_i64 {
                                enc.pcmpgtq_xmm_xmm(d, s);
                            } else {
                                enc.pcmpgtd_xmm_xmm(d, s);
                            }
                        };
                        match cc {
                            ConditionCode::Equal => eq_xmm(&mut self.enc, d_xmm, s_xmm),
                            ConditionCode::GreaterThan => gt_xmm(&mut self.enc, d_xmm, s_xmm),
                            ConditionCode::LessThan => {
                                // dst < src <=> src > dst
                                self.enc.movaps_xmm_xmm(FP_SCRATCH, s_xmm);
                                gt_xmm(&mut self.enc, FP_SCRATCH, d_xmm);
                                self.enc.movaps_xmm_xmm(d_xmm, FP_SCRATCH);
                            }
                            ConditionCode::NotEqual => {
                                eq_xmm(&mut self.enc, d_xmm, s_xmm);
                                self.enc.pcmpeqd_xmm_xmm(FP_SCRATCH, FP_SCRATCH);
                                self.enc.pxor_xmm_xmm(d_xmm, FP_SCRATCH);
                            }
                            ConditionCode::LessOrEqual => {
                                // dst <= src <=> !(dst > src)
                                gt_xmm(&mut self.enc, d_xmm, s_xmm);
                                self.enc.pcmpeqd_xmm_xmm(FP_SCRATCH, FP_SCRATCH);
                                self.enc.pxor_xmm_xmm(d_xmm, FP_SCRATCH);
                            }
                            ConditionCode::GreaterOrEqual => {
                                // dst >= src <=> !(src > dst)
                                self.enc.movaps_xmm_xmm(FP_SCRATCH, s_xmm);
                                gt_xmm(&mut self.enc, FP_SCRATCH, d_xmm);
                                self.enc.movaps_xmm_xmm(d_xmm, FP_SCRATCH);
                                self.enc.pcmpeqd_xmm_xmm(FP_SCRATCH, FP_SCRATCH);
                                self.enc.pxor_xmm_xmm(d_xmm, FP_SCRATCH);
                            }
                            _ => {
                                return Err(CodegenError::new(
                                    "x86_64",
                                    format!(
                                        "Unsupported integer VectorCmp predicate {:?} for {:?}",
                                        cc, vec_type
                                    ),
                                ));
                            }
                        }
                    }
                } else {
                    let is_f64 = vec_type.element_type == crate::opt::VectorElementType::F64;
                    let (imm, swap) = match cc {
                        ConditionCode::Equal => (0u8, false),
                        ConditionCode::LessThan => (1u8, false),
                        ConditionCode::LessOrEqual => (2u8, false),
                        ConditionCode::NotEqual => (4u8, false),
                        ConditionCode::GreaterThan => (1u8, true),
                        ConditionCode::GreaterOrEqual => (2u8, true),
                        _ => {
                            return Err(CodegenError::new(
                                "x86_64",
                                format!(
                                    "Unsupported float VectorCmp predicate {:?} for {:?}",
                                    cc, vec_type
                                ),
                            ));
                        }
                    };
                    if is_256 {
                        let (a, b) = if swap { (s_xmm, d_xmm) } else { (d_xmm, s_xmm) };
                        if is_f64 {
                            self.enc.vcmppd_ymm_imm8(d_xmm, a, b, imm);
                        } else {
                            self.enc.vcmpps_ymm_imm8(d_xmm, a, b, imm);
                        }
                    } else if swap {
                        self.enc.movaps_xmm_xmm(FP_SCRATCH, s_xmm);
                        if is_f64 {
                            self.enc.cmppd_xmm_xmm_imm8(FP_SCRATCH, d_xmm, imm);
                        } else {
                            self.enc.cmpps_xmm_xmm_imm8(FP_SCRATCH, d_xmm, imm);
                        }
                        self.enc.movaps_xmm_xmm(d_xmm, FP_SCRATCH);
                    } else if is_f64 {
                        self.enc.cmppd_xmm_xmm_imm8(d_xmm, s_xmm, imm);
                    } else {
                        self.enc.cmpps_xmm_xmm_imm8(d_xmm, s_xmm, imm);
                    }
                }
            }
            MachineInstruction::VectorBlend { dst, src, mask, .. } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH2);
                self.enc.blendps_xmm_xmm_imm8(d_xmm, s_xmm, *mask);
            }
            MachineInstruction::VectorSelect {
                dst,
                src,
                mask,
                vec_type,
            } => {
                // Branchless lane-wise select:
                //   dst = (mask & dst) | ((~mask) & src)
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                let s_xmm = phys_reg(src)
                    .map(|s| if s >= 16 { s - 16 } else { s })
                    .unwrap_or(FP_SCRATCH2);
                let m_xmm = phys_reg(mask)
                    .map(|m| if m >= 16 { m - 16 } else { m })
                    .unwrap_or(FP_SCRATCH2);
                if vec_type.total_bits() == 256 {
                    self.enc.vpor_ymm(FP_SCRATCH, m_xmm, m_xmm);
                    self.enc.vpand_ymm(d_xmm, d_xmm, FP_SCRATCH);
                    self.enc.vpandn_ymm(FP_SCRATCH, FP_SCRATCH, s_xmm);
                    self.enc.vpor_ymm(d_xmm, d_xmm, FP_SCRATCH);
                } else {
                    self.enc.movaps_xmm_xmm(FP_SCRATCH, m_xmm);
                    self.enc.pand_xmm_xmm(d_xmm, FP_SCRATCH);
                    self.enc.pandn_xmm_xmm(FP_SCRATCH, s_xmm);
                    self.enc.por_xmm_xmm(d_xmm, FP_SCRATCH);
                }
            }
            MachineInstruction::VectorShiftLeft { dst, count, .. } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                self.enc.pslld_xmm_imm8(d_xmm, *count);
            }
            MachineInstruction::VectorShiftRight { dst, count, .. } => {
                let d_xmm = phys_reg(dst)
                    .map(|d| if d >= 16 { d - 16 } else { d })
                    .unwrap_or(FP_SCRATCH);
                self.enc.psrld_xmm_imm8(d_xmm, *count);
            }
            MachineInstruction::AtomicLoad { dst, src, size } => {
                if !self.encode_load(dst, src, *size) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
            }
            MachineInstruction::AtomicStore { dst, src, size } => {
                if !self.encode_store(dst, src, *size) {
                    return Err(self.unsupported(inst, func_name, abi));
                }
                self.enc.mfence();
            }
            MachineInstruction::AtomicFetchAdd { dst, src, size } => {
                let place = stack_slot(dst).map(|s| (5, s, None)).or(mem_operand(dst));
                let (place, tmp) = match place {
                    Some(place) if phys_reg(src).is_none() => {
                        let (place, tmp) = self.address_and_scratch(place);
                        (Some(place), tmp)
                    }
                    _ => (place, SCRATCH),
                };
                let reg = if let Some(r) = phys_reg(src) {
                    r
                } else if let MachineOperand::Immediate(v) = src {
                    self.materialize_bits(tmp, *v);
                    tmp
                } else if let Some((b, off, idx)) = mem_operand(src) {
                    self.enc.mov_r64_mem(tmp, b, off, idx);
                    tmp
                } else if let Some(slot) = stack_slot(src) {
                    self.enc.mov_r64_mem(tmp, 5, slot, None);
                    tmp
                } else {
                    tmp
                };
                if place.is_none() || !matches!(size, 1 | 2 | 4 | 8) {
                    return Err(CodegenError::new(
                        "x86_64",
                        "AtomicFetchAdd destination must be a memory operand or stack slot and size must be 1, 2, 4 or 8",
                    )
                    .with_arch("x86_64")
                    .with_abi(abi)
                    .with_function(func_name)
                    .with_instruction("AtomicFetchAdd"));
                }
                match size {
                    1 => {
                        if let Some((b, off, idx)) = place {
                            self.enc.lock_xadd_mem_r8(b, off, idx, reg);
                        }
                    }
                    2 => {
                        if let Some((b, off, idx)) = place {
                            self.enc.lock_xadd_mem_r16(b, off, idx, reg);
                        }
                    }
                    4 => {
                        if let Some((b, off, idx)) = place {
                            self.enc.lock_xadd_mem_r32(b, off, idx, reg);
                        }
                    }
                    _ => {
                        if let Some((b, off, idx)) = place {
                            self.enc.lock_xadd_mem_r64(b, off, idx, reg);
                        }
                    }
                }
            }
            MachineInstruction::AtomicCompareExchange {
                dst,
                expected,
                desired,
                size,
            } => {
                let place = stack_slot(dst).map(|s| (5, s, None)).or(mem_operand(dst));
                let (place, tmp) = match place {
                    Some(place) if phys_reg(desired).is_none() => {
                        let (place, tmp) = self.address_and_scratch(place);
                        (Some(place), tmp)
                    }
                    _ => (place, SCRATCH),
                };
                if let Some(exp_r) = phys_reg(expected) {
                    if exp_r != 0 {
                        self.enc.mov_r64_r64(0, exp_r);
                    }
                } else if let MachineOperand::Immediate(v) = expected {
                    self.materialize_bits(0, *v);
                } else if let Some((b, off, idx)) = mem_operand(expected) {
                    self.enc.mov_r64_mem(0, b, off, idx);
                } else if let Some(slot) = stack_slot(expected) {
                    self.enc.mov_r64_mem(0, 5, slot, None);
                }
                let des_r = if let Some(r) = phys_reg(desired) {
                    r
                } else if let MachineOperand::Immediate(v) = desired {
                    self.materialize_bits(tmp, *v);
                    tmp
                } else if let Some((b, off, idx)) = mem_operand(desired) {
                    self.enc.mov_r64_mem(tmp, b, off, idx);
                    tmp
                } else if let Some(slot) = stack_slot(desired) {
                    self.enc.mov_r64_mem(tmp, 5, slot, None);
                    tmp
                } else {
                    tmp
                };
                if place.is_none() || !matches!(size, 1 | 2 | 4 | 8) {
                    return Err(CodegenError::new(
                        "x86_64",
                        "AtomicCompareExchange destination must be a memory operand or stack slot and size must be 1, 2, 4 or 8",
                    )
                    .with_arch("x86_64")
                    .with_abi(abi)
                    .with_function(func_name)
                    .with_instruction("AtomicCompareExchange"));
                }
                match size {
                    1 => {
                        if let Some((b, off, idx)) = place {
                            self.enc.lock_cmpxchg_mem_r8(b, off, idx, des_r);
                        }
                    }
                    2 => {
                        if let Some((b, off, idx)) = place {
                            self.enc.lock_cmpxchg_mem_r16(b, off, idx, des_r);
                        }
                    }
                    4 => {
                        if let Some((b, off, idx)) = place {
                            self.enc.lock_cmpxchg_mem_r32(b, off, idx, des_r);
                        }
                    }
                    _ => {
                        if let Some((b, off, idx)) = place {
                            self.enc.lock_cmpxchg_mem_r64(b, off, idx, des_r);
                        }
                    }
                }
            }
            MachineInstruction::AtomicExchange { dst, src, size } => {
                let place = stack_slot(dst).map(|s| (5, s, None)).or(mem_operand(dst));
                let (place, tmp) = match place {
                    Some(place) if phys_reg(src).is_none() => {
                        let (place, tmp) = self.address_and_scratch(place);
                        (Some(place), tmp)
                    }
                    _ => (place, SCRATCH),
                };
                let reg = if let Some(r) = phys_reg(src) {
                    r
                } else if let MachineOperand::Immediate(v) = src {
                    self.materialize_bits(tmp, *v);
                    tmp
                } else if let Some((b, off, idx)) = mem_operand(src) {
                    self.enc.mov_r64_mem(tmp, b, off, idx);
                    tmp
                } else if let Some(slot) = stack_slot(src) {
                    self.enc.mov_r64_mem(tmp, 5, slot, None);
                    tmp
                } else {
                    tmp
                };
                if place.is_none() || !matches!(size, 1 | 2 | 4 | 8) {
                    return Err(CodegenError::new(
                        "x86_64",
                        "AtomicExchange destination must be a memory operand or stack slot and size must be 1, 2, 4 or 8",
                    )
                    .with_arch("x86_64")
                    .with_abi(abi)
                    .with_function(func_name)
                    .with_instruction("AtomicExchange"));
                }
                match size {
                    1 => {
                        if let Some((b, off, idx)) = place {
                            self.enc.lock_xchg_mem_r8(b, off, idx, reg);
                        }
                    }
                    2 => {
                        if let Some((b, off, idx)) = place {
                            self.enc.lock_xchg_mem_r16(b, off, idx, reg);
                        }
                    }
                    4 => {
                        if let Some((b, off, idx)) = place {
                            self.enc.lock_xchg_mem_r32(b, off, idx, reg);
                        }
                    }
                    _ => {
                        if let Some((b, off, idx)) = place {
                            self.enc.lock_xchg_mem_r64(b, off, idx, reg);
                        }
                    }
                }
            }
            MachineInstruction::ParallelMove { moves } => {
                let resolver = ParallelMoveResolver::for_x86_64();
                let resolved = resolver.resolve_moves(moves)?;
                for inner_inst in &resolved {
                    self.encode_instruction(inner_inst, func_name, abi)?;
                }
            }
            MachineInstruction::Custom { name, operands } => {
                // ENDBR64 is the only custom instruction with a native
                // encoding; it is a CET indirect-branch landing pad and is
                // emitted only at function entry (see ControlFlowIntegrityPass).
                if name == "endbr64" && operands.is_empty() {
                    self.enc.endbr64();
                } else if name == "pgo_inc" && operands.len() == 1 {
                    // PGO block counter: inc qword ptr [rip + counter] with a
                    // PC32 relocation to the counter's storage in `.pgocnt`
                    // (emitted by emit_object). Writes EFLAGS; the flags
                    // tracker treats Custom as flags-clobbering.
                    if let MachineOperand::Symbol(sym) = &operands[0] {
                        self.enc.inc_qword_rip_rel(0);
                        let disp_off = self.enc.len() - 5;
                        self.relocations.push(AdobRelocation::new(
                            disp_off as u64,
                            0,
                            sym.clone(),
                            RelocationKind::PcRelative32,
                            -4,
                        ));
                        self.pgo_counters.push(sym.clone());
                    } else {
                        return Err(CodegenError::new(
                            "x86_64",
                            "pgo_inc requires a Symbol operand (the counter name)",
                        )
                        .with_arch("x86_64")
                        .with_abi(abi)
                        .with_function(func_name)
                        .with_instruction("Custom"));
                    }
                } else if name == COMPARE_STACK_LIMIT
                    && let [MachineOperand::Symbol(limit)] = operands.as_slice()
                {
                    self.enc.cmp_rsp_rip_rel(0);
                    self.relocations.push(AdobRelocation::new(
                        (self.enc.len() - 4) as u64,
                        0,
                        limit.clone(),
                        RelocationKind::PcRelative32,
                        -4,
                    ));
                } else if name == "tail_jmp" && operands.len() == 1 {
                    let MachineOperand::Symbol(symbol) = &operands[0] else {
                        return Err(CodegenError::new(
                            "x86_64",
                            "tail_jmp requires a direct Symbol operand",
                        )
                        .with_arch("x86_64")
                        .with_abi(abi)
                        .with_function(func_name)
                        .with_instruction("Custom"));
                    };
                    self.emit_frame_teardown();
                    let disp_offset = self.enc.len() + 1;
                    self.enc.jmp_rel32(0);
                    self.relocations.push(AdobRelocation::new(
                        disp_offset as u64,
                        0,
                        symbol.clone(),
                        RelocationKind::PcRelative32,
                        -4,
                    ));
                    // Prevent finish() from appending an unreachable epilogue.
                    self.saw_return = true;
                } else {
                    return Err(CodegenError::new(
                        "x86_64",
                        format!("custom instruction `{}` has no x86-64 encoding", name),
                    )
                    .with_arch("x86_64")
                    .with_abi(abi)
                    .with_function(func_name)
                    .with_instruction("Custom"));
                }
            }
            MachineInstruction::TlsAddress { dst, symbol } => {
                let d = phys_reg(dst).ok_or_else(|| self.unsupported(inst, func_name, abi))?;
                // Prefer image format over ABI name: Darwin uses SysV calling
                // convention (`conv.name()` has no "darwin"/"macho") but must
                // not emit ELF GOTTPOFF+%fs under dyld.
                if self.image_format == ObjectFormat::PeCoff || abi.to_lowercase().contains("win") {
                    self.encode_win64_tls_address(d, symbol)?;
                } else if self.image_format == ObjectFormat::MachO {
                    self.encode_darwin_tls_address(d, symbol)?;
                } else {
                    // SysV/ELF initial-exec: load TPOFF from the GOT, then add
                    // the thread pointer (%fs:0) to materialize the cell address.
                    self.encode_sysv_tls_address(d, symbol)?;
                }
            }
        }
        Ok(())
    }

    /// Emit Windows x64 thread-local storage resolution sequence:
    /// 1. mov scratch_32, dword ptr [rip + _tls_index]
    /// 2. mov dst, qword ptr gs:[0x58] (TEB ThreadLocalStoragePointer)
    /// 3. mov dst, qword ptr [dst + scratch*8] (module TLS pointer)
    /// 4. add dst, imm32 (SECREL / TlsLocalExec relocation against symbol)
    fn encode_win64_tls_address(&mut self, dst: u8, symbol: &str) -> Result<(), CodegenError> {
        let scratch = if dst != SCRATCH { SCRATCH } else { SCRATCH2 };
        // 1. mov scratch_32, dword ptr [rip + _tls_index]
        self.enc.mov_r32_rip_rel(scratch, 0);
        let disp_off = self.enc.len() - 4;
        self.relocations.push(AdobRelocation::new(
            disp_off as u64,
            0,
            "_tls_index".to_string(),
            RelocationKind::PcRelative32,
            -4,
        ));

        // 2. mov dst, qword ptr gs:[0x58]
        self.enc.mov_r64_gs_offset(dst, 0x58);

        // 3. mov dst, qword ptr [dst + scratch*8]
        self.enc.mov_r64_mem(dst, dst, 0, Some((scratch, 3)));

        // 4. add dst, imm32 (relocated with TlsLe)
        self.enc.add_r64_imm32(dst, 0);
        let imm_off = self.enc.len() - 4;
        self.relocations.push(AdobRelocation::new(
            imm_off as u64,
            0,
            symbol.to_string(),
            RelocationKind::TlsLe,
            0,
        ));

        Ok(())
    }

    /// Emit Mach-O TLV address materialization (Phase 16 / dyld):
    /// 1. `movq {symbol}$tlv@TLV(%rip), %rdi` — linker rewrites to `leaq`
    /// 2. `callq *(%rdi)` — `__tlv_bootstrap` returns the cell address in `%rax`
    /// 3. if `dst != rax`, `mov dst, rax`
    ///
    /// Clobbers caller-saved registers (notably `%rdi` / `%rax`); source TLS
    /// uses this for simple loads where RA has already placed the result in
    /// `%rax`. Complex live-across-TlsAddress shapes need MIR expansion later.
    fn encode_darwin_tls_address(&mut self, dst: u8, symbol: &str) -> Result<(), CodegenError> {
        const RDI: u8 = 7;
        const RAX: u8 = 0;
        let desc = super::macho_tlv_descriptor_name(symbol);
        self.enc.mov_r64_rip_rel(RDI, 0);
        let disp_off = self.enc.len() - 4;
        self.relocations.push(AdobRelocation::new(
            disp_off as u64,
            0,
            desc,
            RelocationKind::X86_64_TlvDescriptorRel32,
            -4,
        ));
        self.enc.call_m64(RDI);
        if dst != RAX {
            self.enc.mov_r64_r64(dst, RAX);
        }
        Ok(())
    }

    /// Emit SysV/ELF initial-exec TLS address materialization:
    /// 1. mov dst, qword ptr [rip + gottpoff]  (RelocationKind::TlsIe → GOT TPOFF)
    /// 2. add dst, qword ptr fs:[0]           (thread pointer + TPOFF = cell address)
    fn encode_sysv_tls_address(&mut self, dst: u8, symbol: &str) -> Result<(), CodegenError> {
        self.enc.mov_r64_rip_rel(dst, 0);
        let disp_off = self.enc.len() - 4;
        // Linker IE formula already subtracts 4 for the rip-relative disp32;
        // keep addend 0 (same as Phase 8 hand-built IE objects).
        self.relocations.push(AdobRelocation::new(
            disp_off as u64,
            0,
            symbol.to_string(),
            RelocationKind::TlsIe,
            0,
        ));
        self.enc.add_r64_fs_offset(dst, 0);
        Ok(())
    }

    /// Patch all branch fixups and return the code, its relocations, and where
    /// each part of it went.
    fn finish(mut self) -> (Vec<u8>, Vec<AdobRelocation>, ShortJumps) {
        if !self.saw_return {
            self.emit_epilogue();
        }
        let shorter = ShortJumps::find(&self.enc.buffer, &self.branch_fixups, &self.block_offsets);
        shorter.apply(&mut self.enc.buffer);
        for relocation in &mut self.relocations {
            relocation.offset = shorter.moved(relocation.offset as usize) as u64;
        }

        for fixup in &self.branch_fixups {
            if let Some(&target_off) = self.block_offsets.get(&fixup.target) {
                let next = shorter.moved(fixup.next_offset);
                let disp = (shorter.moved(target_off) as i64 - next as i64) as i32;
                let buf = &mut self.enc.buffer;
                if shorter.contains(fixup.next_offset) {
                    buf[next - 1] = disp as i8 as u8;
                } else {
                    buf[next - 4..next].copy_from_slice(&disp.to_le_bytes());
                }
            } else {
                // Not a block of this function: reference it as a PC-relative
                // external symbol (e.g. `__stack_chk_fail`) and let the
                // linker resolve it.
                self.relocations.push(AdobRelocation::new(
                    shorter.moved(fixup.disp_offset) as u64,
                    0,
                    fixup.target.clone(),
                    RelocationKind::PcRelative32,
                    -4,
                ));
            }
        }

        (self.enc.buffer, self.relocations, shorter)
    }
}

/// The jumps of a function whose target is near enough for one byte.
///
/// Every jump is encoded with four bytes first, because the distance to a later
/// block is not known then. Making one shorter only brings others closer to
/// their targets, so jumps are picked until no other one fits.
#[derive(Default)]
struct ShortJumps {
    /// The offset after each of them, and how many bytes were left out up to
    /// there, in order.
    ends: Vec<(usize, usize)>,
}

impl ShortJumps {
    fn find(code: &[u8], fixups: &[BranchFixup], blocks: &HashMap<String, usize>) -> Self {
        // `E9 rel32` becomes `EB rel8`, and `0F 8x rel32` becomes `7x rel8`.
        let mut jumps: Vec<(usize, usize, usize)> = fixups
            .iter()
            .filter_map(|fixup| {
                let target = *blocks.get(&fixup.target)?;
                let saved = match code[..fixup.disp_offset] {
                    [.., 0x0F, 0x80..=0x8F] => 4,
                    [.., 0xE9] => 3,
                    // A call has no short form.
                    _ => return None,
                };
                Some((fixup.next_offset, target, saved))
            })
            .collect();
        let mut short = Self::default();
        loop {
            let (near, far): (Vec<_>, Vec<_>) = jumps.iter().partition(|(next, target, saved)| {
                let to = short.moved(*target) as i64;
                // Its own bytes are gone from the way back.
                let from =
                    short.moved(*next) as i64 - if target < next { *saved as i64 } else { 0 };
                i8::try_from(to - from).is_ok()
            });
            if near.is_empty() {
                return short;
            }
            jumps = far;
            let mut saved: Vec<(usize, usize)> =
                near.iter().map(|&(next, _, saved)| (next, saved)).collect();
            let mut before = 0;
            for &(next, total) in &short.ends {
                saved.push((next, total - before));
                before = total;
            }
            saved.sort_unstable();
            let mut total = 0;
            short.ends = saved
                .into_iter()
                .map(|(next, saved)| {
                    total += saved;
                    (next, total)
                })
                .collect();
        }
    }

    /// Whether the jump that ended at `next` is one of them.
    fn contains(&self, next: usize) -> bool {
        self.ends.binary_search_by_key(&next, |end| end.0).is_ok()
    }

    /// Where the code at `offset`, which is not inside a jump, is now.
    fn moved(&self, offset: usize) -> usize {
        let before = self.ends.partition_point(|&(next, _)| next <= offset);
        offset - before.checked_sub(1).map_or(0, |last| self.ends[last].1)
    }

    fn apply(&self, code: &mut Vec<u8>) {
        let mut new = Vec::with_capacity(code.len());
        let mut copied = 0;
        let mut before = 0;
        for &(next, total) in &self.ends {
            let length = 2 + total - before;
            before = total;
            let start = next - length;
            new.extend_from_slice(&code[copied..start]);
            new.push(match code[start] {
                0x0F => code[start + 1] - 0x10,
                _ => 0xEB,
            });
            new.push(0);
            copied = next;
        }
        new.extend_from_slice(&code[copied..]);
        *code = new;
    }
}

/// x86-64 Native Codegen Backend.
pub struct X86_64Backend {
    target: TargetDescriptor,
    capabilities: TargetCapabilities,
    pub opt_level: OptLevel,
    pub fast_compile: bool,
    /// PGO configuration + optional profile (Phase 4, `--pgo`).
    pgo: Option<(PgoConfig, Option<ProfileData>)>,
}

impl X86_64Backend {
    pub fn new(target: TargetDescriptor) -> Self {
        let capabilities = TargetCapabilities::for_architecture(&target.architecture);
        Self {
            target,
            capabilities,
            opt_level: OptLevel::O2,
            fast_compile: false,
            pgo: None,
        }
    }

    pub fn with_opt_level(mut self, opt_level: OptLevel) -> Self {
        self.opt_level = opt_level;
        self
    }

    pub fn set_opt_level(&mut self, opt_level: OptLevel) {
        self.opt_level = opt_level;
    }

    pub fn set_pgo(
        &mut self,
        config: PgoConfig,
        profile: Option<ProfileData>,
    ) -> Result<(), CodegenError> {
        if config.mode == PgoMode::Generate
            && self.target.operating_system != OperatingSystem::Windows
        {
            return Err(CodegenError::new(
                self.target.triple_string(),
                "PGO instrumentation requires the native runtime's `aot_pgo_dump`, \
                 which is only linked into Windows PE binaries; static ELF PGO \
                 is not supported yet",
            ));
        }
        self.pgo = Some((config, profile));
        Ok(())
    }

    pub fn calling_convention(&self) -> Box<dyn CallingConvention> {
        match self.target.operating_system {
            OperatingSystem::Windows => Box::new(WindowsX64CallingConvention),
            _ => Box::new(SystemVX64CallingConvention),
        }
    }

    /// Expand all ParallelMove instructions in a function using the ParallelMoveResolver.
    pub fn expand_parallel_moves(func: &mut MachineFunction) -> Result<(), CodegenError> {
        let resolver = ParallelMoveResolver::for_x86_64();
        for block in &mut func.blocks {
            let mut new_instructions = Vec::with_capacity(block.instructions.len());
            for inst in block.instructions.drain(..) {
                match inst {
                    MachineInstruction::ParallelMove { moves } => {
                        let resolved = resolver.resolve_moves(&moves)?;
                        new_instructions.extend(resolved);
                    }
                    other => new_instructions.push(other),
                }
            }
            block.instructions = new_instructions;
        }
        Ok(())
    }

    /// Encode a single (already register-allocated) function.
    #[allow(clippy::type_complexity)]
    fn encode_function(
        &self,
        func: &MachineFunction,
    ) -> Result<(Vec<u8>, Vec<AdobRelocation>, Vec<String>), CodegenError> {
        let (code, relocs, pgo, _) = self.encode_function_with_eh(func)?;
        Ok((code, relocs, pgo))
    }

    fn encode_function_with_eh(
        &self,
        func: &MachineFunction,
    ) -> Result<EncodedFunctionWithEh, CodegenError> {
        let mut func_expanded = func.clone();
        Self::expand_parallel_moves(&mut func_expanded)?;

        let conv = self.calling_convention();
        let abi = conv.name();
        let mut ctx =
            FunctionEncoding::new(&func_expanded, conv.as_ref(), self.target.image_format());
        if self.target.image_format() == ObjectFormat::PeCoff {
            let pushed_gpr_bytes = (ctx.win64_pushed_gprs.len() as i32) * 8 + ctx.win64_gpr_pad;
            rewrite_win64_frame_operands(&mut func_expanded, pushed_gpr_bytes, ctx.win64_xmm_area);
        }
        let flags_live_after = func_expanded.flags_live_after();
        fold_index_displacements(&mut func_expanded, &flags_live_after);
        let early = early_exit(&func_expanded, &ctx);
        if let Some(early) = &early {
            for (at, inst) in early.test.iter().enumerate() {
                ctx.flags_live = flags_live_after[0][at];
                ctx.encode_instruction(inst, &func_expanded.name, abi)?;
            }
            ctx.encode_instruction(&early.branch, &func_expanded.name, abi)?;
            let exit = &func_expanded.blocks[early.exit];
            for (at, inst) in exit.instructions.iter().enumerate() {
                if matches!(inst, MachineInstruction::Return) {
                    ctx.enc.ret();
                    break;
                }
                ctx.flags_live = flags_live_after[early.exit][at];
                ctx.encode_instruction(inst, &func_expanded.name, abi)?;
            }
            let start = ctx.enc.len();
            ctx.block_offsets.insert(WITH_FRAME.to_string(), start);
        }
        ctx.emit_prologue();
        if let Some(early) = &early {
            let next = (1..func_expanded.blocks.len()).find(|at| *at != early.exit);
            if next != Some(early.rest) {
                let target = func_expanded.blocks[early.rest].label.clone();
                let jump = MachineInstruction::Branch { target };
                ctx.encode_instruction(&jump, &func_expanded.name, abi)?;
            }
        }

        let mut raw_eh_spans: Vec<(u32, u32, String, u8)> = Vec::new();
        for (at, (block, flags_live_after)) in
            (func_expanded.blocks.iter().zip(&flags_live_after)).enumerate()
        {
            if early
                .as_ref()
                .is_some_and(|early| at == 0 || at == early.exit)
            {
                continue;
            }
            let block_start = ctx.enc.len() as u32;
            ctx.block_offsets
                .insert(block.label.clone(), block_start as usize);
            if block.is_landing_pad {
                // `libgcc_s` / Windows `RtlUnwindEx` enters landing pads with
                // `RBP` restored to this frame's frame pointer. Re-establish
                // `RSP` to the exact frame bottom so subsequent calls and slot
                // accesses stay inside this frame and 16-byte aligned.
                ctx.enc.mov_r64_r64(4, 5);
                let frame_alloc = if ctx.image_format == ObjectFormat::PeCoff {
                    ctx.win64_xmm_area + ctx.win64_locals_padded
                } else {
                    ctx.frame_size
                };
                if frame_alloc > 0 {
                    ctx.enc.sub_r64_imm32(4, frame_alloc);
                }
            }
            let mut merged = false;
            for (at, (inst, &live_after)) in
                block.instructions.iter().zip(flags_live_after).enumerate()
            {
                if std::mem::take(&mut merged) {
                    continue;
                }
                if let Some(next) = block.instructions.get(at + 1)
                    && !flags_live_after[at + 1]
                    && let Some((dst, src, distance)) = copy_and_add(inst, next)
                {
                    ctx.enc.lea_r64_mem(dst, src, distance, None);
                    merged = true;
                    continue;
                }
                // Three-operand IMUL reads the original source and sets the
                // same overflow flags as copying then multiplying in place.
                if let MachineInstruction::Move { dst, src } = inst
                    && let Some(MachineInstruction::Mul {
                        dst: product,
                        src: MachineOperand::Immediate(by),
                    }) = block.instructions.get(at + 1)
                    && product == dst
                    && let (Some(to @ 0..=15), Some(from @ 0..=15)) = (phys_reg(dst), phys_reg(src))
                    && let Ok(by) = i32::try_from(*by)
                {
                    if !flags_live_after[at + 1] && from != 4 && matches!(by, 3 | 5 | 9) {
                        let shift = (by - 1).trailing_zeros() as u8;
                        ctx.enc.lea_r64_mem(to, from, 0, Some((from, shift)));
                    } else {
                        ctx.enc.imul_r64_r64_imm32(to, from, by);
                    }
                    merged = true;
                    continue;
                }
                ctx.flags_live = live_after || inst.reads_flags();
                ctx.encode_instruction(inst, &func_expanded.name, abi)?;
            }
            let block_end = ctx.enc.len() as u32;
            if block_end > block_start
                && let Some(ref lpad_label) = block.eh_landing_pad
                && let Some(&kind) = func_expanded.eh_landing_pads.get(lpad_label)
            {
                raw_eh_spans.push((block_start, block_end, lpad_label.clone(), kind as u8));
            }
        }

        let callee_saves_done_offset = ctx.callee_saves_done_offset;
        let saved_gprs: Vec<(u8, i32)> = ctx
            .used_callee_saved
            .iter()
            .filter_map(|&reg| {
                if reg < 16 {
                    let dwarf = hw_gpr_to_dwarf(reg)?;
                    let slot = ctx.callee_slots.get(&reg).copied()?;
                    Some((dwarf, slot))
                } else {
                    None
                }
            })
            .collect();

        let pgo_counters = ctx.pgo_counters.clone();
        let mut lsda_entries: Vec<(u32, u32, u32, u8)> = Vec::new();
        for (start, end, lpad_label, kind) in raw_eh_spans {
            if let Some(&lpad_off) = ctx.block_offsets.get(&lpad_label) {
                let lpad_u32 = lpad_off as u32;
                if let Some(prev) = lsda_entries.last_mut()
                    && prev.0 + prev.1 == start
                    && prev.2 == lpad_u32
                    && prev.3 == kind
                {
                    prev.1 = end - prev.0;
                } else {
                    lsda_entries.push((start, end - start, lpad_u32, kind));
                }
            }
        }
        let win64_prolog = ctx.win64_prolog.clone();
        let (code, relocs, shorter) = ctx.finish();
        let moved = |offset: u32| shorter.moved(offset as usize) as u32;
        for (start, len, pad, _) in &mut lsda_entries {
            *len = moved(*start + *len) - moved(*start);
            *start = moved(*start);
            *pad = moved(*pad);
        }
        let eh_details = EncodedEhDetails {
            callee_saves_done_offset: moved(callee_saves_done_offset),
            saved_gprs,
            lsda_entries,
            win64_prolog,
        };
        Ok((code, relocs, pgo_counters, eh_details))
    }
}

/// Where the code that needs a frame starts, see [`early_exit`].
const WITH_FRAME: &str = "$with_frame";

/// A test at the start of a function and what it returns right away.
struct EarlyExit {
    test: Vec<MachineInstruction>,
    /// Goes to [`WITH_FRAME`] unless the function returns.
    branch: MachineInstruction,
    /// The blocks that return and that go on.
    exit: usize,
    rest: usize,
}

/// Whether `func` starts with a test that can be answered without a frame, as
/// many recursive functions do. The prologue comes after it then.
///
/// Unwind tables describe the frame from the start of a function, as they do
/// after the frame is gone at its end. No call is made in either place. The
/// tables of Windows have to match the prologue exactly.
fn early_exit(func: &MachineFunction, ctx: &FunctionEncoding) -> Option<EarlyExit> {
    if ctx.image_format == ObjectFormat::PeCoff {
        return None;
    }
    let [first, second, ..] = func.blocks.as_slice() else {
        return None;
    };
    let at = |label: &str| func.blocks.iter().position(|block| block.label == label);
    let branches = first.instructions.iter().position(|inst| {
        let is_branch = |inst: &MachineInstruction| {
            matches!(
                inst,
                MachineInstruction::Branch { .. } | MachineInstruction::BranchCc { .. }
            )
        };
        is_branch(inst)
    })?;
    let (test, branches) = first.instructions.split_at(branches);
    let (cc, yes, no) = match branches {
        [MachineInstruction::BranchCc { cc, target }] => (*cc, at(target)?, at(&second.label)?),
        [
            MachineInstruction::BranchCc { cc, target },
            MachineInstruction::Branch { target: other },
        ] => (*cc, at(target)?, at(other)?),
        _ => return None,
    };
    let is_exit = |index: usize| {
        let block = &func.blocks[index];
        // Only the test leads there.
        let targets = func.blocks.iter().flat_map(|block| &block.instructions);
        let jumps = targets.filter(|inst| {
            matches!(
                inst,
                MachineInstruction::Branch { target }
                | MachineInstruction::BranchCc { target, .. } if *target == block.label
            )
        });
        let falls_in = index > 0
            && !matches!(
                func.blocks[index - 1].instructions.last(),
                Some(MachineInstruction::Return | MachineInstruction::Branch { .. })
            );
        let code = block
            .instructions
            .strip_suffix(&[MachineInstruction::Return]);
        !block.is_landing_pad
            && jumps.count() + usize::from(falls_in) == 1
            && code.is_some_and(|code| code.len() <= 8 && needs_no_frame(code, ctx))
    };
    let (exit, rest, cc) = if is_exit(yes) {
        (
            yes,
            no,
            crate::opt::branch_opt::BranchOptimizationPass::invert_cc(cc),
        )
    } else if is_exit(no) {
        (no, yes, cc)
    } else {
        return None;
    };
    let is_target = func
        .blocks
        .iter()
        .flat_map(|block| &block.instructions)
        .any(|inst| {
            matches!(
                inst,
                MachineInstruction::Branch { target }
                | MachineInstruction::BranchCc { target, .. } if *target == first.label
            )
        });
    if exit == 0
        || rest == 0
        || exit == rest
        || is_target
        || test.len() > 8
        || !needs_no_frame(test, ctx)
        || !matches!(
            test.last(),
            Some(MachineInstruction::Compare { .. } | MachineInstruction::Test { .. })
        )
    {
        return None;
    }
    Some(EarlyExit {
        test: test.to_vec(),
        branch: MachineInstruction::BranchCc {
            cc,
            target: WITH_FRAME.to_string(),
        },
        exit,
        rest,
    })
}

fn needs_no_frame(code: &[MachineInstruction], ctx: &FunctionEncoding) -> bool {
    code.iter().all(|inst| {
        let mut touched = Vec::new();
        collect_instruction_registers(inst, &mut touched);
        let in_frame = crate::opt::lto::operands_mut(&mut inst.clone())
            .iter()
            .any(|op| matches!(op, MachineOperand::StackSlot(_) | MachineOperand::Symbol(_)));
        crate::opt::save_sinking::is_simple(inst)
            && !in_frame
            && !(touched.iter())
                .any(|reg| matches!(reg, 4 | 5) || ctx.used_callee_saved.contains(reg))
    })
}

/// True when no instruction in `func` mentions a virtual register, i.e. the
/// function has already been through register allocation.
fn function_is_register_allocated(func: &MachineFunction) -> bool {
    func.blocks
        .iter()
        .flat_map(|b| b.instructions.iter())
        .all(|inst| {
            !inst
                .uses()
                .iter()
                .chain(inst.defs().iter())
                .any(|r| matches!(r, MachineRegister::Virtual(_)))
        })
}

impl CodegenBackend for X86_64Backend {
    fn target(&self) -> &TargetDescriptor {
        &self.target
    }

    fn capabilities(&self) -> TargetCapabilities {
        self.capabilities.clone()
    }

    fn set_opt_level(&mut self, opt_level: OptLevel) {
        self.opt_level = opt_level;
    }

    fn set_fast_compile(&mut self, fast_compile: bool) {
        self.fast_compile = fast_compile;
    }

    fn set_pgo(
        &mut self,
        config: PgoConfig,
        profile: Option<ProfileData>,
    ) -> Result<(), CodegenError> {
        X86_64Backend::set_pgo(self, config, profile)
    }

    fn lower_module(&mut self, module: &NativeModule) -> Result<NativeModule, CodegenError> {
        self.lower_module_owned(module.clone())
    }

    fn lower_module_owned(
        &mut self,
        mut lowered: NativeModule,
    ) -> Result<NativeModule, CodegenError> {
        let pipeline_config = if self.fast_compile {
            crate::opt::OptimizationPipelineConfig::for_fast_compile(
                &crate::target_spec::TargetSpec::for_descriptor(self.target.clone()),
            )
        } else {
            crate::opt::OptimizationPipelineConfig::for_target(
                &crate::target_spec::TargetSpec::for_descriptor(self.target.clone()),
            )
        };
        let mut pipeline = OptimizationPipeline::with_config(self.opt_level, pipeline_config);
        pipeline.scheduler = crate::opt::BasicBlockScheduler::with_encoder_scratch(&[
            PhysicalRegister(SCRATCH),
            PhysicalRegister(SCRATCH2),
            PhysicalRegister(16 + FP_SCRATCH),
            PhysicalRegister(16 + FP_SCRATCH2),
        ]);
        pipeline.optimize_module_pre_alloc(&mut lowered)?;

        // PGO (Phase 4): instrument for counter collection (`--pgo=generate`)
        // or apply profile-guided block layout (`--pgo=use=<path>`). Runs
        // after the pre-alloc pipeline (so DCE cannot drop instrumentation)
        // and before register allocation (counters are memory-only and
        // allocation-safe).
        if let Some((config, profile)) = &self.pgo {
            let engine = match profile {
                Some(p) => PgoEngine::with_profile(config.clone(), p.clone()),
                None => PgoEngine::new(config.clone()),
            };
            for func in &mut lowered.functions {
                engine.optimize_function(func)?;
            }
        }

        let reg_file = X86_64RegisterFile::for_os(self.target.operating_system);
        let allocator = LinearScanAllocator::new(&reg_file);

        for func in &mut lowered.functions {
            pipeline.fold_loads(func)?;
            let locals_end = func.stack_size as i32;
            let alloc = allocator.allocate(func).map_err(|e| {
                CodegenError::new(self.target.triple_string(), e.to_string())
                    .with_function(func.name.clone())
            })?;
            pipeline.report.vectorization.vector_register_spills += alloc.vector_spills;
            Self::expand_parallel_moves(func)?;
            pipeline.sink_saves(func, locals_end);
            pipeline.optimize_function_post_alloc(func)?;
        }
        crate::opt::record_last_vectorization_stats(pipeline.report.vectorization.clone());

        Ok(lowered)
    }

    fn generate_function(&mut self, func: &MachineFunction) -> Result<Vec<u8>, CodegenError> {
        Ok(self.encode_function(func)?.0)
    }

    fn generate_function_with_relocations(
        &mut self,
        func: &MachineFunction,
    ) -> Result<(Vec<u8>, Vec<AdobRelocation>), CodegenError> {
        let (code, relocs, _) = self.encode_function(func)?;
        Ok((code, relocs))
    }

    fn emit_object(&mut self, module: &NativeModule) -> Result<AdobObject, CodegenError> {
        // Run allocation defensively, but skip the redundant pass when every
        // function has already been register-allocated (no virtual registers
        // remain): re-lowering would only repeat liveness analysis and spill
        // rewriting over physical-register-only code.
        let lowered = if module.functions.iter().all(function_is_register_allocated) {
            std::borrow::Cow::Borrowed(module)
        } else {
            std::borrow::Cow::Owned(self.lower_module(module)?)
        };

        let mut obj = AdobObject::new(self.target.clone());

        // 1. Text section: function code plus call/symbol relocations.
        let mut text_bytes: Vec<u8> = Vec::new();
        let mut text_relocations: Vec<AdobRelocation> = Vec::new();
        let mut function_symbols: Vec<AdobSymbol> = Vec::new();
        let mut pgo_counters: Vec<String> = Vec::new();
        let mut fn_eh_details: Vec<(String, EncodedEhDetails)> = Vec::new();

        for func in &lowered.functions {
            let func_offset = text_bytes.len() as u64;
            let (code, relocs, counters, eh_details) = self.encode_function_with_eh(func)?;
            pgo_counters.extend(counters);
            fn_eh_details.push((func.name.clone(), eh_details));
            let func_size = code.len() as u64;
            text_bytes.extend_from_slice(&code);
            for mut reloc in relocs {
                reloc.offset += func_offset;
                text_relocations.push(reloc);
            }

            let sym = AdobSymbol::new_defined(
                0,
                func.name.clone(),
                SymbolKind::Function,
                0, // section 0 (.text)
                func_offset,
                func_size,
            )
            .with_binding(SymbolBinding::Global)
            .with_visibility(SymbolVisibility::Default);
            function_symbols.push(sym);

            if func.is_exported {
                obj.add_export(func.name.clone());
            }
        }

        let mut text_sec = AdobSection::new(".text", SectionKind::Text)
            .with_flags(section_flags::READ | section_flags::EXECUTE | section_flags::ALLOC)
            .with_alignment(16)
            .with_data(text_bytes);
        text_sec.relocations = text_relocations;
        obj.add_section(text_sec);

        // 2. Read-only data section (.rodata) for the string pool (with deduplication).
        let mut rodata_symbols: Vec<AdobSymbol> = Vec::new();
        if !lowered.string_pool.is_empty() {
            let mut rodata = Vec::new();
            let mut string_offsets: HashMap<&str, u64> = HashMap::default();
            for (idx, s) in lowered.string_pool.iter().enumerate() {
                let off = if let Some(&existing_off) = string_offsets.get(s.as_str()) {
                    existing_off
                } else {
                    let cur_off = rodata.len() as u64;
                    let s_bytes = s.as_bytes();
                    rodata.extend_from_slice(s_bytes);
                    rodata.push(0); // null terminator
                    string_offsets.insert(s.as_str(), cur_off);
                    cur_off
                };

                let sym = AdobSymbol::new_defined(
                    0,
                    format!("__str_{}", idx),
                    SymbolKind::Object,
                    1, // section 1 (.rodata)
                    off,
                    s.len() as u64 + 1,
                )
                .with_binding(SymbolBinding::Local);
                rodata_symbols.push(sym);
            }

            let rodata_sec = AdobSection::new(".rodata", SectionKind::Rodata)
                .with_flags(section_flags::READ | section_flags::ALLOC)
                .with_alignment(8)
                .with_data(rodata);
            obj.add_section(rodata_sec);
        }

        // 3. Thread-local storage (.tls) section
        let mut tls_symbols: Vec<AdobSymbol> = Vec::new();
        if !lowered.tls_sections.is_empty() {
            let mut tls_data = Vec::new();
            let sec_idx = obj.sections.len() as u32;
            for (name, init_bytes) in &lowered.tls_sections {
                let aligned_off = (tls_data.len() + 7) & !7;
                tls_data.resize(aligned_off, 0);
                let off = tls_data.len() as u64;
                let size = init_bytes.len() as u64;
                tls_data.extend_from_slice(init_bytes);

                let sym =
                    AdobSymbol::new_defined(0, name.clone(), SymbolKind::TLS, sec_idx, off, size)
                        .with_binding(SymbolBinding::Global);
                tls_symbols.push(sym);
            }

            let tls_sec = AdobSection::new(".tls", SectionKind::Tls)
                .with_flags(
                    section_flags::READ
                        | section_flags::WRITE
                        | section_flags::TLS
                        | section_flags::ALLOC,
                )
                .with_alignment(16)
                .with_data(tls_data);
            obj.add_section(tls_sec);
            // Mach-O needs `__thread_vars` descriptors alongside the TLS
            // template; ELF/PE leave this as a no-op.
            super::emit_macho_tlv_descriptors(&mut obj, &lowered);
        }

        // 4. Global / static data sections (.data)
        let mut data_symbols: Vec<AdobSymbol> = Vec::new();
        if !lowered.data_sections.is_empty() {
            let mut data_bytes = Vec::new();
            let sec_idx = obj.sections.len() as u32;
            for (name, init_bytes) in &lowered.data_sections {
                let aligned_off = (data_bytes.len() + 7) & !7;
                data_bytes.resize(aligned_off, 0);
                let off = data_bytes.len() as u64;
                let size = init_bytes.len() as u64;
                data_bytes.extend_from_slice(init_bytes);

                let sym = AdobSymbol::new_defined(
                    0,
                    name.clone(),
                    SymbolKind::Object,
                    sec_idx,
                    off,
                    size,
                )
                .with_binding(SymbolBinding::Global);
                data_symbols.push(sym);
            }

            let data_sec = AdobSection::new(".data", SectionKind::Data)
                .with_flags(section_flags::READ | section_flags::WRITE | section_flags::ALLOC)
                .with_alignment(16)
                .with_data(data_bytes);
            obj.add_section(data_sec);
        }

        // 4.5 PGO instrumentation support (Phase 4, `--pgo=generate`):
        //     counter storage, counter-name strings, and a self-describing
        //     `__pgo_table` of {name_rva, counter_rva} pairs (null-terminated)
        //     that the runtime's `aot_pgo_dump` walks at process exit.
        let mut pgo_symbols: Vec<AdobSymbol> = Vec::new();
        if !pgo_counters.is_empty() {
            // Dedupe (a counter symbol may be referenced once per block while
            // being defined once), preserving first-seen order.
            let mut seen = crate::fast_hash::HashSet::default();
            let counters: Vec<String> = pgo_counters
                .iter()
                .filter(|c| seen.insert((*c).clone()))
                .cloned()
                .collect();

            // .pgocnt: one zeroed qword of counter storage per counter.
            let cnt_sec_idx = obj.sections.len() as u32;
            let mut cnt_bytes = Vec::new();
            for name in &counters {
                let off = cnt_bytes.len() as u64;
                cnt_bytes.extend_from_slice(&0u64.to_le_bytes());
                pgo_symbols.push(
                    AdobSymbol::new_defined(
                        0,
                        name.clone(),
                        SymbolKind::Object,
                        cnt_sec_idx,
                        off,
                        8,
                    )
                    .with_binding(SymbolBinding::Global),
                );
            }
            let cnt_sec = AdobSection::new(".pgocnt", SectionKind::Data)
                .with_flags(section_flags::READ | section_flags::WRITE | section_flags::ALLOC)
                .with_alignment(8)
                .with_data(cnt_bytes);
            obj.add_section(cnt_sec);

            // .pgonames: NUL-terminated counter name strings.
            let names_sec_idx = obj.sections.len() as u32;
            let mut names_bytes = Vec::new();
            for (i, name) in counters.iter().enumerate() {
                let off = names_bytes.len() as u64;
                names_bytes.extend_from_slice(name.as_bytes());
                names_bytes.push(0);
                pgo_symbols.push(
                    AdobSymbol::new_defined(
                        0,
                        format!("__pgo_name_{}", i),
                        SymbolKind::Object,
                        names_sec_idx,
                        off,
                        name.len() as u64 + 1,
                    )
                    .with_binding(SymbolBinding::Local),
                );
            }
            let names_sec = AdobSection::new(".pgonames", SectionKind::Rodata)
                .with_flags(section_flags::READ | section_flags::ALLOC)
                .with_alignment(1)
                .with_data(names_bytes);
            obj.add_section(names_sec);

            // .pgotab: {name_rva, counter_rva} entries + {0,0} terminator.
            // ImageRelative32 keeps the table ASLR-safe with no base relocs.
            let tab_sec_idx = obj.sections.len() as u32;
            let mut tab_bytes = Vec::new();
            let mut tab_relocs = Vec::new();
            for (i, name) in counters.iter().enumerate() {
                let entry_off = tab_bytes.len() as u64;
                tab_bytes.extend_from_slice(&[0u8; 8]);
                tab_relocs.push(AdobRelocation::new(
                    entry_off,
                    0,
                    format!("__pgo_name_{}", i),
                    RelocationKind::ImageRelative32,
                    0,
                ));
                tab_relocs.push(AdobRelocation::new(
                    entry_off + 4,
                    0,
                    name.clone(),
                    RelocationKind::ImageRelative32,
                    0,
                ));
            }
            tab_bytes.extend_from_slice(&[0u8; 8]); // null terminator
            let mut tab_sec = AdobSection::new(".pgotab", SectionKind::Rodata)
                .with_flags(section_flags::READ | section_flags::ALLOC)
                .with_alignment(8)
                .with_data(tab_bytes);
            tab_sec.relocations = tab_relocs;
            obj.add_section(tab_sec);

            pgo_symbols.push(
                AdobSymbol::new_defined(
                    0,
                    "__pgo_table".to_string(),
                    SymbolKind::Object,
                    tab_sec_idx,
                    0,
                    (counters.len() * 8) as u64,
                )
                .with_binding(SymbolBinding::Global),
            );
            pgo_symbols.push(
                AdobSymbol::new_undefined(0, "aot_pgo_dump", SymbolKind::Function)
                    .with_binding(SymbolBinding::Global),
            );
        }

        // 4.6 x86-64 exception-handling tables (`.gcc_except_table` + `.adesh.fde_info`)
        let mut eh_symbols: Vec<AdobSymbol> = Vec::new();
        let mut needs_adesh_personality = false;
        let is_elf = self.target.image_format() == ObjectFormat::Elf;
        let is_pe_x64 = self.target.image_format() == ObjectFormat::PeCoff
            && self.target.architecture == Architecture::X86_64;
        let personality_sym_name = if is_pe_x64 {
            "__adesh_win64_personality"
        } else {
            "__adesh_personality_v0"
        };
        if (is_elf || is_pe_x64) && !fn_eh_details.is_empty() {
            let mut lsda_bytes: Vec<u8> = Vec::new();
            let mut fn_lsda_syms: Vec<Option<String>> = vec![None; fn_eh_details.len()];
            let has_any_lsda = fn_eh_details
                .iter()
                .any(|(_, d)| !d.lsda_entries.is_empty());
            if has_any_lsda {
                let lsda_sec_idx = obj.sections.len() as u32;
                for (idx, (_, details)) in fn_eh_details.iter().enumerate() {
                    if details.lsda_entries.is_empty() {
                        continue;
                    }
                    let aligned_off = (lsda_bytes.len() + 3) & !3;
                    lsda_bytes.resize(aligned_off, 0);
                    let start_off = lsda_bytes.len() as u64;
                    lsda_bytes.extend_from_slice(b"ALSD");
                    lsda_bytes.extend_from_slice(&1u32.to_le_bytes());
                    lsda_bytes
                        .extend_from_slice(&(details.lsda_entries.len() as u32).to_le_bytes());
                    for &(start, len, lpad, kind) in &details.lsda_entries {
                        lsda_bytes.extend_from_slice(&start.to_le_bytes());
                        lsda_bytes.extend_from_slice(&len.to_le_bytes());
                        lsda_bytes.extend_from_slice(&lpad.to_le_bytes());
                        lsda_bytes.push(kind);
                        lsda_bytes.extend_from_slice(&[0u8; 3]);
                    }
                    let end_off = lsda_bytes.len() as u64;
                    let sym_name = format!("__adesh_lsda_{}", idx);
                    eh_symbols.push(
                        AdobSymbol::new_defined(
                            0,
                            sym_name.clone(),
                            SymbolKind::Object,
                            lsda_sec_idx,
                            start_off,
                            end_off - start_off,
                        )
                        .with_binding(SymbolBinding::Local),
                    );
                    fn_lsda_syms[idx] = Some(sym_name);
                    needs_adesh_personality = true;
                }
                let lsda_sec = AdobSection::new(".gcc_except_table", SectionKind::Rodata)
                    .with_flags(section_flags::READ | section_flags::ALLOC)
                    .with_alignment(4)
                    .with_data(lsda_bytes);
                obj.add_section(lsda_sec);
            }

            let mut fde_info = Vec::new();
            fde_info.extend_from_slice(b"AFDE");
            fde_info.extend_from_slice(&2u32.to_le_bytes());
            fde_info.extend_from_slice(&(fn_eh_details.len() as u32).to_le_bytes());
            for (idx, (func_name, details)) in fn_eh_details.iter().enumerate() {
                let name_bytes = func_name.as_bytes();
                fde_info.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
                fde_info.extend_from_slice(name_bytes);
                fde_info.extend_from_slice(&details.callee_saves_done_offset.to_le_bytes());
                fde_info.push(details.saved_gprs.len() as u8);
                for &(dwarf_reg, rbp_slot) in &details.saved_gprs {
                    fde_info.push(dwarf_reg);
                    fde_info.extend_from_slice(&rbp_slot.to_le_bytes());
                }
                if let Some(ref lsda_sym) = fn_lsda_syms[idx] {
                    fde_info.push(1);
                    let lb = lsda_sym.as_bytes();
                    fde_info.extend_from_slice(&(lb.len() as u32).to_le_bytes());
                    fde_info.extend_from_slice(lb);
                    fde_info.push(1);
                    let pb = personality_sym_name.as_bytes();
                    fde_info.extend_from_slice(&(pb.len() as u32).to_le_bytes());
                    fde_info.extend_from_slice(pb);
                } else {
                    fde_info.push(0);
                    fde_info.push(0);
                }
                if let Some(ref wp) = details.win64_prolog {
                    fde_info.push(1);
                    fde_info.push(wp.prolog_size);
                    fde_info.push(wp.frame_reg);
                    fde_info.push(wp.frame_reg_offset);
                    fde_info.extend_from_slice(&(wp.unwind_codes.len() as u16).to_le_bytes());
                    for &code in &wp.unwind_codes {
                        fde_info.extend_from_slice(&code.to_le_bytes());
                    }
                } else {
                    fde_info.push(0);
                }
            }
            let fde_info_sec = AdobSection::new(".adesh.fde_info", SectionKind::Custom)
                .with_flags(0)
                .with_alignment(4)
                .with_data(fde_info);
            obj.add_section(fde_info_sec);
        }

        // 5. Symbols: functions first (preserving module order), then string
        //    literals, then TLS variables, then data symbols, then imports.
        for sym in function_symbols {
            obj.add_symbol(sym);
        }
        for sym in rodata_symbols {
            obj.add_symbol(sym);
        }
        for sym in tls_symbols {
            obj.add_symbol(sym);
        }
        for sym in data_symbols {
            obj.add_symbol(sym);
        }
        for sym in pgo_symbols {
            obj.add_symbol(sym);
        }
        for sym in eh_symbols {
            obj.add_symbol(sym);
        }
        for imp in &lowered.imports {
            obj.add_import(imp.clone());
            let sym = AdobSymbol::new_undefined(0, imp.clone(), SymbolKind::Import)
                .with_binding(SymbolBinding::Global);
            obj.add_symbol(sym);
        }
        if needs_adesh_personality && !lowered.imports.iter().any(|s| s == personality_sym_name) {
            obj.add_import(personality_sym_name.to_string());
            let sym =
                AdobSymbol::new_undefined(0, personality_sym_name.to_string(), SymbolKind::Import)
                    .with_binding(SymbolBinding::Global);
            obj.add_symbol(sym);
        }

        // Windows PE TLS resolution needs an undefined `_tls_index` for the
        // TEB slot load. SysV/ELF initial-exec uses GOTTPOFF and must not
        // invent a PE-only import (it would stay undefined at dynamic link).
        if matches!(self.target.operating_system, OperatingSystem::Windows)
            && !lowered.tls_sections.is_empty()
            && !obj.symbols.iter().any(|s| s.name == "_tls_index")
        {
            let sym = AdobSymbol::new_undefined(0, "_tls_index".to_string(), SymbolKind::Object)
                .with_binding(SymbolBinding::Global);
            obj.add_symbol(sym);
        }

        // 5. Resolve relocation symbol IDs by name (ids are assigned above).
        let name_to_id: HashMap<String, u32> =
            obj.symbols.iter().map(|s| (s.name.clone(), s.id)).collect();
        for sec_name in [".text", ".pgotab", "__thread_vars"] {
            if let Some((_, sec)) = obj.find_section_mut(sec_name) {
                for reloc in &mut sec.relocations {
                    if let Some(&id) = name_to_id.get(&reloc.symbol_name) {
                        reloc.symbol = id;
                    }
                }
            }
        }

        Ok(obj)
    }

    fn generate_assembly(&mut self, module: &NativeModule) -> Result<String, CodegenError> {
        let lowered = if module.functions.iter().all(function_is_register_allocated) {
            std::borrow::Cow::Borrowed(module)
        } else {
            std::borrow::Cow::Owned(self.lower_module(module)?)
        };
        let conv = self.calling_convention();
        Ok(asm_printer::X86_64AsmPrinter::print_module_with_conv(
            &lowered,
            conv.as_ref(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_multiply_reads_the_original_register_without_a_copy() {
        let mut func = MachineFunction::new("checked_product");
        func.entry_block_mut().instructions = vec![
            MachineInstruction::Move {
                dst: reg(6),
                src: reg(13),
            },
            MachineInstruction::Mul {
                dst: reg(6),
                src: MachineOperand::Immediate(7),
            },
            MachineInstruction::BranchCc {
                cc: ConditionCode::Overflow,
                target: "overflow".into(),
            },
            MachineInstruction::Return,
        ];
        func.create_block("overflow");
        func.blocks[1].push(MachineInstruction::Return);
        let target = TargetDescriptor::from_triple("x86_64-unknown-linux-gnu").unwrap();
        let code = X86_64Backend::new(target).encode_function(&func).unwrap().0;
        // imul rsi,r13,7 followed by jo
        assert!(
            contains_subsequence(&code, &[0x49, 0x6b, 0xf5, 7, 0x70]),
            "{code:02x?}"
        );
    }

    #[test]
    fn adjacent_indexes_use_displacements_only_while_the_source_is_live() {
        use MachineInstruction as I;
        let encode = |distance, clobber, alternate| {
            let mut func = MachineFunction::new("adjacent");
            let mem = MachineOperand::Memory {
                base: MachineRegister::Physical(PhysicalRegister(1)),
                offset: 0,
                index: Some((MachineRegister::Physical(PhysicalRegister(6)), 8)),
            };
            let block = func.entry_block_mut();
            if alternate {
                block.push(I::Compare {
                    lhs: reg(0),
                    rhs: reg(2),
                });
                block.push(I::BranchCc {
                    cc: ConditionCode::Equal,
                    target: "store".into(),
                });
            }
            block.push(I::Move {
                dst: reg(6),
                src: reg(7),
            });
            block.push(I::Add {
                dst: reg(6),
                src: MachineOperand::Immediate(distance),
            });
            block.push(I::Load {
                dst: reg(if clobber { 7 } else { 0 }),
                src: mem.clone(),
                size: 8,
            });
            block.push(I::Compare {
                lhs: reg(0),
                rhs: reg(2),
            });
            block.push(I::BranchCc {
                cc: ConditionCode::Equal,
                target: "done".into(),
            });
            func.create_block("store");
            func.blocks[1].push(I::Store {
                dst: mem,
                src: reg(2),
                size: 8,
            });
            func.create_block("done");
            func.blocks[2].push(I::Return);
            let target = TargetDescriptor::from_triple("x86_64-unknown-linux-gnu").unwrap();
            X86_64Backend::new(target).encode_function(&func).unwrap().0
        };
        // mov rax,[rcx+rdi*8+8] and mov [rcx+rdi*8+8],rdx
        let code = encode(1, false, false);
        assert!(contains_subsequence(&code, &[0x48, 0x8b, 0x44, 0xf9, 8]));
        assert!(contains_subsequence(&code, &[0x48, 0x89, 0x54, 0xf9, 8]));
        for code in [
            encode(1, true, false),
            encode(1, false, true),
            encode(i32::MAX.into(), false, false),
        ] {
            assert!(contains_subsequence(&code, &[0x48, 0x89, 0x14, 0xf1]));
        }
    }

    #[test]
    fn spill_transfers_reject_unsupported_widths() {
        let func = MachineFunction::new("invalid_widths");
        for (register, sizes) in [(0, &[0, 3, 16][..]), (16, &[0, 1, 2, 3, 32][..])] {
            for &size in sizes {
                let mut ctx = new_ctx(&func);
                assert!(!ctx.encode_load(&reg(register), &slot(-16), size));
                assert!(!ctx.encode_store(&slot(-16), &reg(register), size));
            }
        }
    }

    fn reg(r: u8) -> MachineOperand {
        MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(r)))
    }

    fn slot(offset: i32) -> MachineOperand {
        MachineOperand::StackSlot(offset)
    }

    fn new_ctx(func: &MachineFunction) -> FunctionEncoding {
        FunctionEncoding::new(func, &SystemVX64CallingConvention, ObjectFormat::Elf)
    }

    fn contains_subsequence(haystack: &[u8], needle: &[u8]) -> bool {
        haystack
            .windows(needle.len())
            .any(|window| window == needle)
    }

    /// The image format decides how a symbol address is materialized, and
    /// guessing wrong breaks a Mach-O link rather than the machine code: dyld
    /// refuses to rebase a pointer inside `__TEXT`, so the `movabs` form fails
    /// with LNK009 there while PE and ELF need it. Pinning both arms keeps a
    /// refactor from collapsing them back into one.
    #[test]
    fn a_symbol_address_is_pc_relative_only_on_mach_o() {
        let func = MachineFunction::new("symbol_addr");
        let encode = |image_format| {
            let mut ctx = FunctionEncoding::new(&func, &SystemVX64CallingConvention, image_format);
            ctx.encode_instruction(
                &MachineInstruction::Move {
                    dst: reg(0),
                    src: MachineOperand::Symbol("__str_0".to_string()),
                },
                "symbol_addr",
                "sysv",
            )
            .expect("mov reg, symbol is encodable on every image format");
            (ctx.enc.buffer.clone(), ctx.relocations.clone())
        };

        let (bytes, relocs) = encode(ObjectFormat::MachO);
        assert_eq!(
            bytes,
            vec![0x48, 0x8D, 0x05, 0x00, 0x00, 0x00, 0x00],
            "lea rax, [rip + disp32] — the address is final at link time, so the \
             image carries no dynamic fixup for it"
        );
        assert_eq!(relocs.len(), 1, "only the displacement is link-time data");
        assert_eq!(relocs[0].kind, RelocationKind::PcRelative32);
        assert_eq!(relocs[0].offset, 3, "the disp32 is the tail of the lea");
        assert_eq!(
            relocs[0].addend, -4,
            "a PC-relative displacement is measured from the end of the instruction"
        );

        for (image_format, name) in [(ObjectFormat::PeCoff, "PE"), (ObjectFormat::Elf, "ELF")] {
            let (bytes, relocs) = encode(image_format);
            assert_eq!(
                bytes.len(),
                10,
                "{name} keeps the 10-byte movabs rax, imm64"
            );
            assert_eq!(&bytes[..2], &[0x48, 0xB8], "{name} form is REX.W + B8+r");
            assert_eq!(
                relocs[0].kind,
                RelocationKind::Absolute64,
                "{name} records an absolute word itself (a base reloc, or a fixed-base image)"
            );
            assert_eq!(
                relocs[0].offset, 2,
                "the immediate is the tail of the movabs"
            );
        }
    }

    /// E2: `shl rcx, cl`-style shifts must not destroy the result when the
    /// destination is RCX (the count register). The destination is saved in
    /// R11, shifted there, and moved back into RCX.
    #[test]
    fn shift_by_register_into_rcx_preserves_the_result() {
        let func = MachineFunction::new("shift_rcx");
        let mut ctx = new_ctx(&func);

        // shl rcx, rsi
        assert!(ctx.encode_shift(ShiftOp::Shl, &reg(1), &reg(6)));
        assert_eq!(
            ctx.enc.buffer,
            vec![
                0x49, 0x89, 0xCB, // mov r11, rcx  (save the destination value)
                0x48, 0x89, 0xF1, // mov rcx, rsi  (count -> CL)
                0x49, 0xD3, 0xE3, // shl r11, cl   (shift the saved copy)
                0x4C, 0x89, 0xD9, // mov rcx, r11  (result back into RCX)
            ]
        );
    }

    /// E2: when the destination is the RCX save register (R11) itself, a
    /// different save register (RAX) must be used.
    #[test]
    fn shift_by_register_into_scratch2_uses_another_save_register() {
        let func = MachineFunction::new("shift_r11");
        let mut ctx = new_ctx(&func);

        // shl r11, rsi
        assert!(ctx.encode_shift(ShiftOp::Shl, &reg(SCRATCH2), &reg(6)));
        assert_eq!(
            ctx.enc.buffer,
            vec![
                0x48, 0x89, 0xC8, // mov rax, rcx
                0x48, 0x89, 0xF1, // mov rcx, rsi
                0x49, 0xD3, 0xE3, // shl r11, cl
                0x48, 0x89, 0xC1, // mov rcx, rax
            ]
        );
    }

    /// E2 (regression): an ordinary destination keeps the original
    /// save/shift/restore sequence.
    #[test]
    fn shift_by_register_general_case_unchanged() {
        let func = MachineFunction::new("shift_rdx");
        let mut ctx = new_ctx(&func);

        // shl rdx, rsi
        assert!(ctx.encode_shift(ShiftOp::Shl, &reg(2), &reg(6)));
        assert_eq!(
            ctx.enc.buffer,
            vec![
                0x49, 0x89, 0xCB, // mov r11, rcx
                0x48, 0x89, 0xF1, // mov rcx, rsi
                0x48, 0xD3, 0xE2, // shl rdx, cl
                0x4C, 0x89, 0xD9, // mov rcx, r11
            ]
        );
    }

    /// E5: a spilled (stack-slot) MUL destination round-trips through R10.
    #[test]
    fn spilled_mul_destination_round_trips_through_scratch() {
        let func = MachineFunction::new("spill_mul");
        let mut ctx = new_ctx(&func);

        assert!(ctx.encode_mul(&slot(-8), &reg(1)));
        assert_eq!(
            ctx.enc.buffer,
            vec![
                0x4C, 0x8B, 0x55, 0xF8, // mov r10, [rbp - 8]
                0x4C, 0x0F, 0xAF, 0xD1, // imul r10, rcx
                0x4C, 0x89, 0x55, 0xF8, // mov [rbp - 8], r10
            ]
        );
    }

    /// E5: a spilled DIV destination is loaded first, divided in RAX/RDX, and
    /// the quotient is stored back out of R11.
    #[test]
    fn spilled_div_destination_round_trips_through_scratch() {
        let func = MachineFunction::new("spill_div");
        let mut ctx = new_ctx(&func);

        assert!(ctx.encode_divmod(false, false, &slot(-16), &reg(7)));
        assert_eq!(
            ctx.enc.buffer,
            vec![
                0x4C, 0x8B, 0x5D, 0xF0, // mov r11, [rbp - 16]  (dividend)
                0x4C, 0x89, 0xD8, // mov rax, r11
                0x48, 0x99, // cqo
                0x48, 0xF7, 0xFF, // idiv rdi
                0x49, 0x89, 0xC3, // mov r11, rax        (quotient)
                0x4C, 0x89, 0x5D, 0xF0, // mov [rbp - 16], r11
            ]
        );
    }

    /// E5: a spilled shift destination is loaded into R10, shifted, stored.
    #[test]
    fn spilled_shift_destination_round_trips_through_scratch() {
        let func = MachineFunction::new("spill_shl");
        let mut ctx = new_ctx(&func);

        assert!(ctx.encode_shift(ShiftOp::Shl, &slot(-8), &reg(6)));
        assert_eq!(
            ctx.enc.buffer,
            vec![
                0x4C, 0x8B, 0x55, 0xF8, // mov r10, [rbp - 8]
                0x49, 0x89, 0xCB, // mov r11, rcx
                0x48, 0x89, 0xF1, // mov rcx, rsi
                0x49, 0xD3, 0xE2, // shl r10, cl
                0x4C, 0x89, 0xD9, // mov rcx, r11
                0x4C, 0x89, 0x55, 0xF8, // mov [rbp - 8], r10
            ]
        );
    }

    #[test]
    fn jumps_are_as_short_as_their_distance_allows() {
        // Three jumps around `gap` bytes, the last of them back to the start.
        let encode = |gap: usize| {
            let mut code = vec![0x0F, 0x84, 0, 0, 0, 0, 0xE9, 0, 0, 0, 0];
            code.resize(11 + gap, 0x90);
            code.extend([0x0F, 0x8C, 0, 0, 0, 0]);
            let fixup = |disp_offset, target: &str| BranchFixup {
                disp_offset,
                next_offset: disp_offset + 4,
                target: target.into(),
            };
            let end = code.len();
            let fixups = [fixup(2, "end"), fixup(7, "end"), fixup(end - 4, "start")];
            let mut blocks = HashMap::default();
            blocks.insert("end".to_string(), end);
            blocks.insert("start".to_string(), 0);
            let short = ShortJumps::find(&code, &fixups, &blocks);
            short.apply(&mut code);
            assert_eq!(code.len(), short.moved(end));
            (code, short.ends.len())
        };
        let (code, short) = encode(10);
        assert_eq!((code.len(), short), (16, 3));
        assert_eq!([code[0], code[2], code[14]], [0x74, 0xEB, 0x7C]);
        // The second jump fits first, which brings the others closer.
        assert_eq!([119, 120, 121, 122].map(|gap| encode(gap).1), [3, 1, 1, 0]);
        // The code around the jumps stays.
        assert!(code[4..14].iter().all(|byte| *byte == 0x90));
    }

    /// E5: a spilled FP destination loads into XMM15, and the spilled source is
    /// read from its slot, so it cannot clobber the destination.
    #[test]
    fn spilled_fp_binop_reads_its_source_from_the_stack() {
        let func = MachineFunction::new("spill_fadd");
        let mut ctx = new_ctx(&func);

        assert!(ctx.encode_fp_binop(FpOp::Add, &slot(-8), &slot(-16), 8));
        let expected = [
            [0xF2, 0x44, 0x0F, 0x10, 0x7D, 0xF8], // movsd xmm15, [rbp - 8]
            [0xF2, 0x44, 0x0F, 0x58, 0x7D, 0xF0], // addsd xmm15, [rbp - 16]
            [0xF2, 0x44, 0x0F, 0x11, 0x7D, 0xF8], // movsd [rbp - 8], xmm15
        ];
        assert_eq!(ctx.enc.buffer, expected.concat());
    }

    /// A constant goes to memory without a register, its sign extended.
    #[test]
    fn constants_are_stored_directly() {
        let func = MachineFunction::new("store_imm");
        let mut ctx = new_ctx(&func);
        let store = |ctx: &mut FunctionEncoding, value| {
            assert!(ctx.encode_store(&slot(-8), &MachineOperand::Immediate(value), 8));
            std::mem::take(&mut ctx.enc.buffer)
        };
        // mov qword [rbp - 8], -2
        let code = store(&mut ctx, -2);
        assert_eq!(code, [0x48, 0xC7, 0x45, 0xF8, 0xFE, 0xFF, 0xFF, 0xFF]);
        // Too large for that form.
        let code = store(&mut ctx, 1 << 40);
        assert_ne!(code[1], 0xC7);
    }

    /// E5 end-to-end: MIR whose arithmetic destinations are spill slots (as
    /// produced under register pressure) must compile and encode.
    #[test]
    fn spilled_destination_forms_are_encodable() {
        let target =
            TargetDescriptor::from_triple("x86_64-unknown-linux-gnu").expect("valid triple");
        let mut backend = X86_64Backend::new(target);

        let mut func = MachineFunction::new("spilled_math");
        func.stack_size = 64;
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Move {
            dst: slot(-8),
            src: MachineOperand::Immediate(100),
        });
        block.push(MachineInstruction::Mul {
            dst: slot(-8),
            src: reg(1),
        });
        block.push(MachineInstruction::Shl {
            dst: slot(-8),
            src: reg(6),
        });
        block.push(MachineInstruction::Div {
            dst: slot(-16),
            src: reg(7),
        });
        block.push(MachineInstruction::Mod {
            dst: slot(-16),
            src: reg(7),
        });
        block.push(MachineInstruction::FAdd {
            dst: slot(-24),
            src: reg(16),
            size: 8,
        });
        block.push(MachineInstruction::Return);

        let code = backend
            .generate_function(&func)
            .expect("spilled destinations must encode");
        assert!(!code.is_empty());
        // Ends with the epilogue `pop rbp; ret`.
        assert_eq!(&code[code.len() - 2..], &[0x5D, 0xC3]);
    }

    /// Item 14: small non-negative immediates use the 5-byte
    /// `mov r32, imm32` form; only values outside u32 keep the 10-byte form.
    #[test]
    fn small_immediates_use_the_32_bit_move_form() {
        let func = MachineFunction::new("imm_forms");
        let mut ctx = new_ctx(&func);

        ctx.encode_move(&reg(0), &MachineOperand::Immediate(7));
        assert_eq!(ctx.enc.buffer, vec![0xB8, 0x07, 0x00, 0x00, 0x00]);
        ctx.enc.buffer.clear();

        // 0xFFFF_FFFF fits in u32 and zero-extends identically.
        ctx.encode_move(&reg(0), &MachineOperand::Immediate(0xFFFF_FFFF));
        assert_eq!(ctx.enc.buffer, vec![0xB8, 0xFF, 0xFF, 0xFF, 0xFF]);
        ctx.enc.buffer.clear();

        // -1 must keep the full sign-extended 64-bit form.
        ctx.encode_move(&reg(0), &MachineOperand::Immediate(-1));
        assert_eq!(
            ctx.enc.buffer,
            vec![0x48, 0xB8, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]
        );
    }

    /// Item 16: a zero materialization uses `xor r, r` (3 bytes) when no
    /// condition test is pending.
    #[test]
    fn zero_immediate_uses_xor_idiom() {
        let func = MachineFunction::new("zero_idiom");
        let mut ctx = new_ctx(&func);

        ctx.encode_move(&reg(2), &MachineOperand::Immediate(0));
        assert_eq!(ctx.enc.buffer, vec![0x48, 0x31, 0xD2]); // xor rdx, rdx
    }

    /// `lea` leaves the overflow flag alone, so a checked multiply needs `imul`.
    #[test]
    fn checked_multiply_by_a_small_constant_sets_the_overflow_flag() {
        for factor in [3, 5, 6, 9, 10] {
            let mut func = MachineFunction::new("checked_mul");
            func.entry_block_mut().instructions = vec![
                MachineInstruction::Mul {
                    dst: reg(0),
                    src: MachineOperand::Immediate(factor),
                },
                MachineInstruction::BranchCc {
                    cc: ConditionCode::Overflow,
                    target: "trap".into(),
                },
                MachineInstruction::Return,
            ];
            func.create_block("trap");
            func.blocks[1].push(MachineInstruction::Return);
            let target =
                TargetDescriptor::from_triple("x86_64-unknown-linux-gnu").expect("valid triple");
            let code = X86_64Backend::new(target)
                .encode_function(&func)
                .expect("encodes")
                .0;
            let has = |bytes: [u8; 2]| code.windows(2).any(|w| w == bytes);
            let is_imul = has([0x0F, 0xAF]) || has([0x48, 0x6B]);
            assert!(is_imul, "imul for factor {factor}: {code:02X?}");
            // With a distance of one byte.
            let is_jo = code.contains(&0x70);
            assert!(is_jo, "jo for factor {factor}: {code:02X?}");
        }
    }

    /// Flags stay live across every instruction up to the branch, not only
    /// across the one right after the compare.
    #[test]
    fn zero_idiom_does_not_clobber_flags_across_a_move() {
        let mut func = MachineFunction::new("zero_flags");
        func.entry_block_mut().instructions = vec![
            MachineInstruction::Compare {
                lhs: reg(0),
                rhs: reg(1),
            },
            MachineInstruction::Move {
                dst: reg(2),
                src: reg(1),
            },
            MachineInstruction::Move {
                dst: reg(6),
                src: MachineOperand::Immediate(0),
            },
            MachineInstruction::BranchCc {
                cc: ConditionCode::Equal,
                target: "done".into(),
            },
            MachineInstruction::Nop,
        ];
        func.create_block("done");
        func.blocks[1].push(MachineInstruction::Return);
        let target =
            TargetDescriptor::from_triple("x86_64-unknown-linux-gnu").expect("valid triple");
        let code = X86_64Backend::new(target)
            .encode_function(&func)
            .expect("encodes")
            .0;
        assert!(
            !code.windows(3).any(|w| w == [0x48, 0x31, 0xF6]),
            "xor rsi, rsi between cmp and jcc: {code:02X?}"
        );
    }

    /// Item 15: `add r, imm8` uses the short 0x83 form.
    #[test]
    fn binop_immediate_uses_imm8_form_when_it_fits() {
        let func = MachineFunction::new("imm8_binop");
        let mut ctx = new_ctx(&func);

        ctx.encode_binop(BinOp::Add, &reg(2), &MachineOperand::Immediate(5));
        assert_eq!(ctx.enc.buffer, vec![0x48, 0x83, 0xC2, 0x05]); // add rdx, 5

        ctx.enc.buffer.clear();
        ctx.encode_binop(BinOp::Add, &reg(2), &MachineOperand::Immediate(1000));
        assert_eq!(
            ctx.enc.buffer,
            vec![0x48, 0x81, 0xC2, 0xE8, 0x03, 0x00, 0x00] // add rdx, 1000
        );
    }

    #[test]
    fn vector_cmp_handles_all_signed_and_float_predicates_and_widths() {
        use crate::opt::VectorType;
        let func = MachineFunction::new("vcmp_forms");
        let mut ctx = new_ctx(&func);
        let xmm0 = reg(16);
        let xmm1 = reg(17);

        // v4i32 LessOrEqual must NOT emit pcmpeqd (66 0F 76).
        ctx.encode_instruction(
            &MachineInstruction::VectorCmp {
                dst: xmm0.clone(),
                src: xmm1.clone(),
                cc: ConditionCode::LessOrEqual,
                vec_type: VectorType::v4i32(),
            },
            "vcmp_forms",
            "sysv64",
        )
        .expect("v4i32 <= encodes");
        let has_sse_op = |buf: &[u8], op: u8| {
            buf.windows(3).any(|w| w == [0x66, 0x0F, op])
                || buf.windows(4).any(|w| {
                    w[0] == 0x66 && (0x40..=0x4F).contains(&w[1]) && w[2] == 0x0F && w[3] == op
                })
        };
        assert!(
            has_sse_op(&ctx.enc.buffer, 0x66),
            "v4i32 <= must emit pcmpgtd, got {:02X?}",
            ctx.enc.buffer
        );
        assert!(
            has_sse_op(&ctx.enc.buffer, 0xEF),
            "v4i32 <= must invert via pxor, got {:02X?}",
            ctx.enc.buffer
        );
        ctx.enc.buffer.clear();

        // v2f64 GreaterOrEqual must emit cmppd (66 0F C2) with imm8=2 (LE) and operands swapped.
        ctx.encode_instruction(
            &MachineInstruction::VectorCmp {
                dst: xmm0.clone(),
                src: xmm1.clone(),
                cc: ConditionCode::GreaterOrEqual,
                vec_type: VectorType::v2f64(),
            },
            "vcmp_forms",
            "sysv64",
        )
        .expect("v2f64 >= encodes");
        assert!(
            ctx.enc.buffer.windows(6).any(|w| {
                w[0] == 0x66
                    && (0x40..=0x4F).contains(&w[1])
                    && w[2] == 0x0F
                    && w[3] == 0xC2
                    && w[5] == 0x02
            }) || ctx
                .enc
                .buffer
                .windows(5)
                .any(|w| w[0] == 0x66 && w[1] == 0x0F && w[2] == 0xC2 && w[4] == 0x02),
            "v2f64 >= must emit cmppd imm=2, got {:02X?}",
            ctx.enc.buffer
        );
        ctx.enc.buffer.clear();

        // v8f32 GreaterThan must emit vcmpps (C4 E1 .. C2 .. 01).
        ctx.encode_instruction(
            &MachineInstruction::VectorCmp {
                dst: xmm0.clone(),
                src: xmm1.clone(),
                cc: ConditionCode::GreaterThan,
                vec_type: VectorType::v8f32(),
            },
            "vcmp_forms",
            "sysv64",
        )
        .expect("v8f32 > encodes");
        assert_eq!(ctx.enc.buffer, vec![0xC4, 0xE1, 0x74, 0xC2, 0xC0, 0x01]);
        ctx.enc.buffer.clear();

        // v2i64 Equal must emit pcmpeqq (66 0F 38 29).
        ctx.encode_instruction(
            &MachineInstruction::VectorCmp {
                dst: xmm0,
                src: xmm1,
                cc: ConditionCode::Equal,
                vec_type: VectorType::v2i64(),
            },
            "vcmp_forms",
            "sysv64",
        )
        .expect("v2i64 == encodes");
        assert_eq!(ctx.enc.buffer, vec![0x66, 0x0F, 0x38, 0x29, 0xC1]);
    }

    #[test]
    fn vector_reduce_add_and_select_preserve_f64_and_256bit_lanes() {
        use crate::opt::VectorType;
        let func = MachineFunction::new("vred_sel_forms");
        let mut ctx = new_ctx(&func);
        let xmm0 = reg(16);
        let xmm1 = reg(17);

        // v2f64 horizontal reduce must use shufpd + addpd (not shufps/addps).
        ctx.encode_instruction(
            &MachineInstruction::VectorReduceAdd {
                dst: xmm0.clone(),
                src: xmm0.clone(),
                vec_type: VectorType::v2f64(),
            },
            "vred_sel_forms",
            "sysv64",
        )
        .expect("v2f64 reduce encodes");
        let has_sse_op = |buf: &[u8], op: u8| {
            buf.windows(3).any(|w| w == [0x66, 0x0F, op])
                || buf.windows(4).any(|w| {
                    w[0] == 0x66 && (0x40..=0x4F).contains(&w[1]) && w[2] == 0x0F && w[3] == op
                })
        };
        assert!(
            has_sse_op(&ctx.enc.buffer, 0xC6),
            "v2f64 reduce must emit shufpd, got {:02X?}",
            ctx.enc.buffer
        );
        assert!(
            has_sse_op(&ctx.enc.buffer, 0x58),
            "v2f64 reduce must emit addpd, got {:02X?}",
            ctx.enc.buffer
        );
        ctx.enc.buffer.clear();

        // v8f32 horizontal reduce must emit vextractf128 (0F 3A 19) first.
        ctx.encode_instruction(
            &MachineInstruction::VectorReduceAdd {
                dst: xmm0.clone(),
                src: xmm0.clone(),
                vec_type: VectorType::v8f32(),
            },
            "vred_sel_forms",
            "sysv64",
        )
        .expect("v8f32 reduce encodes");
        assert!(
            ctx.enc
                .buffer
                .windows(4)
                .any(|w| w[0] == 0xC4 && w[3] == 0x19),
            "v8f32 reduce must emit vextractf128"
        );
        ctx.enc.buffer.clear();

        // 256-bit VectorSelect must emit VEX.256 vpand/vpandn/vpor (never 128-bit pand/pandn/por).
        ctx.encode_instruction(
            &MachineInstruction::VectorSelect {
                dst: xmm0.clone(),
                src: xmm1,
                mask: xmm0.clone(),
                vec_type: VectorType::v8i32(),
            },
            "vred_sel_forms",
            "sysv64",
        )
        .expect("v8i32 select encodes");
        assert!(
            ctx.enc
                .buffer
                .windows(4)
                .any(|w| w[0] == 0xC4 && w[3] == 0xDB),
            "v8i32 select must emit vpand"
        );
        assert!(
            ctx.enc
                .buffer
                .windows(4)
                .any(|w| w[0] == 0xC4 && w[3] == 0xDF),
            "v8i32 select must emit vpandn"
        );
        assert!(
            ctx.enc
                .buffer
                .windows(4)
                .any(|w| w[0] == 0xC4 && w[3] == 0xEB),
            "v8i32 select must emit vpor"
        );
        ctx.enc.buffer.clear();

        // v2f64 VectorBroadcast must emit shufpd (66 0F C6).
        ctx.encode_instruction(
            &MachineInstruction::VectorBroadcast {
                dst: xmm0.clone(),
                src: xmm0,
                vec_type: VectorType::v2f64(),
            },
            "vred_sel_forms",
            "sysv64",
        )
        .expect("v2f64 broadcast encodes");
        assert_eq!(ctx.enc.buffer, vec![0x66, 0x0F, 0xC6, 0xC0, 0x00]);
    }

    #[test]
    fn lea_mul_cmov_and_umul_high_encode_bare_metal_idioms() {
        let func = MachineFunction::new("bare_metal_idioms");
        let mut ctx = new_ctx(&func);
        let r0 = reg(0);
        let r1 = reg(1);

        // Mul r0, 5 -> lea rax, [rax + rax*4] (48 8D 04 80)
        ctx.encode_instruction(
            &MachineInstruction::Mul {
                dst: r0.clone(),
                src: MachineOperand::Immediate(5),
            },
            "bare_metal_idioms",
            "sysv64",
        )
        .expect("mul 5 via lea encodes");
        assert_eq!(ctx.enc.buffer, vec![0x48, 0x8D, 0x04, 0x80]);
        ctx.enc.buffer.clear();

        // CMov Equal r0, r1 -> cmove rax, rcx (48 0F 44 C1)
        ctx.encode_instruction(
            &MachineInstruction::CMov {
                dst: r0.clone(),
                src: r1.clone(),
                cc: ConditionCode::Equal,
            },
            "bare_metal_idioms",
            "sysv64",
        )
        .expect("cmove encodes");
        assert_eq!(ctx.enc.buffer, vec![0x48, 0x0F, 0x44, 0xC1]);
        ctx.enc.buffer.clear();

        // UMulHigh r0, r1 -> mul rcx; mov rax, rdx
        ctx.encode_instruction(
            &MachineInstruction::UMulHigh { dst: r0, src: r1 },
            "bare_metal_idioms",
            "sysv64",
        )
        .expect("umul_high encodes");
        assert_eq!(ctx.enc.buffer, vec![0x48, 0xF7, 0xE1, 0x48, 0x89, 0xD0]);
    }
}
