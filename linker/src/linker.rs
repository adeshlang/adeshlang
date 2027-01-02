//! Central Linker pipeline driver and orchestrator.

use crate::archive::Archive;
use crate::archive::source::{ArchiveFile, InputFile, Member, Source};
use crate::config::{BuildIdStyle, LinkConfig, LtoMode};
use crate::context::LinkContext;
use crate::debug::DebugProcessor;
use crate::elf::ElfWriter;
use crate::error::{ErrorCode, LinkError, LinkResult};
use crate::gc::GarbageCollector;
use crate::hash::Sha256;
use crate::icf::IcfEngine;
use crate::macho::MachOWriter;
use crate::map::LinkMapGenerator;
use crate::object::ObjectReader;
use crate::pe::writer::PeWriter;
use crate::target::ObjectFormat;
use crate::wasm::WasmWriter;
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::time::Instant;

fn hashed_library_candidates(search_dir: &Path, lib_name: &str) -> Vec<PathBuf> {
    let prefixes = [format!("{lib_name}-"), format!("lib{lib_name}-")];
    let mut candidates: Vec<_> = std::fs::read_dir(search_dir)
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                return false;
            };
            let has_hashed_name = prefixes.iter().any(|prefix| name.starts_with(prefix));
            let is_archive = matches!(
                path.extension().and_then(|extension| extension.to_str()),
                Some("lib" | "a" | "rlib")
            );
            has_hashed_name && is_archive
        })
        .collect();
    candidates.sort_by_key(|path| {
        std::cmp::Reverse(
            path.metadata()
                .and_then(|metadata| metadata.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH),
        )
    });
    candidates
}

/// Start of the error for a static link whose inputs use the C library.
pub(crate) const NEEDS_C_LIBRARY: &str = "undefined symbol(s) in static link";

/// An input file after it was read.
enum Input<'a> {
    Object(Box<crate::object::ObjectFile>),
    Archive(Archive<Member<'a>>),
}

fn read_input(path: &Path, incremental: bool) -> LinkResult<InputFile> {
    InputFile::open(path, incremental).map_err(|e| {
        LinkError::new(
            ErrorCode::IoError,
            format!("cannot read file `{}`: {}", path.display(), e),
        )
    })
}

fn file_archive(
    path: &Path,
    file: &std::sync::Arc<ArchiveFile>,
    target: &crate::target::Target,
) -> LinkResult<Archive<Member<'static>>> {
    Archive::parse_members(Source::File(file), path, target, |start, len| {
        Member::File(file.clone(), start, len)
    })
}

fn parse_input<'a>(
    path: &Path,
    input: &'a InputFile,
    target: &crate::target::Target,
    file_index: usize,
) -> LinkResult<Input<'a>> {
    let bytes = match input {
        InputFile::Archive(file) => return file_archive(path, file, target).map(Input::Archive),
        InputFile::Bytes(bytes) if input.is_archive() => {
            return Archive::parse_members(Source::Bytes(bytes), path, target, |start, len| {
                Member::Memory(Cow::Borrowed(&bytes[start..start + len]))
            })
            .map(Input::Archive);
        }
        InputFile::Bytes(bytes) => bytes.as_slice(),
    };
    if bytes.starts_with(adesh_object::bundle::BUNDLE_MAGIC) {
        let bundle = adesh_object::bundle::AdobBundle::read(bytes).map_err(|e| {
            LinkError::new(
                ErrorCode::InvalidObject,
                format!("invalid ADOB bundle `{}`: {}", path.display(), e),
            )
        })?;
        let matching = bundle
            .entries
            .iter()
            .find(|e| {
                let arch_ok = matches!(
                    (&e.target.architecture, target.arch),
                    (
                        adesh_object::Architecture::X86_64,
                        crate::target::Arch::X86_64
                    ) | (
                        adesh_object::Architecture::AArch64,
                        crate::target::Arch::AArch64
                    ) | (
                        adesh_object::Architecture::RiscV64,
                        crate::target::Arch::Riscv64
                    ) | (adesh_object::Architecture::X86, crate::target::Arch::X86)
                        | (adesh_object::Architecture::Arm, crate::target::Arch::Arm)
                        | (
                            adesh_object::Architecture::RiscV32,
                            crate::target::Arch::Riscv32
                        )
                        | (
                            adesh_object::Architecture::Wasm32,
                            crate::target::Arch::Wasm32
                        )
                        | (
                            adesh_object::Architecture::Wasm64,
                            crate::target::Arch::Wasm64
                        )
                );
                let os_ok = matches!(
                    (&e.target.operating_system, target.os),
                    (
                        adesh_object::OperatingSystem::Linux,
                        crate::target::Os::Linux
                    ) | (
                        adesh_object::OperatingSystem::Windows,
                        crate::target::Os::Windows
                    ) | (
                        adesh_object::OperatingSystem::MacOS,
                        crate::target::Os::MacOS
                    ) | (adesh_object::OperatingSystem::None, crate::target::Os::None)
                );
                arch_ok && os_ok
            })
            .ok_or_else(|| {
                LinkError::new(
                    ErrorCode::ArchitectureMismatch,
                    format!(
                        "ADOB bundle `{}` does not contain an entry for target `{}/{}`",
                        path.display(),
                        target.arch.as_str(),
                        target.os.as_str()
                    ),
                )
            })?;
        let obj_bytes = adesh_object::AdobWriter::write(&matching.object).map_err(|e| {
            LinkError::new(
                ErrorCode::InvalidObject,
                format!("failed to encode bundle entry `{}`: {}", path.display(), e),
            )
        })?;
        let obj = ObjectReader::read_from_memory(&obj_bytes, path, target, file_index)?;
        return Ok(Input::Object(Box::new(obj)));
    }
    ObjectReader::read_from_memory(bytes, path, target, file_index)
        .map(|obj| Input::Object(Box::new(obj)))
}

pub struct Linker;

impl Linker {
    /// Execute the complete linking pipeline for the provided input files and configuration.
    pub fn link(input_paths: &[PathBuf], config: LinkConfig) -> LinkResult<()> {
        Self::link_preloaded(input_paths, Vec::new(), config)
    }

    /// Like [`Linker::link`], with the contents of some inputs already read.
    pub fn link_preloaded(
        input_paths: &[PathBuf],
        preloaded: Vec<(PathBuf, Vec<u8>)>,
        config: LinkConfig,
    ) -> LinkResult<()> {
        crate::parallel::with_threads(config.threads, || {
            Self::run(input_paths, preloaded, config, false)
        })
    }

    /// Like [`Linker::link`], but link dynamically if the inputs need the C
    /// library.
    pub(crate) fn link_or_dynamic(input_paths: &[PathBuf], config: LinkConfig) -> LinkResult<()> {
        crate::parallel::with_threads(config.threads, || {
            Self::run(input_paths, Vec::new(), config, true)
        })
    }

    fn run(
        input_paths: &[PathBuf],
        mut preloaded: Vec<(PathBuf, Vec<u8>)>,
        config: LinkConfig,
        dynamic_if_needed: bool,
    ) -> LinkResult<()> {
        let start_time = Instant::now();

        if input_paths.is_empty() {
            return Err(LinkError::new(
                ErrorCode::InvalidObject,
                "no input object files or archives specified for linking",
            )
            .with_suggestion("Pass at least one object file (e.g. `adeshlink main.o -o app`)"));
        }

        let mut config = config;
        if config.shared && config.target.format == ObjectFormat::MachO {
            config.target.image_base = 0;
        }
        if config.lto != LtoMode::Off {
            // Whole-program Link-Time Optimization (LTO):
            // Activate whole-program section GC, aggressive ICF, and symbol stripping to minimize binary size.
            config.gc_sections = true;
            config.icf = crate::config::IcfMode::All;
            config.strip_symbols = true;
            config.strip_debug = true;
        }

        let mut ctx = LinkContext::new(config);

        // 1. Ingest input files (objects and archives). Each is read once.
        let mut inputs = Vec::with_capacity(input_paths.len());
        let mut unreadable = None;
        for path in input_paths {
            let bytes = match preloaded.iter().position(|(p, _)| p == path) {
                Some(index) => Ok(InputFile::Bytes(preloaded.swap_remove(index).1)),
                None => read_input(path, ctx.config.incremental),
            };
            match bytes {
                Ok(bytes) => inputs.push((path.as_path(), bytes)),
                Err(error) => {
                    unreadable = Some(error);
                    break;
                }
            }
        }
        let mut cache = if unreadable.is_none() && ctx.config.incremental {
            let cache_inputs = inputs
                .iter()
                .map(|(path, input)| match input {
                    InputFile::Bytes(bytes) => Some((*path, bytes.as_slice())),
                    InputFile::Archive(_) => None,
                })
                .collect::<Option<Vec<_>>>();
            cache_inputs.and_then(|files| {
                crate::incremental::OutputCache::new(&ctx.config, &files, dynamic_if_needed)
            })
        } else {
            None
        };
        let target = &ctx.config.target;
        let mut file_index = 0;
        let numbered: Vec<_> = inputs
            .iter()
            .map(|(path, bytes)| {
                let index = file_index;
                if !bytes.is_archive() {
                    file_index += 1;
                }
                (*path, bytes, index)
            })
            .collect();
        let parsed = crate::parallel::map(&numbered, |&(path, bytes, index)| {
            parse_input(path, bytes, target, index)
        });
        let mut archives = Vec::new();
        for input in parsed {
            match input? {
                Input::Archive(archive) => archives.push(archive),
                Input::Object(obj) => ctx.objects.push(*obj),
            }
        }
        if let Some(error) = unreadable {
            return Err(error);
        }

        // Ingest library flags (-L / -l) and default search paths
        let mut search_paths = ctx.config.library_search_paths.clone();
        if let Ok(cwd) = std::env::current_dir() {
            let profile_order = if cfg!(debug_assertions) {
                ["debug", "release"]
            } else {
                ["release", "debug"]
            };
            for profile in profile_order {
                let profile_dir = cwd.join("target").join(profile);
                search_paths.push(profile_dir.clone());
                search_paths.push(profile_dir.join("deps"));
                if let Ok(entries) = std::fs::read_dir(profile_dir.join("build")) {
                    for entry in entries.flatten() {
                        let out_dir = entry.path().join("out");
                        if out_dir.exists() {
                            search_paths.push(out_dir);
                        }
                    }
                }
            }
            search_paths.push(cwd.join("lib"));
            search_paths.push(cwd.clone());
        }
        if let Ok(exe_path) = std::env::current_exe()
            && let Some(parent) = exe_path.parent()
        {
            search_paths.push(parent.to_path_buf());
            search_paths.push(parent.join("lib"));
            if let Some(grandparent) = parent.parent() {
                search_paths.push(grandparent.join("lib"));
                search_paths.push(grandparent.join("target").join("debug"));
                search_paths.push(grandparent.join("target").join("release"));
            }
        }

        let runtime_provided = archives.iter().any(|archive| {
            let stem = archive
                .path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("");
            ["adesh_runtime", "libadesh_runtime"]
                .iter()
                .any(|name| stem == *name || stem.starts_with(&format!("{name}-")))
        });
        let host = crate::target::Target::host();
        let is_host = ctx.config.target.arch == host.arch
            && ctx.config.target.os == host.os
            && ctx.config.target.abi == host.abi
            && ctx.config.target.libc_flavor == host.libc_flavor;
        let mut requested_libs = ctx.config.libraries.clone();
        if runtime_provided {
            requested_libs.retain(|name| name != "adesh_runtime");
        } else if is_host && !requested_libs.iter().any(|s| s == "adesh_runtime") {
            // A cross link must supply its target runtime, not discover one in
            // the host's Cargo output. Nor may a second runtime fill holes in
            // an archive already supplied explicitly by the compiler.
            requested_libs.push("adesh_runtime".to_string());
        }

        for lib_name in &requested_libs {
            let mut all_candidates = Vec::new();
            let library_paths = if lib_name == "adesh_runtime" && !is_host {
                &ctx.config.library_search_paths
            } else {
                &search_paths
            };
            for search_dir in library_paths {
                let unhashed = [
                    search_dir.join(format!("lib{}.a", lib_name)),
                    search_dir.join(format!("{}.lib", lib_name)),
                    search_dir.join(format!("lib{}.rlib", lib_name)),
                    search_dir.join(format!("{}.rlib", lib_name)),
                ];
                for p in unhashed {
                    if p.exists() {
                        all_candidates.push(p);
                    }
                }
                all_candidates.extend(hashed_library_candidates(search_dir, lib_name));
            }
            all_candidates.sort_by_key(|path| {
                let is_rlib = path.extension().and_then(|e| e.to_str()) == Some("rlib");
                (
                    is_rlib,
                    std::cmp::Reverse(
                        path.metadata()
                            .and_then(|metadata| metadata.modified())
                            .unwrap_or(std::time::SystemTime::UNIX_EPOCH),
                    ),
                )
            });

            let mut found = false;
            let mut tried = crate::names::HashSet::default();
            for p in all_candidates {
                if !tried.insert(p.clone()) {
                    continue;
                }
                let Ok(input) = InputFile::open(&p, ctx.config.incremental) else {
                    continue;
                };
                let archive = match &input {
                    InputFile::Archive(file) => file_archive(&p, file, &ctx.config.target),
                    InputFile::Bytes(bytes) if input.is_archive() => Archive::parse_members(
                        Source::Bytes(bytes),
                        &p,
                        &ctx.config.target,
                        |start, len| Member::Memory(Cow::Owned(bytes[start..start + len].to_vec())),
                    ),
                    _ => continue,
                };
                if let Ok(archive) = archive {
                    if let (Some(cache), InputFile::Bytes(bytes)) = (&mut cache, &input) {
                        cache.add_library(&p, bytes);
                    }
                    archives.push(archive);
                    found = true;
                    break;
                }
            }
            if !found && ctx.config.libraries.contains(lib_name) {
                ctx.diagnostics.emit_warning(format!(
                    "library `-l{}` was not found in specified search paths",
                    lib_name
                ));
            }
        }

        if let Some(cache) = &mut cache
            && cache.restore(&ctx.config)?
        {
            return Ok(());
        }

        // 2. ABI and Architecture Compatibility Validation
        for obj in &ctx.objects {
            if obj.target.arch != ctx.config.target.arch {
                return Err(LinkError::architecture_mismatch(
                    obj.display_name(),
                    obj.target.arch.as_str(),
                    ctx.config.target.arch.as_str(),
                ));
            }
            if obj.target.os != crate::target::Os::None
                && ctx.config.target.os != crate::target::Os::None
                && obj.target.os != ctx.config.target.os
            {
                return Err(LinkError::new(
                    ErrorCode::ArchitectureMismatch,
                    format!(
                        "target OS mismatch for `{}`: object built for `{}` cannot link into `{}` target",
                        obj.display_name(),
                        obj.target.os.as_str(),
                        ctx.config.target.os.as_str()
                    ),
                ));
            }
        }

        // Validate Adesh metadata consistency
        let mut first_meta: Option<crate::metadata::AdeshMetadata> = None;
        for obj in &ctx.objects {
            if let Some(ref meta) = obj.metadata {
                if let Some(ref first) = first_meta {
                    meta.validate_compatibility(first, &obj.display_name(), "first object")?;
                } else {
                    first_meta = Some(meta.clone());
                }
            }
        }

        // 3. Debug Information Processing
        DebugProcessor::strip_debug_sections(
            &mut ctx.objects,
            ctx.config.strip,
            ctx.config.strip_debug,
        );

        // 4. Symbol Resolution and Archive Extraction (Target-Aware)
        ctx.resolver.resolve_members(
            &mut ctx.objects,
            &archives,
            &ctx.config.target,
            ctx.config.strip || ctx.config.strip_debug,
        )?;
        // Extraction is complete. Release runtime and index storage before layout.
        drop(archives);
        drop(inputs);

        // Surface non-fatal resolution diagnostics (e.g. undefined weak symbols
        // bound to NULL, which is legal but worth reporting).
        for warning in &ctx.resolver.warnings {
            ctx.diagnostics.emit_warning(warning.clone());
            eprintln!("adeshlink: warning: {}", warning);
        }

        // 4.1 Synthesize Compiler Intrinsics, Entry Thunks, and Import Thunks for Unimplemented Symbols
        let is_pe = ctx.config.target.format == ObjectFormat::Pe;
        let is_elf = ctx.config.target.format == ObjectFormat::Elf;
        let is_macho = ctx.config.target.format == ObjectFormat::MachO;
        let is_wasm = ctx.config.target.format == ObjectFormat::Wasm;
        let is_dos = matches!(
            ctx.config.target.format,
            ObjectFormat::DosCom | ObjectFormat::DosMz
        );

        // Determine actual Adesh program entry symbol
        let program_entry_symbol = if ctx.resolver.table.contains_key("main") {
            "main".to_string()
        } else if ctx.resolver.table.contains_key("__user_main") {
            "__user_main".to_string()
        } else if ctx.resolver.table.contains_key("__top_level_wrapper") {
            "__top_level_wrapper".to_string()
        } else if ctx.resolver.table.contains_key("adesh_main") {
            "adesh_main".to_string()
        } else {
            "main".to_string()
        };

        if is_dos {
            crate::dos::emit_dos_executable(&ctx.objects, &ctx.config, &program_entry_symbol)?;
            return Ok(());
        }
        if ctx.config.target.arch == crate::target::Arch::Avr {
            crate::avr::emit_avr_executable(&ctx.objects, &ctx.config, &program_entry_symbol)?;
            return Ok(());
        }
        if ctx.config.target.arch == crate::target::Arch::Dsp56000 {
            crate::dsp56k::emit_dsp56k_executable(
                &ctx.objects,
                &ctx.config,
                &program_entry_symbol,
            )?;
            return Ok(());
        }

        let mut missing_symbols: Vec<String> = Vec::new();
        if is_pe && !ctx.config.shared && !ctx.resolver.table.contains_key("mainCRTStartup") {
            // The CRT startup stub synthesizer emits x86_64 machine code. For
            // any other PE architecture there is nothing to synthesize, so fail
            // loudly instead of writing the wrong instruction set.
            if ctx.config.target.arch != crate::target::Arch::X86_64
                && !ctx.resolver.table.contains_key("__adesh_windows_start")
            {
                return Err(LinkError::new(
                    ErrorCode::InvalidTarget,
                    format!(
                        "no `mainCRTStartup` entry point is defined for the {} PE target",
                        ctx.config.target.arch.as_str()
                    ),
                )
                .with_suggestion(
                    "Provide a `mainCRTStartup` (or `__adesh_windows_start`) definition in an \
                     input object: the linker only synthesizes the x86_64 CRT startup stub.",
                ));
            }
            missing_symbols.push("mainCRTStartup".to_string());
        } else if is_elf && !ctx.config.shared && !ctx.resolver.table.contains_key("_start") {
            // The RISC-V startup stub is RV64 (doubleword) code, so an RV32
            // target must not be handed one — it would link and then fault on
            // hardware that has no 64-bit instructions.
            let supported = matches!(
                ctx.config.target.arch,
                crate::target::Arch::X86
                    | crate::target::Arch::X86_64
                    | crate::target::Arch::AArch64
                    | crate::target::Arch::Riscv64
            );
            if !supported {
                return Err(LinkError::new(
                    ErrorCode::InvalidTarget,
                    format!(
                        "no `_start` entry point is defined for the {} ELF target",
                        ctx.config.target.arch.as_str()
                    ),
                )
                .with_suggestion(
                    "Provide a `_start` definition in an input object: the linker only synthesizes x86, x86_64, AArch64, and RISC-V 64 Linux startup stubs.",
                ));
            }
            missing_symbols.push("_start".to_string());
        }
        for (name, resolved) in &ctx.resolver.table {
            // WASM host imports are satisfied by the module writer (import
            // section), not by a synthesized stub or PLT entry.
            if !(ctx.resolver.weak_undefined_symbols.contains(name)
                || resolved.symbol.section_index.is_some()
                || missing_symbols.contains(name)
                || is_wasm && resolved.symbol.is_imported)
            {
                missing_symbols.push(name.clone());
            }
        }
        missing_symbols.sort();

        // ELF dynamic-linking scope: PLT/GOT import stubs are only correct in
        // a link that actually emits dynamic-linking metadata. In a static
        // link, a routed libc symbol has no stub target and must fail loudly
        // rather than silently becoming a broken `jmp [0]` gadget.
        let mut elf_dynamic_mode =
            is_elf && (ctx.config.shared || ctx.config.pie || ctx.config.dynamic);
        // Data-object imports (e.g. `stdout`) can never be served by a
        // function stub; address-of-imported-data is unsupported.
        let mut unsupported_data_imports: Vec<String> = Vec::new();
        // C library symbols that a static link cannot satisfy.
        let mut static_libc_imports: Vec<String> = Vec::new();
        // Imported C library data objects served by synthesized
        // `R_X86_64_COPY` slots in dynamic links (declared here: the slots
        // are created in the synthesis stage below, the relocations are
        // appended to `ElfLinkInfo` after layout assigns final addresses).
        let mut copy_import_names: Vec<String> = Vec::new();

        if !is_dos && !missing_symbols.is_empty() {
            let file_idx = ctx.objects.len();
            let mut synth_obj = crate::object::ObjectFile::new(
                PathBuf::from("__runtime_intrinsics_and_stubs.o"),
                ctx.config.target.clone(),
                file_idx,
            );

            let mut code_bytes = Vec::new();
            let mut synth_symbols = Vec::new();
            let mut synth_relocs = Vec::new();
            // Reserve synth section 0 for the synthesized code. Every
            // synthesized function symbol (the `_start`/entry stubs and the
            // runtime intrinsic thunks) refers to section 0 by convention,
            // so the code section must exist before anything else adds a
            // section — otherwise those symbols silently point into
            // whichever section landed at index 0 (e.g. `.bss.copy`).
            let synth_code_sec_idx = synth_obj.sections.len();
            synth_obj.add_section(crate::section::Section::new_code(
                ".text.synth",
                Vec::new(),
                16,
            ));
            // ELF dynamic links: imported C library data objects get a
            // synthesized writable slot plus an `R_X86_64_COPY` relocation
            // (filled in after layout assigns the slot its final address).
            let mut copy_bss_sec_idx: Option<usize> = None;
            let mut copy_slot_off: u64 = 0;

            if is_pe && !ctx.config.shared && missing_symbols.iter().any(|s| s == "mainCRTStartup")
            {
                let (bytes, relocs, syms) =
                    crate::pe::x86_64::synthesize_windows_x86_64_entry_with_pgo(
                        &program_entry_symbol,
                        file_idx,
                        ctx.resolver.table.contains_key("__pgo_table"),
                    );
                let start_off = code_bytes.len() as u64;
                code_bytes.extend_from_slice(&bytes);
                for mut r in relocs {
                    r.offset += start_off;
                    synth_relocs.push(r);
                }
                for mut s in syms {
                    s.value += start_off;
                    synth_symbols.push(s);
                }
            } else if is_elf && !ctx.config.shared && missing_symbols.iter().any(|s| s == "_start")
            {
                let (bytes, relocs, syms) = match ctx.config.target.arch {
                    crate::target::Arch::X86 => {
                        let has_tls = ctx.objects.iter().any(|obj| {
                            obj.sections.iter().any(|sec| {
                                matches!(
                                    sec.kind,
                                    crate::section::SectionKind::TData
                                        | crate::section::SectionKind::TBss
                                ) || sec.flags & crate::section::flags::TLS != 0
                                    || sec.name.starts_with(".tls")
                            })
                        });
                        if has_tls {
                            let image_base =
                                u32::try_from(ctx.config.target.image_base).map_err(|_| {
                                    LinkError::new(
                                        ErrorCode::InvalidTarget,
                                        "i386 image base does not fit in 32 bits".to_string(),
                                    )
                                })?;
                            crate::elf::i686::synthesize_elf_i686_entry_with_tls(
                                &program_entry_symbol,
                                file_idx,
                                image_base,
                            )
                        } else {
                            crate::elf::i686::synthesize_elf_i686_entry(
                                &program_entry_symbol,
                                file_idx,
                            )
                        }
                    }
                    crate::target::Arch::AArch64 => {
                        crate::elf::aarch64::synthesize_elf_aarch64_entry(
                            &program_entry_symbol,
                            file_idx,
                        )
                    }
                    crate::target::Arch::Riscv64 | crate::target::Arch::Riscv32 => {
                        crate::elf::riscv64::synthesize_elf_riscv64_entry(
                            &program_entry_symbol,
                            file_idx,
                        )
                    }
                    _ => crate::elf::x86_64::synthesize_elf_x86_64_entry(
                        &program_entry_symbol,
                        file_idx,
                    ),
                };
                let start_off = code_bytes.len() as u64;
                code_bytes.extend_from_slice(&bytes);
                for mut r in relocs {
                    r.offset += start_off;
                    synth_relocs.push(r);
                }
                for mut s in syms {
                    s.value += start_off;
                    synth_symbols.push(s);
                }
            }

            // Freestanding static ELF (x86-64 / AArch64 / RISC-V): Rust `std`
            // and the entry stubs take the address of the C `environ` global.
            // A static Adesh link has no libc to define it, so synthesize the
            // writable slot here. Without this, address-of-environ is an
            // unsupported data import (LNK008). Entry stubs store the kernel
            // envp into this definition; both `environ` and glibc's
            // `__environ` alias the same slot.
            if is_elf
                && !ctx.config.shared
                && matches!(
                    ctx.config.target.arch,
                    crate::target::Arch::X86_64
                        | crate::target::Arch::AArch64
                        | crate::target::Arch::Riscv64
                        | crate::target::Arch::Riscv32
                )
            {
                let environ_defined = ctx
                    .resolver
                    .table
                    .get("environ")
                    .map(|r| r.symbol.section_index.is_some())
                    .unwrap_or(false);
                // The synthesized `_start` stores envp into `environ`. That
                // reloc is not in `missing_symbols` (it appears only after the
                // stub is emitted), so also treat a pending synth reloc as a
                // need — otherwise freestanding `main`-only objects fail the
                // link with an undefined `environ`.
                let environ_needed = !environ_defined
                    && (missing_symbols
                        .iter()
                        .any(|n| n == "environ" || n == "__environ")
                        || ctx.resolver.dynamic_data_imports.contains("environ")
                        || ctx.resolver.dynamic_data_imports.contains("__environ")
                        || synth_relocs
                            .iter()
                            .any(|r| r.symbol_name == "environ" || r.symbol_name == "__environ"));
                if environ_needed {
                    let env_sec_idx = synth_obj.sections.len();
                    synth_obj.add_section(crate::section::Section::new_bss(".bss.environ", 8, 8));
                    for env_name in ["environ", "__environ"] {
                        synth_symbols.push(crate::symbol::Symbol {
                            name: env_name.to_string(),
                            binding: crate::symbol::SymbolBinding::Global,
                            visibility: crate::symbol::SymbolVisibility::Default,
                            sym_type: crate::symbol::SymbolType::Object,
                            section_index: Some(env_sec_idx),
                            value: 0,
                            size: 8,
                            is_defined: true,
                            is_imported: false,
                            is_exported: false,
                            file_index: Some(file_idx),
                            alias_of: None,
                            comdat_group: None,
                            version: None,
                        });
                        missing_symbols.retain(|n| n != env_name);
                    }
                }
            }

            // Undefined symbols that are neither importable nor synthesizable.
            // Collected so one link reports every missing symbol at once.
            let mut undefined_app_symbols: Vec<String> = Vec::new();
            // Address-only stubs for mangled Rust/MSVC internals (RTTI and EH
            // tables). These are emitted as read-only data, never as code: a
            // code thunk for a symbol with no import slot can only jump to
            // itself, which turns a missing definition into a runtime fault.
            let mut data_stub_bytes: Vec<u8> = Vec::new();
            let mut data_stub_syms: Vec<(String, u64)> = Vec::new();

            let is_linker_owned = |name: &str| {
                name == "mainCRTStartup"
                    || name == "__adesh_windows_start"
                    || name == "_start"
                    // __imp_ pointers and _fltused are handled elsewhere
                    || name.starts_with("__imp_")
                    || name.starts_with("_imp_")
                    || name == "_fltused"
                    // PE TLS data symbols are linker-owned. They are not
                    // functions and must never become import thunks.
                    || name == "_tls_index"
                    || name == "_tls_used"
                    || name == "__tls_used"
                    || name == "_load_config_used"
                    // Image base is defined by the layout engine at its real
                    // virtual address.
                    || name == "__ImageBase"
                    // ELF GOT base symbol is synthesized by the layout engine.
                    || (is_elf && name == "_GLOBAL_OFFSET_TABLE_")
                    // MSVC C++ RTTI type_info vftable: data symbol in .rdata, never an import thunk
                    || name == "??_7type_info@@6B@"
            };

            if dynamic_if_needed && is_elf && !elf_dynamic_mode {
                let mut needs_c_library = false;
                let mut needs_data = false;
                for name in missing_symbols.iter().filter(|n| !is_linker_owned(n)) {
                    if let crate::os_router::SymbolRoute::DllImport { is_data, .. } =
                        crate::os_router::OsApiRouter::classify(name, &ctx.config.target)
                    {
                        needs_data |= is_data;
                        needs_c_library |= !is_data;
                    }
                }
                if needs_c_library && !needs_data {
                    ctx.config.static_link = false;
                    ctx.config.dynamic = true;
                    elf_dynamic_mode = true;
                }
            }

            for name in &missing_symbols {
                if is_linker_owned(name) {
                    continue;
                }

                let importable_pe = is_pe
                    && ctx.config.target.arch == crate::target::Arch::X86_64
                    && crate::os_router::OsApiRouter::windows_dll_for(name).is_some();

                let route = crate::os_router::OsApiRouter::classify(name, &ctx.config.target);
                if let crate::os_router::SymbolRoute::DllImport { is_data, .. } = &route {
                    if *is_data {
                        // Mach-O data imports (e.g. `environ`) are NOT function
                        // stubs: leave them imported so layout can allocate a
                        // `__got` slot and/or Absolute64 non-lazy data binds.
                        // Synthesizing a code stub here would be silent wrong
                        // code; rejecting them blocked Phase 16 item 4.
                        if is_macho {
                            continue;
                        }
                        if is_elf
                            && elf_dynamic_mode
                            && ctx.config.target.arch == crate::target::Arch::X86_64
                        {
                            // Imported data object in a dynamic link:
                            // synthesize a writable slot in the executable's
                            // own image and emit an `R_X86_64_COPY` relocation
                            // on it — the classic mechanism non-PIE glibc
                            // executables use for `environ`-style data
                            // objects. The loader copies the C library's
                            // definition into the slot at startup, and
                            // non-PIC direct accesses bind to the copy.
                            // Slot size: pointer width — every C library
                            // data object this router classifies
                            // (`environ`, stdio `FILE*` handles, ...) is a
                            // single pointer.
                            let sec_idx = match copy_bss_sec_idx {
                                Some(idx) => idx,
                                None => {
                                    let idx = synth_obj.sections.len();
                                    synth_obj.add_section(crate::section::Section::new_bss(
                                        ".bss.copy",
                                        0,
                                        8,
                                    ));
                                    copy_bss_sec_idx = Some(idx);
                                    idx
                                }
                            };
                            synth_symbols.push(crate::symbol::Symbol {
                                name: name.clone(),
                                binding: crate::symbol::SymbolBinding::Global,
                                visibility: crate::symbol::SymbolVisibility::Default,
                                sym_type: crate::symbol::SymbolType::Object,
                                section_index: Some(sec_idx),
                                value: copy_slot_off,
                                size: 8,
                                is_defined: true,
                                is_imported: false,
                                is_exported: false,
                                file_index: Some(file_idx),
                                alias_of: None,
                                comdat_group: None,
                                version: None,
                            });
                            copy_slot_off += 8;
                            copy_import_names.push(name.clone());
                            continue;
                        }
                        unsupported_data_imports.push(name.clone());
                        continue;
                    }
                    if is_elf && !elf_dynamic_mode {
                        // A genuine C library symbol, but this link is static:
                        // there is no dynamic symbol table to import through.
                        // Failing here is required: synthesizing the PLT stub
                        // anyway would emit a call through a zero GOT slot.
                        static_libc_imports.push(name.clone());
                        continue;
                    }
                }

                let importable_elf = is_elf
                    && elf_dynamic_mode
                    && matches!(
                        ctx.config.target.arch,
                        crate::target::Arch::X86_64
                            | crate::target::Arch::AArch64
                            | crate::target::Arch::Riscv64
                            | crate::target::Arch::Riscv32
                    )
                    && matches!(route, crate::os_router::SymbolRoute::DllImport { .. });

                // Mach-O is always dynamic (macOS has no static libSystem):
                // routed symbols become eagerly bound imports reached through
                // the `__got` slots the layout stage reserves.
                let importable_macho =
                    is_macho && matches!(route, crate::os_router::SymbolRoute::DllImport { .. });

                let importable = importable_pe || importable_elf || importable_macho;

                if !importable && !crate::intrinsics::IntrinsicsEngine::is_intrinsic(name) {
                    if crate::os_router::OsApiRouter::is_stubbable_internal(name) {
                        let off = data_stub_bytes.len() as u64;
                        data_stub_bytes.extend_from_slice(&[0u8; 8]);
                        data_stub_syms.push((name.clone(), off));
                    } else {
                        undefined_app_symbols.push(name.clone());
                    }
                    continue;
                }

                // Individual import thunks must participate in section GC.
                // Otherwise a single live call roots every GOT relocation.
                let separate = ctx.config.gc_sections
                    && !ctx.config.shared
                    && (importable_elf || importable_macho)
                    && !crate::intrinsics::IntrinsicsEngine::is_intrinsic(name);
                let start_off = if separate { 0 } else { code_bytes.len() as u64 };
                let (bytes, relocs) = if crate::intrinsics::IntrinsicsEngine::is_intrinsic(name) {
                    (
                        crate::intrinsics::IntrinsicsEngine::emit_intrinsic_code(
                            name,
                            &ctx.config.target,
                        ),
                        Vec::new(),
                    )
                } else if importable_pe {
                    // PE x86_64 Import Thunk:
                    // jmp qword ptr [__imp_<name>]
                    // \xff\x25 <disp32> \x90 \x90
                    let raw = name
                        .strip_prefix("__imp_")
                        .or_else(|| name.strip_prefix("_imp_"))
                        .unwrap_or(name);
                    let b = vec![0xff, 0x25, 0x00, 0x00, 0x00, 0x00, 0x90, 0x90];
                    let r = vec![crate::relocation::Relocation {
                        offset: start_off + 2,
                        symbol_name: format!("__imp_{}", raw),
                        symbol_index: None,
                        file_index: None,
                        kind: crate::relocation::RelocationKind::PcRelative32,
                        addend: -4,
                    }];
                    (b, r)
                } else if importable_elf {
                    // ELF x86_64 PLT Stub:
                    // jmp qword ptr [__got_<name>]
                    // \xff\x25 <disp32> ...
                    let raw = name
                        .strip_prefix("__imp_")
                        .or_else(|| name.strip_prefix("_imp_"))
                        .unwrap_or(name);
                    if ctx.config.target.arch == crate::target::Arch::AArch64 {
                        let (b, r, _) = crate::elf::aarch64::synthesize_elf_aarch64_plt_stub(
                            raw, file_idx, start_off,
                        );
                        (b, r)
                    } else if ctx.config.target.arch == crate::target::Arch::Riscv64
                        || ctx.config.target.arch == crate::target::Arch::Riscv32
                    {
                        let (b, r, _) = crate::elf::riscv64::synthesize_elf_riscv64_plt_stub(
                            raw, file_idx, start_off,
                        );
                        (b, r)
                    } else {
                        let (b, r, _) = crate::elf::x86_64::synthesize_elf_x86_64_plt_stub(
                            raw, file_idx, start_off,
                        );
                        (b, vec![r])
                    }
                } else if importable_macho {
                    // Mach-O import proxy stub. The import's `__got` slot is
                    // bound eagerly by dyld at load, so the stub only has to
                    // load it and branch through the real address.
                    //
                    // The layout stage registers the slot VA under the symbol
                    // name built here; the two arm64 relocations below split
                    // it into the page (`adrp`) and the scaled 12-bit offset
                    // inside that page (`ldr x16, [x16, #imm]`).
                    let raw = name
                        .strip_prefix("__imp_")
                        .or_else(|| name.strip_prefix("_imp_"))
                        .unwrap_or(name);
                    let slot_symbol = format!("__got_{}", raw);
                    if ctx.config.target.arch == crate::target::Arch::AArch64 {
                        let b = vec![
                            0x90, 0x00, 0x00, 0x90, // adrp x16, <page of slot>
                            0x10, 0x02, 0x40, 0xF9, // ldr x16, [x16, #<slot&0xFFF>]
                            0x00, 0x02, 0x1F, 0xD6, // br x16
                            0x1F, 0x20, 0x03, 0xD5, // nop
                        ];
                        let adrp = crate::relocation::Relocation {
                            offset: start_off,
                            symbol_name: slot_symbol.clone(),
                            symbol_index: None,
                            file_index: None,
                            kind: crate::relocation::RelocationKind::AArch64Adrp,
                            addend: 0,
                        };
                        let ldr = crate::relocation::Relocation {
                            offset: start_off + 4,
                            symbol_name: slot_symbol,
                            symbol_index: None,
                            file_index: None,
                            kind: crate::relocation::RelocationKind::AArch64LdSt64Lo12,
                            addend: 0,
                        };
                        (b, vec![adrp, ldr])
                    } else {
                        let b = vec![
                            0xFF, 0x25, 0x00, 0x00, 0x00, 0x00, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90,
                            0x90, 0x90, 0x90, 0x90,
                        ];
                        let r = crate::relocation::Relocation {
                            offset: start_off + 2,
                            symbol_name: slot_symbol,
                            symbol_index: None,
                            file_index: None,
                            kind: crate::relocation::RelocationKind::PcRelative32,
                            addend: -4,
                        };
                        (b, vec![r])
                    }
                } else {
                    // If an unresolved symbol cannot be routed or synthesized, fail cleanly
                    return Err(LinkError::undefined_symbol(
                        name,
                        "unresolved required application symbol",
                        None,
                        None,
                    ));
                };

                let sz = bytes.len() as u64;
                let section_index = if separate {
                    let mut sec =
                        crate::section::Section::new_code(format!(".text.plt.{name}"), bytes, 16);
                    sec.relocations = relocs;
                    synth_obj.add_section(sec)
                } else {
                    code_bytes.extend_from_slice(&bytes);
                    synth_relocs.extend(relocs);
                    synth_code_sec_idx
                };
                // 16-byte align each stub/thunk for performance and clean layout
                while (code_bytes.len() & 15) != 0 {
                    code_bytes.push(0x90);
                }

                let sym = crate::symbol::Symbol {
                    name: name.clone(),
                    binding: crate::symbol::SymbolBinding::Global,
                    visibility: crate::symbol::SymbolVisibility::Default,
                    sym_type: crate::symbol::SymbolType::Function,
                    section_index: Some(section_index),
                    value: start_off,
                    size: sz,
                    is_defined: true,
                    is_imported: false,
                    is_exported: false,
                    file_index: Some(file_idx),
                    alias_of: None,
                    comdat_group: None,
                    version: None,
                };
                synth_symbols.push(sym);
            }

            if !unsupported_data_imports.is_empty() {
                unsupported_data_imports.sort();
                return Err(LinkError::new(
                    ErrorCode::UnsupportedRelocation,
                    format!(
                        "imported data symbol(s) are not supported: {} — Adesh links cannot \
                         take the address of C library data objects (no COPY relocations or \
                         GOT-relative loads are emitted yet)",
                        unsupported_data_imports.join(", ")
                    ),
                ));
            }

            if !static_libc_imports.is_empty() {
                static_libc_imports.sort();
                return Err(LinkError::new(
                    ErrorCode::UndefinedSymbol,
                    format!(
                        "{NEEDS_C_LIBRARY}: {} — these are C library symbols; \
                         pass --dynamic (or --pie) to import them from the system C library, \
                         or provide definitions in an input object/archive",
                        static_libc_imports.join(", ")
                    ),
                ));
            }

            if !undefined_app_symbols.is_empty() {
                undefined_app_symbols.sort();
                let shown: Vec<&str> = undefined_app_symbols
                    .iter()
                    .take(10)
                    .map(|s| s.as_str())
                    .collect();
                let more = undefined_app_symbols.len().saturating_sub(shown.len());
                let mut detail = shown.join(", ");
                if more > 0 {
                    detail.push_str(&format!(" (and {} more)", more));
                }
                let runtime_missing: Vec<&String> = undefined_app_symbols
                    .iter()
                    .filter(|s| crate::os_router::OsApiRouter::is_adesh_runtime_symbol(s))
                    .collect();
                let suggestion = if runtime_missing.is_empty() {
                    "Pass the object or archive that defines these symbols to the linker."
                        .to_string()
                } else {
                    format!(
                        "{} of these are Adesh runtime entry points; the linked runtime library does not define them. \
                         Link a runtime build that provides them.",
                        runtime_missing.len()
                    )
                };
                return Err(LinkError::new(
                    ErrorCode::UndefinedSymbol,
                    format!(
                        "{} undefined symbol(s): {}",
                        undefined_app_symbols.len(),
                        detail
                    ),
                )
                .with_suggestion(suggestion));
            }

            // Fill the reserved code section (index 0) with the
            // accumulated synthesized code. Its size follows the data.
            let code_sec = &mut synth_obj.sections[synth_code_sec_idx];
            code_sec.data = code_bytes;
            code_sec.size = code_sec.data.len() as u64;
            code_sec.relocations = synth_relocs;

            if !data_stub_bytes.is_empty() {
                let stub_sec_idx = synth_obj.sections.len();
                let stub_sec =
                    crate::section::Section::new_data(".rdata", data_stub_bytes, false, 8);
                synth_obj.add_section(stub_sec);
                for (name, off) in data_stub_syms {
                    synth_symbols.push(crate::symbol::Symbol {
                        name,
                        binding: crate::symbol::SymbolBinding::Global,
                        visibility: crate::symbol::SymbolVisibility::Default,
                        sym_type: crate::symbol::SymbolType::Object,
                        section_index: Some(stub_sec_idx),
                        value: off,
                        size: 8,
                        is_defined: true,
                        is_imported: false,
                        is_exported: false,
                        file_index: Some(file_idx),
                        alias_of: None,
                        comdat_group: None,
                        version: None,
                    });
                }
            }

            // The synthesized copy-relocation slots own their `.bss.copy`
            // section's extent: size it to the slots actually allocated.
            if let Some(idx) = copy_bss_sec_idx
                && synth_obj.sections.get(idx).is_some()
            {
                synth_obj.sections[idx].size = copy_slot_off;
            }

            // Add _fltused in .rdata if requested or on PE
            if is_pe || missing_symbols.iter().any(|s| s == "_fltused") {
                let flt_sec_idx = synth_obj.sections.len();
                let flt_sec = crate::section::Section::new_data(
                    ".rdata",
                    vec![0x01, 0x00, 0x00, 0x00],
                    false,
                    4,
                );
                synth_obj.add_section(flt_sec);
                let flt_sym = crate::symbol::Symbol {
                    name: "_fltused".to_string(),
                    binding: crate::symbol::SymbolBinding::Global,
                    visibility: crate::symbol::SymbolVisibility::Default,
                    sym_type: crate::symbol::SymbolType::Object,
                    section_index: Some(flt_sec_idx),
                    value: 0,
                    size: 4,
                    is_defined: true,
                    is_imported: false,
                    is_exported: false,
                    file_index: Some(file_idx),
                    alias_of: None,
                    comdat_group: None,
                    version: None,
                };
                synth_symbols.push(flt_sym);
            }

            // Add ??_7type_info@@6B@ in .rdata if requested or missing on PE
            if is_pe
                && (missing_symbols.iter().any(|s| s == "??_7type_info@@6B@")
                    || ctx.resolver.table.contains_key("??_7type_info@@6B@"))
            {
                let ti_sec_idx = synth_obj.sections.len();
                let ti_sec = crate::section::Section::new_data(".rdata", vec![0u8; 16], false, 8);
                synth_obj.add_section(ti_sec);
                let ti_sym = crate::symbol::Symbol {
                    name: "??_7type_info@@6B@".to_string(),
                    binding: crate::symbol::SymbolBinding::Global,
                    visibility: crate::symbol::SymbolVisibility::Default,
                    sym_type: crate::symbol::SymbolType::Object,
                    section_index: Some(ti_sec_idx),
                    value: 0,
                    size: 16,
                    is_defined: true,
                    is_imported: false,
                    is_exported: false,
                    file_index: Some(file_idx),
                    alias_of: None,
                    comdat_group: None,
                    version: None,
                };
                synth_symbols.push(ti_sym);
            }

            for sym in synth_symbols {
                if let Some(resolved) = ctx.resolver.table.get_mut(&sym.name) {
                    resolved.symbol = sym.clone();
                    resolved.defined_in_file_index = file_idx;
                    resolved.defined_in_sec_index = sym.section_index;
                } else {
                    ctx.resolver.table.insert(
                        sym.name.clone(),
                        crate::resolver::ResolvedSymbol {
                            symbol: sym.clone(),
                            defined_in_file_index: file_idx,
                            defined_in_sec_index: sym.section_index,
                            references: Vec::new(),
                        },
                    );
                }
                synth_obj.add_symbol(sym);
            }
            ctx.objects.push(synth_obj);
        }

        // 5. Optimization: Section Garbage Collection (--gc-sections)
        let mut roots = vec![
            ctx.config.effective_entry().to_string(),
            "main".to_string(),
            "_start".to_string(),
            "mainCRTStartup".to_string(),
            "__top_level_wrapper".to_string(),
        ];
        roots.extend(ctx.config.exports.iter().cloned());
        if ctx.config.shared {
            roots.push("DllMain".to_string());
            roots.push("_DllMainCRTStartup".to_string());
            roots.push("DllMainCRTStartup".to_string());
            roots.push("DllRegisterServer".to_string());
            for obj in &ctx.objects {
                for sym in &obj.symbols {
                    if sym.is_defined && !sym.is_local() {
                        roots.push(sym.name.clone());
                    }
                }
            }
        }

        // WASM has no dead-code elimination here: the function index space must
        // contain every declared body, and the module writer re-emits all of
        // them from the parsed objects rather than from merged sections.
        let removed_sections = if ctx.config.gc_sections && !is_wasm && !is_dos {
            GarbageCollector::collect_dead_sections(
                &mut ctx.objects,
                &roots,
                ctx.config.print_gc_sections,
            )
        } else if !ctx.config.gc_sections && !is_wasm && !is_dos && !ctx.config.shared {
            // At `-O0`, preserve every user object section while still dropping
            // unreachable sections pulled in from static runtime archives.
            GarbageCollector::collect_dead_archive_sections(
                &mut ctx.objects,
                &roots,
                ctx.config.print_gc_sections,
            )
        } else {
            0
        };

        // Prune before layout so the writer and GOT/PLT use the same list.
        if removed_sections != 0
            && !ctx.config.shared
            && !ctx.resolver.dynamic_imports.is_empty()
            && matches!(
                ctx.config.target.format,
                ObjectFormat::Elf | ObjectFormat::MachO
            )
        {
            let dead = crate::gc::dead_imports(&ctx.objects, &ctx.resolver.dynamic_imports);
            let data = &ctx.resolver.dynamic_data_imports;
            ctx.resolver
                .dynamic_imports
                .retain(|name| !dead.contains(name) || data.contains(name));
        }

        // 6. Optimization: Identical Code Folding (--icf)
        let folded_sections = if is_wasm || is_dos {
            0
        } else {
            IcfEngine::fold_for(&mut ctx.objects, &ctx.config)
        };

        // 7. Memory Layout, Virtual Address Assignment & Relocations.
        //
        // WASM has no virtual addresses; its "addresses" are index-space
        // numbers and linear-memory offsets, which `WasmLinkInfo` assigns and
        // `wasm::apply_relocations` patches directly into the object payloads.
        // Running the generic layout engine would merge the payloads into an
        // image the module writer cannot use.
        if !is_wasm && !is_dos {
            ctx.layout.layout_and_relocate(
                &ctx.objects,
                &ctx.resolver,
                &ctx.config.target,
                ctx.config.effective_entry(),
                elf_dynamic_mode,
                ctx.config.pie || ctx.config.shared,
            )?;
            if is_pe && ctx.config.shared {
                // DLL entry points have a loader ABI, not the executable
                // fallback chain. An export-only DLL has no initializer.
                let candidates: Vec<&str> = match ctx.config.entry_point.as_deref() {
                    Some(name) => vec![name],
                    None => vec!["_DllMainCRTStartup", "DllMainCRTStartup", "DllMain"],
                };
                let entry = candidates.iter().find_map(|name| {
                    ctx.layout.resolved_symbols.iter().find(|symbol| {
                        symbol.name == *name && symbol.is_defined && !symbol.is_imported
                    })
                });
                if let Some(symbol) = entry {
                    if !ctx.layout.merged_sections.iter().any(|section| {
                        section.is_executable()
                            && symbol.value >= section.virtual_address
                            && symbol.value - section.virtual_address < section.size
                    }) {
                        return Err(LinkError::new(
                            ErrorCode::EntryPointNotFound,
                            format!(
                                "DLL initializer `{}` is not in executable code",
                                symbol.name
                            ),
                        ));
                    }
                    ctx.layout.entry_va = symbol.value;
                } else if let Some(name) = ctx.config.entry_point.as_deref() {
                    return Err(LinkError::entry_point_not_found(
                        name,
                        &ctx.objects
                            .iter()
                            .map(|obj| obj.path.display().to_string())
                            .collect::<Vec<_>>(),
                    ));
                } else {
                    ctx.layout.entry_va = 0;
                }
            }
        }

        // Surface non-fatal relocation issues (weak/internal symbols that could
        // not be resolved and were routed to trap stubs or NULL).
        for warning in &ctx.layout.warnings {
            ctx.diagnostics.emit_warning(warning.clone());
            eprintln!("adeshlink: warning: {}", warning);
        }

        // 8. Generate Build ID if requested
        let build_id_bytes: Option<Vec<u8>> = match ctx.config.build_id {
            BuildIdStyle::None => None,
            BuildIdStyle::Sha256 => {
                let mut hasher = Sha256::new();
                for sec in &ctx.layout.merged_sections {
                    hasher.update(&sec.data);
                }
                Some(hasher.finalize().to_vec())
            }
            BuildIdStyle::Fast => {
                // FNV-1a over section payloads — unique per binary contents,
                // cheaper than full SHA-256 (unlike the old triple-only hash).
                let mut data = Vec::new();
                for sec in &ctx.layout.merged_sections {
                    data.extend_from_slice(&sec.data);
                }
                Some(crate::hash::fnv1a_64(&data).to_be_bytes().to_vec())
            }
            BuildIdStyle::Uuid => {
                // Content-derived UUID (RFC 4122 version-4 bits / RFC variant)
                // so identical inputs stay stable and distinct binaries diverge.
                let mut hasher = Sha256::new();
                for sec in &ctx.layout.merged_sections {
                    hasher.update(&sec.data);
                }
                let digest = hasher.finalize();
                let mut uuid = digest[..16].to_vec();
                uuid[6] = (uuid[6] & 0x0f) | 0x40;
                uuid[8] = (uuid[8] & 0x3f) | 0x80;
                Some(uuid)
            }
        };

        // 9. Emit Output Executable / Library according to Target Object Format
        //
        // Non-global symbols are dropped from the emitted symbol table by
        // default (see `LinkConfig::strip_symbols`): they are not needed at run
        // time and dominate the table size. `-s/--strip-all` implies the same,
        // `--no-strip` keeps every symbol.
        let compact = ctx.config.strip
            && !ctx.config.shared
            && matches!(
                ctx.config.target.format,
                ObjectFormat::Elf | ObjectFormat::MachO
            );
        let emit_symbols: Vec<crate::symbol::Symbol> = if compact {
            // Keep only names that the dynamic loader must resolve. The ELF
            // writer uses this resolved-symbol view when constructing
            // `.dynsym`; dropping imports here would leave a relocation with
            // no matching dynamic symbol. All private names are omitted.
            let mut dynamic_names = std::collections::HashSet::new();
            dynamic_names.extend(ctx.resolver.dynamic_imports.iter().map(String::as_str));
            dynamic_names.extend(copy_import_names.iter().map(String::as_str));
            dynamic_names.extend(
                ctx.layout
                    .elf_dynamic_relocs
                    .iter()
                    .filter_map(|reloc| reloc.symbol.as_deref()),
            );
            ctx.layout
                .resolved_symbols
                .iter()
                .filter(|s| !s.is_local() && dynamic_names.contains(s.name.as_str()))
                .cloned()
                .collect()
        } else if ctx.config.should_strip_symbols() {
            ctx.layout
                .resolved_symbols
                .iter()
                .filter(|s| !s.is_local())
                .cloned()
                .collect()
        } else {
            ctx.layout.resolved_symbols.clone()
        };
        let emit_symbols = emit_symbols.as_slice();

        match ctx.config.target.format {
            ObjectFormat::Elf => {
                let mut elf_info = crate::elf::dynamic::ElfLinkInfo {
                    strip_symtab: compact,
                    pie: ctx.config.pie,
                    imports: {
                        let mut imports = ctx.resolver.dynamic_imports.clone();
                        imports.sort();
                        imports.dedup();
                        imports
                            .into_iter()
                            // Copy-relocated data objects stay in .dynsym as
                            // undefined imports: the loader needs the entry
                            // to resolve their R_X86_64_COPY relocations
                            // against the C library. Every other data
                            // import remains unsupported (loud error above).
                            .filter(|name| {
                                copy_import_names.contains(name)
                                    || !ctx.resolver.dynamic_data_imports.contains(name)
                            })
                            .collect()
                    },
                    got_slots: ctx.layout.elf_got_slots.clone(),
                    dynamic_relocs: ctx.layout.elf_dynamic_relocs.clone(),
                    interpreter: None,
                    needed_libs: Vec::new(),
                    soname: None,
                    exports: None,
                };

                // Copy relocations: r_offset is the imported data object's
                // synthesized slot, whose final address only the layout
                // engine knows. Resolve it from the final symbol table.
                for name in &copy_import_names {
                    let slot_va = ctx
                        .layout
                        .resolved_symbols
                        .iter()
                        .find(|s| s.is_defined && &s.name == name)
                        .map(|s| s.value)
                        .ok_or_else(|| {
                            LinkError::new(
                                ErrorCode::InvalidSection,
                                format!(
                                    "copy-relocated import `{}` has no synthesized slot in the \
                                     final image",
                                    name
                                ),
                            )
                        })?;
                    elf_info
                        .dynamic_relocs
                        .push(crate::elf::dynamic::ElfDynamicReloc {
                            offset: slot_va,
                            kind: crate::elf::dynamic::ElfDynamicRelocKind::Copy,
                            symbol: Some(name.clone()),
                            addend: 0,
                        });
                }

                if elf_dynamic_mode {
                    // PT_INTERP: from the requested target triple's libc
                    // flavor, never from the host.
                    if !ctx.config.shared {
                        elf_info.interpreter =
                            ctx.config.target.elf_interpreter().map(|s| s.to_string());
                    }

                    // DT_NEEDED: user libraries plus the target C library
                    // (glibc names libc.so.6; musl's interpreter *is* the C
                    // library and needs no soname) and libgcc_s for unwind
                    // imports.
                    let mut needed: Vec<String> = Vec::new();
                    for lib in &ctx.config.libraries {
                        // Prefer an explicit soname; otherwise emit the unversioned
                        // `libNAME.so` DT_NEEDED and let the dynamic loader resolve
                        // the ABI symlink (libz.so → libz.so.1, not a hardcoded .so.6).
                        let name = if lib.contains(".so") {
                            lib.clone()
                        } else {
                            format!("lib{}.so", lib)
                        };
                        if !needed.contains(&name) {
                            needed.push(name);
                        }
                    }
                    let imports_c_lib = elf_info
                        .imports
                        .iter()
                        .any(|name| !name.starts_with("_Unwind_"));
                    if (imports_c_lib || !ctx.config.shared)
                        && let Some(libc) = ctx.config.target.libc_soname()
                        && !needed.iter().any(|n| n == libc)
                    {
                        needed.push(libc.to_string());
                    }
                    if elf_info
                        .imports
                        .iter()
                        .any(|name| name.starts_with("_Unwind_"))
                        && !needed.iter().any(|n| n == "libgcc_s.so.1")
                    {
                        needed.push("libgcc_s.so.1".to_string());
                    }
                    if ctx.config.target.libc_flavor == crate::target::LibcFlavor::Gnu
                        && elf_info
                            .imports
                            .iter()
                            .any(|name| crate::os_router::OsApiRouter::is_libm_symbol(name))
                        && !needed.iter().any(|n| n == "libm.so.6")
                    {
                        needed.push("libm.so.6".to_string());
                    }
                    elf_info.needed_libs = needed;
                    if !ctx.config.shared && !ctx.config.export_all {
                        elf_info.exports = crate::elf::dynamic::executable_exports(
                            &ctx.config.exports,
                            &ctx.config.libraries,
                            &elf_info.dynamic_relocs,
                        );
                    }

                    if ctx.config.shared {
                        elf_info.soname = ctx
                            .config
                            .output_path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .map(|s| s.to_string());
                    }
                }

                let static_info = crate::elf::dynamic::ElfLinkInfo {
                    strip_symtab: compact,
                    ..Default::default()
                };
                ElfWriter::write_elf(
                    &ctx.config.output_path,
                    &ctx.config.target,
                    ctx.layout.entry_va,
                    &ctx.layout.merged_sections,
                    emit_symbols,
                    build_id_bytes.as_ref().map(|b| &b[..20]),
                    ctx.config.shared,
                    if elf_dynamic_mode {
                        Some(&elf_info)
                    } else if compact {
                        Some(&static_info)
                    } else {
                        None
                    },
                )?;
            }
            ObjectFormat::Pe => {
                // The import table and base relocations were built once during
                // layout (the same table whose IAT addresses were patched into
                // import thunks). Rebuilding them here from a differently
                // ordered symbol set would desynchronize the .idata bytes from
                // the patched code, so the layout result is authoritative.
                PeWriter::write_executable_with_layout(
                    &ctx.config.output_path,
                    &ctx.config.target,
                    ctx.layout.entry_va,
                    &ctx.layout.merged_sections,
                    emit_symbols,
                    &[],
                    ctx.layout.pe_import_info.as_ref(),
                    ctx.layout.pe_tls_info.as_ref(),
                    &ctx.layout.base_relocs,
                    &ctx.layout.base_relocs32,
                    ctx.config.shared,
                )?;
            }
            ObjectFormat::MachO => {
                // Prefer an explicit install_name; otherwise use
                // `@loader_path/<basename>` so a sibling PIE can dlopen the
                // dylib without an rpath (Phase 16 item 5).
                let default_install = ctx
                    .config
                    .output_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| format!("@loader_path/{n}"));
                let install_name_str = ctx
                    .config
                    .install_name
                    .as_deref()
                    .or(default_install.as_deref());

                // Mach-O images are always dynamically linked metadata-wise:
                // every executable is PIE (rebasing) and shared libraries
                // carry an export trie. Export names use the C ABI underscore
                // so `dlsym("_foo")` matches the trie and nlist.
                let macho_exports: Vec<crate::macho::dynamic::MachOExport> = if ctx.config.shared {
                    emit_symbols
                        .iter()
                        .filter(|s| {
                            s.is_defined && !s.is_local() && !s.is_imported && !s.name.is_empty()
                        })
                        .map(|s| crate::macho::dynamic::MachOExport {
                            name: crate::macho::writer::macho_abi_export_name(&s.name),
                            address: s.value,
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let macho_info = crate::macho::dynamic::MachODynamicInfo {
                    imports: ctx.layout.macho_imports.clone(),
                    rebases: ctx.layout.macho_rebases.clone(),
                    binds: ctx.layout.macho_binds.clone(),
                    exports: macho_exports,
                };
                MachOWriter::write_macho_with_options(
                    &ctx.config.output_path,
                    &ctx.config.target,
                    ctx.layout.entry_va,
                    &ctx.layout.merged_sections,
                    emit_symbols,
                    &crate::macho::writer::MachoEmitOptions {
                        is_shared: ctx.config.shared,
                        libraries: &ctx.config.libraries,
                        install_name: install_name_str,
                        dynamic: Some(&macho_info),
                        identifier: "",
                        rpaths: &ctx.config.rpaths,
                    },
                )?;
            }
            ObjectFormat::Wasm => {
                // The plan is built from the input objects, not the merged
                // sections: merging keeps concatenated CODE payloads and folds
                // the type/function tables into `.rodata`, which the module
                // writer cannot re-emit.
                let wasm_info = crate::wasm::WasmLinkInfo::build(
                    &ctx.objects,
                    Some(ctx.config.effective_entry()),
                    &ctx.config.exports,
                    ctx.config.export_all,
                )?;
                // Rewrite the object-local placeholders (function/global
                // indices, data addresses) to the plan's final numbers before
                // the writer copies the payloads verbatim.
                crate::wasm::apply_relocations(&mut ctx.objects, &wasm_info)?;
                WasmWriter::write_binary(
                    &ctx.config.output_path,
                    &ctx.config.target,
                    &ctx.objects,
                    &wasm_info,
                )?;
            }
            ObjectFormat::Xcoff => {
                crate::xcoff::XcoffWriter::write_executable(
                    &ctx.config.output_path,
                    &ctx.config.target,
                    ctx.layout.entry_va,
                    &ctx.layout.merged_sections,
                    emit_symbols,
                )?;
            }
            ObjectFormat::GpuFatbin => {
                crate::accelerators::GpuFatbinWriter::write_fatbin(
                    &ctx.config.output_path,
                    &ctx.layout.merged_sections,
                    emit_symbols,
                )?;
            }
            ObjectFormat::QirQuantum => {
                crate::quantum::QuantumPackageWriter::write_qir_artifact(
                    &ctx.config.output_path,
                    &ctx.layout.merged_sections,
                    emit_symbols,
                )?;
            }
            ObjectFormat::AdeshNative => {
                // Adesh native object writer
                let mut dummy_obj = crate::object::ObjectFile::new(
                    ctx.config.output_path.clone(),
                    ctx.config.target.clone(),
                    0,
                );
                // Map each input section to its merged output section index so
                // the emitted symbols carry a valid section index (otherwise
                // the output cannot be re-linked).
                let mut input_sec_to_out: std::collections::HashMap<(usize, usize), usize> =
                    std::collections::HashMap::new();
                for (out_idx, sec) in ctx.layout.merged_sections.iter().enumerate() {
                    for &(f_idx, s_idx, _) in &sec.input_sections {
                        input_sec_to_out.insert((f_idx, s_idx), out_idx);
                    }
                }
                for sec in &ctx.layout.merged_sections {
                    dummy_obj.add_section(crate::section::Section {
                        name: sec.name.clone(),
                        kind: sec.kind,
                        flags: sec.flags,
                        alignment: sec.alignment,
                        virtual_address: sec.virtual_address,
                        file_offset: sec.file_offset,
                        size: sec.size,
                        data: sec.data.clone(),
                        relocations: Vec::new(),
                        comdat_group: None,
                        file_index: Some(0),
                        is_live: true,
                        is_folded: false,
                        folded_into: None,
                    });
                }
                for sym in emit_symbols {
                    let mut out_sym = sym.clone();
                    out_sym.section_index = sym
                        .file_index
                        .zip(sym.section_index)
                        .and_then(|key| input_sec_to_out.get(&key).copied())
                        .or_else(|| {
                            ctx.layout.merged_sections.iter().position(|sec| {
                                sec.size > 0
                                    && sym.value >= sec.virtual_address
                                    && sym.value < sec.virtual_address + sec.size
                            })
                        });
                    dummy_obj.add_symbol(out_sym);
                }
                crate::object::writer::ObjectWriter::write_to_file(
                    &dummy_obj,
                    &ctx.config.output_path,
                )?;
            }
            ObjectFormat::DosCom | ObjectFormat::DosMz => {
                crate::dos::emit_dos_executable(&ctx.objects, &ctx.config, &program_entry_symbol)?;
            }
            ObjectFormat::Dsp56kLod => {
                crate::dsp56k::emit_dsp56k_executable(
                    &ctx.objects,
                    &ctx.config,
                    &program_entry_symbol,
                )?;
            }
            ObjectFormat::IntelHex => {
                return Err(LinkError::new(
                    ErrorCode::UnsupportedFormat,
                    format!(
                        "linker output format `{}` for target `{}` is declared in the target registry but its executable writer is not yet wired",
                        ctx.config.target.format.as_str(),
                        ctx.config.target.triple_string()
                    ),
                ));
            }
        }

        if let Some(cache) = &cache {
            let warnings: Vec<String> = ctx
                .resolver
                .warnings
                .iter()
                .chain(&ctx.layout.warnings)
                .cloned()
                .collect();
            cache.save(&ctx.config, &warnings);
        }

        let elapsed_micros = start_time.elapsed().as_micros() as u64;
        let elapsed = (elapsed_micros / 1000) as u128;

        // Emit real Linker Diagnostics telemetry to ARO Observatory
        #[cfg(feature = "monitor")]
        if let Ok(session_id) = std::env::var("ADESH_OBSERVATORY_SESSION") {
            let output_size_bytes = std::fs::metadata(&ctx.config.output_path)
                .ok()
                .map(|m| m.len());
            let target_triple = ctx.config.target.to_string();
            let output_format = format!("{:?}", ctx.config.target.format);
            let input_objects_count = ctx.objects.len();
            let symbol_count = emit_symbols.len();
            let section_count = ctx.layout.merged_sections.len();

            adesh_monitor_core::ipc::TelemetryClient::new(session_id).emit(
                adesh_monitor_protocol::EventPayload::LinkerStage(
                    adesh_monitor_protocol::LinkerStageEvent {
                        stage_name: "link_executable".to_string(),
                        target_triple,
                        output_format,
                        input_objects_count,
                        symbol_count,
                        section_count,
                        output_size_bytes,
                        duration_micros: elapsed_micros,
                        success: true,
                        error_message: None,
                    },
                ),
            );
        }

        // 10. Write Link Map if requested
        if let Some(ref map_p) = ctx.config.map_file {
            LinkMapGenerator::write_map_to_file(
                &ctx.objects,
                &ctx.layout,
                ctx.config.map_format,
                map_p,
            )?;
        }

        // 11. Print Link Report and Dependency Graph if requested
        if ctx.config.report {
            LinkMapGenerator::print_report(
                &ctx.objects,
                &ctx.layout,
                removed_sections,
                folded_sections,
                elapsed,
            );
        }
        if ctx.config.dependency_graph {
            LinkMapGenerator::print_dependency_graph(&ctx.objects);
        }

        if ctx.config.verbose {
            println!(
                "adeslink: successfully linked `{}` for target `{}` in {} ms",
                ctx.config.output_path.display(),
                ctx.config.target,
                elapsed
            );
        }

        Ok(())
    }
}
