//! Shared, conservative legality facts for Machine IR optimization.
//!
//! This module is deliberately analysis-only. It reuses the existing CFG,
//! dominator, loop, and induction analyses and adds a cache-safe place for
//! memory accesses, alias facts, loop dependencies, reductions, and typed
//! rejection reasons. No transformation is enabled by these facts.

use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, VirtualRegister,
};
use crate::opt::alias_analysis::{AliasAnalysis, AliasResult};
use crate::opt::dominance::DominatorTree;
use crate::opt::induction::analyze_induction_variables;
use crate::opt::loop_analysis::LoopInfo;
use std::hash::{Hash, Hasher};
use std::mem::size_of;
use std::time::Instant;

/// Analysis families used by cache invalidation and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AnalysisKind {
    Cfg,
    MemoryAccess,
    Alias,
    LoopDependence,
    SharedLoopFacts,
}

impl AnalysisKind {
    pub fn invalidated_by(self, mutation: IrMutation) -> bool {
        mutation.invalidates(self)
    }
}

/// IR mutations that invalidate one or more analysis families.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IrMutation {
    Instructions,
    ControlFlow,
    MemoryEffects,
    RegisterMetadata,
}

impl IrMutation {
    pub fn invalidates(self, kind: AnalysisKind) -> bool {
        match self {
            Self::Instructions | Self::MemoryEffects => {
                matches!(
                    kind,
                    AnalysisKind::MemoryAccess
                        | AnalysisKind::Alias
                        | AnalysisKind::LoopDependence
                        | AnalysisKind::SharedLoopFacts
                )
            }
            Self::ControlFlow => matches!(
                kind,
                AnalysisKind::Cfg | AnalysisKind::LoopDependence | AnalysisKind::SharedLoopFacts
            ),
            Self::RegisterMetadata => matches!(kind, AnalysisKind::SharedLoopFacts),
        }
    }
}

/// Content-based revision. Machine IR is currently publicly mutable, so the
/// revision is computed from the current function instead of relying on every
/// pass to remember to increment a counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FunctionRevision {
    pub fingerprint: u64,
    pub blocks: usize,
    pub instructions: usize,
}

impl FunctionRevision {
    pub fn compute(func: &MachineFunction) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        func.name.hash(&mut hasher);
        format!("{:?}", func.blocks).hash(&mut hasher);
        func.vreg_count.hash(&mut hasher);
        format!("{:?}", func.vreg_classes).hash(&mut hasher);
        format!("{:?}", func.vreg_widths).hash(&mut hasher);
        format!("{:?}", func.vreg_vector_types).hash(&mut hasher);
        func.noalias_vregs.hash(&mut hasher);
        let instructions = func
            .blocks
            .iter()
            .map(|block| block.instructions.len())
            .sum();
        Self {
            fingerprint: hasher.finish(),
            blocks: func.blocks.len(),
            instructions,
        }
    }
}

/// Cache and timing counters exposed in optimization reports.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnalysisCacheStats {
    pub hits: usize,
    pub misses: usize,
    pub invalidations: usize,
    pub elapsed_micros: u64,
}

/// Structural memory accounting for cached analysis facts.
///
/// This is a deterministic lower-bound estimate: it includes the Rust struct
/// and collection backing storage, but excludes allocator bookkeeping and
/// nested string payloads. It is intended for comparing cache growth between
/// workloads, not for claiming process RSS.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AnalysisMemoryStats {
    pub cached_functions: usize,
    pub memory_accesses: usize,
    pub loops: usize,
    pub alias_facts: usize,
    pub dependencies: usize,
    pub reductions: usize,
    pub estimated_bytes: usize,
}

/// A conservative memory provenance region.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum MemoryRegion {
    StackSlot(i32),
    Symbol(String),
    BaseRegister(MachineRegister),
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryAccessKind {
    Read,
    Write,
    ReadWrite,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MemoryOrdering {
    NonAtomic,
    Volatile,
    Atomic,
    Unknown,
}

/// One lowered memory operation with its conservative provenance facts.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryAccess {
    pub block_id: u32,
    pub instruction_index: usize,
    pub kind: MemoryAccessKind,
    pub region: MemoryRegion,
    pub base: Option<MachineOperand>,
    pub offset: Option<i64>,
    pub size: usize,
    pub alignment: Option<usize>,
    pub ordering: MemoryOrdering,
}

impl MemoryAccess {
    pub fn may_read(&self) -> bool {
        matches!(
            self.kind,
            MemoryAccessKind::Read | MemoryAccessKind::ReadWrite
        )
    }

    pub fn may_write(&self) -> bool {
        matches!(
            self.kind,
            MemoryAccessKind::Write | MemoryAccessKind::ReadWrite
        )
    }

    pub fn is_ordinary(&self) -> bool {
        matches!(self.ordering, MemoryOrdering::NonAtomic)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DependencyKind {
    Raw,
    War,
    Waw,
    Scalar,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopDependency {
    pub kind: DependencyKind,
    pub first_instruction: usize,
    pub second_instruction: usize,
    pub loop_carried: bool,
    pub alias: Option<AliasResult>,
    pub register: Option<VirtualRegister>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReductionOperation {
    Add,
    Mul,
    Xor,
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OverflowSemantics {
    Unknown,
    Wrapping,
    Checked,
    Saturating,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReductionFact {
    pub operation: ReductionOperation,
    pub accumulator: VirtualRegister,
    pub initial_value: Option<i64>,
    pub identity_value: Option<i64>,
    pub associative: bool,
    pub commutative: bool,
    pub overflow: OverflowSemantics,
    pub floating_point: bool,
    pub conditional: bool,
    pub legal_to_reassociate: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InductionFact {
    pub variable: VirtualRegister,
    pub step: i64,
    pub loop_header: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlignmentFact {
    pub region: MemoryRegion,
    pub alignment: Option<usize>,
    pub proven: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnalysisRejectionReason {
    UnknownAlias,
    LoopCarriedDependency,
    UnsupportedPointerArithmetic,
    VolatileMemory,
    AtomicMemory,
    UnsupportedArithmeticSemantics,
    UnknownTripCount,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VectorLegality {
    Pending,
    Rejected(Vec<AnalysisRejectionReason>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct LoopFacts {
    pub header_id: u32,
    pub block_ids: HashSet<u32>,
    pub induction_variables: Vec<InductionFact>,
    pub trip_count: Option<u64>,
    pub memory_accesses: Vec<MemoryAccess>,
    pub alias_facts: Vec<(usize, usize, AliasResult)>,
    pub dependencies: Vec<LoopDependency>,
    pub reductions: Vec<ReductionFact>,
    pub alignments: Vec<AlignmentFact>,
    pub vector_legality: VectorLegality,
    pub rejection_reasons: Vec<AnalysisRejectionReason>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SharedLoopFacts {
    pub revision: FunctionRevision,
    pub memory_accesses: Vec<MemoryAccess>,
    pub loops: Vec<LoopFacts>,
}

/// Cached shared analysis results. The cache is content-revision keyed, so a
/// mutating pass cannot accidentally reuse facts from an older IR snapshot.
#[derive(Debug, Default)]
pub struct AnalysisContext {
    cache: HashMap<String, (FunctionRevision, SharedLoopFacts)>,
    stats: AnalysisCacheStats,
}

impl AnalysisContext {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn analyze_function(&mut self, func: &MachineFunction) -> SharedLoopFacts {
        let start = Instant::now();
        let revision = FunctionRevision::compute(func);
        if let Some((cached_revision, facts)) = self.cache.get(&func.name)
            && *cached_revision == revision
        {
            self.stats.hits += 1;
            self.stats.elapsed_micros += start.elapsed().as_micros() as u64;
            return facts.clone();
        }

        if self.cache.remove(&func.name).is_some() {
            self.stats.invalidations += 1;
        }
        let facts = SharedLoopFacts::compute(func, revision);
        self.cache
            .insert(func.name.clone(), (revision, facts.clone()));
        self.stats.misses += 1;
        self.stats.elapsed_micros += start.elapsed().as_micros() as u64;
        facts
    }

    pub fn invalidate_function(&mut self, function_name: &str) {
        if self.cache.remove(function_name).is_some() {
            self.stats.invalidations += 1;
        }
    }

    pub fn invalidate_all(&mut self) {
        self.stats.invalidations += self.cache.len();
        self.cache.clear();
    }

    pub fn invalidate_by(&mut self, mutation: IrMutation) {
        if AnalysisKind::SharedLoopFacts.invalidated_by(mutation) {
            self.invalidate_all();
        }
    }

    pub fn stats(&self) -> AnalysisCacheStats {
        self.stats
    }

    pub fn cached_revision(&self, function_name: &str) -> Option<FunctionRevision> {
        self.cache.get(function_name).map(|(revision, _)| *revision)
    }

    pub fn memory_stats(&self) -> AnalysisMemoryStats {
        let mut total = AnalysisMemoryStats {
            cached_functions: self.cache.len(),
            ..AnalysisMemoryStats::default()
        };
        for (name, (_, facts)) in &self.cache {
            let stats = facts.memory_stats();
            total.memory_accesses += stats.memory_accesses;
            total.loops += stats.loops;
            total.alias_facts += stats.alias_facts;
            total.dependencies += stats.dependencies;
            total.reductions += stats.reductions;
            total.estimated_bytes += stats.estimated_bytes;
            total.estimated_bytes += size_of::<String>() + name.capacity();
        }
        total
    }
}

impl SharedLoopFacts {
    pub fn memory_stats(&self) -> AnalysisMemoryStats {
        let mut stats = AnalysisMemoryStats {
            cached_functions: 1,
            memory_accesses: self.memory_accesses.len(),
            loops: self.loops.len(),
            estimated_bytes: size_of::<Self>()
                + self.memory_accesses.capacity() * size_of::<MemoryAccess>()
                + self.loops.capacity() * size_of::<LoopFacts>(),
            ..AnalysisMemoryStats::default()
        };
        for facts in &self.loops {
            stats.alias_facts += facts.alias_facts.len();
            stats.dependencies += facts.dependencies.len();
            stats.reductions += facts.reductions.len();
            stats.estimated_bytes += facts.block_ids.capacity() * size_of::<u32>();
            stats.estimated_bytes +=
                facts.induction_variables.capacity() * size_of::<InductionFact>();
            stats.estimated_bytes += facts.memory_accesses.capacity() * size_of::<MemoryAccess>();
            stats.estimated_bytes +=
                facts.alias_facts.capacity() * size_of::<(usize, usize, AliasResult)>();
            stats.estimated_bytes += facts.dependencies.capacity() * size_of::<LoopDependency>();
            stats.estimated_bytes += facts.reductions.capacity() * size_of::<ReductionFact>();
            stats.estimated_bytes += facts.alignments.capacity() * size_of::<AlignmentFact>();
            stats.estimated_bytes +=
                facts.rejection_reasons.capacity() * size_of::<AnalysisRejectionReason>();
        }
        stats
    }

    fn compute(func: &MachineFunction, revision: FunctionRevision) -> Self {
        let memory_accesses = collect_memory_accesses(func);
        if func.blocks.is_empty() {
            return Self {
                revision,
                memory_accesses,
                loops: Vec::new(),
            };
        }

        let dom = DominatorTree::compute(func);
        let loop_info = LoopInfo::analyze(func, &dom);
        let induction_variables = analyze_induction_variables(func);
        let mut loops = Vec::with_capacity(loop_info.loops.len());

        for natural_loop in loop_info.loops.values() {
            let loop_accesses: Vec<MemoryAccess> = memory_accesses
                .iter()
                .filter(|access| natural_loop.block_ids.contains(&access.block_id))
                .cloned()
                .collect();
            let alias_facts = pairwise_alias_facts_in_func(func, &loop_accesses);
            let dependencies = loop_dependencies(func, natural_loop, &loop_accesses, &alias_facts);
            let reductions = recognize_reductions(func, natural_loop);
            let alignments = loop_accesses
                .iter()
                .map(|access| AlignmentFact {
                    region: access.region.clone(),
                    alignment: access.alignment,
                    proven: access.alignment.is_some(),
                })
                .collect();

            let mut rejection_reasons = Vec::new();
            for access in &loop_accesses {
                match access.ordering {
                    MemoryOrdering::Volatile => {
                        rejection_reasons.push(AnalysisRejectionReason::VolatileMemory)
                    }
                    MemoryOrdering::Atomic => {
                        rejection_reasons.push(AnalysisRejectionReason::AtomicMemory)
                    }
                    MemoryOrdering::Unknown => {
                        rejection_reasons.push(AnalysisRejectionReason::UnknownAlias)
                    }
                    _ => {}
                }
                if matches!(access.region, MemoryRegion::Unknown) && access.base.is_some() {
                    rejection_reasons.push(AnalysisRejectionReason::UnsupportedPointerArithmetic);
                }
            }
            for (_, _, alias) in &alias_facts {
                if matches!(alias, AliasResult::Unknown) {
                    rejection_reasons.push(AnalysisRejectionReason::UnknownAlias);
                }
            }
            if dependencies
                .iter()
                .any(|dependency| dependency.loop_carried)
            {
                rejection_reasons.push(AnalysisRejectionReason::LoopCarriedDependency);
            }
            if reductions
                .iter()
                .any(|reduction| !reduction.legal_to_reassociate)
            {
                rejection_reasons.push(AnalysisRejectionReason::UnsupportedArithmeticSemantics);
            }
            rejection_reasons.sort_by_key(|reason| format!("{reason:?}"));
            rejection_reasons.dedup();

            let vector_legality = if rejection_reasons.is_empty() {
                VectorLegality::Pending
            } else {
                VectorLegality::Rejected(rejection_reasons.clone())
            };

            loops.push(LoopFacts {
                header_id: natural_loop.header_id,
                block_ids: natural_loop.block_ids.clone(),
                induction_variables: induction_variables
                    .iter()
                    .filter(|variable| variable.loop_header == natural_loop.header_id)
                    .map(|variable| InductionFact {
                        variable: variable.primary_vreg,
                        step: variable.step,
                        loop_header: variable.loop_header,
                    })
                    .collect(),
                trip_count: None,
                memory_accesses: loop_accesses,
                alias_facts,
                dependencies,
                reductions,
                alignments,
                vector_legality,
                rejection_reasons,
            });
        }

        Self {
            revision,
            memory_accesses,
            loops,
        }
    }
}

fn memory_operand_facts(operand: &MachineOperand) -> (MemoryRegion, Option<i64>, Option<usize>) {
    match operand {
        MachineOperand::StackSlot(slot) => (
            MemoryRegion::StackSlot(*slot),
            Some(i64::from(*slot)),
            Some(8),
        ),
        MachineOperand::Symbol(symbol) => (MemoryRegion::Symbol(symbol.clone()), None, None),
        MachineOperand::Memory {
            base,
            offset,
            index,
        } => {
            let region = if index.is_some() {
                MemoryRegion::Unknown
            } else {
                MemoryRegion::BaseRegister(*base)
            };
            let alignment = if *offset % 16 == 0 { Some(16) } else { None };
            (region, Some(i64::from(*offset)), alignment)
        }
        _ => (MemoryRegion::Unknown, None, None),
    }
}

fn push_memory_access(
    output: &mut Vec<MemoryAccess>,
    block_id: u32,
    instruction_index: usize,
    kind: MemoryAccessKind,
    operand: &MachineOperand,
    size: usize,
    ordering: MemoryOrdering,
) {
    let (region, offset, alignment) = memory_operand_facts(operand);
    output.push(MemoryAccess {
        block_id,
        instruction_index,
        kind,
        region,
        base: Some(operand.clone()),
        offset,
        size,
        alignment,
        ordering,
    });
}

pub fn collect_memory_accesses(func: &MachineFunction) -> Vec<MemoryAccess> {
    let mut output = Vec::new();
    for block in &func.blocks {
        for (instruction_index, inst) in block.instructions.iter().enumerate() {
            match inst {
                MachineInstruction::Load { src, size, .. } => push_memory_access(
                    &mut output,
                    block.id,
                    instruction_index,
                    MemoryAccessKind::Read,
                    src,
                    usize::from(*size),
                    MemoryOrdering::NonAtomic,
                ),
                MachineInstruction::Store { dst, size, .. } => push_memory_access(
                    &mut output,
                    block.id,
                    instruction_index,
                    MemoryAccessKind::Write,
                    dst,
                    usize::from(*size),
                    MemoryOrdering::NonAtomic,
                ),
                MachineInstruction::VectorLoad { src, vec_type, .. } => push_memory_access(
                    &mut output,
                    block.id,
                    instruction_index,
                    MemoryAccessKind::Read,
                    src,
                    vec_type.total_bytes(),
                    MemoryOrdering::NonAtomic,
                ),
                MachineInstruction::VectorStore { dst, vec_type, .. } => push_memory_access(
                    &mut output,
                    block.id,
                    instruction_index,
                    MemoryAccessKind::Write,
                    dst,
                    vec_type.total_bytes(),
                    MemoryOrdering::NonAtomic,
                ),
                MachineInstruction::Move { dst, src } => {
                    let dst_mem = matches!(
                        dst,
                        MachineOperand::Memory { .. } | MachineOperand::StackSlot(_)
                    );
                    let src_mem = matches!(
                        src,
                        MachineOperand::Memory { .. } | MachineOperand::StackSlot(_)
                    );
                    match (dst_mem, src_mem) {
                        (true, true) => push_memory_access(
                            &mut output,
                            block.id,
                            instruction_index,
                            MemoryAccessKind::ReadWrite,
                            dst,
                            8,
                            MemoryOrdering::NonAtomic,
                        ),
                        (true, false) => push_memory_access(
                            &mut output,
                            block.id,
                            instruction_index,
                            MemoryAccessKind::Write,
                            dst,
                            8,
                            MemoryOrdering::NonAtomic,
                        ),
                        (false, true) => push_memory_access(
                            &mut output,
                            block.id,
                            instruction_index,
                            MemoryAccessKind::Read,
                            src,
                            8,
                            MemoryOrdering::NonAtomic,
                        ),
                        (false, false) => {}
                    }
                }
                MachineInstruction::AtomicLoad { src, size, .. } => push_memory_access(
                    &mut output,
                    block.id,
                    instruction_index,
                    MemoryAccessKind::Read,
                    src,
                    usize::from(*size),
                    MemoryOrdering::Atomic,
                ),
                MachineInstruction::AtomicStore { dst, size, .. } => push_memory_access(
                    &mut output,
                    block.id,
                    instruction_index,
                    MemoryAccessKind::Write,
                    dst,
                    usize::from(*size),
                    MemoryOrdering::Atomic,
                ),
                MachineInstruction::AtomicFetchAdd { dst, size, .. }
                | MachineInstruction::AtomicExchange { dst, size, .. } => push_memory_access(
                    &mut output,
                    block.id,
                    instruction_index,
                    MemoryAccessKind::ReadWrite,
                    dst,
                    usize::from(*size),
                    MemoryOrdering::Atomic,
                ),
                MachineInstruction::AtomicCompareExchange { dst, size, .. } => push_memory_access(
                    &mut output,
                    block.id,
                    instruction_index,
                    MemoryAccessKind::ReadWrite,
                    dst,
                    usize::from(*size),
                    MemoryOrdering::Atomic,
                ),
                MachineInstruction::Barrier => output.push(MemoryAccess {
                    block_id: block.id,
                    instruction_index,
                    kind: MemoryAccessKind::ReadWrite,
                    region: MemoryRegion::Unknown,
                    base: None,
                    offset: None,
                    size: 0,
                    alignment: None,
                    ordering: MemoryOrdering::Volatile,
                }),
                MachineInstruction::Call { .. } => output.push(MemoryAccess {
                    block_id: block.id,
                    instruction_index,
                    kind: MemoryAccessKind::ReadWrite,
                    region: MemoryRegion::Unknown,
                    base: None,
                    offset: None,
                    size: 0,
                    alignment: None,
                    ordering: MemoryOrdering::Unknown,
                }),
                _ => {}
            }
        }
    }
    output
}

fn ranges_overlap(a: &MemoryAccess, b: &MemoryAccess) -> Option<bool> {
    let (Some(a_offset), Some(b_offset)) = (a.offset, b.offset) else {
        return None;
    };
    let a_end = a_offset.checked_add(a.size as i64)?;
    let b_end = b_offset.checked_add(b.size as i64)?;
    Some(a_offset < b_end && b_offset < a_end)
}

pub fn classify_memory_alias(a: &MemoryAccess, b: &MemoryAccess) -> AliasResult {
    if matches!(a.region, MemoryRegion::Unknown) || matches!(b.region, MemoryRegion::Unknown) {
        return AliasResult::Unknown;
    }
    match (&a.region, &b.region) {
        (MemoryRegion::StackSlot(a_slot), MemoryRegion::StackSlot(b_slot)) => {
            if a_slot == b_slot {
                if a.offset == b.offset && a.size == b.size {
                    AliasResult::MustAlias
                } else {
                    AliasResult::MayAlias
                }
            } else if ranges_overlap(a, b) == Some(false) {
                AliasResult::NoAlias
            } else {
                AliasResult::MayAlias
            }
        }
        (MemoryRegion::Symbol(a_symbol), MemoryRegion::Symbol(b_symbol)) => {
            if a_symbol == b_symbol {
                AliasResult::MustAlias
            } else {
                AliasResult::NoAlias
            }
        }
        (MemoryRegion::BaseRegister(a_base), MemoryRegion::BaseRegister(b_base)) => {
            if a_base != b_base {
                // Distinct register values are not distinct provenance.
                AliasResult::Unknown
            } else if a.offset == b.offset && a.size == b.size {
                AliasResult::MustAlias
            } else if ranges_overlap(a, b) == Some(false) {
                AliasResult::NoAlias
            } else {
                AliasResult::MayAlias
            }
        }
        _ => match (a.base.as_ref(), b.base.as_ref()) {
            (Some(a_base), Some(b_base)) => AliasAnalysis::alias(a_base, b_base),
            _ => AliasResult::Unknown,
        },
    }
}

/// Classify alias relationship between two memory accesses, using
/// `func.noalias_vregs` (exclusive borrow / fresh allocation provenance)
/// to prove `AliasResult::NoAlias` between distinct base registers.
pub fn classify_memory_alias_in_func(
    func: &MachineFunction,
    a: &MemoryAccess,
    b: &MemoryAccess,
) -> AliasResult {
    if let (
        MemoryRegion::BaseRegister(MachineRegister::Virtual(va)),
        MemoryRegion::BaseRegister(MachineRegister::Virtual(vb)),
    ) = (&a.region, &b.region)
        && va != vb
        && (func.noalias_vregs.contains(va) || func.noalias_vregs.contains(vb))
    {
        return AliasResult::NoAlias;
    }
    classify_memory_alias(a, b)
}

fn pairwise_alias_facts_in_func(
    func: &MachineFunction,
    accesses: &[MemoryAccess],
) -> Vec<(usize, usize, AliasResult)> {
    let mut facts = Vec::new();
    for i in 0..accesses.len() {
        for j in (i + 1)..accesses.len() {
            facts.push((
                i,
                j,
                classify_memory_alias_in_func(func, &accesses[i], &accesses[j]),
            ));
        }
    }
    facts
}

#[allow(dead_code)]
fn pairwise_alias_facts(accesses: &[MemoryAccess]) -> Vec<(usize, usize, AliasResult)> {
    let mut facts = Vec::new();
    for i in 0..accesses.len() {
        for j in (i + 1)..accesses.len() {
            facts.push((i, j, classify_memory_alias(&accesses[i], &accesses[j])));
        }
    }
    facts
}

fn loop_dependencies(
    func: &MachineFunction,
    natural_loop: &crate::opt::loop_analysis::NaturalLoop,
    accesses: &[MemoryAccess],
    alias_facts: &[(usize, usize, AliasResult)],
) -> Vec<LoopDependency> {
    let mut dependencies = Vec::new();
    for &(first, second, alias) in alias_facts {
        let a = &accesses[first];
        let b = &accesses[second];
        if !matches!(alias, AliasResult::NoAlias) && (a.may_write() || b.may_write()) {
            let kind = if a.may_write() && b.may_read() {
                DependencyKind::Raw
            } else if a.may_read() && b.may_write() {
                DependencyKind::War
            } else {
                DependencyKind::Waw
            };
            dependencies.push(LoopDependency {
                kind,
                first_instruction: a.instruction_index,
                second_instruction: b.instruction_index,
                loop_carried: !natural_loop.latch_ids.is_empty(),
                alias: Some(alias),
                register: None,
            });
        }
    }

    let mut definitions: HashMap<VirtualRegister, (u32, usize)> = HashMap::default();
    for block in &func.blocks {
        if !natural_loop.block_ids.contains(&block.id) {
            continue;
        }
        for (index, inst) in block.instructions.iter().enumerate() {
            for register in inst.uses() {
                if let MachineRegister::Virtual(register) = register
                    && let Some((def_block, def_index)) = definitions.get(&register)
                {
                    dependencies.push(LoopDependency {
                        kind: DependencyKind::Scalar,
                        first_instruction: *def_index,
                        second_instruction: index,
                        loop_carried: *def_block != block.id || index <= *def_index,
                        alias: None,
                        register: Some(register),
                    });
                }
            }
            for register in inst.defs() {
                if let MachineRegister::Virtual(register) = register {
                    definitions.insert(register, (block.id, index));
                }
            }
        }
    }
    dependencies
}

fn recognize_reductions(
    func: &MachineFunction,
    natural_loop: &crate::opt::loop_analysis::NaturalLoop,
) -> Vec<ReductionFact> {
    let mut reductions: Vec<ReductionFact> = Vec::new();
    for block in &func.blocks {
        if !natural_loop.block_ids.contains(&block.id) {
            continue;
        }
        for inst in &block.instructions {
            let (operation, dst, floating_point) = match inst {
                MachineInstruction::Add {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                    ..
                } => (ReductionOperation::Add, *dst, false),
                MachineInstruction::Mul {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                    ..
                } => (ReductionOperation::Mul, *dst, false),
                MachineInstruction::Xor {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                    ..
                } => (ReductionOperation::Xor, *dst, false),
                MachineInstruction::And {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                    ..
                } => (ReductionOperation::And, *dst, false),
                MachineInstruction::Or {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                    ..
                } => (ReductionOperation::Or, *dst, false),
                MachineInstruction::FAdd {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                    ..
                } => (ReductionOperation::Add, *dst, true),
                MachineInstruction::FMul {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                    ..
                } => (ReductionOperation::Mul, *dst, true),
                _ => continue,
            };
            // Machine IR binary operations are two-address operations. A
            // destination that is also a use is the only shape accepted here;
            // all other arithmetic remains unclassified.
            if !inst.uses().contains(&MachineRegister::Virtual(dst)) {
                continue;
            }
            // `i += constant` and `i *= constant` are induction updates, not
            // reductions.  Treating them as reassociable accumulators would
            // break loop-control dependencies.
            if matches!(
                inst,
                MachineInstruction::Add {
                    src: MachineOperand::Immediate(_),
                    ..
                } | MachineInstruction::Mul {
                    src: MachineOperand::Immediate(_),
                    ..
                }
            ) {
                continue;
            }
            if reductions
                .iter()
                .any(|reduction| reduction.accumulator == dst && reduction.operation == operation)
            {
                continue;
            }
            let (identity_value, associative, commutative) = match operation {
                ReductionOperation::Add => (Some(0), true, true),
                ReductionOperation::Mul => (Some(1), true, true),
                ReductionOperation::Xor => (Some(0), true, true),
                ReductionOperation::And => (None, true, true),
                ReductionOperation::Or => (None, true, true),
            };
            reductions.push(ReductionFact {
                operation,
                accumulator: dst,
                initial_value: None,
                identity_value,
                associative,
                commutative,
                overflow: if floating_point {
                    OverflowSemantics::Unknown
                } else {
                    OverflowSemantics::Wrapping
                },
                floating_point,
                conditional: natural_loop.block_ids.len() > 1,
                legal_to_reassociate: !floating_point
                    && matches!(
                        operation,
                        ReductionOperation::Xor | ReductionOperation::And | ReductionOperation::Or
                    ),
            });
        }
    }
    reductions
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::{MachineInstruction, MachineOperand, MachineRegister};

    #[test]
    fn unknown_pointer_provenance_stays_conservative() {
        let a = MemoryAccess {
            block_id: 0,
            instruction_index: 0,
            kind: MemoryAccessKind::Read,
            region: MemoryRegion::BaseRegister(MachineRegister::Virtual(VirtualRegister(0))),
            base: Some(MachineOperand::Memory {
                base: MachineRegister::Virtual(VirtualRegister(0)),
                offset: 0,
                index: None,
            }),
            offset: Some(0),
            size: 8,
            alignment: None,
            ordering: MemoryOrdering::NonAtomic,
        };
        let b = MemoryAccess {
            region: MemoryRegion::BaseRegister(MachineRegister::Virtual(VirtualRegister(1))),
            base: Some(MachineOperand::Memory {
                base: MachineRegister::Virtual(VirtualRegister(1)),
                offset: 0,
                index: None,
            }),
            ..a.clone()
        };
        assert_eq!(classify_memory_alias(&a, &b), AliasResult::Unknown);
    }

    #[test]
    fn noalias_vregs_proves_distinct_base_registers_disjoint() {
        let mut func = MachineFunction::new("borrow_noalias");
        let va = func.alloc_vreg();
        let vb = func.alloc_vreg();
        func.mark_noalias(va);
        let a = MemoryAccess {
            block_id: 0,
            instruction_index: 0,
            kind: MemoryAccessKind::Read,
            region: MemoryRegion::BaseRegister(MachineRegister::Virtual(va)),
            base: Some(MachineOperand::Register(MachineRegister::Virtual(va))),
            offset: Some(0),
            size: 4,
            alignment: None,
            ordering: MemoryOrdering::NonAtomic,
        };
        let b = MemoryAccess {
            block_id: 0,
            instruction_index: 1,
            kind: MemoryAccessKind::Write,
            region: MemoryRegion::BaseRegister(MachineRegister::Virtual(vb)),
            base: Some(MachineOperand::Register(MachineRegister::Virtual(vb))),
            offset: Some(0),
            size: 4,
            alignment: None,
            ordering: MemoryOrdering::NonAtomic,
        };
        assert_eq!(
            classify_memory_alias_in_func(&func, &a, &b),
            AliasResult::NoAlias
        );
    }

    #[test]
    fn stack_ranges_and_symbols_are_classified_by_provenance_and_size() {
        let mut func = MachineFunction::new("memory");
        let value = func.alloc_vreg();
        func.entry_block_mut().push(MachineInstruction::Store {
            dst: MachineOperand::StackSlot(-8),
            src: MachineOperand::Register(MachineRegister::Virtual(value)),
            size: 8,
        });
        func.entry_block_mut().push(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(value)),
            src: MachineOperand::StackSlot(-16),
            size: 8,
        });
        let accesses = collect_memory_accesses(&func);
        assert_eq!(
            classify_memory_alias(&accesses[0], &accesses[1]),
            AliasResult::NoAlias
        );
    }

    #[test]
    fn analysis_cache_invalidates_when_machine_ir_changes() {
        let mut context = AnalysisContext::new();
        let mut func = MachineFunction::new("cached");
        let first = context.analyze_function(&func);
        assert_eq!(context.stats().misses, 1);
        let second = context.analyze_function(&func);
        assert_eq!(first.revision, second.revision);
        assert_eq!(context.stats().hits, 1);
        func.entry_block_mut().push(MachineInstruction::Return);
        let third = context.analyze_function(&func);
        assert_ne!(second.revision, third.revision);
        assert_eq!(context.stats().invalidations, 1);
    }

    #[test]
    fn analysis_context_supports_typed_invalidation() {
        let mut context = AnalysisContext::new();
        let func = MachineFunction::new("typed_invalidation");
        context.analyze_function(&func);
        assert!(context.cached_revision(&func.name).is_some());

        context.invalidate_by(IrMutation::MemoryEffects);

        assert!(context.cached_revision(&func.name).is_none());
        assert_eq!(context.stats().invalidations, 1);
    }

    #[test]
    fn analysis_metrics_report_overhead_cache_and_memory() {
        let mut func = MachineFunction::new("analysis_metrics");
        let value = func.alloc_vreg();
        func.entry_block_mut().push(MachineInstruction::Store {
            dst: MachineOperand::StackSlot(-8),
            src: MachineOperand::Register(MachineRegister::Virtual(value)),
            size: 8,
        });
        func.entry_block_mut().push(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(value)),
            src: MachineOperand::StackSlot(-8),
            size: 8,
        });

        let mut context = AnalysisContext::new();
        let cold_start = Instant::now();
        context.analyze_function(&func);
        let cold_micros = cold_start.elapsed().as_micros();

        let warm_start = Instant::now();
        for _ in 0..32 {
            context.analyze_function(&func);
        }
        let warm_micros = warm_start.elapsed().as_micros();
        let cache = context.stats();
        let memory = context.memory_stats();

        assert_eq!(cache.misses, 1);
        assert_eq!(cache.hits, 32);
        assert_eq!(memory.cached_functions, 1);
        assert_eq!(memory.memory_accesses, 2);
        assert!(memory.estimated_bytes > 0);
        println!(
            "analysis_metrics cold_us={} warm_total_us={} warm_avg_ns={} hits={} misses={} hit_rate={:.3} memory_bytes={} accesses={} loops={}",
            cold_micros,
            warm_micros,
            warm_micros.saturating_mul(1000) / 32,
            cache.hits,
            cache.misses,
            cache.hits as f64 / (cache.hits + cache.misses) as f64,
            memory.estimated_bytes,
            memory.memory_accesses,
            memory.loops,
        );
    }
}
