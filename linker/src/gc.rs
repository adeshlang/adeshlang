//! Section Garbage Collection (`--gc-sections`) using reachability graph analysis.

use crate::names::{HashMap, HashSet};
use crate::object::ObjectFile;
use std::cell::OnceCell;
use std::collections::VecDeque;

pub struct GarbageCollector;

/// Only remove imports with positive evidence of dead use and no live use.
/// Explicit imports without relocations and loader-managed data stay intact.
pub(crate) fn dead_imports(objects: &[ObjectFile], imports: &[String]) -> HashSet<String> {
    const LIVE: u8 = 1;
    const DEAD: u8 = 2;
    let mut seen: HashMap<&str, u8> = imports.iter().map(|name| (name.as_str(), 0)).collect();
    let mut note = |name: &str, used: u8| {
        for name in [Some(name), name.strip_prefix("__got_")]
            .into_iter()
            .flatten()
        {
            if let Some(uses) = seen.get_mut(name) {
                *uses |= used;
            }
        }
    };
    for obj in objects {
        // Many relocations share a symbol: look each name up once.
        let mut symbols = vec![0; obj.symbols.len()];
        for section in &obj.sections {
            let used = if section.is_live { LIVE } else { DEAD };
            for r in &section.relocations {
                let symbol = r.symbol_index.filter(|&i| i < symbols.len());
                if let Some(index) = symbol {
                    symbols[index] |= used;
                }
                if symbol.is_none_or(|index| obj.symbols[index].name != r.symbol_name) {
                    note(&r.symbol_name, used);
                }
            }
        }
        for (symbol, used) in obj.symbols.iter().zip(symbols) {
            if used != 0 {
                note(&symbol.name, used);
            }
        }
    }
    (seen.into_iter())
        .filter(|&(_, uses)| uses == DEAD)
        .map(|(name, _)| name.to_owned())
        .collect()
}

/// The sections to keep, by file and position in the file.
struct LiveSections {
    files: Vec<Vec<bool>>,
}

impl LiveSections {
    fn new(objects: &[ObjectFile]) -> Self {
        let files = objects.iter().map(|obj| vec![false; obj.sections.len()]);
        Self {
            files: files.collect(),
        }
    }

    /// Whether the section exists and was not live before.
    fn insert(&mut self, (file, section): (usize, usize)) -> bool {
        self.files
            .get_mut(file)
            .and_then(|sections| sections.get_mut(section))
            .is_some_and(|live| !std::mem::replace(live, true))
    }

    fn contains(&self, &(file, section): &(usize, usize)) -> bool {
        self.files
            .get(file)
            .and_then(|sections| sections.get(section))
            .is_some_and(|live| *live)
    }

    fn remove(&mut self, &(file, section): &(usize, usize)) {
        if let Some(live) = self
            .files
            .get_mut(file)
            .and_then(|sections| sections.get_mut(section))
        {
            *live = false;
        }
    }
}

impl GarbageCollector {
    /// Perform dead code elimination by tracing reachability from roots.
    pub fn collect_dead_sections(
        objects: &mut [ObjectFile],
        root_symbols: &[String],
        print_gc: bool,
    ) -> usize {
        Self::collect_dead_sections_inner(objects, root_symbols, print_gc, false)
    }

    /// Garbage-collect unreachable sections from static archive members while
    /// preserving all user object sections (used at `-O0` so user code stays
    /// intact for debugging without dumping megabytes of unused runtime).
    pub fn collect_dead_archive_sections(
        objects: &mut [ObjectFile],
        root_symbols: &[String],
        print_gc: bool,
    ) -> usize {
        Self::collect_dead_sections_inner(objects, root_symbols, print_gc, true)
    }

    fn collect_dead_sections_inner(
        objects: &mut [ObjectFile],
        root_symbols: &[String],
        print_gc: bool,
        preserve_user_sections: bool,
    ) -> usize {
        let mut live_sections = LiveSections::new(objects);
        let mut worklist: VecDeque<(usize, usize)> = VecDeque::new();

        // Build symbol definition maps:
        // 1. File-local definitions: symbol_name -> section_index. Relocations
        // rarely need them by name, so the table of a file is made on demand.
        let local_tables: Vec<OnceCell<HashMap<&str, usize>>> =
            objects.iter().map(|_| OnceCell::new()).collect();
        let file_local_def = |file: usize, name: &str| -> Option<usize> {
            let table = local_tables.get(file)?.get_or_init(|| {
                let locals = objects[file].symbols.iter();
                locals
                    .filter(|sym| sym.is_defined && sym.is_local())
                    .filter_map(|sym| Some((sym.name.as_str(), sym.section_index?)))
                    .collect()
            });
            table.get(name).copied()
        };
        // 2. Authoritative global definitions: symbol_name -> (file_index, section_index)
        // Strong definitions override weak definitions; first strong definition wins.
        let mut definitions: HashMap<&str, ((usize, usize), bool)> = HashMap::default();

        for (f_idx, obj) in objects.iter().enumerate() {
            for sym in &obj.symbols {
                if sym.is_defined
                    && !sym.is_local()
                    && let Some(s_idx) = sym.section_index
                {
                    let name = sym.name.as_str();
                    let is_weak = sym.binding == crate::symbol::SymbolBinding::Weak;
                    let new = ((f_idx, s_idx), is_weak);
                    let kept = definitions.entry(name).or_insert(new);
                    if kept.1 && !is_weak {
                        *kept = new;
                    }
                }
            }
        }

        let definition = |name: &str| definitions.get(name).map(|&(section, _)| section);

        let root_set: HashSet<&str> = root_symbols.iter().map(|s| s.as_str()).collect();
        // Few names are as long as one of the roots, so few are looked up.
        let length = |name: &str| 1u64 << (name.len() % 64);
        let root_lengths = root_set.iter().fold(0, |all, name| all | length(name));

        // Base-symbol index for fuzzy reachability: ThinLTO-promoted locals
        // carry `<base>17h<hash>.llvm.<id>` spellings that differ across
        // codegen-unit rebuilds, so a relocation naming one hash spelling
        // must keep the section defining another spelling of the same base
        // symbol alive (they are the same underlying function).
        let mut base_defs: HashMap<&str, Vec<(usize, usize)>> = HashMap::default();
        for (name, &((f_idx, s_idx), _)) in definitions.iter() {
            if let Some(pos) = name.find("17h") {
                base_defs
                    .entry(&name[..pos])
                    .or_default()
                    .push((f_idx, s_idx));
            }
        }

        // 1. Identify roots (entry point, exported symbols, init sections, metadata)
        for (f_idx, obj) in objects.iter().enumerate() {
            // The unwind entry of a live function leads to its personality
            // routine, if the entries can be read.
            let has_unreadable_unwind = (obj.sections.iter()).any(|sec| {
                sec.name == ".eh_frame"
                    && crate::unwind::parse_input_eh_frame_records(&sec.data).is_none()
            });
            for (s_idx, sec) in obj.sections.iter().enumerate() {
                // Keep metadata, notes, and init sections unconditionally.
                // Per-function `.gcc_except_table.*` sections are kept only
                // when reachable from live `.eh_frame` entries or relocations.
                if (preserve_user_sections && !obj.is_archive_member)
                    || sec.name == ".adesh.meta"
                    || sec.name == ".adesh.fde_info"
                    || sec.name == ".gcc_except_table"
                    || sec.name.contains("DW.ref.rust_eh_personality")
                        && (has_unreadable_unwind || !obj.is_archive_member)
                    || sec.name.starts_with(".init")
                    || sec.name.starts_with(".fini")
                    || sec.name.starts_with(".note")
                    // Every access to an ELF thread-local names its symbol.
                    || (sec.flags & crate::section::flags::TLS) != 0
                        && !(obj.is_archive_member
                            && (sec.name.starts_with(".tdata") || sec.name.starts_with(".tbss")))
                    || sec.name.starts_with(".CRT$")
                    // COPY-relocation slots are loader-driven: the dynamic
                    // loader resolves their `.dynsym` import entries and
                    // `R_X86_64_COPY` relocations at startup, independently
                    // of any relocation in the program's reachability graph
                    // (the referencing sections may legitimately be dead).
                    || sec.name == ".bss.copy"
                {
                    live_sections.insert((f_idx, s_idx));
                    worklist.push_back((f_idx, s_idx));
                    if sec.name == ".adesh.fde_info"
                        && let Some(entries) = crate::unwind::parse_adesh_fde_info(&sec.data)
                    {
                        for entry in entries {
                            if let Some(ref pers) = entry.personality_symbol
                                && let Some((pf_idx, ps_idx)) = definition(pers)
                                && live_sections.insert((pf_idx, ps_idx))
                            {
                                worklist.push_back((pf_idx, ps_idx));
                            }
                        }
                    }
                } else if sec.name == ".eh_frame"
                    || sec.name == ".pdata"
                    || sec.name.starts_with(".pdata$")
                {
                    // Keep input .eh_frame / .pdata sections available for per-entry
                    // liveness filtering without rooting dead .text sections.
                    live_sections.insert((f_idx, s_idx));
                }
            }

            for sym in &obj.symbols {
                if sym.is_defined {
                    // Public symbols from extracted static-archive members
                    // are not executable roots by themselves. Keep archive
                    // code only when referenced (or explicitly named as a
                    // root); otherwise a runtime archive's entire public API
                    // defeats section-level dead-code elimination.
                    if (root_lengths & length(&sym.name) != 0
                        && root_set.contains(sym.name.as_str())
                        || (sym.is_exported && !obj.is_archive_member))
                        && let Some(s_idx) = sym.section_index
                        && live_sections.insert((f_idx, s_idx))
                    {
                        worklist.push_back((f_idx, s_idx));
                    }
                }
            }
        }

        let mut unwind_edges = Vec::new();
        for (f_idx, obj) in objects.iter().enumerate() {
            let section_of = |reloc: &crate::relocation::Relocation| {
                let symbol = obj.symbols.get(reloc.symbol_index?)?;
                if symbol.is_defined && symbol.is_local() {
                    return symbol.section_index.map(|section| (f_idx, section));
                }
                definition(&symbol.name)
            };
            for sec in obj.sections.iter().filter(|sec| sec.name == ".eh_frame") {
                collect_unwind_edges(sec, section_of, &mut unwind_edges);
            }
        }

        // 2. Breadth-First Graph Traversal of Relocation References
        // What a symbol refers to is live after its first relocation.
        let mut followed: Vec<Vec<bool>> = objects
            .iter()
            .map(|obj| vec![false; obj.symbols.len()])
            .collect();
        loop {
            while let Some((f_idx, s_idx)) = worklist.pop_front() {
                let sec = &objects[f_idx].sections[s_idx];
                for reloc in &sec.relocations {
                    if let Some(si) = reloc.symbol_index
                        && let Some(sym) = objects[f_idx].symbols.get(si)
                        && sym.name == reloc.symbol_name
                        && std::mem::replace(&mut followed[f_idx][si], true)
                    {
                        continue;
                    }
                    let mut resolved_precisely = false;
                    if let Some(si) = reloc.symbol_index
                        && let Some(obj) = objects.get(f_idx)
                        && let Some(sym) = obj.symbols.get(si)
                        && sym.is_defined
                    {
                        if sym.is_local() {
                            if let Some(target_s_idx) = sym.section_index {
                                if target_s_idx < obj.sections.len()
                                    && live_sections.insert((f_idx, target_s_idx))
                                {
                                    worklist.push_back((f_idx, target_s_idx));
                                }
                                resolved_precisely = true;
                            }
                        } else if let Some((target_f_idx, target_s_idx)) = definition(&sym.name) {
                            if live_sections.insert((target_f_idx, target_s_idx)) {
                                worklist.push_back((target_f_idx, target_s_idx));
                            }
                            resolved_precisely = true;
                        }
                    }

                    if !resolved_precisely {
                        if let Some(target_s_idx) = file_local_def(f_idx, &reloc.symbol_name)
                            && live_sections.insert((f_idx, target_s_idx))
                        {
                            worklist.push_back((f_idx, target_s_idx));
                        }
                        if let Some((target_f_idx, target_s_idx)) = definition(&reloc.symbol_name)
                            && live_sections.insert((target_f_idx, target_s_idx))
                        {
                            worklist.push_back((target_f_idx, target_s_idx));
                        }
                        if let Some(base) = reloc
                            .symbol_name
                            .rsplit_once("17h")
                            .map(|(b, _)| b)
                            .filter(|_| {
                                reloc.symbol_name.starts_with("_ZN")
                                    || reloc.symbol_name.starts_with("_R")
                            })
                            && let Some(targets) = base_defs.get(base)
                        {
                            for &(target_f_idx, target_s_idx) in targets {
                                if live_sections.insert((target_f_idx, target_s_idx)) {
                                    worklist.push_back((target_f_idx, target_s_idx));
                                }
                            }
                        }
                    }
                }
            }

            // Retain .xdata / handler sections referenced by live .pdata RUNTIME_FUNCTION
            // entries whose target code section is live.
            let mut added_from_pdata = false;
            for (f_idx, obj) in objects.iter().enumerate() {
                for (s_idx, sec) in obj.sections.iter().enumerate() {
                    if !(sec.name == ".pdata" || sec.name.starts_with(".pdata$"))
                        || !live_sections.contains(&(f_idx, s_idx))
                    {
                        continue;
                    }
                    let resolve_target =
                        |reloc: &crate::relocation::Relocation| -> Option<(usize, usize)> {
                            if let Some(si) = reloc.symbol_index
                                && let Some(sym) = obj.symbols.get(si)
                                && sym.is_defined
                            {
                                if sym.is_local() {
                                    return sym.section_index.map(|ts| (f_idx, ts));
                                } else if let Some(pair) = definition(&sym.name) {
                                    return Some(pair);
                                }
                            }
                            file_local_def(f_idx, &reloc.symbol_name)
                                .map(|ts| (f_idx, ts))
                                .or_else(|| definition(&reloc.symbol_name))
                        };
                    let mut entry_off = 0usize;
                    while entry_off + 12 <= sec.data.len() {
                        let begin_live = sec
                            .relocations
                            .iter()
                            .find(|r| r.offset as usize == entry_off)
                            .and_then(resolve_target)
                            .is_some_and(|pair| live_sections.contains(&pair));
                        if begin_live {
                            for reloc in sec.relocations.iter().filter(|r| {
                                let o = r.offset as usize;
                                o >= entry_off && o < entry_off + 12
                            }) {
                                if let Some(target_pair) = resolve_target(reloc)
                                    && live_sections.insert(target_pair)
                                {
                                    worklist.push_back(target_pair);
                                    added_from_pdata = true;
                                }
                            }
                        }
                        entry_off += 12;
                    }
                }
            }
            // The unwind entry of a live function needs its exception table and
            // personality routine.
            let mut added_from_eh_frame = false;
            unwind_edges.retain(|(function, needed)| {
                if !live_sections.contains(function) {
                    return true;
                }
                for &target in needed {
                    if live_sections.insert(target) {
                        worklist.push_back(target);
                        added_from_eh_frame = true;
                    }
                }
                false
            });
            if !added_from_pdata && !added_from_eh_frame {
                break;
            }
        }

        // Drop `.pdata` / `.pdata$` sections that contain no live RUNTIME_FUNCTION entries
        // so dead associative COMDAT `.pdata` sections cannot claim COMDAT groups during layout.
        for (f_idx, obj) in objects.iter().enumerate() {
            for (s_idx, sec) in obj.sections.iter().enumerate() {
                if !(sec.name == ".pdata" || sec.name.starts_with(".pdata$"))
                    || !live_sections.contains(&(f_idx, s_idx))
                {
                    continue;
                }
                let resolve_target =
                    |reloc: &crate::relocation::Relocation| -> Option<(usize, usize)> {
                        if let Some(si) = reloc.symbol_index
                            && let Some(sym) = obj.symbols.get(si)
                            && sym.is_defined
                        {
                            if sym.is_local() {
                                return sym.section_index.map(|ts| (f_idx, ts));
                            } else if let Some(pair) = definition(&sym.name) {
                                return Some(pair);
                            }
                        }
                        file_local_def(f_idx, &reloc.symbol_name)
                            .map(|ts| (f_idx, ts))
                            .or_else(|| definition(&reloc.symbol_name))
                    };
                let mut any_live = false;
                let mut entry_off = 0usize;
                while entry_off + 12 <= sec.data.len() {
                    let begin_live = sec
                        .relocations
                        .iter()
                        .find(|r| r.offset as usize == entry_off)
                        .and_then(resolve_target)
                        .is_some_and(|pair| live_sections.contains(&pair));
                    if begin_live {
                        any_live = true;
                        break;
                    }
                    entry_off += 12;
                }
                if !any_live {
                    live_sections.remove(&(f_idx, s_idx));
                }
            }
        }

        // 3. Mark unreachable sections as dead
        let mut removed_count = 0;
        for (f_idx, obj) in objects.iter_mut().enumerate() {
            let obj_name = obj.display_name();
            for (s_idx, sec) in obj.sections.iter_mut().enumerate() {
                if !live_sections.contains(&(f_idx, s_idx)) {
                    sec.is_live = false;
                    removed_count += 1;
                    if print_gc {
                        println!(
                            "--gc-sections: removed dead section `{}` from `{}`",
                            sec.name, obj_name
                        );
                    }
                }
            }
        }

        removed_count
    }
}

/// A section, as (object index, section index).
type SectionId = (usize, usize);

/// For each unwind entry in an `.eh_frame` section, add the section of its
/// function and the sections that the entry and its CIE refer to.
fn collect_unwind_edges(
    sec: &crate::section::Section,
    section_of: impl Fn(&crate::relocation::Relocation) -> Option<SectionId>,
    edges: &mut Vec<(SectionId, Vec<SectionId>)>,
) {
    use crate::unwind::InputEhRecord;
    let Some(records) = crate::unwind::parse_input_eh_frame_records(&sec.data) else {
        return;
    };
    let mut relocations: Vec<_> = sec.relocations.iter().collect();
    relocations.sort_by_key(|r| r.offset);
    let targets = |start: usize, len: usize| {
        let first = relocations.partition_point(|r| (r.offset as usize) < start);
        relocations[first..]
            .iter()
            .take_while(move |r| (r.offset as usize) < start + len)
            .filter_map(|r| Some((r.offset as usize, section_of(r)?)))
            .collect::<Vec<_>>()
    };
    let mut cie_targets = HashMap::default();
    for record in &records {
        if let InputEhRecord::Cie {
            orig_offset, bytes, ..
        } = record
        {
            cie_targets.insert(*orig_offset, targets(*orig_offset, bytes.len()));
        }
    }
    for record in &records {
        let InputEhRecord::Fde {
            orig_offset,
            orig_cie_offset,
            bytes,
        } = record
        else {
            continue;
        };
        // The function address is at offset 8 of its entry.
        let (function, mut needed): (Vec<_>, Vec<_>) = targets(*orig_offset, bytes.len())
            .into_iter()
            .partition(|(offset, _)| *offset == orig_offset + 8);
        let Some(&(_, function)) = function.first() else {
            continue;
        };
        needed.extend(cie_targets.get(orig_cie_offset).into_iter().flatten());
        if !needed.is_empty() {
            edges.push((function, needed.into_iter().map(|(_, s)| s).collect()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object::ObjectFile;
    use crate::relocation::{Relocation, RelocationKind};
    use crate::section::Section;
    use crate::symbol::{Symbol, SymbolBinding, SymbolType};
    use crate::target::Target;
    use std::path::PathBuf;

    /// Build an object with one `.text`-like code section per function name.
    /// `exported` functions become global, exported symbols; the rest are
    /// global, non-exported symbols.
    fn object_with_funcs(path: &str, file_index: usize, funcs: &[(&str, bool)]) -> ObjectFile {
        let mut obj = ObjectFile::new(
            PathBuf::from(path),
            Target::from_triple("x86_64-unknown-linux-gnu").unwrap(),
            file_index,
        );
        for (name, exported) in funcs {
            let s_idx = obj.add_section(Section::new_code(
                format!(".text.{name}"),
                vec![0x90, 0xc3],
                16,
            ));
            let mut sym = Symbol::new_defined(
                *name,
                SymbolBinding::Global,
                SymbolType::Function,
                s_idx,
                0,
                2,
                file_index,
            );
            sym.is_exported = *exported;
            obj.symbols.push(sym);
        }
        obj
    }

    /// One CIE that refers to a personality pointer, and an entry each for
    /// `main` and `dead` with its own exception table.
    #[test]
    fn gc_keeps_what_the_unwind_entries_of_live_functions_need() {
        let mut obj = object_with_funcs("a.o", 0, &[("main", true), ("dead", false)]);
        for name in ["personality_ref", "main_table", "dead_table"] {
            let section = obj.add_section(Section::new_code(format!(".x.{name}"), vec![0; 8], 8));
            obj.symbols.push(Symbol::new_defined(
                name,
                SymbolBinding::Global,
                SymbolType::Object,
                section,
                0,
                8,
                0,
            ));
        }
        let mut data = Vec::new();
        data.extend(24u32.to_le_bytes());
        data.extend(0u32.to_le_bytes());
        // zPLR: indirect pcrel personality, pcrel table and pcrel addresses.
        data.extend(*b"\x01zPLR\0\x01\x78\x10\x07\x9b\0\0\0\0\x1b\x1b\0\0\0");
        assert_eq!(data.len(), 28);
        let mut relocations = vec![(19, "personality_ref")];
        for (function, table) in [("main", "main_table"), ("dead", "dead_table")] {
            let start = data.len();
            data.extend(20u32.to_le_bytes());
            data.extend((start as u32 + 4).to_le_bytes());
            data.extend([0; 8]);
            data.push(4);
            data.extend([0; 7]);
            relocations.push((start + 8, function));
            relocations.push((start + 17, table));
        }
        let mut eh_frame = Section::new_code(".eh_frame".to_string(), data, 8);
        for (offset, name) in relocations {
            let symbol = obj.symbols.iter().position(|s| s.name == name);
            let mut reloc = Relocation::new(offset as u64, name, RelocationKind::PcRelative32, 0);
            reloc.symbol_index = symbol;
            eh_frame.relocations.push(reloc);
        }
        obj.add_section(eh_frame);
        let mut objects = vec![obj];
        GarbageCollector::collect_dead_sections(&mut objects, &["main".to_string()], false);
        let live: Vec<bool> = objects[0].sections.iter().map(|s| s.is_live).collect();
        assert_eq!(live, [true, false, true, true, false, true]);
    }

    #[test]
    fn imports_follow_live_relocations_and_preserve_explicit_roots() {
        let mut obj = object_with_funcs("test.o", 0, &[("main", true), ("unused", false)]);
        for (section, name) in [(0, "__got_puts"), (1, "puts"), (1, "getenv")] {
            obj.sections[section].relocations.push(Relocation::new(
                0,
                name,
                RelocationKind::PcRelative32,
                -4,
            ));
        }
        obj.sections[1].is_live = false;
        let removed = super::dead_imports(&[obj], &["puts".into(), "getenv".into(), "exit".into()]);
        assert_eq!(removed.len(), 1);
        assert!(removed.contains("getenv"));
    }

    #[test]
    fn gc_removes_unreachable_function_section() {
        let mut objects = vec![
            object_with_funcs("main.o", 0, &[("main", true)]),
            object_with_funcs("dead.o", 1, &[("dead_func", false)]),
        ];
        let removed =
            GarbageCollector::collect_dead_sections(&mut objects, &["main".to_string()], false);
        assert_eq!(removed, 1, "exactly the dead section must be collected");
        assert!(objects[0].sections[0].is_live, "main must stay live");
        assert!(
            !objects[1].sections[0].is_live,
            "unreferenced dead_func must be collected"
        );
    }

    #[test]
    fn gc_archive_mode_preserves_user_sections_and_collects_dead_archive() {
        let mut user = object_with_funcs("user.o", 0, &[("main", true), ("unused_user", false)]);
        user.is_archive_member = false;
        let mut archive =
            object_with_funcs("lib.a(mod.o)", 1, &[("used_rt", false), ("dead_rt", false)]);
        archive.is_archive_member = true;
        user.sections[0].relocations.push(Relocation::new(
            0,
            "used_rt",
            RelocationKind::PcRelative32,
            0,
        ));

        let mut objects = vec![user, archive];
        let removed = GarbageCollector::collect_dead_archive_sections(
            &mut objects,
            &["main".to_string()],
            false,
        );
        assert_eq!(
            removed, 1,
            "only the unreachable archive section is dropped"
        );
        assert!(objects[0].sections[0].is_live, "main stays live");
        assert!(
            objects[0].sections[1].is_live,
            "unused user section stays live at -O0"
        );
        assert!(
            objects[1].sections[0].is_live,
            "referenced archive section stays live"
        );
        assert!(
            !objects[1].sections[1].is_live,
            "unreferenced archive section is dropped"
        );
    }

    #[test]
    fn gc_drops_unreferenced_per_function_gcc_except_table() {
        let mut obj = object_with_funcs("a.o", 0, &[("main", true), ("dead", false)]);
        obj.add_section(Section::new_data(
            ".gcc_except_table.dead",
            vec![0; 16],
            false,
            4,
        ));
        let mut objects = vec![obj];
        GarbageCollector::collect_dead_sections(&mut objects, &["main".to_string()], false);
        assert!(objects[0].sections[0].is_live);
        assert!(!objects[0].sections[1].is_live);
        assert!(
            !objects[0].sections[2].is_live,
            "unreferenced .gcc_except_table.* must be collected"
        );
    }

    #[test]
    fn gc_keeps_section_reachable_via_name_only_reloc() {
        let mut main_obj = object_with_funcs("main.o", 0, &[("main", true)]);
        main_obj.sections[0].relocations.push(Relocation::new(
            0,
            "helper",
            RelocationKind::PcRelative32,
            -4,
        ));
        let mut objects = vec![
            main_obj,
            object_with_funcs("helper.o", 1, &[("helper", false), ("unused", false)]),
        ];
        let removed =
            GarbageCollector::collect_dead_sections(&mut objects, &["main".to_string()], false);
        assert_eq!(removed, 1);
        assert!(objects[1].sections[0].is_live, "helper must be retained");
        assert!(
            !objects[1].sections[1].is_live,
            "unused must be collected even though it shares a file with helper"
        );
    }

    #[test]
    fn gc_discards_unreferenced_exported_archive_member_sections() {
        let mut main_obj = object_with_funcs("main.o", 0, &[("main", true)]);
        main_obj.sections[0].relocations.push(Relocation::new(
            0,
            "needed_runtime",
            RelocationKind::PcRelative32,
            -4,
        ));
        let mut runtime_obj = object_with_funcs(
            "runtime.o",
            1,
            &[("needed_runtime", false), ("unused_runtime", false)],
        );
        runtime_obj.is_archive_member = true;
        runtime_obj.symbols[0].is_exported = true;
        runtime_obj.symbols[1].is_exported = true;
        let mut objects = vec![main_obj, runtime_obj];

        let removed =
            GarbageCollector::collect_dead_sections(&mut objects, &["main".to_string()], false);
        assert_eq!(removed, 1);
        assert!(objects[1].sections[0].is_live);
        assert!(!objects[1].sections[1].is_live);
    }

    #[test]
    fn gc_exported_symbols_are_roots() {
        let mut objects = vec![object_with_funcs(
            "lib.o",
            0,
            &[("api_fn", true), ("internal_fn", false)],
        )];
        let removed = GarbageCollector::collect_dead_sections(&mut objects, &[], false);
        assert_eq!(removed, 1);
        assert!(objects[0].sections[0].is_live, "exported fn is a GC root");
        assert!(!objects[0].sections[1].is_live);
    }

    #[test]
    fn gc_name_fallback_retains_both_local_and_global_defs() {
        // Referencing file has a file-local symbol named `dup`; another file
        // defines a global `dup`. The name-only fallback cannot tell which one
        // the resolver will bind, so both sections must survive.
        let mut main_obj = object_with_funcs("main.o", 0, &[("main", true)]);
        main_obj.sections[0].relocations.push(Relocation::new(
            0,
            "dup",
            RelocationKind::PcRelative32,
            -4,
        ));
        // File-local `dup` in the referencing file.
        let local_s_idx = main_obj.add_section(Section::new_code(".text.dup", vec![0xc3], 16));
        main_obj.symbols.push(Symbol::new_defined(
            "dup",
            SymbolBinding::Local,
            SymbolType::Function,
            local_s_idx,
            0,
            1,
            0,
        ));
        let mut objects = vec![main_obj, object_with_funcs("other.o", 1, &[("dup", false)])];
        let removed =
            GarbageCollector::collect_dead_sections(&mut objects, &["main".to_string()], false);
        assert_eq!(removed, 0, "both candidates must be retained");
        assert!(objects[0].sections[1].is_live, "file-local def retained");
        assert!(objects[1].sections[0].is_live, "global def retained");
    }

    #[test]
    fn gc_strong_def_wins_over_weak_for_reachability() {
        let mut main_obj = object_with_funcs("main.o", 0, &[("main", true)]);
        main_obj.sections[0].relocations.push(Relocation::new(
            0,
            "maybe_weak",
            RelocationKind::PcRelative32,
            -4,
        ));
        let mut weak_obj = object_with_funcs("weak.o", 1, &[("maybe_weak", false)]);
        weak_obj.symbols[0].binding = SymbolBinding::Weak;
        let mut objects = vec![
            main_obj,
            weak_obj,
            object_with_funcs("strong.o", 2, &[("maybe_weak", false)]),
        ];
        let removed =
            GarbageCollector::collect_dead_sections(&mut objects, &["main".to_string()], false);
        // The strong def is authoritative; the weak def is not retained by the
        // fallback, only the strong one is.
        assert!(
            objects[2].sections[0].is_live,
            "strong def must be retained"
        );
        assert!(
            !objects[1].sections[0].is_live,
            "weak def shadowed by strong def is collectable"
        );
        assert_eq!(removed, 1);
    }

    /// A runtime library has hundreds of thread-local variables and a pointer to
    /// the personality routine in every file. Few programs need them.
    #[test]
    fn gc_keeps_only_the_thread_locals_and_personalities_that_are_used() {
        let live = |unwind: Option<Vec<u8>>| {
            let mut user = object_with_funcs("user.o", 0, &[("main", true)]);
            let mut archive = object_with_funcs("lib.a(mod.o)", 1, &[("used_rt", false)]);
            archive.is_archive_member = true;
            for name in [
                ".tdata.used",
                ".tbss.unused",
                ".data.DW.ref.rust_eh_personality",
            ] {
                let mut section = Section::new_data(name, vec![0; 8], true, 8);
                if name.starts_with(".t") {
                    section.flags |= crate::section::flags::TLS;
                }
                let index = archive.add_section(section);
                archive.symbols.push(Symbol::new_defined(
                    name,
                    SymbolBinding::Global,
                    SymbolType::Object,
                    index,
                    0,
                    8,
                    1,
                ));
            }
            if let Some(data) = unwind {
                archive.add_section(Section::new_data(".eh_frame", data, false, 8));
            }
            let refer = |name| Relocation::new(0, name, RelocationKind::PcRelative32, 0);
            user.sections[0].relocations.push(refer("used_rt"));
            archive.sections[0].relocations.push(refer(".tdata.used"));
            let mut objects = vec![user, archive];
            GarbageCollector::collect_dead_sections(&mut objects, &["main".to_string()], false);
            let sections = objects[1].sections[..4].iter();
            sections.map(|s| s.is_live).collect::<Vec<_>>()
        };
        assert_eq!(live(None), [true, true, false, false]);
        // Entries that cannot be read may need the routine.
        assert_eq!(live(Some(vec![0xff; 4])), [true, true, false, true]);
    }
}
