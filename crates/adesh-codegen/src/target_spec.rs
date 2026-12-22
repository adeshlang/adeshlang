//! Centralized Target Specification and Machine Configuration for AdeshLang.
//!
//! Encapsulates architecture, OS, ABI, pointer width, endianness, calling convention,
//! stack alignment, object format, and code models to avoid scattered target checks across the backend.

use crate::opt::CpuFeatures;
use adesh_object::{
    Architecture, ArchitectureDescriptor, DataLayoutSpec, EmbeddedArchitecture,
    ExecutableFormatKind, MemoryModelKind, OperatingSystem, RuntimeProfile, TargetDescriptor,
    TargetFeatures,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TargetAbi {
    SysV,
    I686SysV,
    Dos16,
    Avr,
    Dsp56k,
    Win32,
    Win64,
    Aapcs64,
    RiscV64,
    WasmUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Endianness {
    Little,
    Big,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ObjectFormatKind {
    Adob,
    Elf32,
    Elf64,
    PeCoff,
    MachO64,
    DosCom,
    DosMz,
    IntelHex,
    Dsp56kLod,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RelocationModel {
    Static,
    Pic,
    Pie,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CodeModel {
    Small,
    Medium,
    Large,
}

/// Comprehensive Central Target Specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetSpec {
    pub descriptor: TargetDescriptor,
    pub arch_descriptor: &'static ArchitectureDescriptor,
    pub data_layout: &'static DataLayoutSpec,
    pub runtime_profile: RuntimeProfile,
    pub memory_model: MemoryModelKind,
    pub executable_format: ExecutableFormatKind,
    pub architecture: Architecture,
    pub os: OperatingSystem,
    pub abi: TargetAbi,
    pub pointer_width_bits: u8,
    pub endianness: Endianness,
    pub stack_alignment_bytes: usize,
    pub object_format: ObjectFormatKind,
    pub relocation_model: RelocationModel,
    pub code_model: CodeModel,
    pub features: TargetFeatures,
}

/// The target-facing portion of the native compiler contract.
///
/// `TargetSpec` describes object formats and ABI policy. `TargetDescription`
/// adds the information needed by Machine IR legality, cost, and allocation
/// passes without making those passes depend on a concrete encoder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetDescription {
    pub triple: String,
    pub architecture: String,
    pub abi: TargetAbi,
    pub pointer_width_bits: u8,
    pub stack_alignment_bytes: usize,
    pub register_width_bits: u16,
    pub gpr_count: u16,
    pub float_register_count: u16,
    pub vector_width_bits: Vec<u16>,
    pub scalable_vectors: bool,
    pub cpu_features: CpuFeatures,
    pub instruction_costs: InstructionCostModel,
}

/// Conservative target-independent costs used by profitability analyses.
/// These are relative costs, not claims about a specific microarchitecture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionCostModel {
    pub integer_add: u16,
    pub integer_mul: u16,
    pub integer_div: u16,
    pub load: u16,
    pub store: u16,
    pub branch: u16,
    pub call: u16,
    pub vector_setup: u16,
}

impl Default for InstructionCostModel {
    fn default() -> Self {
        Self {
            integer_add: 1,
            integer_mul: 3,
            integer_div: 12,
            load: 2,
            store: 2,
            branch: 2,
            call: 8,
            vector_setup: 2,
        }
    }
}

impl TargetSpec {
    /// Construct TargetSpec from a TargetDescriptor.
    pub fn for_descriptor(descriptor: TargetDescriptor) -> Self {
        let arch = descriptor.architecture.clone();
        let os = descriptor.operating_system;
        let arch_descriptor = descriptor.arch_descriptor();
        let data_layout = &arch_descriptor.data_layout;

        let abi = match (&arch, os) {
            (Architecture::I8086, _) | (_, OperatingSystem::Dos) => TargetAbi::Dos16,
            (Architecture::Embedded(EmbeddedArchitecture::Avr), _) => TargetAbi::Avr,
            (Architecture::Dsp56000, _) => TargetAbi::Dsp56k,
            (Architecture::X86, OperatingSystem::Windows) => TargetAbi::Win32,
            (Architecture::X86, _) => TargetAbi::I686SysV,
            (Architecture::X86_64, OperatingSystem::Windows) => TargetAbi::Win64,
            (Architecture::X86_64, _) => TargetAbi::SysV,
            (Architecture::AArch64, _) => TargetAbi::Aapcs64,
            (Architecture::RiscV64, _) => TargetAbi::RiscV64,
            (Architecture::Wasm32, _) => TargetAbi::WasmUnknown,
            _ => TargetAbi::SysV,
        };

        let pointer_width_bits = data_layout.pointer_width_bits as u8;

        let object_format = match (&arch, os) {
            (Architecture::I8086, _) | (_, OperatingSystem::Dos) => ObjectFormatKind::DosCom,
            (Architecture::Embedded(EmbeddedArchitecture::Avr), _) => ObjectFormatKind::Elf32,
            (Architecture::Dsp56000, _) => ObjectFormatKind::Dsp56kLod,
            (Architecture::X86, OperatingSystem::Windows) => ObjectFormatKind::PeCoff,
            (Architecture::X86, _) => ObjectFormatKind::Elf32,
            (_, OperatingSystem::Windows) => ObjectFormatKind::PeCoff,
            (_, OperatingSystem::MacOS | OperatingSystem::Ios) => ObjectFormatKind::MachO64,
            _ => ObjectFormatKind::Elf64,
        };

        let endianness = match descriptor.endianness {
            adesh_object::Endianness::Little => Endianness::Little,
            adesh_object::Endianness::Big => Endianness::Big,
        };
        let relocation_model = if matches!(
            arch,
            Architecture::X86
                | Architecture::I8086
                | Architecture::Embedded(EmbeddedArchitecture::Avr)
                | Architecture::Dsp56000
        ) {
            RelocationModel::Static
        } else {
            RelocationModel::Pic
        };
        let stack_alignment_bytes = match (&arch, abi) {
            (Architecture::I8086, _) => 2,
            (Architecture::Embedded(EmbeddedArchitecture::Avr), _) => 1,
            (Architecture::Dsp56000, _) => 1,
            (Architecture::X86, TargetAbi::Win32) => 4,
            (Architecture::X86, TargetAbi::I686SysV | TargetAbi::SysV) => 16,
            (Architecture::Arm, _) => 8,
            (Architecture::RiscV32, _) => 16,
            _ => 16,
        };

        Self {
            descriptor: descriptor.clone(),
            arch_descriptor,
            data_layout,
            runtime_profile: arch_descriptor.runtime_profile,
            memory_model: arch_descriptor.memory_model,
            executable_format: arch_descriptor
                .executable_formats
                .first()
                .copied()
                .unwrap_or(ExecutableFormatKind::Elf64),
            architecture: arch,
            os,
            abi,
            pointer_width_bits,
            endianness,
            stack_alignment_bytes,
            object_format,
            relocation_model,
            code_model: CodeModel::Small,
            features: descriptor.features,
        }
    }

    /// Convenience constructor for the current compilation host.
    pub fn host() -> Self {
        Self::for_descriptor(TargetDescriptor::host())
    }

    /// Resolve the explicitly requested ISA features into the conservative
    /// feature profile used by target-independent optimization passes.
    pub fn cpu_features(&self) -> CpuFeatures {
        let mut features = match self.architecture {
            Architecture::X86 | Architecture::X86_64 => CpuFeatures::x86_64_baseline(),
            Architecture::AArch64 => CpuFeatures::aarch64_neon(),
            Architecture::RiscV32 | Architecture::RiscV64 => CpuFeatures::default(),
            _ => CpuFeatures::default(),
        };

        let explicit = |names: &[&str]| {
            self.features
                .features
                .iter()
                .find(|feature| {
                    names
                        .iter()
                        .any(|name| feature.name.eq_ignore_ascii_case(name))
                })
                .map(|feature| feature.enabled)
        };

        if let Some(enabled) = explicit(&["sse2"]) {
            features.has_sse2 = enabled;
        }
        if let Some(enabled) = explicit(&["sse4.2", "sse42"]) {
            features.has_sse42 = enabled;
        }
        if let Some(enabled) = explicit(&["avx"]) {
            features.has_avx = enabled;
        }
        if let Some(enabled) = explicit(&["avx2"]) {
            features.has_avx2 = enabled;
        }
        if let Some(enabled) = explicit(&["avx512f", "avx512"]) {
            features.has_avx512 = enabled;
        }
        if let Some(enabled) = explicit(&["neon", "asimd"]) {
            features.has_neon = enabled;
        }
        if let Some(enabled) = explicit(&["rvv", "v"]) {
            features.has_rvv = enabled;
        }

        // ISA extensions have architectural prerequisites. Normalize only
        // upward so a target cannot accidentally select AVX2 without AVX or
        // AVX-512 without its lower-width vector baseline.
        if features.has_avx512 {
            features.has_avx2 = true;
            features.has_avx = true;
            features.has_sse2 = true;
        } else if features.has_avx2 {
            features.has_avx = true;
            features.has_sse2 = true;
        }
        if features.has_sse42 {
            features.has_sse2 = true;
        }

        features
    }

    /// Materialize the immutable target description consumed by optimization,
    /// instruction selection, and register-allocation policy.
    pub fn description(&self) -> TargetDescription {
        let cpu_features = self.cpu_features();
        let (vector_width_bits, scalable_vectors) = match self.architecture {
            Architecture::X86 | Architecture::X86_64 => {
                let mut widths = Vec::new();
                if cpu_features.has_sse2 {
                    widths.push(128);
                }
                if cpu_features.has_avx2 {
                    widths.push(256);
                }
                if cpu_features.has_avx512 {
                    widths.push(512);
                }
                (widths, false)
            }
            Architecture::AArch64 if cpu_features.has_neon => (vec![128], false),
            Architecture::RiscV32 | Architecture::RiscV64 if cpu_features.has_rvv => {
                (vec![128], true)
            }
            _ => (Vec::new(), false),
        };

        let float_register_count = match self.architecture {
            Architecture::X86 | Architecture::X86_64 => 16,
            Architecture::AArch64 => 32,
            Architecture::RiscV32 | Architecture::RiscV64 => 32,
            _ => 0,
        };

        TargetDescription {
            triple: self.descriptor.triple_string(),
            architecture: self.arch_descriptor.architecture_id.to_string(),
            abi: self.abi,
            pointer_width_bits: self.pointer_width_bits,
            stack_alignment_bytes: self.stack_alignment_bytes,
            register_width_bits: self.arch_descriptor.register_width_bits,
            gpr_count: self.arch_descriptor.gpr_count as u16,
            float_register_count,
            vector_width_bits,
            scalable_vectors,
            cpu_features,
            instruction_costs: InstructionCostModel::default(),
        }
    }

    /// Convenience constructor for x86-64 Windows MSVC.
    pub fn x86_64_windows() -> Self {
        let desc = TargetDescriptor::from_triple("x86_64-pc-windows-msvc")
            .unwrap_or_else(|_| TargetDescriptor::host());
        Self::for_descriptor(desc)
    }

    pub fn windows_x64() -> Self {
        Self::x86_64_windows()
    }

    /// Convenience constructor for x86-64 Linux GNU (SysV).
    pub fn x86_64_linux() -> Self {
        let desc = TargetDescriptor::from_triple("x86_64-unknown-linux-gnu")
            .unwrap_or_else(|_| TargetDescriptor::host());
        Self::for_descriptor(desc)
    }

    pub fn linux_x64() -> Self {
        Self::x86_64_linux()
    }

    /// Convenience constructor for AArch64 macOS.
    pub fn macos_arm64() -> Self {
        let desc = TargetDescriptor::from_triple("aarch64-apple-darwin")
            .unwrap_or_else(|_| TargetDescriptor::host());
        Self::for_descriptor(desc)
    }

    /// Convenience constructor for RISC-V 64.
    pub fn riscv64() -> Self {
        let desc = TargetDescriptor::from_triple("riscv64gc-unknown-linux-gnu")
            .unwrap_or_else(|_| TargetDescriptor::host());
        Self::for_descriptor(desc)
    }

    #[inline]
    pub fn is_windows(&self) -> bool {
        self.os == OperatingSystem::Windows
    }

    #[inline]
    pub fn is_sysv(&self) -> bool {
        matches!(self.abi, TargetAbi::SysV | TargetAbi::I686SysV)
    }

    #[inline]
    pub fn shadow_space_bytes(&self) -> usize {
        if self.abi == TargetAbi::Win64 { 32 } else { 0 }
    }
}

impl TargetDescription {
    pub fn for_descriptor(descriptor: TargetDescriptor) -> Self {
        TargetSpec::for_descriptor(descriptor).description()
    }

    pub fn host() -> Self {
        TargetSpec::host().description()
    }

    pub fn supports_vector_bits(&self, bits: u16) -> bool {
        self.vector_width_bits.contains(&bits)
            || (self.scalable_vectors
                && bits <= self.vector_width_bits.iter().copied().max().unwrap_or(0))
    }

    pub fn max_vector_bits(&self) -> u16 {
        self.vector_width_bits.iter().copied().max().unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x86_target_description_is_conservative_by_default() {
        let description = TargetSpec::x86_64_linux().description();
        assert_eq!(description.pointer_width_bits, 64);
        assert_eq!(description.gpr_count, 16);
        assert!(description.cpu_features.has_sse2);
        assert!(description.supports_vector_bits(128));
        assert!(!description.supports_vector_bits(512));
    }

    #[test]
    fn explicit_x86_features_expand_vector_capabilities() {
        let mut descriptor =
            TargetDescriptor::from_triple("x86_64-unknown-linux-gnu").expect("valid x86-64 target");
        descriptor.features.enable("avx2");
        let description = TargetSpec::for_descriptor(descriptor).description();

        assert!(description.cpu_features.has_avx);
        assert!(description.cpu_features.has_avx2);
        assert!(description.supports_vector_bits(128));
        assert!(description.supports_vector_bits(256));
        assert!(!description.supports_vector_bits(512));
    }

    #[test]
    fn target_description_keeps_rvv_scalable() {
        let mut descriptor = TargetDescriptor::from_triple("riscv64gc-unknown-linux-gnu")
            .expect("valid riscv64 target");
        descriptor.features.enable("rvv");
        let description = TargetDescription::for_descriptor(descriptor);

        assert!(description.scalable_vectors);
        assert!(description.supports_vector_bits(128));
        assert!(description.supports_vector_bits(64));
    }
}
