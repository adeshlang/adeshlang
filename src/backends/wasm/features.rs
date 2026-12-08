//! WASM target feature profiles and capability gates (Phase 25).

use std::collections::BTreeSet;
use std::fmt;

/// Known WebAssembly proposal / MVP feature names.
pub const FEATURE_SIMD128: &str = "simd128";
pub const FEATURE_BULK_MEMORY: &str = "bulk-memory";
pub const FEATURE_ATOMICS: &str = "atomics";
pub const FEATURE_TAIL_CALL: &str = "tail-call";
pub const FEATURE_REFERENCE_TYPES: &str = "reference-types";
pub const FEATURE_MULTI_VALUE: &str = "multi-value";
pub const FEATURE_MUTABLE_GLOBALS: &str = "mutable-globals";
pub const FEATURE_NONTRAPPING_F2I: &str = "nontrapping-fptoint";
pub const FEATURE_SIGN_EXT: &str = "sign-ext";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FeatureStatus {
    /// Implemented by AdeshLang codegen and safe to request.
    Supported,
    /// Implemented but off unless `--features=` enables it.
    Disabled,
    /// Depends on the host engine / browser flags.
    RuntimeDependent,
    /// Not implemented by AdeshLang (or deliberately unavailable).
    Unsupported,
    /// Explicitly enabled for this compilation.
    Enabled,
}

impl FeatureStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Supported => "supported",
            Self::Disabled => "disabled",
            Self::RuntimeDependent => "runtime-dependent",
            Self::Unsupported => "unsupported",
            Self::Enabled => "enabled",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeatureInfo {
    pub name: &'static str,
    pub baseline: FeatureStatus,
    pub notes: &'static str,
}

/// Compilation feature set requested by the user / target profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WasmFeatureSet {
    pub simd128: bool,
    pub bulk_memory: bool,
    pub atomics: bool,
    pub tail_call: bool,
    pub reference_types: bool,
    pub multi_value: bool,
    /// When true, missing required features become hard errors (no silent scalar fallback).
    pub require_explicit: bool,
}

impl WasmFeatureSet {
    pub fn parse_list(list: &str) -> Result<Self, String> {
        let mut set = Self::default();
        if list.trim().is_empty() {
            return Ok(set);
        }
        for raw in list.split(',') {
            let feat = raw.trim();
            if feat.is_empty() {
                continue;
            }
            match feat {
                FEATURE_SIMD128 | "simd" => set.simd128 = true,
                FEATURE_BULK_MEMORY | "bulk_memory" => set.bulk_memory = true,
                FEATURE_ATOMICS | "threads" | "shared-memory" => set.atomics = true,
                FEATURE_TAIL_CALL | "tail_call" | "tailcall" => set.tail_call = true,
                FEATURE_REFERENCE_TYPES | "reference_types" => set.reference_types = true,
                FEATURE_MULTI_VALUE | "multi_value" => set.multi_value = true,
                other => {
                    return Err(format!(
                        "WASM-FEATURE-E001: unknown WASM feature `{other}` (expected simd128, bulk-memory, atomics, tail-call, reference-types, multi-value)"
                    ));
                }
            }
        }
        Ok(set)
    }

    pub fn enabled_names(&self) -> Vec<&'static str> {
        let mut v = Vec::new();
        if self.simd128 {
            v.push(FEATURE_SIMD128);
        }
        if self.bulk_memory {
            v.push(FEATURE_BULK_MEMORY);
        }
        if self.atomics {
            v.push(FEATURE_ATOMICS);
        }
        if self.tail_call {
            v.push(FEATURE_TAIL_CALL);
        }
        if self.reference_types {
            v.push(FEATURE_REFERENCE_TYPES);
        }
        if self.multi_value {
            v.push(FEATURE_MULTI_VALUE);
        }
        v
    }

    pub fn validate_against_profile(&self, profile: &WasmTargetProfile) -> Result<(), String> {
        for name in self.enabled_names() {
            let info = profile
                .features
                .iter()
                .find(|f| f.name == name)
                .ok_or_else(|| {
                    format!("WASM-FEATURE-E002: feature `{name}` is not part of target profile")
                })?;
            if info.baseline == FeatureStatus::Unsupported {
                return Err(format!(
                    "WASM-FEATURE-E003: feature `{name}` is unsupported on {}: {}",
                    profile.triple, info.notes
                ));
            }
        }
        // Atomics are RuntimeDependent: AdeshLang may emit standardized atomic
        // opcodes when requested, but execution requires a shared-memory host.
        // Do not silently emulate; do not hard-block emission — callers must
        // still provision SharedArrayBuffer / threads-capable WASI runtimes.
        let _ = profile.shared_memory_ok;
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct WasmTargetProfile {
    pub triple: String,
    pub features: Vec<FeatureInfo>,
    pub shared_memory_ok: bool,
    pub shared_memory_note: &'static str,
}

impl WasmTargetProfile {
    pub fn for_triple(triple: &str) -> Self {
        let t = triple.to_ascii_lowercase();
        let is_wasi = t.contains("wasi");
        let is_p2 = t.contains("preview2") || t.contains("wasi-p2") || t.contains("wasi_preview2");
        let is_browser = !is_wasi && (t.contains("unknown-unknown") || t.contains("wasm32"));

        let mut features = vec![
            FeatureInfo {
                name: FEATURE_MUTABLE_GLOBALS,
                baseline: FeatureStatus::Supported,
                notes: "mutable i32 heap/free-list globals",
            },
            FeatureInfo {
                name: FEATURE_NONTRAPPING_F2I,
                baseline: FeatureStatus::Supported,
                notes: "i32.trunc_sat_f64_s used for print/casts",
            },
            FeatureInfo {
                name: FEATURE_SIGN_EXT,
                baseline: FeatureStatus::Supported,
                notes: "MVP sign-extension ops available when emitted",
            },
            FeatureInfo {
                name: FEATURE_BULK_MEMORY,
                baseline: FeatureStatus::Disabled,
                notes: "enable with --features=bulk-memory; emits memory.copy/fill",
            },
            FeatureInfo {
                name: FEATURE_SIMD128,
                baseline: FeatureStatus::Disabled,
                notes: "enable with --features=simd128; requires engine SIMD support",
            },
            FeatureInfo {
                name: FEATURE_TAIL_CALL,
                baseline: FeatureStatus::Disabled,
                notes: "enable with --features=tail-call; engines may disable by default",
            },
            FeatureInfo {
                name: FEATURE_ATOMICS,
                baseline: FeatureStatus::RuntimeDependent,
                notes: "requires shared memory; browsers need COOP/COEP + SharedArrayBuffer",
            },
            FeatureInfo {
                name: FEATURE_REFERENCE_TYPES,
                baseline: FeatureStatus::Unsupported,
                notes: "not yet emitted by AdeshLang WASM codegen",
            },
            FeatureInfo {
                name: FEATURE_MULTI_VALUE,
                baseline: FeatureStatus::Unsupported,
                notes: "not yet emitted by AdeshLang WASM codegen",
            },
        ];

        if is_browser {
            // Keep atomics runtime-dependent.
        } else if is_wasi {
            // Wasmtime can enable threads with flags; still not default.
            if let Some(f) = features.iter_mut().find(|f| f.name == FEATURE_ATOMICS) {
                f.notes = "WASI threads/atomics depend on runtime configuration; refused unless explicitly enabled and supported";
            }
        }

        let _ = is_p2;
        // Phase 27: Wasmtime with `wasm_threads` validates/executes shared-memory
        // atomics modules (see `tests/phase27_production_depth_test.rs`). Browsers
        // still need COOP/COEP + SharedArrayBuffer.
        let shared_memory_ok = is_wasi && !is_browser;
        Self {
            triple: triple.to_string(),
            features,
            shared_memory_ok,
            shared_memory_note: if is_browser {
                "browser SharedArrayBuffer requires cross-origin isolation"
            } else if shared_memory_ok {
                "Wasmtime: enable wasm_threads; AdeshLang emits shared memory (limits 0x03) with --features=atomics"
            } else {
                "WASI shared memory requires a threads-capable runtime configuration"
            },
        }
    }

    pub fn render_features_report(&self, enabled: &WasmFeatureSet) -> String {
        let enabled_set: BTreeSet<&str> = enabled.enabled_names().into_iter().collect();
        let mut out = String::new();
        out.push_str(&format!("Target Features: {}\n", self.triple));
        out.push_str("(AdeshLang WASM profile — distinguishes supported / enabled / disabled / runtime-dependent / unsupported)\n\n");
        for feat in &self.features {
            let status = if enabled_set.contains(feat.name) {
                FeatureStatus::Enabled
            } else {
                feat.baseline
            };
            out.push_str(&format!(
                "  {:<18} {:<18} {}\n",
                feat.name,
                status.as_str(),
                feat.notes
            ));
        }
        out
    }
}

impl fmt::Display for WasmFeatureSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = self.enabled_names();
        if names.is_empty() {
            write!(f, "(none)")
        } else {
            write!(f, "{}", names.join(","))
        }
    }
}

/// Options threaded from `adesh build` into the WASM compiler.
#[derive(Clone, Debug)]
pub struct WasmCompileOptions {
    pub opt_level: u8,
    pub features: WasmFeatureSet,
    pub target_triple: String,
    pub emit_opt_report: bool,
    pub deterministic: bool,
}

impl Default for WasmCompileOptions {
    fn default() -> Self {
        Self {
            opt_level: 2,
            features: WasmFeatureSet::default(),
            target_triple: "wasm32-unknown-unknown".into(),
            emit_opt_report: false,
            deterministic: false,
        }
    }
}
