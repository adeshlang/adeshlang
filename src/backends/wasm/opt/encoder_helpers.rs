//! Small WASM opcode helpers shared by module-level opts.

/// Collect absolute function indices referenced by `call` / `return_call`.
pub fn scan_call_targets(body: &[u8]) -> Vec<u32> {
    find_call_sites(body)
        .into_iter()
        .map(|(_, abs)| abs)
        .collect()
}

pub fn find_call_sites(body: &[u8]) -> Vec<(usize, u32)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < body.len() {
        match body[i] {
            0x10 | 0x12 => {
                let (idx, len) = read_uleb(&body[i + 1..]);
                out.push((i, idx));
                i += 1 + len;
            }
            0x41 | 0x42 => {
                let (_, len) = read_sleb(&body[i + 1..]);
                i += 1 + len;
            }
            0x43 => i += 5,
            0x44 => i += 9,
            0x0C | 0x0D | 0x20 | 0x21 | 0x22 => {
                let (_, len) = read_uleb(&body[i + 1..]);
                i += 1 + len;
            }
            0xFC | 0xFD | 0xFE => {
                let (_, len) = read_uleb(&body[i + 1..]);
                i += 1 + len;
            }
            _ => i += 1,
        }
    }
    out
}

/// Replace the LEB function index immediately after a `call`/`return_call` at `pos`.
pub fn rewrite_call_target(body: &mut Vec<u8>, pos: usize, new_abs: u32) {
    if pos >= body.len() || (body[pos] != 0x10 && body[pos] != 0x12) {
        return;
    }
    let (_, old_len) = read_uleb(&body[pos + 1..]);
    let mut encoded = Vec::new();
    write_uleb(new_abs, &mut encoded);
    body.splice(pos + 1..pos + 1 + old_len, encoded);
}

/// Prepare a leaf body for inlining at a call site.
///
/// A callee `return` returns from the callee. Copied into the caller it would
/// return from the caller, so a trailing `return` is stripped and the result
/// stays on the stack. Bodies that read or write locals, branch, or return
/// before the end are not inlined: the caller's locals are a different frame.
pub fn inline_leaf_body(body: &[u8]) -> Option<Vec<u8>> {
    let mut i = 0usize;
    while i < body.len() {
        let op = body[i];
        let start = i;
        i += 1;
        match op {
            // Locals belong to the callee frame.
            0x20 | 0x21 | 0x22 => return None,
            // Control flow, including an early return.
            0x00 | 0x02 | 0x03 | 0x04 | 0x05 | 0x0C | 0x0D | 0x0E | 0x0F => {
                if op == 0x0F && i == body.len() {
                    return Some(body[..start].to_vec());
                }
                return None;
            }
            0x10 | 0x12 => return None,
            0x41 | 0x42 => {
                let (_, len) = read_sleb(&body[i..]);
                i += len;
            }
            0x43 => i += 4,
            0x44 => i += 8,
            // Memory loads and stores: align + offset.
            0x28..=0x3E => {
                let (_, a) = read_uleb(&body[i..]);
                i += a;
                let (_, o) = read_uleb(&body[i..]);
                i += o;
            }
            0xFC | 0xFD | 0xFE => {
                let (_, len) = read_uleb(&body[i..]);
                i += len;
            }
            _ => {}
        }
        if i > body.len() {
            return None;
        }
    }
    Some(body.to_vec())
}

/// Inline direct calls to candidate leaf bodies. Returns number of inlines.
///
/// Candidates are `(absolute_func_index, body_without_end)`.
/// Only replaces `call idx` when the callee body has no nested calls and the
/// call site is not a `return_call`.
pub fn try_inline_direct_calls(body: &mut Vec<u8>, candidates: &[(u32, Vec<u8>)]) -> u32 {
    let mut count = 0u32;
    let mut sites = find_call_sites(body);
    sites.sort_by(|a, b| b.0.cmp(&a.0));
    for (pos, abs) in sites {
        if body.get(pos) != Some(&0x10) {
            continue; // skip return_call
        }
        if let Some((_, leaf)) = candidates.iter().find(|(i, _)| *i == abs) {
            let (_, old_len) = read_uleb(&body[pos + 1..]);
            // Replace `call idx` with the leaf body. A trailing callee
            // `return` is already stripped so the result stays with the caller.
            body.splice(pos..pos + 1 + old_len, leaf.iter().copied());
            count += 1;
        }
    }
    count
}

fn write_uleb(mut value: u32, out: &mut Vec<u8>) {
    loop {
        let mut b = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            b |= 0x80;
        }
        out.push(b);
        if value == 0 {
            break;
        }
    }
}

fn read_uleb(bytes: &[u8]) -> (u32, usize) {
    let mut result = 0u32;
    let mut shift = 0u32;
    for (i, &b) in bytes.iter().enumerate() {
        result |= u32::from(b & 0x7f) << shift;
        if b & 0x80 == 0 {
            return (result, i + 1);
        }
        shift += 7;
        if shift > 28 {
            break;
        }
    }
    (result, bytes.len().max(1))
}

fn read_sleb(bytes: &[u8]) -> (i64, usize) {
    let mut result = 0i64;
    let mut shift = 0u32;
    for (i, &b) in bytes.iter().enumerate() {
        result |= i64::from(b & 0x7f) << shift;
        shift += 7;
        if b & 0x80 == 0 {
            if shift < 64 && (b & 0x40) != 0 {
                result |= -1i64 << shift;
            }
            return (result, i + 1);
        }
    }
    (result, bytes.len().max(1))
}
