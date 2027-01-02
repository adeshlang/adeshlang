//! Universal Object File reader with automatic format detection.

use crate::elf::reader::ElfReader;
use crate::error::{ErrorCode, LinkError, LinkResult};
use crate::macho::reader::MachOReader;
use crate::object::ObjectFile;
use crate::pe::reader::PeReader;
use crate::section::SectionKind;
use crate::target::Target;
use crate::wasm::sections::WasmReader;
use std::fs;
use std::path::Path;

pub struct ObjectReader;

impl ObjectReader {
    /// Read an object file from disk, auto-detecting the underlying format.
    pub fn read_from_file(
        path: &Path,
        default_target: &Target,
        file_index: usize,
    ) -> LinkResult<ObjectFile> {
        let bytes = fs::read(path).map_err(|e| {
            LinkError::new(
                ErrorCode::IoError,
                format!("failed to read object file `{}`: {}", path.display(), e),
            )
        })?;

        Self::read_from_memory(&bytes, path, default_target, file_index)
    }

    /// Read an object file from an in-memory byte slice.
    pub fn read_from_memory(
        bytes: &[u8],
        path: &Path,
        default_target: &Target,
        file_index: usize,
    ) -> LinkResult<ObjectFile> {
        let object = Self::read_format(bytes, path, default_target, file_index)?;
        Self::check_layout(&object)?;
        Ok(object)
    }

    /// Validate the original layout even when debug fields are discarded.
    pub(crate) fn read_stripped_elf(bytes: &[u8], path: &Path) -> LinkResult<ObjectFile> {
        use crate::debug::DebugProcessor;
        let mut object = ElfReader::read_impl(bytes, path, 0, true)?;
        Self::check_layout(&object)?;
        DebugProcessor::strip_debug_sections(std::slice::from_mut(&mut object), false, true);
        if object.sections.iter().any(DebugProcessor::is_debug_section) {
            // A retained section references debug data. Restore every
            // relocation, including those within the debug data itself.
            return ElfReader::read(bytes, path, 0);
        }
        Ok(object)
    }

    /// Reject numbers that no real program has, so that the layout can add
    /// sizes and addresses without overflow and the output stays small.
    fn check_layout(object: &ObjectFile) -> LinkResult<()> {
        const MAX_ALIGNMENT: u64 = 1 << 26;
        // Zeros that the output holds after the data of a section.
        const MAX_PADDING: u64 = 1 << 26;
        const MAX_SIZE: u64 = 1 << 40;
        let refuse = |what: String| {
            let file = object.path.display();
            Err(LinkError::new(
                ErrorCode::InvalidObject,
                format!("{what} in `{file}`"),
            ))
        };
        for section in &object.sections {
            let (name, align) = (&section.name, section.alignment);
            // Zero means no requirement.
            if align > MAX_ALIGNMENT || (align != 0 && !align.is_power_of_two()) {
                return refuse(format!("section `{name}` has invalid alignment {align}"));
            }
            let is_zeros = matches!(section.kind, SectionKind::Bss | SectionKind::TBss);
            let padding = section.size.saturating_sub(section.data.len() as u64);
            if section.size > MAX_SIZE || (!is_zeros && padding > MAX_PADDING) {
                let size = section.size;
                return refuse(format!("section `{name}` has invalid size {size}"));
            }
        }
        for symbol in &object.symbols {
            let (name, value) = (&symbol.name, symbol.value);
            if symbol.size > MAX_SIZE {
                let size = symbol.size;
                return refuse(format!("symbol `{name}` has invalid size {size}"));
            }
            if symbol.section_index.is_some() && value > MAX_SIZE {
                return refuse(format!("symbol `{name}` has invalid offset {value}"));
            }
            let is_common = symbol.sym_type == crate::symbol::SymbolType::Common;
            if is_common && value > MAX_ALIGNMENT {
                return refuse(format!("symbol `{name}` has invalid alignment {value}"));
            }
        }
        Ok(())
    }

    fn read_format(
        bytes: &[u8],
        path: &Path,
        default_target: &Target,
        file_index: usize,
    ) -> LinkResult<ObjectFile> {
        if bytes.len() < 4 {
            return Err(LinkError::new(
                ErrorCode::InvalidObject,
                format!(
                    "object file `{}` is truncated ({} bytes)",
                    path.display(),
                    bytes.len()
                ),
            ));
        }

        let magic = &bytes[0..4];

        // 1. ELF format: \x7fELF
        if magic == b"\x7fELF" {
            return ElfReader::read(bytes, path, file_index);
        }

        // 2. WebAssembly format: \0asm
        if magic == b"\0asm" {
            return WasmReader::read(bytes, path, file_index);
        }

        // 3. Mach-O 64-bit format: 0xFEEDFACF or reversed endian 0xCFFAEDFE
        if magic == b"\xfe\xed\xfa\xcf" || magic == b"\xcf\xfa\xed\xfe" {
            return MachOReader::read(bytes, path, file_index);
        }

        // 4. PE/COFF: MS-DOS "MZ" or COFF headers (x86_64: 0x8664, ARM64: 0xAA64, i386: 0x014c)
        if &bytes[0..2] == b"MZ"
            || (bytes[0] == 0x64 && bytes[1] == 0x86)
            || (bytes[0] == 0x64 && bytes[1] == 0xAA)
            || (bytes[0] == 0x4c && bytes[1] == 0x01)
        {
            return PeReader::read(bytes, path, file_index);
        }

        // 5. Adesh Native Object format: ADOB (Universal vs v2 vs v1)
        if magic == b"ADOB" {
            // ADOB v3 (the linker's own format with explicit section sizes
            // and distinct TLS section kinds) is identified by its version
            // bytes before the universal/native readers are consulted: they
            // would misparse the extra size field as section data.
            if bytes.len() >= 6
                && u16::from_le_bytes([bytes[4], bytes[5]]) == crate::object::ADOB_VERSION_3
            {
                return crate::object::AdobV2::decode(bytes, path, default_target, file_index);
            }
            if let Ok(obj) =
                crate::object::AdobV2::decode_universal(bytes, path, default_target, file_index)
            {
                return Ok(obj);
            }
            if bytes.len() >= 6
                && u16::from_le_bytes([bytes[4], bytes[5]]) == crate::object::ADOB_VERSION_2
            {
                return crate::object::AdobV2::decode(bytes, path, default_target, file_index);
            }
            return Self::read_adesh_native(bytes, path, default_target, file_index);
        }

        Err(LinkError::new(
            ErrorCode::InvalidObject,
            format!(
                "unrecognized object file format for `{}` (magic: {:02x?})",
                path.display(),
                magic
            ),
        )
        .with_suggestion(
            "Ensure the file is a valid ELF, PE/COFF, Mach-O, WASM, or Adesh object file.",
        ))
    }

    /// Read Adesh native portable object file format.
    fn read_adesh_native(
        bytes: &[u8],
        path: &Path,
        default_target: &Target,
        file_index: usize,
    ) -> LinkResult<ObjectFile> {
        let mut reader = crate::object::BinaryReader::new(bytes);
        let magic = reader.read_bytes(4)?;
        if magic != b"ADOB" {
            return Err(LinkError::new(
                ErrorCode::InvalidObject,
                "invalid ADOB magic",
            ));
        }

        let mut obj = ObjectFile::new(path.to_path_buf(), default_target.clone(), file_index);

        let sec_count = reader.read_u32_le()? as usize;
        let sym_count = reader.read_u32_le()? as usize;

        for _ in 0..sec_count {
            let name_len = reader.read_u32_le()? as usize;
            let name = reader.read_string(name_len)?;

            let kind_id = reader.read_u8()?;
            let flags = reader.read_u32_le()?;
            let align = reader.read_u64_le()?;
            let data_len = reader.read_u64_le()? as usize;
            let reloc_count = reader.read_u32_le()? as usize;

            let data = reader.read_bytes(data_len)?.to_vec();

            let kind = match kind_id {
                0 => crate::section::SectionKind::Text,
                1 => crate::section::SectionKind::Rodata,
                2 => crate::section::SectionKind::Data,
                3 => crate::section::SectionKind::Bss,
                4 => crate::section::SectionKind::AdeshMeta,
                _ => crate::section::SectionKind::Custom,
            };

            let mut sec = crate::section::Section {
                name,
                kind,
                flags,
                alignment: align,
                virtual_address: 0,
                file_offset: 0,
                size: data_len as u64,
                data,
                relocations: Vec::new(),
                comdat_group: None,
                file_index: Some(file_index),
                is_live: true,
                is_folded: false,
                folded_into: None,
            };

            for _ in 0..reloc_count {
                let r_off = reader.read_u64_le()?;
                let r_kind_id = reader.read_u8()?;
                let r_addend = reader.read_i64_le()?;
                let sym_len = reader.read_u32_le()? as usize;
                let sym_name = reader.read_string(sym_len)?;

                let r_kind = match r_kind_id {
                    0 => crate::relocation::RelocationKind::Absolute64,
                    1 => crate::relocation::RelocationKind::Absolute32,
                    2 => crate::relocation::RelocationKind::PcRelative32,
                    3 => crate::relocation::RelocationKind::PcRelative64,
                    4 => crate::relocation::RelocationKind::PltRelative32,
                    5 => crate::relocation::RelocationKind::GotRelative32,
                    _ => crate::relocation::RelocationKind::Absolute64,
                };

                sec.relocations.push(crate::relocation::Relocation::new(
                    r_off, sym_name, r_kind, r_addend,
                ));
            }

            obj.add_section(sec);
        }

        for _ in 0..sym_count {
            let name_len = reader.read_u32_le()? as usize;
            let name = reader.read_string(name_len)?;

            let binding_id = reader.read_u8()?;
            let type_id = reader.read_u8()?;
            let is_def = reader.read_u8()? != 0;
            let sec_idx = reader.read_u32_le()?;
            let val = reader.read_u64_le()?;
            let sz = reader.read_u64_le()?;

            let binding = match binding_id {
                0 => crate::symbol::SymbolBinding::Local,
                1 => crate::symbol::SymbolBinding::Global,
                _ => crate::symbol::SymbolBinding::Weak,
            };

            let sym_type = match type_id {
                0 => crate::symbol::SymbolType::Function,
                1 => crate::symbol::SymbolType::Object,
                2 => crate::symbol::SymbolType::Tls,
                _ => crate::symbol::SymbolType::Unknown,
            };

            let sym = crate::symbol::Symbol {
                name,
                binding,
                visibility: crate::symbol::SymbolVisibility::Default,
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

        if let Some(meta_sec) = obj.find_section(".adesh.meta")
            && let Ok(meta) = crate::metadata::AdeshMetadata::decode(&meta_sec.data)
        {
            obj.metadata = Some(meta);
        }

        obj.validate()?;
        Ok(obj)
    }
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod tests {
    use super::*;

    #[test]
    fn stripped_elf_validates_fields_and_restores_referenced_debug_data() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("input.s");
        let path = dir.path().join("input.o");
        let read = |data: &str, debug: &str| {
            fs::write(
                &source,
                format!(".text\nentry: ret\n.data\n{data}\n.section .debug_info,\"\"\n{debug}\n"),
            )
            .unwrap();
            assert!(
                std::process::Command::new("cc")
                    .arg("-c")
                    .arg(&source)
                    .arg("-o")
                    .arg(&path)
                    .status()
                    .unwrap()
                    .success()
            );
            ObjectReader::read_stripped_elf(&fs::read(&path).unwrap(), &path)
        };
        let stripped = read(".quad entry", ".quad entry").unwrap();
        assert!(stripped.find_section(".debug_info").is_none());
        let retained = read(".quad .debug_info", ".quad entry").unwrap();
        assert_eq!(
            retained
                .find_section(".debug_info")
                .unwrap()
                .relocations
                .len(),
            1
        );
        let bad = read(".quad entry", ".quad 0\n.reloc ., R_X86_64_64, entry").unwrap_err();
        assert!(bad.to_string().contains("exceeds section size"));
    }
}
