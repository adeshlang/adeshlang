//! Production Linear Scan Register Allocation, Exact Liveness, Spill/Reload Rewriting,
//! ABI Call-Clobber Safety, and Machine IR Verification.

use crate::fast_hash::{HashMap, HashSet};
use crate::machine_ir::{
    MachineFunction, MachineInstruction, MachineOperand, MachineRegister, MoveLocation,
    PhysicalRegister, RegisterClass, RegisterConstraint, VirtualRegister,
};

/// Value operands that need explicit reload/writeback rather than stack operands.
fn vector_operands_mut(
    inst: &mut MachineInstruction,
) -> Option<(&mut MachineOperand, &mut MachineOperand, usize)> {
    match inst {
        MachineInstruction::VectorAdd { dst, src, vec_type }
        | MachineInstruction::VectorSub { dst, src, vec_type }
        | MachineInstruction::VectorMul { dst, src, vec_type }
        | MachineInstruction::VectorDiv { dst, src, vec_type }
        | MachineInstruction::VectorAnd { dst, src, vec_type }
        | MachineInstruction::VectorOr { dst, src, vec_type }
        | MachineInstruction::VectorXor { dst, src, vec_type }
        | MachineInstruction::VectorLoad { dst, src, vec_type }
        | MachineInstruction::VectorStore { dst, src, vec_type }
        | MachineInstruction::VectorBroadcast { dst, src, vec_type }
        | MachineInstruction::VectorShuffle {
            dst, src, vec_type, ..
        }
        | MachineInstruction::VectorReduceAdd { dst, src, vec_type }
        | MachineInstruction::VectorMin { dst, src, vec_type }
        | MachineInstruction::VectorMax { dst, src, vec_type }
        | MachineInstruction::VectorCmp {
            dst, src, vec_type, ..
        }
        | MachineInstruction::VectorBlend {
            dst, src, vec_type, ..
        }
        | MachineInstruction::VectorSelect {
            dst, src, vec_type, ..
        }
        | MachineInstruction::VectorShiftLeft {
            dst, src, vec_type, ..
        }
        | MachineInstruction::VectorShiftRight {
            dst, src, vec_type, ..
        } => Some((dst, src, vec_type.total_bytes())),
        MachineInstruction::Load { dst, src, size }
        | MachineInstruction::Store { dst, src, size } => Some((dst, src, usize::from(*size))),
        _ => None,
    }
}

fn spill_widths(func: &MachineFunction) -> Result<HashMap<VirtualRegister, u8>, VerificationError> {
    let mut widths = HashMap::<VirtualRegister, u8>::default();
    for (&vreg, &bytes) in &func.vreg_widths {
        if bytes > 0 {
            widths
                .entry(vreg)
                .and_modify(|w| *w = (*w).max(bytes))
                .or_insert(bytes);
        }
    }
    for (vreg, class) in &func.vreg_classes {
        if *class == RegisterClass::Float {
            widths
                .entry(*vreg)
                .and_modify(|w| *w = (*w).max(8))
                .or_insert(8);
        }
    }
    let mut moves = Vec::new();
    for block in &func.blocks {
        for inst in &block.instructions {
            if let MachineInstruction::Move { dst, src } = inst {
                moves.push((dst.clone(), src.clone()));
            }
            if let MachineInstruction::ParallelMove { moves: parallel } = inst {
                for m in parallel {
                    for loc in [&m.dst, &m.src] {
                        if let MoveLocation::VirtualRegister(v) = loc {
                            let size = m.size;
                            widths
                                .entry(*v)
                                .and_modify(|w| *w = (*w).max(size))
                                .or_insert(size);
                        }
                    }
                }
            }
            let scalar_dst = matches!(inst, MachineInstruction::VectorReduceAdd { .. });
            let scalar_src = matches!(inst, MachineInstruction::VectorBroadcast { .. });
            if let Some((dst, src, size)) = vector_operands_mut(&mut inst.clone()) {
                let size = u8::try_from(size)
                    .map_err(|_| VerificationError::UnsupportedSpillWidth(size))?;
                for (op, scalar) in [(dst, scalar_dst), (src, scalar_src)] {
                    if !scalar && let MachineOperand::Register(MachineRegister::Virtual(v)) = op {
                        widths
                            .entry(*v)
                            .and_modify(|w| *w = (*w).max(size))
                            .or_insert(size);
                    }
                }
            }
        }
    }
    // Moves carry no width. Propagate vector widths through arbitrary copy chains.
    loop {
        let mut changed = false;
        for (dst, src) in &moves {
            if let (
                MachineOperand::Register(MachineRegister::Virtual(d)),
                MachineOperand::Register(MachineRegister::Virtual(s)),
            ) = (dst, src)
                && func.vreg_class(*d) == func.vreg_class(*s)
            {
                let Some(width) = [widths.get(d).copied(), widths.get(s).copied()]
                    .into_iter()
                    .flatten()
                    .max()
                else {
                    continue;
                };
                for v in [d, s] {
                    if widths.get(v).copied().is_none_or(|w| w < width) {
                        widths.insert(*v, width);
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    Ok(widths)
}

/// Target-specific physical register file and ABI information.
pub trait RegisterFile: Send + Sync {
    fn registers(&self) -> &[PhysicalRegister];
    fn allocatable(&self) -> &[PhysicalRegister];
    fn caller_saved(&self) -> &[PhysicalRegister];
    fn callee_saved(&self) -> &[PhysicalRegister];
    fn reserved(&self) -> &[PhysicalRegister];

    fn registers_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => self.registers(),
            RegisterClass::Float => &[],
        }
    }

    fn allocatable_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => self.allocatable(),
            RegisterClass::Float => &[],
        }
    }

    fn caller_saved_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => self.caller_saved(),
            RegisterClass::Float => &[],
        }
    }

    fn callee_saved_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => self.callee_saved(),
            RegisterClass::Float => &[],
        }
    }

    fn reserved_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        match class {
            RegisterClass::Gpr => self.reserved(),
            RegisterClass::Float => &[],
        }
    }

    /// A post-call reload must not overwrite the ABI result before its
    /// first use. Physical register numbers differ between targets.
    fn scalar_result_register(&self, class: RegisterClass) -> PhysicalRegister {
        match class {
            RegisterClass::Gpr => PhysicalRegister::gpr(0),
            RegisterClass::Float => PhysicalRegister::xmm(0),
        }
    }

    fn call_clobbers_for_class(&self, class: RegisterClass) -> &[PhysicalRegister] {
        self.caller_saved_for_class(class)
    }

    fn scratch_for_class(&self, class: RegisterClass) -> (PhysicalRegister, PhysicalRegister) {
        match class {
            RegisterClass::Gpr => (PhysicalRegister(10), PhysicalRegister(11)),
            RegisterClass::Float => (PhysicalRegister::xmm(15), PhysicalRegister::xmm(14)),
        }
    }

    /// Register that spilled-value addresses are based on when a
    /// `ParallelMove` operand refers to a stack slot. Defaults to x86-64 RBP.
    fn frame_pointer(&self) -> PhysicalRegister {
        PhysicalRegister(5)
    }

    fn scalar_slot_size(&self) -> u32 {
        8
    }

    /// Whether float arithmetic can read its second operand from the stack.
    fn has_float_memory_operands(&self) -> bool {
        false
    }
}

/// Segment of a live range defined as a half-open interval `[start, end)`.
/// An instruction at position `start` is the earliest point where the value is defined/live,
/// and `end` is the first instruction index where the value is no longer live.
/// Two intervals `[a, b)` and `[b, c)` do not overlap and can share physical registers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LiveSegment {
    pub start: usize,
    pub end: usize,
}

impl LiveSegment {
    pub fn new(start: usize, end: usize) -> Self {
        assert!(start <= end, "invalid live segment start > end");
        Self { start, end }
    }

    /// Checks if this half-open segment overlaps with another `[start, end)`.
    #[inline]
    pub fn overlaps(&self, other: &LiveSegment) -> bool {
        self.start < other.end && other.start < self.end
    }

    /// Checks if this segment covers the instruction position `pos`.
    #[inline]
    pub fn covers(&self, pos: usize) -> bool {
        self.start <= pos && pos < self.end
    }
}

/// Discontinuous Live Range composed of exact half-open segments `[start, end)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRange {
    pub vreg: VirtualRegister,
    pub class: RegisterClass,
    pub segments: Vec<LiveSegment>,
    pub use_positions: Vec<usize>,
    pub def_positions: Vec<usize>,
    pub assigned_reg: Option<PhysicalRegister>,
    pub spill_slot: Option<i32>,
    pub constraint: RegisterConstraint,
}

impl LiveRange {
    pub fn new(vreg: VirtualRegister, class: RegisterClass) -> Self {
        Self {
            vreg,
            class,
            segments: Vec::new(),
            use_positions: Vec::new(),
            def_positions: Vec::new(),
            assigned_reg: None,
            spill_slot: None,
            constraint: RegisterConstraint::Any,
        }
    }

    pub fn with_constraint(mut self, constraint: RegisterConstraint) -> Self {
        self.constraint = constraint;
        self
    }

    pub fn start(&self) -> usize {
        self.segments.first().map(|s| s.start).unwrap_or(0)
    }

    pub fn end(&self) -> usize {
        self.segments.last().map(|s| s.end).unwrap_or(0)
    }

    /// Adds a half-open segment `[start, end)`. Merges adjacent/overlapping segments.
    pub fn add_segment(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        self.segments.push(LiveSegment::new(start, end));
        self.segments.sort_by_key(|s| s.start);
        let mut merged: Vec<LiveSegment> = Vec::new();
        for seg in self.segments.drain(..) {
            if let Some(last) = merged.last_mut()
                && seg.start <= last.end
            {
                last.end = last.end.max(seg.end);
                continue;
            }
            merged.push(seg);
        }
        self.segments = merged;
    }

    /// Tests if this LiveRange overlaps with another LiveRange under half-open interval semantics.
    pub fn overlaps(&self, other: &LiveRange) -> bool {
        for s1 in &self.segments {
            for s2 in &other.segments {
                if s1.overlaps(s2) {
                    return true;
                }
            }
        }
        false
    }

    /// Tests if this LiveRange covers instruction position `pos`.
    pub fn covers(&self, pos: usize) -> bool {
        self.segments.iter().any(|s| s.covers(pos))
    }
}

pub type LiveInterval = LiveRange;

/// Registers in ascending order. The sets of live registers are small, and
/// there are two of them for every block and one for every instruction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegisterSet(Vec<MachineRegister>);

impl RegisterSet {
    pub fn contains(&self, reg: &MachineRegister) -> bool {
        self.0.binary_search(reg).is_ok()
    }

    pub fn insert(&mut self, reg: MachineRegister) -> bool {
        let place = self.0.binary_search(&reg);
        if let Err(place) = place {
            self.0.insert(place, reg);
        }
        place.is_err()
    }

    pub fn remove(&mut self, reg: &MachineRegister) -> bool {
        let place = self.0.binary_search(reg);
        if let Ok(place) = place {
            self.0.remove(place);
        }
        place.is_ok()
    }

    pub fn iter(&self) -> std::slice::Iter<'_, MachineRegister> {
        self.0.iter()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Add what is in `other` but not in `except`. Returns whether that was
    /// anything new.
    fn add_all(&mut self, other: &Self, except: &Self) -> bool {
        let before = self.0.len();
        let mut merged = Vec::with_capacity(before + other.0.len());
        let mut own = self.0.iter().copied().peekable();
        for &reg in &other.0 {
            while let Some(smaller) = own.next_if(|next| *next < reg) {
                merged.push(smaller);
            }
            if own.next_if_eq(&reg).is_some() || !except.contains(&reg) {
                merged.push(reg);
            }
        }
        merged.extend(own);
        self.0 = merged;
        self.0.len() != before
    }
}

impl<'a> IntoIterator for &'a RegisterSet {
    type Item = &'a MachineRegister;
    type IntoIter = std::slice::Iter<'a, MachineRegister>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Exact instruction-level and block-level liveness analysis.
pub struct LivenessAnalysis {
    pub block_uses: HashMap<u32, RegisterSet>,
    pub block_defs: HashMap<u32, RegisterSet>,
    pub live_in: HashMap<u32, RegisterSet>,
    pub live_out: HashMap<u32, RegisterSet>,
    pub block_ranges: HashMap<u32, (usize, usize)>,
    pub live_after: Vec<RegisterSet>,
    pub total_instructions: usize,
}

impl LivenessAnalysis {
    /// Computes CFG, block-level fixed-point liveness, and the registers that
    /// are live after every machine instruction.
    pub fn compute(func: &mut MachineFunction) -> Self {
        func.rebuild_cfg();

        let mut block_uses = HashMap::default();
        let mut block_defs = HashMap::default();
        let mut block_ranges = HashMap::default();
        let mut total_instructions = 0;

        for block in &func.blocks {
            let mut uses = RegisterSet::default();
            let mut defs = RegisterSet::default();
            for inst in &block.instructions {
                for reg in inst.uses() {
                    if !defs.contains(&reg) {
                        uses.insert(reg);
                    }
                }
                for reg in inst.defs() {
                    defs.insert(reg);
                }
            }
            let start = total_instructions;
            total_instructions += block.instructions.len();
            block_ranges.insert(block.id, (start, total_instructions));
            block_uses.insert(block.id, uses);
            block_defs.insert(block.id, defs);
        }

        // Block-level fixed point iteration. The sets only grow, so a block
        // needs another look only when more is live after it.
        let mut live_in = block_uses.clone();
        let mut live_out: HashMap<u32, RegisterSet> = func
            .blocks
            .iter()
            .map(|block| (block.id, RegisterSet::default()))
            .collect();
        let none = RegisterSet::default();
        let mut changed = true;
        while changed {
            changed = false;
            for block in func.blocks.iter().rev() {
                let out = live_out.get_mut(&block.id).unwrap();
                let mut grown = false;
                for successor in &block.successors {
                    if let Some(needed) = live_in.get(successor) {
                        grown |= out.add_all(needed, &none);
                    }
                }
                if grown {
                    let before = live_in.get_mut(&block.id).unwrap();
                    changed |= before.add_all(out, &block_defs[&block.id]);
                }
            }
        }

        // live_after(I) = what I+1 uses, and what is live after it unless I+1
        // defines it.
        let mut live_after = vec![RegisterSet::default(); total_instructions];
        for block in &func.blocks {
            let (start, _) = block_ranges[&block.id];
            let mut live = live_out[&block.id].clone();
            for (local, inst) in block.instructions.iter().enumerate().rev() {
                live_after[start + local].clone_from(&live);
                for reg in inst.defs() {
                    live.remove(&reg);
                }
                for reg in inst.uses() {
                    live.insert(reg);
                }
            }
        }

        Self {
            block_uses,
            block_defs,
            live_in,
            live_out,
            block_ranges,
            live_after,
            total_instructions,
        }
    }

    /// The number that instruction `local` of a block has in the function.
    pub fn instruction_index(&self, block: u32, local: usize) -> Option<usize> {
        let (start, end) = *self.block_ranges.get(&block)?;
        Some(start + local).filter(|index| *index < end)
    }

    /// Builds precise discontinuous `LiveRange`s for all virtual registers.
    pub fn build_live_ranges(&self, func: &MachineFunction) -> Vec<LiveRange> {
        let mut range_map: HashMap<VirtualRegister, LiveRange> = HashMap::default();

        for block in &func.blocks {
            let &(b_start, b_end) = self.block_ranges.get(&block.id).unwrap();

            // Track the active live interval end point for each virtual register in this block
            let mut active_end: HashMap<VirtualRegister, usize> = HashMap::default();

            for &reg in &self.live_out[&block.id] {
                if let MachineRegister::Virtual(v) = reg {
                    active_end.insert(v, b_end);
                }
            }

            for local_idx in (0..block.instructions.len()).rev() {
                let inst_idx = b_start + local_idx;
                let inst = &block.instructions[local_idx];

                for d in inst.defs() {
                    if let MachineRegister::Virtual(v) = d {
                        let class = func.vreg_class(v);
                        let lr = range_map
                            .entry(v)
                            .or_insert_with(|| LiveRange::new(v, class));
                        lr.def_positions.push(inst_idx);

                        if let Some(end_pos) = active_end.remove(&v) {
                            lr.add_segment(inst_idx, end_pos);
                        } else {
                            // Dead definition: live during instruction inst_idx only
                            lr.add_segment(inst_idx, inst_idx + 1);
                        }
                    }
                }

                for u in inst.uses() {
                    if let MachineRegister::Virtual(v) = u {
                        let class = func.vreg_class(v);
                        let lr = range_map
                            .entry(v)
                            .or_insert_with(|| LiveRange::new(v, class));
                        lr.use_positions.push(inst_idx);

                        active_end.entry(v).or_insert_with(|| inst_idx + 1);
                    }
                }
            }

            // Any variable still live up to the block entry starts at b_start
            for (v, end_pos) in active_end {
                let class = func.vreg_class(v);
                let lr = range_map
                    .entry(v)
                    .or_insert_with(|| LiveRange::new(v, class));
                lr.add_segment(b_start, end_pos);
            }
        }

        let mut ranges: Vec<LiveRange> = range_map.into_values().collect();
        ranges.sort_by_key(|r| r.start());
        ranges
    }

    /// Whether a landing pad that calls in `block` can leave for needs `vreg`.
    /// Only memory and callee-saved registers keep a value on that path:
    /// nothing that follows the call runs.
    fn is_live_on_unwind(
        &self,
        func: &MachineFunction,
        block: &crate::machine_ir::MachineBlock,
        vreg: VirtualRegister,
    ) -> bool {
        block
            .eh_landing_pad
            .as_ref()
            .and_then(|label| func.blocks.iter().find(|b| b.label == *label))
            .and_then(|pad| self.live_in.get(&pad.id))
            .is_some_and(|live| live.contains(&MachineRegister::Virtual(vreg)))
    }

    pub fn live_after_inst(&self, inst_idx: usize) -> Option<&RegisterSet> {
        self.live_after.get(inst_idx)
    }
}

/// Dedicated Spill Slot Manager tracking slot alignment, width, and non-overlapping lifetime reuse.
pub struct SpillSlotManager {
    slots: Vec<SpillSlotInfo>,
    minimum_slot_size: u32,
}

#[derive(Debug, Clone)]
pub struct SpillSlotInfo {
    pub offset: i32,
    pub size: u32,
    pub alignment: u32,
    pub class: RegisterClass,
    pub segments: Vec<LiveSegment>,
}

impl Default for SpillSlotManager {
    fn default() -> Self {
        Self::new()
    }
}

impl SpillSlotManager {
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            minimum_slot_size: 8,
        }
    }

    pub fn with_minimum_slot_size(minimum_slot_size: u32) -> Self {
        Self {
            slots: Vec::new(),
            minimum_slot_size,
        }
    }

    /// Allocates or reuses a stack spill slot for a value with given class, size, alignment,
    /// and live segments. Reuses slots when all existing segments on that slot do not overlap.
    pub fn allocate_slot(
        &mut self,
        class: RegisterClass,
        size: u32,
        alignment: u32,
        live_segments: &[LiveSegment],
        locals_end: i32,
    ) -> i32 {
        for slot in &mut self.slots {
            if slot.class == class && slot.size >= size && slot.alignment >= alignment {
                let overlaps = slot
                    .segments
                    .iter()
                    .any(|s1| live_segments.iter().any(|s2| s1.overlaps(s2)));
                if !overlaps {
                    slot.segments.extend_from_slice(live_segments);
                    return slot.offset;
                }
            }
        }

        let current_min = self
            .slots
            .iter()
            .map(|s| s.offset)
            .min()
            .unwrap_or(-locals_end);

        let align = (alignment.max(self.minimum_slot_size)) as i32;
        let mut offset = current_min - (size.max(self.minimum_slot_size) as i32);
        while (-offset) % align != 0 {
            offset -= 1;
        }

        self.slots.push(SpillSlotInfo {
            offset,
            size: size.max(self.minimum_slot_size),
            alignment: align as u32,
            class,
            segments: live_segments.to_vec(),
        });

        offset
    }

    pub fn slot_size(&self, offset: i32) -> Option<u32> {
        self.slots
            .iter()
            .find(|s| s.offset == offset)
            .map(|s| s.size)
    }

    pub fn slots(&self) -> &[SpillSlotInfo] {
        &self.slots
    }
}

/// Register Allocation Result.
pub struct AllocationResult {
    pub vreg_map: HashMap<VirtualRegister, PhysicalRegister>,
    pub spill_map: HashMap<VirtualRegister, i32>,
    pub spill_size_map: HashMap<VirtualRegister, u8>,
    pub total_spill_bytes: u32,
    pub vector_spills: usize,
    pub scalar_spills: usize,
    pub used_callee_saved: HashSet<PhysicalRegister>,
}

/// Detailed diagnostics for post-allocation Machine IR verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerificationError {
    UnresolvedVirtualRegister {
        vreg: VirtualRegister,
        inst_index: usize,
    },
    RegisterClassMismatch {
        vreg: VirtualRegister,
        expected: RegisterClass,
        found: RegisterClass,
    },
    ReservedRegisterAllocated(PhysicalRegister),
    LiveRangeInterference {
        reg: PhysicalRegister,
        v1: VirtualRegister,
        v2: VirtualRegister,
    },
    CallerSavedLiveAcrossCall {
        reg: PhysicalRegister,
        vreg: VirtualRegister,
        call_idx: usize,
    },
    InvalidSpillOffset(i32),
    UnsupportedSpillWidth(usize),
    InvalidSpillAlignment {
        offset: i32,
        alignment: u32,
    },
    CalleeSavedUnpreserved(PhysicalRegister),
    ExplicitRegisterConflict {
        reg: PhysicalRegister,
        vreg: VirtualRegister,
    },
}

impl std::fmt::Display for VerificationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VerificationError::UnresolvedVirtualRegister { vreg, inst_index } => {
                write!(
                    f,
                    "AllocationVerifier: Unresolved virtual register v{} at instruction {}",
                    vreg.0, inst_index
                )
            }
            VerificationError::RegisterClassMismatch {
                vreg,
                expected,
                found,
            } => {
                write!(
                    f,
                    "AllocationVerifier: Register class mismatch for v{}: expected {:?}, found {:?}",
                    vreg.0, expected, found
                )
            }
            VerificationError::ReservedRegisterAllocated(reg) => {
                write!(
                    f,
                    "AllocationVerifier: Reserved physical register {} was illegally allocated",
                    reg.0
                )
            }
            VerificationError::LiveRangeInterference { reg, v1, v2 } => {
                write!(
                    f,
                    "AllocationVerifier: Overlapping live ranges for v{} and v{} assigned to same register {}",
                    v1.0, v2.0, reg.0
                )
            }
            VerificationError::CallerSavedLiveAcrossCall {
                reg,
                vreg,
                call_idx,
            } => {
                write!(
                    f,
                    "AllocationVerifier: Caller-saved register {} assigned to v{} is live across call at instruction {}",
                    reg.0, vreg.0, call_idx
                )
            }
            VerificationError::InvalidSpillOffset(offset) => {
                write!(f, "AllocationVerifier: Invalid spill offset {}", offset)
            }
            VerificationError::UnsupportedSpillWidth(size) => {
                write!(
                    f,
                    "AllocationVerifier: Unsupported spill width {size} bytes"
                )
            }
            VerificationError::InvalidSpillAlignment { offset, alignment } => {
                write!(
                    f,
                    "AllocationVerifier: Spill offset {} violates required alignment {}",
                    offset, alignment
                )
            }
            VerificationError::ExplicitRegisterConflict { reg, vreg } => write!(
                f,
                "AllocationVerifier: {vreg:?} is live in {reg:?} while the code writes that register"
            ),
            VerificationError::CalleeSavedUnpreserved(reg) => {
                write!(
                    f,
                    "AllocationVerifier: Callee-saved register {} used but not recorded for preservation",
                    reg.0
                )
            }
        }
    }
}

/// The registers that each virtual register is copied from or to.
fn copy_partners(func: &MachineFunction) -> HashMap<VirtualRegister, Vec<MachineRegister>> {
    let mut partners: HashMap<VirtualRegister, Vec<MachineRegister>> = HashMap::default();
    for inst in func.blocks.iter().flat_map(|block| &block.instructions) {
        if let MachineInstruction::Move {
            dst: MachineOperand::Register(dst),
            src: MachineOperand::Register(src),
        } = inst
        {
            for (reg, partner) in [(dst, src), (src, dst)] {
                if let MachineRegister::Virtual(reg) = reg {
                    partners.entry(*reg).or_default().push(*partner);
                }
            }
        }
    }
    partners
}

/// Physical registers that each virtual register must stay out of, because the
/// code names them explicitly while the virtual register is live: argument and
/// result moves, which inlining also leaves behind without their call.
///
/// A call's own clobbers are handled separately. So are the argument moves in
/// front of it, for a value that is not used before the call returns: it is
/// saved at its definition and reloaded after the call.
fn explicit_register_conflicts(
    func: &MachineFunction,
    liveness: &LivenessAnalysis,
    reg_file: &dyn RegisterFile,
) -> HashMap<VirtualRegister, HashSet<PhysicalRegister>> {
    let allocatable: HashSet<PhysicalRegister> = [RegisterClass::Gpr, RegisterClass::Float]
        .into_iter()
        .flat_map(|class| reg_file.allocatable_for_class(class).iter().copied())
        .collect();
    let physical = |reg: &MachineRegister| match reg {
        MachineRegister::Physical(p) if allocatable.contains(p) => Some(*p),
        _ => None,
    };
    let virtual_reg = |reg: &MachineRegister| match reg {
        MachineRegister::Virtual(v) => Some(*v),
        MachineRegister::Physical(_) => None,
    };
    let mut conflicts: HashMap<VirtualRegister, HashSet<PhysicalRegister>> = HashMap::default();
    for block in &func.blocks {
        let (start, _) = liveness.block_ranges[&block.id];
        for (local, inst) in block.instructions.iter().enumerate() {
            let live_after = &liveness.live_after[start + local];
            let defs = inst.defs();
            for v in defs.iter().filter_map(virtual_reg) {
                let held = live_after.iter().filter_map(physical);
                conflicts.entry(v).or_default().extend(held);
            }
            let written: Vec<PhysicalRegister> = defs.iter().filter_map(physical).collect();
            if written.is_empty() || matches!(inst, MachineInstruction::Call { .. }) {
                continue;
            }
            let rest = &block.instructions[local + 1..];
            let next_call = rest
                .iter()
                .position(|i| matches!(i, MachineInstruction::Call { .. }));
            for v in live_after.iter().filter_map(virtual_reg) {
                let reg = MachineRegister::Virtual(v);
                let reloaded = next_call.is_some_and(|call| {
                    liveness.live_after[start + local + 1 + call].contains(&reg)
                        && !rest[..=call]
                            .iter()
                            .any(|i| i.uses().contains(&reg) || i.defs().contains(&reg))
                });
                if !reloaded {
                    conflicts
                        .entry(v)
                        .or_default()
                        .extend(written.iter().copied());
                }
            }
        }
    }
    conflicts
}

/// Comprehensive Post-Allocation Machine IR Verifier.
pub struct AllocationVerifier;

impl AllocationVerifier {
    #[allow(clippy::too_many_arguments)]
    pub fn verify(
        func: &MachineFunction,
        vreg_map: &HashMap<VirtualRegister, PhysicalRegister>,
        spill_map: &HashMap<VirtualRegister, i32>,
        used_callee_saved: &HashSet<PhysicalRegister>,
        intervals: &[LiveInterval],
        call_indices: &[usize],
        preserved_calls: &HashSet<(VirtualRegister, usize)>,
        explicit_conflicts: &HashMap<VirtualRegister, HashSet<PhysicalRegister>>,
        reg_file: &dyn RegisterFile,
    ) -> Result<(), VerificationError> {
        let reserved_gpr: HashSet<PhysicalRegister> = reg_file
            .reserved_for_class(RegisterClass::Gpr)
            .iter()
            .copied()
            .collect();
        let reserved_fp: HashSet<PhysicalRegister> = reg_file
            .reserved_for_class(RegisterClass::Float)
            .iter()
            .copied()
            .collect();

        // 1. Verify that reserved registers are never allocated and all vregs are accounted for
        for (&v, &p) in vreg_map {
            if reserved_gpr.contains(&p) || reserved_fp.contains(&p) {
                return Err(VerificationError::ReservedRegisterAllocated(p));
            }
            if explicit_conflicts.get(&v).is_some_and(|c| c.contains(&p)) {
                return Err(VerificationError::ExplicitRegisterConflict { reg: p, vreg: v });
            }
            let expected = func.vreg_class(v);
            let found = if reg_file
                .allocatable_for_class(RegisterClass::Float)
                .contains(&p)
            {
                RegisterClass::Float
            } else {
                RegisterClass::Gpr
            };
            if expected != found {
                return Err(VerificationError::RegisterClassMismatch {
                    vreg: v,
                    expected,
                    found,
                });
            }
        }

        for r in intervals {
            if !vreg_map.contains_key(&r.vreg) && !spill_map.contains_key(&r.vreg) {
                return Err(VerificationError::UnresolvedVirtualRegister {
                    vreg: r.vreg,
                    inst_index: r.start(),
                });
            }
        }

        // 2. Verify interference: overlapping intervals must not share physical registers
        for i in 0..intervals.len() {
            for j in (i + 1)..intervals.len() {
                let r1 = &intervals[i];
                let r2 = &intervals[j];
                if let (Some(p1), Some(p2)) = (r1.assigned_reg, r2.assigned_reg)
                    && p1 == p2
                    && r1.overlaps(r2)
                {
                    return Err(VerificationError::LiveRangeInterference {
                        reg: p1,
                        v1: r1.vreg,
                        v2: r2.vreg,
                    });
                }
            }
        }

        // 3. Verify call safety: caller-saved registers cannot cross calls
        for r in intervals {
            if let Some(p) = r.assigned_reg {
                let is_caller_saved = reg_file.caller_saved_for_class(r.class).contains(&p);
                if is_caller_saved {
                    for &c in call_indices {
                        if r.covers(c) && !preserved_calls.contains(&(r.vreg, c)) {
                            return Err(VerificationError::CallerSavedLiveAcrossCall {
                                reg: p,
                                vreg: r.vreg,
                                call_idx: c,
                            });
                        }
                    }
                }
                let is_callee_saved = reg_file.callee_saved_for_class(r.class).contains(&p);
                if is_callee_saved && !used_callee_saved.contains(&p) {
                    return Err(VerificationError::CalleeSavedUnpreserved(p));
                }
            }
        }

        // 4. Verify that rewritten instructions contain no virtual registers
        let mut inst_idx = 0;
        for block in &func.blocks {
            for inst in &block.instructions {
                for u in inst.uses() {
                    if let MachineRegister::Virtual(v) = u {
                        return Err(VerificationError::UnresolvedVirtualRegister {
                            vreg: v,
                            inst_index: inst_idx,
                        });
                    }
                }
                for d in inst.defs() {
                    if let MachineRegister::Virtual(v) = d {
                        return Err(VerificationError::UnresolvedVirtualRegister {
                            vreg: v,
                            inst_index: inst_idx,
                        });
                    }
                }
                inst_idx += 1;
            }
        }

        Ok(())
    }
}

/// Systematic Spill and Reload Rewriter for Machine IR.
/// Rewrites spilled virtual registers into real physical scratch-register loads and stores.
pub struct SpillRewriter<'a> {
    reg_file: &'a dyn RegisterFile,
    vreg_map: &'a HashMap<VirtualRegister, PhysicalRegister>,
    spill_map: &'a HashMap<VirtualRegister, i32>,
    spill_size_map: &'a HashMap<VirtualRegister, u8>,
    vreg_classes: HashMap<VirtualRegister, RegisterClass>,
    frame_pointer: PhysicalRegister,
    scalar_slot_size: u8,
    has_float_memory_operands: bool,
    /// Whether the instruction being rewritten sits where the flags are in use.
    flags_in_use: std::cell::Cell<bool>,
}

impl<'a> SpillRewriter<'a> {
    pub fn new(
        reg_file: &'a dyn RegisterFile,
        vreg_map: &'a HashMap<VirtualRegister, PhysicalRegister>,
        spill_map: &'a HashMap<VirtualRegister, i32>,
        spill_size_map: &'a HashMap<VirtualRegister, u8>,
    ) -> Self {
        Self {
            reg_file,
            vreg_map,
            spill_map,
            spill_size_map,
            vreg_classes: HashMap::default(),
            frame_pointer: reg_file.frame_pointer(),
            scalar_slot_size: reg_file.scalar_slot_size().min(u8::MAX as u32) as u8,
            has_float_memory_operands: reg_file.has_float_memory_operands(),
            flags_in_use: std::cell::Cell::new(false),
        }
    }

    fn phys_op(reg: PhysicalRegister) -> MachineOperand {
        MachineOperand::Register(MachineRegister::Physical(reg))
    }

    fn stack_op(offset: i32) -> MachineOperand {
        MachineOperand::StackSlot(offset)
    }

    pub fn rewrite_function(&self, func: &mut MachineFunction) {
        let rewriter = Self {
            reg_file: self.reg_file,
            vreg_map: self.vreg_map,
            spill_map: self.spill_map,
            spill_size_map: self.spill_size_map,
            vreg_classes: func.vreg_classes.clone(),
            frame_pointer: self.frame_pointer,
            scalar_slot_size: self.scalar_slot_size,
            has_float_memory_operands: self.has_float_memory_operands,
            flags_in_use: std::cell::Cell::new(false),
        };
        let flags_live_after = func.flags_live_after();
        let (gpr_s1, gpr_s2) = self.reg_file.scratch_for_class(RegisterClass::Gpr);
        let (fp_s1, fp_s2) = self.reg_file.scratch_for_class(RegisterClass::Float);

        for (block, flags_live_after) in func.blocks.iter_mut().zip(flags_live_after) {
            let mut rewritten: Vec<MachineInstruction> =
                Vec::with_capacity(block.instructions.len() * 2);

            for (inst, live_after) in block.instructions.drain(..).zip(flags_live_after) {
                rewriter
                    .flags_in_use
                    .set(inst.reads_flags() || (live_after && !inst.overwrites_flags()));
                rewriter.rewrite_instruction(inst, &mut rewritten, gpr_s1, gpr_s2, fp_s1, fp_s2);
            }

            block.instructions = rewritten;
        }
    }

    fn rewrite_instruction(
        &self,
        mut inst: MachineInstruction,
        out: &mut Vec<MachineInstruction>,
        gpr_s1: PhysicalRegister,
        gpr_s2: PhysicalRegister,
        fp_s1: PhysicalRegister,
        fp_s2: PhysicalRegister,
    ) {
        // Vector operations require real registers on both backends. Keep the
        // two scratch values distinct and write every spilled definition back.
        let reads_dst = !matches!(
            inst,
            MachineInstruction::VectorLoad { .. }
                | MachineInstruction::VectorBroadcast { .. }
                | MachineInstruction::VectorReduceAdd { .. }
                | MachineInstruction::Load { .. }
        );
        let writes_dst = !matches!(
            inst,
            MachineInstruction::VectorStore { .. } | MachineInstruction::Store { .. }
        );
        if let MachineInstruction::VectorSelect {
            mut dst,
            mut src,
            mut mask,
            vec_type,
        } = inst
        {
            let dst_spill = self.get_spill(&dst);
            let src_spill = self.get_spill(&src);
            let mask_spill = self.get_spill(&mask);
            // Fail loudly rather than silently clobbering `fp_s2` if both `src`
            // and `mask` are simultaneously spilled on a 2-scratch target.
            assert!(
                !(src_spill.is_some() && mask_spill.is_some()),
                "VectorSelect simultaneous src+mask spill requires a 3rd FP scratch register"
            );
            self.reload_value(&mut src, gpr_s2, fp_s2, out);
            self.reload_value(&mut mask, gpr_s2, fp_s2, out);
            self.reload_value(&mut dst, gpr_s1, fp_s1, out);
            out.push(MachineInstruction::VectorSelect {
                dst,
                src,
                mask,
                vec_type,
            });
            if let Some((slot, size, class)) = dst_spill {
                out.push(MachineInstruction::Store {
                    dst: Self::stack_op(slot),
                    src: Self::phys_op(if class == RegisterClass::Float {
                        fp_s1
                    } else {
                        gpr_s1
                    }),
                    size,
                });
            }
            return;
        }
        if let Some((dst, src, _)) = vector_operands_mut(&mut inst) {
            let dst_spill = self.get_spill(dst);
            self.reload_value(src, gpr_s2, fp_s2, out);
            if reads_dst {
                self.reload_value(dst, gpr_s1, fp_s1, out);
            } else if let Some((_, _, class)) = dst_spill {
                *dst = Self::phys_op(if class == RegisterClass::Float {
                    fp_s1
                } else {
                    gpr_s1
                });
            } else {
                self.rewrite_operand(dst, gpr_s1, fp_s1, out);
            }
            out.push(inst);
            if writes_dst && let Some((slot, size, class)) = dst_spill {
                out.push(MachineInstruction::Store {
                    dst: Self::stack_op(slot),
                    src: Self::phys_op(if class == RegisterClass::Float {
                        fp_s1
                    } else {
                        gpr_s1
                    }),
                    size,
                });
            }
            return;
        }
        match inst {
            MachineInstruction::Move { mut dst, mut src } => {
                let src_spill = self.get_spill(&src);
                let dst_spill = self.get_spill(&dst);

                match (dst_spill, src_spill) {
                    (Some((dst_slot, dst_size, dst_class)), Some((src_slot, src_size, _))) => {
                        let scratch = if dst_class == RegisterClass::Float {
                            fp_s1
                        } else {
                            gpr_s1
                        };
                        out.push(MachineInstruction::Load {
                            dst: Self::phys_op(scratch),
                            src: Self::stack_op(src_slot),
                            size: src_size,
                        });
                        out.push(MachineInstruction::Store {
                            dst: Self::stack_op(dst_slot),
                            src: Self::phys_op(scratch),
                            size: dst_size,
                        });
                    }
                    (Some((dst_slot, dst_size, dst_class)), None) => {
                        self.rewrite_operand(&mut src, gpr_s2, fp_s2, out);
                        if let MachineOperand::Register(MachineRegister::Physical(p)) = src {
                            out.push(MachineInstruction::Store {
                                dst: Self::stack_op(dst_slot),
                                src: Self::phys_op(p),
                                size: dst_size,
                            });
                        } else {
                            let scratch = if dst_class == RegisterClass::Float {
                                fp_s1
                            } else {
                                gpr_s1
                            };
                            out.push(MachineInstruction::Move {
                                dst: Self::phys_op(scratch),
                                src,
                            });
                            out.push(MachineInstruction::Store {
                                dst: Self::stack_op(dst_slot),
                                src: Self::phys_op(scratch),
                                size: dst_size,
                            });
                        }
                    }
                    (None, Some((src_slot, src_size, _))) => {
                        self.rewrite_operand(&mut dst, gpr_s1, fp_s1, out);
                        if let MachineOperand::Register(MachineRegister::Physical(p)) = dst {
                            out.push(MachineInstruction::Load {
                                dst: Self::phys_op(p),
                                src: Self::stack_op(src_slot),
                                size: src_size,
                            });
                        } else {
                            out.push(MachineInstruction::Load {
                                dst: Self::phys_op(gpr_s1),
                                src: Self::stack_op(src_slot),
                                size: src_size,
                            });
                            out.push(MachineInstruction::Store {
                                dst,
                                src: Self::phys_op(gpr_s1),
                                size: src_size,
                            });
                        }
                    }
                    (None, None) => {
                        self.rewrite_operand(&mut src, gpr_s2, fp_s2, out);
                        self.rewrite_operand(&mut dst, gpr_s1, fp_s1, out);
                        out.push(MachineInstruction::Move { dst, src });
                    }
                }
            }

            MachineInstruction::Add { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::Add { dst: d, src: s }
                });
            }
            MachineInstruction::AddWithCarry { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::AddWithCarry { dst: d, src: s }
                });
            }
            MachineInstruction::Sub { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::Sub { dst: d, src: s }
                });
            }
            MachineInstruction::SubWithBorrow { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::SubWithBorrow { dst: d, src: s }
                });
            }
            MachineInstruction::Mul { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::Mul { dst: d, src: s }
                });
            }
            // Spill code is made of loads and stores, which keep the flags.
            MachineInstruction::CMov { dst, src, cc } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::CMov { dst: d, src: s, cc }
                });
            }
            MachineInstruction::UMulHigh { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::UMulHigh { dst: d, src: s }
                });
            }
            MachineInstruction::Div { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::Div { dst: d, src: s }
                });
            }
            MachineInstruction::UDiv { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::UDiv { dst: d, src: s }
                });
            }
            MachineInstruction::Mod { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::Mod { dst: d, src: s }
                });
            }
            MachineInstruction::UMod { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::UMod { dst: d, src: s }
                });
            }
            MachineInstruction::And { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::And { dst: d, src: s }
                });
            }
            MachineInstruction::Or { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::Or { dst: d, src: s }
                });
            }
            MachineInstruction::Xor { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::Xor { dst: d, src: s }
                });
            }
            MachineInstruction::Shl { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::Shl { dst: d, src: s }
                });
            }
            MachineInstruction::Shr { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::Shr { dst: d, src: s }
                });
            }
            MachineInstruction::Sar { dst, src } => {
                self.rewrite_gpr_binop(dst, src, out, gpr_s1, gpr_s2, fp_s2, |d, s| {
                    MachineInstruction::Sar { dst: d, src: s }
                });
            }

            MachineInstruction::FAdd { dst, src, size } => {
                self.rewrite_fp_binop(dst, src, size, out, fp_s1, fp_s2, gpr_s2, |d, s, sz| {
                    MachineInstruction::FAdd {
                        dst: d,
                        src: s,
                        size: sz,
                    }
                });
            }
            MachineInstruction::FSub { dst, src, size } => {
                self.rewrite_fp_binop(dst, src, size, out, fp_s1, fp_s2, gpr_s2, |d, s, sz| {
                    MachineInstruction::FSub {
                        dst: d,
                        src: s,
                        size: sz,
                    }
                });
            }
            MachineInstruction::FMul { dst, src, size } => {
                self.rewrite_fp_binop(dst, src, size, out, fp_s1, fp_s2, gpr_s2, |d, s, sz| {
                    MachineInstruction::FMul {
                        dst: d,
                        src: s,
                        size: sz,
                    }
                });
            }
            MachineInstruction::FDiv { dst, src, size } => {
                self.rewrite_fp_binop(dst, src, size, out, fp_s1, fp_s2, gpr_s2, |d, s, sz| {
                    MachineInstruction::FDiv {
                        dst: d,
                        src: s,
                        size: sz,
                    }
                });
            }

            MachineInstruction::Compare { lhs, rhs } => {
                self.rewrite_cmp(lhs, rhs, out, gpr_s1, gpr_s2, fp_s2, |l, r| {
                    MachineInstruction::Compare { lhs: l, rhs: r }
                });
            }
            MachineInstruction::CompareWithBorrow { lhs, rhs } => {
                self.rewrite_cmp(lhs, rhs, out, gpr_s1, gpr_s2, fp_s2, |l, r| {
                    MachineInstruction::CompareWithBorrow { lhs: l, rhs: r }
                });
            }
            MachineInstruction::Test { lhs, rhs } => {
                self.rewrite_cmp(lhs, rhs, out, gpr_s1, gpr_s2, fp_s2, |l, r| {
                    MachineInstruction::Test { lhs: l, rhs: r }
                });
            }

            MachineInstruction::FCmp {
                mut lhs,
                mut rhs,
                size,
            } => {
                let lhs_spill = self.get_spill(&lhs);
                let rhs_spill = self.get_spill(&rhs);

                match (lhs_spill, rhs_spill) {
                    (Some((l_slot, l_sz, _)), Some((r_slot, r_sz, _))) => {
                        out.push(MachineInstruction::Load {
                            dst: Self::phys_op(fp_s1),
                            src: Self::stack_op(l_slot),
                            size: l_sz,
                        });
                        out.push(MachineInstruction::Load {
                            dst: Self::phys_op(fp_s2),
                            src: Self::stack_op(r_slot),
                            size: r_sz,
                        });
                        out.push(MachineInstruction::FCmp {
                            lhs: Self::phys_op(fp_s1),
                            rhs: Self::phys_op(fp_s2),
                            size,
                        });
                    }
                    (Some((l_slot, l_sz, _)), None) => {
                        out.push(MachineInstruction::Load {
                            dst: Self::phys_op(fp_s1),
                            src: Self::stack_op(l_slot),
                            size: l_sz,
                        });
                        self.rewrite_operand(&mut rhs, gpr_s2, fp_s2, out);
                        out.push(MachineInstruction::FCmp {
                            lhs: Self::phys_op(fp_s1),
                            rhs,
                            size,
                        });
                    }
                    (None, Some((r_slot, r_sz, _))) => {
                        self.rewrite_operand(&mut lhs, gpr_s1, fp_s1, out);
                        out.push(MachineInstruction::Load {
                            dst: Self::phys_op(fp_s2),
                            src: Self::stack_op(r_slot),
                            size: r_sz,
                        });
                        out.push(MachineInstruction::FCmp {
                            lhs,
                            rhs: Self::phys_op(fp_s2),
                            size,
                        });
                    }
                    (None, None) => {
                        self.rewrite_operand(&mut lhs, gpr_s1, fp_s1, out);
                        self.rewrite_operand(&mut rhs, gpr_s2, fp_s2, out);
                        out.push(MachineInstruction::FCmp { lhs, rhs, size });
                    }
                }
            }

            MachineInstruction::Neg { dst } => {
                self.rewrite_unop(dst, out, gpr_s1, fp_s1, |d| MachineInstruction::Neg {
                    dst: d,
                });
            }
            MachineInstruction::Not { dst } => {
                self.rewrite_unop(dst, out, gpr_s1, fp_s1, |d| MachineInstruction::Not {
                    dst: d,
                });
            }

            MachineInstruction::FNeg { mut dst, size } => {
                if let Some((slot, sz, _)) = self.get_spill(&dst) {
                    out.push(MachineInstruction::Load {
                        dst: Self::phys_op(fp_s1),
                        src: Self::stack_op(slot),
                        size: sz,
                    });
                    out.push(MachineInstruction::FNeg {
                        dst: Self::phys_op(fp_s1),
                        size,
                    });
                    out.push(MachineInstruction::Store {
                        dst: Self::stack_op(slot),
                        src: Self::phys_op(fp_s1),
                        size: sz,
                    });
                } else {
                    self.rewrite_operand(&mut dst, gpr_s1, fp_s1, out);
                    out.push(MachineInstruction::FNeg { dst, size });
                }
            }

            MachineInstruction::SetCc { mut dst, cc } => {
                if let Some((slot, sz, _)) = self.get_spill(&dst) {
                    out.push(MachineInstruction::SetCc {
                        dst: Self::phys_op(gpr_s1),
                        cc,
                    });
                    out.push(MachineInstruction::Store {
                        dst: Self::stack_op(slot),
                        src: Self::phys_op(gpr_s1),
                        size: sz,
                    });
                } else {
                    self.rewrite_operand(&mut dst, gpr_s1, fp_s1, out);
                    out.push(MachineInstruction::SetCc { dst, cc });
                }
            }

            MachineInstruction::Load {
                mut dst,
                mut src,
                size,
            } => {
                self.rewrite_operand_pair(&mut src, gpr_s2, gpr_s1, fp_s2, out);
                if let Some((dst_slot, dst_size, _)) = self.get_spill(&dst) {
                    out.push(MachineInstruction::Load {
                        dst: Self::phys_op(gpr_s1),
                        src,
                        size,
                    });
                    out.push(MachineInstruction::Store {
                        dst: Self::stack_op(dst_slot),
                        src: Self::phys_op(gpr_s1),
                        size: dst_size,
                    });
                } else {
                    self.rewrite_operand(&mut dst, gpr_s1, fp_s1, out);
                    out.push(MachineInstruction::Load { dst, src, size });
                }
            }

            MachineInstruction::Store {
                mut dst,
                mut src,
                size,
            } => {
                if let Some((src_slot, src_size, _)) = self.get_spill(&src) {
                    // One scratch register for the address, one for the value.
                    self.rewrite_operand(&mut dst, gpr_s1, fp_s1, out);
                    let src_scratch = if Self::operand_uses_phys(&dst, gpr_s2) {
                        gpr_s1
                    } else {
                        gpr_s2
                    };
                    out.push(MachineInstruction::Load {
                        dst: Self::phys_op(src_scratch),
                        src: Self::stack_op(src_slot),
                        size: src_size,
                    });
                    out.push(MachineInstruction::Store {
                        dst,
                        src: Self::phys_op(src_scratch),
                        size,
                    });
                } else {
                    self.rewrite_operand(&mut src, gpr_s2, fp_s2, out);
                    let dst_base_scratch = if Self::operand_uses_phys(&src, gpr_s1) {
                        gpr_s2
                    } else {
                        gpr_s1
                    };
                    let dst_idx_scratch = if dst_base_scratch == gpr_s1 {
                        gpr_s2
                    } else {
                        gpr_s1
                    };
                    self.rewrite_operand_pair(
                        &mut dst,
                        dst_base_scratch,
                        dst_idx_scratch,
                        fp_s1,
                        out,
                    );
                    out.push(MachineInstruction::Store { dst, src, size });
                }
            }

            MachineInstruction::FCvtIntToFloat {
                mut dst,
                mut src,
                is_f64,
                is_signed,
            } => {
                let src_op = if let Some((slot, sz, _)) = self.get_spill(&src) {
                    out.push(MachineInstruction::Load {
                        dst: Self::phys_op(gpr_s1),
                        src: Self::stack_op(slot),
                        size: sz,
                    });
                    Self::phys_op(gpr_s1)
                } else {
                    self.rewrite_operand(&mut src, gpr_s1, fp_s1, out);
                    src
                };

                if let Some((slot, sz, _)) = self.get_spill(&dst) {
                    out.push(MachineInstruction::FCvtIntToFloat {
                        dst: Self::phys_op(fp_s1),
                        src: src_op,
                        is_f64,
                        is_signed,
                    });
                    out.push(MachineInstruction::Store {
                        dst: Self::stack_op(slot),
                        src: Self::phys_op(fp_s1),
                        size: sz,
                    });
                } else {
                    self.rewrite_operand(&mut dst, gpr_s2, fp_s2, out);
                    out.push(MachineInstruction::FCvtIntToFloat {
                        dst,
                        src: src_op,
                        is_f64,
                        is_signed,
                    });
                }
            }

            MachineInstruction::FCvtFloatToInt {
                mut dst,
                mut src,
                is_f64,
                is_signed,
            } => {
                let src_op = if let Some((slot, sz, _)) = self.get_spill(&src) {
                    out.push(MachineInstruction::Load {
                        dst: Self::phys_op(fp_s1),
                        src: Self::stack_op(slot),
                        size: sz,
                    });
                    Self::phys_op(fp_s1)
                } else {
                    self.rewrite_operand(&mut src, gpr_s1, fp_s1, out);
                    src
                };

                if let Some((slot, sz, _)) = self.get_spill(&dst) {
                    out.push(MachineInstruction::FCvtFloatToInt {
                        dst: Self::phys_op(gpr_s1),
                        src: src_op,
                        is_f64,
                        is_signed,
                    });
                    out.push(MachineInstruction::Store {
                        dst: Self::stack_op(slot),
                        src: Self::phys_op(gpr_s1),
                        size: sz,
                    });
                } else {
                    self.rewrite_operand(&mut dst, gpr_s2, fp_s2, out);
                    out.push(MachineInstruction::FCvtFloatToInt {
                        dst,
                        src: src_op,
                        is_f64,
                        is_signed,
                    });
                }
            }

            MachineInstruction::FCvtFloatToFloat {
                mut dst,
                mut src,
                to_f64,
            } => {
                let src_op = if let Some((slot, sz, _)) = self.get_spill(&src) {
                    out.push(MachineInstruction::Load {
                        dst: Self::phys_op(fp_s1),
                        src: Self::stack_op(slot),
                        size: sz,
                    });
                    Self::phys_op(fp_s1)
                } else {
                    self.rewrite_operand(&mut src, gpr_s1, fp_s1, out);
                    src
                };

                if let Some((slot, sz, _)) = self.get_spill(&dst) {
                    out.push(MachineInstruction::FCvtFloatToFloat {
                        dst: Self::phys_op(fp_s1),
                        src: src_op,
                        to_f64,
                    });
                    out.push(MachineInstruction::Store {
                        dst: Self::stack_op(slot),
                        src: Self::phys_op(fp_s1),
                        size: sz,
                    });
                } else {
                    self.rewrite_operand(&mut dst, gpr_s2, fp_s2, out);
                    out.push(MachineInstruction::FCvtFloatToFloat {
                        dst,
                        src: src_op,
                        to_f64,
                    });
                }
            }

            MachineInstruction::Call {
                mut target,
                num_args,
            } => {
                if let Some((slot, sz, _)) = self.get_spill(&target) {
                    out.push(MachineInstruction::Load {
                        dst: Self::phys_op(gpr_s2),
                        src: Self::stack_op(slot),
                        size: sz,
                    });
                    out.push(MachineInstruction::Call {
                        target: Self::phys_op(gpr_s2),
                        num_args,
                    });
                } else {
                    self.rewrite_operand(&mut target, gpr_s2, fp_s2, out);
                    out.push(MachineInstruction::Call { target, num_args });
                }
            }

            MachineInstruction::ParallelMove { mut moves } => {
                for m in &mut moves {
                    if let MoveLocation::VirtualRegister(v) = m.dst {
                        if let Some(&p) = self.vreg_map.get(&v) {
                            m.dst = MoveLocation::PhysicalRegister(p);
                        } else if let Some(&slot) = self.spill_map.get(&v) {
                            m.dst = MoveLocation::StackSlot {
                                base: self.frame_pointer,
                                offset: slot,
                            };
                        }
                    }
                    if let MoveLocation::VirtualRegister(v) = m.src {
                        if let Some(&p) = self.vreg_map.get(&v) {
                            m.src = MoveLocation::PhysicalRegister(p);
                        } else if let Some(&slot) = self.spill_map.get(&v) {
                            m.src = MoveLocation::StackSlot {
                                base: self.frame_pointer,
                                offset: slot,
                            };
                        }
                    }
                }
                out.push(MachineInstruction::ParallelMove { moves });
            }

            MachineInstruction::Push { mut src } => {
                if let Some((slot, sz, _)) = self.get_spill(&src) {
                    out.push(MachineInstruction::Load {
                        dst: Self::phys_op(gpr_s1),
                        src: Self::stack_op(slot),
                        size: sz,
                    });
                    out.push(MachineInstruction::Push {
                        src: Self::phys_op(gpr_s1),
                    });
                } else {
                    self.rewrite_operand(&mut src, gpr_s1, fp_s1, out);
                    out.push(MachineInstruction::Push { src });
                }
            }

            MachineInstruction::Pop { mut dst } => {
                if let Some((slot, sz, _)) = self.get_spill(&dst) {
                    out.push(MachineInstruction::Pop {
                        dst: Self::phys_op(gpr_s1),
                    });
                    out.push(MachineInstruction::Store {
                        dst: Self::stack_op(slot),
                        src: Self::phys_op(gpr_s1),
                        size: sz,
                    });
                } else {
                    self.rewrite_operand(&mut dst, gpr_s1, fp_s1, out);
                    out.push(MachineInstruction::Pop { dst });
                }
            }

            MachineInstruction::AtomicLoad {
                mut dst,
                mut src,
                size,
            } => {
                self.rewrite_operand(&mut src, gpr_s2, fp_s2, out);
                self.rewrite_operand(&mut dst, gpr_s1, fp_s1, out);
                out.push(MachineInstruction::AtomicLoad { dst, src, size });
            }
            MachineInstruction::AtomicStore {
                mut dst,
                mut src,
                size,
            } => {
                self.rewrite_operand(&mut dst, gpr_s1, fp_s1, out);
                self.rewrite_operand(&mut src, gpr_s2, fp_s2, out);
                out.push(MachineInstruction::AtomicStore { dst, src, size });
            }
            MachineInstruction::AtomicFetchAdd {
                mut dst,
                mut src,
                size,
            } => {
                self.rewrite_operand(&mut dst, gpr_s1, fp_s1, out);
                // `src` also receives the old value, and has to be a register.
                let src_spill = self.get_spill(&src);
                self.reload_value(&mut src, gpr_s2, fp_s2, out);
                out.push(MachineInstruction::AtomicFetchAdd { dst, src, size });
                if let Some((slot, slot_size, _)) = src_spill {
                    out.push(MachineInstruction::Store {
                        dst: Self::stack_op(slot),
                        src: Self::phys_op(gpr_s2),
                        size: slot_size,
                    });
                }
            }
            MachineInstruction::AtomicCompareExchange {
                mut dst,
                mut expected,
                mut desired,
                size,
            } => {
                self.rewrite_operand(&mut dst, gpr_s1, fp_s1, out);
                self.rewrite_operand(&mut expected, gpr_s2, fp_s2, out);
                self.rewrite_operand(&mut desired, gpr_s1, fp_s1, out);
                out.push(MachineInstruction::AtomicCompareExchange {
                    dst,
                    expected,
                    desired,
                    size,
                });
            }

            MachineInstruction::Custom { name, mut operands } if name == "avr_lea_slot" => {
                if let Some(dst) = operands.first_mut() {
                    if let Some((slot, sz, _)) = self.get_spill(dst) {
                        *dst = Self::phys_op(gpr_s1);
                        out.push(MachineInstruction::Custom { name, operands });
                        out.push(MachineInstruction::Store {
                            dst: Self::stack_op(slot),
                            src: Self::phys_op(gpr_s1),
                            size: sz,
                        });
                    } else {
                        self.rewrite_operand(dst, gpr_s1, fp_s1, out);
                        out.push(MachineInstruction::Custom { name, operands });
                    }
                } else {
                    out.push(MachineInstruction::Custom { name, operands });
                }
            }

            MachineInstruction::Custom { name, mut operands } => {
                for op in &mut operands {
                    self.rewrite_operand(op, gpr_s1, fp_s1, out);
                }
                out.push(MachineInstruction::Custom { name, operands });
            }

            MachineInstruction::TlsAddress { mut dst, symbol } => {
                // Def-only: materialize the TLS cell address into `dst`.
                if let Some((slot, sz, _)) = self.get_spill(&dst) {
                    out.push(MachineInstruction::TlsAddress {
                        dst: Self::phys_op(gpr_s1),
                        symbol,
                    });
                    out.push(MachineInstruction::Store {
                        dst: Self::stack_op(slot),
                        src: Self::phys_op(gpr_s1),
                        size: sz,
                    });
                } else {
                    self.rewrite_operand(&mut dst, gpr_s1, fp_s1, out);
                    out.push(MachineInstruction::TlsAddress { dst, symbol });
                }
            }

            other => out.push(other),
        }
    }

    fn operand_uses_phys(op: &MachineOperand, phys: PhysicalRegister) -> bool {
        match op {
            MachineOperand::Register(MachineRegister::Physical(p)) => *p == phys,
            MachineOperand::Memory { base, index, .. } => {
                matches!(base, MachineRegister::Physical(p) if *p == phys)
                    || matches!(index, Some((MachineRegister::Physical(p), _)) if *p == phys)
            }
            _ => false,
        }
    }

    fn get_spill(&self, op: &MachineOperand) -> Option<(i32, u8, RegisterClass)> {
        if let MachineOperand::Register(MachineRegister::Virtual(v)) = op
            && let Some(&slot) = self.spill_map.get(v)
        {
            let size = self
                .spill_size_map
                .get(v)
                .copied()
                .unwrap_or(self.reg_file.scalar_slot_size() as u8);
            let class = self
                .vreg_classes
                .get(v)
                .copied()
                .unwrap_or(RegisterClass::Gpr);
            return Some((slot, size, class));
        }
        None
    }

    fn reload_value(
        &self,
        op: &mut MachineOperand,
        gpr: PhysicalRegister,
        fp: PhysicalRegister,
        out: &mut Vec<MachineInstruction>,
    ) {
        if let Some((slot, size, class)) = self.get_spill(op) {
            let scratch = if class == RegisterClass::Float {
                fp
            } else {
                gpr
            };
            out.push(MachineInstruction::Load {
                dst: Self::phys_op(scratch),
                src: Self::stack_op(slot),
                size,
            });
            *op = Self::phys_op(scratch);
        } else {
            self.rewrite_operand(op, gpr, fp, out);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rewrite_gpr_binop<F>(
        &self,
        mut dst: MachineOperand,
        mut src: MachineOperand,
        out: &mut Vec<MachineInstruction>,
        gpr_s1: PhysicalRegister,
        gpr_s2: PhysicalRegister,
        fp_s2: PhysicalRegister,
        make_inst: F,
    ) where
        F: FnOnce(MachineOperand, MachineOperand) -> MachineInstruction,
    {
        let dst_spill = self.get_spill(&dst);
        let src_spill = self.get_spill(&src);

        match (dst_spill, src_spill) {
            (Some((dst_slot, dst_size, _)), Some((src_slot, src_size, _))) => {
                out.push(MachineInstruction::Load {
                    dst: Self::phys_op(gpr_s1),
                    src: Self::stack_op(dst_slot),
                    size: dst_size,
                });
                out.push(MachineInstruction::Load {
                    dst: Self::phys_op(gpr_s2),
                    src: Self::stack_op(src_slot),
                    size: src_size,
                });
                out.push(make_inst(Self::phys_op(gpr_s1), Self::phys_op(gpr_s2)));
                out.push(MachineInstruction::Store {
                    dst: Self::stack_op(dst_slot),
                    src: Self::phys_op(gpr_s1),
                    size: dst_size,
                });
            }
            (Some((dst_slot, dst_size, _)), None) => {
                self.rewrite_operand(&mut src, gpr_s2, fp_s2, out);
                let dst_scratch = if Self::operand_uses_phys(&src, gpr_s1) {
                    gpr_s2
                } else {
                    gpr_s1
                };
                out.push(MachineInstruction::Load {
                    dst: Self::phys_op(dst_scratch),
                    src: Self::stack_op(dst_slot),
                    size: dst_size,
                });
                out.push(make_inst(Self::phys_op(dst_scratch), src));
                out.push(MachineInstruction::Store {
                    dst: Self::stack_op(dst_slot),
                    src: Self::phys_op(dst_scratch),
                    size: dst_size,
                });
            }
            (None, Some((src_slot, src_size, _))) => {
                self.rewrite_operand(&mut dst, gpr_s1, fp_s2, out);
                let src_scratch = if Self::operand_uses_phys(&dst, gpr_s2) {
                    gpr_s1
                } else {
                    gpr_s2
                };
                out.push(MachineInstruction::Load {
                    dst: Self::phys_op(src_scratch),
                    src: Self::stack_op(src_slot),
                    size: src_size,
                });
                out.push(make_inst(dst, Self::phys_op(src_scratch)));
            }
            (None, None) => {
                self.rewrite_operand(&mut dst, gpr_s1, fp_s2, out);
                self.rewrite_operand(&mut src, gpr_s2, fp_s2, out);
                out.push(make_inst(dst, src));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rewrite_fp_binop<F>(
        &self,
        mut dst: MachineOperand,
        mut src: MachineOperand,
        size: u8,
        out: &mut Vec<MachineInstruction>,
        fp_s1: PhysicalRegister,
        fp_s2: PhysicalRegister,
        gpr_s2: PhysicalRegister,
        make_inst: F,
    ) where
        F: FnOnce(MachineOperand, MachineOperand, u8) -> MachineInstruction,
    {
        let dst_spill = self.get_spill(&dst);
        let src_spill = self.get_spill(&src);

        match (dst_spill, src_spill) {
            (Some((dst_slot, dst_size, _)), Some((src_slot, src_size, _))) => {
                out.push(MachineInstruction::Load {
                    dst: Self::phys_op(fp_s1),
                    src: Self::stack_op(dst_slot),
                    size: dst_size,
                });
                out.push(MachineInstruction::Load {
                    dst: Self::phys_op(fp_s2),
                    src: Self::stack_op(src_slot),
                    size: src_size,
                });
                out.push(make_inst(Self::phys_op(fp_s1), Self::phys_op(fp_s2), size));
                out.push(MachineInstruction::Store {
                    dst: Self::stack_op(dst_slot),
                    src: Self::phys_op(fp_s1),
                    size: dst_size,
                });
            }
            (Some((dst_slot, dst_size, _)), None) => {
                out.push(MachineInstruction::Load {
                    dst: Self::phys_op(fp_s1),
                    src: Self::stack_op(dst_slot),
                    size: dst_size,
                });
                self.rewrite_operand(&mut src, gpr_s2, fp_s2, out);
                out.push(make_inst(Self::phys_op(fp_s1), src, size));
                out.push(MachineInstruction::Store {
                    dst: Self::stack_op(dst_slot),
                    src: Self::phys_op(fp_s1),
                    size: dst_size,
                });
            }
            (None, Some((src_slot, src_size, _))) => {
                self.rewrite_operand(&mut dst, gpr_s2, fp_s1, out);
                if self.has_float_memory_operands {
                    out.push(make_inst(dst, Self::stack_op(src_slot), size));
                    return;
                }
                out.push(MachineInstruction::Load {
                    dst: Self::phys_op(fp_s2),
                    src: Self::stack_op(src_slot),
                    size: src_size,
                });
                out.push(make_inst(dst, Self::phys_op(fp_s2), size));
            }
            (None, None) => {
                self.rewrite_operand(&mut dst, gpr_s2, fp_s1, out);
                self.rewrite_operand(&mut src, gpr_s2, fp_s2, out);
                out.push(make_inst(dst, src, size));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rewrite_cmp<F>(
        &self,
        mut lhs: MachineOperand,
        mut rhs: MachineOperand,
        out: &mut Vec<MachineInstruction>,
        gpr_s1: PhysicalRegister,
        gpr_s2: PhysicalRegister,
        fp_s2: PhysicalRegister,
        make_inst: F,
    ) where
        F: FnOnce(MachineOperand, MachineOperand) -> MachineInstruction,
    {
        let lhs_spill = self.get_spill(&lhs);
        let rhs_spill = self.get_spill(&rhs);

        match (lhs_spill, rhs_spill) {
            (Some((l_slot, l_sz, _)), Some((r_slot, r_sz, _))) => {
                out.push(MachineInstruction::Load {
                    dst: Self::phys_op(gpr_s1),
                    src: Self::stack_op(l_slot),
                    size: l_sz,
                });
                out.push(MachineInstruction::Load {
                    dst: Self::phys_op(gpr_s2),
                    src: Self::stack_op(r_slot),
                    size: r_sz,
                });
                out.push(make_inst(Self::phys_op(gpr_s1), Self::phys_op(gpr_s2)));
            }
            (Some((l_slot, l_sz, _)), None) => {
                self.rewrite_operand(&mut rhs, gpr_s2, fp_s2, out);
                let l_scratch = if Self::operand_uses_phys(&rhs, gpr_s1) {
                    gpr_s2
                } else {
                    gpr_s1
                };
                out.push(MachineInstruction::Load {
                    dst: Self::phys_op(l_scratch),
                    src: Self::stack_op(l_slot),
                    size: l_sz,
                });
                out.push(make_inst(Self::phys_op(l_scratch), rhs));
            }
            (None, Some((r_slot, r_sz, _))) => {
                self.rewrite_operand(&mut lhs, gpr_s1, fp_s2, out);
                let r_scratch = if Self::operand_uses_phys(&lhs, gpr_s2) {
                    gpr_s1
                } else {
                    gpr_s2
                };
                out.push(MachineInstruction::Load {
                    dst: Self::phys_op(r_scratch),
                    src: Self::stack_op(r_slot),
                    size: r_sz,
                });
                out.push(make_inst(lhs, Self::phys_op(r_scratch)));
            }
            (None, None) => {
                self.rewrite_operand(&mut lhs, gpr_s1, fp_s2, out);
                self.rewrite_operand(&mut rhs, gpr_s2, fp_s2, out);
                out.push(make_inst(lhs, rhs));
            }
        }
    }

    fn rewrite_unop<F>(
        &self,
        mut dst: MachineOperand,
        out: &mut Vec<MachineInstruction>,
        gpr_s1: PhysicalRegister,
        fp_s1: PhysicalRegister,
        make_inst: F,
    ) where
        F: FnOnce(MachineOperand) -> MachineInstruction,
    {
        if let Some((slot, sz, _)) = self.get_spill(&dst) {
            out.push(MachineInstruction::Load {
                dst: Self::phys_op(gpr_s1),
                src: Self::stack_op(slot),
                size: sz,
            });
            out.push(make_inst(Self::phys_op(gpr_s1)));
            out.push(MachineInstruction::Store {
                dst: Self::stack_op(slot),
                src: Self::phys_op(gpr_s1),
                size: sz,
            });
        } else {
            self.rewrite_operand(&mut dst, gpr_s1, fp_s1, out);
            out.push(make_inst(dst));
        }
    }

    fn rewrite_operand(
        &self,
        op: &mut MachineOperand,
        gpr_scratch: PhysicalRegister,
        fp_scratch: PhysicalRegister,
        out: &mut Vec<MachineInstruction>,
    ) {
        self.rewrite_operand_pair(op, gpr_scratch, gpr_scratch, fp_scratch, out);
    }

    fn rewrite_operand_pair(
        &self,
        op: &mut MachineOperand,
        gpr_base_scratch: PhysicalRegister,
        gpr_idx_scratch: PhysicalRegister,
        _fp_scratch: PhysicalRegister,
        out: &mut Vec<MachineInstruction>,
    ) {
        match op {
            MachineOperand::Register(MachineRegister::Virtual(v)) => {
                if let Some(&p) = self.vreg_map.get(v) {
                    *op = MachineOperand::Register(MachineRegister::Physical(p));
                } else if let Some(&slot) = self.spill_map.get(v) {
                    *op = MachineOperand::StackSlot(slot);
                }
            }
            MachineOperand::Memory { base, index, .. } => {
                // Both address registers are spilled and there is one scratch
                // register for them: add them up in it.
                if gpr_base_scratch == gpr_idx_scratch
                    && let MachineRegister::Virtual(b) = base
                    && let Some(&base_slot) = self.spill_map.get(b)
                    && let Some((MachineRegister::Virtual(i), scale)) = index
                    && let Some(&index_slot) = self.spill_map.get(i)
                {
                    assert!(
                        !self.flags_in_use.get(),
                        "an address with two spilled registers cannot be computed while the \
                         flags are in use"
                    );
                    let address = Self::phys_op(gpr_base_scratch);
                    out.push(MachineInstruction::Load {
                        dst: address.clone(),
                        src: Self::stack_op(index_slot),
                        size: self.scalar_slot_size,
                    });
                    if *scale > 1 {
                        out.push(MachineInstruction::Shl {
                            dst: address.clone(),
                            src: MachineOperand::Immediate(scale.trailing_zeros().into()),
                        });
                    }
                    out.push(MachineInstruction::Add {
                        dst: address,
                        src: Self::stack_op(base_slot),
                    });
                    *base = MachineRegister::Physical(gpr_base_scratch);
                    *index = None;
                    return;
                }
                if let MachineRegister::Virtual(v) = base {
                    if let Some(&p) = self.vreg_map.get(v) {
                        *base = MachineRegister::Physical(p);
                    } else if let Some(&slot) = self.spill_map.get(v) {
                        out.push(MachineInstruction::Load {
                            dst: Self::phys_op(gpr_base_scratch),
                            src: Self::stack_op(slot),
                            size: self.scalar_slot_size,
                        });
                        *base = MachineRegister::Physical(gpr_base_scratch);
                    }
                }
                if let Some((idx_reg, _)) = index
                    && let MachineRegister::Virtual(v) = idx_reg
                {
                    if let Some(&p) = self.vreg_map.get(v) {
                        *idx_reg = MachineRegister::Physical(p);
                    } else if let Some(&slot) = self.spill_map.get(v) {
                        out.push(MachineInstruction::Load {
                            dst: Self::phys_op(gpr_idx_scratch),
                            src: Self::stack_op(slot),
                            size: self.scalar_slot_size,
                        });
                        *idx_reg = MachineRegister::Physical(gpr_idx_scratch);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Production Linear Scan Register Allocator.
pub struct LinearScanAllocator<'a> {
    reg_file: &'a dyn RegisterFile,
    enable_local_call_splitting: bool,
}

impl<'a> LinearScanAllocator<'a> {
    pub fn new(reg_file: &'a dyn RegisterFile) -> Self {
        Self::with_local_call_splitting(reg_file, true)
    }

    /// Construct an allocator with optional local call splitting.
    ///
    /// Disabling splitting retains the stack-copy preservation strategy and is
    /// useful for comparing allocator output on the same input workload.
    pub fn with_local_call_splitting(reg_file: &'a dyn RegisterFile, enabled: bool) -> Self {
        Self {
            reg_file,
            enable_local_call_splitting: enabled,
        }
    }

    pub fn allocate(
        &self,
        func: &mut MachineFunction,
    ) -> Result<AllocationResult, VerificationError> {
        func.split_side_exits();
        let original = func.clone();
        match self.allocate_attempt(func, false) {
            Ok(result) => Ok(result),
            Err(_) => {
                *func = original.clone();
                match self.allocate_attempt(func, true) {
                    Ok(result) => Ok(result),
                    Err(error) => {
                        *func = original;
                        Err(error)
                    }
                }
            }
        }
    }

    fn allocate_attempt(
        &self,
        func: &mut MachineFunction,
        force_spill: bool,
    ) -> Result<AllocationResult, VerificationError> {
        let initial_liveness = LivenessAnalysis::compute(func);
        let split_constraints = if self.enable_local_call_splitting {
            let constraints = Self::split_local_call_intervals(
                func,
                &initial_liveness,
                self.reg_file.scalar_result_register(RegisterClass::Gpr),
            );
            Self::save_unread_results_directly(func);
            constraints
        } else {
            HashMap::default()
        };
        let liveness = LivenessAnalysis::compute(func);
        let mut intervals = liveness.build_live_ranges(func);
        for interval in &mut intervals {
            if let Some(&constraint) = split_constraints.get(&interval.vreg) {
                interval.constraint = constraint;
            }
        }
        let position_weights = Self::instruction_loop_weights(func, &liveness);
        // The loop below assigns registers on clones; the verifier must see
        // those decisions, not the unassigned originals.
        let mut assigned_intervals: Vec<LiveInterval> = Vec::with_capacity(intervals.len());

        let mut vreg_map = HashMap::default();
        let mut spill_map = HashMap::default();
        let mut spill_size_map = HashMap::default();
        let widths = spill_widths(func)?;
        let mut used_callee_saved = HashSet::default();
        let mut active: Vec<LiveInterval> = Vec::new();

        let scalar_slot_size = self.reg_file.scalar_slot_size() as i32;
        let locals_end =
            (func.stack_size as i32 + scalar_slot_size - 1) / scalar_slot_size * scalar_slot_size;
        let mut spill_manager = SpillSlotManager::with_minimum_slot_size(scalar_slot_size as u32);

        // Call positions are collected once per function and used with a binary
        // search below (they are naturally sorted by instruction index).
        let mut call_indices = Vec::new();
        let mut call_sites = Vec::new();
        let mut inst_idx = 0;
        for (position, block) in func.blocks.iter().enumerate() {
            for (local_idx, inst) in block.instructions.iter().enumerate() {
                if matches!(inst, MachineInstruction::Call { .. }) {
                    call_indices.push(inst_idx);
                    call_sites.push((position, local_idx));
                }
                inst_idx += 1;
            }
        }

        let copies = copy_partners(func);
        let explicit_conflicts = explicit_register_conflicts(func, &liveness, self.reg_file);
        let mut preserved_calls: HashSet<(VirtualRegister, usize)> = HashSet::default();
        let mut preservation_slots: HashMap<VirtualRegister, i32> = HashMap::default();

        for mut current in intervals.clone() {
            let class = current.class;
            let allocatable = self.reg_file.allocatable_for_class(class);
            let callee_saved: Vec<PhysicalRegister> = self
                .reg_file
                .callee_saved_for_class(class)
                .iter()
                .copied()
                .filter(|r| allocatable.contains(r))
                .collect();
            let callee_set: HashSet<PhysicalRegister> = callee_saved.iter().copied().collect();

            // Expire intervals that ended at or before current.start(). `active`
            // is kept sorted by end position, so the expired prefix is drained
            // in O(expired) instead of rescanning every active interval.
            let cutoff = current.start();
            let expired = active.partition_point(|act| act.end() <= cutoff);
            active.drain(..expired);

            // A range can span a branch where it is entirely dead. Reserve a
            // register only for actual segment intersections, including future
            // segments. Evicting one occupant must free the whole register.
            let mut used_phys = HashSet::default();
            let mut shared = HashSet::default();
            for live in &active {
                if let Some(reg) = live.assigned_reg
                    && current.overlaps(live)
                    && !used_phys.insert(reg)
                {
                    shared.insert(reg);
                }
            }

            // Exact instruction-level liveness distinguishes arguments that
            // die at the call from values that must survive its clobbers.
            let first = call_indices.partition_point(|call| *call < current.start());
            let end = call_indices.partition_point(|call| *call < current.end());
            let crossed: Vec<usize> = (first..end)
                .filter(|site| {
                    liveness.live_after[call_indices[*site]]
                        .contains(&MachineRegister::Virtual(current.vreg))
                })
                .collect();
            let crossed_calls: Vec<usize> =
                crossed.iter().map(|site| call_indices[*site]).collect();
            let crosses_call = !crossed_calls.is_empty();

            let call_result_registers: HashSet<PhysicalRegister> = crossed
                .iter()
                .map(|site| call_sites[*site])
                .flat_map(|(block, local)| func.blocks[block].instructions[local].defs())
                .filter_map(|reg| match reg {
                    MachineRegister::Physical(p) => Some(p),
                    MachineRegister::Virtual(_) => None,
                })
                .collect();
            let live_on_unwind = crossed.iter().any(|site| {
                let block = &func.blocks[call_sites[*site].0];
                liveness.is_live_on_unwind(func, block, current.vreg)
            });
            let is_word = class == RegisterClass::Gpr
                || widths
                    .get(&current.vreg)
                    .is_none_or(|width| i32::from(*width) <= scalar_slot_size);
            let can_preserve_in_caller_saved = |reg: PhysicalRegister| {
                is_word
                    && !live_on_unwind
                    && self.reg_file.caller_saved_for_class(class).contains(&reg)
                    && reg != self.reg_file.scalar_result_register(class)
                    && !call_result_registers.contains(&reg)
            };
            let conflicting = explicit_conflicts.get(&current.vreg);
            let allowed_for_interval = |reg: PhysicalRegister| {
                let constraint_allows = match current.constraint {
                    RegisterConstraint::Fixed(fixed) if fixed != reg => false,
                    RegisterConstraint::DifferentFrom(forbidden) if forbidden == reg => false,
                    _ => true,
                };
                constraint_allows
                    && !conflicting.is_some_and(|c| c.contains(&reg))
                    && (!crosses_call
                        || callee_set.contains(&reg)
                        || can_preserve_in_caller_saved(reg))
            };

            // A register that makes a copy of this value unnecessary, if that
            // does not cost a save of its own.
            let partner = copies
                .get(&current.vreg)
                .into_iter()
                .flatten()
                .filter_map(|partner| match partner {
                    MachineRegister::Physical(reg) => Some(*reg),
                    MachineRegister::Virtual(vreg) => vreg_map.get(vreg).copied(),
                })
                .find(|reg| {
                    allocatable.contains(reg)
                        && !used_phys.contains(reg)
                        && allowed_for_interval(*reg)
                        && (crosses_call
                            || !callee_set.contains(reg)
                            || used_callee_saved.contains(reg))
                });

            let chosen_reg = if force_spill
                && !matches!(current.constraint, RegisterConstraint::Fixed(_))
            {
                None
            } else {
                match current.constraint {
                    RegisterConstraint::Fixed(p) => {
                        if !used_phys.contains(&p) && allowed_for_interval(p) {
                            Some(p)
                        } else {
                            None
                        }
                    }
                    RegisterConstraint::DifferentFrom(forbidden) => {
                        allocatable.iter().copied().find(|r| {
                            *r != forbidden && !used_phys.contains(r) && allowed_for_interval(*r)
                        })
                    }
                    _ => {
                        if crosses_call {
                            // Prefer a free callee-saved register. If none exists,
                            // a caller-saved GPR can be split around the call using
                            // stack copies, except when the call returns in it.
                            callee_saved
                                .iter()
                                .copied()
                                .find(|r| !used_phys.contains(r) && allowed_for_interval(*r))
                                .map(|r| partner.filter(|p| callee_set.contains(p)).unwrap_or(r))
                                .or(partner)
                                .or_else(|| {
                                    allocatable.iter().copied().find(|r| {
                                        !used_phys.contains(r)
                                            && allowed_for_interval(*r)
                                            && can_preserve_in_caller_saved(*r)
                                    })
                                })
                        } else {
                            partner
                                .or_else(|| {
                                    allocatable.iter().copied().find(|r| {
                                        !callee_set.contains(r)
                                            && !used_phys.contains(r)
                                            && allowed_for_interval(*r)
                                    })
                                })
                                .or_else(|| {
                                    callee_saved.iter().copied().find(|r| {
                                        !used_phys.contains(r) && allowed_for_interval(*r)
                                    })
                                })
                        }
                    }
                }
            };

            if let Some(free_reg) = chosen_reg {
                current.assigned_reg = Some(free_reg);
                vreg_map.insert(current.vreg, free_reg);
                if callee_set.contains(&free_reg) {
                    used_callee_saved.insert(free_reg);
                } else if crosses_call && can_preserve_in_caller_saved(free_reg) {
                    let pres_size = widths
                        .get(&current.vreg)
                        .copied()
                        .unwrap_or(scalar_slot_size as u8)
                        .max(scalar_slot_size as u8);
                    preservation_slots.entry(current.vreg).or_insert_with(|| {
                        spill_manager.allocate_slot(
                            class,
                            u32::from(pres_size),
                            u32::from(pres_size).next_power_of_two(),
                            &current.segments,
                            locals_end,
                        )
                    });
                    for call_idx in crossed_calls {
                        preserved_calls.insert((current.vreg, call_idx));
                    }
                }
                assigned_intervals.push(current.clone());
                Self::insert_active(&mut active, current);
            } else {
                let current_priority =
                    Self::spill_priority(&current, current.start(), &position_weights);
                let current_reg_allowed = |reg: PhysicalRegister| match current.constraint {
                    RegisterConstraint::Fixed(fixed) => reg == fixed,
                    RegisterConstraint::DifferentFrom(forbidden) => {
                        reg != forbidden && allocatable.contains(&reg)
                    }
                    RegisterConstraint::Any | RegisterConstraint::SameAs(_) => {
                        allocatable.contains(&reg)
                    }
                };
                let victim = if force_spill {
                    None
                } else {
                    active
                        .iter()
                        .enumerate()
                        .filter(|(_, active_range)| current.overlaps(active_range))
                        .filter_map(|(idx, active_range)| {
                            let reg = active_range.assigned_reg?;
                            if shared.contains(&reg)
                                || !current_reg_allowed(reg)
                                || !allowed_for_interval(reg)
                                || matches!(active_range.constraint, RegisterConstraint::Fixed(_))
                            {
                                return None;
                            }
                            let priority = Self::spill_priority(
                                active_range,
                                current.start(),
                                &position_weights,
                            );
                            (priority.0 < current_priority.0
                                || (priority.0 == current_priority.0
                                    && priority.1 > current_priority.1))
                                .then_some((idx, priority.0, priority.1))
                        })
                        .min_by_key(|(_, score, next_use)| (*score, std::cmp::Reverse(*next_use)))
                };

                if let Some((victim_idx, _, _)) = victim {
                    // Spill the lower-cost value and give its register to the
                    // higher-cost interval. Verification gates the rewritten IR.
                    let mut evicted = active.remove(victim_idx);
                    let reg = evicted
                        .assigned_reg
                        .take()
                        .expect("selected victim has a register");
                    let size = widths
                        .get(&evicted.vreg)
                        .copied()
                        .unwrap_or(scalar_slot_size as u8)
                        .max(scalar_slot_size as u8);
                    let slot = spill_manager.allocate_slot(
                        evicted.class,
                        u32::from(size),
                        u32::from(size).next_power_of_two(),
                        &evicted.segments,
                        locals_end,
                    );
                    evicted.spill_slot = Some(slot);
                    vreg_map.remove(&evicted.vreg);
                    preservation_slots.remove(&evicted.vreg);
                    preserved_calls.retain(|(v, _)| *v != evicted.vreg);
                    spill_map.insert(evicted.vreg, slot);
                    spill_size_map.insert(evicted.vreg, size);
                    if let Some(assigned) = assigned_intervals
                        .iter_mut()
                        .find(|assigned| assigned.vreg == evicted.vreg)
                    {
                        assigned.assigned_reg = None;
                        assigned.spill_slot = Some(slot);
                    }

                    current.assigned_reg = Some(reg);
                    vreg_map.insert(current.vreg, reg);
                    if callee_set.contains(&reg) {
                        used_callee_saved.insert(reg);
                    } else if crosses_call && can_preserve_in_caller_saved(reg) {
                        let pres_size = widths
                            .get(&current.vreg)
                            .copied()
                            .unwrap_or(scalar_slot_size as u8)
                            .max(scalar_slot_size as u8);
                        preservation_slots.entry(current.vreg).or_insert_with(|| {
                            spill_manager.allocate_slot(
                                class,
                                u32::from(pres_size),
                                u32::from(pres_size).next_power_of_two(),
                                &current.segments,
                                locals_end,
                            )
                        });
                        for call_idx in crossed_calls {
                            preserved_calls.insert((current.vreg, call_idx));
                        }
                    }
                    assigned_intervals.push(current.clone());
                    Self::insert_active(&mut active, current);
                } else {
                    let size = widths
                        .get(&current.vreg)
                        .copied()
                        .unwrap_or(scalar_slot_size as u8)
                        .max(scalar_slot_size as u8);
                    let slot = spill_manager.allocate_slot(
                        class,
                        u32::from(size),
                        u32::from(size).next_power_of_two(),
                        &current.segments,
                        locals_end,
                    );
                    current.spill_slot = Some(slot);
                    spill_map.insert(current.vreg, slot);
                    spill_size_map.insert(current.vreg, size);
                    assigned_intervals.push(current.clone());
                    Self::insert_active(&mut active, current);
                }
            }
        }

        // Values assigned to caller-saved registers across calls need a stack
        // copy before argument setup overwrites those registers. It is made
        // after every definition, or in the blocks with the calls if those
        // run less often.
        if !preservation_slots.is_empty() {
            let saved_at_calls = Self::saved_at_calls(
                func,
                &liveness,
                &assigned_intervals,
                &preserved_calls,
                &position_weights,
            );
            let size_of = |vreg: &VirtualRegister| {
                widths
                    .get(vreg)
                    .copied()
                    .unwrap_or(scalar_slot_size as u8)
                    .max(scalar_slot_size as u8)
            };
            let mut global_idx = 0usize;
            for block in &mut func.blocks {
                let mut rewritten = Vec::with_capacity(block.instructions.len());
                // What the calls of this block need saved, sorted for a
                // reproducible order.
                let range = global_idx..global_idx + block.instructions.len();
                let mut needed: Vec<VirtualRegister> = preserved_calls
                    .iter()
                    .filter(|(vreg, call)| range.contains(call) && saved_at_calls.contains(vreg))
                    .map(|(vreg, _)| *vreg)
                    .collect();
                needed.sort_unstable();
                needed.dedup();
                for vreg in &needed {
                    let reg = MachineRegister::Virtual(*vreg);
                    if liveness
                        .live_in
                        .get(&block.id)
                        .is_some_and(|live| live.contains(&reg))
                    {
                        rewritten.push(MachineInstruction::Store {
                            dst: MachineOperand::StackSlot(preservation_slots[vreg]),
                            src: MachineOperand::Register(reg),
                            size: size_of(vreg),
                        });
                    }
                }
                for inst in block.instructions.drain(..) {
                    let is_call = matches!(inst, MachineInstruction::Call { .. });
                    let defined: Vec<VirtualRegister> = inst
                        .defs()
                        .into_iter()
                        .filter_map(|reg| match reg {
                            MachineRegister::Virtual(v)
                                if preservation_slots.contains_key(&v)
                                    && (!saved_at_calls.contains(&v) || needed.contains(&v)) =>
                            {
                                Some(v)
                            }
                            _ => None,
                        })
                        .collect();
                    rewritten.push(inst);
                    for vreg in defined {
                        rewritten.push(MachineInstruction::Store {
                            dst: MachineOperand::StackSlot(preservation_slots[&vreg]),
                            src: MachineOperand::Register(MachineRegister::Virtual(vreg)),
                            size: size_of(&vreg),
                        });
                    }
                    if is_call {
                        let mut kept: Vec<VirtualRegister> = preserved_calls
                            .iter()
                            .filter(|(_, call)| *call == global_idx)
                            .map(|(vreg, _)| *vreg)
                            .collect();
                        kept.sort_unstable();
                        for vreg in kept {
                            rewritten.push(MachineInstruction::Load {
                                dst: MachineOperand::Register(MachineRegister::Virtual(vreg)),
                                src: MachineOperand::StackSlot(preservation_slots[&vreg]),
                                size: size_of(&vreg),
                            });
                        }
                    }
                    global_idx += 1;
                }
                Self::save_results_directly(&mut rewritten, |_| false);
                block.instructions = rewritten;
            }
        }

        let deepest_offset = spill_map
            .values()
            .chain(preservation_slots.values())
            .min()
            .copied()
            .unwrap_or(-locals_end);
        let required_bytes = (-deepest_offset).max(locals_end) as u64;
        let total_spill_bytes = required_bytes.saturating_sub(locals_end as u64) as u32;
        if func.stack_size < required_bytes {
            func.stack_size = required_bytes;
        }

        // Perform systematic spill rewriting
        let rewriter = SpillRewriter::new(self.reg_file, &vreg_map, &spill_map, &spill_size_map);
        rewriter.rewrite_function(func);

        AllocationVerifier::verify(
            func,
            &vreg_map,
            &spill_map,
            &used_callee_saved,
            &assigned_intervals,
            &call_indices,
            &preserved_calls,
            &explicit_conflicts,
            self.reg_file,
        )?;

        let mut vector_spills = 0usize;
        let mut scalar_spills = 0usize;
        for vreg in spill_map.keys() {
            if func.vreg_vector_types.contains_key(vreg) {
                vector_spills += 1;
            } else {
                scalar_spills += 1;
            }
        }
        Ok(AllocationResult {
            vreg_map,
            spill_map,
            spill_size_map,
            total_spill_bytes,
            vector_spills,
            scalar_spills,
            used_callee_saved,
        })
    }

    /// [`Self::save_results_directly`] for values that are only saved.
    fn save_unread_results_directly(func: &mut MachineFunction) {
        let mut mentions: HashMap<VirtualRegister, u32> = HashMap::default();
        for inst in func.blocks.iter().flat_map(|block| &block.instructions) {
            for reg in inst.uses() {
                if let MachineRegister::Virtual(reg) = reg {
                    *mentions.entry(reg).or_default() += 1;
                }
            }
            for reg in inst.clobbered_vregs() {
                *mentions.entry(reg).or_default() += 1;
            }
        }
        for block in &mut func.blocks {
            Self::save_results_directly(&mut block.instructions, |reg| mentions[&reg] == 2);
        }
    }

    /// Save results of calls from the register of the result, if the value is
    /// not needed again before it is loaded back, or at all if `is_unread`.
    fn save_results_directly(
        code: &mut Vec<MachineInstruction>,
        is_unread: impl Fn(VirtualRegister) -> bool,
    ) {
        let mut at = 0;
        while at + 1 < code.len() {
            if let (
                MachineInstruction::Move {
                    dst: value @ MachineOperand::Register(MachineRegister::Virtual(vreg)),
                    src: result @ MachineOperand::Register(MachineRegister::Physical(_)),
                },
                MachineInstruction::Store { dst, src, size: 8 },
            ) = (&code[at], &code[at + 1])
                && src == value
            {
                let reg = MachineRegister::Virtual(*vreg);
                let next = code[at + 2..].iter().find(|inst| {
                    inst.uses().contains(&reg) || inst.clobbered_vregs().contains(vreg)
                });
                let is_loaded = matches!(
                    next,
                    Some(MachineInstruction::Load {
                        dst: loaded,
                        src: slot,
                        size: 8,
                    }) if loaded == value && slot == dst
                );
                if is_loaded || next.is_none() && is_unread(*vreg) {
                    code[at + 1] = MachineInstruction::Store {
                        dst: dst.clone(),
                        src: result.clone(),
                        size: 8,
                    };
                    code.remove(at);
                }
            }
            at += 1;
        }
    }

    /// The preserved values that are not dearer to save in the blocks of the
    /// calls they cross than after each definition. Ways past the calls then
    /// save nothing.
    fn saved_at_calls(
        func: &MachineFunction,
        liveness: &LivenessAnalysis,
        intervals: &[LiveInterval],
        preserved_calls: &HashSet<(VirtualRegister, usize)>,
        position_weights: &[u32],
    ) -> HashSet<VirtualRegister> {
        let weight = |position: usize| -> u64 {
            position_weights.get(position).copied().unwrap_or(1).into()
        };
        let mut at_calls: HashMap<VirtualRegister, HashSet<u32>> = HashMap::default();
        for (vreg, call) in preserved_calls {
            let block = func.blocks.iter().find(|block| {
                let (start, end) = liveness.block_ranges[&block.id];
                (start..end).contains(call)
            });
            if let Some(block) = block {
                at_calls.entry(*vreg).or_default().insert(block.id);
            }
        }
        intervals
            .iter()
            .filter_map(|interval| {
                let blocks = at_calls.get(&interval.vreg)?;
                let after_definitions: u64 =
                    interval.def_positions.iter().map(|at| weight(*at)).sum();
                let at_calls: u64 = blocks
                    .iter()
                    .map(|id| {
                        let (start, end) = liveness.block_ranges[id];
                        let defined = interval
                            .def_positions
                            .iter()
                            .filter(|at| (start..end).contains(*at))
                            .count();
                        weight(start) * (1 + defined as u64)
                    })
                    .sum();
                (at_calls <= after_definitions).then_some(interval.vreg)
            })
            .collect()
    }

    /// Insert an interval into the expiry-sorted `active` list.
    fn insert_active(active: &mut Vec<LiveInterval>, interval: LiveInterval) {
        let pos = active.partition_point(|act| act.end() <= interval.end());
        active.insert(pos, interval);
    }

    /// Split GPR live ranges around calls with a unique static split point.
    /// Values are snapshotted at their reaching definitions, reloaded into a
    /// post-call piece, and copied back on exits from the dominated region
    /// (including loop backedges). Until edge blocks are supported, candidates
    /// with mixed inside/outside successors conservatively retain the general
    /// stack-copy preservation path. Multiple static calls for one value also
    /// retain that path.
    fn split_local_call_intervals(
        func: &mut MachineFunction,
        liveness: &LivenessAnalysis,
        result_reg: PhysicalRegister,
    ) -> HashMap<VirtualRegister, RegisterConstraint> {
        #[derive(Clone, Copy)]
        struct SplitEvent {
            vreg: VirtualRegister,
            post_call_vreg: VirtualRegister,
            slot: i32,
        }

        fn reaching_definitions_before(
            func: &MachineFunction,
            block_id: u32,
            instruction_index: usize,
            vreg: VirtualRegister,
        ) -> Vec<(u32, usize)> {
            let mut worklist = vec![(block_id, instruction_index)];
            let mut visited = HashSet::default();
            let mut definitions = HashSet::default();

            while let Some((current_block_id, before_index)) = worklist.pop() {
                if !visited.insert((current_block_id, before_index)) {
                    continue;
                }
                let Some(block) = func.blocks.iter().find(|b| b.id == current_block_id) else {
                    continue;
                };
                let found_definition =
                    (0..before_index.min(block.instructions.len()))
                        .rev()
                        .find(|&idx| {
                            block.instructions[idx]
                                .defs()
                                .contains(&MachineRegister::Virtual(vreg))
                        });
                if let Some(definition_index) = found_definition {
                    definitions.insert((current_block_id, definition_index));
                } else {
                    worklist.extend(block.predecessors.iter().filter_map(|&predecessor| {
                        func.blocks
                            .iter()
                            .find(|b| b.id == predecessor)
                            .map(|pb| (predecessor, pb.instructions.len()))
                    }));
                }
            }

            let mut definitions: Vec<_> = definitions.into_iter().collect();
            definitions.sort_unstable();
            definitions
        }

        let locals_end = (func.stack_size as i32 + 7) & !7;
        let mut slot_manager = SpillSlotManager::new();
        let mut events: HashMap<(u32, usize), Vec<SplitEvent>> = HashMap::default();
        let mut save_events: HashMap<(u32, usize), Vec<(VirtualRegister, i32)>> =
            HashMap::default();
        let mut constraints = HashMap::default();
        let mut candidates = Vec::new();
        let dominators = crate::opt::DominatorTree::compute(func);
        let live_segments_by_vreg: HashMap<VirtualRegister, Vec<LiveSegment>> = liveness
            .build_live_ranges(func)
            .into_iter()
            .map(|range| (range.vreg, range.segments))
            .collect();
        let mut use_sites_by_vreg: HashMap<VirtualRegister, Vec<(u32, usize)>> = HashMap::default();
        for block in &func.blocks {
            for (local_idx, inst) in block.instructions.iter().enumerate() {
                for register in inst.uses() {
                    if let MachineRegister::Virtual(vreg) = register {
                        use_sites_by_vreg
                            .entry(vreg)
                            .or_default()
                            .push((block.id, local_idx));
                    }
                }
            }
        }

        for block in &func.blocks {
            // Splitting copies the value where it is defined, which is in the
            // way of the code that normally runs.
            if block.is_cold {
                continue;
            }
            let live_in = liveness.live_in.get(&block.id);

            for (local_idx, inst) in block.instructions.iter().enumerate() {
                let MachineInstruction::Call { .. } = inst else {
                    continue;
                };
                let call_idx = liveness.block_ranges[&block.id].0 + local_idx;
                let Some(live_after) = liveness.live_after_inst(call_idx) else {
                    continue;
                };

                let mut crossing = Vec::new();
                for register in live_after {
                    let MachineRegister::Virtual(vreg) = register else {
                        continue;
                    };
                    if func.vreg_class(*vreg) != RegisterClass::Gpr
                        || liveness.is_live_on_unwind(func, block, *vreg)
                        || !(live_in
                            .is_some_and(|regs| regs.contains(&MachineRegister::Virtual(*vreg)))
                            || block.instructions[..local_idx].iter().any(|prior| {
                                prior.defs().contains(&MachineRegister::Virtual(*vreg))
                            }))
                    {
                        continue;
                    }

                    let has_dominated_post_call_use =
                        use_sites_by_vreg.get(vreg).is_some_and(|use_sites| {
                            use_sites.iter().any(|(use_block, use_idx)| {
                                if *use_block == block.id {
                                    *use_idx > local_idx
                                } else {
                                    dominators.dominates(block.id, *use_block)
                                }
                            })
                        });
                    if !has_dominated_post_call_use {
                        continue;
                    }

                    let reaching_definitions =
                        reaching_definitions_before(func, block.id, local_idx, *vreg);
                    if !reaching_definitions.is_empty() {
                        crossing.push((*vreg, reaching_definitions));
                    }
                }
                crossing.sort_unstable_by_key(|(vreg, _)| *vreg);
                crossing.dedup_by_key(|(vreg, _)| *vreg);

                for (vreg, reaching_definitions) in crossing {
                    candidates.push((block.id, local_idx, vreg, reaching_definitions));
                }
            }
        }

        let mut candidate_counts = HashMap::default();
        for (_, _, vreg, _) in &candidates {
            *candidate_counts.entry(*vreg).or_insert(0usize) += 1;
        }
        candidates.retain(|(_, _, vreg, _)| candidate_counts[vreg] == 1);
        // Edge copybacks are inserted before the first branch-like
        // instruction of each block in the split region. If the split block
        // itself branches before the call (for example a `while` loop whose
        // condition test shares the block with the loop body), that copyback
        // executes on paths that never reached the call, copying an
        // undefined post-call piece into the pre-call virtual register and
        // its snapshot slot. Such candidates must keep the general
        // stack-copy preservation path instead of the local split.
        candidates.retain(|(split_block, call_idx, _, _)| {
            func.blocks
                .iter()
                .find(|b| b.id == *split_block)
                .is_some_and(|b| {
                    b.instructions[..*call_idx.min(&b.instructions.len())]
                        .iter()
                        .all(|prior| {
                            !matches!(
                                prior,
                                MachineInstruction::Branch { .. }
                                    | MachineInstruction::BranchCc { .. }
                                    | MachineInstruction::Return
                            )
                        })
                })
        });
        candidates.retain(|(split_block, _, _, _)| {
            func.blocks
                .iter()
                .filter(|block| dominators.dominates(*split_block, block.id))
                .all(|block| {
                    let has_inside_successor = block.successors.iter().any(|successor| {
                        *successor != *split_block && dominators.dominates(*split_block, *successor)
                    });
                    // Re-entering the split block is a loop snapshot refresh,
                    // not an external path that requires edge-specific values.
                    let has_exit_successor = block.successors.iter().any(|successor| {
                        *successor != *split_block
                            && !dominators.dominates(*split_block, *successor)
                    });
                    !(has_inside_successor && has_exit_successor)
                })
        });

        for (block_id, local_idx, vreg, reaching_definitions) in candidates {
            let post_call_vreg = func.alloc_vreg();
            let Some(live_segments) = live_segments_by_vreg.get(&vreg) else {
                continue;
            };
            let slot =
                slot_manager.allocate_slot(RegisterClass::Gpr, 8, 8, live_segments, locals_end);
            events
                .entry((block_id, local_idx))
                .or_default()
                .push(SplitEvent {
                    vreg,
                    post_call_vreg,
                    slot,
                });
            for definition in reaching_definitions {
                save_events
                    .entry(definition)
                    .or_default()
                    .push((vreg, slot));
            }
            // A reload immediately following Call must not destroy the ABI
            // return value before its first use.
            constraints.insert(
                post_call_vreg,
                RegisterConstraint::DifferentFrom(result_reg),
            );
        }

        if events.is_empty() {
            return constraints;
        }

        let mut deepest_slot = -locals_end;
        for slot in slot_manager.slots() {
            deepest_slot = deepest_slot.min(slot.offset);
        }
        func.stack_size += ((-deepest_slot) - locals_end).max(0) as u64;

        for block in &mut func.blocks {
            let mut pieces: HashMap<VirtualRegister, VirtualRegister> = HashMap::default();
            for ((split_block, _), split_events) in &events {
                if *split_block != block.id && dominators.dominates(*split_block, block.id) {
                    for event in split_events {
                        pieces.insert(event.vreg, event.post_call_vreg);
                    }
                }
            }
            let original_len = block.instructions.len();
            let mut edge_copybacks = Vec::new();
            let block_live_out = liveness.live_out.get(&block.id);
            for ((split_block, _), split_events) in &events {
                let exits_split_region = block.successors.iter().any(|successor| {
                    *successor == *split_block || !dominators.dominates(*split_block, *successor)
                });
                if dominators.dominates(*split_block, block.id) && exits_split_region {
                    for event in split_events {
                        // Only copy back and refresh the snapshot slot when `event.vreg`
                        // is actually live leaving this block; otherwise its spill slot
                        // may already have been reused by a later non-overlapping split.
                        if block_live_out
                            .is_some_and(|out| out.contains(&MachineRegister::Virtual(event.vreg)))
                        {
                            edge_copybacks.push(*event);
                        }
                    }
                }
            }
            let edge_copyback_index = block
                .instructions
                .iter()
                .position(|inst| {
                    matches!(
                        inst,
                        MachineInstruction::Branch { .. }
                            | MachineInstruction::BranchCc { .. }
                            | MachineInstruction::Return
                    )
                })
                .unwrap_or(original_len);
            let mut rewritten = Vec::with_capacity(original_len + 8);
            for (local_idx, mut inst) in block.instructions.drain(..).enumerate() {
                if local_idx == edge_copyback_index {
                    for event in &edge_copybacks {
                        rewritten.push(MachineInstruction::Move {
                            dst: MachineOperand::Register(MachineRegister::Virtual(event.vreg)),
                            src: MachineOperand::Register(MachineRegister::Virtual(
                                event.post_call_vreg,
                            )),
                        });
                        // Loops can execute the same static call site more
                        // than once, so refresh its snapshot after copying the
                        // current piece back to the pre-call virtual register.
                        rewritten.push(MachineInstruction::Store {
                            dst: MachineOperand::StackSlot(event.slot),
                            src: MachineOperand::Register(MachineRegister::Virtual(
                                event.post_call_vreg,
                            )),
                            size: 8,
                        });
                    }
                }

                let split_events = events.get(&(block.id, local_idx));
                for operand in crate::opt::lto::operands_mut(&mut inst) {
                    Self::remap_split_operand(operand, &pieces);
                }
                if let MachineInstruction::ParallelMove { moves } = &mut inst {
                    for movement in moves {
                        Self::remap_split_location(&mut movement.src, &pieces);
                        Self::remap_split_location(&mut movement.dst, &pieces);
                    }
                }
                rewritten.push(inst);

                if let Some(save_events) = save_events.get(&(block.id, local_idx)) {
                    for &(vreg, slot) in save_events {
                        let current_piece = pieces.get(&vreg).copied().unwrap_or(vreg);
                        rewritten.push(MachineInstruction::Store {
                            dst: MachineOperand::StackSlot(slot),
                            src: MachineOperand::Register(MachineRegister::Virtual(current_piece)),
                            size: 8,
                        });
                    }
                }

                if let Some(split_events) = split_events {
                    for event in split_events {
                        rewritten.push(MachineInstruction::Load {
                            dst: MachineOperand::Register(MachineRegister::Virtual(
                                event.post_call_vreg,
                            )),
                            src: MachineOperand::StackSlot(event.slot),
                            size: 8,
                        });
                        pieces.insert(event.vreg, event.post_call_vreg);
                    }
                }
            }
            if edge_copyback_index == original_len {
                for event in &edge_copybacks {
                    rewritten.push(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(event.vreg)),
                        src: MachineOperand::Register(MachineRegister::Virtual(
                            event.post_call_vreg,
                        )),
                    });
                    rewritten.push(MachineInstruction::Store {
                        dst: MachineOperand::StackSlot(event.slot),
                        src: MachineOperand::Register(MachineRegister::Virtual(
                            event.post_call_vreg,
                        )),
                        size: 8,
                    });
                }
            }
            block.instructions = rewritten;
        }

        constraints
    }

    fn remap_split_operand(
        operand: &mut MachineOperand,
        pieces: &HashMap<VirtualRegister, VirtualRegister>,
    ) {
        let remap = |register: &mut MachineRegister| {
            if let MachineRegister::Virtual(vreg) = *register
                && let Some(&piece) = pieces.get(&vreg)
            {
                *register = MachineRegister::Virtual(piece);
            }
        };
        match operand {
            MachineOperand::Register(register) => remap(register),
            MachineOperand::Memory { base, index, .. } => {
                remap(base);
                if let Some((register, _)) = index {
                    remap(register);
                }
            }
            _ => {}
        }
    }

    fn remap_split_location(
        location: &mut MoveLocation,
        pieces: &HashMap<VirtualRegister, VirtualRegister>,
    ) {
        let remap = |register: &mut MachineRegister| {
            if let MachineRegister::Virtual(vreg) = *register
                && let Some(&piece) = pieces.get(&vreg)
            {
                *register = MachineRegister::Virtual(piece);
            }
        };
        match location {
            MoveLocation::VirtualRegister(vreg) => {
                if let Some(&piece) = pieces.get(vreg) {
                    *vreg = piece;
                }
            }
            MoveLocation::Memory { base, index, .. } => {
                remap(base);
                if let Some((register, _)) = index {
                    remap(register);
                }
            }
            _ => {}
        }
    }

    /// Assign exponential weights to instructions in natural loops. Nested
    /// loops receive higher weights, capped to keep calculations bounded.
    fn instruction_loop_weights(func: &MachineFunction, liveness: &LivenessAnalysis) -> Vec<u32> {
        let dominators = crate::opt::DominatorTree::compute(func);
        let mut loop_depth: HashMap<u32, u32> = HashMap::default();

        for latch in &func.blocks {
            for &header in &latch.successors {
                if !dominators.dominates(header, latch.id) {
                    continue;
                }
                let mut loop_blocks = HashSet::from_iter([header, latch.id]);
                let mut worklist = vec![latch.id];
                while let Some(block_id) = worklist.pop() {
                    if let Some(block) = func.blocks.iter().find(|block| block.id == block_id) {
                        for &pred in &block.predecessors {
                            if loop_blocks.insert(pred) && pred != header {
                                worklist.push(pred);
                            }
                        }
                    }
                }
                for block_id in loop_blocks {
                    let depth = loop_depth.entry(block_id).or_default();
                    *depth = depth.saturating_add(1).min(4);
                }
            }
        }

        let mut weights = vec![1; liveness.total_instructions];
        for block in &func.blocks {
            let Some(&(start, end)) = liveness.block_ranges.get(&block.id) else {
                continue;
            };
            let depth = loop_depth.get(&block.id).copied().unwrap_or(0).min(9);
            let multiplier = if block.is_cold {
                1
            } else {
                10u32.saturating_pow(depth + 1)
            };
            for weight in weights.iter_mut().take(end).skip(start) {
                *weight = multiplier;
            }
        }
        weights
    }

    /// What it costs to keep the interval in memory, for each instruction that
    /// gets its register instead; and where it is used next, for a tie.
    ///
    /// An interval in memory is there everywhere, so all its uses and
    /// definitions count, by how often they run, and not only the ones ahead.
    fn spill_priority(
        interval: &LiveInterval,
        position: usize,
        position_weights: &[u32],
    ) -> (u128, usize) {
        let next_use = interval
            .use_positions
            .iter()
            .copied()
            .filter(|&use_pos| use_pos >= position)
            .min()
            .unwrap_or(usize::MAX);
        if next_use == usize::MAX {
            return (0, next_use);
        }
        let accesses: u128 = interval
            .use_positions
            .iter()
            .chain(&interval.def_positions)
            .map(|&at| u128::from(position_weights.get(at).copied().unwrap_or(1)))
            .sum();
        // Vector/FP spills are ~2x costlier to reload/writeback than scalar GPRs.
        let class_factor: u128 = if interval.class == RegisterClass::Float {
            2
        } else {
            1
        };
        let length: usize = interval
            .segments
            .iter()
            .map(|segment| segment.end.saturating_sub(segment.start))
            .sum();
        (
            accesses
                .saturating_mul(class_factor)
                .saturating_mul(1_000_000)
                / length.max(1) as u128,
            next_use,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine_ir::{
        MachineFunction, MachineInstruction, MachineOperand, MoveLocation, MoveOperation,
    };
    use crate::targets::x86_64::X86_64RegisterFile;

    #[test]
    fn liveness_sees_every_conditional_exit_of_a_block() {
        use crate::machine_ir::ConditionCode;
        // loop: cmp a, 10; jge done; cmp a, 5; je next; inc: ...; done: use k
        let mut func = MachineFunction::new("f");
        let (a, k) = (func.alloc_vreg(), func.alloc_vreg());
        let reg = |v| MachineOperand::Register(MachineRegister::Virtual(v));
        let set = |v, n| MachineInstruction::Move {
            dst: reg(v),
            src: MachineOperand::Immediate(n),
        };
        let exit = |n, cc, target: &str| {
            [
                MachineInstruction::Compare {
                    lhs: reg(a),
                    rhs: MachineOperand::Immediate(n),
                },
                MachineInstruction::BranchCc {
                    cc,
                    target: target.to_string(),
                },
            ]
        };
        let jump = |target: &str| MachineInstruction::Branch {
            target: target.to_string(),
        };
        func.blocks[0].instructions = vec![set(a, 0), set(k, 7), jump("loop")];
        let head = func.create_block("loop") as usize;
        let mut body = exit(10, ConditionCode::GreaterOrEqual, "done").to_vec();
        body.extend(exit(5, ConditionCode::Equal, "next"));
        body.push(jump("next"));
        func.blocks[head].instructions = body;
        let next = func.create_block("next") as usize;
        func.blocks[next].instructions = vec![
            MachineInstruction::Add {
                dst: reg(a),
                src: MachineOperand::Immediate(1),
            },
            jump("loop"),
        ];
        let done = func.create_block("done") as usize;
        func.blocks[done].instructions = vec![
            MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0))),
                src: reg(k),
            },
            MachineInstruction::Return,
        ];
        func.split_side_exits();
        assert!(func.blocks.iter().all(|b| b.side_exit().is_none()));
        let liveness = LivenessAnalysis::compute(&mut func);
        for block in func.blocks.iter().filter(|b| b.label != "entry") {
            assert!(
                liveness.live_in[&block.id].contains(&MachineRegister::Virtual(k)),
                "{} loses the value read after the loop",
                block.label
            );
        }
    }

    #[test]
    fn vector_spills_preserve_width_class_and_copy_chains() {
        use crate::{opt::VectorType, targets::aarch64::AArch64RegisterFile};
        let x86 = X86_64RegisterFile::sysv();
        for file in [&x86 as &dyn RegisterFile, &AArch64RegisterFile] {
            let mut func = MachineFunction::new("vector_pressure");
            let regs: Vec<_> = (0..40).map(|_| func.alloc_fp_vreg()).collect();
            let op = |v| MachineOperand::Register(MachineRegister::Virtual(v));
            let initial = file.allocatable_for_class(RegisterClass::Float)[0];
            let block = func.entry_block_mut();
            for &reg in &regs {
                block.push(MachineInstruction::Move {
                    dst: op(reg),
                    src: MachineOperand::Register(MachineRegister::Physical(initial)),
                });
            }
            for &reg in &regs[1..] {
                block.push(MachineInstruction::VectorAdd {
                    dst: op(regs[0]),
                    src: op(reg),
                    vec_type: VectorType::v4f32(),
                });
            }
            let result = LinearScanAllocator::new(file).allocate(&mut func).unwrap();
            assert!(
                !result.vreg_map.is_empty(),
                "valid FP assignments must not trigger all-spill fallback"
            );
            assert!(!result.spill_map.is_empty(), "fixture must spill");
            for (v, slot) in &result.spill_map {
                assert_eq!(result.spill_size_map[v], 16);
                assert_eq!(slot % 16, 0);
            }
            for inst in func.blocks.iter().flat_map(|b| &b.instructions) {
                let value = match inst {
                    MachineInstruction::Load { dst, size, .. } => Some((dst, size)),
                    MachineInstruction::Store { src, size, .. } => Some((src, size)),
                    _ => None,
                };
                if let Some((value, size)) = value {
                    assert_eq!(*size, 16);
                    assert!(
                        matches!(value, MachineOperand::Register(MachineRegister::Physical(p))
                        if file.allocatable_for_class(RegisterClass::Float).contains(p)
                            || file.reserved_for_class(RegisterClass::Float).contains(p))
                    );
                }
            }
        }
    }

    #[test]
    fn vector_width_propagates_backwards_through_moves() {
        let mut func = MachineFunction::new("copies");
        let regs: Vec<_> = (0..4).map(|_| func.alloc_fp_vreg()).collect();
        let op = |v| MachineOperand::Register(MachineRegister::Virtual(v));
        for i in 0..3 {
            func.entry_block_mut().push(MachineInstruction::Move {
                dst: op(regs[i + 1]),
                src: op(regs[i]),
            });
        }
        func.entry_block_mut().push(MachineInstruction::VectorAdd {
            dst: op(regs[3]),
            src: op(regs[3]),
            vec_type: crate::opt::VectorType::v4f32(),
        });
        let widths = spill_widths(&func).unwrap();
        for reg in regs {
            assert_eq!(widths[&reg], 16);
        }
    }

    #[test]
    fn test_half_open_interval_overlap_semantics() {
        let s_0_3 = LiveSegment::new(0, 3);
        let s_3_6 = LiveSegment::new(3, 6);
        let s_4_7 = LiveSegment::new(4, 7);
        let s_2_5 = LiveSegment::new(2, 5);

        // [0, 3) vs [3, 6) -> touching boundary, no overlap
        assert!(!s_0_3.overlaps(&s_3_6));
        assert!(!s_3_6.overlaps(&s_0_3));

        // [0, 3) vs [4, 7) -> completely disjoint, no overlap
        assert!(!s_0_3.overlaps(&s_4_7));

        // [0, 3) vs [2, 5) -> overlapping at 2, overlap true
        assert!(s_0_3.overlaps(&s_2_5));
        assert!(s_2_5.overlaps(&s_0_3));

        // [2, 5) vs [3, 6) -> overlapping on [3, 5), overlap true
        assert!(s_2_5.overlaps(&s_3_6));
    }

    #[test]
    fn test_exact_liveness_and_range_expiration() {
        let mut func = MachineFunction::new("test_linear");
        let v0 = func.alloc_vreg();
        let v1 = func.alloc_vreg();
        let v2 = func.alloc_vreg();

        let entry = func.entry_block_mut();
        // 0: v0 = 10
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(v0)),
            src: MachineOperand::Immediate(10),
        });
        // 1: v1 = 20
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(v1)),
            src: MachineOperand::Immediate(20),
        });
        // 2: Add v0, v1 (v1 dies here at pos 3)
        entry.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(v0)),
            src: MachineOperand::Register(MachineRegister::Virtual(v1)),
        });
        // 3: v2 = 30 (starts at pos 3)
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(v2)),
            src: MachineOperand::Immediate(30),
        });
        // 4: Add v0, v2
        entry.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(v0)),
            src: MachineOperand::Register(MachineRegister::Virtual(v2)),
        });
        // 5: Return v0
        entry.push(MachineInstruction::Return);

        let liveness = LivenessAnalysis::compute(&mut func);
        let ranges = liveness.build_live_ranges(&func);

        let r_v1 = ranges.iter().find(|r| r.vreg == v1).expect("v1 range");
        let r_v2 = ranges.iter().find(|r| r.vreg == v2).expect("v2 range");

        // v1 is live [1, 3), v2 is live [3, 5) -> they must NOT overlap!
        assert_eq!(r_v1.segments, vec![LiveSegment::new(1, 3)]);
        assert_eq!(r_v2.segments, vec![LiveSegment::new(3, 5)]);
        assert!(!r_v1.overlaps(r_v2));
    }

    #[test]
    fn test_spill_slot_lifetime_reuse() {
        let mut manager = SpillSlotManager::new();
        let seg1 = vec![LiveSegment::new(0, 5)];
        let seg2 = vec![LiveSegment::new(5, 10)];
        let seg3 = vec![LiveSegment::new(3, 8)];

        let slot1 = manager.allocate_slot(RegisterClass::Gpr, 8, 8, &seg1, 0);
        let slot2 = manager.allocate_slot(RegisterClass::Gpr, 8, 8, &seg2, 0);
        // seg1 and seg2 do not overlap, so slot2 must reuse slot1
        assert_eq!(slot1, slot2);

        // seg3 overlaps with seg2, so it cannot reuse and gets a distinct offset
        let slot3 = manager.allocate_slot(RegisterClass::Gpr, 8, 8, &seg3, 0);
        assert_ne!(slot1, slot3);
    }

    #[test]
    fn test_verifier_rejects_interfering_assignment() {
        let mut func = MachineFunction::new("test_verifier_interference");
        let v0 = func.alloc_vreg();
        let v1 = func.alloc_vreg();
        let reg_file = X86_64RegisterFile::sysv();
        let p = reg_file.allocatable_for_class(RegisterClass::Gpr)[0];

        let mut r0 = LiveRange::new(v0, RegisterClass::Gpr);
        r0.add_segment(0, 4);
        r0.assigned_reg = Some(p);
        let mut r1 = LiveRange::new(v1, RegisterClass::Gpr);
        r1.add_segment(2, 6);
        r1.assigned_reg = Some(p);

        let vreg_map = HashMap::from_iter([(v0, p), (v1, p)]);
        let err = AllocationVerifier::verify(
            &func,
            &vreg_map,
            &HashMap::default(),
            &HashSet::default(),
            &[r0, r1],
            &[],
            &HashSet::default(),
            &HashMap::default(),
            &reg_file,
        )
        .expect_err("two overlapping ranges in one register must be rejected");
        assert!(matches!(
            err,
            VerificationError::LiveRangeInterference { .. }
        ));
    }

    #[test]
    fn test_caller_saved_across_call_uses_local_split() {
        let mut func = MachineFunction::new("test_call_clobber");
        let v0 = func.alloc_vreg();

        let entry = func.entry_block_mut();
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(v0)),
            src: MachineOperand::Immediate(42),
        });
        entry.push(MachineInstruction::Call {
            target: MachineOperand::Symbol("dummy_call".to_string()),
            num_args: 0,
        });
        entry.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(v0)),
            src: MachineOperand::Immediate(1),
        });
        entry.push(MachineInstruction::Return);

        let reg_file = X86_64RegisterFile::sysv();
        let allocator = LinearScanAllocator::new(&reg_file);
        let res = allocator
            .allocate(&mut func)
            .expect("allocation must pass verification");

        let post_call_piece = res
            .vreg_map
            .iter()
            .find(|(vreg, _)| **vreg != v0)
            .map(|(_, reg)| *reg)
            .expect("splitting creates a distinct post-call virtual register");
        assert_ne!(
            post_call_piece,
            PhysicalRegister::gpr(0),
            "the split value must not overwrite the call's RAX return"
        );
    }

    #[test]
    fn test_call_site_lookup_handles_sparse_block_ids() {
        let mut func = MachineFunction::new("test_sparse_call_block_id");
        let v0 = func.alloc_vreg();

        let entry = func.entry_block_mut();
        entry.id = 7;
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(v0)),
            src: MachineOperand::Immediate(42),
        });
        entry.push(MachineInstruction::Call {
            target: MachineOperand::Symbol("dummy_call".to_string()),
            num_args: 0,
        });
        entry.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(v0)),
            src: MachineOperand::Immediate(1),
        });
        entry.push(MachineInstruction::Return);

        let reg_file = X86_64RegisterFile::sysv();
        let allocator = LinearScanAllocator::new(&reg_file);
        allocator
            .allocate(&mut func)
            .expect("allocation must support sparse block IDs");
    }

    #[test]
    fn results_are_saved_without_a_register() {
        let v = MachineOperand::Register(MachineRegister::Virtual(VirtualRegister(1)));
        let rax = MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(0)));
        let slot = MachineOperand::StackSlot(-8);
        let result = MachineInstruction::Move {
            dst: v.clone(),
            src: rax.clone(),
        };
        let save = |src| MachineInstruction::Store {
            dst: slot.clone(),
            src,
            size: 8,
        };
        let load = MachineInstruction::Load {
            dst: v.clone(),
            src: slot.clone(),
            size: 8,
        };
        let mut code = vec![result.clone(), save(v.clone()), load.clone()];
        LinearScanAllocator::save_results_directly(&mut code, |_| false);
        assert_eq!(code, [save(rax), load.clone()]);
        let read = MachineInstruction::Compare {
            lhs: v.clone(),
            rhs: MachineOperand::Immediate(0),
        };
        // Read before it is loaded, or perhaps in another block.
        let needed = vec![result.clone(), save(v.clone()), read, load];
        let mut code = needed.clone();
        LinearScanAllocator::save_results_directly(&mut code, |_| false);
        assert_eq!(code, needed);
        let unknown = vec![result, save(v)];
        let mut code = unknown.clone();
        LinearScanAllocator::save_results_directly(&mut code, |_| false);
        assert_eq!(code, unknown);
        LinearScanAllocator::save_results_directly(&mut code, |_| true);
        assert_eq!(code.len(), 1);
    }

    #[test]
    fn test_call_boundary_saves_live_value_in_caller_saved_register() {
        let mut func = MachineFunction::new("test_call_boundary_split");
        let reg_file = X86_64RegisterFile::sysv();
        let allocator = LinearScanAllocator::new(&reg_file);
        let count = reg_file.callee_saved_for_class(RegisterClass::Gpr).len() + 1;
        let vregs: Vec<_> = (0..count).map(|_| func.alloc_vreg()).collect();

        let entry = func.entry_block_mut();
        for &vreg in &vregs {
            entry.push(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(vreg)),
                src: MachineOperand::Immediate(7),
            });
        }
        entry.push(MachineInstruction::Call {
            target: MachineOperand::Symbol("dummy_call".to_string()),
            num_args: 0,
        });
        for &vreg in &vregs {
            entry.push(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(vreg)),
                rhs: MachineOperand::Immediate(0),
            });
        }
        entry.push(MachineInstruction::Return);

        let allocation = allocator
            .allocate(&mut func)
            .expect("call-boundary preservation must pass allocation verification");
        let caller_saved_value = vregs
            .iter()
            .find(|vreg| {
                allocation.vreg_map.get(vreg).is_some_and(|reg| {
                    reg_file
                        .caller_saved_for_class(RegisterClass::Gpr)
                        .contains(reg)
                })
            })
            .expect("callee-saved pressure should select a caller-saved register");
        assert!(!allocation.spill_map.contains_key(caller_saved_value));

        let instructions = &func.blocks[0].instructions;
        let call_pos = instructions
            .iter()
            .position(|inst| matches!(inst, MachineInstruction::Call { .. }))
            .unwrap();
        assert!(
            instructions[..call_pos].iter().any(|inst| matches!(
                inst,
                MachineInstruction::Store {
                    dst: MachineOperand::StackSlot(_),
                    ..
                }
            )),
            "the live value must be saved before the call"
        );
        assert!(
            instructions[call_pos + 1..].iter().any(|inst| matches!(
                inst,
                MachineInstruction::Load {
                    src: MachineOperand::StackSlot(_),
                    ..
                }
            )),
            "the live value must be restored after the call"
        );
    }

    /// `x = xmm0; loop { x += x; if .. call f }; use x`, where the block with
    /// the call is cold. Returns the function and its blocks: entry, loop,
    /// call, latch, exit.
    fn float_loop_with_rare_call() -> (MachineFunction, VirtualRegister) {
        let mut func = MachineFunction::new("rare_call");
        let x = func.alloc_fp_vreg();
        let n = func.alloc_vreg();
        let float = MachineOperand::Register(MachineRegister::Virtual(x));
        let count = MachineOperand::Register(MachineRegister::Virtual(n));
        let jump = |target: &str| MachineInstruction::Branch {
            target: target.to_string(),
        };
        let test = |target: &str| {
            [
                MachineInstruction::Compare {
                    lhs: count.clone(),
                    rhs: MachineOperand::Immediate(9),
                },
                MachineInstruction::BranchCc {
                    cc: crate::machine_ir::ConditionCode::Equal,
                    target: target.to_string(),
                },
            ]
        };
        let labels = ["loop", "call", "latch", "exit"];
        let ids = labels.map(|label| func.create_block(label) as usize);
        let physical = |reg| MachineOperand::Register(MachineRegister::Physical(reg));
        func.blocks[0].instructions = vec![
            MachineInstruction::Move {
                dst: float.clone(),
                src: physical(PhysicalRegister::xmm(0)),
            },
            MachineInstruction::Move {
                dst: count.clone(),
                src: MachineOperand::Immediate(0),
            },
            jump("loop"),
        ];
        let mut body = vec![MachineInstruction::FAdd {
            dst: float.clone(),
            src: float.clone(),
            size: 8,
        }];
        body.extend(test("call"));
        body.push(jump("latch"));
        func.blocks[ids[0]].instructions = body;
        func.blocks[ids[1]].is_cold = true;
        func.blocks[ids[1]].instructions = vec![
            MachineInstruction::Call {
                target: MachineOperand::Symbol("f".to_string()),
                num_args: 0,
            },
            jump("latch"),
        ];
        let mut latch = vec![MachineInstruction::Add {
            dst: count.clone(),
            src: MachineOperand::Immediate(1),
        }];
        latch.extend(test("exit"));
        latch.push(jump("loop"));
        func.blocks[ids[2]].instructions = latch;
        func.blocks[ids[3]].instructions = vec![
            MachineInstruction::Move {
                dst: physical(PhysicalRegister::xmm(0)),
                src: float,
            },
            MachineInstruction::Return,
        ];
        func.rebuild_cfg();
        (func, x)
    }

    #[test]
    fn test_float_crossing_a_rare_call_is_saved_only_there() {
        let (mut func, x) = float_loop_with_rare_call();
        let reg_file = X86_64RegisterFile::sysv();
        let allocation = LinearScanAllocator::new(&reg_file)
            .allocate(&mut func)
            .expect("allocates");
        assert!(allocation.vreg_map.contains_key(&x), "in a register");
        let touches_memory = |inst: &MachineInstruction| {
            matches!(
                inst,
                MachineInstruction::Store {
                    dst: MachineOperand::StackSlot(_),
                    ..
                } | MachineInstruction::Load {
                    src: MachineOperand::StackSlot(_),
                    ..
                }
            )
        };
        for block in &func.blocks {
            let instructions = &block.instructions;
            if block.label != "call" {
                assert!(!instructions.iter().any(touches_memory), "{block:?}");
                continue;
            }
            let call = instructions
                .iter()
                .position(|inst| matches!(inst, MachineInstruction::Call { .. }))
                .expect("the call");
            assert!(instructions[..call].iter().any(touches_memory), "saved");
            assert!(instructions[call..].iter().any(touches_memory), "restored");
        }
    }

    #[test]
    fn test_float_defined_in_the_block_of_the_call_is_saved_again() {
        // The copy made on entry to the block is out of date by the call.
        let (mut func, x) = float_loop_with_rare_call();
        let float = MachineOperand::Register(MachineRegister::Virtual(x));
        let call = func.blocks.iter_mut().find(|b| b.label == "call").unwrap();
        call.instructions.insert(
            0,
            MachineInstruction::FAdd {
                dst: float.clone(),
                src: float,
                size: 8,
            },
        );
        let reg_file = X86_64RegisterFile::sysv();
        LinearScanAllocator::new(&reg_file)
            .allocate(&mut func)
            .expect("allocates");
        let call = func.blocks.iter().find(|b| b.label == "call").unwrap();
        let position = |wanted: fn(&MachineInstruction) -> bool| {
            call.instructions.iter().rposition(wanted).expect("present")
        };
        let last_write = position(|inst| matches!(inst, MachineInstruction::FAdd { .. }));
        let last_save = position(|inst| matches!(inst, MachineInstruction::Store { .. }));
        let the_call = position(|inst| matches!(inst, MachineInstruction::Call { .. }));
        assert!(last_write < last_save && last_save < the_call, "{call:?}");
    }

    #[test]
    fn test_value_dying_at_call_does_not_get_preservation_slot() {
        let mut func = MachineFunction::new("test_call_argument_lifetime");
        let value = func.alloc_vreg();
        let entry = func.entry_block_mut();
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(value)),
            src: MachineOperand::Immediate(7),
        });
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister(1))),
            src: MachineOperand::Register(MachineRegister::Virtual(value)),
        });
        entry.push(MachineInstruction::Call {
            target: MachineOperand::Symbol("dummy_call".to_string()),
            num_args: 1,
        });
        entry.push(MachineInstruction::Return);

        let reg_file = X86_64RegisterFile::sysv();
        let allocator = LinearScanAllocator::new(&reg_file);
        let allocation = allocator
            .allocate(&mut func)
            .expect("call argument allocation should pass verification");
        assert!(
            reg_file
                .caller_saved_for_class(RegisterClass::Gpr)
                .contains(&allocation.vreg_map[&value])
        );
        assert!(
            !func.blocks[0].instructions.iter().any(|inst| matches!(
                inst,
                MachineInstruction::Store {
                    dst: MachineOperand::StackSlot(_),
                    ..
                } | MachineInstruction::Load {
                    src: MachineOperand::StackSlot(_),
                    ..
                }
            )),
            "a value dead after the call should not get a preservation slot"
        );
    }

    /// Inlining removes a call but keeps the moves into its argument
    /// registers. A value that is live there must not be in one of them.
    #[test]
    fn live_values_avoid_explicitly_written_registers() {
        let file = X86_64RegisterFile::sysv();
        for class in [RegisterClass::Gpr, RegisterClass::Float] {
            for &fixed in file.allocatable_for_class(class) {
                let mut func = MachineFunction::new("inlined_argument");
                let mut fresh = || match class {
                    RegisterClass::Gpr => func.alloc_vreg(),
                    RegisterClass::Float => func.alloc_fp_vreg(),
                };
                let (live, arg) = (fresh(), fresh());
                let op = |v| MachineOperand::Register(MachineRegister::Virtual(v));
                let phys = MachineOperand::Register(MachineRegister::Physical(fixed));
                let slot = MachineOperand::StackSlot;
                for (dst, src) in [
                    (op(live), slot(-8)),
                    (op(arg), slot(-16)),
                    (phys.clone(), op(arg)),
                    (slot(-24), phys.clone()),
                    (slot(-32), op(live)),
                ] {
                    func.entry_block_mut()
                        .push(MachineInstruction::Move { dst, src });
                }
                func.entry_block_mut().push(MachineInstruction::Return);
                func.stack_size = 32;
                let result = LinearScanAllocator::new(&file).allocate(&mut func).unwrap();
                assert_ne!(result.vreg_map.get(&live), Some(&fixed), "{fixed:?}");
            }
        }
    }

    #[test]
    fn test_verifier_failure_retries_with_conservative_spilling() {
        struct DeliberatelyInvalidRegisterFile;

        impl RegisterFile for DeliberatelyInvalidRegisterFile {
            fn registers(&self) -> &[PhysicalRegister] {
                static REGISTERS: [PhysicalRegister; 1] = [PhysicalRegister(0)];
                &REGISTERS
            }

            fn allocatable(&self) -> &[PhysicalRegister] {
                self.registers()
            }

            fn caller_saved(&self) -> &[PhysicalRegister] {
                self.registers()
            }

            fn callee_saved(&self) -> &[PhysicalRegister] {
                &[]
            }

            fn reserved(&self) -> &[PhysicalRegister] {
                self.registers()
            }

            fn scratch_for_class(
                &self,
                class: RegisterClass,
            ) -> (PhysicalRegister, PhysicalRegister) {
                match class {
                    RegisterClass::Gpr => (PhysicalRegister(1), PhysicalRegister(2)),
                    RegisterClass::Float => (PhysicalRegister::xmm(15), PhysicalRegister::xmm(14)),
                }
            }
        }

        let mut func = MachineFunction::new("test_verified_retry");
        let value = func.alloc_vreg();
        let entry = func.entry_block_mut();
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(value)),
            src: MachineOperand::Immediate(42),
        });
        entry.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(value)),
            src: MachineOperand::Immediate(1),
        });
        entry.push(MachineInstruction::Return);

        let allocator = LinearScanAllocator::new(&DeliberatelyInvalidRegisterFile);
        let allocation = allocator
            .allocate(&mut func)
            .expect("the conservative retry should spill after reserved-register rejection");
        assert!(allocation.vreg_map.is_empty());
        assert!(allocation.spill_map.contains_key(&value));
    }

    #[test]
    fn reuse_registers_between_disjoint_definitions() {
        let file = X86_64RegisterFile::sysv();
        let mut func = MachineFunction::new("disjoint_definitions");
        let pressure = file.allocatable_for_class(RegisterClass::Gpr).len();
        let outer: Vec<_> = (0..pressure).map(|_| func.alloc_vreg()).collect();
        let inner: Vec<_> = (0..pressure).map(|_| func.alloc_vreg()).collect();
        let entry = func.entry_block_mut();
        for group in [&outer, &inner, &outer] {
            for &v in group {
                entry.push(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(v)),
                    src: MachineOperand::Immediate(7),
                });
            }
            for &v in group {
                entry.push(MachineInstruction::Compare {
                    lhs: MachineOperand::Register(MachineRegister::Virtual(v)),
                    rhs: MachineOperand::Immediate(0),
                });
            }
        }
        entry.push(MachineInstruction::Return);
        let result = LinearScanAllocator::new(&file).allocate(&mut func).unwrap();
        eprintln!(
            "GPRs={pressure} spills={} bytes={}",
            result.scalar_spills, result.total_spill_bytes
        );
        assert_eq!(result.scalar_spills, 0);
    }

    #[test]
    fn test_linear_scan_evicts_farther_next_use() {
        let mut func = MachineFunction::new("test_next_use_eviction");
        let reg_file = X86_64RegisterFile::sysv();
        let allocator = LinearScanAllocator::new(&reg_file);
        let pressure = reg_file.allocatable_for_class(RegisterClass::Gpr).len() + 1;
        let vregs: Vec<_> = (0..pressure).map(|_| func.alloc_vreg()).collect();

        let entry = func.entry_block_mut();
        for &vreg in &vregs {
            entry.push(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(vreg)),
                src: MachineOperand::Immediate(1),
            });
        }
        // The newest value is used first, so it has the closest next use.
        for &vreg in vregs.iter().rev() {
            entry.push(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(vreg)),
                rhs: MachineOperand::Immediate(0),
            });
        }
        entry.push(MachineInstruction::Return);

        let result = allocator
            .allocate(&mut func)
            .expect("eviction and rewritten spills must pass verification");
        assert!(
            result.spill_map.contains_key(&vregs[0]),
            "the farthest-next-use interval should be evicted"
        );
        assert!(
            result.vreg_map.contains_key(vregs.last().unwrap()),
            "the nearer-next-use interval should keep a register"
        );
    }

    #[test]
    fn test_spill_priority_protects_dense_loop_weighted_uses() {
        let mut hot = LiveInterval::new(VirtualRegister(0), RegisterClass::Gpr);
        hot.use_positions = vec![1, 2, 3];
        let mut cold = LiveInterval::new(VirtualRegister(1), RegisterClass::Gpr);
        cold.use_positions = vec![1];
        let weights = [1, 10, 10, 10];

        assert!(
            LinearScanAllocator::spill_priority(&hot, 0, &weights)
                > LinearScanAllocator::spill_priority(&cold, 0, &weights),
            "dense, loop-weighted future uses should make an interval more expensive to spill"
        );
    }

    #[test]
    fn test_single_block_zero_arg_call_splits_local_live_range() {
        let mut func = MachineFunction::new("test_local_call_split");
        let live_value = func.alloc_vreg();
        let call_result = func.alloc_vreg();
        let entry = func.entry_block_mut();
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
            src: MachineOperand::Immediate(41),
        });
        entry.push(MachineInstruction::Call {
            target: MachineOperand::Symbol("zero_arg".to_string()),
            num_args: 0,
        });
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(call_result)),
            src: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister::gpr(0))),
        });
        entry.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
            src: MachineOperand::Immediate(1),
        });
        entry.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(call_result)),
            src: MachineOperand::Register(MachineRegister::Virtual(live_value)),
        });
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Physical(PhysicalRegister::gpr(0))),
            src: MachineOperand::Register(MachineRegister::Virtual(call_result)),
        });
        entry.push(MachineInstruction::Return);

        let reg_file = X86_64RegisterFile::sysv();
        let allocator = LinearScanAllocator::new(&reg_file);
        let result = allocator
            .allocate(&mut func)
            .expect("local call split should pass allocation verification");

        assert_eq!(func.vreg_count, 3, "one post-call piece should be created");
        let call_index = func.blocks[0]
            .instructions
            .iter()
            .position(|inst| matches!(inst, MachineInstruction::Call { .. }))
            .expect("call remains in the block");
        assert!(
            func.blocks[0].instructions[..call_index]
                .iter()
                .any(|inst| matches!(inst, MachineInstruction::Store { .. })),
            "the reaching definition should be snapshotted before the call"
        );
        assert!(
            matches!(
                func.blocks[0].instructions[call_index + 1],
                MachineInstruction::Load { .. }
            ),
            "reload should create the post-call piece"
        );
        let post_call_piece = VirtualRegister(2);
        assert!(
            result.vreg_map.contains_key(&post_call_piece)
                || result.spill_map.contains_key(&post_call_piece)
        );
        assert_ne!(
            result.vreg_map.get(&post_call_piece),
            Some(&PhysicalRegister::gpr(0)),
            "the reload must not overwrite the call's RAX return value"
        );
    }

    #[test]
    fn test_zero_arg_call_split_reaches_dominated_join_uses() {
        let mut func = MachineFunction::new("test_dominated_call_split");
        let left_id = func.create_block("left");
        let right_id = func.create_block("right");
        let join_id = func.create_block("join");
        let live_value = func.alloc_vreg();

        {
            let entry = func.entry_block_mut();
            entry.push(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
                src: MachineOperand::Immediate(41),
            });
            entry.push(MachineInstruction::Call {
                target: MachineOperand::Symbol("zero_arg".to_string()),
                num_args: 0,
            });
            entry.push(MachineInstruction::BranchCc {
                cc: crate::machine_ir::ConditionCode::Equal,
                target: "left".to_string(),
            });
            entry.push(MachineInstruction::Branch {
                target: "right".to_string(),
            });
        }
        func.blocks[left_id as usize].push(MachineInstruction::Branch {
            target: "join".to_string(),
        });
        func.blocks[right_id as usize].push(MachineInstruction::Branch {
            target: "join".to_string(),
        });
        func.blocks[join_id as usize].push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
            src: MachineOperand::Immediate(1),
        });
        func.blocks[join_id as usize].push(MachineInstruction::Return);

        let reg_file = X86_64RegisterFile::sysv();
        let allocator = LinearScanAllocator::new(&reg_file);
        let result = allocator
            .allocate(&mut func)
            .expect("a call dominating the join use should be safely split");

        let post_call_piece = VirtualRegister(1);
        assert_eq!(func.vreg_count, 2);
        assert!(
            result.vreg_map.contains_key(&post_call_piece)
                || result.spill_map.contains_key(&post_call_piece)
        );
        assert!(
            func.blocks[join_id as usize]
                .instructions
                .iter()
                .any(|inst| matches!(inst, MachineInstruction::Add { .. }))
        );
    }

    #[test]
    fn test_call_split_falls_back_when_join_bypasses_call() {
        let mut func = MachineFunction::new("test_non_dominated_call_fallback");
        let call_path_id = func.create_block("call_path");
        let bypass_path_id = func.create_block("bypass_path");
        let join_id = func.create_block("join");
        let live_value = func.alloc_vreg();

        {
            let entry = func.entry_block_mut();
            entry.push(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
                src: MachineOperand::Immediate(41),
            });
            entry.push(MachineInstruction::BranchCc {
                cc: crate::machine_ir::ConditionCode::Equal,
                target: "call_path".to_string(),
            });
            entry.push(MachineInstruction::Branch {
                target: "bypass_path".to_string(),
            });
        }
        func.blocks[call_path_id as usize].push(MachineInstruction::Call {
            target: MachineOperand::Symbol("zero_arg".to_string()),
            num_args: 0,
        });
        func.blocks[call_path_id as usize].push(MachineInstruction::Branch {
            target: "join".to_string(),
        });
        func.blocks[bypass_path_id as usize].push(MachineInstruction::Branch {
            target: "join".to_string(),
        });
        func.blocks[join_id as usize].push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
            src: MachineOperand::Immediate(1),
        });
        func.blocks[join_id as usize].push(MachineInstruction::Return);

        let reg_file = X86_64RegisterFile::sysv();
        let allocator = LinearScanAllocator::new(&reg_file);
        allocator
            .allocate(&mut func)
            .expect("the conservative preservation path should remain valid");
        assert_eq!(
            func.vreg_count, 1,
            "a use reachable by bypassing the call must not receive a split piece"
        );
    }

    #[test]
    fn test_call_split_falls_back_for_mixed_inside_and_exit_edges() {
        let mut func = MachineFunction::new("test_mixed_call_split_exit_edges");
        let call_path_id = func.create_block("call_path");
        let mixed_exit_id = func.create_block("mixed_exit");
        let inside_id = func.create_block("inside");
        let bypass_id = func.create_block("bypass");
        let join_id = func.create_block("join");
        let live_value = func.alloc_vreg();

        {
            let entry = func.entry_block_mut();
            entry.push(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
                src: MachineOperand::Immediate(41),
            });
            entry.push(MachineInstruction::BranchCc {
                cc: crate::machine_ir::ConditionCode::Equal,
                target: "call_path".to_string(),
            });
            entry.push(MachineInstruction::Branch {
                target: "bypass".to_string(),
            });
        }
        func.blocks[call_path_id as usize].push(MachineInstruction::Call {
            target: MachineOperand::Symbol("zero_arg".to_string()),
            num_args: 0,
        });
        func.blocks[call_path_id as usize].push(MachineInstruction::Branch {
            target: "mixed_exit".to_string(),
        });
        {
            let mixed_exit = &mut func.blocks[mixed_exit_id as usize];
            mixed_exit.push(MachineInstruction::BranchCc {
                cc: crate::machine_ir::ConditionCode::Equal,
                target: "inside".to_string(),
            });
            mixed_exit.push(MachineInstruction::Branch {
                target: "join".to_string(),
            });
        }
        func.blocks[inside_id as usize].push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
            src: MachineOperand::Immediate(1),
        });
        func.blocks[inside_id as usize].push(MachineInstruction::Branch {
            target: "join".to_string(),
        });
        func.blocks[bypass_id as usize].push(MachineInstruction::Branch {
            target: "join".to_string(),
        });
        func.blocks[join_id as usize].push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
            src: MachineOperand::Immediate(1),
        });
        func.blocks[join_id as usize].push(MachineInstruction::Return);

        let liveness = LivenessAnalysis::compute(&mut func);
        let constraints = LinearScanAllocator::split_local_call_intervals(
            &mut func,
            &liveness,
            PhysicalRegister::gpr(0),
        );

        assert!(constraints.is_empty());
        assert_eq!(
            func.vreg_count, 1,
            "mixed inside/outside successors must use the conservative spill path"
        );
        assert!(
            func.blocks
                .iter()
                .flat_map(|block| &block.instructions)
                .all(|inst| !matches!(
                    inst,
                    MachineInstruction::Load { .. } | MachineInstruction::Store { .. }
                )),
            "a rejected split must not add snapshots or copybacks"
        );
    }

    #[test]
    fn test_call_split_copies_back_and_refreshes_loop_snapshot() {
        let mut func = MachineFunction::new("test_loop_call_split");
        let loop_id = func.create_block("loop");
        let exit_id = func.create_block("exit");
        let live_value = func.alloc_vreg();

        func.entry_block_mut().push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
            src: MachineOperand::Immediate(41),
        });
        func.entry_block_mut().push(MachineInstruction::Branch {
            target: "loop".to_string(),
        });
        func.blocks[loop_id as usize].push(MachineInstruction::Call {
            target: MachineOperand::Symbol("zero_arg".to_string()),
            num_args: 0,
        });
        func.blocks[loop_id as usize].push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
            src: MachineOperand::Immediate(1),
        });
        func.blocks[loop_id as usize].push(MachineInstruction::BranchCc {
            cc: crate::machine_ir::ConditionCode::Equal,
            target: "loop".to_string(),
        });
        func.blocks[loop_id as usize].push(MachineInstruction::Branch {
            target: "exit".to_string(),
        });
        func.blocks[exit_id as usize].push(MachineInstruction::Return);

        let reg_file = X86_64RegisterFile::sysv();
        let allocator = LinearScanAllocator::new(&reg_file);
        let result = allocator
            .allocate(&mut func)
            .expect("loop call splitting should preserve the loop-carried value");
        assert_eq!(
            func.vreg_count, 2,
            "a loop call should receive a post-call piece"
        );
        assert!(
            result.vreg_map.contains_key(&VirtualRegister(1))
                || result.spill_map.contains_key(&VirtualRegister(1))
        );
        let loop_instructions = &func.blocks[loop_id as usize].instructions;
        let call_index = loop_instructions
            .iter()
            .position(|inst| matches!(inst, MachineInstruction::Call { .. }))
            .expect("loop call remains in the block");
        assert!(
            loop_instructions[call_index + 1..]
                .iter()
                .any(|inst| matches!(inst, MachineInstruction::Store { .. })),
            "the loop backedge must refresh the call snapshot"
        );
    }

    /// When the call throws, nothing after it runs, so what the handler reads
    /// must be in memory or in a register that the unwinder restores.
    #[test]
    fn values_of_a_handler_do_not_depend_on_code_after_the_call() {
        // More values than there are callee-saved registers.
        for count in [1, 12] {
            let mut func = MachineFunction::new("guarded");
            let pad = func.create_block("pad");
            func.blocks[pad as usize].is_landing_pad = true;
            func.eh_landing_pads
                .insert("pad".into(), crate::machine_ir::MachineEhKind::Catch);
            let values: Vec<_> = (0..count).map(|_| func.alloc_vreg()).collect();
            let result = func.alloc_vreg();
            let reg = |v| MachineOperand::Register(MachineRegister::Virtual(v));
            let entry = func.entry_block_mut();
            entry.eh_landing_pad = Some("pad".into());
            for (i, v) in values.iter().enumerate() {
                entry.push(MachineInstruction::Move {
                    dst: reg(*v),
                    src: MachineOperand::Immediate(i as i64),
                });
            }
            entry.push(MachineInstruction::Call {
                target: MachineOperand::Symbol("may_throw".into()),
                num_args: 0,
            });
            entry.push(MachineInstruction::Move {
                dst: reg(result),
                src: MachineOperand::phys(0),
            });
            for v in &values {
                entry.push(MachineInstruction::Add {
                    dst: reg(result),
                    src: reg(*v),
                });
            }
            entry.push(MachineInstruction::Return);
            for v in &values {
                func.blocks[pad as usize].push(MachineInstruction::Add {
                    dst: reg(values[0]),
                    src: reg(*v),
                });
            }
            func.blocks[pad as usize].push(MachineInstruction::Return);

            let reg_file = X86_64RegisterFile::sysv();
            let allocation = LinearScanAllocator::new(&reg_file)
                .allocate(&mut func)
                .expect("allocates");
            for v in &values {
                let kept = allocation.spill_map.contains_key(v)
                    || allocation
                        .vreg_map
                        .get(v)
                        .is_some_and(|r| reg_file.callee_saved().contains(r));
                assert!(kept, "{v:?} of {count} is lost when the call throws");
            }
            let entry = func.entry_block();
            assert!(
                matches!(
                    entry.instructions.last(),
                    Some(MachineInstruction::Branch { .. })
                ) && entry
                    .instructions
                    .iter()
                    .rev()
                    .nth(1)
                    .is_some_and(|i| matches!(i, MachineInstruction::Call { .. })),
                "the guarded block ends with its call"
            );
        }
    }

    #[test]
    fn test_pre_call_branch_gets_no_copy_of_the_post_call_value() {
        // A `while` loop whose condition test shares the block with the
        // loop body branches *before* the body's call. Copybacks inserted
        // before that first branch would copy an undefined post-call piece
        // into the loop-carried value on the first (and zero) iteration. The
        // body becomes a block of its own, so they go to its end.
        let mut func = MachineFunction::new("test_while_call_split_rejected");
        let loop_id = func.create_block("loop");
        let exit_id = func.create_block("exit");
        let live_value = func.alloc_vreg();

        func.entry_block_mut().push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
            src: MachineOperand::Immediate(41),
        });
        func.entry_block_mut().push(MachineInstruction::Branch {
            target: "loop".to_string(),
        });
        func.blocks[loop_id as usize].push(MachineInstruction::BranchCc {
            cc: crate::machine_ir::ConditionCode::Equal,
            target: "exit".to_string(),
        });
        func.blocks[loop_id as usize].push(MachineInstruction::Call {
            target: MachineOperand::Symbol("zero_arg".to_string()),
            num_args: 0,
        });
        func.blocks[loop_id as usize].push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
            src: MachineOperand::Immediate(1),
        });
        func.blocks[loop_id as usize].push(MachineInstruction::Branch {
            target: "loop".to_string(),
        });
        func.blocks[exit_id as usize].push(MachineInstruction::Return);

        let reg_file = X86_64RegisterFile::sysv();
        let allocator = LinearScanAllocator::new(&reg_file);
        let result = allocator
            .allocate(&mut func)
            .expect("loop carried value must survive the call");
        assert!(func.blocks.iter().all(|b| b.side_exit().is_none()));
        assert!(
            result.vreg_map.contains_key(&VirtualRegister(0))
                || result.spill_map.contains_key(&VirtualRegister(0)),
            "the loop-carried value keeps the general preservation path"
        );
        let loop_instructions = &func.blocks[loop_id as usize].instructions;
        let branch_cc_index = loop_instructions
            .iter()
            .position(|inst| matches!(inst, MachineInstruction::BranchCc { .. }))
            .expect("the loop condition branch remains");
        assert!(
            loop_instructions[..branch_cc_index]
                .iter()
                .all(|inst| !matches!(inst, MachineInstruction::Store { .. })),
            "no copyback store may run before the condition branch on first entry"
        );
    }

    #[test]
    fn test_argument_call_split_snapshots_before_argument_moves() {
        let mut func = MachineFunction::new("test_argument_call_split");
        let live_value = func.alloc_vreg();
        let entry = func.entry_block_mut();
        entry.push(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
            src: MachineOperand::Immediate(41),
        });
        entry.push(MachineInstruction::ParallelMove {
            moves: vec![MoveOperation::new_qword(
                MoveLocation::PhysicalRegister(PhysicalRegister::gpr(7)),
                MoveLocation::Immediate(5),
            )],
        });
        entry.push(MachineInstruction::Call {
            target: MachineOperand::Symbol("one_arg".to_string()),
            num_args: 1,
        });
        entry.push(MachineInstruction::Add {
            dst: MachineOperand::Register(MachineRegister::Virtual(live_value)),
            src: MachineOperand::Immediate(1),
        });
        entry.push(MachineInstruction::Return);

        let reg_file = X86_64RegisterFile::sysv();
        let allocator = LinearScanAllocator::new(&reg_file);
        let result = allocator
            .allocate(&mut func)
            .expect("argument setup must preserve and split the live value");
        assert_eq!(
            func.vreg_count, 2,
            "an argument-bearing call should receive a post-call piece"
        );
        assert!(
            result.vreg_map.contains_key(&VirtualRegister(1))
                || result.spill_map.contains_key(&VirtualRegister(1))
        );
        let instructions = &func.blocks[0].instructions;
        let argument_moves = instructions
            .iter()
            .position(|inst| matches!(inst, MachineInstruction::ParallelMove { .. }))
            .expect("argument setup remains in the block");
        assert!(
            instructions[..argument_moves]
                .iter()
                .any(|inst| matches!(inst, MachineInstruction::Store { .. })),
            "the snapshot must precede caller-argument register assignments"
        );
    }

    /// Both were left with virtual registers, which failed every build that
    /// used them.
    #[test]
    fn conditional_moves_and_high_multiplies_are_allocated() {
        type Make = fn(MachineOperand, MachineOperand) -> MachineInstruction;
        let makers: [Make; 2] = [
            |dst, src| MachineInstruction::UMulHigh { dst, src },
            |dst, src| MachineInstruction::CMov {
                dst,
                src,
                cc: crate::machine_ir::ConditionCode::Equal,
            },
        ];
        for make in makers {
            // Enough live values that some operands are spilled.
            let mut func = MachineFunction::new("two_operand");
            let regs: Vec<_> = (0..24).map(|_| func.alloc_vreg()).collect();
            let op = |v| MachineOperand::Register(MachineRegister::Virtual(v));
            let entry = func.entry_block_mut();
            for (i, &r) in regs.iter().enumerate() {
                entry.push(MachineInstruction::Move {
                    dst: op(r),
                    src: MachineOperand::Immediate(i as i64),
                });
            }
            for pair in regs.windows(2) {
                entry.push(MachineInstruction::Compare {
                    lhs: op(pair[0]),
                    rhs: MachineOperand::Immediate(0),
                });
                entry.push(make(op(pair[0]), op(pair[1])));
            }
            for &r in &regs {
                entry.push(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(-8),
                    src: op(r),
                });
            }
            entry.push(MachineInstruction::Return);
            let reg_file = X86_64RegisterFile::sysv();
            LinearScanAllocator::new(&reg_file)
                .allocate(&mut func)
                .expect("allocation must pass verification");
        }
    }
}
