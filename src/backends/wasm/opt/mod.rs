//! WASM instruction-level optimization pipeline (Phase 24).
//!
//! Operates on AdeshLang-emitted core WASM function bodies. This is intentionally
//! separate from Cranelift: AdeshLang owns instruction selection; these passes
//! only rewrite already-selected opcodes.

mod dce_inline;
mod encoder_helpers;
mod level;
mod peephole;
mod report;

pub use dce_inline::{ModuleOptStats, optimize_module_funcs};
pub use level::WasmOptLevel;
pub use peephole::{PeepholeStats, optimize_function_body};
pub use report::WasmOptReport;

use level::WasmOptLevel as Level;

/// Pass pipeline configuration for one compilation.
#[derive(Clone, Debug)]
pub struct WasmOptPipeline {
    pub level: Level,
    pub report: WasmOptReport,
}

impl WasmOptPipeline {
    pub fn new(level: Level) -> Self {
        Self {
            level,
            report: WasmOptReport::new(level),
        }
    }

    pub fn from_u8(level: u8) -> Self {
        Self::new(Level::from_u8(level))
    }

    /// Optimize one function body (opcodes without trailing `end`).
    pub fn optimize_body(&mut self, body: &mut Vec<u8>) -> PeepholeStats {
        if self.level == Level::O0 {
            return PeepholeStats::default();
        }
        let stats = optimize_function_body(body, self.level);
        self.report.accumulate_peephole(&stats);
        stats
    }

    /// Optimize every `(i32_locals, i64_locals, f64_locals, body)` entry.
    pub fn optimize_code_section(&mut self, funcs: &mut [(u32, u32, u32, Vec<u8>)]) {
        for entry in funcs.iter_mut() {
            self.optimize_body(&mut entry.3);
        }
        if matches!(self.level, Level::Os | Level::Oz | Level::O2 | Level::O3) {
            self.report.dead_code_elimination = true;
            self.report.local_tee_folding = true;
        }
        if matches!(self.level, Level::O2 | Level::O3 | Level::Os | Level::Oz) {
            self.report.constant_folding = true;
            self.report.strength_reduction = true;
            self.report.algebraic_simplification = true;
        }
        if matches!(self.level, Level::O3) {
            self.report.aggressive = true;
        }
    }

    /// Module-level DCE + tiny leaf inlining. Mutates `funcs` in place (may shrink).
    pub fn optimize_module(
        &mut self,
        funcs: &mut Vec<(u32, u32, u32, Vec<u8>)>,
        func_index_base: u32,
        export_indices: &[u32],
    ) -> ModuleOptStats {
        let stats =
            dce_inline::optimize_module_funcs(funcs, func_index_base, export_indices, self.level);
        if stats.dead_funcs_removed > 0 {
            self.report.dead_code_elimination = true;
        }
        self.report.inlines += stats.inlines;
        stats
    }
}
