//! Inline access to arrays of numbers and booleans, and to the characters of
//! strings.
//!
//! `adesh_runtime::typed_array` describes the storage. A variable of such a
//! type gets a second stack slot with the address of the header its array had
//! last. Before each access the header's handle is compared with the variable,
//! so assignments, moves and changes by the runtime need no bookkeeping here:
//! the header no longer matches, and the runtime is asked again.
//!
//! Every path that is not a plain element access inside the bounds goes to the
//! general runtime call, which also raises the errors.

use super::ownership::{is_pure, word_kind};
use super::*;
use adesh_runtime::typed_array::TEXT;
use adesh_runtime::words::{form, kind};

// Offsets in `adesh_runtime::typed_array::ArrayHeader`, checked there.
const DATA: i32 = 0;
const LEN: i32 = 8;
const CAP: i32 = 16;
const HANDLE: i32 = 48;
/// The handle in a header that belongs to no array.
const NO_HANDLE: i64 = -1;

/// Where to set up the header slots, and the slots.
#[derive(Default)]
pub struct TypedArrays {
    /// Block and position after the parameters are stored.
    start: Option<(u32, usize)>,
    /// Header slot by the slot of the variable and the kind of its elements.
    headers: HashMap<(i32, u64), i32>,
}

/// A variable whose elements can be accessed inline.
#[derive(Clone, Copy)]
pub(super) struct TypedVariable {
    header_slot: i32,
    /// The kind of the elements, as `adesh_rt_array_view` takes it.
    code: u64,
}

// 64-bit integers and doubles, which have several types each. The others have
// the number of their word kind.
const INTEGERS: u64 = 0;
const DOUBLES: u64 = 1;
/// Added for each array around these; the runtime has room for 4 levels.
const ROWS: u64 = 16;
const LEVELS: usize = 4;

/// An element of a variable, or a row of it.
pub(super) struct TypedPlace<'e> {
    pub(super) root: &'e HirExpr,
    pub(super) variable: TypedVariable,
    /// The indexes of the rows it is in.
    pub(super) rows: Vec<&'e HirExpr>,
}

fn reg(v: VirtualRegister) -> MachineOperand {
    MachineOperand::Register(MachineRegister::Virtual(v))
}

fn field(header: VirtualRegister, offset: i32) -> MachineOperand {
    MachineOperand::Memory {
        base: MachineRegister::Virtual(header),
        offset,
        index: None,
    }
}

const DECLARE_WORDS: &str = "aot_words_are_values";

/// A program without any other use of the runtime does not need to tell it
/// anything, and is linked without it.
pub(super) fn omit_unused_declaration(module: &mut NativeModule) {
    let is_runtime = |name: &String| name.starts_with("aot_") || name.starts_with("adesh_");
    let mut used = module.imports.iter().filter(|name| is_runtime(name));
    if used.next().is_none_or(|name| name != DECLARE_WORDS) || used.next().is_some() {
        return;
    }
    module.imports.retain(|name| name != DECLARE_WORDS);
    for block in module.functions.iter_mut().flat_map(|f| &mut f.blocks) {
        block.instructions.retain(|inst| {
            !matches!(inst, MachineInstruction::Call { target: MachineOperand::Symbol(name), .. }
                if name == DECLARE_WORDS)
        });
    }
}

impl TypedVariable {
    /// Whether the word of `value`, of the kind `given`, can be stored as it is.
    pub(super) fn takes(self, value: &HirExpr, given: u64) -> bool {
        let is_small_literal =
            matches!(value, HirExpr::Literal(HirLiteral::Int(number)) if *number >= 0);
        given == self.word_kind()
            || (self.element() == kind::U64 && given == kind::INT && is_small_literal)
    }

    /// The kind of operand that has the elements' words.
    fn word_kind(self) -> u64 {
        match self.element() {
            INTEGERS => kind::INT,
            DOUBLES => kind::F64,
            code => code,
        }
    }

    /// The kind of the innermost elements.
    fn element(self) -> u64 {
        self.code % ROWS
    }

    /// Bytes per element.
    fn size(self) -> u8 {
        match self.element() {
            kind::U8 | kind::I8 | kind::BOOL | TEXT => 1,
            kind::U16 | kind::I16 => 2,
            kind::U32 | kind::I32 | kind::F32 => 4,
            _ => 8,
        }
    }

    pub(super) fn is_text(self) -> bool {
        self.code == TEXT
    }

    fn is_signed(self) -> bool {
        matches!(self.element(), kind::I8 | kind::I16 | kind::I32)
    }
}

impl<'a> FunctionLoweringContext<'a> {
    /// Tell the runtime, before any other code, that this program never passes
    /// the address of a text where a value without static type is expected.
    pub(super) fn declare_words(&mut self) {
        if self.counts_owners() {
            self.emit_call_with_args(DECLARE_WORDS, &[]);
        }
    }

    /// Whether this function can have inline access to typed storage.
    pub(super) fn has_typed_arrays(&self) -> bool {
        self.typed_arrays.start.is_some()
    }

    /// The parameters are in their slots and the body follows.
    pub(super) fn mark_body_start(&mut self) {
        if self.func.name == "main" {
            if !self.uses_jit_values() {
                self.capture_process_args();
            }
            self.declare_words();
        }
        if self.counts_owners() && self.coro_frame_slot.is_none() {
            self.typed_arrays.start = Some((self.current_block_id, self.current_block_len()));
        }
    }

    /// Make the header slots point to a header without an array. Runs after
    /// the instructions at the start of the body are final.
    pub(super) fn set_up_typed_arrays(&mut self) {
        let Some((block, position)) = self.typed_arrays.start.take() else {
            return;
        };
        let mut slots: Vec<_> = std::mem::take(&mut self.typed_arrays.headers)
            .into_values()
            .collect();
        if slots.is_empty() {
            return;
        }
        slots.sort_unstable();
        let find = |ctx: &mut Self| ctx.func.blocks.iter().position(|b| b.id == block);
        let index = find(self).expect("the block of the body");
        let rest = self.func.blocks[index].instructions.split_off(position);
        let previous = std::mem::replace(&mut self.current_block_id, block);
        // Only the handle of this header is ever read. It needs a whole header
        // of its own: a lone word could become a register.
        let size = HANDLE + 8;
        let base = -(self.alloc_stack_slot(size) + size);
        let handle = base + HANDLE;
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(handle),
            src: MachineOperand::Immediate(NO_HANDLE),
        });
        let header = self.frame_address(base);
        for slot in slots {
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(slot),
                src: reg(header),
            });
        }
        self.current_block_id = previous;
        self.func.blocks[index].instructions.extend(rest);
    }

    /// The storage of `container`, if its elements may be numbers side by side.
    pub(super) fn typed_place<'e>(&mut self, container: &'e HirExpr) -> Option<TypedPlace<'e>> {
        self.typed_arrays.start?;
        let mut rows = Vec::new();
        let mut root = container;
        while let HirExpr::Index(outer, index) = root {
            if !self.is_int_word(index) || !is_pure(index) {
                return None;
            }
            rows.push(&**index);
            root = outer;
        }
        rows.reverse();
        let HirExpr::LoadVar(name) = root else {
            return None;
        };
        if self.boxed_vars.contains(name) || self.unboxed_raw_arrays.contains_key(name) {
            return None;
        }
        let mut ty = self.infer_expr_type(root)?;
        let mut levels = 0;
        while let HirType::Array(element, _) = ty {
            levels += 1;
            ty = *element;
        }
        // The characters of a string are one level, but none of its type.
        let is_text = ty == HirType::String && levels == 0;
        if levels + usize::from(is_text) != rows.len() + 1 || levels > LEVELS {
            return None;
        }
        let element = match ty {
            HirType::String if is_text => TEXT,
            HirType::String => return None,
            HirType::Int | HirType::I64 => INTEGERS,
            HirType::Float | HirType::F64 => DOUBLES,
            HirType::F32 => kind::F32,
            HirType::Char => return None,
            narrow => word_kind(&narrow)?,
        };
        let code = element + ROWS * rows.len() as u64;
        let (slot, _) = *self.local_vars.get(name)?;
        let header_slot = match self.typed_arrays.headers.get(&(slot, code)) {
            Some(&header) => header,
            None => {
                let header = -(self.alloc_stack_slot(8) + 8);
                self.typed_arrays.headers.insert((slot, code), header);
                header
            }
        };
        Some(TypedPlace {
            root,
            variable: TypedVariable { header_slot, code },
            rows,
        })
    }

    /// `container`, if it is a variable whose elements may be numbers side by
    /// side.
    pub(super) fn typed_variable(&mut self, container: &HirExpr) -> Option<TypedVariable> {
        let place = matches!(container, HirExpr::LoadVar(_)).then(|| self.typed_place(container));
        Some(place??.variable)
    }

    /// The header of the array that `rows` leads to, or go to `slow`.
    fn row_header(
        &mut self,
        variable: TypedVariable,
        array: VirtualRegister,
        rows: &[VirtualRegister],
        slow: &str,
    ) -> VirtualRegister {
        let mut header = self.current_header(variable, array);
        for &row in rows {
            self.compare(reg(row), field(header, LEN));
            self.unless(ConditionCode::AboveOrEqual, slow);
            let element = self.element(header, row, 8);
            header = self.load_word(element);
        }
        header
    }

    fn load_header(&mut self, variable: TypedVariable) -> VirtualRegister {
        let header = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(header),
            src: MachineOperand::StackSlot(variable.header_slot),
        });
        header
    }

    fn load_word(&mut self, src: MachineOperand) -> VirtualRegister {
        let word = self.func.alloc_vreg();
        self.emit(MachineInstruction::Load {
            dst: reg(word),
            src,
            size: 8,
        });
        word
    }

    fn compare(&mut self, lhs: MachineOperand, rhs: MachineOperand) {
        // Only x86-64 compares with memory.
        let rhs = if matches!(rhs, MachineOperand::Memory { .. })
            && self.target.architecture != Architecture::X86_64
        {
            let loaded = MachineOperand::Register(MachineRegister::Virtual(self.func.alloc_vreg()));
            self.emit(MachineInstruction::Load {
                dst: loaded.clone(),
                src: rhs,
                size: 8,
            });
            loaded
        } else {
            rhs
        };
        self.emit(MachineInstruction::Compare { lhs, rhs });
    }

    /// End the block: go to `cold` if `cc` holds, else on to a new block.
    fn unless(&mut self, cc: ConditionCode, cold: &str) {
        let next = self.fresh_label("typed");
        self.emit(MachineInstruction::BranchCc {
            cc,
            target: cold.to_string(),
        });
        self.go_to(&next);
        self.current_block_id = self.func.create_block(&next);
    }

    fn go_to(&mut self, label: &str) {
        self.emit(MachineInstruction::Branch {
            target: label.to_string(),
        });
    }

    fn start_cold_block(&mut self, label: &str) {
        self.current_block_id = self.func.create_block(label);
        self.cold_blocks.insert(self.current_block_id);
    }

    /// The blocks from position `first` on belong to a path that is rare.
    pub(super) fn mark_cold_from(&mut self, first: usize) {
        self.cold_blocks
            .extend(self.func.blocks[first..].iter().map(|b| b.id));
    }

    /// Ask the runtime for the header, and keep it in the variable's slot.
    fn refresh_header(
        &mut self,
        symbol: &str,
        variable: TypedVariable,
        array: VirtualRegister,
        header: VirtualRegister,
    ) {
        let code = self.emit_imm_vreg(variable.code as i64);
        let fresh = self.call_for_word(symbol, &[array, code]);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(variable.header_slot),
            src: reg(fresh),
        });
        self.emit(MachineInstruction::Move {
            dst: reg(header),
            src: reg(fresh),
        });
    }

    /// The header for the array in `array`. If the array has no typed storage,
    /// the header is empty.
    fn current_header(
        &mut self,
        variable: TypedVariable,
        array: VirtualRegister,
    ) -> VirtualRegister {
        let header = self.load_header(variable);
        let stale = self.fresh_label("typed_stale");
        self.compare(reg(array), field(header, HANDLE));
        self.unless(ConditionCode::NotEqual, &stale);
        let known = self.current_block_id;
        let label = self.label_of(known);
        self.start_cold_block(&stale);
        self.refresh_header("adesh_rt_array_view", variable, array, header);
        self.go_to(&label);
        self.current_block_id = known;
        header
    }

    fn label_of(&self, block: u32) -> String {
        let block = self.func.blocks.iter().find(|b| b.id == block);
        block.expect("the current block").label.clone()
    }

    fn element(
        &mut self,
        header: VirtualRegister,
        index: VirtualRegister,
        size: u8,
    ) -> MachineOperand {
        let data = self.load_word(field(header, DATA));
        if self.target.architecture != Architecture::X86_64 {
            // No scaled addressing there yet.
            let register = |r| MachineOperand::Register(MachineRegister::Virtual(r));
            let address = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: register(address),
                src: register(index),
            });
            if size > 1 {
                self.emit(MachineInstruction::Shl {
                    dst: register(address),
                    src: MachineOperand::Immediate(i64::from(size.trailing_zeros())),
                });
            }
            self.emit(MachineInstruction::Add {
                dst: register(address),
                src: register(data),
            });
            return MachineOperand::Memory {
                base: MachineRegister::Virtual(address),
                offset: 0,
                index: None,
            };
        }
        MachineOperand::Memory {
            base: MachineRegister::Virtual(data),
            offset: 0,
            index: Some((MachineRegister::Virtual(index), size)),
        }
    }

    /// The element `index` of `array`, or of the row that `rows` leads to;
    /// `general` reads it any other way. Returns the word of the element.
    pub(super) fn load_typed_element(
        &mut self,
        variable: TypedVariable,
        array: VirtualRegister,
        rows: &[VirtualRegister],
        index: VirtualRegister,
        general: impl FnOnce(&mut Self) -> VirtualRegister,
    ) -> VirtualRegister {
        let (slow, done) = (
            self.fresh_label("typed_slow"),
            self.fresh_label("typed_done"),
        );
        let header = self.row_header(variable, array, rows, &slow);
        self.compare(reg(index), field(header, LEN));
        self.unless(ConditionCode::AboveOrEqual, &slow);
        let element = self.element(header, index, variable.size());
        let word = self.func.alloc_vreg();
        self.emit(MachineInstruction::Load {
            dst: reg(word),
            src: element,
            size: variable.size(),
        });
        if variable.is_signed() {
            // Narrow loads fill the register with zeros.
            let unused = MachineOperand::Immediate(64 - 8 * i64::from(variable.size()));
            self.emit(MachineInstruction::Shl {
                dst: reg(word),
                src: unused.clone(),
            });
            self.emit(MachineInstruction::Sar {
                dst: reg(word),
                src: unused,
            });
        }
        if variable.is_text() {
            let base = self.emit_imm_vreg(adesh_runtime::immediate::ONE_CHARACTER as i64);
            self.emit(MachineInstruction::Or {
                dst: reg(word),
                src: reg(base),
            });
        }
        self.go_to(&done);
        self.start_cold_block(&slow);
        let first = self.func.blocks.len();
        let other = general(self);
        self.mark_cold_from(first);
        self.emit(MachineInstruction::Move {
            dst: reg(word),
            src: reg(other),
        });
        self.go_to(&done);
        self.current_block_id = self.func.create_block(&done);
        word
    }

    /// Write what [`Self::load_typed_element`] reads.
    pub(super) fn store_typed_element(
        &mut self,
        variable: TypedVariable,
        (array, rows): (VirtualRegister, &[VirtualRegister]),
        index: VirtualRegister,
        word: VirtualRegister,
        general: impl FnOnce(&mut Self),
    ) {
        let (slow, done) = (
            self.fresh_label("typed_slow"),
            self.fresh_label("typed_done"),
        );
        let header = self.row_header(variable, array, rows, &slow);
        self.compare(reg(index), field(header, LEN));
        self.unless(ConditionCode::AboveOrEqual, &slow);
        let element = self.element(header, index, variable.size());
        self.emit(MachineInstruction::Store {
            dst: element,
            src: reg(word),
            size: variable.size(),
        });
        self.go_to(&done);
        self.start_cold_block(&slow);
        let first = self.func.blocks.len();
        general(self);
        self.mark_cold_from(first);
        self.go_to(&done);
        self.current_block_id = self.func.create_block(&done);
    }

    /// `array.push(word)`; `general` does it any other way.
    pub(super) fn push_typed_element(
        &mut self,
        variable: TypedVariable,
        array: VirtualRegister,
        word: VirtualRegister,
        general: impl FnOnce(&mut Self),
    ) {
        let (full, done) = (
            self.fresh_label("typed_full"),
            self.fresh_label("typed_done"),
        );
        let slow = self.fresh_label("typed_slow");
        let header = self.load_header(variable);
        self.compare(reg(array), field(header, HANDLE));
        self.unless(ConditionCode::NotEqual, &full);
        let len = self.load_word(field(header, LEN));
        self.compare(reg(len), field(header, CAP));
        self.unless(ConditionCode::AboveOrEqual, &full);
        self.append(variable, header, len, word);
        self.go_to(&done);

        self.start_cold_block(&full);
        self.refresh_header("adesh_rt_array_grow", variable, array, header);
        self.compare(reg(array), field(header, HANDLE));
        self.unless(ConditionCode::NotEqual, &slow);
        self.cold_blocks.insert(self.current_block_id);
        let len = self.load_word(field(header, LEN));
        self.append(variable, header, len, word);
        self.go_to(&done);

        self.start_cold_block(&slow);
        let first = self.func.blocks.len();
        general(self);
        self.mark_cold_from(first);
        self.go_to(&done);
        self.current_block_id = self.func.create_block(&done);
    }

    /// `array.pop()`; `general` does it any other way, and raises the error if
    /// there is no element. Returns the word of the element.
    pub(super) fn pop_typed_element(
        &mut self,
        variable: TypedVariable,
        array: VirtualRegister,
        general: impl FnOnce(&mut Self) -> VirtualRegister,
    ) -> VirtualRegister {
        let (slow, done) = (
            self.fresh_label("typed_slow"),
            self.fresh_label("typed_done"),
        );
        let header = self.current_header(variable, array);
        let len = self.load_word(field(header, LEN));
        self.compare(reg(len), MachineOperand::Immediate(0));
        self.unless(ConditionCode::Equal, &slow);
        self.emit(MachineInstruction::Sub {
            dst: reg(len),
            src: MachineOperand::Immediate(1),
        });
        let element = self.element(header, len, variable.size());
        let word = self.func.alloc_vreg();
        self.emit(MachineInstruction::Load {
            dst: reg(word),
            src: element,
            size: variable.size(),
        });
        self.emit(MachineInstruction::Store {
            dst: field(header, LEN),
            src: reg(len),
            size: 8,
        });
        self.go_to(&done);
        self.start_cold_block(&slow);
        let first = self.func.blocks.len();
        let other = general(self);
        self.mark_cold_from(first);
        self.emit(MachineInstruction::Move {
            dst: reg(word),
            src: reg(other),
        });
        self.go_to(&done);
        self.current_block_id = self.func.create_block(&done);
        word
    }

    /// `array[rows].push(word)`; `general` also makes room for more.
    pub(super) fn push_to_row(
        &mut self,
        variable: TypedVariable,
        array: VirtualRegister,
        rows: &[VirtualRegister],
        word: VirtualRegister,
        general: impl FnOnce(&mut Self),
    ) {
        let (slow, done) = (
            self.fresh_label("typed_slow"),
            self.fresh_label("typed_done"),
        );
        let header = self.row_header(variable, array, rows, &slow);
        let len = self.load_word(field(header, LEN));
        self.compare(reg(len), field(header, CAP));
        self.unless(ConditionCode::AboveOrEqual, &slow);
        self.append(variable, header, len, word);
        self.go_to(&done);
        self.start_cold_block(&slow);
        let first = self.func.blocks.len();
        general(self);
        self.mark_cold_from(first);
        self.go_to(&done);
        self.current_block_id = self.func.create_block(&done);
    }

    fn append(
        &mut self,
        variable: TypedVariable,
        header: VirtualRegister,
        len: VirtualRegister,
        word: VirtualRegister,
    ) {
        let element = self.element(header, len, variable.size());
        self.emit(MachineInstruction::Store {
            dst: element,
            src: reg(word),
            size: variable.size(),
        });
        let longer = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(longer),
            src: reg(len),
        });
        self.emit(MachineInstruction::Add {
            dst: reg(longer),
            src: MachineOperand::Immediate(1),
        });
        self.emit(MachineInstruction::Store {
            dst: field(header, LEN),
            src: reg(longer),
            size: 8,
        });
    }

    /// The number of elements of `container`, if it is such a variable.
    pub(super) fn try_lower_typed_len(&mut self, container: &HirExpr) -> Option<VirtualRegister> {
        let TypedPlace {
            root,
            variable,
            rows,
        } = self.typed_place(container)?;
        let array = self.lower_expression(root);
        if !rows.is_empty() {
            return Some(self.typed_row_len(variable, array, &rows));
        }
        let (slow, done) = (
            self.fresh_label("typed_slow"),
            self.fresh_label("typed_done"),
        );
        let header = self.load_header(variable);
        self.compare(reg(array), field(header, HANDLE));
        self.unless(ConditionCode::NotEqual, &slow);
        let len = self.load_word(field(header, LEN));
        self.go_to(&done);
        self.start_cold_block(&slow);
        let symbol = if variable.is_text() {
            "aot_length"
        } else {
            "aot_len"
        };
        let other = self.call_for_word(symbol, &[array]);
        self.emit(MachineInstruction::Move {
            dst: reg(len),
            src: reg(other),
        });
        self.go_to(&done);
        self.current_block_id = self.func.create_block(&done);
        Some(len)
    }
    /// The number of elements in a row.
    fn typed_row_len(
        &mut self,
        variable: TypedVariable,
        array: VirtualRegister,
        rows: &[&HirExpr],
    ) -> VirtualRegister {
        let rows: Vec<_> = rows.iter().map(|row| self.lower_expression(row)).collect();
        let (slow, done) = (
            self.fresh_label("typed_slow"),
            self.fresh_label("typed_done"),
        );
        let header = self.row_header(variable, array, &rows, &slow);
        let len = self.load_word(field(header, LEN));
        self.go_to(&done);
        self.start_cold_block(&slow);
        let first = self.func.blocks.len();
        let row = self.load_at(array, &rows, form::HANDLE);
        self.emit_index_error_check_of(row);
        let other = self.call_for_word("aot_len", &[row]);
        self.emit_call_with_args("aot_release_handle", &[row]);
        self.mark_cold_from(first);
        self.emit(MachineInstruction::Move {
            dst: reg(len),
            src: reg(other),
        });
        self.go_to(&done);
        self.current_block_id = self.func.create_block(&done);
        len
    }
}
