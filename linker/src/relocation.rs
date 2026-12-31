//! Relocation records, relocation types, and relocation handler traits.

use crate::error::{ErrorCode, LinkError, LinkResult};
use crate::target::Endianness;
use std::fmt;

/// Architecture-independent and architecture-specific relocation kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RelocationKind {
    /// 64-bit absolute address: `S + A`
    Absolute64,
    /// 32-bit absolute address: `(S + A) as u32`
    Absolute32,
    /// 16-bit absolute address: `(S + A) as u16`
    Absolute16,
    /// 8-bit absolute address: `(S + A) as u8`
    Absolute8,

    /// 32-bit PC-relative address: `S + A - P`
    PcRelative32,
    /// 64-bit PC-relative address: `S + A - P`
    PcRelative64,
    /// 16-bit PC-relative address: `S + A - P`
    PcRelative16,
    /// 16-bit real-mode segment base relocation (MZ header relocatable paragraph)
    I8086Segment16,
    /// AVR 22-bit word-addressed CALL/JMP target
    AvrCall22,
    /// AVR 12-bit word-addressed RCALL/RJMP target
    AvrPcrel12,
    /// AVR LDI low 8 bits (`lo8(S + A)`)
    AvrLo8,
    /// AVR LDI high 8 bits (`hi8(S + A)`)
    AvrHi8,
    /// AVR 16-bit SRAM/Flash data address (`S + A`)
    AvrAddr16,
    /// DSP56000 16-bit word address
    Dsp56kAbs16,
    /// DSP56000 24-bit word immediate
    Dsp56kAbs24,

    /// 32-bit PLT entry relative offset: `L + A - P`
    PltRelative32,
    /// 32-bit GOT entry relative offset: `G + A - P`
    GotRelative32,
    /// IA-32 `R_386_GOT32` / `R_386_GOT32X`: GOT slot offset (`G + A - GOT`, or `G + A` when no base register)
    X86Got32,
    /// IA-32 `R_386_GOTOFF`: symbol offset relative to GOT (`S + A - GOT`)
    X86GotOff32,
    /// IA-32 `R_386_GOTPC`: PC-relative offset to `_GLOBAL_OFFSET_TABLE_` (`GOT + A - P`)
    X86GotPc32,
    /// 64-bit GOT entry offset: `G + A`
    Got64,

    /// 32-bit offset relative to section base: `S + A - SectionBase`
    SectionRelative32,
    /// 32-bit image-base-relative address (RVA): `S + A - ImageBase`
    ImageRelative32,

    /// TLS General Dynamic / Initial Exec / Local Exec
    TlsGeneralDynamic,
    TlsInitialExec,
    TlsLocalExec,
    /// x86-64 `R_X86_64_DTPOFF32`: module-relative offset within a TLS
    /// block, produced by `__tls_get_addr` local-dynamic sequences. Only
    /// valid after the pair's TLSLD call was relaxed to `movq %fs:0,%rax`.
    TlsDtpOff32,

    /// AArch64 26-bit PC-relative branch (BL/B)
    AArch64Call26,
    /// AArch64 Page-relative address (ADRP)
    AArch64Adrp,
    /// AArch64 Add immediate 12-bit (ADD)
    AArch64AddLo12,
    /// AArch64 64-bit Load/Store scaled immediate 12-bit (LDR xT, [xN, #off])
    AArch64LdSt64Lo12,
    /// AArch64 8-bit Load/Store unscaled immediate 12-bit (LDRB wT, [xN, #off]).
    /// `R_AARCH64_LDST8_ABS_LO12_NC`: imm12 = (S+A) & 0xFFF, no scaling.
    AArch64LdSt8Lo12,
    /// AArch64 16-bit Load/Store scaled immediate 12-bit (LDRH wT, [xN, #off]).
    /// `R_AARCH64_LDST16_ABS_LO12_NC`: imm12 = ((S+A) & 0xFFF) >> 1.
    AArch64LdSt16Lo12,
    /// AArch64 32-bit Load/Store scaled immediate 12-bit (LDR wT, [xN, #off]).
    /// `R_AARCH64_LDST32_ABS_LO12_NC`: imm12 = ((S+A) & 0xFFF) >> 2.
    AArch64LdSt32Lo12,
    /// AArch64 128-bit Load/Store scaled immediate 12-bit (LDR qT, [xN, #off]).
    /// `R_AARCH64_LDST128_ABS_LO12_NC`: imm12 = ((S+A) & 0xFFF) >> 4.
    AArch64LdSt128Lo12,
    /// AArch64 Page-relative address to a GOT slot (ADRP).
    /// `R_AARCH64_ADR_GOT_PAGE`: imm21 = (Page(GOT(S+A)) - Page(P)) >> 12.
    AArch64AdrGotPage,
    /// AArch64 64-bit Load from a GOT slot with scaled immediate 12-bit (LDR xT, [xN, #off]).
    /// `R_AARCH64_LD64_GOT_LO12_NC`: imm12 = (GOT(S+A) & 0xFFF) >> 3.
    AArch64Ld64GotLo12,
    /// AArch64 TLSDESC Page-relative address (ADRP).
    /// `R_AARCH64_TLSDESC_ADR_PAGE21`.
    AArch64TlsDescAdrPage21,
    /// AArch64 TLSDESC 64-bit Load with scaled immediate 12-bit (LDR).
    /// `R_AARCH64_TLSDESC_LD64_LO12`.
    AArch64TlsDescLd64Lo12,
    /// AArch64 TLSDESC Add immediate 12-bit (ADD).
    /// `R_AARCH64_TLSDESC_ADD_LO12`.
    AArch64TlsDescAddLo12,
    /// AArch64 TLSDESC call site (BLR).
    /// `R_AARCH64_TLSDESC_CALL`.
    AArch64TlsDescCall,
    /// AArch64 Mach-O TLV descriptor address, low 12 bits. Same value as
    /// `AArch64AddLo12`, but the instruction it patches is a load
    /// (`ldr xN, [xN, #imm]`) that the linker must convert into an `add`:
    /// thread-local accessors reach the descriptor through its *address*, and
    /// the descriptor's first field is the binding thunk.
    AArch64TlvDescriptorLo12,
    /// x86-64 Mach-O TLV descriptor address as a 32-bit RIP-relative
    /// displacement. Same `S + A - P` value as `PcRelative32` (addend carries
    /// the `*P - 4` PC adjustment); the preceding `movq` opcode is rewritten
    /// to `leaq` for the same reason as the AArch64 form above.
    X86_64TlvDescriptorRel32,

    /// RISC-V data additions: `V + (S + A)`, truncated to the field width.
    RiscvAdd8,
    RiscvAdd16,
    RiscvAdd32,
    RiscvAdd64,
    /// RISC-V data subtractions: `V - (S + A)`, truncated to the field width.
    RiscvSub8,
    RiscvSub16,
    RiscvSub32,
    RiscvSub64,
    /// RISC-V field sets: overwrite the field with `S + A` truncated to the
    /// width. The 6-bit forms keep the byte's top two bits untouched.
    RiscvSet6,
    RiscvSet8,
    RiscvSet16,
    RiscvSet32,
    /// RISC-V 6-bit field subtraction: `V - (S + A)` modulo 64, top two bits kept.
    RiscvSub6,
    /// Adjacent SET/SUB pair: encode only the final difference in the existing ULEB span.
    RiscvSetUleb128,
    RiscvSubUleb128,

    /// Adjacent symbol-difference pair (`S_set + A - S_sub`), emitted for Mach-O
    /// `SUBTRACTOR` + `UNSIGNED` relocation pairs.
    DiffSet32,
    DiffSub32,
    DiffSet64,
    DiffSub64,

    /// RISC-V 32-bit PC-relative call (AUIPC + JALR)
    RiscvCall,
    /// RISC-V 20-bit PC-relative jump (JAL)
    RiscvJal,
    /// RISC-V 12-bit PC-relative branch (B-type)
    RiscvBranch,
    /// RISC-V signed 12-bit PC-relative compressed jump (CJ-type).
    RiscvRvcJump,
    /// RISC-V signed 9-bit PC-relative compressed branch (CB-type).
    RiscvRvcBranch,
    /// RISC-V 20-bit upper immediate (LUI / AUIPC)
    RiscvHi20,
    /// RISC-V 12-bit lower immediate for arithmetic/loads (I-type, ADDI / LD / LW)
    RiscvLo12I,
    /// RISC-V 12-bit lower immediate for stores (S-type, SD / SW)
    RiscvLo12S,
    /// RISC-V 20-bit PC-relative upper immediate
    RiscvPcrelHi20,
    /// RISC-V 12-bit PC-relative lower immediate for arithmetic/loads (I-type)
    RiscvPcrelLo12I,
    /// RISC-V 12-bit PC-relative lower immediate for stores (S-type)
    RiscvPcrelLo12S,
    /// RISC-V 20-bit PC-relative GOT slot upper immediate (AUIPC, R_RISCV_GOT_HI20)
    RiscvGotHi20,
    /// RISC-V 20-bit PC-relative TLS Initial Exec GOT slot upper immediate (AUIPC, R_RISCV_TLS_GOT_HI20)
    RiscvTlsGotHi20,
    /// RISC-V 20-bit PC-relative TLS General Dynamic GOT slot upper immediate (AUIPC, R_RISCV_TLS_GD_HI20)
    RiscvTlsGdHi20,

    /// WebAssembly relocations. Index kinds patch a padded LEB128 placeholder;
    /// the `...I32` kinds patch a fixed little-endian 32-bit word instead.
    WasmFunctionIndex,
    WasmTypeIndex,
    WasmGlobalIndex,
    /// `R_WASM_GLOBAL_INDEX_I32`: a global index stored as a fixed `i32`.
    WasmGlobalIndexI32,
    /// `R_WASM_MEMORY_ADDR_LEB`: a linear-memory address as an unsigned LEB.
    WasmMemoryOffset32,
    /// `R_WASM_MEMORY_ADDR_SLEB`: a linear-memory address as a signed LEB.
    WasmMemoryOffsetSleb,
    /// `R_WASM_MEMORY_ADDR_I32`: a linear-memory address as a fixed `i32`.
    WasmMemoryOffsetI32,
    /// `R_WASM_TABLE_INDEX_SLEB`: a slot in the function table as a signed LEB.
    WasmTableIndexSleb,
    /// `R_WASM_TABLE_INDEX_I32`: a slot in the function table as a fixed `i32`.
    WasmTableIndexI32,
    /// `R_WASM_TABLE_NUMBER_LEB`: the index of the function table itself, as
    /// `call_indirect` and `table.get` name it.
    WasmTableNumber,
}

impl RelocationKind {
    pub fn is_riscv_uleb128(self) -> bool {
        matches!(self, Self::RiscvSetUleb128 | Self::RiscvSubUleb128)
    }

    pub fn is_diff_pair(self) -> bool {
        matches!(
            self,
            Self::DiffSet32 | Self::DiffSub32 | Self::DiffSet64 | Self::DiffSub64
        )
    }

    pub fn is_diff_set(self) -> bool {
        matches!(self, Self::DiffSet32 | Self::DiffSet64)
    }

    pub fn size_in_bytes(&self) -> usize {
        match self {
            RelocationKind::Absolute64
            | RelocationKind::PcRelative64
            | RelocationKind::Got64
            | RelocationKind::DiffSet64
            | RelocationKind::DiffSub64
            | RelocationKind::RiscvAdd64
            | RelocationKind::RiscvSub64
            | RelocationKind::RiscvCall => 8,
            RelocationKind::RiscvAdd32
            | RelocationKind::RiscvSub32
            | RelocationKind::RiscvSet32 => 4,
            RelocationKind::RiscvAdd16
            | RelocationKind::RiscvSub16
            | RelocationKind::RiscvSet16 => 2,
            RelocationKind::RiscvAdd8
            | RelocationKind::RiscvSub8
            | RelocationKind::RiscvSet6
            | RelocationKind::RiscvSet8
            | RelocationKind::RiscvSub6 => 1,
            RelocationKind::Absolute32
            | RelocationKind::PcRelative32
            | RelocationKind::PltRelative32
            | RelocationKind::GotRelative32
            | RelocationKind::X86Got32
            | RelocationKind::X86GotOff32
            | RelocationKind::X86GotPc32
            | RelocationKind::SectionRelative32
            | RelocationKind::ImageRelative32
            | RelocationKind::AArch64Call26
            | RelocationKind::AArch64Adrp
            | RelocationKind::AArch64AddLo12
            | RelocationKind::AArch64LdSt64Lo12
            | RelocationKind::AArch64LdSt8Lo12
            | RelocationKind::AArch64LdSt16Lo12
            | RelocationKind::AArch64LdSt32Lo12
            | RelocationKind::AArch64LdSt128Lo12
            | RelocationKind::AArch64AdrGotPage
            | RelocationKind::AArch64Ld64GotLo12
            | RelocationKind::AArch64TlsDescAdrPage21
            | RelocationKind::AArch64TlsDescLd64Lo12
            | RelocationKind::AArch64TlsDescAddLo12
            | RelocationKind::AArch64TlsDescCall
            | RelocationKind::AArch64TlvDescriptorLo12
            | RelocationKind::X86_64TlvDescriptorRel32
            | RelocationKind::RiscvJal
            | RelocationKind::RiscvBranch
            | RelocationKind::RiscvHi20
            | RelocationKind::RiscvLo12I
            | RelocationKind::RiscvLo12S
            | RelocationKind::RiscvPcrelHi20
            | RelocationKind::RiscvPcrelLo12I
            | RelocationKind::RiscvPcrelLo12S
            | RelocationKind::RiscvGotHi20
            | RelocationKind::RiscvTlsGotHi20
            | RelocationKind::RiscvTlsGdHi20
            | RelocationKind::WasmFunctionIndex
            | RelocationKind::WasmTypeIndex
            | RelocationKind::WasmGlobalIndex
            | RelocationKind::WasmGlobalIndexI32
            | RelocationKind::WasmMemoryOffset32
            | RelocationKind::WasmMemoryOffsetSleb
            | RelocationKind::WasmMemoryOffsetI32
            | RelocationKind::WasmTableIndexSleb
            | RelocationKind::WasmTableIndexI32
            | RelocationKind::WasmTableNumber
            | RelocationKind::TlsGeneralDynamic
            | RelocationKind::TlsInitialExec
            | RelocationKind::TlsLocalExec
            | RelocationKind::TlsDtpOff32
            | RelocationKind::DiffSet32
            | RelocationKind::DiffSub32 => 4,
            RelocationKind::Absolute16
            | RelocationKind::PcRelative16
            | RelocationKind::I8086Segment16
            | RelocationKind::AvrPcrel12
            | RelocationKind::AvrAddr16
            | RelocationKind::Dsp56kAbs16
            | RelocationKind::RiscvRvcJump
            | RelocationKind::RiscvRvcBranch => 2,
            RelocationKind::AvrCall22 | RelocationKind::Dsp56kAbs24 => 4,
            // Minimum only: object validation must check the entire original field.
            RelocationKind::RiscvSetUleb128
            | RelocationKind::RiscvSubUleb128
            | RelocationKind::AvrLo8
            | RelocationKind::AvrHi8
            | RelocationKind::Absolute8 => 1,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            RelocationKind::Absolute64 => "ABS64",
            RelocationKind::Absolute32 => "ABS32",
            RelocationKind::Absolute16 => "ABS16",
            RelocationKind::Absolute8 => "ABS8",
            RelocationKind::PcRelative16 => "PC16",
            RelocationKind::I8086Segment16 => "I8086_SEG16",
            RelocationKind::AvrCall22 => "AVR_CALL22",
            RelocationKind::AvrPcrel12 => "AVR_PCREL12",
            RelocationKind::AvrLo8 => "AVR_LO8",
            RelocationKind::AvrHi8 => "AVR_HI8",
            RelocationKind::AvrAddr16 => "AVR_ADDR16",
            RelocationKind::Dsp56kAbs16 => "DSP56K_ABS16",
            RelocationKind::Dsp56kAbs24 => "DSP56K_ABS24",
            RelocationKind::PcRelative32 => "PC32",
            RelocationKind::PcRelative64 => "PC64",
            RelocationKind::PltRelative32 => "PLT32",
            RelocationKind::GotRelative32 => "GOTPC32",
            RelocationKind::X86Got32 => "R_386_GOT32",
            RelocationKind::X86GotOff32 => "R_386_GOTOFF",
            RelocationKind::X86GotPc32 => "R_386_GOTPC",
            RelocationKind::Got64 => "GOT64",
            RelocationKind::SectionRelative32 => "SECREL32",
            RelocationKind::ImageRelative32 => "IMAGEREL32",
            RelocationKind::TlsGeneralDynamic => "TLS_GD",
            RelocationKind::TlsInitialExec => "TLS_IE",
            RelocationKind::TlsLocalExec => "TLS_LE",
            RelocationKind::TlsDtpOff32 => "TLS_DTPOFF32",
            RelocationKind::AArch64Call26 => "AARCH64_CALL26",
            RelocationKind::AArch64Adrp => "AARCH64_ADRP",
            RelocationKind::AArch64AddLo12 => "AARCH64_ADD_LO12",
            RelocationKind::AArch64LdSt64Lo12 => "AARCH64_LDST64_LO12",
            RelocationKind::AArch64LdSt8Lo12 => "AARCH64_LDST8_LO12",
            RelocationKind::AArch64LdSt16Lo12 => "AARCH64_LDST16_LO12",
            RelocationKind::AArch64LdSt32Lo12 => "AARCH64_LDST32_LO12",
            RelocationKind::AArch64LdSt128Lo12 => "AARCH64_LDST128_LO12",
            RelocationKind::AArch64AdrGotPage => "AARCH64_ADR_GOT_PAGE",
            RelocationKind::AArch64Ld64GotLo12 => "AARCH64_LD64_GOT_LO12",
            RelocationKind::AArch64TlsDescAdrPage21 => "AARCH64_TLSDESC_ADR_PAGE21",
            RelocationKind::AArch64TlsDescLd64Lo12 => "AARCH64_TLSDESC_LD64_LO12",
            RelocationKind::AArch64TlsDescAddLo12 => "AARCH64_TLSDESC_ADD_LO12",
            RelocationKind::AArch64TlsDescCall => "AARCH64_TLSDESC_CALL",
            RelocationKind::AArch64TlvDescriptorLo12 => "AARCH64_TLV_DESC_LO12",
            RelocationKind::X86_64TlvDescriptorRel32 => "X86_64_TLV_DESC_REL32",
            RelocationKind::RiscvAdd8 => "RISCV_ADD8",
            RelocationKind::RiscvAdd16 => "RISCV_ADD16",
            RelocationKind::RiscvAdd32 => "RISCV_ADD32",
            RelocationKind::RiscvAdd64 => "RISCV_ADD64",
            RelocationKind::RiscvSub8 => "RISCV_SUB8",
            RelocationKind::RiscvSub16 => "RISCV_SUB16",
            RelocationKind::RiscvSub32 => "RISCV_SUB32",
            RelocationKind::RiscvSub64 => "RISCV_SUB64",
            RelocationKind::RiscvSet6 => "RISCV_SET6",
            RelocationKind::RiscvSet8 => "RISCV_SET8",
            RelocationKind::RiscvSet16 => "RISCV_SET16",
            RelocationKind::RiscvSet32 => "RISCV_SET32",
            RelocationKind::RiscvSub6 => "RISCV_SUB6",
            RelocationKind::RiscvSetUleb128 => "RISCV_SET_ULEB128",
            RelocationKind::RiscvSubUleb128 => "RISCV_SUB_ULEB128",
            RelocationKind::DiffSet32 => "DIFF_SET32",
            RelocationKind::DiffSub32 => "DIFF_SUB32",
            RelocationKind::DiffSet64 => "DIFF_SET64",
            RelocationKind::DiffSub64 => "DIFF_SUB64",
            RelocationKind::RiscvCall => "RISCV_CALL",
            RelocationKind::RiscvJal => "RISCV_JAL",
            RelocationKind::RiscvBranch => "RISCV_BRANCH",
            RelocationKind::RiscvRvcJump => "RISCV_RVC_JUMP",
            RelocationKind::RiscvRvcBranch => "RISCV_RVC_BRANCH",
            RelocationKind::RiscvHi20 => "RISCV_HI20",
            RelocationKind::RiscvLo12I => "RISCV_LO12_I",
            RelocationKind::RiscvLo12S => "RISCV_LO12_S",
            RelocationKind::RiscvPcrelHi20 => "RISCV_PCREL_HI20",
            RelocationKind::RiscvPcrelLo12I => "RISCV_PCREL_LO12_I",
            RelocationKind::RiscvPcrelLo12S => "RISCV_PCREL_LO12_S",
            RelocationKind::RiscvGotHi20 => "RISCV_GOT_HI20",
            RelocationKind::RiscvTlsGotHi20 => "RISCV_TLS_GOT_HI20",
            RelocationKind::RiscvTlsGdHi20 => "RISCV_TLS_GD_HI20",
            RelocationKind::WasmFunctionIndex => "WASM_FUNC_INDEX",
            RelocationKind::WasmTypeIndex => "WASM_TYPE_INDEX",
            RelocationKind::WasmGlobalIndex => "WASM_GLOBAL_INDEX",
            RelocationKind::WasmGlobalIndexI32 => "WASM_GLOBAL_INDEX_I32",
            RelocationKind::WasmMemoryOffset32 => "WASM_MEMORY_ADDR",
            RelocationKind::WasmMemoryOffsetSleb => "WASM_MEMORY_ADDR_SLEB",
            RelocationKind::WasmMemoryOffsetI32 => "WASM_MEMORY_ADDR_I32",
            RelocationKind::WasmTableIndexSleb => "WASM_TABLE_INDEX_SLEB",
            RelocationKind::WasmTableIndexI32 => "WASM_TABLE_INDEX_I32",
            RelocationKind::WasmTableNumber => "WASM_TABLE_NUMBER",
        }
    }
}

/// A relocation entry referencing a symbol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relocation {
    pub offset: u64,
    pub symbol_name: String,
    /// Object-local symbol index as recorded by the object reader (e.g. the
    /// raw COFF symbol-table index). Required for precise resolution: LLVM
    /// COFF objects contain many same-named sections (`.text`, `.rdata`),
    /// whose symbols are distinguishable only by index, never by name.
    pub symbol_index: Option<usize>,
    /// Index of the object file supplying this relocation. Set when the
    /// section is merged into a `MergedSection`; used together with
    /// `symbol_index` to resolve the exact referenced symbol.
    pub file_index: Option<usize>,
    pub kind: RelocationKind,
    pub addend: i64,
}

impl Relocation {
    pub fn new(
        offset: u64,
        symbol_name: impl Into<String>,
        kind: RelocationKind,
        addend: i64,
    ) -> Self {
        Self {
            offset,
            symbol_name: symbol_name.into(),
            symbol_index: None,
            file_index: None,
            kind,
            addend,
        }
    }
}

impl fmt::Display for Relocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "0x{:08x} {:16} {} {:+}",
            self.offset,
            self.kind.name(),
            self.symbol_name,
            self.addend
        )
    }
}

/// Find the existing field, bounded by the supplied original section data.
/// Padding is valid and is retained; the terminator must be inside the section.
pub fn riscv_uleb128_span(data: &[u8], offset: u64) -> LinkResult<usize> {
    let start = usize::try_from(offset).ok();
    start
        .and_then(|start| data.get(start..))
        .and_then(|field| field.iter().position(|b| b & 0x80 == 0))
        .map(|last| last + 1)
        .ok_or_else(|| {
            LinkError::new(
                ErrorCode::InvalidObject,
                "RISC-V ULEB128 field is missing or unterminated",
            )
        })
}

pub fn validate_riscv_uleb128_pair(set: &Relocation, sub: &Relocation) -> LinkResult<()> {
    if set.kind != RelocationKind::RiscvSetUleb128
        || sub.kind != RelocationKind::RiscvSubUleb128
        || set.offset != sub.offset
        || set.file_index != sub.file_index
    {
        return Err(LinkError::new(
            ErrorCode::InvalidObject,
            "RISC-V ULEB128 requires adjacent SET/SUB relocations at the same offset",
        ));
    }
    Ok(())
}

pub fn validate_diff_pair(set: &Relocation, sub: &Relocation) -> LinkResult<()> {
    let kinds_match = matches!(
        (set.kind, sub.kind),
        (RelocationKind::DiffSet32, RelocationKind::DiffSub32)
            | (RelocationKind::DiffSet64, RelocationKind::DiffSub64)
    );
    if !kinds_match || set.offset != sub.offset || set.file_index != sub.file_index {
        return Err(LinkError::new(
            ErrorCode::InvalidObject,
            "difference relocations require adjacent SET/SUB entries of matching width at the same offset",
        ));
    }
    Ok(())
}

/// Compute in wide signed arithmetic before writing anything, never encoding Sset.
pub fn apply_riscv_uleb128_pair(
    set: &Relocation,
    sub: &Relocation,
    set_va: u64,
    sub_va: u64,
    data: &mut [u8],
) -> LinkResult<()> {
    validate_riscv_uleb128_pair(set, sub)?;
    let span = riscv_uleb128_span(data, set.offset)?;
    let value = (set_va as i128 + set.addend as i128) - (sub_va as i128 + sub.addend as i128);
    // Values are at most 66 bits, but the original field may have arbitrary padding.
    if value < 0 || (span < 19 && (value as u128) >> (span * 7) != 0) {
        return Err(LinkError::new(
            ErrorCode::RelocationOverflow,
            format!("RISC-V ULEB128 difference {value} does not fit {span} bytes"),
        ));
    }
    let mut remaining = value as u128;
    let start = set.offset as usize;
    for (i, byte) in data[start..start + span].iter_mut().enumerate() {
        *byte = (remaining & 0x7f) as u8 | if i + 1 < span { 0x80 } else { 0 };
        remaining >>= 7;
    }
    Ok(())
}

/// Apply a RISC-V `PCREL_LO12_I`/`PCREL_LO12_S` that uses the psABI label
/// convention: the relocation names a local label sitting at the paired
/// `PCREL_HI20`'s AUIPC, not the ultimate target. The low 12 bits must be
/// `low12(target + addend - label)`, where `target` is the symbol the HI20
/// references. The generic `S + A - P` formula is wrong here because it
/// subtracts the LO12 instruction's own PC instead of the label, so the
/// layout engine resolves the pairing and calls this instead.
pub fn apply_riscv_pcrel_lo12_pair(
    reloc: &Relocation,
    label_va: u64,
    hi20_target_va: u64,
    target_slice: &mut [u8],
) -> LinkResult<()> {
    if target_slice.len() < 4 {
        return Err(LinkError::new(
            ErrorCode::RelocationOverflow,
            format!(
                "RISC-V {} needs a 4-byte instruction field, got {} bytes",
                reloc.kind.name(),
                target_slice.len()
            ),
        ));
    }
    let val = (hi20_target_va as i64)
        .wrapping_add(reloc.addend)
        .wrapping_sub(label_va as i64);
    let lo12 = (val & 0xFFF) as u32;
    let mut insn = u32::from_le_bytes(target_slice[0..4].try_into().unwrap());
    if reloc.kind == RelocationKind::RiscvPcrelLo12S {
        let imm11_5 = (lo12 >> 5) & 0x7F;
        let imm4_0 = lo12 & 0x1F;
        insn = (insn & 0x01FF_F07F) | (imm11_5 << 25) | (imm4_0 << 7);
    } else {
        insn = (insn & 0x000F_FFFF) | (lo12 << 20);
    }
    target_slice[0..4].copy_from_slice(&insn.to_le_bytes());
    Ok(())
}

/// Trait for architecture-specific relocation computation and patching.
pub trait RelocationHandler: Send + Sync {
    fn apply(
        &self,
        reloc: &Relocation,
        place_va: u64,
        symbol_va: u64,
        addend: i64,
        image: &mut [u8],
    ) -> LinkResult<()>;
}

/// Default standard relocation handler for x86_64, aarch64, etc.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DefaultRelocationHandler {
    pub endianness: Endianness,
}

impl DefaultRelocationHandler {
    pub const LITTLE: Self = Self {
        endianness: Endianness::Little,
    };
    pub const BIG: Self = Self {
        endianness: Endianness::Big,
    };

    pub fn new(endianness: Endianness) -> Self {
        Self { endianness }
    }
}

impl RelocationHandler for DefaultRelocationHandler {
    fn apply(
        &self,
        reloc: &Relocation,
        place_va: u64,
        symbol_va: u64,
        addend: i64,
        image: &mut [u8],
    ) -> LinkResult<()> {
        if reloc.kind.is_riscv_uleb128() {
            return Err(LinkError::new(
                ErrorCode::UnsupportedRelocation,
                "RISC-V ULEB128 relocations must be applied together",
            ));
        }
        let offset = usize::try_from(reloc.offset).map_err(|_| {
            LinkError::new(
                ErrorCode::RelocationOverflow,
                format!(
                    "relocation offset 0x{:x} overflows addressable buffer index",
                    reloc.offset
                ),
            )
        })?;
        let size = reloc.kind.size_in_bytes();

        if offset.checked_add(size).is_none_or(|end| end > image.len()) {
            return Err(LinkError::new(
                ErrorCode::RelocationOverflow,
                format!(
                    "relocation offset 0x{:x} + size {} exceeds section data buffer size 0x{:x}",
                    offset,
                    size,
                    image.len()
                ),
            ));
        }

        let target_slice = &mut image[offset..offset + size];

        match reloc.kind {
            RelocationKind::RiscvSetUleb128 | RelocationKind::RiscvSubUleb128 => {
                return Err(LinkError::new(
                    ErrorCode::UnsupportedRelocation,
                    "RISC-V ULEB128 relocations must be applied together",
                ));
            }
            RelocationKind::DiffSet32
            | RelocationKind::DiffSub32
            | RelocationKind::DiffSet64
            | RelocationKind::DiffSub64 => {
                return Err(LinkError::new(
                    ErrorCode::UnsupportedRelocation,
                    "difference-pair relocations must be applied together by layout",
                ));
            }
            RelocationKind::Absolute64 => {
                let val = (symbol_va as i64).wrapping_add(addend) as u64;
                if self.endianness.is_big() {
                    target_slice.copy_from_slice(&val.to_be_bytes());
                } else {
                    target_slice.copy_from_slice(&val.to_le_bytes());
                }
            }
            RelocationKind::Absolute32 => {
                let val = match (symbol_va as i64).checked_add(addend) {
                    Some(v) => v,
                    None => {
                        return Err(LinkError::relocation_overflow(
                            reloc.kind.name(),
                            &reloc.symbol_name,
                            i64::MAX,
                            i32::MIN as i64,
                            u32::MAX as i64,
                            None,
                            Some(reloc.offset),
                        ));
                    }
                };
                // Valid 32-bit value range: signed i32 / unsigned u32, or 64-bit addresses in 0x1_0000_0000..=0x1_FFFF_FFFF (Mach-O 64-bit image base 0x100000000)
                if (val >= i32::MIN as i64 && val <= u32::MAX as i64)
                    || (0x1_0000_0000..=0x1_FFFF_FFFF).contains(&val)
                {
                    let val32 = val as u32;
                    if self.endianness.is_big() {
                        target_slice.copy_from_slice(&val32.to_be_bytes());
                    } else {
                        target_slice.copy_from_slice(&val32.to_le_bytes());
                    }
                } else {
                    return Err(LinkError::relocation_overflow(
                        reloc.kind.name(),
                        &reloc.symbol_name,
                        val,
                        i32::MIN as i64,
                        u32::MAX as i64,
                        None,
                        Some(reloc.offset),
                    ));
                }
            }
            RelocationKind::Absolute16 => {
                let val = match (symbol_va as i64).checked_add(addend) {
                    Some(v) => v,
                    None => {
                        return Err(LinkError::relocation_overflow(
                            reloc.kind.name(),
                            &reloc.symbol_name,
                            i64::MAX,
                            i16::MIN as i64,
                            u16::MAX as i64,
                            None,
                            Some(reloc.offset),
                        ));
                    }
                };
                if val >= i16::MIN as i64 && val <= u16::MAX as i64 {
                    let val16 = val as u16;
                    if self.endianness.is_big() {
                        target_slice.copy_from_slice(&val16.to_be_bytes());
                    } else {
                        target_slice.copy_from_slice(&val16.to_le_bytes());
                    }
                } else {
                    return Err(LinkError::relocation_overflow(
                        reloc.kind.name(),
                        &reloc.symbol_name,
                        val,
                        i16::MIN as i64,
                        u16::MAX as i64,
                        None,
                        Some(reloc.offset),
                    ));
                }
            }
            RelocationKind::Absolute8 => {
                let val = match (symbol_va as i64).checked_add(addend) {
                    Some(v) => v,
                    None => {
                        return Err(LinkError::relocation_overflow(
                            reloc.kind.name(),
                            &reloc.symbol_name,
                            i64::MAX,
                            i8::MIN as i64,
                            u8::MAX as i64,
                            None,
                            Some(reloc.offset),
                        ));
                    }
                };
                if val >= i8::MIN as i64 && val <= u8::MAX as i64 {
                    target_slice[0] = val as u8;
                } else {
                    return Err(LinkError::relocation_overflow(
                        reloc.kind.name(),
                        &reloc.symbol_name,
                        val,
                        i8::MIN as i64,
                        u8::MAX as i64,
                        None,
                        Some(reloc.offset),
                    ));
                }
            }
            RelocationKind::PcRelative32
            | RelocationKind::PltRelative32
            | RelocationKind::GotRelative32 => {
                let val = pc_delta(symbol_va, addend, place_va);
                if val < i32::MIN as i64 || val > i32::MAX as i64 {
                    return Err(LinkError::relocation_overflow(
                        reloc.kind.name(),
                        &reloc.symbol_name,
                        val,
                        i32::MIN as i64,
                        i32::MAX as i64,
                        None,
                        Some(reloc.offset),
                    ));
                }
                let val32 = val as i32 as u32;
                if self.endianness.is_big() {
                    target_slice.copy_from_slice(&val32.to_be_bytes());
                } else {
                    target_slice.copy_from_slice(&val32.to_le_bytes());
                }
            }
            RelocationKind::PcRelative64 => {
                let val = (symbol_va as i64)
                    .wrapping_add(addend)
                    .wrapping_sub(place_va as i64);
                let val64 = val as u64;
                if self.endianness.is_big() {
                    target_slice.copy_from_slice(&val64.to_be_bytes());
                } else {
                    target_slice.copy_from_slice(&val64.to_le_bytes());
                }
            }
            RelocationKind::SectionRelative32 => {
                // The value is `S + A - SectionBase(S)`: the offset of the
                // target within its own input section. The section base is
                // only known at layout time; PE layout applies this
                // relocation itself. Reaching this arm means a relocation
                // producer bypassed the layout path.
                return Err(LinkError::new(
                    ErrorCode::UnsupportedRelocation,
                    format!(
                        "section-relative relocation against `{}` must be applied by the layout engine (section base required)",
                        reloc.symbol_name
                    ),
                ));
            }
            RelocationKind::ImageRelative32 => {
                // The value is `S + A - ImageBase` (an RVA). The image base
                // is only known at layout time; PE layout applies this
                // relocation itself.
                return Err(LinkError::new(
                    ErrorCode::UnsupportedRelocation,
                    format!(
                        "image-relative relocation against `{}` must be applied by the layout engine (image base required)",
                        reloc.symbol_name
                    ),
                ));
            }
            RelocationKind::X86Got32 | RelocationKind::X86GotOff32 | RelocationKind::X86GotPc32 => {
                return Err(LinkError::new(
                    ErrorCode::UnsupportedRelocation,
                    format!(
                        "IA-32 GOT relocation {} against `{}` must be applied by the layout engine (GOT base required)",
                        reloc.kind.name(),
                        reloc.symbol_name
                    ),
                ));
            }
            RelocationKind::AArch64Call26 => {
                // Widen to i128 so distant 64-bit addresses cannot wrap into range.
                let val = symbol_va as i128 + addend as i128 - place_va as i128;
                if (val & 0x3) != 0 {
                    return Err(LinkError::new(
                        ErrorCode::RelocationOverflow,
                        format!(
                            "AArch64 CALL26 target 0x{:x} is not 4-byte aligned",
                            symbol_va
                        ),
                    ));
                }
                const MIN_CALL26: i128 = -(1i128 << 27);
                const MAX_CALL26: i128 = (1i128 << 27) - 4;
                if !(MIN_CALL26..=MAX_CALL26).contains(&val) {
                    return Err(LinkError::relocation_overflow(
                        reloc.kind.name(),
                        &reloc.symbol_name,
                        val.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                        MIN_CALL26 as i64,
                        MAX_CALL26 as i64,
                        None,
                        Some(reloc.offset),
                    ));
                }
                let imm26 = ((val >> 2) as u64) & 0x03FF_FFFF;
                let mut insn = u32::from_le_bytes(target_slice.try_into().unwrap());
                insn = (insn & !0x03FF_FFFF) | (imm26 as u32);
                target_slice.copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::AArch64Adrp => {
                let page_sym = (symbol_va as i128 + addend as i128) >> 12;
                let page_place = (place_va as i128) >> 12;
                let page_offset = page_sym - page_place;
                const MIN_PAGE21: i128 = -(1i128 << 20);
                const MAX_PAGE21: i128 = (1i128 << 20) - 1;
                if !(MIN_PAGE21..=MAX_PAGE21).contains(&page_offset) {
                    return Err(LinkError::relocation_overflow(
                        reloc.kind.name(),
                        &reloc.symbol_name,
                        page_offset.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                        MIN_PAGE21 as i64,
                        MAX_PAGE21 as i64,
                        None,
                        Some(reloc.offset),
                    ));
                }
                let imm21 = (page_offset & 0x1F_FFFF) as u32;
                let immlo = (imm21 & 0x3) << 29;
                let immhi = ((imm21 >> 2) & 0x7FFFF) << 5;
                let mut insn = u32::from_le_bytes(target_slice.try_into().unwrap());
                insn = (insn & !((0x3 << 29) | (0x7FFFF << 5))) | immlo | immhi;
                target_slice.copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::AArch64AddLo12 => {
                let imm12 = (((symbol_va as i64 + addend) & 0xFFF) as u32) << 10;
                let mut insn = u32::from_le_bytes(target_slice.try_into().unwrap());
                insn = (insn & !(0xFFF << 10)) | imm12;
                target_slice.copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::AArch64LdSt8Lo12
            | RelocationKind::AArch64LdSt16Lo12
            | RelocationKind::AArch64LdSt32Lo12
            | RelocationKind::AArch64LdSt64Lo12
            | RelocationKind::AArch64LdSt128Lo12 => {
                // `R_AARCH64_LDST{8,16,32,64,128}_ABS_LO12_NC`: the imm12 field
                // (bits 21:10) holds the page offset scaled by the access size.
                // The `_NC` suffix means no overflow check on the page offset;
                // the alignment of the low bits is still guaranteed by the ABI.
                let (shift, align_mask) = match reloc.kind {
                    RelocationKind::AArch64LdSt8Lo12 => (0u32, 0x0u64),
                    RelocationKind::AArch64LdSt16Lo12 => (1, 0x1),
                    RelocationKind::AArch64LdSt32Lo12 => (2, 0x3),
                    RelocationKind::AArch64LdSt64Lo12 => (3, 0x7),
                    RelocationKind::AArch64LdSt128Lo12 => (4, 0xF),
                    _ => unreachable!(),
                };
                let pageoff = (symbol_va as i64 + addend) & 0xFFF;
                if (pageoff as u64 & align_mask) != 0 {
                    return Err(LinkError::new(
                        ErrorCode::RelocationOverflow,
                        format!(
                            "AArch64 {} target offset 0x{:x} is not {}-byte aligned",
                            reloc.kind.name(),
                            pageoff,
                            align_mask + 1
                        ),
                    ));
                }
                let imm12 = ((pageoff >> shift) as u32) << 10;
                let mut insn = u32::from_le_bytes(target_slice.try_into().unwrap());
                insn = (insn & !(0xFFF << 10)) | imm12;
                target_slice.copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::AArch64AdrGotPage => {
                let page_sym = (symbol_va as i128 + addend as i128) >> 12;
                let page_place = (place_va as i128) >> 12;
                let page_offset = page_sym - page_place;
                const MIN_PAGE21: i128 = -(1i128 << 20);
                const MAX_PAGE21: i128 = (1i128 << 20) - 1;
                if !(MIN_PAGE21..=MAX_PAGE21).contains(&page_offset) {
                    return Err(LinkError::relocation_overflow(
                        reloc.kind.name(),
                        &reloc.symbol_name,
                        page_offset.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                        MIN_PAGE21 as i64,
                        MAX_PAGE21 as i64,
                        None,
                        Some(reloc.offset),
                    ));
                }
                let imm21 = (page_offset & 0x1F_FFFF) as u32;
                let immlo = (imm21 & 0x3) << 29;
                let immhi = ((imm21 >> 2) & 0x7FFFF) << 5;
                let mut insn = u32::from_le_bytes(target_slice.try_into().unwrap());
                insn = (insn & !((0x3 << 29) | (0x7FFFF << 5))) | immlo | immhi;
                target_slice.copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::AArch64Ld64GotLo12 => {
                let pageoff = (symbol_va as i64 + addend) & 0xFFF;
                if (pageoff & 0x7) != 0 {
                    return Err(LinkError::new(
                        ErrorCode::RelocationOverflow,
                        format!(
                            "AArch64 LD64_GOT_LO12 target offset 0x{:x} is not 8-byte aligned",
                            pageoff
                        ),
                    ));
                }
                let imm12 = ((pageoff >> 3) as u32) << 10;
                let mut insn = u32::from_le_bytes(target_slice.try_into().unwrap());
                insn = (insn & !(0xFFF << 10)) | imm12;
                target_slice.copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::AArch64TlsDescAdrPage21
            | RelocationKind::AArch64TlsDescLd64Lo12
            | RelocationKind::AArch64TlsDescAddLo12
            | RelocationKind::AArch64TlsDescCall => {
                // Intercepted and relaxed in layout.rs for ELF targets.
                // If reached here directly, emit nop.
                target_slice.copy_from_slice(&0xd503201fu32.to_le_bytes());
            }
            RelocationKind::AArch64TlvDescriptorLo12 => {
                // Mach-O `ARM64_RELOC_TLVP_LOAD_PAGEOFF12`. The instruction
                // the relocation carries is a load of the descriptor through
                // the page base (`ldr xT, [xN, #imm]`); the thread-local
                // accessor must instead take the descriptor's *address*, so
                // the linker rewrites the LDR into an ADD with the unscaled
                // page offset. Keeping Rt/Rn (bits 9:0) preserves the register
                // the compiler chose. Matches ld64 and lld.
                let pageoff = (((symbol_va as i64 + addend) & 0xFFF) as u32) << 10;
                let insn = u32::from_le_bytes(target_slice.try_into().unwrap());
                // Must be a 64-bit LDR immediate (unsigned offset): bits 31:22
                // are 0b1111100101 = 0x3E5, so the opcode field masked off is
                // 0xF940_0000. Anything else means the codegen did not emit the
                // accessor this relocation describes.
                if insn & 0xFFC0_0000 != 0xF940_0000 {
                    return Err(LinkError::new(
                        ErrorCode::UnsupportedRelocation,
                        format!(
                            "{} against `{}` at 0x{:x} does not patch a 64-bit `ldr` (found 0x{:08x})",
                            reloc.kind.name(),
                            reloc.symbol_name,
                            reloc.offset,
                            insn
                        ),
                    ));
                }
                let add_insn = 0x9100_0000 | pageoff | (insn & 0x3FF);
                target_slice.copy_from_slice(&add_insn.to_le_bytes());
            }
            RelocationKind::X86_64TlvDescriptorRel32 => {
                // Mach-O `X86_64_RELOC_TLV` on `movq desc@TLV(%rip), %reg`.
                // Same displacement math as `PcRelative32` / `X86_64_RELOC_SIGNED`:
                // the addend already carries the `*P - 4` PC adjustment (see
                // macho/reader.rs), so apply `S + A - P` — do **not** subtract
                // an extra `place + 4` or the leaq lands 4 bytes before the
                // descriptor (Phase 16 x86 TLV SIGSEGV on `callq *(%rdi)`).
                let val = (symbol_va as i64)
                    .wrapping_add(addend)
                    .wrapping_sub(place_va as i64);
                if val < i32::MIN as i64 || val > i32::MAX as i64 {
                    return Err(LinkError::relocation_overflow(
                        reloc.kind.name(),
                        &reloc.symbol_name,
                        val,
                        i32::MIN as i64,
                        i32::MAX as i64,
                        None,
                        Some(reloc.offset),
                    ));
                }
                let val32 = val as i32 as u32;
                if self.endianness.is_big() {
                    target_slice.copy_from_slice(&val32.to_be_bytes());
                } else {
                    target_slice.copy_from_slice(&val32.to_le_bytes());
                }
                // The `movq` opcode byte (`0x8B`) sits two bytes before the
                // displacement (`48 8B 3D disp32`). The accessor must load the
                // descriptor's address, so rewrite `movq`→`leaq` (`0x8D`).
                if offset < 2 {
                    return Err(LinkError::new(
                        ErrorCode::RelocationOverflow,
                        format!(
                            "{} against `{}` at 0x{:x} is below the instruction start",
                            reloc.kind.name(),
                            reloc.symbol_name,
                            reloc.offset
                        ),
                    ));
                }
                if image[offset - 2] != 0x8B {
                    return Err(LinkError::new(
                        ErrorCode::UnsupportedRelocation,
                        format!(
                            "{} against `{}` at 0x{:x} does not patch a `movq` (found 0x{:02x})",
                            reloc.kind.name(),
                            reloc.symbol_name,
                            reloc.offset,
                            image[offset - 2]
                        ),
                    ));
                }
                image[offset - 2] = 0x8D;
            }
            RelocationKind::RiscvAdd8
            | RelocationKind::RiscvAdd16
            | RelocationKind::RiscvAdd32
            | RelocationKind::RiscvAdd64
            | RelocationKind::RiscvSub8
            | RelocationKind::RiscvSub16
            | RelocationKind::RiscvSub32
            | RelocationKind::RiscvSub64 => {
                // Zero-extend the existing data field, then truncate the wrapping result.
                let mut bytes = [0u8; 8];
                let value = if self.endianness.is_big() {
                    bytes[8 - size..].copy_from_slice(target_slice);
                    u64::from_be_bytes(bytes)
                } else {
                    bytes[..size].copy_from_slice(target_slice);
                    u64::from_le_bytes(bytes)
                };
                let operand = symbol_va.wrapping_add(addend as u64);
                let result = if matches!(
                    reloc.kind,
                    RelocationKind::RiscvSub8
                        | RelocationKind::RiscvSub16
                        | RelocationKind::RiscvSub32
                        | RelocationKind::RiscvSub64
                ) {
                    value.wrapping_sub(operand)
                } else {
                    value.wrapping_add(operand)
                };
                if self.endianness.is_big() {
                    target_slice.copy_from_slice(&result.to_be_bytes()[8 - size..]);
                } else {
                    target_slice.copy_from_slice(&result.to_le_bytes()[..size]);
                }
            }
            RelocationKind::RiscvSet6
            | RelocationKind::RiscvSet8
            | RelocationKind::RiscvSet16
            | RelocationKind::RiscvSet32
            | RelocationKind::RiscvSub6 => {
                let operand = symbol_va.wrapping_add(addend as u64);
                if matches!(
                    reloc.kind,
                    RelocationKind::RiscvSet6 | RelocationKind::RiscvSub6
                ) {
                    // The psABI keeps these in the low 6 bits of one byte; the
                    // top two bits belong to the surrounding record.
                    let existing = target_slice[0];
                    let field = if reloc.kind == RelocationKind::RiscvSub6 {
                        (existing & 0x3F).wrapping_sub(operand as u8) & 0x3F
                    } else {
                        operand as u8 & 0x3F
                    };
                    target_slice[0] = (existing & 0xC0) | field;
                } else if self.endianness.is_big() {
                    target_slice.copy_from_slice(&operand.to_be_bytes()[8 - size..]);
                } else {
                    target_slice.copy_from_slice(&operand.to_le_bytes()[..size]);
                }
            }
            RelocationKind::RiscvCall => {
                let val = symbol_va as i128 + addend as i128 - place_va as i128;
                if (val & 1) != 0 {
                    return Err(LinkError::new(
                        ErrorCode::RelocationOverflow,
                        format!("RISC-V CALL target 0x{:x} is not 2-byte aligned", symbol_va),
                    ));
                }
                if target_slice.len() >= 8 {
                    const MIN_HI20_VAL: i128 = -(1i128 << 31) - 0x800;
                    const MAX_HI20_VAL: i128 = (1i128 << 31) - 0x801;
                    if !(MIN_HI20_VAL..=MAX_HI20_VAL).contains(&val) {
                        return Err(LinkError::relocation_overflow(
                            reloc.kind.name(),
                            &reloc.symbol_name,
                            val.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                            MIN_HI20_VAL as i64,
                            MAX_HI20_VAL as i64,
                            None,
                            Some(reloc.offset),
                        ));
                    }
                    let hi20 = (((val + 0x800) >> 12) & 0xFFFFF) as u32;
                    let lo12 = (val & 0xFFF) as u32;
                    let mut auipc = u32::from_le_bytes(target_slice[0..4].try_into().unwrap());
                    let mut jalr = u32::from_le_bytes(target_slice[4..8].try_into().unwrap());
                    auipc = (auipc & 0xFFF) | (hi20 << 12);
                    jalr = (jalr & 0x000F_FFFF) | (lo12 << 20);
                    target_slice[0..4].copy_from_slice(&auipc.to_le_bytes());
                    target_slice[4..8].copy_from_slice(&jalr.to_le_bytes());
                } else if target_slice.len() >= 4 {
                    const MIN_JAL: i128 = -(1i128 << 20);
                    const MAX_JAL: i128 = (1i128 << 20) - 2;
                    if !(MIN_JAL..=MAX_JAL).contains(&val) {
                        return Err(LinkError::relocation_overflow(
                            reloc.kind.name(),
                            &reloc.symbol_name,
                            val.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                            MIN_JAL as i64,
                            MAX_JAL as i64,
                            None,
                            Some(reloc.offset),
                        ));
                    }
                    let imm = (val >> 1) as u32;
                    let imm20 = (imm >> 19) & 0x1;
                    let imm10_1 = imm & 0x03FF;
                    let imm11 = (imm >> 10) & 0x1;
                    let imm19_12 = (imm >> 11) & 0xFF;
                    let mut insn = u32::from_le_bytes(target_slice[0..4].try_into().unwrap());
                    insn = (insn & 0xFFF)
                        | (imm20 << 31)
                        | (imm10_1 << 21)
                        | (imm11 << 20)
                        | (imm19_12 << 12);
                    target_slice[0..4].copy_from_slice(&insn.to_le_bytes());
                }
            }
            RelocationKind::RiscvJal => {
                let val = symbol_va as i128 + addend as i128 - place_va as i128;
                const MIN_JAL: i128 = -(1i128 << 20);
                const MAX_JAL: i128 = (1i128 << 20) - 2;
                if (val & 1) != 0 || !(MIN_JAL..=MAX_JAL).contains(&val) {
                    return Err(LinkError::relocation_overflow(
                        reloc.kind.name(),
                        &reloc.symbol_name,
                        val.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                        MIN_JAL as i64,
                        MAX_JAL as i64,
                        None,
                        Some(reloc.offset),
                    ));
                }
                let imm = (val >> 1) as u32;
                let imm20 = (imm >> 19) & 0x1;
                let imm10_1 = imm & 0x03FF;
                let imm11 = (imm >> 10) & 0x1;
                let imm19_12 = (imm >> 11) & 0xFF;
                let mut insn = u32::from_le_bytes(target_slice[0..4].try_into().unwrap());
                insn = (insn & 0xFFF)
                    | (imm20 << 31)
                    | (imm10_1 << 21)
                    | (imm11 << 20)
                    | (imm19_12 << 12);
                target_slice[0..4].copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::RiscvBranch => {
                let val = symbol_va as i128 + addend as i128 - place_va as i128;
                const MIN_BRANCH: i128 = -4096;
                const MAX_BRANCH: i128 = 4094;
                if (val & 1) != 0 || !(MIN_BRANCH..=MAX_BRANCH).contains(&val) {
                    return Err(LinkError::relocation_overflow(
                        reloc.kind.name(),
                        &reloc.symbol_name,
                        val.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                        MIN_BRANCH as i64,
                        MAX_BRANCH as i64,
                        None,
                        Some(reloc.offset),
                    ));
                }
                let imm12 = (val & 0x1FFE) as u32;
                let b_imm12 = ((imm12 >> 12) & 1) << 31;
                let b_imm10_5 = ((imm12 >> 5) & 0x3F) << 25;
                let b_imm4_1 = ((imm12 >> 1) & 0xF) << 8;
                let b_imm11 = ((imm12 >> 11) & 1) << 7;
                let mut insn = u32::from_le_bytes(target_slice.try_into().unwrap());
                insn = (insn & 0x01FF_F07F) | b_imm12 | b_imm10_5 | b_imm4_1 | b_imm11;
                target_slice.copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::RiscvRvcJump | RelocationKind::RiscvRvcBranch => {
                // Widen before arithmetic so distant addresses cannot wrap into range.
                let val = symbol_va as i128 + addend as i128 - place_va as i128;
                let (min, max) = if reloc.kind == RelocationKind::RiscvRvcJump {
                    (-2048, 2046)
                } else {
                    (-256, 254)
                };
                if val < min || val > max || (val & 1) != 0 {
                    return Err(LinkError::new(
                        ErrorCode::RelocationOverflow,
                        format!(
                            "{} against `{}` at 0x{:x}: displacement {} must be 2-byte aligned and in {}..={}",
                            reloc.kind.name(),
                            reloc.symbol_name,
                            reloc.offset,
                            val,
                            min,
                            max
                        ),
                    ));
                }
                let imm = val as u16;
                let (mask, bits) = if reloc.kind == RelocationKind::RiscvRvcJump {
                    // CJ: inst[12:2] = imm[11|4|9:8|10|6|7|3:1|5].
                    (
                        0x1ffc,
                        ((imm >> 11) & 1) << 12
                            | ((imm >> 4) & 1) << 11
                            | ((imm >> 8) & 3) << 9
                            | ((imm >> 10) & 1) << 8
                            | ((imm >> 6) & 1) << 7
                            | ((imm >> 7) & 1) << 6
                            | ((imm >> 1) & 7) << 3
                            | ((imm >> 5) & 1) << 2,
                    )
                } else {
                    // CB: inst[12|11:10|6:5|4:3|2] = imm[8|4:3|7:6|2:1|5].
                    (
                        0x1c7c,
                        ((imm >> 8) & 1) << 12
                            | ((imm >> 3) & 3) << 10
                            | ((imm >> 6) & 3) << 5
                            | ((imm >> 1) & 3) << 3
                            | ((imm >> 5) & 1) << 2,
                    )
                };
                // RISC-V instruction parcels are little-endian, independently of data order.
                let insn = u16::from_le_bytes(target_slice.try_into().unwrap());
                target_slice.copy_from_slice(&((insn & !mask) | bits).to_le_bytes());
            }
            RelocationKind::RiscvHi20 => {
                let val = symbol_va as i128 + addend as i128;
                const MIN_HI20_VAL: i128 = -(1i128 << 31) - 0x800;
                const MAX_HI20_VAL: i128 = (1i128 << 31) - 0x801;
                if !(MIN_HI20_VAL..=MAX_HI20_VAL).contains(&val) {
                    return Err(LinkError::relocation_overflow(
                        reloc.kind.name(),
                        &reloc.symbol_name,
                        val.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                        MIN_HI20_VAL as i64,
                        MAX_HI20_VAL as i64,
                        None,
                        Some(reloc.offset),
                    ));
                }
                let hi20 = (((val + 0x800) >> 12) & 0xFFFFF) as u32;
                let mut insn = u32::from_le_bytes(target_slice[0..4].try_into().unwrap());
                insn = (insn & 0xFFF) | (hi20 << 12);
                target_slice[0..4].copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::RiscvLo12I => {
                let val = (symbol_va as i64).wrapping_add(addend);
                let lo12 = (val & 0xFFF) as u32;
                let mut insn = u32::from_le_bytes(target_slice[0..4].try_into().unwrap());
                insn = (insn & 0x000F_FFFF) | (lo12 << 20);
                target_slice[0..4].copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::RiscvLo12S => {
                let val = (symbol_va as i64).wrapping_add(addend);
                let lo12 = (val & 0xFFF) as u32;
                let imm11_5 = (lo12 >> 5) & 0x7F;
                let imm4_0 = lo12 & 0x1F;
                let mut insn = u32::from_le_bytes(target_slice[0..4].try_into().unwrap());
                insn = (insn & 0x01FF_F07F) | (imm11_5 << 25) | (imm4_0 << 7);
                target_slice[0..4].copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::RiscvPcrelHi20
            | RelocationKind::RiscvGotHi20
            | RelocationKind::RiscvTlsGotHi20
            | RelocationKind::RiscvTlsGdHi20 => {
                let val = symbol_va as i128 + addend as i128 - place_va as i128;
                const MIN_HI20_VAL: i128 = -(1i128 << 31) - 0x800;
                const MAX_HI20_VAL: i128 = (1i128 << 31) - 0x801;
                if !(MIN_HI20_VAL..=MAX_HI20_VAL).contains(&val) {
                    return Err(LinkError::relocation_overflow(
                        reloc.kind.name(),
                        &reloc.symbol_name,
                        val.clamp(i64::MIN as i128, i64::MAX as i128) as i64,
                        MIN_HI20_VAL as i64,
                        MAX_HI20_VAL as i64,
                        None,
                        Some(reloc.offset),
                    ));
                }
                let hi20 = (((val + 0x800) >> 12) & 0xFFFFF) as u32;
                let mut insn = u32::from_le_bytes(target_slice[0..4].try_into().unwrap());
                insn = (insn & 0xFFF) | (hi20 << 12);
                target_slice[0..4].copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::RiscvPcrelLo12I => {
                let val = (symbol_va as i64)
                    .wrapping_add(addend)
                    .wrapping_sub(place_va as i64);
                let lo12 = (val & 0xFFF) as u32;
                let mut insn = u32::from_le_bytes(target_slice[0..4].try_into().unwrap());
                insn = (insn & 0x000F_FFFF) | (lo12 << 20);
                target_slice[0..4].copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::RiscvPcrelLo12S => {
                let val = (symbol_va as i64)
                    .wrapping_add(addend)
                    .wrapping_sub(place_va as i64);
                let lo12 = (val & 0xFFF) as u32;
                let imm11_5 = (lo12 >> 5) & 0x7F;
                let imm4_0 = lo12 & 0x1F;
                let mut insn = u32::from_le_bytes(target_slice[0..4].try_into().unwrap());
                insn = (insn & 0x01FF_F07F) | (imm11_5 << 25) | (imm4_0 << 7);
                target_slice[0..4].copy_from_slice(&insn.to_le_bytes());
            }
            RelocationKind::WasmFunctionIndex
            | RelocationKind::WasmTypeIndex
            | RelocationKind::WasmGlobalIndex
            | RelocationKind::WasmGlobalIndexI32
            | RelocationKind::WasmMemoryOffset32
            | RelocationKind::WasmMemoryOffsetSleb
            | RelocationKind::WasmMemoryOffsetI32
            | RelocationKind::WasmTableIndexSleb
            | RelocationKind::WasmTableIndexI32
            | RelocationKind::WasmTableNumber => {
                // WASM fields are padded LEB128 placeholders or fixed i32s in
                // section payloads, and their values are index-space numbers,
                // not virtual addresses. The generic layout engine has neither
                // the plan's index maps nor the encoding, so applying one here
                // would corrupt the module.
                return Err(LinkError::new(
                    ErrorCode::UnsupportedRelocation,
                    format!(
                        "WebAssembly relocation `{}` against `{}` reached the generic \
                         relocation engine; WASM relocations are applied by the module writer",
                        reloc.kind.name(),
                        reloc.symbol_name
                    ),
                ));
            }
            RelocationKind::Got64 => {
                let val = (symbol_va as i64).wrapping_add(addend) as u64;
                if self.endianness.is_big() {
                    target_slice.copy_from_slice(&val.to_be_bytes());
                } else {
                    target_slice.copy_from_slice(&val.to_le_bytes());
                }
            }
            RelocationKind::TlsGeneralDynamic
            | RelocationKind::TlsInitialExec
            | RelocationKind::TlsLocalExec => {
                let val = ((symbol_va as i64).wrapping_add(addend)) as u32;
                if self.endianness.is_big() {
                    target_slice.copy_from_slice(&val.to_be_bytes());
                } else {
                    target_slice.copy_from_slice(&val.to_le_bytes());
                }
            }
            RelocationKind::TlsDtpOff32 => {
                // A DTPOFF32 disp32 is only meaningful inside a relaxed
                // local-dynamic sequence (base `%rax` = thread pointer);
                // the layout engine owns that rewrite. Reaching this arm
                // means a relocation producer bypassed the layout path.
                return Err(LinkError::new(
                    ErrorCode::UnsupportedRelocation,
                    format!(
                        "TLS module-relative relocation (DTPOFF32) against `{}` must be applied \
                         by the layout engine (thread-pointer-relative rewrite required)",
                        reloc.symbol_name
                    ),
                ));
            }
            RelocationKind::PcRelative16 => {
                let pcrel = (symbol_va as i64)
                    .wrapping_add(addend)
                    .wrapping_sub(place_va as i64);
                let disp16 = i16::try_from(pcrel).map_err(|_| {
                    LinkError::relocation_overflow(
                        reloc.kind.name(),
                        &reloc.symbol_name,
                        pcrel,
                        i16::MIN as i64,
                        i16::MAX as i64,
                        None,
                        Some(reloc.offset),
                    )
                })?;
                if self.endianness.is_big() {
                    target_slice.copy_from_slice(&disp16.to_be_bytes());
                } else {
                    target_slice.copy_from_slice(&disp16.to_le_bytes());
                }
            }
            RelocationKind::I8086Segment16
            | RelocationKind::AvrCall22
            | RelocationKind::AvrPcrel12
            | RelocationKind::AvrLo8
            | RelocationKind::AvrHi8
            | RelocationKind::AvrAddr16
            | RelocationKind::Dsp56kAbs16
            | RelocationKind::Dsp56kAbs24 => {
                return Err(LinkError::new(
                    ErrorCode::UnsupportedRelocation,
                    format!(
                        "target-specific relocation {} against `{}` must be applied by its \
                         architecture/format linker handler",
                        reloc.kind.name(),
                        reloc.symbol_name
                    ),
                ));
            }
        }

        Ok(())
    }
}

pub(crate) fn pc_delta(symbol_va: u64, addend: i64, place_va: u64) -> i64 {
    (symbol_va as i64)
        .wrapping_add(addend)
        .wrapping_sub(place_va as i64)
}
