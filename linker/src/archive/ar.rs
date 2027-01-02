//! UNIX `.ar` static archive parser and member extraction.

use super::source::{MemberData, Source};
use crate::error::{ErrorCode, LinkError, LinkResult};
use crate::names::HashMap;
use std::path::{Path, PathBuf};

pub const AR_MAGIC: [u8; 8] = *b"!<arch>\n";

/// An entry in a static archive (`.a` / `.lib`).
#[derive(Debug, Clone)]
pub struct ArchiveMember<D = Vec<u8>> {
    pub name: String,
    pub size: usize,
    pub data: D,
    pub obj: Option<crate::object::ObjectFile>,
}

/// Static Archive reader.
#[derive(Debug, Clone, Default)]
pub struct Archive<D = Vec<u8>> {
    pub path: PathBuf,
    pub members: Vec<ArchiveMember<D>>,
    pub symbol_index: HashMap<String, Vec<usize>>, // symbol_name -> defining member indices
}

impl Archive {
    pub fn parse(bytes: &[u8], path: &Path) -> LinkResult<Self> {
        Self::parse_with_target(bytes, path, &crate::target::Target::host())
    }

    pub fn parse_with_target(
        bytes: &[u8],
        path: &Path,
        target: &crate::target::Target,
    ) -> LinkResult<Self> {
        Self::parse_members(Source::Bytes(bytes), path, target, |start, len| {
            bytes[start..start + len].to_vec()
        })
    }

    /// Keep the public owned representation for archive editing. During linking
    /// members can instead borrow slices of the already loaded input file.
    pub(crate) fn parse_members<D: MemberData + Sync>(
        source: Source<'_>,
        path: &Path,
        target: &crate::target::Target,
        store: impl Fn(usize, usize) -> D,
    ) -> LinkResult<Archive<D>> {
        let length = source.len();
        if length < 8 || source.read(0, 8)?.as_ref() != AR_MAGIC {
            return Err(LinkError::new(
                ErrorCode::InvalidArchive,
                format!(
                    "file `{}` is not a valid static archive (missing AR magic)",
                    path.display()
                ),
            ));
        }

        let mut offset = 8;
        let mut members = Vec::new();
        let mut string_table: std::borrow::Cow<'_, [u8]> = std::borrow::Cow::default();
        let mut symbol_index = HashMap::default();
        let mut member_header_offsets = Vec::new();
        let mut archive_symbol_tables = Vec::new();

        while length - offset >= 60 {
            let header_offset = offset;
            let header = source.read(offset, 60)?;
            let name_raw = std::str::from_utf8(&header[0..16]).unwrap_or("").trim_end();
            let size = std::str::from_utf8(&header[48..58]).ok();
            let size = size.and_then(|size| size.trim().parse::<usize>().ok());
            let size = size.ok_or_else(|| {
                LinkError::new(
                    ErrorCode::InvalidArchive,
                    format!(
                        "archive member `{name_raw}` in `{}` has no valid size",
                        path.display()
                    ),
                )
            })?;

            offset += 60;
            if size > length - offset {
                return Err(LinkError::new(
                    ErrorCode::InvalidArchive,
                    format!(
                        "archive member `{}` in `{}` is truncated",
                        name_raw,
                        path.display()
                    ),
                ));
            }

            let mut start = offset;
            offset += size;
            if (size & 1) != 0 && offset < length {
                offset += 1; // 2-byte alignment padding
            }

            let mut member_size = size;
            let name = if name_raw.starts_with('/') && !string_table.is_empty() {
                // GNU extended filename: /123
                if let Ok(st_off) = name_raw[1..].parse::<usize>() {
                    if st_off < string_table.len() {
                        let end = string_table[st_off..]
                            .iter()
                            .position(|&b| b == b'/' || b == 0 || b == b'\n')
                            .map(|p| st_off + p)
                            .unwrap_or(string_table.len());
                        String::from_utf8_lossy(&string_table[st_off..end]).to_string()
                    } else {
                        name_raw.to_string()
                    }
                } else {
                    name_raw.to_string()
                }
            } else if let Some(len_str) = name_raw.strip_prefix("#1/") {
                // BSD extended filename: #1/len
                if let Ok(len) = len_str.parse::<usize>() {
                    if len <= size {
                        let parsed_name = String::from_utf8_lossy(&source.read(start, len)?)
                            .trim_matches('\0')
                            .trim()
                            .to_string();
                        start += len;
                        member_size = member_size.saturating_sub(len);
                        parsed_name
                    } else {
                        name_raw.to_string()
                    }
                } else {
                    name_raw.to_string()
                }
            } else {
                name_raw.trim_end_matches('/').to_string()
            };

            if name_raw == "//" {
                // GNU string table
                string_table = source.read(start, member_size)?;
            } else if name == "/"
                || name == "/SYM64/"
                || name_raw == "/"
                || name_raw == "/SYM64/"
                || name == "__.SYMDEF"
                || name == "__.SYMDEF SORTED"
                || name.starts_with("__.SYMDEF")
                || name_raw == "__.SYMDEF"
                || name_raw == "__.SYMDEF SORTED"
                || name_raw.starts_with("/ ")
            {
                // Keep archive linker indexes for a cheap symbol scan. The
                // member payloads are decoded only if the resolver extracts
                // them, rather than eagerly parsing every object at startup.
                archive_symbol_tables.push((name, source.read(start, member_size)?));
            } else {
                if !is_coff_import_object(&source.read(start, member_size.min(4))?) {
                    member_header_offsets.push((header_offset as u64, members.len()));
                }
                members.push(ArchiveMember {
                    name,
                    size: member_size,
                    data: store(start, member_size),
                    obj: None,
                });
            }
        }

        let offset_to_member: HashMap<u64, usize> = member_header_offsets.into_iter().collect();
        let mut has_usable_index = false;
        for (table_name, table_data) in &archive_symbol_tables {
            has_usable_index |= parse_archive_symbol_index(
                table_name,
                table_data,
                &offset_to_member,
                &mut symbol_index,
            );
        }

        // Archives created without a linker index are uncommon but valid.
        // Preserve support by scanning those members as a fallback; normal
        // GNU/COFF archives remain lazy and parse only selected members.
        if !has_usable_index {
            let read = crate::parallel::map(&members, |m| -> LinkResult<_> {
                // Unrecognized objects may be skipped in an unindexed archive,
                // but an I/O failure must never look like an absent definition.
                let bytes = m.data.bytes()?;
                Ok(crate::object::reader::ObjectReader::read_from_memory(
                    &bytes,
                    std::path::Path::new(&m.name),
                    target,
                    0,
                )
                .ok())
            });
            for ((m_idx, m), obj) in members.iter_mut().enumerate().zip(read) {
                if let Some(obj) = obj? {
                    for sym in &obj.symbols {
                        if sym.is_defined && !sym.is_local() {
                            let candidates: &mut Vec<usize> =
                                symbol_index.entry(sym.name.clone()).or_default();
                            if candidates.last() != Some(&m_idx) {
                                candidates.push(m_idx);
                            }
                        }
                    }
                    m.obj = Some(obj);
                }
            }
        }

        Ok(Archive {
            path: path.to_path_buf(),
            members,
            symbol_index,
        })
    }

    /// Create an empty static archive.
    pub fn new() -> Self {
        Self {
            path: PathBuf::new(),
            members: Vec::new(),
            symbol_index: HashMap::default(),
        }
    }

    /// Add a member object or file to the archive.
    pub fn add_file(&mut self, name: impl Into<String>, data: Vec<u8>) {
        let name = name.into();
        let size = data.len();
        self.members.push(ArchiveMember {
            name,
            size,
            data,
            obj: None,
        });
    }

    /// Encode the archive into standard GNU AR format bytes using the host target.
    pub fn encode_gnu(&self) -> Vec<u8> {
        self.encode_gnu_with_target(&crate::target::Target::host())
    }

    /// Encode the archive into standard GNU AR format bytes for a specific target.
    pub fn encode_gnu_with_target(&self, target: &crate::target::Target) -> Vec<u8> {
        let mut symbols: Vec<(String, usize)> = Vec::new();
        for (m_idx, m) in self.members.iter().enumerate() {
            let mut add_syms = |obj: &crate::object::ObjectFile| {
                for sym in &obj.symbols {
                    if sym.is_defined && !sym.is_local() && !sym.name.is_empty() {
                        symbols.push((sym.name.clone(), m_idx));
                    }
                }
            };
            if let Some(ref obj) = m.obj {
                add_syms(obj);
            } else if let Ok(obj) = crate::object::reader::ObjectReader::read_from_memory(
                &m.data,
                Path::new(&m.name),
                target,
                0,
            ) {
                add_syms(&obj);
            }
        }

        // Build string table for filenames > 15 characters
        let mut string_table = Vec::new();
        let mut long_names: Vec<(usize, usize)> = Vec::new(); // member_idx -> str_offset

        for (idx, m) in self.members.iter().enumerate() {
            if m.name.len() > 15 {
                let off = string_table.len();
                string_table.extend_from_slice(m.name.as_bytes());
                string_table.push(b'/');
                string_table.push(b'\n');
                long_names.push((idx, off));
            }
        }

        let mut current_file_offset = 8u64; // AR_MAGIC (8 bytes)

        // If symbols are present, calculate `/` member size
        let sym_index_payload_size = if !symbols.is_empty() {
            let count = symbols.len();
            let str_pool_len: usize = symbols.iter().map(|(s, _)| s.len() + 1).sum();
            let body_len = 4 + count * 4 + str_pool_len;
            Some((
                body_len,
                if (body_len & 1) != 0 {
                    body_len + 1
                } else {
                    body_len
                },
            ))
        } else {
            None
        };

        if let Some((_, total_sym_sec_len)) = sym_index_payload_size {
            current_file_offset += 60 + (total_sym_sec_len as u64);
        }

        // If string table is present, calculate `//` member size
        if !string_table.is_empty() {
            let st_len = string_table.len();
            let padded_st_len = if (st_len & 1) != 0 {
                st_len + 1
            } else {
                st_len
            };
            current_file_offset += 60 + (padded_st_len as u64);
        }

        // Compute member offsets
        let mut member_offsets = Vec::with_capacity(self.members.len());
        for m in &self.members {
            member_offsets.push(current_file_offset);
            let data_len = m.data.len();
            let padded_len = if (data_len & 1) != 0 {
                data_len + 1
            } else {
                data_len
            };
            current_file_offset += 60 + (padded_len as u64);
        }

        let mut out = Vec::new();
        out.extend_from_slice(&AR_MAGIC);

        // 1. Emit GNU `/` symbol index member if symbols present
        if let Some((body_len, _)) = sym_index_payload_size {
            let mut hdr = [b' '; 60];
            hdr[0..1].copy_from_slice(b"/");
            hdr[16..17].copy_from_slice(b"0");
            hdr[28..29].copy_from_slice(b"0");
            hdr[34..35].copy_from_slice(b"0");
            hdr[40..46].copy_from_slice(b"100644");
            let size_str = format!("{}", body_len);
            hdr[48..48 + size_str.len().min(10)].copy_from_slice(size_str.as_bytes());
            hdr[58..60].copy_from_slice(b"`\n");

            out.extend_from_slice(&hdr);

            // Body:
            // u32 BE count
            out.extend_from_slice(&(symbols.len() as u32).to_be_bytes());
            // u32 BE offsets
            for (_, m_idx) in &symbols {
                let off = member_offsets[*m_idx] as u32;
                out.extend_from_slice(&off.to_be_bytes());
            }
            // String pool: null-terminated strings
            for (name, _) in &symbols {
                out.extend_from_slice(name.as_bytes());
                out.push(0);
            }
            if (body_len & 1) != 0 {
                out.push(b'\n'); // 2-byte alignment padding
            }
        }

        // 2. Emit GNU string table member `//` if long names present
        if !string_table.is_empty() {
            let mut hdr = [b' '; 60];
            hdr[0..2].copy_from_slice(b"//");
            let size_str = format!("{}", string_table.len());
            hdr[48..48 + size_str.len().min(10)].copy_from_slice(size_str.as_bytes());
            hdr[58..60].copy_from_slice(b"`\n");

            out.extend_from_slice(&hdr);
            out.extend_from_slice(&string_table);
            if (string_table.len() & 1) != 0 {
                out.push(b'\n');
            }
        }

        // 3. Emit each member
        for (idx, m) in self.members.iter().enumerate() {
            let mut hdr = [b' '; 60];
            if m.name.len() > 15 {
                if let Some(&(_, off)) = long_names.iter().find(|(i, _)| *i == idx) {
                    let id = format!("/{}", off);
                    hdr[0..id.len().min(16)].copy_from_slice(id.as_bytes());
                } else {
                    // `m.name.len() > 15` here, but 15 is a byte index: slicing
                    // must land on a char boundary or it panics for a
                    // multi-byte filename.
                    let mut cut = 15.min(m.name.len());
                    while cut > 0 && !m.name.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    let truncated = format!("{}/", &m.name[..cut]);
                    hdr[0..truncated.len().min(16)].copy_from_slice(truncated.as_bytes());
                }
            } else {
                let id = format!("{}/", m.name);
                hdr[0..id.len().min(16)].copy_from_slice(id.as_bytes());
            }

            // Timestamp (0 for deterministic builds)
            hdr[16..17].copy_from_slice(b"0");
            // Owner / Group
            hdr[28..29].copy_from_slice(b"0");
            hdr[34..35].copy_from_slice(b"0");
            // Mode: 644 octal
            hdr[40..46].copy_from_slice(b"100644");
            // Size
            let size_str = format!("{}", m.data.len());
            hdr[48..48 + size_str.len().min(10)].copy_from_slice(size_str.as_bytes());
            // Magic trailer
            hdr[58..60].copy_from_slice(b"`\n");

            out.extend_from_slice(&hdr);
            out.extend_from_slice(&m.data);
            if (m.data.len() & 1) != 0 {
                out.push(b'\n'); // 2-byte alignment padding
            }
        }

        out
    }
}

fn is_coff_import_object(data: &[u8]) -> bool {
    data.len() >= 4 && data[..2] == [0, 0] && data[2..4] == [0xff, 0xff]
}

/// Add symbol names from a GNU/BSD-style first linker member or a COFF
/// second-linker-member table. Returns true when the table structure was
/// valid, including a valid empty index.
fn parse_archive_symbol_index(
    table_name: &str,
    data: &[u8],
    offset_to_member: &HashMap<u64, usize>,
    symbols: &mut HashMap<String, Vec<usize>>,
) -> bool {
    fn read_u32_be(data: &[u8], offset: usize) -> Option<u32> {
        Some(u32::from_be_bytes(
            data.get(offset..offset + 4)?.try_into().ok()?,
        ))
    }
    fn read_u32_le(data: &[u8], offset: usize) -> Option<u32> {
        Some(u32::from_le_bytes(
            data.get(offset..offset + 4)?.try_into().ok()?,
        ))
    }
    fn read_u64_le(data: &[u8], offset: usize) -> Option<u64> {
        Some(u64::from_le_bytes(
            data.get(offset..offset + 8)?.try_into().ok()?,
        ))
    }
    fn read_u64_be(data: &[u8], offset: usize) -> Option<u64> {
        Some(u64::from_be_bytes(
            data.get(offset..offset + 8)?.try_into().ok()?,
        ))
    }
    fn add_name(
        name: &[u8],
        member_offset: u64,
        offset_to_member: &HashMap<u64, usize>,
        symbols: &mut HashMap<String, Vec<usize>>,
    ) {
        let Some(&member_idx) = offset_to_member.get(&member_offset) else {
            return;
        };
        let raw_name = String::from_utf8_lossy(name);
        if raw_name.is_empty() {
            return;
        }
        // Nobody looks for the mangled name of Rust or C++ without its `_`, and
        // a runtime library has little else.
        let stripped = raw_name
            .strip_prefix('_')
            .filter(|s| !s.is_empty() && !s.starts_with("ZN") && !s.starts_with("RN"));
        for name in std::iter::once(raw_name.as_ref()).chain(stripped) {
            let candidates = symbols.entry(name.to_string()).or_default();
            if candidates.last() != Some(&member_idx) {
                candidates.push(member_idx);
            }
        }
    }

    // BSD / macOS __.SYMDEF, __.SYMDEF SORTED, __.SYMDEF 64, __.SYMDEF 64 SORTED
    if table_name == "__.SYMDEF"
        || table_name == "__.SYMDEF SORTED"
        || table_name == "__.SYMDEF 64"
        || table_name == "__.SYMDEF 64 SORTED"
        || table_name == "__.SYMDEF_64"
        || table_name == "__.SYMDEF_64 SORTED"
        || table_name.starts_with("__.SYMDEF")
    {
        let is_64 = table_name.contains("64");
        if is_64 {
            if let Some(ran_size) = read_u64_le(data, 0).map(|v| v as usize) {
                let ran_count = ran_size / 16;
                let str_size_off = 8 + ran_size;
                if let Some(str_size) = read_u64_le(data, str_size_off).map(|v| v as usize) {
                    let str_start = str_size_off + 8;
                    if str_start + str_size <= data.len() {
                        let str_tab = &data[str_start..str_start + str_size];
                        for i in 0..ran_count {
                            let entry_off = 8 + i * 16;
                            if let (Some(strx), Some(member_off)) = (
                                read_u64_le(data, entry_off).map(|v| v as usize),
                                read_u64_le(data, entry_off + 8),
                            ) && strx < str_tab.len()
                            {
                                let end = str_tab[strx..]
                                    .iter()
                                    .position(|&b| b == 0)
                                    .map(|p| strx + p)
                                    .unwrap_or(str_tab.len());
                                add_name(
                                    &str_tab[strx..end],
                                    member_off,
                                    offset_to_member,
                                    symbols,
                                );
                            }
                        }
                        return true;
                    }
                }
            }
        } else if let Some(ran_size) = read_u32_le(data, 0).map(|v| v as usize) {
            let ran_count = ran_size / 8;
            let str_size_off = 4 + ran_size;
            if let Some(str_size) = read_u32_le(data, str_size_off).map(|v| v as usize) {
                let str_start = str_size_off + 4;
                if str_start + str_size <= data.len() {
                    let str_tab = &data[str_start..str_start + str_size];
                    for i in 0..ran_count {
                        let entry_off = 4 + i * 8;
                        if let (Some(strx), Some(member_off)) = (
                            read_u32_le(data, entry_off).map(|v| v as usize),
                            read_u32_le(data, entry_off + 4).map(u64::from),
                        ) && strx < str_tab.len()
                        {
                            let end = str_tab[strx..]
                                .iter()
                                .position(|&b| b == 0)
                                .map(|p| strx + p)
                                .unwrap_or(str_tab.len());
                            add_name(&str_tab[strx..end], member_off, offset_to_member, symbols);
                        }
                    }
                    return true;
                }
            }
        }
        return false;
    }

    if table_name == "/SYM64/" {
        let Some(count) = read_u64_be(data, 0).map(|v| v as usize) else {
            return false;
        };
        let Some(names_start) = count.checked_mul(8).and_then(|n| n.checked_add(8)) else {
            return false;
        };
        if names_start > data.len() {
            return false;
        }
        let mut names = names_start;
        for i in 0..count {
            let Some(member_offset) = read_u64_be(data, 8 + i * 8) else {
                return false;
            };
            let Some(end_rel) = data[names..].iter().position(|&b| b == 0) else {
                return false;
            };
            add_name(
                &data[names..names + end_rel],
                member_offset,
                offset_to_member,
                symbols,
            );
            names += end_rel + 1;
        }
        return true;
    }

    // GNU and COFF first linker members both use a big-endian symbol count,
    // offset array, then NUL-terminated names.
    if let Some(count) = read_u32_be(data, 0).map(|v| v as usize)
        && let Some(names_start) = count.checked_mul(4).and_then(|n| n.checked_add(4))
        && names_start <= data.len()
    {
        let mut names = names_start;
        let mut valid = true;
        symbols.reserve(count);
        for i in 0..count {
            let Some(member_offset) = read_u32_be(data, 4 + i * 4) else {
                valid = false;
                break;
            };
            let Some(end_rel) = data[names..].iter().position(|&b| b == 0) else {
                valid = false;
                break;
            };
            add_name(
                &data[names..names + end_rel],
                u64::from(member_offset),
                offset_to_member,
                symbols,
            );
            names += end_rel + 1;
        }
        if valid {
            return true;
        }
    }

    // MSVC's second linker member stores a member-offset array, then a symbol
    // count and 1-based u16 indices into that array, followed by symbol names.
    let Some(member_count) = read_u32_le(data, 0).map(|v| v as usize) else {
        return false;
    };
    let Some(symbol_count_at) = member_count.checked_mul(4).and_then(|n| n.checked_add(4)) else {
        return false;
    };
    let Some(symbol_count) = read_u32_le(data, symbol_count_at).map(|v| v as usize) else {
        return false;
    };
    let Some(names_start) = symbol_count
        .checked_mul(2)
        .and_then(|n| n.checked_add(symbol_count_at + 4))
    else {
        return false;
    };
    if names_start > data.len() {
        return false;
    }
    let mut names = names_start;
    for i in 0..symbol_count {
        let Some(member_ordinal) = data
            .get(symbol_count_at + 4 + i * 2..symbol_count_at + 6 + i * 2)
            .and_then(|b| <[u8; 2]>::try_from(b).ok())
            .map(u16::from_le_bytes)
        else {
            return false;
        };
        let Some(member_offset) = member_ordinal
            .checked_sub(1)
            .and_then(|idx| ((idx as usize) < member_count).then_some(idx as usize))
            .and_then(|idx| read_u32_le(data, 4 + idx * 4))
        else {
            return false;
        };
        let Some(end_rel) = data[names..].iter().position(|&b| b == 0) else {
            return false;
        };
        add_name(
            &data[names..names + end_rel],
            u64::from(member_offset),
            offset_to_member,
            symbols,
        );
        names += end_rel + 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::symbol::{Symbol, SymbolBinding, SymbolType};

    #[test]
    fn test_archive_gnu_symbol_index_roundtrip() {
        let mut ar = Archive::new();

        // Create dummy member 1 with symbols "foo" and "bar"
        let mut obj1 = crate::object::ObjectFile::new(
            PathBuf::from("obj1.o"),
            crate::target::Target::host(),
            0,
        );
        obj1.add_symbol(Symbol {
            name: "foo".to_string(),
            binding: SymbolBinding::Global,
            visibility: crate::symbol::SymbolVisibility::Default,
            sym_type: SymbolType::Function,
            section_index: Some(0),
            value: 0,
            size: 16,
            is_defined: true,
            is_imported: false,
            is_exported: false,
            file_index: Some(0),
            alias_of: None,
            comdat_group: None,
            version: None,
        });
        obj1.add_symbol(Symbol {
            name: "bar".to_string(),
            binding: SymbolBinding::Global,
            visibility: crate::symbol::SymbolVisibility::Default,
            sym_type: SymbolType::Function,
            section_index: Some(0),
            value: 16,
            size: 16,
            is_defined: true,
            is_imported: false,
            is_exported: false,
            file_index: Some(0),
            alias_of: None,
            comdat_group: None,
            version: None,
        });

        ar.members.push(ArchiveMember {
            name: "obj1.o".to_string(),
            size: 64,
            data: vec![0x90; 64],
            obj: Some(obj1),
        });

        // Create dummy member 2 with symbol "baz"
        let mut obj2 = crate::object::ObjectFile::new(
            PathBuf::from("long_member_name_for_gnu_table.o"),
            crate::target::Target::host(),
            1,
        );
        obj2.add_symbol(Symbol {
            name: "baz".to_string(),
            binding: SymbolBinding::Global,
            visibility: crate::symbol::SymbolVisibility::Default,
            sym_type: SymbolType::Function,
            section_index: Some(0),
            value: 0,
            size: 32,
            is_defined: true,
            is_imported: false,
            is_exported: false,
            file_index: Some(1),
            alias_of: None,
            comdat_group: None,
            version: None,
        });

        ar.members.push(ArchiveMember {
            name: "long_member_name_for_gnu_table.o".to_string(),
            size: 32,
            data: vec![0xc3; 32],
            obj: Some(obj2),
        });

        let encoded = ar.encode_gnu();
        assert!(encoded.starts_with(b"!<arch>\n"));

        // Parse back the generated bytes
        let parsed = Archive::parse(&encoded, Path::new("test.a")).expect("parse must succeed");
        assert_eq!(parsed.members.len(), 2);
        assert_eq!(parsed.members[0].name, "obj1.o");
        assert_eq!(parsed.members[1].name, "long_member_name_for_gnu_table.o");

        // Verify symbol index contains foo, bar -> member 0, baz -> member 1
        assert_eq!(parsed.symbol_index.get("foo"), Some(&vec![0]));
        assert_eq!(parsed.symbol_index.get("bar"), Some(&vec![0]));
        assert_eq!(parsed.symbol_index.get("baz"), Some(&vec![1]));
    }
}
