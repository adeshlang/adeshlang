//! Conservative automatic vectorization analysis for WASM (Phase 25).
//!
//! This module decides whether a simple counted loop is safe to lower with
//! SIMD128. It fails closed: uncertain aliasing / bounds → scalar remark.

use super::features::WasmFeatureSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VectorizeDecision {
    Vectorize {
        lane_count: u32,
        element_bytes: u32,
        remark: String,
    },
    Scalar {
        reason: String,
    },
}

#[derive(Clone, Debug)]
pub struct LoopVectorizeQuery {
    pub trip_count_known: bool,
    pub trip_count: Option<u32>,
    pub independent_iterations: bool,
    pub stride_bytes: u32,
    pub element_bytes: u32,
    pub may_alias: bool,
    pub reduction: bool,
    pub floating_point: bool,
    pub alignment_bytes: u32,
}

pub fn decide_vectorization(
    q: &LoopVectorizeQuery,
    features: &WasmFeatureSet,
) -> VectorizeDecision {
    if !features.simd128 {
        return VectorizeDecision::Scalar {
            reason: "simd128 feature disabled".into(),
        };
    }
    if q.may_alias {
        return VectorizeDecision::Scalar {
            reason: "may-alias memory references".into(),
        };
    }
    if !q.independent_iterations {
        return VectorizeDecision::Scalar {
            reason: "loop-carried dependence".into(),
        };
    }
    if q.floating_point {
        // Avoid reassociation / contraction changes unless explicitly allowed later.
        return VectorizeDecision::Scalar {
            reason: "floating-point reassociation restricted".into(),
        };
    }
    if q.reduction {
        return VectorizeDecision::Scalar {
            reason: "reductions not yet profitable on WASM SIMD path".into(),
        };
    }
    if q.stride_bytes != q.element_bytes {
        return VectorizeDecision::Scalar {
            reason: "non-unit stride".into(),
        };
    }
    if q.element_bytes == 0 || 16 % q.element_bytes != 0 {
        return VectorizeDecision::Scalar {
            reason: "element size not SIMD128-friendly".into(),
        };
    }
    let lanes = 16 / q.element_bytes;
    if q.trip_count_known {
        if let Some(n) = q.trip_count {
            if n < lanes {
                return VectorizeDecision::Scalar {
                    reason: format!("trip count {n} below profitability threshold {lanes}"),
                };
            }
        }
    } else {
        return VectorizeDecision::Scalar {
            reason: "unknown trip count".into(),
        };
    }
    if q.alignment_bytes < 16 && q.alignment_bytes != 0 {
        // Still allow with scalar remainder epilogue — mark remark.
        return VectorizeDecision::Vectorize {
            lane_count: lanes,
            element_bytes: q.element_bytes,
            remark: "misaligned base; will peel scalar remainder".into(),
        };
    }
    VectorizeDecision::Vectorize {
        lane_count: lanes,
        element_bytes: q.element_bytes,
        remark: format!("vectorized i32x{lanes}-style loop"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_without_feature() {
        let q = LoopVectorizeQuery {
            trip_count_known: true,
            trip_count: Some(64),
            independent_iterations: true,
            stride_bytes: 4,
            element_bytes: 4,
            may_alias: false,
            reduction: false,
            floating_point: false,
            alignment_bytes: 16,
        };
        assert!(matches!(
            decide_vectorization(&q, &WasmFeatureSet::default()),
            VectorizeDecision::Scalar { .. }
        ));
    }

    #[test]
    fn accepts_simple_i32_loop() {
        let feats = WasmFeatureSet {
            simd128: true,
            ..Default::default()
        };
        let q = LoopVectorizeQuery {
            trip_count_known: true,
            trip_count: Some(64),
            independent_iterations: true,
            stride_bytes: 4,
            element_bytes: 4,
            may_alias: false,
            reduction: false,
            floating_point: false,
            alignment_bytes: 16,
        };
        assert!(matches!(
            decide_vectorization(&q, &feats),
            VectorizeDecision::Vectorize { lane_count: 4, .. }
        ));
    }
}
