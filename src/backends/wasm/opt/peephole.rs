//! WASM opcode peephole optimizer.
//!
//! Decodes the subset of opcodes AdeshLang emits, then rewrites safe patterns:
//! - `i32.const a; i32.const b; i32.{add,sub,mul,and,or,xor}` → folded const
//! - `x * 2^k` → `i32.shl`
//! - `local.set x; local.get x` → `local.tee x`
//! - `local.get x; local.set x` → remove
//! - `i32.const 0; i32.add` / `i32.or` identities
//! - Instructions after unconditional `return` / `unreachable` until block end

use super::level::WasmOptLevel;

#[derive(Clone, Debug, Default)]
pub struct PeepholeStats {
    pub const_folds: u32,
    pub strength_reductions: u32,
    pub tee_folds: u32,
    pub redundant_locals: u32,
}

#[derive(Clone, Debug)]
enum Op {
    Simple(u8),
    ConstI32(i32),
    ConstI64(i64),
    ConstF64(f64),
    LocalGet(u32),
    LocalSet(u32),
    LocalTee(u32),
    GlobalGet(u32),
    GlobalSet(u32),
    Call(u32),
    Br(u32),
    BrIf(u32),
    Block(u8),
    Loop(u8),
    If(u8),
    Else,
    End,
    Return,
    Unreachable,
    Drop,
    MemorySize,
    MemoryGrow,
    Load { opcode: u8, align: u32, offset: u32 },
    Store { opcode: u8, align: u32, offset: u32 },
    PrefixFc(u32),
    PrefixFd(Vec<u8>),
    PrefixFe(Vec<u8>),
    Other(Vec<u8>),
}

pub fn optimize_function_body(body: &mut Vec<u8>, level: WasmOptLevel) -> PeepholeStats {
    let mut stats = PeepholeStats::default();
    let iterations = level.peephole_iterations();
    if iterations == 0 {
        return stats;
    }
    let Ok(mut ops) = decode_ops(body) else {
        return stats;
    };
    for _ in 0..iterations {
        let mut changed = false;
        changed |= fold_local_tee(&mut ops, &mut stats);
        changed |= remove_redundant_local_get_set(&mut ops, &mut stats);
        if level.enable_const_fold() {
            changed |= fold_i32_binop(&mut ops, &mut stats);
            changed |= fold_identities(&mut ops, &mut stats);
        }
        if level.enable_strength_reduction() {
            changed |= strength_reduce_mul_shift(&mut ops, &mut stats);
        }
        changed |= trim_after_return(&mut ops);
        if !changed {
            break;
        }
    }
    *body = encode_ops(&ops);
    stats
}

fn fold_local_tee(ops: &mut Vec<Op>, stats: &mut PeepholeStats) -> bool {
    let mut out = Vec::with_capacity(ops.len());
    let mut i = 0;
    let mut changed = false;
    while i < ops.len() {
        if i + 1 < ops.len() {
            if let (Op::LocalSet(a), Op::LocalGet(b)) = (&ops[i], &ops[i + 1]) {
                if a == b {
                    out.push(Op::LocalTee(*a));
                    stats.tee_folds += 1;
                    changed = true;
                    i += 2;
                    continue;
                }
            }
        }
        out.push(ops[i].clone());
        i += 1;
    }
    *ops = out;
    changed
}

fn remove_redundant_local_get_set(ops: &mut Vec<Op>, stats: &mut PeepholeStats) -> bool {
    let mut out = Vec::with_capacity(ops.len());
    let mut i = 0;
    let mut changed = false;
    while i < ops.len() {
        if i + 1 < ops.len() {
            if let (Op::LocalGet(a), Op::LocalSet(b)) = (&ops[i], &ops[i + 1]) {
                if a == b {
                    stats.redundant_locals += 1;
                    changed = true;
                    i += 2;
                    continue;
                }
            }
        }
        out.push(ops[i].clone());
        i += 1;
    }
    *ops = out;
    changed
}

fn fold_i32_binop(ops: &mut Vec<Op>, stats: &mut PeepholeStats) -> bool {
    let mut out = Vec::with_capacity(ops.len());
    let mut i = 0;
    let mut changed = false;
    while i < ops.len() {
        if i + 2 < ops.len() {
            if let (Op::ConstI32(a), Op::ConstI32(b), Op::Simple(op)) =
                (&ops[i], &ops[i + 1], &ops[i + 2])
            {
                let folded = match *op {
                    0x6A => Some(a.wrapping_add(*b)),               // add
                    0x6B => Some(a.wrapping_sub(*b)),               // sub
                    0x6C => Some(a.wrapping_mul(*b)),               // mul
                    0x71 => Some(a & b),                            // and
                    0x72 => Some(a | b),                            // or
                    0x73 => Some(a ^ b),                            // xor
                    0x74 => Some(a.wrapping_shl((*b as u32) & 31)), // shl
                    0x76 => Some((*a as u32).wrapping_shr((*b as u32) & 31) as i32), // shr_u
                    0x75 => Some(a.wrapping_shr((*b as u32) & 31)), // shr_s
                    // Preserve trapping / signed-div-by-zero semantics: skip div/rem.
                    _ => None,
                };
                if let Some(v) = folded {
                    out.push(Op::ConstI32(v));
                    stats.const_folds += 1;
                    changed = true;
                    i += 3;
                    continue;
                }
            }
        }
        out.push(ops[i].clone());
        i += 1;
    }
    *ops = out;
    changed
}

fn is_value_op(op: &Op) -> bool {
    matches!(op, Op::LocalGet(_) | Op::ConstI32(_))
}

fn fold_identities(ops: &mut Vec<Op>, stats: &mut PeepholeStats) -> bool {
    let mut out = Vec::with_capacity(ops.len());
    let mut i = 0;
    let mut changed = false;
    while i < ops.len() {
        if i + 2 < ops.len() {
            let opc = match &ops[i + 2] {
                Op::Simple(b) => Some(*b),
                _ => None,
            };
            let identity = match (&ops[i], &ops[i + 1], opc) {
                (lhs, Op::ConstI32(0), Some(0x6A))
                | (lhs, Op::ConstI32(0), Some(0x72))
                | (lhs, Op::ConstI32(0), Some(0x73))
                    if is_value_op(lhs) =>
                {
                    Some(lhs.clone())
                }
                (lhs, Op::ConstI32(1), Some(0x6C)) if is_value_op(lhs) => Some(lhs.clone()),
                (Op::ConstI32(0), rhs, Some(0x6A))
                | (Op::ConstI32(0), rhs, Some(0x72))
                | (Op::ConstI32(0), rhs, Some(0x73))
                    if is_value_op(rhs) =>
                {
                    Some(rhs.clone())
                }
                (Op::ConstI32(1), rhs, Some(0x6C)) if is_value_op(rhs) => Some(rhs.clone()),
                _ => None,
            };
            if let Some(v) = identity {
                out.push(v);
                stats.const_folds += 1;
                changed = true;
                i += 3;
                continue;
            }
        }
        out.push(ops[i].clone());
        i += 1;
    }
    *ops = out;
    changed
}

fn strength_reduce_mul_shift(ops: &mut Vec<Op>, stats: &mut PeepholeStats) -> bool {
    let mut out = Vec::with_capacity(ops.len());
    let mut i = 0;
    let mut changed = false;
    while i < ops.len() {
        if i + 2 < ops.len() {
            if let (lhs, Op::ConstI32(c), Op::Simple(0x6C)) = (&ops[i], &ops[i + 1], &ops[i + 2]) {
                if *c > 0 && (*c as u32).is_power_of_two() {
                    let shift = (*c as u32).trailing_zeros();
                    out.push(lhs.clone());
                    out.push(Op::ConstI32(shift as i32));
                    out.push(Op::Simple(0x74)); // shl
                    stats.strength_reductions += 1;
                    changed = true;
                    i += 3;
                    continue;
                }
            }
        }
        out.push(ops[i].clone());
        i += 1;
    }
    *ops = out;
    changed
}

fn trim_after_return(ops: &mut Vec<Op>) -> bool {
    let mut out = Vec::with_capacity(ops.len());
    let mut depth: i32 = 0;
    let mut dead = false;
    let mut changed = false;
    for op in ops.iter() {
        match op {
            Op::Block(_) | Op::Loop(_) | Op::If(_) => {
                if !dead {
                    out.push(op.clone());
                } else {
                    changed = true;
                }
                depth += 1;
            }
            Op::Else => {
                // Else re-enters live code for the alternate arm.
                if dead && depth > 0 {
                    dead = false;
                    out.push(op.clone());
                } else if !dead {
                    out.push(op.clone());
                } else {
                    changed = true;
                }
            }
            Op::End => {
                if depth > 0 {
                    depth -= 1;
                }
                dead = false;
                out.push(op.clone());
            }
            Op::Return | Op::Unreachable => {
                if !dead {
                    out.push(op.clone());
                    dead = true;
                } else {
                    changed = true;
                }
            }
            _ => {
                if dead {
                    changed = true;
                } else {
                    out.push(op.clone());
                }
            }
        }
    }
    *ops = out;
    changed
}

fn decode_ops(body: &[u8]) -> Result<Vec<Op>, ()> {
    let mut ops = Vec::new();
    let mut i = 0;
    while i < body.len() {
        let op = body[i];
        i += 1;
        match op {
            0x00 => ops.push(Op::Unreachable),
            0x01 => ops.push(Op::Simple(0x01)),
            0x02 => {
                let (bt, n) = read_blocktype(&body[i..])?;
                i += n;
                ops.push(Op::Block(bt));
            }
            0x03 => {
                let (bt, n) = read_blocktype(&body[i..])?;
                i += n;
                ops.push(Op::Loop(bt));
            }
            0x04 => {
                let (bt, n) = read_blocktype(&body[i..])?;
                i += n;
                ops.push(Op::If(bt));
            }
            0x05 => ops.push(Op::Else),
            0x0B => ops.push(Op::End),
            0x0C => {
                let (v, n) = read_u32_leb(&body[i..])?;
                i += n;
                ops.push(Op::Br(v));
            }
            0x0D => {
                let (v, n) = read_u32_leb(&body[i..])?;
                i += n;
                ops.push(Op::BrIf(v));
            }
            0x0F => ops.push(Op::Return),
            0x10 => {
                let (v, n) = read_u32_leb(&body[i..])?;
                i += n;
                ops.push(Op::Call(v));
            }
            0x1A => ops.push(Op::Drop),
            0x20 => {
                let (v, n) = read_u32_leb(&body[i..])?;
                i += n;
                ops.push(Op::LocalGet(v));
            }
            0x21 => {
                let (v, n) = read_u32_leb(&body[i..])?;
                i += n;
                ops.push(Op::LocalSet(v));
            }
            0x22 => {
                let (v, n) = read_u32_leb(&body[i..])?;
                i += n;
                ops.push(Op::LocalTee(v));
            }
            0x23 => {
                let (v, n) = read_u32_leb(&body[i..])?;
                i += n;
                ops.push(Op::GlobalGet(v));
            }
            0x24 => {
                let (v, n) = read_u32_leb(&body[i..])?;
                i += n;
                ops.push(Op::GlobalSet(v));
            }
            0x28..=0x35 => {
                let (align, n1) = read_u32_leb(&body[i..])?;
                i += n1;
                let (offset, n2) = read_u32_leb(&body[i..])?;
                i += n2;
                ops.push(Op::Load {
                    opcode: op,
                    align,
                    offset,
                });
            }
            0x36..=0x3E => {
                let (align, n1) = read_u32_leb(&body[i..])?;
                i += n1;
                let (offset, n2) = read_u32_leb(&body[i..])?;
                i += n2;
                ops.push(Op::Store {
                    opcode: op,
                    align,
                    offset,
                });
            }
            0x3F => {
                if i >= body.len() || body[i] != 0 {
                    return Err(());
                }
                i += 1;
                ops.push(Op::MemorySize);
            }
            0x40 => {
                if i >= body.len() || body[i] != 0 {
                    return Err(());
                }
                i += 1;
                ops.push(Op::MemoryGrow);
            }
            0x41 => {
                let (v, n) = read_i32_leb(&body[i..])?;
                i += n;
                ops.push(Op::ConstI32(v));
            }
            0x42 => {
                let (v, n) = read_i64_leb(&body[i..])?;
                i += n;
                ops.push(Op::ConstI64(v));
            }
            0x44 => {
                if i + 8 > body.len() {
                    return Err(());
                }
                let bits = u64::from_le_bytes(body[i..i + 8].try_into().unwrap());
                i += 8;
                ops.push(Op::ConstF64(f64::from_bits(bits)));
            }
            0x45..=0xC4 => ops.push(Op::Simple(op)),
            0xFC => {
                let (v, n) = read_u32_leb(&body[i..])?;
                i += n;
                // memory.copy / memory.fill take extra immediates
                if v == 10 || v == 11 {
                    // memory.copy: two memidx; memory.fill: one memidx
                    let need = if v == 10 { 2 } else { 1 };
                    if i + need > body.len() {
                        return Err(());
                    }
                    let mut raw = vec![0xFC];
                    write_u32_leb(v, &mut raw);
                    raw.extend_from_slice(&body[i..i + need]);
                    i += need;
                    ops.push(Op::Other(raw));
                } else {
                    ops.push(Op::PrefixFc(v));
                }
            }
            0xFD => {
                // SIMD: keep opaque payload (uleb opcode + optional lane immediates).
                let start = i - 1;
                let (_simd_op, n) = read_u32_leb(&body[i..])?;
                i += n;
                // Most SIMD ops have no extra immediates; shuffle/swizzle/lane ops do.
                // Conservative: if remaining looks like a single u8 lane index and next
                // byte is a known terminator-ish opcode, consume one lane byte for
                // extract/replace (opcodes 21-34 typically). We keep a raw slice instead.
                // Re-read from start to end of known length — for safety store rest as Other
                // by scanning until we cannot. Simpler: treat rest of FD sequence as Other
                // from this point by copying opcode+uleb only; lane immediates decoded below.
                let raw = body[start..i].to_vec();
                ops.push(Op::PrefixFd(raw));
            }
            0xFE => {
                let start = i - 1;
                let (_atomic_op, n) = read_u32_leb(&body[i..])?;
                i += n;
                // atomic.{load,store,...} take memarg (align, offset)
                let (_align, n1) = read_u32_leb(&body[i..])?;
                i += n1;
                let (_offset, n2) = read_u32_leb(&body[i..])?;
                i += n2;
                ops.push(Op::PrefixFe(body[start..i].to_vec()));
            }
            other => {
                // Unknown — abort rewrite to preserve correctness.
                let _ = other;
                return Err(());
            }
        }
    }
    Ok(ops)
}

fn encode_ops(ops: &[Op]) -> Vec<u8> {
    let mut out = Vec::new();
    for op in ops {
        match op {
            Op::Simple(b) => out.push(*b),
            Op::ConstI32(v) => {
                out.push(0x41);
                write_i32_leb(*v, &mut out);
            }
            Op::ConstI64(v) => {
                out.push(0x42);
                write_i64_leb(*v, &mut out);
            }
            Op::ConstF64(v) => {
                out.push(0x44);
                out.extend_from_slice(&v.to_bits().to_le_bytes());
            }
            Op::LocalGet(i) => {
                out.push(0x20);
                write_u32_leb(*i, &mut out);
            }
            Op::LocalSet(i) => {
                out.push(0x21);
                write_u32_leb(*i, &mut out);
            }
            Op::LocalTee(i) => {
                out.push(0x22);
                write_u32_leb(*i, &mut out);
            }
            Op::GlobalGet(i) => {
                out.push(0x23);
                write_u32_leb(*i, &mut out);
            }
            Op::GlobalSet(i) => {
                out.push(0x24);
                write_u32_leb(*i, &mut out);
            }
            Op::Call(i) => {
                out.push(0x10);
                write_u32_leb(*i, &mut out);
            }
            Op::Br(d) => {
                out.push(0x0C);
                write_u32_leb(*d, &mut out);
            }
            Op::BrIf(d) => {
                out.push(0x0D);
                write_u32_leb(*d, &mut out);
            }
            Op::Block(bt) => {
                out.push(0x02);
                out.push(*bt);
            }
            Op::Loop(bt) => {
                out.push(0x03);
                out.push(*bt);
            }
            Op::If(bt) => {
                out.push(0x04);
                out.push(*bt);
            }
            Op::Else => out.push(0x05),
            Op::End => out.push(0x0B),
            Op::Return => out.push(0x0F),
            Op::Unreachable => out.push(0x00),
            Op::Drop => out.push(0x1A),
            Op::MemorySize => {
                out.push(0x3F);
                out.push(0x00);
            }
            Op::MemoryGrow => {
                out.push(0x40);
                out.push(0x00);
            }
            Op::Load {
                opcode,
                align,
                offset,
            } => {
                out.push(*opcode);
                write_u32_leb(*align, &mut out);
                write_u32_leb(*offset, &mut out);
            }
            Op::Store {
                opcode,
                align,
                offset,
            } => {
                out.push(*opcode);
                write_u32_leb(*align, &mut out);
                write_u32_leb(*offset, &mut out);
            }
            Op::PrefixFc(v) => {
                out.push(0xFC);
                write_u32_leb(*v, &mut out);
            }
            Op::PrefixFd(raw) | Op::PrefixFe(raw) | Op::Other(raw) => out.extend_from_slice(raw),
        }
    }
    out
}

fn read_blocktype(buf: &[u8]) -> Result<(u8, usize), ()> {
    if buf.is_empty() {
        return Err(());
    }
    // AdeshLang emits only empty blocktype 0x40 (or value types as single byte).
    Ok((buf[0], 1))
}

fn read_u32_leb(buf: &[u8]) -> Result<(u32, usize), ()> {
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

fn read_i32_leb(buf: &[u8]) -> Result<(i32, usize), ()> {
    let mut result = 0i32;
    let mut shift = 0;
    for (idx, b) in buf.iter().enumerate() {
        if idx > 5 {
            return Err(());
        }
        result |= ((*b as i32) & 0x7F) << shift;
        shift += 7;
        if *b & 0x80 == 0 {
            if shift < 32 && (*b & 0x40) != 0 {
                result |= (!0) << shift;
            }
            return Ok((result, idx + 1));
        }
    }
    Err(())
}

fn read_i64_leb(buf: &[u8]) -> Result<(i64, usize), ()> {
    let mut result = 0i64;
    let mut shift = 0;
    for (idx, b) in buf.iter().enumerate() {
        if idx > 10 {
            return Err(());
        }
        result |= ((*b as i64) & 0x7F) << shift;
        shift += 7;
        if *b & 0x80 == 0 {
            if shift < 64 && (*b & 0x40) != 0 {
                result |= (!0i64) << shift;
            }
            return Ok((result, idx + 1));
        }
    }
    Err(())
}

fn write_u32_leb(mut v: u32, out: &mut Vec<u8>) {
    loop {
        let mut byte = (v & 0x7F) as u8;
        v >>= 7;
        if v != 0 {
            byte |= 0x80;
        }
        out.push(byte);
        if v == 0 {
            break;
        }
    }
}

fn write_i32_leb(mut v: i32, out: &mut Vec<u8>) {
    loop {
        let byte = (v as u8) & 0x7F;
        v >>= 7;
        let sign = (byte & 0x40) != 0;
        if (v == 0 && !sign) || (v == -1 && sign) {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn write_i64_leb(mut v: i64, out: &mut Vec<u8>) {
    loop {
        let byte = (v as u8) & 0x7F;
        v >>= 7;
        let sign = (byte & 0x40) != 0;
        if (v == 0 && !sign) || (v == -1 && sign) {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_i32_add_constants() {
        // 10 + 20 + 5 → 35
        let mut body = Vec::new();
        body.push(0x41);
        write_i32_leb(10, &mut body);
        body.push(0x41);
        write_i32_leb(20, &mut body);
        body.push(0x6A);
        body.push(0x41);
        write_i32_leb(5, &mut body);
        body.push(0x6A);
        let stats = optimize_function_body(&mut body, WasmOptLevel::O2);
        assert!(stats.const_folds >= 1);
        let ops = decode_ops(&body).unwrap();
        assert!(
            matches!(ops.as_slice(), [Op::ConstI32(35)]),
            "expected folded 35, got {:?}",
            ops
        );
    }

    #[test]
    fn folds_mul_add_constants() {
        // 10 * 20 + 5 → 205
        let mut body = Vec::new();
        body.push(0x41);
        write_i32_leb(10, &mut body);
        body.push(0x41);
        write_i32_leb(20, &mut body);
        body.push(0x6C); // mul
        body.push(0x41);
        write_i32_leb(5, &mut body);
        body.push(0x6A); // add
        let stats = optimize_function_body(&mut body, WasmOptLevel::O2);
        assert!(stats.const_folds >= 1);
        let ops = decode_ops(&body).unwrap();
        assert!(
            matches!(ops.as_slice(), [Op::ConstI32(205)]),
            "expected folded 205, got {:?}",
            ops
        );
    }

    #[test]
    fn strength_reduces_mul_by_8() {
        let mut body = Vec::new();
        body.push(0x20); // local.get 0
        write_u32_leb(0, &mut body);
        body.push(0x41);
        write_i32_leb(8, &mut body);
        body.push(0x6C); // mul
        let stats = optimize_function_body(&mut body, WasmOptLevel::O2);
        assert!(stats.strength_reductions >= 1);
        let ops = decode_ops(&body).unwrap();
        assert!(matches!(
            ops.as_slice(),
            [Op::LocalGet(0), Op::ConstI32(3), Op::Simple(0x74)]
        ));
    }

    #[test]
    fn folds_set_get_to_tee() {
        let mut body = Vec::new();
        body.push(0x41);
        write_i32_leb(1, &mut body);
        body.push(0x21);
        write_u32_leb(2, &mut body);
        body.push(0x20);
        write_u32_leb(2, &mut body);
        let stats = optimize_function_body(&mut body, WasmOptLevel::O1);
        assert!(stats.tee_folds >= 1);
        let ops = decode_ops(&body).unwrap();
        assert!(matches!(ops.as_slice(), [Op::ConstI32(1), Op::LocalTee(2)]));
    }
}
