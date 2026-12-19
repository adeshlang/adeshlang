//! SIMD / Vector Type Representation, Cost Model, and CPU Feature Support.
//!
//! Prepares target-independent vector structures, loop independence checking,
//! and feature detection flags (SSE2, SSE4.2, AVX, AVX2, AVX-512).

use serde::{Deserialize, Serialize};

/// Vector Element Type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum VectorElementType {
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
}

impl VectorElementType {
    pub const fn is_floating_point(&self) -> bool {
        matches!(self, VectorElementType::F32 | VectorElementType::F64)
    }

    pub const fn is_integer(&self) -> bool {
        !self.is_floating_point()
    }
}

/// Target-Independent Vector Type (e.g. `<4 x f32>`, `<8 x i32>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VectorType {
    pub element_type: VectorElementType,
    pub lanes: u16,
}

impl VectorType {
    pub const fn v16i8() -> Self {
        Self {
            element_type: VectorElementType::I8,
            lanes: 16,
        }
    }

    pub const fn v8i16() -> Self {
        Self {
            element_type: VectorElementType::I16,
            lanes: 8,
        }
    }

    pub const fn v4i32() -> Self {
        Self {
            element_type: VectorElementType::I32,
            lanes: 4,
        }
    }

    pub const fn v8i32() -> Self {
        Self {
            element_type: VectorElementType::I32,
            lanes: 8,
        }
    }

    pub const fn v2i64() -> Self {
        Self {
            element_type: VectorElementType::I64,
            lanes: 2,
        }
    }

    pub const fn v4f32() -> Self {
        Self {
            element_type: VectorElementType::F32,
            lanes: 4,
        }
    }

    pub const fn v8f32() -> Self {
        Self {
            element_type: VectorElementType::F32,
            lanes: 8,
        }
    }

    pub const fn v2f64() -> Self {
        Self {
            element_type: VectorElementType::F64,
            lanes: 2,
        }
    }

    pub const fn v4f64() -> Self {
        Self {
            element_type: VectorElementType::F64,
            lanes: 4,
        }
    }

    pub fn total_bits(&self) -> usize {
        let elem_bits = match self.element_type {
            VectorElementType::I8 => 8,
            VectorElementType::I16 => 16,
            VectorElementType::I32 | VectorElementType::F32 => 32,
            VectorElementType::I64 | VectorElementType::F64 => 64,
        };
        elem_bits * self.lanes as usize
    }

    pub fn total_bytes(&self) -> usize {
        self.total_bits().div_ceil(8)
    }

    pub fn alignment(&self) -> usize {
        match self.total_bits() {
            64 => 8,
            128 => 16,
            256 => 32,
            512 => 64,
            _ => 16,
        }
    }

    pub fn is_floating_point(&self) -> bool {
        matches!(
            self.element_type,
            VectorElementType::F32 | VectorElementType::F64
        )
    }

    pub fn is_integer(&self) -> bool {
        !self.is_floating_point()
    }
}

/// CPU Feature Flags for Vector Operations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct CpuFeatures {
    pub has_sse2: bool,
    pub has_sse42: bool,
    pub has_avx: bool,
    pub has_avx2: bool,
    pub has_avx512: bool,
    pub has_neon: bool,
    pub has_rvv: bool,
}

impl CpuFeatures {
    /// Detect the SIMD ISA available on the current host.
    ///
    /// This is intentionally conservative: it only reports features that Rust
    /// can query safely on the current architecture.  Cross-compiled AOT
    /// builds should use an explicit target profile instead of this method.
    pub fn detect_host() -> Self {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        {
            return Self {
                has_sse2: std::is_x86_feature_detected!("sse2"),
                has_sse42: std::is_x86_feature_detected!("sse4.2"),
                has_avx: std::is_x86_feature_detected!("avx"),
                has_avx2: std::is_x86_feature_detected!("avx2"),
                has_avx512: std::is_x86_feature_detected!("avx512f"),
                has_neon: false,
                // Rust does not currently expose a stable RVV feature query.
                has_rvv: false,
            };
        }

        #[cfg(target_arch = "aarch64")]
        {
            return Self::aarch64_neon();
        }

        #[cfg(target_arch = "riscv64")]
        {
            // RVV is target/OS-specific and must be selected explicitly until
            // a stable runtime feature query is available.
            return Self::default();
        }

        #[allow(unreachable_code)]
        Self::default()
    }

    pub fn x86_64_baseline() -> Self {
        Self {
            has_sse2: true,
            has_sse42: false,
            has_avx: false,
            has_avx2: false,
            has_avx512: false,
            has_neon: false,
            has_rvv: false,
        }
    }

    pub fn x86_64_modern() -> Self {
        Self {
            has_sse2: true,
            has_sse42: true,
            has_avx: true,
            has_avx2: true,
            has_avx512: false,
            has_neon: false,
            has_rvv: false,
        }
    }

    pub fn aarch64_neon() -> Self {
        Self {
            has_sse2: false,
            has_sse42: false,
            has_avx: false,
            has_avx2: false,
            has_avx512: false,
            has_neon: true,
            has_rvv: false,
        }
    }

    pub fn riscv64_rvv() -> Self {
        Self {
            has_sse2: false,
            has_sse42: false,
            has_avx: false,
            has_avx2: false,
            has_avx512: false,
            has_neon: false,
            has_rvv: true,
        }
    }

    pub fn has_any_simd(&self) -> bool {
        self.has_sse2
            || self.has_sse42
            || self.has_avx
            || self.has_avx2
            || self.has_avx512
            || self.has_neon
            || self.has_rvv
    }
}

/// Execution strategy compared by [`VectorCostModel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExecutionStrategy {
    Scalar,
    ScalarIlp4,
    Simd128,
    Simd256,
}

/// Workload features used to compare scalar, 4-way ILP, 128-bit SIMD, and 256-bit SIMD.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CostModelInputs {
    pub trip_count: Option<u64>,
    pub has_remainder: bool,
    pub aligned_access: bool,
    pub register_pressure: usize,
    pub has_loop_carried_reduction: bool,
    pub has_memory_ops: bool,
}

impl Default for CostModelInputs {
    fn default() -> Self {
        Self {
            trip_count: None,
            has_remainder: true,
            aligned_access: false,
            register_pressure: 4,
            has_loop_carried_reduction: false,
            has_memory_ops: false,
        }
    }
}

/// Vector Cost Model for Auto-Vectorization Profitability Analysis.
#[derive(Debug, Clone)]
pub struct VectorCostModel {
    pub features: CpuFeatures,
}

impl VectorCostModel {
    pub fn new(features: CpuFeatures) -> Self {
        Self { features }
    }

    /// Estimate cost reduction ratio for vectorizing a loop with the given vector type.
    pub fn estimated_speedup(&self, vec_ty: VectorType) -> f64 {
        let bits = vec_ty.total_bits();
        if bits == 128
            && (self.features.has_sse2 || self.features.has_neon || self.features.has_rvv)
        {
            (vec_ty.lanes as f64) * 0.75
        } else if bits == 256 && (self.features.has_avx2 || self.features.has_rvv) {
            (vec_ty.lanes as f64) * 0.85
        } else if bits == 512 && self.features.has_avx512 {
            (vec_ty.lanes as f64) * 0.90
        } else {
            1.0 // No vectorization advantage without hardware support
        }
    }

    /// Estimate relative cost per iteration (lower is better).
    /// Returns `f64::INFINITY` if the CPU does not support the requested strategy.
    pub fn estimate_cost(&self, strategy: ExecutionStrategy, inputs: &CostModelInputs) -> f64 {
        let pressure_penalty = if inputs.register_pressure > 12 {
            1.45
        } else if inputs.register_pressure > 8 {
            1.15
        } else {
            1.0
        };
        let unaligned_penalty = if inputs.has_memory_ops && !inputs.aligned_access {
            1.20
        } else {
            1.0
        };
        let rem_overhead = match inputs.trip_count {
            Some(tc) if tc > 0 && inputs.has_remainder => {
                let lanes = match strategy {
                    ExecutionStrategy::Simd256 => 8.0,
                    ExecutionStrategy::Simd128 | ExecutionStrategy::ScalarIlp4 => 4.0,
                    ExecutionStrategy::Scalar => 1.0,
                };
                if tc < lanes as u64 {
                    10.0
                } else {
                    1.0 + (lanes / tc as f64) * 0.5
                }
            }
            Some(0) => 10.0,
            _ => 1.0,
        };

        match strategy {
            ExecutionStrategy::Scalar => 1.0,
            ExecutionStrategy::ScalarIlp4 => {
                let base = if inputs.has_loop_carried_reduction {
                    0.42
                } else {
                    0.65
                };
                base * pressure_penalty * rem_overhead
            }
            ExecutionStrategy::Simd128 => {
                if !(self.features.has_sse2 || self.features.has_neon || self.features.has_rvv) {
                    return f64::INFINITY;
                }
                0.33 * unaligned_penalty * pressure_penalty * rem_overhead
            }
            ExecutionStrategy::Simd256 => {
                if !(self.features.has_avx2 || self.features.has_rvv) {
                    return f64::INFINITY;
                }
                0.20 * unaligned_penalty * pressure_penalty * rem_overhead
            }
        }
    }

    /// Select the lowest-cost legal strategy supported by the target CPU features.
    pub fn choose_strategy(&self, inputs: &CostModelInputs) -> ExecutionStrategy {
        if let Some(tc) = inputs.trip_count
            && tc < 4
        {
            return ExecutionStrategy::Scalar;
        }
        let candidates = [
            ExecutionStrategy::Scalar,
            ExecutionStrategy::ScalarIlp4,
            ExecutionStrategy::Simd128,
            ExecutionStrategy::Simd256,
        ];
        candidates
            .into_iter()
            .min_by(|&a, &b| {
                self.estimate_cost(a, inputs)
                    .total_cmp(&self.estimate_cost(b, inputs))
            })
            .unwrap_or(ExecutionStrategy::Scalar)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_model_never_selects_unsupported_simd_and_guards_short_trips() {
        let scalar_only = VectorCostModel::new(CpuFeatures::default());
        let long_loop = CostModelInputs {
            trip_count: Some(10_000),
            has_loop_carried_reduction: true,
            ..Default::default()
        };
        assert_eq!(
            scalar_only.choose_strategy(&long_loop),
            ExecutionStrategy::ScalarIlp4
        );

        let sse2 = VectorCostModel::new(CpuFeatures::x86_64_baseline());
        assert_eq!(sse2.choose_strategy(&long_loop), ExecutionStrategy::Simd128);
        assert!(
            sse2.estimate_cost(ExecutionStrategy::Simd256, &long_loop)
                .is_infinite()
        );

        let avx2 = VectorCostModel::new(CpuFeatures::x86_64_modern());
        assert_eq!(avx2.choose_strategy(&long_loop), ExecutionStrategy::Simd256);

        let short_loop = CostModelInputs {
            trip_count: Some(3),
            ..Default::default()
        };
        assert_eq!(avx2.choose_strategy(&short_loop), ExecutionStrategy::Scalar);
    }
}
