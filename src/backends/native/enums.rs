//! Enum values and `match` in executables.
//!
//! An enum value is a counted handle like a string or an object, see
//! `adesh_runtime::enum_value`. The JIT makes an object in its own table, and
//! targets without the runtime keep the cells of `emit_construct_enum`.

use super::inline_fields::reg;
use super::*;
use crate::backends::native::scalar_structs::{Part, each_operand, each_part};
use crate::parsing::hir_lower::UNREACHED;
use adesh_runtime::enum_value::NO_PAYLOAD;
use adesh_runtime::immediate::variant as word;
use adesh_runtime::words::kind;
use ownership::Ownership;

impl<'a> FunctionLoweringContext<'a> {
    /// The variant that `expr` makes a value of, as a key of `variant_tags`.
    pub(super) fn constructed_variant(&self, expr: &HirExpr) -> Option<String> {
        let member = |owner: &HirExpr, variant: &str| match owner {
            HirExpr::LoadVar(name) => Some(format!("{name}::{variant}")),
            _ => None,
        };
        let is_variable = |name: &str| {
            self.is_value_name(name)
                || self.global_for(name).is_some()
                || self.fn_signatures.contains_key(name)
        };
        let key = match expr {
            HirExpr::LoadVar(name) if !is_variable(name) => name.clone(),
            HirExpr::MemberAccess(owner, variant) => member(owner, variant)?,
            HirExpr::MethodCall(owner, variant, _) => member(owner, variant)?,
            HirExpr::Call(callee, ..) => match &**callee {
                HirExpr::LoadVar(name) if !is_variable(name) => name.clone(),
                HirExpr::MemberAccess(owner, variant) => member(owner, variant)?,
                _ => return None,
            },
            HirExpr::NewInstance(name, _) => name.replacen('.', "::", 1),
            _ => return None,
        };
        self.variant_tags.contains_key(&key).then_some(key)
    }

    /// `Enum.Variant(args)`.
    pub(super) fn construct_variant(&mut self, key: &str, args: &[HirExpr]) -> VirtualRegister {
        if !self.counts_owners() {
            if self.uses_jit_values() {
                return self.construct_object_variant(key, args);
            }
            let non_escaping = std::mem::take(&mut self.current_let_non_escaping);
            let payload = self.emit_enum_payload_handle(args);
            self.current_let_non_escaping = non_escaping;
            return self.emit_construct_enum(key, payload);
        }
        let (payload, payload_kind) = match args {
            [] => (self.emit_imm_vreg(0), NO_PAYLOAD),
            [arg] => self.lower_operand(arg, None),
            args => {
                let mut held = ownership::Held::default();
                let handles: Vec<_> = args
                    .iter()
                    .map(|arg| self.lower_copied(arg, &mut held))
                    .collect();
                let words = self.store_words(&handles);
                let array = self.call_for_word("aot_make_plain_array", &words);
                self.end_held(held);
                (array, kind::OWNED)
            }
        };
        let (enum_name, variant) = Self::split_variant_key(key);
        let index = self.word_variant(&variant).filter(|_| {
            matches!(
                (enum_name.as_str(), variant.as_str()),
                ("Option", "None" | "Some") | ("Result", "Ok" | "Err")
            )
        });
        let make = |this: &mut Self| {
            let enum_name = this.literal_address(&enum_name);
            let variant = this.literal_address(&variant);
            let payload_kind = this.emit_imm_vreg(payload_kind as i64);
            this.call_for_word(
                "aot_make_enum",
                &[enum_name, variant, payload, payload_kind],
            )
        };
        let Some(index) = index else {
            return make(self);
        };
        if index == word::NONE && payload_kind == NO_PAYLOAD {
            return self.emit_imm_vreg(word::word(index, word::kind::NOTHING, 0) as i64);
        }
        // The kind in the word, and the bits that a value has to lose.
        let unused = i64::from(64 - word::VALUE_BITS);
        let (word_kind, is_float) = match payload_kind {
            kind::INT => (word::kind::INT, false),
            kind::I64 => (word::kind::I64, false),
            kind::BOOL => (word::kind::BOOL, false),
            kind::F64 => (word::kind::F64, true),
            kind::LITERAL => (word::kind::LITERAL, false),
            _ => return make(self),
        };
        if index == word::NONE {
            return make(self);
        }
        let slow = self.fresh_label("enum_make");
        let done = self.fresh_label("enum_made");
        let (out, back) = if is_float {
            // The low bits have to be zero. NaN is made by the runtime.
            let low = self.copy(payload);
            self.shift(low, ShiftKind::Left, i64::from(word::VALUE_BITS));
            self.leave_if(
                reg(low),
                ConditionCode::NotEqual,
                MachineOperand::Immediate(0),
                &slow,
            );
            let exponent = self.copy(payload);
            self.shift(exponent, ShiftKind::Left, 1);
            self.shift(exponent, ShiftKind::Right, 53);
            self.leave_if(
                reg(exponent),
                ConditionCode::Equal,
                MachineOperand::Immediate(0x7FF),
                &slow,
            );
            let out = self.copy(payload);
            self.shift(out, ShiftKind::Right, unused);
            (out, 0)
        } else {
            let out = self.copy(payload);
            if payload_kind == kind::LITERAL {
                // Addresses in the program are small, unless it can be moved.
                let high = self.copy(payload);
                self.shift(high, ShiftKind::Right, i64::from(word::VALUE_BITS));
                self.leave_if(
                    reg(high),
                    ConditionCode::NotEqual,
                    MachineOperand::Immediate(0),
                    &slow,
                );
            } else if payload_kind != kind::BOOL {
                self.shift(out, ShiftKind::Left, unused);
                let kept = self.copy(out);
                self.shift(kept, ShiftKind::Arithmetic, unused);
                self.leave_if(reg(kept), ConditionCode::NotEqual, reg(payload), &slow);
            }
            let unused = if matches!(payload_kind, kind::BOOL | kind::LITERAL) {
                0
            } else {
                unused
            };
            (out, unused)
        };
        if back != 0 {
            self.shift(out, ShiftKind::Right, back);
        }
        let marker = self.emit_imm_vreg(word::word(index, word_kind, 0) as i64);
        self.emit(MachineInstruction::Add {
            dst: reg(out),
            src: reg(marker),
        });
        if payload_kind != kind::BOOL {
            self.emit(MachineInstruction::Branch {
                target: done.clone(),
            });
            self.current_block_id = self.func.create_block(&slow);
            let made = make(self);
            self.emit(MachineInstruction::Move {
                dst: reg(out),
                src: reg(made),
            });
            self.enter(&done);
        }
        out
    }

    fn shift(&mut self, value: VirtualRegister, shift: ShiftKind, bits: i64) {
        let dst = reg(value);
        let src = MachineOperand::Immediate(bits);
        self.emit(match shift {
            ShiftKind::Left => MachineInstruction::Shl { dst, src },
            ShiftKind::Right => MachineInstruction::Shr { dst, src },
            ShiftKind::Arithmetic => MachineInstruction::Sar { dst, src },
        });
    }

    /// The number of the variant called `name` in words that are enum values,
    /// if this function looks into such words.
    fn word_variant(&self, name: &str) -> Option<u64> {
        let is_used = self.scope.enum_words && self.can_reach_slots();
        is_used.then(|| word::named(name)).flatten()
    }

    /// Tell the runtime what the compiler found out about enum values.
    pub(super) fn set_up_enum_words(&mut self) {
        if self.scope.enum_words && self.counts_owners() && self.func.name == "main" {
            self.emit_call_with_args("aot_enum_values_are_words", &[]);
        }
    }

    /// Whether `value` is the variant called `name`, and carries something if
    /// that is `needed`: go to `yes` or `no`.
    fn branch_variant(
        &mut self,
        value: VirtualRegister,
        name: &str,
        needed: bool,
        yes: &str,
        no: &str,
    ) {
        let index = self
            .word_variant(name)
            .filter(|&index| index != word::NONE || !needed);
        if let Some(index) = index {
            let prefix = |index| (word::word(index, 0, 0) >> word::VARIANT_SHIFT) as i64;
            let found = self.copy(value);
            self.shift(found, ShiftKind::Right, word::VARIANT_SHIFT.into());
            self.leave_if(
                reg(found),
                ConditionCode::Equal,
                MachineOperand::Immediate(prefix(index)),
                yes,
            );
            // Another variant, or a value that is no word.
            self.shift(found, ShiftKind::Right, 2);
            self.leave_if(
                reg(found),
                ConditionCode::Equal,
                MachineOperand::Immediate(prefix(0) >> 2),
                no,
            );
        }
        let variant = self.literal_address(name);
        let needed = self.emit_imm_vreg(i64::from(needed));
        let is = self.call_for_word("aot_enum_is", &[value, variant, needed]);
        self.branch_if(is, yes, no);
    }

    /// The word of the number of type `ty` that `value` carries, which is the
    /// variant called `name`.
    fn load_number(&mut self, value: VirtualRegister, name: &str, ty: &HirType) -> VirtualRegister {
        let Some((index, number)) = self.word_variant(name).zip(ownership::number_kind(ty)) else {
            return self.load_payload(value, name);
        };
        let slow = self.fresh_label("number_load");
        let done = self.fresh_label("number_loaded");
        let found = self.copy(value);
        let out = self.copy(value);
        // The two kinds of integers differ in the last bit only.
        let (expected, ignored) = match number {
            kind::F64 => (word::kind::F64, 0),
            _ => (word::kind::INT, 1),
        };
        let bits = i64::from(word::KIND_SHIFT) + ignored;
        self.shift(found, ShiftKind::Right, bits);
        let is_simple = matches!(number, kind::F64 | kind::INT | kind::I64);
        if is_simple {
            self.leave_if(
                reg(found),
                ConditionCode::NotEqual,
                MachineOperand::Immediate((word::word(index, expected, 0) >> bits) as i64),
                &slow,
            );
            let unused = i64::from(64 - word::VALUE_BITS);
            self.shift(out, ShiftKind::Left, unused);
            if number != kind::F64 {
                self.shift(out, ShiftKind::Arithmetic, unused);
            }
            self.emit(MachineInstruction::Branch {
                target: done.clone(),
            });
            self.current_block_id = self.func.create_block(&slow);
        }
        let loaded = self.call_for_word("aot_enum_load", &[value]);
        let number = self.emit_imm_vreg(number as i64);
        let owned = self.emit_imm_vreg(1);
        let word = self.call_for_word("aot_declared_word", &[loaded, number, owned]);
        self.emit_index_error_check_of(word);
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: reg(word),
        });
        self.enter(&done);
        out
    }

    /// What `value` carries, which is the variant called `name`.
    fn load_payload(&mut self, value: VirtualRegister, name: &str) -> VirtualRegister {
        let Some(index) = self.word_variant(name) else {
            return self.call_for_word("aot_enum_load", &[value]);
        };
        let slow = self.fresh_label("enum_load");
        let done = self.fresh_label("enum_loaded");
        let found = self.copy(value);
        self.shift(found, ShiftKind::Right, i64::from(word::KIND_SHIFT) + 1);
        // An integer: the kinds differ in the bit that is gone.
        let integer = word::word(index, word::kind::INT, 0) >> (word::KIND_SHIFT + 1);
        self.leave_if(
            reg(found),
            ConditionCode::NotEqual,
            MachineOperand::Immediate(integer as i64),
            &slow,
        );
        let out = self.copy(value);
        let unused = i64::from(64 - word::VALUE_BITS);
        self.shift(out, ShiftKind::Left, unused);
        self.shift(out, ShiftKind::Arithmetic, unused);
        self.emit(MachineInstruction::Branch {
            target: done.clone(),
        });
        self.current_block_id = self.func.create_block(&slow);
        let loaded = self.call_for_word("aot_enum_load", &[value]);
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: reg(loaded),
        });
        self.enter(&done);
        out
    }

    /// An enum value in the table of the JIT.
    fn construct_object_variant(&mut self, key: &str, args: &[HirExpr]) -> VirtualRegister {
        self.current_let_non_escaping = false;
        let payload = match args {
            [arg] => Some(self.lower_to_handle(arg)),
            args => self.emit_enum_payload_handle(args),
        };
        let has_payload = self.emit_imm_vreg(i64::from(payload.is_some()));
        let payload = payload.unwrap_or_else(|| self.emit_imm_vreg(0));
        let (enum_name, variant) = Self::split_variant_key(key);
        let enum_name = self.literal_address(&enum_name);
        let variant = self.literal_address(&variant);
        self.call_for_word(
            "aot_make_enum_object",
            &[enum_name, variant, payload, has_payload],
        )
    }

    /// Declare the names of `pattern` as values whose types are not known, for
    /// questions about an arm outside of it.
    pub(super) fn with_arm_names<T>(
        &self,
        target: &HirExpr,
        pattern: &HirPattern,
        ask: impl FnOnce(&Self) -> T,
    ) -> T {
        let mut names = Vec::new();
        collect_names(pattern, &mut names);
        let ty = match pattern {
            HirPattern::EnumVariant(..) if !names.is_empty() => {
                self.payload_type(self.infer_expr_type(target).as_ref(), pattern)
            }
            _ => None,
        };
        let mark = self.arm_names.borrow().len();
        let names = names.into_iter().map(|name| {
            let ty = ty.clone().filter(|_| !self.boxed_vars.contains(&name));
            (name, ty)
        });
        self.arm_names.borrow_mut().extend(names);
        let answer = ask(self);
        self.arm_names.borrow_mut().truncate(mark);
        answer
    }

    /// The number that the name in `pattern` stands for, if a value of type
    /// `ty` says so: `Option<i64>` or `Result<f64, string>`.
    fn payload_type(&self, ty: Option<&HirType>, pattern: &HirPattern) -> Option<HirType> {
        let HirPattern::EnumVariant(variant, parts) = pattern else {
            return None;
        };
        let [HirPattern::Variable(_)] = parts.as_slice() else {
            return None;
        };
        let Some(HirType::Class(name)) = ty else {
            return None;
        };
        self.word_variant("Some")?;
        let arguments = |of: &str| name.strip_prefix(of)?.strip_suffix('>');
        let (_, variant) = Self::split_variant_key(variant);
        let declared = match variant.as_str() {
            "Some" => arguments("Option<")?,
            "Ok" => arguments("Result<")?.split_once(',')?.0,
            "Err" => arguments("Result<")?.rsplit_once(',')?.1,
            _ => return None,
        };
        let ty = crate::parsing::hir_lower::type_from_annotation(declared);
        let ty = if ty == HirType::Float {
            HirType::F64
        } else {
            ty
        };
        ownership::number_kind(&ty).map(|_| ty)
    }

    /// The static type of a `match`, if one of its arms is always taken and
    /// all of them have it.
    pub(super) fn match_type(
        &self,
        target: &HirExpr,
        arms: &[(HirPattern, HirExpr)],
    ) -> Option<HirType> {
        let (last, _) = arms.last()?;
        if !matches!(last, HirPattern::Wildcard | HirPattern::Variable(_)) {
            return None;
        }
        // What lowering adds after the pattern that it has checked before is
        // not reached.
        let is_reached = |pattern: &HirPattern| !matches!(pattern, HirPattern::Variable(name) if name == UNREACHED);
        let mut types =
            arms.iter()
                .filter(|(pattern, _)| is_reached(pattern))
                .map(|(pattern, arm)| {
                    self.with_arm_names(target, pattern, |this| this.infer_expr_type(arm))
                });
        let first = types.next()??;
        types.all(|ty| ty.as_ref() == Some(&first)).then_some(first)
    }

    /// `match target { arms }`, which is `expr`.
    pub(super) fn try_lower_match(
        &mut self,
        expr: &HirExpr,
        target: &HirExpr,
        arms: &[(HirPattern, HirExpr)],
    ) -> Option<VirtualRegister> {
        if !self.counts_owners() {
            return None;
        }
        let whole = self.ownership(expr);
        let ty = self.infer_expr_type(expr);
        let target_ty = self.infer_expr_type(target);
        let value = self.lower_stored(target);
        let mut held = Vec::new();
        self.guard_temporary(target, value, &mut held);

        // What a nested pattern looks at, by depth. A later arm replaces it.
        let depth = arms.iter().map(|(p, _)| nested_payloads(p)).max();
        let mut payloads = Vec::new();
        for _ in 0..depth.unwrap_or(0) {
            let nothing = self.emit_imm_vreg(0);
            let owner = self.declare_hidden_owner(nothing);
            let slot = self.local_vars[&owner].0;
            payloads.push(slot);
            held.push(ownership::Guard {
                name: owner,
                is_shared: false,
                is_integer: false,
            });
        }

        let out = if is_float_type(ty.as_ref()) {
            self.func.alloc_fp_vreg()
        } else {
            self.func.alloc_vreg()
        };
        let end = self.fresh_label("match_end");
        let switch =
            int_switch_plan(arms).filter(|_| target_ty.as_ref().is_some_and(is_word_int_type));
        if let Some((cases, default_arm)) = switch {
            let labels: Vec<_> = arms
                .iter()
                .map(|_| self.fresh_label("match_body"))
                .collect();
            let no_match = self.fresh_label("match_none");
            let cases = cases
                .iter()
                .map(|&(value, arm)| SwitchCase {
                    value,
                    target_label: labels[arm].clone(),
                })
                .collect();
            let default = default_arm.map_or(&no_match, |arm| &labels[arm]).clone();
            let strategy = SwitchLowering::select_strategy(cases, default);
            let block = self.current_block_id as usize;
            SwitchLowering::lower_switch(self.func, block, value, strategy);
            for ((pattern, arm), label) in arms.iter().zip(&labels) {
                self.current_block_id = self.func.create_block(label);
                self.push_var_scope();
                self.bind_top(pattern, target, value, target_ty.as_ref(), &payloads);
                self.lower_match_arm(arm, whole, ty.as_ref(), out, &end);
            }
            self.current_block_id = self.func.create_block(&no_match);
        } else {
            for (pattern, arm) in arms {
                let body = self.fresh_label("match_body");
                let next = self.fresh_label("match_next");
                self.check_pattern(value, target_ty.as_ref(), pattern, &payloads, &body, &next);
                self.current_block_id = self.func.create_block(&body);
                self.push_var_scope();
                self.bind_top(pattern, target, value, target_ty.as_ref(), &payloads);
                self.lower_match_arm(arm, whole, ty.as_ref(), out, &end);
                self.current_block_id = self.func.create_block(&next);
            }
        }
        // Without a static type there may be no arm for the value.
        if ty.is_none() {
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                src: MachineOperand::Immediate(adesh_runtime::immediate::NULL_WORD as i64),
            });
        }
        self.emit(MachineInstruction::Branch {
            target: end.clone(),
        });
        self.current_block_id = self.func.create_block(&end);
        self.end_guards(held);
        Some(out)
    }

    /// Lower an arm in the scope of its names, which ends here.
    fn lower_match_arm(
        &mut self,
        arm: &HirExpr,
        whole: Ownership,
        ty: Option<&HirType>,
        out: VirtualRegister,
        end: &str,
    ) {
        let value = if matches!(ty, Some(HirType::String)) {
            self.lower_stored(arm)
        } else {
            self.lower_conditional_arm(arm, ty)
        };
        self.own_arm(whole, arm, value);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(out)),
            src: MachineOperand::Register(MachineRegister::Virtual(value)),
        });
        self.pop_var_scope();
        self.emit(MachineInstruction::Branch {
            target: end.to_string(),
        });
    }

    /// Branch to `matched` or `failed`. `ty` is the static type of `value`.
    fn check_pattern(
        &mut self,
        value: VirtualRegister,
        ty: Option<&HirType>,
        pattern: &HirPattern,
        payloads: &[i32],
        matched: &str,
        failed: &str,
    ) {
        match pattern {
            HirPattern::Wildcard | HirPattern::Variable(_) => {
                self.emit(MachineInstruction::Branch {
                    target: matched.to_string(),
                });
            }
            HirPattern::Or(a, b) => {
                let mut names = Vec::new();
                collect_names(pattern, &mut names);
                if !names.is_empty() {
                    self.unsupported("a name in one of several patterns of a match arm");
                }
                let second = self.fresh_label("match_or");
                self.check_pattern(value, ty, a, payloads, matched, &second);
                self.current_block_id = self.func.create_block(&second);
                self.check_pattern(value, ty, b, payloads, matched, failed);
            }
            HirPattern::Literal(literal) => {
                let equal = self.equals_literal(value, ty, literal);
                self.branch_if(equal, matched, failed);
            }
            HirPattern::EnumVariant(name, parts) => {
                if parts.len() > 1 {
                    self.unsupported(format!(
                        "enum variant pattern `{name}` has {} sub-patterns; only single-payload variants are supported in the native backend",
                        parts.len()
                    ));
                }
                let (_, variant) = Self::split_variant_key(name);
                let needed = !parts.is_empty();
                let (Some(part), Some((&slot, inner))) =
                    (nested_pattern(parts), payloads.split_first())
                else {
                    self.branch_variant(value, &variant, needed, matched, failed);
                    return;
                };
                let look = self.fresh_label("match_payload");
                self.branch_variant(value, &variant, needed, &look, failed);
                self.current_block_id = self.func.create_block(&look);
                let payload = self.load_payload(value, &variant);
                let previous = self.load_slot(slot);
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(slot),
                    src: MachineOperand::Register(MachineRegister::Virtual(payload)),
                });
                self.emit_call_with_args("aot_release_handle", &[previous]);
                let payload = self.load_slot(slot);
                self.check_pattern(payload, None, part, inner, matched, failed);
            }
        }
    }

    fn load_slot(&mut self, slot: i32) -> VirtualRegister {
        let value = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(value)),
            src: MachineOperand::StackSlot(slot),
        });
        value
    }

    fn branch_if(&mut self, condition: VirtualRegister, yes: &str, no: &str) {
        self.emit(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(condition)),
            rhs: MachineOperand::Immediate(0),
        });
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::NotEqual,
            target: yes.to_string(),
        });
        self.emit(MachineInstruction::Branch {
            target: no.to_string(),
        });
    }

    fn equals_literal(
        &mut self,
        value: VirtualRegister,
        ty: Option<&HirType>,
        literal: &HirLiteral,
    ) -> VirtualRegister {
        let (right, right_kind) = self.lower_operand(&HirExpr::Literal(literal.clone()), None);
        let left_kind = match ty {
            Some(HirType::F32) => kind::F32,
            _ if self.func.vreg_class(value) == RegisterClass::Float => kind::F64,
            Some(ty) => ownership::word_kind(ty).unwrap_or(kind::BORROWED),
            None => kind::BORROWED,
        };
        let is_word = |k| !matches!(k, kind::BORROWED | kind::OWNED | kind::LITERAL);
        let is_float = |k| matches!(k, kind::F32 | kind::F64);
        let same =
            left_kind == right_kind || ty.is_some_and(is_word_int_type) && right_kind == kind::INT;
        if same && is_word(left_kind) && !is_float(left_kind) {
            let equal = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(equal)),
                src: MachineOperand::Immediate(0),
            });
            self.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(value)),
                rhs: MachineOperand::Register(MachineRegister::Virtual(right)),
            });
            self.emit(MachineInstruction::SetCc {
                cc: ConditionCode::Equal,
                dst: MachineOperand::Register(MachineRegister::Virtual(equal)),
            });
            return equal;
        }
        let left = self.float_bits(value);
        let left_kind = self.emit_imm_vreg(left_kind as i64);
        let right_kind = self.emit_imm_vreg(right_kind as i64);
        self.call_for_word("aot_words_equal", &[left, left_kind, right, right_kind])
    }

    /// Declare what `pattern` binds in the value of `target`.
    fn bind_top(
        &mut self,
        pattern: &HirPattern,
        target: &HirExpr,
        value: VirtualRegister,
        ty: Option<&HirType>,
        payloads: &[i32],
    ) {
        let HirPattern::Variable(name) = pattern else {
            self.bind_payload(pattern, value, ty, payloads);
            return;
        };
        if self.boxed_vars.contains(name) {
            let handle = self.wrap_vreg_to_handle(target, value);
            self.declare_arm_name(name, handle, None);
            return;
        }
        // The arm may assign to the variable that holds the value.
        let counted = self.func.vreg_class(value) != RegisterClass::Float && self.may_be_handle(ty);
        if counted {
            self.emit_call_with_args("aot_retain_handle", &[value]);
        }
        self.declare_arm_name(name, value, ty.cloned());
    }

    fn bind_payload(
        &mut self,
        pattern: &HirPattern,
        value: VirtualRegister,
        ty: Option<&HirType>,
        payloads: &[i32],
    ) {
        let HirPattern::EnumVariant(variant, parts) = pattern else {
            return;
        };
        match parts.as_slice() {
            [HirPattern::Variable(name)] => {
                let (_, variant) = Self::split_variant_key(variant);
                let is_shared = self.boxed_vars.contains(name);
                if let Some(ty) = self.payload_type(ty, pattern).filter(|_| !is_shared) {
                    let payload = self.load_number(value, &variant, &ty);
                    self.declare_arm_name(name, payload, Some(ty));
                    return;
                }
                let payload = self.load_payload(value, &variant);
                if is_shared {
                    let handle = self.call_for_word("aot_wrap_ptr", &[payload]);
                    self.declare_arm_name(name, handle, None);
                    self.emit_call_with_args("aot_release_handle", &[handle]);
                } else {
                    self.declare_arm_name(name, payload, None);
                }
            }
            [part] => {
                if let Some((&slot, inner)) = payloads.split_first() {
                    let payload = self.load_slot(slot);
                    self.bind_payload(part, payload, None, inner);
                }
            }
            _ => {}
        }
    }

    /// Declare a variable of the arm. It owns `value`, or the cell with it if
    /// a closure shares the variable.
    fn declare_arm_name(&mut self, name: &str, value: VirtualRegister, ty: Option<HirType>) {
        let is_shared = self.boxed_vars.contains(name);
        let value = if is_shared {
            self.emit_make_cell(value)
        } else {
            value
        };
        let slot = -(self.alloc_stack_slot(8) + 8);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(slot),
            src: MachineOperand::Register(MachineRegister::Virtual(value)),
        });
        if is_shared || ty.is_none() {
            self.owned_slots.insert(slot);
        }
        self.declare_local(name, slot, ty);
    }
}

fn collect_names(pattern: &HirPattern, names: &mut Vec<String>) {
    match pattern {
        HirPattern::Variable(name) => names.push(name.clone()),
        HirPattern::Or(a, b) => {
            collect_names(a, names);
            collect_names(b, names);
        }
        HirPattern::EnumVariant(_, parts) => {
            for part in parts {
                collect_names(part, names);
            }
        }
        HirPattern::Literal(_) | HirPattern::Wildcard => {}
    }
}

/// The part of a variant pattern that does not accept every payload.
fn nested_pattern(parts: &[HirPattern]) -> Option<&HirPattern> {
    parts
        .first()
        .filter(|part| !matches!(part, HirPattern::Wildcard | HirPattern::Variable(_)))
}

/// How many payloads inside each other `pattern` has to look at.
fn nested_payloads(pattern: &HirPattern) -> usize {
    match pattern {
        HirPattern::Or(a, b) => nested_payloads(a).max(nested_payloads(b)),
        HirPattern::EnumVariant(_, parts) => {
            nested_pattern(parts).map_or(0, |part| 1 + nested_payloads(part))
        }
        _ => 0,
    }
}

#[derive(Clone, Copy)]
enum ShiftKind {
    Left,
    Right,
    Arithmetic,
}

/// Whether the values of `Option` and `Result` in this program can be words
/// without anybody noticing. A word cannot be changed in place, so nothing may
/// store to a field that an enum value has. It is not worth it without them.
pub(super) fn values_are_words(module: &HirModule) -> bool {
    let mut search = EnumUse::default();
    let mut body = |stmts: &[HirStmt], in_class: bool| {
        search.in_class = in_class;
        stmts.iter().for_each(|stmt| search.stmt(&mut stmt.clone()));
    };
    body(&module.statements, false);
    for function in &module.functions {
        body(&function.body, false);
    }
    for class in &module.classes {
        for method in class.methods.iter().chain(&class.static_methods) {
            body(&method.body, true);
        }
    }
    search.makes && !search.stores
}

#[derive(Default)]
struct EnumUse {
    /// `this` is an instance, not an enum value.
    in_class: bool,
    makes: bool,
    stores: bool,
}

impl EnumUse {
    fn stmt(&mut self, stmt: &mut HirStmt) {
        match stmt {
            HirStmt::Assign { target, .. } => self.store(target),
            HirStmt::FunctionDef { body, .. } => {
                body.iter().for_each(|stmt| self.stmt(&mut stmt.clone()));
            }
            HirStmt::ClassDef(class) => {
                let outside = std::mem::replace(&mut self.in_class, true);
                for method in class.methods.iter().chain(&class.static_methods) {
                    let body = method.body.iter();
                    body.for_each(|stmt| self.stmt(&mut stmt.clone()));
                }
                self.in_class = outside;
            }
            HirStmt::Extend { methods, .. } => {
                let outside = std::mem::replace(&mut self.in_class, false);
                for method in methods {
                    let body = method.body.iter();
                    body.for_each(|stmt| self.stmt(&mut stmt.clone()));
                }
                self.in_class = outside;
            }
            _ => {}
        }
        each_part(stmt, &mut |part| match part {
            Part::Stmt(stmt) => self.stmt(stmt),
            Part::Expr(expr) => self.expr(expr),
        });
    }

    fn expr(&mut self, expr: &mut HirExpr) {
        match expr {
            HirExpr::LoadVar(name) => {
                self.makes |= matches!(name.as_str(), "Some" | "None" | "Ok" | "Err");
            }
            HirExpr::MemberAccess(owner, _) | HirExpr::MethodCall(owner, ..) if matches!(&**owner, HirExpr::LoadVar(name) if name == "Option" || name == "Result") =>
            {
                self.makes = true;
            }
            HirExpr::NewInstance(name, _) => {
                self.makes |= name.starts_with("Option.") || name.starts_with("Result.");
            }
            HirExpr::SetMember(object, field, _) => self.store_field(object, field),
            HirExpr::Update(place, ..) | HirExpr::Borrow(place, _) | HirExpr::BorrowMut(place) => {
                self.store(place)
            }
            HirExpr::Lambda(_, body, _) => {
                body.iter().for_each(|stmt| self.stmt(&mut stmt.clone()));
            }
            _ => {}
        }
        each_operand(expr, &mut |operand| self.expr(operand));
    }

    fn store(&mut self, place: &HirExpr) {
        if let HirExpr::MemberAccess(object, field) = place {
            self.store_field(object, field);
        }
    }

    fn store_field(&mut self, object: &HirExpr, field: &str) {
        let is_instance = self.in_class
            && match object {
                HirExpr::This => true,
                HirExpr::LoadVar(name) => name == "this" || name == "self",
                _ => false,
            };
        self.stores |= !is_instance && matches!(field, "value" | "tag" | "__tag" | "__enum");
    }
}
