//! WebAssembly SIMD128 opcode helpers (Phase 25).
//!
//! Emits standardized `0xFD` prefix opcodes only. No nonstandard encodings.

use super::encoder::write_u32_leb;

pub const V128: u8 = 0x7B;

// Loads / stores
pub const V128_LOAD: u32 = 0;
pub const V128_STORE: u32 = 11;

// Splat
pub const I32X4_SPLAT: u32 = 17;
pub const I64X2_SPLAT: u32 = 18;
pub const F32X4_SPLAT: u32 = 19;
pub const F64X2_SPLAT: u32 = 20;
pub const I8X16_SPLAT: u32 = 15;
pub const I16X8_SPLAT: u32 = 16;

// Extract / replace (i32x4)
pub const I32X4_EXTRACT_LANE: u32 = 27;
pub const I32X4_REPLACE_LANE: u32 = 28;

// Integer arithmetic
pub const I8X16_ADD: u32 = 110;
pub const I16X8_ADD: u32 = 128;
pub const I32X4_ADD: u32 = 174;
pub const I64X2_ADD: u32 = 208;
pub const I8X16_SUB: u32 = 113;
pub const I16X8_SUB: u32 = 131;
pub const I32X4_SUB: u32 = 177;
pub const I64X2_SUB: u32 = 211;
pub const I8X16_MUL: u32 = 0; // not a single opcode — use narrowing paths; keep unused
pub const I16X8_MUL: u32 = 149;
pub const I32X4_MUL: u32 = 181;
pub const I64X2_MUL: u32 = 213;

// Float arithmetic
pub const F32X4_ADD: u32 = 228;
pub const F32X4_SUB: u32 = 229;
pub const F32X4_MUL: u32 = 230;
pub const F32X4_DIV: u32 = 231;
pub const F64X2_ADD: u32 = 244;
pub const F64X2_SUB: u32 = 245;
pub const F64X2_MUL: u32 = 246;
pub const F64X2_DIV: u32 = 247;

// Bitwise
pub const V128_NOT: u32 = 77;
pub const V128_AND: u32 = 78;
pub const V128_OR: u32 = 80;
pub const V128_XOR: u32 = 81;

// Comparisons (i32x4)
pub const I32X4_EQ: u32 = 55;
pub const I32X4_NE: u32 = 56;
pub const I32X4_LT_S: u32 = 57;
pub const I32X4_GT_S: u32 = 59;
pub const I32X4_LE_S: u32 = 61;
pub const I32X4_GE_S: u32 = 63;

// Dot product (standardized)
pub const I32X4_DOT_I16X8_S: u32 = 186;

fn push_fd(op: u32, out: &mut Vec<u8>) {
    out.push(0xFD);
    write_u32_leb(op, out);
}

fn push_memarg(align: u32, offset: u32, out: &mut Vec<u8>) {
    write_u32_leb(align, out);
    write_u32_leb(offset, out);
}

pub fn emit_v128_load(align: u32, offset: u32, out: &mut Vec<u8>) {
    push_fd(V128_LOAD, out);
    push_memarg(align, offset, out);
}

pub fn emit_v128_store(align: u32, offset: u32, out: &mut Vec<u8>) {
    push_fd(V128_STORE, out);
    push_memarg(align, offset, out);
}

pub fn emit_i32x4_splat(out: &mut Vec<u8>) {
    push_fd(I32X4_SPLAT, out);
}

pub fn emit_i32x4_add(out: &mut Vec<u8>) {
    push_fd(I32X4_ADD, out);
}

pub fn emit_i32x4_sub(out: &mut Vec<u8>) {
    push_fd(I32X4_SUB, out);
}

pub fn emit_i32x4_mul(out: &mut Vec<u8>) {
    push_fd(I32X4_MUL, out);
}

pub fn emit_f32x4_add(out: &mut Vec<u8>) {
    push_fd(F32X4_ADD, out);
}

pub fn emit_f32x4_mul(out: &mut Vec<u8>) {
    push_fd(F32X4_MUL, out);
}

pub fn emit_f64x2_add(out: &mut Vec<u8>) {
    push_fd(F64X2_ADD, out);
}

pub fn emit_v128_and(out: &mut Vec<u8>) {
    push_fd(V128_AND, out);
}

pub fn emit_v128_or(out: &mut Vec<u8>) {
    push_fd(V128_OR, out);
}

pub fn emit_v128_xor(out: &mut Vec<u8>) {
    push_fd(V128_XOR, out);
}

pub fn emit_i32x4_dot_i16x8_s(out: &mut Vec<u8>) {
    push_fd(I32X4_DOT_I16X8_S, out);
}

pub fn emit_i32x4_extract_lane(lane: u8, out: &mut Vec<u8>) {
    push_fd(I32X4_EXTRACT_LANE, out);
    out.push(lane);
}

pub fn emit_i32x4_replace_lane(lane: u8, out: &mut Vec<u8>) {
    push_fd(I32X4_REPLACE_LANE, out);
    out.push(lane);
}

/// Emit a memory-to-memory i32x4 vector add:
/// `dst[0..4] = a[0..4] + b[0..4]` using real SIMD128 ops.
/// Stack discipline: pushes nothing; consumes no locals beyond ptr args on stack.
/// Expected stack: `dst_ptr, a_ptr, b_ptr` (each i32) — this helper re-reads by
/// emitting loads from the three addresses already computed by the caller via
/// a small scratch sequence that expects locals: dst=0, a=1, b=2 relative to
/// the immediate call convention used by builtins.
pub fn emit_builtin_i32x4_add_mem(out: &mut Vec<u8>) {
    // Args on stack already evaluated left-to-right as dst, a, b then we need them
    // as locals — callers should local.tee/set before calling this body fragment.
    // Convention used by compiler builtin: locals [dst, a, b] already set.
    // load a → v128
    out.push(0x20); // local.get a
    write_u32_leb(1, out);
    emit_v128_load(4, 0, out);
    // load b → v128
    out.push(0x20);
    write_u32_leb(2, out);
    emit_v128_load(4, 0, out);
    emit_i32x4_add(out);
    // store to dst
    out.push(0x20);
    write_u32_leb(0, out);
    // stack: dst, v128 — need dst under v128. reorder: currently v128 on stack.
    // We have only v128 on stack; get dst then the store expects (ptr, v128).
    // Fix: tee v128 into a temp is unavailable; emit:
    //   local.get dst; <reload a/b add> already wrong.
    // Correct sequence:
    //   local.get dst
    //   local.get a ; v128.load
    //   local.get b ; v128.load
    //   i32x4.add
    //   v128.store
    // Rebuild cleanly:
    out.clear();
    out.push(0x20);
    write_u32_leb(0, out); // dst
    out.push(0x20);
    write_u32_leb(1, out); // a
    emit_v128_load(4, 0, out);
    out.push(0x20);
    write_u32_leb(2, out); // b
    emit_v128_load(4, 0, out);
    emit_i32x4_add(out);
    emit_v128_store(4, 0, out);
}

/// Scan raw WASM bytes for any SIMD (`0xFD`) opcode prefix.
pub fn module_contains_simd(bytes: &[u8]) -> bool {
    // Lightweight section walk looking for 0xFD in code section bodies.
    if bytes.len() < 8 || &bytes[0..4] != b"\0asm" {
        return bytes.contains(&0xFD);
    }
    let mut i = 8;
    while i + 2 <= bytes.len() {
        let id = bytes[i];
        i += 1;
        let Ok((size, n)) = read_u32(&bytes[i..]) else {
            break;
        };
        i += n;
        if i + size as usize > bytes.len() {
            break;
        }
        let payload = &bytes[i..i + size as usize];
        if id == 10 && payload.contains(&0xFD) {
            return true;
        }
        i += size as usize;
    }
    false
}

fn read_u32(buf: &[u8]) -> Result<(u32, usize), ()> {
    let mut result = 0u32;
    let mut shift = 0;
    for (idx, b) in buf.iter().enumerate() {
        if idx > 5 {
            return Err(());
        }
        result |= ((*b as u32) & 0x7F) << shift;
        if *b & 0x80 == 0 {
            return Ok((result, idx + 1));
        }
        shift += 7;
    }
    Err(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_i32x4_add_prefix() {
        let mut v = Vec::new();
        emit_i32x4_add(&mut v);
        assert_eq!(v[0], 0xFD);
        // 174 = 0xAE → LEB single byte
        assert_eq!(v[1], 174);
    }
}
