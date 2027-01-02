//! Global Symbol Resolution, Weak/Strong precedence, Duplicate detection, and Archive extraction.

use crate::archive::Archive;
use crate::archive::source::MemberData;
use crate::error::{LinkError, LinkResult};
use crate::names::{HashMap, HashSet};
use crate::object::ObjectFile;
use crate::symbol::{Symbol, SymbolBinding, SymbolType, SymbolVisibility};

/// Policy governing unresolved symbol resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndefinedSymbolPolicy {
    /// Emit an explicit link error for any unresolved symbol.
    Error,
    /// Treat unresolved symbol as dynamic import.
    Import,
    /// Treat unresolved symbol as weak undefined (NULL).
    WeakUndefined,
    /// Resolve via native intrinsic generator.
    Intrinsic,
    /// Resolve via declared Adesh runtime symbol.
    RuntimeProvided,
}

/// Global symbol table entry tracking resolution origin.
#[derive(Debug, Clone)]
pub struct ResolvedSymbol {
    pub symbol: Symbol,
    pub defined_in_file_index: usize,
    pub defined_in_sec_index: Option<usize>,
    pub references: Vec<(usize, usize)>, // (file_index, offset)
}

/// Symbol resolution engine.
pub struct SymbolResolver {
    pub table: HashMap<String, ResolvedSymbol>,
    pub undefined: HashSet<String>,
    /// Undefined weak symbols bound to their ABI-defined zero value. The
    /// layout stage uses this set to diagnose only symbols actually referenced
    /// by a retained relocation, not every declaration seen in an object.
    pub weak_undefined_symbols: HashSet<String>,
    /// Symbols routed to a system shared library (`DllImport`). These become
    /// dynamic imports (PLT/GOT + undefined `.dynsym` entries) in dynamic
    /// links, or a loud link error in static links. The routed name is the
    /// symbol name as it appears in the input objects (the C name for normal
    /// ELF inputs).
    pub dynamic_imports: Vec<String>,
    /// Routed dynamic imports that are *data objects* (no function stub may
    /// be synthesized; address-of-imported-data is unsupported).
    pub dynamic_data_imports: HashSet<String>,
    pub policy: UndefinedSymbolPolicy,
    /// Resolver-stage warnings. Weak-undefined diagnostics are deferred to
    /// relocation processing, where unused declarations can be ignored.
    pub warnings: Vec<String>,
}

impl Default for SymbolResolver {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether `name` looks like an LTO/ThinLTO-promoted local symbol:
/// `<mangled>.llvm.<unique-id>` with an all-digit unique id.
fn is_lto_promoted_name(name: &str) -> bool {
    match name.rfind(".llvm.") {
        Some(pos) => {
            let suffix = &name[pos + ".llvm.".len()..];
            !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit())
        }
        None => false,
    }
}

fn has_lto_promoted_locals(resolver: &SymbolResolver) -> bool {
    resolver
        .weak_undefined_symbols
        .iter()
        .any(|name| is_lto_promoted_name(name))
}

/// Base symbol of a Rust-mangled name: everything before the `17h<hash>`
/// disambiguator. Same base = same underlying function identity, regardless
/// of hash/promoted-id spelling.
fn resolver_self_base(name: &str) -> Option<&str> {
    if !name.starts_with("_ZN") && !name.starts_with("_R") {
        return None;
    }
    name.find("17h").map(|pos| &name[..pos])
}

fn find_rust_mangled_candidate<'a>(
    undef_sym: &str,
    index: &'a HashMap<String, Vec<usize>>,
    sorted: &mut Option<Vec<&'a String>>,
) -> Option<(String, &'a Vec<usize>)> {
    if !undef_sym.starts_with("_ZN") && !undef_sym.starts_with("_R") {
        return None;
    }
    // Demangle / extract base symbol signature
    let base_name = if let Some(pos) = undef_sym.find("17h") {
        &undef_sym[..pos]
    } else {
        undef_sym
    };

    // Deterministic candidate choice: multiple archive symbols can share the
    // base (different `17h<hash>` disambiguators across codegen-unit
    // rebuilds), and HashMap iteration order is randomized per process. Pick
    // the lexicographically smallest match so every link binds the same
    // definition.
    let sorted = sorted.get_or_insert_with(|| {
        let mut names: Vec<&String> = index.keys().collect();
        names.sort_unstable();
        names
    });
    let first = sorted.partition_point(|name| name.as_str() < base_name);
    let name = sorted
        .get(first)
        .filter(|name| name.starts_with(base_name))?;
    index.get(*name).map(|v| ((*name).clone(), v))
}

/// The members of `ar` that define `undef_sym`, and the name under which it
/// was found if that is another spelling of a Rust name.
fn archive_candidates<'a, D>(
    ar: &'a Archive<D>,
    undef_sym: &str,
    target: &crate::target::Target,
    sorted: &mut Option<Vec<&'a String>>,
) -> (Option<&'a Vec<usize>>, Option<String>) {
    let candidates = ar.symbol_index.get(undef_sym);
    let candidates = if candidates.is_some() {
        candidates
    } else if target.format == crate::target::ObjectFormat::MachO {
        if let Some(stripped) = undef_sym.strip_prefix('_') {
            ar.symbol_index
                .get(stripped)
                .or_else(|| ar.symbol_index.get(&format!("_{}", stripped)))
        } else {
            ar.symbol_index
                .get(&format!("_{}", undef_sym))
                .or_else(|| ar.symbol_index.get(undef_sym))
        }
    } else if target.arch == crate::target::Arch::X86 {
        let stripped = undef_sym.strip_prefix('_').unwrap_or(undef_sym);
        ar.symbol_index
            .get(stripped)
            .or_else(|| ar.symbol_index.get(&format!("_{}", undef_sym)))
    } else {
        None
    };
    if candidates.is_some() {
        (candidates, None)
    } else if let Some((key, c)) = find_rust_mangled_candidate(undef_sym, &ar.symbol_index, sorted)
    {
        (Some(c), Some(key))
    } else {
        (None, None)
    }
}

fn read_member<D: MemberData>(
    member: &crate::archive::ar::ArchiveMember<D>,
    strip_debug: bool,
    target: &crate::target::Target,
) -> LinkResult<ObjectFile> {
    use crate::object::ObjectReader;
    let bytes = member.data.bytes()?;
    let path = std::path::Path::new(&member.name);
    if strip_debug && bytes.starts_with(b"\x7fELF") {
        return ObjectReader::read_stripped_elf(&bytes, path);
    }
    let object = ObjectReader::read_from_memory(&bytes, path, target, 0)?;
    Ok(prepare_member(object, strip_debug))
}

// Release validated DWARF before a parallel read-ahead batch is queued.
// Otherwise every worker retains all debug relocations until resolution.
fn prepare_member(mut object: ObjectFile, strip_debug: bool) -> ObjectFile {
    if strip_debug && object.target.format == crate::target::ObjectFormat::Elf {
        crate::debug::DebugProcessor::strip_debug_sections(
            std::slice::from_mut(&mut object),
            false,
            true,
        );
    }
    object
}

impl SymbolResolver {
    /// The names under which `name` may be known.
    fn macho_symbol_aliases(name: &str, target: &crate::target::Target) -> Vec<String> {
        if target.format != crate::target::ObjectFormat::MachO {
            return vec![name.to_string()];
        }
        if let Some(stripped) = name.strip_prefix('_')
            && !stripped.is_empty()
        {
            return vec![name.to_string(), stripped.to_string()];
        }
        vec![name.to_string(), format!("_{}", name)]
    }

    pub fn new() -> Self {
        Self {
            table: HashMap::default(),
            undefined: HashSet::default(),
            weak_undefined_symbols: HashSet::default(),
            dynamic_imports: Vec::new(),
            dynamic_data_imports: HashSet::default(),
            policy: UndefinedSymbolPolicy::Error,
            warnings: Vec::new(),
        }
    }

    pub fn with_policy(policy: UndefinedSymbolPolicy) -> Self {
        Self {
            table: HashMap::default(),
            undefined: HashSet::default(),
            weak_undefined_symbols: HashSet::default(),
            dynamic_imports: Vec::new(),
            dynamic_data_imports: HashSet::default(),
            policy,
            warnings: Vec::new(),
        }
    }

    /// Ingest symbols from object files and resolve them using the default target.
    pub fn resolve(
        &mut self,
        objects: &mut Vec<ObjectFile>,
        archives: &[Archive],
    ) -> LinkResult<()> {
        self.resolve_with_target(objects, archives, &crate::target::Target::host())
    }

    /// Ingest symbols from object files and resolve them for a specified target.
    pub fn resolve_with_target(
        &mut self,
        objects: &mut Vec<ObjectFile>,
        archives: &[Archive],
        target: &crate::target::Target,
    ) -> LinkResult<()> {
        self.resolve_members(objects, archives, target, false)
    }

    pub(crate) fn resolve_members<D: MemberData + Sync>(
        &mut self,
        objects: &mut Vec<ObjectFile>,
        archives: &[Archive<D>],
        target: &crate::target::Target,
        strip_debug: bool,
    ) -> LinkResult<()> {
        // 1. Initial pass: Ingest all explicitly provided object files
        for obj in objects.iter() {
            self.ingest_object(obj, target)?;
        }

        // 2. Archive resolution loop: Extract required members until fixed point
        let mut progress = true;
        // Keyed by (archive index, member index) so the fixed-point loop does
        // not allocate a PathBuf per lookup.
        let mut extracted_members: HashSet<(usize, usize)> = HashSet::default();
        let mut sorted_names: Vec<Option<Vec<&String>>> = archives.iter().map(|_| None).collect();
        // Members read ahead of time. Only those that the loop below extracts
        // are used, so the order of extraction stays the same.
        let mut read_ahead: HashMap<(usize, usize), LinkResult<ObjectFile>> = HashMap::default();
        while progress && (!self.undefined.is_empty() || has_lto_promoted_locals(self)) {
            progress = false;
            for (ar_idx, ar) in archives.iter().enumerate() {
                let mut current_undef: Vec<String> = self.undefined.iter().cloned().collect();
                // LTO-promoted locals: ThinLTO renames compiler-internal
                // symbols to `<mangled>.llvm.<unique-id>` and references them
                // as *weak* externals from other codegen units of the same
                // crate. Weak references normally never pull archive members,
                // but a promoted local has no other definition — if its
                // defining member is not selected, the reference stays
                // weak-undefined and live calls trap at runtime. Treat these
                // names as extraction candidates too.
                for name in self
                    .weak_undefined_symbols
                    .iter()
                    .filter(|n| is_lto_promoted_name(n))
                    .cloned()
                    .collect::<Vec<String>>()
                {
                    // The weak-undefined placeholder records `is_defined: true`
                    // with no backing section; only a section-backed definition
                    // counts as resolved.
                    let resolved_to_definition = self
                        .table
                        .get(&name)
                        .map(|r| r.symbol.section_index.is_some())
                        .unwrap_or(false);
                    if !resolved_to_definition {
                        current_undef.push(name);
                    }
                }
                current_undef.sort();
                current_undef.dedup();
                if crate::parallel::threads() > 1 {
                    let mut wanted = Vec::new();
                    let mut seen = HashSet::default();
                    for undef_sym in &current_undef {
                        let (candidates, _) =
                            archive_candidates(ar, undef_sym, target, &mut sorted_names[ar_idx]);
                        if let Some(&m_idx) = candidates.and_then(|candidates| {
                            candidates.iter().find(|&&idx| {
                                idx < ar.members.len()
                                    && !extracted_members.contains(&(ar_idx, idx))
                            })
                        }) && ar.members[m_idx].obj.is_none()
                            && !read_ahead.contains_key(&(ar_idx, m_idx))
                            && seen.insert(m_idx)
                        {
                            wanted.push(m_idx);
                        }
                    }
                    let bytes: usize = wanted.iter().map(|&m_idx| ar.members[m_idx].size).sum();
                    if wanted.len() > 1 && bytes >= 64 * 1024 {
                        let read = crate::parallel::map(&wanted, |&m_idx| {
                            read_member(&ar.members[m_idx], strip_debug, target)
                        });
                        for (m_idx, object) in wanted.into_iter().zip(read) {
                            read_ahead.insert((ar_idx, m_idx), object);
                        }
                    }
                }
                for undef_sym in current_undef {
                    let is_promoted_local =
                        is_lto_promoted_name(&undef_sym) && !self.undefined.contains(&undef_sym);
                    if !self.undefined.contains(&undef_sym) && !is_promoted_local {
                        continue;
                    }
                    let (candidates, matched_key) =
                        archive_candidates(ar, &undef_sym, target, &mut sorted_names[ar_idx]);
                    if let Some(candidates) = candidates {
                        // A COFF archive can contain several COMDAT
                        // definitions with the same name. If one candidate
                        // was extracted for another symbol, try another
                        // defining member instead of abandoning this symbol.
                        if let Some(&m_idx) = candidates.iter().find(|&&idx| {
                            idx < ar.members.len() && !extracted_members.contains(&(ar_idx, idx))
                        }) {
                            extracted_members.insert((ar_idx, m_idx));
                            let member = &ar.members[m_idx];
                            let mut member_obj = if let Some(ref o) = member.obj {
                                prepare_member(o.clone(), strip_debug)
                            } else if let Some(object) = read_ahead.remove(&(ar_idx, m_idx)) {
                                object?
                            } else {
                                read_member(member, strip_debug, target)?
                            };
                            // Archive members are pre-parsed with a
                            // placeholder file index; every embedded
                            // (file, index) pair must be re-stamped to the
                            // slot this member now occupies, or precise
                            // relocation resolution consults the wrong object.
                            member_obj.reassign_file_index(objects.len());
                            member_obj.is_archive_member = true;
                            member_obj.archive_name = Some(ar.path.display().to_string());
                            self.ingest_object(&member_obj, target)?;
                            if let Some(ref key) = matched_key
                                && let Some(resolved) = self.table.get(key).cloned()
                            {
                                self.table.insert(undef_sym.clone(), resolved);
                                self.undefined.remove(&undef_sym);
                                self.weak_undefined_symbols.remove(&undef_sym);
                            }
                            objects.push(member_obj);
                            progress = true;
                        }
                    }
                }
            }
        }

        // 2b. Rebind Rust-mangled symbols whose exact definition is missing
        //     onto a section-backed definition of the same base symbol.
        //     ThinLTO-promoted locals (`<mangled>17h<hash>.llvm.<id>`) get
        //     fresh hashes and unique ids across codegen-unit rebuilds, so
        //     archive members reference hash spellings that no object
        //     defines; they are all the same underlying function.
        let unbound: Vec<String> = self
            .table
            .iter()
            .filter(|(key, resolved)| {
                resolved.symbol.section_index.is_none()
                    && !resolved.symbol.is_imported
                    && resolver_self_base(key).is_some()
            })
            .map(|(key, _)| key.clone())
            .collect();
        if !unbound.is_empty() {
            // The largest name of each base, so that every link agrees.
            let mut definitions: HashMap<&str, &String> = HashMap::default();
            for (key, resolved) in &self.table {
                if resolved.symbol.section_index.is_some()
                    && let Some(base) = resolver_self_base(key)
                {
                    let largest = definitions.entry(base).or_insert(key);
                    if key > *largest {
                        *largest = key;
                    }
                }
            }
            let rebound: Vec<(String, ResolvedSymbol)> = unbound
                .into_iter()
                .filter_map(|key| {
                    let definition = definitions.get(resolver_self_base(&key)?)?;
                    Some((key, self.table.get(*definition)?.clone()))
                })
                .collect();
            for (key, definition) in rebound {
                self.undefined.remove(&key);
                self.weak_undefined_symbols.remove(&key);
                if let Some(entry) = self.table.get_mut(&key) {
                    entry.symbol = definition.symbol;
                    entry.defined_in_file_index = definition.defined_in_file_index;
                    entry.defined_in_sec_index = definition.defined_in_sec_index;
                }
            }
        }

        // 3. Classify remaining undefined symbols using the OS API Router.
        //    The router checks the actual target platform and routes each symbol to the
        //    correct system DLL, intrinsic generator, or marks it as a hard undefined error.
        //
        //    WASM is different: an object's undefined function/global/table
        //    symbols are the host imports it declared in its import section, and
        //    the module writer emits them as such. They are resolved here so the
        //    OS router never sees them. Undefined *data* symbols are excluded
        //    (the reader does not mark them imported): they can only be
        //    satisfied by a definition in another input.
        let wasm_imports: HashMap<String, SymbolType> =
            if target.format == crate::target::ObjectFormat::Wasm {
                objects
                    .iter()
                    .flat_map(|object| object.symbols.iter())
                    .filter(|symbol| symbol.is_imported)
                    .map(|symbol| (symbol.name.clone(), symbol.sym_type))
                    .collect()
            } else {
                HashMap::default()
            };
        // Imports are written in this order, which must be the same in each link.
        let mut remaining_undef: Vec<String> = self.undefined.iter().cloned().collect();
        remaining_undef.sort_unstable();
        for undef in remaining_undef {
            use crate::os_router::{OsApiRouter, SymbolRoute};

            if let Some(sym_type) = wasm_imports.get(&undef).copied() {
                self.undefined.remove(&undef);
                self.table.insert(
                    undef.clone(),
                    ResolvedSymbol {
                        symbol: Symbol {
                            name: undef,
                            binding: SymbolBinding::Global,
                            visibility: SymbolVisibility::Default,
                            sym_type,
                            section_index: None,
                            value: 0,
                            size: 0,
                            is_defined: true,
                            is_imported: true,
                            is_exported: false,
                            file_index: Some(0),
                            alias_of: None,
                            comdat_group: None,
                            version: None,
                        },
                        defined_in_file_index: 0,
                        defined_in_sec_index: None,
                        references: Vec::new(),
                    },
                );
                continue;
            }

            // An undefined symbol with an empty name carries no identity: no
            // other object can ever define it, so it must not fail the link.
            // Bind it to the weak-undefined NULL value (the layout engine
            // routes code references to a trap stub, data references to 0).
            if undef.is_empty() {
                self.bind_weak_undefined(&undef);
                continue;
            }

            let route = if (matches!(
                target.format,
                crate::target::ObjectFormat::DosCom | crate::target::ObjectFormat::DosMz
            ) && crate::dos::is_dos_runtime_helper(&undef))
                || (target.arch == crate::target::Arch::Avr
                    && crate::avr::is_avr_runtime_helper(&undef))
                || (target.arch == crate::target::Arch::Dsp56000
                    && crate::dsp56k::is_dsp56k_runtime_helper(&undef))
            {
                SymbolRoute::LinkerSynthesized
            } else {
                OsApiRouter::classify(&undef, target)
            };

            match route {
                SymbolRoute::InternalRuntime => {
                    // Dead Rust/Adesh internal — bind as weak undefined (NULL)
                    self.bind_weak_undefined(&undef);
                }
                SymbolRoute::Intrinsic => {
                    // Will be code-generated in Step 4.1 of linker.rs
                    self.undefined.remove(&undef);
                    self.table.insert(
                        undef.clone(),
                        ResolvedSymbol {
                            symbol: Symbol {
                                name: undef,
                                binding: SymbolBinding::Global,
                                visibility: crate::symbol::SymbolVisibility::Default,
                                sym_type: crate::symbol::SymbolType::Function,
                                section_index: None,
                                value: 0,
                                size: 0,
                                is_defined: true,
                                is_imported: false,
                                is_exported: false,
                                file_index: Some(0),
                                alias_of: None,
                                comdat_group: None,
                                version: None,
                            },
                            defined_in_file_index: 0,
                            defined_in_sec_index: None,
                            references: Vec::new(),
                        },
                    );
                }
                SymbolRoute::LinkerSynthesized | SymbolRoute::CrtStartup => {
                    // Will be synthesized in Step 4.1 of linker.rs
                    self.undefined.remove(&undef);
                    self.table.insert(
                        undef.clone(),
                        ResolvedSymbol {
                            symbol: Symbol {
                                name: undef,
                                binding: SymbolBinding::Global,
                                visibility: crate::symbol::SymbolVisibility::Default,
                                sym_type: crate::symbol::SymbolType::Function,
                                section_index: None,
                                value: 0,
                                size: 0,
                                is_defined: true,
                                is_imported: false,
                                is_exported: false,
                                file_index: Some(0),
                                alias_of: None,
                                comdat_group: None,
                                version: None,
                            },
                            defined_in_file_index: 0,
                            defined_in_sec_index: None,
                            references: Vec::new(),
                        },
                    );
                }
                SymbolRoute::DllImport {
                    dll,
                    ref name,
                    is_data,
                } => {
                    // System shared-library import — mark as imported so the
                    // emitter puts it in the dynamic import set. Data objects
                    // are recorded as `Object` so no code stub is ever
                    // synthesized for them and the layout stage can reject
                    // absolute (address-of) references loudly.
                    self.undefined.remove(&undef);
                    let sym_name = name.clone();
                    if !self.dynamic_imports.contains(&undef) {
                        self.dynamic_imports.push(undef.clone());
                    }
                    if is_data {
                        self.dynamic_data_imports.insert(undef.clone());
                    }
                    self.table.insert(
                        undef.clone(),
                        ResolvedSymbol {
                            symbol: Symbol {
                                name: undef.clone(),
                                binding: SymbolBinding::Global,
                                visibility: crate::symbol::SymbolVisibility::Default,
                                sym_type: if is_data {
                                    crate::symbol::SymbolType::Object
                                } else {
                                    crate::symbol::SymbolType::Function
                                },
                                section_index: None,
                                value: 0,
                                size: 0,
                                is_defined: true,
                                is_imported: true,
                                is_exported: false,
                                file_index: Some(0),
                                alias_of: None,
                                comdat_group: None,
                                version: None,
                            },
                            defined_in_file_index: 0,
                            defined_in_sec_index: None,
                            references: Vec::new(),
                        },
                    );
                    // Data imports have no function stub; nothing else to
                    // register for them beyond the primary symbol record.
                    if is_data {
                        continue;
                    }
                    // Also store the clean name variant with the DLL tag in the table
                    // so Step 9 can look it up directly
                    let imp_name = format!("__imp_{}", sym_name);
                    if !self.table.contains_key(&imp_name) {
                        self.table.insert(
                            imp_name.clone(),
                            ResolvedSymbol {
                                symbol: Symbol {
                                    name: imp_name,
                                    binding: SymbolBinding::Global,
                                    visibility: crate::symbol::SymbolVisibility::Default,
                                    sym_type: crate::symbol::SymbolType::Object,
                                    section_index: None,
                                    value: 0,
                                    size: 8,
                                    is_defined: true,
                                    is_imported: true,
                                    is_exported: false,
                                    file_index: Some(0),
                                    alias_of: None,
                                    comdat_group: None,
                                    version: None,
                                },
                                defined_in_file_index: 0,
                                defined_in_sec_index: None,
                                references: Vec::new(),
                            },
                        );
                    }
                    let _ = dll; // dll routing is done in Step 9 via OsApiRouter::windows_dll_for
                }
                SymbolRoute::Undefined => {
                    // Remains in self.undefined — will be caught in Step 4 below
                }
            }
        }

        // 4. Final verification of remaining undefined symbols
        if !self.undefined.is_empty() {
            // Under the explicit `WeakUndefined` policy every remaining
            // unresolved symbol is bound to NULL (the ABI-defined value of a
            // weak reference) instead of failing the link.
            if self.policy == UndefinedSymbolPolicy::WeakUndefined {
                let remaining: Vec<String> = self.undefined.drain().collect();
                for name in remaining {
                    self.bind_weak_undefined(&name);
                }
                return Ok(());
            }

            // Report every undefined symbol, not an arbitrary first pick.
            // The undefined set iterates in nondeterministic hash order, so
            // a first-pick report hides the full repair surface behind
            // whichever symbol the set yields first and forces one
            // fix-compile cycle per missing symbol.
            let mut missing: Vec<String> = self.undefined.iter().cloned().collect();
            missing.sort();
            missing.dedup();

            // First referencing relocation per symbol (for the notes).
            let mut first_ref: HashMap<&str, (&str, u64)> = HashMap::default();
            for obj in objects.iter() {
                let obj_name = obj.path.to_str().unwrap_or("input object");
                for sec in &obj.sections {
                    for r in &sec.relocations {
                        if self.undefined.contains(&r.symbol_name)
                            && !first_ref.contains_key(r.symbol_name.as_str())
                        {
                            first_ref.insert(r.symbol_name.as_str(), (obj_name, r.offset));
                        }
                    }
                }
            }

            let first_undef = missing.first().unwrap().clone();
            let (ref_file, ref_offset) = first_ref
                .get(first_undef.as_str())
                .cloned()
                .unwrap_or(("input object", 0));
            let mut err =
                LinkError::undefined_symbol(first_undef, ref_file, None, Some(ref_offset));
            if missing.len() > 1 {
                let rest: Vec<String> = missing[1..]
                    .iter()
                    .map(|name| match first_ref.get(name.as_str()) {
                        Some((file, offset)) => {
                            format!("`{}` (referenced in {} at 0x{:x})", name, file, offset)
                        }
                        None => format!("`{}`", name),
                    })
                    .collect();
                err = err.with_note(format!(
                    "also undefined ({}): {}",
                    missing.len() - 1,
                    rest.join(", ")
                ));
            }
            return Err(err);
        }

        Ok(())
    }

    fn ingest_object(
        &mut self,
        obj: &ObjectFile,
        target: &crate::target::Target,
    ) -> LinkResult<()> {
        for sym in &obj.symbols {
            if sym.is_local() || sym.name.is_empty() {
                continue;
            }
            let aliases = Self::macho_symbol_aliases(&sym.name, target);

            if sym.is_defined {
                // Without other spellings, one search of the table is enough.
                let existing_key = (aliases.iter())
                    .filter(|_| aliases.len() > 1)
                    .find(|k| self.table.contains_key(k.as_str()))
                    .unwrap_or(&sym.name);
                if let Some(existing) = self.table.get_mut(existing_key) {
                    if existing.symbol.is_defined {
                        // A weak-undefined placeholder (bound to NULL earlier)
                        // is not a real definition: a real one replaces it.
                        let is_weak_zero_placeholder = existing.symbol.section_index.is_none()
                            && existing.symbol.binding == SymbolBinding::Weak
                            && existing.symbol.sym_type != SymbolType::Common;
                        if is_weak_zero_placeholder {
                            existing.symbol = sym.clone();
                            existing.defined_in_file_index = obj.file_index;
                            existing.defined_in_sec_index = sym.section_index;
                            for alias in &aliases {
                                self.weak_undefined_symbols.remove(alias);
                            }
                            continue;
                        }

                        // Tentative definitions (COMMON blocks) are never a
                        // duplicate-symbol conflict. A real definition wins;
                        // among several common blocks the first one wins
                        // (matching the first-seen-wins .bss allocation in
                        // the layout engine).
                        if sym.sym_type == SymbolType::Common {
                            continue;
                        }
                        if existing.symbol.sym_type == SymbolType::Common {
                            existing.symbol = sym.clone();
                            existing.defined_in_file_index = obj.file_index;
                            existing.defined_in_sec_index = sym.section_index;
                            continue;
                        }

                        if existing.symbol.binding == SymbolBinding::Global
                            && sym.binding == SymbolBinding::Global
                        {
                            // Check COMDAT / compiler-generated constant deduplication
                            let is_dedup_constant = sym.name.starts_with("__xmm@")
                                || sym.name.starts_with("__real@")
                                || sym.name.starts_with("__mask@")
                                || sym.name.starts_with("__ymm@")
                                || sym.name.starts_with("__zmm@")
                                || sym.name.starts_with(".refptr.")
                                || obj.is_archive_member
                                || (sym.comdat_group.is_some()
                                    && sym.comdat_group == existing.symbol.comdat_group);

                            if is_dedup_constant {
                                continue;
                            }
                            let first_file = format!("object #{}", existing.defined_in_file_index);
                            return Err(LinkError::duplicate_symbol(
                                &sym.name,
                                first_file,
                                obj.display_name(),
                            ));
                        } else if existing.symbol.binding == SymbolBinding::Weak
                            && sym.binding == SymbolBinding::Global
                        {
                            // Strong symbol overrides existing weak
                            existing.symbol = sym.clone();
                            existing.defined_in_file_index = obj.file_index;
                            existing.defined_in_sec_index = sym.section_index;
                        }
                    } else {
                        // Resolves previously undefined symbol
                        existing.symbol = sym.clone();
                        existing.defined_in_file_index = obj.file_index;
                        existing.defined_in_sec_index = sym.section_index;
                        for alias in &aliases {
                            self.undefined.remove(alias);
                        }
                    }
                } else {
                    self.table.insert(
                        sym.name.clone(),
                        ResolvedSymbol {
                            symbol: sym.clone(),
                            defined_in_file_index: obj.file_index,
                            defined_in_sec_index: sym.section_index,
                            references: Vec::new(),
                        },
                    );
                    for alias in &aliases {
                        self.undefined.remove(alias);
                    }
                }
                // The name itself is in the table by now.
                if aliases.len() == 1 {
                    continue;
                }
                for alias in aliases {
                    self.table.entry(alias).or_insert_with(|| ResolvedSymbol {
                        symbol: sym.clone(),
                        defined_in_file_index: obj.file_index,
                        defined_in_sec_index: sym.section_index,
                        references: Vec::new(),
                    });
                }
            } else if sym.binding == SymbolBinding::Weak {
                // An undefined weak symbol has the ABI-defined value NULL in
                // ELF (`SHN_UNDEF` + `STB_WEAK`) and COFF
                // (`IMAGE_SYM_CLASS_WEAK_EXTERNAL`, section 0). It must bind
                // to address 0, never fail the link.
                self.bind_weak_undefined(&sym.name);
            } else {
                // Undefined symbol reference
                if !aliases.iter().any(|a| self.table.contains_key(a)) {
                    self.undefined.insert(sym.name.clone());
                }
            }
        }

        // Check relocations for symbol references. Many relocations name the
        // same symbol, so a symbol of the object is looked up only once.
        let mut checked = vec![false; obj.symbols.len()];
        let mut defined_names: Option<HashSet<&str>> = None;
        for r in obj.sections.iter().flat_map(|sec| &sec.relocations) {
            let name = r.symbol_name.as_str();
            if name.is_empty() {
                continue;
            }
            if let Some(index) = r.symbol_index
                && let Some(sym) = obj.symbols.get(index)
                && sym.name == name
                && (sym.is_defined || std::mem::replace(&mut checked[index], true))
            {
                continue;
            }
            let is_known = Self::macho_symbol_aliases(name, target)
                .iter()
                .any(|a| self.table.contains_key(a))
                || self.undefined.contains(name)
                || defined_names
                    .get_or_insert_with(|| {
                        let defined = obj.symbols.iter().filter(|s| s.is_defined);
                        defined.map(|s| s.name.as_str()).collect()
                    })
                    .contains(name);
            if !is_known {
                self.undefined.insert(name.to_string());
            }
        }

        Ok(())
    }

    pub fn lookup(&self, name: &str) -> Option<&ResolvedSymbol> {
        self.table.get(name)
    }

    /// Bind an undefined weak symbol to address 0.
    ///
    /// This is the ABI-defined value of a weak reference: ELF encodes it as
    /// `SHN_UNDEF` with `STB_WEAK`, COFF as `IMAGE_SYM_CLASS_WEAK_EXTERNAL`
    /// with section number 0. The link must not fail, but the binding is
    /// recorded separately so layout can diagnose only retained relocations
    /// that actually use the weak symbol.
    fn bind_weak_undefined(&mut self, name: &str) {
        if self.table.contains_key(name) {
            return;
        }
        self.undefined.remove(name);
        self.table.insert(
            name.to_string(),
            ResolvedSymbol {
                symbol: Symbol {
                    name: name.to_string(),
                    binding: SymbolBinding::Weak,
                    visibility: SymbolVisibility::Hidden,
                    sym_type: SymbolType::Function,
                    section_index: None,
                    value: 0,
                    size: 0,
                    is_defined: true,
                    is_imported: false,
                    is_exported: false,
                    file_index: Some(0),
                    alias_of: None,
                    comdat_group: None,
                    version: None,
                },
                defined_in_file_index: 0,
                defined_in_sec_index: None,
                references: Vec::new(),
            },
        );
        self.weak_undefined_symbols.insert(name.to_string());
    }
}
