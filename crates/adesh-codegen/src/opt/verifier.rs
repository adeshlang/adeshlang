//! Machine IR Semantic and Structural Verifier (Phase 19.2.5).
//!
//! Validates CFG integrity, block terminators, operand well-formedness,
//! load/store widths, parallel move invariants, register class preservation,
//! and ABI invariants before and after optimization/allocation passes.

use crate::error::CodegenError;
use crate::fast_hash::HashSet;
use crate::machine_ir::{
    MachineBlock, MachineFunction, MachineInstruction, MachineOperand, MachineRegister,
    MoveLocation, RegisterClass,
};
use crate::opt::VectorType;

#[derive(Debug, Clone)]
pub struct MachineIRVerifier;

impl MachineIRVerifier {
    /// Verify all structural and semantic invariants of a MachineFunction.
    pub fn verify(func: &MachineFunction) -> Result<(), CodegenError> {
        Self::verify_blocks(func, MachineBlock::side_exit, false)
    }

    /// Verify a function for AArch64 or RISC-V, whose physical registers 0..32
    /// are general-purpose and 32..64 hold floats.
    pub fn verify_with_32_gprs(func: &MachineFunction) -> Result<(), CodegenError> {
        Self::verify_blocks(func, MachineBlock::side_exit, true)
    }

    /// Verify a function whose registers are allocated.
    pub fn verify_allocated(func: &MachineFunction) -> Result<(), CodegenError> {
        Self::verify_blocks(func, MachineBlock::allocated_side_exit, false)
    }

    fn verify_blocks(
        func: &MachineFunction,
        side_exit: fn(&MachineBlock) -> Option<usize>,
        gprs_32: bool,
    ) -> Result<(), CodegenError> {
        // 0. Verify vreg metadata tables
        for (&vreg, &width) in &func.vreg_widths {
            if vreg.0 >= func.vreg_count {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "vreg_widths contains out-of-range v{} (vreg_count={}) in '{}'",
                        vreg.0, func.vreg_count, func.name
                    ),
                ));
            }
            if !matches!(width, 1 | 2 | 4 | 8 | 16 | 32 | 64) {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "Invalid vreg width {} for v{} in '{}'",
                        width, vreg.0, func.name
                    ),
                ));
            }
        }
        for &vreg in func.vreg_classes.keys() {
            if vreg.0 >= func.vreg_count {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "vreg_classes contains out-of-range v{} (vreg_count={}) in '{}'",
                        vreg.0, func.vreg_count, func.name
                    ),
                ));
            }
        }
        for (&vreg, vec_type) in &func.vreg_vector_types {
            if vreg.0 >= func.vreg_count {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "vreg_vector_types contains out-of-range v{} in '{}'",
                        vreg.0, func.name
                    ),
                ));
            }
            if func.vreg_class(vreg) != RegisterClass::Float {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "Vector v{} is not in the Float register class in '{}'",
                        vreg.0, func.name
                    ),
                ));
            }
            Self::verify_vector_type(vec_type, func)?;
            let expected_width = u8::try_from(vec_type.total_bytes()).map_err(|_| {
                CodegenError::new(
                    "verifier",
                    format!(
                        "Vector width does not fit metadata for v{} in '{}'",
                        vreg.0, func.name
                    ),
                )
            })?;
            if func.vreg_width(vreg, expected_width) != expected_width {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "Vector metadata width mismatch for v{} in '{}'",
                        vreg.0, func.name
                    ),
                ));
            }
        }

        if func.blocks.is_empty() {
            return Ok(());
        }

        let mut block_ids = HashSet::default();
        let mut block_labels = HashSet::default();

        // 1. Verify block IDs and labels uniqueness
        for block in &func.blocks {
            if !block_ids.insert(block.id) {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "Duplicate block id {} in function '{}'",
                        block.id, func.name
                    ),
                ));
            }
            if !block_labels.insert(block.label.clone()) {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "Duplicate block label '{}' in function '{}'",
                        block.label, func.name
                    ),
                ));
            }
        }

        // 1b. Verify exception-handling landing pad metadata
        for block in &func.blocks {
            if let Some(ref lpad) = block.eh_landing_pad {
                if !block_labels.contains(lpad) {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "Block '{}' references nonexistent eh_landing_pad '{}' in function '{}'",
                            block.label, lpad, func.name
                        ),
                    ));
                }
                if !func.eh_landing_pads.contains_key(lpad) {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "Block '{}' references eh_landing_pad '{}' missing from eh_landing_pads in function '{}'",
                            block.label, lpad, func.name
                        ),
                    ));
                }
            }
        }
        for lpad_label in func.eh_landing_pads.keys() {
            if !block_labels.contains(lpad_label) {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "eh_landing_pads references nonexistent block '{}' in function '{}'",
                        lpad_label, func.name
                    ),
                ));
            }
        }

        // 2. Verify instructions in each block
        for block in &func.blocks {
            if let Some(idx) = side_exit(block) {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "Instruction {} follows a point where control leaves block '{}' of function '{}'",
                        idx, block.label, func.name
                    ),
                ));
            }
            let mut saw_terminator = false;
            for (idx, inst) in block.instructions.iter().enumerate() {
                if saw_terminator {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "Dead instruction after terminator at index {} in block '{}' of function '{}'",
                            idx, block.label, func.name
                        ),
                    ));
                }

                Self::verify_instruction(inst, func, &block_labels, gprs_32)?;

                if matches!(
                    inst,
                    MachineInstruction::Return | MachineInstruction::Branch { .. }
                ) {
                    saw_terminator = true;
                }
            }
        }

        // 3. Verify CFG predecessor/successor edge consistency (both directions)
        for block in &func.blocks {
            for &succ_id in &block.successors {
                let succ_block = func.blocks.iter().find(|b| b.id == succ_id);
                if let Some(sb) = succ_block {
                    if !sb.predecessors.contains(&block.id) {
                        return Err(CodegenError::new(
                            "verifier",
                            format!(
                                "CFG inconsistency: block {} has successor {}, but {} lacks predecessor in '{}'",
                                block.id, succ_id, succ_id, func.name
                            ),
                        ));
                    }
                } else {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "CFG edge to nonexistent successor id {} in '{}'",
                            succ_id, func.name
                        ),
                    ));
                }
            }
            for &pred_id in &block.predecessors {
                let pred_block = func.blocks.iter().find(|b| b.id == pred_id);
                if let Some(pb) = pred_block {
                    if !pb.successors.contains(&block.id) {
                        return Err(CodegenError::new(
                            "verifier",
                            format!(
                                "CFG inconsistency: block {} has predecessor {}, but {} lacks successor in '{}'",
                                block.id, pred_id, pred_id, func.name
                            ),
                        ));
                    }
                } else {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "CFG edge from nonexistent predecessor id {} in '{}'",
                            pred_id, func.name
                        ),
                    ));
                }
            }
        }

        Ok(())
    }

    fn verify_instruction(
        inst: &MachineInstruction,
        func: &MachineFunction,
        labels: &HashSet<String>,
        gprs_32: bool,
    ) -> Result<(), CodegenError> {
        match inst {
            MachineInstruction::Nop | MachineInstruction::Return | MachineInstruction::Barrier => {}
            MachineInstruction::Branch { target } | MachineInstruction::BranchCc { target, .. } => {
                if !labels.contains(target) {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "Branch target label '{}' not found in function '{}'",
                            target, func.name
                        ),
                    ));
                }
            }
            MachineInstruction::ParallelMove { moves } => {
                for mv in moves {
                    if !matches!(mv.size, 1 | 2 | 4 | 8 | 16) {
                        return Err(CodegenError::new(
                            "verifier",
                            format!("Invalid ParallelMove size {} in '{}'", mv.size, func.name),
                        ));
                    }
                    if matches!(
                        mv.dst,
                        MoveLocation::Immediate(_) | MoveLocation::FloatImmediate(_)
                    ) {
                        return Err(CodegenError::new(
                            "verifier",
                            format!(
                                "ParallelMove destination cannot be an immediate in '{}'",
                                func.name
                            ),
                        ));
                    }
                    Self::verify_move_location(&mv.dst, func)?;
                    Self::verify_move_location(&mv.src, func)?;
                }
            }
            MachineInstruction::Move { dst, src }
            | MachineInstruction::CMov { dst, src, .. }
            | MachineInstruction::UMulHigh { dst, src } => {
                Self::verify_writable_dst(dst, func)?;
                Self::verify_operand(src, func)?;
            }
            MachineInstruction::Load { dst, src, size } => {
                if !matches!(*size, 1 | 2 | 4 | 8 | 16) {
                    return Err(CodegenError::new(
                        "verifier",
                        format!("Invalid Load width {} in '{}'", size, func.name),
                    ));
                }
                Self::verify_writable_dst(dst, func)?;
                Self::verify_operand(src, func)?;
            }
            MachineInstruction::Store { dst, src, size } => {
                if !matches!(*size, 1 | 2 | 4 | 8 | 16) {
                    return Err(CodegenError::new(
                        "verifier",
                        format!("Invalid Store width {} in '{}'", size, func.name),
                    ));
                }
                Self::verify_writable_dst(dst, func)?;
                Self::verify_operand(src, func)?;
            }
            MachineInstruction::Add { dst, src }
            | MachineInstruction::AddWithCarry { dst, src }
            | MachineInstruction::Sub { dst, src }
            | MachineInstruction::SubWithBorrow { dst, src }
            | MachineInstruction::Mul { dst, src }
            | MachineInstruction::Div { dst, src }
            | MachineInstruction::UDiv { dst, src }
            | MachineInstruction::Mod { dst, src }
            | MachineInstruction::UMod { dst, src }
            | MachineInstruction::And { dst, src }
            | MachineInstruction::Or { dst, src }
            | MachineInstruction::Xor { dst, src }
            | MachineInstruction::Shl { dst, src }
            | MachineInstruction::Shr { dst, src }
            | MachineInstruction::Sar { dst, src } => {
                Self::verify_writable_dst(dst, func)?;
                Self::verify_operand(src, func)?;
            }
            MachineInstruction::Neg { dst }
            | MachineInstruction::Not { dst }
            | MachineInstruction::SetCc { dst, .. }
            | MachineInstruction::Pop { dst }
            | MachineInstruction::TlsAddress { dst, .. } => {
                Self::verify_writable_dst(dst, func)?;
            }
            MachineInstruction::Push { src } => {
                Self::verify_operand(src, func)?;
            }
            MachineInstruction::Call { target, num_args } => {
                if matches!(
                    target,
                    MachineOperand::Immediate(_) | MachineOperand::FloatImmediate(_)
                ) {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "Call target cannot be an immediate {:?} in '{}'",
                            target, func.name
                        ),
                    ));
                }
                if *num_args > 256 {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "Invalid Call ABI argument count {} (>256) in '{}'",
                            num_args, func.name
                        ),
                    ));
                }
                Self::verify_operand(target, func)?;
            }
            MachineInstruction::Compare { lhs, rhs }
            | MachineInstruction::CompareWithBorrow { lhs, rhs }
            | MachineInstruction::Test { lhs, rhs } => {
                Self::verify_operand(lhs, func)?;
                Self::verify_operand(rhs, func)?;
            }
            MachineInstruction::FAdd { dst, src, size }
            | MachineInstruction::FSub { dst, src, size }
            | MachineInstruction::FMul { dst, src, size }
            | MachineInstruction::FDiv { dst, src, size } => {
                if *size != 4 && *size != 8 {
                    return Err(CodegenError::new(
                        "verifier",
                        format!("Invalid FP instruction size {} in '{}'", size, func.name),
                    ));
                }
                Self::verify_writable_dst(dst, func)?;
                Self::verify_operand(src, func)?;
                Self::verify_vreg_class(gprs_32, dst, RegisterClass::Float, func, "FP op dst")?;
                Self::verify_vreg_class(gprs_32, src, RegisterClass::Float, func, "FP op src")?;
            }
            MachineInstruction::FNeg { dst, size } => {
                if *size != 4 && *size != 8 {
                    return Err(CodegenError::new(
                        "verifier",
                        format!("Invalid FNeg size {} in '{}'", size, func.name),
                    ));
                }
                Self::verify_writable_dst(dst, func)?;
                Self::verify_vreg_class(gprs_32, dst, RegisterClass::Float, func, "FNeg dst")?;
            }
            MachineInstruction::FCmp { lhs, rhs, size } => {
                if *size != 4 && *size != 8 {
                    return Err(CodegenError::new(
                        "verifier",
                        format!("Invalid FCmp size {} in '{}'", size, func.name),
                    ));
                }
                Self::verify_operand(lhs, func)?;
                Self::verify_operand(rhs, func)?;
                Self::verify_vreg_class(gprs_32, lhs, RegisterClass::Float, func, "FCmp lhs")?;
                Self::verify_vreg_class(gprs_32, rhs, RegisterClass::Float, func, "FCmp rhs")?;
            }
            MachineInstruction::FCvtIntToFloat { dst, src, .. } => {
                Self::verify_writable_dst(dst, func)?;
                Self::verify_operand(src, func)?;
                Self::verify_vreg_class(
                    gprs_32,
                    dst,
                    RegisterClass::Float,
                    func,
                    "FCvtIntToFloat dst",
                )?;
                Self::verify_vreg_class(
                    gprs_32,
                    src,
                    RegisterClass::Gpr,
                    func,
                    "FCvtIntToFloat src",
                )?;
            }
            MachineInstruction::FCvtFloatToInt { dst, src, .. } => {
                Self::verify_writable_dst(dst, func)?;
                Self::verify_operand(src, func)?;
                Self::verify_vreg_class(
                    gprs_32,
                    dst,
                    RegisterClass::Gpr,
                    func,
                    "FCvtFloatToInt dst",
                )?;
                Self::verify_vreg_class(
                    gprs_32,
                    src,
                    RegisterClass::Float,
                    func,
                    "FCvtFloatToInt src",
                )?;
            }
            MachineInstruction::FCvtFloatToFloat { dst, src, .. } => {
                Self::verify_writable_dst(dst, func)?;
                Self::verify_operand(src, func)?;
                Self::verify_vreg_class(
                    gprs_32,
                    dst,
                    RegisterClass::Float,
                    func,
                    "FCvtFloatToFloat dst",
                )?;
                Self::verify_vreg_class(
                    gprs_32,
                    src,
                    RegisterClass::Float,
                    func,
                    "FCvtFloatToFloat src",
                )?;
            }
            MachineInstruction::AtomicLoad { dst, src, size }
            | MachineInstruction::AtomicStore { dst, src, size }
            | MachineInstruction::AtomicFetchAdd { dst, src, size }
            | MachineInstruction::AtomicExchange { dst, src, size } => {
                if !matches!(*size, 1 | 2 | 4 | 8) {
                    return Err(CodegenError::new(
                        "verifier",
                        format!("Invalid Atomic width {} in '{}'", size, func.name),
                    ));
                }
                Self::verify_writable_dst(dst, func)?;
                Self::verify_operand(src, func)?;
            }
            MachineInstruction::AtomicCompareExchange {
                dst,
                expected,
                desired,
                size,
            } => {
                if !matches!(*size, 1 | 2 | 4 | 8) {
                    return Err(CodegenError::new(
                        "verifier",
                        format!("Invalid AtomicCAS width {} in '{}'", size, func.name),
                    ));
                }
                Self::verify_writable_dst(dst, func)?;
                Self::verify_operand(expected, func)?;
                Self::verify_operand(desired, func)?;
            }
            MachineInstruction::VectorAdd { dst, src, vec_type }
            | MachineInstruction::VectorSub { dst, src, vec_type }
            | MachineInstruction::VectorMul { dst, src, vec_type }
            | MachineInstruction::VectorDiv { dst, src, vec_type }
            | MachineInstruction::VectorAnd { dst, src, vec_type }
            | MachineInstruction::VectorOr { dst, src, vec_type }
            | MachineInstruction::VectorXor { dst, src, vec_type }
            | MachineInstruction::VectorShuffle {
                dst, src, vec_type, ..
            }
            | MachineInstruction::VectorMin { dst, src, vec_type }
            | MachineInstruction::VectorMax { dst, src, vec_type }
            | MachineInstruction::VectorCmp {
                dst, src, vec_type, ..
            }
            | MachineInstruction::VectorBlend {
                dst, src, vec_type, ..
            }
            | MachineInstruction::VectorShiftLeft {
                dst, src, vec_type, ..
            }
            | MachineInstruction::VectorShiftRight {
                dst, src, vec_type, ..
            } => {
                Self::verify_vector_type(vec_type, func)?;
                Self::verify_vector_value(gprs_32, dst, vec_type, func, "vector destination")?;
                Self::verify_vector_value(gprs_32, src, vec_type, func, "vector source")?;
            }
            MachineInstruction::VectorSelect {
                dst,
                src,
                mask,
                vec_type,
            } => {
                Self::verify_vector_type(vec_type, func)?;
                Self::verify_vector_value(gprs_32, dst, vec_type, func, "vector destination")?;
                Self::verify_vector_value(gprs_32, src, vec_type, func, "vector source")?;
                Self::verify_vector_value(gprs_32, mask, vec_type, func, "vector mask")?;
            }
            MachineInstruction::VectorLoad { dst, src, vec_type } => {
                Self::verify_vector_type(vec_type, func)?;
                Self::verify_vector_value(gprs_32, dst, vec_type, func, "vector load destination")?;
                Self::verify_operand(src, func)?;
                if !matches!(
                    src,
                    MachineOperand::Memory { .. } | MachineOperand::StackSlot(_)
                ) {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "VectorLoad source must be a memory operand in '{}'",
                            func.name
                        ),
                    ));
                }
            }
            MachineInstruction::VectorStore { dst, src, vec_type } => {
                Self::verify_vector_type(vec_type, func)?;
                Self::verify_operand(dst, func)?;
                Self::verify_vector_value(gprs_32, src, vec_type, func, "vector store source")?;
                if !matches!(
                    dst,
                    MachineOperand::Memory { .. } | MachineOperand::StackSlot(_)
                ) {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "VectorStore destination must be a memory operand in '{}'",
                            func.name
                        ),
                    ));
                }
            }
            MachineInstruction::VectorBroadcast { dst, src, vec_type } => {
                Self::verify_vector_type(vec_type, func)?;
                Self::verify_vector_value(
                    gprs_32,
                    dst,
                    vec_type,
                    func,
                    "vector broadcast destination",
                )?;
                Self::verify_operand(src, func)?;
            }
            MachineInstruction::VectorReduceAdd { dst, src, vec_type } => {
                Self::verify_vector_type(vec_type, func)?;
                Self::verify_operand(dst, func)?;
                Self::verify_vector_value(gprs_32, src, vec_type, func, "vector reduction source")?;
            }
            MachineInstruction::Custom { name, operands } => {
                if name.is_empty() {
                    return Err(CodegenError::new(
                        "verifier",
                        format!("Custom instruction with empty name in '{}'", func.name),
                    ));
                }
                for op in operands {
                    Self::verify_operand(op, func)?;
                }
            }
        }
        Ok(())
    }

    fn verify_writable_dst(
        dst: &MachineOperand,
        func: &MachineFunction,
    ) -> Result<(), CodegenError> {
        if matches!(
            dst,
            MachineOperand::Immediate(_) | MachineOperand::Symbol(_)
        ) {
            return Err(CodegenError::new(
                "verifier",
                format!(
                    "Destination operand {:?} cannot be an immediate or symbol in '{}'",
                    dst, func.name
                ),
            ));
        }
        Self::verify_operand(dst, func)
    }

    fn verify_vreg_class(
        gprs_32: bool,
        op: &MachineOperand,
        expected: RegisterClass,
        func: &MachineFunction,
        role: &str,
    ) -> Result<(), CodegenError> {
        if let MachineOperand::Register(MachineRegister::Virtual(v)) = op {
            let actual = func.vreg_class(*v);
            if actual != expected {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "Register class mismatch for {} (v{}): expected {:?}, found {:?} in '{}'",
                        role, v.0, expected, actual, func.name
                    ),
                ));
            }
        } else if let MachineOperand::Register(MachineRegister::Physical(p)) = op {
            let actual = if gprs_32 {
                if p.0 < 32 {
                    RegisterClass::Gpr
                } else {
                    RegisterClass::Float
                }
            } else if expected == RegisterClass::Float && (32..64).contains(&p.0) {
                // AArch64 (V0..=V31) and RISC-V (F0..=F31) encode FP/SIMD physical regs as 32..=63.
                RegisterClass::Float
            } else {
                p.class()
            };
            if actual != expected {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "Physical register class mismatch for {} (r{}): expected {:?}, found {:?} in '{}'",
                        role, p.0, expected, actual, func.name
                    ),
                ));
            }
        }
        Ok(())
    }

    fn verify_vector_type(
        vec_type: &VectorType,
        func: &MachineFunction,
    ) -> Result<(), CodegenError> {
        let bytes = vec_type.total_bytes();
        if vec_type.lanes == 0 || !matches!(bytes, 8 | 16 | 32 | 64) {
            return Err(CodegenError::new(
                "verifier",
                format!(
                    "Unsupported vector shape {:?} ({} bytes) in '{}'",
                    vec_type, bytes, func.name
                ),
            ));
        }
        Ok(())
    }

    fn verify_vector_value(
        gprs_32: bool,
        op: &MachineOperand,
        vec_type: &VectorType,
        func: &MachineFunction,
        role: &str,
    ) -> Result<(), CodegenError> {
        Self::verify_writable_dst(op, func)?;
        Self::verify_vreg_class(gprs_32, op, RegisterClass::Float, func, role)?;

        if let MachineOperand::Register(MachineRegister::Virtual(v)) = op {
            // Older lowering stages did not record vector width metadata.  If
            // metadata is present, however, it must agree with the operation.
            if let Some(width) = func.vreg_widths.get(v)
                && *width >= 16
                && usize::from(*width) != vec_type.total_bytes()
            {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "Vector width mismatch for {} v{}: metadata={} bytes, operation={} bytes in '{}'",
                        role,
                        v.0,
                        width,
                        vec_type.total_bytes(),
                        func.name
                    ),
                ));
            }
            if let Some(actual_type) = func.vreg_vector_type(*v)
                && actual_type != *vec_type
            {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "Vector type mismatch for {} v{}: metadata={:?}, operation={:?} in '{}'",
                        role, v.0, actual_type, vec_type, func.name
                    ),
                ));
            }
        }
        Ok(())
    }

    fn verify_move_location(
        loc: &MoveLocation,
        func: &MachineFunction,
    ) -> Result<(), CodegenError> {
        match loc {
            MoveLocation::VirtualRegister(v) => {
                if v.0 >= func.vreg_count {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "ParallelMove virtual register v{} exceeds vreg_count {} in '{}'",
                            v.0, func.vreg_count, func.name
                        ),
                    ));
                }
            }
            MoveLocation::Memory { base, index, .. } => {
                if let MachineRegister::Virtual(v) = base
                    && v.0 >= func.vreg_count
                {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "ParallelMove memory base v{} exceeds vreg_count in '{}'",
                            v.0, func.name
                        ),
                    ));
                }
                if let Some((MachineRegister::Virtual(v), scale)) = index {
                    if v.0 >= func.vreg_count {
                        return Err(CodegenError::new(
                            "verifier",
                            format!(
                                "ParallelMove memory index v{} exceeds vreg_count in '{}'",
                                v.0, func.name
                            ),
                        ));
                    }
                    if !matches!(scale, 1 | 2 | 4 | 8) {
                        return Err(CodegenError::new(
                            "verifier",
                            format!(
                                "Invalid scale {} in ParallelMove memory operand in '{}'",
                                scale, func.name
                            ),
                        ));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn verify_operand(op: &MachineOperand, func: &MachineFunction) -> Result<(), CodegenError> {
        match op {
            MachineOperand::Register(MachineRegister::Virtual(v)) => {
                if v.0 >= func.vreg_count {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "Virtual register id {} exceeds vreg_count {} in '{}'",
                            v.0, func.vreg_count, func.name
                        ),
                    ));
                }
            }
            MachineOperand::Memory { base, index, .. } => {
                if let MachineRegister::Virtual(v) = base
                    && v.0 >= func.vreg_count
                {
                    return Err(CodegenError::new(
                        "verifier",
                        format!(
                            "Memory base virtual register {} exceeds vreg_count in '{}'",
                            v.0, func.name
                        ),
                    ));
                }
                if let Some((reg, scale)) = index {
                    if let MachineRegister::Virtual(v) = reg
                        && v.0 >= func.vreg_count
                    {
                        return Err(CodegenError::new(
                            "verifier",
                            format!(
                                "Memory index virtual register {} exceeds vreg_count in '{}'",
                                v.0, func.name
                            ),
                        ));
                    }
                    if !matches!(scale, 1 | 2 | 4 | 8) {
                        return Err(CodegenError::new(
                            "verifier",
                            format!(
                                "Invalid scale factor {} in memory operand of '{}'",
                                scale, func.name
                            ),
                        ));
                    }
                }
            }
            MachineOperand::StackSlot(off)
                if off.checked_abs().is_none_or(|a| a > 64 * 1024 * 1024) =>
            {
                return Err(CodegenError::new(
                    "verifier",
                    format!(
                        "StackSlot offset {} out of valid range in '{}'",
                        off, func.name
                    ),
                ));
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::MoveOperation;

    #[test]
    fn rejects_invalid_load_width_and_immediate_dst() {
        let mut func = MachineFunction::new("bad_load");
        let r0 = func.alloc_vreg();
        func.entry_block_mut().push(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(r0)),
            src: MachineOperand::StackSlot(-8),
            size: 3,
        });
        assert!(MachineIRVerifier::verify(&func).is_err());

        let mut func2 = MachineFunction::new("bad_dst");
        func2.entry_block_mut().push(MachineInstruction::Move {
            dst: MachineOperand::Immediate(1),
            src: MachineOperand::Immediate(2),
        });
        assert!(MachineIRVerifier::verify(&func2).is_err());
    }

    #[test]
    fn knows_the_registers_of_aarch64_and_riscv() {
        let reg = |n| {
            MachineOperand::Register(MachineRegister::Physical(
                crate::machine_ir::PhysicalRegister(n),
            ))
        };
        let convert = |dst, src| {
            let mut func = MachineFunction::new("convert");
            func.entry_block_mut()
                .push(MachineInstruction::FCvtFloatToInt {
                    dst: reg(dst),
                    src: reg(src),
                    is_f64: true,
                    is_signed: true,
                });
            func.entry_block_mut().push(MachineInstruction::Return);
            MachineIRVerifier::verify_with_32_gprs(&func)
        };
        assert!(convert(19, 40).is_ok());
        assert!(convert(40, 40).is_err());
        assert!(convert(0, 19).is_err());
    }

    #[test]
    fn rejects_fp_gpr_register_class_mismatch() {
        let mut func = MachineFunction::new("bad_fp_class");
        let gpr = func.alloc_vreg();
        let fp = func.alloc_fp_vreg();
        func.entry_block_mut().push(MachineInstruction::FAdd {
            dst: MachineOperand::Register(MachineRegister::Virtual(gpr)),
            src: MachineOperand::Register(MachineRegister::Virtual(fp)),
            size: 8,
        });
        assert!(MachineIRVerifier::verify(&func).is_err());
    }

    #[test]
    fn rejects_bad_parallel_move_and_cfg_asymmetry() {
        let mut func = MachineFunction::new("bad_pmove");
        func.entry_block_mut()
            .push(MachineInstruction::ParallelMove {
                moves: vec![MoveOperation::new(
                    MoveLocation::Immediate(5),
                    MoveLocation::Immediate(6),
                    8,
                )],
            });
        assert!(MachineIRVerifier::verify(&func).is_err());

        let mut func2 = MachineFunction::new("bad_cfg");
        let b1 = func2.create_block("b1");
        func2.blocks[0].successors.push(b1);
        // Deliberately omit b1.predecessors.push(0)
        assert!(MachineIRVerifier::verify(&func2).is_err());
    }

    #[test]
    fn accepts_valid_fp_conversion_and_parallel_move() {
        let mut func = MachineFunction::new("valid_fn");
        let gpr = func.alloc_vreg();
        let fp = func.alloc_fp_vreg();
        func.entry_block_mut()
            .push(MachineInstruction::FCvtIntToFloat {
                dst: MachineOperand::Register(MachineRegister::Virtual(fp)),
                src: MachineOperand::Register(MachineRegister::Virtual(gpr)),
                is_f64: true,
                is_signed: true,
            });
        func.entry_block_mut()
            .push(MachineInstruction::ParallelMove {
                moves: vec![MoveOperation::new(
                    MoveLocation::VirtualRegister(gpr),
                    MoveLocation::Immediate(42),
                    8,
                )],
            });
        func.entry_block_mut().push(MachineInstruction::Return);
        assert!(MachineIRVerifier::verify(&func).is_ok());
    }

    #[test]
    fn rejects_invalid_call_abi_stack_slot_and_empty_custom() {
        let mut bad_call_target = MachineFunction::new("bad_call_target");
        bad_call_target
            .entry_block_mut()
            .push(MachineInstruction::Call {
                target: MachineOperand::Immediate(0x1234),
                num_args: 1,
            });
        assert!(MachineIRVerifier::verify(&bad_call_target).is_err());

        let mut bad_call_args = MachineFunction::new("bad_call_args");
        bad_call_args
            .entry_block_mut()
            .push(MachineInstruction::Call {
                target: MachineOperand::Symbol("foo".into()),
                num_args: 512,
            });
        assert!(MachineIRVerifier::verify(&bad_call_args).is_err());

        let mut bad_slot = MachineFunction::new("bad_slot");
        let r0 = bad_slot.alloc_vreg();
        bad_slot.entry_block_mut().push(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(r0)),
            src: MachineOperand::StackSlot(i32::MIN),
            size: 8,
        });
        assert!(MachineIRVerifier::verify(&bad_slot).is_err());

        let mut bad_custom = MachineFunction::new("bad_custom");
        bad_custom
            .entry_block_mut()
            .push(MachineInstruction::Custom {
                name: String::new(),
                operands: vec![],
            });
        assert!(MachineIRVerifier::verify(&bad_custom).is_err());
    }

    #[test]
    fn validates_vector_shape_memory_operands_and_width_metadata() {
        let mut valid = MachineFunction::new("valid_vector");
        let dst = valid.alloc_fp_vreg();
        let src = valid.alloc_fp_vreg();
        valid.set_vreg_width(dst, 16);
        valid.set_vreg_width(src, 16);
        valid.entry_block_mut().push(MachineInstruction::VectorAdd {
            dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
            src: MachineOperand::Register(MachineRegister::Virtual(src)),
            vec_type: VectorType::v4f32(),
        });
        valid.entry_block_mut().push(MachineInstruction::Return);
        assert!(MachineIRVerifier::verify(&valid).is_ok());

        let mut bad_width = valid.clone();
        bad_width.name = "bad_vector_width".into();
        bad_width.set_vreg_width(src, 32);
        assert!(MachineIRVerifier::verify(&bad_width).is_err());

        let mut bad_load = MachineFunction::new("bad_vector_load");
        let load_dst = bad_load.alloc_fp_vreg();
        bad_load
            .entry_block_mut()
            .push(MachineInstruction::VectorLoad {
                dst: MachineOperand::Register(MachineRegister::Virtual(load_dst)),
                src: MachineOperand::Immediate(0),
                vec_type: VectorType::v4f32(),
            });
        assert!(MachineIRVerifier::verify(&bad_load).is_err());
    }

    #[test]
    fn vector_allocator_records_first_class_type_metadata() {
        let mut func = MachineFunction::new("vector_metadata");
        let dst = func.alloc_vector_vreg(VectorType::v8i32());
        let src = func.alloc_vector_vreg(VectorType::v8i32());
        func.entry_block_mut().push(MachineInstruction::VectorAdd {
            dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
            src: MachineOperand::Register(MachineRegister::Virtual(src)),
            vec_type: VectorType::v8i32(),
        });
        func.entry_block_mut().push(MachineInstruction::Return);
        assert_eq!(func.vreg_width(dst, 0), 32);
        assert_eq!(func.vreg_vector_type(dst), Some(VectorType::v8i32()));
        assert!(MachineIRVerifier::verify(&func).is_ok());

        func.set_vreg_vector_type(src, VectorType::v4i32());
        assert!(MachineIRVerifier::verify(&func).is_err());
    }
}
