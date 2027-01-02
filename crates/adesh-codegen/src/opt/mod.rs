//! Binary & Machine IR Optimization Pipeline for Adesh.

mod accumulators;
pub mod alias_analysis;
pub mod analysis;
pub mod array_headers;
pub mod array_opt;
pub mod branch_opt;
pub mod cmov;
pub mod coalescing;
pub mod conditions;
pub mod constant_folding;
pub mod copy_prop;
pub mod cse;
pub mod dce;
pub mod dead_values;
pub mod dominance;
mod fixed_registers;
pub mod float_words;
mod fold_loads;
pub mod frame_opt;
pub mod gvn;
pub mod immediates;
pub mod induction;
pub mod inline;
mod known_flags;
pub mod licm;
pub mod loop_analysis;
pub mod loop_opt;
pub mod loop_versions;
pub mod lto;
pub mod memory_effects;
pub mod opt_level;
mod pack_loops;
mod pack_sums;
pub mod pass;
pub mod peephole;
pub mod pgo;
pub mod ranges;
pub mod save_sinking;
pub mod sccp;
pub mod scheduler;
pub mod scheduler_v2;
pub mod slot_promotion;
mod split_entry;
mod split_sums;
pub mod strength_reduction;
pub mod switch_lowering;
pub mod tail_call;
pub mod vector_dispatch;
pub mod vector_prep;
pub mod vectorization;
pub mod verifier;

pub use alias_analysis::{
    AliasAnalysis, AliasResult, DeadStoreEliminationPass, LoadStoreForwardingPass,
};
pub use analysis::{
    AlignmentFact, AnalysisCacheStats, AnalysisContext, AnalysisKind, AnalysisMemoryStats,
    AnalysisRejectionReason, DependencyKind, FunctionRevision, IrMutation, LoopDependency,
    LoopFacts, MemoryAccess, MemoryAccessKind, MemoryOrdering, MemoryRegion, OverflowSemantics,
    ReductionFact, ReductionOperation, SharedLoopFacts, VectorLegality, classify_memory_alias,
    collect_memory_accesses,
};
pub use array_opt::ArrayOptimizer;
pub use branch_opt::BranchOptimizationPass;
pub use cmov::ConditionalMovePass;
pub use coalescing::MoveCoalescingPass;
pub use constant_folding::ConstantFoldingPass;
pub use copy_prop::CopyPropagationPass;
pub use cse::LocalCSEPass;
pub use dce::DeadCodeElimination;
pub use dominance::DominatorTree;
pub use frame_opt::StackFrameOptimizationPass;
pub use gvn::GVNPass;
pub use induction::InductionVariablePass;
pub use licm::LICMPass;
pub use loop_analysis::{LoopInfo, NaturalLoop};
pub use loop_opt::{LoopOptConfig, LoopOptReport, LoopOptimizer};
pub use lto::{FunctionSummary, LtoConfig, LtoEngine, LtoMode, LtoReport, ModuleSummary};
pub use memory_effects::MemoryEffect;
pub use opt_level::OptLevel;
pub use pass::{
    MachinePass, ModulePass, OptimizationReport, PassStats, VectorizationStats,
    last_vectorization_stats, record_last_vectorization_stats,
};
pub use peephole::PeepholeOptimizer;
pub use pgo::{
    BlockProfile, EdgeProfile, FunctionProfile, PgoConfig, PgoEngine, PgoInstrumentationPass,
    PgoMode, PgoOptimizationPass, ProfileData,
};
pub use sccp::SCCPPass;
pub use scheduler::BasicBlockScheduler;
pub use scheduler_v2::{MachineSchedulerV2, SchedulerV2Config};
pub use slot_promotion::SlotPromotionPass;
pub use strength_reduction::StrengthReductionPass;
pub use switch_lowering::{SwitchCase, SwitchLowering, SwitchStrategy};
pub use tail_call::TailCallOptimizationPass;
pub use vector_dispatch::{SimdArchitecture, SimdDispatcher, VectorReduction, VectorReductionKind};
pub use vector_prep::{
    CostModelInputs, CpuFeatures, ExecutionStrategy, VectorCostModel, VectorElementType, VectorType,
};
pub use vectorization::{AutoVectorizePass, analyze_loop_vectorizability_with_facts};
pub use verifier::MachineIRVerifier;

pub use switch_lowering as jump_table;

use crate::error::CodegenError;
use crate::machine_ir::{MachineFunction, NativeModule, PhysicalRegister};
use std::collections::BTreeSet;
use std::time::Instant;

/// Individual passes that can be enabled or disabled in the shared native
/// pipeline.  NJIT and AOT use the same pipeline, so this configuration is the
/// single place where pass policy is defined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OptimizationPassKind {
    ConstantFolding,
    Sccp,
    CopyPropagation,
    LoadStoreForwarding,
    DeadStoreElimination,
    LocalCse,
    Gvn,
    StrengthReduction,
    Licm,
    InductionVariables,
    BranchOptimization,
    ConditionalMove,
    TailCall,
    ArrayOptimization,
    DeadCodeElimination,
    MoveCoalescing,
    AutoVectorization,
    SlotPromotion,
    ImmediateOperands,
    Ranges,
    LoopVersions,
    LoopRotation,
    SplitSums,
    PackLoops,
    KnownFlags,
}

/// Policy for the shared Machine IR optimization pipeline.
#[derive(Debug, Clone)]
pub struct OptimizationPipelineConfig {
    enabled_passes: BTreeSet<OptimizationPassKind>,
    pub verify_ir: bool,
    pub vector_features: CpuFeatures,
    /// Native register width of the target. `None` when unknown: passes then
    /// apply only rewrites that are valid for every width.
    pub word_bytes: Option<u8>,
    /// The register that addresses the frame. `None` when unknown: variables
    /// then stay in their stack slots.
    pub frame_pointer: Option<PhysicalRegister>,
}

impl Default for OptimizationPipelineConfig {
    fn default() -> Self {
        Self {
            enabled_passes: BTreeSet::from([
                OptimizationPassKind::ConstantFolding,
                OptimizationPassKind::Sccp,
                OptimizationPassKind::CopyPropagation,
                OptimizationPassKind::LoadStoreForwarding,
                OptimizationPassKind::DeadStoreElimination,
                OptimizationPassKind::LocalCse,
                OptimizationPassKind::Gvn,
                OptimizationPassKind::StrengthReduction,
                OptimizationPassKind::Licm,
                OptimizationPassKind::InductionVariables,
                OptimizationPassKind::BranchOptimization,
                OptimizationPassKind::ConditionalMove,
                OptimizationPassKind::TailCall,
                OptimizationPassKind::ArrayOptimization,
                OptimizationPassKind::DeadCodeElimination,
                OptimizationPassKind::MoveCoalescing,
                OptimizationPassKind::AutoVectorization,
                OptimizationPassKind::SlotPromotion,
                OptimizationPassKind::ImmediateOperands,
                OptimizationPassKind::Ranges,
                OptimizationPassKind::LoopVersions,
                OptimizationPassKind::LoopRotation,
                OptimizationPassKind::SplitSums,
                OptimizationPassKind::PackLoops,
                OptimizationPassKind::KnownFlags,
            ]),
            verify_ir: cfg!(debug_assertions),
            // Of no CPU in particular: programs run on other machines too.
            vector_features: CpuFeatures::default(),
            word_bytes: None,
            frame_pointer: None,
        }
    }
}

impl OptimizationPipelineConfig {
    pub fn for_target(target: &crate::target_spec::TargetSpec) -> Self {
        Self {
            vector_features: target.cpu_features(),
            word_bytes: (target.pointer_width_bits == 64).then_some(8),
            frame_pointer: matches!(target.architecture, adesh_object::Architecture::X86_64)
                .then_some(PhysicalRegister::gpr(5)),
            ..Self::default()
        }
    }

    /// Fast iterative-build policy. Safety verification remains enabled in
    /// debug builds, while expensive global, loop, and vector analyses are
    /// omitted.
    pub fn for_fast_compile(target: &crate::target_spec::TargetSpec) -> Self {
        let mut config = Self::for_target(target);
        for pass in [
            OptimizationPassKind::Sccp,
            OptimizationPassKind::LoadStoreForwarding,
            OptimizationPassKind::DeadStoreElimination,
            OptimizationPassKind::LocalCse,
            OptimizationPassKind::Gvn,
            OptimizationPassKind::Licm,
            OptimizationPassKind::InductionVariables,
            OptimizationPassKind::ConditionalMove,
            OptimizationPassKind::ArrayOptimization,
            OptimizationPassKind::AutoVectorization,
            OptimizationPassKind::SlotPromotion,
            OptimizationPassKind::Ranges,
            OptimizationPassKind::LoopVersions,
            OptimizationPassKind::LoopRotation,
            OptimizationPassKind::SplitSums,
            OptimizationPassKind::PackLoops,
            OptimizationPassKind::KnownFlags,
        ] {
            config.disable(pass);
        }
        config
    }

    pub fn is_enabled(&self, pass: OptimizationPassKind) -> bool {
        self.enabled_passes.contains(&pass)
    }

    pub fn enable(&mut self, pass: OptimizationPassKind) {
        self.enabled_passes.insert(pass);
    }

    pub fn disable(&mut self, pass: OptimizationPassKind) {
        self.enabled_passes.remove(&pass);
    }

    pub fn enabled_passes(&self) -> impl Iterator<Item = OptimizationPassKind> + '_ {
        self.enabled_passes.iter().copied()
    }
}

/// Whether the next pass may run. `ADESH_OPT_BISECT_LIMIT=N` stops optimizing
/// after N pass runs and lists each run on stderr, to find the one that breaks
/// a program.
fn bisect_allows(pass: &str, func: &MachineFunction) -> bool {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static LIMIT: OnceLock<Option<usize>> = OnceLock::new();
    static RUNS: AtomicUsize = AtomicUsize::new(0);
    let limit = LIMIT.get_or_init(|| std::env::var("ADESH_OPT_BISECT_LIMIT").ok()?.parse().ok());
    let Some(limit) = *limit else {
        return true;
    };
    let run = RUNS.fetch_add(1, Ordering::Relaxed) + 1;
    let state = if run <= limit { "run" } else { "skip" };
    eprintln!("bisect: {state} {run} {pass} on {}", func.name);
    run <= limit
}

/// Drop jumps to the block that follows anyway.
pub(crate) fn remove_jumps_to_next_block(func: &mut MachineFunction) -> usize {
    let mut removed = 0;
    for i in 1..func.blocks.len() {
        let (before, after) = func.blocks.split_at_mut(i);
        let instructions = &mut before[i - 1].instructions;
        if matches!(instructions.last(), Some(crate::machine_ir::MachineInstruction::Branch { target }) if *target == after[0].label)
        {
            instructions.pop();
            removed += 1;
        }
    }
    removed
}

/// Names the pass that broke the function.
fn verify_after(pass: &str, func: &MachineFunction) -> Result<(), CodegenError> {
    MachineIRVerifier::verify(func).map_err(|mut error| {
        error.reason = format!("after pass {pass}: {}", error.reason);
        error
    })
}

fn run_tracked_pass<P: MachinePass>(
    pass: &mut P,
    func: &mut MachineFunction,
    report: &mut OptimizationReport,
    verify: bool,
) -> Result<bool, CodegenError> {
    let before = func
        .blocks
        .iter()
        .map(|block| block.instructions.len())
        .sum();
    let start = Instant::now();
    let changed = pass.run_on_function(func)?;
    if verify && changed {
        verify_after(pass.name(), func)?;
    }
    let after = func
        .blocks
        .iter()
        .map(|block| block.instructions.len())
        .sum();
    report.record_pass(
        &func.name,
        PassStats {
            pass_name: pass.name().to_string(),
            instructions_before: before,
            instructions_after: after,
            changes_made: usize::from(changed),
            elapsed_micros: start.elapsed().as_micros() as u64,
        },
    );
    Ok(changed)
}

/// Complete Production Optimization Pipeline Manager.
pub struct OptimizationPipeline {
    pub opt_level: OptLevel,
    pub config: OptimizationPipelineConfig,
    pub analysis: AnalysisContext,
    pub report: OptimizationReport,
    pub const_folding: ConstantFoldingPass,
    pub sccp: SCCPPass,
    pub copy_prop: CopyPropagationPass,
    pub cse: LocalCSEPass,
    pub gvn: GVNPass,
    pub dse: DeadStoreEliminationPass,
    pub load_forwarding: LoadStoreForwardingPass,
    pub strength_red: StrengthReductionPass,
    pub licm: LICMPass,
    pub induction: InductionVariablePass,
    pub branch_opt: BranchOptimizationPass,
    pub coalescing: MoveCoalescingPass,
    pub tail_call: TailCallOptimizationPass,
    pub cmov: ConditionalMovePass,
    pub frame_opt: StackFrameOptimizationPass,
    pub peephole: PeepholeOptimizer,
    pub dce: DeadCodeElimination,
    pub array_opt: ArrayOptimizer,
    pub scheduler: BasicBlockScheduler,
    pub vectorize: AutoVectorizePass,
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;

    #[test]
    fn pipeline_configuration_can_disable_and_reenable_a_pass() {
        let mut pipeline = OptimizationPipeline::new(OptLevel::O2);
        assert!(
            pipeline
                .config
                .is_enabled(OptimizationPassKind::ConstantFolding)
        );

        pipeline.disable_pass(OptimizationPassKind::ConstantFolding);
        assert!(
            !pipeline
                .config
                .is_enabled(OptimizationPassKind::ConstantFolding)
        );

        pipeline.enable_pass(OptimizationPassKind::ConstantFolding);
        assert!(
            pipeline
                .config
                .is_enabled(OptimizationPassKind::ConstantFolding)
        );
    }

    #[test]
    fn host_feature_detection_is_consistent() {
        let features = CpuFeatures::detect_host();
        assert!(!features.has_avx2 || features.has_avx);
        assert!(!features.has_avx512 || features.has_avx2);
        assert!(features.has_any_simd() || !cfg!(any(target_arch = "x86", target_arch = "x86_64")));
    }

    #[test]
    fn pipeline_records_scalar_pass_timing_and_instruction_counts() {
        let mut pipeline = OptimizationPipeline::new(OptLevel::O2);
        let mut func = MachineFunction::new("pipeline_report");
        func.entry_block_mut()
            .push(crate::machine_ir::MachineInstruction::Return);
        pipeline
            .optimize_function_pre_alloc(&mut func)
            .expect("debug pipeline report runs");

        assert_eq!(pipeline.report.total_instructions_before, 1);
        assert_eq!(pipeline.report.total_instructions_after, 1);
        let passes = pipeline
            .report
            .function_reports
            .get("pipeline_report")
            .expect("tracked passes for function");
        assert!(!passes.is_empty());
        assert!(passes.iter().all(|pass| !pass.pass_name.is_empty()));
    }
}

impl OptimizationPipeline {
    pub fn new(opt_level: OptLevel) -> Self {
        let config = OptimizationPipelineConfig::default();
        // Preserve the complete policy through to the post-allocation
        // peephole pass. Previously O3/Os/Oz were silently collapsed to O2.
        let level_u8 = opt_level.peephole_level();
        Self {
            opt_level,
            config: config.clone(),
            analysis: AnalysisContext::new(),
            report: OptimizationReport::new(),
            const_folding: ConstantFoldingPass::new(),
            sccp: SCCPPass::new(),
            copy_prop: CopyPropagationPass::new(),
            cse: LocalCSEPass::new(),
            gvn: GVNPass::new(),
            dse: DeadStoreEliminationPass::new(),
            load_forwarding: LoadStoreForwardingPass::new(),
            strength_red: StrengthReductionPass::new(),
            licm: LICMPass::new(),
            induction: InductionVariablePass::new(),
            branch_opt: BranchOptimizationPass::new(),
            coalescing: MoveCoalescingPass::new(),
            tail_call: TailCallOptimizationPass::new(),
            cmov: ConditionalMovePass::new(),
            frame_opt: StackFrameOptimizationPass::new(),
            peephole: PeepholeOptimizer::new(level_u8),
            dce: DeadCodeElimination::new(),
            array_opt: ArrayOptimizer::new(),
            scheduler: BasicBlockScheduler::new(),
            vectorize: AutoVectorizePass::new(config.vector_features),
        }
    }

    /// Construct a pipeline with an explicit pass policy and target feature
    /// set.  This is used by both JIT and AOT callers when they need a target
    /// baseline instead of host feature detection.
    pub fn with_config(opt_level: OptLevel, config: OptimizationPipelineConfig) -> Self {
        let mut pipeline = Self::new(opt_level);
        pipeline.vectorize = AutoVectorizePass::new(config.vector_features);
        pipeline.sccp = SCCPPass::with_word_bytes(config.word_bytes);
        pipeline.strength_red = StrengthReductionPass::with_word_bytes(config.word_bytes);
        pipeline.config = config;
        pipeline
    }

    pub fn enable_pass(&mut self, pass: OptimizationPassKind) {
        self.config.enable(pass);
    }

    pub fn disable_pass(&mut self, pass: OptimizationPassKind) {
        self.config.disable(pass);
    }

    /// Run full pre-allocation optimization pipeline on a NativeModule.
    pub fn optimize_module_pre_alloc(
        &mut self,
        module: &mut NativeModule,
    ) -> Result<usize, CodegenError> {
        // Keep inlining policy proportional to the requested optimization level.
        // The limits are deliberately bounded: unbounded inlining makes compile
        // time and instruction-cache pressure worse.
        let budget = if self.opt_level.is_aggressive() && !self.opt_level.is_size_optimized() {
            self.opt_level.inline_instruction_budget()
        } else {
            0
        };
        let mut total_improvements = 0;
        let mut accumulated_vec = VectorizationStats::default();
        let frame_pointer = self.config.frame_pointer.filter(|_| budget != 0);
        if let Some(frame_pointer) = frame_pointer {
            let mut candidates = crate::fast_hash::HashMap::default();
            for index in inline::bottom_up_order(module) {
                let func = &mut module.functions[index];
                if bisect_allows("inline", func) {
                    total_improvements += inline::inline_calls(func, &candidates, frame_pointer);
                }
                total_improvements += self.optimize_function_pre_alloc(func)?;
                if !self.opt_level.is_size_optimized()
                    && bisect_allows("inline_recursion", func)
                    && inline::inline_recursion(func, frame_pointer) != 0
                {
                    total_improvements += 1 + self.optimize_function_pre_alloc(func)?;
                }
                accumulated_vec.merge(&self.report.vectorization);
                if let Some(candidate) = inline::Candidate::new(func, budget, frame_pointer) {
                    candidates.insert(func.name.clone(), candidate);
                }
                if bisect_allows("split_entry", func) && split_entry::split_entry(func) {
                    total_improvements += 1;
                    if self.should_verify() {
                        verify_after("SplitEntry", func)?;
                    }
                }
            }
        } else {
            if budget != 0 {
                LtoEngine::inline_small_functions(module, budget);
            }
            for func in &mut module.functions {
                total_improvements += self.optimize_function_pre_alloc(func)?;
                accumulated_vec.merge(&self.report.vectorization);
            }
        }
        self.report.vectorization = accumulated_vec;
        Ok(total_improvements)
    }

    /// Returns true when MachineIRVerifier should run around optimization passes.
    #[inline]
    fn should_verify(&self) -> bool {
        self.config.verify_ir || std::env::var_os("ADESH_JIT_VERIFY").is_some()
    }

    /// Run pre-allocation optimization passes on a function.
    pub fn optimize_function_pre_alloc(
        &mut self,
        func: &mut MachineFunction,
    ) -> Result<usize, CodegenError> {
        func.split_side_exits();
        self.report = OptimizationReport::new();
        self.report.total_instructions_before = func
            .blocks
            .iter()
            .map(|block| block.instructions.len())
            .sum();
        if self.should_verify() {
            MachineIRVerifier::verify(func)?;
        }
        if !self.opt_level.is_optimized() {
            return Ok(0);
        }

        let verify = self.should_verify();
        let mut total = 0;
        let max_passes = self.opt_level.max_pass_iterations();

        let mut global_copy_prop = copy_prop::GlobalCopyPropagationPass::default();
        // The other passes see far more in registers than in memory.
        if self.config.is_enabled(OptimizationPassKind::SlotPromotion)
            && bisect_allows("slot_promotion", func)
        {
            let mut promotion = SlotPromotionPass::new(self.config.frame_pointer);
            let private_slots = promotion.private_slots(func);
            global_copy_prop = copy_prop::GlobalCopyPropagationPass::new(private_slots.clone());
            total += usize::from(run_tracked_pass(
                &mut promotion,
                func,
                &mut self.report,
                verify,
            )?);
            if let Some(frame_pointer) = self.config.frame_pointer
                && self.opt_level.is_aggressive()
                && self
                    .config
                    .is_enabled(OptimizationPassKind::ArrayOptimization)
                && bisect_allows("array_headers", func)
            {
                let mut headers = array_headers::ArrayHeaderPass::new(frame_pointer, private_slots);
                total += usize::from(run_tracked_pass(
                    &mut headers,
                    func,
                    &mut self.report,
                    verify,
                )?);
            }
        }

        total += self.scalar_rounds(func, max_passes, &mut global_copy_prop)?;
        if self.config.frame_pointer.is_some() {
            if self.opt_level.is_aggressive() {
                total += self.optimize_loops(func, max_passes, &mut global_copy_prop)?;
            } else {
                total += self.shorten_loops(func)?;
            }
            if bisect_allows("fixed_registers", func) {
                total += usize::from(run_tracked_pass(
                    &mut fixed_registers::FixedRegisterPass,
                    func,
                    &mut self.report,
                    verify,
                )?);
            }
        }

        if self.should_verify() {
            MachineIRVerifier::verify(func)?;
        }
        self.report.total_instructions_after = func
            .blocks
            .iter()
            .map(|block| block.instructions.len())
            .sum();
        Ok(total)
    }

    /// The passes of [`Self::optimize_loops`] that pay for themselves when the
    /// code has to run soon, once each, for functions with loops.
    fn shorten_loops(&mut self, func: &mut MachineFunction) -> Result<usize, CodegenError> {
        let Some(frame_pointer) = self.config.frame_pointer else {
            return Ok(0);
        };
        let mut seen = crate::fast_hash::HashSet::default();
        let has_loop = func.blocks.iter().any(|block| {
            seen.insert(block.label.as_str());
            block.instructions.iter().any(|inst| match inst {
                crate::MachineInstruction::Branch { target }
                | crate::MachineInstruction::BranchCc { target, .. } => {
                    seen.contains(target.as_str())
                }
                _ => false,
            })
        });
        if !has_loop {
            return Ok(0);
        }
        let verify = self.should_verify();
        let mut total = 0;
        if self.config.is_enabled(OptimizationPassKind::Ranges) && bisect_allows("ranges", func) {
            total += usize::from(run_tracked_pass(
                &mut ranges::RangePass::new(frame_pointer),
                func,
                &mut self.report,
                verify,
            )?);
        }
        if self.config.is_enabled(OptimizationPassKind::LoopRotation)
            && bisect_allows("loop_rotation", func)
        {
            total += usize::from(run_tracked_pass(
                &mut loop_versions::LoopRotationPass,
                func,
                &mut self.report,
                verify,
            )?);
        }
        Ok(total)
    }

    /// Remove checks that cannot fail, and shorten the way around loops. The
    /// rules are those of x86-64, like the frame pointer.
    fn optimize_loops(
        &mut self,
        func: &mut MachineFunction,
        rounds: usize,
        global_copy_prop: &mut copy_prop::GlobalCopyPropagationPass,
    ) -> Result<usize, CodegenError> {
        let Some(frame_pointer) = self.config.frame_pointer else {
            return Ok(0);
        };
        let verify = self.should_verify();
        let mut total = 0;
        let mut ranges = ranges::RangePass::new(frame_pointer);
        let use_ranges = self.config.is_enabled(OptimizationPassKind::Ranges);
        if use_ranges && bisect_allows("ranges", func) {
            total += usize::from(run_tracked_pass(
                &mut ranges,
                func,
                &mut self.report,
                verify,
            )?);
        }
        if use_ranges
            && !self.opt_level.is_size_optimized()
            && self.config.is_enabled(OptimizationPassKind::LoopVersions)
            && bisect_allows("loop_versions", func)
        {
            let mut versions = loop_versions::LoopVersionPass::new(frame_pointer);
            total += usize::from(run_tracked_pass(
                &mut versions,
                func,
                &mut self.report,
                verify,
            )?);
        }
        if bisect_allows("join_blocks", func) && dead_values::join_blocks(func, &[]) {
            total += 1;
            if verify {
                verify_after("JoinBlocks", func)?;
            }
        }
        // Divisions whose dividend may be negative stay signed from here on.
        self.strength_red.expand_signed = true;
        let rest = self.scalar_rounds(func, rounds, global_copy_prop);
        self.strength_red.expand_signed = false;
        total += rest?;
        if use_ranges && bisect_allows("ranges", func) {
            total += usize::from(run_tracked_pass(
                &mut ranges,
                func,
                &mut self.report,
                verify,
            )?);
        }
        if self.config.is_enabled(OptimizationPassKind::LoopRotation)
            && bisect_allows("loop_rotation", func)
        {
            let rotated = run_tracked_pass(
                &mut loop_versions::LoopRotationPass,
                func,
                &mut self.report,
                verify,
            )?;
            total += usize::from(rotated);
            // The first test of a loop often has a known answer now.
            if rotated
                && self.config.is_enabled(OptimizationPassKind::Sccp)
                && bisect_allows("sccp", func)
            {
                total += usize::from(run_tracked_pass(
                    &mut self.sccp,
                    func,
                    &mut self.report,
                    verify,
                )?);
            }
        }
        if self.config.is_enabled(OptimizationPassKind::KnownFlags)
            && bisect_allows("known_flags", func)
        {
            total += usize::from(run_tracked_pass(
                &mut known_flags::KnownFlagsPass,
                func,
                &mut self.report,
                verify,
            )?);
        }
        if self
            .config
            .is_enabled(OptimizationPassKind::DeadCodeElimination)
            && bisect_allows("dce", func)
        {
            total += self.dce.run(func);
            total += usize::from(run_tracked_pass(
                &mut dead_values::DeadValuePass,
                func,
                &mut self.report,
                verify,
            )?);
        }
        if !self.opt_level.is_size_optimized()
            && self.config.is_enabled(OptimizationPassKind::SplitSums)
            && bisect_allows("split_sums", func)
        {
            total += usize::from(run_tracked_pass(
                &mut split_sums::SplitSumsPass,
                func,
                &mut self.report,
                verify,
            )?);
        }
        if !self.opt_level.is_size_optimized()
            && self.config.is_enabled(OptimizationPassKind::PackLoops)
            && bisect_allows("pack_loops", func)
        {
            total += usize::from(run_tracked_pass(
                &mut pack_loops::PackLoopsPass,
                func,
                &mut self.report,
                verify,
            )?);
        }
        if !self.opt_level.is_size_optimized()
            && self.config.is_enabled(OptimizationPassKind::PackLoops)
            && bisect_allows("pack_sums", func)
        {
            total += usize::from(run_tracked_pass(
                &mut pack_sums::PackSumsPass,
                func,
                &mut self.report,
                verify,
            )?);
        }
        Ok(total)
    }

    /// The passes on single instructions and values, until nothing changes.
    fn scalar_rounds(
        &mut self,
        func: &mut MachineFunction,
        rounds: usize,
        global_copy_prop: &mut copy_prop::GlobalCopyPropagationPass,
    ) -> Result<usize, CodegenError> {
        let verify = self.should_verify();
        let mut total = 0;
        for _ in 0..rounds {
            let mut pass_total = 0;

            // 1. Constant folding & propagation
            if self
                .config
                .is_enabled(OptimizationPassKind::ConstantFolding)
                && bisect_allows("const_folding", func)
                && run_tracked_pass(&mut self.const_folding, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            // Constants in the instructions that take them. Its rules are those
            // of x86-64, like the frame pointer.
            if self.config.frame_pointer.is_some()
                && self
                    .config
                    .is_enabled(OptimizationPassKind::ImmediateOperands)
                && bisect_allows("immediates", func)
                && run_tracked_pass(
                    &mut immediates::ImmediateOperandPass,
                    func,
                    &mut self.report,
                    verify,
                )?
            {
                pass_total += 1;
            }

            // 2. Sparse Conditional Constant Propagation (SCCP)
            if self.opt_level.is_aggressive()
                && self.config.is_enabled(OptimizationPassKind::Sccp)
                && bisect_allows("sccp", func)
                && run_tracked_pass(&mut self.sccp, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            // 3. Copy propagation
            if self
                .config
                .is_enabled(OptimizationPassKind::CopyPropagation)
                && bisect_allows("copy_prop", func)
                && run_tracked_pass(&mut self.copy_prop, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            if self.opt_level.is_aggressive()
                && self
                    .config
                    .is_enabled(OptimizationPassKind::CopyPropagation)
                && bisect_allows("global_copy_prop", func)
                && run_tracked_pass(global_copy_prop, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            // 4. Load-store forwarding
            if self.opt_level.is_aggressive()
                && self
                    .config
                    .is_enabled(OptimizationPassKind::LoadStoreForwarding)
                && bisect_allows("load_forwarding", func)
                && run_tracked_pass(&mut self.load_forwarding, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            // 5. Dead-store elimination
            if self.opt_level.is_aggressive()
                && self
                    .config
                    .is_enabled(OptimizationPassKind::DeadStoreElimination)
                && bisect_allows("dse", func)
                && run_tracked_pass(&mut self.dse, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            // 6. Local CSE & Global Value Numbering (GVN)
            if self.opt_level.is_aggressive()
                && self.config.is_enabled(OptimizationPassKind::LocalCse)
                && bisect_allows("cse", func)
                && run_tracked_pass(&mut self.cse, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }
            if self.opt_level.is_aggressive()
                && self.config.is_enabled(OptimizationPassKind::Gvn)
                && bisect_allows("gvn", func)
                && run_tracked_pass(&mut self.gvn, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            // 7. Strength reduction & algebraic identities
            if self
                .config
                .is_enabled(OptimizationPassKind::StrengthReduction)
                && bisect_allows("strength_red", func)
                && run_tracked_pass(&mut self.strength_red, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            // 8. Loop Invariant Code Motion (LICM)
            if self.opt_level.is_aggressive()
                && self.config.is_enabled(OptimizationPassKind::Licm)
                && bisect_allows("licm", func)
                && run_tracked_pass(&mut self.licm, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            // 9. Induction Variable Analysis & Loop Reduction
            if self.opt_level.is_aggressive()
                && self
                    .config
                    .is_enabled(OptimizationPassKind::InductionVariables)
                && bisect_allows("induction", func)
                && run_tracked_pass(&mut self.induction, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            // 10. Branch optimization & jump threading
            if self
                .config
                .is_enabled(OptimizationPassKind::BranchOptimization)
                && bisect_allows("branch_opt", func)
                && run_tracked_pass(&mut self.branch_opt, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            // The rules of these two are those of x86-64, like the frame pointer.
            if self.config.frame_pointer.is_some()
                && self
                    .config
                    .is_enabled(OptimizationPassKind::BranchOptimization)
                && bisect_allows("conditions", func)
                && run_tracked_pass(
                    &mut conditions::ConditionBranchPass,
                    func,
                    &mut self.report,
                    verify,
                )?
            {
                pass_total += 1;
            }
            if self.config.frame_pointer.is_some()
                && self.opt_level.is_aggressive()
                && self
                    .config
                    .is_enabled(OptimizationPassKind::CopyPropagation)
                && bisect_allows("float_words", func)
                && run_tracked_pass(
                    &mut float_words::FloatWordPass,
                    func,
                    &mut self.report,
                    verify,
                )?
            {
                pass_total += 1;
            }

            // 11. Conditional move optimization
            if self
                .config
                .is_enabled(OptimizationPassKind::ConditionalMove)
                && bisect_allows("cmov", func)
                && run_tracked_pass(&mut self.cmov, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            // 12. Tail call optimization
            if self.config.is_enabled(OptimizationPassKind::TailCall)
                && bisect_allows("tail_call", func)
                && run_tracked_pass(&mut self.tail_call, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            // 13. Array optimizations & bounds check elimination
            if self
                .config
                .is_enabled(OptimizationPassKind::ArrayOptimization)
                && bisect_allows("array_opt", func)
            {
                pass_total += self.array_opt.optimize_function(func);
            }

            // 14. Dead code elimination
            if self
                .config
                .is_enabled(OptimizationPassKind::DeadCodeElimination)
                && bisect_allows("dce", func)
            {
                pass_total += self.dce.run(func);
                pass_total += usize::from(run_tracked_pass(
                    &mut dead_values::DeadValuePass,
                    func,
                    &mut self.report,
                    verify,
                )?);
            }

            // 15. Move coalescing
            if self.opt_level.is_aggressive()
                && self.config.is_enabled(OptimizationPassKind::MoveCoalescing)
                && bisect_allows("coalescing", func)
                && run_tracked_pass(&mut self.coalescing, func, &mut self.report, verify)?
            {
                pass_total += 1;
            }

            // 16. Auto-vectorization (conservative, fail-closed for unproven loops).
            if self.opt_level.is_aggressive()
                && self
                    .config
                    .is_enabled(OptimizationPassKind::AutoVectorization)
                && bisect_allows("vectorize", func)
            {
                let facts = self.analysis.analyze_function(func);
                self.vectorize.set_shared_facts(facts);
                let vec_changed = self.vectorize.run_on_function(func)?;
                let cache_stats = self.analysis.stats();
                let mut vs = self.vectorize.take_stats();
                vs.cache_hits = cache_stats.hits;
                vs.cache_misses = cache_stats.misses;
                self.report.vectorization.merge(&vs);
                if vec_changed {
                    pass_total += 1;
                }
            }

            total += pass_total;
            if pass_total == 0 {
                break; // Converged
            }
        }
        Ok(total)
    }

    /// Make loads operands where x86-64 can. The last step before registers are
    /// allocated.
    pub fn fold_loads(&mut self, func: &mut MachineFunction) -> Result<(), CodegenError> {
        if self.opt_level.is_optimized()
            && bisect_allows("fold_loads", func)
            && fold_loads::fold_loads(func) != 0
            && self.should_verify()
        {
            verify_after("FoldLoads", func)?;
        }
        Ok(())
    }

    /// Delays the saves that the register allocator of x86-64 added below
    /// `locals_end`.
    pub fn sink_saves(&mut self, func: &mut MachineFunction, locals_end: i32) {
        if self.opt_level.is_optimized() && bisect_allows("save_sinking", func) {
            save_sinking::sink_saves(func, locals_end);
        }
    }

    /// Run post-allocation optimization passes on a function (peephole, frame minimization).
    pub fn optimize_function_post_alloc(
        &mut self,
        func: &mut MachineFunction,
    ) -> Result<usize, CodegenError> {
        if !self.opt_level.is_optimized() {
            if self.should_verify() {
                MachineIRVerifier::verify_allocated(func)?;
            }
            return Ok(0);
        }

        let mut total = 0;
        if bisect_allows("redundant_moves", func) {
            total += MoveCoalescingPass::eliminate_redundant_allocated_moves(func);
        }
        if bisect_allows("peephole", func) {
            total += self.peephole.optimize_function(func);
        }
        if bisect_allows("frame_opt", func) && self.frame_opt.run_on_function(func)? {
            total += 1;
        }
        // Scheduling is primarily a throughput optimization and can introduce
        // padding/alignment pressure. Size-oriented modes stop after compact
        // peephole/frame cleanup.
        if self.opt_level.is_aggressive()
            && !self.opt_level.is_size_optimized()
            && bisect_allows("scheduler", func)
        {
            total += self.scheduler.schedule_function(func)?;
        }

        total += remove_jumps_to_next_block(func);

        if self.should_verify() {
            MachineIRVerifier::verify_allocated(func)?;
        }
        Ok(total)
    }
}
