//! ELF dynamic-linking metadata: dynamic relocations, import/export bookkeeping,
//! GNU hash table construction.
//!
//! The layout engine records dynamic relocations while it applies static
//! relocations to the output image; the ELF writer consumes them to emit
//! `.rela.dyn` / `.rela.plt` and the matching `DT_*` entries.

use crate::elf::header::gnu_hash;
use crate::names::HashMap;
use std::collections::HashSet;

/// A dynamic relocation to be emitted into `.rela.dyn` / `.rela.plt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElfDynamicReloc {
    /// Virtual address of the storage unit to relocate (`r_offset`),
    /// expressed in the link-time address space (the loader adds the load
    /// bias for `ET_DYN` images).
    pub offset: u64,
    pub kind: ElfDynamicRelocKind,
    /// Dynamic symbol name the relocation binds against (`None` for
    /// base-relative relocations such as `R_X86_64_RELATIVE`).
    pub symbol: Option<String>,
    /// `r_addend`.
    pub addend: i64,
}

/// Dynamic relocation kinds emitted by Adesh links.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElfDynamicRelocKind {
    /// `R_X86_64_RELATIVE` / `R_AARCH64_RELATIVE`: `*offset = load_bias + addend`.
    Relative,
    /// `R_X86_64_JUMP_SLOT` / `R_AARCH64_JUMP_SLOT`: PLT GOT slot,
    /// `*offset = resolve(symbol)`. Bound eagerly (`DT_BIND_NOW`).
    JumpSlot,
    /// `R_X86_64_TPOFF64`: TLS initial-exec GOT slot,
    /// `*offset = tp + offset_of(symbol_in_static_tls_block)`. The dynamic
    /// loader resolves the thread-pointer-relative offset at startup.
    Tpoff64,
    /// `R_X86_64_COPY`: copy-relocated imported data object. `r_offset`
    /// names a slot in the executable's own writable image sized for the
    /// object; the loader copies the C library's definition there at startup,
    /// so non-PIC direct accesses bind to the copy. The classic mechanism
    /// every non-PIE glibc executable uses for `environ`.
    Copy,
}

impl ElfDynamicRelocKind {
    /// ABI relocation number for the given architecture, or `None` when the
    /// architecture has no dynamic-relocation support in this linker (the
    /// link must then fail loudly instead of emitting an invalid number).
    pub fn abi_number(&self, arch: crate::target::Arch) -> Option<u32> {
        match arch {
            crate::target::Arch::X86_64 => match self {
                ElfDynamicRelocKind::Relative => Some(crate::elf::header::R_X86_64_RELATIVE),
                ElfDynamicRelocKind::JumpSlot => Some(crate::elf::header::R_X86_64_JUMP_SLOT),
                ElfDynamicRelocKind::Tpoff64 => Some(crate::elf::header::R_X86_64_TPOFF64),
                ElfDynamicRelocKind::Copy => Some(crate::elf::header::R_X86_64_COPY),
            },
            crate::target::Arch::AArch64 => match self {
                ElfDynamicRelocKind::Relative => Some(crate::elf::header::R_AARCH64_RELATIVE),
                ElfDynamicRelocKind::JumpSlot => Some(crate::elf::header::R_AARCH64_JUMP_SLOT),
                // AArch64 initial-exec uses R_AARCH64_TLS_TPREL + mrs reads,
                // a different (not yet implemented) emission path.
                ElfDynamicRelocKind::Tpoff64 => None,
                // AArch64 data imports use GOT-relative loads
                // (R_AARCH64_GLOB_DAT), a different (not yet implemented)
                // emission path.
                ElfDynamicRelocKind::Copy => None,
            },
            crate::target::Arch::Riscv64 => match self {
                ElfDynamicRelocKind::Relative => Some(crate::elf::header::R_RISCV_RELATIVE),
                ElfDynamicRelocKind::JumpSlot => Some(crate::elf::header::R_RISCV_JUMP_SLOT),
                ElfDynamicRelocKind::Tpoff64 => Some(crate::elf::header::R_RISCV_TLS_TPREL64),
                ElfDynamicRelocKind::Copy => None,
            },
            crate::target::Arch::Riscv32 => match self {
                ElfDynamicRelocKind::Relative => Some(crate::elf::header::R_RISCV_RELATIVE),
                ElfDynamicRelocKind::JumpSlot => Some(crate::elf::header::R_RISCV_JUMP_SLOT),
                ElfDynamicRelocKind::Tpoff64 => Some(crate::elf::header::R_RISCV_TLS_TPREL32),
                ElfDynamicRelocKind::Copy => None,
            },
            _ => None,
        }
    }
}

/// Everything the ELF writer needs to produce a dynamically linked image.
///
/// Constructed by the link driver from the layout results; consumed by
/// `ElfWriter::encode_elf`.
#[derive(Debug, Clone, Default)]
pub struct ElfLinkInfo {
    /// Omit the ordinary symbol and string tables, retaining loader metadata.
    pub strip_symtab: bool,
    /// Position-independent executable (`ET_DYN` + `DF_1_PIE` +
    /// `R_X86_64_RELATIVE` relocations).
    pub pie: bool,
    /// Dynamic import names (undefined `.dynsym` entries), deterministically
    /// ordered. Index `i` in this list occupies `.dynsym` slot `i + 1`.
    pub imports: Vec<String>,
    /// Virtual address of each import's GOT slot (from the layout engine).
    /// `None` entries mean no GOT slot (data imports are rejected earlier).
    pub got_slots: HashMap<String, u64>,
    /// Dynamic relocations (both `.rela.dyn` and `.rela.plt` entries).
    pub dynamic_relocs: Vec<ElfDynamicReloc>,
    /// `PT_INTERP` path. `None` for static executables and shared libraries.
    pub interpreter: Option<String>,
    /// `DT_NEEDED` sonames.
    pub needed_libs: Vec<String>,
    /// `DT_SONAME` for shared libraries.
    pub soname: Option<String>,
    /// The defined symbols that other images can see. `None` for all global
    /// ones.
    pub exports: Option<HashSet<String>>,
}

/// Functions and data of the C library that a program may replace. The library
/// must then use the definition of the program too.
const REPLACES_LIBC: &[&str] = &[
    "aligned_alloc",
    "calloc",
    "environ",
    "free",
    "malloc",
    "malloc_usable_size",
    "memalign",
    "posix_memalign",
    "pvalloc",
    "realloc",
    "valloc",
];

/// Libraries that refer to no symbol of a program but [`REPLACES_LIBC`].
const SYSTEM_LIBRARIES: &[&str] = &["c", "dl", "gcc_s", "m", "pthread", "rt", "util"];

/// What an executable exports: what it was asked to, and what its libraries and
/// dynamic relocations refer to by name. `None` if that is not known.
///
/// The dynamic loader looks up every import of every library in the executable
/// first, so exporting all symbols slows down each start.
pub fn executable_exports(
    requested: &[String],
    libraries: &[String],
    relocs: &[ElfDynamicReloc],
) -> Option<HashSet<String>> {
    let is_system = |library: &String| {
        let name = library.split(".so").next().unwrap_or(library);
        let name = if library.contains(".so") {
            name.strip_prefix("lib").unwrap_or(name)
        } else {
            name
        };
        SYSTEM_LIBRARIES.contains(&name)
    };
    if !libraries.iter().all(is_system) {
        return None;
    }
    let mut exports: HashSet<String> = requested.iter().cloned().collect();
    exports.extend(REPLACES_LIBC.iter().map(|name| name.to_string()));
    exports.extend(relocs.iter().filter_map(|reloc| reloc.symbol.clone()));
    Some(exports)
}

impl ElfLinkInfo {
    /// Whether the emitted ELF must be `ET_DYN` (PIE executable or shared
    /// library).
    pub fn is_et_dyn(&self, is_shared: bool) -> bool {
        is_shared || self.pie
    }

    /// Whether any dynamic-linking metadata must be emitted at all.
    pub fn is_dynamic(&self) -> bool {
        self.pie
            || !self.imports.is_empty()
            || !self.dynamic_relocs.is_empty()
            || !self.needed_libs.is_empty()
            || self.soname.is_some()
            || self.interpreter.is_some()
    }
}

/// Build a GNU hash table (`.gnu.hash`) over `names`.
///
/// Each `names[i]` will occupy the `.dynsym` slot given by
/// `table.order[i] + first_hashed`. The chain array stores masked GNU hash
/// values with a low terminating bit (the format glibc/musl implement):
/// a bucket walk starts at `buckets[b]` and proceeds contiguously through
/// the chain array until an entry with its low bit set.
///
/// `first_hashed` must be >= 1: `.dynsym` slot 0 is the null symbol and is
/// never hashed.
pub fn build_gnu_hash(names: &[&str], first_hashed: u32) -> GnuHashTable {
    let n = names.len();
    // Two to four symbols in each bucket: a lookup compares few of them.
    let nbuckets = (n / 4).next_power_of_two() as u32;

    // Stable order: bucket ascending, then original index — symbols of one
    // bucket must be contiguous for the contiguous chain walk.
    let mut order: Vec<usize> = (0..n).collect();
    let bucket_of = |idx: usize| gnu_hash(names[idx].as_bytes()) % nbuckets;
    order.sort_by_key(|&idx| (bucket_of(idx), idx));

    let mut buckets = vec![0u32; nbuckets as usize];
    // chain[i] belongs to hashed slot i (relative to the hashed region).
    let mut chains = vec![0u32; n];

    for chain_pos in 0..n {
        let name_idx = order[chain_pos];
        let h = gnu_hash(names[name_idx].as_bytes());
        let b = bucket_of(name_idx) as usize;
        if buckets[b] == 0 {
            buckets[b] = first_hashed + chain_pos as u32;
        }
        // Low bit set terminates the bucket walk: last symbol of its bucket.
        let is_last = chain_pos + 1 == n || bucket_of(order[chain_pos + 1]) as usize != b;
        chains[chain_pos] = (h & !1) | is_last as u32;
    }

    // Bloom filter of 64-bit words: a name sets the bits `hash % 64` and
    // `(hash >> shift) % 64` of the one word `(hash / 64) % bloom_size`. The
    // loader needs a power of two, and at least 8 bits for each name keep most
    // names that are not here from being searched for.
    let bloom_size = n.div_ceil(8).next_power_of_two();
    // The second bit must not follow from the word and the first one.
    let bloom_shift = 6 + bloom_size.trailing_zeros();
    let mut bloom = vec![0u64; bloom_size];
    for &name_idx in &order {
        let h = gnu_hash(names[name_idx].as_bytes());
        bloom[(h / 64) as usize % bloom_size] |=
            1u64 << (h % 64) | 1u64 << ((h >> bloom_shift) % 64);
    }

    GnuHashTable {
        nbuckets,
        bloom,
        bloom_shift,
        buckets,
        chains,
        order,
    }
}

/// A built GNU hash table plus the `.dynsym` permutation it requires.
#[derive(Debug, Clone)]
pub struct GnuHashTable {
    pub nbuckets: u32,
    pub bloom: Vec<u64>,
    pub bloom_shift: u32,
    /// Absolute `.dynsym` slot of each bucket's first symbol.
    pub buckets: Vec<u32>,
    /// Masked hash values with terminating low bit, hashed-region-relative.
    pub chains: Vec<u32>,
    /// `order[i]` = index into the input name list that hashed slot `i`
    /// (absolute slot `i + first_hashed`) must contain.
    pub order: Vec<usize>,
}

impl GnuHashTable {
    /// Encode the table for the file, given `first_hashed` (the first
    /// `.dynsym` slot covered by this table; must be >= 1 because slot 0 is
    /// the null symbol).
    pub fn encode(&self, first_hashed: u32) -> Vec<u8> {
        self.encode_with_endian(first_hashed, false)
    }

    /// Encode the table with explicit endianness.
    pub fn encode_with_endian(&self, first_hashed: u32, is_big: bool) -> Vec<u8> {
        let mut out = Vec::new();
        if is_big {
            out.extend_from_slice(&self.nbuckets.to_be_bytes());
            out.extend_from_slice(&first_hashed.to_be_bytes());
            out.extend_from_slice(&(self.bloom.len() as u32).to_be_bytes());
            out.extend_from_slice(&self.bloom_shift.to_be_bytes());
            for w in &self.bloom {
                out.extend_from_slice(&w.to_be_bytes());
            }
            for b in &self.buckets {
                out.extend_from_slice(&b.to_be_bytes());
            }
            for c in &self.chains {
                out.extend_from_slice(&c.to_be_bytes());
            }
        } else {
            out.extend_from_slice(&self.nbuckets.to_le_bytes());
            out.extend_from_slice(&first_hashed.to_le_bytes());
            out.extend_from_slice(&(self.bloom.len() as u32).to_le_bytes());
            out.extend_from_slice(&self.bloom_shift.to_le_bytes());
            for w in &self.bloom {
                out.extend_from_slice(&w.to_le_bytes());
            }
            for b in &self.buckets {
                out.extend_from_slice(&b.to_le_bytes());
            }
            for c in &self.chains {
                out.extend_from_slice(&c.to_le_bytes());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::elf::header::gnu_hash;

    /// glibc-compatible `.gnu.hash` lookup over a simulated dynsym: walk the
    /// chain array contiguously from the bucket start, comparing masked hash
    /// values, until a chain entry with its terminating low bit set.
    fn gnu_lookup<'a>(
        table: &GnuHashTable,
        names: &'a [&'a str],
        slot_of_name: &[usize],
        first_hashed: u32,
        query: &str,
    ) -> Option<&'a str> {
        let h = gnu_hash(query.as_bytes());
        let bucket = (h % table.nbuckets) as usize;
        let start = table.buckets[bucket];
        if start == 0 || start < first_hashed {
            return None;
        }
        let bloom_ok = {
            // The loader tests both bits in one word.
            let w = table.bloom[(h / 64) as usize & (table.bloom.len() - 1)];
            (w >> (h % 64)) & (w >> ((h >> table.bloom_shift) % 64)) & 1 == 1
        };
        if !bloom_ok {
            return None;
        }
        let masked = h & !1;
        let mut rel = (start - first_hashed) as usize;
        loop {
            assert!(rel < table.chains.len(), "chain walk ran off the table");
            let entry = table.chains[rel];
            if (entry & !1) == masked {
                // Slot start maps back to a name; verify by string as the
                // loader's second-stage comparison does.
                let name_idx = table.order[rel];
                if names[name_idx] == query {
                    let _ = slot_of_name;
                    return Some(names[name_idx]);
                }
            }
            if entry & 1 == 1 {
                return None;
            }
            rel += 1;
        }
    }

    #[test]
    fn gnu_hash_table_resolves_every_name() {
        const FIRST_HASHED: u32 = 1;
        let names = vec![
            "puts", "printf", "malloc", "free", "memcpy", "strlen", "exit",
        ];
        let table = build_gnu_hash(&names, FIRST_HASHED);

        for name in &names {
            assert_eq!(
                gnu_lookup(&table, &names, &[], FIRST_HASHED, name),
                Some(*name),
                "gnu.hash lookup failed for `{name}`"
            );
        }
        assert_eq!(
            gnu_lookup(&table, &names, &[], FIRST_HASHED, "absent_symbol"),
            None
        );
    }

    /// As the loader does it: the filter first, then one bucket.
    #[test]
    fn a_large_gnu_hash_table_answers_with_few_comparisons() {
        let names: Vec<String> = (0..5000).map(|i| format!("symbol_{i}")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let table = build_gnu_hash(&names, 1);
        assert!(table.bloom.len().is_power_of_two());
        let may_have = |name: &str| {
            let h = gnu_hash(name.as_bytes());
            let word = table.bloom[(h / 64) as usize & (table.bloom.len() - 1)];
            word >> (h % 64) & word >> ((h >> table.bloom_shift) % 64) & 1 == 1
        };
        let mut compared = 0;
        for name in &names {
            assert!(may_have(name), "the filter hides `{name}`");
            assert_eq!(gnu_lookup(&table, &names, &[], 1, name), Some(*name));
            let bucket = gnu_hash(name.as_bytes()) % table.nbuckets;
            let start = table.buckets[bucket as usize] as usize - 1;
            compared += table.chains[start..]
                .iter()
                .position(|h| h & 1 == 1)
                .unwrap()
                + 1;
        }
        assert!(compared < 10 * names.len(), "{compared} comparisons");
        let wrong = (0..5000)
            .filter(|i| may_have(&format!("absent_{i}")))
            .count();
        assert!(wrong < 1000, "the filter lets {wrong} of 5000 through");
    }

    #[test]
    fn executables_export_only_what_others_refer_to() {
        let strings = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        let relocs = [ElfDynamicReloc {
            offset: 0,
            kind: ElfDynamicRelocKind::Tpoff64,
            symbol: Some("thread_local".into()),
            addend: 0,
        }];
        let system = strings(&["m", "libpthread.so.0"]);
        let exports = executable_exports(&strings(&["wanted"]), &system, &relocs).unwrap();
        for name in ["wanted", "thread_local", "malloc"] {
            assert!(exports.contains(name), "{name}");
        }
        assert!(!exports.contains("main"));
        // Another library may call back into the program.
        assert!(executable_exports(&[], &strings(&["plugin"]), &relocs).is_none());
    }

    #[test]
    fn gnu_hash_bucket_walks_terminate() {
        let names: Vec<&str> = vec!["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l"];
        let table = build_gnu_hash(&names, 1);
        // Every non-zero bucket must start inside the hashed region and its
        // walk must terminate on a low-bit entry within bounds.
        for &start in &table.buckets {
            if start == 0 {
                continue;
            }
            assert!(start >= 1 && (start - 1) < table.chains.len() as u32);
            let mut rel = (start - 1) as usize;
            let mut hops = 0;
            loop {
                assert!(rel < table.chains.len(), "chain ran off the table");
                let entry = table.chains[rel];
                hops += 1;
                if entry & 1 == 1 {
                    break;
                }
                rel += 1;
                assert!(hops <= names.len() + 1, "chain did not terminate");
            }
        }
    }

    #[test]
    fn bucket_walks_cover_every_hashed_slot_exactly_once() {
        let names: Vec<&str> = (0..24)
            .map(|i| match i % 5 {
                0 => "alpha",
                1 => "beta",
                2 => "gamma",
                3 => "delta",
                _ => "epsilon",
            })
            .chain(std::iter::once("zeta"))
            .collect();
        let table = build_gnu_hash(&names, 1);
        // Collect all slots visited by all bucket walks: they must cover the
        // hashed region exactly once (no slot double-reachable, none orphaned).
        let mut visited = vec![false; names.len()];
        for &start in &table.buckets {
            if start == 0 {
                continue;
            }
            let mut rel = (start - 1) as usize;
            loop {
                assert!(!visited[rel], "hashed slot {rel} reachable twice");
                visited[rel] = true;
                if table.chains[rel] & 1 == 1 {
                    break;
                }
                rel += 1;
            }
        }
        assert!(
            visited.iter().all(|&v| v),
            "some hashed slot is unreachable"
        );
    }

    #[test]
    fn dyn_reloc_abi_numbers_are_correct() {
        assert_eq!(
            ElfDynamicRelocKind::Relative.abi_number(crate::target::Arch::X86_64),
            Some(8)
        );
        assert_eq!(
            ElfDynamicRelocKind::JumpSlot.abi_number(crate::target::Arch::X86_64),
            Some(7)
        );
        assert_eq!(
            ElfDynamicRelocKind::Relative.abi_number(crate::target::Arch::Riscv64),
            Some(3)
        );
        assert_eq!(
            ElfDynamicRelocKind::JumpSlot.abi_number(crate::target::Arch::Riscv64),
            Some(5)
        );
        assert_eq!(
            ElfDynamicRelocKind::JumpSlot.abi_number(crate::target::Arch::X86),
            None,
            "unsupported targets must fail loudly, not emit a bogus number"
        );
    }
}
