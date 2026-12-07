//! WebAssembly tail-call helpers (`return_call` / `return_call_indirect`) — Phase 25.

use super::encoder::write_u32_leb;

pub const RETURN_CALL: u8 = 0x12;
pub const RETURN_CALL_INDIRECT: u8 = 0x13;

pub fn emit_return_call(func_idx: u32, out: &mut Vec<u8>) {
    out.push(RETURN_CALL);
    write_u32_leb(func_idx, out);
}

pub fn emit_return_call_indirect(type_idx: u32, table_idx: u32, out: &mut Vec<u8>) {
    out.push(RETURN_CALL_INDIRECT);
    write_u32_leb(type_idx, out);
    write_u32_leb(table_idx, out);
}

pub fn unsupported_diagnostic() -> String {
    "WASM-TAILCALL-E001: tail-call optimization requires `--features=tail-call` and an engine that enables the WebAssembly tail-call proposal. Falling back to a normal `call` + `return` would change stack behaviour; enable the feature explicitly.".into()
}

pub fn module_contains_tail_call(bytes: &[u8]) -> bool {
    // Scan only the code section to avoid false positives from LEB/data bytes.
    if bytes.len() < 8 || &bytes[0..4] != b"\0asm" {
        return false;
    }
    let mut i = 8usize;
    while i + 1 < bytes.len() {
        let id = bytes[i];
        i += 1;
        let mut result = 0u32;
        let mut shift = 0;
        let start = i;
        while i < bytes.len() {
            let b = bytes[i];
            i += 1;
            result |= ((b as u32) & 0x7F) << shift;
            if b & 0x80 == 0 {
                break;
            }
            shift += 7;
            if i - start > 5 {
                return false;
            }
        }
        if i + result as usize > bytes.len() {
            return false;
        }
        if id == 10 {
            let payload = &bytes[i..i + result as usize];
            return payload
                .iter()
                .any(|b| *b == RETURN_CALL || *b == RETURN_CALL_INDIRECT);
        }
        i += result as usize;
    }
    false
}
