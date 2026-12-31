//! Build Command Implementation
//!
//! This module provides the unified `build` command for AOT compilation.
//! It routes to the same AOT pipeline as `compile-aot` but with a more
//! user-friendly interface and automatic output inference.

use std::path::{Path, PathBuf};

use crate::cli::ui::{BuildProgress, colors};

/// Output type for build command
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EmitType {
    /// Native executable (default)
    #[default]
    Executable,
    /// Object file only
    Object,
    /// Native ADOB object
    Adob,
    /// Static library
    StaticLib,
    /// Shared/dynamic library
    SharedLib,
    /// Assembly output
    Assembly,
    /// WebAssembly module
    Wasm,
}

impl EmitType {
    /// Parse from string
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "exe" | "executable" | "bin" => Some(EmitType::Executable),
            "obj" | "object" | "o" => Some(EmitType::Object),
            "adob" => Some(EmitType::Adob),
            "lib" | "static" | "staticlib" | "a" => Some(EmitType::StaticLib),
            "dylib" | "shared" | "sharedlib" | "so" | "dll" => Some(EmitType::SharedLib),
            "asm" | "assembly" | "s" => Some(EmitType::Assembly),
            "wasm" | "wat" => Some(EmitType::Wasm),
            _ => None,
        }
    }

    /// Convert to AOT OutputFormat
    pub fn to_aot_format(&self) -> crate::backends::cranelift_aot::OutputFormat {
        use crate::backends::cranelift_aot::OutputFormat;
        match self {
            EmitType::Executable => OutputFormat::Executable,
            EmitType::Object | EmitType::Adob | EmitType::Wasm => OutputFormat::Object,
            EmitType::StaticLib => OutputFormat::StaticLib,
            EmitType::SharedLib => OutputFormat::SharedLib,
            EmitType::Assembly => OutputFormat::Assembly,
        }
    }
}

/// Unified build configuration
#[derive(Debug, Clone)]
pub struct AotBuildConfig {
    /// Input source file
    pub input: PathBuf,
    /// Output path (optional, auto-inferred if not specified)
    pub output: Option<PathBuf>,
    /// Optimization level (0-3, 4=Os, 5=Oz)
    pub opt_level: u8,
    /// Output format/type
    pub emit: EmitType,
    /// Target triple for cross-compilation
    pub target: Option<String>,
    /// Codegen backend (e.g. "adesh", "cranelift")
    pub codegen_backend: String,
    /// Include debug information
    pub debug_info: bool,
    /// Fast compilation mode (skip optimizations for rapid iteration)
    pub fast_compile: bool,
    /// Generate C header file (path or auto-generate)
    pub emit_header: Option<PathBuf>,
    /// Print where the program uses boxed values, and why.
    pub emit_boxing_report: bool,
    /// Include directories (-I)
    pub include_dirs: Vec<PathBuf>,
    /// Library search paths (-L)
    pub lib_dirs: Vec<PathBuf>,
    /// Libraries to link (-l)
    pub link_libs: Vec<String>,
    /// Extra linker arguments
    pub linker_args: Vec<String>,
    /// Verbose output
    pub verbose: bool,
    /// Check only (don't emit output)
    pub check_only: bool,
    /// Dry run (show what would be done)
    pub dry_run: bool,
    /// Library mode (skip main function)
    pub library_mode: bool,
    /// Run after building
    pub run_after_build: bool,
    /// Arguments to pass to the program when running
    pub program_args: Vec<String>,
    /// Quiet mode (no progress spinner)
    pub quiet: bool,
    /// Compile a specific binary from src/bin/
    pub bin: Option<String>,
    /// Compile all binaries in src/bin/
    pub bins: bool,
    /// Incremental compilation caching (default: true)
    pub incremental: bool,
    /// Force rebuild, bypassing compilation cache
    pub force_rebuild: bool,
    /// Clear compilation cache before building
    pub clear_cache: bool,
    /// Deterministic build output
    pub deterministic: bool,
    /// Enable Link-Time Optimization (whole-program LTO)
    pub lto: bool,
    /// Native profile generation or consumption.
    pub pgo: Option<adesh_codegen::opt::pgo::PgoConfig>,
    /// Delegate the final link step to an external LLVM toolchain
    /// (clang + lld/lld-link) instead of the built-in adeshlink engine.
    /// Requires an external LLVM installation; verify with
    /// `adesh gpu-check --external-linker`.
    pub external_linker: bool,
    /// Opt out of linking the precompiled native standard library (`libadesh_std.adob`).
    pub no_stdlib: bool,
    /// Explicit path to a precompiled native standard library `.adob` or `ADBB` bundle.
    pub stdlib_path: Option<PathBuf>,
    /// Comma-separated WASM target features (`simd128`, `bulk-memory`, …).
    pub wasm_features: String,
    /// Print the WASM optimization report after codegen.
    pub wasm_opt_report: bool,
}

impl Default for AotBuildConfig {
    fn default() -> Self {
        Self {
            input: PathBuf::new(),
            output: None,
            opt_level: 3,
            emit: EmitType::Executable,
            target: None,
            codegen_backend: "adesh".to_string(),
            debug_info: false,
            fast_compile: false,
            emit_header: None,
            emit_boxing_report: false,
            include_dirs: Vec::new(),
            lib_dirs: Vec::new(),
            link_libs: Vec::new(),
            linker_args: Vec::new(),
            verbose: false,
            check_only: false,
            dry_run: false,
            library_mode: false,
            run_after_build: false,
            program_args: Vec::new(),
            quiet: false,
            bin: None,
            bins: false,
            incremental: true,
            force_rebuild: false,
            clear_cache: false,
            deterministic: false,
            wasm_features: String::new(),
            wasm_opt_report: false,
            lto: false,
            pgo: None,
            external_linker: false,
            no_stdlib: false,
            stdlib_path: None,
        }
    }
}

impl AotBuildConfig {
    /// Create a new build config for the given input file
    pub fn new(input: PathBuf) -> Self {
        Self {
            input,
            ..Default::default()
        }
    }

    /// Get the output path, inferring it from input if not specified
    pub fn get_output_path(&self) -> PathBuf {
        if let Some(ref output) = self.output {
            // If output is specified, use it (possibly with extension added)
            self.ensure_extension(output.clone())
        } else {
            // Infer from input file
            self.infer_output_path()
        }
    }

    /// Infer output path from input file
    fn infer_output_path(&self) -> PathBuf {
        let stem = self
            .input
            .file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "output".to_string());

        let base_name = match self.emit {
            EmitType::StaticLib | EmitType::SharedLib => {
                // Add lib prefix on Unix-like systems
                if self.target_os() != adesh_object::OperatingSystem::Windows {
                    format!("lib{}", stem)
                } else {
                    stem
                }
            }
            _ => stem,
        };

        let path = self
            .input
            .parent()
            .map(|p| p.join(&base_name))
            .unwrap_or_else(|| PathBuf::from(&base_name));

        self.ensure_extension(path)
    }

    /// Ensure the output path has the correct extension
    fn ensure_extension(&self, mut path: PathBuf) -> PathBuf {
        let extension = self.get_platform_extension();

        // Only add extension if path doesn't already have one
        if path.extension().is_none() {
            if let Some(ext) = extension {
                path.set_extension(ext);
            }
        }

        path
    }

    /// Get the platform-appropriate extension for the output type
    fn get_platform_extension(&self) -> Option<&'static str> {
        if self.codegen_backend == "wasm-standalone" {
            return Some(if self.emit == EmitType::Object {
                "o"
            } else {
                "wasm"
            });
        }
        let os = self.target_os();
        match self.emit {
            EmitType::Executable => {
                if os == adesh_object::OperatingSystem::Windows {
                    Some("exe")
                } else {
                    None // No extension on Unix
                }
            }
            EmitType::Object => {
                if os == adesh_object::OperatingSystem::Windows {
                    Some("obj")
                } else {
                    Some("o")
                }
            }
            EmitType::Adob => Some("adob"),
            EmitType::StaticLib => {
                if os == adesh_object::OperatingSystem::Windows {
                    Some("lib")
                } else {
                    Some("a")
                }
            }
            EmitType::SharedLib => {
                if os == adesh_object::OperatingSystem::Windows {
                    Some("dll")
                } else if os == adesh_object::OperatingSystem::MacOS {
                    Some("dylib")
                } else {
                    Some("so")
                }
            }
            EmitType::Assembly => {
                if os == adesh_object::OperatingSystem::Windows {
                    Some("asm")
                } else {
                    Some("s")
                }
            }
            EmitType::Wasm => Some("wasm"),
        }
    }

    fn target_os(&self) -> adesh_object::OperatingSystem {
        self.target
            .as_deref()
            .and_then(|triple| adesh_object::TargetDescriptor::from_triple(triple).ok())
            .unwrap_or_else(adesh_object::TargetDescriptor::host)
            .operating_system
    }

    /// Convert to AotOptions for the existing pipeline
    pub fn to_aot_options(&self) -> crate::backends::cranelift_aot::AotOptions {
        // Route the final link through the external LLVM bridge
        // (clang + lld/lld-link) instead of the built-in adeshlink engine.
        // The sentinel arg below is recognized (and stripped) by the linking
        // layer; it must never go into `flags`, because Cranelift forwards
        // `flags` to its own settings parser and rejects unknown names.
        let mut extra_linker_args = self.linker_args.clone();
        if self.external_linker {
            extra_linker_args.push("--external-linker".to_string());
        }
        crate::backends::cranelift_aot::AotOptions {
            opt_level: self.opt_level,
            target_triple: self.target.clone(),
            output_format: self.emit.to_aot_format(),
            debug_info: self.debug_info,
            flags: std::collections::HashMap::new(),
            library_mode: self.library_mode,
            include_dirs: self
                .include_dirs
                .iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect(),
            lib_dirs: self
                .lib_dirs
                .iter()
                .map(|p| p.to_string_lossy().to_string())
                .collect(),
            link_libs: self.link_libs.clone(),
            extra_linker_args,
            fast_compile: self.fast_compile,
            enable_dead_code_elimination: true,
            enable_lto: self.lto,
            incremental: self.incremental,
            cache_dir: None,
            force_rebuild: self.force_rebuild,
        }
    }

    /// Display build plan (for --dry-run)
    pub fn display_plan(&self) {
        let output = self.get_output_path();

        println!(
            "{}{}Build Plan:{}",
            colors::BOLD,
            colors::CYAN,
            colors::RESET
        );
        println!(
            "  {}Input:{}        {}",
            colors::GREEN,
            colors::RESET,
            self.input.display()
        );
        println!(
            "  {}Output:{}       {}",
            colors::GREEN,
            colors::RESET,
            output.display()
        );
        println!(
            "  {}Format:{}       {:?}",
            colors::GREEN,
            colors::RESET,
            self.emit
        );
        println!(
            "  {}Optimization:{} {}{}",
            colors::GREEN,
            colors::RESET,
            match self.opt_level {
                4 => "Os".to_string(),
                5 => "Oz".to_string(),
                level => format!("O{}", level),
            },
            if self.fast_compile {
                format!(" {}(fast mode - no optimization)", colors::YELLOW)
            } else {
                String::new()
            }
        );

        if self.lto {
            println!(
                "  {}LTO:{}          enabled (whole-program optimization)",
                colors::GREEN,
                colors::RESET
            );
        }

        if self.fast_compile {
            println!(
                "  {}Mode:{}         🚀 Development (lightning-fast compilation)",
                colors::GREEN,
                colors::RESET
            );
        }

        if let Some(ref target) = self.target {
            println!(
                "  {}Target:{}       {}",
                colors::GREEN,
                colors::RESET,
                target
            );
        } else {
            println!("  {}Target:{}       (host)", colors::GREEN, colors::RESET);
        }

        if self.debug_info {
            println!("  {}Debug info:{}   enabled", colors::GREEN, colors::RESET);
        }

        if let Some(ref header) = self.emit_header {
            println!(
                "  {}Header:{}       {}",
                colors::GREEN,
                colors::RESET,
                header.display()
            );
        }

        if !self.include_dirs.is_empty() {
            println!(
                "  {}Include dirs:{} {:?}",
                colors::GREEN,
                colors::RESET,
                self.include_dirs
            );
        }

        if !self.lib_dirs.is_empty() {
            println!(
                "  {}Lib dirs:{}     {:?}",
                colors::GREEN,
                colors::RESET,
                self.lib_dirs
            );
        }

        if !self.link_libs.is_empty() {
            println!(
                "  {}Link libs:{}    {:?}",
                colors::GREEN,
                colors::RESET,
                self.link_libs
            );
        }

        if self.run_after_build {
            println!("  {}Run after:{}    yes", colors::GREEN, colors::RESET);
            if !self.program_args.is_empty() {
                println!(
                    "  {}Args:{}         {:?}",
                    colors::GREEN,
                    colors::RESET,
                    self.program_args
                );
            }
        }
    }
}

/// Parse build command arguments
pub fn parse_build_args(
    args: &[String],
    start_index: usize,
) -> Result<(AotBuildConfig, bool), String> {
    let mut config = AotBuildConfig::default();
    let mut i = start_index;
    let mut input_found = false;
    let mut is_run_subcommand = false;

    // Check for "run" subcommand
    if i < args.len() && args[i] == "run" {
        is_run_subcommand = true;
        config.run_after_build = true;
        i += 1;
    }

    while i < args.len() {
        let arg = &args[i];

        // Handle -- separator (args after this go to the program)
        if arg == "--" {
            // Collect remaining args for the program
            config.program_args = args[i + 1..].to_vec();
            break;
        }

        match arg.as_str() {
            // Output specification
            "-o" | "--output" => {
                if i + 1 >= args.len() {
                    return Err("-o requires an output path".to_string());
                }
                config.output = Some(PathBuf::from(&args[i + 1]));
                i += 2;
                continue;
            }

            // Optimization levels
            "-O0" | "--opt=0" => config.opt_level = 0,
            "-O1" | "--opt=1" => config.opt_level = 1,
            "-O2" | "--opt=2" => config.opt_level = 2,
            "-O3" | "--opt=3" | "--release" => config.opt_level = 3,
            "-Os" | "--opt=s" | "--opt=Os" => config.opt_level = 4,
            "-Oz" | "--opt=z" | "--opt=Oz" => config.opt_level = 5,
            "--opt-level" => {
                let Some(level) = args.get(i + 1) else {
                    return Err("--opt-level requires a value".to_string());
                };
                config.opt_level = parse_build_opt_level(level)?;
                i += 1;
            }
            _ if arg.starts_with("--opt-level=") => {
                config.opt_level = parse_build_opt_level(&arg["--opt-level=".len()..])?;
            }
            "--fast" => {
                config.fast_compile = true;
                config.opt_level = 0;
            }

            // Debug info
            "-g" | "--debug" => config.debug_info = true,

            // Output types
            "-c" | "--compile-only" => config.emit = EmitType::Object,
            "-S" | "--emit-asm" => config.emit = EmitType::Assembly,
            "--lib" | "--static" => {
                config.emit = EmitType::StaticLib;
                config.library_mode = true;
            }
            "--shared" | "--dylib" | "--dll" | "--so" => {
                config.emit = EmitType::SharedLib;
                config.library_mode = true;
            }
            "--object" | "--obj" | "--emit-object" | "--emit-obj" => config.emit = EmitType::Object,
            "--emit-adob" | "--adob" => config.emit = EmitType::Adob,
            "--wasm" | "--emit-wasm" => config.emit = EmitType::Wasm,

            // Emit type explicit
            "--emit" => {
                let Some(emit_str) = args.get(i + 1) else {
                    return Err("--emit requires an output type".to_string());
                };
                config.emit = EmitType::from_str(emit_str)
                    .ok_or_else(|| format!("Unknown emit type: {}", emit_str))?;
                if matches!(config.emit, EmitType::StaticLib | EmitType::SharedLib) {
                    config.library_mode = true;
                }
                i += 1;
            }
            _ if arg.starts_with("--emit=") => {
                let emit_str = &arg[7..];
                config.emit = EmitType::from_str(emit_str)
                    .ok_or_else(|| format!("Unknown emit type: {}", emit_str))?;
                if matches!(config.emit, EmitType::StaticLib | EmitType::SharedLib) {
                    config.library_mode = true;
                }
            }
            "--library-mode" | "--lib-mode" => {
                config.library_mode = true;
                if matches!(config.emit, EmitType::Executable) {
                    config.emit = EmitType::StaticLib;
                }
            }

            // Codegen backend and deterministic flags
            _ if arg.starts_with("--codegen=") => {
                config.codegen_backend = arg["--codegen=".len()..].to_string();
            }
            "--deterministic" => {
                config.deterministic = true;
            }
            "--wasm-opt-report" => {
                config.wasm_opt_report = true;
            }
            "--features" => {
                let feats = args.get(i + 1).cloned().ok_or_else(|| {
                    "`--features` requires a comma-separated feature list".to_string()
                })?;
                config.wasm_features = feats;
                i += 1;
            }
            _ if arg.starts_with("--features=") => {
                config.wasm_features = arg["--features=".len()..].to_string();
            }
            "--strip" | "-s" => {
                config.linker_args.push("-s".to_string());
            }

            // LTO optimization
            "--lto" | "--enable-lto" => config.lto = true,
            // Dead-code elimination is always performed by codegen/adeshlink.
            "--enable-dce" | "--dce" => {}
            _ if arg.starts_with("--pgo=") => {
                use adesh_codegen::opt::pgo::{PgoConfig, PgoMode};
                let value = &arg["--pgo=".len()..];
                let mut pgo = PgoConfig::default();
                if value == "generate" {
                    pgo.mode = PgoMode::Generate;
                } else if let Some(path) = value.strip_prefix("use=")
                    && !path.is_empty()
                {
                    pgo.mode = PgoMode::Use;
                    pgo.profile_path = Some(PathBuf::from(path));
                } else {
                    return Err(
                        "PGO mode not supported; use --pgo=generate or --pgo=use=<path>".into(),
                    );
                }
                config.pgo = Some(pgo);
            }
            "--no-lto" | "--disable-lto" => config.lto = false,
            _ if arg.starts_with("--lto=") => {
                let mode = &arg[6..];
                config.lto = mode != "off" && mode != "no" && mode != "false";
            }

            // Native standard library archive controls (Phase 19.7)
            "--no-std" | "--no-stdlib" => config.no_stdlib = true,
            "--stdlib" => {
                if i + 1 >= args.len() {
                    return Err("--stdlib requires an archive path".to_string());
                }
                config.stdlib_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
                continue;
            }
            _ if arg.starts_with("--stdlib=") => {
                let path = &arg["--stdlib=".len()..];
                if path.is_empty() {
                    return Err("--stdlib= requires a non-empty path".to_string());
                }
                config.stdlib_path = Some(PathBuf::from(path));
            }

            // External linker bridge: delegate the final link step to an
            // external LLVM toolchain (clang + lld/lld-link) instead of the
            // built-in adeshlink engine. Verify readiness with
            // `adesh gpu-check --external-linker`.
            "--external-linker" | "--external-toolchain" | "--use-llvm" => {
                config.external_linker = true;
            }

            // Target triple
            _ if arg.starts_with("--target=") => {
                config.target = Some(arg[9..].to_string());
            }
            "--target" => {
                if i + 1 >= args.len() {
                    return Err("--target requires a target triple".to_string());
                }
                config.target = Some(args[i + 1].clone());
                i += 2;
                continue;
            }

            "--emit-boxing-report" => config.emit_boxing_report = true,

            // Header generation
            "--emit-header" => {
                if i + 1 < args.len() && !args[i + 1].starts_with("-") {
                    config.emit_header = Some(PathBuf::from(&args[i + 1]));
                    i += 2;
                    continue;
                } else {
                    // Auto-generate header path
                    config.emit_header = Some(PathBuf::new());
                }
            }

            // Include directories
            _ if arg.starts_with("-I") => {
                if arg.len() > 2 {
                    config.include_dirs.push(PathBuf::from(&arg[2..]));
                } else if i + 1 < args.len() {
                    config.include_dirs.push(PathBuf::from(&args[i + 1]));
                    i += 2;
                    continue;
                }
            }

            // Library directories
            _ if arg.starts_with("-L") => {
                if arg.len() > 2 {
                    config.lib_dirs.push(PathBuf::from(&arg[2..]));
                } else if i + 1 < args.len() {
                    config.lib_dirs.push(PathBuf::from(&args[i + 1]));
                    i += 2;
                    continue;
                }
            }

            // Link libraries
            _ if arg.starts_with("-l") => {
                if arg.len() > 2 {
                    config.link_libs.push(arg[2..].to_string());
                } else if i + 1 < args.len() {
                    config.link_libs.push(args[i + 1].clone());
                    i += 2;
                    continue;
                }
            }

            // Binary target specification (cargo-like)
            "--bin" => {
                if i + 1 >= args.len() {
                    return Err("--bin requires a binary name".to_string());
                }
                config.bin = Some(args[i + 1].clone());
                i += 2;
                continue;
            }
            "--bins" => config.bins = true,

            // Incremental caching
            "--incremental" => config.incremental = true,
            "--no-incremental" | "--no-cache" => config.incremental = false,
            "-f" | "--force" => config.force_rebuild = true,
            "--clear-cache" => config.clear_cache = true,

            // Verbose
            "-v" | "--verbose" => config.verbose = true,

            // Quiet mode
            "-q" | "--quiet" => config.quiet = true,

            // Check only
            "--check" => config.check_only = true,

            // Dry run
            "--dry-run" => config.dry_run = true,

            // Run after build (explicit flag)
            "--run" => config.run_after_build = true,

            // Skip help/version (handled elsewhere)
            "-h" | "--help" | "--version" => {}

            // Positional argument (input file)
            _ if !arg.starts_with("-") => {
                if !input_found {
                    config.input = PathBuf::from(arg);
                    input_found = true;
                } else {
                    // Second positional could be output (legacy support)
                    config.output = Some(PathBuf::from(arg));
                }
            }

            // Unknown option
            _ => {
                if arg.starts_with("-") {
                    return Err(format!("Unknown option: {}", arg));
                }
            }
        }

        i += 1;
    }

    if !input_found && config.bin.is_none() && !config.bins {
        // If we can discover an adesh.adl project containing src/main.adesh, we can default to it
        let current_dir = std::env::current_dir().unwrap_or_default();
        let project_found =
            crate::ecosystem::project::ProjectLayout::discover(&current_dir).is_some();
        if !project_found {
            return Err("No input file specified".to_string());
        }
    }

    // Auto-generate header path if requested but not specified
    if config.emit_header == Some(PathBuf::new()) {
        let output = config.get_output_path();
        config.emit_header = Some(output.with_extension("h"));
    }

    Ok((config, is_run_subcommand))
}

/// Resolve a config into one or more concrete binary build targets
pub fn resolve_project_targets(config: &AotBuildConfig) -> Result<Vec<AotBuildConfig>, String> {
    // If input is specified, we build exactly that file
    if !config.input.as_os_str().is_empty() {
        return Ok(vec![config.clone()]);
    }

    // Try to discover project layout
    let current_dir = std::env::current_dir().map_err(|e| e.to_string())?;
    let layout = match crate::ecosystem::project::ProjectLayout::discover(&current_dir) {
        Some(l) => l,
        None => {
            return Err("No input file specified, and no adesh.adl project found in current directory or parents.".to_string());
        }
    };

    let bin_dir = layout.root.join("src").join("bin");

    // 1. If a specific binary name is requested (--bin name)
    if let Some(ref bin_name) = config.bin {
        let bin_file = bin_dir.join(format!("{}.adesh", bin_name));
        if !bin_file.exists() {
            return Err(format!(
                "Binary '{}' not found (expected file at {})",
                bin_name,
                bin_file.display()
            ));
        }
        let mut target_config = config.clone();
        target_config.input = bin_file;
        let output_name = if cfg!(windows) {
            format!("{}.exe", bin_name)
        } else {
            bin_name.clone()
        };
        target_config.output = Some(layout.root.join("target").join("bin").join(output_name));
        return Ok(vec![target_config]);
    }

    // 2. Otherwise, collect default targets: src/main.adesh and/or src/bin/*.adesh
    let mut targets = Vec::new();
    let mut main_file_found = false;

    // Check if default main src/main.adesh exists
    let main_file = layout.root.join("src").join("main.adesh");
    if main_file.exists() {
        let mut main_config = config.clone();
        main_config.input = main_file;
        let proj_name = layout
            .load_manifest()
            .ok()
            .and_then(|m| m.project_name())
            .unwrap_or_else(|| "main".to_string());
        let output_name = if cfg!(windows) {
            format!("{}.exe", proj_name)
        } else {
            proj_name
        };
        main_config.output = Some(layout.root.join("target").join(output_name));
        targets.push(main_config);
        main_file_found = true;
    }

    // Scan src/bin/*.adesh for binaries
    if bin_dir.exists() && bin_dir.is_dir() {
        if let Ok(entries) = std::fs::read_dir(&bin_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() && path.extension().and_then(|s| s.to_str()) == Some("adesh") {
                    let bin_name = path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap()
                        .to_string();

                    // If --bins was specified, or if we are building default targets (when not running)
                    if config.bins || !config.run_after_build {
                        let mut bin_config = config.clone();
                        bin_config.input = path;
                        let output_name = if cfg!(windows) {
                            format!("{}.exe", bin_name)
                        } else {
                            bin_name
                        };
                        bin_config.output =
                            Some(layout.root.join("target").join("bin").join(output_name));
                        targets.push(bin_config);
                    }
                }
            }
        }
    }

    if targets.is_empty() {
        if !main_file_found {
            return Err(
                "No entry points found. Expected src/main.adesh or files in src/bin/".to_string(),
            );
        }
    }

    Ok(targets)
}

/// Execute the build command
fn parse_build_opt_level(level: &str) -> Result<u8, String> {
    match level.to_ascii_lowercase().as_str() {
        "os" | "s" => Ok(4),
        "oz" | "z" => Ok(5),
        numeric => {
            let parsed = numeric
                .parse::<u8>()
                .map_err(|_| format!("Invalid optimization level: {level}"))?;
            if parsed <= 3 {
                Ok(parsed)
            } else {
                Err(format!("Invalid optimization level: {level}"))
            }
        }
    }
}

pub fn execute_build(config: &AotBuildConfig) -> Result<PathBuf, String> {
    use crate::backends::cranelift_aot::aot_compile_with_options;
    use std::fs;
    if config.codegen_backend == "wasm-standalone" {
        if config
            .target
            .as_deref()
            .is_some_and(|t| t != "wasm32-unknown-unknown")
            || (config.target.is_none() && config.emit != EmitType::Wasm)
        {
            return Err("wasm-standalone currently requires --target wasm32-unknown-unknown or --emit=wasm; WASI adapters are not implemented".into());
        }
        if !matches!(
            config.emit,
            EmitType::Executable | EmitType::Wasm | EmitType::Object
        ) || config.external_linker
            || config.run_after_build
            || config.lto
            || config.pgo.is_some()
            || !config.link_libs.is_empty()
            || !config.linker_args.is_empty()
            || config.emit_header.is_some()
        {
            return Err("unsupported standalone WASM output/link/runtime option".into());
        }
    }
    if config.pgo.is_some()
        && (config.codegen_backend != "adesh"
            || !matches!(
                config.emit,
                EmitType::Executable | EmitType::Adob | EmitType::Object
            ))
    {
        return Err("PGO requires native adesh codegen and executable or ADOB output".into());
    }

    if config.clear_cache {
        let cache = crate::backends::aot::cache::AotCompilationCache::new(None, true);
        if let Ok(count) = cache.clear() {
            if !config.quiet {
                println!("🧹 Cleared {} compilation cache artifacts", count);
            }
        }
    }

    // Read source file
    let src = fs::read_to_string(&config.input)
        .map_err(|e| format!("Failed to read input file: {}", e))?;

    // Dry run - just show what would be done
    if config.dry_run {
        config.display_plan();
        return Ok(config.get_output_path());
    }

    // Check only - parse and validate without emitting
    if config.check_only {
        use crate::backends::lir_lower::hir_to_lir;

        let progress = if !config.quiet {
            Some(BuildProgress::new("Checking"))
        } else {
            None
        };

        // 1. Mandatory static type checking
        let input_path_str = config.input.to_string_lossy();
        crate::types::type_system::check_module_in(&src, Some(&input_path_str))
            .map_err(|e| format!("Type Error: {}", e))?;

        // 2. Mandatory ownership, borrowing, lifetime, and escape analysis
        // (also applies the RAII transformation and returns the validated HIR)
        let runtime_cfg = crate::toolchain::config::RuntimeConfig::default();
        let (validated_ast, _validated_hir) = crate::cli::parsing::check_ownership_and_parse_in(
            &src,
            &runtime_cfg,
            Some(&input_path_str),
        )
        .map_err(|e| format!("Ownership/Memory Safety Error: {}", e))?;

        // 3. Lowering validation to LIR — on the exact validated
        // (RAII-transformed) HIR produced by the gates above, not a re-parse
        // of the raw source (which would validate a different program).
        let linked_ast = crate::cli::static_imports::link_ast(
            validated_ast,
            config.input.parent().unwrap_or_else(|| Path::new(".")),
        )?;
        let validated_hir = crate::parsing::hir_lower::ast_to_hir(&linked_ast, true)?;
        if config.codegen_backend == "wasm-standalone" {
            crate::backends::wasm::standalone::validate_ast(&linked_ast)?;
            crate::backends::wasm::standalone::compile(&validated_hir, true)?;
        } else {
            let _lir = hir_to_lir(&validated_hir)?;
        }

        if let Some(p) = progress {
            p.success(&format!("{} checked successfully", config.input.display()));
        } else {
            println!("✓ {} checked successfully", config.input.display());
        }
        return Ok(config.get_output_path());
    }

    // Enforce static type checking and compile-time ownership memory safety
    // checks. The ownership pass also applies the RAII transformation to the
    // AST and returns the *validated* AST and its HIR. Every backend below
    // MUST compile exactly those artifacts: re-parsing the raw source would
    // compile an un-RAII'd program that differs from the validated one
    // (missing injected cleanup, unexecuted decorator phases) — a silent
    // wrong-code hazard.
    let input_path_str = config.input.to_string_lossy();
    crate::types::type_system::check_module_in(&src, Some(&input_path_str))
        .map_err(|e| format!("Type Error: {}", e))?;
    let runtime_cfg = crate::toolchain::config::RuntimeConfig::default();
    let (validated_ast, _validated_hir) = crate::cli::parsing::check_ownership_and_parse_in(
        &src,
        &runtime_cfg,
        Some(&input_path_str),
    )
    .map_err(|e| format!("Ownership/Memory Safety Error: {}", e))?;

    // Link the exact gated AST. Namespace calls become direct, module-unique
    // symbols and scalar constants become expressions before backend lowering.
    let root_dir = config.input.parent().unwrap_or_else(|| Path::new("."));
    let mut linked_ast = crate::cli::static_imports::link_ast(validated_ast, root_dir)
        .map_err(|e| format!("aot import error: {e}"))?;
    if config.codegen_backend == "wasm-standalone" {
        crate::backends::wasm::standalone::validate_ast(&linked_ast)?;
    }
    let validated_hir = crate::parsing::hir_lower::ast_to_hir(&linked_ast, true)?;
    // Selecting among lexical callbacks must not create an extra ARC owner
    // for every candidate. Keep library symbols and ordinary closures intact.
    let validated_hir = if config.codegen_backend == "adesh"
        && config.emit == EmitType::Executable
        && !config.library_mode
        && crate::backends::common::arc_bindings::lower_closed(&mut linked_ast, true)?
    {
        let lowered = crate::parsing::hir_lower::ast_to_hir(&linked_ast, true)?;
        crate::parsing::compile_time_memory_safety::check_memory_safety_compile_time_in(
            &lowered,
            Some(&input_path_str),
        )?;
        lowered
    } else {
        validated_hir
    };

    let output = config.get_output_path();
    if let Some(parent) = output.parent() {
        if !parent.exists() {
            fs::create_dir_all(parent).map_err(|e| {
                format!(
                    "Failed to create output directory {}: {}",
                    parent.display(),
                    e
                )
            })?;
        }
    }
    let aot_options = config.to_aot_options();

    // Get input file name for display
    let input_name = config
        .input
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| config.input.to_string_lossy().to_string());

    // Start progress spinner
    let progress = if !config.quiet {
        Some(BuildProgress::new(&format!("Compiling {}", input_name)))
    } else {
        None
    };

    let start_time = std::time::Instant::now();

    // Compile using native ADOB/Assembly/WASM pipeline or AOT pipeline
    let is_wasm = config.emit == EmitType::Wasm
        || output.extension().and_then(|s| s.to_str()) == Some("wasm")
        || config
            .target
            .as_ref()
            .map(|t| t.contains("wasm"))
            .unwrap_or(false);

    // ── --external-linker pre-flight ────────────────────────────────────────
    // The default pipeline is fully self-contained (native codegen → ADOB →
    // built-in adeshlink). `--external-linker` delegates the FINAL link to an
    // external LLVM toolchain (clang + lld/lld-link), which only makes sense
    // for pipelines that emit native object files (the Cranelift AOT backend).
    if config.external_linker {
        let needs_final_link = matches!(
            config.emit,
            EmitType::Executable | EmitType::StaticLib | EmitType::SharedLib
        );
        let uses_native_codegen = config.emit == EmitType::Adob
            || config.emit == EmitType::Assembly
            || is_wasm
            || config.codegen_backend == "adesh";

        if needs_final_link && uses_native_codegen {
            return Err(
                "--external-linker cannot be combined with the native adesh codegen backend:\n\
                 it emits ADOB objects that only the built-in adeshlink linker consumes.\n\
                 \u{2022} Drop --external-linker to link with the built-in adeshlink engine (default, no external tools), or\n\
                 \u{2022} Pass --codegen=cranelift --external-linker to delegate the final link to clang + lld."
                    .to_string(),
            );
        }

        // Verify an external LLVM toolchain (clang + lld) is actually present
        // so the failure happens here, with an actionable message, rather
        // than deep inside the link step.
        if needs_final_link {
            match crate::toolchain::resolver::resolve(None) {
                Ok(tc) => {
                    if !config.quiet {
                        println!(
                            "  --external-linker: using {} (LLVM {})",
                            tc.clang.display(),
                            tc.version.as_deref().unwrap_or("unknown")
                        );
                    }
                }
                Err(e) => {
                    return Err(format!(
                        "--external-linker requires an external LLVM toolchain (clang + lld), but none was found: {}\n\
                         \u{2022} Verify with: adesh gpu-check --external-linker\n\
                         \u{2022} Install one with: adesh toolchain --external install llvm\n\
                         \u{2022} Or drop --external-linker to use the built-in adeshlink linker (no external tools needed).",
                        e
                    ));
                }
            }
        }
    }

    // Validate the codegen backend up front so a typo fails loudly instead
    // of silently falling through to the Cranelift AOT path.
    match config.codegen_backend.as_str() {
        "adesh" | "cranelift" | "wasm-standalone" => {}
        other => {
            return Err(format!(
                "unknown codegen backend `{}` (expected `adesh`, `cranelift`, or `wasm-standalone`)",
                other
            ));
        }
    }

    let compile_result = if config.codegen_backend == "wasm-standalone" {
        let mir_opt = crate::backends::wasm::standalone::mir_opt_level_from_u8(config.opt_level);
        crate::backends::wasm::standalone::compile_with_opt(
            &validated_hir,
            config.emit == EmitType::Object,
            mir_opt,
        )
        .and_then(|bytes| fs::write(&output, bytes).map_err(|e| e.to_string()))
    } else if is_wasm {
        // A WASI target gets a real `wasi_snapshot_preview1` import set; every
        // other wasm target keeps the `env.*` ABI served by the Node loader.
        let wasm_abi = if config
            .target
            .as_ref()
            .map(|t| t.contains("wasi"))
            .unwrap_or(false)
        {
            let t = config.target.as_deref().unwrap_or("");
            if t.contains("preview2") || t.contains("wasi-p2") || t.contains("wasi_preview2") {
                crate::backends::wasm::WasmAbi::WasiPreview2
            } else {
                crate::backends::wasm::WasmAbi::WasiPreview1
            }
        } else {
            crate::backends::wasm::WasmAbi::Env
        };
        let features = crate::backends::wasm::WasmFeatureSet::parse_list(&config.wasm_features)
            .map_err(|e| e.to_string())?;
        let options = crate::backends::wasm::WasmCompileOptions {
            opt_level: config.opt_level,
            features,
            target_triple: config
                .target
                .clone()
                .unwrap_or_else(|| "wasm32-unknown-unknown".into()),
            emit_opt_report: config.wasm_opt_report,
            deterministic: config.deterministic,
        };
        crate::backends::wasm::compiler::compile_ast_to_file_with_options(
            linked_ast, &output, wasm_abi, options,
        )
        .map_err(|e| e.to_string())
    } else if config.emit == EmitType::Adob
        || config.emit == EmitType::Assembly
        || is_wasm
        || config.codegen_backend == "adesh"
    {
        let compile_native = || -> Result<(), String> {
            use adesh_codegen::targets::create_backend;
            use adesh_object::TargetDescriptor;
            use adesh_object::writer::AdobWriter;

            // The mandatory gates (type check + ownership/RAII + compile-time
            // memory safety) already produced the validated, RAII-transformed
            // HIR above. Compiling must consume exactly that program;
            // re-parsing the raw source would lower an un-RAII'd AST.
            let hir = &validated_hir;

            let target = match &config.target {
                Some(t) => TargetDescriptor::from_triple(t)
                    .map_err(|e| format!("Invalid target: {}", e))?,
                None => {
                    if is_wasm {
                        TargetDescriptor::from_triple("wasm32-unknown-unknown")
                            .map_err(|e| format!("Invalid target: {}", e))?
                    } else {
                        TargetDescriptor::host()
                    }
                }
            };

            let mut backend =
                create_backend(target.clone()).map_err(|e| format!("Backend error: {}", e))?;
            if !is_wasm && super::literal_output::emit(config, &linked_ast, &output)? {
                return Ok(());
            }
            let opt = match config.opt_level {
                0 => adesh_codegen::opt::OptLevel::O0,
                1 => adesh_codegen::opt::OptLevel::O1,
                2 => adesh_codegen::opt::OptLevel::O2,
                3 => adesh_codegen::opt::OptLevel::O3,
                4 => adesh_codegen::opt::OptLevel::Os,
                _ => adesh_codegen::opt::OptLevel::Oz,
            };
            backend.set_opt_level(opt);
            let profile = if let Some(pgo) = &config.pgo {
                let profile = if let Some(path) = &pgo.profile_path {
                    let json = fs::read_to_string(path)
                        .map_err(|e| format!("Cannot read PGO profile {}: {e}", path.display()))?;
                    Some(
                        adesh_codegen::opt::pgo::ProfileData::from_json(&json)
                            .map_err(|e| format!("Invalid PGO profile: {e}"))?,
                    )
                } else {
                    None
                };
                backend
                    .set_pgo(pgo.clone(), profile.clone())
                    .map_err(|e| e.to_string())?;
                profile
            } else {
                None
            };
            let mod_name = config
                .input
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("module");
            let base_dir = config.input.parent();
            let has_user_main =
                hir.functions.iter().any(|f| f.name == "main") || !hir.statements.is_empty();
            let mut module =
                crate::backends::native::lower_hir_module_with_base(hir, &target, base_dir)
                    .map_err(|e| e.to_string())?;
            if (config.library_mode
                || matches!(config.emit, EmitType::StaticLib | EmitType::SharedLib))
                && !has_user_main
            {
                module.functions.retain(|f| f.name != "main");
                module.exports.retain(|e| e != "main");
            }
            module.name = mod_name.to_string();
            if config.emit_boxing_report {
                print!("{}", crate::backends::native::boxing_report(&module));
            }

            // Phase 4: with --lto, emit via CompilerDriver so the IR-level
            // LtoEngine (global dead-function elimination + cross-module
            // inlining) runs before the per-module optimization pipeline.
            // The linker still applies its section-level GC+ICF+strip on top.
            let emit_adob_via_driver = |module: &adesh_codegen::machine_ir::NativeModule|
             -> Result<adesh_object::AdobObject, String> {
                let spec =
                    adesh_codegen::target_spec::TargetSpec::for_descriptor(target.clone());
                let driver_opt = match config.opt_level {
                    0 => adesh_codegen::opt::OptLevel::O0,
                    1 => adesh_codegen::opt::OptLevel::O1,
                    2 => adesh_codegen::opt::OptLevel::O2,
                    3 => adesh_codegen::opt::OptLevel::O3,
                    4 => adesh_codegen::opt::OptLevel::Os,
                    _ => adesh_codegen::opt::OptLevel::Oz,
                };
                let mut driver_cfg = adesh_codegen::driver::DriverConfig::new(spec)
                    .with_opt_level(driver_opt)
                    .with_lto(true);
                driver_cfg.pgo = config.pgo.clone().map(|p| (p, profile.clone()));
                let mut driver = adesh_codegen::driver::CompilerDriver::new(driver_cfg);
                let objects = driver
                    .compile_and_emit_adob(vec![module.clone()])
                    .map_err(|e| format!("LTO driver error: {}", e))?;
                objects
                    .into_iter()
                    .next()
                    .ok_or_else(|| "LTO driver produced no object".to_string())
            };

            if config.emit == EmitType::Assembly {
                let asm = backend
                    .generate_assembly(&module)
                    .map_err(|e| format!("Assembly generation error: {}", e))?;
                fs::write(&output, asm).map_err(|e| format!("Failed to write Assembly file: {}", e))
            } else if is_wasm && config.emit != EmitType::Adob {
                // Unreachable: `is_wasm` is dispatched to the WASM backend
                // before this closure runs. Kept as a loud error so a future
                // caller cannot mistake an ADOB (no `linking` section, no
                // object-local type/import tables) for a linkable WASM object.
                Err(
                    "Failed to link WebAssembly binary: the ADOB path has no relocatable-WASM \
                     facts (types, imports, body boundaries), so it cannot produce a module"
                        .to_string(),
                )
            } else if config.emit == EmitType::Adob || config.emit == EmitType::Object {
                let adob = if config.lto {
                    emit_adob_via_driver(&module)?
                } else {
                    let lowered = backend
                        .lower_module(&module)
                        .map_err(|e| format!("Codegen lower error: {}", e))?;
                    backend
                        .emit_object(&lowered)
                        .map_err(|e| format!("ADOB emit error: {}", e))?
                };
                let bytes = AdobWriter::write(&adob)
                    .map_err(|e| format!("Failed to encode ADOB: {}", e))?;
                fs::write(&output, bytes).map_err(|e| format!("Failed to write ADOB file: {}", e))
            } else {
                // EmitType::Executable (and other executable formats)
                let mut adob = if config.lto {
                    emit_adob_via_driver(&module)?
                } else {
                    let lowered = backend
                        .lower_module(&module)
                        .map_err(|e| format!("Codegen lower error: {}", e))?;
                    backend
                        .emit_object(&lowered)
                        .map_err(|e| format!("ADOB emit error: {}", e))?
                };
                if config.emit == EmitType::Executable {
                    keep_private_functions_local(&mut adob, hir);
                }
                let bytes = AdobWriter::write(&adob)
                    .map_err(|e| format!("Failed to encode ADOB: {}", e))?;

                let temp_dir = std::env::temp_dir();
                let temp_adob = temp_dir.join(format!("{}_{}.adob", mod_name, std::process::id()));
                fs::write(&temp_adob, bytes)
                    .map_err(|e| format!("Failed to write temporary ADOB: {}", e))?;

                let mut link_config = adesh_linker::config::LinkConfig::new(
                    output.clone(),
                    if let Some(ref t) = config.target {
                        adesh_linker::target::Target::from_triple(t)
                            .map_err(|e| format!("Invalid target: {}", e))?
                    } else {
                        adesh_linker::target::Target::host()
                    },
                );

                link_config.shared = matches!(config.emit, EmitType::SharedLib);
                // ELF executables link against the platform C library
                // dynamically (glibc or musl `ld.so`), exactly as the Windows
                // path imports msvcrt/ucrtbase: the bundled Rust `std`
                // codegen units in the runtime static library reference libc
                // (`write`, `mmap`, `strnlen`, ...), and only the real loader
                // provides honest implementations. A fully static ELF is
                // still produced for freestanding programs that link their
                // own objects (no runtime library) — see the phase 3 e2e
                // suite — or when a `--dynamic`-free static link finds no
                // libc-referencing members at all. ELF32 currently supports
                // only static non-PIE output, so i686 stays on that path.
                if (link_config.target.format == adesh_linker::ObjectFormat::Elf
                    || link_config.target.format == adesh_linker::ObjectFormat::MachO)
                    && matches!(config.emit, EmitType::Executable)
                    && link_config.target.os != adesh_linker::target::Os::None
                    && !(link_config.target.arch == adesh_linker::target::Arch::X86
                        && link_config.target.pointer_width.bits() == 32)
                    && !matches!(
                        link_config.target.arch,
                        adesh_linker::target::Arch::Avr
                            | adesh_linker::target::Arch::I8086
                            | adesh_linker::target::Arch::Dsp56000
                    )
                {
                    link_config.dynamic = true;
                }
                let opt_level = match config.opt_level {
                    0 => adesh_linker::config::OptLevel::O0,
                    1 => adesh_linker::config::OptLevel::O1,
                    2 => adesh_linker::config::OptLevel::O2,
                    3 => adesh_linker::config::OptLevel::O3,
                    4 => adesh_linker::config::OptLevel::Os,
                    _ => adesh_linker::config::OptLevel::Oz,
                };
                link_config.apply_optimization_level(opt_level);
                if config.lto {
                    link_config.lto = adesh_linker::config::LtoMode::Thin;
                }
                link_config.strip_debug = !config.debug_info;
                if config.debug_info {
                    link_config.strip = false;
                    link_config.strip_symbols = false;
                } else if config.opt_level > 0 && !link_config.shared {
                    link_config.strip = true;
                }
                // `--strip` is parsed as a linker argument so it also works
                // with the external linker bridge.  Apply it explicitly to
                // the built-in linker too; otherwise the accepted flag would
                // leave the ordinary ELF symbol table in the final binary.
                if config
                    .linker_args
                    .iter()
                    .any(|arg| matches!(arg.as_str(), "-s" | "--strip" | "--strip-all"))
                {
                    link_config.strip = true;
                    link_config.strip_symbols = true;
                    link_config.strip_debug = true;
                }

                for dir in &config.lib_dirs {
                    link_config.library_search_paths.push(dir.clone());
                }
                for lib in &config.link_libs {
                    link_config.libraries.push(lib.clone());
                }

                let target_triple = format!("{:?}", link_config.target);
                let output_format = format!("{:?}", link_config.target.format);
                let sym_count = adob.symbols.len();
                let sec_count = adob.sections.len();
                let link_started = std::time::Instant::now();
                let mut temp_stdlib: Option<PathBuf> = None;
                let link_res = if target.arch_descriptor().runtime_profile
                    == adesh_object::RuntimeProfile::FullNative
                {
                    if config.no_stdlib && config.stdlib_path.is_some() {
                        let _ = fs::remove_file(&temp_adob);
                        return Err(
                            "cannot combine `--no-std` / `--no-stdlib` with `--stdlib <path>`"
                                .to_string(),
                        );
                    }
                    let triple = match config.target.as_deref() {
                        Some(triple) => triple
                            .parse::<target_lexicon::Triple>()
                            .map_err(|e| format!("invalid runtime target: {e}"))?,
                        None => target_lexicon::Triple::host(),
                    };
                    let runtime =
                        crate::backends::aot::cranelift_impl::linking::get_static_runtime_lib(
                            &triple,
                        )?;
                    let mut link_inputs = vec![temp_adob.clone()];
                    let mut preloaded = Vec::new();
                    if !config.no_stdlib {
                        if let Some(ref std_path) = config.stdlib_path {
                            let std_bytes = fs::read(std_path).map_err(|e| {
                                format!(
                                    "cannot read stdlib archive `{}`: {e}",
                                    std_path.display()
                                )
                            })?;
                            if std_bytes.starts_with(adesh_object::BUNDLE_MAGIC) {
                                let bundle =
                                    adesh_object::AdobBundle::read(&std_bytes).map_err(|e| {
                                        format!(
                                            "invalid stdlib bundle `{}`: {e}",
                                            std_path.display()
                                        )
                                    })?;
                                let std_obj =
                                    bundle.find_for_target(&target).ok_or_else(|| {
                                        format!(
                                            "stdlib bundle `{}` does not contain an entry for target `{}`",
                                            std_path.display(),
                                            target.triple_string()
                                        )
                                    })?;
                                adesh_codegen::stdlib_builder::StdlibAdobBuilder::validate_stdlib_adob(
                                    std_obj,
                                    &target,
                                )
                                .map_err(|e| {
                                    format!(
                                        "invalid stdlib archive `{}`: {e}",
                                        std_path.display()
                                    )
                                })?;
                            } else {
                                let std_obj = adesh_object::AdobReader::read_object(&std_bytes)
                                    .map_err(|e| {
                                        format!(
                                            "invalid stdlib ADOB `{}`: {e}",
                                            std_path.display()
                                        )
                                    })?;
                                adesh_codegen::stdlib_builder::StdlibAdobBuilder::validate_stdlib_adob(
                                    &std_obj,
                                    &target,
                                )
                                .map_err(|e| {
                                    format!(
                                        "invalid stdlib archive `{}`: {e}",
                                        std_path.display()
                                    )
                                })?;
                            }
                            link_inputs.push(std_path.clone());
                            preloaded.push((std_path.clone(), std_bytes));
                        } else if adesh_codegen::stdlib_builder::StdlibAdobBuilder::is_native_target_supported(&target) {
                            let referenced_std: Vec<&str> = adob
                                .symbols
                                .iter()
                                .filter(|s| {
                                    s.section_index.is_none() && s.name.starts_with("adesh_std_")
                                })
                                .map(|s| s.name.as_str())
                                .collect();
                            let std_adob = adesh_codegen::stdlib_builder::StdlibAdobBuilder::new(
                                target.clone(),
                            )
                            .emit_adob_for_imports(&referenced_std)
                            .map_err(|e| format!("Stdlib ADOB emit error: {e}"))?;
                            let std_bytes = AdobWriter::write(&std_adob)
                                .map_err(|e| format!("Failed to encode stdlib ADOB: {e}"))?;
                            let std_path = temp_dir.join(format!(
                                "libadesh_std_{}_{}.adob",
                                mod_name,
                                std::process::id()
                            ));
                            fs::write(&std_path, std_bytes).map_err(|e| {
                                format!("Failed to write temporary stdlib ADOB: {e}")
                            })?;
                            link_inputs.push(std_path.clone());
                            temp_stdlib = Some(std_path);
                        }
                    }
                    link_inputs.push(runtime);
                    adesh_linker::Linker::link_preloaded(&link_inputs, preloaded, link_config)
                } else {
                    // Bare-metal / DOS / DSP runtime profiles do not link the desktop
                    // host runtime archive; the target linker/backend supplies minimal
                    // freestanding startup and runtime helpers.
                    adesh_linker::Linker::link(&[temp_adob.clone()], link_config)
                };
                if let Some(ref p) = temp_stdlib {
                    let _ = fs::remove_file(p);
                }
                #[cfg(feature = "monitor")]
                if let Ok(session_id) = std::env::var("ADESH_OBSERVATORY_SESSION") {
                    let success = link_res.is_ok();
                    let error_message = link_res.as_ref().err().map(ToString::to_string);
                    let output_size_bytes = if success {
                        fs::metadata(&output).ok().map(|metadata| metadata.len())
                    } else {
                        None
                    };
                    adesh_monitor_core::ipc::TelemetryClient::new(session_id).emit(
                        adesh_monitor_protocol::EventPayload::LinkerStage(
                            adesh_monitor_protocol::LinkerStageEvent {
                                stage_name: "native_link".to_string(),
                                target_triple,
                                output_format,
                                input_objects_count: 1,
                                symbol_count: sym_count,
                                section_count: sec_count,
                                output_size_bytes,
                                duration_micros: link_started.elapsed().as_micros() as u64,
                                success,
                                error_message,
                            },
                        ),
                    );
                }
                let _ = fs::remove_file(&temp_adob);
                link_res.map_err(|e| format!("Native link error: {}", e))
            }
        };
        compile_native()
    } else {
        aot_compile_with_options(&src, &output, aot_options)
    };

    match compile_result {
        Ok(()) => {
            // Every native build route (Cranelift, ADOB/adesh codegen, and
            // external/native linker paths) converges here. Emit an artifact
            // diagnostic so ARO never depends on a particular internal linker
            // implementation to render useful data.
            if !matches!(
                config.emit,
                EmitType::Wasm | EmitType::Adob | EmitType::Assembly
            ) {
                #[cfg(feature = "monitor")]
                if let Ok(session_id) = std::env::var("ADESH_OBSERVATORY_SESSION") {
                    let output_size_bytes =
                        fs::metadata(&output).ok().map(|metadata| metadata.len());
                    adesh_monitor_core::ipc::TelemetryClient::new(session_id).emit(
                        adesh_monitor_protocol::EventPayload::LinkerStage(
                            adesh_monitor_protocol::LinkerStageEvent {
                                stage_name: "native_artifact_ready".to_string(),
                                target_triple: config
                                    .target
                                    .clone()
                                    .unwrap_or_else(|| std::env::consts::ARCH.to_string()),
                                output_format: format!("{:?}", config.emit),
                                input_objects_count: 1,
                                symbol_count: 0,
                                section_count: 0,
                                output_size_bytes,
                                duration_micros: start_time.elapsed().as_micros() as u64,
                                success: true,
                                error_message: None,
                            },
                        ),
                    );
                }
            }
            let elapsed = start_time.elapsed();
            let time_str = if elapsed.as_millis() < 1000 {
                format!("{}ms", elapsed.as_millis())
            } else {
                format!("{:.2}s", elapsed.as_secs_f64())
            };

            if let Some(p) = progress {
                p.success(&format!("Built {} in {}", output.display(), time_str));
            } else {
                println!("Successfully built: {} in {}", output.display(), time_str);
            }

            // If inside an ADL project, ensure .adl/bin has a copy of the built binary
            if let Some(layout) = crate::ecosystem::project::ProjectLayout::discover(&output)
                .or_else(|| {
                    std::env::current_dir()
                        .ok()
                        .and_then(|cwd| crate::ecosystem::project::ProjectLayout::discover(cwd))
                })
            {
                let _ = layout.ensure_layout();
                if let Some(fname) = output.file_name() {
                    let adl_bin_dest = layout.bin_dir().join(fname);
                    if adl_bin_dest != output {
                        let _ = fs::copy(&output, &adl_bin_dest);
                    }
                }
            }
        }
        Err(e) => {
            if let Some(p) = progress {
                p.fail("Build failed");
            }
            return Err(e);
        }
    }

    // Generate header if requested
    if let Some(ref header_path) = config.emit_header {
        let header_progress = if !config.quiet {
            Some(BuildProgress::new("Generating C header"))
        } else {
            None
        };

        match crate::cli::aot_utils::generate_aot_header(&src, header_path) {
            Ok(()) => {
                if let Some(p) = header_progress {
                    p.success(&format!("Generated {}", header_path.display()));
                } else {
                    println!("Generated header file: {}", header_path.display());
                }
            }
            Err(e) => {
                if let Some(p) = header_progress {
                    p.fail("Header generation failed");
                }
                return Err(e);
            }
        }
    }

    Ok(output)
}

/// Execute the built binary
pub fn run_executable(executable: &PathBuf, args: &[String]) -> Result<i32, String> {
    use std::process::Command;
    // use std::path::Path;

    // Convert to absolute path to ensure it can be found on all platforms
    let abs_exe = if executable.is_absolute() {
        executable.clone()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("Failed to get current directory: {}", e))?
            .join(executable)
    };

    // Verify the executable exists
    if !abs_exe.exists() {
        return Err(format!("Executable not found: {}", abs_exe.display()));
    }

    println!(
        "\n{}{}▶ Running {}{}{}",
        colors::BOLD,
        colors::CYAN,
        executable.display(),
        colors::RESET,
        if !args.is_empty() {
            format!(" with args: {:?}", args)
        } else {
            String::new()
        }
    );
    println!("{}", "─".repeat(60));

    #[cfg(windows)]
    {
        // Best-effort ANSI enablement so AOT pretty-print colors render on Windows consoles.
        let _ = enable_windows_vt_mode();
    }

    let status = Command::new(&abs_exe).args(args).status().map_err(|e| {
        format!(
            "Failed to run executable: {} (tried: {})",
            e,
            abs_exe.display()
        )
    })?;

    println!("{}", "─".repeat(60));

    let exit_code = status.code().unwrap_or(-1);
    if status.success() {
        println!(
            "{}{}✓ Process exited with code {}{}",
            colors::GREEN,
            colors::BOLD,
            exit_code,
            colors::RESET
        );
    } else {
        println!(
            "{}{}✗ Process exited with code {}{}",
            colors::RED,
            colors::BOLD,
            exit_code,
            colors::RESET
        );
    }

    Ok(exit_code)
}

#[cfg(windows)]
fn enable_windows_vt_mode() -> Result<(), String> {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_OUTPUT_HANDLE,
        SetConsoleMode,
    };

    unsafe {
        let handle = GetStdHandle(STD_OUTPUT_HANDLE);
        // windows-sys 0.101+: HANDLE is `*mut c_void`, not isize.
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return Err("invalid stdout handle".to_string());
        }

        let mut mode: u32 = 0;
        if GetConsoleMode(handle, &mut mode) == 0 {
            return Err("GetConsoleMode failed".to_string());
        }

        let new_mode = mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING;
        if SetConsoleMode(handle, new_mode) == 0 {
            return Err("SetConsoleMode failed".to_string());
        }
    }

    Ok(())
}

/// Generate help message for build command
pub fn build_help_message() -> String {
    format!(
        r#"{}{}Language Build Command{}

{}USAGE:{}
    adesh build [OPTIONS] <FILE>
    adesh build run [OPTIONS] <FILE> [-- <ARGS>...]

{}ARGS:{}
    <FILE>    Source file to compile (.adesh)

{}SUBCOMMANDS:{}
    run                     Build and run the executable

{}OUTPUT OPTIONS:{}
    -o, --output <FILE>     Output file path (auto-inferred if not specified)
    --emit=<TYPE>, --emit <TYPE>  Output type: exe, obj, adob, lib, dylib, asm
    --library-mode          Build as a library (no main function required)
    --emit-adob, --adob     Emit native ADOB (Adesh Native Object Binary) file
    --lib, --static         Build as static library
    --shared, --dylib       Build as shared library
    -c, --compile-only      Compile only (output object file)
    -S, --emit-asm          Output assembly
    --codegen=<BACKEND>     adesh (native), cranelift, wasm-standalone [default: adesh]
                            wasm-standalone: opt-in typed scalar WASM via adeshlink;
                            requires wasm32-unknown-unknown, no runtime adapters yet
    --deterministic         Bit-for-bit deterministic reproducible build output
    --strip, -s             Strip symbol and debug information from binary
    --external-linker       Delegate the final link to external LLVM (clang + lld);
                            requires --codegen=cranelift and an external LLVM install
                            (verify with: adesh gpu-check --external-linker)

{}OPTIMIZATION:{}
    -O0                     No optimization (fastest compile)
    -O1                     Basic optimization
    -O2                     Standard optimization
    -O3, --release          Maximum speed optimization (default)
    -Os                     Optimize for smaller code
    -Oz                     Aggressive size optimization and symbol stripping
    --fast                  Lightning-fast compile (no optimization, dev mode)

{}DEBUG:{}
    -g, --debug             Include debug information

{}CROSS-COMPILATION:{}
    --target=<TRIPLE>       Target platform (e.g., x86_64-unknown-linux-gnu)
                           Common targets:
                             x86_64-unknown-linux-gnu     Linux x86_64
                             aarch64-unknown-linux-gnu    Linux ARM64
                             x86_64-pc-windows-gnu        Windows x86_64
                             x86_64-apple-darwin          macOS x86_64
                             aarch64-apple-darwin         macOS ARM64 (Apple Silicon)

{}FFI OPTIONS:{}
    --emit-header [FILE]    Generate C header for exported functions
    --emit-boxing-report    List where the program uses boxed values, and why
    -I<DIR>                 Add include directory
    -L<DIR>                 Add library search path
    -l<LIB>                 Link with library

{}GENERAL:{}
    -v, --verbose           Verbose output
    -q, --quiet             Suppress progress output
    --run                   Build, then execute the binary immediately
    --dry-run               Show what would be done without building
    --check                 Check compilation without generating output
    -h, --help              Show this help

{}EXAMPLES:{}
    # Basic builds
    {}adesh build program.adesh{}                   Build native executable
    {}adesh build program.adesh -o app{}            Custom output name
    {}adesh build program.adesh --release{}         Optimized release build
    {}adesh build program.adesh --fast{}            Fast dev build (skip optimizations)

    # Build and run
    {}adesh build run program.adesh{}               Build and execute
    {}adesh build run program.adesh -- arg1 arg2{}  Build, run with arguments

    # Library builds
    {}adesh build mylib.adesh --lib{}               Static library
    {}adesh build mylib.adesh --shared{}            Shared library
    {}adesh build mylib.adesh -c --emit-header{}    Object + C header

    # Cross-compilation
    {}adesh build program.adesh --target=aarch64-unknown-linux-gnu{}

{}OUTPUT FILE INFERENCE:{}
    Input: program.adesh
    
    --emit=exe  → program (Unix) / program.exe (Windows)
    --emit=obj  → program.o (Unix) / program.obj (Windows)
    --lib       → libprogram.a (Unix) / program.lib (Windows)
    --shared    → libprogram.so (Linux) / libprogram.dylib (macOS) / program.dll (Windows)

For the legacy AOT command with full control: adesh compile-aot --help
"#,
        colors::BOLD,
        colors::CYAN,
        colors::RESET,
        colors::BOLD,
        colors::RESET,
        colors::BOLD,
        colors::RESET,
        colors::BOLD,
        colors::RESET,
        colors::BOLD,
        colors::RESET,
        colors::BOLD,
        colors::RESET,
        colors::BOLD,
        colors::RESET,
        colors::BOLD,
        colors::RESET,
        colors::BOLD,
        colors::RESET,
        colors::BOLD,
        colors::RESET,
        colors::BOLD,
        colors::RESET,
        colors::CYAN,
        colors::RESET,
        colors::CYAN,
        colors::RESET,
        colors::CYAN,
        colors::RESET,
        colors::CYAN,
        colors::RESET,
        colors::CYAN,
        colors::RESET,
        colors::CYAN,
        colors::RESET,
        colors::CYAN,
        colors::RESET,
        colors::CYAN,
        colors::RESET,
        colors::CYAN,
        colors::RESET,
        colors::CYAN,
        colors::RESET,
        colors::BOLD,
        colors::RESET,
    )
}

/// Hide functions that are not exported from the rest of the executable.
///
/// The runtime archive resolves libc by name, so a program's own `write` or
/// `free` must not take the place of libc's.
fn keep_private_functions_local(
    object: &mut adesh_object::AdobObject,
    hir: &crate::parsing::hir::HirModule,
) {
    let private: std::collections::HashSet<&str> = hir
        .functions
        .iter()
        .filter(|f| !f.is_exported && f.name != "main")
        .map(|f| f.name.as_str())
        .collect();
    for symbol in &mut object.symbols {
        if symbol.kind == adesh_object::SymbolKind::Function
            && private.contains(symbol.name.as_str())
        {
            symbol.binding = adesh_object::SymbolBinding::Local;
        }
    }
}

#[cfg(test)]
mod optimization_level_tests {
    use super::parse_build_args;

    #[test]
    fn parse_build_command_size_optimization_levels() {
        for (flag, expected) in [
            ("-Os", 4),
            ("-Oz", 5),
            ("--opt-level=Os", 4),
            ("--opt-level=Oz", 5),
        ] {
            let args = vec![
                "build".to_string(),
                "program.adesh".to_string(),
                flag.to_string(),
            ];
            let (config, _) = parse_build_args(&args, 1).expect("optimization flag should parse");
            assert_eq!(config.opt_level, expected, "flag {flag}");
        }

        for (level, expected) in [("Os", 4), ("Oz", 5)] {
            let args = vec![
                "build".to_string(),
                "program.adesh".to_string(),
                "--opt-level".to_string(),
                level.to_string(),
            ];
            let (config, _) = parse_build_args(&args, 1).expect("level should parse");
            assert_eq!(config.opt_level, expected, "level {level}");
        }
    }
}
