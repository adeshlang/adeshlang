//! Production Compiler Driver, Diagnostics, Statistics, and Caching Framework.
//!
//! Provides the top-level orchestration for native code generation, linking,
//! debug symbol integration, and compiler resource management.

use crate::error::CodegenError;
use crate::machine_ir::NativeModule;
use crate::opt::MachineIRVerifier;
use crate::opt::{LtoConfig, LtoEngine, LtoMode, OptLevel};
use crate::target_spec::TargetSpec;
use adesh_object::{AdobObject, AdobWriter};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Compiler Resource Limits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompilerResourceLimits {
    pub max_opt_iterations: usize,
    pub max_function_instructions: usize,
    pub max_cfg_blocks: usize,
    pub max_inline_depth: usize,
    pub max_lto_functions: usize,
}

impl Default for CompilerResourceLimits {
    fn default() -> Self {
        Self {
            max_opt_iterations: 16,
            max_function_instructions: 200_000,
            max_cfg_blocks: 10_000,
            max_inline_depth: 8,
            max_lto_functions: 50_000,
        }
    }
}

/// Comprehensive Compiler Performance and Optimization Statistics.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CompilerStats {
    pub functions_compiled: usize,
    pub instructions_generated: usize,
    pub instructions_eliminated: usize,
    pub blocks_eliminated: usize,
    pub moves_coalesced: usize,
    pub constants_folded: usize,
    pub dead_stores_eliminated: usize,
    pub subexpressions_eliminated: usize,
    pub loops_optimized: usize,
    pub bounds_checks_eliminated: usize,
    pub tail_calls_optimized: usize,
    pub inlined_calls: usize,
    pub lto_dead_functions_removed: usize,
    pub string_literals_deduplicated: usize,
    pub compile_time_ms: u64,
    pub compile_time_us: u64,
    pub objects_emitted: usize,
    pub object_bytes: usize,
}

/// Deterministic Compilation Cache Key.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CompilationCacheKey {
    pub source_hash: u64,
    pub compiler_version: String,
    pub target_triple: String,
    pub opt_level: OptLevel,
    pub lto_mode: String,
    pub feature_flags: Vec<String>,
}

impl CompilationCacheKey {
    pub fn new(
        source_hash: u64,
        target_triple: impl Into<String>,
        opt_level: OptLevel,
        feature_flags: Vec<String>,
    ) -> Self {
        Self {
            source_hash,
            compiler_version: env!("CARGO_PKG_VERSION").to_string(),
            target_triple: target_triple.into(),
            opt_level,
            lto_mode: format!("{:?}", opt_level),
            feature_flags,
        }
    }
}

/// Driver Configuration Options.
#[derive(Debug, Clone)]
pub struct DriverConfig {
    pub target_spec: TargetSpec,
    pub opt_level: OptLevel,
    pub enable_lto: bool,
    pub fast_compile: bool,
    pub lto_config: LtoConfig,
    pub enable_debug_info: bool,
    pub limits: CompilerResourceLimits,
    pub verbose_diagnostics: bool,
    pub pgo: Option<(
        crate::opt::pgo::PgoConfig,
        Option<crate::opt::pgo::ProfileData>,
    )>,
}

impl DriverConfig {
    pub fn new(target_spec: TargetSpec) -> Self {
        Self {
            target_spec,
            opt_level: OptLevel::O2,
            enable_lto: false,
            fast_compile: false,
            lto_config: LtoConfig::default(),
            enable_debug_info: false,
            limits: CompilerResourceLimits::default(),
            verbose_diagnostics: false,
            pgo: None,
        }
    }

    pub fn with_opt_level(mut self, opt_level: OptLevel) -> Self {
        self.opt_level = opt_level;
        // Match whole-program inlining to the selected speed/size policy.
        // This is set here (rather than at individual callers) so AOT, NJIT,
        // and library users get identical behavior.
        self.lto_config.max_inline_instructions = opt_level.inline_instruction_budget();
        self
    }

    pub fn with_lto(mut self, enable_lto: bool) -> Self {
        self.enable_lto = enable_lto;
        if enable_lto && self.lto_config.mode == LtoMode::Off {
            self.lto_config.mode = LtoMode::Thin;
        }
        self
    }

    pub fn with_lto_mode(mut self, mode: LtoMode) -> Self {
        self.lto_config.mode = mode;
        self.enable_lto = mode != LtoMode::Off;
        self
    }

    pub fn with_fast_compile(mut self, fast_compile: bool) -> Self {
        self.fast_compile = fast_compile;
        if fast_compile {
            self.enable_lto = false;
        }
        self
    }

    /// Build a host-targeted configuration shared between `--adesh-njit` and
    /// host AOT compilation so pass policy and LTO/inlining remain consistent.
    pub fn for_host_jit(opt_level: OptLevel) -> Self {
        let target_spec = TargetSpec::for_descriptor(adesh_object::TargetDescriptor::host());
        let enable_lto = opt_level.is_aggressive() && !opt_level.is_size_optimized();
        Self::new(target_spec)
            .with_opt_level(opt_level)
            .with_lto(enable_lto)
    }

    /// Materialize the `OptimizationPipelineConfig` matching this driver config.
    pub fn pipeline_config(&self) -> crate::opt::OptimizationPipelineConfig {
        if self.fast_compile {
            crate::opt::OptimizationPipelineConfig::for_fast_compile(&self.target_spec)
        } else {
            crate::opt::OptimizationPipelineConfig::for_target(&self.target_spec)
        }
    }
}

/// Production Native Compiler Driver.
pub struct CompilerDriver {
    pub config: DriverConfig,
    pub stats: CompilerStats,
}

impl CompilerDriver {
    pub fn new(config: DriverConfig) -> Self {
        Self {
            config,
            stats: CompilerStats::default(),
        }
    }

    /// Compile a set of NativeModules, optionally executing Link-Time Optimization (LTO),
    /// and generate a validated ADOB object bundle.
    pub fn compile_and_emit_adob(
        &mut self,
        mut modules: Vec<NativeModule>,
    ) -> Result<Vec<AdobObject>, CodegenError> {
        let start = Instant::now();

        // 1. Perform LTO when enabled. A single module still benefits:
        //    global dead-function elimination and inlining apply within it.
        if self.config.enable_lto && !modules.is_empty() {
            // LTO rewrites whole-program Machine IR. Verify its input in debug
            // builds (or when explicitly requested) so optimization never
            // becomes a way around the compiler's safety invariants.
            if cfg!(debug_assertions) || std::env::var_os("ADESH_VERIFY_IR").is_some() {
                for module in &modules {
                    for function in &module.functions {
                        MachineIRVerifier::verify(function)?;
                    }
                }
            }
            let mut lto_engine = LtoEngine::new(self.config.lto_config.clone());
            for module in &modules {
                lto_engine.add_module(module);
            }
            let lto_report = lto_engine.optimize_modules(&mut modules)?;
            self.stats.lto_dead_functions_removed += lto_report.dead_functions_removed;
            self.stats.inlined_calls += lto_report.inlined_calls;
            if cfg!(debug_assertions) || std::env::var_os("ADESH_VERIFY_IR").is_some() {
                for module in &modules {
                    for function in &module.functions {
                        MachineIRVerifier::verify(function)?;
                    }
                }
            }
        }

        // 2. Compile modules independently. Each worker owns its backend so
        // mutable target state never crosses threads. Rayon preserves the
        // order of an indexed `collect`, keeping deterministic object order.
        let target = self.config.target_spec.descriptor.clone();
        let opt_level = self.config.opt_level;
        let fast_compile = self.config.fast_compile;
        let pgo = self.config.pgo.clone();
        let compiled: Vec<(AdobObject, usize)> = modules
            .par_iter()
            .map(|module| -> Result<(AdobObject, usize), CodegenError> {
                let mut backend = crate::targets::create_backend(target.clone())?;
                backend.set_opt_level(opt_level);
                backend.set_fast_compile(fast_compile);
                if let Some((config, profile)) = &pgo {
                    backend.set_pgo(config.clone(), profile.clone())?;
                }
                let lowered = backend.lower_module(module)?;
                let instruction_count = lowered
                    .functions
                    .iter()
                    .flat_map(|function| function.blocks.iter())
                    .map(|block| block.instructions.len())
                    .sum();
                let object = backend.emit_object(&lowered)?;
                Ok((object, instruction_count))
            })
            .collect::<Result<Vec<_>, _>>()?;
        let objects: Vec<AdobObject> = compiled.iter().map(|(object, _)| object.clone()).collect();
        self.stats.functions_compiled += modules.iter().map(|m| m.functions.len()).sum::<usize>();
        self.stats.instructions_generated += compiled.iter().map(|(_, count)| count).sum::<usize>();
        self.stats.objects_emitted += objects.len();
        self.stats.object_bytes += objects
            .iter()
            .map(|object| {
                AdobWriter::write(object)
                    .map(|bytes| bytes.len())
                    .map_err(|error| {
                        CodegenError::new(
                            self.config.target_spec.descriptor.triple_string(),
                            format!("ADOB telemetry serialization failed: {error}"),
                        )
                    })
            })
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .sum::<usize>();

        let elapsed = start.elapsed();
        self.stats.compile_time_ms = elapsed.as_millis() as u64;
        self.stats.compile_time_us = elapsed.as_micros() as u64;
        Ok(objects)
    }

    /// Helper to compile a single module directly.
    pub fn compile_single_module(
        &mut self,
        module: &NativeModule,
    ) -> Result<AdobObject, CodegenError> {
        let objs = self.compile_and_emit_adob(vec![module.clone()])?;
        objs.into_iter().next().ok_or_else(|| {
            CodegenError::new(
                self.config.target_spec.descriptor.triple_string(),
                "No object generated for single module",
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use adesh_object::TargetDescriptor;

    #[test]
    fn empty_compile_records_telemetry_without_emitting_objects() {
        let target = TargetSpec::for_descriptor(TargetDescriptor::host());
        let mut driver = CompilerDriver::new(DriverConfig::new(target));
        let objects = driver
            .compile_and_emit_adob(Vec::new())
            .expect("empty compilation should succeed");

        assert!(objects.is_empty());
        assert_eq!(driver.stats.objects_emitted, 0);
        assert_eq!(driver.stats.object_bytes, 0);
        assert!(driver.stats.compile_time_us > 0 || driver.stats.compile_time_ms == 0);
    }

    #[test]
    fn fast_compile_disables_lto_and_expensive_passes() {
        let target = TargetSpec::for_descriptor(TargetDescriptor::host());
        let config = DriverConfig::new(target).with_fast_compile(true);
        assert!(!config.enable_lto);
        assert!(
            !config
                .pipeline_config()
                .is_enabled(crate::opt::OptimizationPassKind::AutoVectorization)
        );
        assert!(
            config
                .pipeline_config()
                .is_enabled(crate::opt::OptimizationPassKind::ConstantFolding)
        );
    }

    #[test]
    fn lto_defaults_to_thin_and_full_is_explicit() {
        let target = TargetSpec::for_descriptor(TargetDescriptor::host());
        let thin = DriverConfig::new(target.clone()).with_lto(true);
        assert_eq!(thin.lto_config.mode, LtoMode::Thin);

        let full = DriverConfig::new(target).with_lto_mode(LtoMode::Full);
        assert!(full.enable_lto);
        assert_eq!(full.lto_config.mode, LtoMode::Full);
    }
}
