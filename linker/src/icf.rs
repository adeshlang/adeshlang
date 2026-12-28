//! Identical Code Folding (ICF) pass.

use crate::config::{IcfMode, LinkConfig};
use crate::hash::fnv1a_64;
use crate::names::{HashMap, HashSet};
use crate::object::ObjectFile;
use crate::relocation::{Relocation, RelocationKind};
use crate::section::{Section, SectionKind, flags};
use crate::symbol::{Symbol, SymbolBinding, SymbolType};
use crate::target::{Arch, ObjectFormat, Target};
use crate::unwind::InputEhRecord;

pub struct IcfEngine;

type SectionId = (usize, usize);

/// What a relocation refers to, as the layout will resolve it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Place<'a> {
    /// An offset in a section.
    In(SectionId, u64),
    /// An offset in the section that holds the relocation.
    Own(u64),
    /// A name that no placed section defines.
    Name(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Reference<'a> {
    offset: u64,
    kind: RelocationKind,
    addend: i64,
    place: Place<'a>,
    /// The name, where the layout also looks at it.
    name: Option<(Option<usize>, &'a str)>,
}

/// Everything besides the code that has to be equal for two sections to fold.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
struct Shape<'a> {
    references: Vec<Reference<'a>>,
    /// Offset and size of each function in the section.
    functions: Vec<(u64, u64)>,
    unwind: Vec<u8>,
    unwind_references: Vec<Reference<'a>>,
}

/// Which symbols of the output other programs can look up.
enum Exports {
    All,
    Named(HashSet<String>),
}

struct Resolver<'a> {
    objects: &'a [ObjectFile],
    placed: Vec<Vec<bool>>,
    local: Vec<HashMap<&'a str, Place<'a>>>,
    global: HashMap<&'a str, Place<'a>>,
}

impl<'a> Resolver<'a> {
    fn new(
        objects: &'a [ObjectFile],
        placed: Vec<Vec<bool>>,
        wanted: &Wanted,
        target: &Target,
        safe: bool,
    ) -> Self {
        let mut resolver = Self {
            objects,
            placed,
            local: Vec::new(),
            global: HashMap::default(),
        };
        // Only names that some relocation looks up are kept.
        let placed = &resolver.placed;
        let mut candidate_names: HashSet<&str> = HashSet::default();
        for (f, obj) in objects.iter().enumerate() {
            if !wanted.has_file(f) {
                continue;
            }
            for sym in &obj.symbols {
                if sym.is_defined
                    && let Some(s) = sym.section_index
                    && wanted.contains((f, s))
                {
                    candidate_names.insert(sym.name.as_str());
                }
            }
        }
        let files: Vec<usize> = (0..objects.len()).collect();
        let per_file = crate::parallel::map(&files, |&f| {
            let obj = &objects[f];
            let mut needed: HashMap<&str, Option<Place<'_>>> = HashMap::default();
            for (s, sec) in obj.sections.iter().enumerate() {
                if !sec.is_live {
                    continue;
                }
                let unwind = is_unwind_table(sec);
                let all = wanted.contains((f, s)) || (unwind && wanted.has_file(f));
                if !all && !unwind && (!safe || is_debug(sec)) {
                    continue;
                }
                for reloc in &sec.relocations {
                    if !all
                        && (!candidate_names.contains(reloc.symbol_name.as_str())
                            || (!unwind && is_branch(sec, reloc, target.arch)))
                    {
                        continue;
                    }
                    let precise = reloc
                        .symbol_index
                        .and_then(|index| obj.symbols.get(index))
                        .is_some_and(|sym| {
                            sym.is_defined
                                && sym
                                    .section_index
                                    .is_some_and(|s| placed[f].get(s) == Some(&true))
                        });
                    if !precise {
                        needed.insert(reloc.symbol_name.as_str(), None);
                    }
                }
            }
            if !needed.is_empty() {
                for sym in &obj.symbols {
                    if sym.is_defined
                        && let Some(slot) = needed.get_mut(sym.name.as_str())
                        && let Some(place) = definition(&placed[f], f, sym)
                    {
                        *slot = Some(place);
                    }
                }
            }
            needed
        });
        let mut unwind_names: HashSet<String> = HashSet::default();
        for sec in objects.iter().flat_map(|obj| &obj.sections) {
            if sec.is_live
                && sec.name == ".adesh.fde_info"
                && let Some(entries) = crate::unwind::parse_adesh_fde_info(&sec.data)
            {
                for entry in entries {
                    unwind_names.extend(entry.lsda_symbol);
                    unwind_names.extend(entry.personality_symbol);
                }
            }
        }
        let mut wanted: HashSet<&str> = unwind_names.iter().map(String::as_str).collect();
        for needed in &per_file {
            wanted.extend(
                needed
                    .iter()
                    .filter(|(_, place)| place.is_none())
                    .map(|(&name, _)| name),
            );
        }
        let mut global: HashMap<&'a str, Place<'a>> = HashMap::default();
        if !wanted.is_empty() {
            for (f, obj) in objects.iter().enumerate() {
                for sym in &obj.symbols {
                    if sym.is_defined
                        && wanted.contains(sym.name.as_str())
                        && let Some(place) = definition(&placed[f], f, sym)
                    {
                        if sym.binding != SymbolBinding::Local {
                            global.insert(sym.name.as_str(), place);
                        } else {
                            global.entry(sym.name.as_str()).or_insert(place);
                        }
                    }
                }
            }
        }
        resolver.global = global;
        resolver.local = per_file
            .into_iter()
            .map(|needed| {
                needed
                    .into_iter()
                    .filter_map(|(name, place)| Some((name, place?)))
                    .collect()
            })
            .collect();
        resolver
    }

    fn is_placed(&self, (f, s): SectionId) -> bool {
        self.placed
            .get(f)
            .and_then(|sections| sections.get(s))
            .copied()
            .unwrap_or(false)
    }

    fn definition(&self, f: usize, sym: &'a Symbol) -> Option<Place<'a>> {
        definition(&self.placed[f], f, sym)
    }

    fn by_name(&self, f: usize, name: &'a str) -> Place<'a> {
        self.local[f]
            .get(name)
            .or_else(|| self.global.get(name))
            .copied()
            .unwrap_or(Place::Name(name))
    }

    fn place(&self, f: usize, reloc: &'a Relocation) -> Place<'a> {
        if let Some(sym) = reloc
            .symbol_index
            .and_then(|index| self.objects[f].symbols.get(index))
            && sym.is_defined
            && let Some(s) = sym.section_index
            && self.is_placed((f, s))
        {
            return Place::In((f, s), sym.value);
        }
        self.by_name(f, &reloc.symbol_name)
    }

    fn reference(&self, from: SectionId, reloc: &'a Relocation, base: u64) -> Reference<'a> {
        let f = from.0;
        let place = own(from, self.place(f, reloc));
        let name = if depends_on_name(reloc.kind) {
            let local = reloc
                .symbol_index
                .and_then(|index| self.objects[f].symbols.get(index))
                .is_some_and(Symbol::is_local);
            Some((local.then_some(f), reloc.symbol_name.as_str()))
        } else if is_linker_name(&reloc.symbol_name) {
            Some((None, reloc.symbol_name.as_str()))
        } else {
            None
        };
        Reference {
            offset: reloc.offset - base,
            kind: reloc.kind,
            addend: reloc.addend,
            place,
            name,
        }
    }
}

/// The sections that may be folded.
struct Wanted {
    files: Vec<Vec<bool>>,
}

impl Wanted {
    fn new(objects: &[ObjectFile]) -> Self {
        Self {
            files: vec![Vec::new(); objects.len()],
        }
    }

    fn insert(&mut self, (f, s): SectionId) {
        let file = &mut self.files[f];
        if file.len() <= s {
            file.resize(s + 1, false);
        }
        file[s] = true;
    }

    fn has_file(&self, f: usize) -> bool {
        !self.files[f].is_empty()
    }

    fn contains(&self, (f, s): SectionId) -> bool {
        self.files[f].get(s).copied().unwrap_or(false)
    }
}

fn placed_sections(objects: &[ObjectFile], target: &Target) -> Vec<Vec<bool>> {
    let mut groups: HashMap<&str, usize> = HashMap::default();
    let mut placed = Vec::with_capacity(objects.len());
    for (f, obj) in objects.iter().enumerate() {
        let mut sections = vec![false; obj.sections.len()];
        for (s, sec) in obj.sections.iter().enumerate() {
            if !sec.is_live {
                continue;
            }
            if let Some(group) = sec.comdat_group.as_deref()
                && *groups.entry(group).or_insert(f) != f
            {
                continue;
            }
            sections[s] = is_placed(sec, target);
        }
        placed.push(sections);
    }
    placed
}

fn definition<'a>(placed: &[bool], f: usize, sym: &'a Symbol) -> Option<Place<'a>> {
    if !sym.is_defined {
        return None;
    }
    if sym.sym_type == SymbolType::Common {
        return Some(Place::Name(sym.name.as_str()));
    }
    let s = sym.section_index?;
    placed
        .get(s)
        .copied()
        .unwrap_or(false)
        .then_some(Place::In((f, s), sym.value))
}

fn own(from: SectionId, place: Place<'_>) -> Place<'_> {
    match place {
        Place::In(section, offset) if section == from => Place::Own(offset),
        place => place,
    }
}

/// Whether the layout gives the section an address of its own.
fn is_placed(sec: &Section, target: &Target) -> bool {
    if sec.name == ".adesh.fde_info" {
        return false;
    }
    if target.arch == Arch::X86_64 {
        match target.format {
            ObjectFormat::Elf if sec.name == ".eh_frame" => return false,
            ObjectFormat::Pe if is_pdata(sec) => return false,
            _ => {}
        }
    }
    true
}

fn is_pdata(sec: &Section) -> bool {
    sec.name == ".pdata" || sec.name.starts_with(".pdata$")
}

fn is_unwind_table(sec: &Section) -> bool {
    let name = sec.name.as_str();
    name == ".eh_frame"
        || name.starts_with(".eh_frame.")
        || name == "__eh_frame"
        || name == "__compact_unwind"
        || name == "__unwind_info"
        || name.starts_with(".ARM.exidx")
        || is_pdata(sec)
}

fn is_debug(sec: &Section) -> bool {
    sec.kind == SectionKind::Debug || sec.name.starts_with(".debug")
}

/// Whether the layout uses the name of the symbol besides its address.
fn depends_on_name(kind: RelocationKind) -> bool {
    use RelocationKind::*;
    !matches!(
        kind,
        Absolute64
            | Absolute32
            | Absolute16
            | Absolute8
            | PcRelative32
            | PcRelative64
            | PcRelative16
            | PltRelative32
            | ImageRelative32
            | AArch64Call26
            | AArch64Adrp
            | AArch64AddLo12
            | AArch64LdSt64Lo12
            | AArch64LdSt8Lo12
            | AArch64LdSt16Lo12
            | AArch64LdSt32Lo12
            | AArch64LdSt128Lo12
            | RiscvCall
            | RiscvJal
            | RiscvBranch
            | RiscvRvcJump
            | RiscvRvcBranch
            | RiscvHi20
            | RiscvLo12I
            | RiscvLo12S
            | RiscvPcrelHi20
            | RiscvPcrelLo12I
            | RiscvPcrelLo12S
    )
}

/// Names whose address the layout sets itself.
fn is_linker_name(name: &str) -> bool {
    name.starts_with("__got_")
        || name.starts_with("_got_")
        || name.starts_with("__imp_")
        || name.starts_with("_imp_")
        || matches!(
            name,
            "_GLOBAL_OFFSET_TABLE_"
                | "__ImageBase"
                | "___ImageBase"
                | "_IMAGE_DOS_HEADER"
                | "ImageBase"
                | "__ehdr_start"
                | "__dso_handle"
                | "_tls_index"
                | "_tls_used"
                | "__tls_used"
                | "mainCRTStartup"
                | "_start"
                | "__adesh_windows_start"
        )
}

/// Whether the relocation is a direct call or jump, which does not take the
/// address of its target.
fn is_branch(sec: &Section, reloc: &Relocation, arch: Arch) -> bool {
    use RelocationKind::*;
    if !sec.is_executable() {
        return false;
    }
    match reloc.kind {
        PltRelative32 | AArch64Call26 | RiscvCall | RiscvJal | RiscvBranch | RiscvRvcJump
        | RiscvRvcBranch => true,
        PcRelative32 if matches!(arch, Arch::X86_64 | Arch::X86) => {
            let at = reloc.offset as usize;
            let before = |n: usize| at.checked_sub(n).and_then(|i| sec.data.get(i)).copied();
            match before(1) {
                // call rel32, jmp rel32
                Some(0xE8 | 0xE9) => true,
                // jcc rel32
                Some(0x80..=0x8F) => before(2) == Some(0x0F),
                _ => false,
            }
        }
        _ => false,
    }
}

fn push_word(out: &mut Vec<u8>, word: u64) {
    out.extend_from_slice(&word.to_le_bytes());
}

fn push_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    push_word(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

fn relocations_in<'r>(sorted: &[&'r Relocation], start: usize, len: usize) -> Vec<&'r Relocation> {
    let first = sorted.partition_point(|r| (r.offset as usize) < start);
    sorted[first..]
        .iter()
        .take_while(|r| (r.offset as usize) < start + len)
        .copied()
        .collect()
}

/// The unwind information of each code section. Sections whose unwind
/// information cannot be compared go to `excluded`.
fn unwind_shapes<'a>(
    resolver: &Resolver<'a>,
    target: &Target,
    wanted: &Wanted,
    shapes: &mut HashMap<SectionId, Shape<'a>>,
    excluded: &mut HashSet<SectionId>,
) {
    for (f, obj) in resolver.objects.iter().enumerate() {
        if !wanted.has_file(f) {
            for sec in &obj.sections {
                if sec.is_live && is_unwind_table(sec) {
                    for reloc in &sec.relocations {
                        if let Place::In(id, _) = resolver.place(f, reloc)
                            && wanted.contains(id)
                        {
                            excluded.insert(id);
                        }
                    }
                }
            }
            continue;
        }
        let has_input_eh = target.format == ObjectFormat::Elf
            && target.arch == Arch::X86_64
            && obj.sections.iter().enumerate().any(|(s, sec)| {
                sec.is_live && sec.name == ".eh_frame" && !resolver.is_placed((f, s))
            });
        if has_input_eh {
            for s in 0..obj.sections.len() {
                if wanted.contains((f, s)) {
                    shapes.entry((f, s)).or_default().unwind.push(1);
                }
            }
        }
        for (s, sec) in obj.sections.iter().enumerate() {
            if !sec.is_live {
                continue;
            }
            if sec.name == ".adesh.fde_info" {
                let Some(entries) = crate::unwind::parse_adesh_fde_info(&sec.data) else {
                    excluded.extend((0..obj.sections.len()).map(|s| (f, s)));
                    continue;
                };
                let by_name: HashMap<&str, &crate::unwind::AdeshFdeInfo> =
                    entries.iter().map(|e| (e.func_name.as_str(), e)).collect();
                for sym in &obj.symbols {
                    let Some(section) = sym.section_index.filter(|_| sym.is_defined) else {
                        continue;
                    };
                    let id = (f, section);
                    if !wanted.contains(id) {
                        continue;
                    }
                    let Some(info) = by_name.get(sym.name.as_str()) else {
                        continue;
                    };
                    let shape = shapes.entry(id).or_default();
                    let out = &mut shape.unwind;
                    out.push(2);
                    push_word(out, sym.value);
                    push_word(out, u64::from(info.callee_saves_done_offset));
                    push_word(out, info.saved_gprs.len() as u64);
                    for &(register, slot) in &info.saved_gprs {
                        out.push(register);
                        out.extend_from_slice(&slot.to_le_bytes());
                    }
                    match &info.win64_prolog {
                        Some(prolog) => {
                            out.extend_from_slice(&[
                                1,
                                prolog.prolog_size,
                                prolog.frame_reg,
                                prolog.frame_reg_offset,
                            ]);
                            push_word(out, prolog.unwind_codes.len() as u64);
                            for code in &prolog.unwind_codes {
                                out.extend_from_slice(&code.to_le_bytes());
                            }
                        }
                        None => out.push(0),
                    }
                    for name in [&info.lsda_symbol, &info.personality_symbol] {
                        out.push(u8::from(name.is_some()));
                        if let Some(name) = name {
                            // The layout looks these up by name.
                            let defined = obj
                                .symbols
                                .iter()
                                .find(|s| s.is_defined && s.name == *name)
                                .and_then(|s| resolver.definition(f, s));
                            let place = defined
                                .or_else(|| resolver.global.get(name.as_str()).copied())
                                .unwrap_or(Place::Name(""));
                            if place == Place::Name("") {
                                push_bytes(out, name.as_bytes());
                            }
                            shape.unwind_references.push(Reference {
                                offset: sym.value,
                                kind: RelocationKind::Absolute64,
                                addend: 0,
                                place: own(id, place),
                                name: None,
                            });
                        }
                    }
                }
                continue;
            }
            if !is_unwind_table(sec) {
                continue;
            }
            let mut sorted: Vec<&Relocation> = sec.relocations.iter().collect();
            sorted.sort_by_key(|r| r.offset);
            if resolver.is_placed((f, s)) {
                // The layout copies this table as it is, so a folded function
                // would keep a second entry.
                for reloc in &sec.relocations {
                    if let Place::In(id, _) = resolver.place(f, reloc) {
                        excluded.insert(id);
                    }
                }
                continue;
            }
            if sec.name == ".eh_frame" {
                let Some(records) = crate::unwind::parse_input_eh_frame_records(&sec.data) else {
                    excluded.extend((0..obj.sections.len()).map(|s| (f, s)));
                    continue;
                };
                let mut cies = HashMap::default();
                for record in &records {
                    if let InputEhRecord::Cie {
                        orig_offset, bytes, ..
                    } = record
                    {
                        cies.insert(*orig_offset, bytes);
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
                    let relocs = relocations_in(&sorted, *orig_offset, bytes.len());
                    let Some(begin) = relocs.iter().find(|r| r.offset as usize == orig_offset + 8)
                    else {
                        continue;
                    };
                    let Place::In(id, offset) = resolver.place(f, begin) else {
                        continue;
                    };
                    if !wanted.contains(id) {
                        continue;
                    }
                    let Some(cie) = cies.get(orig_cie_offset) else {
                        excluded.insert(id);
                        continue;
                    };
                    let shape = shapes.entry(id).or_default();
                    shape.unwind.push(3);
                    push_word(&mut shape.unwind, offset);
                    push_bytes(&mut shape.unwind, cie);
                    // Bytes 4 to 8 point to the CIE.
                    push_bytes(&mut shape.unwind, &bytes[..4]);
                    push_bytes(&mut shape.unwind, &bytes[8..]);
                    for reloc in relocations_in(&sorted, *orig_cie_offset, cie.len()) {
                        shape.unwind_references.push(resolver.reference(
                            id,
                            reloc,
                            *orig_cie_offset as u64,
                        ));
                    }
                    for reloc in relocs {
                        shape.unwind_references.push(resolver.reference(
                            id,
                            reloc,
                            *orig_offset as u64,
                        ));
                    }
                }
            } else if is_pdata(sec) {
                let mut entry = 0;
                while entry + 12 <= sec.data.len() {
                    let relocs = relocations_in(&sorted, entry, 12);
                    let begin = relocs.iter().find(|r| r.offset as usize == entry);
                    if let Some(begin) = begin
                        && let Place::In(id, offset) = resolver.place(f, begin)
                        && wanted.contains(id)
                    {
                        let shape = shapes.entry(id).or_default();
                        shape.unwind.push(4);
                        push_word(&mut shape.unwind, offset);
                        push_bytes(&mut shape.unwind, &sec.data[entry..entry + 12]);
                        for reloc in relocs {
                            shape.unwind_references.push(resolver.reference(
                                id,
                                reloc,
                                entry as u64,
                            ));
                        }
                    }
                    entry += 12;
                }
            }
        }
    }
}

impl IcfEngine {
    pub fn fold_sections(objects: &mut [ObjectFile], mode: IcfMode, print_icf: bool) -> usize {
        let Some(target) = objects.first().map(|obj| obj.target.clone()) else {
            return 0;
        };
        Self::fold(
            objects,
            &target,
            mode,
            print_icf,
            &Exports::Named(HashSet::default()),
        )
    }

    /// Fold sections for the output that `config` describes.
    pub(crate) fn fold_for(objects: &mut [ObjectFile], config: &LinkConfig) -> usize {
        let exports = if config.shared || config.export_all {
            Exports::All
        } else if config.target.format == ObjectFormat::Elf && (config.dynamic || config.pie) {
            match crate::elf::dynamic::executable_exports(&config.exports, &config.libraries, &[]) {
                Some(names) => Exports::Named(names.into_iter().collect()),
                None => Exports::All,
            }
        } else {
            Exports::Named(config.exports.iter().cloned().collect())
        };
        Self::fold(
            objects,
            &config.target,
            config.icf,
            config.print_icf,
            &exports,
        )
    }

    fn fold(
        objects: &mut [ObjectFile],
        target: &Target,
        mode: IcfMode,
        print_icf: bool,
        exports: &Exports,
    ) -> usize {
        if mode == IcfMode::None {
            return 0;
        }
        let folds = Self::plan(objects, target, mode, exports);
        let count = folds.len();
        for ((f, s), canonical) in folds {
            if print_icf {
                println!(
                    "--icf: folded duplicate section `{}` in `{}` into `{}`",
                    objects[f].sections[s].name,
                    objects[f].display_name(),
                    canonical
                );
            }
            let sec = &mut objects[f].sections[s];
            sec.is_folded = true;
            sec.folded_into = Some(canonical);
        }
        count
    }

    fn plan(
        objects: &[ObjectFile],
        target: &Target,
        mode: IcfMode,
        exports: &Exports,
    ) -> Vec<(SectionId, String)> {
        let placed = placed_sections(objects, target);
        // Group the candidates by their code.
        let files: Vec<usize> = (0..objects.len()).collect();
        let hashes = crate::parallel::map(&files, |&f| {
            let obj = &objects[f];
            let mut hashes = Vec::new();
            if obj.path == std::path::Path::new("__runtime_intrinsics_and_stubs.o") {
                return hashes;
            }
            for (s, sec) in obj.sections.iter().enumerate() {
                if !placed[f][s]
                    || !sec.is_executable()
                    || sec.data.is_empty()
                    || sec.is_folded
                    || is_debug(sec)
                    || sec.flags & (flags::TLS | flags::TLV_TABLE) != 0
                {
                    continue;
                }
                let mut hash = fnv1a_64(&sec.data);
                hash ^= (sec.relocations.len() as u64).wrapping_mul(0x517cc1b727220a95);
                hashes.push((hash, (f, s)));
            }
            hashes
        });
        let mut buckets: HashMap<u64, Vec<SectionId>> = HashMap::default();
        let mut order = Vec::new();
        for (hash, id) in hashes.into_iter().flatten() {
            let bucket = buckets.entry(hash).or_default();
            if bucket.len() == 1 {
                order.push(hash);
            }
            bucket.push(id);
        }
        let mut wanted = Wanted::new(objects);
        for hash in &order {
            for &id in &buckets[hash] {
                wanted.insert(id);
            }
        }
        if order.is_empty() {
            return Vec::new();
        }

        let safe = mode == IcfMode::Safe;
        let resolver = Resolver::new(objects, placed, &wanted, target, safe);
        let mut excluded: HashSet<SectionId> = HashSet::default();

        if safe {
            // Functions whose addresses are taken keep their own address.
            for (f, obj) in objects.iter().enumerate() {
                if wanted.has_file(f) {
                    for sym in &obj.symbols {
                        let Some(s) = sym.section_index.filter(|_| sym.is_defined) else {
                            continue;
                        };
                        if !wanted.contains((f, s)) {
                            continue;
                        }
                        let exported = match exports {
                            Exports::All => !sym.is_local(),
                            Exports::Named(names) => {
                                names.contains(&sym.name)
                                    // Other readers mark every public function so.
                                    || (sym.is_exported && obj.target.format == ObjectFormat::Pe)
                            }
                        };
                        if exported {
                            excluded.insert((f, s));
                        }
                    }
                }
                for sec in &obj.sections {
                    if !sec.is_live || is_debug(sec) || is_unwind_table(sec) {
                        continue;
                    }
                    for reloc in &sec.relocations {
                        if let Some(sym) = reloc.symbol_index.and_then(|i| obj.symbols.get(i))
                            && sym.is_defined
                            && let Some(s) = sym.section_index
                            && resolver.is_placed((f, s))
                        {
                            if wanted.contains((f, s)) && !is_branch(sec, reloc, target.arch) {
                                excluded.insert((f, s));
                            }
                        } else if let Some(&Place::In(id, _)) = resolver.local[f]
                            .get(reloc.symbol_name.as_str())
                            .or_else(|| resolver.global.get(reloc.symbol_name.as_str()))
                            && wanted.contains(id)
                            && !is_branch(sec, reloc, target.arch)
                        {
                            excluded.insert(id);
                        }
                    }
                }
            }
        }

        let mut shapes: HashMap<SectionId, Shape<'_>> = HashMap::default();
        unwind_shapes(&resolver, target, &wanted, &mut shapes, &mut excluded);

        let mut names: HashMap<SectionId, &str> = HashMap::default();
        for (f, obj) in objects.iter().enumerate() {
            if !wanted.has_file(f) {
                continue;
            }
            for sym in &obj.symbols {
                let Some(s) = sym.section_index.filter(|_| sym.is_defined) else {
                    continue;
                };
                let id = (f, s);
                if !wanted.contains(id) {
                    continue;
                }
                if sym.sym_type == SymbolType::Function {
                    shapes
                        .entry(id)
                        .or_default()
                        .functions
                        .push((sym.value, sym.size));
                }
                // A COFF section's first symbol is usually the same-named
                // local `.text` section symbol, not the function.
                if sym.binding == SymbolBinding::Global && !sym.name.is_empty() {
                    names.entry(id).or_insert(sym.name.as_str());
                }
            }
        }
        // The layout finds the section that a folded one is an alias of by
        // the first definition of its name.
        let mut first: HashMap<&str, Option<SectionId>> =
            names.values().map(|&name| (name, None)).collect();
        for (f, obj) in objects.iter().enumerate() {
            for sym in &obj.symbols {
                if sym.is_defined
                    && let Some(s) = sym.section_index
                    && let Some(slot) = first.get_mut(sym.name.as_str())
                {
                    slot.get_or_insert((f, s));
                }
            }
        }
        names.retain(|&id, name| first[name] == Some(id));
        for id in order.iter().flat_map(|hash| buckets[hash].iter().copied()) {
            let sec = &objects[id.0].sections[id.1];
            let shape = shapes.entry(id).or_default();
            shape.functions.sort_unstable();
            shape.functions.dedup();
            shape.references = sec
                .relocations
                .iter()
                .map(|reloc| resolver.reference(id, reloc, 0))
                .collect();
        }

        let mut canonical_of: HashMap<SectionId, SectionId> = HashMap::default();
        let mut folds = Vec::new();
        // Once callees are folded, their callers may be equal too.
        for _ in 0..4 {
            let before = folds.len();
            for hash in &order {
                let mut seen: HashMap<&Shape<'_>, Vec<SectionId>> = HashMap::default();
                for &id in &buckets[hash] {
                    if excluded.contains(&id) || canonical_of.contains_key(&id) {
                        continue;
                    }
                    let sec = &objects[id.0].sections[id.1];
                    let twins = seen.entry(&shapes[&id]).or_default();
                    let twin = twins.iter().copied().find(|&(f, s)| {
                        let other = &objects[f].sections[s];
                        other.data == sec.data
                            && other.size == sec.size
                            && other.flags == sec.flags
                            && other.kind == sec.kind
                            && other.alignment >= sec.alignment
                    });
                    if let Some(twin) = twin {
                        canonical_of.insert(id, twin);
                        folds.push((id, names[&twin].to_string()));
                    } else if names.contains_key(&id) {
                        twins.push(id);
                    }
                }
            }
            if folds.len() == before {
                break;
            }
            // A section that was folded later may itself be canonical.
            let resolve = |mut id: SectionId| {
                while let Some(&next) = canonical_of.get(&id) {
                    id = next;
                }
                id
            };
            for shape in shapes.values_mut() {
                for reference in shape
                    .references
                    .iter_mut()
                    .chain(shape.unwind_references.iter_mut())
                {
                    if let Place::In(id, offset) = reference.place {
                        reference.place = Place::In(resolve(id), offset);
                    }
                }
            }
        }
        folds
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relocation::{Relocation, RelocationKind};
    use crate::section::Section;
    use crate::symbol::{Symbol, SymbolBinding, SymbolType};
    use std::path::PathBuf;

    #[test]
    fn test_icf_safe_vs_all_modes() {
        // Create an object with two identical functions `fn_a` (sec 0) and `fn_b` (sec 1)
        // and a data section (sec 2) that takes the address of `fn_b`.
        let mut obj = ObjectFile::new(PathBuf::from("test.o"), crate::target::Target::host(), 0);

        let mut sec0 =
            Section::new_code(".text.fn_a", vec![0xb8, 0x2a, 0x00, 0x00, 0x00, 0xc3], 16);
        sec0.is_live = true;
        let mut sec1 =
            Section::new_code(".text.fn_b", vec![0xb8, 0x2a, 0x00, 0x00, 0x00, 0xc3], 16);
        sec1.is_live = true;
        let mut sec2 = Section::new_data(".data", vec![0; 8], false, 8);
        sec2.is_live = true;
        sec2.relocations.push(Relocation {
            offset: 0,
            symbol_name: "fn_b".to_string(),
            symbol_index: Some(1),
            file_index: Some(0),
            kind: RelocationKind::Absolute64,
            addend: 0,
        });

        obj.add_section(sec0);
        obj.add_section(sec1);
        obj.add_section(sec2);

        obj.add_symbol(Symbol {
            name: "fn_a".to_string(),
            binding: SymbolBinding::Global,
            visibility: crate::symbol::SymbolVisibility::Default,
            sym_type: SymbolType::Function,
            section_index: Some(0),
            value: 0,
            size: 6,
            is_defined: true,
            is_imported: false,
            is_exported: false,
            file_index: Some(0),
            alias_of: None,
            comdat_group: None,
            version: None,
        });
        obj.add_symbol(Symbol {
            name: "fn_b".to_string(),
            binding: SymbolBinding::Global,
            visibility: crate::symbol::SymbolVisibility::Default,
            sym_type: SymbolType::Function,
            section_index: Some(1),
            value: 0,
            size: 6,
            is_defined: true,
            is_imported: false,
            is_exported: false,
            file_index: Some(0),
            alias_of: None,
            comdat_group: None,
            version: None,
        });

        // 1. In Safe mode: fn_b has its address taken in .data, so it must NOT be folded
        let mut objects_safe = vec![obj.clone()];
        let folded_safe = IcfEngine::fold_sections(&mut objects_safe, IcfMode::Safe, false);
        assert_eq!(folded_safe, 0);
        assert!(!objects_safe[0].sections[1].is_folded);

        // 2. In All mode: fn_b is folded despite address-taken status
        let mut objects_all = vec![obj];
        let folded_all = IcfEngine::fold_sections(&mut objects_all, IcfMode::All, false);
        assert_eq!(folded_all, 1);
        assert!(objects_all[0].sections[1].is_folded);
        assert_eq!(
            objects_all[0].sections[1].folded_into.as_deref(),
            Some("fn_a")
        );
    }
}
