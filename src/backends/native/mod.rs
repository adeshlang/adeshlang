//! Self-Contained Native Compiler Backend & Pipeline.

mod checked_int;
pub mod coroutine;
pub mod lower;
pub mod reg_loop_opt;
mod scalar_structs;
mod throw_analysis;
pub mod vir_lower;

pub use lower::{
    FunctionLoweringContext, NativeLoweringError, lower_hir_module, lower_hir_module_with_base,
};
pub use vir_lower::vir_to_machine_ir;
