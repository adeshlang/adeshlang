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

    pub fn inline_instruction_budget(&self) -> usize {
        match self {
            Self::O2 => 100,
            Self::O3 => 160,
            Self::O0 | Self::O1 | Self::Os | Self::Oz => 0,
        }
    }

    pub fn peephole_level(&self) -> u8 {
        match self {
            Self::O0 => 0,
            Self::O1 => 1,
            Self::O2 => 2,
            Self::O3 => 3,
            Self::Os => 4,
            Self::Oz => 5,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::OptLevel;

    #[test]
    fn size_modes_disable_inlining() {
        assert_eq!(OptLevel::O0.inline_instruction_budget(), 0);
        assert_eq!(OptLevel::O1.inline_instruction_budget(), 0);
        assert_eq!(OptLevel::Os.inline_instruction_budget(), 0);
        assert_eq!(OptLevel::Oz.inline_instruction_budget(), 0);
    }

    #[test]
    fn speed_modes_have_bounded_inlining() {
        assert_eq!(OptLevel::O2.inline_instruction_budget(), 100);
        assert_eq!(OptLevel::O3.inline_instruction_budget(), 160);
        assert!(
            OptLevel::O3.inline_instruction_budget() > OptLevel::O2.inline_instruction_budget()
        );
    }

    #[test]
    fn peephole_policy_preserves_all_levels() {
        assert_eq!(OptLevel::O0.peephole_level(), 0);
        assert_eq!(OptLevel::O1.peephole_level(), 1);
        assert_eq!(OptLevel::O2.peephole_level(), 2);
        assert_eq!(OptLevel::O3.peephole_level(), 3);
        assert_eq!(OptLevel::Os.peephole_level(), 4);
        assert_eq!(OptLevel::Oz.peephole_level(), 5);
    }
}
