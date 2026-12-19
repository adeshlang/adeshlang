//! Machine Optimization Pass Abstractions and Pass Manager.

use crate::error::CodegenError;
use crate::machine_ir::{MachineFunction, NativeModule};
use std::collections::HashMap;

/// Result of running an optimization pass.
#[derive(Debug, Clone, Default)]
pub struct PassStats {
    pub pass_name: String,
    pub instructions_before: usize,
    pub instructions_after: usize,
    pub changes_made: usize,
    pub elapsed_micros: u64,
}

/// Abstract machine-level optimization pass operating on a MachineFunction.
pub trait MachinePass: Send + Sync {
    /// Name of the optimization pass for diagnostics and logging.
    fn name(&self) -> &'static str;

    /// Run the optimization on a single MachineFunction.
    /// Returns Ok(true) if changes were made, Ok(false) if no changes, or Err on invalid state.
    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError>;
}

/// Abstract module-level optimization pass operating on a NativeModule.
pub trait ModulePass: Send + Sync {
    /// Name of the optimization pass.
    fn name(&self) -> &'static str;

    /// Run the optimization on the entire NativeModule.
    fn run_on_module(&mut self, module: &mut NativeModule) -> Result<bool, CodegenError>;
}

/// Observability counters for SIMD loop analysis and transformation.
#[derive(Debug, Clone, Default)]
pub struct VectorizationStats {
    pub loops_considered: usize,
    pub loops_transformed: usize,
    pub loops_rejected: usize,
    pub rejection_reasons: HashMap<String, usize>,
    pub selected_vector_types: Vec<String>,
    pub scalar_remainder_count: usize,
    pub vector_instructions_emitted: usize,
    pub vector_register_spills: usize,
    pub vector_allocation_failures: usize,
    pub transform_micros: u64,
    pub cache_hits: usize,
    pub cache_misses: usize,
}

impl VectorizationStats {
    pub fn record_rejection(&mut self, reason: &str) {
        self.loops_rejected += 1;
        *self
            .rejection_reasons
            .entry(reason.to_string())
            .or_insert(0) += 1;
    }

    pub fn merge(&mut self, other: &VectorizationStats) {
        self.loops_considered += other.loops_considered;
        self.loops_transformed += other.loops_transformed;
        self.loops_rejected += other.loops_rejected;
        for (k, &v) in &other.rejection_reasons {
            *self.rejection_reasons.entry(k.clone()).or_insert(0) += v;
        }
        self.selected_vector_types
            .extend(other.selected_vector_types.iter().cloned());
        self.scalar_remainder_count += other.scalar_remainder_count;
        self.vector_instructions_emitted += other.vector_instructions_emitted;
        self.vector_register_spills += other.vector_register_spills;
        self.vector_allocation_failures += other.vector_allocation_failures;
        self.transform_micros += other.transform_micros;
        self.cache_hits += other.cache_hits;
        self.cache_misses += other.cache_misses;
    }

    pub fn summary_line(&self) -> String {
        let mut line = format!(
            "simd: considered={} transformed={} rejected={} vec_insts={} remainders={} vec_spills={} alloc_fail={} time={}us cache_hits={} cache_misses={}",
            self.loops_considered,
            self.loops_transformed,
            self.loops_rejected,
            self.vector_instructions_emitted,
            self.scalar_remainder_count,
            self.vector_register_spills,
            self.vector_allocation_failures,
            self.transform_micros,
            self.cache_hits,
            self.cache_misses,
        );
        if !self.selected_vector_types.is_empty() {
            line.push_str(" widths=[");
            line.push_str(&self.selected_vector_types.join(","));
            line.push(']');
        }
        if !self.rejection_reasons.is_empty() {
            let mut reasons: Vec<_> = self.rejection_reasons.iter().collect();
            reasons.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
            let formatted: Vec<String> = reasons.iter().map(|(k, v)| format!("{k}={v}")).collect();
            line.push_str(" reasons=[");
            line.push_str(&formatted.join(","));
            line.push(']');
        }
        line
    }
}

thread_local! {
    static LAST_VECTORIZATION_STATS: std::cell::RefCell<Option<VectorizationStats>> =
        const { std::cell::RefCell::new(None) };
}

/// Record the most recent pipeline [`VectorizationStats`] on the current thread
/// for NJIT/AOT profile reporting.
pub fn record_last_vectorization_stats(stats: VectorizationStats) {
    LAST_VECTORIZATION_STATS.with(|slot| *slot.borrow_mut() = Some(stats));
}

/// Retrieve the most recent pipeline [`VectorizationStats`] recorded on this thread.
pub fn last_vectorization_stats() -> Option<VectorizationStats> {
    LAST_VECTORIZATION_STATS.with(|slot| slot.borrow().clone())
}

/// Comprehensive Optimization Statistics Report.
#[derive(Debug, Clone, Default)]
pub struct OptimizationReport {
    pub function_reports: HashMap<String, Vec<PassStats>>,
    pub total_instructions_before: usize,
    pub total_instructions_after: usize,
    pub total_moves_eliminated: usize,
    pub total_spills_reduced: usize,
    pub vectorization: VectorizationStats,
}

impl OptimizationReport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_pass(&mut self, func_name: &str, stats: PassStats) {
        self.function_reports
            .entry(func_name.to_string())
            .or_default()
            .push(stats);
    }
}
