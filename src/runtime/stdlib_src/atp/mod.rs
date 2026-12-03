//! ATP — Adesh Transport Protocol
//!
//! Protocol engine lives in `adesh_runtime::net::atp` so Interpreter, NJIT,
//! Cranelift/Tiered/Adaptive JIT, and Native AOT share one implementation.
//! This module keeps the AdeshLang `Value` API surface (`api.rs`).

pub mod api;

pub use adesh_runtime::net::atp::{
    AtpConfig, AtpEngine, AtpError, AtpResult, ConnectionHandle, ConnectionId, Delivery,
    IdentityKeyPair, Priority, SendRequest, ack, config, congestion, connection, engine, errors,
    flow, handshake, id, identity, loss_sim, memory, message, path, reliability, router, scheduler,
    security, stream, timer, token, wire,
};
pub use api::{build_atp_module_object, register_all};
