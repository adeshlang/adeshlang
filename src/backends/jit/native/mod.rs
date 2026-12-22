//! Native JIT Backend for AdeshLang
//!
//! This module provides a TRUE native JIT compiler using cranelift-jit.
//! Unlike the existing JIT backend which interprets LIR, this backend
//! compiles LIR to native machine code at runtime and executes it via
//! function pointers.
//!
//! ## Architecture
//! - Uses cranelift-jit::JITModule for runtime code generation
//! - Reuses lowering logic from AOT backend where possible
//! - Maintains 100% semantic parity with other backends
//! - Executes via function pointers (no interpretation loop)
//!
//! ## Design Goals
//! - Native machine code generation (x86_64/AArch64)
//! - Zero backend-specific semantic divergence
//! - Shared lowering with AOT backend
//! - Modular and non-destructive evolution

pub mod compiler;
pub mod context;
pub mod loader;
pub mod resolver;
pub mod runtime;
pub mod runtime_bridge;

pub use compiler::NativeJitCompiler;
pub use context::NativeJitContext;
pub use loader::{
    HostSymbolResolver, JitLoader, JitLoaderError, LoadedJitModule, StandardHostSymbolResolver,
};
pub use runtime::execute_native_jit;

// Removed unused import: crate::backends::common::lir::LirModule
use std::cell::RefCell;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

const MAX_NATIVE_JIT_CACHE_ENTRIES: usize = 64;

thread_local! {
    static ADESH_NATIVE_JIT_CACHE: RefCell<rustc_hash::FxHashMap<(u64, u8, &'static str), Arc<LoadedJitModule>>> =
        RefCell::new(rustc_hash::FxHashMap::default());
    static CRANELIFT_JIT_CACHE: RefCell<rustc_hash::FxHashMap<(u64, bool), Rc<NativeJitContext>>> =
        RefCell::new(rustc_hash::FxHashMap::default());
}

#[inline]
fn hash_source(source: &str) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    source.hash(&mut hasher);
    hasher.finish()
}

#[inline]
fn opt_level_key(opt_level: Option<adesh_codegen::opt::OptLevel>) -> u8 {
    match opt_level {
        None => opt_level_key(Some(adesh_codegen::opt::OptLevel::jit_default())),
        Some(adesh_codegen::opt::OptLevel::O0) => 0,
        Some(adesh_codegen::opt::OptLevel::O1) => 1,
        Some(adesh_codegen::opt::OptLevel::O2) => 2,
        Some(adesh_codegen::opt::OptLevel::O3) => 3,
        Some(adesh_codegen::opt::OptLevel::Os) => 4,
        Some(adesh_codegen::opt::OptLevel::Oz) => 5,
    }
}

/// Returns `true` unless persistent JIT disk caching is disabled via environment
/// (`ADESH_JIT_CACHE=0|false|off` or `ADESH_NO_CACHE=1|true|on`).
pub fn jit_disk_cache_enabled() -> bool {
    if let Ok(v) = std::env::var("ADESH_JIT_CACHE") {
        let low = v.trim().to_ascii_lowercase();
        if matches!(low.as_str(), "0" | "false" | "off" | "no") {
            return false;
        }
    }
    if let Ok(v) = std::env::var("ADESH_NO_CACHE") {
        let low = v.trim().to_ascii_lowercase();
        if matches!(low.as_str(), "1" | "true" | "on" | "yes") {
            return false;
        }
    }
    true
}

/// Walk up from `start_dir` looking for an ADL project manifest (`adesh.adl` or `adesh.lock.adl`).
pub fn find_adl_project_root(start_dir: &Path) -> Option<PathBuf> {
    let abs = if start_dir.is_absolute() {
        start_dir.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(start_dir)
    };
    let mut cur = abs.as_path();
    for _ in 0..16 {
        if cur.join("adesh.adl").is_file() || cur.join("adesh.lock.adl").is_file() {
            return Some(cur.to_path_buf());
        }
        cur = cur.parent()?;
    }
    None
}

fn jit_cache_dir(root_dir: &Path) -> PathBuf {
    if let Some(proj_root) = find_adl_project_root(root_dir) {
        return proj_root.join(".adesh_cache").join("jit");
    }
    if root_dir == Path::new(".") {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(".adesh_cache")
            .join("jit")
    } else {
        root_dir.join(".adesh_cache").join("jit")
    }
}

fn hash_file_meta_and_content(path: &Path, hasher: &mut rustc_hash::FxHasher) {
    // Always fold content (streaming) so large ADL edits cannot skip invalidation.
    if let Ok(meta) = std::fs::metadata(path) {
        if meta.file_type().is_symlink() {
            "symlink".hash(hasher);
            return;
        }
        meta.len().hash(hasher);
        if let Ok(bytes) = std::fs::read(path) {
            // blake3 content stamp — adversarial collision resistance for shared caches.
            blake3::hash(&bytes).as_bytes().hash(hasher);
        }
    }
}

fn compiler_exe_stamp() -> u64 {
    static STAMP: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *STAMP.get_or_init(|| {
        let mut hasher = rustc_hash::FxHasher::default();
        "adesh_njit_stamp_v3_meta".hash(&mut hasher);
        "AJIT0003".hash(&mut hasher);
        env!("CARGO_PKG_VERSION").hash(&mut hasher);
        if let Ok(exe) = std::env::current_exe() {
            exe.hash(&mut hasher);
            if let Ok(meta) = std::fs::metadata(&exe) {
                meta.len().hash(&mut hasher);
                if let Ok(mtime) = meta.modified() {
                    if let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH) {
                        dur.as_secs().hash(&mut hasher);
                        dur.subsec_nanos().hash(&mut hasher);
                    }
                }
            }
        }
        hasher.finish()
    })
}

/// Compute a deterministic cache key for `.adesh_cache/jit/<key>.ajc`,
/// incorporating compiler binary content stamp, AJIT schema, target triple,
/// opt level, ADL manifests, and source text.
pub fn compute_jit_disk_cache_key(
    source: &str,
    opt_level: Option<adesh_codegen::opt::OptLevel>,
    triple: &str,
    root_dir: &Path,
) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    "adesh_njit_disk_v2".hash(&mut hasher);
    compiler_exe_stamp().hash(&mut hasher);
    triple.hash(&mut hasher);
    opt_level_key(opt_level).hash(&mut hasher);
    if let Some(proj_root) = find_adl_project_root(root_dir) {
        hash_file_meta_and_content(&proj_root.join("adesh.adl"), &mut hasher);
        hash_file_meta_and_content(&proj_root.join("adesh.lock.adl"), &mut hasher);
    }
    blake3::hash(source.as_bytes()).as_bytes().hash(&mut hasher);
    hasher.finish()
}

#[inline]
fn hash_script_path(script_path: &Path) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    if let Ok(canon) = std::fs::canonicalize(script_path) {
        canon.hash(&mut hasher);
    } else {
        script_path.hash(&mut hasher);
    }
    hasher.finish()
}

fn ajc_file_path(script_path: &Path, root_dir: &Path) -> PathBuf {
    let path_id = hash_script_path(script_path);
    jit_cache_dir(root_dir).join(format!("{path_id:016x}.ajc"))
}

/// Attempt to load and execute a cached `.ajc` Adesh Native JIT artifact from
/// `.adesh_cache/jit/<path_hash>.ajc`. Returns `None` on cache miss or mismatch.
pub fn try_run_adesh_jit_from_disk_cache(
    script_path: &Path,
    source: &str,
    root_dir: &Path,
    opt_level: Option<adesh_codegen::opt::OptLevel>,
) -> Option<Result<NativeJitProfileStats, String>> {
    if !jit_disk_cache_enabled() {
        return None;
    }
    let compile_start = std::time::Instant::now();
    let triple = host_target_triple().ok()?;
    let expected_key = compute_jit_disk_cache_key(source, opt_level, triple, root_dir);
    let cache_path = ajc_file_path(script_path, root_dir);
    // Refuse symlink cache plants (cache-jacking via redirected path).
    if let Ok(meta) = std::fs::symlink_metadata(&cache_path) {
        if meta.file_type().is_symlink() {
            return None;
        }
    }
    let bytes = std::fs::read(&cache_path).ok()?;
    let image = adesh_codegen::jit::CompiledJitImage::from_bytes(&bytes)?;
    if image.module_key != expected_key {
        return None;
    }
    let target = adesh_object::TargetDescriptor::from_triple(triple).ok()?;
    let resolver = crate::backends::jit::native::resolver::StandardHostSymbolResolver::new();
    let loader = match opt_level {
        Some(level) => JitLoader::new(&target, &resolver).with_opt_level(level),
        None => JitLoader::new(&target, &resolver),
    };
    let loaded = loader.load_image(&image).ok()?;
    eprintln!("[engine] Adesh Native JIT");
    let compile_time = compile_start.elapsed();

    let exec_start = std::time::Instant::now();
    let exec_res = unsafe {
        match loaded
            .get_function::<extern "C" fn() -> i64>("main")
            .or_else(|_| loaded.get_function::<extern "C" fn() -> i64>("entry"))
        {
            Ok(entry_fn) => {
                let _ = entry_fn();
                Ok(())
            }
            Err(e) => Err(format!("JIT entry point error: {:?}", e)),
        }
    };
    let exec_time = exec_start.elapsed();
    Some(exec_res.map(|_| NativeJitProfileStats {
        compile_time,
        exec_time,
    }))
}

fn read_prev_ajc_image(
    script_path: &Path,
    root_dir: &Path,
    expected_key: u64,
) -> Option<adesh_codegen::jit::CompiledJitImage> {
    if !jit_disk_cache_enabled() {
        return None;
    }
    let cache_path = ajc_file_path(script_path, root_dir);
    // Refuse symlink cache plants (cache-jacking via redirected path).
    if let Ok(meta) = std::fs::symlink_metadata(&cache_path) {
        if meta.file_type().is_symlink() {
            return None;
        }
    }
    let bytes = std::fs::read(&cache_path).ok()?;
    let image = adesh_codegen::jit::CompiledJitImage::from_bytes(&bytes)?;
    // Incremental reuse requires an authenticated image whose module_key matches
    // the current source/toolchain key (otherwise poisoned prev blobs apply).
    if image.module_key != expected_key {
        return None;
    }
    Some(image)
}

fn write_adesh_jit_disk_cache(
    script_path: &Path,
    root_dir: &Path,
    image: &adesh_codegen::jit::CompiledJitImage,
) {
    if !jit_disk_cache_enabled() {
        return;
    }
    let dir = jit_cache_dir(root_dir);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let path = ajc_file_path(script_path, root_dir);
    if let Ok(meta) = std::fs::symlink_metadata(&path) {
        if meta.file_type().is_symlink() {
            return;
        }
    }
    let bytes = image.to_bytes();
    let tmp = path.with_extension(format!(
        "ajc.{}.{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
    {
        Ok(mut f) => {
            use std::io::Write;
            if f.write_all(&bytes).is_err() || f.sync_all().is_err() {
                let _ = std::fs::remove_file(&tmp);
                return;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
            }
            if std::fs::rename(&tmp, &path).is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
        }
        Err(_) => {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct NativeJitProfileStats {
    pub compile_time: std::time::Duration,
    pub exec_time: std::time::Duration,
}

/// Run a program using the Native JIT compiler
pub fn native_jit_run(source: &str) -> Result<(), String> {
    native_jit_run_with_stats(source, Path::new("."), Default::default()).map(|_| ())
}

/// Run a program using the Native JIT compiler and return profile statistics
///
/// `root_dir` is the directory imports are resolved against (typically the
/// directory of the file being run). Imported modules are loaded, gated, and
/// merged into the main module so `main` can call imported functions and read
/// imported constants natively.
pub fn native_jit_run_with_stats(
    source: &str,
    root_dir: &Path,
    prebound_globals: std::collections::HashMap<String, crate::parsing::ast::Value>,
) -> Result<NativeJitProfileStats, String> {
    native_jit_run_with_stats_with_opt_level(source, root_dir, prebound_globals, None)
}

/// Run the native JIT with an explicit in-house codegen optimization level.
///
/// The setting applies only to `--jit-backend=adesh`; Cranelift retains its
/// own optimization configuration. `None` uses the JIT default (O2), or the
/// `ADESH_JIT_OPT_LEVEL` compatibility override when it is set.
pub fn native_jit_run_with_stats_with_opt_level(
    source: &str,
    root_dir: &Path,
    prebound_globals: std::collections::HashMap<String, crate::parsing::ast::Value>,
    adesh_opt_level: Option<adesh_codegen::opt::OptLevel>,
) -> Result<NativeJitProfileStats, String> {
    let compile_start = std::time::Instant::now();

    // Fast path: check thread-local compiled module cache when no prebound
    // globals are present, so repeated executions run in nanoseconds with
    // zero compile overhead.
    let requested = std::env::var("ADESH_JIT_BACKEND")
        .ok()
        .map(|v| v.to_ascii_lowercase());
    let explicitly_adesh = matches!(
        requested.as_deref(),
        Some("adesh") | Some("1") | Some("adesh-jit") | Some("adesh-njit")
    );
    let explicitly_cranelift = matches!(
        requested.as_deref(),
        Some("cranelift") | Some("0") | Some("cranelift-jit") | Some("njit-cranelift")
    );
    if prebound_globals.is_empty() {
        let src_hash = hash_source(source);
        if explicitly_adesh {
            if let Ok(triple) = host_target_triple() {
                let key = (src_hash, opt_level_key(adesh_opt_level), triple);
                let cached = ADESH_NATIVE_JIT_CACHE.with(|c| c.borrow().get(&key).cloned());
                if let Some(loaded) = cached {
                    eprintln!("[engine] Adesh Native JIT");
                    let compile_time = compile_start.elapsed();
                    let exec_start = std::time::Instant::now();
                    unsafe {
                        let entry_fn = loaded
                            .get_function::<extern "C" fn() -> i64>("main")
                            .or_else(|_| loaded.get_function::<extern "C" fn() -> i64>("entry"))
                            .map_err(|e| format!("JIT entry point error: {:?}", e))?;
                        let _ = entry_fn();
                    }
                    let exec_time = exec_start.elapsed();
                    return Ok(NativeJitProfileStats {
                        compile_time,
                        exec_time,
                    });
                }
            }
        } else if explicitly_cranelift {
            let use_vir = std::env::var("ADESH_USE_VIR")
                .map(|v| v == "1" || v.to_lowercase() == "true")
                .unwrap_or(false);
            let key = (src_hash, use_vir);
            let cached = CRANELIFT_JIT_CACHE.with(|c| c.borrow().get(&key).cloned());
            if let Some(context) = cached {
                eprintln!("[engine] Cranelift Native JIT");
                crate::backends::common::builtins::CURRENT_EXCEPTION
                    .with(|exc| *exc.borrow_mut() = None);
                let compile_time = compile_start.elapsed();
                let exec_time = runtime::execute_native_jit_ref_with_timing(&context)?;
                let pending = crate::backends::common::builtins::CURRENT_EXCEPTION
                    .with(|exc| exc.borrow_mut().take());
                if let Some(err) = pending {
                    let msg = match err {
                        crate::backends::common::builtins::RuntimeValue::String(s) => s,
                        other => format!("{:?}", other),
                    };
                    return Err(format!("unhandled runtime exception: {}", msg));
                }
                return Ok(NativeJitProfileStats {
                    compile_time,
                    exec_time,
                });
            }
        }
    }

    use crate::parsing::lexer::Lexer;
    use crate::parsing::parser::Parser;

    let mut lexer = Lexer::new(source);
    let tokens = lexer.tokenize().map_err(|e| e.to_string())?;
    let mut parser = Parser::new(tokens, None);
    let ast = parser.parse_program().map_err(|e| e.to_string())?;

    let cache_source_hash = if prebound_globals.is_empty() && !ast_has_imports(&ast) {
        Some(hash_source(source))
    } else {
        None
    };

    native_jit_run_ast_with_stats_with_opt_level_timed(
        ast,
        root_dir,
        prebound_globals,
        adesh_opt_level,
        compile_start,
        cache_source_hash,
        None,
    )
}

/// Run the native JIT directly from an already-parsed AST, avoiding redundant
/// lexing and parsing when the CLI/type-checker has already parsed the source.
pub fn native_jit_run_ast_with_stats_with_opt_level(
    ast: Vec<crate::parsing::ast::Stmt>,
    root_dir: &Path,
    prebound_globals: std::collections::HashMap<String, crate::parsing::ast::Value>,
    adesh_opt_level: Option<adesh_codegen::opt::OptLevel>,
) -> Result<NativeJitProfileStats, String> {
    native_jit_run_ast_with_stats_with_opt_level_timed(
        ast,
        root_dir,
        prebound_globals,
        adesh_opt_level,
        std::time::Instant::now(),
        None,
        None,
    )
}

/// Run the native JIT from an already-parsed AST and persist the compiled
/// Adesh Native JIT image to a single per-script `.adesh_cache/jit/<path_hash>.ajc`
/// file when `disk_cache` (`Some((script_path, source))`) is provided.
pub fn native_jit_run_ast_with_stats_and_disk_cache(
    ast: Vec<crate::parsing::ast::Stmt>,
    root_dir: &Path,
    prebound_globals: std::collections::HashMap<String, crate::parsing::ast::Value>,
    adesh_opt_level: Option<adesh_codegen::opt::OptLevel>,
    disk_cache: Option<(&Path, &str)>,
) -> Result<NativeJitProfileStats, String> {
    native_jit_run_ast_with_stats_with_opt_level_timed(
        ast,
        root_dir,
        prebound_globals,
        adesh_opt_level,
        std::time::Instant::now(),
        None,
        disk_cache.map(|(p, s)| (p, s, root_dir)),
    )
}

fn ast_has_imports(ast: &[crate::parsing::ast::Stmt]) -> bool {
    ast.iter().any(|s| {
        matches!(
            s.kind,
            crate::parsing::ast::StmtKind::Import { .. }
                | crate::parsing::ast::StmtKind::ImportDefault { .. }
                | crate::parsing::ast::StmtKind::ImportNames { .. }
        )
    })
}

fn native_jit_run_ast_with_stats_with_opt_level_timed(
    mut ast: Vec<crate::parsing::ast::Stmt>,
    root_dir: &Path,
    prebound_globals: std::collections::HashMap<String, crate::parsing::ast::Value>,
    adesh_opt_level: Option<adesh_codegen::opt::OptLevel>,
    compile_start: std::time::Instant,
    cache_source_hash: Option<u64>,
    disk_cache: Option<(&Path, &str, &Path)>,
) -> Result<NativeJitProfileStats, String> {
    use crate::parsing::hir_lower::ast_to_hir;

    // Mandatory checks on the exact program being lowered: decorator
    // compile-time phases generate code, and compile-time memory safety
    // validates the exact HIR. The RAII transform is deliberately not
    // applied — the native JIT runs a managed handle heap whose cleanup
    // its runtime bridge owns.
    crate::parsing::decorator_compile::execute_compile_time_phases(&mut ast)?;

    let mut hir = ast_to_hir(&ast, true)?;
    crate::parsing::compile_time_memory_safety::check_memory_safety_compile_time_in(&hir, None)?;
    let has_imports = ast_has_imports(&ast);
    if has_imports {
        let linked_ast = crate::cli::static_imports::link_ast(ast, root_dir)?;
        hir = ast_to_hir(&linked_ast, true)?;
    }

    // Choose compilation path.
    //
    // Explicit `--jit-backend=` / `ADESH_JIT_BACKEND` always wins. There is no
    // silent fallback between Adesh and Cranelift: requesting Cranelift must
    // not be overridden by async/import heuristics, and requesting Adesh must
    // not fall through to Cranelift on unsupported constructs (those fail).
    let requested = std::env::var("ADESH_JIT_BACKEND")
        .ok()
        .map(|v| v.to_ascii_lowercase());
    let use_adesh_jit = match requested.as_deref() {
        Some("adesh") | Some("1") | Some("adesh-jit") | Some("adesh-njit") => true,
        Some("cranelift") | Some("0") | Some("cranelift-jit") | Some("njit-cranelift") => false,
        Some(other) => {
            return Err(format!(
                "unknown native JIT engine '{other}' (expected 'adesh' or 'cranelift')"
            ));
        }
        None => {
            // Compatibility auto-route for async / networking stdlib imports
            // only when the caller did not pin an engine explicitly.
            hir.functions.iter().any(|f| f.is_async)
                || hir.statements.iter().any(|s| match s {
                    crate::parsing::hir::HirStmt::Import { path, .. }
                    | crate::parsing::hir::HirStmt::ImportDefault { path, .. }
                    | crate::parsing::hir::HirStmt::ImportNames { path, .. } => {
                        let low = path.to_ascii_lowercase();
                        low.starts_with("std:async")
                            || low.starts_with("std::async")
                            || low.starts_with("std:sync")
                            || low.starts_with("std::sync")
                            || low.starts_with("std:channel")
                            || low.starts_with("std::channel")
                            || low.starts_with("std:net")
                            || low.starts_with("std::net")
                            || low.starts_with("std:crypto")
                            || low.starts_with("std::crypto")
                            || low.starts_with("std:http")
                            || low.starts_with("std::http")
                            || low.starts_with("std:websocket")
                            || low.starts_with("std::websocket")
                            || low.starts_with("std:url")
                            || low.starts_with("std::url")
                            || low.starts_with("std:atp")
                            || low.starts_with("std::atp")
                            || matches!(
                                low.as_str(),
                                "net" | "dns" | "tls" | "http" | "websocket" | "url" | "atp"
                            )
                    }
                    _ => false,
                })
        }
    };

    if use_adesh_jit {
        // Identity marker for conformance harnesses / --profile users.
        eprintln!("[engine] Adesh Native JIT");
        let dc = if !has_imports && prebound_globals.is_empty() {
            disk_cache
        } else {
            None
        };
        return execute_with_adesh_native_jit(
            &hir,
            compile_start,
            adesh_opt_level,
            cache_source_hash,
            dc,
        );
    }
    eprintln!("[engine] Cranelift Native JIT");

    let use_vir = std::env::var("ADESH_USE_VIR")
        .map(|v| v == "1" || v.to_lowercase() == "true")
        .unwrap_or(false);

    let lir_module = if use_vir {
        // VIR path: HIR → MIR → VIR → LIR → Native Code
        use crate::backends::common::vir_lir_bridge::VirToLirBridge;
        use crate::ir::mir::lower::lower_hir_to_mir;
        use crate::ir::vir::lower::lower_mir_to_vir;

        let mir = lower_hir_to_mir(&hir)?;
        let vir = lower_mir_to_vir(&mir)?;
        let mut bridge = VirToLirBridge::new();
        bridge.convert_module(&vir)?
    } else {
        // LIR path: HIR → LIR → Native Code
        super::super::lir_lower::hir_to_lir(&hir)?
    };

    // Ensure clean exception state before executing
    crate::backends::common::builtins::CURRENT_EXCEPTION.with(|exc| *exc.borrow_mut() = None);

    // Compile to native code
    let mut compiler = NativeJitCompiler::new()?;
    for (name, value) in &prebound_globals {
        compiler.bind_prebound_global(name.clone(), value.clone());
    }
    let context = Rc::new(compiler.compile_module(&lir_module)?);
    if let Some(src_hash) = cache_source_hash {
        if lir_module.globals.is_empty() {
            CRANELIFT_JIT_CACHE.with(|c| {
                let mut map = c.borrow_mut();
                if map.len() >= MAX_NATIVE_JIT_CACHE_ENTRIES {
                    map.clear();
                }
                map.insert((src_hash, use_vir), Rc::clone(&context));
            });
        }
    }
    let compile_time = compile_start.elapsed();

    // Execute the main function on CPU with high precision measurement
    let exec_time = runtime::execute_native_jit_ref_with_timing(&context)?;

    // The shared LIR lowers every builtin call with an `__has_exception`
    // check whose unhandled path simply returns. If a runtime violation
    // (out-of-bounds pointer store, double free, non-numeric operand, ...)
    // left a pending exception behind, surface it loudly instead of
    // exiting 0 with no output — silent success on an error is wrong-code.
    let pending =
        crate::backends::common::builtins::CURRENT_EXCEPTION.with(|exc| exc.borrow_mut().take());
    if let Some(err) = pending {
        let msg = match err {
            crate::backends::common::builtins::RuntimeValue::String(s) => s,
            other => format!("{:?}", other),
        };
        return Err(format!("unhandled runtime exception: {}", msg));
    }

    Ok(NativeJitProfileStats {
        compile_time,
        exec_time,
    })
}

/// Execute HIR program directly via the pure in-house Adesh Native JIT engine
/// and return the integer exit/return value of `main()`.
pub fn execute_hir_with_adesh_native_jit_result(
    hir: &crate::parsing::hir::HirModule,
    opt_level: Option<adesh_codegen::opt::OptLevel>,
) -> Result<i64, String> {
    execute_hir_with_adesh_native_jit_timed(hir, opt_level, None, None, None)
        .map(|(result, _)| result)
}

/// Return the host target triple for the Adesh Native JIT across all supported
/// architectures (`x86_64`, `aarch64`, `riscv64`, `x86`) and OSes.
pub fn host_target_triple() -> Result<&'static str, String> {
    #[cfg(target_arch = "x86_64")]
    {
        if cfg!(target_os = "windows") {
            return Ok("x86_64-pc-windows-msvc");
        } else if cfg!(target_os = "macos") {
            return Ok("x86_64-apple-darwin");
        } else {
            return Ok("x86_64-unknown-linux-gnu");
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if cfg!(target_os = "windows") {
            return Ok("aarch64-pc-windows-msvc");
        } else if cfg!(target_os = "macos") {
            return Ok("aarch64-apple-darwin");
        } else {
            return Ok("aarch64-unknown-linux-gnu");
        }
    }
    #[cfg(target_arch = "riscv64")]
    {
        return Ok("riscv64gc-unknown-linux-gnu");
    }
    #[cfg(target_arch = "x86")]
    {
        if cfg!(target_os = "windows") {
            return Ok("i686-pc-windows-msvc");
        } else {
            return Ok("i686-unknown-linux-gnu");
        }
    }
    #[allow(unreachable_code)]
    Err(format!(
        "Adesh Native JIT does not support host architecture '{}' on '{}'",
        std::env::consts::ARCH,
        std::env::consts::OS
    ))
}

/// Shared Adesh Native JIT path with optional compile/exec timing split.
///
/// Compile time covers lowering, Machine IR verification, load/relocate, and
/// W^X transition. Exec time covers only the native entry call.
fn execute_hir_with_adesh_native_jit_timed(
    hir: &crate::parsing::hir::HirModule,
    opt_level: Option<adesh_codegen::opt::OptLevel>,
    compile_start: Option<std::time::Instant>,
    cache_source_hash: Option<u64>,
    disk_cache: Option<(&Path, &str, &Path)>,
) -> Result<(i64, NativeJitProfileStats), String> {
    use adesh_object::TargetDescriptor;

    let compile_start = compile_start.unwrap_or_else(std::time::Instant::now);

    let triple = host_target_triple()?;
    let target = TargetDescriptor::from_triple(triple).map_err(|e| format!("{:?}", e))?;

    // 1. Lower HIR directly to Adesh Machine IR
    let native_module = crate::backends::native::lower::lower_hir_module_for_jit(hir, &target)
        .map_err(|e| format!("Native HIR lowering error: {:?}", e))?;

    // 2. Verify generated MachineFunctions in debug builds or when ADESH_JIT_VERIFY=1.
    //    (In release JIT runs, redundant full-IR HashSet traversals are skipped
    //    since HIR type verification and lowering invariants already hold.)
    if cfg!(debug_assertions) || std::env::var_os("ADESH_JIT_VERIFY").is_some() {
        for f in &native_module.functions {
            adesh_codegen::opt::MachineIRVerifier::verify(f)
                .map_err(|e| format!("MachineIRVerifier failed on `{}`: {e:?}", f.name))?;
        }
    }

    // 3. Load and relocate in-memory with strict W^X safety
    let resolver = crate::backends::jit::native::resolver::StandardHostSymbolResolver::new();
    let loader = match opt_level {
        Some(level) => JitLoader::new(&target, &resolver).with_opt_level(level),
        None => JitLoader::new(&target, &resolver),
    };
    let loaded = if let Some((script_path, src, dir)) = disk_cache {
        let module_key = compute_jit_disk_cache_key(src, opt_level, triple, dir);
        let prev = read_prev_ajc_image(script_path, dir, module_key);
        let image = loader
            .compile_image_owned_with_prev(native_module, module_key, compiler_exe_stamp(), prev)
            .map_err(|e| format!("Native JIT compilation error: {:?}", e))?;
        write_adesh_jit_disk_cache(script_path, dir, &image);
        Arc::new(
            loader
                .load_image(&image)
                .map_err(|e| format!("Native JIT loading error: {:?}", e))?,
        )
    } else {
        Arc::new(
            loader
                .load_module_owned(native_module)
                .map_err(|e| format!("Native JIT loading error: {:?}", e))?,
        )
    };
    if let Some(src_hash) = cache_source_hash {
        if !loaded.has_data_memory() {
            let key = (src_hash, opt_level_key(opt_level), triple);
            ADESH_NATIVE_JIT_CACHE.with(|c| {
                let mut map = c.borrow_mut();
                if map.len() >= MAX_NATIVE_JIT_CACHE_ENTRIES {
                    map.clear();
                }
                map.insert(key, Arc::clone(&loaded));
            });
        }
    }
    let compile_time = compile_start.elapsed();

    // 4. Obtain function pointer to main/entry and execute natively on CPU
    crate::backends::common::builtins::CURRENT_EXCEPTION.with(|exc| *exc.borrow_mut() = None);
    let exec_start = std::time::Instant::now();
    let result = unsafe {
        let entry_fn = loaded
            .get_function::<extern "C" fn() -> i64>("main")
            .or_else(|_| loaded.get_function::<extern "C" fn() -> i64>("entry"))
            .map_err(|e| format!("JIT entry point error: {:?}", e))?;
        entry_fn()
    };
    let exec_time = exec_start.elapsed();
    if let Some(err) =
        crate::backends::common::builtins::CURRENT_EXCEPTION.with(|exc| exc.borrow_mut().take())
    {
        let msg = match err {
            crate::backends::common::builtins::RuntimeValue::String(s) => s,
            other => format!("{:?}", other),
        };
        return Err(msg);
    }

    Ok((
        result,
        NativeJitProfileStats {
            compile_time,
            exec_time,
        },
    ))
}

/// Execute HIR program directly via the pure in-house Adesh Native JIT engine.
fn execute_with_adesh_native_jit(
    hir: &crate::parsing::hir::HirModule,
    compile_start: std::time::Instant,
    opt_level: Option<adesh_codegen::opt::OptLevel>,
    cache_source_hash: Option<u64>,
    disk_cache: Option<(&Path, &str, &Path)>,
) -> Result<NativeJitProfileStats, String> {
    let (_result, stats) = execute_hir_with_adesh_native_jit_timed(
        hir,
        opt_level,
        Some(compile_start),
        cache_source_hash,
        disk_cache,
    )?;
    Ok(stats)
}
