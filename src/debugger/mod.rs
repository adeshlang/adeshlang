//! The debugger: `adesh debug-adapter` and its counterpart in the program.
//!
//! An editor starts the adapter, and talks to it in the Debug Adapter Protocol.
//! The adapter runs the program with the interpreter in another process. That
//! process connects back (see [`session`]) and does everything that needs the
//! state of the program; `execution::runtime_core::debug` stops it between
//! statements.

pub mod adapter;
pub(crate) mod breakpoints;
pub(crate) mod protocol;
pub mod session;
pub(crate) mod source_map;
pub(crate) mod values;

use std::sync::atomic::{AtomicBool, Ordering};

static ENABLED: AtomicBool = AtomicBool::new(false);

/// Whether this process runs a program for the debugger.
#[inline(always)]
pub fn is_enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Names the port and the secret of the adapter: `port:secret`.
const VARIABLE: &str = "ADESH_DEBUG_SESSION";
