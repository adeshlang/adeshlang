/// Register class distinguishing GPR (Integer/Pointer) and Float (SSE/XMM) registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RegisterClass {
    Gpr,
    Float,
}

/// Register identifier for virtual registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct VirtualRegister(pub u32);

/// Register identifier for target physical registers.
/// In x86-64:
/// 0..15: GPR registers (RAX, RCX, RDX, RBX, RSP, RBP, RSI, RDI, R8..R15)
/// 16..31: XMM registers (XMM0..XMM15)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PhysicalRegister(pub u8);

impl PhysicalRegister {
    pub const fn gpr(id: u8) -> Self {
        Self(id)
    }

    pub const fn xmm(id: u8) -> Self {
        Self(16 + id)
    }

    pub fn is_gpr(&self) -> bool {
        self.0 < 16
    }

    pub fn is_xmm(&self) -> bool {
        self.0 >= 16 && self.0 < 32
    }

    pub fn gpr_index(&self) -> u8 {
        self.0
    }

    pub fn xmm_index(&self) -> u8 {
        if self.0 >= 16 { self.0 - 16 } else { self.0 }
    }

    pub fn class(&self) -> RegisterClass {
        if self.is_xmm() {
            RegisterClass::Float
        } else {
            RegisterClass::Gpr
        }
    }
}

/// Generic machine register, either virtual (before register allocation) or physical.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MachineRegister {
    Virtual(VirtualRegister),
    Physical(PhysicalRegister),
}

impl MachineRegister {
    pub fn is_physical(&self) -> bool {
        matches!(self, MachineRegister::Physical(_))
    }

    pub fn physical(&self) -> Option<PhysicalRegister> {
        match self {
            MachineRegister::Physical(p) => Some(*p),
            _ => None,
        }
    }
}

/// Condition codes for comparisons and conditional branching.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConditionCode {
    Equal,
    NotEqual,
    LessThan,
    LessOrEqual,
    GreaterThan,
    GreaterOrEqual,
    Below,
    BelowOrEqual,
    Above,
    AboveOrEqual,
    Zero,
    NotZero,
    Parity,
    NotParity,
    /// The preceding `Add`, `Sub` or `Mul` overflowed as a signed 64-bit
    /// operation. Only the x86 targets encode these two; the others reject
    /// them, and lowering uses explicit sign tests there.
    Overflow,
    NoOverflow,
}

/// Register constraints for instruction operands requiring fixed registers,
/// two-address binding, or register class separation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RegisterConstraint {
    /// Any register of the appropriate RegisterClass.
    Any,
    /// Must be placed in a specific PhysicalRegister.
    Fixed(PhysicalRegister),
    /// Two-address requirement: destination must be the same register as the operand index.
    SameAs(usize),
    /// May not be placed in the specified PhysicalRegister.
    DifferentFrom(PhysicalRegister),
}

/// Operands for Machine Instructions.
#[derive(Debug, Clone, PartialEq)]
pub enum MachineOperand {
    Register(MachineRegister),
    Immediate(i64),
    FloatImmediate(f64),
    StackSlot(i32),
    Memory {
        base: MachineRegister,
        offset: i32,
        index: Option<(MachineRegister, u8)>, // (index_reg, scale)
    },
    Label(String),
    Symbol(String),
}

impl MachineOperand {
    pub fn reg(id: u32) -> Self {
        MachineOperand::Register(MachineRegister::Virtual(VirtualRegister(id)))
    }

    pub fn phys(id: u8) -> Self {
        MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(id)))
    }

    pub fn imm(val: i64) -> Self {
        MachineOperand::Immediate(val)
    }

    pub fn stack(slot: i32) -> Self {
        MachineOperand::StackSlot(slot)
    }

    pub fn registers(&self) -> Vec<MachineRegister> {
        let mut regs = Vec::new();
        match self {
            MachineOperand::Register(r) => regs.push(*r),
            MachineOperand::Memory { base, index, .. } => {
                regs.push(*base);
                if let Some((idx_reg, _)) = index {
                    regs.push(*idx_reg);
                }
            }
            _ => {}
        }
        regs
    }

    pub fn register_def(&self) -> Option<MachineRegister> {
        match self {
            MachineOperand::Register(r) => Some(*r),
            _ => None,
        }
    }
}

/// An abstract location for parallel move resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MoveLocation {
    /// Physical register on the target architecture.
    PhysicalRegister(PhysicalRegister),
    /// Virtual register before register allocation.
    VirtualRegister(VirtualRegister),
    /// Frame or stack slot with an explicit base register and displacement.
    StackSlot { base: PhysicalRegister, offset: i32 },
    /// Memory location with base register, offset, and optional scaled index.
    Memory {
        base: MachineRegister,
        offset: i32,
        index: Option<(MachineRegister, u8)>,
    },
    /// 64-bit integer immediate constant.
    Immediate(i64),
    /// 64-bit floating-point constant (bits preserved as u64/i64).
    FloatImmediate(u64),
}

impl MoveLocation {
    #[inline]
    pub fn phys(id: u8) -> Self {
        MoveLocation::PhysicalRegister(PhysicalRegister(id))
    }

    #[inline]
    pub fn virt(id: u32) -> Self {
        MoveLocation::VirtualRegister(VirtualRegister(id))
    }

    #[inline]
    pub fn stack(base: PhysicalRegister, offset: i32) -> Self {
        MoveLocation::StackSlot { base, offset }
    }

    #[inline]
    pub fn rbp_slot(offset: i32) -> Self {
        MoveLocation::StackSlot {
            base: PhysicalRegister(5),
            offset,
        }
    }

    #[inline]
    pub fn rsp_slot(offset: i32) -> Self {
        MoveLocation::StackSlot {
            base: PhysicalRegister(4),
            offset,
        }
    }

    #[inline]
    pub fn imm(val: i64) -> Self {
        MoveLocation::Immediate(val)
    }

    #[inline]
    pub fn is_register(&self) -> bool {
        matches!(
            self,
            MoveLocation::PhysicalRegister(_) | MoveLocation::VirtualRegister(_)
        )
    }

    #[inline]
    pub fn is_memory_or_stack(&self) -> bool {
        matches!(
            self,
            MoveLocation::StackSlot { .. } | MoveLocation::Memory { .. }
        )
    }

    #[inline]
    pub fn is_immediate(&self) -> bool {
        matches!(
            self,
            MoveLocation::Immediate(_) | MoveLocation::FloatImmediate(_)
        )
    }

    #[inline]
    pub fn physical_reg(&self) -> Option<PhysicalRegister> {
        match self {
            MoveLocation::PhysicalRegister(p) => Some(*p),
            _ => None,
        }
    }

    pub fn to_operand(&self) -> MachineOperand {
        match self {
            MoveLocation::PhysicalRegister(p) => {
                MachineOperand::Register(MachineRegister::Physical(*p))
            }
            MoveLocation::VirtualRegister(v) => {
                MachineOperand::Register(MachineRegister::Virtual(*v))
            }
            MoveLocation::StackSlot { base, offset } => MachineOperand::Memory {
                base: MachineRegister::Physical(*base),
                offset: *offset,
                index: None,
            },
            MoveLocation::Memory {
                base,
                offset,
                index,
            } => MachineOperand::Memory {
                base: *base,
                offset: *offset,
                index: *index,
            },
            MoveLocation::Immediate(v) => MachineOperand::Immediate(*v),
            MoveLocation::FloatImmediate(bits) => {
                MachineOperand::FloatImmediate(f64::from_bits(*bits))
            }
        }
    }

    pub fn from_operand(
        op: &MachineOperand,
        default_stack_base: Option<PhysicalRegister>,
    ) -> Option<Self> {
        match op {
            MachineOperand::Register(MachineRegister::Physical(p)) => {
                Some(MoveLocation::PhysicalRegister(*p))
            }
            MachineOperand::Register(MachineRegister::Virtual(v)) => {
                Some(MoveLocation::VirtualRegister(*v))
            }
            MachineOperand::StackSlot(slot) => {
                let base = default_stack_base.unwrap_or(PhysicalRegister(5));
                Some(MoveLocation::StackSlot {
                    base,
                    offset: *slot,
                })
            }
            MachineOperand::Memory {
                base,
                offset,
                index,
            } => match base {
                MachineRegister::Physical(p) if index.is_none() => Some(MoveLocation::StackSlot {
                    base: *p,
                    offset: *offset,
                }),
                _ => Some(MoveLocation::Memory {
                    base: *base,
                    offset: *offset,
                    index: *index,
                }),
            },
            MachineOperand::Immediate(v) => Some(MoveLocation::Immediate(*v)),
            MachineOperand::FloatImmediate(f) => Some(MoveLocation::FloatImmediate(f.to_bits())),
            _ => None,
        }
    }
}

impl std::fmt::Display for MoveLocation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MoveLocation::PhysicalRegister(p) => write!(f, "phys_r{}", p.0),
            MoveLocation::VirtualRegister(v) => write!(f, "v{}", v.0),
            MoveLocation::StackSlot { base, offset } => {
                if *offset >= 0 {
                    write!(f, "[phys_r{}+{}]", base.0, offset)
                } else {
                    write!(f, "[phys_r{}{}]", base.0, offset)
                }
            }
            MoveLocation::Memory {
                base,
                offset,
                index,
            } => {
                let base_str = match base {
                    MachineRegister::Physical(p) => format!("phys_r{}", p.0),
                    MachineRegister::Virtual(v) => format!("v{}", v.0),
                };
                if let Some((idx_reg, scale)) = index {
                    let idx_str = match idx_reg {
                        MachineRegister::Physical(p) => format!("phys_r{}", p.0),
                        MachineRegister::Virtual(v) => format!("v{}", v.0),
                    };
                    write!(f, "[{}+{}+{}*{}]", base_str, offset, idx_str, scale)
                } else if *offset >= 0 {
                    write!(f, "[{}+{}]", base_str, offset)
                } else {
                    write!(f, "[{}{}]", base_str, offset)
                }
            }
            MoveLocation::Immediate(v) => write!(f, "{}", v),
            MoveLocation::FloatImmediate(bits) => write!(f, "0x{:016x}", bits),
        }
    }
}

/// A single move operation representing `dst <- src` of `size` bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveOperation {
    pub dst: MoveLocation,
    pub src: MoveLocation,
    pub size: u8,
}

impl MoveOperation {
    pub fn new(dst: MoveLocation, src: MoveLocation, size: u8) -> Self {
        Self { dst, src, size }
    }

    pub fn new_qword(dst: MoveLocation, src: MoveLocation) -> Self {
        Self { dst, src, size: 8 }
    }
}

impl std::fmt::Display for MoveOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} <- {} ({}b)", self.dst, self.src, self.size)
    }
}

/// The name of the custom instruction `cmp stack pointer, [symbol]`, with the
/// symbol as its operand.
pub const COMPARE_STACK_LIMIT: &str = "cmp_stack_limit";

/// Generic target-neutral machine instruction.
#[derive(Debug, Clone, PartialEq)]
pub enum MachineInstruction {
    Nop,
    ParallelMove {
        moves: Vec<MoveOperation>,
    },
    Move {
        dst: MachineOperand,
        src: MachineOperand,
    },
    Load {
        dst: MachineOperand,
        src: MachineOperand,
        size: u8,
    },
    Store {
        dst: MachineOperand,
        src: MachineOperand,
        size: u8,
    },
    Add {
        dst: MachineOperand,
        src: MachineOperand,
    },
    AddWithCarry {
        dst: MachineOperand,
        src: MachineOperand,
    },
    Sub {
        dst: MachineOperand,
        src: MachineOperand,
    },
    SubWithBorrow {
        dst: MachineOperand,
        src: MachineOperand,
    },
    Mul {
        dst: MachineOperand,
        src: MachineOperand,
    },
    /// Unsigned 64x64 -> 128 high-half multiply: `dst = ((dst as u128 * src as u128) >> 64) as u64`.
    UMulHigh {
        dst: MachineOperand,
        src: MachineOperand,
    },
    Div {
        dst: MachineOperand,
        src: MachineOperand,
    },
    UDiv {
        dst: MachineOperand,
        src: MachineOperand,
    },
    Mod {
        dst: MachineOperand,
        src: MachineOperand,
    },
    UMod {
        dst: MachineOperand,
        src: MachineOperand,
    },
    Neg {
        dst: MachineOperand,
    },
    Not {
        dst: MachineOperand,
    },
    And {
        dst: MachineOperand,
        src: MachineOperand,
    },
    Or {
        dst: MachineOperand,
        src: MachineOperand,
    },
    Xor {
        dst: MachineOperand,
        src: MachineOperand,
    },
    Shl {
        dst: MachineOperand,
        src: MachineOperand,
    },
    Shr {
        dst: MachineOperand,
        src: MachineOperand,
    },
    Sar {
        dst: MachineOperand,
        src: MachineOperand,
    },
    Compare {
        lhs: MachineOperand,
        rhs: MachineOperand,
    },
    CompareWithBorrow {
        lhs: MachineOperand,
        rhs: MachineOperand,
    },
    Test {
        lhs: MachineOperand,
        rhs: MachineOperand,
    },
    SetCc {
        dst: MachineOperand,
        cc: ConditionCode,
    },
    /// Conditional register move: `if cc { dst = src }`.
    CMov {
        dst: MachineOperand,
        src: MachineOperand,
        cc: ConditionCode,
    },
    Branch {
        target: String,
    },
    BranchCc {
        cc: ConditionCode,
        target: String,
    },
    Call {
        target: MachineOperand,
        num_args: usize,
    },
    Return,
    Push {
        src: MachineOperand,
    },
    Pop {
        dst: MachineOperand,
    },
    Custom {
        name: String,
        operands: Vec<MachineOperand>,
    },
    // Floating-Point (SSE / SSE2) instructions
    FAdd {
        dst: MachineOperand,
        src: MachineOperand,
        size: u8,
    },
    FSub {
        dst: MachineOperand,
        src: MachineOperand,
        size: u8,
    },
    FMul {
        dst: MachineOperand,
        src: MachineOperand,
        size: u8,
    },
    FDiv {
        dst: MachineOperand,
        src: MachineOperand,
        size: u8,
    },
    FNeg {
        dst: MachineOperand,
        size: u8,
    },
    FCmp {
        lhs: MachineOperand,
        rhs: MachineOperand,
        size: u8,
    },
    FCvtIntToFloat {
        dst: MachineOperand,
        src: MachineOperand,
        is_f64: bool,
        is_signed: bool,
    },
    FCvtFloatToInt {
        dst: MachineOperand,
        src: MachineOperand,
        is_f64: bool,
        is_signed: bool,
    },
    FCvtFloatToFloat {
        dst: MachineOperand,
        src: MachineOperand,
        to_f64: bool,
    },
    // First-Class SIMD Vector Instructions
    VectorAdd {
        dst: MachineOperand,
        src: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorSub {
        dst: MachineOperand,
        src: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorMul {
        dst: MachineOperand,
        src: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorDiv {
        dst: MachineOperand,
        src: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorAnd {
        dst: MachineOperand,
        src: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorOr {
        dst: MachineOperand,
        src: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorXor {
        dst: MachineOperand,
        src: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorLoad {
        dst: MachineOperand,
        src: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorStore {
        dst: MachineOperand,
        src: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorBroadcast {
        dst: MachineOperand,
        src: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorShuffle {
        dst: MachineOperand,
        src: MachineOperand,
        mask: u8,
        vec_type: crate::opt::VectorType,
    },
    VectorReduceAdd {
        dst: MachineOperand,
        src: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorMin {
        dst: MachineOperand,
        src: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorMax {
        dst: MachineOperand,
        src: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorCmp {
        dst: MachineOperand,
        src: MachineOperand,
        cc: ConditionCode,
        vec_type: crate::opt::VectorType,
    },
    VectorBlend {
        dst: MachineOperand,
        src: MachineOperand,
        mask: u8,
        vec_type: crate::opt::VectorType,
    },
    /// Lane-wise register-mask select: `dst = mask ? dst : src`.
    VectorSelect {
        dst: MachineOperand,
        src: MachineOperand,
        mask: MachineOperand,
        vec_type: crate::opt::VectorType,
    },
    VectorShiftLeft {
        dst: MachineOperand,
        src: MachineOperand,
        count: u8,
        vec_type: crate::opt::VectorType,
    },
    VectorShiftRight {
        dst: MachineOperand,
        src: MachineOperand,
        count: u8,
        vec_type: crate::opt::VectorType,
    },
    // First-Class Atomic Concurrency Instructions
    AtomicLoad {
        dst: MachineOperand,
        src: MachineOperand,
        size: u8,
    },
    AtomicStore {
        dst: MachineOperand,
        src: MachineOperand,
        size: u8,
    },
    AtomicFetchAdd {
        dst: MachineOperand,
        src: MachineOperand,
        size: u8,
    },
    AtomicCompareExchange {
        dst: MachineOperand,
        expected: MachineOperand,
        desired: MachineOperand,
        size: u8,
    },
    AtomicExchange {
        dst: MachineOperand,
        src: MachineOperand,
        size: u8,
    },
    Barrier,
    TlsAddress {
        dst: MachineOperand,
        symbol: String,
    },
}

impl MachineInstruction {
    /// Collect registers defined (written) by this instruction, including implicit registers and call return values.
    pub fn defs(&self) -> Vec<MachineRegister> {
        let mut defs = Vec::new();
        match self {
            MachineInstruction::Move { dst, .. }
            | MachineInstruction::Load { dst, .. }
            | MachineInstruction::Add { dst, .. }
            | MachineInstruction::AddWithCarry { dst, .. }
            | MachineInstruction::Sub { dst, .. }
            | MachineInstruction::SubWithBorrow { dst, .. }
            | MachineInstruction::Mul { dst, .. }
            | MachineInstruction::Neg { dst }
            | MachineInstruction::Not { dst }
            | MachineInstruction::And { dst, .. }
            | MachineInstruction::Or { dst, .. }
            | MachineInstruction::Xor { dst, .. }
            | MachineInstruction::Shl { dst, .. }
            | MachineInstruction::Shr { dst, .. }
            | MachineInstruction::Sar { dst, .. }
            | MachineInstruction::SetCc { dst, .. }
            | MachineInstruction::CMov { dst, .. }
            | MachineInstruction::Pop { dst }
            | MachineInstruction::FAdd { dst, .. }
            | MachineInstruction::FSub { dst, .. }
            | MachineInstruction::FMul { dst, .. }
            | MachineInstruction::FDiv { dst, .. }
            | MachineInstruction::FNeg { dst, .. }
            | MachineInstruction::FCvtIntToFloat { dst, .. }
            | MachineInstruction::FCvtFloatToInt { dst, .. }
            | MachineInstruction::FCvtFloatToFloat { dst, .. }
            | MachineInstruction::VectorAdd { dst, .. }
            | MachineInstruction::VectorSub { dst, .. }
            | MachineInstruction::VectorMul { dst, .. }
            | MachineInstruction::VectorDiv { dst, .. }
            | MachineInstruction::VectorAnd { dst, .. }
            | MachineInstruction::VectorOr { dst, .. }
            | MachineInstruction::VectorXor { dst, .. }
            | MachineInstruction::VectorLoad { dst, .. }
            | MachineInstruction::VectorBroadcast { dst, .. }
            | MachineInstruction::VectorShuffle { dst, .. }
            | MachineInstruction::VectorReduceAdd { dst, .. }
            | MachineInstruction::VectorMin { dst, .. }
            | MachineInstruction::VectorMax { dst, .. }
            | MachineInstruction::VectorCmp { dst, .. }
            | MachineInstruction::VectorBlend { dst, .. }
            | MachineInstruction::VectorSelect { dst, .. }
            | MachineInstruction::VectorShiftLeft { dst, .. }
            | MachineInstruction::VectorShiftRight { dst, .. }
            | MachineInstruction::AtomicLoad { dst, .. }
            | MachineInstruction::TlsAddress { dst, .. } => {
                if let Some(r) = dst.register_def() {
                    defs.push(r);
                }
            }
            MachineInstruction::AtomicFetchAdd { src, .. }
            | MachineInstruction::AtomicExchange { src, .. } => {
                if let Some(r) = src.register_def() {
                    defs.push(r);
                }
            }
            MachineInstruction::AtomicCompareExchange { dst, .. } => {
                defs.push(MachineRegister::Physical(PhysicalRegister::gpr(0)));
                if let Some(r) = dst.register_def() {
                    defs.push(r);
                }
            }
            MachineInstruction::Div { dst, src: _ }
            | MachineInstruction::UDiv { dst, src: _ }
            | MachineInstruction::Mod { dst, src: _ }
            | MachineInstruction::UMod { dst, src: _ }
            | MachineInstruction::UMulHigh { dst, src: _ } => {
                if let Some(r) = dst.register_def() {
                    defs.push(r);
                }
                defs.push(MachineRegister::Physical(PhysicalRegister::gpr(0)));
                defs.push(MachineRegister::Physical(PhysicalRegister::gpr(2)));
            }
            MachineInstruction::Call { .. } => {
                defs.push(MachineRegister::Physical(PhysicalRegister::gpr(0)));
                defs.push(MachineRegister::Physical(PhysicalRegister::xmm(0)));
            }
            MachineInstruction::ParallelMove { moves } => {
                for m in moves {
                    if let MoveLocation::PhysicalRegister(p) = m.dst {
                        defs.push(MachineRegister::Physical(p));
                    } else if let MoveLocation::VirtualRegister(v) = m.dst {
                        defs.push(MachineRegister::Virtual(v));
                    }
                }
            }
            MachineInstruction::Custom { operands, .. } => {
                if let Some(dst) = operands.first()
                    && let Some(r) = dst.register_def()
                {
                    defs.push(r);
                }
            }
            _ => {}
        }
        defs.dedup();
        defs
    }

    /// Collect registers used (read) by this instruction, including memory base/index, binary source operands, and explicit call arguments.
    pub fn uses(&self) -> Vec<MachineRegister> {
        let mut uses = Vec::new();
        let mut add_op = |op: &MachineOperand| {
            uses.extend(op.registers());
        };

        match self {
            MachineInstruction::Move { src, dst }
            | MachineInstruction::Load { src, dst, .. }
            | MachineInstruction::FCvtIntToFloat { src, dst, .. }
            | MachineInstruction::FCvtFloatToInt { src, dst, .. }
            | MachineInstruction::FCvtFloatToFloat { src, dst, .. }
            | MachineInstruction::VectorLoad { src, dst, .. }
            | MachineInstruction::VectorBroadcast { src, dst, .. }
            | MachineInstruction::VectorReduceAdd { src, dst, .. }
            | MachineInstruction::AtomicLoad { src, dst, .. } => {
                add_op(src);
                if matches!(dst, MachineOperand::Memory { .. }) {
                    add_op(dst);
                }
            }
            MachineInstruction::Store { dst, src, .. }
            | MachineInstruction::VectorStore { dst, src, .. }
            | MachineInstruction::AtomicStore { dst, src, .. } => {
                add_op(dst);
                add_op(src);
            }
            MachineInstruction::Add { dst, src }
            | MachineInstruction::AddWithCarry { dst, src }
            | MachineInstruction::Sub { dst, src }
            | MachineInstruction::SubWithBorrow { dst, src }
            | MachineInstruction::Mul { dst, src }
            | MachineInstruction::UMulHigh { dst, src }
            | MachineInstruction::CMov { dst, src, .. }
            | MachineInstruction::Div { dst, src }
            | MachineInstruction::UDiv { dst, src }
            | MachineInstruction::Mod { dst, src }
            | MachineInstruction::UMod { dst, src }
            | MachineInstruction::And { dst, src }
            | MachineInstruction::Or { dst, src }
            | MachineInstruction::Xor { dst, src }
            | MachineInstruction::Shl { dst, src }
            | MachineInstruction::Shr { dst, src }
            | MachineInstruction::Sar { dst, src }
            | MachineInstruction::FAdd { dst, src, .. }
            | MachineInstruction::FSub { dst, src, .. }
            | MachineInstruction::FMul { dst, src, .. }
            | MachineInstruction::FDiv { dst, src, .. }
            | MachineInstruction::VectorAdd { dst, src, .. }
            | MachineInstruction::VectorSub { dst, src, .. }
            | MachineInstruction::VectorMul { dst, src, .. }
            | MachineInstruction::VectorDiv { dst, src, .. }
            | MachineInstruction::VectorAnd { dst, src, .. }
            | MachineInstruction::VectorOr { dst, src, .. }
            | MachineInstruction::VectorXor { dst, src, .. }
            | MachineInstruction::VectorShuffle { dst, src, .. }
            | MachineInstruction::VectorMin { dst, src, .. }
            | MachineInstruction::VectorMax { dst, src, .. }
            | MachineInstruction::VectorCmp { dst, src, .. }
            | MachineInstruction::VectorBlend { dst, src, .. }
            | MachineInstruction::VectorShiftLeft { dst, src, .. }
            | MachineInstruction::VectorShiftRight { dst, src, .. }
            | MachineInstruction::AtomicFetchAdd { dst, src, .. }
            | MachineInstruction::AtomicExchange { dst, src, .. } => {
                add_op(dst);
                add_op(src);
            }
            MachineInstruction::VectorSelect { dst, src, mask, .. } => {
                add_op(dst);
                add_op(src);
                add_op(mask);
            }
            MachineInstruction::AtomicCompareExchange {
                dst,
                expected,
                desired,
                ..
            } => {
                add_op(dst);
                add_op(expected);
                add_op(desired);
            }
            MachineInstruction::Compare { lhs, rhs }
            | MachineInstruction::CompareWithBorrow { lhs, rhs }
            | MachineInstruction::Test { lhs, rhs }
            | MachineInstruction::FCmp { lhs, rhs, .. } => {
                add_op(lhs);
                add_op(rhs);
            }
            MachineInstruction::Neg { dst }
            | MachineInstruction::Not { dst }
            | MachineInstruction::FNeg { dst, .. }
            | MachineInstruction::Push { src: dst } => {
                add_op(dst);
            }
            MachineInstruction::Call { target, .. } => {
                add_op(target);
            }
            // A result in memory reads the address registers.
            MachineInstruction::SetCc { dst, .. }
            | MachineInstruction::Pop { dst }
            | MachineInstruction::TlsAddress { dst, .. } => {
                if matches!(dst, MachineOperand::Memory { .. }) {
                    add_op(dst);
                }
            }
            MachineInstruction::ParallelMove { moves } => {
                for m in moves {
                    if let MoveLocation::PhysicalRegister(p) = m.src {
                        uses.push(MachineRegister::Physical(p));
                    } else if let MoveLocation::VirtualRegister(v) = m.src {
                        uses.push(MachineRegister::Virtual(v));
                    } else if let MoveLocation::Memory { base, index, .. } = &m.src {
                        uses.push(*base);
                        if let Some((idx_reg, _)) = index {
                            uses.push(*idx_reg);
                        }
                    }
                    // A move into memory reads the address registers.
                    if let MoveLocation::Memory { base, index, .. } = &m.dst {
                        uses.push(*base);
                        if let Some((idx_reg, _)) = index {
                            uses.push(*idx_reg);
                        }
                    }
                }
            }
            MachineInstruction::Custom { operands, .. } => {
                for op in operands {
                    add_op(op);
                }
            }
            _ => {}
        }
        uses.dedup();
        uses
    }

    /// Every virtual register whose value may differ after this instruction.
    ///
    /// Optimizer facts about a register ("holds constant 4", "is a copy of v2")
    /// must be dropped for each of these. This is `defs()` plus all operands of
    /// a `Custom` instruction, which is opaque. It is deliberately separate
    /// from `defs()`: liveness needs *must*-defs, invalidation needs *may*-defs.
    pub fn clobbered_vregs(&self) -> Vec<VirtualRegister> {
        let mut regs = self.defs();
        if let MachineInstruction::Custom { operands, .. } = self {
            regs.extend(operands.iter().filter_map(MachineOperand::register_def));
        }
        regs.into_iter()
            .filter_map(|r| match r {
                MachineRegister::Virtual(v) => Some(v),
                MachineRegister::Physical(_) => None,
            })
            .collect()
    }

    /// Whether this compares the stack pointer with the variable of the runtime
    /// that says how far the stack may go. It writes the flags, touches no
    /// register, and reads no memory of the program.
    pub fn compares_stack_limit(&self) -> bool {
        matches!(self, MachineInstruction::Custom { name, .. } if name == COMPARE_STACK_LIMIT)
    }

    /// Whether this instruction consumes the condition flags.
    pub fn reads_flags(&self) -> bool {
        if self.compares_stack_limit() {
            return false;
        }
        matches!(
            self,
            MachineInstruction::AddWithCarry { .. }
                | MachineInstruction::SubWithBorrow { .. }
                | MachineInstruction::CompareWithBorrow { .. }
                | MachineInstruction::SetCc { .. }
                | MachineInstruction::CMov { .. }
                | MachineInstruction::BranchCc { .. }
                // Opaque: assume the worst.
                | MachineInstruction::Custom { .. }
        )
    }

    /// Whether earlier flag values are certainly dead after this instruction.
    ///
    /// Conservative: an instruction that only *sometimes* writes flags (a
    /// shift by a register, an unsigned int-to-float conversion) returns false.
    pub fn overwrites_flags(&self) -> bool {
        if self.compares_stack_limit() {
            return true;
        }
        match self {
            MachineInstruction::Compare { .. }
            | MachineInstruction::CompareWithBorrow { .. }
            | MachineInstruction::Test { .. }
            | MachineInstruction::FCmp { .. }
            | MachineInstruction::Add { .. }
            | MachineInstruction::AddWithCarry { .. }
            | MachineInstruction::Sub { .. }
            | MachineInstruction::SubWithBorrow { .. }
            | MachineInstruction::Mul { .. }
            | MachineInstruction::UMulHigh { .. }
            | MachineInstruction::Div { .. }
            | MachineInstruction::UDiv { .. }
            | MachineInstruction::Mod { .. }
            | MachineInstruction::UMod { .. }
            | MachineInstruction::Neg { .. }
            | MachineInstruction::And { .. }
            | MachineInstruction::Or { .. }
            | MachineInstruction::Xor { .. }
            | MachineInstruction::Call { .. }
            | MachineInstruction::Return => true,
            MachineInstruction::Shl { src, .. }
            | MachineInstruction::Shr { src, .. }
            | MachineInstruction::Sar { src, .. } => {
                // A 32-bit shift takes the count modulo 32, and leaves the flags
                // alone when that is zero.
                matches!(src, MachineOperand::Immediate(n) if n & 31 != 0)
            }
            _ => false,
        }
    }

    /// Whether the condition flags are certainly unchanged by this instruction.
    pub fn preserves_flags(&self) -> bool {
        matches!(
            self,
            MachineInstruction::Nop
                | MachineInstruction::Move { .. }
                | MachineInstruction::Load { .. }
                | MachineInstruction::Store { .. }
                | MachineInstruction::SetCc { .. }
                | MachineInstruction::CMov { .. }
                | MachineInstruction::BranchCc { .. }
                | MachineInstruction::Branch { .. }
        )
    }
}

/// Exception-handling landing-pad classification on a `MachineFunction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MachineEhKind {
    /// Catch landing pad (`ALSD` kind = 1).
    Catch = 1,
    /// Cleanup-only landing pad (`ALSD` kind = 2).
    Cleanup = 2,
}

/// Basic block containing machine instructions.
#[derive(Debug, Clone, PartialEq)]
pub struct MachineBlock {
    pub id: u32,
    pub label: String,
    pub instructions: Vec<MachineInstruction>,
    pub predecessors: Vec<u32>,
    pub successors: Vec<u32>,
    /// Optional exception-handling landing pad label guarding calls inside this block.
    pub eh_landing_pad: Option<String>,
    /// True if this block is an exception landing pad entry block.
    pub is_landing_pad: bool,
    /// The block handles something that normally does not happen.
    pub is_cold: bool,
}

impl MachineBlock {
    pub fn new(id: u32, label: impl Into<String>) -> Self {
        Self {
            id,
            label: label.into(),
            instructions: Vec::new(),
            predecessors: Vec::new(),
            successors: Vec::new(),
            eh_landing_pad: None,
            is_landing_pad: false,
            is_cold: false,
        }
    }

    pub fn push(&mut self, inst: MachineInstruction) {
        self.instructions.push(inst);
    }

    /// The index of the first instruction that follows a point where control
    /// may leave the block, without being a branch or return itself. That point
    /// is a conditional branch or, with a landing pad, a call: what comes after
    /// a call that throws has not happened when the handler runs.
    pub fn side_exit(&self) -> Option<usize> {
        self.exit_before_end(self.eh_landing_pad.is_some())
    }

    /// [`Self::side_exit`] for allocated code, where registers are reloaded
    /// after calls. The allocator keeps what a landing pad needs elsewhere.
    pub fn allocated_side_exit(&self) -> Option<usize> {
        self.exit_before_end(false)
    }

    fn exit_before_end(&self, calls_leave: bool) -> Option<usize> {
        let mut branched = false;
        for (i, inst) in self.instructions.iter().enumerate() {
            match inst {
                MachineInstruction::BranchCc { .. } => branched = true,
                MachineInstruction::Branch { .. } | MachineInstruction::Return => return None,
                MachineInstruction::Custom { name, .. } if name == "tail_jmp" => return None,
                _ if branched => return Some(i),
                MachineInstruction::Call { .. } => branched = calls_leave,
                _ => {}
            }
        }
        None
    }
}

/// Machine Function representation.
#[derive(Debug, Clone, PartialEq)]
pub struct MachineFunction {
    pub name: String,
    pub blocks: Vec<MachineBlock>,
    pub stack_size: u64,
    pub is_exported: bool,
    pub callee_pops_ret_bytes: u16,
    pub vreg_count: u32,
    pub vreg_classes: crate::fast_hash::HashMap<VirtualRegister, RegisterClass>,
    pub vreg_widths: crate::fast_hash::HashMap<VirtualRegister, u8>,
    /// Optional first-class vector type metadata for virtual registers.
    /// Scalar lowering may omit this metadata; vector-producing lowering must
    /// use it so legality checks can distinguish a 128-bit value from a scalar
    /// floating-point value in the same register class.
    pub vreg_vector_types: crate::fast_hash::HashMap<VirtualRegister, crate::opt::VectorType>,
    /// Landing-pad block label -> EH kind (`Catch` or `Cleanup`).
    pub eh_landing_pads: crate::fast_hash::HashMap<String, MachineEhKind>,
    /// Virtual registers proven to hold exclusive/non-aliasing base pointers
    /// (e.g. from fresh local allocations or Adesh exclusive `&mut` borrows).
    pub noalias_vregs: std::collections::BTreeSet<VirtualRegister>,
    /// Set when a frame address is held in a register (`mov v, fp; add v, -k`).
    /// Such a function cannot be spliced into another frame.
    pub frame_address_taken: bool,
    /// Stack slots that lowering handed out as single words, unrelated to any
    /// slot next to them. The slot promotion pass turns them into registers, so
    /// an address may only reach one if it was computed for that very slot.
    pub scalar_slots: std::collections::BTreeSet<i32>,
}

impl MachineFunction {
    pub fn new(name: impl Into<String>) -> Self {
        let mut func = Self {
            name: name.into(),
            blocks: Vec::new(),
            stack_size: 0,
            is_exported: false,
            callee_pops_ret_bytes: 0,
            vreg_count: 0,
            vreg_classes: crate::fast_hash::HashMap::default(),
            vreg_widths: crate::fast_hash::HashMap::default(),
            vreg_vector_types: crate::fast_hash::HashMap::default(),
            eh_landing_pads: crate::fast_hash::HashMap::default(),
            noalias_vregs: std::collections::BTreeSet::new(),
            frame_address_taken: false,
            scalar_slots: std::collections::BTreeSet::new(),
        };
        func.blocks.push(MachineBlock::new(0, "entry"));
        func
    }

    pub fn set_vreg_width(&mut self, vreg: VirtualRegister, bytes: u8) {
        self.vreg_widths.insert(vreg, bytes);
    }

    pub fn vreg_width(&self, vreg: VirtualRegister, default_bytes: u8) -> u8 {
        self.vreg_widths
            .get(&vreg)
            .copied()
            .unwrap_or(default_bytes)
    }

    /// Mark a virtual register as holding a non-aliasing base pointer.
    pub fn mark_noalias(&mut self, vreg: VirtualRegister) {
        self.noalias_vregs.insert(vreg);
    }

    pub fn alloc_vreg(&mut self) -> VirtualRegister {
        self.alloc_vreg_with_class(RegisterClass::Gpr)
    }

    pub fn alloc_fp_vreg(&mut self) -> VirtualRegister {
        let reg = self.alloc_vreg_with_class(RegisterClass::Float);
        self.vreg_widths.insert(reg, 8);
        reg
    }

    /// Allocate a vector virtual register and record its lane type and width.
    pub fn alloc_vector_vreg(&mut self, vec_type: crate::opt::VectorType) -> VirtualRegister {
        let reg = self.alloc_vreg_with_class(RegisterClass::Float);
        let width = u8::try_from(vec_type.total_bytes())
            .expect("Machine IR vector widths must fit in u8 metadata");
        self.vreg_widths.insert(reg, width);
        self.vreg_vector_types.insert(reg, vec_type);
        reg
    }

    pub fn set_vreg_vector_type(
        &mut self,
        vreg: VirtualRegister,
        vec_type: crate::opt::VectorType,
    ) {
        let width = u8::try_from(vec_type.total_bytes())
            .expect("Machine IR vector widths must fit in u8 metadata");
        self.vreg_widths.insert(vreg, width);
        self.vreg_vector_types.insert(vreg, vec_type);
    }

    pub fn vreg_vector_type(&self, vreg: VirtualRegister) -> Option<crate::opt::VectorType> {
        self.vreg_vector_types.get(&vreg).copied()
    }

    pub fn alloc_vreg_with_class(&mut self, class: RegisterClass) -> VirtualRegister {
        let r = VirtualRegister(self.vreg_count);
        self.vreg_count += 1;
        self.vreg_classes.insert(r, class);
        r
    }

    pub fn vreg_class(&self, vreg: VirtualRegister) -> RegisterClass {
        self.vreg_classes
            .get(&vreg)
            .copied()
            .unwrap_or(RegisterClass::Gpr)
    }

    pub fn create_block(&mut self, label: impl Into<String>) -> u32 {
        let id = self.blocks.len() as u32;
        self.blocks.push(MachineBlock::new(id, label));
        id
    }

    /// Split blocks after conditional branches, and after calls that may leave
    /// for a landing pad, where more code follows, and
    /// number the blocks in order. Everything that works on blocks, liveness
    /// first of all, relies on control leaving a block only at its end.
    pub fn split_side_exits(&mut self) {
        let has_side_exit = |block: &MachineBlock| block.side_exit().is_some();
        if !self.blocks.iter().any(has_side_exit) {
            return;
        }
        let mut labels: crate::fast_hash::HashSet<String> =
            self.blocks.iter().map(|b| b.label.clone()).collect();
        let mut pending: Vec<MachineBlock> = std::mem::take(&mut self.blocks);
        pending.reverse();
        let mut count = 0usize;
        while let Some(mut block) = pending.pop() {
            if let Some(at) = block.side_exit() {
                let label = loop {
                    count += 1;
                    let label = format!("{}_cont{count}", block.label);
                    if labels.insert(label.clone()) {
                        break label;
                    }
                };
                let mut rest = MachineBlock::new(0, label.clone());
                rest.instructions = block.instructions.split_off(at);
                rest.is_cold = block.is_cold;
                // Only calls can leave for the landing pad.
                let is_call = |i: &MachineInstruction| {
                    matches!(
                        i,
                        MachineInstruction::Call { .. } | MachineInstruction::Custom { .. }
                    )
                };
                if rest.instructions.iter().any(is_call) {
                    rest.eh_landing_pad = block.eh_landing_pad.clone();
                }
                block.push(MachineInstruction::Branch { target: label });
                pending.push(rest);
            }
            self.blocks.push(block);
        }
        for (id, block) in self.blocks.iter_mut().enumerate() {
            block.id = id as u32;
        }
        self.rebuild_cfg();
    }

    /// Build and update control flow graph edges (`predecessors` and `successors`) for all basic blocks.
    /// Evaluates actual block terminators (Branch, BranchCc, Return, fallthrough) and maintains
    /// deterministic, deduplicated predecessor/successor lists.
    pub fn rebuild_cfg(&mut self) {
        let label_to_id: crate::fast_hash::HashMap<String, u32> = self
            .blocks
            .iter()
            .map(|b| (b.label.clone(), b.id))
            .collect();

        for block in &mut self.blocks {
            block.predecessors.clear();
            block.successors.clear();
        }

        let num_blocks = self.blocks.len();
        let mut edges: Vec<(u32, u32)> = Vec::new();

        for (i, block) in self.blocks.iter().enumerate() {
            let src_id = block.id;

            // Determine terminator(s) at the end of the block.
            // A well-formed block ends with:
            // 1. Return
            // 2. Branch { target }
            // 3. BranchCc { target, .. } followed by Branch { target: target2 }
            // 4. BranchCc { target, .. } (with fallthrough to block i + 1)
            // 5. Fallthrough to block i + 1 (no branches)
            let mut branch_cc_targets = Vec::new();
            let mut unconditional_target = None;
            let mut is_return = false;

            for inst in &block.instructions {
                if is_return || unconditional_target.is_some() {
                    // Instruction after Return or unconditional Branch is unreachable
                    continue;
                }
                match inst {
                    MachineInstruction::BranchCc { target, .. } => {
                        branch_cc_targets.push(target.clone());
                    }
                    MachineInstruction::Branch { target } => {
                        unconditional_target = Some(target.clone());
                    }
                    MachineInstruction::Return => {
                        is_return = true;
                    }
                    MachineInstruction::Custom { name, .. } if name == "tail_jmp" => {
                        // A backend tail transfer terminates the block just
                        // like Return, even though the target is a symbol.
                        is_return = true;
                    }
                    _ => {}
                }
            }

            for target in branch_cc_targets {
                if let Some(&tgt_id) = label_to_id.get(&target) {
                    edges.push((src_id, tgt_id));
                }
            }

            if let Some(target) = unconditional_target {
                if let Some(&tgt_id) = label_to_id.get(&target) {
                    edges.push((src_id, tgt_id));
                }
            } else if !is_return && i + 1 < num_blocks {
                let fallthrough_id = self.blocks[i + 1].id;
                edges.push((src_id, fallthrough_id));
            }

            if let Some(ref lpad_label) = block.eh_landing_pad
                && let Some(&lpad_id) = label_to_id.get(lpad_label)
            {
                edges.push((src_id, lpad_id));
            }
        }

        let mut position =
            crate::fast_hash::HashMap::with_capacity_and_hasher(num_blocks, Default::default());
        for (i, block) in self.blocks.iter().enumerate() {
            position.entry(block.id).or_insert(i);
        }
        // Repeated edges are dropped below.
        for (src, dst) in edges {
            self.blocks[position[&src]].successors.push(dst);
            self.blocks[position[&dst]].predecessors.push(src);
        }

        for block in &mut self.blocks {
            block.predecessors.sort_unstable();
            block.predecessors.dedup();
            block.successors.sort_unstable();
            block.successors.dedup();
        }
    }

    /// For every instruction, whether the condition flags may still be read
    /// after it. Indexed `[block position][instruction position]`.
    ///
    /// A pass may delete, replace or insert a flag-writing instruction only
    /// where this is false. Control flow is taken from the instructions, so the
    /// result does not depend on `rebuild_cfg` having been called.
    pub fn flags_live_after(&self) -> Vec<Vec<bool>> {
        let position: crate::fast_hash::HashMap<&str, usize> = self
            .blocks
            .iter()
            .enumerate()
            .map(|(i, b)| (b.label.as_str(), i))
            .collect();
        let mut live_in = vec![false; self.blocks.len()];
        let mut live_after: Vec<Vec<bool>> = self
            .blocks
            .iter()
            .map(|b| vec![false; b.instructions.len()])
            .collect();
        // Liveness only grows, so this reaches a fixed point.
        loop {
            let mut changed = false;
            for (b, block) in self.blocks.iter().enumerate().rev() {
                // A label outside this function is another function: flags do
                // not carry information across that boundary.
                let target_live = |target: &String, live_in: &[bool]| {
                    position.get(target.as_str()).is_some_and(|&t| live_in[t])
                };
                let mut live = live_in.get(b + 1).copied().unwrap_or(false);
                for (i, inst) in block.instructions.iter().enumerate().rev() {
                    match inst {
                        MachineInstruction::Branch { target } => {
                            live = target_live(target, &live_in);
                        }
                        MachineInstruction::BranchCc { target, .. } => {
                            live |= target_live(target, &live_in);
                        }
                        _ => {}
                    }
                    live_after[b][i] = live;
                    if inst.reads_flags() {
                        live = true;
                    } else if inst.overwrites_flags() {
                        live = false;
                    }
                }
                if live && !live_in[b] {
                    live_in[b] = true;
                    changed = true;
                }
            }
            if !changed {
                return live_after;
            }
        }
    }

    /// An instruction other than a comparison whose flags something reads.
    ///
    /// On targets where only comparisons set flags (AArch64 as we encode it) or
    /// that have none (RISC-V), such a function cannot be encoded: the reader
    /// would see an older comparison.
    pub fn flags_from_arithmetic(&self) -> Option<&MachineInstruction> {
        self.blocks
            .iter()
            .zip(self.flags_live_after())
            .flat_map(|(block, live)| block.instructions.iter().zip(live))
            .find(|(inst, live)| {
                *live
                    && !inst.preserves_flags()
                    && !matches!(
                        inst,
                        MachineInstruction::Compare { .. }
                            | MachineInstruction::Test { .. }
                            | MachineInstruction::FCmp { .. }
                    )
            })
            .map(|(inst, _)| inst)
    }

    /// Whether a plain `Move` between the two registers copies the whole value:
    /// same register class and no recorded width difference.
    pub fn is_full_copy(&self, dst: VirtualRegister, src: VirtualRegister) -> bool {
        // Floats without a recorded width have eight bytes, like recorded ones.
        let width = |reg| match self.vreg_class(reg) {
            RegisterClass::Float => Some(self.vreg_width(reg, 8)),
            _ => self.vreg_widths.get(&reg).copied(),
        };
        self.vreg_class(dst) == self.vreg_class(src)
            && width(dst) == width(src)
            && self.vreg_vector_types.get(&dst) == self.vreg_vector_types.get(&src)
    }

    pub fn entry_block(&self) -> &MachineBlock {
        &self.blocks[0]
    }

    pub fn entry_block_mut(&mut self) -> &mut MachineBlock {
        &mut self.blocks[0]
    }
}

/// Complete lowered native module.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NativeModule {
    pub name: String,
    pub functions: Vec<MachineFunction>,
    pub data_sections: Vec<(String, Vec<u8>)>,
    pub tls_sections: Vec<(String, Vec<u8>)>,
    pub string_pool: Vec<String>,
    pub imports: Vec<String>,
    pub exports: Vec<String>,
}

impl NativeModule {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            functions: Vec::new(),
            data_sections: Vec::new(),
            tls_sections: Vec::new(),
            string_pool: Vec::new(),
            imports: Vec::new(),
            exports: Vec::new(),
        }
    }

    pub fn add_function(&mut self, mut func: MachineFunction) {
        func.split_side_exits();
        self.functions.push(func);
    }

    pub fn add_string(&mut self, s: impl Into<String>) -> usize {
        let str_val = s.into();
        if let Some(idx) = self.string_pool.iter().position(|x| x == &str_val) {
            idx
        } else {
            let idx = self.string_pool.len();
            self.string_pool.push(str_val);
            idx
        }
    }
}
