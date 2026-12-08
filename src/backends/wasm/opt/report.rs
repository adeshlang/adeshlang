//! Human-readable WASM optimization report.

use super::level::WasmOptLevel;
use super::peephole::PeepholeStats;

#[derive(Clone, Debug, Default)]
pub struct WasmOptReport {
    pub level: String,
    pub constant_folding: bool,
    pub strength_reduction: bool,
    pub algebraic_simplification: bool,
    pub dead_code_elimination: bool,
    pub local_tee_folding: bool,
    pub aggressive: bool,
    pub const_folds: u32,
    pub strength_reductions: u32,
    pub tee_folds: u32,
    pub redundant_local_removed: u32,
    pub bytes_before: usize,
    pub bytes_after: usize,
    pub simd_loops_vectorized: u32,
    pub bulk_memory_lowerings: u32,
    pub tail_calls: u32,
    pub inlines: u32,
    pub remarks: Vec<String>,
}

impl WasmOptReport {
    pub fn new(level: WasmOptLevel) -> Self {
        Self {
            level: level.as_str().to_string(),
            ..Default::default()
        }
    }

    pub fn accumulate_peephole(&mut self, stats: &PeepholeStats) {
        self.const_folds += stats.const_folds;
        self.strength_reductions += stats.strength_reductions;
        self.tee_folds += stats.tee_folds;
        self.redundant_local_removed += stats.redundant_locals;
        if stats.const_folds > 0 {
            self.constant_folding = true;
        }
        if stats.strength_reductions > 0 {
            self.strength_reduction = true;
        }
        if stats.tee_folds > 0 || stats.redundant_locals > 0 {
            self.local_tee_folding = true;
        }
    }

    pub fn record_sizes(&mut self, before: usize, after: usize) {
        self.bytes_before = before;
        self.bytes_after = after;
    }

    pub fn render(&self, target: &str) -> String {
        let mut out = String::new();
        out.push_str("AdeshLang WASM Optimization Report\n\n");
        out.push_str(&format!("Target: {}\n", target));
        out.push_str(&format!("Optimization: {}\n\n", self.level));
        out.push_str(&format!(
            "Constant folding:             {}\n",
            applied(self.constant_folding)
        ));
        out.push_str(&format!(
            "Dead code elimination:        {}\n",
            applied(self.dead_code_elimination)
        ));
        out.push_str(&format!(
            "Strength reduction:           {}\n",
            applied(self.strength_reduction)
        ));
        out.push_str(&format!(
            "Algebraic simplification:     {}\n",
            applied(self.algebraic_simplification)
        ));
        out.push_str(&format!(
            "Local tee / get-set folding:  {}\n",
            applied(self.local_tee_folding)
        ));
        out.push_str(&format!(
            "SIMD vectorization:           {} loops\n",
            self.simd_loops_vectorized
        ));
        out.push_str(&format!(
            "Bulk memory lowering:         {}\n",
            applied(self.bulk_memory_lowerings > 0)
        ));
        out.push_str(&format!(
            "Tail-call optimization:       {} calls\n",
            self.tail_calls
        ));
        out.push_str(&format!(
            "Function inlining:            {} functions\n",
            self.inlines
        ));
        out.push('\n');
        if self.bytes_before > 0 {
            out.push_str("Binary size:\n");
            out.push_str(&format!("Before: {}\n", self.bytes_before));
            out.push_str(&format!("After:  {}\n", self.bytes_after));
            out.push('\n');
        }
        out.push_str(&format!(
            "Peephole stats: folds={} strength={} tee={} redundant_locals={}\n",
            self.const_folds,
            self.strength_reductions,
            self.tee_folds,
            self.redundant_local_removed
        ));
        if !self.remarks.is_empty() {
            out.push_str("\nWarnings:\n");
            for r in &self.remarks {
                out.push_str(&format!("- {}\n", r));
            }
        }
        out
    }
}

fn applied(flag: bool) -> &'static str {
    if flag { "Applied" } else { "Not applied" }
}
