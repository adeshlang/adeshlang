//! WASM optimization levels mapped from the shared CLI `-O*` flags.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WasmOptLevel {
    /// Debug-friendly: no opcode rewriting.
    O0,
    /// Local peephole only (tee folding, redundant get/set removal).
    O1,
    /// Standard: constant folding, strength reduction, algebraic simplify, DCE tails.
    O2,
    /// Aggressive: O2 + extra peephole iterations.
    O3,
    /// Size-biased: O2 patterns that shrink code; prefer tee/drop removal.
    Os,
    /// Aggressive size: Os + more iterations / drop of redundant consts.
    Oz,
}

impl WasmOptLevel {
    pub fn from_u8(v: u8) -> Self {
        match v {
            0 => Self::O0,
            1 => Self::O1,
            2 => Self::O2,
            3 => Self::O3,
            4 => Self::Os,
            _ => Self::Oz,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::O0 => "O0",
            Self::O1 => "O1",
            Self::O2 => "O2",
            Self::O3 => "O3",
            Self::Os => "Os",
            Self::Oz => "Oz",
        }
    }

    pub fn peephole_iterations(self) -> usize {
        match self {
            Self::O0 => 0,
            Self::O1 => 1,
            Self::O2 | Self::Os => 3,
            Self::O3 | Self::Oz => 6,
        }
    }

    pub fn enable_const_fold(self) -> bool {
        !matches!(self, Self::O0 | Self::O1)
    }

    pub fn enable_strength_reduction(self) -> bool {
        !matches!(self, Self::O0 | Self::O1)
    }
}
