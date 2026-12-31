pub mod analysis;
pub mod config;
pub mod contracts;
mod entities;
mod migration;
mod recycle;
pub mod storage;
pub mod workspace;

pub use contracts::{StudioError, StudioResult};

pub fn fingerprint(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}
