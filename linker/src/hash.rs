//! Hashing utilities for build IDs, cache validation, and ICF.

use sha2::Digest;

/// SHA-256 with the instructions that the processor has for it. Half of a link
/// is hashing, so this must not depend on how the linker itself was compiled.
#[derive(Clone, Default)]
pub struct Sha256(sha2::Sha256);

impl Sha256 {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, data: &[u8]) {
        self.0.update(data);
    }

    pub fn finalize(self) -> [u8; 32] {
        self.0.finalize().into()
    }

    pub fn digest(data: &[u8]) -> [u8; 32] {
        sha2::Sha256::digest(data).into()
    }
}

/// Fast 64-bit FNV-1a hash for fast in-memory key hashing (ICF, symbol matching).
#[inline]
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

/// Compute standard SHA-256 digest of byte slice.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data)
}

/// Compute build ID based on requested style.
pub fn compute_build_id(style: crate::config::BuildIdStyle, data: &[u8]) -> Vec<u8> {
    match style {
        crate::config::BuildIdStyle::None => Vec::new(),
        crate::config::BuildIdStyle::Sha256 => sha256(data).to_vec(),
        crate::config::BuildIdStyle::Fast => fnv1a_64(data).to_be_bytes().to_vec(),
        crate::config::BuildIdStyle::Uuid => {
            let h = sha256(data);
            h[..16].to_vec()
        }
    }
}

/// Format bytes as a hex string.
pub fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}
