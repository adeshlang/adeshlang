//! ADOB v2 (Adesh Portable Relocatable Object Format v2)
//!
//! Versioned, checked binary object format supporting rich relocation types,
//! COMDAT groups, visibility metadata, TLS, unwind data, and build metadata.

use crate::error::{ErrorCode, LinkError, LinkResult};
use crate::object::{BinaryReader, ObjectFile};
use crate::relocation::{Relocation, RelocationKind};
use crate::section::{Section, SectionKind};
use crate::symbol::{Symbol, SymbolBinding, SymbolType, SymbolVisibility};
use crate::target::{Arch, Endianness, PointerWidth, Target};
use std::path::Path;

pub const ADOB_MAGIC: &[u8; 4] = b"ADOB";
pub const ADOB_VERSION_2: u16 = 2;
/// ADOB v3 adds an explicit per-section `size` field (v2 derived size from
/// the data length, which silently dropped `.tbss`/`.bss` zero-fill tails)
/// and distinguishes the TLS section kinds (v2 wrote `TBss` as `Custom`).
pub const ADOB_VERSION_3: u16 = 3;

pub struct AdobV2;

impl AdobV2 {
    /// Encode ObjectFile to ADOB v3 byte representation.
    pub fn encode(obj: &ObjectFile) -> LinkResult<Vec<u8>> {
        let mut buf = Vec::new();
        // Magic
        buf.extend_from_slice(ADOB_MAGIC);
        // Version 3
        buf.extend_from_slice(&ADOB_VERSION_3.to_le_bytes());

        // Target Metadata
        let arch_id: u8 = match obj.target.arch {
            Arch::X86_64 => 0,
            Arch::AArch64 => 1,
            Arch::Riscv64 => 2,
            Arch::Arm => 3,
            Arch::Wasm32 => 4,
            _ => 0,
        };
        let abi_id: u8 = match obj.target.os {
            crate::target::Os::Windows => 1,
            crate::target::Os::MacOS => 2,
            _ => 0,
        };
        let endian_id: u8 = match obj.target.endianness {
            Endianness::Little => 0,
            Endianness::Big => 1,
        };
        let ptr_width_id: u8 = match obj.target.pointer_width {
            PointerWidth::U64 => 0,
            PointerWidth::U32 => 1,
            PointerWidth::U8 => 2,
            PointerWidth::U16 => 3,
            PointerWidth::U24 => 4,
        };

        buf.push(arch_id);
        buf.push(abi_id);
        buf.push(endian_id);
        buf.push(ptr_width_id);

        let flags: u32 = 0;
        buf.extend_from_slice(&flags.to_le_bytes());

        // Checksum placeholder (u32)
        buf.extend_from_slice(&0u32.to_le_bytes());

        buf.extend_from_slice(&(obj.sections.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(obj.symbols.len() as u32).to_le_bytes());

        // Sections
        for sec in &obj.sections {
            let name_bytes = sec.name.as_bytes();
            buf.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
            buf.extend_from_slice(name_bytes);

            let kind_id: u8 = match sec.kind {
                SectionKind::Text => 0,
                SectionKind::Rodata => 1,
                SectionKind::Data => 2,
                SectionKind::Bss => 3,
                // Kind ids 4 (TLS: TData/TBss by data presence) and 7
                // (AdeshMeta) follow the reader's existing mapping; v2
                // wrongly wrote `TBss` as `Custom` (5) and `AdeshMeta` as
                // the TLS id (4).
                SectionKind::TBss | SectionKind::TData => 4,
                SectionKind::AdeshMeta => 7,
                _ => 5,
            };
            buf.push(kind_id);
            buf.extend_from_slice(&sec.flags.to_le_bytes());
            buf.extend_from_slice(&sec.alignment.to_le_bytes());
            // v3: data length AND the full section size, so `.tbss`/`.bss`
            // zero-fill extents survive the round-trip.
            buf.extend_from_slice(&(sec.data.len() as u64).to_le_bytes());
            buf.extend_from_slice(&sec.size.to_le_bytes());

            // COMDAT group metadata
            if let Some(ref group) = sec.comdat_group {
                buf.push(1);
                let g_bytes = group.as_bytes();
                buf.extend_from_slice(&(g_bytes.len() as u32).to_le_bytes());
                buf.extend_from_slice(g_bytes);
            } else {
                buf.push(0);
            }

            buf.extend_from_slice(&sec.data);

            // Relocations
            buf.extend_from_slice(&(sec.relocations.len() as u32).to_le_bytes());
            for reloc in &sec.relocations {
                buf.extend_from_slice(&reloc.offset.to_le_bytes());
                let r_kind_id: u8 = match reloc.kind {
                    RelocationKind::Absolute64 => 0,
                    RelocationKind::Absolute32 => 1,
                    RelocationKind::PcRelative32 => 2,
                    RelocationKind::PcRelative64 => 3,
                    RelocationKind::PltRelative32 => 4,
                    RelocationKind::GotRelative32 => 5,
                    RelocationKind::TlsGeneralDynamic => 6,
                    RelocationKind::TlsInitialExec => 8,
                    RelocationKind::TlsLocalExec => 9,
                    RelocationKind::AArch64Call26 => 20,
                    RelocationKind::AArch64Adrp => 21,
                    RelocationKind::AArch64AddLo12 => 22,
                    RelocationKind::AArch64LdSt64Lo12 => 23,
                    RelocationKind::AArch64TlvDescriptorLo12 => 24,
                    RelocationKind::X86_64TlvDescriptorRel32 => 25,
                    RelocationKind::AArch64LdSt8Lo12 => 26,
                    RelocationKind::AArch64LdSt16Lo12 => 27,
                    RelocationKind::AArch64LdSt32Lo12 => 28,
                    RelocationKind::AArch64LdSt128Lo12 => 29,
                    RelocationKind::AArch64AdrGotPage => 34,
                    RelocationKind::AArch64Ld64GotLo12 => 35,
                    RelocationKind::AArch64TlsDescAdrPage21 => 36,
                    RelocationKind::AArch64TlsDescLd64Lo12 => 37,
                    RelocationKind::AArch64TlsDescAddLo12 => 38,
                    RelocationKind::AArch64TlsDescCall => 39,
                    RelocationKind::RiscvCall => 30,
                    RelocationKind::RiscvPcrelHi20 => 31,
                    RelocationKind::RiscvPcrelLo12I => 32,
                    RelocationKind::RiscvPcrelLo12S => 33,
                    RelocationKind::RiscvGotHi20 => 40,
                    RelocationKind::RiscvTlsGotHi20 => 41,
                    RelocationKind::RiscvTlsGdHi20 => 42,
                    other => {
                        return Err(LinkError::new(
                            ErrorCode::UnsupportedRelocation,
                            format!(
                                "cannot re-encode `{}` relocation as ADOB v3: no kind id is \
                                 assigned to it, and emitting id 0 would silently turn it into \
                                 an 8-byte absolute fixup",
                                other.name()
                            ),
                        ));
                    }
                };
                buf.push(r_kind_id);
                buf.extend_from_slice(&reloc.addend.to_le_bytes());
                let sym_bytes = reloc.symbol_name.as_bytes();
                buf.extend_from_slice(&(sym_bytes.len() as u32).to_le_bytes());
                buf.extend_from_slice(sym_bytes);
            }
        }

        // Symbols
        for sym in &obj.symbols {
            let name_bytes = sym.name.as_bytes();
            buf.extend_from_slice(&(name_bytes.len() as u32).to_le_bytes());
            buf.extend_from_slice(name_bytes);

            let bind_id: u8 = match sym.binding {
                SymbolBinding::Local => 0,
                SymbolBinding::Global => 1,
                SymbolBinding::Weak => 2,
            };
            let vis_id: u8 = match sym.visibility {
                SymbolVisibility::Default => 0,
                SymbolVisibility::Hidden => 1,
                SymbolVisibility::Protected => 2,
                SymbolVisibility::Internal => 3,
            };
            let type_id: u8 = match sym.sym_type {
                SymbolType::Function => 0,
                SymbolType::Object => 1,
                SymbolType::Tls => 2,
                _ => 3,
            };

            buf.push(bind_id);
            buf.push(vis_id);
            buf.push(type_id);
            buf.push(if sym.is_defined { 1 } else { 0 });

            let sec_idx = sym.section_index.unwrap_or(0) as u32;
            buf.extend_from_slice(&sec_idx.to_le_bytes());
            buf.extend_from_slice(&sym.value.to_le_bytes());
            buf.extend_from_slice(&sym.size.to_le_bytes());
        }

        Ok(buf)
    }

    /// Decode ADOB v2 bytes into ObjectFile.
    pub fn decode(
        bytes: &[u8],
        path: &Path,
        default_target: &Target,
        file_index: usize,
    ) -> LinkResult<ObjectFile> {
        let mut reader = BinaryReader::new(bytes);
        let magic = reader.read_bytes(4)?;
        if magic != ADOB_MAGIC {
            return Err(LinkError::new(
                ErrorCode::InvalidObject,
                "invalid ADOB magic",
            ));
        }

        let version = reader.read_u16_le()?;
        if version != ADOB_VERSION_2 && version != ADOB_VERSION_3 {
            return Err(LinkError::new(
                ErrorCode::InvalidObject,
                format!("unsupported ADOB version {}", version),
            ));
        }
        // v2 derived a section's size from its data length (dropping
        // `.tbss`/`.bss` zero-fill extents); v3 carries the size explicitly.
        let explicit_section_size = version >= ADOB_VERSION_3;

        let _arch_id = reader.read_u8()?;
        let _abi_id = reader.read_u8()?;
        let endian_id = reader.read_u8()?;
        let _ptr_width_id = reader.read_u8()?;
        let _flags = reader.read_u32_le()?;
        let _checksum = reader.read_u32_le()?;

        let endianness = match endian_id {
            0 => Endianness::Little,
            1 => Endianness::Big,
            other => {
                return Err(LinkError::new(
                    ErrorCode::InvalidObject,
                    format!(
                        "invalid endianness identifier in ADOB header: expected 0 (Little) or 1 (Big), got {}",
                        other
                    ),
                ));
            }
        };

        let mut target = default_target.clone();
        target.endianness = endianness;
        let mut obj = ObjectFile::new(path.to_path_buf(), target, file_index);

        let sec_count = reader.read_u32_le()? as usize;
        let sym_count = reader.read_u32_le()? as usize;

        for _ in 0..sec_count {
            let name_len = reader.read_u32_le()? as usize;
            let name = reader.read_string(name_len)?;

            let kind_id = reader.read_u8()?;
            let flags = reader.read_u32_le()?;
            let align = reader.read_u64_le()?;
            let data_len = reader.read_u64_le()? as usize;
            let sec_size = if explicit_section_size {
                reader.read_u64_le()?
            } else {
                data_len as u64
            };

            let has_comdat = reader.read_u8()? != 0;
            let comdat_group = if has_comdat {
                let g_len = reader.read_u32_le()? as usize;
                Some(reader.read_string(g_len)?)
            } else {
                None
            };

            let data = reader.read_bytes(data_len)?.to_vec();

            let kind = match kind_id {
                0 => SectionKind::Text,
                1 => SectionKind::Rodata,
                2 => SectionKind::Data,
                3 => SectionKind::Bss,
                4 => {
                    if data.is_empty() {
                        SectionKind::TBss
                    } else {
                        SectionKind::TData
                    }
                }
                7 => SectionKind::AdeshMeta,
                _ => SectionKind::Custom,
            };

            let reloc_count = reader.read_u32_le()? as usize;
            let mut relocations = Vec::with_capacity(reloc_count.min(reader.remaining()));

            for _ in 0..reloc_count {
                let r_off = reader.read_u64_le()?;
                let r_kind_id = reader.read_u8()?;
                let r_addend = reader.read_i64_le()?;
                let sym_len = reader.read_u32_le()? as usize;
                let sym_name = reader.read_string(sym_len)?;

                let r_kind = match r_kind_id {
                    0 => RelocationKind::Absolute64,
                    1 => RelocationKind::Absolute32,
                    2 => RelocationKind::PcRelative32,
                    3 => RelocationKind::PcRelative64,
                    4 => RelocationKind::PltRelative32,
                    5 => RelocationKind::GotRelative32,
                    6 => RelocationKind::TlsGeneralDynamic,
                    7 => RelocationKind::TlsGeneralDynamic,
                    8 => RelocationKind::TlsInitialExec,
                    9 => RelocationKind::TlsLocalExec,
                    20 => RelocationKind::AArch64Call26,
                    21 => RelocationKind::AArch64Adrp,
                    22 => RelocationKind::AArch64AddLo12,
                    23 => RelocationKind::AArch64LdSt64Lo12,
                    24 => RelocationKind::AArch64TlvDescriptorLo12,
                    25 => RelocationKind::X86_64TlvDescriptorRel32,
                    26 => RelocationKind::AArch64LdSt8Lo12,
                    27 => RelocationKind::AArch64LdSt16Lo12,
                    28 => RelocationKind::AArch64LdSt32Lo12,
                    29 => RelocationKind::AArch64LdSt128Lo12,
                    34 => RelocationKind::AArch64AdrGotPage,
                    35 => RelocationKind::AArch64Ld64GotLo12,
                    36 => RelocationKind::AArch64TlsDescAdrPage21,
                    37 => RelocationKind::AArch64TlsDescLd64Lo12,
                    38 => RelocationKind::AArch64TlsDescAddLo12,
                    39 => RelocationKind::AArch64TlsDescCall,
                    30 => RelocationKind::RiscvCall,
                    31 => RelocationKind::RiscvPcrelHi20,
                    32 => RelocationKind::RiscvPcrelLo12I,
                    33 => RelocationKind::RiscvPcrelLo12S,
                    40 => RelocationKind::RiscvGotHi20,
                    41 => RelocationKind::RiscvTlsGotHi20,
                    42 => RelocationKind::RiscvTlsGdHi20,
                    unknown => {
                        return Err(LinkError::new(
                            ErrorCode::UnsupportedRelocation,
                            format!(
                                "object `{}` carries ADOB v3 relocation kind id {unknown}, which \
                                 this linker cannot decode; treating it as ABS64 would apply an \
                                 8-byte absolute fixup where a different one belongs",
                                path.display()
                            ),
                        ));
                    }
                };

                relocations.push(Relocation::new(r_off, sym_name, r_kind, r_addend));
            }

            let sec = Section {
                name,
                kind,
                flags,
                alignment: align,
                virtual_address: 0,
                file_offset: 0,
                size: sec_size,
                data,
                relocations,
                comdat_group,
                file_index: Some(file_index),
                is_live: true,
                is_folded: false,
                folded_into: None,
            };
            obj.add_section(sec);
        }

        for _ in 0..sym_count {
            let name_len = reader.read_u32_le()? as usize;
            let name = reader.read_string(name_len)?;

            let binding_id = reader.read_u8()?;
            let vis_id = reader.read_u8()?;
            let type_id = reader.read_u8()?;
            let is_def = reader.read_u8()? != 0;

            let sec_idx = reader.read_u32_le()?;
            let val = reader.read_u64_le()?;
            let sz = reader.read_u64_le()?;

            let binding = match binding_id {
                0 => SymbolBinding::Local,
                1 => SymbolBinding::Global,
                _ => SymbolBinding::Weak,
            };

            let visibility = match vis_id {
                0 => SymbolVisibility::Default,
                1 => SymbolVisibility::Hidden,
                2 => SymbolVisibility::Protected,
                _ => SymbolVisibility::Internal,
            };

            let sym_type = match type_id {
                0 => SymbolType::Function,
                1 => SymbolType::Object,
                2 => SymbolType::Tls,
                _ => SymbolType::Unknown,
            };

            let sym = Symbol {
                name,
                binding,
                visibility,
                sym_type,
                section_index: if is_def { Some(sec_idx as usize) } else { None },
                value: val,
                size: sz,
                is_defined: is_def,
                is_imported: false,
                is_exported: false,
                file_index: Some(file_index),
                alias_of: None,
                comdat_group: None,
                version: None,
            };
            obj.add_symbol(sym);
        }

        // ADOB relocations carry their target as a name string only. Record
        // the matching symbol-table index on each relocation so the layout
        // engine can resolve locals precisely by index (immune to duplicate
        // names) and diagnostics can name the definition that was expected.
        let mut name_to_sym_idx: std::collections::HashMap<&str, usize> =
            std::collections::HashMap::with_capacity(obj.symbols.len());
        for (i, sym) in obj.symbols.iter().enumerate() {
            if !sym.name.is_empty() {
                name_to_sym_idx.entry(sym.name.as_str()).or_insert(i);
            }
        }
        for sec in obj.sections.iter_mut() {
            for reloc in sec.relocations.iter_mut() {
                if reloc.symbol_index.is_none()
                    && !reloc.symbol_name.is_empty()
                    && let Some(&idx) = name_to_sym_idx.get(reloc.symbol_name.as_str())
                {
                    reloc.symbol_index = Some(idx);
                }
            }
        }

        obj.validate()?;
        Ok(obj)
    }

    /// Decode ADOB object using the shared universal `adesh_object` format reader.
    pub fn decode_universal(
        bytes: &[u8],
        path: &Path,
        default_target: &Target,
        file_index: usize,
    ) -> LinkResult<ObjectFile> {
        let native_adob = adesh_object::AdobReader::read_object(bytes).map_err(|e| {
            LinkError::new(
                ErrorCode::InvalidObject,
                format!("failed to parse ADOB: {}", e),
            )
        })?;

        let mut target = default_target.clone();
        target.arch = match native_adob.target.architecture {
            adesh_object::Architecture::X86_64 => crate::target::Arch::X86_64,
            adesh_object::Architecture::X86 => crate::target::Arch::X86,
            adesh_object::Architecture::I8086 => crate::target::Arch::I8086,
            adesh_object::Architecture::Embedded(adesh_object::EmbeddedArchitecture::Avr) => {
                crate::target::Arch::Avr
            }
            adesh_object::Architecture::Dsp56000 => crate::target::Arch::Dsp56000,
            adesh_object::Architecture::AArch64 => crate::target::Arch::AArch64,
            adesh_object::Architecture::Arm => crate::target::Arch::Arm,
            adesh_object::Architecture::RiscV64 => crate::target::Arch::Riscv64,
            adesh_object::Architecture::RiscV32 => crate::target::Arch::Riscv32,
            adesh_object::Architecture::Wasm32 => crate::target::Arch::Wasm32,
            adesh_object::Architecture::Wasm64 => crate::target::Arch::Wasm64,
            _ => default_target.arch,
        };
        target.os = match native_adob.target.operating_system {
            adesh_object::OperatingSystem::Linux => crate::target::Os::Linux,
            adesh_object::OperatingSystem::Windows => crate::target::Os::Windows,
            adesh_object::OperatingSystem::MacOS => crate::target::Os::MacOS,
            adesh_object::OperatingSystem::FreeBsd => crate::target::Os::FreeBSD,
            adesh_object::OperatingSystem::Dos => crate::target::Os::Dos,
            adesh_object::OperatingSystem::Wasi => crate::target::Os::Wasi,
            adesh_object::OperatingSystem::Android => crate::target::Os::Android,
            adesh_object::OperatingSystem::Ios => crate::target::Os::Ios,
            adesh_object::OperatingSystem::None => crate::target::Os::None,
            _ => default_target.os,
        };
        target.format = match native_adob.target.image_format() {
            adesh_object::ObjectFormat::Elf => crate::target::ObjectFormat::Elf,
            adesh_object::ObjectFormat::PeCoff => crate::target::ObjectFormat::Pe,
            adesh_object::ObjectFormat::MachO => crate::target::ObjectFormat::MachO,
            adesh_object::ObjectFormat::Wasm => crate::target::ObjectFormat::Wasm,
            adesh_object::ObjectFormat::Adob | adesh_object::ObjectFormat::RawBinary => {
                default_target.format
            }
        };
        target.abi = match native_adob.target.abi {
            adesh_object::Abi::WindowsX64 => crate::target::Abi::WindowsMsvc,
            adesh_object::Abi::SystemV
            | adesh_object::Abi::Aapcs64
            | adesh_object::Abi::Aapcs32
            | adesh_object::Abi::RiscvAbi => {
                if target.os == crate::target::Os::MacOS || target.os == crate::target::Os::Ios {
                    crate::target::Abi::Darwin
                } else {
                    crate::target::Abi::SystemV
                }
            }
            adesh_object::Abi::DosRealMode16 => crate::target::Abi::Dos16,
            adesh_object::Abi::AvrBareMetal => crate::target::Abi::AvrBareMetal,
            adesh_object::Abi::Dsp56000 => crate::target::Abi::Dsp56k,
            adesh_object::Abi::WasmAbi => crate::target::Abi::Wasi,
            _ => default_target.abi,
        };
        let mut obj = ObjectFile::new(path.to_path_buf(), target, file_index);

        obj.sections.reserve(native_adob.sections.len());
        for sec in native_adob.sections {
            let kind = match sec.kind {
                adesh_object::SectionKind::Text => SectionKind::Text,
                adesh_object::SectionKind::Rodata => SectionKind::Rodata,
                adesh_object::SectionKind::Data => SectionKind::Data,
                adesh_object::SectionKind::Bss => SectionKind::Bss,
                adesh_object::SectionKind::Tls => {
                    if sec.data.is_empty() {
                        SectionKind::TBss
                    } else {
                        SectionKind::TData
                    }
                }
                adesh_object::SectionKind::AdeshMeta => SectionKind::AdeshMeta,
                _ => SectionKind::Custom,
            };

            let mut relocations = Vec::with_capacity(sec.relocations.len());
            for r in sec.relocations {
                let r_kind = match r.kind {
                    adesh_object::RelocationKind::Absolute64 => RelocationKind::Absolute64,
                    adesh_object::RelocationKind::Absolute32 => RelocationKind::Absolute32,
                    adesh_object::RelocationKind::Absolute16 => RelocationKind::Absolute16,
                    adesh_object::RelocationKind::Absolute8 => RelocationKind::Absolute8,
                    adesh_object::RelocationKind::PcRelative32 => RelocationKind::PcRelative32,
                    adesh_object::RelocationKind::PcRelative64 => RelocationKind::PcRelative64,
                    adesh_object::RelocationKind::PcRelative16 => RelocationKind::PcRelative16,
                    adesh_object::RelocationKind::I8086_Segment16 => RelocationKind::I8086Segment16,
                    adesh_object::RelocationKind::Avr_Call22 => RelocationKind::AvrCall22,
                    adesh_object::RelocationKind::Avr_Pcrel12 => RelocationKind::AvrPcrel12,
                    adesh_object::RelocationKind::Avr_Lo8 => RelocationKind::AvrLo8,
                    adesh_object::RelocationKind::Avr_Hi8 => RelocationKind::AvrHi8,
                    adesh_object::RelocationKind::Avr_Addr16 => RelocationKind::AvrAddr16,
                    adesh_object::RelocationKind::Dsp56k_Abs16 => RelocationKind::Dsp56kAbs16,
                    adesh_object::RelocationKind::Dsp56k_Abs24 => RelocationKind::Dsp56kAbs24,
                    adesh_object::RelocationKind::PltRelative32 => RelocationKind::PltRelative32,
                    adesh_object::RelocationKind::GotRelative32 => RelocationKind::GotRelative32,
                    adesh_object::RelocationKind::TlsGd => RelocationKind::TlsGeneralDynamic,
                    adesh_object::RelocationKind::TlsLd => RelocationKind::TlsGeneralDynamic,
                    adesh_object::RelocationKind::TlsIe => RelocationKind::TlsInitialExec,
                    adesh_object::RelocationKind::TlsLe => RelocationKind::TlsLocalExec,
                    adesh_object::RelocationKind::ImageRelative32 => {
                        RelocationKind::ImageRelative32
                    }
                    // x86_64 arch-specific
                    adesh_object::RelocationKind::X86_64_GotPcrel => RelocationKind::GotRelative32,
                    adesh_object::RelocationKind::X86_64_Plt32 => RelocationKind::PltRelative32,
                    adesh_object::RelocationKind::X86_64_RexGotPcrelX => {
                        RelocationKind::GotRelative32
                    }
                    adesh_object::RelocationKind::X86_64_TlvDescriptorRel32 => {
                        RelocationKind::X86_64TlvDescriptorRel32
                    }
                    // AArch64 arch-specific
                    adesh_object::RelocationKind::AArch64_Call26 => RelocationKind::AArch64Call26,
                    adesh_object::RelocationKind::AArch64_AdrPage21 => RelocationKind::AArch64Adrp,
                    adesh_object::RelocationKind::AArch64_AddAbsLo12 => {
                        RelocationKind::AArch64AddLo12
                    }
                    adesh_object::RelocationKind::AArch64_LdSt64Lo12 => {
                        RelocationKind::AArch64LdSt64Lo12
                    }
                    adesh_object::RelocationKind::AArch64_TlvDescriptorLo12 => {
                        RelocationKind::AArch64TlvDescriptorLo12
                    }
                    // RISC-V arch-specific
                    adesh_object::RelocationKind::RiscV_Call => RelocationKind::RiscvCall,
                    adesh_object::RelocationKind::RiscV_PcrelHi20 => RelocationKind::RiscvPcrelHi20,
                    adesh_object::RelocationKind::RiscV_PcrelLo12I => {
                        RelocationKind::RiscvPcrelLo12I
                    }
                    adesh_object::RelocationKind::RiscV_PcrelLo12S => {
                        RelocationKind::RiscvPcrelLo12S
                    }
                    adesh_object::RelocationKind::RiscV_GotHi20 => RelocationKind::RiscvGotHi20,
                    adesh_object::RelocationKind::RiscV_TlsGotHi20 => {
                        RelocationKind::RiscvTlsGotHi20
                    }
                    adesh_object::RelocationKind::RiscV_TlsGdHi20 => RelocationKind::RiscvTlsGdHi20,
                    adesh_object::RelocationKind::RiscV_RvcBranch => RelocationKind::RiscvRvcBranch,
                    adesh_object::RelocationKind::RiscV_RvcJump => RelocationKind::RiscvRvcJump,
                    // WebAssembly arch-specific
                    adesh_object::RelocationKind::WasmFunctionIndex => {
                        RelocationKind::WasmFunctionIndex
                    }
                    adesh_object::RelocationKind::WasmTableIndex => {
                        RelocationKind::WasmTableIndexSleb
                    }
                    adesh_object::RelocationKind::WasmGlobalIndex => {
                        RelocationKind::WasmGlobalIndex
                    }
                    adesh_object::RelocationKind::WasmTypeIndex => RelocationKind::WasmTypeIndex,
                    adesh_object::RelocationKind::WasmMemoryAddress => {
                        RelocationKind::WasmMemoryOffset32
                    }
                    // Custom / unknown: best-effort absolute
                    adesh_object::RelocationKind::Custom(_v) => RelocationKind::Absolute64,
                };
                relocations.push(Relocation::new(r.offset, r.symbol_name, r_kind, r.addend));
            }

            let section = Section {
                name: sec.name,
                kind,
                flags: sec.flags,
                alignment: sec.alignment,
                virtual_address: 0,
                file_offset: 0,
                size: sec.data.len() as u64,
                data: sec.data,
                relocations,
                comdat_group: sec.comdat_group,
                file_index: Some(file_index),
                is_live: true,
                is_folded: false,
                folded_into: None,
            };
            obj.add_section(section);
        }

        let exports: crate::names::HashSet<_> =
            native_adob.exports.iter().map(String::as_str).collect();
        obj.symbols.reserve(native_adob.symbols.len());
        for sym in native_adob.symbols {
            let binding = match sym.binding {
                adesh_object::SymbolBinding::Local => SymbolBinding::Local,
                adesh_object::SymbolBinding::Global => SymbolBinding::Global,
                _ => SymbolBinding::Weak,
            };

            let visibility = match sym.visibility {
                adesh_object::SymbolVisibility::Default => SymbolVisibility::Default,
                adesh_object::SymbolVisibility::Hidden => SymbolVisibility::Hidden,
                adesh_object::SymbolVisibility::Protected => SymbolVisibility::Protected,
                _ => SymbolVisibility::Internal,
            };

            let sym_type = match sym.kind {
                adesh_object::SymbolKind::Function => SymbolType::Function,
                adesh_object::SymbolKind::Object => SymbolType::Object,
                adesh_object::SymbolKind::TLS => SymbolType::Tls,
                _ => SymbolType::Unknown,
            };

            let is_exported =
                sym.kind == adesh_object::SymbolKind::Export || exports.contains(sym.name.as_str());
            let symbol = Symbol {
                name: sym.name,
                binding,
                visibility,
                sym_type,
                section_index: sym.section_index.map(|i| i as usize),
                value: sym.value,
                size: sym.size,
                is_defined: sym.is_defined,
                is_imported: sym.kind == adesh_object::SymbolKind::Import,
                is_exported,
                file_index: Some(file_index),
                alias_of: sym.alias_target,
                comdat_group: None,
                version: sym.version,
            };
            obj.add_symbol(symbol);
        }

        obj.validate()?;
        Ok(obj)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::Target;

    #[test]
    fn test_adob_v2_encode_decode_roundtrip() {
        let target = Target::host();
        let mut obj = ObjectFile::new("test.adob".into(), target.clone(), 0);

        let mut sec = Section::new_code(".text", vec![0x90, 0x90, 0x90, 0xc3], 1);
        sec.relocations
            .push(Relocation::new(0, "foo", RelocationKind::PcRelative32, -4));
        obj.add_section(sec);

        let sym = Symbol::new_defined(
            "main",
            SymbolBinding::Global,
            SymbolType::Function,
            0,
            2,
            0,
            0,
        );
        obj.add_symbol(sym);

        let encoded = AdobV2::encode(&obj).unwrap();
        let decoded = AdobV2::decode(&encoded, Path::new("test.adob"), &target, 0).unwrap();

        assert_eq!(decoded.sections.len(), 1);
        assert_eq!(decoded.sections[0].name, ".text");
        assert_eq!(decoded.symbols.len(), 1);
        assert_eq!(decoded.symbols[0].name, "main");
    }

    /// `adeshlink strip` re-encodes an ADOB object through this codec while
    /// keeping its relocations, so a kind the table does not know used to become
    /// id 0 (`Absolute64`) — an 8-byte absolute fixup in place of a 4-byte
    /// PC-relative one. The object still linked; it just relocated wrong.
    #[test]
    fn riscv_relocation_kinds_survive_an_encode_decode_roundtrip() {
        let target = Target::from_triple("riscv64gc-unknown-linux-gnu").unwrap();
        let mut obj = ObjectFile::new("rv.adob".into(), target.clone(), 0);

        // auipc t0, %pcrel_hi(__str_0); addi t0, t0, %pcrel_lo(__str_0); three nop
        // words so the S-form relocation at +8 and the 8-byte AUIPC+JALR call
        // pair at +12 stay in bounds.
        let mut sec = Section::new_code(
            ".text",
            vec![
                0x97, 0x02, 0x00, 0x00, 0x93, 0x82, 0x02, 0x00, 0x13, 0x00, 0x00, 0x00, 0x13, 0x00,
                0x00, 0x00, 0x13, 0x00, 0x00, 0x00,
            ],
            4,
        );
        let expected = [
            (0u64, RelocationKind::RiscvPcrelHi20, 0i64),
            (4, RelocationKind::RiscvPcrelLo12I, 4),
            (8, RelocationKind::RiscvPcrelLo12S, -8),
            (12, RelocationKind::RiscvCall, 0),
        ];
        for (offset, kind, addend) in expected {
            sec.relocations
                .push(Relocation::new(offset, "__str_0", kind, addend));
        }
        obj.add_section(sec);

        let encoded = AdobV2::encode(&obj).unwrap();
        let decoded = AdobV2::decode(&encoded, Path::new("rv.adob"), &target, 0).unwrap();

        let relocs = &decoded.sections[0].relocations;
        assert_eq!(relocs.len(), expected.len());
        for (reloc, (offset, kind, addend)) in relocs.iter().zip(expected) {
            assert_eq!(reloc.offset, offset);
            assert_eq!(reloc.symbol_name, "__str_0");
            assert_eq!(
                reloc.kind,
                kind,
                "a {} relocation came back as {} — the v3 kind table downgraded it",
                kind.name(),
                reloc.kind.name()
            );
            assert_eq!(
                reloc.addend, addend,
                "the LO12 +4 compensation must survive"
            );
            let expected_width = if kind == RelocationKind::RiscvCall {
                8
            } else {
                4
            };
            assert_eq!(reloc.kind.size_in_bytes(), expected_width);
        }
    }

    #[test]
    fn a_relocation_kind_with_no_v3_id_is_refused_instead_of_downgraded() {
        let target = Target::host();
        let mut obj = ObjectFile::new("rv.adob".into(), target, 0);
        let mut sec = Section::new_code(".text", vec![0x13, 0x00, 0x00, 0x00], 4);
        // RiscvJal has no id in the universal ADOB table either, so assigning one
        // here would be a persisted-format decision rather than a bug fix.
        sec.relocations
            .push(Relocation::new(0, "far", RelocationKind::RiscvJal, 0));
        obj.add_section(sec);

        let error = AdobV2::encode(&obj)
            .expect_err("a kind with no v3 id must not be silently written as ABS64");
        assert_eq!(error.code, ErrorCode::UnsupportedRelocation);
        let message = format!("{error}");
        assert!(
            message.contains("RISCV_JAL"),
            "the refusal must name the kind it cannot encode: {message}"
        );
    }

    #[test]
    fn an_unknown_v3_kind_id_is_refused_on_decode() {
        let target = Target::host();
        let mut obj = ObjectFile::new("rv.adob".into(), target.clone(), 0);
        let mut sec = Section::new_code(".text", vec![0x13, 0x00, 0x00, 0x00], 4);
        const MARKER: i64 = 0x1122_3344_5566_7788;
        sec.relocations
            .push(Relocation::new(0, "sym", RelocationKind::RiscvCall, MARKER));
        obj.add_section(sec);

        let mut encoded = AdobV2::encode(&obj).unwrap();
        // The kind id byte sits immediately before the 8-byte addend, so a
        // distinctive addend locates it without hardcoding a header size.
        let addend_at = encoded
            .windows(8)
            .position(|w| w == MARKER.to_le_bytes())
            .expect("the addend must appear in the encoded object");
        assert!(addend_at > 0);
        encoded[addend_at - 1] = 200;

        let error = AdobV2::decode(&encoded, Path::new("rv.adob"), &target, 0)
            .expect_err("an unknown kind id must not decode as ABS64");
        assert_eq!(error.code, ErrorCode::UnsupportedRelocation);
        let message = format!("{error}");
        assert!(
            message.contains("200"),
            "the refusal must name the offending kind id: {message}"
        );
    }
}
