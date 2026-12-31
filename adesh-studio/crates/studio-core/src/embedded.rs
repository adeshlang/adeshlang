use crate::{StudioError, StudioResult};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum BoardSupportState {
    Planned,
    Experimental,
    BuildVerified,
    FlashVerified,
    RuntimeVerified,
    DebugVerified,
    ProductionSupported,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MemoryRegionSpec {
    pub name: String,
    #[ts(type = "number")]
    pub base_addr: u64,
    #[ts(type = "number")]
    pub size_bytes: u64,
    pub permissions: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct BoardProfile {
    pub id: String,
    pub name: String,
    pub mcu: String,
    pub arch: String,
    pub isa: String,
    pub abi: String,
    pub cpu_features: Vec<String>,
    pub memory_map: Vec<MemoryRegionSpec>,
    pub required_toolchain: String,
    pub flashing_method: Option<String>,
    pub debug_probe: Option<String>,
    pub support_state: BoardSupportState,
    pub verification_evidence: Option<String>,
    pub limitations: Vec<String>,
}

impl BoardProfile {
    pub fn validate(&self) -> StudioResult<()> {
        if self.id.trim().is_empty() || self.mcu.trim().is_empty() || self.arch.trim().is_empty() {
            return Err(StudioError::new("invalid_board", "Board profile must specify id, mcu, and arch."));
        }
        if self.support_state >= BoardSupportState::BuildVerified
            && self.verification_evidence.as_deref().is_none_or(|e| e.trim().is_empty())
        {
            return Err(StudioError::new(
                "missing_evidence",
                format!("Board `{}` cannot claim {:?} without verification_evidence.", self.id, self.support_state),
            ));
        }
        let mut ranges: Vec<(u64, u64, &str)> = Vec::with_capacity(self.memory_map.len());
        for region in &self.memory_map {
            if region.size_bytes == 0 {
                return Err(StudioError::new("invalid_board", format!("Memory region `{}` has zero size.", region.name)));
            }
            let end = region
                .base_addr
                .checked_add(region.size_bytes)
                .ok_or_else(|| StudioError::new("invalid_board", format!("Memory region `{}` overflows address space.", region.name)))?;
            ranges.push((region.base_addr, end, region.name.as_str()));
        }
        ranges.sort_by_key(|r| r.0);
        for pair in ranges.windows(2) {
            if pair[0].1 > pair[1].0 {
                return Err(StudioError::new(
                    "invalid_board",
                    format!("Memory regions `{}` and `{}` overlap.", pair[0].2, pair[1].2),
                ));
            }
        }
        Ok(())
    }

    pub fn is_flashable(&self) -> bool {
        self.support_state >= BoardSupportState::FlashVerified && self.flashing_method.is_some()
    }
}

/// Built-in capability registry reflecting audited AdeshLang backend limits honestly.
pub fn default_board_registry() -> Vec<BoardProfile> {
    vec![
        BoardProfile {
            id: "generic-cortex-m4f".into(),
            name: "Generic ARM Cortex-M4F (return-only stub)".into(),
            mcu: "Cortex-M4F".into(),
            arch: "thumbv7em-none-eabihf".into(),
            isa: "ARMv7E-M Thumb-2".into(),
            abi: "eabihf".into(),
            cpu_features: vec!["thumb2".into()],
            memory_map: vec![
                MemoryRegionSpec { name: ".flash".into(), base_addr: 0x0800_0000, size_bytes: 512 * 1024, permissions: "rx".into() },
                MemoryRegionSpec { name: ".sram".into(), base_addr: 0x2000_0000, size_bytes: 128 * 1024, permissions: "rw".into() },
            ],
            required_toolchain: "adesh (embedded backend)".into(),
            flashing_method: None,
            debug_probe: Some("probe-rs / OpenOCD (not yet wired)".into()),
            support_state: BoardSupportState::Experimental,
            verification_evidence: None,
            limitations: vec![
                "crates/adesh-codegen/src/targets/embedded/mod.rs only emits `bx lr` for Nop/Return.".into(),
                "Function bodies, startup vector table, interrupts, and linker script are not implemented.".into(),
            ],
        },
        BoardProfile {
            id: "generic-rv32imac".into(),
            name: "Generic RISC-V RV32IMAC (blocked)".into(),
            mcu: "RV32IMAC".into(),
            arch: "riscv32imac-unknown-none-elf".into(),
            isa: "RV32IMAC".into(),
            abi: "ilp32".into(),
            cpu_features: vec!["i".into(), "m".into(), "a".into(), "c".into()],
            memory_map: vec![],
            required_toolchain: "adesh (RV32 backend pending)".into(),
            flashing_method: None,
            debug_probe: None,
            support_state: BoardSupportState::Planned,
            verification_evidence: None,
            limitations: vec![
                "crates/adesh-codegen/src/targets/mod.rs:133 explicitly rejects RV32 (RISC-V backend is RV64-only).".into(),
            ],
        },
        BoardProfile {
            id: "esp32-s3".into(),
            name: "ESP32-S3 (blocked: no Xtensa backend)".into(),
            mcu: "ESP32-S3".into(),
            arch: "xtensa-esp32s3-none-elf".into(),
            isa: "Xtensa LX7".into(),
            abi: "call0".into(),
            cpu_features: vec![],
            memory_map: vec![],
            required_toolchain: "external (esptool / ESP-IDF; native Adesh backend unavailable)".into(),
            flashing_method: None,
            debug_probe: None,
            support_state: BoardSupportState::Planned,
            verification_evidence: None,
            limitations: vec![
                "No Xtensa target backend exists in crates/adesh-codegen/src/targets/.".into(),
            ],
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_registry_is_valid_and_honest_about_flashing() {
        let boards = default_board_registry();
        assert_eq!(boards.len(), 3);
        for board in &boards {
            board.validate().unwrap();
            assert!(!board.is_flashable());
        }
    }

    #[test]
    fn refuses_verified_status_without_evidence() {
        let mut board = default_board_registry().remove(0);
        board.support_state = BoardSupportState::FlashVerified;
        board.verification_evidence = None;
        assert_eq!(board.validate().unwrap_err().code, "missing_evidence");
    }

    #[test]
    fn rejects_overlapping_memory_regions() {
        let mut board = default_board_registry().remove(0);
        board.memory_map.push(MemoryRegionSpec {
            name: ".overlap".into(),
            base_addr: 0x0804_0000,
            size_bytes: 16 * 1024,
            permissions: "rx".into(),
        });
        assert_eq!(board.validate().unwrap_err().code, "invalid_board");
    }
}
