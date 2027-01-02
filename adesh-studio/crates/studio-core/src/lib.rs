pub mod analysis;
pub mod config;
pub mod contracts;
pub mod embedded;
mod entities;
pub mod extension;
pub mod ir_artifact;
mod migration;
mod recycle;
pub mod storage;
pub mod test_report;
pub mod trace_artifact;
pub mod workspace;

pub use contracts::{StudioError, StudioResult};

pub fn fingerprint(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}
