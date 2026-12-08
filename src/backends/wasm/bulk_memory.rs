//! Bulk memory opcode helpers (`memory.copy` / `memory.fill`) — Phase 25.

use super::encoder::write_u32_leb;

/// `memory.copy` — opcode `0xFC 0x0A`, immediates: dst_memidx, src_memidx.
pub fn emit_memory_copy(out: &mut Vec<u8>) {
    out.push(0xFC);
    write_u32_leb(10, out);
    out.push(0x00); // dst memory 0
    out.push(0x00); // src memory 0
}

/// `memory.fill` — opcode `0xFC 0x0B`, immediate: memidx.
pub fn emit_memory_fill(out: &mut Vec<u8>) {
    out.push(0xFC);
    write_u32_leb(11, out);
    out.push(0x00); // memory 0
}

/// Emit `memory.copy` given locals `(dst, src, len)` already populated.
pub fn emit_copy_from_locals(dst: u32, src: u32, len: u32, out: &mut Vec<u8>) {
    out.push(0x20);
    write_u32_leb(dst, out);
    out.push(0x20);
    write_u32_leb(src, out);
    out.push(0x20);
    write_u32_leb(len, out);
    emit_memory_copy(out);
}

/// Emit `memory.fill` given locals `(dst, value, len)`.
pub fn emit_fill_from_locals(dst: u32, value: u32, len: u32, out: &mut Vec<u8>) {
    out.push(0x20);
    write_u32_leb(dst, out);
    out.push(0x20);
    write_u32_leb(value, out);
    out.push(0x20);
    write_u32_leb(len, out);
    emit_memory_fill(out);
}

pub fn module_contains_bulk_memory(bytes: &[u8]) -> bool {
    // Look for FC 0A / FC 0B patterns in the module.
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == 0xFC {
            // LEB for 10 or 11 is a single byte.
            let op = bytes[i + 1];
            if op == 10 || op == 11 {
                return true;
            }
        }
        i += 1;
    }
    false
}
