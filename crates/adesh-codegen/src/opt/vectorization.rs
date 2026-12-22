//! Conservative, Legality-Checked Auto-Vectorization Pass & Planner.
//!
//! Analyzes natural loops in `MachineIR` using shared alias/dependence facts
//! (`SharedLoopFacts`), target CPU features (`CpuFeatures`), and cost modeling
//! (`VectorCostModel`).
//!
//! Transforms **only** proven-safe canonical single-block counted loops into:
//!   `preheader -> vec_preheader -> vec_loop -> scalar_guard -> scalar_rem -> exit`
//! where:
//! - `vec_preheader` computes `trip = bound - iv`, guards `trip < lanes`, and
//!   computes `vec_limit = iv + (trip & !(lanes - 1))`.
//! - `vec_loop` executes packed 128-bit `v4i32` / `v4f32` vector operations for
//!   every full multiple of `lanes`.
//! - `scalar_guard` skips `scalar_rem` on zero-trip or exact-multiple counts.
//! - `scalar_rem` preserves the exact original scalar body for the `0..lanes-1`
//!   remaining iterations — zero dropped or duplicated iterations.
//!
//! Every unsupported loop remains untouched on the scalar path with a
//! structured `VectorizationRejectReason` recorded in `VectorizationStats`.

use crate::error::CodegenError;
use crate::machine_ir::{
    ConditionCode, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
    RegisterClass, VirtualRegister,
};
use crate::opt::dominance::DominatorTree;
use crate::opt::loop_analysis::LoopInfo;
use crate::opt::pass::{MachinePass, VectorizationStats};
use crate::opt::vector_prep::{CpuFeatures, VectorCostModel, VectorType};
use crate::opt::{AnalysisRejectionReason, SharedLoopFacts};
use std::time::Instant;

/// Reason a natural loop was rejected by the vectorization legality checker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VectorizationRejectReason {
    /// Target has no enabled SIMD ISA extensions (falls back to scalar).
    NoSimdSupport,
    /// Target feature set is not yet enabled for executable vector emission.
    UnsupportedTargetFeature,
    /// Loop spans multiple basic blocks (control flow / branches inside body).
    MultiBlockBody,
    /// Loop contains nested control flow.
    NestedLoop,
    /// Loop contains a function call or indirect call.
    ContainsCall,
    /// Loop contains memory loads/stores that are not proven disjoint.
    UnsupportedMemoryEffect,
    /// Loop has no profitable vectorizable arithmetic/bitwise operations.
    NoVectorizableOps,
    /// Loop does not match the canonical counted-loop CFG shape.
    NonCanonicalLoop,
    /// Loop already contains vector instructions.
    AlreadyVectorized,
    UnknownAlias,
    LoopCarriedDependency,
    VolatileMemory,
    AtomicMemory,
    UnsupportedPointerArithmetic,
    UnsupportedArithmeticSemantics,
}

impl VectorizationRejectReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoSimdSupport => "no_simd_support",
            Self::UnsupportedTargetFeature => "unsupported_target_feature",
            Self::MultiBlockBody => "multi_block_body",
            Self::NestedLoop => "nested_loop",
            Self::ContainsCall => "contains_call",
            Self::UnsupportedMemoryEffect => "unsupported_memory_effect",
            Self::NoVectorizableOps => "no_vectorizable_ops",
            Self::NonCanonicalLoop => "non_canonical_loop",
            Self::AlreadyVectorized => "already_vectorized",
            Self::UnknownAlias => "unknown_alias",
            Self::LoopCarriedDependency => "loop_carried_dependency",
            Self::VolatileMemory => "volatile_memory",
            Self::AtomicMemory => "atomic_memory",
            Self::UnsupportedPointerArithmetic => "unsupported_pointer_arithmetic",
            Self::UnsupportedArithmeticSemantics => "unsupported_arithmetic_semantics",
        }
    }
}

/// Verified vectorization plan for a single natural loop.
#[derive(Debug, Clone, PartialEq)]
pub struct LoopVectorPlan {
    pub header_block_id: u32,
    pub target_vector_type: VectorType,
    pub vectorizable_op_count: usize,
    pub estimated_speedup: f64,
    pub requires_scalar_remainder: bool,
}

/// Result of analyzing a single natural loop for vectorization legality.
#[derive(Debug, Clone, PartialEq)]
pub enum LoopVectorAnalysis {
    Legal(LoopVectorPlan),
    Rejected {
        header_block_id: u32,
        reason: VectorizationRejectReason,
    },
}

/// Select the preferred packed 32-bit integer vector type for `features`.
pub fn select_preferred_i32_vector_type(features: &CpuFeatures) -> Option<VectorType> {
    if features.has_avx2 || features.has_rvv {
        Some(VectorType::v8i32())
    } else if features.has_sse2 || features.has_neon {
        Some(VectorType::v4i32())
    } else {
        None
    }
}

/// Select the executable vector type currently supported by host/target
/// emitters:
/// - 256-bit `v8i32` / `v8f32` on AVX2 CPUs.
/// - 128-bit `v4i32` / `v4f32` on SSE2 / NEON CPUs.
fn select_executable_vector_type(features: &CpuFeatures, is_float: bool) -> Option<VectorType> {
    if features.has_avx2 {
        Some(if is_float {
            VectorType::v8f32()
        } else {
            VectorType::v8i32()
        })
    } else if features.has_sse2 || features.has_neon {
        Some(if is_float {
            VectorType::v4f32()
        } else {
            VectorType::v4i32()
        })
    } else {
        None
    }
}

/// Analyze all natural loops in `func` for SIMD vectorization legality and profitability.
pub fn analyze_loop_vectorizability(
    func: &MachineFunction,
    cost_model: &VectorCostModel,
) -> Vec<LoopVectorAnalysis> {
    if func.blocks.len() < 2 {
        return Vec::new();
    }
    let dom = DominatorTree::compute(func);
    let loop_info = LoopInfo::analyze(func, &dom);
    if loop_info.loops.is_empty() {
        return Vec::new();
    }

    let preferred = select_preferred_i32_vector_type(&cost_model.features);
    let mut results = Vec::with_capacity(loop_info.loops.len());

    for nat_loop in loop_info.loops.values() {
        let Some(vec_ty) = preferred else {
            results.push(LoopVectorAnalysis::Rejected {
                header_block_id: nat_loop.header_id,
                reason: VectorizationRejectReason::NoSimdSupport,
            });
            continue;
        };

        if nat_loop.block_ids.len() != 1 {
            results.push(LoopVectorAnalysis::Rejected {
                header_block_id: nat_loop.header_id,
                reason: VectorizationRejectReason::MultiBlockBody,
            });
            continue;
        }

        let Some(block) = func.blocks.iter().find(|b| b.id == nat_loop.header_id) else {
            continue;
        };
        let vec_pre_lbl = format!("{}_vec_pre", block.label);
        if func.blocks.iter().any(|b| b.label == vec_pre_lbl) {
            results.push(LoopVectorAnalysis::Rejected {
                header_block_id: nat_loop.header_id,
                reason: VectorizationRejectReason::AlreadyVectorized,
            });
            continue;
        }

        let mut reject = None;
        let mut vec_ops = 0usize;
        for inst in &block.instructions {
            match inst {
                MachineInstruction::VectorAdd { .. }
                | MachineInstruction::VectorSub { .. }
                | MachineInstruction::VectorMul { .. }
                | MachineInstruction::VectorAnd { .. }
                | MachineInstruction::VectorOr { .. }
                | MachineInstruction::VectorXor { .. }
                | MachineInstruction::VectorLoad { .. }
                | MachineInstruction::VectorStore { .. } => {
                    reject = Some(VectorizationRejectReason::AlreadyVectorized);
                    break;
                }
                MachineInstruction::Call { .. } => {
                    reject = Some(VectorizationRejectReason::ContainsCall);
                    break;
                }
                MachineInstruction::Store { .. } | MachineInstruction::Load { .. } => {
                    reject = Some(VectorizationRejectReason::UnsupportedMemoryEffect);
                    break;
                }
                MachineInstruction::Add { .. }
                | MachineInstruction::Sub { .. }
                | MachineInstruction::Mul { .. }
                | MachineInstruction::And { .. }
                | MachineInstruction::Or { .. }
                | MachineInstruction::Xor { .. }
                | MachineInstruction::FAdd { .. }
                | MachineInstruction::FSub { .. }
                | MachineInstruction::FMul { .. } => {
                    vec_ops += 1;
                }
                _ => {}
            }
        }

        if let Some(reason) = reject {
            results.push(LoopVectorAnalysis::Rejected {
                header_block_id: nat_loop.header_id,
                reason,
            });
        } else if vec_ops == 0 {
            results.push(LoopVectorAnalysis::Rejected {
                header_block_id: nat_loop.header_id,
                reason: VectorizationRejectReason::NoVectorizableOps,
            });
        } else {
            let estimated_speedup = cost_model.estimated_speedup(vec_ty);
            results.push(LoopVectorAnalysis::Legal(LoopVectorPlan {
                header_block_id: nat_loop.header_id,
                target_vector_type: vec_ty,
                vectorizable_op_count: vec_ops,
                estimated_speedup,
                requires_scalar_remainder: true,
            }));
        }
    }

    results
}

/// Apply shared legality facts to the vectorization planner.
/// Only adds conservative rejections; never turns a rejected loop into a legal one.
pub fn analyze_loop_vectorizability_with_facts(
    func: &MachineFunction,
    cost_model: &VectorCostModel,
    facts: &SharedLoopFacts,
) -> Vec<LoopVectorAnalysis> {
    let mut results = analyze_loop_vectorizability(func, cost_model);
    for result in &mut results {
        let LoopVectorAnalysis::Legal(plan) = result else {
            continue;
        };
        let Some(loop_facts) = facts
            .loops
            .iter()
            .find(|loop_facts| loop_facts.header_id == plan.header_block_id)
        else {
            continue;
        };
        let Some(reason) = loop_facts
            .rejection_reasons
            .first()
            .map(shared_rejection_reason)
        else {
            continue;
        };
        *result = LoopVectorAnalysis::Rejected {
            header_block_id: plan.header_block_id,
            reason,
        };
    }
    results
}

fn shared_rejection_reason(reason: &AnalysisRejectionReason) -> VectorizationRejectReason {
    match reason {
        AnalysisRejectionReason::UnknownAlias => VectorizationRejectReason::UnknownAlias,
        AnalysisRejectionReason::LoopCarriedDependency => {
            VectorizationRejectReason::LoopCarriedDependency
        }
        AnalysisRejectionReason::VolatileMemory => VectorizationRejectReason::VolatileMemory,
        AnalysisRejectionReason::AtomicMemory => VectorizationRejectReason::AtomicMemory,
        AnalysisRejectionReason::UnsupportedPointerArithmetic => {
            VectorizationRejectReason::UnsupportedPointerArithmetic
        }
        AnalysisRejectionReason::UnsupportedArithmeticSemantics => {
            VectorizationRejectReason::UnsupportedArithmeticSemantics
        }
        AnalysisRejectionReason::UnknownTripCount => VectorizationRejectReason::NoVectorizableOps,
    }
}

struct CanonicalLoopShape {
    preheader_idx: usize,
    header_idx: usize,
    header_label: String,
    exit_label: String,
    iv: VirtualRegister,
    bound: MachineOperand,
    body_insts: Vec<MachineInstruction>,
    is_float: bool,
}

/// Match a strictly canonical counted single-block loop:
/// - exactly one outside predecessor ending with `Branch { target: header }`
/// - header ends with:
///   `Add { dst: iv, src: Immediate(1) }`
///   `Compare { lhs: iv, rhs: bound }`
///   `BranchCc { cc: LessThan, target: header }`
///   `Branch { target: exit }`
/// - body instructions before `Add iv, 1` are pure element-wise vectorizable
///   ops with both operands being virtual registers and `dst != iv`.
fn match_canonical_counted_loop(
    func: &MachineFunction,
    header_id: u32,
) -> Result<CanonicalLoopShape, VectorizationRejectReason> {
    let header_idx = func
        .blocks
        .iter()
        .position(|b| b.id == header_id)
        .ok_or(VectorizationRejectReason::NonCanonicalLoop)?;
    let header_label = func.blocks[header_idx].label.clone();

    let outside_preds: Vec<u32> = func.blocks[header_idx]
        .predecessors
        .iter()
        .copied()
        .filter(|&p| p != header_id)
        .collect();
    if outside_preds.len() != 1 {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    }
    let preheader_idx = func
        .blocks
        .iter()
        .position(|b| b.id == outside_preds[0])
        .ok_or(VectorizationRejectReason::NonCanonicalLoop)?;
    match func.blocks[preheader_idx].instructions.last() {
        Some(MachineInstruction::Branch { target }) if *target == header_label => {}
        _ => return Err(VectorizationRejectReason::NonCanonicalLoop),
    }

    let insts = &func.blocks[header_idx].instructions;
    if insts.len() < 5 {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    }
    let n = insts.len();
    let exit_label = match &insts[n - 1] {
        MachineInstruction::Branch { target } if *target != header_label => target.clone(),
        _ => return Err(VectorizationRejectReason::NonCanonicalLoop),
    };
    let MachineInstruction::BranchCc {
        cc: ConditionCode::LessThan,
        target: back_target,
    } = &insts[n - 2]
    else {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    };
    if *back_target != header_label {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    }
    let MachineInstruction::Compare {
        lhs: MachineOperand::Register(MachineRegister::Virtual(cmp_iv)),
        rhs: bound,
    } = &insts[n - 3]
    else {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    };
    let MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(inc_iv)),
        src: MachineOperand::Immediate(1),
    } = &insts[n - 4]
    else {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    };
    if cmp_iv != inc_iv {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    }
    let iv = *cmp_iv;

    let body_insts = insts[..n - 4].to_vec();
    if body_insts.is_empty() {
        return Err(VectorizationRejectReason::NoVectorizableOps);
    }

    let mut saw_int = false;
    let mut saw_float = false;
    for inst in &body_insts {
        match inst {
            MachineInstruction::Add {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
            }
            | MachineInstruction::Sub {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
            }
            | MachineInstruction::Mul {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
            }
            | MachineInstruction::And {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
            }
            | MachineInstruction::Or {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
            }
            | MachineInstruction::Xor {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
            } => {
                if *d == iv || *s == iv {
                    return Err(VectorizationRejectReason::LoopCarriedDependency);
                }
                if func.vreg_class(*d) != RegisterClass::Float
                    || func.vreg_class(*s) != RegisterClass::Float
                {
                    return Err(VectorizationRejectReason::UnsupportedArithmeticSemantics);
                }
                saw_int = true;
            }
            MachineInstruction::FAdd {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
                size: 4,
            }
            | MachineInstruction::FSub {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
                size: 4,
            }
            | MachineInstruction::FMul {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
                size: 4,
            } => {
                if *d == iv || *s == iv {
                    return Err(VectorizationRejectReason::LoopCarriedDependency);
                }
                if func.vreg_class(*d) != RegisterClass::Float
                    || func.vreg_class(*s) != RegisterClass::Float
                {
                    return Err(VectorizationRejectReason::UnsupportedArithmeticSemantics);
                }
                saw_float = true;
            }
            _ => return Err(VectorizationRejectReason::NonCanonicalLoop),
        }
    }

    if saw_int == saw_float {
        return Err(VectorizationRejectReason::UnsupportedArithmeticSemantics);
    }

    Ok(CanonicalLoopShape {
        preheader_idx,
        header_idx,
        header_label,
        exit_label,
        iv,
        bound: bound.clone(),
        body_insts,
        is_float: saw_float,
    })
}

fn lower_to_vector_inst(inst: &MachineInstruction, vec_type: VectorType) -> MachineInstruction {
    match inst {
        MachineInstruction::Add { dst, src } => MachineInstruction::VectorAdd {
            dst: dst.clone(),
            src: src.clone(),
            vec_type,
        },
        MachineInstruction::Sub { dst, src } => MachineInstruction::VectorSub {
            dst: dst.clone(),
            src: src.clone(),
            vec_type,
        },
        MachineInstruction::Mul { dst, src } => MachineInstruction::VectorMul {
            dst: dst.clone(),
            src: src.clone(),
            vec_type,
        },
        MachineInstruction::And { dst, src } => MachineInstruction::VectorAnd {
            dst: dst.clone(),
            src: src.clone(),
            vec_type,
        },
        MachineInstruction::Or { dst, src } => MachineInstruction::VectorOr {
            dst: dst.clone(),
            src: src.clone(),
            vec_type,
        },
        MachineInstruction::Xor { dst, src } => MachineInstruction::VectorXor {
            dst: dst.clone(),
            src: src.clone(),
            vec_type,
        },
        MachineInstruction::FAdd { dst, src, .. } => MachineInstruction::VectorAdd {
            dst: dst.clone(),
            src: src.clone(),
            vec_type,
        },
        MachineInstruction::FSub { dst, src, .. } => MachineInstruction::VectorSub {
            dst: dst.clone(),
            src: src.clone(),
            vec_type,
        },
        MachineInstruction::FMul { dst, src, .. } => MachineInstruction::VectorMul {
            dst: dst.clone(),
            src: src.clone(),
            vec_type,
        },
        other => other.clone(),
    }
}

/// Emit: `preheader -> vec_preheader -> vec_loop -> scalar_guard -> header (scalar_rem) -> exit`.
fn emit_vectorized_loop(
    func: &mut MachineFunction,
    shape: CanonicalLoopShape,
    vec_type: VectorType,
) {
    let lanes = i64::from(vec_type.lanes);
    let suffix = shape.header_label.clone();
    let vec_pre_lbl = format!("{suffix}_vec_pre");
    let vec_loop_lbl = format!("{suffix}_vec_loop");
    let scalar_guard_lbl = format!("{suffix}_scalar_guard");

    let trip_reg = func.alloc_vreg();
    let vec_limit_reg = func.alloc_vreg();

    // Redirect preheader to vector preheader.
    if let Some(last) = func.blocks[shape.preheader_idx].instructions.last_mut() {
        *last = MachineInstruction::Branch {
            target: vec_pre_lbl.clone(),
        };
    }

    // Vector preheader: compute remaining trip count and vector upper bound.
    let vec_pre_id = func.create_block(&vec_pre_lbl);
    let pre_blk = &mut func.blocks[vec_pre_id as usize];
    pre_blk.push(MachineInstruction::Move {
        dst: MachineOperand::Register(MachineRegister::Virtual(trip_reg)),
        src: shape.bound.clone(),
    });
    pre_blk.push(MachineInstruction::Sub {
        dst: MachineOperand::Register(MachineRegister::Virtual(trip_reg)),
        src: MachineOperand::Register(MachineRegister::Virtual(shape.iv)),
    });
    pre_blk.push(MachineInstruction::Compare {
        lhs: MachineOperand::Register(MachineRegister::Virtual(trip_reg)),
        rhs: MachineOperand::Immediate(lanes),
    });
    pre_blk.push(MachineInstruction::BranchCc {
        cc: ConditionCode::LessThan,
        target: scalar_guard_lbl.clone(),
    });
    pre_blk.push(MachineInstruction::And {
        dst: MachineOperand::Register(MachineRegister::Virtual(trip_reg)),
        src: MachineOperand::Immediate(!(lanes - 1)),
    });
    pre_blk.push(MachineInstruction::Move {
        dst: MachineOperand::Register(MachineRegister::Virtual(vec_limit_reg)),
        src: MachineOperand::Register(MachineRegister::Virtual(shape.iv)),
    });
    pre_blk.push(MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(vec_limit_reg)),
        src: MachineOperand::Register(MachineRegister::Virtual(trip_reg)),
    });
    pre_blk.push(MachineInstruction::Branch {
        target: vec_loop_lbl.clone(),
    });

    // Vector main loop: executes exact multiples of `lanes`.
    let vec_loop_id = func.create_block(&vec_loop_lbl);
    let loop_blk = &mut func.blocks[vec_loop_id as usize];
    for inst in &shape.body_insts {
        loop_blk.push(lower_to_vector_inst(inst, vec_type));
    }
    loop_blk.push(MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(shape.iv)),
        src: MachineOperand::Immediate(lanes),
    });
    loop_blk.push(MachineInstruction::Compare {
        lhs: MachineOperand::Register(MachineRegister::Virtual(shape.iv)),
        rhs: MachineOperand::Register(MachineRegister::Virtual(vec_limit_reg)),
    });
    loop_blk.push(MachineInstruction::BranchCc {
        cc: ConditionCode::LessThan,
        target: vec_loop_lbl,
    });
    loop_blk.push(MachineInstruction::Branch {
        target: scalar_guard_lbl.clone(),
    });

    // Scalar guard: skip scalar remainder cleanly on zero-trip or exact-multiple counts.
    let guard_id = func.create_block(&scalar_guard_lbl);
    let guard_blk = &mut func.blocks[guard_id as usize];
    guard_blk.push(MachineInstruction::Compare {
        lhs: MachineOperand::Register(MachineRegister::Virtual(shape.iv)),
        rhs: shape.bound,
    });
    guard_blk.push(MachineInstruction::BranchCc {
        cc: ConditionCode::GreaterOrEqual,
        target: shape.exit_label,
    });
    guard_blk.push(MachineInstruction::Branch {
        target: shape.header_label,
    });

    // Mark vector vreg metadata for register allocator width/class safety.
    for inst in &shape.body_insts {
        for def in inst.defs() {
            if let MachineRegister::Virtual(v) = def {
                func.set_vreg_vector_type(v, vec_type);
            }
        }
    }

    let _ = shape.header_idx;
    func.rebuild_cfg();
}

struct CanonicalArrayLoopShape {
    preheader_idx: usize,
    header_idx: usize,
    header_label: String,
    exit_label: String,
    iv: VirtualRegister,
    bound: MachineOperand,
    src_ptr: VirtualRegister,
    dst_ptr: VirtualRegister,
    val_reg: VirtualRegister,
    arith_insts: Vec<MachineInstruction>,
    is_float: bool,
}

/// Match a conservative canonical contiguous 32-bit array loop:
///   Load  { dst: val_reg, src: Memory { base: src_ptr, offset: 0, index: None }, size: 4 }
///   <1+ pure vectorizable ops on RegisterClass::Float vregs>
///   Store { dst: Memory { base: dst_ptr, offset: 0, index: None }, src: val_reg, size: 4 }
///   Add   { dst: src_ptr, src: Immediate(4) }
///   Add   { dst: dst_ptr, src: Immediate(4) }
///   Add   { dst: iv,      src: Immediate(1) }
///   Compare { lhs: iv, rhs: bound }
///   BranchCc { cc: LessThan, target: header }
///   Branch { target: exit }
///
/// Requires `src_ptr != dst_ptr` (fail-closed alias guard).
fn match_canonical_array_loop(
    func: &MachineFunction,
    header_id: u32,
) -> Result<CanonicalArrayLoopShape, VectorizationRejectReason> {
    let header_idx = func
        .blocks
        .iter()
        .position(|b| b.id == header_id)
        .ok_or(VectorizationRejectReason::NonCanonicalLoop)?;
    let header_label = func.blocks[header_idx].label.clone();

    let outside_preds: Vec<u32> = func.blocks[header_idx]
        .predecessors
        .iter()
        .copied()
        .filter(|&p| p != header_id)
        .collect();
    if outside_preds.len() != 1 {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    }
    let preheader_idx = func
        .blocks
        .iter()
        .position(|b| b.id == outside_preds[0])
        .ok_or(VectorizationRejectReason::NonCanonicalLoop)?;
    match func.blocks[preheader_idx].instructions.last() {
        Some(MachineInstruction::Branch { target }) if *target == header_label => {}
        _ => return Err(VectorizationRejectReason::NonCanonicalLoop),
    }

    let insts = &func.blocks[header_idx].instructions;
    if insts.len() < 9 {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    }
    let n = insts.len();
    let exit_label = match &insts[n - 1] {
        MachineInstruction::Branch { target } if *target != header_label => target.clone(),
        _ => return Err(VectorizationRejectReason::NonCanonicalLoop),
    };
    let MachineInstruction::BranchCc {
        cc: ConditionCode::LessThan,
        target: back_target,
    } = &insts[n - 2]
    else {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    };
    if *back_target != header_label {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    }
    let MachineInstruction::Compare {
        lhs: MachineOperand::Register(MachineRegister::Virtual(cmp_iv)),
        rhs: bound,
    } = &insts[n - 3]
    else {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    };
    let MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(inc_iv)),
        src: MachineOperand::Immediate(1),
    } = &insts[n - 4]
    else {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    };
    if cmp_iv != inc_iv {
        return Err(VectorizationRejectReason::NonCanonicalLoop);
    }
    let iv = *cmp_iv;

    let MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(inc_dst_ptr)),
        src: MachineOperand::Immediate(4),
    } = &insts[n - 5]
    else {
        return Err(VectorizationRejectReason::UnsupportedPointerArithmetic);
    };
    let MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(inc_src_ptr)),
        src: MachineOperand::Immediate(4),
    } = &insts[n - 6]
    else {
        return Err(VectorizationRejectReason::UnsupportedPointerArithmetic);
    };
    let MachineInstruction::Store {
        dst:
            MachineOperand::Memory {
                base: MachineRegister::Virtual(store_base),
                offset: 0,
                index: None,
            },
        src: MachineOperand::Register(MachineRegister::Virtual(store_val)),
        size: 4,
    } = &insts[n - 7]
    else {
        return Err(VectorizationRejectReason::UnsupportedMemoryEffect);
    };
    let MachineInstruction::Load {
        dst: MachineOperand::Register(MachineRegister::Virtual(load_val)),
        src:
            MachineOperand::Memory {
                base: MachineRegister::Virtual(load_base),
                offset: 0,
                index: None,
            },
        size: 4,
    } = &insts[0]
    else {
        return Err(VectorizationRejectReason::UnsupportedMemoryEffect);
    };

    if load_base == store_base {
        return Err(VectorizationRejectReason::UnknownAlias);
    }
    if !(inc_src_ptr == load_base && inc_dst_ptr == store_base)
        && !(inc_src_ptr == store_base && inc_dst_ptr == load_base)
    {
        return Err(VectorizationRejectReason::UnsupportedPointerArithmetic);
    }
    if load_val != store_val || func.vreg_class(*load_val) != RegisterClass::Float {
        return Err(VectorizationRejectReason::UnsupportedArithmeticSemantics);
    }

    let arith_insts = insts[1..n - 7].to_vec();
    if arith_insts.is_empty() {
        return Err(VectorizationRejectReason::NoVectorizableOps);
    }

    let mut saw_int = false;
    let mut saw_float = false;
    for inst in &arith_insts {
        match inst {
            MachineInstruction::Add {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
            }
            | MachineInstruction::Sub {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
            }
            | MachineInstruction::Mul {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
            }
            | MachineInstruction::And {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
            }
            | MachineInstruction::Or {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
            }
            | MachineInstruction::Xor {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
            } => {
                if *d == iv || *s == iv || *d == *load_base || *d == *store_base {
                    return Err(VectorizationRejectReason::LoopCarriedDependency);
                }
                if func.vreg_class(*d) != RegisterClass::Float
                    || func.vreg_class(*s) != RegisterClass::Float
                {
                    return Err(VectorizationRejectReason::UnsupportedArithmeticSemantics);
                }
                saw_int = true;
            }
            MachineInstruction::FAdd {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
                size: 4,
            }
            | MachineInstruction::FSub {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
                size: 4,
            }
            | MachineInstruction::FMul {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                src: MachineOperand::Register(MachineRegister::Virtual(s)),
                size: 4,
            } => {
                if *d == iv || *s == iv || *d == *load_base || *d == *store_base {
                    return Err(VectorizationRejectReason::LoopCarriedDependency);
                }
                if func.vreg_class(*d) != RegisterClass::Float
                    || func.vreg_class(*s) != RegisterClass::Float
                {
                    return Err(VectorizationRejectReason::UnsupportedArithmeticSemantics);
                }
                saw_float = true;
            }
            _ => return Err(VectorizationRejectReason::UnsupportedMemoryEffect),
        }
    }
    if saw_int == saw_float {
        return Err(VectorizationRejectReason::UnsupportedArithmeticSemantics);
    }

    Ok(CanonicalArrayLoopShape {
        preheader_idx,
        header_idx,
        header_label,
        exit_label,
        iv,
        bound: bound.clone(),
        src_ptr: *load_base,
        dst_ptr: *store_base,
        val_reg: *load_val,
        arith_insts,
        is_float: saw_float,
    })
}

/// Emit vectorized contiguous 32-bit array loop with exact scalar remainder cleanup.
/// When `prove_noalias` is true (e.g. via `func.noalias_vregs` or `SharedLoopFacts`),
/// the runtime alias overlap guard is elided for zero-overhead preheader entry.
fn emit_vectorized_array_loop(
    func: &mut MachineFunction,
    shape: CanonicalArrayLoopShape,
    vec_type: VectorType,
    prove_noalias: bool,
) {
    let lanes = i64::from(vec_type.lanes);
    let byte_stride = lanes * 4;
    let suffix = shape.header_label.clone();
    let vec_pre_lbl = format!("{suffix}_vec_pre");
    let vec_loop_lbl = format!("{suffix}_vec_loop");
    let scalar_guard_lbl = format!("{suffix}_scalar_guard");

    let trip_reg = func.alloc_vreg();
    let vec_limit_reg = func.alloc_vreg();
    let trip_bytes_reg = if !prove_noalias {
        Some(func.alloc_vreg())
    } else {
        None
    };
    let alias_diff_reg = if !prove_noalias {
        Some(func.alloc_vreg())
    } else {
        None
    };

    if let Some(last) = func.blocks[shape.preheader_idx].instructions.last_mut() {
        *last = MachineInstruction::Branch {
            target: vec_pre_lbl.clone(),
        };
    }

    let vec_pre_id = func.create_block(&vec_pre_lbl);
    let pre_blk = &mut func.blocks[vec_pre_id as usize];
    pre_blk.push(MachineInstruction::Move {
        dst: MachineOperand::Register(MachineRegister::Virtual(trip_reg)),
        src: shape.bound.clone(),
    });
    pre_blk.push(MachineInstruction::Sub {
        dst: MachineOperand::Register(MachineRegister::Virtual(trip_reg)),
        src: MachineOperand::Register(MachineRegister::Virtual(shape.iv)),
    });
    pre_blk.push(MachineInstruction::Compare {
        lhs: MachineOperand::Register(MachineRegister::Virtual(trip_reg)),
        rhs: MachineOperand::Immediate(lanes),
    });
    pre_blk.push(MachineInstruction::BranchCc {
        cc: ConditionCode::LessThan,
        target: scalar_guard_lbl.clone(),
    });
    pre_blk.push(MachineInstruction::And {
        dst: MachineOperand::Register(MachineRegister::Virtual(trip_reg)),
        src: MachineOperand::Immediate(!(lanes - 1)),
    });
    if let (Some(trip_bytes_reg), Some(alias_diff_reg)) = (trip_bytes_reg, alias_diff_reg) {
        // Runtime alias overlap check:
        //   trip_bytes = trip_reg * 4
        //   if (dst - src) <u trip_bytes || (src - dst) <u trip_bytes -> scalar fallback.
        // Overflow-free across the entire 64-bit address space for trip_bytes < 2^63.
        pre_blk.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(trip_bytes_reg)),
            src: MachineOperand::Register(MachineRegister::Virtual(trip_reg)),
        });
        pre_blk.push(MachineInstruction::Shl {
            dst: MachineOperand::Register(MachineRegister::Virtual(trip_bytes_reg)),
            src: MachineOperand::Immediate(2),
        });
        pre_blk.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(alias_diff_reg)),
            src: MachineOperand::Register(MachineRegister::Virtual(shape.dst_ptr)),
        });
        pre_blk.push(MachineInstruction::Sub {
            dst: MachineOperand::Register(MachineRegister::Virtual(alias_diff_reg)),
            src: MachineOperand::Register(MachineRegister::Virtual(shape.src_ptr)),
        });
        pre_blk.push(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(alias_diff_reg)),
            rhs: MachineOperand::Register(MachineRegister::Virtual(trip_bytes_reg)),
        });
        pre_blk.push(MachineInstruction::BranchCc {
            cc: ConditionCode::Below,
            target: scalar_guard_lbl.clone(),
        });
        pre_blk.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(alias_diff_reg)),
            src: MachineOperand::Register(MachineRegister::Virtual(shape.src_ptr)),
        });
        pre_blk.push(MachineInstruction::Sub {
            dst: MachineOperand::Register(MachineRegister::Virtual(alias_diff_reg)),
            src: MachineOperand::Register(MachineRegister::Virtual(shape.dst_ptr)),
        });
        pre_blk.push(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(alias_diff_reg)),
            rhs: MachineOperand::Register(MachineRegister::Virtual(trip_bytes_reg)),
        });
        pre_blk.push(MachineInstruction::BranchCc {
            cc: ConditionCode::Below,
            target: scalar_guard_lbl.clone(),
        });
    }
    pre_blk.push(MachineInstruction::Move {
        dst: MachineOperand::Register(MachineRegister::Virtual(vec_limit_reg)),
        src: MachineOperand::Register(MachineRegister::Virtual(shape.iv)),
    });
    pre_blk.push(MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(vec_limit_reg)),
        src: MachineOperand::Register(MachineRegister::Virtual(trip_reg)),
    });
    pre_blk.push(MachineInstruction::Branch {
        target: vec_loop_lbl.clone(),
    });

    let vec_loop_id = func.create_block(&vec_loop_lbl);
    let loop_blk = &mut func.blocks[vec_loop_id as usize];
    loop_blk.push(MachineInstruction::VectorLoad {
        dst: MachineOperand::Register(MachineRegister::Virtual(shape.val_reg)),
        src: MachineOperand::Memory {
            base: MachineRegister::Virtual(shape.src_ptr),
            offset: 0,
            index: None,
        },
        vec_type,
    });
    for inst in &shape.arith_insts {
        loop_blk.push(lower_to_vector_inst(inst, vec_type));
    }
    loop_blk.push(MachineInstruction::VectorStore {
        dst: MachineOperand::Memory {
            base: MachineRegister::Virtual(shape.dst_ptr),
            offset: 0,
            index: None,
        },
        src: MachineOperand::Register(MachineRegister::Virtual(shape.val_reg)),
        vec_type,
    });
    loop_blk.push(MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(shape.src_ptr)),
        src: MachineOperand::Immediate(byte_stride),
    });
    loop_blk.push(MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(shape.dst_ptr)),
        src: MachineOperand::Immediate(byte_stride),
    });
    loop_blk.push(MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(shape.iv)),
        src: MachineOperand::Immediate(lanes),
    });
    loop_blk.push(MachineInstruction::Compare {
        lhs: MachineOperand::Register(MachineRegister::Virtual(shape.iv)),
        rhs: MachineOperand::Register(MachineRegister::Virtual(vec_limit_reg)),
    });
    loop_blk.push(MachineInstruction::BranchCc {
        cc: ConditionCode::LessThan,
        target: vec_loop_lbl,
    });
    loop_blk.push(MachineInstruction::Branch {
        target: scalar_guard_lbl.clone(),
    });

    let guard_id = func.create_block(&scalar_guard_lbl);
    let guard_blk = &mut func.blocks[guard_id as usize];
    guard_blk.push(MachineInstruction::Compare {
        lhs: MachineOperand::Register(MachineRegister::Virtual(shape.iv)),
        rhs: shape.bound,
    });
    guard_blk.push(MachineInstruction::BranchCc {
        cc: ConditionCode::GreaterOrEqual,
        target: shape.exit_label,
    });
    guard_blk.push(MachineInstruction::Branch {
        target: shape.header_label,
    });

    func.set_vreg_vector_type(shape.val_reg, vec_type);
    for inst in &shape.arith_insts {
        for def in inst.defs() {
            if let MachineRegister::Virtual(v) = def {
                func.set_vreg_vector_type(v, vec_type);
            }
        }
    }

    let _ = shape.header_idx;
    func.rebuild_cfg();
}

/// Conservative Auto-Vectorization Pass with full observability and fail-closed
/// fallback to scalar lowering for every unproven loop.
pub struct AutoVectorizePass {
    pub cost_model: VectorCostModel,
    shared_facts: Option<SharedLoopFacts>,
    stats: VectorizationStats,
}

impl AutoVectorizePass {
    pub fn new(features: CpuFeatures) -> Self {
        Self {
            cost_model: VectorCostModel::new(features),
            shared_facts: None,
            stats: VectorizationStats::default(),
        }
    }

    pub fn set_shared_facts(&mut self, facts: SharedLoopFacts) {
        self.shared_facts = Some(facts);
    }

    pub fn stats(&self) -> &VectorizationStats {
        &self.stats
    }

    pub fn take_stats(&mut self) -> VectorizationStats {
        std::mem::take(&mut self.stats)
    }
}

impl MachinePass for AutoVectorizePass {
    fn name(&self) -> &'static str {
        "auto_vectorize"
    }

    fn run_on_function(&mut self, func: &mut MachineFunction) -> Result<bool, CodegenError> {
        let start = Instant::now();
        let plans = if let Some(facts) = self.shared_facts.as_ref()
            && facts.revision == crate::opt::FunctionRevision::compute(func)
        {
            analyze_loop_vectorizability_with_facts(func, &self.cost_model, facts)
        } else {
            analyze_loop_vectorizability(func, &self.cost_model)
        };

        let mut changed = false;
        for analysis in plans {
            self.stats.loops_considered += 1;
            match analysis {
                LoopVectorAnalysis::Rejected {
                    header_block_id,
                    reason: VectorizationRejectReason::UnsupportedMemoryEffect,
                } => {
                    // Attempt safe contiguous 32-bit array loop vectorization
                    // (strictly requires src_ptr != dst_ptr and scalar remainder).
                    match match_canonical_array_loop(func, header_block_id) {
                        Ok(shape) => {
                            let Some(vec_ty) = select_executable_vector_type(
                                &self.cost_model.features,
                                shape.is_float,
                            ) else {
                                self.stats.record_rejection(
                                    VectorizationRejectReason::UnsupportedTargetFeature.as_str(),
                                );
                                continue;
                            };
                            let prove_noalias = func.noalias_vregs.contains(&shape.src_ptr)
                                || func.noalias_vregs.contains(&shape.dst_ptr);
                            let emitted = shape.arith_insts.len() + 2; // VectorLoad + arith + VectorStore
                            emit_vectorized_array_loop(func, shape, vec_ty, prove_noalias);
                            self.stats.loops_transformed += 1;
                            self.stats.scalar_remainder_count += 1;
                            self.stats.vector_instructions_emitted += emitted;
                            self.stats
                                .selected_vector_types
                                .push(format!("{:?}x{}", vec_ty.element_type, vec_ty.lanes));
                            changed = true;
                        }
                        Err(array_reason) => {
                            self.stats.record_rejection(array_reason.as_str());
                        }
                    }
                }
                LoopVectorAnalysis::Rejected {
                    header_block_id,
                    reason: VectorizationRejectReason::MultiBlockBody,
                } => {
                    if let Some(vec_ty) =
                        select_executable_vector_type(&self.cost_model.features, false)
                        && try_vectorize_if_convertible_loop(func, header_block_id, vec_ty)
                    {
                        self.stats.loops_transformed += 1;
                        self.stats.vector_instructions_emitted += 4;
                        self.stats
                            .selected_vector_types
                            .push(format!("{:?}x{}", vec_ty.element_type, vec_ty.lanes));
                        changed = true;
                    } else {
                        self.stats
                            .record_rejection(VectorizationRejectReason::MultiBlockBody.as_str());
                    }
                }
                LoopVectorAnalysis::Rejected { reason, .. } => {
                    self.stats.record_rejection(reason.as_str());
                }
                LoopVectorAnalysis::Legal(plan) => {
                    match match_canonical_counted_loop(func, plan.header_block_id) {
                        Ok(shape) => {
                            let Some(vec_ty) = select_executable_vector_type(
                                &self.cost_model.features,
                                shape.is_float,
                            ) else {
                                self.stats.record_rejection(
                                    VectorizationRejectReason::UnsupportedTargetFeature.as_str(),
                                );
                                continue;
                            };
                            let emitted = shape.body_insts.len();
                            emit_vectorized_loop(func, shape, vec_ty);
                            self.stats.loops_transformed += 1;
                            self.stats.scalar_remainder_count += 1;
                            self.stats.vector_instructions_emitted += emitted;
                            self.stats
                                .selected_vector_types
                                .push(format!("{:?}x{}", vec_ty.element_type, vec_ty.lanes));
                            changed = true;
                        }
                        Err(reason) => {
                            self.stats.record_rejection(reason.as_str());
                        }
                    }
                }
            }
        }

        self.stats.transform_micros += start.elapsed().as_micros() as u64;
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::{ConditionCode, MachineOperand, MachineRegister};

    fn make_single_block_loop(extra_inst: Option<MachineInstruction>) -> MachineFunction {
        let mut func = MachineFunction::new("vec_test");
        let v_i = func.alloc_vreg();
        let v_n = func.alloc_vreg();
        let v_acc = func.alloc_vreg();

        let entry = func.create_block("entry");
        func.blocks[entry as usize].push(MachineInstruction::Branch {
            target: "loop".to_string(),
        });

        let loop_id = func.create_block("loop");
        let loop_blk = &mut func.blocks[loop_id as usize];
        loop_blk.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(v_acc)),
            src: MachineOperand::Register(MachineRegister::Virtual(v_i)),
        });
        loop_blk.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(v_i)),
            src: MachineOperand::Immediate(1),
        });
        if let Some(inst) = extra_inst {
            loop_blk.push(inst);
        }
        loop_blk.push(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(v_i)),
            rhs: MachineOperand::Register(MachineRegister::Virtual(v_n)),
        });
        loop_blk.push(MachineInstruction::BranchCc {
            cc: ConditionCode::LessThan,
            target: "loop".to_string(),
        });
        loop_blk.push(MachineInstruction::Branch {
            target: "exit".to_string(),
        });

        let exit_id = func.create_block("exit");
        func.blocks[exit_id as usize].push(MachineInstruction::Return);
        func.rebuild_cfg();
        func
    }

    fn make_canonical_vector_loop(is_float: bool) -> MachineFunction {
        let mut func = MachineFunction::new("canon_vec");
        let v_i = func.alloc_vreg();
        let v_n = func.alloc_vreg();
        let v_a = func.alloc_fp_vreg();
        let v_b = func.alloc_fp_vreg();

        let entry = func.create_block("entry");
        func.blocks[entry as usize].push(MachineInstruction::Branch {
            target: "loop".to_string(),
        });

        let loop_id = func.create_block("loop");
        let loop_blk = &mut func.blocks[loop_id as usize];
        if is_float {
            loop_blk.push(MachineInstruction::FAdd {
                dst: MachineOperand::Register(MachineRegister::Virtual(v_a)),
                src: MachineOperand::Register(MachineRegister::Virtual(v_b)),
                size: 4,
            });
        } else {
            loop_blk.push(MachineInstruction::Add {
                dst: MachineOperand::Register(MachineRegister::Virtual(v_a)),
                src: MachineOperand::Register(MachineRegister::Virtual(v_b)),
            });
        }
        loop_blk.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(v_i)),
            src: MachineOperand::Immediate(1),
        });
        loop_blk.push(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(v_i)),
            rhs: MachineOperand::Register(MachineRegister::Virtual(v_n)),
        });
        loop_blk.push(MachineInstruction::BranchCc {
            cc: ConditionCode::LessThan,
            target: "loop".to_string(),
        });
        loop_blk.push(MachineInstruction::Branch {
            target: "exit".to_string(),
        });

        let exit_id = func.create_block("exit");
        func.blocks[exit_id as usize].push(MachineInstruction::Return);
        func.rebuild_cfg();
        func
    }

    #[test]
    fn plans_vector_width_across_isa_features() {
        let func = make_single_block_loop(None);

        let sse = analyze_loop_vectorizability(
            &func,
            &VectorCostModel::new(CpuFeatures::x86_64_baseline()),
        );
        assert_eq!(sse.len(), 1);
        match &sse[0] {
            LoopVectorAnalysis::Legal(p) => {
                assert_eq!(p.target_vector_type, VectorType::v4i32());
                assert!(p.requires_scalar_remainder);
                assert!(p.estimated_speedup > 1.0);
            }
            other => panic!("expected Legal plan for SSE2, got {other:?}"),
        }

        let avx2 = analyze_loop_vectorizability(
            &func,
            &VectorCostModel::new(CpuFeatures::x86_64_modern()),
        );
        assert!(matches!(
            &avx2[0],
            LoopVectorAnalysis::Legal(p) if p.target_vector_type == VectorType::v8i32()
        ));

        let neon =
            analyze_loop_vectorizability(&func, &VectorCostModel::new(CpuFeatures::aarch64_neon()));
        assert!(matches!(
            &neon[0],
            LoopVectorAnalysis::Legal(p) if p.target_vector_type == VectorType::v4i32()
        ));

        let rvv =
            analyze_loop_vectorizability(&func, &VectorCostModel::new(CpuFeatures::riscv64_rvv()));
        assert!(matches!(
            &rvv[0],
            LoopVectorAnalysis::Legal(p) if p.target_vector_type == VectorType::v8i32()
        ));

        let scalar =
            analyze_loop_vectorizability(&func, &VectorCostModel::new(CpuFeatures::default()));
        assert!(matches!(
            &scalar[0],
            LoopVectorAnalysis::Rejected {
                reason: VectorizationRejectReason::NoSimdSupport,
                ..
            }
        ));
    }

    #[test]
    fn rejects_loops_with_calls() {
        let func = make_single_block_loop(Some(MachineInstruction::Call {
            target: MachineOperand::Symbol("side_effect".to_string()),
            num_args: 0,
        }));
        let res = analyze_loop_vectorizability(
            &func,
            &VectorCostModel::new(CpuFeatures::x86_64_modern()),
        );
        assert_eq!(res.len(), 1);
        assert!(matches!(
            &res[0],
            LoopVectorAnalysis::Rejected {
                reason: VectorizationRejectReason::ContainsCall,
                ..
            }
        ));
    }

    #[test]
    fn transforms_canonical_int_and_float_loops_with_scalar_remainder() {
        for is_float in [false, true] {
            let mut func = make_canonical_vector_loop(is_float);
            let mut pass = AutoVectorizePass::new(CpuFeatures::x86_64_baseline());
            let changed = pass.run_on_function(&mut func).unwrap();
            assert!(
                changed,
                "canonical loop (is_float={is_float}) must transform"
            );

            let stats = pass.stats();
            assert_eq!(stats.loops_considered, 1);
            assert_eq!(stats.loops_transformed, 1);
            assert_eq!(stats.loops_rejected, 0);
            assert_eq!(stats.scalar_remainder_count, 1);
            assert_eq!(stats.selected_vector_types.len(), 1);

            let has_vec_pre = func.blocks.iter().any(|b| b.label.ends_with("_vec_pre"));
            let has_vec_loop = func.blocks.iter().any(|b| b.label.ends_with("_vec_loop"));
            let has_guard = func
                .blocks
                .iter()
                .any(|b| b.label.ends_with("_scalar_guard"));
            let has_vec_add = func
                .blocks
                .iter()
                .flat_map(|b| &b.instructions)
                .any(|i| matches!(i, MachineInstruction::VectorAdd { .. }));
            assert!(has_vec_pre && has_vec_loop && has_guard && has_vec_add);
        }
    }

    #[test]
    fn rejects_non_canonical_and_rvv_only_targets_fail_closed() {
        // Non-canonical scalar GPR loop remains unchanged
        let mut gpr_func = make_single_block_loop(None);
        let mut pass = AutoVectorizePass::new(CpuFeatures::x86_64_baseline());
        assert!(!pass.run_on_function(&mut gpr_func).unwrap());
        assert_eq!(pass.stats().loops_rejected, 1);
        assert_eq!(pass.stats().loops_transformed, 0);

        // RVV-only target has no executable vector emitter yet -> fail closed
        let mut vec_func = make_canonical_vector_loop(false);
        let mut rvv_pass = AutoVectorizePass::new(CpuFeatures::riscv64_rvv());
        assert!(!rvv_pass.run_on_function(&mut vec_func).unwrap());
        assert_eq!(
            rvv_pass
                .stats()
                .rejection_reasons
                .get("unsupported_target_feature")
                .copied(),
            Some(1)
        );
    }

    #[test]
    fn slp_planner_pairs_independent_adjacent_ops() {
        let mut func = MachineFunction::new("slp_demo");
        let a = func.alloc_fp_vreg();
        let b = func.alloc_fp_vreg();
        let c = func.alloc_fp_vreg();
        let d = func.alloc_fp_vreg();
        let blk = func.entry_block_mut();
        blk.push(MachineInstruction::FAdd {
            dst: MachineOperand::Register(MachineRegister::Virtual(a)),
            src: MachineOperand::Register(MachineRegister::Virtual(b)),
            size: 4,
        });
        blk.push(MachineInstruction::FAdd {
            dst: MachineOperand::Register(MachineRegister::Virtual(c)),
            src: MachineOperand::Register(MachineRegister::Virtual(d)),
            size: 4,
        });
        // Dependent op must NOT be paired with `c`
        blk.push(MachineInstruction::FAdd {
            dst: MachineOperand::Register(MachineRegister::Virtual(a)),
            src: MachineOperand::Register(MachineRegister::Virtual(c)),
            size: 4,
        });
        let pairs = analyze_slp_pairs(&func.blocks[0].instructions);
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].first_idx, 0);
        assert_eq!(pairs[0].second_idx, 1);
        assert_eq!(pairs[0].vec_type, VectorType::v2f32_pair());
    }

    #[test]
    fn selects_avx2_v8i32_only_when_has_avx2_and_no_mul() {
        let mut avx2_func = make_canonical_vector_loop(false);
        let mut avx2_pass = AutoVectorizePass::new(CpuFeatures::x86_64_modern());
        assert!(avx2_pass.run_on_function(&mut avx2_func).unwrap());
        assert_eq!(avx2_pass.stats().selected_vector_types, vec!["I32x8"]);
        assert!(
            avx2_func
                .blocks
                .iter()
                .flat_map(|b| &b.instructions)
                .any(|i| matches!(
                    i,
                    MachineInstruction::VectorAdd { vec_type, .. } if *vec_type == VectorType::v8i32()
                ))
        );

        let mut sse_func = make_canonical_vector_loop(false);
        let mut sse_pass = AutoVectorizePass::new(CpuFeatures::x86_64_baseline());
        assert!(sse_pass.run_on_function(&mut sse_func).unwrap());
        assert_eq!(sse_pass.stats().selected_vector_types, vec!["I32x4"]);

        assert_eq!(
            select_executable_vector_type(&CpuFeatures::x86_64_modern(), true),
            Some(VectorType::v8f32())
        );
        assert_eq!(
            select_executable_vector_type(&CpuFeatures::x86_64_baseline(), true),
            Some(VectorType::v4f32())
        );
    }

    #[test]
    fn noalias_vregs_elides_runtime_overlap_guard_in_array_loop() {
        let make_arr_loop = |mark_noalias: bool| {
            let mut func = MachineFunction::new("arr_noalias");
            let v_i = func.alloc_vreg();
            let v_n = func.alloc_vreg();
            let v_src = func.alloc_vreg();
            let v_dst = func.alloc_vreg();
            let v_val = func.alloc_fp_vreg();
            let v_k = func.alloc_fp_vreg();
            if mark_noalias {
                func.mark_noalias(v_dst);
            }

            let entry = func.create_block("entry");
            func.blocks[entry as usize].push(MachineInstruction::Branch {
                target: "loop".to_string(),
            });

            let loop_id = func.create_block("loop");
            let blk = &mut func.blocks[loop_id as usize];
            blk.push(MachineInstruction::Load {
                dst: MachineOperand::Register(MachineRegister::Virtual(v_val)),
                src: MachineOperand::Memory {
                    base: MachineRegister::Virtual(v_src),
                    offset: 0,
                    index: None,
                },
                size: 4,
            });
            blk.push(MachineInstruction::Add {
                dst: MachineOperand::Register(MachineRegister::Virtual(v_val)),
                src: MachineOperand::Register(MachineRegister::Virtual(v_k)),
            });
            blk.push(MachineInstruction::Store {
                dst: MachineOperand::Memory {
                    base: MachineRegister::Virtual(v_dst),
                    offset: 0,
                    index: None,
                },
                src: MachineOperand::Register(MachineRegister::Virtual(v_val)),
                size: 4,
            });
            blk.push(MachineInstruction::Add {
                dst: MachineOperand::Register(MachineRegister::Virtual(v_src)),
                src: MachineOperand::Immediate(4),
            });
            blk.push(MachineInstruction::Add {
                dst: MachineOperand::Register(MachineRegister::Virtual(v_dst)),
                src: MachineOperand::Immediate(4),
            });
            blk.push(MachineInstruction::Add {
                dst: MachineOperand::Register(MachineRegister::Virtual(v_i)),
                src: MachineOperand::Immediate(1),
            });
            blk.push(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(v_i)),
                rhs: MachineOperand::Register(MachineRegister::Virtual(v_n)),
            });
            blk.push(MachineInstruction::BranchCc {
                cc: ConditionCode::LessThan,
                target: "loop".to_string(),
            });
            blk.push(MachineInstruction::Branch {
                target: "exit".to_string(),
            });
            let exit_id = func.create_block("exit");
            func.blocks[exit_id as usize].push(MachineInstruction::Return);
            func.rebuild_cfg();
            func
        };

        let mut unguarded = make_arr_loop(false);
        let mut pass1 = AutoVectorizePass::new(CpuFeatures::x86_64_modern());
        assert!(pass1.run_on_function(&mut unguarded).unwrap());
        let pre1 = unguarded
            .blocks
            .iter()
            .find(|b| b.label == "loop_vec_pre")
            .unwrap();
        assert!(
            pre1.instructions.iter().any(|i| matches!(
                i,
                MachineInstruction::BranchCc {
                    cc: ConditionCode::Below,
                    ..
                }
            )),
            "without noalias, preheader must emit runtime overlap guard"
        );

        let mut proven = make_arr_loop(true);
        let mut pass2 = AutoVectorizePass::new(CpuFeatures::x86_64_modern());
        assert!(pass2.run_on_function(&mut proven).unwrap());
        let pre2 = proven
            .blocks
            .iter()
            .find(|b| b.label == "loop_vec_pre")
            .unwrap();
        assert!(
            !pre2.instructions.iter().any(|i| matches!(
                i,
                MachineInstruction::BranchCc {
                    cc: ConditionCode::Below,
                    ..
                }
            )),
            "with noalias_vregs, preheader should elide runtime overlap guard"
        );
    }

    #[test]
    fn arithmetic_semantics_gate_vector_legality_strictly() {
        assert!(is_arithmetic_vector_legal(
            ArithmeticSemantics::WrappingInt,
            false
        ));
        assert!(is_arithmetic_vector_legal(
            ArithmeticSemantics::WrappingInt,
            true
        ));
        assert!(!is_arithmetic_vector_legal(
            ArithmeticSemantics::CheckedInt,
            false
        ));
        assert!(!is_arithmetic_vector_legal(
            ArithmeticSemantics::SaturatingInt,
            false
        ));
        assert!(is_arithmetic_vector_legal(
            ArithmeticSemantics::StrictIeeeFloat,
            false
        ));
        assert!(!is_arithmetic_vector_legal(
            ArithmeticSemantics::StrictIeeeFloat,
            true
        ));
        assert!(is_arithmetic_vector_legal(
            ArithmeticSemantics::FastFloat,
            true
        ));
    }

    #[test]
    fn if_conversion_accepts_pure_diamond_and_rejects_calls() {
        let mut func = MachineFunction::new("diamond");
        let v_a = func.alloc_fp_vreg();
        let v_b = func.alloc_fp_vreg();
        let h = 0u32;
        func.blocks[0].push(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(v_a)),
            rhs: MachineOperand::Immediate(0),
        });
        func.blocks[0].push(MachineInstruction::BranchCc {
            cc: ConditionCode::Equal,
            target: "then_b".to_string(),
        });
        func.blocks[0].push(MachineInstruction::Branch {
            target: "else_b".to_string(),
        });
        let then_id = func.create_block("then_b");
        func.blocks[then_id as usize].push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(v_a)),
            src: MachineOperand::Register(MachineRegister::Virtual(v_b)),
        });
        let else_id = func.create_block("else_b");
        func.blocks[else_id as usize].push(MachineInstruction::Sub {
            dst: MachineOperand::Register(MachineRegister::Virtual(v_a)),
            src: MachineOperand::Register(MachineRegister::Virtual(v_b)),
        });
        let merge_id = func.create_block("merge_b");
        let plan = analyze_if_convertible_branch(&func, &[h, then_id, else_id, merge_id], h)
            .expect("pure diamond must be eligible for masked if-conversion");
        assert!(plan.requires_vector_mask);
        assert_eq!(plan.then_block_id, then_id);
        assert_eq!(plan.else_block_id, Some(else_id));
        assert_eq!(plan.merge_block_id, merge_id);

        func.blocks[then_id as usize].push(MachineInstruction::Call {
            target: MachineOperand::Symbol("effect".to_string()),
            num_args: 0,
        });
        assert!(
            analyze_if_convertible_branch(&func, &[h, then_id, else_id, merge_id], h).is_none(),
            "branch containing a call must stay scalar"
        );
    }

    fn make_contiguous_array_loop(aliased: bool) -> MachineFunction {
        let mut func = MachineFunction::new("array_vec");
        let v_i = func.alloc_vreg();
        let v_n = func.alloc_vreg();
        let v_src = func.alloc_vreg();
        let v_dst = if aliased { v_src } else { func.alloc_vreg() };
        let v_val = func.alloc_fp_vreg();
        let v_k = func.alloc_fp_vreg();

        let entry = func.create_block("entry");
        func.blocks[entry as usize].push(MachineInstruction::Branch {
            target: "loop".to_string(),
        });

        let loop_id = func.create_block("loop");
        let blk = &mut func.blocks[loop_id as usize];
        blk.push(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(v_val)),
            src: MachineOperand::Memory {
                base: MachineRegister::Virtual(v_src),
                offset: 0,
                index: None,
            },
            size: 4,
        });
        blk.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(v_val)),
            src: MachineOperand::Register(MachineRegister::Virtual(v_k)),
        });
        blk.push(MachineInstruction::Store {
            dst: MachineOperand::Memory {
                base: MachineRegister::Virtual(v_dst),
                offset: 0,
                index: None,
            },
            src: MachineOperand::Register(MachineRegister::Virtual(v_val)),
            size: 4,
        });
        blk.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(v_src)),
            src: MachineOperand::Immediate(4),
        });
        blk.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(v_dst)),
            src: MachineOperand::Immediate(4),
        });
        blk.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(v_i)),
            src: MachineOperand::Immediate(1),
        });
        blk.push(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(v_i)),
            rhs: MachineOperand::Register(MachineRegister::Virtual(v_n)),
        });
        blk.push(MachineInstruction::BranchCc {
            cc: ConditionCode::LessThan,
            target: "loop".to_string(),
        });
        blk.push(MachineInstruction::Branch {
            target: "exit".to_string(),
        });

        let exit_id = func.create_block("exit");
        func.blocks[exit_id as usize].push(MachineInstruction::Return);
        func.rebuild_cfg();
        func
    }

    #[test]
    fn contiguous_array_loop_vectorizes_disjoint_and_rejects_aliased() {
        let mut disjoint = make_contiguous_array_loop(false);
        let mut pass = AutoVectorizePass::new(CpuFeatures::x86_64_baseline());
        let changed = pass.run_on_function(&mut disjoint).expect("pass ok");
        assert!(changed, "disjoint contiguous array loop should vectorize");
        assert_eq!(pass.stats().loops_transformed, 1);
        assert_eq!(pass.stats().scalar_remainder_count, 1);
        assert_eq!(pass.stats().vector_instructions_emitted, 3);
        let vec_blk = disjoint
            .blocks
            .iter()
            .find(|b| b.label.ends_with("_vec_loop"))
            .expect("vec_loop block created");
        assert!(
            vec_blk
                .instructions
                .iter()
                .any(|i| matches!(i, MachineInstruction::VectorLoad { .. }))
        );
        assert!(
            vec_blk
                .instructions
                .iter()
                .any(|i| matches!(i, MachineInstruction::VectorAdd { .. }))
        );
        assert!(
            vec_blk
                .instructions
                .iter()
                .any(|i| matches!(i, MachineInstruction::VectorStore { .. }))
        );

        let mut aliased = make_contiguous_array_loop(true);
        let mut pass_alias = AutoVectorizePass::new(CpuFeatures::x86_64_baseline());
        let changed_alias = pass_alias.run_on_function(&mut aliased).expect("pass ok");
        assert!(!changed_alias, "aliased array loop must remain scalar");
        assert_eq!(pass_alias.stats().loops_transformed, 0);
        assert_eq!(
            pass_alias.stats().rejection_reasons.get("unknown_alias"),
            Some(&1)
        );
    }

    #[test]
    fn masked_diamond_select_emits_vector_cmp_and_select() {
        let mut func = MachineFunction::new("masked_diamond");
        let v_a = func.alloc_fp_vreg();
        let v_b = func.alloc_fp_vreg();
        let v_dst = func.alloc_fp_vreg();
        let vec_ty = VectorType::v4i32();
        func.set_vreg_vector_type(v_a, vec_ty);
        func.set_vreg_vector_type(v_b, vec_ty);
        func.set_vreg_vector_type(v_dst, vec_ty);
        let then_op = MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(v_dst)),
            src: MachineOperand::Register(MachineRegister::Virtual(v_b)),
        };
        let else_op = MachineInstruction::Sub {
            dst: MachineOperand::Register(MachineRegister::Virtual(v_dst)),
            src: MachineOperand::Register(MachineRegister::Virtual(v_b)),
        };
        emit_masked_diamond_select(
            &mut func,
            0,
            v_a,
            v_b,
            ConditionCode::GreaterThan,
            v_dst,
            &then_op,
            Some(&else_op),
            vec_ty,
        );
        let insts = &func.blocks[0].instructions;
        assert!(
            insts
                .iter()
                .any(|i| matches!(i, MachineInstruction::VectorCmp { .. })),
            "masked select must emit VectorCmp"
        );
        assert!(
            insts
                .iter()
                .any(|i| matches!(i, MachineInstruction::VectorSelect { .. })),
            "masked select must emit VectorSelect"
        );
        assert!(
            !insts
                .iter()
                .any(|i| matches!(i, MachineInstruction::BranchCc { .. })),
            "masked select must be completely branchless"
        );
    }
}

/// Arithmetic semantics classification used to gate SIMD legality explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArithmeticSemantics {
    /// Two's-complement wrapping integer ops (`+`, `-`, `*`, `&`, `|`, `^`).
    WrappingInt,
    /// Checked integer arithmetic (may trap on overflow) — must remain scalar.
    CheckedInt,
    /// Saturating integer arithmetic without target packed ops — must remain scalar.
    SaturatingInt,
    /// Strict IEEE-754 float (preserves NaN, signed zero, and reduction order).
    StrictIeeeFloat,
    /// Relaxed float (allows reassociation when explicitly permitted).
    FastFloat,
}

/// Check whether an operation under `semantics` is legal to vectorize.
pub fn is_arithmetic_vector_legal(semantics: ArithmeticSemantics, is_reduction: bool) -> bool {
    match semantics {
        ArithmeticSemantics::WrappingInt => true,
        ArithmeticSemantics::CheckedInt | ArithmeticSemantics::SaturatingInt => false,
        ArithmeticSemantics::StrictIeeeFloat => !is_reduction,
        ArithmeticSemantics::FastFloat => true,
    }
}

/// Emit branchless masked SIMD select for a proven-pure diamond `if`/`else` pair:
///   `mask = cmp(lhs, rhs, cc)`
///   `then_v = then_op(dst)`
///   `else_v = else_op(dst)`
///   `dst = mask ? then_v : else_v`
#[allow(clippy::too_many_arguments)]
pub fn emit_masked_diamond_select(
    func: &mut MachineFunction,
    block_idx: usize,
    lhs: VirtualRegister,
    rhs: VirtualRegister,
    cc: ConditionCode,
    dst: VirtualRegister,
    then_op: &MachineInstruction,
    else_op: Option<&MachineInstruction>,
    vec_type: VectorType,
) {
    let mask_vreg = func.alloc_fp_vreg();
    let then_vreg = func.alloc_fp_vreg();
    let else_vreg = func.alloc_fp_vreg();
    func.set_vreg_vector_type(mask_vreg, vec_type);
    func.set_vreg_vector_type(then_vreg, vec_type);
    func.set_vreg_vector_type(else_vreg, vec_type);
    func.set_vreg_vector_type(dst, vec_type);

    let rewrite_dst = |inst: &MachineInstruction, new_dst: VirtualRegister| {
        let mut v = lower_to_vector_inst(inst, vec_type);
        match &mut v {
            MachineInstruction::VectorAdd { dst: d, .. }
            | MachineInstruction::VectorSub { dst: d, .. }
            | MachineInstruction::VectorMul { dst: d, .. }
            | MachineInstruction::VectorAnd { dst: d, .. }
            | MachineInstruction::VectorOr { dst: d, .. }
            | MachineInstruction::VectorXor { dst: d, .. } => {
                *d = MachineOperand::Register(MachineRegister::Virtual(new_dst));
            }
            _ => {}
        }
        v
    };

    let blk = &mut func.blocks[block_idx];
    blk.push(MachineInstruction::Move {
        dst: MachineOperand::Register(MachineRegister::Virtual(mask_vreg)),
        src: MachineOperand::Register(MachineRegister::Virtual(lhs)),
    });
    blk.push(MachineInstruction::VectorCmp {
        dst: MachineOperand::Register(MachineRegister::Virtual(mask_vreg)),
        src: MachineOperand::Register(MachineRegister::Virtual(rhs)),
        cc,
        vec_type,
    });
    blk.push(MachineInstruction::Move {
        dst: MachineOperand::Register(MachineRegister::Virtual(then_vreg)),
        src: MachineOperand::Register(MachineRegister::Virtual(dst)),
    });
    blk.push(rewrite_dst(then_op, then_vreg));
    blk.push(MachineInstruction::Move {
        dst: MachineOperand::Register(MachineRegister::Virtual(else_vreg)),
        src: MachineOperand::Register(MachineRegister::Virtual(dst)),
    });
    if let Some(op) = else_op {
        blk.push(rewrite_dst(op, else_vreg));
    }
    blk.push(MachineInstruction::VectorSelect {
        dst: MachineOperand::Register(MachineRegister::Virtual(then_vreg)),
        src: MachineOperand::Register(MachineRegister::Virtual(else_vreg)),
        mask: MachineOperand::Register(MachineRegister::Virtual(mask_vreg)),
        vec_type,
    });
    blk.push(MachineInstruction::Move {
        dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
        src: MachineOperand::Register(MachineRegister::Virtual(then_vreg)),
    });
}

/// Attempt to if-convert a pure 3- or 4-block diamond/triangle loop into
/// branchless masked SIMD (`VectorCmp` + `VectorSelect`) when both arms are
/// single side-effect-free arithmetic updates on the same accumulator register.
fn try_vectorize_if_convertible_loop(
    func: &mut MachineFunction,
    header_block_id: u32,
    vec_type: VectorType,
) -> bool {
    let dom = DominatorTree::compute(func);
    let loop_info = LoopInfo::analyze(func, &dom);
    let Some(nat_loop) = loop_info.loops.get(&header_block_id) else {
        return false;
    };
    let mut block_ids: Vec<u32> = nat_loop.block_ids.iter().copied().collect();
    block_ids.sort_unstable();
    let Some(plan) = analyze_if_convertible_branch(func, &block_ids, header_block_id) else {
        return false;
    };

    let Some(header_idx) = func
        .blocks
        .iter()
        .position(|b| b.id == plan.header_block_id)
    else {
        return false;
    };
    let Some(then_idx) = func.blocks.iter().position(|b| b.id == plan.then_block_id) else {
        return false;
    };
    let else_idx = plan
        .else_block_id
        .and_then(|id| func.blocks.iter().position(|b| b.id == id));

    let h_insts = &func.blocks[header_idx].instructions;
    if h_insts.len() < 3 {
        return false;
    }
    let (lhs, rhs, cc) = match (&h_insts[h_insts.len() - 3], &h_insts[h_insts.len() - 2]) {
        (
            MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(lhs)),
                rhs: MachineOperand::Register(MachineRegister::Virtual(rhs)),
            },
            MachineInstruction::BranchCc { cc, .. },
        ) => (*lhs, *rhs, *cc),
        _ => return false,
    };

    let t_insts = &func.blocks[then_idx].instructions;
    if t_insts.len() != 2 {
        return false;
    }
    let then_op = t_insts[0].clone();
    let then_dst = match &then_op {
        MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(d)),
            ..
        }
        | MachineInstruction::Sub {
            dst: MachineOperand::Register(MachineRegister::Virtual(d)),
            ..
        }
        | MachineInstruction::Mul {
            dst: MachineOperand::Register(MachineRegister::Virtual(d)),
            ..
        }
        | MachineInstruction::And {
            dst: MachineOperand::Register(MachineRegister::Virtual(d)),
            ..
        }
        | MachineInstruction::Or {
            dst: MachineOperand::Register(MachineRegister::Virtual(d)),
            ..
        }
        | MachineInstruction::Xor {
            dst: MachineOperand::Register(MachineRegister::Virtual(d)),
            ..
        } => *d,
        _ => return false,
    };
    if func.vreg_class(lhs) != RegisterClass::Float
        || func.vreg_class(rhs) != RegisterClass::Float
        || func.vreg_class(then_dst) != RegisterClass::Float
    {
        return false;
    }

    let else_op = if let Some(ei) = else_idx {
        let e_insts = &func.blocks[ei].instructions;
        if e_insts.len() != 2 {
            return false;
        }
        let op = e_insts[0].clone();
        let edst = match &op {
            MachineInstruction::Add {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                ..
            }
            | MachineInstruction::Sub {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                ..
            }
            | MachineInstruction::Mul {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                ..
            }
            | MachineInstruction::And {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                ..
            }
            | MachineInstruction::Or {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                ..
            }
            | MachineInstruction::Xor {
                dst: MachineOperand::Register(MachineRegister::Virtual(d)),
                ..
            } => *d,
            _ => return false,
        };
        if edst != then_dst {
            return false;
        }
        Some(op)
    } else {
        None
    };

    let Some(merge_idx) = func.blocks.iter().position(|b| b.id == plan.merge_block_id) else {
        return false;
    };
    let merge_lbl = func.blocks[merge_idx].label.clone();

    // Flatten header -> masked select -> merge.
    let h_len = func.blocks[header_idx].instructions.len();
    func.blocks[header_idx].instructions.truncate(h_len - 3);
    emit_masked_diamond_select(
        func,
        header_idx,
        lhs,
        rhs,
        cc,
        then_dst,
        &then_op,
        else_op.as_ref(),
        vec_type,
    );
    func.blocks[header_idx]
        .instructions
        .push(MachineInstruction::Branch { target: merge_lbl });
    func.blocks[then_idx].instructions.clear();
    if let Some(ei) = else_idx {
        func.blocks[ei].instructions.clear();
    }
    func.blocks.retain(|b| !b.instructions.is_empty());
    func.rebuild_cfg();
    true
}

/// Summary of a simple multi-block loop body analyzed for masked if-conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IfConversionPlan {
    pub header_block_id: u32,
    pub then_block_id: u32,
    pub else_block_id: Option<u32>,
    pub merge_block_id: u32,
    pub requires_vector_mask: bool,
}

/// Analyze a multi-block natural loop for simple diamond/triangle `if`/`else`
/// control flow eligible for masked vectorization (`VectorCmp` + `VectorBlend`).
/// Returns `None` if any branch contains calls, memory writes, or nested flow.
pub fn analyze_if_convertible_branch(
    func: &MachineFunction,
    block_ids: &[u32],
    header_id: u32,
) -> Option<IfConversionPlan> {
    if !(block_ids.len() == 3 || block_ids.len() == 4) {
        return None;
    }
    let header = func.blocks.iter().find(|b| b.id == header_id)?;
    let has_cond_branch = header
        .instructions
        .iter()
        .any(|i| matches!(i, MachineInstruction::BranchCc { .. }));
    if !has_cond_branch {
        return None;
    }
    let arm_ids: Vec<u32> = block_ids
        .iter()
        .copied()
        .filter(|&id| id != header_id)
        .collect();
    // Every block in the candidate diamond/triangle must be side-effect-free.
    for &id in &arm_ids {
        let blk = func.blocks.iter().find(|b| b.id == id)?;
        for inst in &blk.instructions {
            match inst {
                MachineInstruction::Call { .. }
                | MachineInstruction::Store { .. }
                | MachineInstruction::Load { .. }
                | MachineInstruction::AtomicLoad { .. }
                | MachineInstruction::AtomicStore { .. } => return None,
                _ => {}
            }
        }
    }
    let merge_block_id = *arm_ids.last()?;
    let then_block_id = arm_ids[0];
    let else_block_id = if arm_ids.len() == 3 {
        Some(arm_ids[1])
    } else {
        None
    };
    Some(IfConversionPlan {
        header_block_id: header_id,
        then_block_id,
        else_block_id,
        merge_block_id,
        requires_vector_mask: true,
    })
}

/// Pair of adjacent, independent, same-opcode instructions eligible for SLP packing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlpPair {
    pub first_idx: usize,
    pub second_idx: usize,
    pub vec_type: VectorType,
}

impl VectorType {
    /// Two-lane `f32` pair used by SLP packing before widening to `v4f32`.
    pub const fn v2f32_pair() -> Self {
        Self {
            element_type: crate::opt::VectorElementType::F32,
            lanes: 2,
        }
    }
}

/// Discover adjacent independent isomorphic arithmetic pairs eligible for SLP packing.
pub fn analyze_slp_pairs(instructions: &[MachineInstruction]) -> Vec<SlpPair> {
    let mut pairs = Vec::new();
    let mut i = 0usize;
    while i + 1 < instructions.len() {
        let a = &instructions[i];
        let b = &instructions[i + 1];
        let vec_type = match (a, b) {
            (
                MachineInstruction::FAdd { size: 4, .. },
                MachineInstruction::FAdd { size: 4, .. },
            )
            | (
                MachineInstruction::FSub { size: 4, .. },
                MachineInstruction::FSub { size: 4, .. },
            )
            | (
                MachineInstruction::FMul { size: 4, .. },
                MachineInstruction::FMul { size: 4, .. },
            ) => Some(VectorType::v2f32_pair()),
            (
                MachineInstruction::FAdd { size: 8, .. },
                MachineInstruction::FAdd { size: 8, .. },
            )
            | (
                MachineInstruction::FSub { size: 8, .. },
                MachineInstruction::FSub { size: 8, .. },
            )
            | (
                MachineInstruction::FMul { size: 8, .. },
                MachineInstruction::FMul { size: 8, .. },
            ) => Some(VectorType::v2f64()),
            (MachineInstruction::Add { .. }, MachineInstruction::Add { .. })
            | (MachineInstruction::Sub { .. }, MachineInstruction::Sub { .. })
            | (MachineInstruction::Mul { .. }, MachineInstruction::Mul { .. }) => {
                Some(VectorType::v2i64())
            }
            _ => None,
        };
        if let Some(vt) = vec_type {
            let a_defs = a.defs();
            let b_defs = b.defs();
            let b_uses = b.uses();
            let a_uses = a.uses();
            let independent = a_defs
                .iter()
                .all(|d| !b_uses.contains(d) && !b_defs.contains(d))
                && b_defs.iter().all(|d| !a_uses.contains(d));
            if independent {
                pairs.push(SlpPair {
                    first_idx: i,
                    second_idx: i + 1,
                    vec_type: vt,
                });
                i += 2;
                continue;
            }
        }
        i += 1;
    }
    pairs
}
