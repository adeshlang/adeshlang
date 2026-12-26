//! Enum values and `match` in executables.
//!
//! An enum value is a counted handle like a string or an object, see
//! `adesh_runtime::enum_value`. The JIT makes an object in its own table, and
//! targets without the runtime keep the cells of `emit_construct_enum`.

use super::*;
use adesh_runtime::enum_value::NO_PAYLOAD;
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
        let enum_name = self.literal_address(&enum_name);
        let variant = self.literal_address(&variant);
        let payload_kind = self.emit_imm_vreg(payload_kind as i64);
        self.call_for_word(
            "aot_make_enum",
            &[enum_name, variant, payload, payload_kind],
        )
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
        pattern: &HirPattern,
        ask: impl FnOnce(&Self) -> T,
    ) -> T {
        let mark = self.arm_names.borrow().len();
        collect_names(pattern, &mut self.arm_names.borrow_mut());
        let answer = ask(self);
        self.arm_names.borrow_mut().truncate(mark);
        answer
    }

    /// The static type of a `match`, if one of its arms is always taken and
    /// all of them have it.
    pub(super) fn match_type(&self, arms: &[(HirPattern, HirExpr)]) -> Option<HirType> {
        let (last, _) = arms.last()?;
        if !matches!(last, HirPattern::Wildcard | HirPattern::Variable(_)) {
            return None;
        }
        let mut types = arms
            .iter()
            .map(|(pattern, arm)| self.with_arm_names(pattern, |this| this.infer_expr_type(arm)));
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
                let variant = self.literal_address(&variant);
                let needs_payload = self.emit_imm_vreg(i64::from(!parts.is_empty()));
                let is = self.call_for_word("aot_enum_is", &[value, variant, needs_payload]);
                let (Some(part), Some((&slot, inner))) =
                    (nested_pattern(parts), payloads.split_first())
                else {
                    self.branch_if(is, matched, failed);
                    return;
                };
                let look = self.fresh_label("match_payload");
                self.branch_if(is, &look, failed);
                self.current_block_id = self.func.create_block(&look);
                let payload = self.call_for_word("aot_enum_load", &[value]);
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
            self.bind_payload(pattern, value, payloads);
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

    fn bind_payload(&mut self, pattern: &HirPattern, value: VirtualRegister, payloads: &[i32]) {
        let HirPattern::EnumVariant(_, parts) = pattern else {
            return;
        };
        match parts.as_slice() {
            [HirPattern::Variable(name)] => {
                let payload = self.call_for_word("aot_enum_load", &[value]);
                if self.boxed_vars.contains(name) {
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
                    self.bind_payload(part, payload, inner);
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
