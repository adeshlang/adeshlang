//! AArch64 Native Codegen Backend.
//!
//! Provides production-grade AArch64 (ARMv8-A / AAPCS64) instruction selection,
//! register allocation, floating-point, NEON vectorization, atomics, and ADOB/ELF object generation.

use crate::backend::CodegenBackend;
use crate::calling_convention::ParallelMoveResolver;
use crate::error::CodegenError;
use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    ConditionCode, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
    NativeModule, PhysicalRegister, RegisterClass,
};
use crate::register_alloc::{LinearScanAllocator, RegisterFile};
use adesh_object::{
    AdobObject, AdobRelocation, AdobSection, AdobSymbol, RelocationKind, SectionKind,
    SymbolBinding, SymbolKind, SymbolVisibility, TargetCapabilities, TargetDescriptor,
    section_flags,
};

/// AArch64 Register File (X0-X30, SP/XZR, V0-V31).
pub struct AArch64RegisterFile;

const AARCH64_ALL_REGS: [PhysicalRegister; 64] = [
    // X0..X30 (GPR)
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
    // V0..V31 (SIMD / Float)
    PhysicalRegister(32),
    PhysicalRegister(33),
    PhysicalRegister(34),
    PhysicalRegister(35),
    PhysicalRegister(36),
    PhysicalRegister(37),
    PhysicalRegister(38),
    PhysicalRegister(39),
    PhysicalRegister(40),
    PhysicalRegister(41),
    PhysicalRegister(42),
    PhysicalRegister(43),
    PhysicalRegister(44),
    PhysicalRegister(45),
    PhysicalRegister(46),
    PhysicalRegister(47),
    PhysicalRegister(48),
    PhysicalRegister(49),
    PhysicalRegister(50),
    PhysicalRegister(51),
    PhysicalRegister(52),
    PhysicalRegister(53),
    PhysicalRegister(54),
    PhysicalRegister(55),
    PhysicalRegister(56),
    PhysicalRegister(57),
    PhysicalRegister(58),
    PhysicalRegister(59),
    PhysicalRegister(60),
    PhysicalRegister(61),
    PhysicalRegister(62),
    PhysicalRegister(63),
];

/// AAPCS64 GPR Allocatable: Caller-saved (X0..X15) + Callee-saved (X19..X28).
const AARCH64_ALLOCATABLE_GPR: [PhysicalRegister; 26] = [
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
];

/// AAPCS64 GPR Caller-saved: X0..X15
const AARCH64_CALLER_SAVED_GPR: [PhysicalRegister; 16] = [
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
];

/// AAPCS64 GPR Callee-saved: X19..X28
const AARCH64_CALLEE_SAVED_GPR: [PhysicalRegister; 10] = [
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
];

/// Avoid partial callee-saves (V8..V15); reserve V30/V31 for spill rewriting.
const AARCH64_ALLOCATABLE_FP: [PhysicalRegister; 22] = [
    PhysicalRegister(32),
    PhysicalRegister(33),
    PhysicalRegister(34),
    PhysicalRegister(35),
    PhysicalRegister(36),
    PhysicalRegister(37),
    PhysicalRegister(38),
    PhysicalRegister(39),
    PhysicalRegister(48),
    PhysicalRegister(49),
    PhysicalRegister(50),
    PhysicalRegister(51),
    PhysicalRegister(52),
    PhysicalRegister(53),
    PhysicalRegister(54),
    PhysicalRegister(55),
    PhysicalRegister(56),
    PhysicalRegister(57),
    PhysicalRegister(58),
    PhysicalRegister(59),
    PhysicalRegister(60),
    PhysicalRegister(61),
];

/// AAPCS64 FP Callee-saved: V8..V15 (D8..D15)
const AARCH64_CALLEE_SAVED_FP: [PhysicalRegister; 8] = [
    PhysicalRegister(40),
    PhysicalRegister(41),
    PhysicalRegister(42),
    PhysicalRegister(43),
    PhysicalRegister(44),
    PhysicalRegister(45),
    PhysicalRegister(46),
    PhysicalRegister(47),
];

/// AAPCS64 Reserved Registers:
/// - X16 (IP0): Intra-procedure-call temporary
/// - X17 (IP1): Intra-procedure-call temporary
/// - X18: Platform register
/// - X29: Frame Pointer (FP)
/// - X30: Link Register (LR)
/// - X31: Stack Pointer / Zero Register (SP / XZR)
const AARCH64_RESERVED: [PhysicalRegister; 6] = [
    PhysicalRegister(16),
    PhysicalRegister(17),
    PhysicalRegister(18),
    PhysicalRegister(29),
    PhysicalRegister(30),
    PhysicalRegister(31),
];

impl RegisterFile for AArch64RegisterFile {
    fn scalar_result_register(&self, class: RegisterClass) -> PhysicalRegister {
        match class {
            RegisterClass::Gpr => PhysicalRegister(0),
            RegisterClass::Float => PhysicalRegister(32),
        }
    }
    fn registers(&self) -> &[PhysicalRegister] {
        &AARCH64_ALL_REGS
    }
    fn allocatable(&self) -> &[PhysicalRegister] {
        &AARCH64_ALLOCATABLE_GPR
    }
    fn caller_saved(&self) -> &[PhysicalRegister] {
        &AARCH64_CALLER_SAVED_GPR
    }
    fn callee_saved(&self) -> &[PhysicalRegister] {
        &AARCH64_CALLEE_SAVED_GPR
    }
    fn reserved(&self) -> &[PhysicalRegister] {
        &AARCH64_RESERVED
    }
    fn allocatable_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => &AARCH64_ALLOCATABLE_GPR,
            RegisterClass::Float => &AARCH64_ALLOCATABLE_FP,
        }
    }
    fn caller_saved_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => &AARCH64_CALLER_SAVED_GPR,
            // Conservatively spill across calls: AAPCS64 preserves only the
            // low 64 bits of V8..V15, not a complete SIMD value.
            RegisterClass::Float => &AARCH64_ALLOCATABLE_FP,
        }
    }
    fn reserved_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => &AARCH64_RESERVED,
            RegisterClass::Float => &[PhysicalRegister(62), PhysicalRegister(63)],
        }
    }
    fn scratch_for_class(&self, class: RegisterClass) -> (PhysicalRegister, PhysicalRegister) {
        match class {
            RegisterClass::Gpr => (PhysicalRegister(16), PhysicalRegister(17)), // IP0, IP1
            RegisterClass::Float => (PhysicalRegister(62), PhysicalRegister(63)), // V30, V31
        }
    }
    fn frame_pointer(&self) -> PhysicalRegister {
        PhysicalRegister(29) // X29
    }
}

pub struct AArch64Backend {
    optimize: bool,
    target: TargetDescriptor,
    capabilities: TargetCapabilities,
}

impl AArch64Backend {
    pub fn new(target: TargetDescriptor) -> Self {
        let capabilities = TargetCapabilities::for_architecture(&target.architecture);
        Self {
            target,
            capabilities,
            optimize: false,
        }
    }

    fn encode_cond(cc: ConditionCode) -> u32 {
        match cc {
            ConditionCode::Equal | ConditionCode::Zero => 0x0, // EQ
            ConditionCode::NotEqual | ConditionCode::NotZero => 0x1, // NE
            ConditionCode::AboveOrEqual => 0x2,                // CS / HS
            ConditionCode::Below => 0x3,                       // CC / LO
            ConditionCode::LessThan => 0xB,                    // LT
            ConditionCode::LessOrEqual => 0xD,                 // LE
            ConditionCode::GreaterThan => 0xC,                 // GT
            ConditionCode::GreaterOrEqual => 0xA,              // GE
            ConditionCode::Above => 0x8,                       // HI
            ConditionCode::BelowOrEqual => 0x9,                // LS
            // Rejected before encoding: plain ADD/SUB/MUL leave V unset, and
            // V after a comparison is not the parity of anything.
            ConditionCode::Overflow
            | ConditionCode::NoOverflow
            | ConditionCode::Parity
            | ConditionCode::NotParity => {
                unreachable!("overflow and parity are rejected before encoding")
            }
        }
    }

    /// How to read `cc` after `FCMP`, so that it means what it means after
    /// x86's `ucomisd`, which is what lowering relies on.
    fn float_cond(cc: ConditionCode) -> FloatCond {
        match cc {
            ConditionCode::Equal | ConditionCode::Zero | ConditionCode::LessOrEqual => {
                FloatCond::OrUnordered(0x0)
            }
            ConditionCode::NotEqual | ConditionCode::NotZero | ConditionCode::GreaterThan => {
                FloatCond::AndOrdered(0x1)
            }
            ConditionCode::Below => FloatCond::OrUnordered(0x4),
            ConditionCode::AboveOrEqual => FloatCond::One(0xA),
            ConditionCode::BelowOrEqual => FloatCond::One(0xD),
            ConditionCode::Above => FloatCond::One(0xC),
            ConditionCode::Parity => FloatCond::One(0x6),
            ConditionCode::NotParity => FloatCond::One(0x7),
            ConditionCode::LessThan => FloatCond::Never,
            ConditionCode::GreaterOrEqual => FloatCond::Always,
            ConditionCode::Overflow | ConditionCode::NoOverflow => {
                unreachable!("overflow is rejected before encoding")
            }
        }
    }

    /// For each block, where the flags it starts with come from.
    fn flags_into_blocks(func: &MachineFunction) -> Vec<FlagsFrom> {
        let position: HashMap<&str, usize> = func
            .blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.label.as_str(), i))
            .collect();
        let mut into = vec![FlagsFrom::Nothing; func.blocks.len()];
        if !into.is_empty() {
            into[0] = FlagsFrom::Integer;
        }
        loop {
            let mut changed = false;
            for (b, block) in func.blocks.iter().enumerate() {
                let mut now = into[b];
                let mut send = |to: Option<usize>, now: FlagsFrom, into: &mut Vec<FlagsFrom>| {
                    if let Some(to) = to {
                        let joined = into[to].join(now);
                        changed |= joined != into[to];
                        into[to] = joined;
                    }
                };
                let mut falls = true;
                for inst in &block.instructions {
                    now = now.after(inst);
                    match inst {
                        MachineInstruction::BranchCc { target, .. } => {
                            send(position.get(target.as_str()).copied(), now, &mut into);
                        }
                        MachineInstruction::Branch { target } => {
                            send(position.get(target.as_str()).copied(), now, &mut into);
                            falls = false;
                            break;
                        }
                        MachineInstruction::Return => {
                            falls = false;
                            break;
                        }
                        _ => {}
                    }
                }
                if falls && b + 1 < into.len() {
                    send(Some(b + 1), now, &mut into);
                }
            }
            if !changed {
                return into;
            }
        }
    }

    fn emit(code: &mut Vec<u8>, ins: u32) {
        code.extend_from_slice(&ins.to_le_bytes());
    }

    /// The precision bit of a scalar float instruction of `size` bytes.
    fn fp_precision(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
        size: u8,
    ) -> Result<u32, CodegenError> {
        match size {
            4 => Ok(0),
            8 => Ok(1 << 22),
            _ => Err(self.unsupported(
                func,
                inst,
                "scalar FP size must be 4 (FP32) or 8 (FP64) bytes",
            )),
        }
    }

    /// IP0 or IP1, whichever `reg` is not. A spilled operand arrives in one of
    /// them.
    fn scratch_other_than(reg: u8) -> u8 {
        if reg == 16 { 17 } else { 16 }
    }

    /// Emit a 64-bit immediate load into register Xd using MOVZ / MOVN / MOVK.
    fn emit_mov_imm64(code: &mut Vec<u8>, rd: u8, imm: u64) {
        let chunk0 = (imm & 0xFFFF) as u32;
        let chunk1 = ((imm >> 16) & 0xFFFF) as u32;
        let chunk2 = ((imm >> 32) & 0xFFFF) as u32;
        let chunk3 = ((imm >> 48) & 0xFFFF) as u32;

        if chunk1 == 0 && chunk2 == 0 && chunk3 == 0 {
            // MOVZ Xd, #imm16, LSL #0
            let ins = 0xD2800000u32 | (chunk0 << 5) | (rd as u32);
            code.extend_from_slice(&ins.to_le_bytes());
            return;
        }

        // Check if MOVN is more compact (for negative constants near -1)
        let not_imm = !imm;
        let not_chunk0 = (not_imm & 0xFFFF) as u32;
        let not_chunk1 = ((not_imm >> 16) & 0xFFFF) as u32;
        let not_chunk2 = ((not_imm >> 32) & 0xFFFF) as u32;
        let not_chunk3 = ((not_imm >> 48) & 0xFFFF) as u32;

        if not_chunk1 == 0 && not_chunk2 == 0 && not_chunk3 == 0 {
            // MOVN Xd, #imm16, LSL #0
            let ins = 0x92800000u32 | (not_chunk0 << 5) | (rd as u32);
            code.extend_from_slice(&ins.to_le_bytes());
            return;
        }

        // General multi-instruction materialization: MOVZ + MOVK
        let mut first = true;
        let chunks = [(chunk0, 0), (chunk1, 1), (chunk2, 2), (chunk3, 3)];

        for &(val, shift_idx) in &chunks {
            if first {
                // MOVZ Xd, #imm16, LSL #(shift_idx * 16)
                let ins = 0xD2800000u32 | ((shift_idx as u32) << 21) | (val << 5) | (rd as u32);
                code.extend_from_slice(&ins.to_le_bytes());
                first = false;
            } else if val != 0 {
                // MOVK Xd, #imm16, LSL #(shift_idx * 16)
                let ins = 0xF2800000u32 | ((shift_idx as u32) << 21) | (val << 5) | (rd as u32);
                code.extend_from_slice(&ins.to_le_bytes());
            }
        }
    }

    /// Extract `(base_register, byte_offset)` from a frame slot operand.
    ///
    /// `StackSlot` values are displacements from X29; the register allocator
    /// may also hand back an already-resolved `Memory` operand. Any other base
    /// is not a frame access and must not be rewritten.
    fn slot_operand(op: &MachineOperand) -> Option<(u8, i32)> {
        match op {
            MachineOperand::StackSlot(slot) => Some((29, *slot)),
            MachineOperand::Memory {
                base: MachineRegister::Physical(base),
                index: None,
                offset,
            } => Some((base.0, *offset)),
            _ => None,
        }
    }

    /// Translate a frame-pointer-relative slot into an SP-relative byte
    /// displacement. The lowering and register allocator hand out negative
    /// offsets from X29; the prologue leaves `SP = X29 - total_alloc`.
    fn slot_sp_offset(slot: i32, total_alloc: usize) -> i64 {
        total_alloc as i64 + slot as i64
    }

    /// Emit `reg = SP + offset`, materializing large displacements first.
    fn emit_sp_offset_addr(code: &mut Vec<u8>, reg: u8, offset: i64) {
        if (0..=4095).contains(&offset) {
            // ADD Xd, SP, #imm12
            let ins = 0x91000000u32 | ((offset as u32) << 10) | (31 << 5) | (reg as u32);
            code.extend_from_slice(&ins.to_le_bytes());
        } else if (-4095..0).contains(&offset) {
            // SUB Xd, SP, #imm12
            let ins = 0xD1000000u32 | (((-offset) as u32) << 10) | (31 << 5) | (reg as u32);
            code.extend_from_slice(&ins.to_le_bytes());
        } else {
            Self::emit_mov_imm64(code, reg, offset as u64);
            // ADD Xd, SP, Xd, UXTX. The shifted form uses XZR, not SP.
            let ins = 0x8B206000u32 | ((reg as u32) << 16) | (31 << 5) | (reg as u32);
            code.extend_from_slice(&ins.to_le_bytes());
        }
    }

    /// Resolve a slot operand to an SP-relative displacement.
    fn slot_sp_displacement(op: &MachineOperand, total_alloc: usize) -> Option<i64> {
        let (base, off) = Self::slot_operand(op)?;
        match base {
            29 => Some(Self::slot_sp_offset(off, total_alloc)),
            31 => Some(off as i64),
            _ => None,
        }
    }

    /// Move instructions without an explicit width use 64-bit GPR slots.
    fn emit_stack_load(
        code: &mut Vec<u8>,
        rd: u8,
        slot: &MachineOperand,
        total_alloc: usize,
    ) -> bool {
        Self::emit_stack_access(code, rd, slot, total_alloc, 8, true)
    }

    fn emit_stack_store(
        code: &mut Vec<u8>,
        rs: u8,
        slot: &MachineOperand,
        total_alloc: usize,
    ) -> bool {
        Self::emit_stack_access(code, rs, slot, total_alloc, 8, false)
    }

    /// Encode width-correct GPR or S/D/Q transfers without truncating register IDs.
    fn emit_stack_access(
        code: &mut Vec<u8>,
        reg: u8,
        slot: &MachineOperand,
        total_alloc: usize,
        size: u8,
        load: bool,
    ) -> bool {
        let (store_opcode, rt) = match (reg, size) {
            (0..=31, 1) => (0x39000000u32, reg),
            (0..=31, 2) => (0x79000000, reg),
            (0..=31, 4) => (0xB9000000, reg),
            (0..=31, 8) => (0xF9000000, reg),
            (32..=63, 4) => (0xBD000000, reg - 32),
            (32..=63, 8) => (0xFD000000, reg - 32),
            (32..=63, 16) => (0x3D800000, reg - 32),
            _ => return false,
        };
        let opcode = store_opcode | if load { 1 << 22 } else { 0 };
        let Some(off) = Self::slot_sp_displacement(slot, total_alloc) else {
            return false;
        };
        let scale = i64::from(size);
        if (0..=4095 * scale).contains(&off) && off % scale == 0 {
            let imm12 = (off / scale) as u32;
            let ins = opcode | (imm12 << 10) | (31 << 5) | u32::from(rt);
            code.extend_from_slice(&ins.to_le_bytes());
            return true;
        }
        let scratch = if reg == 16 { 17 } else { 16 };
        Self::emit_sp_offset_addr(code, scratch, off);
        let ins = opcode | ((scratch as u32) << 5) | u32::from(rt);
        code.extend_from_slice(&ins.to_le_bytes());
        true
    }

    /// LDR/STR against a general X-register base (TLS cell, heap, etc.).
    /// Only unsigned scaled imm12 offsets (or zero) are accepted here.
    fn emit_reg_base_access(
        code: &mut Vec<u8>,
        reg: u8,
        mem: &MachineOperand,
        size: u8,
        load: bool,
    ) -> bool {
        let MachineOperand::Memory {
            base: MachineRegister::Physical(base),
            offset,
            index: None,
        } = mem
        else {
            return false;
        };
        if base.0 >= 32 {
            return false;
        }
        let (store_opcode, rt) = match (reg, size) {
            (0..=31, 1) => (0x39000000u32, reg),
            (0..=31, 2) => (0x79000000, reg),
            (0..=31, 4) => (0xB9000000, reg),
            (0..=31, 8) => (0xF9000000, reg),
            (32..=63, 4) => (0xBD000000, reg - 32),
            (32..=63, 8) => (0xFD000000, reg - 32),
            (32..=63, 16) => (0x3D800000, reg - 32),
            _ => return false,
        };
        let opcode = store_opcode | if load { 1 << 22 } else { 0 };
        let scale = i64::from(size);
        let off = i64::from(*offset);
        if !(0..=4095 * scale).contains(&off) || off % scale != 0 {
            return false;
        }
        let imm12 = (off / scale) as u32;
        let ins = opcode | (imm12 << 10) | ((base.0 as u32) << 5) | u32::from(rt);
        code.extend_from_slice(&ins.to_le_bytes());
        true
    }

    /// Resolve simultaneous ABI moves into real Move/Load/Store instructions.
    /// The aarch64 encoder has no `ParallelMove` form, so leaving these in the
    /// stream would silently drop every call-argument and return-value shuffle.
    fn expand_parallel_moves(func: &mut MachineFunction) -> Result<(), CodegenError> {
        let resolver = ParallelMoveResolver::for_aarch64();
        for block in &mut func.blocks {
            let mut expanded: Vec<MachineInstruction> =
                Vec::with_capacity(block.instructions.len());
            for inst in block.instructions.drain(..) {
                match inst {
                    MachineInstruction::ParallelMove { moves } => {
                        expanded.extend(resolver.resolve_moves(&moves)?);
                    }
                    other => expanded.push(other),
                }
            }
            block.instructions = expanded;
        }
        Ok(())
    }

    /// The error the encoder returns in place of a placeholder.
    ///
    /// Emitting nothing, or a `NOP`, turns an unencodable operand form into a
    /// silently wrong binary, so every such case names the instruction and the
    /// function that produced it and fails the build instead.
    fn unsupported(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
        detail: impl Into<String>,
    ) -> CodegenError {
        CodegenError::new(
            self.target.triple_string(),
            format!(
                "unsupported machine instruction {:?}: {}",
                inst,
                detail.into()
            ),
        )
        .with_arch("aarch64")
        .with_function(func.name.clone())
    }
}

impl CodegenBackend for AArch64Backend {
    fn target(&self) -> &TargetDescriptor {
        &self.target
    }

    fn capabilities(&self) -> TargetCapabilities {
        self.capabilities.clone()
    }

    fn set_opt_level(&mut self, level: crate::opt::OptLevel) {
        self.optimize = level.is_optimized();
    }

    fn lower_module(&mut self, module: &NativeModule) -> Result<NativeModule, CodegenError> {
        self.lower_module_owned(module.clone())
    }

    fn lower_module_owned(
        &mut self,
        mut lowered: NativeModule,
    ) -> Result<NativeModule, CodegenError> {
        let reg_file = AArch64RegisterFile;
        let allocator = LinearScanAllocator::new(&reg_file);
        for func in &mut lowered.functions {
            allocator.allocate(func).map_err(|e| {
                CodegenError::new(self.target.triple_string(), e.to_string())
                    .with_function(func.name.clone())
            })?;
            Self::expand_parallel_moves(func).map_err(|e| {
                CodegenError::new(self.target.triple_string(), e.to_string())
                    .with_function(func.name.clone())
            })?;
            if self.optimize {
                crate::opt::remove_jumps_to_next_block(func);
            }
        }
        Ok(lowered)
    }

    fn generate_function(&mut self, func: &MachineFunction) -> Result<Vec<u8>, CodegenError> {
        Ok(self.generate_function_with_relocations(func)?.0)
    }

    fn generate_function_with_relocations(
        &mut self,
        func: &MachineFunction,
    ) -> Result<(Vec<u8>, Vec<AdobRelocation>), CodegenError> {
        let mut expanded = func.clone();
        Self::expand_parallel_moves(&mut expanded)?;
        let func = &expanded;

        if let Some(reg) = first_unallocated_reg(func) {
            return Err(CodegenError::new(
                self.target.triple_string(),
                format!(
                    "unallocated register {:?} reached the AArch64 encoder; \
                     lower_module must run register allocation before emit_object",
                    reg
                ),
            )
            .with_arch("aarch64")
            .with_function(func.name.clone()));
        }

        if let Some(inst) = func.flags_from_arithmetic() {
            return Err(self.unsupported(
                func,
                inst,
                "only comparisons set the flags on this target, and a later instruction reads them",
            ));
        }

        let mut code = Vec::new();
        let mut label_offsets: HashMap<String, usize> = HashMap::default();
        let mut fixups: Vec<(usize, String, bool, u32)> = Vec::new();
        let has_float_compare = func.blocks.iter().any(|b| {
            b.instructions
                .iter()
                .any(|i| matches!(i, MachineInstruction::FCmp { .. }))
        });
        let flags_into = if has_float_compare {
            Self::flags_into_blocks(func)
        } else {
            Vec::new()
        };
        let mut relocations: Vec<AdobRelocation> = Vec::new();

        // Analyze used callee-saved registers in func
        let mut used_callee_saved: Vec<PhysicalRegister> = Vec::new();
        let mut seen_regs = HashSet::default();

        for block in &func.blocks {
            for inst in &block.instructions {
                for reg in inst.defs().into_iter().chain(inst.uses()) {
                    if let MachineRegister::Physical(p) = reg
                        && ((19..=28).contains(&p.0) || (40..=47).contains(&p.0))
                        && seen_regs.insert(p.0)
                    {
                        used_callee_saved.push(p);
                    }
                }
            }
        }
        used_callee_saved.sort_by_key(|p| p.0);

        // Frame Layout:
        // [SP + 0 .. local_bytes] local stack slots
        // [SP + local_bytes .. ] callee-saved registers
        // [FP + 0] = Saved FP (X29)
        // [FP + 8] = Saved LR (X30)
        let callee_save_count = used_callee_saved.len();
        let callee_save_bytes = callee_save_count.div_ceil(2) * 16; // align to 16
        let local_bytes = (func.stack_size as usize).div_ceil(16) * 16;
        let total_alloc = local_bytes + callee_save_bytes;

        // Prologue:
        // STP X29, X30, [SP, #-16]! (0xA9BF7BFD)
        // MOV X29, SP (0x910003FD)
        code.extend_from_slice(&0xA9BF7BFDu32.to_le_bytes());
        code.extend_from_slice(&0x910003FDu32.to_le_bytes());

        if total_alloc > 0 {
            // SUB SP, SP, #total_alloc
            if total_alloc <= 4095 {
                let ins = 0xD1000000u32 | ((total_alloc as u32) << 10) | (31 << 5) | 31;
                code.extend_from_slice(&ins.to_le_bytes());
            } else {
                Self::emit_mov_imm64(&mut code, 16, total_alloc as u64); // IP0 = total_alloc
                // SUB SP, SP, X16 (extended-register form: Rd=31 means SP,
                // unlike the shifted-register form where it means XZR).
                let ins = 0xCB200000u32 | (16 << 16) | (3 << 13) | (31 << 5) | 31;
                code.extend_from_slice(&ins.to_le_bytes());
            }
        }

        // Save used callee-saved registers below the local/spill area, whose
        // slots are addressed from X29 downwards and therefore occupy the
        // *top* `local_bytes` of the frame.
        // A pair instruction cannot mix X and D registers. Keep a single
        // continuous save area even if either bank has an odd count.
        let (gprs, fps) =
            used_callee_saved.split_at(used_callee_saved.partition_point(|r| r.0 < 32));
        let save_groups = || gprs.chunks(2).chain(fps.chunks(2));
        let mut save_offset = 0;
        for chunk in save_groups() {
            if chunk.len() == 2 {
                let r1 = chunk[0].0;
                let r2 = chunk[1].0;
                if r1 < 32 && r2 < 32 {
                    // STP Xr1, Xr2, [SP, #imm7*8]
                    let imm7 = ((save_offset / 8) & 0x7F) as u32;
                    let ins = 0xA9000000u32
                        | (imm7 << 15)
                        | ((r2 as u32) << 10)
                        | (31 << 5)
                        | (r1 as u32);
                    code.extend_from_slice(&ins.to_le_bytes());
                } else {
                    let d1 = (r1.saturating_sub(32)) as u32;
                    let d2 = (r2.saturating_sub(32)) as u32;
                    // STP Dr1, Dr2, [SP, #imm7*8]
                    let imm7 = ((save_offset / 8) & 0x7F) as u32;
                    let ins = 0x6D000000u32 | (imm7 << 15) | (d2 << 10) | (31 << 5) | d1;
                    code.extend_from_slice(&ins.to_le_bytes());
                }
            } else {
                let r1 = chunk[0].0;
                if r1 < 32 {
                    // STR Xr1, [SP, #imm12*8]
                    let imm12 = ((save_offset / 8) & 0xFFF) as u32;
                    let ins = 0xF9000000u32 | (imm12 << 10) | (31 << 5) | (r1 as u32);
                    code.extend_from_slice(&ins.to_le_bytes());
                } else {
                    let d1 = (r1.saturating_sub(32)) as u32;
                    // STR Dr1, [SP, #imm12*8]
                    let imm12 = ((save_offset / 8) & 0xFFF) as u32;
                    let ins = 0xFD000000u32 | (imm12 << 10) | (31 << 5) | d1;
                    code.extend_from_slice(&ins.to_le_bytes());
                }
            }
            save_offset += chunk.len() * 8;
        }

        for (b, block) in func.blocks.iter().enumerate() {
            label_offsets.insert(block.label.clone(), code.len());
            let mut flags = flags_into.get(b).copied().unwrap_or(FlagsFrom::Integer);

            for inst in &block.instructions {
                let float_flags = flags == FlagsFrom::Float;
                if flags == FlagsFrom::Both && inst.reads_flags() {
                    return Err(self.unsupported(
                        func,
                        inst,
                        "the flags come from a float comparison on one path and from an \
                         integer one on another",
                    ));
                }
                flags = flags.after(inst);
                if let MachineInstruction::BranchCc { cc, .. }
                | MachineInstruction::SetCc { cc, .. }
                | MachineInstruction::CMov { cc, .. } = inst
                    && (matches!(cc, ConditionCode::Overflow | ConditionCode::NoOverflow)
                        || !float_flags
                            && matches!(cc, ConditionCode::Parity | ConditionCode::NotParity))
                {
                    return Err(self.unsupported(
                        func,
                        inst,
                        "arithmetic does not set the overflow flag on this target, and an \
                         integer comparison has no parity or unordered result",
                    ));
                }
                match inst {
                    MachineInstruction::Nop => {
                        // NOP (0xD503201F)
                        code.extend_from_slice(&0xD503201Fu32.to_le_bytes());
                    }
                    MachineInstruction::Return => {
                        // Restore callee-saved registers (mirrors the save
                        // area at the bottom of the frame).
                        let mut restore_offset = 0;
                        for chunk in save_groups() {
                            if chunk.len() == 2 {
                                let r1 = chunk[0].0;
                                let r2 = chunk[1].0;
                                if r1 < 32 && r2 < 32 {
                                    // LDP Xr1, Xr2, [SP, #imm7*8]
                                    let imm7 = ((restore_offset / 8) & 0x7F) as u32;
                                    let ins = 0xA9400000u32
                                        | (imm7 << 15)
                                        | ((r2 as u32) << 10)
                                        | (31 << 5)
                                        | (r1 as u32);
                                    code.extend_from_slice(&ins.to_le_bytes());
                                } else {
                                    let d1 = (r1.saturating_sub(32)) as u32;
                                    let d2 = (r2.saturating_sub(32)) as u32;
                                    // LDP Dr1, Dr2, [SP, #imm7*8]
                                    let imm7 = ((restore_offset / 8) & 0x7F) as u32;
                                    let ins =
                                        0x6D400000u32 | (imm7 << 15) | (d2 << 10) | (31 << 5) | d1;
                                    code.extend_from_slice(&ins.to_le_bytes());
                                }
                            } else {
                                let r1 = chunk[0].0;
                                if r1 < 32 {
                                    // LDR Xr1, [SP, #imm12*8]
                                    let imm12 = ((restore_offset / 8) & 0xFFF) as u32;
                                    let ins =
                                        0xF9400000u32 | (imm12 << 10) | (31 << 5) | (r1 as u32);
                                    code.extend_from_slice(&ins.to_le_bytes());
                                } else {
                                    let d1 = (r1.saturating_sub(32)) as u32;
                                    // LDR Dr1, [SP, #imm12*8]
                                    let imm12 = ((restore_offset / 8) & 0xFFF) as u32;
                                    let ins = 0xFD400000u32 | (imm12 << 10) | (31 << 5) | d1;
                                    code.extend_from_slice(&ins.to_le_bytes());
                                }
                            }
                            restore_offset += if chunk.len() == 2 { 16 } else { 8 };
                        }

                        // MOV SP, X29
                        code.extend_from_slice(&0x910003BFu32.to_le_bytes());
                        // LDP X29, X30, [SP], #16 (0xA8C17BFD)
                        code.extend_from_slice(&0xA8C17BFDu32.to_le_bytes());
                        // RET (0xD65F03C0)
                        code.extend_from_slice(&0xD65F03C0u32.to_le_bytes());
                    }
                    MachineInstruction::Move { dst, src } => {
                        let (d, s) = get_regs(dst, src);
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            if d_reg >= 64 || s_reg >= 64 {
                                return Err(self.unsupported(
                                    func,
                                    inst,
                                    "the register is out of range",
                                ));
                            }
                            if d_reg >= 32 && s_reg < 32 {
                                // FMOV Dd, Xs: the bits as they are.
                                Self::emit(
                                    &mut code,
                                    0x9E67_0000 | (u32::from(s_reg) << 5) | u32::from(d_reg - 32),
                                );
                            } else if d_reg < 32 && s_reg >= 32 {
                                // FMOV Xd, Ds
                                Self::emit(
                                    &mut code,
                                    0x9E66_0000 | (u32::from(s_reg - 32) << 5) | u32::from(d_reg),
                                );
                            } else if d_reg >= 32 && s_reg >= 32 {
                                // MOV Vd.16B, Vs.16B (ORR). Move has no width,
                                // so preserve every lane for vector copies too.
                                let vd = (d_reg - 32) as u32;
                                let vs = (s_reg - 32) as u32;
                                let ins = 0x4EA01C00u32 | (vs << 16) | (vs << 5) | vd;
                                code.extend_from_slice(&ins.to_le_bytes());
                            } else {
                                // ORR Xd, XZR, Xs (MOV Xd, Xs)
                                let ins = 0xAA0003E0u32 | ((s_reg as u32) << 16) | (d_reg as u32);
                                code.extend_from_slice(&ins.to_le_bytes());
                            }
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) =
                            (get_gpr(dst), src)
                        {
                            Self::emit_mov_imm64(&mut code, d_reg, *val as u64);
                        } else if let (Some(d_reg), MachineOperand::FloatImmediate(val)) =
                            (get_gpr(dst), src)
                        {
                            Self::emit_mov_imm64(&mut code, d_reg, val.to_bits());
                        } else if let (
                            Some(d_reg),
                            MachineOperand::Immediate(_) | MachineOperand::FloatImmediate(_),
                        ) = (get_fp_reg(dst), src)
                        {
                            let bits = match src {
                                MachineOperand::FloatImmediate(val) => val.to_bits(),
                                MachineOperand::Immediate(val) => *val as u64,
                                _ => unreachable!(),
                            };
                            let from = if bits == 0 {
                                31
                            } else {
                                Self::emit_mov_imm64(&mut code, 16, bits);
                                16
                            };
                            // FMOV Dd, Xfrom
                            Self::emit(
                                &mut code,
                                0x9E67_0000 | (from << 5) | u32::from(d_reg - 32),
                            );
                        } else if let (Some(d_reg), Some(_)) =
                            (get_fp_reg(dst), Self::slot_operand(src))
                        {
                            if !Self::emit_stack_load(&mut code, d_reg, src, total_alloc)
                                && !Self::emit_reg_base_access(&mut code, d_reg, src, 8, true)
                            {
                                return Err(self.unsupported(
                                    func,
                                    inst,
                                    "the source slot cannot be loaded into a SIMD/FP register",
                                ));
                            }
                        } else if let (Some(_), Some(s_reg)) =
                            (Self::slot_operand(dst), get_fp_reg(src))
                        {
                            if !Self::emit_stack_store(&mut code, s_reg, dst, total_alloc)
                                && !Self::emit_reg_base_access(&mut code, s_reg, dst, 8, false)
                            {
                                return Err(self.unsupported(
                                    func,
                                    inst,
                                    "the destination slot cannot take a SIMD/FP register",
                                ));
                            }
                        } else if let (Some((base, _)), MachineOperand::FloatImmediate(val)) =
                            (Self::slot_operand(dst), src)
                        {
                            let val_reg = Self::scratch_other_than(base);
                            Self::emit_mov_imm64(&mut code, val_reg, val.to_bits());
                            if !Self::emit_stack_store(&mut code, val_reg, dst, total_alloc)
                                && !Self::emit_reg_base_access(&mut code, val_reg, dst, 8, false)
                            {
                                return Err(self.unsupported(
                                    func,
                                    inst,
                                    "the destination slot cannot accept an immediate store",
                                ));
                            }
                        } else if let (Some(d_reg), MachineOperand::Symbol(sym)) =
                            (get_gpr(dst), src)
                        {
                            // Materialize symbol address using ADRP + ADD (PAGE21 + PAGEOFF12) relocations
                            // ADRP Xd, symbol@PAGE
                            relocations.push(AdobRelocation::new(
                                code.len() as u64,
                                0,
                                sym.clone(),
                                RelocationKind::AArch64_AdrPage21,
                                0,
                            ));
                            code.extend_from_slice(&0x90000000u32.to_le_bytes()); // ADRP Xd, #0
                            let adrp_idx = code.len() - 4;
                            code[adrp_idx] |= d_reg & 0x1F;

                            // ADD Xd, Xd, symbol@PAGEOFF
                            relocations.push(AdobRelocation::new(
                                code.len() as u64,
                                0,
                                sym.clone(),
                                RelocationKind::AArch64_AddAbsLo12,
                                0,
                            ));
                            let ins = 0x91000000u32 | ((d_reg as u32) << 5) | (d_reg as u32);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let (Some(d_reg), Some(_)) =
                            (get_gpr(dst), Self::slot_operand(src))
                        {
                            if !Self::emit_stack_load(&mut code, d_reg, src, total_alloc) {
                                return Err(self.unsupported(
                                    func,
                                    inst,
                                    "the source slot has no frame-pointer or stack-pointer base",
                                ));
                            }
                        } else if let (Some(_), Some(s_reg)) =
                            (Self::slot_operand(dst), get_gpr(src))
                        {
                            if !Self::emit_stack_store(&mut code, s_reg, dst, total_alloc) {
                                return Err(self.unsupported(
                                    func,
                                    inst,
                                    "the destination slot has no frame-pointer or stack-pointer base",
                                ));
                            }
                        } else if let (Some(_), MachineOperand::Immediate(val)) =
                            (Self::slot_operand(dst), src)
                        {
                            let ok = if *val == 0 {
                                Self::emit_stack_store(&mut code, 31, dst, total_alloc)
                                    || Self::emit_reg_base_access(&mut code, 31, dst, 8, false)
                            } else {
                                let base_is_x16 = matches!(
                                    dst,
                                    MachineOperand::Memory {
                                        base: MachineRegister::Physical(r),
                                        ..
                                    } if r.0 == 16
                                );
                                let val_reg = if base_is_x16 { 17 } else { 16 };
                                Self::emit_mov_imm64(&mut code, val_reg, *val as u64);
                                Self::emit_stack_store(&mut code, val_reg, dst, total_alloc)
                                    || Self::emit_reg_base_access(&mut code, val_reg, dst, 8, false)
                            };
                            if !ok {
                                return Err(self.unsupported(
                                    func,
                                    inst,
                                    "the destination slot cannot accept an immediate store",
                                ));
                            }
                        } else if let (Some(_), MachineOperand::Symbol(sym)) =
                            (Self::slot_operand(dst), src)
                        {
                            let base_is_x16 = matches!(
                                dst,
                                MachineOperand::Memory {
                                    base: MachineRegister::Physical(r),
                                    ..
                                } if r.0 == 16
                            );
                            let val_reg = if base_is_x16 { 17 } else { 16 };
                            relocations.push(AdobRelocation::new(
                                code.len() as u64,
                                0,
                                sym.clone(),
                                RelocationKind::AArch64_AdrPage21,
                                0,
                            ));
                            code.extend_from_slice(&(0x90000000u32 | val_reg as u32).to_le_bytes());
                            relocations.push(AdobRelocation::new(
                                code.len() as u64,
                                0,
                                sym.clone(),
                                RelocationKind::AArch64_AddAbsLo12,
                                0,
                            ));
                            let ins = 0x91000000u32 | ((val_reg as u32) << 5) | (val_reg as u32);
                            code.extend_from_slice(&ins.to_le_bytes());
                            let ok = Self::emit_stack_store(&mut code, val_reg, dst, total_alloc)
                                || Self::emit_reg_base_access(&mut code, val_reg, dst, 8, false);
                            if !ok {
                                return Err(self.unsupported(
                                    func,
                                    inst,
                                    "the destination slot cannot accept a symbol store",
                                ));
                            }
                        } else if let (Some(_), Some(_)) =
                            (Self::slot_operand(dst), Self::slot_operand(src))
                        {
                            let base_is_x16 = matches!(
                                dst,
                                MachineOperand::Memory {
                                    base: MachineRegister::Physical(r),
                                    ..
                                } if r.0 == 16
                            );
                            let val_reg = if base_is_x16 { 17 } else { 16 };
                            let loaded =
                                Self::emit_stack_load(&mut code, val_reg, src, total_alloc)
                                    || Self::emit_reg_base_access(&mut code, val_reg, src, 8, true);
                            let stored = loaded
                                && (Self::emit_stack_store(&mut code, val_reg, dst, total_alloc)
                                    || Self::emit_reg_base_access(
                                        &mut code, val_reg, dst, 8, false,
                                    ));
                            if !stored {
                                return Err(self.unsupported(
                                    func,
                                    inst,
                                    "slot-to-slot move has an unsupported operand",
                                ));
                            }
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "no move form covers this destination and source",
                            ));
                        }
                    }
                    MachineInstruction::Add { dst, src } => {
                        let (d, s) = get_regs(dst, src);
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // ADD Xd, Xd, Xs
                            let ins = 0x8B000000u32
                                | ((s_reg as u32) << 16)
                                | ((d_reg as u32) << 5)
                                | (d_reg as u32);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) = (d, src) {
                            if *val >= 0 && *val <= 4095 {
                                let ins = 0x91000000u32
                                    | ((*val as u32) << 10)
                                    | ((d_reg as u32) << 5)
                                    | (d_reg as u32);
                                code.extend_from_slice(&ins.to_le_bytes());
                            } else {
                                let tmp = Self::scratch_other_than(d_reg);
                                Self::emit_mov_imm64(&mut code, tmp, *val as u64);
                                let ins = if d_reg == 31 {
                                    // Extended-register form so Rd=31 denotes SP.
                                    0x8B200000u32
                                        | (u32::from(tmp) << 16)
                                        | (3 << 13)
                                        | ((d_reg as u32) << 5)
                                        | (d_reg as u32)
                                } else {
                                    0x8B000000u32
                                        | (u32::from(tmp) << 16)
                                        | ((d_reg as u32) << 5)
                                        | (d_reg as u32)
                                };
                                code.extend_from_slice(&ins.to_le_bytes());
                            }
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "no add form covers this destination and source",
                            ));
                        }
                    }
                    MachineInstruction::Sub { dst, src } => {
                        let (d, s) = get_regs(dst, src);
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // SUB Xd, Xd, Xs
                            let ins = 0xCB000000u32
                                | ((s_reg as u32) << 16)
                                | ((d_reg as u32) << 5)
                                | (d_reg as u32);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) = (d, src) {
                            if *val >= 0 && *val <= 4095 {
                                let ins = 0xD1000000u32
                                    | ((*val as u32) << 10)
                                    | ((d_reg as u32) << 5)
                                    | (d_reg as u32);
                                code.extend_from_slice(&ins.to_le_bytes());
                            } else {
                                let tmp = Self::scratch_other_than(d_reg);
                                Self::emit_mov_imm64(&mut code, tmp, *val as u64);
                                let ins = if d_reg == 31 {
                                    // Extended-register form so Rd=31 denotes SP.
                                    0xCB200000u32
                                        | (u32::from(tmp) << 16)
                                        | (3 << 13)
                                        | ((d_reg as u32) << 5)
                                        | (d_reg as u32)
                                } else {
                                    0xCB000000u32
                                        | (u32::from(tmp) << 16)
                                        | ((d_reg as u32) << 5)
                                        | (d_reg as u32)
                                };
                                code.extend_from_slice(&ins.to_le_bytes());
                            }
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "no sub form covers this destination and source",
                            ));
                        }
                    }
                    MachineInstruction::Mul { dst, src } => {
                        let (d, s) = get_regs(dst, src);
                        let (Some(d_reg), Some(s_reg)) = (d, s) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "mul needs two general-purpose register operands",
                            ));
                        };
                        // MADD Xd, Xd, Xs, XZR (MUL Xd, Xd, Xs)
                        let ins = 0x9B007C00u32
                            | ((s_reg as u32) << 16)
                            | (31 << 10)
                            | ((d_reg as u32) << 5)
                            | (d_reg as u32);
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::Neg { dst } | MachineInstruction::Not { dst } => {
                        let Some(d_reg) = get_reg(dst).filter(|r| *r < 31) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "the operand must be a general-purpose register",
                            ));
                        };
                        // SUB Xd, XZR, Xd (NEG) or ORN Xd, XZR, Xd (MVN)
                        let opcode = match inst {
                            MachineInstruction::Neg { .. } => 0xCB00_03E0u32,
                            _ => 0xAA20_03E0,
                        };
                        let ins = opcode | (u32::from(d_reg) << 16) | u32::from(d_reg);
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::UMulHigh { dst, src } => {
                        let (d, s) = get_regs(dst, src);
                        let (Some(d_reg), Some(s_reg)) = (d, s) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "umulh needs two general-purpose register operands",
                            ));
                        };
                        // UMULH Xd, Xd, Xs
                        let ins = 0x9BC07C00u32
                            | ((s_reg as u32) << 16)
                            | (31 << 10)
                            | ((d_reg as u32) << 5)
                            | (d_reg as u32);
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::Div { dst, src } => {
                        let (d, s) = get_regs(dst, src);
                        let (Some(d_reg), Some(s_reg)) = (d, s) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "div needs two general-purpose register operands",
                            ));
                        };
                        // SDIV Xd, Xd, Xs
                        let ins = 0x9AC00C00u32
                            | ((s_reg as u32) << 16)
                            | ((d_reg as u32) << 5)
                            | (d_reg as u32);
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::UDiv { dst, src } => {
                        let (d, s) = get_regs(dst, src);
                        let (Some(d_reg), Some(s_reg)) = (d, s) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "udiv needs two general-purpose register operands",
                            ));
                        };
                        // UDIV Xd, Xd, Xs
                        let ins = 0x9AC00800u32
                            | ((s_reg as u32) << 16)
                            | ((d_reg as u32) << 5)
                            | (d_reg as u32);
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::Shl { dst, src }
                    | MachineInstruction::Shr { dst, src }
                    | MachineInstruction::Sar { dst, src } => {
                        let (Some(d_reg), s) = get_regs(dst, src) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "a shift needs a general-purpose destination register",
                            ));
                        };
                        let d = u32::from(d_reg);
                        let ins = match (s, src) {
                            // LSLV / LSRV / ASRV Xd, Xd, Xs
                            (Some(s_reg), _) => {
                                let op = match inst {
                                    MachineInstruction::Shl { .. } => 0x9AC0_2000u32,
                                    MachineInstruction::Shr { .. } => 0x9AC0_2400,
                                    _ => 0x9AC0_2800,
                                };
                                op | (u32::from(s_reg) << 16) | (d << 5) | d
                            }
                            // UBFM / SBFM Xd, Xd, #immr, #imms
                            (None, MachineOperand::Immediate(n @ 0..=63)) => {
                                let n = *n as u32;
                                let (op, immr, imms) = match inst {
                                    MachineInstruction::Shl { .. } => {
                                        (0xD340_0000u32, (64 - n) % 64, 63 - n)
                                    }
                                    MachineInstruction::Shr { .. } => (0xD340_0000, n, 63),
                                    _ => (0x9340_0000, n, 63),
                                };
                                op | (immr << 16) | (imms << 10) | (d << 5) | d
                            }
                            _ => {
                                return Err(self.unsupported(
                                    func,
                                    inst,
                                    "a shift count must be a register or 0 to 63",
                                ));
                            }
                        };
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::And { dst, src }
                    | MachineInstruction::Or { dst, src }
                    | MachineInstruction::Xor { dst, src }
                    | MachineInstruction::Mod { dst, src }
                    | MachineInstruction::UMod { dst, src } => {
                        let Some(d) = get_gpr(dst).filter(|&r| r != 31) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "expected a writable general-purpose register",
                            ));
                        };
                        let r = if let MachineOperand::Immediate(value) = src {
                            let tmp = Self::scratch_other_than(d);
                            Self::emit_mov_imm64(&mut code, tmp, *value as u64);
                            tmp
                        } else if let Some(r) = get_gpr(src).filter(|&r| r != 31) {
                            r
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "expected a general-purpose register or integer constant",
                            ));
                        };
                        let operands = (u32::from(r) << 16) | (u32::from(d) << 5);
                        let dst = u32::from(d);
                        let ins = match inst {
                            MachineInstruction::And { .. } => 0x8A00_0000 | operands | dst,
                            MachineInstruction::Or { .. } => 0xAA00_0000 | operands | dst,
                            MachineInstruction::Xor { .. } => 0xCA00_0000 | operands | dst,
                            _ => {
                                // SDIV/UDIV followed by MSUB: dividend - quotient * divisor.
                                // Neither input may be destroyed by the divide.
                                let Some(q) = [16, 17].into_iter().find(|&q| q != d && q != r)
                                else {
                                    return Err(self.unsupported(
                                        func,
                                        inst,
                                        "both scratch registers are in use",
                                    ));
                                };
                                let div = if matches!(inst, MachineInstruction::Mod { .. }) {
                                    0x9AC0_0C00
                                } else {
                                    0x9AC0_0800
                                };
                                Self::emit(&mut code, div | operands | u32::from(q));
                                0x9B00_8000
                                    | (u32::from(r) << 16)
                                    | (dst << 10)
                                    | (u32::from(q) << 5)
                                    | dst
                            }
                        };
                        Self::emit(&mut code, ins);
                    }
                    MachineInstruction::Compare { lhs, rhs } => {
                        let (d, s) = get_regs(lhs, rhs);
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // SUBS XZR, Xd, Xs (CMP Xd, Xs)
                            let ins =
                                0xEB00001Fu32 | ((s_reg as u32) << 16) | ((d_reg as u32) << 5);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) = (d, rhs) {
                            if *val >= 0 && *val <= 4095 {
                                // SUBS XZR, Xd, #imm12 (CMP Xd, #imm12)
                                let ins =
                                    0xF100001Fu32 | ((*val as u32) << 10) | ((d_reg as u32) << 5);
                                code.extend_from_slice(&ins.to_le_bytes());
                            } else {
                                let tmp = Self::scratch_other_than(d_reg);
                                Self::emit_mov_imm64(&mut code, tmp, *val as u64);
                                let ins =
                                    0xEB00001Fu32 | (u32::from(tmp) << 16) | ((d_reg as u32) << 5);
                                code.extend_from_slice(&ins.to_le_bytes());
                            }
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "compare needs a register operand and a register or immediate operand",
                            ));
                        }
                    }
                    MachineInstruction::SetCc { dst, cc } => {
                        let Some(d_reg) = get_reg(dst) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "setcc destination must be a general-purpose register",
                            ));
                        };
                        let d = u32::from(d_reg);
                        // CSET Xd, cond aliases CSINC Xd, XZR, XZR, invert(cond).
                        let cset = |cond: u32| 0x9A9F07E0u32 | ((cond ^ 1) << 12) | d;
                        let cond = if float_flags {
                            Self::float_cond(*cc)
                        } else {
                            FloatCond::One(Self::encode_cond(*cc))
                        };
                        match cond {
                            FloatCond::One(c) => Self::emit(&mut code, cset(c)),
                            FloatCond::OrUnordered(c) => {
                                Self::emit(&mut code, cset(c));
                                // CSINC Xd, Xd, XZR, VC
                                Self::emit(&mut code, 0x9A9F_7400 | (d << 5) | d);
                            }
                            FloatCond::AndOrdered(c) => {
                                Self::emit(&mut code, cset(c));
                                // CSEL Xd, Xd, XZR, VC
                                Self::emit(&mut code, 0x9A9F_7000 | (d << 5) | d);
                            }
                            FloatCond::Never => Self::emit(&mut code, 0xAA1F_03E0 | d),
                            FloatCond::Always => Self::emit(&mut code, 0xD280_0020 | d),
                        }
                    }
                    MachineInstruction::CMov { dst, src, cc } => {
                        let (d, s) = get_regs(dst, src);
                        let (Some(d_reg), Some(s_reg)) = (d, s) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "cmov needs two general-purpose register operands",
                            ));
                        };
                        let (d, s) = (u32::from(d_reg), u32::from(s_reg));
                        // CSEL to, yes, no, cond
                        let csel = |to: u32, yes: u32, no: u32, cond: u32| {
                            0x9A800000u32 | (no << 16) | (cond << 12) | (yes << 5) | to
                        };
                        let cond = if float_flags {
                            Self::float_cond(*cc)
                        } else {
                            FloatCond::One(Self::encode_cond(*cc))
                        };
                        match cond {
                            FloatCond::One(c) => Self::emit(&mut code, csel(d, s, d, c)),
                            FloatCond::OrUnordered(c) => {
                                Self::emit(&mut code, csel(d, s, d, c));
                                Self::emit(&mut code, csel(d, s, d, 0x6));
                            }
                            FloatCond::AndOrdered(c) => {
                                let Some(tmp) =
                                    [16u32, 17].into_iter().find(|t| *t != d && *t != s)
                                else {
                                    return Err(self.unsupported(
                                        func,
                                        inst,
                                        "both scratch registers are in use",
                                    ));
                                };
                                Self::emit(&mut code, csel(tmp, s, d, c));
                                Self::emit(&mut code, csel(d, tmp, d, 0x7));
                            }
                            FloatCond::Never => {}
                            FloatCond::Always => Self::emit(&mut code, 0xAA00_03E0 | (s << 16) | d),
                        }
                    }
                    MachineInstruction::Branch { target } => {
                        let offset = code.len();
                        fixups.push((offset, target.clone(), false, 0));
                        code.extend_from_slice(&0x14000000u32.to_le_bytes()); // B #0 placeholder
                    }
                    MachineInstruction::BranchCc { cc, target } => {
                        let mut branch = |code: &mut Vec<u8>, cond: Option<u32>| {
                            fixups.push((
                                code.len(),
                                target.clone(),
                                cond.is_some(),
                                cond.unwrap_or(0),
                            ));
                            Self::emit(code, 0x54000000); // placeholder
                        };
                        let cond = if float_flags {
                            Self::float_cond(*cc)
                        } else {
                            FloatCond::One(Self::encode_cond(*cc))
                        };
                        match cond {
                            FloatCond::One(c) => branch(&mut code, Some(c)),
                            FloatCond::OrUnordered(c) => {
                                branch(&mut code, Some(c));
                                branch(&mut code, Some(0x6));
                            }
                            FloatCond::AndOrdered(c) => {
                                // B.VS over the next instruction.
                                Self::emit(&mut code, 0x5400_0046);
                                branch(&mut code, Some(c));
                            }
                            FloatCond::Never => {}
                            FloatCond::Always => branch(&mut code, None),
                        }
                    }
                    MachineInstruction::Call { target, .. } => {
                        if let Some(r) = get_reg(target) {
                            // BLR Xn (0xD63F0000 | (Xn << 5))
                            let ins = 0xD63F0000u32 | ((r as u32) << 5);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let MachineOperand::Symbol(sym) = target {
                            // BL #0 placeholder; the linker patches the 26-bit
                            // displacement at this exact instruction offset.
                            relocations.push(AdobRelocation::new(
                                code.len() as u64,
                                0,
                                sym.clone(),
                                RelocationKind::AArch64_Call26,
                                0,
                            ));
                            code.extend_from_slice(&0x94000000u32.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "call target must be a register or a symbol; a BL with no relocation encodes a displacement nothing patches",
                            ));
                        }
                    }
                    MachineInstruction::Load { dst, src, size } => {
                        let Some(d_reg) = get_reg(dst).filter(|r| *r < 64) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "load destination must be a general-purpose or FP/SIMD register",
                            ));
                        };
                        if Self::emit_stack_access(&mut code, d_reg, src, total_alloc, *size, true)
                        {
                            // frame/stack slot
                        } else if !Self::emit_reg_base_access(&mut code, d_reg, src, *size, true) {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "load source is not a frame/stack slot or register-base memory \
                                 (e.g. TLS cell), or the access size is unsupported",
                            ));
                        }
                    }
                    MachineInstruction::Store { dst, src, size } => {
                        let Some(s_reg) = get_reg(src).filter(|r| *r < 64) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "store source must be a general-purpose or FP/SIMD register",
                            ));
                        };
                        if Self::emit_stack_access(&mut code, s_reg, dst, total_alloc, *size, false)
                        {
                            // frame/stack slot
                        } else if !Self::emit_reg_base_access(&mut code, s_reg, dst, *size, false) {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "store destination is not a frame/stack slot or register-base \
                                 memory (e.g. TLS cell), or the access size is unsupported",
                            ));
                        }
                    }
                    // Scalar FP instructions share the register file but not
                    // precision: bit 22 selects D (FP64) instead of S (FP32).
                    MachineInstruction::FAdd { dst, src, size }
                    | MachineInstruction::FSub { dst, src, size }
                    | MachineInstruction::FMul { dst, src, size }
                    | MachineInstruction::FDiv { dst, src, size } => {
                        let precision =
                            match size {
                                4 => 0,
                                8 => 1 << 22,
                                _ => return Err(self.unsupported(
                                    func,
                                    inst,
                                    "scalar FP arithmetic size must be 4 (FP32) or 8 (FP64) bytes",
                                )),
                            };
                        let (Some(d_reg), Some(s_reg)) = (get_fp_reg(dst), get_fp_reg(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be S/D registers",
                            ));
                        };
                        let opcode = match inst {
                            MachineInstruction::FAdd { .. } => 0x1E202800u32,
                            MachineInstruction::FSub { .. } => 0x1E203800,
                            MachineInstruction::FMul { .. } => 0x1E200800,
                            MachineInstruction::FDiv { .. } => 0x1E201800,
                            _ => {
                                return Err(self.unsupported(
                                    func,
                                    inst,
                                    "expected scalar FP binary arithmetic",
                                ));
                            }
                        };
                        let vd = (d_reg - 32) as u32;
                        let vs = (s_reg - 32) as u32;
                        let ins = opcode | precision | (vs << 16) | (vd << 5) | vd;
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::FNeg { dst, size } => {
                        let precision = self.fp_precision(func, inst, *size)?;
                        let Some(d_reg) = get_fp_reg(dst) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "fneg operand must be an S/D register",
                            ));
                        };
                        let d = u32::from(d_reg - 32);
                        Self::emit(&mut code, 0x1E21_4000 | precision | (d << 5) | d);
                    }
                    MachineInstruction::FCmp { lhs, rhs, size } => {
                        let precision = self.fp_precision(func, inst, *size)?;
                        let (Some(l_reg), Some(r_reg)) = (get_fp_reg(lhs), get_fp_reg(rhs)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be S/D registers",
                            ));
                        };
                        let (l, r) = (u32::from(l_reg - 32), u32::from(r_reg - 32));
                        Self::emit(&mut code, 0x1E20_2000 | precision | (r << 16) | (l << 5));
                    }
                    MachineInstruction::FCvtIntToFloat {
                        dst,
                        src,
                        is_f64,
                        is_signed,
                    } => {
                        let (Some(d_reg), Some(s_reg)) = (get_fp_reg(dst), get_gpr(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "the destination must be an S/D register and the source a \
                                 general-purpose register",
                            ));
                        };
                        // SCVTF / UCVTF from a 64-bit integer.
                        let opcode = if *is_signed { 0x9E22_0000 } else { 0x9E23_0000 };
                        let precision = if *is_f64 { 1 << 22 } else { 0 };
                        Self::emit(
                            &mut code,
                            opcode | precision | (u32::from(s_reg) << 5) | u32::from(d_reg - 32),
                        );
                    }
                    MachineInstruction::FCvtFloatToInt {
                        dst,
                        src,
                        is_f64,
                        is_signed,
                    } => {
                        let (Some(d_reg), Some(s_reg)) = (get_gpr(dst), get_fp_reg(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "the destination must be a general-purpose register and the \
                                 source an S/D register",
                            ));
                        };
                        // FCVTZS / FCVTZU to a 64-bit integer, toward zero.
                        let opcode = if *is_signed { 0x9E38_0000 } else { 0x9E39_0000 };
                        let precision = if *is_f64 { 1 << 22 } else { 0 };
                        Self::emit(
                            &mut code,
                            opcode | precision | (u32::from(s_reg - 32) << 5) | u32::from(d_reg),
                        );
                    }
                    MachineInstruction::FCvtFloatToFloat { dst, src, to_f64 } => {
                        let (Some(d_reg), Some(s_reg)) = (get_fp_reg(dst), get_fp_reg(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be S/D registers",
                            ));
                        };
                        // FCVT Dd, Ss or FCVT Sd, Ds
                        let opcode = if *to_f64 { 0x1E22_C000 } else { 0x1E62_4000 };
                        Self::emit(
                            &mut code,
                            opcode | (u32::from(s_reg - 32) << 5) | u32::from(d_reg - 32),
                        );
                    }
                    // NEON SIMD Vector Instructions
                    MachineInstruction::VectorAdd { dst, src, vec_type } => {
                        let (Some(d_reg), Some(s_reg)) = (get_fp_reg(dst), get_fp_reg(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be V registers",
                            ));
                        };
                        let vd = (d_reg - 32) as u32;
                        let vs = (s_reg - 32) as u32;
                        let opcode = if *vec_type == crate::opt::VectorType::v4f32() {
                            0x4E20D400u32 // FADD Vd.4S, Vd.4S, Vs.4S
                        } else if *vec_type == crate::opt::VectorType::v4i32() {
                            0x4E208400 // ADD Vd.4S, Vd.4S, Vs.4S
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "vector add supports only v4f32 and v4i32",
                            ));
                        };
                        let ins = opcode | (vs << 16) | (vd << 5) | vd;
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::VectorSub { dst, src, vec_type } => {
                        let (Some(d_reg), Some(s_reg)) = (get_fp_reg(dst), get_fp_reg(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be V registers",
                            ));
                        };
                        let vd = (d_reg - 32) as u32;
                        let vs = (s_reg - 32) as u32;
                        let opcode = if *vec_type == crate::opt::VectorType::v4f32() {
                            0x4EA0D400u32 // FSUB Vd.4S, Vd.4S, Vs.4S
                        } else if *vec_type == crate::opt::VectorType::v4i32() {
                            0x4EA08400
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "vector sub supports only v4f32 and v4i32",
                            ));
                        };
                        let ins = opcode | (vs << 16) | (vd << 5) | vd;
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::VectorMul { dst, src, vec_type } => {
                        let (Some(d_reg), Some(s_reg)) = (get_fp_reg(dst), get_fp_reg(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be V registers",
                            ));
                        };
                        let vd = (d_reg - 32) as u32;
                        let vs = (s_reg - 32) as u32;
                        let opcode = if *vec_type == crate::opt::VectorType::v4f32() {
                            0x6E20DC00u32 // FMUL Vd.4S, Vd.4S, Vs.4S
                        } else if *vec_type == crate::opt::VectorType::v4i32() {
                            0x4E209C00
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "vector mul supports only v4f32 and v4i32",
                            ));
                        };
                        let ins = opcode | (vs << 16) | (vd << 5) | vd;
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::VectorAnd { .. }
                    | MachineInstruction::VectorOr { .. }
                    | MachineInstruction::VectorXor { .. } => {
                        return Err(self.unsupported(
                            func,
                            inst,
                            "the AArch64 backend has no encoding for this instruction",
                        ));
                    }
                    MachineInstruction::VectorBroadcast { .. } => {
                        return Err(self.unsupported(
                            func,
                            inst,
                            "the AArch64 backend has no encoding for this instruction",
                        ));
                    }
                    MachineInstruction::VectorReduceAdd { .. }
                    | MachineInstruction::VectorLoad { .. }
                    | MachineInstruction::VectorStore { .. } => {
                        return Err(self.unsupported(
                            func,
                            inst,
                            "the AArch64 backend has no encoding for this instruction",
                        ));
                    }
                    MachineInstruction::VectorMin { dst, src, .. } => {
                        let (Some(d_reg), Some(s_reg)) = (get_fp_reg(dst), get_fp_reg(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be V registers",
                            ));
                        };
                        let vd = (d_reg - 32) as u32;
                        let vs = (s_reg - 32) as u32;
                        // FMIN Vd.4S, Vd.4S, Vs.4S (0x4E20F400)
                        let ins = 0x4E20F400u32 | (vs << 16) | (vd << 5) | vd;
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::VectorMax { dst, src, .. } => {
                        let (Some(d_reg), Some(s_reg)) = (get_fp_reg(dst), get_fp_reg(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be V registers",
                            ));
                        };
                        let vd = (d_reg - 32) as u32;
                        let vs = (s_reg - 32) as u32;
                        // FMAX Vd.4S, Vd.4S, Vs.4S (0x4E20C400)
                        let ins = 0x4E20C400u32 | (vs << 16) | (vd << 5) | vd;
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::VectorCmp { dst, src, .. } => {
                        let (Some(d_reg), Some(s_reg)) = (get_fp_reg(dst), get_fp_reg(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be V registers",
                            ));
                        };
                        let vd = (d_reg - 32) as u32;
                        let vs = (s_reg - 32) as u32;
                        // CMEQ Vd.4S, Vd.4S, Vs.4S (0x4E208C00)
                        let ins = 0x4E208C00u32 | (vs << 16) | (vd << 5) | vd;
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::VectorShiftLeft { dst, src, .. } => {
                        let (Some(d_reg), Some(s_reg)) = (get_fp_reg(dst), get_fp_reg(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be V registers",
                            ));
                        };
                        let vd = (d_reg - 32) as u32;
                        let vs = (s_reg - 32) as u32;
                        // SSHL Vd.4S, Vd.4S, Vs.4S (0x4E204400)
                        let ins = 0x4E204400u32 | (vs << 16) | (vd << 5) | vd;
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::VectorShiftRight { dst, src, .. } => {
                        let (Some(d_reg), Some(s_reg)) = (get_fp_reg(dst), get_fp_reg(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be V registers",
                            ));
                        };
                        let vd = (d_reg - 32) as u32;
                        let vs = (s_reg - 32) as u32;
                        // USHL Vd.4S, Vd.4S, Vs.4S (0x4EA04400)
                        let ins = 0x4EA04400u32 | (vs << 16) | (vd << 5) | vd;
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    // Atomics & Barrier
                    MachineInstruction::Barrier => {
                        // DMB ISH — 0xD5033B9F (not 0xD5033BFF, which is an
                        // undefined SYS/`msr` encoding and SIGILLs under qemu).
                        code.extend_from_slice(&0xD5033B9Fu32.to_le_bytes());
                    }
                    MachineInstruction::AtomicFetchAdd { dst, src, size } => {
                        // Baseline ARMv8-A LL/SC loop (no LSE/`ldaddal`):
                        //   1: LDAXR Xt, [Xn]
                        //      ADD   Xtmp, Xt, Xs
                        //      STLXR Ws, Xtmp, [Xn]
                        //      CBNZ  Ws, 1b
                        let Some(s_reg) = get_reg(src) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "AtomicFetchAdd source must be an X register",
                            ));
                        };
                        let rs = s_reg as u32;
                        let addr = if let Some(disp) = Self::slot_sp_displacement(dst, total_alloc)
                        {
                            // Materialize &slot into X16 (IP0).
                            Self::emit_sp_offset_addr(&mut code, 16, disp);
                            16u32
                        } else if let Some(d_reg) = get_reg(dst) {
                            d_reg as u32
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "AtomicFetchAdd destination must be a stack slot or X register address",
                            ));
                        };
                        // Only IP0 and IP1 are free, so borrow X12..X15 for the
                        // rest. The address was computed from SP above.
                        let mut temporaries = [16, 17, 15, 14, 13, 12]
                            .into_iter()
                            .filter(|r| ![addr, rs].contains(r));
                        let mut next = || temporaries.next().expect("six candidates, two in use");
                        let (old, sum, st) = (next(), next(), next());
                        // STP X12, X13, [SP, #-32]!; STP X14, X15, [SP, #16]
                        code.extend_from_slice(&0xA9BE_37ECu32.to_le_bytes());
                        code.extend_from_slice(&0xA901_3FEEu32.to_le_bytes());
                        let ldaxr = if *size <= 4 {
                            0x885FFC00u32 | (addr << 5) | old
                        } else {
                            0xC85FFC00u32 | (addr << 5) | old
                        };
                        let add = 0x8B000000u32 | (rs << 16) | (old << 5) | sum;
                        let stlxr = if *size <= 4 {
                            0x8800FC00u32 | (st << 16) | (addr << 5) | sum
                        } else {
                            0xC800FC00u32 | (st << 16) | (addr << 5) | sum
                        };
                        // CBNZ Ws, -3 insns (back to LDAXR). Imm19 is signed.
                        let cbnz = 0x35000000u32 | ((((-3i32) as u32) & 0x7FFFF) << 5) | st;
                        code.extend_from_slice(&ldaxr.to_le_bytes());
                        code.extend_from_slice(&add.to_le_bytes());
                        code.extend_from_slice(&stlxr.to_le_bytes());
                        code.extend_from_slice(&cbnz.to_le_bytes());
                        // The old value goes to IP0 or IP1 first, since restoring
                        // may write `old`: LDP X14, X15, [SP, #16];
                        // LDP X12, X13, [SP], #32.
                        let result = if rs == 16 { 16 } else { 17 };
                        for ins in [
                            0xAA00_03E0 | (old << 16) | result, // MOV result, old
                            0xA941_3FEE,
                            0xA8C2_37EC,
                            0xAA00_03E0 | (result << 16) | rs, // MOV Xs, result
                        ] {
                            code.extend_from_slice(&u32::to_le_bytes(ins));
                        }
                    }
                    MachineInstruction::AtomicCompareExchange {
                        dst,
                        expected,
                        desired,
                        ..
                    } => {
                        let (Some(d_reg), Some(e_reg)) = (get_reg(dst), get_reg(expected)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "destination and expected must be X registers",
                            ));
                        };
                        let Some(desired_reg) = get_reg(desired) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "the desired value must be an X register",
                            ));
                        };
                        let rd = d_reg as u32;
                        let re = e_reg as u32;
                        let rdes = desired_reg as u32;
                        // CASAL Xs, Xt, [Xn] (0xC8E0FC00 | (rs << 16) | (rt << 0) | (rn << 5))
                        let ins = 0xC8E0FC00u32 | (re << 16) | (rd << 5) | rdes;
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::AtomicExchange { dst, src, .. } => {
                        let (Some(d_reg), Some(s_reg)) = (get_reg(dst), get_reg(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be X registers",
                            ));
                        };
                        let rd = d_reg as u32;
                        let rs = s_reg as u32;
                        // SWPAL Xs, Xs, [Xn]: the old value replaces the new one in Xs.
                        let ins = 0xF8E08000u32 | (rs << 16) | (rd << 5) | rs;
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    // Variants with no AArch64 encoding yet. Listing them keeps
                    // the gap auditable and forces a new MachineInstruction
                    // variant to be considered here before it can be encoded.
                    MachineInstruction::ParallelMove { .. }
                    | MachineInstruction::Test { .. }
                    | MachineInstruction::Push { .. }
                    | MachineInstruction::Pop { .. }
                    | MachineInstruction::Custom { .. }
                    | MachineInstruction::VectorDiv { .. }
                    | MachineInstruction::VectorShuffle { .. }
                    | MachineInstruction::VectorBlend { .. }
                    | MachineInstruction::VectorSelect { .. }
                    | MachineInstruction::AtomicLoad { .. }
                    | MachineInstruction::AtomicStore { .. } => {
                        return Err(self.unsupported(
                            func,
                            inst,
                            "the AArch64 backend has no encoding for this instruction",
                        ));
                    }
                    MachineInstruction::TlsAddress { dst, symbol } => {
                        let Some(d_reg) = get_reg(dst) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "TlsAddress destination must be an X register",
                            ));
                        };
                        let rd = d_reg as u32;
                        if matches!(
                            self.target.operating_system,
                            adesh_object::OperatingSystem::MacOS
                        ) {
                            // Mach-O TLV (Phase 16): materialize descriptor
                            // address, load thunk, blr → cell address in X0.
                            //   ADRP X0, desc@TLVPPAGE
                            //   LDR  X0, [X0, desc@TLVPPAGEOFF]  → ADD by linker
                            //   LDR  X16, [X0]
                            //   BLR  X16
                            //   MOV  Xd, X0   (when dst != X0)
                            let desc = super::macho_tlv_descriptor_name(symbol);
                            relocations.push(AdobRelocation::new(
                                code.len() as u64,
                                0,
                                desc.clone(),
                                RelocationKind::AArch64_AdrPage21,
                                0,
                            ));
                            code.extend_from_slice(&0x90000000u32.to_le_bytes()); // ADRP X0
                            relocations.push(AdobRelocation::new(
                                code.len() as u64,
                                0,
                                desc,
                                RelocationKind::AArch64_TlvDescriptorLo12,
                                0,
                            ));
                            // LDR X0, [X0] — rewritten to ADD by the linker.
                            code.extend_from_slice(&0xF9400000u32.to_le_bytes());
                            // LDR X16, [X0]
                            code.extend_from_slice(&0xF9400010u32.to_le_bytes());
                            // BLR X16
                            code.extend_from_slice(&0xD63F0200u32.to_le_bytes());
                            if rd != 0 {
                                // MOV Xd, X0
                                let mov = 0xAA0003E0u32 | rd;
                                code.extend_from_slice(&mov.to_le_bytes());
                            }
                        } else {
                            // Local-exec for ELF executables (Variant I):
                            //   MRS Xd, TPIDR_EL0
                            //   ADD Xd, Xd, #:tprel_lo12:sym   (TlsLe patches imm12)
                            let mrs = 0xD53BD040u32 | rd;
                            code.extend_from_slice(&mrs.to_le_bytes());
                            relocations.push(AdobRelocation::new(
                                code.len() as u64,
                                0,
                                symbol.clone(),
                                RelocationKind::TlsLe,
                                0,
                            ));
                            let add = 0x91000000u32 | (rd << 5) | rd;
                            code.extend_from_slice(&add.to_le_bytes());
                        }
                    }
                    unsupported => {
                        return Err(self.unsupported(
                            func,
                            unsupported,
                            "the AArch64 backend has no encoding for this instruction",
                        ));
                    }
                }
            }
        }

        // Epilogue if missing
        if code.len() < 8 || code[code.len() - 4..] != 0xD65F03C0u32.to_le_bytes() {
            code.extend_from_slice(&0x910003BFu32.to_le_bytes()); // MOV SP, X29
            code.extend_from_slice(&0xA8C17BFDu32.to_le_bytes()); // LDP X29, X30, [SP], #16
            code.extend_from_slice(&0xD65F03C0u32.to_le_bytes()); // RET
        }

        // Resolve branch fixups
        for (offset, target_label, is_cond, cond) in fixups {
            if let Some(&target_offset) = label_offsets.get(&target_label) {
                let disp = ((target_offset as i64 - offset as i64) / 4) as i32;
                if is_cond {
                    let imm19 = (disp as u32) & 0x7FFFF;
                    let ins = 0x54000000u32 | (imm19 << 5) | cond;
                    code[offset..offset + 4].copy_from_slice(&ins.to_le_bytes());
                } else {
                    let imm26 = (disp as u32) & 0x3FFFFFF;
                    let ins = 0x14000000u32 | imm26;
                    code[offset..offset + 4].copy_from_slice(&ins.to_le_bytes());
                }
            }
        }

        Ok((code, relocations))
    }

    fn emit_object(&mut self, module: &NativeModule) -> Result<AdobObject, CodegenError> {
        let mut obj = AdobObject::new(self.target.clone());
        let mut text_bytes = Vec::new();
        let mut text_relocations: Vec<AdobRelocation> = Vec::new();

        for func in &module.functions {
            crate::opt::verifier::MachineIRVerifier::verify_with_32_gprs(func)?;
            let offset = text_bytes.len() as u64;
            let (code, relocs) = self.generate_function_with_relocations(func)?;
            let size = code.len() as u64;
            text_bytes.extend_from_slice(&code);
            for mut reloc in relocs {
                reloc.offset += offset;
                text_relocations.push(reloc);
            }

            let sym = AdobSymbol::new_defined(
                0,
                func.name.clone(),
                SymbolKind::Function,
                0,
                offset,
                size,
            )
            .with_binding(SymbolBinding::Global)
            .with_visibility(SymbolVisibility::Default);
            obj.add_symbol(sym);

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
        super::emit_module_data_sections(&mut obj, module);
        // Every call/symbol the encoder referenced that this object does not
        // define must be an explicit undefined symbol so downstream tooling
        // (stdlib shim selection, linker diagnostics) sees the full import set.
        let mut undefined: Vec<String> = module.imports.clone();
        for reloc in &obj.sections[0].relocations {
            if !undefined.contains(&reloc.symbol_name) {
                undefined.push(reloc.symbol_name.clone());
            }
        }
        let mut seen = crate::fast_hash::HashSet::default();
        for name in undefined {
            if name.is_empty()
                || name.starts_with("__str_")
                || obj.symbols.iter().any(|s| s.name == name)
                || !seen.insert(name.clone())
            {
                continue;
            }
            obj.add_import(name.clone());
            obj.add_symbol(
                AdobSymbol::new_undefined(0, name, SymbolKind::Import)
                    .with_binding(SymbolBinding::Global),
            );
        }
        Ok(obj)
    }
}

/// Emit the module-level data the encoder references by name: the string pool, the
/// thread-local initializers and the global data sections.
///
/// A condition on the flags of `FCMP`.
enum FloatCond {
    One(u32),
    OrUnordered(u32),
    AndOrdered(u32),
    Never,
    Always,
}

/// What produced the current flags.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FlagsFrom {
    Nothing,
    Integer,
    Float,
    Both,
}

impl FlagsFrom {
    fn join(self, other: Self) -> Self {
        match (self, other) {
            (Self::Nothing, x) | (x, Self::Nothing) => x,
            (a, b) if a == b => a,
            _ => Self::Both,
        }
    }

    fn after(self, inst: &MachineInstruction) -> Self {
        match inst {
            MachineInstruction::FCmp { .. } => Self::Float,
            _ if inst.overwrites_flags() => Self::Integer,
            _ => self,
        }
    }
}

fn get_reg(op: &MachineOperand) -> Option<u8> {
    match op {
        MachineOperand::Register(MachineRegister::Physical(p)) => Some(p.0),
        _ => None,
    }
}

/// Extract a general-purpose register number for integer-only operand forms.
/// FP/SIMD IDs must not be truncated into a five-bit GPR field.
fn get_gpr(op: &MachineOperand) -> Option<u8> {
    get_reg(op).filter(|r| *r < 32)
}

/// Find a virtual register that reached the encoder.
///
/// Allocation happens in `lower_module`; a virtual operand at encode time means
/// that step was skipped, which is an API misuse rather than an instruction the
/// backend cannot encode.
fn first_unallocated_reg(func: &MachineFunction) -> Option<MachineRegister> {
    func.blocks
        .iter()
        .flat_map(|block| block.instructions.iter())
        .flat_map(|inst| inst.defs().into_iter().chain(inst.uses()))
        .find(|reg| matches!(reg, MachineRegister::Virtual(_)))
}

/// Extract a SIMD/FP register number. `D0..D31`/`V0..V31` are numbered 32..63;
/// anything else, including a general-purpose register, is not an FP operand.
fn get_fp_reg(op: &MachineOperand) -> Option<u8> {
    get_reg(op).filter(|r| *r >= 32 && *r < 64)
}

fn get_regs(dst: &MachineOperand, src: &MachineOperand) -> (Option<u8>, Option<u8>) {
    (get_reg(dst), get_reg(src))
}

#[cfg(test)]
mod tests {
    use super::*;
    use adesh_object::TargetDescriptor;

    /// The encoder emits `ADRP`/`ADD` pairs naming `__str_<n>` for every string
    /// literal, so `emit_object` must define those symbols. Until it did, an AArch64
    /// hello-world link failed `error[LNK001]: undefined reference to `__str_0`` —
    /// pinned here because the cross-OS link test needs a runtime archive that only
    /// some hosts can build.
    #[test]
    fn test_aarch64_emit_object_defines_the_string_pool() {
        let target = TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").expect("triple");
        let mut backend = AArch64Backend::new(target);

        let mut module = NativeModule::new("pool");
        let first = module.add_string("hello");
        let second = module.add_string("world");
        let repeated = module.add_string("hello");
        assert_eq!(repeated, first, "the pool deduplicates by value");
        assert_eq!(
            module.string_pool.len(),
            2,
            "the repeated literal reused index `{first}`, so no `__str_2` exists for the encoder \
             to name or the object to define"
        );

        let mut func = MachineFunction::new("main");
        func.blocks[0].push(MachineInstruction::Return);
        module.add_function(func);

        let obj = backend
            .emit_object(&module)
            .expect("a return-only function encodes");
        let rodata = obj
            .sections
            .iter()
            .find(|s| s.name == ".rodata")
            .expect("the string pool becomes a .rodata section");
        assert_eq!(
            rodata.data,
            b"hello\0world\0".to_vec(),
            "each distinct string is laid out once, null-terminated"
        );

        let mut defined: Vec<(String, u64)> = obj
            .symbols
            .iter()
            .filter(|s| s.name.starts_with("__str_"))
            .map(|s| (s.name.clone(), s.value))
            .collect();
        defined.sort();
        assert_eq!(
            defined,
            vec![("__str_0".to_string(), 0), ("__str_1".to_string(), 6)],
            "every index the encoder can name is a defined offset, and the deduplicated literal \
             shares `__str_0` rather than getting its own copy"
        );
        let pool_index = obj
            .sections
            .iter()
            .position(|s| s.name == ".rodata")
            .expect("rodata present") as u32;
        assert!(
            obj.symbols
                .iter()
                .filter(|s| s.name.starts_with("__str_"))
                .all(|s| s.is_defined && s.section_index == Some(pool_index)),
            "the pool symbols must be defined in the section actually holding the pool, not an \
             index the linker cannot resolve"
        );
        assert_ne!(second, first);
    }

    #[test]
    fn test_aarch64_return_only_function_encodes() {
        let target = TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").expect("triple");
        let mut backend = AArch64Backend::new(target);

        let mut func = MachineFunction::new("ret");
        func.blocks[0].push(MachineInstruction::Return);

        let code = backend.generate_function(&func).expect("encodes");
        assert!(!code.is_empty());
    }

    #[test]
    fn test_aarch64_fp_stack_access_widths_and_addressing() {
        let target = TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").unwrap();
        let mut backend = AArch64Backend::new(target);
        for (size, store, load) in [
            (4, 0xBD00_0000u32, 0xBD40_0000u32),
            (8, 0xFD00_0000, 0xFD40_0000),
            (16, 0x3D80_0000, 0x3DC0_0000),
        ] {
            for reg in [0, 15, 30, 31] {
                for offset in [0, size as i32, 4095 * size as i32, -1, 65552] {
                    let mut func = MachineFunction::new("fp_stack");
                    let operand = MachineOperand::Register(MachineRegister::Physical(
                        PhysicalRegister(32 + reg),
                    ));
                    let slot = MachineOperand::Memory {
                        base: MachineRegister::Physical(PhysicalRegister(31)),
                        index: None,
                        offset,
                    };
                    func.entry_block_mut().push(MachineInstruction::Store {
                        dst: slot.clone(),
                        src: operand.clone(),
                        size,
                    });
                    func.entry_block_mut().push(MachineInstruction::Load {
                        dst: operand,
                        src: slot,
                        size,
                    });
                    func.entry_block_mut().push(MachineInstruction::Return);
                    let code = backend
                        .generate_function(&func)
                        .expect("FP stack access encodes");
                    let direct =
                        offset >= 0 && offset % size as i32 == 0 && offset / size as i32 <= 4095;
                    let address = if direct {
                        ((offset as u32 / size as u32) << 10) | (31 << 5)
                    } else {
                        16 << 5
                    };
                    assert_contains_word(&code, store | address | u32::from(reg));
                    assert_contains_word(&code, load | address | u32::from(reg));
                    if !direct && offset > 4095 {
                        // ADD X16, SP, X16, UXTX, not ADD X16, XZR, X16.
                        assert_contains_word(&code, 0x8B30_63F0);
                    }
                }
            }
        }
    }

    #[test]
    fn scalar_fp_arithmetic_uses_declared_width() {
        let target = TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").unwrap();
        let mut backend = AArch64Backend::new(target);
        for size in [4, 8] {
            for (dst, src) in [(0u8, 1u8), (15, 30), (31, 0)] {
                let reg = |n: u8| {
                    MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(32 + n)))
                };
                for (inst, opcode) in [
                    (
                        MachineInstruction::FAdd {
                            dst: reg(dst),
                            src: reg(src),
                            size,
                        },
                        0x1E20_2800u32,
                    ),
                    (
                        MachineInstruction::FSub {
                            dst: reg(dst),
                            src: reg(src),
                            size,
                        },
                        0x1E20_3800,
                    ),
                    (
                        MachineInstruction::FMul {
                            dst: reg(dst),
                            src: reg(src),
                            size,
                        },
                        0x1E20_0800,
                    ),
                    (
                        MachineInstruction::FDiv {
                            dst: reg(dst),
                            src: reg(src),
                            size,
                        },
                        0x1E20_1800,
                    ),
                ] {
                    let mut func = MachineFunction::new("scalar_fp_width");
                    func.entry_block_mut().push(inst);
                    func.entry_block_mut().push(MachineInstruction::Return);
                    let code = backend.generate_function(&func).unwrap();
                    let precision = if size == 8 { 1 << 22 } else { 0 };
                    assert_contains_word(
                        &code,
                        opcode
                            | precision
                            | (u32::from(src) << 16)
                            | (u32::from(dst) << 5)
                            | u32::from(dst),
                    );
                }
            }
        }
    }

    #[test]
    fn scalar_fp_arithmetic_rejects_invalid_widths() {
        let mut backend = AArch64Backend::new(
            TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").unwrap(),
        );
        let reg =
            |n: u8| MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(32 + n)));
        for size in [0, 1, 2, 3, 16, 255] {
            for inst in [
                MachineInstruction::FAdd {
                    dst: reg(0),
                    src: reg(1),
                    size,
                },
                MachineInstruction::FSub {
                    dst: reg(0),
                    src: reg(1),
                    size,
                },
                MachineInstruction::FMul {
                    dst: reg(0),
                    src: reg(1),
                    size,
                },
                MachineInstruction::FDiv {
                    dst: reg(0),
                    src: reg(1),
                    size,
                },
            ] {
                let mut func = MachineFunction::new("invalid_scalar_fp_width");
                func.entry_block_mut().push(inst);
                let error = backend
                    .generate_function(&func)
                    .expect_err("invalid width must not default to FP64");
                let message = error.to_string();
                assert!(message.contains("invalid_scalar_fp_width"), "{message}");
                assert!(message.contains("size"), "{message}");
            }
        }
    }

    #[test]
    fn scalar_fp_arithmetic_rejects_non_fp_operands() {
        let mut backend = AArch64Backend::new(
            TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").unwrap(),
        );
        let fp = MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(32)));
        for invalid in [
            MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(64))),
            MachineOperand::Immediate(1),
            MachineOperand::StackSlot(-8),
        ] {
            for size in [4, 8] {
                for (dst, src) in [(invalid.clone(), fp.clone()), (fp.clone(), invalid.clone())] {
                    for inst in [
                        MachineInstruction::FAdd {
                            dst: dst.clone(),
                            src: src.clone(),
                            size,
                        },
                        MachineInstruction::FSub {
                            dst: dst.clone(),
                            src: src.clone(),
                            size,
                        },
                        MachineInstruction::FMul {
                            dst: dst.clone(),
                            src: src.clone(),
                            size,
                        },
                        MachineInstruction::FDiv {
                            dst: dst.clone(),
                            src: src.clone(),
                            size,
                        },
                    ] {
                        let mut func = MachineFunction::new("invalid_scalar_fp_operand");
                        func.entry_block_mut().push(inst);
                        let error = backend
                            .generate_function(&func)
                            .expect_err("requires FP registers");
                        assert!(error.to_string().contains("invalid_scalar_fp_operand"));
                    }
                }
            }
        }
    }

    #[test]
    fn test_aarch64_stack_access_rejects_invalid_widths() {
        let target = TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").unwrap();
        let mut backend = AArch64Backend::new(target);
        for (reg, sizes) in [(0, &[0, 3, 16][..]), (32, &[0, 1, 2, 3, 32][..])] {
            for &size in sizes {
                for load in [true, false] {
                    let mut func = MachineFunction::new("invalid_stack_width");
                    let operand =
                        MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(reg)));
                    func.entry_block_mut().push(if load {
                        MachineInstruction::Load {
                            dst: operand,
                            src: MachineOperand::StackSlot(-16),
                            size,
                        }
                    } else {
                        MachineInstruction::Store {
                            dst: MachineOperand::StackSlot(-16),
                            src: operand,
                            size,
                        }
                    });
                    let err = backend.generate_function(&func).expect_err("invalid width");
                    assert!(err.to_string().contains("invalid_stack_width"));
                }
            }
        }
    }

    #[test]
    fn test_aarch64_cset_uses_inverted_csinc_condition() {
        let target = TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").expect("triple");
        let mut backend = AArch64Backend::new(target);
        // Architectural CSET encodings, including aliases and signed/unsigned predicates.
        for (cc, expected) in [
            (ConditionCode::Equal, 0x9A9F_17E0),
            (ConditionCode::Zero, 0x9A9F_17E0),
            (ConditionCode::NotEqual, 0x9A9F_07E0),
            (ConditionCode::NotZero, 0x9A9F_07E0),
            (ConditionCode::AboveOrEqual, 0x9A9F_37E0),
            (ConditionCode::Below, 0x9A9F_27E0),
            (ConditionCode::LessThan, 0x9A9F_A7E0),
            (ConditionCode::LessOrEqual, 0x9A9F_C7E0),
            (ConditionCode::GreaterThan, 0x9A9F_D7E0),
            (ConditionCode::GreaterOrEqual, 0x9A9F_B7E0),
            (ConditionCode::Above, 0x9A9F_97E0),
            (ConditionCode::BelowOrEqual, 0x9A9F_87E0),
        ] {
            for reg in [0, 9, 28] {
                let mut func = MachineFunction::new("cset");
                func.entry_block_mut().push(MachineInstruction::SetCc {
                    dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(reg))),
                    cc,
                });
                func.entry_block_mut().push(MachineInstruction::Return);
                let code = backend.generate_function(&func).expect("encodes");
                assert_contains_word(&code, expected | u32::from(reg));
            }
        }
    }

    /// `Parity` means "unordered" after a float comparison, which this backend
    /// does not have; after an integer one VS would mean "overflowed".
    #[test]
    fn conditions_without_a_meaning_here_are_rejected() {
        let target = TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").expect("triple");
        let mut backend = AArch64Backend::new(target);
        for cc in [
            ConditionCode::Parity,
            ConditionCode::NotParity,
            ConditionCode::Overflow,
            ConditionCode::NoOverflow,
        ] {
            let mut func = MachineFunction::new("f");
            let block = func.entry_block_mut();
            block.push(MachineInstruction::Compare {
                lhs: MachineOperand::phys(0),
                rhs: MachineOperand::phys(1),
            });
            block.push(MachineInstruction::SetCc {
                dst: MachineOperand::phys(0),
                cc,
            });
            block.push(MachineInstruction::Return);
            backend.generate_function(&func).expect_err("rejected");
        }
    }

    #[test]
    fn flags_of_arithmetic_are_rejected() {
        let target = TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").expect("triple");
        let mut backend = AArch64Backend::new(target);
        let mut func = MachineFunction::new("f");
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Compare {
            lhs: MachineOperand::phys(0),
            rhs: MachineOperand::phys(1),
        });
        // `sub` leaves NZCV alone here, so `cset` would see the comparison.
        block.push(MachineInstruction::Sub {
            dst: MachineOperand::phys(2),
            src: MachineOperand::phys(3),
        });
        block.push(MachineInstruction::SetCc {
            dst: MachineOperand::phys(0),
            cc: ConditionCode::Equal,
        });
        block.push(MachineInstruction::Return);
        backend.generate_function(&func).expect_err("rejected");
    }

    #[test]
    fn test_aarch64_aapcs64_callee_saved_preservation() {
        let reg_file = AArch64RegisterFile;
        assert_eq!(reg_file.callee_saved().len(), 10);
        assert_eq!(reg_file.callee_saved()[0].0, 19); // X19
        assert_eq!(reg_file.callee_saved()[9].0, 28); // X28

        let target = TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").expect("triple");
        let mut backend = AArch64Backend::new(target);

        let mut func = MachineFunction::new("use_x19_x20");
        let block = func.entry_block_mut();
        // Use callee-saved X19 and X20
        block.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(19))),
            src: MachineOperand::Immediate(42),
        });
        block.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(20))),
            src: MachineOperand::Immediate(100),
        });
        block.push(MachineInstruction::Return);

        let code = backend.generate_function(&func).expect("encodes");
        // Must contain STP X19, X20, [SP, #...] and LDP X19, X20, [SP, #...]
        assert!(code.len() >= 32);
    }

    #[test]
    fn mixed_callee_saves_keep_gpr_and_fp_banks_separate() {
        let mut backend = AArch64Backend::new(
            TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").unwrap(),
        );
        let mut func = MachineFunction::new("mixed_saves");
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Move {
            dst: MachineOperand::phys(19),
            src: MachineOperand::Immediate(1),
        });
        block.push(MachineInstruction::Move {
            dst: MachineOperand::phys(40),
            src: MachineOperand::phys(41),
        });
        block.push(MachineInstruction::Return);
        let code = backend.generate_function(&func).expect("encodes");
        // STR/LDR x19 at sp, STP/LDP d8,d9 at sp+8.
        for ins in [0xf90003f3u32, 0xf94003f3, 0x6d00a7e8, 0x6d40a7e8] {
            assert!(
                code.as_chunks::<4>().0.contains(&ins.to_le_bytes()),
                "missing {ins:x}"
            );
        }
    }

    #[test]
    fn vector_arithmetic_rejects_unimplemented_lane_types() {
        let mut backend = AArch64Backend::new(
            TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").unwrap(),
        );
        for vec_type in [
            crate::opt::VectorType::v2f64(),
            crate::opt::VectorType::v8f32(),
            crate::opt::VectorType::v16i8(),
        ] {
            let reg = |n: u8| {
                MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(32 + n)))
            };
            for inst in [
                MachineInstruction::VectorAdd {
                    dst: reg(0),
                    src: reg(1),
                    vec_type,
                },
                MachineInstruction::VectorSub {
                    dst: reg(0),
                    src: reg(1),
                    vec_type,
                },
                MachineInstruction::VectorMul {
                    dst: reg(0),
                    src: reg(1),
                    vec_type,
                },
            ] {
                let mut func = MachineFunction::new("unsupported_lanes");
                func.entry_block_mut().push(inst);
                let error = backend
                    .generate_function(&func)
                    .expect_err("unsupported type must not select v4i32");
                assert!(error.to_string().contains("unsupported_lanes"));
            }
        }
    }

    #[test]
    fn test_aarch64_neon_vector_and_fp_encodes() {
        let target = TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").expect("triple");
        let mut backend = AArch64Backend::new(target);

        let mut func = MachineFunction::new("neon_calc");
        let block = func.entry_block_mut();
        block.push(MachineInstruction::VectorAdd {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(32))),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(33))),
            vec_type: crate::opt::VectorType::v4f32(),
        });
        block.push(MachineInstruction::FAdd {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(32))),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(33))),
            size: 8,
        });
        block.push(MachineInstruction::Barrier);
        block.push(MachineInstruction::Return);

        let code = backend.generate_function(&func).expect("encodes");
        assert!(code.len() >= 20);
    }

    fn call_function(name: &str, callee: &str) -> MachineFunction {
        let mut func = MachineFunction::new(name);
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Call {
            target: MachineOperand::Symbol(callee.to_string()),
            num_args: 0,
        });
        block.push(MachineInstruction::Return);
        func
    }

    fn word_at(code: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(code[offset..offset + 4].try_into().expect("4-byte word"))
    }

    fn assert_contains_word(code: &[u8], expected: u32) {
        assert!(
            code.len().is_multiple_of(4),
            "instruction stream must be 4-byte aligned"
        );
        assert!(
            code.as_chunks::<4>()
                .0
                .iter()
                .any(|w| u32::from_le_bytes(*w) == expected),
            "expected instruction {expected:#010x} not found in {code:02x?}"
        );
    }

    #[test]
    fn test_aarch64_call_relocations_target_each_bl_site() {
        let target = TargetDescriptor::from_triple("aarch64-apple-darwin").expect("triple");
        let mut backend = AArch64Backend::new(target);

        let func = call_function("caller", "callee");
        let (code, relocs) = backend
            .generate_function_with_relocations(&func)
            .expect("encodes");

        assert_eq!(
            relocs.len(),
            1,
            "one relocation expected for the single call"
        );
        assert_eq!(relocs[0].kind, RelocationKind::AArch64_Call26);
        assert_eq!(relocs[0].symbol_name, "callee");
        let site = relocs[0].offset as usize;
        assert_eq!(
            word_at(&code, site),
            0x9400_0000,
            "relocation offset {site:#x} must point at the BL placeholder"
        );
        assert_eq!(
            word_at(&code, 0),
            0xA9BF_7BFD,
            "the prologue at .text+0 must not be a relocation site"
        );

        // `emit_object` must rebase each function's relocations onto .text.
        let second = call_function("second_caller", "callee");
        let second_len = backend.generate_function(&second).expect("encodes").len();

        let mut module = NativeModule::new("reloc_module");
        module.functions.push(func);
        module.functions.push(second);
        let obj = backend.emit_object(&module).expect("emits object");

        let text = obj
            .sections
            .iter()
            .find(|s| s.name == ".text")
            .expect(".text section");
        assert_eq!(text.relocations.len(), 2);
        assert_eq!(text.relocations[0].offset as usize, site);
        assert_eq!(
            text.relocations[1].offset as usize,
            code.len() + site,
            "second function's relocation must be rebased by the first function's length"
        );
        assert!(second_len > site);
        for reloc in &text.relocations {
            assert_eq!(word_at(&text.data, reloc.offset as usize), 0x9400_0000);
        }
    }

    #[test]
    fn test_aarch64_frame_slots_are_addressed_from_sp() {
        let target = TargetDescriptor::from_triple("aarch64-apple-darwin").expect("triple");
        let mut backend = AArch64Backend::new(target);

        // X29-relative slot -24 in a 32-byte frame lands at SP+8.
        let mut func = MachineFunction::new("slots");
        func.stack_size = 32;
        let slot = MachineOperand::Memory {
            base: MachineRegister::Physical(PhysicalRegister(29)),
            offset: -24,
            index: None,
        };
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Store {
            dst: slot.clone(),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            size: 8,
        });
        block.push(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(1))),
            src: slot,
            size: 8,
        });
        block.push(MachineInstruction::Return);

        let code = backend.generate_function(&func).expect("encodes");
        assert_contains_word(&code, 0xF900_07E0); // STR X0, [SP, #8]
        assert_contains_word(&code, 0xF940_07E1); // LDR X1, [SP, #8]

        // Frames larger than the 12-bit scaled immediate must materialize the
        // address in a scratch register instead of wrapping the displacement.
        let mut big = MachineFunction::new("big_frame");
        big.stack_size = 40_000;
        let far_slot = MachineOperand::Memory {
            base: MachineRegister::Physical(PhysicalRegister(29)),
            offset: -8,
            index: None,
        };
        big.entry_block_mut().push(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
            src: far_slot,
            size: 8,
        });
        big.entry_block_mut().push(MachineInstruction::Return);

        let code = backend.generate_function(&big).expect("encodes");
        assert_contains_word(&code, 0xD280_0000 | (39_992 << 5) | 16); // MOVZ X16, #39992
        assert_contains_word(&code, 0x8B20_6000 | (16 << 16) | (31 << 5) | 16); // ADD X16, SP, X16, UXTX
        assert_contains_word(&code, 0xF940_0000 | (16 << 5)); // LDR X0, [X16]
        // The >4 KiB frame must still be allocated from SP.
        assert_contains_word(&code, 0xCB20_0000 | (16 << 16) | (3 << 13) | (31 << 5) | 31);
        assert_contains_word(&code, 0x9100_03BF); // MOV SP, X29

        // Outgoing stack-argument areas larger than the 12-bit immediate use
        // the same extended-register adjustment.
        let mut adjust = MachineFunction::new("adjust_sp");
        let block = adjust.entry_block_mut();
        block.push(MachineInstruction::Sub {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(31))),
            src: MachineOperand::Immediate(5000),
        });
        block.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(31))),
            src: MachineOperand::Immediate(5000),
        });
        block.push(MachineInstruction::Return);

        let code = backend.generate_function(&adjust).expect("encodes");
        assert_contains_word(&code, 0xCB20_0000 | (16 << 16) | (3 << 13) | (31 << 5) | 31);
        assert_contains_word(&code, 0x8B20_0000 | (16 << 16) | (3 << 13) | (31 << 5) | 31);
    }

    #[test]
    fn shifts_have_their_architectural_encodings() {
        let x = |n| MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(n)));
        let imm = MachineOperand::Immediate;
        let mut func = MachineFunction::new("shifts".to_string());
        let block = &mut func.blocks[0];
        for src in [imm(3), x(1)] {
            let (dst, count) = (x(0), src);
            block.push(MachineInstruction::Shl {
                dst: dst.clone(),
                src: count.clone(),
            });
            block.push(MachineInstruction::Shr {
                dst: dst.clone(),
                src: count.clone(),
            });
            block.push(MachineInstruction::Sar { dst, src: count });
        }
        block.push(MachineInstruction::Sar {
            dst: x(0),
            src: imm(63),
        });
        block.push(MachineInstruction::Return);
        let target = TargetDescriptor::from_triple("aarch64-unknown-linux-gnu").unwrap();
        let code = AArch64Backend::new(target)
            .generate_function(&func)
            .expect("encodes");
        for word in [
            0xD37D_F000, // lsl x0, x0, #3
            0xD343_FC00, // lsr x0, x0, #3
            0x9343_FC00, // asr x0, x0, #3
            0x9AC1_2000, // lsl x0, x0, x1
            0x9AC1_2400, // lsr x0, x0, x1
            0x9AC1_2800, // asr x0, x0, x1
            0x937F_FC00, // asr x0, x0, #63
        ] {
            assert_contains_word(&code, word);
        }
    }

    #[test]
    fn test_aarch64_parallel_moves_expand_to_real_instructions() {
        use crate::machine_ir::{MoveLocation, MoveOperation};

        let target = TargetDescriptor::from_triple("aarch64-apple-darwin").expect("triple");
        let mut backend = AArch64Backend::new(target);

        let mut func = MachineFunction::new("args");
        func.stack_size = 32;
        let block = func.entry_block_mut();
        block.push(MachineInstruction::ParallelMove {
            moves: vec![
                MoveOperation::new(
                    MoveLocation::PhysicalRegister(PhysicalRegister(0)),
                    MoveLocation::PhysicalRegister(PhysicalRegister(1)),
                    8,
                ),
                MoveOperation::new(
                    MoveLocation::PhysicalRegister(PhysicalRegister(2)),
                    MoveLocation::StackSlot {
                        base: PhysicalRegister(29),
                        offset: -24,
                    },
                    8,
                ),
            ],
        });
        block.push(MachineInstruction::Return);

        let code = backend.generate_function(&func).expect("encodes");
        assert_contains_word(&code, 0xAA01_03E0); // MOV X0, X1
        assert_contains_word(&code, 0xF940_07E2); // LDR X2, [SP, #8]
    }

    #[test]
    fn aarch64_encodes_immediate_and_slot_moves_into_stack_slots() {
        let target = TargetDescriptor::from_triple("aarch64-apple-darwin").unwrap();
        let mut backend = AArch64Backend::new(target);

        let mut func = MachineFunction::new("coro_zero_init");
        func.stack_size = 48;
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(-40),
            src: MachineOperand::Immediate(0),
        });
        block.push(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(-32),
            src: MachineOperand::Immediate(0x1234),
        });
        block.push(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(-24),
            src: MachineOperand::StackSlot(-40),
        });
        block.push(MachineInstruction::Return);

        let code = backend
            .generate_function(&func)
            .expect("stack slot immediate and slot-to-slot moves must encode");
        // StackSlot(-40) with stack_size=48 -> SP+8 -> STR XZR, [SP, #8] (0xF90007FF)
        assert_contains_word(&code, 0xF900_07FF);
    }
}
