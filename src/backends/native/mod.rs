//! Self-Contained Native Compiler Backend & Pipeline.

mod boxing_report;
mod checked_int;
pub mod coroutine;
mod loop_types;
pub(crate) mod loop_variables;
pub mod lower;
pub mod reg_loop_opt;
pub(crate) mod scalar_structs;
pub(crate) mod struct_params;
mod throw_analysis;
mod uncaught;
pub mod vir_lower;

pub(in crate::backends) use lower::cast_kind;

pub use boxing_report::boxing_report;
pub use lower::{
    FunctionLoweringContext, NativeLoweringError, lower_hir_module, lower_hir_module_with_base,
};
pub use uncaught::use_only_output;
pub use vir_lower::vir_to_machine_ir;
