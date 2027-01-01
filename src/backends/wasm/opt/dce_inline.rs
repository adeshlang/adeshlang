//! Module-level dead function elimination and tiny-function inlining
//! for AdeshLang-emitted WASM code sections (Phase 27).
//!
//! Operates on the flat `(i32_locals, i64_locals, f64_locals, body)` list that
//! feeds `encode_code_section`. Function indices are relative to the first
//! code entry (adapters + user funcs + main). Call targets are absolute WASM
//! function indices; callers pass `func_index_base` (import count) so bodies
//! can be rewritten correctly.

use super::encoder_helpers::{
    find_call_sites, rewrite_call_target, scan_call_targets, try_inline_direct_calls,
};
use super::level::WasmOptLevel;

pub type CodeEntry = (u32, u32, u32, Vec<u8>);

#[derive(Clone, Debug, Default)]
pub struct ModuleOptStats {
    pub dead_funcs_removed: u32,
    pub inlines: u32,
}

/// Maximum body size (bytes, without `end`) eligible for inlining at -O2/-O3.
const INLINE_MAX_BODY: usize = 24;
/// Cap inlines per module to keep compile times predictable.
const INLINE_MAX_TOTAL: u32 = 64;

/// Eliminate unreferenced non-exported code entries and inline tiny leaf bodies.
///
/// `export_indices` are absolute WASM function indices that must be kept.
/// `func_index_base` is the number of imported functions (first code func index).
///
/// When `shrink` is false (production default), dead bodies are replaced with
/// `unreachable` so the already-encoded function section stays valid. When
/// `shrink` is true, dead entries are removed and call indices remapped.
pub fn optimize_module_funcs(
    funcs: &mut Vec<CodeEntry>,
    func_index_base: u32,
    export_indices: &[u32],
    level: WasmOptLevel,
) -> ModuleOptStats {
    optimize_module_funcs_ex(funcs, func_index_base, export_indices, level, false)
}

pub fn optimize_module_funcs_ex(
    funcs: &mut Vec<CodeEntry>,
    func_index_base: u32,
    export_indices: &[u32],
    level: WasmOptLevel,
    shrink: bool,
) -> ModuleOptStats {
    let mut stats = ModuleOptStats::default();
    if matches!(level, WasmOptLevel::O0) || funcs.is_empty() {
        return stats;
    }

    if matches!(
        level,
        WasmOptLevel::O2 | WasmOptLevel::O3 | WasmOptLevel::Os | WasmOptLevel::Oz
    ) {
        stats.inlines = inline_tiny_leaves(funcs, func_index_base, level);
    }

    if matches!(
        level,
        WasmOptLevel::O1
            | WasmOptLevel::O2
            | WasmOptLevel::O3
            | WasmOptLevel::Os
            | WasmOptLevel::Oz
    ) {
        stats.dead_funcs_removed = if shrink {
            eliminate_dead(funcs, func_index_base, export_indices)
        } else {
            stub_dead(funcs, func_index_base, export_indices)
        };
    }

    stats
}

fn stub_dead(funcs: &mut [CodeEntry], func_index_base: u32, export_indices: &[u32]) -> u32 {
    let n = funcs.len();
    let mut live = vec![false; n];
    let mut work: Vec<usize> = Vec::new();
    for &abs in export_indices {
        if abs >= func_index_base {
            let i = (abs - func_index_base) as usize;
            if i < n && !live[i] {
                live[i] = true;
                work.push(i);
            }
        }
    }
    if work.is_empty() && n > 0 {
        live[n - 1] = true;
        work.push(n - 1);
    }
    while let Some(i) = work.pop() {
        for abs in scan_call_targets(&funcs[i].3) {
            if abs >= func_index_base {
                let j = (abs - func_index_base) as usize;
                if j < n && !live[j] {
                    live[j] = true;
                    work.push(j);
                }
            }
        }
    }
    let mut dead = 0u32;
    for (i, entry) in funcs.iter_mut().enumerate() {
        if !live[i] && !entry.3.is_empty() {
            entry.3 = vec![0x00]; // unreachable — valid for any signature
            dead += 1;
        }
    }
    dead
}

fn inline_tiny_leaves(funcs: &mut [CodeEntry], func_index_base: u32, level: WasmOptLevel) -> u32 {
    // Build candidate set: tiny bodies with no nested calls.
    let mut candidates: Vec<(u32, Vec<u8>)> = Vec::new();
    for (i, entry) in funcs.iter().enumerate() {
        let abs = func_index_base + i as u32;
        let body = &entry.3;
        if body.len() > INLINE_MAX_BODY || body.is_empty() {
            continue;
        }
        if !scan_call_targets(body).is_empty() {
            continue;
        }
        let Some(inlined) = super::encoder_helpers::inline_leaf_body(body) else {
            continue;
        };
        if matches!(level, WasmOptLevel::Oz) && inlined.len() > 12 {
            continue;
        }
        candidates.push((abs, inlined));
    }
    if candidates.is_empty() {
        return 0;
    }
    let mut total = 0u32;
    for entry in funcs.iter_mut() {
        if total >= INLINE_MAX_TOTAL {
            break;
        }
        let n = try_inline_direct_calls(&mut entry.3, &candidates);
        total = total.saturating_add(n);
    }
    total
}

fn eliminate_dead(funcs: &mut Vec<CodeEntry>, func_index_base: u32, export_indices: &[u32]) -> u32 {
    let n = funcs.len();
    let mut live = vec![false; n];
    let mut work: Vec<usize> = Vec::new();

    for &abs in export_indices {
        if abs >= func_index_base {
            let i = (abs - func_index_base) as usize;
            if i < n && !live[i] {
                live[i] = true;
                work.push(i);
            }
        }
    }
    // Always keep the last function (main / start) if nothing exported — defensive.
    if work.is_empty() && n > 0 {
        live[n - 1] = true;
        work.push(n - 1);
    }

    while let Some(i) = work.pop() {
        for abs in scan_call_targets(&funcs[i].3) {
            if abs >= func_index_base {
                let j = (abs - func_index_base) as usize;
                if j < n && !live[j] {
                    live[j] = true;
                    work.push(j);
                }
            }
        }
    }

    let dead = live.iter().filter(|&&l| !l).count() as u32;
    if dead == 0 {
        return 0;
    }

    // Remap: old absolute index -> new absolute index (or None if removed).
    let mut remap: Vec<Option<u32>> = vec![None; n];
    let mut new_funcs: Vec<CodeEntry> = Vec::with_capacity(n - dead as usize);
    for (i, entry) in funcs.drain(..).enumerate() {
        if live[i] {
            let new_abs = func_index_base + new_funcs.len() as u32;
            remap[i] = Some(new_abs);
            new_funcs.push(entry);
        }
    }

    for entry in &mut new_funcs {
        rewrite_calls_with_remap(&mut entry.3, func_index_base, &remap);
    }
    *funcs = new_funcs;
    dead
}

fn rewrite_calls_with_remap(body: &mut Vec<u8>, func_index_base: u32, remap: &[Option<u32>]) {
    let mut sites = find_call_sites(body);
    sites.sort_by(|a, b| b.0.cmp(&a.0));
    for (pos, abs) in sites {
        if abs >= func_index_base {
            let i = (abs - func_index_base) as usize;
            if let Some(Some(new_abs)) = remap.get(i) {
                if *new_abs != abs {
                    rewrite_call_target(body, pos, *new_abs);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_unreferenced_func() {
        // func0: empty; func1 (export/main): call nothing
        let mut funcs = vec![
            (0, 0, 0, vec![0x41, 0x01, 0x1A]), // dead: i32.const 1; drop
            (0, 0, 0, vec![0x41, 0x2A]),       // live main: i32.const 42
        ];
        let stats = optimize_module_funcs_ex(&mut funcs, 0, &[1], WasmOptLevel::O2, true);
        assert_eq!(stats.dead_funcs_removed, 1);
        assert_eq!(funcs.len(), 1);
        assert_eq!(funcs[0].3, vec![0x41, 0x2A]);
    }

    #[test]
    fn stubs_dead_without_shrink() {
        let mut funcs = vec![
            (0, 0, 0, vec![0x41, 0x01, 0x1A]),
            (0, 0, 0, vec![0x41, 0x2A]),
        ];
        let stats = optimize_module_funcs(&mut funcs, 0, &[1], WasmOptLevel::O2);
        assert_eq!(stats.dead_funcs_removed, 1);
        assert_eq!(funcs.len(), 2);
        assert_eq!(funcs[0].3, vec![0x00]);
    }

    #[test]
    fn inline_strips_callee_return() {
        // `i32.const 1; return` must not return from the caller.
        let leaf = vec![0x41, 0x01, 0x0F];
        let inlined = super::super::encoder_helpers::inline_leaf_body(&leaf).unwrap();
        assert_eq!(inlined, vec![0x41, 0x01]);
        // `i32.const 0` contains a 0x00 immediate and is still a leaf.
        let zero = vec![0x41, 0x00, 0x0F];
        assert_eq!(
            super::super::encoder_helpers::inline_leaf_body(&zero).unwrap(),
            vec![0x41, 0x00]
        );
        // local.get is the callee frame and must stay a call.
        assert!(super::super::encoder_helpers::inline_leaf_body(&[0x20, 0x00, 0x0F]).is_none());
    }

    #[test]
    fn keeps_callee_of_export() {
        // Non-inlinable leaf (contains a block) so DCE must keep it via the call graph.
        let mut funcs = vec![
            (0, 0, 0, vec![0x02, 0x40, 0x41, 0x07, 0x0B]), // block … end
            (0, 0, 0, vec![0x10, 0x00]),                   // call 0
        ];
        let stats = optimize_module_funcs(&mut funcs, 0, &[1], WasmOptLevel::O2);
        assert_eq!(stats.dead_funcs_removed, 0);
        assert_eq!(funcs.len(), 2);
        assert_ne!(funcs[0].3, vec![0x00]);
    }
}
