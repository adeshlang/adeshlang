pub mod async_sm;
pub mod atomics;
pub mod autovec;
pub mod bulk_memory;
pub mod compiler;
#[cfg(not(target_arch = "wasm32"))]
pub mod component;
mod compile_eval;
mod collections_rt;
mod dates;
pub mod encoder;
pub mod features;
pub mod instructions;
pub mod net_host;
pub mod opt;
pub mod simd;
pub mod standalone;
mod static_calls;
pub mod tail_call;
pub mod vectorize;
pub mod wasi;
#[cfg(not(target_arch = "wasm32"))]
pub mod wasi_http_host;
#[cfg(not(target_arch = "wasm32"))]
pub mod wit_abi;

pub use compiler::WasmAbi;
pub use compiler::compile_to_file;
pub use compiler::compile_to_file_with_base;
pub use compiler::compile_to_file_with_base_and_abi;
pub use compiler::write_js_loader;
pub use features::{WasmCompileOptions, WasmFeatureSet, WasmTargetProfile};
