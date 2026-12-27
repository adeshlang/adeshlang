//! # Adesh CodeGen (`adesh-codegen`)
//!
//! Universal target backend code generation framework and native CPU/GPU/Accelerator codegen for Adesh.

#![allow(clippy::result_large_err)]
#![allow(unused)]
#![allow(dead_code)]

pub mod abi;
pub mod accelerators;
pub mod asm;
pub mod attributes;
pub mod backend;
pub mod binary_tools;
pub mod bootstrap;
pub mod bootstrap_boundary;
pub mod bugreport;
pub mod build_graph;
pub mod calling_convention;
pub mod compiler_arena;
pub mod compiler_server;
pub mod concurrency;
pub mod const_eval;
pub mod const_eval_vm;
pub mod cranelift_adapter;
pub mod crash;
pub mod debug;
pub mod debug_info;
pub mod driver;
pub mod error;
pub mod escape_analysis;
pub mod fast_hash;
pub mod ffi;
pub mod generics;
pub mod generics_v2;
pub mod inspect;
pub mod jit;
pub mod legalize;
pub mod machine_ir;
pub mod opt;
pub mod package;
pub mod package_security;
pub mod pgo_tools;
pub mod query;
pub mod register_alloc;
pub mod safety;
pub mod stack_maps;
pub mod stdlib_builder;
pub mod target_spec;
pub mod targets;
pub mod unwind_info;
pub mod vtable;

pub use abi::{
    Aapcs64Abi, AbiSpec, AbiType, AggregateReturnRules, AvrBareMetalAbi, CalleeSavedSet,
    CallerSavedSet, DosRealMode16Abi, Dsp56000Abi, RedZone, ReturnLocation, RiscV64Abi,
    ShadowSpace, StackAlignment, StackArgument, StackFrameLayout, StructPassingRules,
    SystemVI386Abi, SystemVX64Abi, UnwindRules, VariadicRules, WindowsX64Abi, create_abi_spec,
};
pub use accelerators::{GpuBackend, TensorAcceleratorBackend};
pub use asm::AssemblyEmitter;
pub use backend::{AcceleratorBackend, CodegenBackend};
pub use bootstrap::{
    BootstrapMatrix, BootstrapStageStatus, DependencyAuditEntry, DependencyAuditor,
    DependencyClassification,
};
pub use bugreport::BugReportBundle;
pub use calling_convention::{
    Aapcs32CallingConvention, Aapcs64CallingConvention, ArgumentLocation, AvrCallingConvention,
    CallingConvention, Dos16CallingConvention, Dsp56000CallingConvention, MoveLocation,
    MoveOperation, ParallelMoveResolver, RiscVCallingConvention, SystemVI386CallingConvention,
    SystemVX64CallingConvention, WasmCallingConvention, WindowsX64CallingConvention,
    resolve_call_arguments,
};
pub use concurrency::{AtomicOp, ConcurrencyPass, MemoryOrder};
pub use const_eval::{
    ConstEvalError, ConstEvalLimits, ConstEvaluator, ConstExpr, ConstFunction, ConstValue,
};
pub use cranelift_adapter::CraneliftAdapter;
pub use crash::{CrashReport, CrashReporter, CrashSignal, CrashStackFrame};
pub use debug::{DebugEngine, FunctionDebugInfo, LocalVariableDebugInfo, VariableStorage};
pub use debug_info::{FunctionDebugMetadata, LineTableEntry, ModuleDebugInfo, SourceLocation};
pub use driver::{
    CompilationCacheKey, CompilerDriver, CompilerResourceLimits, CompilerStats, DriverConfig,
};
pub use error::CodegenError;
pub use ffi::{
    FfiCallLowerer, ForeignCallingConvention, ForeignFunctionDeclaration, ForeignParam,
    ForeignSignature, ForeignType,
};
pub use generics::{
    ConcreteType, GenericFunctionTemplate, MonomorphizationEngine, MonomorphizedFunction,
};
pub use inspect::{
    CompilerInspector, InspectComponent, ObjectDumpReport, SectionDumpInfo, SymbolDumpInfo,
};
pub use machine_ir::{
    ConditionCode, MachineBlock, MachineFunction, MachineInstruction, MachineOperand,
    MachineRegister, NativeModule, PhysicalRegister, VirtualRegister,
};
pub use opt::{
    AliasAnalysis, AnalysisCacheStats, AnalysisContext, AnalysisKind, AnalysisMemoryStats,
    AnalysisRejectionReason, ArrayOptimizer, AutoVectorizePass, BasicBlockScheduler, BlockProfile,
    CpuFeatures, DeadCodeElimination, DominatorTree, EdgeProfile, FunctionProfile, FunctionSummary,
    LtoConfig, LtoEngine, LtoMode, LtoReport, ModuleSummary, OptLevel, OptimizationPassKind,
    OptimizationPipeline, OptimizationPipelineConfig, OptimizationReport, PassStats,
    PeepholeOptimizer, PgoInstrumentationPass, PgoOptimizationPass, ProfileData, SwitchCase,
    SwitchLowering, SwitchStrategy, VectorCostModel, VectorElementType, VectorType,
};
pub use package::{
    ADESH_LOCK_FILE, ADESH_MANIFEST_FILE, DependencyResolver, DependencySpec, DetailedDependency,
    IncrementalCache, LockFile, LockedPackage, ModuleFingerprint, PackageManifest, PackageMetadata,
};
pub use pgo_tools::ProfileMerger;
pub use query::{QueryEngine, QueryKey, QueryKind, QueryResult, QueryStats};
pub use register_alloc::{LinearScanAllocator, RegisterFile};
pub use safety::{ControlFlowIntegrityPass, StackCanaryPass};
pub use stack_maps::{FunctionStackMap, LiveLocationKind, LiveLocationRecord, SafepointRecord};
pub use stdlib_builder::StdlibAdobBuilder;
pub use target_spec::{
    CodeModel, Endianness, InstructionCostModel, ObjectFormatKind, RelocationModel, TargetAbi,
    TargetDescription, TargetSpec,
};
pub use targets::{
    aarch64::AArch64Backend, create_backend, riscv::RiscVBackend, x86_64::X86_64Backend,
};
pub use unwind_info::{DwarfCallFrameInfo, FunctionUnwindDescriptor, Win64UnwindInfo};

#[cfg(test)]
mod tests {
    use super::*;
    use adesh_object::TargetDescriptor;

    #[test]
    fn test_x86_64_backend_codegen() {
        let target = TargetDescriptor::from_triple("x86_64-pc-windows-msvc").expect("valid triple");
        let mut backend = X86_64Backend::new(target);

        let mut module = NativeModule::new("test_mod");
        let mut func = MachineFunction::new("add");
        func.is_exported = true;

        // r0 = 42; r1 = 10; r0 = r0 + r1; return
        let r0 = func.alloc_vreg();
        let r1 = func.alloc_vreg();

        let block = func.entry_block_mut();
        block.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(r0)),
            src: MachineOperand::Immediate(42),
        });
        block.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(r1)),
            src: MachineOperand::Immediate(10),
        });
        block.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(r0)),
            src: MachineOperand::Register(MachineRegister::Virtual(r1)),
        });
        block.push(MachineInstruction::Return);

        module.add_function(func);

        let lowered = backend.lower_module(&module).expect("lowering succeeds");
        let adob = backend
            .emit_object(&lowered)
            .expect("adob emission succeeds");

        assert_eq!(adob.sections.len(), 2);
        assert_eq!(adob.sections[0].name, ".text");
        assert_eq!(adob.sections[1].name, ".adesh.fde_info");
        assert_eq!(adob.symbols.len(), 1);
        assert_eq!(adob.symbols[0].name, "add");
        assert_eq!(adob.exports, vec!["add".to_string()]);
    }

    #[test]
    fn test_optimization_pipeline_strength_reduction_and_dce() {
        let mut func = MachineFunction::new("opt_test");
        let r0 = func.alloc_vreg();
        let r1 = func.alloc_vreg(); // unused dead reg

        let block = func.entry_block_mut();
        // r0 = load [rsp]; r0 = r0 * 8; r1 = 999; return
        block.push(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(r0)),
            src: MachineOperand::StackSlot(-8),
            size: 8,
        });
        block.push(MachineInstruction::Mul {
            dst: MachineOperand::Register(MachineRegister::Virtual(r0)),
            src: MachineOperand::Immediate(8), // should become shl r0, 3
        });
        block.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(r1)),
            src: MachineOperand::Immediate(999), // should be eliminated by DCE
        });
        // The product is the result: DCE removes what nothing reads.
        block.push(MachineInstruction::Move {
            dst: MachineOperand::phys(0),
            src: MachineOperand::Register(MachineRegister::Virtual(r0)),
        });
        block.push(MachineInstruction::Return);

        let mut pipeline = OptimizationPipeline::new(OptLevel::O2);
        let improvements = pipeline
            .optimize_function_pre_alloc(&mut func)
            .expect("opt succeeds");
        assert!(improvements > 0);

        // Check that mul was strength reduced to shl
        let has_shl = func.blocks[0]
            .instructions
            .iter()
            .any(|i| matches!(i, MachineInstruction::Shl { .. }));
        assert!(has_shl, "Mul by 8 should be strength-reduced to Shl by 3");
    }

    #[test]
    fn test_stack_canary_instrumentation() {
        let mut func = MachineFunction::new("secure_func");
        let block = func.entry_block_mut();
        block.push(MachineInstruction::Return);

        let canary_pass = StackCanaryPass::new();
        canary_pass.instrument_function(&mut func);

        // Verify that entry block now contains canary setup and epilogue contains canary check
        assert!(
            func.blocks[0]
                .instructions
                .iter()
                .any(|i| matches!(i, MachineInstruction::BranchCc { .. }))
        );
    }
}
