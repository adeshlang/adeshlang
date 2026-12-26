//! Inline access to fields of instances and structs that live in slots.
//!
//! `adesh_runtime::instance_slots` describes the storage. The runtime publishes
//! where the slots are, and compiled code finds the one of a handle by its
//! number. The slot repeats its handle, so an old handle, a handle of the table
//! or a number matches nothing.
//!
//! The position of a field depends on the class, so each access remembers the
//! class it saw last and where that has the field. Whatever is not a plain read
//! or write of the expected kind goes to the runtime, which also remembers the
//! position for the next time.

use super::*;
use adesh_runtime::immediate::NULL_WORD;
use adesh_runtime::instance_slots::layout;
use adesh_runtime::words::kind;

pub(super) fn reg(v: VirtualRegister) -> MachineOperand {
    MachineOperand::Register(MachineRegister::Virtual(v))
}

fn at(base: VirtualRegister, offset: i32) -> MachineOperand {
    MachineOperand::Memory {
        base: MachineRegister::Virtual(base),
        offset,
        index: None,
    }
}

/// How a word of this kind is tagged in a field, if it needs no owner.
fn tag_of_kind(word_kind: u64) -> Option<i64> {
    match word_kind {
        kind::INT => Some(layout::INT),
        kind::I64 => Some(layout::I64),
        kind::F64 => Some(layout::F64),
        _ => None,
    }
}

impl<'a> FunctionLoweringContext<'a> {
    pub(super) fn can_reach_slots(&self) -> bool {
        self.counts_owners()
            && self.target.architecture == Architecture::X86_64
            && self.coro_frame_slot.is_none()
    }

    pub(super) fn symbol_address(&mut self, symbol: &str) -> VirtualRegister {
        let address = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(address),
            src: MachineOperand::Symbol(symbol.to_string()),
        });
        address
    }

    /// The address of a variable of the runtime.
    fn runtime_address(&mut self, symbol: &str) -> VirtualRegister {
        if !self.module.imports.iter().any(|name| name == symbol) {
            self.module.imports.push(symbol.to_string());
        }
        self.symbol_address(symbol)
    }

    pub(super) fn copy(&mut self, src: VirtualRegister) -> VirtualRegister {
        let dst = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(dst),
            src: reg(src),
        });
        dst
    }

    fn load(&mut self, src: MachineOperand, size: u8) -> VirtualRegister {
        let dst = self.func.alloc_vreg();
        self.emit(MachineInstruction::Load {
            dst: reg(dst),
            src,
            size,
        });
        dst
    }

    /// Go to `slow` if `lhs cc rhs`, else on in a new block.
    pub(super) fn leave_if(
        &mut self,
        lhs: MachineOperand,
        cc: ConditionCode,
        rhs: MachineOperand,
        slow: &str,
    ) {
        self.emit(MachineInstruction::Compare { lhs, rhs });
        self.emit(MachineInstruction::BranchCc {
            cc,
            target: slow.to_string(),
        });
        let next = self.fresh_label("slot");
        self.enter(&next);
    }

    /// Release a value of any type. Most are words that own nothing.
    pub(super) fn emit_release_if_owner(&mut self, value: VirtualRegister) {
        if !self.can_reach_slots() {
            self.emit_call_with_args("aot_release_handle", &[value]);
            return;
        }
        let top = self.copy(value);
        self.emit(MachineInstruction::Shr {
            dst: reg(top),
            src: MachineOperand::Immediate(60),
        });
        let done = self.fresh_label("released");
        self.leave_if(
            reg(top),
            ConditionCode::NotEqual,
            MachineOperand::Immediate((adesh_runtime::OWNER_TAG >> 60) as i64),
            &done,
        );
        self.emit_call_with_args("aot_release_handle", &[value]);
        self.enter(&done);
    }

    /// Go on in a new block, which others may branch to.
    pub(super) fn enter(&mut self, block: &str) {
        self.emit(MachineInstruction::Branch {
            target: block.to_string(),
        });
        self.current_block_id = self.func.create_block(block);
    }

    /// The memory for what one access remembers.
    fn field_cache(&mut self) -> String {
        let symbol = format!("__adesh_field_{}", self.module.data_sections.len());
        let empty = layout::NO_SHAPE.to_le_bytes();
        let mut bytes = vec![0; layout::CACHE_BYTES];
        bytes[layout::CACHE_SHAPE as usize..][..empty.len()].copy_from_slice(&empty);
        self.module.data_sections.push((symbol.clone(), bytes));
        symbol
    }

    /// The address of the slot of `handle`.
    fn slot_of(&mut self, handle: VirtualRegister, slow: &str) -> VirtualRegister {
        let table = self.runtime_address(layout::TABLE);
        // The low half of the handle is the number of the slot.
        let slot = self.copy(handle);
        self.emit(MachineInstruction::Shl {
            dst: reg(slot),
            src: MachineOperand::Immediate(32),
        });
        self.emit(MachineInstruction::Shr {
            dst: reg(slot),
            src: MachineOperand::Immediate(32 - i64::from(layout::SLOT_SHIFT)),
        });
        self.leave_if(
            reg(slot),
            ConditionCode::AboveOrEqual,
            at(table, layout::TABLE_BYTES),
            slow,
        );
        let base = self.load(at(table, layout::TABLE_BASE), 8);
        self.emit(MachineInstruction::Add {
            dst: reg(slot),
            src: reg(base),
        });
        self.leave_if(
            reg(handle),
            ConditionCode::NotEqual,
            at(slot, layout::HANDLE),
            slow,
        );
        slot
    }

    /// The address of `cache`, which knows the class of what is in `slot`.
    fn cached_shape(&mut self, slot: VirtualRegister, cache: &str, slow: &str) -> VirtualRegister {
        let shape = self.load(at(slot, layout::SHAPE), 4);
        let cache = self.symbol_address(cache);
        let known = at(cache, layout::CACHE_SHAPE);
        self.leave_if(reg(shape), ConditionCode::NotEqual, known, slow);
        cache
    }

    /// The address of the field that `cache` remembers, in the slot of `object`.
    fn cached_field(
        &mut self,
        object: VirtualRegister,
        cache: &str,
        slow: &str,
    ) -> VirtualRegister {
        let slot = self.slot_of(object, slow);
        let cache = self.cached_shape(slot, cache, slow);
        let position = self.load(at(cache, layout::CACHE_OFFSET), 8);
        self.emit(MachineInstruction::Add {
            dst: reg(position),
            src: reg(slot),
        });
        position
    }

    /// Everything after this belongs to the rare path `slow`.
    fn start_slow(&mut self, slow: &str) -> usize {
        self.current_block_id = self.func.create_block(slow);
        self.cold_blocks.insert(self.current_block_id);
        self.func.blocks.len()
    }

    fn finish_slow(&mut self, first: usize, done: &str) {
        self.emit(MachineInstruction::Branch {
            target: done.to_string(),
        });
        self.cold_blocks
            .extend(self.func.blocks[first..].iter().map(|b| b.id));
        self.current_block_id = self.func.create_block(done);
    }

    /// Add to the owners of the instance in `slot`. A number that `slow` has to
    /// look at stays as it is.
    fn change_owners(&mut self, slot: VirtualRegister, by: i64, slow: &str) {
        let owners = self.load(at(slot, layout::OWNERS), 4);
        let (cc, bound) = if by > 0 {
            // The runtime has a limit further up.
            (ConditionCode::AboveOrEqual, i64::from(i32::MAX))
        } else {
            // The last owner destroys the instance.
            (ConditionCode::BelowOrEqual, 1)
        };
        self.leave_if(reg(owners), cc, MachineOperand::Immediate(bound), slow);
        self.emit(MachineInstruction::Add {
            dst: reg(owners),
            src: MachineOperand::Immediate(by),
        });
        self.emit(MachineInstruction::Store {
            dst: at(slot, layout::OWNERS),
            src: reg(owners),
            size: 4,
        });
    }

    /// Release what a field had. Mostly the object still owns it too.
    pub(super) fn release_field_value(&mut self, value: VirtualRegister) {
        if !self.can_reach_slots() {
            self.emit_call_with_args("aot_release_handle", &[value]);
            return;
        }
        let (slow, done) = (
            self.fresh_label("release_slow"),
            self.fresh_label("release_done"),
        );
        let slot = self.slot_of(value, &slow);
        self.change_owners(slot, -1, &slow);
        self.emit(MachineInstruction::Branch {
            target: done.clone(),
        });
        let first = self.start_slow(&slow);
        self.emit_call_with_args("aot_release_handle", &[value]);
        self.finish_slow(first, &done);
    }

    /// `object.name` as a word of the given [`adesh_runtime::words::form`].
    pub(super) fn load_field_word(
        &mut self,
        object: VirtualRegister,
        name: &str,
        load_form: u64,
        ty: Option<&HirType>,
    ) -> VirtualRegister {
        enum Expected {
            Tag(i64),
            Integer,
            /// An integer, an instance or null.
            Any,
        }
        let expected = match ty {
            _ if !self.can_reach_slots() => None,
            Some(HirType::Float | HirType::F64) => Some(Expected::Tag(layout::F64)),
            Some(HirType::Int | HirType::I64) => Some(Expected::Integer),
            None | Some(HirType::Any | HirType::Class(_) | HirType::Instance(_)) => {
                Some(Expected::Any)
            }
            _ => None,
        };
        let Some(expected) = expected else {
            let name = self.literal_address(name);
            let load_form = self.emit_imm_vreg(load_form as i64);
            return self.call_for_word("aot_field_load", &[object, name, load_form]);
        };
        let (slow, done) = (
            self.fresh_label("field_slow"),
            self.fresh_label("field_done"),
        );
        let cache = self.field_cache();
        let position = self.cached_field(object, &cache, &slow);
        let tag = self.load(at(position, layout::TAG), 4);
        let out = self.func.alloc_vreg();
        let finish = |ctx: &mut Self, word: MachineOperand| {
            ctx.emit(MachineInstruction::Move {
                dst: reg(out),
                src: word,
            });
            ctx.emit(MachineInstruction::Branch {
                target: done.clone(),
            });
        };
        if let Expected::Tag(expected) = expected {
            let expected = MachineOperand::Immediate(expected);
            self.leave_if(reg(tag), ConditionCode::NotEqual, expected, &slow);
        }
        let other = self.fresh_label("field_other");
        if matches!(expected, Expected::Integer | Expected::Any) {
            // The tags of the two kinds of integer differ in the lowest bit.
            let either = self.copy(tag);
            self.emit(MachineInstruction::Or {
                dst: reg(either),
                src: MachineOperand::Immediate(1),
            });
            let is_any = matches!(expected, Expected::Any);
            let otherwise = if is_any { &other } else { &slow };
            let integer = MachineOperand::Immediate(layout::I64);
            self.leave_if(reg(either), ConditionCode::NotEqual, integer, otherwise);
        }
        let word = self.load(at(position, layout::WORD), 8);
        if load_form == adesh_runtime::words::form::UNTYPED {
            let top = self.copy(word);
            self.emit(MachineInstruction::Shr {
                dst: reg(top),
                src: MachineOperand::Immediate(62),
            });
            let handle = MachineOperand::Immediate((adesh_runtime::HANDLE_TAG >> 62) as i64);
            self.leave_if(reg(top), ConditionCode::Equal, handle, &slow);
        }
        finish(self, reg(word));
        if matches!(expected, Expected::Any) {
            let null = self.fresh_label("field_null");
            self.current_block_id = self.func.create_block(&other);
            let instance = MachineOperand::Immediate(layout::INSTANCE);
            self.leave_if(reg(tag), ConditionCode::NotEqual, instance, &null);
            // The caller becomes an owner, as it does of what the runtime reads.
            let child = self.load(at(position, layout::WORD), 8);
            let slot = self.slot_of(child, &slow);
            self.change_owners(slot, 1, &slow);
            finish(self, reg(child));
            self.current_block_id = self.func.create_block(&null);
            let is_null = MachineOperand::Immediate(layout::NULL);
            self.leave_if(reg(tag), ConditionCode::NotEqual, is_null, &slow);
            finish(self, MachineOperand::Immediate(NULL_WORD as i64));
        }

        let first = self.start_slow(&slow);
        let name = self.literal_address(name);
        let load_form = self.emit_imm_vreg(load_form as i64);
        let cache = self.symbol_address(&cache);
        let word = self.call_for_word("aot_field_load_at", &[object, name, load_form, cache]);
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: reg(word),
        });
        self.finish_slow(first, &done);
        out
    }

    /// `object.name = word`.
    ///
    /// Compiled code does it if the field owns nothing yet: the field has a
    /// plain value, or it is the next one that a constructor writes.
    pub(super) fn store_field_word(
        &mut self,
        object: VirtualRegister,
        name: &str,
        word: VirtualRegister,
        word_kind: u64,
    ) {
        let is_handle = matches!(word_kind, kind::BORROWED | kind::OWNED);
        let plain_tag = tag_of_kind(word_kind);
        if !self.can_reach_slots() || !(is_handle || plain_tag.is_some()) {
            let name = self.literal_address(name);
            let word_kind = self.emit_imm_vreg(word_kind as i64);
            self.emit_call_with_args("aot_field_store", &[object, name, word, word_kind]);
            return;
        }
        let (slow, done) = (
            self.fresh_label("field_slow"),
            self.fresh_label("field_done"),
        );
        let cache_symbol = self.field_cache();
        let slot = self.slot_of(object, &slow);
        let cache = self.cached_shape(slot, &cache_symbol, &slow);
        let position = self.load(at(cache, layout::CACHE_OFFSET), 8);
        self.emit(MachineInstruction::Add {
            dst: reg(position),
            src: reg(slot),
        });

        let old = self.load(at(position, layout::TAG), 4);
        self.leave_if(
            reg(old),
            ConditionCode::Above,
            MachineOperand::Immediate(layout::LAST_PLAIN),
            &slow,
        );
        // Fields are written in the order of the shape.
        let known = self.fresh_label("field_known");
        let absent = MachineOperand::Immediate(layout::ABSENT);
        self.leave_if(reg(old), ConditionCode::NotEqual, absent.clone(), &known);
        let written = self.load(at(slot, layout::WRITTEN), 1);
        self.leave_if(
            reg(written),
            ConditionCode::NotEqual,
            at(cache, layout::CACHE_AT),
            &slow,
        );
        self.enter(&known);

        let write = |ctx: &mut Self, tag: MachineOperand| {
            ctx.emit(MachineInstruction::Store {
                dst: at(position, layout::TAG),
                src: tag,
                size: 8,
            });
            ctx.emit(MachineInstruction::Store {
                dst: at(position, layout::WORD),
                src: reg(word),
                size: 8,
            });
        };
        if let Some(tag) = plain_tag {
            write(self, MachineOperand::Immediate(tag));
        } else {
            let (instance, stored) = (
                self.fresh_label("field_instance"),
                self.fresh_label("field_stored"),
            );
            let null = self.emit_imm_vreg(NULL_WORD as i64);
            self.leave_if(reg(word), ConditionCode::NotEqual, reg(null), &instance);
            write(self, MachineOperand::Immediate(layout::NULL));
            self.emit(MachineInstruction::Branch {
                target: stored.clone(),
            });
            self.current_block_id = self.func.create_block(&instance);
            let child = self.slot_of(word, &slow);
            // A struct or an enum value is copied.
            let is_class = self.load(at(child, layout::IS_CLASS), 1);
            let no = MachineOperand::Immediate(0);
            self.leave_if(reg(is_class), ConditionCode::Equal, no, &slow);
            if word_kind == kind::BORROWED {
                self.change_owners(child, 1, &slow);
            }
            let tag = self.load(at(child, layout::SHAPE), 4);
            self.emit(MachineInstruction::Shl {
                dst: reg(tag),
                src: MachineOperand::Immediate(32),
            });
            self.emit(MachineInstruction::Or {
                dst: reg(tag),
                src: MachineOperand::Immediate(layout::INSTANCE),
            });
            write(self, reg(tag));
            self.enter(&stored);
        }
        self.leave_if(reg(old), ConditionCode::NotEqual, absent, &done);
        let written = self.load(at(cache, layout::CACHE_AT), 8);
        self.emit(MachineInstruction::Add {
            dst: reg(written),
            src: MachineOperand::Immediate(1),
        });
        self.emit(MachineInstruction::Store {
            dst: at(slot, layout::WRITTEN),
            src: reg(written),
            size: 1,
        });
        self.emit(MachineInstruction::Branch {
            target: done.clone(),
        });

        let first = self.start_slow(&slow);
        let name = self.literal_address(name);
        let word_kind = self.emit_imm_vreg(word_kind as i64);
        let cache = self.symbol_address(&cache_symbol);
        self.emit_call_with_args(
            "aot_field_store_at",
            &[object, name, word, word_kind, cache],
        );
        self.finish_slow(first, &done);
    }

    /// The constructor of `object` returned. `runtime` does this in general.
    pub(super) fn finish_instance(&mut self, object: VirtualRegister, runtime: &str) {
        if !self.can_reach_slots() {
            self.emit_call_with_args(runtime, &[object]);
            return;
        }
        let (slow, done) = (
            self.fresh_label("finish_slow"),
            self.fresh_label("finish_done"),
        );
        let pending = self.runtime_address("adesh_rt_pending_exceptions");
        let none = MachineOperand::Immediate(0);
        let pending = self.load(at(pending, 0), 8);
        self.leave_if(reg(pending), ConditionCode::NotEqual, none, &slow);
        let slot = self.slot_of(object, &slow);
        let whole = self.emit_imm_vreg(layout::WHOLE);
        self.emit(MachineInstruction::Store {
            dst: at(slot, layout::COMPLETE),
            src: reg(whole),
            size: 2,
        });
        self.emit(MachineInstruction::Branch {
            target: done.clone(),
        });
        let first = self.start_slow(&slow);
        self.emit_call_with_args(runtime, &[object]);
        self.finish_slow(first, &done);
    }
}
