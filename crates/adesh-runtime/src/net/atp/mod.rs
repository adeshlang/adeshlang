//! ATP — Adesh Transport Protocol (unified runtime engine).
//!
//! Pure protocol implementation shared by Interpreter, NJIT, Cranelift/Tiered/
//! Adaptive JIT, and Native AOT. Driven on the Phase 20 async executor (no Tokio).
//!
//! Interpreter-facing Value wrappers live in `src/runtime/stdlib_src/atp/api.rs`
//! and re-export this engine.

// Protocol modules are a large, intentional port from the interpreter stdlib.
// Keep style lints from blocking production wiring; correctness lints still apply.
#![allow(clippy::too_many_arguments)]
#![allow(clippy::collapsible_if)]
#![allow(clippy::collapsible_match)]
#![allow(clippy::field_reassign_with_default)]
#![allow(clippy::new_without_default)]
#![allow(clippy::len_without_is_empty)]
#![allow(clippy::derivable_impls)]
#![allow(clippy::unwrap_or_default)]

pub mod ack;
pub mod config;
pub mod congestion;
pub mod connection;
pub mod engine;
pub mod errors;
pub mod flow;
pub mod handshake;
pub mod id;
pub mod identity;
pub mod loss_sim;
pub mod memory;
pub mod message;
pub mod path;
pub mod reliability;
pub mod router;
pub mod scheduler;
pub mod security;
pub mod stream;
pub mod timer;
pub mod token;
pub mod wire;

#[cfg(test)]
mod fuzz;
#[cfg(test)]
mod tests;

pub use config::AtpConfig;
pub use engine::{AtpEngine, Delivery, SendRequest};
pub use errors::{AtpError, AtpResult};
pub use id::{ConnectionHandle, ConnectionId};
pub use identity::IdentityKeyPair;
pub use stream::Priority;
