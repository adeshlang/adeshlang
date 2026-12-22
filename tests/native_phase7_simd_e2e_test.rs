//! End-to-End Native Backend SIMD / Vectorization Tests (Phase 7).
//!
//! Verifies:
//! 1. Target-independent VectorType (<4 x f32>, <4 x i32>, <2 x f64>) and VectorCostModel.
//! 2. Vector Machine IR instructions (VectorAdd, VectorSub, VectorMul, VectorLoad, VectorStore, VectorShuffle, VectorReduceAdd).
//! 3. AutoVectorizePass: conservative loop widening and reduction transforms.
//! 4. Real native compilation, linking, and execution with SSE2 on Windows x64.

#![allow(dead_code, unused_imports)]

use adesh_codegen::CodegenBackend;
use adesh_codegen::machine_ir::{
    ConditionCode, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
    NativeModule, PhysicalRegister, RegisterClass, VirtualRegister,
};
use adesh_codegen::opt::{
    AutoVectorizePass, CpuFeatures, OptLevel, OptimizationPipeline, VectorCostModel,
    VectorElementType, VectorType,
};
use adesh_codegen::targets::x86_64::X86_64Backend;
use adesh_object::TargetDescriptor;
use adesh_object::validator::AdobValidator;
use adesh_object::writer::AdobWriter;
use std::process::Command;
use tempfile::tempdir;

fn emit_link_and_run(native_mod: &NativeModule, opt_level: OptLevel, test_name: &str) -> i32 {
    let target = TargetDescriptor::from_triple("x86_64-pc-windows-msvc").expect("valid triple");
    let mut backend = X86_64Backend::new(target).with_opt_level(opt_level);

    let obj = backend.emit_object(native_mod).expect("ADOB emission");
    AdobValidator::validate(&obj).expect("emitted ADOB must validate");

    let bytes = AdobWriter::write(&obj).expect("ADOB encoding");
    let dir = tempdir().expect("tempdir");
    let adob_path = dir.path().join(format!("{}.adob", test_name));
    std::fs::write(&adob_path, bytes).expect("write ADOB file");

    let exe_path = dir.path().join(format!("{}.exe", test_name));
    adesh_linker::link(&[&adob_path], &exe_path, Some("x86_64-pc-windows-msvc"))
        .expect("native link");
    assert!(exe_path.exists(), "linked executable must exist");

    let out = Command::new(&exe_path)
        .output()
        .expect("execute native binary");
    out.status.code().expect("exit code")
}

#[test]
fn test_vector_type_system_and_cost_model() {
    let v4f32 = VectorType::v4f32();
    assert_eq!(v4f32.lanes, 4);
    assert_eq!(v4f32.element_type, VectorElementType::F32);
    assert_eq!(v4f32.total_bits(), 128);
    assert_eq!(v4f32.total_bytes(), 16);
    assert_eq!(v4f32.alignment(), 16);
    assert!(v4f32.is_floating_point());
    assert!(!v4f32.is_integer());

    let v8i32 = VectorType::v8i32();
    assert_eq!(v8i32.lanes, 8);
    assert_eq!(v8i32.total_bits(), 256);
    assert_eq!(v8i32.alignment(), 32);
    assert!(v8i32.is_integer());

    let features_sse2 = CpuFeatures::x86_64_baseline();
    let cost_model_sse2 = VectorCostModel::new(features_sse2);
    assert!(cost_model_sse2.estimated_speedup(v4f32) > 1.0);

    let features_modern = CpuFeatures::x86_64_modern();
    let cost_model_avx = VectorCostModel::new(features_modern);
    assert!(cost_model_avx.estimated_speedup(v8i32) > 1.0);
}

#[test]
fn test_auto_vectorize_prototype_fails_closed() {
    let mut func = MachineFunction::new("vector_loop");
    let _loop_block_id = func.create_block("loop_body");

    // Block 0: entry jumps to loop_body
    func.blocks[0].push(MachineInstruction::Branch {
        target: "loop_body".to_string(),
    });

    // Block 1 (loop_body): natural loop with back-edge
    let v_iv = func.alloc_vreg();
    let v_a = func.alloc_fp_vreg();
    let v_b = func.alloc_fp_vreg();

    let loop_block = &mut func.blocks[1];
    loop_block.push(MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(v_iv)),
        src: MachineOperand::Immediate(1),
    });
    loop_block.push(MachineInstruction::FAdd {
        dst: MachineOperand::Register(MachineRegister::Virtual(v_a)),
        src: MachineOperand::Register(MachineRegister::Virtual(v_b)),
        size: 4,
    });
    loop_block.push(MachineInstruction::Compare {
        lhs: MachineOperand::Register(MachineRegister::Virtual(v_iv)),
        rhs: MachineOperand::Immediate(100),
    });
    loop_block.push(MachineInstruction::BranchCc {
        cc: ConditionCode::LessThan,
        target: "loop_body".to_string(),
    });
    loop_block.push(MachineInstruction::Return);

    func.rebuild_cfg();

    let features = CpuFeatures::x86_64_baseline();
    let mut vec_pass = AutoVectorizePass::new(features);
    let changed = adesh_codegen::opt::pass::MachinePass::run_on_function(&mut vec_pass, &mut func)
        .expect("vectorize run");
    assert!(
        !changed,
        "the prototype must not rewrite scalar operations without proving lane legality"
    );

    let has_vec_add = func.blocks[1]
        .instructions
        .iter()
        .any(|i| matches!(i, MachineInstruction::VectorAdd { .. }));
    assert!(
        !has_vec_add,
        "scalar arithmetic must remain scalar until vector legality and packing are implemented"
    );
}

#[test]
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn test_simd_vector_arithmetic_and_reduction_e2e() {
    let mut module = NativeModule::new("test_simd");
    let mut main_func = MachineFunction::new("main");
    main_func.is_exported = true;

    // Allocate 128-bit vector registers
    let v0 = main_func.alloc_fp_vreg();
    let v1 = main_func.alloc_fp_vreg();
    let res = main_func.alloc_vreg();

    let block = main_func.entry_block_mut();
    // v0 = broadcast 10.0, v1 = broadcast 2.0
    block.push(MachineInstruction::FCvtIntToFloat {
        dst: MachineOperand::Register(MachineRegister::Virtual(v0)),
        src: MachineOperand::Immediate(10),
        is_f64: false,
        is_signed: true,
    });
    block.push(MachineInstruction::VectorBroadcast {
        dst: MachineOperand::Register(MachineRegister::Virtual(v0)),
        src: MachineOperand::Register(MachineRegister::Virtual(v0)),
        vec_type: VectorType::v4f32(),
    });

    block.push(MachineInstruction::FCvtIntToFloat {
        dst: MachineOperand::Register(MachineRegister::Virtual(v1)),
        src: MachineOperand::Immediate(2),
        is_f64: false,
        is_signed: true,
    });
    block.push(MachineInstruction::VectorBroadcast {
        dst: MachineOperand::Register(MachineRegister::Virtual(v1)),
        src: MachineOperand::Register(MachineRegister::Virtual(v1)),
        vec_type: VectorType::v4f32(),
    });

    // v0 = v0 + v1 -> [12.0, 12.0, 12.0, 12.0]
    block.push(MachineInstruction::VectorAdd {
        dst: MachineOperand::Register(MachineRegister::Virtual(v0)),
        src: MachineOperand::Register(MachineRegister::Virtual(v1)),
        vec_type: VectorType::v4f32(),
    });

    // v0 = reduce_add(v0) -> 12 + 12 + 12 + 12 = 48.0
    block.push(MachineInstruction::VectorReduceAdd {
        dst: MachineOperand::Register(MachineRegister::Virtual(v0)),
        src: MachineOperand::Register(MachineRegister::Virtual(v0)),
        vec_type: VectorType::v4f32(),
    });

    // res = cvttss2si(v0) -> 48
    block.push(MachineInstruction::FCvtFloatToInt {
        dst: MachineOperand::Register(MachineRegister::Virtual(res)),
        src: MachineOperand::Register(MachineRegister::Virtual(v0)),
        is_f64: false,
        is_signed: true,
    });

    // RAX = res
    block.push(MachineInstruction::Move {
        dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
        src: MachineOperand::Register(MachineRegister::Virtual(res)),
    });
    block.push(MachineInstruction::Return);

    module.add_function(main_func);

    let code = emit_link_and_run(&module, OptLevel::O2, "test_simd_exec");
    assert_eq!(
        code, 48,
        "SIMD vector arithmetic & reduction should return 48"
    );
}

#[test]
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn test_auto_vectorize_emits_real_sse2_addps_machine_code() {
    let mut func = MachineFunction::new("vec_bytes_check");
    func.is_exported = true;
    let v_i = func.alloc_vreg();
    let v_n = func.alloc_vreg();
    let v_a = func.alloc_fp_vreg();
    let v_b = func.alloc_fp_vreg();

    let entry = 0u32;
    func.blocks[entry as usize].push(MachineInstruction::Branch {
        target: "loop".to_string(),
    });

    let loop_id = func.create_block("loop");
    let loop_blk = &mut func.blocks[loop_id as usize];
    loop_blk.push(MachineInstruction::FAdd {
        dst: MachineOperand::Register(MachineRegister::Virtual(v_a)),
        src: MachineOperand::Register(MachineRegister::Virtual(v_b)),
        size: 4,
    });
    loop_blk.push(MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(v_i)),
        src: MachineOperand::Immediate(1),
    });
    loop_blk.push(MachineInstruction::Compare {
        lhs: MachineOperand::Register(MachineRegister::Virtual(v_i)),
        rhs: MachineOperand::Register(MachineRegister::Virtual(v_n)),
    });
    loop_blk.push(MachineInstruction::BranchCc {
        cc: ConditionCode::LessThan,
        target: "loop".to_string(),
    });
    loop_blk.push(MachineInstruction::Branch {
        target: "exit".to_string(),
    });

    let exit_id = func.create_block("exit");
    func.blocks[exit_id as usize].push(MachineInstruction::Return);
    func.rebuild_cfg();

    let mut pass = AutoVectorizePass::new(CpuFeatures::x86_64_baseline());
    let changed = adesh_codegen::opt::pass::MachinePass::run_on_function(&mut pass, &mut func)
        .expect("auto vectorize canonical loop");
    assert!(changed, "canonical v4f32 loop must be vectorized");
    assert_eq!(pass.stats().loops_transformed, 1);
    assert_eq!(pass.stats().scalar_remainder_count, 1);

    let target = TargetDescriptor::from_triple("x86_64-pc-windows-msvc").expect("valid triple");
    let mut backend = X86_64Backend::new(target).with_opt_level(OptLevel::O2);
    let mut module = NativeModule::new("sse2_bytes_mod");
    module.add_function(func);
    let lowered = backend
        .lower_module(&module)
        .expect("lower vectorized module");
    let bytes = backend
        .generate_function(&lowered.functions[0])
        .expect("encode vectorized function");

    // Verify actual SSE2 packed ADDPS opcode (`0x0F 0x58`) is present in emitted bytes.
    let has_addps = bytes.windows(2).any(|w| w == [0x0F, 0x58]);
    assert!(
        has_addps,
        "emitted x86_64 machine code must contain SSE2 packed ADDPS (0F 58), got {} bytes",
        bytes.len()
    );
}

#[test]
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn test_avx2_v8i32_emits_real_vex_vpaddd_machine_code() {
    let mut func = MachineFunction::new("avx2_bytes_check");
    func.is_exported = true;
    let v_i = func.alloc_vreg();
    let v_n = func.alloc_vreg();
    let v_a = func.alloc_fp_vreg();
    let v_b = func.alloc_fp_vreg();

    func.blocks[0].push(MachineInstruction::Branch {
        target: "loop".to_string(),
    });
    let loop_id = func.create_block("loop");
    let loop_blk = &mut func.blocks[loop_id as usize];
    loop_blk.push(MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(v_a)),
        src: MachineOperand::Register(MachineRegister::Virtual(v_b)),
    });
    loop_blk.push(MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(v_i)),
        src: MachineOperand::Immediate(1),
    });
    loop_blk.push(MachineInstruction::Compare {
        lhs: MachineOperand::Register(MachineRegister::Virtual(v_i)),
        rhs: MachineOperand::Register(MachineRegister::Virtual(v_n)),
    });
    loop_blk.push(MachineInstruction::BranchCc {
        cc: ConditionCode::LessThan,
        target: "loop".to_string(),
    });
    loop_blk.push(MachineInstruction::Branch {
        target: "exit".to_string(),
    });
    let exit_id = func.create_block("exit");
    func.blocks[exit_id as usize].push(MachineInstruction::Return);
    func.rebuild_cfg();

    let mut pass = AutoVectorizePass::new(CpuFeatures::x86_64_modern());
    assert!(
        adesh_codegen::opt::pass::MachinePass::run_on_function(&mut pass, &mut func)
            .expect("auto vectorize canonical v8i32 loop")
    );
    assert_eq!(pass.stats().loops_transformed, 1);
    assert_eq!(pass.stats().vector_instructions_emitted, 1);
    assert_eq!(pass.stats().selected_vector_types, vec!["I32x8"]);

    let target = TargetDescriptor::from_triple("x86_64-pc-windows-msvc").expect("valid triple");
    let mut backend = X86_64Backend::new(target).with_opt_level(OptLevel::O2);
    let mut module = NativeModule::new("avx2_bytes_mod");
    module.add_function(func);
    let lowered = backend.lower_module(&module).expect("lower AVX2 module");
    let bytes = backend
        .generate_function(&lowered.functions[0])
        .expect("encode AVX2 function");

    // Verify 3-byte VEX 256-bit VPADDD (`C4 [..] [..] FE`) is present in emitted bytes.
    let has_vpaddd = bytes
        .windows(4)
        .any(|w| w[0] == 0xC4 && (w[2] & 0x07) == 0x05 && w[3] == 0xFE);
    assert!(
        has_vpaddd,
        "emitted x86_64 machine code must contain 256-bit AVX2 VPADDD (C4 .. .. FE), got {} bytes",
        bytes.len()
    );
}

#[test]
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn test_avx2_v8i32_array_loop_and_mul_emit_vex_machine_code() {
    let mut func = MachineFunction::new("avx2_array_mul_check");
    func.is_exported = true;
    let v_i = func.alloc_vreg();
    let v_n = func.alloc_vreg();
    let v_src = func.alloc_vreg();
    let v_dst = func.alloc_vreg();
    let v_val = func.alloc_fp_vreg();
    let v_k = func.alloc_fp_vreg();

    func.blocks[0].push(MachineInstruction::Branch {
        target: "loop".to_string(),
    });
    let loop_id = func.create_block("loop");
    let blk = &mut func.blocks[loop_id as usize];
    blk.push(MachineInstruction::Load {
        dst: MachineOperand::Register(MachineRegister::Virtual(v_val)),
        src: MachineOperand::Memory {
            base: MachineRegister::Virtual(v_src),
            offset: 0,
            index: None,
        },
        size: 4,
    });
    blk.push(MachineInstruction::Mul {
        dst: MachineOperand::Register(MachineRegister::Virtual(v_val)),
        src: MachineOperand::Register(MachineRegister::Virtual(v_k)),
    });
    blk.push(MachineInstruction::Store {
        dst: MachineOperand::Memory {
            base: MachineRegister::Virtual(v_dst),
            offset: 0,
            index: None,
        },
        src: MachineOperand::Register(MachineRegister::Virtual(v_val)),
        size: 4,
    });
    blk.push(MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(v_src)),
        src: MachineOperand::Immediate(4),
    });
    blk.push(MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(v_dst)),
        src: MachineOperand::Immediate(4),
    });
    blk.push(MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(v_i)),
        src: MachineOperand::Immediate(1),
    });
    blk.push(MachineInstruction::Compare {
        lhs: MachineOperand::Register(MachineRegister::Virtual(v_i)),
        rhs: MachineOperand::Register(MachineRegister::Virtual(v_n)),
    });
    blk.push(MachineInstruction::BranchCc {
        cc: ConditionCode::LessThan,
        target: "loop".to_string(),
    });
    blk.push(MachineInstruction::Branch {
        target: "exit".to_string(),
    });
    let exit_id = func.create_block("exit");
    func.blocks[exit_id as usize].push(MachineInstruction::Return);
    func.rebuild_cfg();

    let mut pass = AutoVectorizePass::new(CpuFeatures::x86_64_modern());
    assert!(
        adesh_codegen::opt::pass::MachinePass::run_on_function(&mut pass, &mut func)
            .expect("auto vectorize canonical v8i32 array mul loop")
    );
    assert_eq!(pass.stats().loops_transformed, 1);
    assert_eq!(pass.stats().vector_instructions_emitted, 3);
    assert_eq!(pass.stats().selected_vector_types, vec!["I32x8"]);

    let target = TargetDescriptor::from_triple("x86_64-pc-windows-msvc").expect("valid triple");
    let mut backend = X86_64Backend::new(target).with_opt_level(OptLevel::O2);
    let mut module = NativeModule::new("avx2_array_mul_mod");
    module.add_function(func);
    let lowered = backend
        .lower_module(&module)
        .expect("lower AVX2 array mul module");
    let bytes = backend
        .generate_function(&lowered.functions[0])
        .expect("encode AVX2 array mul function");

    // Verify 3-byte VEX 256-bit VMOVDQU load (0x6F), VPMULLD (0x40), VMOVDQU store (0x7F).
    let has_vmovdqu_load = bytes
        .windows(4)
        .any(|w| w[0] == 0xC4 && (w[2] & 0x07) == 0x06 && w[3] == 0x6F);
    let has_vpmulld = bytes
        .windows(4)
        .any(|w| w[0] == 0xC4 && (w[1] & 0x1F) == 0x02 && (w[2] & 0x07) == 0x05 && w[3] == 0x40);
    let has_vmovdqu_store = bytes
        .windows(4)
        .any(|w| w[0] == 0xC4 && (w[2] & 0x07) == 0x06 && w[3] == 0x7F);
    assert!(
        has_vmovdqu_load && has_vpmulld && has_vmovdqu_store,
        "expected AVX2 VMOVDQU load ({has_vmovdqu_load}), VPMULLD ({has_vpmulld}), and VMOVDQU store ({has_vmovdqu_store}) in {} bytes",
        bytes.len()
    );
}

#[test]
#[cfg(all(target_os = "windows", target_arch = "x86_64"))]
fn test_masked_diamond_select_emits_branchless_sse2_bytes() {
    let mut func = MachineFunction::new("masked_select_bytes");
    func.is_exported = true;
    let v_a = func.alloc_fp_vreg();
    let v_b = func.alloc_fp_vreg();
    let v_dst = func.alloc_fp_vreg();
    let vec_ty = VectorType::v4i32();
    func.set_vreg_vector_type(v_a, vec_ty);
    func.set_vreg_vector_type(v_b, vec_ty);
    func.set_vreg_vector_type(v_dst, vec_ty);

    let then_op = MachineInstruction::Add {
        dst: MachineOperand::Register(MachineRegister::Virtual(v_dst)),
        src: MachineOperand::Register(MachineRegister::Virtual(v_b)),
    };
    let else_op = MachineInstruction::Sub {
        dst: MachineOperand::Register(MachineRegister::Virtual(v_dst)),
        src: MachineOperand::Register(MachineRegister::Virtual(v_b)),
    };
    adesh_codegen::opt::vectorization::emit_masked_diamond_select(
        &mut func,
        0,
        v_a,
        v_b,
        ConditionCode::GreaterThan,
        v_dst,
        &then_op,
        Some(&else_op),
        vec_ty,
    );
    func.blocks[0].push(MachineInstruction::Return);
    func.rebuild_cfg();

    let target = TargetDescriptor::from_triple("x86_64-pc-windows-msvc").expect("valid triple");
    let mut backend = X86_64Backend::new(target).with_opt_level(OptLevel::O2);
    let mut module = NativeModule::new("masked_select_mod");
    module.add_function(func);
    let lowered = backend
        .lower_module(&module)
        .expect("lower masked select module");
    let bytes = backend
        .generate_function(&lowered.functions[0])
        .expect("encode masked select function");

    // Verify branchless SSE2 sequence: PCMPGTD (66 [REX] 0F 66), PAND (66 [REX] 0F DB),
    // PANDN (66 [REX] 0F DF), and POR (66 [REX] 0F EB).
    let has_sse2_66_0f = |op: u8| {
        bytes.windows(3).any(|w| w == [0x66, 0x0F, op])
            || bytes.windows(4).any(|w| {
                w[0] == 0x66 && (0x40..=0x4F).contains(&w[1]) && w[2] == 0x0F && w[3] == op
            })
    };
    let has_pcmpgtd = has_sse2_66_0f(0x66);
    let has_pand = has_sse2_66_0f(0xDB);
    let has_pandn = has_sse2_66_0f(0xDF);
    let has_por = has_sse2_66_0f(0xEB);
    assert!(
        has_pcmpgtd && has_pand && has_pandn && has_por,
        "expected PCMPGTD ({has_pcmpgtd}), PAND ({has_pand}), PANDN ({has_pandn}), POR ({has_por}) in {} bytes: {:02X?}",
        bytes.len(),
        bytes
    );
}
