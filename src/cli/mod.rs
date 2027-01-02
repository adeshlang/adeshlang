//! CLI module - Command-line interface components
//!
//! This module provides modularized CLI functionality including:
//! - Memory statistics reporting
//! - AST validation and heap allocation checking
//! - Source code parsing with safety checks
//! - Path resolution utilities
//! - AOT compilation utilities
//! - Backend execution runners
//! - IR dumping utilities
//! - Compile directive handling
//! - Command implementations
//! - FFI configuration

// Re-export toolchain CLI for backward compatibility
pub use crate::toolchain::cli::*;

// Submodules
pub mod adi;
pub mod adob_cli;
pub mod aot_utils;
pub mod backends;
pub mod build;
pub mod build_args;
pub mod commands;
pub mod config;
pub mod directives;
pub mod editor_launcher;
pub mod import_linking;
pub mod import_safety;
pub mod inspect_ir;
pub mod ir_utils;
mod literal_output;
pub mod memory_stats;
pub mod native_engine;
// ARO observatory integration is native-only (SQLite/terminal/OS metrics).
#[cfg(feature = "monitor")]
pub mod observatory;
pub mod parsing;
pub mod path_utils;
pub mod static_imports;
pub mod target_cmd;
pub mod trace;
pub mod ui;
pub mod validation;
pub mod wasm_cmd;

// Re-export key types and functions for convenience
pub use build_args::BuildArgParser;
pub use memory_stats::MemoryStats;
