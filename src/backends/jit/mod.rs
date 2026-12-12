//! JIT Backend Module
//!
//! Just-In-Time compilation backends for AdeshLang:
//! - Native: True native machine code JIT (`--njit` / `--adesh-jit`)
//! - Optimizations: Shared recursion optimization config

#![allow(ambiguous_glob_reexports)]

pub mod native;
pub mod optimizations;

pub use native::*;
pub use optimizations::*;

// Re-export common backend modules so submodules can access them via super::
pub use self::optimizations as recursion_opt;
pub use super::common::builtins;
pub use super::common::heap as unsafe_heap;
pub use super::common::lir;
pub use super::common::lir::lower as lir_lower;
