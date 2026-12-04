//! Component Model binary encoding for `wasm32-wasi-preview2`.
//!
//! Wraps a core WASI Preview2 guest module into a genuine, instantiable
//! Component Model binary (`\0asm` version `0x0d`) using `wasm-encoder`:
//! - Parses and validates the WIT world via `wit_abi::WitBundle`
//! - Scans the core module's imports and exports
//! - Emits `ComponentTypeSection`, `ComponentImportSection`, `CanonicalFunctionSection`
//!   (`canon lower` / `canon lift`), `CoreInstanceSection` (instantiating the core
//!   module), `ComponentAliasSection`, and `ComponentExportSection` (exporting `run`
//!   and `main-module`).

use std::collections::BTreeMap;
use std::path::Path;
use wasm_encoder::{
    CanonicalFunctionSection, CanonicalOption, Component, ComponentAliasSection,
    ComponentExportKind, ComponentExportSection, ComponentImportSection, ComponentSectionId,
    ComponentTypeSection, ComponentValType, ExportKind, InstanceSection, InstanceType, ModuleArg,
    PrimitiveValType, RawSection,
};

/// Component Model binary version low byte (bytes 4..8 after `\0asm`).
/// wasm-tools / wasm-encoder emit `0x0d 0x00 0x01 0x00` (layer=1, version=0x0d).
pub const COMPONENT_VERSION_BYTE: u8 = 0x0d;
pub const WASM_MAGIC: [u8; 4] = [0x00, 0x61, 0x73, 0x6d];

/// Returns true when `bytes` is a Component Model module (magic + version 0x0d).
pub fn is_component_binary(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && bytes[0..4] == WASM_MAGIC && bytes[4] == COMPONENT_VERSION_BYTE
}

/// Returns true when `bytes` is a core WebAssembly module (version 0x01).
pub fn is_core_module_binary(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && bytes[0..4] == WASM_MAGIC && bytes[4..8] == [0x01, 0x00, 0x00, 0x00]
}

#[derive(Clone, Debug)]
struct CoreImport {
    module: String,
    name: String,
    params: Vec<wasm_encoder::ValType>,
    results: Vec<wasm_encoder::ValType>,
}

#[derive(Clone, Debug)]
struct CoreModuleInfo {
    imports: Vec<CoreImport>,
    has_main: bool,
    has_run: bool,
    has_memory: bool,
    has_cabi_realloc: bool,
}

fn read_u32_leb_slice(buf: &[u8], pos: &mut usize) -> Option<u32> {
    let mut result = 0u32;
    let mut shift = 0u32;
    while *pos < buf.len() {
        let byte = buf[*pos];
        *pos += 1;
        result |= u32::from(byte & 0x7f) << shift;
        if (byte & 0x80) == 0 {
            return Some(result);
        }
        shift += 7;
        if shift > 28 {
            return None;
        }
    }
    None
}

fn read_str_slice(buf: &[u8], pos: &mut usize) -> Option<String> {
    let len = read_u32_leb_slice(buf, pos)? as usize;
    let end = pos.checked_add(len)?;
    let s = std::str::from_utf8(buf.get(*pos..end)?).ok()?.to_string();
    *pos = end;
    Some(s)
}

fn byte_to_valtype(b: u8) -> Option<wasm_encoder::ValType> {
    match b {
        0x7F => Some(wasm_encoder::ValType::I32),
        0x7E => Some(wasm_encoder::ValType::I64),
        0x7D => Some(wasm_encoder::ValType::F32),
        0x7C => Some(wasm_encoder::ValType::F64),
        _ => None,
    }
}

fn valtype_to_component_prim(vt: wasm_encoder::ValType) -> PrimitiveValType {
    match vt {
        wasm_encoder::ValType::I32 => PrimitiveValType::S32,
        wasm_encoder::ValType::I64 => PrimitiveValType::S64,
        wasm_encoder::ValType::F32 => PrimitiveValType::F32,
        wasm_encoder::ValType::F64 => PrimitiveValType::F64,
        _ => PrimitiveValType::S32,
    }
}

/// Parse core module's type, import, and export sections so the component wrapper
/// can emit exact `canon lower`, `CoreInstanceSection`, and `canon lift` wiring.
fn inspect_core_module(core: &[u8]) -> CoreModuleInfo {
    let mut info = CoreModuleInfo {
        imports: Vec::new(),
        has_main: false,
        has_run: false,
        has_memory: false,
        has_cabi_realloc: false,
    };
    if core.len() <= 8 {
        return info;
    }
    let mut types: Vec<(Vec<wasm_encoder::ValType>, Vec<wasm_encoder::ValType>)> = Vec::new();
    let mut pos = 8usize;
    while pos < core.len() {
        let sec_id = core[pos];
        pos += 1;
        let Some(sec_len) = read_u32_leb_slice(core, &mut pos) else {
            break;
        };
        let sec_end = (pos + sec_len as usize).min(core.len());
        let sec = &core[pos..sec_end];
        let mut p = 0usize;
        match sec_id {
            1 => {
                // Type section
                if let Some(count) = read_u32_leb_slice(sec, &mut p) {
                    for _ in 0..count {
                        if p >= sec.len() || sec[p] != 0x60 {
                            break;
                        }
                        p += 1;
                        let Some(np) = read_u32_leb_slice(sec, &mut p) else {
                            break;
                        };
                        let mut params = Vec::new();
                        for _ in 0..np {
                            if let Some(vt) = sec.get(p).copied().and_then(byte_to_valtype) {
                                params.push(vt);
                            }
                            p += 1;
                        }
                        let Some(nr) = read_u32_leb_slice(sec, &mut p) else {
                            break;
                        };
                        let mut results = Vec::new();
                        for _ in 0..nr {
                            if let Some(vt) = sec.get(p).copied().and_then(byte_to_valtype) {
                                results.push(vt);
                            }
                            p += 1;
                        }
                        types.push((params, results));
                    }
                }
            }
            2 => {
                // Import section
                if let Some(count) = read_u32_leb_slice(sec, &mut p) {
                    for _ in 0..count {
                        let Some(module) = read_str_slice(sec, &mut p) else {
                            break;
                        };
                        let Some(name) = read_str_slice(sec, &mut p) else {
                            break;
                        };
                        let Some(&kind) = sec.get(p) else { break };
                        p += 1;
                        if kind == 0x00 {
                            let Some(tidx) = read_u32_leb_slice(sec, &mut p) else {
                                break;
                            };
                            let (params, results) =
                                types.get(tidx as usize).cloned().unwrap_or_default();
                            info.imports.push(CoreImport {
                                module,
                                name,
                                params,
                                results,
                            });
                        } else {
                            break;
                        }
                    }
                }
            }
            7 => {
                // Export section
                if let Some(count) = read_u32_leb_slice(sec, &mut p) {
                    for _ in 0..count {
                        let Some(name) = read_str_slice(sec, &mut p) else {
                            break;
                        };
                        let Some(&kind) = sec.get(p) else { break };
                        p += 1;
                        let Some(_idx) = read_u32_leb_slice(sec, &mut p) else {
                            break;
                        };
                        if kind == 0x00 {
                            if name == "main" {
                                info.has_main = true;
                            } else if name == "run" {
                                info.has_run = true;
                            } else if name == "cabi_realloc" {
                                info.has_cabi_realloc = true;
                            }
                        } else if kind == 0x02 && name == "memory" {
                            info.has_memory = true;
                        }
                    }
                }
            }
            _ => {}
        }
        pos = sec_end;
    }
    info
}

/// Value types supported for Component-level function lifting/exporting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComponentValKind {
    S32,
    F64,
    Bool,
    String,
}

impl ComponentValKind {
    fn to_component_val_type(self) -> ComponentValType {
        match self {
            Self::S32 => ComponentValType::Primitive(PrimitiveValType::S32),
            Self::F64 => ComponentValType::Primitive(PrimitiveValType::F64),
            Self::Bool => ComponentValType::Primitive(PrimitiveValType::Bool),
            Self::String => ComponentValType::Primitive(PrimitiveValType::String),
        }
    }
}

/// Specification of a core function to lift and export at the Component boundary.
#[derive(Clone, Debug)]
pub struct ComponentExportFunc {
    pub name: String,
    pub core_name: String,
    pub params: Vec<(String, ComponentValKind)>,
    pub result: Option<ComponentValKind>,
}

/// Wrap a core wasm module into a genuine, instantiable Component Model binary.
///
/// Produces a component (version 0x0d) that:
/// 1. Validates the WIT world if `wit_dir` is provided.
/// 2. Embeds `core_wasm` as core module 0.
/// 3. Declares component-level instance imports for every core import module
///    (`wasi_snapshot_preview1`, `env`, etc.) and lowers them via `canon lower`.
/// 4. Instantiates core module 0 with those lowered core instances.
/// 5. Lifts `run` (or `main`) via `canon lift` and exports `run: func()` at the
///    component boundary, while also exporting `main-module` for core-extraction hosts.
pub fn wrap_core_as_component(core_wasm: &[u8], wit_dir: Option<&Path>) -> Result<Vec<u8>, String> {
    wrap_core_as_component_with_exports(core_wasm, wit_dir, &[])
}

pub fn wrap_core_as_component_with_exports(
    core_wasm: &[u8],
    wit_dir: Option<&Path>,
    extra_exports: &[ComponentExportFunc],
) -> Result<Vec<u8>, String> {
    if !is_core_module_binary(core_wasm) {
        if is_component_binary(core_wasm) {
            return Ok(core_wasm.to_vec());
        }
        return Err(
            "component wrap expects a core wasm module (\\0asm version 1) or existing component"
                .into(),
        );
    }

    if let Some(dir) = wit_dir {
        validate_wit_world(dir)?;
    }

    let info = inspect_core_module(core_wasm);
    let mut component = Component::new();

    // 1. Core module 0
    component.section(&RawSection {
        id: ComponentSectionId::CoreModule.into(),
        data: core_wasm,
    });

    // Group core imports by module name so each becomes a component instance import.
    let mut by_module: BTreeMap<String, Vec<CoreImport>> = BTreeMap::new();
    for imp in &info.imports {
        by_module
            .entry(imp.module.clone())
            .or_default()
            .push(imp.clone());
    }

    // 2. Component types & imports
    let mut comp_types = ComponentTypeSection::new();
    let mut comp_imports = ComponentImportSection::new();
    let mut next_type_idx = 0u32;

    // Track (module_name, func_name, core_func_idx_after_lower)
    struct LoweredModule {
        module_name: String,
        funcs: Vec<(String, u32)>,
    }
    let mut lowered_modules: Vec<LoweredModule> = Vec::new();

    // Pre-register component function types + instance types for imported modules.
    let mut aliases = ComponentAliasSection::new();
    let mut canon = CanonicalFunctionSection::new();
    let mut next_comp_func_idx = 0u32;
    let mut next_core_func_idx = 0u32;

    for (comp_inst_idx_usize, (mod_name, imps)) in by_module.iter().enumerate() {
        let comp_inst_idx = comp_inst_idx_usize as u32;
        let mut inst_ty = InstanceType::new();
        for (local_fn_idx_usize, imp) in imps.iter().enumerate() {
            let local_fn_type_idx = local_fn_idx_usize as u32;
            let fty = inst_ty.ty();
            let params: Vec<(&str, ComponentValType)> = imp
                .params
                .iter()
                .enumerate()
                .map(|(i, vt)| {
                    // Use static placeholder names; Component Model func params are named.
                    let pname = match i {
                        0 => "p0",
                        1 => "p1",
                        2 => "p2",
                        3 => "p3",
                        4 => "p4",
                        5 => "p5",
                        6 => "p6",
                        7 => "p7",
                        _ => "p8",
                    };
                    (
                        pname,
                        ComponentValType::Primitive(valtype_to_component_prim(*vt)),
                    )
                })
                .collect();
            let result = imp
                .results
                .first()
                .copied()
                .map(|vt| ComponentValType::Primitive(valtype_to_component_prim(vt)));
            fty.function().params(params).result(result);
            let kebab_name = normalize_component_import_name(&imp.name);
            inst_ty.export(
                &kebab_name,
                wasm_encoder::ComponentTypeRef::Func(local_fn_type_idx),
            );
        }
        let inst_type_idx = next_type_idx;
        comp_types.instance(&inst_ty);
        next_type_idx += 1;

        // Component import name: map `wasi_snapshot_preview1` -> `adesh:wasi-p1/stdio`
        // or keep kebab-case valid component import name.
        let comp_import_name = normalize_component_import_name(mod_name);
        comp_imports.import(
            &comp_import_name,
            wasm_encoder::ComponentTypeRef::Instance(inst_type_idx),
        );

        let mut lowered_funcs = Vec::new();
        for imp in imps {
            let kebab_name = normalize_component_import_name(&imp.name);
            aliases.alias(wasm_encoder::Alias::InstanceExport {
                instance: comp_inst_idx,
                kind: ComponentExportKind::Func,
                name: &kebab_name,
            });
            let comp_func_idx = next_comp_func_idx;
            next_comp_func_idx += 1;

            canon.lower(comp_func_idx, std::iter::empty::<CanonicalOption>());
            let core_func_idx = next_core_func_idx;
            next_core_func_idx += 1;
            lowered_funcs.push((imp.name.clone(), core_func_idx));
        }

        lowered_modules.push(LoweredModule {
            module_name: mod_name.clone(),
            funcs: lowered_funcs,
        });
    }

    // Also define the exported `run: func()` type if core module has `run` or `main`.
    let run_comp_type_idx = if info.has_run || info.has_main {
        let idx = next_type_idx;
        comp_types
            .function()
            .params(std::iter::empty::<(&str, ComponentValType)>())
            .result(None);
        next_type_idx += 1;
        Some(idx)
    } else {
        None
    };

    let mut extra_type_indices: Vec<(usize, u32)> = Vec::new();
    for (ei, exp) in extra_exports.iter().enumerate() {
        let idx = next_type_idx;
        let params: Vec<(&str, ComponentValType)> = exp
            .params
            .iter()
            .map(|(n, k)| (n.as_str(), k.to_component_val_type()))
            .collect();
        let res = exp.result.map(|k| k.to_component_val_type());
        comp_types.function().params(params).result(res);
        next_type_idx += 1;
        extra_type_indices.push((ei, idx));
    }

    if next_type_idx > 0 {
        component.section(&comp_types);
    }
    if !lowered_modules.is_empty() {
        component.section(&comp_imports);
        component.section(&aliases);
        component.section(&canon);
    }

    // 3. Build core instances for each imported module, then instantiate core module 0.
    let mut core_instances = InstanceSection::new();
    let mut next_core_instance_idx = 0u32;
    let mut instantiate_args: Vec<(String, ModuleArg)> = Vec::new();

    for lm in &lowered_modules {
        let exports: Vec<(&str, ExportKind, u32)> = lm
            .funcs
            .iter()
            .map(|(name, idx)| (name.as_str(), ExportKind::Func, *idx))
            .collect();
        core_instances.export_items(exports);
        let arg_inst_idx = next_core_instance_idx;
        next_core_instance_idx += 1;
        instantiate_args.push((lm.module_name.clone(), ModuleArg::Instance(arg_inst_idx)));
    }

    // Instantiate core module 0 if it has `main` or `run` or `memory` (skip for empty test stubs).
    let core_inst_idx = if info.has_main || info.has_run || info.has_memory {
        let arg_refs: Vec<(&str, ModuleArg)> = instantiate_args
            .iter()
            .map(|(n, a)| (n.as_str(), *a))
            .collect();
        core_instances.instantiate(0, arg_refs);
        let idx = next_core_instance_idx;
        next_core_instance_idx += 1;
        Some(idx)
    } else {
        None
    };

    if next_core_instance_idx > 0 {
        component.section(&core_instances);
    }

    // 4. Alias core `run` / `main` export and lift it to component `run: func()`.
    let mut exports = ComponentExportSection::new();
    if let (Some(cinst), Some(run_ty)) = (core_inst_idx, run_comp_type_idx) {
        let target_name = if info.has_run { "run" } else { "main" };
        let mut post_aliases = ComponentAliasSection::new();
        post_aliases.alias(wasm_encoder::Alias::CoreInstanceExport {
            instance: cinst,
            kind: ExportKind::Func,
            name: target_name,
        });
        let core_run_func_idx = next_core_func_idx;
        next_core_func_idx += 1;
        component.section(&post_aliases);

        let mut post_canon = CanonicalFunctionSection::new();
        post_canon.lift(
            core_run_func_idx,
            run_ty,
            std::iter::empty::<CanonicalOption>(),
        );
        let comp_run_func_idx = next_comp_func_idx;
        next_comp_func_idx += 1;
        component.section(&post_canon);

        exports.export("run", ComponentExportKind::Func, comp_run_func_idx, None);
    }

    if let Some(cinst) = core_inst_idx {
        if !extra_type_indices.is_empty() {
            let mut extra_aliases = ComponentAliasSection::new();
            let mut mem_idx: Option<u32> = None;
            let mut realloc_idx: Option<u32> = None;
            if info.has_memory {
                extra_aliases.alias(wasm_encoder::Alias::CoreInstanceExport {
                    instance: cinst,
                    kind: ExportKind::Memory,
                    name: "memory",
                });
                mem_idx = Some(0);
            }
            if info.has_cabi_realloc {
                extra_aliases.alias(wasm_encoder::Alias::CoreInstanceExport {
                    instance: cinst,
                    kind: ExportKind::Func,
                    name: "cabi_realloc",
                });
                realloc_idx = Some(next_core_func_idx);
                next_core_func_idx += 1;
            }
            let mut core_exp_indices: Vec<(usize, u32, u32)> = Vec::new();
            for (ei, ty_idx) in &extra_type_indices {
                let exp = &extra_exports[*ei];
                extra_aliases.alias(wasm_encoder::Alias::CoreInstanceExport {
                    instance: cinst,
                    kind: ExportKind::Func,
                    name: &exp.core_name,
                });
                let cf_idx = next_core_func_idx;
                next_core_func_idx += 1;
                core_exp_indices.push((*ei, *ty_idx, cf_idx));
            }
            component.section(&extra_aliases);

            let mut extra_canon = CanonicalFunctionSection::new();
            for (ei, ty_idx, cf_idx) in core_exp_indices {
                let exp = &extra_exports[ei];
                let needs_mem = exp
                    .params
                    .iter()
                    .any(|(_, k)| *k == ComponentValKind::String)
                    || exp.result == Some(ComponentValKind::String);
                let mut opts: Vec<CanonicalOption> = Vec::new();
                if needs_mem {
                    opts.push(CanonicalOption::UTF8);
                    if let Some(m) = mem_idx {
                        opts.push(CanonicalOption::Memory(m));
                    }
                    if let Some(r) = realloc_idx {
                        opts.push(CanonicalOption::Realloc(r));
                    }
                }
                extra_canon.lift(cf_idx, ty_idx, opts);
                let comp_fn_idx = next_comp_func_idx;
                next_comp_func_idx += 1;
                exports.export(&exp.name, ComponentExportKind::Func, comp_fn_idx, None);
            }
            component.section(&extra_canon);
        }
    }

    // Keep `main-module` export for backward-compatible core extraction.
    exports.export("main-module", ComponentExportKind::Module, 0, None);
    component.section(&exports);

    let _ = (next_comp_func_idx, next_core_func_idx, &lowered_modules);

    // 5. Provenance custom section naming the WIT world.
    let mut custom = Vec::new();
    write_string("adesh:phase21x/adesh-http-client", &mut custom);
    component.section(&RawSection {
        id: ComponentSectionId::CoreCustom.into(),
        data: &custom,
    });

    let bytes = component.finish();
    if !is_component_binary(&bytes) {
        return Err(format!(
            "internal: component encoder produced non-component bytes (header {:02x?})",
            bytes.get(0..8)
        ));
    }
    Ok(bytes)
}

fn normalize_component_import_name(core_mod: &str) -> String {
    match core_mod {
        "wasi_snapshot_preview1" => "wasi-snapshot-preview1".to_string(),
        other => other
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect(),
    }
}

fn validate_wit_world(wit_dir: &Path) -> Result<(), String> {
    let _bundle = super::wit_abi::WitBundle::load(wit_dir, Some("adesh-http-client"))?;
    Ok(())
}

/// Default path to the Phase 21.x WIT world relative to the crate manifest.
pub fn default_wit_dir() -> Option<std::path::PathBuf> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let p = manifest.join("examples/phase-21x-wasi/wit");
    if p.join("world.wit").is_file() {
        Some(p)
    } else {
        None
    }
}

fn write_u32_leb(mut v: u32, out: &mut Vec<u8>) {
    loop {
        let mut byte = (v & 0x7f) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

fn write_string(s: &str, out: &mut Vec<u8>) {
    write_u32_leb(s.len() as u32, out);
    out.extend_from_slice(s.as_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_component_header() {
        let mut bytes = vec![0x00, 0x61, 0x73, 0x6d, 0x0d, 0x00, 0x01, 0x00];
        bytes.extend_from_slice(&[0]);
        assert!(is_component_binary(&bytes));
        assert!(!is_core_module_binary(&bytes));
    }

    #[test]
    fn wraps_minimal_core_module() {
        let core = vec![
            0x00, 0x61, 0x73, 0x6d, // magic
            0x01, 0x00, 0x00, 0x00, // version
        ];
        let component = wrap_core_as_component(&core, None).expect("wrap");
        assert!(is_component_binary(&component));
    }
}
