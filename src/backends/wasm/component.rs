//! Component Model binary encoding for `wasm32-wasi-preview2`.
//!
//! Wraps a core WASI Preview2 guest module into a real Component binary
//! (`\0asm` version `0x0d`) using `wasm-encoder`, documenting the
//! `adesh:phase21x` world from `examples/phase-21x-wasi/wit/world.wit`.
//!
//! The Env / Node host-adapted path remains available as a fallback for hosts
//! that extract and instantiate the embedded core module.

use std::path::Path;
use wasm_encoder::{
    Component, ComponentExportKind, ComponentExportSection, ComponentSectionId, RawSection,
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
    bytes.len() >= 8
        && bytes[0..4] == WASM_MAGIC
        && bytes[4..8] == [0x01, 0x00, 0x00, 0x00]
}

/// Wrap a core wasm module into a Component Model binary.
///
/// Produces a genuine component (version 0x0d) that embeds `core_wasm` as a
/// core:module section and re-exports it as `"main-module"` so hosts can
/// extract or (with a fuller linker) instantiate it. When `wit_dir` is set,
/// the WIT world is parsed for validation/documentation.
pub fn wrap_core_as_component(
    core_wasm: &[u8],
    wit_dir: Option<&Path>,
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
        if let Err(e) = validate_wit_world(dir) {
            eprintln!("warning: wit world parse: {e}");
        }
    }

    // Manual Component encoding — guest uses hybrid env.* imports (not
    // wit-bindgen canonical ABI), so wit-component world decode does not apply.
    // Core module section payload is the raw core module bytes.
    let mut component = Component::new();
    component.section(&RawSection {
        id: ComponentSectionId::CoreModule.into(),
        data: core_wasm,
    });

    let mut exports = ComponentExportSection::new();
    exports.export("main-module", ComponentExportKind::Module, 0, None);
    component.section(&exports);

    // Provenance custom section naming the WIT world.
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

fn validate_wit_world(wit_dir: &Path) -> Result<(), String> {
    let mut resolve = wit_parser::Resolve::default();
    let (pkg_id, _sources) = resolve
        .push_path(wit_dir)
        .map_err(|e| format!("wit parse {}: {e}", wit_dir.display()))?;
    let _world = resolve
        .select_world(pkg_id, Some("adesh-http-client"))
        .map_err(|e| format!("select world adesh-http-client: {e}"))?;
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
