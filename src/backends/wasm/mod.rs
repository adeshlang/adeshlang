pub mod async_sm;
pub mod compiler;
#[cfg(not(target_arch = "wasm32"))]
pub mod component;
mod dates;
pub mod encoder;
pub mod instructions;
pub mod net_host;
pub mod standalone;
mod static_calls;
pub mod wasi;
#[cfg(not(target_arch = "wasm32"))]
pub mod wit_abi;

pub use compiler::WasmAbi;
pub use compiler::compile_to_file;
pub use compiler::compile_to_file_with_base;
pub use compiler::compile_to_file_with_base_and_abi;
pub use compiler::write_js_loader;
