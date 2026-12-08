//! WebAssembly threads/atomics emission (Phase 25) — capability gated.
//!
//! Never silently lowers atomics to non-atomic loads/stores.

use super::encoder::write_u32_leb;

pub const ATOMIC_PREFIX: u8 = 0xFE;

// Standardized atomic opcodes (threads proposal).
pub const I32_ATOMIC_LOAD: u32 = 0x10;
pub const I32_ATOMIC_STORE: u32 = 0x17;
pub const I32_ATOMIC_RMW_ADD: u32 = 0x1E;
pub const I32_ATOMIC_RMW_SUB: u32 = 0x1F;
pub const I32_ATOMIC_RMW_AND: u32 = 0x20;
pub const I32_ATOMIC_RMW_OR: u32 = 0x21;
pub const I32_ATOMIC_RMW_XOR: u32 = 0x22;
pub const I32_ATOMIC_RMW_XCHG: u32 = 0x23;
pub const I32_ATOMIC_RMW_CMPXCHG: u32 = 0x24;
pub const MEMORY_ATOMIC_NOTIFY: u32 = 0x00;
pub const MEMORY_ATOMIC_WAIT32: u32 = 0x01;

fn push_atomic(op: u32, align: u32, offset: u32, out: &mut Vec<u8>) {
    out.push(ATOMIC_PREFIX);
    write_u32_leb(op, out);
    write_u32_leb(align, out);
    write_u32_leb(offset, out);
}

pub fn emit_i32_atomic_load(align: u32, offset: u32, out: &mut Vec<u8>) {
    push_atomic(I32_ATOMIC_LOAD, align, offset, out);
}

pub fn emit_i32_atomic_store(align: u32, offset: u32, out: &mut Vec<u8>) {
    push_atomic(I32_ATOMIC_STORE, align, offset, out);
}

pub fn emit_i32_atomic_rmw_add(align: u32, offset: u32, out: &mut Vec<u8>) {
    push_atomic(I32_ATOMIC_RMW_ADD, align, offset, out);
}

pub fn emit_i32_atomic_rmw_cmpxchg(align: u32, offset: u32, out: &mut Vec<u8>) {
    push_atomic(I32_ATOMIC_RMW_CMPXCHG, align, offset, out);
}

/// Diagnostic used when atomics are required but the feature is not enabled.
pub fn unsupported_diagnostic(span_hint: &str) -> String {
    format!(
        "WASM-ATOMIC-E001: atomic operation{} requires `--features=atomics` and a runtime with shared memory (SharedArrayBuffer + cross-origin isolation in browsers; threads-capable WASI runtime otherwise). AdeshLang will not silently emulate atomics with non-atomic memory ops.",
        if span_hint.is_empty() {
            String::new()
        } else {
            format!(" at {span_hint}")
        }
    )
}

pub fn module_contains_atomics(bytes: &[u8]) -> bool {
    bytes.contains(&ATOMIC_PREFIX)
}
