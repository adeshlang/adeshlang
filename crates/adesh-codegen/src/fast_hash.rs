//! Hash maps for keys that the compiler makes itself, such as registers,
//! blocks and labels.
//!
//! The standard hasher withstands keys that are chosen to collide, which costs
//! more than most of the work on such small keys. Without its random seed,
//! maps are also visited in the same order in every run.

use std::hash::{BuildHasherDefault, Hasher};

pub type HashMap<K, V> = std::collections::HashMap<K, V, BuildHasherDefault<FastHasher>>;
pub type HashSet<K> = std::collections::HashSet<K, BuildHasherDefault<FastHasher>>;

#[derive(Clone, Copy, Default)]
pub struct FastHasher(u64);

impl FastHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.0 = (self.0.wrapping_add(word)).wrapping_mul(0xF135_7AEA_2E62_A9C5);
    }
}

impl Hasher for FastHasher {
    #[inline]
    fn finish(&self) -> u64 {
        // The best bits of a product are at its top; the maps use the lowest.
        self.0.rotate_left(26)
    }

    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for word in words {
            self.add(u64::from_le_bytes(*word));
            self.0 = self.0.rotate_left(23);
        }
        let mut last = [0; 8];
        last[..rest.len()].copy_from_slice(rest);
        self.add(u64::from_le_bytes(last) ^ (bytes.len() as u64) << 56);
    }

    #[inline]
    fn write_u8(&mut self, n: u8) {
        self.add(n.into());
    }

    #[inline]
    fn write_u16(&mut self, n: u16) {
        self.add(n.into());
    }

    #[inline]
    fn write_u32(&mut self, n: u32) {
        self.add(n.into());
    }

    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }

    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hash::{BuildHasher, Hash};

    fn hash(value: impl Hash) -> u64 {
        BuildHasherDefault::<FastHasher>::default().hash_one(value)
    }

    #[test]
    fn small_numbers_and_labels_spread_over_the_table() {
        // The low bits choose the place and the top seven tell keys apart.
        for shift in [0, 57] {
            let mut numbers = [0; 128];
            let mut labels = [0; 128];
            for n in 0..12_800_u32 {
                numbers[(hash(n) >> shift & 127) as usize] += 1;
                labels[(hash(format!("block_{n}")) >> shift & 127) as usize] += 1;
            }
            assert!(numbers.iter().chain(&labels).all(|n| (30..300).contains(n)));
        }
    }

    #[test]
    fn different_texts_differ() {
        let texts = ["", "\0", "a", "a\0", "aaaaaaaa", "aaaaaaaa\0", "aaaaaaaab"];
        let hashes: HashSet<u64> = texts.iter().map(hash).collect();
        assert_eq!(hashes.len(), texts.len());
    }
}
