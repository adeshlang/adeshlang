//! Hash tables for the names and positions the linker looks up all the time.
//!
//! A link hashes the long names of a runtime library some hundred thousand
//! times. The hash of the standard library protects against chosen keys, which
//! costs more than everything else the linker does, and it orders its tables
//! differently in each run. This one is simple, and always the same.

use std::hash::{BuildHasherDefault, Hasher};

pub type HashMap<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<NameHasher>>;
pub type HashSet<K> = std::collections::HashSet<K, BuildHasherDefault<NameHasher>>;

/// Mixes eight bytes at a time by multiplication.
#[derive(Debug, Clone, Copy, Default)]
pub struct NameHasher(u64);

impl NameHasher {
    fn mix(&mut self, word: u64) {
        self.0 = (self.0.rotate_left(5) ^ word).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

impl Hasher for NameHasher {
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for word in words {
            self.mix(u64::from_le_bytes(*word));
        }
        if !rest.is_empty() {
            let mut word = [0; 8];
            word[..rest.len()].copy_from_slice(rest);
            word[7] = rest.len() as u8;
            self.mix(u64::from_le_bytes(word));
        }
    }

    fn write_u8(&mut self, value: u8) {
        self.mix(u64::from(value));
    }

    fn write_u32(&mut self, value: u32) {
        self.mix(u64::from(value));
    }

    fn write_u64(&mut self, value: u64) {
        self.mix(value);
    }

    fn write_usize(&mut self, value: usize) {
        self.mix(value as u64);
    }

    fn finish(&self) -> u64 {
        // The best bits of a product are the high ones; tables use the low.
        self.0.rotate_left(26)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::{BuildHasher, Hash};

    fn hash(value: impl Hash) -> u64 {
        BuildHasherDefault::<NameHasher>::default().hash_one(value)
    }

    #[test]
    fn similar_names_spread_over_a_table() {
        let mut buckets = HashSet::default();
        let mut tags = HashSet::default();
        for i in 0..4096 {
            let hash = hash(format!("_ZN12adesh_runtime5words17h{i:016x}E"));
            buckets.insert(hash % 4096);
            tags.insert(hash >> 57);
        }
        // Random hashes fill 1 - 1/e of the buckets, or 2589.
        assert!(buckets.len() > 2300, "{} buckets", buckets.len());
        assert!(tags.len() > 100, "{} tags", tags.len());
    }

    #[test]
    fn equal_keys_have_equal_hashes() {
        assert_eq!(hash("name"), hash(String::from("name")));
        assert_ne!(hash("name"), hash("name\0"));
        assert_ne!(hash((1usize, "a")), hash((2usize, "a")));
    }
}
