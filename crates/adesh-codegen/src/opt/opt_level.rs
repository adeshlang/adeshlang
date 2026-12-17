//! Optimization level definitions and configuration.

use serde::{Deserialize, Serialize};

/// Optimization levels supported by the native code generation pipeline.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Default,
)]
pub enum OptLevel {
    /// No optimization: fastest compile times, straightforward debuggable code.
    O0,
    /// Basic optimizations: constant folding, copy propagation, DCE, basic peephole.
    O1,
    /// Production optimization: aggressive instruction selection, move coalescing,
    /// CSE, branch optimization, stack frame minimization, and LTO deduplication.
    #[default]
    O2,
    /// Maximum optimization: aggressive inlining, unrolling hints, loop optimizations.
    O3,
    /// Size optimization: prioritize compact binary size over minor speed gains.
    Os,
    /// Aggressive size optimization: eliminate all optional alignment and inlining.
    Oz,
}

impl OptLevel {
    /// Resolve the native JIT default, including the compatibility override.
    pub fn jit_default() -> Self {
        match std::env::var("ADESH_JIT_OPT_LEVEL")
            .ok()
            .as_deref()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("o0") | Some("0") => Self::O0,
            Some("o1") | Some("1") => Self::O1,
            Some("o2") | Some("2") => Self::O2,
            Some("o3") | Some("3") => Self::O3,
            Some("os") => Self::Os,
            Some("oz") => Self::Oz,
            _ => Self::O2,
        }
    }

    /// True if any optimizations should be applied.
    pub fn is_optimized(&self) -> bool {
        !matches!(self, Self::O0)
    }

    /// True if aggressive optimizations (CSE, coalescing, loop weighting) are enabled.
    pub fn is_aggressive(&self) -> bool {
        matches!(self, Self::O2 | Self::O3 | Self::Os | Self::Oz)
    }

    /// True if size is prioritized over speed.
    pub fn is_size_optimized(&self) -> bool {
        matches!(self, Self::Os | Self::Oz)
    }

    /// Maximum number of iterative optimization pass cycles.
    pub fn max_pass_iterations(&self) -> usize {
        match self {
            Self::O0 => 0,
            Self::O1 => 1,
            Self::O2 => 4,
            Self::O3 => 8,
            Self::Os | Self::Oz => 3,
        }
    }
}
