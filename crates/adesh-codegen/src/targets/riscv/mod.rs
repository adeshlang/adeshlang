//! RISC-V (RV64GC LP64D) Native Codegen Backend.
//!
//! Provides production-grade RV64GC instruction selection, register allocation,
//! calling convention (LP64D ABI), 64-bit immediate synthesis, double/single-precision
//! floating point (RV64D/F), atomics (RV64A), compressed instruction alignment (RVC),
//! vector instructions (RVV 1.0), and ADOB/ELF object generation with full relocations.

use crate::backend::CodegenBackend;
use crate::calling_convention::ParallelMoveResolver;
use crate::error::CodegenError;
use crate::fast_hash::HashMap;
use crate::machine_ir::{
    ConditionCode, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
    NativeModule, PhysicalRegister, RegisterClass,
};
use crate::register_alloc::{LinearScanAllocator, RegisterFile};
use adesh_object::relocation::{AdobRelocation, RelocationKind};
use adesh_object::{
    AdobObject, AdobSection, AdobSymbol, SectionKind, SymbolBinding, SymbolKind, SymbolVisibility,
    TargetCapabilities, TargetDescriptor, section_flags,
};

/// RISC-V Register File (x0-x31, f0-f31).
pub struct RiscVRegisterFile;

/// Function machine code together with the relocations its instruction pairs
/// need: `RiscV_Call` on a call's `AUIPC`, and `RiscV_PcrelHi20`/`RiscV_PcrelLo12I`
/// on a symbol-address pair. Offsets are relative to the start of the function.
pub type FunctionCodeWithRelocs = (Vec<u8>, Vec<AdobRelocation>);

const RISCV_ALL_REGS: [PhysicalRegister; 64] = [
    // X0..X31 (GPR)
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
    // F0..F31 (Float)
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

/// Allocatable GPRs: t0 (5), a0..a7 (10..17), t3..t6 (28..31), s1..s11 (9, 18..27).
const RISCV_ALLOCATABLE_GPR: [PhysicalRegister; 24] = [
    PhysicalRegister(5),  // t0
    PhysicalRegister(10), // a0
    PhysicalRegister(11), // a1
    PhysicalRegister(12), // a2
    PhysicalRegister(13), // a3
    PhysicalRegister(14), // a4
    PhysicalRegister(15), // a5
    PhysicalRegister(16), // a6
    PhysicalRegister(17), // a7
    PhysicalRegister(28), // t3
    PhysicalRegister(29), // t4
    PhysicalRegister(30), // t5
    PhysicalRegister(31), // t6
    PhysicalRegister(9),  // s1
    PhysicalRegister(18), // s2
    PhysicalRegister(19), // s3
    PhysicalRegister(20), // s4
    PhysicalRegister(21), // s5
    PhysicalRegister(22), // s6
    PhysicalRegister(23), // s7
    PhysicalRegister(24), // s8
    PhysicalRegister(25), // s9
    PhysicalRegister(26), // s10
    PhysicalRegister(27), // s11
];

/// Caller-saved GPRs (temporaries & argument registers): t0 (5), a0..a7 (10..17), t3..t6 (28..31).
const RISCV_CALLER_SAVED_GPR: [PhysicalRegister; 13] = [
    PhysicalRegister(5),  // t0
    PhysicalRegister(10), // a0
    PhysicalRegister(11), // a1
    PhysicalRegister(12), // a2
    PhysicalRegister(13), // a3
    PhysicalRegister(14), // a4
    PhysicalRegister(15), // a5
    PhysicalRegister(16), // a6
    PhysicalRegister(17), // a7
    PhysicalRegister(28), // t3
    PhysicalRegister(29), // t4
    PhysicalRegister(30), // t5
    PhysicalRegister(31), // t6
];

/// Callee-saved GPRs: s0/fp (8), s1..s11 (9, 18..27).
const RISCV_CALLEE_SAVED_GPR: [PhysicalRegister; 12] = [
    PhysicalRegister(8),  // s0 / fp
    PhysicalRegister(9),  // s1
    PhysicalRegister(18), // s2
    PhysicalRegister(19), // s3
    PhysicalRegister(20), // s4
    PhysicalRegister(21), // s5
    PhysicalRegister(22), // s6
    PhysicalRegister(23), // s7
    PhysicalRegister(24), // s8
    PhysicalRegister(25), // s9
    PhysicalRegister(26), // s10
    PhysicalRegister(27), // s11
];

/// Allocatable FPRs: ft0..ft7 (32..39), fa0..fa7 (42..49), ft8..ft9 (60..61), fs0..fs11 (40..41, 50..59).
const RISCV_ALLOCATABLE_FP: [PhysicalRegister; 30] = [
    PhysicalRegister(32), // ft0
    PhysicalRegister(33), // ft1
    PhysicalRegister(34), // ft2
    PhysicalRegister(35), // ft3
    PhysicalRegister(36), // ft4
    PhysicalRegister(37), // ft5
    PhysicalRegister(38), // ft6
    PhysicalRegister(39), // ft7
    PhysicalRegister(42), // fa0
    PhysicalRegister(43), // fa1
    PhysicalRegister(44), // fa2
    PhysicalRegister(45), // fa3
    PhysicalRegister(46), // fa4
    PhysicalRegister(47), // fa5
    PhysicalRegister(48), // fa6
    PhysicalRegister(49), // fa7
    PhysicalRegister(60), // ft8
    PhysicalRegister(61), // ft9
    PhysicalRegister(40), // fs0
    PhysicalRegister(41), // fs1
    PhysicalRegister(50), // fs2
    PhysicalRegister(51), // fs3
    PhysicalRegister(52), // fs4
    PhysicalRegister(53), // fs5
    PhysicalRegister(54), // fs6
    PhysicalRegister(55), // fs7
    PhysicalRegister(56), // fs8
    PhysicalRegister(57), // fs9
    PhysicalRegister(58), // fs10
    PhysicalRegister(59), // fs11
];

/// Caller-saved FPRs (LP64D): ft0..ft7 (32..39), fa0..fa7 (42..49), ft8..ft9 (60..61).
const RISCV_CALLER_SAVED_FP: [PhysicalRegister; 18] = [
    PhysicalRegister(32), // ft0
    PhysicalRegister(33), // ft1
    PhysicalRegister(34), // ft2
    PhysicalRegister(35), // ft3
    PhysicalRegister(36), // ft4
    PhysicalRegister(37), // ft5
    PhysicalRegister(38), // ft6
    PhysicalRegister(39), // ft7
    PhysicalRegister(42), // fa0
    PhysicalRegister(43), // fa1
    PhysicalRegister(44), // fa2
    PhysicalRegister(45), // fa3
    PhysicalRegister(46), // fa4
    PhysicalRegister(47), // fa5
    PhysicalRegister(48), // fa6
    PhysicalRegister(49), // fa7
    PhysicalRegister(60), // ft8
    PhysicalRegister(61), // ft9
];

/// Callee-saved FPRs (LP64D): fs0..fs11 (40..41, 50..59).
const RISCV_CALLEE_SAVED_FP: [PhysicalRegister; 12] = [
    PhysicalRegister(40), // fs0
    PhysicalRegister(41), // fs1
    PhysicalRegister(50), // fs2
    PhysicalRegister(51), // fs3
    PhysicalRegister(52), // fs4
    PhysicalRegister(53), // fs5
    PhysicalRegister(54), // fs6
    PhysicalRegister(55), // fs7
    PhysicalRegister(56), // fs8
    PhysicalRegister(57), // fs9
    PhysicalRegister(58), // fs10
    PhysicalRegister(59), // fs11
];

/// Reserved FPRs: ft10 (62), ft11 (63) used as codegen scratch registers.
const RISCV_RESERVED_FP: [PhysicalRegister; 2] = [
    PhysicalRegister(62), // ft10 (codegen FP scratch 1)
    PhysicalRegister(63), // ft11 (codegen FP scratch 2)
];

/// Reserved GPRs: zero (0), ra (1), sp (2), gp (3), tp (4), t1 (6), t2 (7).
const RISCV_RESERVED: [PhysicalRegister; 7] = [
    PhysicalRegister(0), // zero
    PhysicalRegister(1), // ra
    PhysicalRegister(2), // sp
    PhysicalRegister(3), // gp
    PhysicalRegister(4), // tp
    PhysicalRegister(6), // t1 (codegen scratch 1)
    PhysicalRegister(7), // t2 (codegen scratch 2)
];

impl RegisterFile for RiscVRegisterFile {
    fn scalar_result_register(&self, class: RegisterClass) -> PhysicalRegister {
        match class {
            RegisterClass::Gpr => PhysicalRegister(10),
            RegisterClass::Float => PhysicalRegister(42),
        }
    }
    fn registers(&self) -> &[PhysicalRegister] {
        &RISCV_ALL_REGS
    }
    fn allocatable(&self) -> &[PhysicalRegister] {
        &RISCV_ALLOCATABLE_GPR
    }
    fn caller_saved(&self) -> &[PhysicalRegister] {
        &RISCV_CALLER_SAVED_GPR
    }
    fn callee_saved(&self) -> &[PhysicalRegister] {
        &RISCV_CALLEE_SAVED_GPR
    }
    fn reserved(&self) -> &[PhysicalRegister] {
        &RISCV_RESERVED
    }
    fn registers_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => &RISCV_ALL_REGS[..32],
            RegisterClass::Float => &RISCV_ALL_REGS[32..],
        }
    }
    fn allocatable_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => &RISCV_ALLOCATABLE_GPR,
            RegisterClass::Float => &RISCV_ALLOCATABLE_FP,
        }
    }
    fn caller_saved_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => &RISCV_CALLER_SAVED_GPR,
            RegisterClass::Float => &RISCV_CALLER_SAVED_FP,
        }
    }
    fn callee_saved_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => &RISCV_CALLEE_SAVED_GPR,
            RegisterClass::Float => &RISCV_CALLEE_SAVED_FP,
        }
    }
    fn reserved_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => &RISCV_RESERVED,
            RegisterClass::Float => &RISCV_RESERVED_FP,
        }
    }
    fn scratch_for_class(&self, class: RegisterClass) -> (PhysicalRegister, PhysicalRegister) {
        match class {
            RegisterClass::Gpr => (PhysicalRegister(6), PhysicalRegister(7)), // t1, t2
            RegisterClass::Float => (PhysicalRegister(62), PhysicalRegister(63)), // ft10, ft11
        }
    }
    fn frame_pointer(&self) -> PhysicalRegister {
        PhysicalRegister(8) // s0 / fp
    }
}

pub struct RiscVBackend {
    optimize: bool,
    target: TargetDescriptor,
    capabilities: TargetCapabilities,
}

impl RiscVBackend {
    pub fn new(target: TargetDescriptor) -> Self {
        let capabilities = TargetCapabilities::for_architecture(&target.architecture);
        Self {
            target,
            capabilities,
            optimize: false,
        }
    }

    /// The error the encoder returns in place of a placeholder.
    ///
    /// Emitting nothing, or a placeholder register, turns an unencodable operand
    /// form into a silently wrong binary, so every such case names the instruction
    /// and the function that produced it and fails the build instead.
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
        .with_arch("riscv64")
        .with_function(func.name.clone())
    }

    /// Encode a RVV vector arithmetic instruction (`vop.vv vd, vd, vs`), where the
    /// destination also supplies the first source.
    fn vector_arith(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
        dst: &MachineOperand,
        src: &MachineOperand,
        opcode: u32,
        code: &mut Vec<u8>,
    ) -> Result<(), CodegenError> {
        let (Some(d_reg), Some(s_reg)) = (get_fpr(dst), get_fpr(src)) else {
            return Err(self.unsupported(func, inst, "both operands must be V registers"));
        };
        let vd = (d_reg - 32) as u32;
        let vs = (s_reg - 32) as u32;
        let ins = opcode | (vs << 20) | (vd << 15) | (vd << 7);
        code.extend_from_slice(&ins.to_le_bytes());
        Ok(())
    }

    /// Resolve an atomic destination into the register holding its address.
    ///
    /// `AMO`, `LR` and `SC` take a register-only address with no displacement
    /// field, so a frame- or stack-relative offset is materialized here instead of
    /// dropped, and an indexed address is refused rather than encoded without its
    /// index.
    fn atomic_address(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
        dst: &MachineOperand,
        code: &mut Vec<u8>,
    ) -> Result<u32, CodegenError> {
        match dst {
            MachineOperand::Register(_) => get_gpr(dst).map(u32::from).ok_or_else(|| {
                self.unsupported(
                    func,
                    inst,
                    "the destination must name the general-purpose register holding the address",
                )
            }),
            MachineOperand::Memory {
                base,
                offset,
                index,
            } => {
                if index.is_some() {
                    return Err(self.unsupported(
                        func,
                        inst,
                        "an indexed atomic address has no register-only AMO encoding",
                    ));
                }
                let MachineRegister::Physical(base_reg) = base else {
                    return Err(self.unsupported(
                        func,
                        inst,
                        "the atomic address base register is unallocated",
                    ));
                };
                if base_reg.0 >= 32 {
                    return Err(self.unsupported(
                        func,
                        inst,
                        "the atomic address base register must be a general-purpose register",
                    ));
                }
                self.materialize_address(func, inst, u32::from(base_reg.0), *offset, code)
            }
            MachineOperand::StackSlot(off) => self.materialize_address(func, inst, 8, *off, code),
            other => Err(self.unsupported(
                func,
                inst,
                format!(
                    "an atomic destination must be a register, a memory operand or a stack slot, \
                     not {:?}",
                    other
                ),
            )),
        }
    }

    /// Emit the computation of `base + off` and return the register holding it.
    ///
    /// `base` itself when the offset is zero, otherwise a scratch register that
    /// `inst` does not name.
    fn materialize_address(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
        base: u32,
        off: i32,
        code: &mut Vec<u8>,
    ) -> Result<u32, CodegenError> {
        if off == 0 {
            return Ok(base);
        }
        let busy: Vec<u32> = inst
            .uses()
            .iter()
            .filter_map(|r| r.physical())
            .map(|p| p.0.into())
            .collect();
        let address = self.scratch(func, inst, &busy)?;
        if (-2048..=2047).contains(&off) {
            // addi address, base, off
            let imm12 = (off as u32) & 0xFFF;
            let ins = 0x00000013u32 | (imm12 << 20) | (base << 15) | (address << 7);
            code.extend_from_slice(&ins.to_le_bytes());
        } else {
            Self::emit_li64(code, address as u8, off as i64);
            // add address, base, address
            let ins = 0x00000033u32 | (address << 20) | (base << 15) | (address << 7);
            code.extend_from_slice(&ins.to_le_bytes());
        }
        Ok(address)
    }

    /// The RV64A width field for an atomic access size.
    ///
    /// RV64A has word and doubleword atomics only; a byte or halfword access needs
    /// an `LR`/`SC` loop, so defaulting the width would silently widen the access.
    fn amo_funct3(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
        size: u8,
    ) -> Result<u32, CodegenError> {
        match size {
            4 => Ok(0x2),
            8 => Ok(0x3),
            other => Err(self.unsupported(
                func,
                inst,
                format!(
                    "atomic access size {other} has no RV64A encoding; the atomics are word (4) \
                     and doubleword (8) wide"
                ),
            )),
        }
    }

    /// The `funct3` width field for an integer load or store.
    ///
    /// RV64 has byte, halfword, word and doubleword memory forms only; anything
    /// else would fall through to the doubleword encoding and move eight bytes
    /// when the program asked for a different width.
    fn mem_funct3(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
        size: u8,
    ) -> Result<u32, CodegenError> {
        match size {
            1 => Ok(0x0),
            2 => Ok(0x1),
            4 => Ok(0x2),
            8 => Ok(0x3),
            other => Err(self.unsupported(
                func,
                inst,
                format!(
                    "access size {other} has no RV64 load or store encoding; the widths are 1, \
                     2, 4 and 8 bytes"
                ),
            )),
        }
    }

    /// The `funct3` width field for a floating-point load or store.
    ///
    /// `flw`/`fld` are the only float memory forms, so a byte or halfword float
    /// access has no encoding to fall back on.
    fn fp_mem_funct3(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
        size: u8,
    ) -> Result<u32, CodegenError> {
        match size {
            4 => Ok(0x2),
            8 => Ok(0x3),
            other => Err(self.unsupported(
                func,
                inst,
                format!(
                    "float access size {other} has no RV64 encoding; a stack float is 4 (flw) or \
                     8 (fld) bytes wide"
                ),
            )),
        }
    }

    /// Extract `(base_register, byte_offset)` from a frame slot or memory operand.
    fn slot_operand(op: &MachineOperand) -> Option<(u8, i32)> {
        match op {
            MachineOperand::StackSlot(slot) => Some((8, *slot)), // S0 / FP
            MachineOperand::Memory {
                base: MachineRegister::Physical(base),
                index: None,
                offset,
            } => Some((base.0, *offset)),
            _ => None,
        }
    }

    fn emit_slot_load(
        &self,
        code: &mut Vec<u8>,
        func: &MachineFunction,
        inst: &MachineInstruction,
        d_reg: u8,
        slot_op: &MachineOperand,
        size: u8,
    ) -> Result<(), CodegenError> {
        let Some((base, off)) = Self::slot_operand(slot_op) else {
            return Err(self.unsupported(
                func,
                inst,
                "a load needs a physical register destination and a frame-relative stack slot source",
            ));
        };
        let (base_reg, imm_val) = if (-2048..=2047).contains(&off) {
            (base as u32, off)
        } else {
            // Compute the address in the destination: another operand of the
            // same instruction may already be in t1 or t2.
            let scratch = if d_reg < 32 && d_reg != base {
                d_reg
            } else {
                self.scratch(func, inst, &[base.into()])? as u8
            };
            Self::emit_li64(code, scratch, off as i64);
            let add_ins = 0x00000033u32
                | ((base as u32) << 20)
                | ((scratch as u32) << 15)
                | ((scratch as u32) << 7);
            code.extend_from_slice(&add_ins.to_le_bytes());
            (scratch as u32, 0)
        };
        let imm12 = (imm_val as u32) & 0xFFF;
        let funct3 = if d_reg >= 32 {
            self.fp_mem_funct3(func, inst, size)?
        } else {
            self.mem_funct3(func, inst, size)?
        };
        let reg = if d_reg >= 32 {
            (d_reg - 32) as u32
        } else {
            d_reg as u32
        };
        let opcode = if d_reg >= 32 { 0x7 } else { 0x3 };
        let ins = opcode | (imm12 << 20) | (base_reg << 15) | (funct3 << 12) | (reg << 7);
        code.extend_from_slice(&ins.to_le_bytes());
        Ok(())
    }

    fn emit_slot_store(
        &self,
        code: &mut Vec<u8>,
        func: &MachineFunction,
        inst: &MachineInstruction,
        s_reg: u8,
        slot_op: &MachineOperand,
        size: u8,
    ) -> Result<(), CodegenError> {
        let Some((base, off)) = Self::slot_operand(slot_op) else {
            return Err(self.unsupported(
                func,
                inst,
                "a store needs a frame-relative stack slot destination and a physical register source",
            ));
        };
        let (base_reg, imm_val) = if (-2048..=2047).contains(&off) {
            (base as u32, off)
        } else {
            let scratch = self.scratch(func, inst, &[base.into(), s_reg.into()])? as u8;
            Self::emit_li64(code, scratch, off as i64);
            let add_ins = 0x00000033u32
                | ((base as u32) << 20)
                | ((scratch as u32) << 15)
                | ((scratch as u32) << 7);
            code.extend_from_slice(&add_ins.to_le_bytes());
            (scratch as u32, 0)
        };
        let imm = (imm_val as u32) & 0xFFF;
        let imm_hi = (imm >> 5) & 0x7F;
        let imm_lo = imm & 0x1F;
        let (rs2, funct3, opcode) = if s_reg >= 32 {
            (
                ((s_reg - 32) as u32) << 20,
                self.fp_mem_funct3(func, inst, size)?,
                0x27u32,
            )
        } else {
            (
                (s_reg as u32) << 20,
                self.mem_funct3(func, inst, size)?,
                0x23u32,
            )
        };
        let ins = (imm_hi << 25) | rs2 | (base_reg << 15) | (funct3 << 12) | (imm_lo << 7) | opcode;
        code.extend_from_slice(&ins.to_le_bytes());
        Ok(())
    }

    /// Emit a doubleword store relative to SP at offset `off` for register `reg`.
    ///
    /// Used only for the frame save area, where every saved GPR and FPR is 8 bytes
    /// under LP64D, so there is no width to choose.
    fn emit_store_sp(code: &mut Vec<u8>, reg: u8, off: i32) {
        let base_reg = if (-2048..=2047).contains(&off) {
            (2u32, off) // sp
        } else {
            Self::emit_li64(code, 6, off as i64); // t1 = off
            let add_ins = 0x00000033u32 | (2 << 20) | (6 << 15) | (6 << 7); // add t1, t1, sp
            code.extend_from_slice(&add_ins.to_le_bytes());
            (6u32, 0)
        };

        let imm = (base_reg.1 as u32) & 0xFFF;
        let imm_hi = (imm >> 5) & 0x7F;
        let imm_lo = imm & 0x1F;

        let (rs2, funct3, opcode) = if reg >= 32 {
            (((reg - 32) as u32) << 20, 0x3u32, 0x27u32) // fsd
        } else {
            ((reg as u32) << 20, 0x3u32, 0x23u32) // sd
        };
        let ins =
            (imm_hi << 25) | rs2 | (base_reg.0 << 15) | (funct3 << 12) | (imm_lo << 7) | opcode;
        code.extend_from_slice(&ins.to_le_bytes());
    }

    /// Emit a doubleword load relative to SP at offset `off` into register `reg`.
    fn emit_load_sp(code: &mut Vec<u8>, reg: u8, off: i32) {
        let base_reg = if (-2048..=2047).contains(&off) {
            (2u32, off) // sp
        } else {
            Self::emit_li64(code, 6, off as i64); // t1 = off
            let add_ins = 0x00000033u32 | (2 << 20) | (6 << 15) | (6 << 7); // add t1, t1, sp
            code.extend_from_slice(&add_ins.to_le_bytes());
            (6u32, 0)
        };

        let imm12 = (base_reg.1 as u32) & 0xFFF;
        let (rd, opcode) = if reg >= 32 {
            ((reg - 32) as u32, 0x7u32) // fld
        } else {
            (reg as u32, 0x3u32) // ld
        };
        let ins = opcode | (imm12 << 20) | (base_reg.0 << 15) | (0x3 << 12) | (rd << 7);
        code.extend_from_slice(&ins.to_le_bytes());
    }

    /// Emit 64-bit immediate loading into register `rd`.
    fn emit_li64(code: &mut Vec<u8>, rd: u8, imm: i64) {
        if (-2048..=2047).contains(&imm) {
            // addi rd, x0, imm12
            let imm12 = (imm as u32) & 0xFFF;
            let ins = 0x00000013u32 | (imm12 << 20) | ((rd as u32) << 7);
            code.extend_from_slice(&ins.to_le_bytes());
        } else if imm >= i32::MIN as i64 && imm <= i32::MAX as i64 {
            let val32 = imm as i32;
            let hi20 = (((val32.wrapping_add(0x800)) as u32) >> 12) & 0xF_FFFF;
            let lo12 = (val32 as u32) & 0xFFF;
            // lui rd, hi20
            let lui = 0x00000037u32 | (hi20 << 12) | ((rd as u32) << 7);
            code.extend_from_slice(&lui.to_le_bytes());
            if lo12 != 0 {
                // addiw rd, rd, lo12
                let addiw = 0x0000001Bu32 | (lo12 << 20) | ((rd as u32) << 15) | ((rd as u32) << 7);
                code.extend_from_slice(&addiw.to_le_bytes());
            }
        } else {
            // Build the upper bits first, then shift in 12 at a time. This needs
            // no other register, so any may hold a live value.
            let low = (imm << 52) >> 52;
            Self::emit_li64(code, rd, imm.wrapping_sub(low) >> 12);
            // slli rd, rd, 12
            let slli = 0x00001013u32 | (12 << 20) | ((rd as u32) << 15) | ((rd as u32) << 7);
            code.extend_from_slice(&slli.to_le_bytes());
            if low != 0 {
                // addi rd, rd, low
                let addi = 0x00000013u32
                    | ((low as u32 & 0xFFF) << 20)
                    | ((rd as u32) << 15)
                    | ((rd as u32) << 7);
                code.extend_from_slice(&addi.to_le_bytes());
            }
        }
    }

    fn emit(code: &mut Vec<u8>, ins: u32) {
        code.extend_from_slice(&ins.to_le_bytes());
    }

    /// The format bit of a float instruction of `size` bytes.
    fn fp_format(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
        size: u8,
    ) -> Result<u32, CodegenError> {
        match size {
            4 => Ok(0),
            8 => Ok(1 << 25),
            _ => Err(self.unsupported(
                func,
                inst,
                "scalar FP size must be 4 (FP32) or 8 (FP64) bytes",
            )),
        }
    }

    /// Fill the upper half of `f` with ones, as single-precision instructions
    /// require. Moves carry the bits of a float as they are, so the upper half
    /// may hold anything.
    fn box_single(code: &mut Vec<u8>, f: u32, scratch: u32) {
        // fmv.x.d scratch, f; fmv.w.x f, scratch
        Self::emit(code, 0xE200_0053 | (f << 15) | (scratch << 7));
        Self::emit(code, 0xF000_0053 | (scratch << 15) | (f << 7));
    }

    /// `rd = cc` of the float comparison `a` with `b`, meaning what `cc` means
    /// after x86's `ucomisd`. `scratch` must differ from `rd`.
    fn emit_float_condition(
        code: &mut Vec<u8>,
        rd: u32,
        cc: ConditionCode,
        (a, b, format): (u32, u32, u32),
        scratch: u32,
    ) {
        let compare = |funct3: u32, to: u32, x: u32, y: u32| {
            0xA000_0053 | format | (y << 20) | (x << 15) | (funct3 << 12) | (to << 7)
        };
        let (le, lt, eq) = (0, 1, 2);
        let invert = |code: &mut Vec<u8>, r: u32| {
            Self::emit(code, 0x0010_4013 | (r << 15) | (r << 7));
        };
        let ordered = |code: &mut Vec<u8>, to: u32, other: u32| {
            Self::emit(code, compare(eq, to, a, a));
            if a != b {
                Self::emit(code, compare(eq, other, b, b));
                Self::emit(code, 0x0000_7033 | (other << 20) | (to << 15) | (to << 7));
            }
        };
        match cc {
            ConditionCode::Above => Self::emit(code, compare(lt, rd, b, a)),
            ConditionCode::BelowOrEqual => {
                Self::emit(code, compare(lt, rd, b, a));
                invert(code, rd);
            }
            ConditionCode::AboveOrEqual => Self::emit(code, compare(le, rd, b, a)),
            ConditionCode::Below => {
                Self::emit(code, compare(le, rd, b, a));
                invert(code, rd);
            }
            ConditionCode::NotParity => ordered(code, rd, scratch),
            ConditionCode::Parity => {
                ordered(code, rd, scratch);
                invert(code, rd);
            }
            ConditionCode::Equal
            | ConditionCode::Zero
            | ConditionCode::LessOrEqual
            | ConditionCode::NotEqual
            | ConditionCode::NotZero
            | ConditionCode::GreaterThan => {
                // Ordered is in `rd` while `scratch` holds the second half.
                ordered(code, rd, scratch);
                invert(code, rd);
                Self::emit(code, compare(eq, scratch, a, b));
                Self::emit(code, 0x0000_6033 | (scratch << 20) | (rd << 15) | (rd << 7));
                if matches!(
                    cc,
                    ConditionCode::NotEqual | ConditionCode::NotZero | ConditionCode::GreaterThan
                ) {
                    invert(code, rd);
                }
            }
            ConditionCode::LessThan => Self::emit_li64(code, rd as u8, 0),
            ConditionCode::GreaterOrEqual => Self::emit_li64(code, rd as u8, 1),
            ConditionCode::Overflow | ConditionCode::NoOverflow => {
                unreachable!("overflow is rejected before encoding")
            }
        }
    }

    /// `t1` or `t2`, whichever `busy` does not name. A spilled operand arrives in
    /// one of them.
    fn scratch(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
        busy: &[u32],
    ) -> Result<u32, CodegenError> {
        [6, 7]
            .into_iter()
            .find(|r| !busy.contains(r))
            .ok_or_else(|| self.unsupported(func, inst, "both scratch registers are in use"))
    }

    /// Validate a `slli`/`srli`/`srai` shift amount.
    ///
    /// The 6-bit `shamt` field wraps at 64, so masking an out-of-range constant
    /// would silently shift by a different amount than the program asked for.
    fn shift_amount(
        &self,
        func: &MachineFunction,
        inst: &MachineInstruction,
        val: i64,
        mnemonic: &str,
    ) -> Result<u32, CodegenError> {
        if (0..64).contains(&val) {
            Ok(val as u32)
        } else {
            Err(self.unsupported(
                func,
                inst,
                format!(
                    "{mnemonic} shift amount {val} does not fit the 6-bit shamt field; masking it \
                     to {} would shift by a different amount than the program asked for",
                    (val as u32) & 0x3F
                ),
            ))
        }
    }

    /// Encode a conditional branch, or `None` when the condition has no branch form.
    ///
    /// `Parity` and `NotParity` need a flag RV64 does not have; mapping them onto
    /// `beq` would take a branch on values nothing compared.
    fn encode_branch(cc: ConditionCode, rs1: u32, rs2: u32, disp: i32) -> Option<u32> {
        let (funct3, actual_rs1, actual_rs2) = match cc {
            ConditionCode::Equal | ConditionCode::Zero => (0x0, rs1, rs2),
            ConditionCode::NotEqual | ConditionCode::NotZero => (0x1, rs1, rs2),
            ConditionCode::LessThan => (0x4, rs1, rs2),
            ConditionCode::GreaterOrEqual => (0x5, rs1, rs2),
            ConditionCode::GreaterThan => (0x4, rs2, rs1),
            ConditionCode::LessOrEqual => (0x5, rs2, rs1),
            ConditionCode::Below => (0x6, rs1, rs2),
            ConditionCode::AboveOrEqual => (0x7, rs1, rs2),
            ConditionCode::Above => (0x6, rs2, rs1),
            ConditionCode::BelowOrEqual => (0x7, rs2, rs1),
            ConditionCode::Parity
            | ConditionCode::NotParity
            | ConditionCode::Overflow
            | ConditionCode::NoOverflow => return None,
        };
        let imm = ((disp >> 1) as u32) & 0xFFF;
        let imm12 = (imm >> 11) & 1;
        let imm10_5 = (imm >> 4) & 0x3F;
        let imm4_1 = imm & 0xF;
        let imm11 = (imm >> 10) & 1;
        Some(
            (imm12 << 31)
                | (imm10_5 << 25)
                | (actual_rs2 << 20)
                | (actual_rs1 << 15)
                | (funct3 << 12)
                | (imm4_1 << 8)
                | (imm11 << 7)
                | 0x63,
        )
    }

    /// Generate function code and collect the relocations its instruction pairs
    /// need, with offsets relative to the start of the function.
    pub fn generate_function_with_relocs(
        &mut self,
        func: &MachineFunction,
    ) -> Result<FunctionCodeWithRelocs, CodegenError> {
        self.encode_branches(func, false)
    }

    // Keep short branches on the normal path. If any conditional edge
    // overflows, re-emit the function once with inverted branches over JAL.
    // Re-emission recomputes labels and relocations together.
    fn encode_branches(
        &mut self,
        original: &MachineFunction,
        long: bool,
    ) -> Result<FunctionCodeWithRelocs, CodegenError> {
        let func = original;
        if !self.target.architecture.is_64bit() {
            return Err(CodegenError::new(
                self.target.triple_string(),
                "the RISC-V backend only implements RV64 (doubleword) encodings; refusing to emit RV32-invalid code",
            )
            .with_arch("riscv32")
            .with_function(func.name.clone()));
        }

        let mut expanded = func.clone();
        Self::expand_parallel_moves(&mut expanded)?;
        let func = &expanded;

        if let Some(reg) = first_unallocated_reg(func) {
            return Err(CodegenError::new(
                self.target.triple_string(),
                format!(
                    "unallocated register {:?} reached the RISC-V encoder; \
                     lower_module must run register allocation before emit_object",
                    reg
                ),
            )
            .with_arch("riscv64")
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
        let mut branch_fixups: Vec<(usize, String, bool, ConditionCode, u32, u32)> = Vec::new();
        let mut relocs: Vec<AdobRelocation> = Vec::new();

        // Find modified callee-saved registers in function body
        let mut used_callee_gprs: Vec<u8> = Vec::new();
        let mut used_callee_fprs: Vec<u8> = Vec::new();

        for block in &func.blocks {
            for inst in &block.instructions {
                for def in inst.defs() {
                    if let Some(p) = def.physical() {
                        if RISCV_CALLEE_SAVED_GPR.contains(&p)
                            && p.0 != 8
                            && !used_callee_gprs.contains(&p.0)
                        {
                            used_callee_gprs.push(p.0);
                        } else if p.0 >= 32 && p.0 < 64 {
                            let callee_fp = [40u8, 41, 50, 51, 52, 53, 54, 55, 56, 57, 58, 59];
                            if callee_fp.contains(&p.0) && !used_callee_fprs.contains(&p.0) {
                                used_callee_fprs.push(p.0);
                            }
                        }
                    }
                }
            }
        }
        used_callee_gprs.sort_unstable();
        used_callee_fprs.sort_unstable();

        // Calculate dynamic stack frame size
        // Fixed saves: ra (8), s0/fp (8) = 16 bytes
        let callee_save_bytes = (used_callee_gprs.len() + used_callee_fprs.len()) * 8;
        let unaligned_frame = 16 + callee_save_bytes + (func.stack_size as usize);
        let frame_size = (unaligned_frame + 15) & !15;

        // Emit Prologue:
        // Adjust SP
        if (-(frame_size as i64)) >= -2048 {
            let imm12 = (-(frame_size as i32) as u32) & 0xFFF;
            let addi_sp = 0x00010113u32 | (imm12 << 20); // addi sp, sp, -frame_size
            code.extend_from_slice(&addi_sp.to_le_bytes());
        } else {
            Self::emit_li64(&mut code, 6, -(frame_size as i64)); // t1 = -frame_size
            let add_sp = 0x00010133u32 | (6 << 20) | (2 << 15) | (2 << 7); // add sp, sp, t1
            code.extend_from_slice(&add_sp.to_le_bytes());
        }

        // Save RA and S0 above the other callee-saved registers. The locals and
        // spills are [s0 - stack_size, s0), the top of the frame.
        let ra_off = callee_save_bytes as i32;
        let s0_off = ra_off + 8;

        Self::emit_store_sp(&mut code, 1, ra_off); // sd ra, ra_off(sp)
        Self::emit_store_sp(&mut code, 8, s0_off); // sd s0, s0_off(sp)

        // Save additional callee-saved GPRs and FPRs at bottom of frame
        let mut save_off = 0;
        for &gpr in &used_callee_gprs {
            Self::emit_store_sp(&mut code, gpr, save_off);
            save_off += 8;
        }
        for &fpr in &used_callee_fprs {
            Self::emit_store_sp(&mut code, fpr, save_off);
            save_off += 8;
        }

        let emit_epilogue = |code: &mut Vec<u8>| {
            for (i, &reg) in used_callee_gprs.iter().chain(&used_callee_fprs).enumerate() {
                Self::emit_load_sp(code, reg, i as i32 * 8);
            }
            Self::emit_load_sp(code, 1, ra_off); // ld ra, ra_off(sp)
            Self::emit_load_sp(code, 8, s0_off); // ld s0, s0_off(sp)
            if (frame_size as i64) <= 2047 {
                let imm12 = (frame_size as u32) & 0xFFF;
                let addi_sp = 0x00010113u32 | (imm12 << 20); // addi sp, sp, frame_size
                code.extend_from_slice(&addi_sp.to_le_bytes());
            } else {
                Self::emit_li64(code, 6, frame_size as i64); // t1 = frame_size
                let add_sp = 0x00010133u32 | (6 << 20) | (2 << 15) | (2 << 7); // add sp, sp, t1
                code.extend_from_slice(&add_sp.to_le_bytes());
            }
            code.extend_from_slice(&0x00008067u32.to_le_bytes()); // ret: jalr x0, 0(ra)
        };

        // Set frame pointer s0 = sp + frame_size
        if (frame_size as i64) <= 2047 {
            let imm12 = (frame_size as u32) & 0xFFF;
            let addi_s0 = 0x00010413u32 | (imm12 << 20); // addi s0, sp, frame_size
            code.extend_from_slice(&addi_s0.to_le_bytes());
        } else {
            Self::emit_li64(&mut code, 6, frame_size as i64);
            let add_s0 = 0x00010433u32 | (6 << 20) | (2 << 15) | (8 << 7); // add s0, sp, t1
            code.extend_from_slice(&add_s0.to_le_bytes());
        }

        // Track last comparison registers (rs1, rs2) for SetCc and BranchCc, which
        // compare them again since there are no flags. An immediate is loaded into
        // t2 by the reader, so nothing in between can overwrite it.
        //
        // `None` means no `Compare` has produced flags yet. Defaulting to a pair of
        // registers would make a `SetCc`/`BranchCc` that lost its `Compare` encode a
        // real branch on values nothing compared, so the absence is kept explicit and
        // reported.
        let mut last_cmp_regs: Option<(u32, Result<u32, i64>)> = None;
        // The operands and format of the last float comparison.
        let mut last_fcmp: Option<(u32, u32, u32)> = None;

        for block in &func.blocks {
            label_offsets.insert(block.label.clone(), code.len());
            // Flags from a previous block do not survive the jump into this one.
            last_cmp_regs = None;
            last_fcmp = None;

            for (index, inst) in block.instructions.iter().enumerate() {
                if let (Some((a, b, _)), Some(previous)) = (
                    last_fcmp,
                    index.checked_sub(1).map(|i| &block.instructions[i]),
                ) && (!matches!(previous, MachineInstruction::FCmp { .. })
                    && !previous.preserves_flags()
                    || previous
                        .defs()
                        .iter()
                        .filter_map(|r| r.physical())
                        .any(|p| u32::from(p.0) == a + 32 || u32::from(p.0) == b + 32))
                {
                    last_fcmp = None;
                }
                // `lower_module` keeps copies of operands that change before the
                // comparison is read. Without them the reader below reports it.
                if let (Some((r1, r2)), Some(previous)) = (
                    last_cmp_regs,
                    index.checked_sub(1).map(|i| &block.instructions[i]),
                ) && previous
                    .defs()
                    .iter()
                    .filter_map(|r| r.physical())
                    .any(|p| u32::from(p.0) == r1 || r2 == Ok(u32::from(p.0)))
                {
                    last_cmp_regs = None;
                }
                match inst {
                    MachineInstruction::Nop => {
                        // NOP: addi x0, x0, 0
                        code.extend_from_slice(&0x00000013u32.to_le_bytes());
                    }
                    MachineInstruction::Return => {
                        emit_epilogue(&mut code);
                    }
                    MachineInstruction::Move { dst, src } => {
                        let (d, s) = (get_reg(dst), get_reg(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            if d_reg >= 32 && s_reg >= 32 {
                                // fsgnj.d fd, fs, fs (Float to Float)
                                let fd = (d_reg - 32) as u32;
                                let fs = (s_reg - 32) as u32;
                                let ins = 0x22000053u32 | (fs << 20) | (fs << 15) | (fd << 7);
                                code.extend_from_slice(&ins.to_le_bytes());
                            } else if d_reg >= 32 && s_reg < 32 {
                                // fmv.d.x fd, rs (GPR to Float)
                                let fd = (d_reg - 32) as u32;
                                let ins = 0xF2000053u32 | ((s_reg as u32) << 15) | (fd << 7);
                                code.extend_from_slice(&ins.to_le_bytes());
                            } else if d_reg < 32 && s_reg >= 32 {
                                // fmv.x.d rd, fs (Float to GPR)
                                let fs = (s_reg - 32) as u32;
                                let ins = 0xE2000053u32 | (fs << 15) | ((d_reg as u32) << 7);
                                code.extend_from_slice(&ins.to_le_bytes());
                            } else {
                                // addi rd, rs, 0 (MV rd, rs)
                                let ins =
                                    0x00000013u32 | ((s_reg as u32) << 15) | ((d_reg as u32) << 7);
                                code.extend_from_slice(&ins.to_le_bytes());
                            }
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) =
                            (get_gpr(dst), src)
                        {
                            Self::emit_li64(&mut code, d_reg, *val);
                        } else if let (Some(d_reg), MachineOperand::FloatImmediate(val)) =
                            (get_gpr(dst), src)
                        {
                            Self::emit_li64(&mut code, d_reg, val.to_bits() as i64);
                        } else if let (
                            Some(d_reg),
                            MachineOperand::Immediate(_) | MachineOperand::FloatImmediate(_),
                        ) = (get_fpr(dst), src)
                        {
                            let bits = match src {
                                MachineOperand::FloatImmediate(val) => val.to_bits() as i64,
                                MachineOperand::Immediate(val) => *val,
                                _ => unreachable!(),
                            };
                            let from = if bits == 0 {
                                0
                            } else {
                                Self::emit_li64(&mut code, 6, bits);
                                6
                            };
                            // fmv.d.x fd, from
                            Self::emit(
                                &mut code,
                                0xF200_0053 | (from << 15) | (u32::from(d_reg - 32) << 7),
                            );
                        } else if let (Some((base, _)), MachineOperand::FloatImmediate(val)) =
                            (Self::slot_operand(dst), src)
                        {
                            let tmp = if base == 7 { 6 } else { 7 };
                            Self::emit_li64(&mut code, tmp, val.to_bits() as i64);
                            self.emit_slot_store(&mut code, func, inst, tmp, dst, 8)?;
                        } else if let (Some(d_reg), MachineOperand::Symbol(sym)) =
                            (get_gpr(dst), src)
                        {
                            // auipc rd, %pcrel_hi(sym) followed by addi rd, rd, %pcrel_lo(sym)
                            relocs.push(AdobRelocation::new(
                                code.len() as u64,
                                0,
                                sym.clone(),
                                RelocationKind::RiscV_PcrelHi20,
                                0,
                            ));
                            let auipc = 0x00000017u32 | ((d_reg as u32) << 7);
                            code.extend_from_slice(&auipc.to_le_bytes());

                            // The LO12 half is relative to the AUIPC, not to this
                            // ADDI. The generic relocation engine subtracts each
                            // relocation's own address, so +4 cancels the gap
                            // between the two words. This holds only while the
                            // pair stays adjacent and uncompressed.
                            relocs.push(AdobRelocation::new(
                                code.len() as u64,
                                0,
                                sym.clone(),
                                RelocationKind::RiscV_PcrelLo12I,
                                4,
                            ));
                            let addi =
                                0x00000013u32 | ((d_reg as u32) << 15) | ((d_reg as u32) << 7);
                            code.extend_from_slice(&addi.to_le_bytes());
                        } else if let (Some(d_reg), Some(_)) =
                            (get_reg(dst), Self::slot_operand(src))
                        {
                            self.emit_slot_load(&mut code, func, inst, d_reg, src, 8)?;
                        } else if let (Some(_), Some(s_reg)) =
                            (Self::slot_operand(dst), get_reg(src))
                        {
                            self.emit_slot_store(&mut code, func, inst, s_reg, dst, 8)?;
                        } else if let (Some(_), MachineOperand::Immediate(val)) =
                            (Self::slot_operand(dst), src)
                        {
                            let (base, _) = Self::slot_operand(dst).expect("checked above");
                            let tmp = if base == 7 { 6 } else { 7 };
                            Self::emit_li64(&mut code, tmp, *val);
                            self.emit_slot_store(&mut code, func, inst, tmp, dst, 8)?;
                        } else if let (Some(_), Some(_)) =
                            (Self::slot_operand(dst), Self::slot_operand(src))
                        {
                            let (base, _) = Self::slot_operand(dst).expect("checked above");
                            let tmp = if base == 7 { 6 } else { 7 };
                            self.emit_slot_load(&mut code, func, inst, tmp, src, 8)?;
                            self.emit_slot_store(&mut code, func, inst, tmp, dst, 8)?;
                        } else {
                            let detail = match (dst, src) {
                                (MachineOperand::Register(_), other)
                                | (other, MachineOperand::Register(_)) => {
                                    format!("no move form covers a register and {:?}", other)
                                }
                                _ => {
                                    "neither operand is an encodable physical register".to_string()
                                }
                            };
                            return Err(self.unsupported(func, inst, detail));
                        }
                    }
                    MachineInstruction::Add { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // add rd, rd, rs2
                            let ins = 0x00000033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) = (d, src) {
                            if *val >= -2048 && *val <= 2047 {
                                let imm12 = (*val as u32) & 0xFFF;
                                let ins = 0x00000013u32
                                    | (imm12 << 20)
                                    | ((d_reg as u32) << 15)
                                    | ((d_reg as u32) << 7);
                                code.extend_from_slice(&ins.to_le_bytes());
                            } else {
                                let tmp = self.scratch(func, inst, &[d_reg.into()])?;
                                Self::emit_li64(&mut code, tmp as u8, *val);
                                let ins = 0x00000033u32
                                    | (tmp << 20)
                                    | ((d_reg as u32) << 15)
                                    | ((d_reg as u32) << 7);
                                code.extend_from_slice(&ins.to_le_bytes());
                            }
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "no add form covers this destination and source; the destination \
                                 must be a general-purpose register and the source a \
                                 general-purpose register or an immediate",
                            ));
                        }
                    }
                    MachineInstruction::Sub { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // sub rd, rd, rs2
                            let ins = 0x40000033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) = (d, src) {
                            let tmp = self.scratch(func, inst, &[d_reg.into()])?;
                            Self::emit_li64(&mut code, tmp as u8, *val);
                            let ins = 0x40000033u32
                                | (tmp << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "no sub form covers this destination and source; the destination \
                                 must be a general-purpose register and the source a \
                                 general-purpose register or an immediate",
                            ));
                        }
                    }
                    MachineInstruction::Mul { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // mul rd, rd, rs2
                            let ins = 0x02000033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "mul needs two general-purpose register operands; there is no \
                                 multiply-immediate form here",
                            ));
                        }
                    }
                    MachineInstruction::Div { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // div rd, rd, rs2
                            let ins = 0x02004033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "div needs two general-purpose register operands; there is no \
                                 divide-immediate form here",
                            ));
                        }
                    }
                    MachineInstruction::UDiv { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // divu rd, rd, rs2
                            let ins = 0x02005033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "udiv needs two general-purpose register operands; there is no \
                                 divide-immediate form here",
                            ));
                        }
                    }
                    MachineInstruction::UMulHigh { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // mulhu rd, rd, rs2
                            let ins = 0x02003033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "umulh needs two general-purpose register operands",
                            ));
                        }
                    }
                    MachineInstruction::Mod { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // rem rd, rd, rs2
                            let ins = 0x02006033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "rem needs two general-purpose register operands; there is no \
                                 remainder-immediate form here",
                            ));
                        }
                    }
                    MachineInstruction::UMod { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // remu rd, rd, rs2
                            let ins = 0x02007033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "remu needs two general-purpose register operands; there is no \
                                 remainder-immediate form here",
                            ));
                        }
                    }
                    MachineInstruction::Neg { dst } => {
                        if let Some(d_reg) = get_gpr(dst) {
                            // neg rd, rd -> sub rd, x0, rd
                            let ins =
                                0x40000033u32 | ((d_reg as u32) << 20) | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "neg destination must be a general-purpose register",
                            ));
                        }
                    }
                    MachineInstruction::Not { dst } => {
                        if let Some(d_reg) = get_gpr(dst) {
                            // not rd, rd -> xori rd, rd, -1
                            let ins =
                                0xFFF04013u32 | ((d_reg as u32) << 15) | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "not destination must be a general-purpose register",
                            ));
                        }
                    }
                    MachineInstruction::And { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            let ins = 0x00007033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) = (d, src) {
                            if *val >= -2048 && *val <= 2047 {
                                let imm12 = (*val as u32) & 0xFFF;
                                let ins = 0x00007013u32
                                    | (imm12 << 20)
                                    | ((d_reg as u32) << 15)
                                    | ((d_reg as u32) << 7);
                                code.extend_from_slice(&ins.to_le_bytes());
                            } else {
                                let tmp = self.scratch(func, inst, &[d_reg.into()])?;
                                Self::emit_li64(&mut code, tmp as u8, *val);
                                let ins = 0x00007033u32
                                    | (tmp << 20)
                                    | ((d_reg as u32) << 15)
                                    | ((d_reg as u32) << 7);
                                code.extend_from_slice(&ins.to_le_bytes());
                            }
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "no and form covers this destination and source",
                            ));
                        }
                    }
                    MachineInstruction::Or { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            let ins = 0x00006033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) = (d, src) {
                            if *val >= -2048 && *val <= 2047 {
                                let imm12 = (*val as u32) & 0xFFF;
                                let ins = 0x00006013u32
                                    | (imm12 << 20)
                                    | ((d_reg as u32) << 15)
                                    | ((d_reg as u32) << 7);
                                code.extend_from_slice(&ins.to_le_bytes());
                            } else {
                                let tmp = self.scratch(func, inst, &[d_reg.into()])?;
                                Self::emit_li64(&mut code, tmp as u8, *val);
                                let ins = 0x00006033u32
                                    | (tmp << 20)
                                    | ((d_reg as u32) << 15)
                                    | ((d_reg as u32) << 7);
                                code.extend_from_slice(&ins.to_le_bytes());
                            }
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "no or form covers this destination and source",
                            ));
                        }
                    }
                    MachineInstruction::Xor { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            let ins = 0x00004033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) = (d, src) {
                            if *val >= -2048 && *val <= 2047 {
                                let imm12 = (*val as u32) & 0xFFF;
                                let ins = 0x00004013u32
                                    | (imm12 << 20)
                                    | ((d_reg as u32) << 15)
                                    | ((d_reg as u32) << 7);
                                code.extend_from_slice(&ins.to_le_bytes());
                            } else {
                                let tmp = self.scratch(func, inst, &[d_reg.into()])?;
                                Self::emit_li64(&mut code, tmp as u8, *val);
                                let ins = 0x00004033u32
                                    | (tmp << 20)
                                    | ((d_reg as u32) << 15)
                                    | ((d_reg as u32) << 7);
                                code.extend_from_slice(&ins.to_le_bytes());
                            }
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "no xor form covers this destination and source",
                            ));
                        }
                    }
                    MachineInstruction::Shl { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // sll rd, rd, rs2
                            let ins = 0x00001033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) = (d, src) {
                            // slli rd, rd, shamt
                            let shamt = self.shift_amount(func, inst, *val, "slli")?;
                            let ins = 0x00001013u32
                                | (shamt << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "no shift-left form covers this destination and source",
                            ));
                        }
                    }
                    MachineInstruction::Shr { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // srl rd, rd, rs2
                            let ins = 0x00005033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) = (d, src) {
                            // srli rd, rd, shamt
                            let shamt = self.shift_amount(func, inst, *val, "srli")?;
                            let ins = 0x00005013u32
                                | (shamt << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "no logical shift-right form covers this destination and source",
                            ));
                        }
                    }
                    MachineInstruction::Sar { dst, src } => {
                        let (d, s) = (get_gpr(dst), get_gpr(src));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            // sra rd, rd, rs2
                            let ins = 0x40005033u32
                                | ((s_reg as u32) << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) = (d, src) {
                            // srai rd, rd, shamt
                            let shamt = self.shift_amount(func, inst, *val, "srai")?;
                            let ins = 0x40005013u32
                                | (shamt << 20)
                                | ((d_reg as u32) << 15)
                                | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "no arithmetic shift-right form covers this destination and source",
                            ));
                        }
                    }
                    MachineInstruction::Compare { lhs, rhs } => {
                        last_fcmp = None;
                        let (d, s) = (get_gpr(lhs), get_gpr(rhs));
                        if let (Some(d_reg), Some(s_reg)) = (d, s) {
                            last_cmp_regs = Some((d_reg as u32, Ok(s_reg as u32)));
                        } else if let (Some(d_reg), MachineOperand::Immediate(val)) = (d, rhs) {
                            let rhs = if *val == 0 { Ok(0) } else { Err(*val) }; // x0
                            last_cmp_regs = Some((d_reg as u32, rhs));
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "compare needs a general-purpose register operand and a register \
                                 or immediate operand; the flags it produces are what the next \
                                 setcc or branchcc reads, so nothing can stand in for it",
                            ));
                        }
                    }
                    MachineInstruction::SetCc { dst, cc }
                        if last_fcmp.is_some()
                            && !matches!(
                                cc,
                                ConditionCode::Overflow | ConditionCode::NoOverflow
                            ) =>
                    {
                        let Some(d_reg) = get_gpr(dst) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "setcc destination must be a general-purpose register",
                            ));
                        };
                        let rd = u32::from(d_reg);
                        let scratch = self.scratch(func, inst, &[rd])?;
                        let compared = last_fcmp.expect("checked above");
                        Self::emit_float_condition(&mut code, rd, *cc, compared, scratch);
                    }
                    MachineInstruction::SetCc { dst, cc } => {
                        if let Some(d_reg) = get_gpr(dst) {
                            let rd = d_reg as u32;
                            let Some((r1, r2)) = last_cmp_regs else {
                                return Err(self.unsupported(
                                    func,
                                    inst,
                                    "no compare produced the flags this setcc reads; the register \
                                     pair it would branch on is either stale or from another \
                                     block, and encoding a guess would test values nothing \
                                     compared",
                                ));
                            };
                            let r2 = Self::compared_register(&mut code, r2);
                            match cc {
                                ConditionCode::Equal | ConditionCode::Zero => {
                                    // sub t1, r1, r2; sltiu rd, t1, 1 (seqz rd, t1)
                                    let sub_ins =
                                        0x40000033u32 | (r2 << 20) | (r1 << 15) | (6 << 7);
                                    let seqz_ins = 0x00133013u32 | (6 << 15) | (rd << 7);
                                    code.extend_from_slice(&sub_ins.to_le_bytes());
                                    code.extend_from_slice(&seqz_ins.to_le_bytes());
                                }
                                ConditionCode::NotEqual | ConditionCode::NotZero => {
                                    // sub t1, r1, r2; sltu rd, x0, t1 (snez rd, t1)
                                    let sub_ins =
                                        0x40000033u32 | (r2 << 20) | (r1 << 15) | (6 << 7);
                                    let snez_ins = 0x00003033u32 | (6 << 20) | (rd << 7);
                                    code.extend_from_slice(&sub_ins.to_le_bytes());
                                    code.extend_from_slice(&snez_ins.to_le_bytes());
                                }
                                ConditionCode::LessThan => {
                                    // slt rd, r1, r2
                                    let ins = 0x00002033u32 | (r2 << 20) | (r1 << 15) | (rd << 7);
                                    code.extend_from_slice(&ins.to_le_bytes());
                                }
                                ConditionCode::GreaterThan => {
                                    // slt rd, r2, r1
                                    let ins = 0x00002033u32 | (r1 << 20) | (r2 << 15) | (rd << 7);
                                    code.extend_from_slice(&ins.to_le_bytes());
                                }
                                ConditionCode::GreaterOrEqual => {
                                    // slt rd, r1, r2; xori rd, rd, 1
                                    let slt_ins =
                                        0x00002033u32 | (r2 << 20) | (r1 << 15) | (rd << 7);
                                    let xori_ins = 0x00104013u32 | (rd << 15) | (rd << 7);
                                    code.extend_from_slice(&slt_ins.to_le_bytes());
                                    code.extend_from_slice(&xori_ins.to_le_bytes());
                                }
                                ConditionCode::LessOrEqual => {
                                    // slt rd, r2, r1; xori rd, rd, 1
                                    let slt_ins =
                                        0x00002033u32 | (r1 << 20) | (r2 << 15) | (rd << 7);
                                    let xori_ins = 0x00104013u32 | (rd << 15) | (rd << 7);
                                    code.extend_from_slice(&slt_ins.to_le_bytes());
                                    code.extend_from_slice(&xori_ins.to_le_bytes());
                                }
                                ConditionCode::Below => {
                                    // sltu rd, r1, r2
                                    let ins = 0x00003033u32 | (r2 << 20) | (r1 << 15) | (rd << 7);
                                    code.extend_from_slice(&ins.to_le_bytes());
                                }
                                ConditionCode::Above => {
                                    // sltu rd, r2, r1
                                    let ins = 0x00003033u32 | (r1 << 20) | (r2 << 15) | (rd << 7);
                                    code.extend_from_slice(&ins.to_le_bytes());
                                }
                                ConditionCode::AboveOrEqual => {
                                    // sltu rd, r1, r2; xori rd, rd, 1
                                    let sltu_ins =
                                        0x00003033u32 | (r2 << 20) | (r1 << 15) | (rd << 7);
                                    let xori_ins = 0x00104013u32 | (rd << 15) | (rd << 7);
                                    code.extend_from_slice(&sltu_ins.to_le_bytes());
                                    code.extend_from_slice(&xori_ins.to_le_bytes());
                                }
                                ConditionCode::BelowOrEqual => {
                                    // sltu rd, r2, r1; xori rd, rd, 1
                                    let sltu_ins =
                                        0x00003033u32 | (r1 << 20) | (r2 << 15) | (rd << 7);
                                    let xori_ins = 0x00104013u32 | (rd << 15) | (rd << 7);
                                    code.extend_from_slice(&sltu_ins.to_le_bytes());
                                    code.extend_from_slice(&xori_ins.to_le_bytes());
                                }
                                ConditionCode::Parity
                                | ConditionCode::NotParity
                                | ConditionCode::Overflow
                                | ConditionCode::NoOverflow => {
                                    // RISC-V has no parity or carry flag to read; encoding these
                                    // as a constant, or as another condition, changes what the
                                    // program tests.
                                    return Err(self.unsupported(
                                        func,
                                        inst,
                                        "the RV64 compare/setcc pair has no parity condition to \
                                         encode, and no other condition means the same thing",
                                    ));
                                }
                            }
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "setcc destination must be a general-purpose register",
                            ));
                        }
                    }
                    MachineInstruction::Branch { target } => {
                        let offset = code.len();
                        branch_fixups.push((
                            offset,
                            target.clone(),
                            false,
                            ConditionCode::Equal,
                            0,
                            0,
                        ));
                        code.extend_from_slice(&0x0000006Fu32.to_le_bytes()); // JAL x0, #0
                    }
                    MachineInstruction::BranchCc { cc, target }
                        if last_fcmp.is_some()
                            && !matches!(
                                cc,
                                ConditionCode::Overflow | ConditionCode::NoOverflow
                            ) =>
                    {
                        let compared = last_fcmp.expect("checked above");
                        Self::emit_float_condition(&mut code, 6, *cc, compared, 7);
                        if long {
                            // Skip the JAL when the computed predicate is false.
                            Self::emit(
                                &mut code,
                                Self::encode_branch(ConditionCode::Equal, 6, 0, 8)
                                    .expect("equality has a branch form"),
                            );
                        }
                        branch_fixups.push((
                            code.len(),
                            target.clone(),
                            !long,
                            ConditionCode::NotEqual,
                            6,
                            0,
                        ));
                        Self::emit(&mut code, if long { 0x6f } else { 0x63 });
                    }
                    MachineInstruction::BranchCc { cc, target } => {
                        let (r1, r2) = match last_cmp_regs {
                            Some(pair) => pair,
                            None => {
                                return Err(self.unsupported(
                                    func,
                                    inst,
                                    "no compare produced the flags this branch reads",
                                ));
                            }
                        };
                        if matches!(
                            cc,
                            ConditionCode::Parity
                                | ConditionCode::NotParity
                                | ConditionCode::Overflow
                                | ConditionCode::NoOverflow
                        ) {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "the RV64 branch forms have no parity condition to encode",
                            ));
                        }
                        let r2 = Self::compared_register(&mut code, r2);
                        if long {
                            // All supported B-type predicates come in inverse
                            // pairs differing in bit 0 of funct3 (bit 12).
                            let branch = Self::encode_branch(*cc, r1, r2, 8).ok_or_else(|| {
                                self.unsupported(func, inst, "no inverse branch for this condition")
                            })?;
                            Self::emit(&mut code, branch ^ (1 << 12));
                        }
                        branch_fixups.push((code.len(), target.clone(), !long, *cc, r1, r2));
                        Self::emit(&mut code, if long { 0x6f } else { 0x63 });
                    }
                    MachineInstruction::Call { target, .. } => {
                        if let Some(r) = get_gpr(target) {
                            // JALR ra, 0(rs1)
                            let ins = 0x000000E7u32 | ((r as u32) << 15);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else if let MachineOperand::Symbol(sym) = target {
                            let call_off = code.len();
                            relocs.push(AdobRelocation::new(
                                call_off as u64,
                                0,
                                sym.clone(),
                                RelocationKind::RiscV_Call,
                                0,
                            ));
                            // Emit AUIPC ra, 0; JALR ra, ra, 0 pair (8 bytes)
                            code.extend_from_slice(&0x00000097u32.to_le_bytes()); // auipc ra, 0
                            code.extend_from_slice(&0x000080E7u32.to_le_bytes()); // jalr ra, ra, 0
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "call target must be a general-purpose register or a symbol; a \
                                 JAL with no relocation branches to a displacement nothing \
                                 patches",
                            ));
                        }
                        // A call destroys the registers of the previous compare.
                        last_cmp_regs = None;
                    }
                    MachineInstruction::Load { dst, src, size } => {
                        let Some(d_reg) = get_reg(dst) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "a load needs a physical register destination and a frame-relative stack slot source",
                            ));
                        };
                        if let MachineOperand::Memory { index: Some(_), .. } = src {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "indexed register addressing is not implemented; a load needs a register destination and a frame-relative stack slot source",
                            ));
                        }
                        self.emit_slot_load(&mut code, func, inst, d_reg, src, *size)?;
                    }
                    MachineInstruction::Store { dst, src, size } => {
                        let Some(s_reg) = get_reg(src) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "a store needs a frame-relative stack slot destination and a physical register source",
                            ));
                        };
                        if let MachineOperand::Memory { index: Some(_), .. } = dst {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "indexed register addressing is not implemented; a store needs a frame-relative stack slot destination and a register source",
                            ));
                        }
                        self.emit_slot_store(&mut code, func, inst, s_reg, dst, *size)?;
                    }
                    MachineInstruction::Push { src } => {
                        if let Some(s_reg) = get_gpr(src) {
                            // addi sp, sp, -16
                            code.extend_from_slice(&0xFF010113u32.to_le_bytes());
                            // sd rs, 0(sp)
                            let ins = 0x00013023u32 | ((s_reg as u32) << 20);
                            code.extend_from_slice(&ins.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "push source must be a general-purpose register; no float or \
                                 vector push form is implemented",
                            ));
                        }
                    }
                    MachineInstruction::Pop { dst } => {
                        if let Some(d_reg) = get_gpr(dst) {
                            // ld rd, 0(sp)
                            let ins = 0x00013003u32 | ((d_reg as u32) << 7);
                            code.extend_from_slice(&ins.to_le_bytes());
                            // addi sp, sp, 16
                            code.extend_from_slice(&0x01010113u32.to_le_bytes());
                        } else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "pop destination must be a general-purpose register; no float or \
                                 vector pop form is implemented",
                            ));
                        }
                    }
                    // Floating-Point (F0..F31)
                    MachineInstruction::FAdd { dst, src, size }
                    | MachineInstruction::FSub { dst, src, size }
                    | MachineInstruction::FMul { dst, src, size }
                    | MachineInstruction::FDiv { dst, src, size } => {
                        let (Some(d_reg), Some(s_reg)) = (get_fpr(dst), get_fpr(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be F registers",
                            ));
                        };
                        let format = self.fp_format(func, inst, *size)?;
                        let fd = u32::from(d_reg - 32);
                        let fs = u32::from(s_reg - 32);
                        if format == 0 {
                            Self::box_single(&mut code, fd, 6);
                            if fs != fd {
                                Self::box_single(&mut code, fs, 6);
                            }
                        }
                        let opcode = match inst {
                            MachineInstruction::FAdd { .. } => 0x0000_0053u32,
                            MachineInstruction::FSub { .. } => 0x0800_0053,
                            MachineInstruction::FMul { .. } => 0x1000_0053,
                            _ => 0x1800_0053,
                        };
                        Self::emit(
                            &mut code,
                            opcode | format | (fs << 20) | (fd << 15) | (7 << 12) | (fd << 7),
                        );
                    }
                    MachineInstruction::FNeg { dst, size } => {
                        let Some(d_reg) = get_fpr(dst) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "fneg operand must be an F register",
                            ));
                        };
                        let format = self.fp_format(func, inst, *size)?;
                        let fd = u32::from(d_reg - 32);
                        if format == 0 {
                            Self::box_single(&mut code, fd, 6);
                        }
                        // fsgnjn fd, fd, fd
                        Self::emit(
                            &mut code,
                            0x2000_0053 | format | (fd << 20) | (fd << 15) | (1 << 12) | (fd << 7),
                        );
                    }
                    MachineInstruction::FCmp { lhs, rhs, size } => {
                        let (Some(l_reg), Some(r_reg)) = (get_fpr(lhs), get_fpr(rhs)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be F registers",
                            ));
                        };
                        let format = self.fp_format(func, inst, *size)?;
                        let (a, b) = (u32::from(l_reg - 32), u32::from(r_reg - 32));
                        if format == 0 {
                            Self::box_single(&mut code, a, 6);
                            if a != b {
                                Self::box_single(&mut code, b, 6);
                            }
                        }
                        last_cmp_regs = None;
                        last_fcmp = Some((a, b, format));
                    }
                    MachineInstruction::FCvtIntToFloat {
                        dst,
                        src,
                        is_f64,
                        is_signed,
                    } => {
                        let (Some(d_reg), Some(s_reg)) = (get_fpr(dst), get_gpr(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "the destination must be an F register and the source a general-\
                                 purpose register",
                            ));
                        };
                        // fcvt.{s,d}.{l,lu} fd, rs
                        let format = if *is_f64 { 1 << 25 } else { 0 };
                        let kind = if *is_signed { 2 } else { 3 };
                        Self::emit(
                            &mut code,
                            0xD000_0053
                                | format
                                | (kind << 20)
                                | (u32::from(s_reg) << 15)
                                | (7 << 12)
                                | (u32::from(d_reg - 32) << 7),
                        );
                    }
                    MachineInstruction::FCvtFloatToInt {
                        dst,
                        src,
                        is_f64,
                        is_signed,
                    } => {
                        let (Some(d_reg), Some(s_reg)) = (get_gpr(dst), get_fpr(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "the destination must be a general-purpose register and the \
                                 source an F register",
                            ));
                        };
                        let rd = u32::from(d_reg);
                        let fs = u32::from(s_reg - 32);
                        let format = if *is_f64 {
                            1 << 25
                        } else {
                            Self::box_single(&mut code, fs, if rd == 0 { 6 } else { rd });
                            0
                        };
                        // fcvt.{l,lu}.{s,d} rd, fs, rtz
                        let kind = if *is_signed { 2 } else { 3 };
                        Self::emit(
                            &mut code,
                            0xC000_0053
                                | format
                                | (kind << 20)
                                | (fs << 15)
                                | (1 << 12)
                                | (rd << 7),
                        );
                    }
                    MachineInstruction::FCvtFloatToFloat { dst, src, to_f64 } => {
                        let (Some(d_reg), Some(s_reg)) = (get_fpr(dst), get_fpr(src)) else {
                            return Err(self.unsupported(
                                func,
                                inst,
                                "both operands must be F registers",
                            ));
                        };
                        let fs = u32::from(s_reg - 32);
                        let opcode = if *to_f64 {
                            Self::box_single(&mut code, fs, 6);
                            0x4200_0053 // fcvt.d.s
                        } else {
                            0x4010_0053 | (7 << 12) // fcvt.s.d
                        };
                        Self::emit(
                            &mut code,
                            opcode | (fs << 15) | (u32::from(d_reg - 32) << 7),
                        );
                    }
                    // RISC-V Vector Extension (RVV 1.0)
                    MachineInstruction::VectorAdd { dst, src, .. } => {
                        self.vector_arith(func, inst, dst, src, 0x02000057u32, &mut code)?;
                    }
                    MachineInstruction::VectorSub { dst, src, .. } => {
                        self.vector_arith(func, inst, dst, src, 0x0A000057u32, &mut code)?;
                    }
                    MachineInstruction::VectorMul { dst, src, .. } => {
                        self.vector_arith(func, inst, dst, src, 0x92002057u32, &mut code)?;
                    }
                    MachineInstruction::VectorAnd { .. }
                    | MachineInstruction::VectorOr { .. }
                    | MachineInstruction::VectorXor { .. }
                    | MachineInstruction::VectorCmp { .. }
                    | MachineInstruction::VectorShiftLeft { .. }
                    | MachineInstruction::VectorShiftRight { .. }
                    | MachineInstruction::VectorBroadcast { .. }
                    | MachineInstruction::VectorShuffle { .. }
                    | MachineInstruction::VectorBlend { .. }
                    | MachineInstruction::VectorReduceAdd { .. }
                    | MachineInstruction::VectorDiv { .. } => {
                        return Err(self.unsupported(
                            func,
                            inst,
                            "the RISC-V backend has no encoding for this instruction",
                        ));
                    }
                    MachineInstruction::VectorMin { dst, src, .. } => {
                        self.vector_arith(func, inst, dst, src, 0x12000057u32, &mut code)?;
                    }
                    MachineInstruction::VectorMax { dst, src, .. } => {
                        self.vector_arith(func, inst, dst, src, 0x1A000057u32, &mut code)?;
                    }
                    MachineInstruction::VectorLoad { .. }
                    | MachineInstruction::VectorStore { .. } => {
                        // Unit-stride vector loads and stores take their address from a register
                        // with no displacement field. The encodings below this comment previously
                        // ignored their address operand and used `sp`, so every one of them read
                        // or wrote the stack instead of what the program named.
                        return Err(self.unsupported(
                            func,
                            inst,
                            "no vector load or store form materializes its address; the address \
                             operand would be dropped",
                        ));
                    }
                    // Atomics & Memory Ordering (RV64A)
                    MachineInstruction::Barrier => {
                        // FENCE iorw, iorw
                        code.extend_from_slice(&0x0FF0000Fu32.to_le_bytes());
                    }
                    MachineInstruction::AtomicFetchAdd { dst, src, size } => {
                        let base_reg = self.atomic_address(func, inst, dst, &mut code)?;
                        let funct3 = self.amo_funct3(func, inst, *size)?;
                        let rs2 = get_gpr(src).map(u32::from).ok_or_else(|| {
                            self.unsupported(
                                func,
                                inst,
                                "the atomic addend must be a general-purpose register",
                            )
                        })?;
                        // AMOADD.W/D rd, rs2, (rs1): the addend register also receives the value
                        // the memory held, which is what this form declares as its definition.
                        let ins = 0x0000002Fu32
                            | (rs2 << 20)
                            | (base_reg << 15)
                            | (funct3 << 12)
                            | (rs2 << 7);
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::AtomicExchange { dst, src, size } => {
                        let base_reg = self.atomic_address(func, inst, dst, &mut code)?;
                        let funct3 = self.amo_funct3(func, inst, *size)?;
                        let rs2 = get_gpr(src).map(u32::from).ok_or_else(|| {
                            self.unsupported(
                                func,
                                inst,
                                "the atomic value must be a general-purpose register",
                            )
                        })?;
                        // AMOSWAP.W/D rd, rs2, (rs1)
                        let ins = 0x0800002Fu32
                            | (rs2 << 20)
                            | (base_reg << 15)
                            | (funct3 << 12)
                            | (rs2 << 7);
                        code.extend_from_slice(&ins.to_le_bytes());
                    }
                    MachineInstruction::AtomicCompareExchange {
                        dst,
                        expected,
                        desired,
                        size,
                    } => {
                        let base_reg = self.atomic_address(func, inst, dst, &mut code)?;
                        let funct3 = self.amo_funct3(func, inst, *size)?;
                        let re = get_gpr(expected).map(u32::from).ok_or_else(|| {
                            self.unsupported(
                                func,
                                inst,
                                "the expected value must be a general-purpose register",
                            )
                        })?;
                        let rdes = get_gpr(desired).map(u32::from).ok_or_else(|| {
                            self.unsupported(
                                func,
                                inst,
                                "the desired value must be a general-purpose register",
                            )
                        })?;
                        let rd = self.scratch(func, inst, &[base_reg, re, rdes])?;

                        // LR.W/D rd, (rs1)
                        let lr = 0x1000002Fu32 | (base_reg << 15) | (funct3 << 12) | (rd << 7);
                        code.extend_from_slice(&lr.to_le_bytes());
                        // BNE rd, re, +12 (done if loaded value rd != expected re)
                        let bne = Self::encode_branch(ConditionCode::NotEqual, rd, re, 12)
                            .ok_or_else(|| {
                                self.unsupported(
                                    func,
                                    inst,
                                    "the load-compare-store sequence needs a not-equal branch, \
                                     which every RV64 condition set provides",
                                )
                            })?;
                        code.extend_from_slice(&bne.to_le_bytes());
                        // SC.W/D rd, rdes, (rs1), which may fail for no reason:
                        // BNE rd, x0, back to the LR
                        let sc = 0x1800002Fu32
                            | (rdes << 20)
                            | (base_reg << 15)
                            | (funct3 << 12)
                            | (rd << 7);
                        code.extend_from_slice(&sc.to_le_bytes());
                        let retry = Self::encode_branch(ConditionCode::NotEqual, rd, 0, -12)
                            .expect("not-equal has a branch form");
                        code.extend_from_slice(&retry.to_le_bytes());
                    }
                    unsupported => {
                        return Err(CodegenError::new(
                            self.target.triple_string(),
                            format!(
                                "unsupported machine instruction {:?} for RISC-V target",
                                unsupported
                            ),
                        )
                        .with_arch("riscv64")
                        .with_function(func.name.clone()));
                    }
                }
            }
        }

        // Epilogue if missing
        if code.len() < 16 || code[code.len() - 4..] != 0x00008067u32.to_le_bytes() {
            emit_epilogue(&mut code);
        }

        // Resolve branch fixups
        for (offset, target_label, is_cond, cc, r1, r2) in branch_fixups {
            // A target that does not exist left a placeholder branch in the stream: an
            // unconditional one jumps to its own address, so the function never ends.
            let &target_offset = label_offsets.get(&target_label).ok_or_else(|| {
                CodegenError::new(
                    self.target.triple_string(),
                    format!(
                        "branch targets label '{target_label}', which this function does not \
                         define; the placeholder branch would have been patched to nothing"
                    ),
                )
                .with_arch("riscv64")
                .with_function(func.name.clone())
            })?;
            let disp = target_offset as i64 - offset as i64;
            let ins = if is_cond {
                if !(-4096..=4095).contains(&disp) {
                    return self.encode_branches(original, true);
                }
                Self::encode_branch(cc, r1, r2, disp as i32).ok_or_else(|| {
                    CodegenError::new(
                        self.target.triple_string(),
                        format!(
                            "condition {cc:?} has no RISC-V branch form on the way to \
                             '{target_label}'"
                        ),
                    )
                    .with_arch("riscv64")
                    .with_function(func.name.clone())
                })?
            } else {
                if !(-1048576..=1048575).contains(&disp) {
                    return Err(CodegenError::new(
                        self.target.triple_string(),
                        format!(
                            "branch displacement {disp} to '{target_label}' does not fit the \
                             JAL 21-bit offset (+-1 MiB)"
                        ),
                    )
                    .with_arch("riscv64")
                    .with_function(func.name.clone()));
                }
                let imm = ((disp >> 1) as u32) & 0xFFFFF;
                let imm20 = (imm >> 19) & 1;
                let imm10_1 = imm & 0x3FF;
                let imm11 = (imm >> 10) & 1;
                let imm19_12 = (imm >> 11) & 0xFF;
                (imm20 << 31) | (imm10_1 << 21) | (imm11 << 20) | (imm19_12 << 12) | 0x6F // JAL x0, disp
            };
            code[offset..offset + 4].copy_from_slice(&ins.to_le_bytes());
        }

        Ok((code, relocs))
    }

    /// The register holding the right operand of a comparison, loading an
    /// immediate into t2.
    fn compared_register(code: &mut Vec<u8>, operand: Result<u32, i64>) -> u32 {
        operand.unwrap_or_else(|value| {
            Self::emit_li64(code, 7, value);
            7
        })
    }

    /// RV64 has no flags register. Materialize each condition needed across
    /// an edge at its reaching comparisons, before allocation can reuse the
    /// operand registers. Multiple definitions of the same predicate meet at
    /// joins just like assignments to a mutable local.
    fn carry_conditions(&self, func: &mut MachineFunction) -> Result<(), CodegenError> {
        use MachineInstruction as I;
        if func.blocks.len() < 2 {
            return Ok(());
        }
        let labels: HashMap<_, _> = func
            .blocks
            .iter()
            .enumerate()
            .map(|(b, block)| (block.label.as_str(), b))
            .collect();
        // An edge may leave in the middle of a block. Record its exact
        // producer, or the block whose incoming flags it forwards.
        #[derive(Clone, Copy)]
        enum Source {
            Incoming(usize),
            Compare(usize, usize),
            Missing,
        }
        let mut incoming = vec![vec![]; func.blocks.len()];
        incoming[0].push(Source::Missing);
        let mut readers = vec![];
        for (b, block) in func.blocks.iter().enumerate() {
            let mut src = Source::Incoming(b);
            let mut falls = true;
            for (i, inst) in block.instructions.iter().enumerate() {
                if let I::SetCc { cc, .. } | I::BranchCc { cc, .. } = inst
                    && matches!(src, Source::Incoming(_))
                    && inst.reads_flags()
                {
                    readers.push((b, i, *cc));
                }
                match inst {
                    I::Compare { .. } | I::FCmp { .. } => src = Source::Compare(b, i),
                    I::BranchCc { target, .. } | I::Branch { target } => {
                        if let Some(&dest) = labels.get(target.as_str()) {
                            incoming[dest].push(src);
                        }
                        if matches!(inst, I::Branch { .. }) {
                            falls = false;
                            break;
                        }
                    }
                    I::Return => {
                        falls = false;
                        break;
                    }
                    _ if !inst.preserves_flags() => src = Source::Missing,
                    _ => {}
                }
            }
            if falls && b + 1 < incoming.len() {
                incoming[b + 1].push(src);
            }
        }
        if readers.is_empty() {
            return Ok(());
        }
        let mut writes: HashMap<(usize, usize), Vec<ConditionCode>> = HashMap::default();
        let mut predicates = HashMap::default();
        let mut verified = crate::fast_hash::HashSet::default();
        for &(b, i, cc) in &readers {
            predicates.entry(cc).or_insert_with(|| {
                MachineOperand::Register(MachineRegister::Virtual(func.alloc_vreg()))
            });
            let mut work = vec![b];
            let mut produced = false;
            let mut visited = crate::fast_hash::HashSet::default();
            while let Some(at) = work.pop() {
                if verified.contains(&(at, cc)) {
                    produced = true;
                    continue;
                }
                if !visited.insert((at, cc)) {
                    continue;
                }
                if incoming[at].is_empty() {
                    return Err(self.unsupported(
                        func,
                        &func.blocks[b].instructions[i],
                        "no predecessor supplies the flags",
                    ));
                }
                for &source in &incoming[at] {
                    match source {
                        Source::Incoming(from) => work.push(from),
                        Source::Compare(from, pos) => {
                            let conditions = writes.entry((from, pos)).or_default();
                            if !conditions.contains(&cc) {
                                conditions.push(cc);
                            }
                            produced = true;
                        }
                        Source::Missing => {
                            return Err(self.unsupported(
                                func,
                                &func.blocks[b].instructions[i],
                                "no compare produced the flags on an incoming path",
                            ));
                        }
                    }
                }
            }
            verified.extend(visited);
            if !produced {
                return Err(self.unsupported(
                    func,
                    &func.blocks[b].instructions[i],
                    "no compare produced the flags this block reads",
                ));
            }
        }
        let mut readers = readers.into_iter().peekable();
        for (b, block) in func.blocks.iter_mut().enumerate() {
            let mut out = Vec::with_capacity(block.instructions.len());
            for (i, inst) in std::mem::take(&mut block.instructions)
                .into_iter()
                .enumerate()
            {
                if let Some(&(rb, ri, cc)) = readers.peek()
                    && (rb, ri) == (b, i)
                {
                    readers.next();
                    let src = predicates[&cc].clone();
                    match inst {
                        I::SetCc { dst, .. } => out.push(I::Move { dst, src }),
                        I::BranchCc { target, .. } => {
                            out.push(I::Compare {
                                lhs: src,
                                rhs: MachineOperand::Immediate(0),
                            });
                            out.push(I::BranchCc {
                                cc: ConditionCode::NotEqual,
                                target,
                            });
                        }
                        _ => unreachable!(),
                    }
                } else {
                    out.push(inst);
                }
                if let Some(conditions) = writes.get(&(b, i)) {
                    for &cc in conditions {
                        out.push(I::SetCc {
                            cc,
                            dst: predicates[&cc].clone(),
                        });
                    }
                }
            }
            block.instructions = out;
        }
        Ok(())
    }

    /// Repeat a comparison right before each instruction that reads it, on copies
    /// of its operands if they change in between. RISC-V has no flags to keep the
    /// result in.
    ///
    /// Runs before register allocation, which this tells how long the operands
    /// and copies are needed.
    fn keep_compared_values(func: &mut MachineFunction) {
        for b in 0..func.blocks.len() {
            let mut out: Vec<MachineInstruction> = Vec::new();
            // Position in `out`, and whether an operand changed since.
            let mut compare: Option<(usize, bool)> = None;
            for inst in std::mem::take(&mut func.blocks[b].instructions) {
                if inst.reads_flags()
                    && let Some((at, changed)) = compare
                    && at + 1 != out.len()
                    && let MachineInstruction::Compare { mut lhs, mut rhs }
                    | MachineInstruction::FCmp {
                        mut lhs, mut rhs, ..
                    } = out[at].clone()
                {
                    let original = out[at].clone();
                    let float = matches!(original, MachineInstruction::FCmp { .. });
                    let mut keep = |operand: MachineOperand, out: &mut Vec<_>, at| {
                        let MachineOperand::Register(reg) = operand else {
                            return operand;
                        };
                        let copy = if float {
                            func.alloc_fp_vreg()
                        } else {
                            func.alloc_vreg()
                        };
                        if let MachineRegister::Virtual(v) = reg
                            && let Some(&width) = func.vreg_widths.get(&v)
                        {
                            func.vreg_widths.insert(copy, width);
                        }
                        let copy = MachineOperand::Register(MachineRegister::Virtual(copy));
                        out.insert(
                            at,
                            MachineInstruction::Move {
                                dst: copy.clone(),
                                src: MachineOperand::Register(reg),
                            },
                        );
                        copy
                    };
                    if changed {
                        lhs = keep(lhs, &mut out, at);
                        rhs = keep(rhs, &mut out, at);
                    }
                    compare = Some((out.len(), false));
                    out.push(match original {
                        MachineInstruction::FCmp { size, .. } => {
                            MachineInstruction::FCmp { lhs, rhs, size }
                        }
                        _ => MachineInstruction::Compare { lhs, rhs },
                    });
                }
                match &inst {
                    MachineInstruction::Compare { .. } | MachineInstruction::FCmp { .. } => {
                        compare = Some((out.len(), false))
                    }
                    _ if !inst.preserves_flags() => compare = None,
                    _ => {}
                }
                if let Some((at, changed)) = &mut compare
                    && *at < out.len()
                {
                    let compared = out[*at].uses();
                    *changed |= inst.defs().iter().any(|def| compared.contains(def));
                }
                out.push(inst);
            }
            func.blocks[b].instructions = out;
        }
    }

    /// Resolve `ParallelMove` into a sequence of single moves before encoding,
    /// breaking cycles with a caller-saved temporary. The encoder has no
    /// parallel-move form of its own, so an unresolved one reaching it would be
    /// a silently dropped instruction.
    fn expand_parallel_moves(func: &mut MachineFunction) -> Result<(), CodegenError> {
        let resolver = ParallelMoveResolver::for_riscv64();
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
}

impl CodegenBackend for RiscVBackend {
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
        let reg_file = RiscVRegisterFile;
        let allocator = LinearScanAllocator::new(&reg_file);
        for func in &mut lowered.functions {
            self.carry_conditions(func)?;
            Self::keep_compared_values(func);
            allocator.allocate(func).map_err(|e| {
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
        let (code, _relocs) = self.generate_function_with_relocs(func)?;
        Ok(code)
    }

    fn generate_function_with_relocations(
        &mut self,
        func: &MachineFunction,
    ) -> Result<(Vec<u8>, Vec<AdobRelocation>), CodegenError> {
        self.generate_function_with_relocs(func)
    }

    fn emit_object(&mut self, module: &NativeModule) -> Result<AdobObject, CodegenError> {
        let mut obj = AdobObject::new(self.target.clone());
        let mut text_bytes = Vec::new();
        let mut text_relocs = Vec::new();

        for func in &module.functions {
            crate::opt::verifier::MachineIRVerifier::verify_with_32_gprs(func)?;
            let func_offset = text_bytes.len() as u64;
            let (code, func_relocs) = self.generate_function_with_relocs(func)?;
            let size = code.len() as u64;

            for mut reloc in func_relocs {
                reloc.offset += func_offset;
                text_relocs.push(reloc);
            }

            text_bytes.extend_from_slice(&code);

            let sym = AdobSymbol::new_defined(
                0,
                func.name.clone(),
                SymbolKind::Function,
                0,
                func_offset,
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
        text_sec.relocations = text_relocs;
        obj.add_section(text_sec);

        super::emit_module_data_sections(&mut obj, module);

        Ok(obj)
    }
}

fn get_reg(op: &MachineOperand) -> Option<u8> {
    match op {
        MachineOperand::Register(MachineRegister::Physical(p)) => Some(p.0),
        _ => None,
    }
}

/// Extract a general-purpose register number (`x0..x31`).
///
/// `f0..f31` and the vector registers are numbered 32..63, so a 5-bit `rd`/`rs`
/// field reached by a float register names a different register instead of
/// failing. Every integer arm takes its operands through this filter.
fn get_gpr(op: &MachineOperand) -> Option<u8> {
    get_reg(op).filter(|r| *r < 32)
}

/// Extract a floating-point register number; `f0..f31` are numbered 32..63.
fn get_fpr(op: &MachineOperand) -> Option<u8> {
    get_reg(op).filter(|r| *r >= 32 && *r < 64)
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

#[cfg(test)]
mod tests {
    use super::*;
    use adesh_object::TargetDescriptor;

    #[test]
    fn test_riscv64_return_only_function_encodes() {
        let target = TargetDescriptor::from_triple("riscv64gc-unknown-linux-gnu").expect("triple");
        let mut backend = RiscVBackend::new(target);

        let mut func = MachineFunction::new("ret");
        func.blocks[0].push(MachineInstruction::Return);

        let code = backend.generate_function(&func).expect("encodes");
        assert!(!code.is_empty());
    }

    #[test]
    fn test_riscv64_arithmetic_fp_and_atomic_encodes() {
        let target = TargetDescriptor::from_triple("riscv64gc-unknown-linux-gnu").expect("triple");
        let mut backend = RiscVBackend::new(target);

        let mut func = MachineFunction::new("rv_calc");
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(10))),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(11))),
        });
        block.push(MachineInstruction::FAdd {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(32))),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(33))),
            size: 8,
        });
        block.push(MachineInstruction::AtomicFetchAdd {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(10))),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(11))),
            size: 8,
        });
        block.push(MachineInstruction::Barrier);
        block.push(MachineInstruction::Return);

        let code = backend.generate_function(&func).expect("encodes");
        assert!(code.len() >= 24);
    }

    /// Locals are `[s0 - stack_size, s0)`, so nothing may be saved there.
    #[test]
    fn the_return_address_is_not_saved_among_the_locals() {
        let target = TargetDescriptor::from_triple("riscv64gc-unknown-linux-gnu").expect("triple");
        let mut func = MachineFunction::new("f");
        func.stack_size = 16;
        func.entry_block_mut().push(MachineInstruction::Return);
        let code = RiscVBackend::new(target)
            .generate_function(&func)
            .expect("encodes");
        let words: Vec<u32> = code
            .chunks(4)
            .map(|w| u32::from_le_bytes(w.try_into().unwrap()))
            .collect();
        // addi sp, sp, -32; sd ra, 0(sp); sd s0, 8(sp); addi s0, sp, 32
        assert_eq!(
            words[..4],
            [0xFE01_0113, 0x0011_3023, 0x0081_3423, 0x0201_0413]
        );
    }

    #[test]
    fn loading_a_constant_uses_only_its_destination() {
        for value in [i64::MIN, i64::MAX, 0x1234_5678_9ABC_DEF0, -0x1_2345_6789] {
            let mut code = Vec::new();
            RiscVBackend::emit_li64(&mut code, 6, value);
            for word in code.chunks(4) {
                let word = u32::from_le_bytes(word.try_into().unwrap());
                assert_eq!((word >> 7) & 31, 6, "destination of {word:08x}");
            }
        }
    }

    #[test]
    fn test_riscv64_call_relocation_emission() {
        let target = TargetDescriptor::from_triple("riscv64gc-unknown-linux-gnu").expect("triple");
        let mut backend = RiscVBackend::new(target);

        let mut module = NativeModule::new("test_calls");
        let mut func = MachineFunction::new("caller");
        func.is_exported = true;
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Call {
            target: MachineOperand::Symbol("callee_fn".to_string()),
            num_args: 0,
        });
        block.push(MachineInstruction::Return);
        module.add_function(func);

        let obj = backend.emit_object(&module).expect("emits ADOB");
        assert_eq!(obj.sections.len(), 1);
        let sec = &obj.sections[0];
        assert_eq!(sec.relocations.len(), 1);
        assert_eq!(sec.relocations[0].symbol_name, "callee_fn");
        assert_eq!(sec.relocations[0].kind, RelocationKind::RiscV_Call);
    }
}
