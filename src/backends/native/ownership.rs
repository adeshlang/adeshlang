//! Who owns the values that compiled code holds.
//!
//! The runtime counts the owners of a handle (`aot_retain_handle`,
//! `aot_release_handle`). In an executable:
//!
//! - an expression gives an *owned* handle if it made the value, and a
//!   *borrowed* one if it read a variable;
//! - a variable owns what it holds, so storing a borrowed handle adds an owner,
//!   and a new value or the end of the scope releases the old one;
//! - parameters are borrowed from the caller, results are owned by it;
//! - an owned handle that is not stored is released after its last use, also
//!   when that use throws.
//!
//! Where the owner of a handle is not known, code keeps it alive: that costs
//! memory and never leaves a dangling handle.
//!
//! The in-process JITs have their own value tables without counts, and keep
//! the plain calls.

use super::*;
use crate::backends::common::instance_readers::{self, Method};
use crate::parsing::hir::HirMethod;
use adesh_runtime::words::{form, kind};

/// What lowering an expression leaves in its register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ownership {
    /// Made by the expression. Someone has to release it.
    Owned,
    /// Belongs to a variable.
    Borrowed,
    /// Not known to be either.
    Unknown,
}

/// A step from a container to one of its parts.
enum PlaceStep<'e> {
    Element(&'e HirExpr),
    Field(&'e str),
    /// A variable that holds a text or anything else.
    Key(&'e HirExpr),
}

/// An owned value in a stack slot for the duration of a call.
pub(super) struct Guard {
    pub(super) name: String,
    /// Something else mostly owns the value too, so that the release at the
    /// end is only a count.
    pub(super) is_shared: bool,
    /// An integer, which is a handle only if its word would look like one.
    pub(super) is_integer: bool,
}

/// Operands of a runtime call that nothing holds afterwards.
#[derive(Default)]
pub(super) struct Held {
    pub(super) guards: Vec<Guard>,
    /// Handles made from numbers. Only a number that does not fit in the
    /// handle word has a table entry, which an exception may leave behind.
    boxed: Vec<VirtualRegister>,
}

/// What turns a handle into the word of a value of type `ty`. If the type does
/// not say that it is one, a boolean or character stays a handle: its word would
/// print and compare as a number.
pub(super) fn unbox_symbol(ty: Option<&HirType>) -> &'static str {
    match ty {
        Some(HirType::Bool | HirType::Char) => "aot_unbox",
        _ => "aot_unbox_int",
    }
}

/// Whether `field` of a string or container is a count, like its length.
pub(super) fn is_count(field: &str) -> bool {
    matches!(field, "len" | "length" | "capacity" | "metadata_size")
}

/// What a constructor does with one argument if all it does is to store them.
pub struct StoredArgument {
    /// Which argument it is, not counting `this`.
    argument: usize,
    field: String,
    ty: Option<HirType>,
}

/// Find the classes whose constructor only stores each parameter in a field of
/// its own. `found` has nothing for a class whose name is not unique.
pub(super) fn find_storing_constructors(
    statements: &[HirStmt],
    found: &mut HashMap<String, Option<Vec<StoredArgument>>>,
) {
    for statement in statements {
        match statement {
            HirStmt::ClassDef(class) => {
                let mut constructors = class.methods.iter().filter(|m| m.name == "__ctor__");
                let stored = match (constructors.next(), constructors.next()) {
                    (Some(constructor), None) => stored_arguments(constructor),
                    _ => None,
                };
                found
                    .entry(class.name.clone())
                    .and_modify(|known| *known = None)
                    .or_insert(stored);
            }
            HirStmt::Block(inner) => find_storing_constructors(inner, found),
            _ => {}
        }
    }
}

fn stored_arguments(constructor: &HirMethod) -> Option<Vec<StoredArgument>> {
    let params = &constructor.params;
    if constructor.is_async || constructor.body.len() != params.len() {
        return None;
    }
    let mut stored: Vec<StoredArgument> = Vec::new();
    for statement in constructor.body.iter() {
        let (object, field, value) = field_store(statement)?;
        let HirExpr::LoadVar(name) = value else {
            return None;
        };
        let argument = params.iter().position(|(param, _)| param == name)?;
        let is_new = |s: &StoredArgument| s.argument != argument && s.field != field;
        if !is_this(object) || !stored.iter().all(is_new) {
            return None;
        }
        stored.push(StoredArgument {
            argument,
            field: field.to_string(),
            ty: params[argument].1.clone(),
        });
    }
    Some(stored)
}

/// The object, field and value of `object.field = value`.
fn field_store(statement: &HirStmt) -> Option<(&HirExpr, &str, &HirExpr)> {
    match statement {
        HirStmt::Expr(HirExpr::SetMember(object, field, value)) => Some((object, field, value)),
        HirStmt::Assign {
            target: HirExpr::MemberAccess(object, field),
            value,
            ..
        } => Some((object, field, value)),
        _ => None,
    }
}

fn is_this(object: &HirExpr) -> bool {
    match object {
        HirExpr::This => true,
        HirExpr::LoadVar(name) => name == "this",
        _ => false,
    }
}

impl<'a> FunctionLoweringContext<'a> {
    /// Whether this function counts owners; see the module documentation.
    pub(in crate::backends::native) fn counts_owners(&self) -> bool {
        self.scope.enable_native_unwind
            && self.scalar_slot_size() == 8
            && self
                .target
                .arch_descriptor()
                .runtime_capabilities
                .allocation
    }

    /// What is known about the methods that `call` can reach.
    pub(super) fn method_in_jit(&self, call: &HirExpr, method: &str) -> Method {
        if !self.scope.method_owners.contains_key(method) {
            Method::BuiltIn
        } else if self
            .infer_expr_type(call)
            .is_some_and(|ty| !self.may_be_handle(Some(&ty)))
        {
            Method::DeclaredPlain
        } else {
            Method::Declared
        }
    }

    /// Lower `expr` in the JIT, and give the instances up that only `expr`
    /// needs.
    pub(super) fn lower_expression_in_jit(&mut self, expr: &HirExpr) -> VirtualRegister {
        let parts =
            instance_readers::parts_of(expr, |call, method| self.method_in_jit(call, method));
        let has_parts = !parts.is_empty();
        if has_parts {
            self.readers.enter(&parts);
        }
        let value = self.lower_expression_inner(expr);
        if self.func.vreg_class(value) != RegisterClass::Float {
            if instance_readers::reads_part(expr) {
                self.emit_call_with_args("aot_retain_instance", &[value]);
            }
            self.readers.note(expr, value);
        }
        if has_parts {
            self.release_readers();
        }
        value
    }

    pub(super) fn release_readers(&mut self) {
        for (value, symbol) in self.readers.leave() {
            self.emit_call_with_args(symbol, &[value]);
        }
    }

    /// Whether values are in the table of the JIT, which counts no owners.
    pub(super) fn uses_jit_values(&self) -> bool {
        !self.scope.enable_native_unwind
            && self.scalar_slot_size() == 8
            && self
                .target
                .arch_descriptor()
                .runtime_capabilities
                .allocation
    }

    /// Whether a value of this static type can be a counted handle.
    pub(super) fn may_be_handle(&self, ty: Option<&HirType>) -> bool {
        match ty {
            // A closure that can leave its scope is a value of the runtime.
            Some(HirType::Function(..)) => self.counts_owners(),
            Some(
                HirType::Bool
                | HirType::Char
                | HirType::Null
                | HirType::Borrow(..)
                | HirType::BorrowImmut(_)
                | HirType::BorrowMut(_)
                | HirType::Shared(_)
                | HirType::Weak(_)
                | HirType::Simd(..),
            ) => false,
            Some(HirType::Class(name)) if name.starts_with('*') => false,
            Some(HirType::Class(name) | HirType::Instance(name))
                if self.pod_layouts.contains_key(name) =>
            {
                false
            }
            _ => !is_scalar_number_type(ty),
        }
    }

    pub(super) fn ownership(&self, expr: &HirExpr) -> Ownership {
        use Ownership::*;
        if self.constructed_variant(expr).is_some() {
            return Owned;
        }
        if self.is_bigint_expr(expr) && !matches!(expr, HirExpr::LoadVar(_)) {
            return Owned;
        }
        match expr {
            HirExpr::LoadVar(name) if self.is_arm_name(name) => Owned,
            HirExpr::This => Borrowed,
            HirExpr::LoadVar(name) => {
                let is_local = self.local_vars.contains_key(name);
                if !is_local
                    && !self.captured_vars.contains_key(name)
                    && self.global_for(name).is_none()
                {
                    // A function, module or enum variant.
                    Unknown
                } else if self.global_for(name).is_some() {
                    // Its value may be replaced while it is used.
                    if self.is_replaced_global(name) {
                        Owned
                    } else {
                        Borrowed
                    }
                } else if self.boxed_vars.contains(name) {
                    // Copied out of the cell.
                    Owned
                } else {
                    Borrowed
                }
            }
            HirExpr::Literal(_)
            | HirExpr::ArrayLiteral(_)
            | HirExpr::DictLiteral(_)
            | HirExpr::SetLiteral(_)
            | HirExpr::TupleLiteral(_)
            | HirExpr::ObjectLiteral(_)
            | HirExpr::StructLiteral(..)
            | HirExpr::Lambda(..)
            | HirExpr::Format(..) => Owned,
            HirExpr::NewInstance(name, _)
                if self.scope.class_fields.contains_key(name) || self.is_builtin_map(name) =>
            {
                Owned
            }
            HirExpr::BinaryOp(_, BinOp::Add, _)
                if matches!(self.infer_expr_type(expr), Some(HirType::String)) =>
            {
                Owned
            }
            // Reading a part copies it.
            HirExpr::BinaryOp(
                _,
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod,
                _,
            ) if self.checks_overflow()
                && matches!(self.infer_expr_type(expr), None | Some(HirType::Any)) =>
            {
                Owned
            }
            HirExpr::BinaryOp(lhs, op, rhs)
                if crate::backends::native::checked_int::is_bitwise(op)
                    && (self.is_untyped_value(lhs) || self.is_untyped_value(rhs))
                    && self.infer_expr_type(expr).is_none() =>
            {
                Owned
            }
            // Lowered as an operation with -1.
            HirExpr::UnaryOp(UnaryOp::Neg | UnaryOp::BitNot, inner)
                if self.is_untyped_value(inner) =>
            {
                Owned
            }
            HirExpr::Index(target, _) if !self.is_raw_memory(target) => Owned,
            HirExpr::MemberAccess(target, field)
                if self.is_instance(target)
                    || self.is_object(target)
                    || self.reads_field(target, field) =>
            {
                Owned
            }
            HirExpr::Conditional(_, a, b) | HirExpr::BinaryOp(a, BinOp::And | BinOp::Or, b) => {
                let is_mixed = self.infer_expr_type(expr).is_none();
                self.common_ownership(
                    [a, b]
                        .into_iter()
                        .map(|arm| self.arm_ownership(is_mixed, arm)),
                )
            }
            HirExpr::BinaryOp(a, BinOp::NullCoalesce, b) => {
                match self.either_ownership(&[&**a, &**b]) {
                    // A new handle for the number.
                    Borrowed if self.needs_handle(b) || self.may_be_ambiguous(b) => Owned,
                    either => either,
                }
            }
            HirExpr::Match(target, arms) => {
                let is_mixed = self.infer_expr_type(expr).is_none();
                self.common_ownership(arms.iter().map(|(pattern, arm)| {
                    self.with_arm_names(target, pattern, |this| this.arm_ownership(is_mixed, arm))
                }))
            }
            HirExpr::Call(callee, args, _)
                if super::super::struct_params::copied_argument(callee, args).is_some() =>
            {
                Owned
            }
            HirExpr::Call(callee, ..) => match &**callee {
                HirExpr::LoadVar(name)
                    if !self.local_vars.contains_key(name)
                        && self.fn_signatures.contains_key(name)
                        && !self.foreign_param_types.contains_key(name)
                        && !self.scope.async_functions.contains(name) =>
                {
                    Owned
                }
                HirExpr::LoadVar(name)
                    if matches!(
                        name.as_str(),
                        "str" | "string" | "String" | "concat" | "str_concat"
                    ) =>
                {
                    Owned
                }
                // A closure returns like any other compiled function.
                HirExpr::LoadVar(name) if self.is_variable(name) => Owned,
                HirExpr::Lambda(..) | HirExpr::Call(..) => Owned,
                _ => Unknown,
            },
            HirExpr::MethodCall(_, method, _)
                if adesh_runtime::weak_instance::is_operation(method) =>
            {
                Owned
            }
            // Returns like any other compiled function.
            HirExpr::MethodCall(target, method, _)
                if Self::is_super_expr(target) || self.finds_method_by_class(target, method) =>
            {
                Owned
            }
            HirExpr::MethodCall(target, method, _) => match self.infer_expr_type(target) {
                Some(
                    HirType::String
                    | HirType::Array(..)
                    | HirType::Dict(..)
                    | HirType::Set(_)
                    | HirType::Object
                    | HirType::Tuple(_),
                ) => Owned,
                _ if self.is_instance(target) || self.is_untyped_container(target, method) => Owned,
                _ => Unknown,
            },
            HirExpr::NonNull(inner) => self.ownership(inner),
            HirExpr::Update(target, _, is_prefix)
                if self.may_be_handle(self.infer_expr_type(target).as_ref()) =>
            {
                match self.ownership(target) {
                    Borrowed if !*is_prefix => Owned,
                    either => either,
                }
            }
            HirExpr::Move(inner) => match &**inner {
                // The declaration or assignment that moves clears the source.
                HirExpr::LoadVar(name)
                    if self.local_vars.contains_key(name) && !self.param_names.contains(name) =>
                {
                    Unknown
                }
                inner => self.ownership(inner),
            },
            _ => Unknown,
        }
    }

    /// Whether `expr`, of type string, makes a handle. A variable can also hold
    /// the address of text that foreign code returned.
    pub(super) fn is_new_string(&self, expr: &HirExpr) -> bool {
        self.counts_owners()
            && match expr {
                HirExpr::BinaryOp(..)
                | HirExpr::Index(..)
                | HirExpr::MethodCall(..)
                | HirExpr::MemberAccess(..)
                | HirExpr::Call(..) => self.ownership(expr) == Ownership::Owned,
                HirExpr::Format(..) => true,
                _ => false,
            }
    }

    /// Whether `expr` is an instance of a class or struct of the program.
    /// Whether `target.field` is read by the runtime by name, which makes a new
    /// handle whatever `target` turns out to be.
    fn reads_field(&self, target: &HirExpr, field: &str) -> bool {
        let is_value = match target {
            // Not an enum, module or class.
            HirExpr::LoadVar(name) => {
                self.is_value_name(name)
                    && !matches!(
                        self.var_type(name),
                        Some(HirType::Class(kind)) if self.pod_layouts.contains_key(&kind)
                    )
            }
            HirExpr::MemberAccess(owner, inner) => {
                self.is_instance(owner) || self.reads_field(owner, inner)
            }
            // A part of a container, or what a function of the program returns.
            HirExpr::Index(..) | HirExpr::Call(..) | HirExpr::MethodCall(..) => {
                matches!(self.infer_expr_type(target), None | Some(HirType::Any))
                    && self.ownership(target) == Ownership::Owned
            }
            _ => false,
        };
        is_value && field.parse::<usize>().is_err() && !(is_count(field) && self.has_count(target))
    }

    /// Whether `target` is known to be a string or container, whose length is
    /// no field.
    pub(super) fn has_count(&self, target: &HirExpr) -> bool {
        matches!(
            self.referent_type(target),
            Some(HirType::String | HirType::Array(..) | HirType::Tuple(_) | HirType::Set(_))
        )
    }

    pub(super) fn is_instance(&self, expr: &HirExpr) -> bool {
        match expr {
            HirExpr::This => true,
            _ => matches!(
                self.infer_expr_type(expr),
                Some(HirType::Instance(name) | HirType::Class(name))
                    if self.scope.class_fields.contains_key(&name)
                        && !self.pod_layouts.contains_key(&name)
            ),
        }
    }

    /// Ownership of a value that comes from one of several arms. If they do not
    /// agree, [`Self::lower_arm`] makes an owner for the borrowed ones.
    pub(super) fn either_ownership(&self, arms: &[&HirExpr]) -> Ownership {
        self.common_ownership(arms.iter().map(|arm| self.ownership(arm)))
    }

    /// Ownership of an arm of an expression, in which numbers become handles if
    /// it `is_mixed`.
    fn arm_ownership(&self, is_mixed: bool, arm: &HirExpr) -> Ownership {
        if is_mixed && (self.needs_handle(arm) || self.may_be_ambiguous(arm)) {
            Ownership::Owned
        } else {
            self.ownership(arm)
        }
    }

    fn common_ownership(&self, owners: impl Iterator<Item = Ownership>) -> Ownership {
        let owners: Vec<_> = owners.collect();
        if owners.iter().all(|o| *o == Ownership::Borrowed) {
            Ownership::Borrowed
        } else if owners.contains(&Ownership::Unknown) {
            Ownership::Unknown
        } else {
            Ownership::Owned
        }
    }

    /// Give the value of one arm the ownership that the whole expression has.
    pub(super) fn own_arm(&mut self, whole: Ownership, arm: &HirExpr, value: VirtualRegister) {
        if self.counts_owners()
            && whole != Ownership::Borrowed
            && self.ownership(arm) == Ownership::Borrowed
        {
            self.emit_retain(arm, value);
        }
    }

    fn emit_retain(&mut self, expr: &HirExpr, value: VirtualRegister) {
        if let Some((_, retain)) = self.mixed_ownership_of(expr) {
            self.emit_call_with_args(retain, &[value]);
            return;
        }
        let ty = self.infer_expr_type(expr);
        if self.func.vreg_class(value) != RegisterClass::Float && self.may_be_handle(ty.as_ref()) {
            if matches!(ty, None | Some(HirType::Any)) {
                self.emit_retain_if_owner(value);
            } else {
                self.emit_call_with_args("aot_retain_handle", &[value]);
            }
        }
    }

    /// Make the holder that `value` is stored in an owner of it.
    pub(super) fn own_stored(&mut self, expr: &HirExpr, value: VirtualRegister) {
        if self.counts_owners() && self.ownership(expr) == Ownership::Borrowed {
            self.emit_retain(expr, value);
        }
    }

    /// Lower a value that a variable will hold. Text becomes a handle here, so
    /// that later uses do not each make one from the literal.
    pub(super) fn lower_stored(&mut self, expr: &HirExpr) -> VirtualRegister {
        if self.counts_owners() && matches!(self.infer_expr_type(expr), Some(HirType::String)) {
            self.lower_to_handle(expr)
        } else {
            self.lower_expression(expr)
        }
    }

    /// Whether `expr` makes a handle to a value that has no static type.
    pub(in crate::backends::native) fn is_untyped_value(&self, expr: &HirExpr) -> bool {
        self.counts_owners()
            && matches!(self.infer_expr_type(expr), None | Some(HirType::Any))
            && !self.is_guaranteed_raw_scalar(expr)
            && !self.is_bigint_expr(expr)
    }

    /// [`Self::is_untyped_value`] for the Adesh JIT.
    pub(in crate::backends::native) fn is_untyped_in_jit(&self, expr: &HirExpr) -> bool {
        self.uses_jit_values()
            && matches!(self.infer_expr_type(expr), None | Some(HirType::Any))
            && !self.is_guaranteed_raw_scalar(expr)
            && !self.is_bigint_expr(expr)
    }

    /// Bring a value without a static type to the word that `declared` has.
    /// A parameter without annotation takes integers as words, and the rest as
    /// handles. This does not release the handle.
    pub(super) fn untyped_to_word(
        &mut self,
        expr: &HirExpr,
        value: VirtualRegister,
        declared: Option<&HirType>,
    ) -> VirtualRegister {
        let word_kind = match declared {
            Some(ty) => match word_kind(ty) {
                Some(word_kind) => word_kind,
                None => return value,
            },
            None => kind::BORROWED,
        };
        if !self.is_untyped_value(expr) {
            return value;
        }
        self.unless_integer(value, |this| {
            let word_kind = this.emit_imm_vreg(word_kind as i64);
            this.call_for_word("aot_word_of_kind", &[value, word_kind])
        })
    }

    /// Convert a value without a static type for a place declared as a number,
    /// with an error if it holds anything else. `None` if the types are known
    /// or `declared` is no number. The result needs no owner; `gives_up` tells
    /// whether nothing else releases the handle that `expr` made.
    pub(super) fn declared_word(
        &mut self,
        expr: &HirExpr,
        value: VirtualRegister,
        declared: Option<&HirType>,
        gives_up: bool,
    ) -> Option<VirtualRegister> {
        let number = declared.and_then(number_kind)?;
        // The type checker does not know the types of the standard library, so
        // a float may arrive here. It has to be whole to become an integer.
        if self.func.vreg_class(value) == RegisterClass::Float
            && !matches!(number, kind::F64 | kind::F32)
        {
            let single = self.func.vreg_width(value, 8) == 4;
            self.emit_box_float_call("aot_make_f64", value, single);
            let boxed = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(boxed)),
                src: MachineOperand::Register(MachineRegister::Physical(self.return_reg())),
            });
            let owned = self.emit_imm_vreg(1);
            let number = self.emit_imm_vreg(number as i64);
            let word = self.call_for_word("aot_declared_word", &[boxed, number, owned]);
            self.emit_index_error_check_of(word);
            return Some(word);
        }
        // A BigInt is a handle on every engine, and never fits as it is.
        let is_bigint = self.is_bigint_expr(expr);
        if self.func.vreg_class(value) == RegisterClass::Float
            || !(is_bigint || self.is_untyped_value(expr) || self.is_untyped_in_jit(expr))
        {
            return None;
        }
        let owned = if is_bigint {
            self.counts_owners() && !matches!(expr, HirExpr::LoadVar(_))
        } else {
            gives_up && self.is_temporary(expr, value)
        };
        let convert = |this: &mut Self| {
            let owned = this.emit_imm_vreg(owned as i64);
            let number_word = this.emit_imm_vreg(number as i64);
            let word = this.call_for_word("aot_declared_word", &[value, number_word, owned]);
            this.emit_index_error_check_of(word);
            word
        };
        let word = if self.counts_owners() && matches!(number, kind::INT | kind::I64) {
            self.unless_integer(value, convert)
        } else {
            convert(self)
        };
        Some(match number {
            kind::F64 => self.bitcast_gpr_bits_to_fp(word),
            kind::F32 => {
                let single = self.bitcast_gpr_bits_to_fp(word);
                self.func.set_vreg_width(single, 4);
                single
            }
            _ => word,
        })
    }

    /// The kind of number that the shared variable `name` always holds.
    pub(super) fn shared_number(&self, name: &str) -> Option<u64> {
        if !(self.counts_owners() || self.uses_jit_values()) {
            return None;
        }
        self.var_type(name).as_ref().and_then(number_kind)
    }

    /// The value of the variable `name`, which closures share.
    pub(super) fn load_shared(&mut self, name: &str) -> VirtualRegister {
        let cell = self.emit_load_boxed_cell(name);
        if self.is_arc_cell(name) {
            return self.call_for_word("aot_arc_cell_load", &[cell]);
        }
        let zero = self.emit_index_zero_handle();
        if (self.counts_owners() || self.uses_jit_values())
            && matches!(self.var_type(name), Some(HirType::String))
        {
            // Not only text: a closure may have stored any value.
            return self.call_for_word("aot_get_index", &[cell, zero]);
        }
        let Some(number) = self.shared_number(name) else {
            return self.emit_unbox_cell_payload(cell);
        };
        let element = self.call_for_word("aot_get_index", &[cell, zero]);
        let owned = self.emit_imm_vreg(i64::from(self.counts_owners()));
        let kind_word = self.emit_imm_vreg(number as i64);
        let word = self.call_for_word("aot_declared_word", &[element, kind_word, owned]);
        self.emit_index_error_check_of(word);
        match number {
            kind::F64 => self.bitcast_gpr_bits_to_fp(word),
            kind::F32 => {
                let single = self.bitcast_gpr_bits_to_fp(word);
                self.func.set_vreg_width(single, 4);
                single
            }
            _ => word,
        }
    }

    /// Put the parameters that closures share in cells.
    pub(super) fn share_parameters(&mut self) {
        if !(self.counts_owners() || self.uses_jit_values()) || self.coro_frame_slot.is_some() {
            return;
        }
        let mut names: Vec<_> = self
            .param_names
            .intersection(&self.boxed_vars)
            .cloned()
            .collect();
        names.sort();
        for name in names {
            let Some((slot, ty)) = self.local_vars.get(&name).cloned() else {
                continue;
            };
            let parameter = HirExpr::LoadVar(name.clone());
            // Until the cell exists, the parameter is an ordinary variable.
            self.boxed_vars.remove(&name);
            let value = self.lower_to_handle(&parameter);
            let cell = self.emit_make_cell(value);
            self.release_copied(&parameter, value);
            self.boxed_vars.insert(name.clone());
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(slot),
                src: MachineOperand::Register(MachineRegister::Virtual(cell)),
            });
            if self.counts_owners() {
                self.owned_slots.insert(slot);
            }
            self.param_names.remove(&name);
            self.declare_local(&name, slot, ty);
        }
    }

    /// Assign the handle of `value`, or its word if it has no static type, to a
    /// variable that closures share.
    pub(super) fn store_shared(
        &mut self,
        name: &str,
        cell: VirtualRegister,
        value: &HirExpr,
        payload: VirtualRegister,
    ) {
        self.check_shared_store(name, value, payload);
        if self.is_untyped_value(value) {
            self.emit_call_with_args("aot_cell_store", &[cell, payload]);
        } else {
            self.emit_store_cell_payload(cell, payload);
        }
    }

    /// Raise an error if `payload`, the handle of `value`, is no number although
    /// the shared variable `name` holds one. The variable is read as a number.
    fn check_shared_store(&mut self, name: &str, value: &HirExpr, payload: VirtualRegister) {
        let Some(number) = self.shared_number(name) else {
            return;
        };
        if !(self.is_untyped_value(value) || self.is_untyped_in_jit(value)) {
            return;
        }
        let borrowed = self.emit_imm_vreg(0);
        let number = self.emit_imm_vreg(number as i64);
        let word = self.call_for_word("aot_declared_word", &[payload, number, borrowed]);
        self.emit_index_error_check_of(word);
    }

    /// Lower a BigInt for a field or element with a declared number type, whose
    /// kind is returned too.
    fn declared_bigint(
        &mut self,
        expr: &HirExpr,
        declared: Option<&HirType>,
    ) -> Option<(VirtualRegister, u64)> {
        let declared = declared?;
        let number = number_kind(declared)?;
        if !self.is_bigint_expr(expr) {
            return None;
        }
        let value = self.lower_expression(expr);
        let word = self.declared_word(expr, value, Some(declared), true)?;
        Some((word, number))
    }

    /// Lower an integer for a field or element that is declared as a float,
    /// whose kind is returned too. `None` for anything else.
    fn lower_integer_as_float(
        &mut self,
        expr: &HirExpr,
        declared: Option<&HirType>,
    ) -> Option<(VirtualRegister, u64)> {
        let number = declared.and_then(number_kind)?;
        if !matches!(number, kind::F64 | kind::F32)
            || self.is_bigint_expr(expr)
            || !self.is_int_word(expr)
        {
            return None;
        }
        let value = self.lower_expression(expr);
        Some((self.coerce_to_f64(value), kind::F64))
    }

    /// [`Self::lower_to_handle`] for a field with this declared type.
    pub(super) fn lower_field_handle(
        &mut self,
        expr: &HirExpr,
        declared: Option<&HirType>,
    ) -> VirtualRegister {
        let number = match self.declared_bigint(expr, declared) {
            Some(number) => Some(number),
            None => self.lower_integer_as_float(expr, declared),
        };
        let Some((word, number)) = number else {
            return self.lower_to_handle(expr);
        };
        let word = self.float_bits(word);
        match number {
            kind::F64 | kind::F32 => {
                let number = self.bitcast_gpr_bits_to_fp(word);
                self.emit_box_float_call("aot_make_f64", number, false);
                let boxed = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(boxed)),
                    src: MachineOperand::Register(MachineRegister::Physical(self.return_reg())),
                });
                boxed
            }
            kind::U64 => self.call_for_word("aot_make_u64", &[word]),
            _ => self.call_for_word("aot_make_i64", &[word]),
        }
    }

    /// Check the numbers in a new struct whose static types do not show that
    /// they fit the declared fields.
    pub(super) fn declare_fields(
        &mut self,
        name: &str,
        values: &[(String, HirExpr)],
        object: VirtualRegister,
    ) {
        if !self.counts_owners() {
            return;
        }
        let Some(declared) = self.scope.struct_fields.get(name).cloned() else {
            return;
        };
        for (field, value) in values {
            let Some(ty) = declared.get(field) else {
                continue;
            };
            let Some(number) = number_kind(ty) else {
                continue;
            };
            let is_float = matches!(number, kind::F64 | kind::F32);
            let fits = !self.is_untyped_value(value)
                && match self.infer_expr_type(value) {
                    Some(HirType::F64 | HirType::Float) => number == kind::F64,
                    Some(HirType::F32) => number == kind::F32,
                    _ => !is_float && !self.int_store_needs_check(value, ty),
                };
            if fits {
                continue;
            }
            let field_name = self.literal_address(field);
            let number = self.emit_imm_vreg(number as i64);
            let result = self.call_for_word("aot_declare_field", &[object, field_name, number]);
            self.emit_index_error_check_of(result);
        }
    }

    /// Lower a struct literal with few fields to an object whose fields have
    /// fixed positions, without a string for each name.
    pub(super) fn try_lower_struct(
        &mut self,
        name: &str,
        clean_name: &str,
        fields: &[(String, HirExpr)],
    ) -> Option<VirtualRegister> {
        if !self.counts_owners()
            || self.coro_frame_slot.is_some()
            || fields.len() > adesh_runtime::instance_slots::MAX_FIELDS
            || fields.iter().any(|(field, _)| field == "...")
        {
            return None;
        }
        let declared = self.scope.struct_fields.get(name).cloned();
        let clean_name = self.literal_address(clean_name);
        let (object, slot) = self.new_in_slot("aot_new_struct", clean_name, fields.len());
        // An exception in the value of a field releases the struct.
        let mut guards = Vec::new();
        self.push_guard(object, &mut guards);
        let mut unchecked = Vec::new();
        let mut run = Vec::new();
        let is_run = self.can_reach_slots() && fields.iter().all(|(_, value)| self.is_ready(value));
        // Nothing but the helpers of the runtime is called for these values.
        self.fresh_slot = is_run.then_some((object, slot));
        for (field, value) in fields {
            let ty = declared.as_ref().and_then(|declared| declared.get(field));
            let (word, word_kind) = self.lower_operand(value, ty);
            if ty.and_then(number_kind) != Some(word_kind) {
                unchecked.push((field.clone(), value.clone()));
            }
            if is_run {
                run.push((field.clone(), word, word_kind));
            } else {
                self.store_field_word(object, field, word, word_kind);
            }
        }
        self.store_run(object, 0, &run);
        self.fresh_slot = None;
        // A heap struct starts with `__struct`. The fields were stored after
        // it, so move the tag to the end, where the interpreter puts it.
        self.emit_call_with_args("aot_finish_struct", &[object]);
        // The caller becomes the owner.
        self.forget_guards(guards);
        self.declare_fields(name, &unchecked, object);
        Some(object)
    }

    /// Release a value made by `expr` that nothing holds.
    pub(super) fn release_temporary(&mut self, expr: &HirExpr, value: VirtualRegister) {
        if self.is_temporary(expr, value) {
            if matches!(expr, HirExpr::MemberAccess(..)) {
                self.release_field_value(value);
            } else if matches!(self.infer_expr_type(expr), None | Some(HirType::Any)) {
                self.emit_release_if_owner(value);
            } else {
                self.emit_call_with_args("aot_release_handle", &[value]);
            }
        }
    }

    pub(in crate::backends::native) fn is_temporary(
        &self,
        expr: &HirExpr,
        value: VirtualRegister,
    ) -> bool {
        self.counts_owners()
            // A coroutine can stop between making and using the value.
            && self.coro_frame_slot.is_none()
            && self.func.vreg_class(value) != RegisterClass::Float
            && !matches!(expr, HirExpr::Literal(lit)
                if !matches!(lit, HirLiteral::String(_) | HirLiteral::BigInt(_)))
            && (self.is_bigint_expr(expr)
                || self.may_be_handle(self.infer_expr_type(expr).as_ref()))
            && self.ownership(expr) == Ownership::Owned
    }

    /// Hold a value made by `expr` until [`Self::end_guards`], also while an
    /// exception leaves this function.
    pub(super) fn guard_temporary(
        &mut self,
        expr: &HirExpr,
        value: VirtualRegister,
        guards: &mut Vec<Guard>,
    ) {
        if self.is_temporary(expr, value) {
            self.push_guard(value, guards);
            // Small options and integers need no release, most other temporaries do.
            let may_be_word = matches!(
                self.infer_expr_type(expr),
                Some(HirType::Class(name))
                    if name.starts_with("Option<") || name.starts_with("Result<")
            ) || matches!(self.infer_expr_type(expr), None | Some(HirType::Any));
            if may_be_word && let Some(guard) = guards.last() {
                let name = guard.name.clone();
                let slot = self.local_vars[&name].0;
                self.declare_local(&name, slot, Some(HirType::Any));
            }
            if let Some(guard) = guards.last_mut() {
                guard.is_shared = matches!(expr, HirExpr::MemberAccess(..));
            }
        }
    }

    pub(super) fn push_guard(&mut self, value: VirtualRegister, guards: &mut Vec<Guard>) {
        let off = -(self.alloc_stack_slot(8) + 8);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(off),
            src: MachineOperand::Register(MachineRegister::Virtual(value)),
        });
        let name = format!("__temporary{off}");
        self.declare_local(&name, off, Some(HirType::Object));
        guards.push(Guard {
            name,
            is_shared: false,
            is_integer: false,
        });
    }

    /// Hold what [`Self::box_ambiguous`] gave like a temporary.
    pub(super) fn guard_ambiguous(&mut self, word: VirtualRegister, guards: &mut Vec<Guard>) {
        self.push_guard(word, guards);
        if let Some(guard) = guards.last_mut() {
            guard.is_integer = true;
        }
    }

    /// Hold a handle that was made from the number `expr` like a temporary.
    pub(super) fn guard_boxed(
        &mut self,
        expr: &HirExpr,
        handle: VirtualRegister,
        guards: &mut Vec<Guard>,
    ) {
        if self.is_boxed_scalar(expr) {
            self.push_guard(handle, guards);
        }
    }

    /// Lower an operand that the runtime copies into a container or reads
    /// during the call. A container that takes an instance becomes an owner.
    pub(super) fn lower_copied(&mut self, expr: &HirExpr, held: &mut Held) -> VirtualRegister {
        let handle = self.lower_to_handle(expr);
        self.hold_copied(expr, handle, held);
        handle
    }

    pub(super) fn hold_copied(&mut self, expr: &HirExpr, handle: VirtualRegister, held: &mut Held) {
        if self.is_boxed_scalar(expr) {
            held.boxed.push(handle);
        } else {
            self.guard_temporary(expr, handle, &mut held.guards);
        }
    }

    pub(super) fn end_held(&mut self, held: Held) {
        for handle in held.boxed {
            self.emit_call_with_args("aot_release_handle", &[handle]);
        }
        self.end_guards(held.guards);
    }

    /// [`Self::hold_copied`] and [`Self::end_held`] after the copy.
    pub(super) fn release_copied(&mut self, expr: &HirExpr, handle: VirtualRegister) {
        if self.is_boxed_scalar(expr) {
            self.emit_call_with_args("aot_release_handle", &[handle]);
        } else {
            self.release_temporary(expr, handle);
        }
    }

    /// Whether the handle of `expr` was made for the call from a number. A
    /// constant that fits in the handle word needs no release.
    fn is_boxed_scalar(&self, expr: &HirExpr) -> bool {
        if !self.counts_owners() || self.coro_frame_slot.is_some() || self.is_bigint_expr(expr) {
            return false;
        }
        match self.infer_expr_type(expr) {
            Some(HirType::Int | HirType::I64 | HirType::U64) => !matches!(
                expr,
                HirExpr::Literal(HirLiteral::Int(n) | HirLiteral::I64(n)) if n.abs() < 1 << 39
            ),
            Some(HirType::Float | HirType::F64) => true,
            _ => false,
        }
    }

    /// The handle word of a literal that fits in it.
    pub(super) fn short_text_word(&mut self, expr: &HirExpr) -> Option<VirtualRegister> {
        let HirExpr::Literal(HirLiteral::String(text)) = expr else {
            return None;
        };
        if !self.counts_owners() {
            return None;
        }
        let word = adesh_runtime::immediate::encode_str(text)?;
        Some(self.emit_imm_vreg(word as i64))
    }

    pub(super) fn string_boxing_fn(&self, expr: &HirExpr) -> &'static str {
        if self.counts_owners() && matches!(expr, HirExpr::Literal(HirLiteral::String(_))) {
            "aot_make_string_literal"
        } else {
            "aot_make_string"
        }
    }

    /// Make the caller an owner of a returned value. A local that is returned
    /// gives its own share.
    pub(super) fn own_returned(&mut self, expr: &HirExpr, value: VirtualRegister) {
        // The caller gets the block, which would end with a scope of this one.
        if self.is_byte_pointer(expr) && self.is_raw_pointer_expr(expr) {
            self.emit_call_with_args("adesh_rt_keep_tracked", &[value]);
        }
        let is_transferred = match expr {
            HirExpr::LoadVar(name) => {
                self.local_vars.contains_key(name)
                    && !self.param_names.contains(name)
                    // A deferred assignment could replace what the local holds.
                    && self.defer_stack.is_empty()
            }
            _ => false,
        };
        if !is_transferred {
            self.own_stored(expr, value);
        }
    }

    /// Whether the closure that captures `name` now owns `value`.
    pub(super) fn own_captured(&mut self, name: &str, value: VirtualRegister) -> bool {
        let ty = self.var_type(name);
        let may_own = self.counts_owners()
            && (self.boxed_vars.contains(name) || self.may_be_handle(ty.as_ref()));
        if may_own {
            self.emit_call_with_args("aot_retain_handle", &[value]);
        }
        may_own
    }

    /// Release what the scopes of a loop body hold, before `break` or
    /// `continue` leaves them.
    pub(super) fn release_scopes_down_to(&mut self, mark: usize) {
        if !self.counts_owners() || self.coro_frame_slot.is_some() {
            return;
        }
        for local in self.snapshot_owned_locals(mark) {
            let value = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(value)),
                src: MachineOperand::StackSlot(local.slot),
            });
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(local.slot),
                src: MachineOperand::Immediate(0),
            });
            self.emit_call_with_args(local.release_sym, &[value]);
        }
    }

    /// Keep `value` in a hidden variable that owns it.
    pub(super) fn declare_hidden_owner(&mut self, value: VirtualRegister) -> String {
        let off = -(self.alloc_stack_slot(8) + 8);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(off),
            src: MachineOperand::Register(MachineRegister::Virtual(value)),
        });
        let name = format!("__owner{off}");
        self.declare_local(&name, off, Some(HirType::Any));
        name
    }

    pub(super) fn end_hidden_owner(&mut self, name: String) {
        self.end_guards(vec![Guard {
            name,
            is_shared: false,
            is_integer: false,
        }]);
    }

    /// Whether `value` is there already, a variable of this function or a
    /// number, and mostly fits in a slot as it is.
    fn is_ready(&self, value: &HirExpr) -> bool {
        match value {
            HirExpr::LoadVar(name) => {
                self.local_vars.contains_key(name)
                    && match self.infer_expr_type(value) {
                        None | Some(HirType::Any | HirType::Null) => true,
                        Some(HirType::Class(class) | HirType::Instance(class)) => {
                            self.scope.class_fields.contains_key(&class)
                        }
                        Some(ty) => matches!(number_kind(&ty), Some(kind::INT | kind::F64)),
                    }
            }
            HirExpr::Literal(literal) => matches!(
                literal,
                HirLiteral::Int(_) | HirLiteral::Float(_) | HirLiteral::Null
            ),
            _ => false,
        }
    }

    /// Whether `value`, which reads a field of `object`, finds it in an instance
    /// that a variable of this function has, and may be null.
    pub(super) fn is_plain_field(&self, object: &HirExpr, value: &HirExpr) -> bool {
        let is_local = match object {
            HirExpr::This => self.local_vars.contains_key("this"),
            HirExpr::LoadVar(name) => self.local_vars.contains_key(name),
            _ => false,
        };
        is_local
            && self.can_reach_slots()
            && matches!(self.infer_expr_type(object), Some(HirType::Instance(name) | HirType::Class(name))
            if self.scope.class_fields.get(&name).is_some_and(|fields| {
                matches!(value, HirExpr::MemberAccess(_, field)
                    if fields.iter().any(|(name, _)| name == field))
            }))
            && matches!(
                self.infer_expr_type(value),
                None | Some(HirType::Any | HirType::Class(_) | HirType::Instance(_))
            )
    }

    /// Write new fields whose words are ready, together where that is possible.
    /// `start` is how many the object probably has before.
    fn store_run(
        &mut self,
        object: VirtualRegister,
        mut start: usize,
        fields: &[(String, VirtualRegister, u64)],
    ) {
        let together =
            |a: &(_, _, u64), b: &(_, _, u64)| Self::fits_in_run(a.2) && Self::fits_in_run(b.2);
        for part in fields.chunk_by(together) {
            let end = start + part.len();
            if part.len() > 1 && end <= adesh_runtime::instance_slots::MAX_FIELDS {
                self.store_fields(object, start, part);
            } else {
                for (name, word, word_kind) in part {
                    self.store_field_word(object, name, *word, *word_kind);
                }
            }
            start = end;
        }
    }

    /// Lower the first statements of a constructor if they are all like
    /// `this.field = parameter`. Gives how many there are.
    ///
    /// `written` is how many fields the statements before them wrote, and is
    /// brought up to date also for a statement that is left to the caller.
    pub(super) fn lower_field_run(&mut self, statements: &[HirStmt], written: &mut usize) -> usize {
        let is_constructor = self.func.name.ends_with("___ctor__");
        if !is_constructor || !self.can_reach_slots() || !self.try_stack.is_empty() {
            return 0;
        }
        let Some(HirType::Instance(class)) = self.var_type("this") else {
            return 0;
        };
        let Some(known) = self.scope.class_fields.get(&class).cloned() else {
            return 0;
        };
        // A field with a default value has one before the constructor runs.
        let is_new = |field: &str| {
            let found = known.iter().find(|(name, _)| name == field);
            found.is_some_and(|(_, default)| default.is_none())
        };
        let mut fields: Vec<(&str, &HirExpr, Option<HirType>)> = Vec::new();
        for statement in statements {
            let Some((object, field, value)) = field_store(statement) else {
                break;
            };
            if !is_this(object)
                || !is_new(field)
                || fields.iter().any(|(known, ..)| *known == field)
            {
                break;
            }
            let place = HirExpr::MemberAccess(Box::new(object.clone()), field.to_string());
            let declared = self.infer_expr_type(&place);
            let is_same_type = match &declared {
                None | Some(HirType::Any) => true,
                Some(declared) => self.infer_expr_type(value).as_ref() == Some(declared),
            };
            if !self.is_ready(value)
                || !is_same_type
                || self.is_bigint_expr(value)
                || self.narrow_field_table(field, value).is_some()
            {
                *written += usize::from(fields.is_empty());
                break;
            }
            fields.push((field, value, declared));
        }
        if fields.len() < 2 {
            *written += fields.len();
            return 0;
        }
        let defaults = known.iter().filter(|(_, default)| default.is_some());
        let parent = self.scope.class_parents.get(&class);
        let parent = parent.and_then(|parent| self.scope.class_fields.get(parent));
        let inherited = parent.map_or(0, |fields| {
            fields
                .iter()
                .filter(|(_, default)| default.is_none())
                .count()
        });
        let start = defaults.count() + inherited + *written;
        let object = self.lower_expression(&HirExpr::This);
        let mut words = Vec::new();
        for (field, value, declared) in &fields {
            let (word, word_kind) = self.lower_operand(value, declared.as_ref());
            words.push(((*field).to_string(), word, word_kind));
        }
        self.store_run(object, start, &words);
        *written += words.len();
        words.len()
    }

    /// `new class(args)` for a constructor that only stores its arguments: this
    /// stores them right away, and what they made moves into the instance.
    pub(super) fn lower_storing_new(
        &mut self,
        class: &str,
        args: &[HirExpr],
    ) -> Option<VirtualRegister> {
        let scope = self.scope.clone();
        let stored = scope.storing_constructors.get(class)?.as_ref()?;
        let fields = scope.class_fields.get(class)?;
        if !self.can_reach_slots()
            || self.coro_frame_slot.is_some()
            || args.len() != stored.len()
            || scope.class_parents.contains_key(class)
        {
            return None;
        }
        let (defaults, new): (Vec<_>, Vec<_>) = fields.iter().partition(|(_, d)| d.is_some());
        let is_literal = |default: &HirExpr| matches!(default, HirExpr::Literal(_));
        if !defaults.iter().all(|(field, d)| {
            d.as_ref()
                .is_some_and(|d| is_literal(d) && self.fits_narrow(class, field, d))
        }) {
            return None;
        }
        let declared = scope.struct_fields.get(class);
        let declared = |field: &str| {
            let ty = declared.and_then(|fields| fields.get(field));
            ty.filter(|ty| !matches!(ty, HirType::Any | HirType::Unknown))
        };
        for argument in stored {
            let value = &args[argument.argument];
            let ty = self.infer_expr_type(value);
            let is_plain = match &ty {
                None | Some(HirType::Any) => true,
                Some(HirType::Class(name)) => !name.contains('<'),
                Some(
                    HirType::I64
                    | HirType::Int
                    | HirType::F64
                    | HirType::Float
                    | HirType::Bool
                    | HirType::String
                    | HirType::Null
                    | HirType::Instance(_),
                ) => true,
                _ => false,
            };
            let param = argument.ty.as_ref();
            let param = param.filter(|ty| !matches!(ty, HirType::Any | HirType::Unknown));
            // Then nothing converts it on the way.
            let fits = |wanted: Option<&HirType>| wanted.is_none() || wanted == ty.as_ref();
            if !is_plain
                || matches!(value, HirExpr::Spread(_) | HirExpr::Lambda(..))
                || self.is_bigint_expr(value)
                || !fits(param)
                || !fits(declared(&argument.field))
                || !new.iter().any(|(field, _)| *field == argument.field)
                || !self.fits_narrow(class, &argument.field, value)
            {
                return None;
            }
        }

        let mut guards = Vec::new();
        let mut words = Vec::with_capacity(args.len());
        for (i, argument) in args.iter().enumerate() {
            let class = match self.infer_expr_type(argument) {
                Some(HirType::Class(class) | HirType::Instance(class)) => class,
                _ => String::new(),
            };
            let (word, word_kind) = if scope.class_fields.contains_key(&class) {
                // It is a handle already.
                let word = self.lower_expression(argument);
                let is_owned = self.is_temporary(argument, word);
                (
                    word,
                    if is_owned {
                        kind::OWNED
                    } else {
                        kind::BORROWED
                    },
                )
            } else {
                self.lower_operand(argument, None)
            };
            let is_held = word_kind == kind::OWNED && args[i + 1..].iter().any(may_throw);
            if is_held {
                self.push_guard(word, &mut guards);
            }
            words.push((word, word_kind));
        }
        let name = self.literal_address(class);
        let (object, slot) = self.new_in_slot("aot_new_instance", name, fields.len());
        // From here on the instance owns them.
        for guard in guards {
            if let Some((slot, _)) = self.undeclare_local(&guard.name) {
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(slot),
                    src: MachineOperand::Immediate(0),
                });
            }
        }
        self.fresh_slot = Some((object, slot));
        let mut run = Vec::with_capacity(fields.len());
        for (field, default) in &defaults {
            if let Some(default) = default {
                let (word, word_kind) = self.lower_operand(default, declared(field));
                run.push((field.clone(), word, word_kind));
            }
        }
        for argument in stored {
            let (word, word_kind) = words[argument.argument];
            run.push((argument.field.clone(), word, word_kind));
        }
        self.store_run(object, 0, &run);
        self.finish_instance(object, "aot_finish_class_object");
        self.fresh_slot = None;
        Some(object)
    }

    /// The table for [`adesh_runtime::words::aot_store_narrow_field`] if
    /// storing `value` in `field` of an object may need a range check.
    pub(super) fn narrow_field_table(&self, field: &str, value: &HirExpr) -> Option<String> {
        if !(self.counts_owners() || self.uses_jit_values()) {
            return None;
        }
        let owners = self.scope.narrow_fields.owners(field)?;
        if owners
            .keys()
            .all(|class| self.fits_narrow(class, field, value))
        {
            return None;
        }
        let owners = owners
            .iter()
            .map(|(class, number)| (class.as_str(), *number));
        Some(adesh_runtime::words::narrow_field_table(field, owners))
    }

    /// Whether `value` certainly needs no range check in `field` of `class`.
    fn fits_narrow(&self, class: &str, field: &str, value: &HirExpr) -> bool {
        let Some(number) = self.scope.narrow_fields.kind_in(class, field) else {
            return true;
        };
        if matches!(number, kind::I128 | kind::U128) {
            return false;
        }
        let ty = match number {
            kind::I64 => HirType::I64,
            kind::U64 => HirType::U64,
            kind::I8 => HirType::I8,
            kind::I16 => HirType::I16,
            kind::I32 => HirType::I32,
            kind::U8 => HirType::U8,
            kind::U16 => HirType::U16,
            _ => HirType::U32,
        };
        if self.is_bigint_expr(value) || !self.checks_overflow() {
            return false;
        }
        if self.is_int_word(value) {
            return !self.int_store_needs_check(value, &ty);
        }
        // A nonnumeric expression must still be rejected if the receiver
        // turns out to declare this field as a narrow integer.
        false
    }

    /// [`Self::narrow_field_table`] for the default value of `field` of a new
    /// instance of `class`.
    pub(super) fn narrow_default_table(
        &self,
        class: &str,
        field: &str,
        value: &HirExpr,
    ) -> Option<String> {
        if !(self.counts_owners() || self.uses_jit_values())
            || self.fits_narrow(class, field, value)
        {
            return None;
        }
        let number = self.scope.narrow_fields.kind_in(class, field)?;
        Some(adesh_runtime::words::narrow_field_table(
            field,
            [(class, number)],
        ))
    }

    /// Store `value` in a field that may hold a narrow integer, with a check of
    /// its range. `table` comes from [`Self::narrow_field_table`]. The caller
    /// still owns the object afterwards.
    pub(super) fn lower_narrow_field_store(
        &mut self,
        (receiver, object): (&HirExpr, VirtualRegister),
        table: &str,
        value: &HirExpr,
        declared: Option<&HirType>,
    ) -> VirtualRegister {
        let mut guards = Vec::new();
        self.guard_temporary(receiver, object, &mut guards);
        let stored = self.store_narrow_field(object, table, value, declared);
        self.forget_guards(guards);
        stored
    }

    /// [`Self::lower_narrow_field_store`] for an object that is held already.
    pub(super) fn store_narrow_field(
        &mut self,
        object: VirtualRegister,
        table: &str,
        value: &HirExpr,
        declared: Option<&HirType>,
    ) -> VirtualRegister {
        let (word, word_kind) = if self.counts_owners() {
            self.lower_operand(value, declared)
        } else if !self.is_bigint_expr(value) && self.is_int_word(value) && !is_float_type(declared)
        {
            let ty = self.infer_expr_type(value);
            let word_kind = ty.as_ref().and_then(word_kind).unwrap_or(kind::INT);
            let word = self.lower_expression(value);
            if self.func.vreg_class(word) == RegisterClass::Float {
                (self.float_bits(word), kind::F64)
            } else {
                (word, word_kind)
            }
        } else {
            (self.lower_field_handle(value, declared), kind::BORROWED)
        };
        let table = self.literal_address(table);
        let word_kind = self.emit_imm_vreg(word_kind as i64);
        let result =
            self.call_for_word("aot_store_narrow_field", &[object, table, word, word_kind]);
        self.emit_index_error_check_of(result);
        result
    }

    /// `object.field = value` for an instance or object handle.
    pub(super) fn try_lower_field_store(
        &mut self,
        object: VirtualRegister,
        field: &str,
        value: &HirExpr,
        declared: Option<&HirType>,
    ) -> bool {
        if !self.counts_owners() {
            return false;
        }
        let (word, word_kind) = self.lower_operand(value, declared);
        self.store_field_word(object, field, word, word_kind);
        true
    }

    /// Read a field of an object handle.
    pub(super) fn load_field(
        &mut self,
        object: VirtualRegister,
        name: &str,
        ty: Option<&HirType>,
    ) -> VirtualRegister {
        let load_form = match ty {
            Some(HirType::Float | HirType::F64) => form::F64_BITS,
            Some(HirType::F32) => form::F32_BITS,
            None | Some(HirType::Any) => form::UNTYPED,
            Some(HirType::Bool) => form::BOOL,
            _ => form::WORD,
        };
        let word = self.load_field_word(object, name, load_form, ty);
        if matches!(load_form, form::WORD | form::UNTYPED | form::BOOL) {
            word
        } else {
            self.bitcast_gpr_bits_to_fp(word)
        }
    }

    /// Lower a function that is an argument. If the callee does not keep it, it
    /// `stays` in this scope, which then frees it.
    pub(super) fn lower_callback(&mut self, callback: &HirExpr, stays: bool) -> VirtualRegister {
        let stays =
            stays && matches!(callback, HirExpr::Lambda(..)) && self.coro_frame_slot.is_none();
        let saved = std::mem::replace(&mut self.current_let_non_escaping, stays);
        let callback = self.lower_expression(callback);
        self.current_let_non_escaping = saved;
        callback
    }

    /// Whether the function `callee` only uses its argument `index` during the
    /// call.
    pub(super) fn is_borrowed(&self, callee: &HirExpr, index: usize) -> bool {
        let HirExpr::LoadVar(name) = callee else {
            return false;
        };
        let params = self.scope.borrowed_params.get(name);
        !self.is_variable(name) && params.is_some_and(|params| params.get(index) == Some(&true))
    }

    /// The closure of a function that captures nothing. There is one for the
    /// whole program, which its first use registers.
    pub(super) fn static_closure(&mut self, function: &str) -> VirtualRegister {
        let symbol = format!("__adesh_closure_{function}");
        if !self
            .module
            .data_sections
            .iter()
            .any(|(name, _)| *name == symbol)
        {
            self.module
                .data_sections
                .push((symbol.clone(), vec![0; 16]));
        }
        let closure = self.symbol_address(&symbol);
        let code = MachineOperand::Memory {
            base: MachineRegister::Virtual(closure),
            offset: 0,
            index: None,
        };
        let known = self.func.alloc_vreg();
        self.emit(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(known)),
            src: code.clone(),
            size: 8,
        });
        let (new, done) = (
            self.fresh_label("closure_new"),
            self.fresh_label("closure_done"),
        );
        self.emit(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(known)),
            rhs: MachineOperand::Immediate(0),
        });
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::NotEqual,
            target: done.clone(),
        });
        self.emit(MachineInstruction::Branch {
            target: new.clone(),
        });
        self.current_block_id = self.func.create_block(&new);
        self.cold_blocks.insert(self.current_block_id);
        // Another thread may use the closure once it has the code.
        self.emit_call_with_args("aot_register_closure", &[closure]);
        let address = self.symbol_address(function);
        self.emit(MachineInstruction::Store {
            dst: code,
            src: MachineOperand::Register(MachineRegister::Virtual(address)),
            size: 8,
        });
        self.emit(MachineInstruction::Branch {
            target: done.clone(),
        });
        self.current_block_id = self.func.create_block(&done);
        closure
    }

    /// A runtime function that calls `callback` for the elements of `target`
    /// and does not keep it.
    pub(super) fn lower_callback_method(
        &mut self,
        symbol: &str,
        target: &HirExpr,
        callback: &HirExpr,
        extra: Option<&HirExpr>,
    ) -> VirtualRegister {
        let mut held = Held::default();
        let mut args = vec![self.lower_copied(target, &mut held)];
        let function = self.lower_callback(callback, true);
        self.guard_temporary(callback, function, &mut held.guards);
        args.push(function);
        match extra {
            Some(literal @ HirExpr::Literal(HirLiteral::Int(_))) if symbol == "aot_array_query" => {
                args.push(self.lower_expression(literal));
            }
            Some(extra) => args.push(self.lower_copied(extra, &mut held)),
            None => {}
        }
        let result = self.call_for_word(symbol, &args);
        self.end_held(held);
        self.emit_index_error_check_of(result);
        if symbol != "aot_array_reduce" {
            return result;
        }
        // The type is not known.
        let word = self.call_for_word("aot_unbox_int", &[result]);
        self.emit_call_with_args("aot_release_replaced", &[result, word]);
        word
    }

    // Only names absent from the network, URL and raw ATP method tables.
    // Ambiguous names (e.g. contains, get, join) keep full dynamic dispatch.
    fn method_entry(method: &str) -> &'static str {
        match method {
            "split" | "includes" | "startsWith" | "endsWith" | "indexOf" | "lastIndexOf"
            | "trim" | "toLowerCase" | "toUpperCase" | "substring" | "slice" => "aot_call_sequence",
            _ => "aot_call_named",
        }
    }

    /// The type of `target.pop()`, if `target` is declared to hold 64-bit
    /// numbers. The elements of other arrays may have any type.
    pub(super) fn popped_number(&self, target: &HirExpr) -> Option<HirType> {
        match self.infer_expr_type(target)? {
            HirType::Array(element, _) if matches!(*element, HirType::I64 | HirType::F64) => {
                Some(*element)
            }
            _ => None,
        }
    }

    /// The register that holds a number of the kind `number` with these bits.
    fn word_as_number(&mut self, number: u64, word: VirtualRegister) -> VirtualRegister {
        if number == kind::F64 {
            self.bitcast_gpr_bits_to_fp(word)
        } else {
            word
        }
    }

    /// `target.pop()` of an array in a variable.
    fn try_lower_pop(&mut self, target: &HirExpr) -> Option<VirtualRegister> {
        if !matches!(target, HirExpr::LoadVar(_))
            || !matches!(self.infer_expr_type(target), Some(HirType::Array(..)))
        {
            return None;
        }
        let (root, steps) = self.place(target)?;
        if !steps.is_empty() {
            return None;
        }
        let number = self.popped_number(target).as_ref().and_then(number_kind);
        let load_form = match number {
            Some(kind::F64) => form::F64_BITS,
            Some(_) => form::INT,
            None => form::UNTYPED,
        };
        let variable = number.and_then(|_| self.typed_variable(root));
        let mut guards = Vec::new();
        let root = self.lower_root(root, &[], &mut guards);
        let general = |ctx: &mut Self| {
            let load_form = ctx.emit_imm_vreg(load_form as i64);
            let word = ctx.call_for_word("aot_array_pop", &[root, load_form]);
            ctx.emit_index_error_check_of(word);
            word
        };
        let word = match variable {
            Some(variable) => self.pop_typed_element(variable, root, general),
            None => general(self),
        };
        self.end_guards(guards);
        Some(match number {
            Some(number) => self.word_as_number(number, word),
            None => word,
        })
    }

    /// A method of a string or container that the runtime implements.
    pub(super) fn try_lower_container_method(
        &mut self,
        target: &HirExpr,
        method: &str,
        args: &[HirExpr],
    ) -> Option<VirtualRegister> {
        let is_container = matches!(
            self.infer_expr_type(target),
            Some(
                HirType::String
                    | HirType::Array(..)
                    | HirType::Dict(..)
                    | HirType::Set(_)
                    | HirType::Object
                    | HirType::Tuple(_)
            )
        );
        let is_untyped = self.is_untyped_container(target, method)
            || changes_receiver(method)
                && (self.inner_place(target))
                    .is_some_and(|(_, steps)| self.is_open_inside(target, method, &steps));
        if !self.counts_owners()
            || !(is_container || is_untyped)
            || self.is_raw_pointer_expr(target)
        {
            return None;
        }
        if matches!(method, "len" | "length")
            && args.is_empty()
            && let Some(len) = self.try_lower_typed_len(target)
        {
            return Some(len);
        }
        if method == "pop"
            && args.is_empty()
            && let Some(last) = self.try_lower_pop(target)
        {
            return Some(last);
        }
        // Methods that call back must see the container in its place.
        let runs_no_code = method != "sort"
            || args.iter().all(|arg| {
                self.infer_expr_type(arg)
                    .is_some_and(|ty| !matches!(ty, HirType::Function(..) | HirType::Any))
            });
        let place = (changes_receiver(method) && runs_no_code)
            .then(|| self.inner_place(target))
            .flatten();
        let mut held = Held::default();
        let (receiver, path) = match place {
            Some((root, steps)) => {
                let root =
                    self.lower_root(root, &args.iter().collect::<Vec<_>>(), &mut held.guards);
                (root, Some(self.lower_steps(&steps)))
            }
            None => (self.lower_copied(target, &mut held), None),
        };
        let element = matches!(method, "push" | "append" | "insert" | "unshift")
            .then(|| self.array_elem_type(target))
            .flatten();
        let mut handles = Vec::with_capacity(args.len());
        for (i, arg) in args.iter().enumerate() {
            handles.push(match &element {
                Some(ty) if i + 1 == args.len() => {
                    let handle = self.lower_element(arg, ty);
                    self.hold_copied(arg, handle, &mut held);
                    handle
                }
                _ => self.lower_copied(arg, &mut held),
            });
        }
        let [words, count] = self.store_words(&handles);
        let name = self.literal_address(method);
        let is_in_place = path.is_some();
        let boxed = match path {
            Some([path, len]) => {
                self.call_for_word("aot_place_call", &[receiver, path, len, name, words, count])
            }
            None => {
                let want_result = self.emit_imm_vreg(1);
                self.call_for_word(
                    Self::method_entry(method),
                    &[receiver, name, words, count, want_result],
                )
            }
        };
        // Changes made before a failure stay visible.
        if changes_receiver(method) && !is_in_place {
            self.write_back_receiver(target, receiver);
        }
        self.end_held(held);
        self.emit_index_error_check_of(boxed);
        let call = HirExpr::MethodCall(Box::new(target.clone()), method.into(), args.to_vec());
        if method == "pop"
            && let Some(number) = self.popped_number(target).as_ref().and_then(number_kind)
        {
            let number_word = self.emit_imm_vreg(number as i64);
            let owned = self.emit_imm_vreg(1);
            let word = self.call_for_word("aot_declared_word", &[boxed, number_word, owned]);
            self.emit_index_error_check_of(word);
            return Some(self.word_as_number(number, word));
        }
        let unbox = unbox_symbol(self.infer_expr_type(&call).as_ref());
        let word = self.call_for_word(unbox, &[boxed]);
        self.emit_call_with_args("aot_release_replaced", &[boxed, word]);
        Some(word)
    }

    /// One of the operations of [`adesh_runtime::weak_instance`].
    pub(super) fn lower_weak_instance_call(
        &mut self,
        call: &HirExpr,
        target: &HirExpr,
        operation: &str,
    ) -> VirtualRegister {
        let ty = self.infer_expr_type(call);
        // A function returning an ARC weak handle transfers its weak count.
        // Boxing it as an integer loses the tag, and a second downgrade
        // would reject an observer whose last strong owner has gone.
        if operation == adesh_runtime::weak_instance::NEW_OR_ARC
            && matches!(target, HirExpr::Call(..))
            && matches!(self.infer_expr_type(target), Some(HirType::Weak(_)))
        {
            return self.lower_expression(target);
        }
        let mixed = match target {
            HirExpr::MethodCall(_, method, _) => {
                adesh_runtime::weak_instance::mixed_ownership(method)
            }
            _ => None,
        };
        if let Some((release, _)) = mixed {
            let receiver = self.lower_expression(target);
            let text = self.literal_address(operation);
            let [words, count] = self.store_words(&[]);
            let boxed = if self.counts_owners() {
                let want_result = self.emit_imm_vreg(1);
                self.call_for_word(
                    "aot_call_named",
                    &[receiver, text, words, count, want_result],
                )
            } else {
                let name = self.call_for_word("aot_make_string", &[text]);
                self.call_for_word("aot_call_method", &[receiver, name, words, count])
            };
            self.emit_call_with_args(release, &[receiver]);
            self.emit_index_error_check_of(boxed);
            if adesh_runtime::weak_instance::gives_handle(operation) {
                return boxed;
            }
            if self.counts_owners() {
                let word = self.call_for_word(unbox_symbol(ty.as_ref()), &[boxed]);
                self.emit_call_with_args("aot_release_replaced", &[boxed, word]);
                return word;
            }
            return self.call_for_word("aot_unbox", &[boxed]);
        }
        if self.counts_owners() {
            let mut held = Held::default();
            let receiver = self.lower_copied(target, &mut held);
            let [words, count] = self.store_words(&[]);
            let name = self.literal_address(operation);
            let want_result = self.emit_imm_vreg(1);
            let boxed = self.call_for_word(
                "aot_call_named",
                &[receiver, name, words, count, want_result],
            );
            self.end_held(held);
            self.emit_index_error_check_of(boxed);
            if adesh_runtime::weak_instance::gives_handle(operation) {
                return boxed;
            }
            let word = self.call_for_word(unbox_symbol(ty.as_ref()), &[boxed]);
            self.emit_call_with_args("aot_release_replaced", &[boxed, word]);
            return word;
        }
        let receiver = self.lower_to_handle(target);
        let text = self.literal_address(operation);
        let name = self.call_for_word("aot_make_string", &[text]);
        let [words, count] = self.store_words(&[]);
        let boxed = self.call_for_word("aot_call_method", &[receiver, name, words, count]);
        self.emit_index_error_check_of(boxed);
        if adesh_runtime::weak_instance::gives_handle(operation) {
            return boxed;
        }
        self.call_for_word("aot_unbox", &[boxed])
    }

    /// How to release and retain the value of `expr` if it may be an ARC
    /// reference or a handle.
    pub(super) fn mixed_ownership_of(
        &self,
        expr: &HirExpr,
    ) -> Option<(&'static str, &'static str)> {
        match expr {
            HirExpr::MethodCall(_, method, _) => {
                adesh_runtime::weak_instance::mixed_ownership(method)
            }
            HirExpr::LoadVar(name) if self.counts_owners() && !self.mixed_slots.is_empty() => {
                let (slot, _) = self.local_vars.get(name)?;
                self.mixed_slots.get(slot).copied()
            }
            _ => None,
        }
    }

    /// Call a method that no class of the program has declared for `receiver`.
    /// The caller owns the result, which is of type `ty`.
    pub(super) fn call_method_by_name(
        &mut self,
        receiver: VirtualRegister,
        method: &str,
        args: &[VirtualRegister],
        ty: Option<&HirType>,
    ) -> VirtualRegister {
        let [words, count] = self.store_words(args);
        let name = self.literal_address(method);
        let want_result = self.emit_imm_vreg(1);
        let boxed = self.call_for_word(
            Self::method_entry(method),
            &[receiver, name, words, count, want_result],
        );
        self.emit_index_error_check_of(boxed);
        let unbox = match ty {
            Some(HirType::F32) => "aot_unbox_f32_bits",
            Some(HirType::F64 | HirType::Float) => "aot_unbox_f64_bits",
            ty => unbox_symbol(ty),
        };
        let word = self.call_for_word(unbox, &[boxed]);
        self.emit_call_with_args("aot_release_replaced", &[boxed, word]);
        if matches!(ty, Some(HirType::F32 | HirType::F64 | HirType::Float)) {
            return self.bitcast_gpr_bits_to_fp(word);
        }
        word
    }

    /// [`Self::call_method_by_name`] for a container inside `target`, changed
    /// where it is. The copy that was made of the container, which `copies`
    /// hold, is released before: it would make the runtime copy the elements.
    pub(super) fn call_container_in_place(
        &mut self,
        target: &HirExpr,
        method: &str,
        args: &[VirtualRegister],
        ty: Option<&HirType>,
        copies: &[Guard],
    ) -> Option<VirtualRegister> {
        // `sort` may call back.
        if !changes_receiver(method) || method == "sort" || is_float_type(ty) {
            return None;
        }
        let (root, steps) = self.inner_place(target)?;
        for copy in copies {
            let slot = self.local_vars.get(&copy.name)?.0;
            let value = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(value)),
                src: MachineOperand::StackSlot(slot),
            });
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(slot),
                src: MachineOperand::Immediate(0),
            });
            self.release_field_value(value);
        }
        let mut held = Vec::new();
        let root = self.lower_root(root, &[], &mut held);
        let [path, len] = self.lower_steps(&steps);
        let [words, count] = self.store_words(args);
        let name = self.literal_address(method);
        let args = [root, path, len, name, words, count];
        let boxed = self.call_for_word("aot_place_call", &args);
        self.end_guards(held);
        self.emit_index_error_check_of(boxed);
        let word = self.call_for_word(unbox_symbol(ty), &[boxed]);
        self.emit_call_with_args("aot_release_replaced", &[boxed, word]);
        Some(word)
    }

    /// Whether `target.method()` goes to the class of `target` at run time.
    /// Every function that it can reach makes the caller an owner.
    fn finds_method_by_class(&self, target: &HirExpr, method: &str) -> bool {
        let is_special = matches!(
            method,
            "mock"
                | "play"
                | "forEach"
                | "strong_count"
                | "weak_count"
                | "is_alive"
                | "upgrade"
                | "join"
        );
        let is_value = match target {
            HirExpr::LoadVar(name) => self.is_variable(name) && !self.thread_handles.contains(name),
            // Not a class or function in a module.
            HirExpr::MemberAccess(..) => self.ownership(target) == Ownership::Owned,
            _ => true,
        };
        !is_special
            && is_value
            && self.counts_owners()
            && self.scope.method_owners.contains_key(method)
            && matches!(self.infer_expr_type(target), None | Some(HirType::Any))
    }

    /// Whether `expr` has no static type but can only be a value of the runtime
    /// when it has this method: no class of the program has it.
    pub(super) fn is_untyped_container(&self, expr: &HirExpr, method: &str) -> bool {
        let may_be_one = match expr {
            HirExpr::MemberAccess(..) | HirExpr::MethodCall(..) => {
                self.ownership(expr) == Ownership::Owned
            }
            HirExpr::LoadVar(name) => self.is_variable(name) && !self.thread_handles.contains(name),
            _ => false,
        };
        may_be_one
            && matches!(self.infer_expr_type(expr), None | Some(HirType::Any))
            && !self.scope.method_owners.contains_key(method)
    }

    /// Whether `expr` is an object without a class, or an untyped part of one.
    /// Whether `new name()` makes an object without a class of the program.
    pub(super) fn is_builtin_map(&self, name: &str) -> bool {
        self.counts_owners() && name == "Map" && !self.scope.class_fields.contains_key(name)
    }

    fn is_object(&self, expr: &HirExpr) -> bool {
        match self.infer_expr_type(expr) {
            Some(HirType::Object) => true,
            None | Some(HirType::Any) => {
                matches!(expr, HirExpr::MemberAccess(owner, _) if self.is_object(owner))
            }
            _ => false,
        }
    }

    /// Write handles to the stack; returns their address and number.
    pub(super) fn store_words(&mut self, words: &[VirtualRegister]) -> [VirtualRegister; 2] {
        let size = (words.len() as i32 * 8).max(8);
        let base = -(self.alloc_stack_slot(size) + size);
        for (i, word) in words.iter().enumerate() {
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(base + i as i32 * 8),
                src: MachineOperand::Register(MachineRegister::Virtual(*word)),
            });
        }
        [
            self.frame_address(base),
            self.emit_imm_vreg(words.len() as i64),
        ]
    }

    pub(super) fn frame_address(&mut self, offset: i32) -> VirtualRegister {
        let address = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(address)),
            src: MachineOperand::Register(MachineRegister::Physical(self.frame_pointer_reg())),
        });
        self.emit(MachineInstruction::Sub {
            dst: MachineOperand::Register(MachineRegister::Virtual(address)),
            src: MachineOperand::Immediate(-i64::from(offset)),
        });
        address
    }

    pub(super) fn end_guards(&mut self, guards: Vec<Guard>) {
        for guard in guards.into_iter().rev() {
            let Some((slot, ty)) = self.undeclare_local(&guard.name) else {
                continue;
            };
            if guard.is_shared || guard.is_integer {
                let value = self.func.alloc_vreg();
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(value)),
                    src: MachineOperand::StackSlot(slot),
                });
                self.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(slot),
                    src: MachineOperand::Immediate(0),
                });
                if guard.is_integer {
                    self.release_ambiguous(value);
                } else {
                    self.release_field_value(value);
                }
            } else {
                self.emit_release_local(ty.as_ref(), slot);
            }
        }
    }

    /// End guards after code that does not return.
    pub(super) fn forget_guards(&mut self, guards: Vec<Guard>) {
        for guard in guards {
            self.undeclare_local(&guard.name);
        }
    }

    pub(super) fn undeclare_local(&mut self, name: &str) -> Option<(i32, Option<HirType>)> {
        if let (Some(scope), Some(order)) =
            (self.var_scopes.last_mut(), self.var_scope_order.last_mut())
        {
            scope.remove(name);
            order.retain(|declared| declared != name);
        }
        self.local_vars.remove(name)
    }

    /// Whether the scope that declares this slot releases what it holds.
    pub(super) fn slot_is_owned(&self, slot: i32, ty: Option<&HirType>) -> bool {
        !self.kept_slots.contains(&slot)
            && (self.is_owned_handle_type(ty) || self.owned_slots.contains(&slot))
    }

    /// Without counts, a scope must not release what something else keeps.
    pub(super) fn note_kept_values(&mut self, statements: &[HirStmt]) {
        if !self.counts_owners() {
            let params: Vec<_> = self.param_names.iter().map(String::as_str).collect();
            let kept = self.scope.kept_values.locals_of(statements, &params);
            self.kept_names.extend(kept);
            self.reassigned_names
                .extend(collect_assigned_names(statements));
        }
    }

    /// Make `slot` an owner although its static type is not known. `init` is
    /// the first value it holds.
    pub(super) fn own_untyped_slot(&mut self, init: &HirExpr, ty: Option<&HirType>, slot: i32) {
        if ty.is_none() && self.counts_owners() && self.ownership(init) != Ownership::Unknown {
            self.owned_slots.insert(slot);
        }
    }

    /// Parameters that the function assigns to become owners at its start, so
    /// that an assignment can release the previous value.
    pub(super) fn own_assigned_parameters(&mut self, body: &[HirStmt]) {
        if !self.counts_owners() || self.coro_frame_slot.is_some() {
            return;
        }
        let assigned = collect_assigned_names(body);
        let mut names: Vec<_> = self
            .param_names
            .iter()
            .filter(|name| assigned.contains(*name) && !self.boxed_vars.contains(*name))
            .filter(|name| !matches!(name.as_str(), "this" | "self"))
            .cloned()
            .collect();
        names.sort();
        for name in names {
            let Some((slot, ty)) = self.local_vars.get(&name).cloned() else {
                continue;
            };
            if !self.may_be_handle(ty.as_ref()) {
                continue;
            }
            let value = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(value)),
                src: MachineOperand::StackSlot(slot),
            });
            self.emit_call_with_args("aot_retain_handle", &[value]);
            self.owned_slots.insert(slot);
            self.param_names.remove(&name);
        }
    }

    /// Store `value` in a variable that owns its value, and release the old one.
    pub(super) fn assign_owned_slot(
        &mut self,
        slot: i32,
        ty: Option<&HirType>,
        expr: &HirExpr,
        value: VirtualRegister,
    ) {
        let value_ty = self.infer_expr_type(expr);
        let owned = self.slot_is_owned(slot, ty);
        let counted = self.counts_owners()
            && self.func.vreg_class(value) != RegisterClass::Float
            && (owned || self.may_be_handle(value_ty.as_ref()));
        if counted {
            match self.ownership(expr) {
                Ownership::Borrowed => self.emit_retain(expr, value),
                // Not known to be ours to release.
                Ownership::Unknown if !self.is_owned_handle_type(ty) => {
                    self.emit_retain(expr, value)
                }
                _ => {}
            }
        }
        let is_param = self
            .local_vars
            .iter()
            .any(|(name, (s, _))| *s == slot && self.param_names.contains(name));
        let replace_instance = self.uses_jit_values()
            && matches!(expr, HirExpr::NewInstance(..))
            && matches!(ty, Some(HirType::Class(_) | HirType::Instance(_)))
            && self.is_instance(expr);
        if (counted || replace_instance) && owned && !is_param && self.coro_frame_slot.is_none() {
            let old = self.func.alloc_vreg();
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(old)),
                src: MachineOperand::StackSlot(slot),
            });
            // Stored first: a destructor that throws must not see it twice.
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(slot),
                src: MachineOperand::Register(MachineRegister::Virtual(value)),
            });
            if replace_instance {
                self.emit_call_with_args("aot_release_instance", &[old]);
            } else if let Some(&(release, _)) = self.mixed_slots.get(&slot) {
                self.emit_call_with_args(release, &[old]);
            } else if matches!(ty, Some(HirType::String)) {
                self.unless_short_text(old, |ctx| {
                    ctx.emit_call_with_args("aot_release_handle", &[old]);
                });
            } else {
                self.emit_release_if_owner(old);
            }
        } else {
            self.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(slot),
                src: MachineOperand::Register(MachineRegister::Virtual(value)),
            });
        }
    }

    /// Whether assigning to the module variable `name` releases what it held.
    /// Each use of such a variable owns the value it reads.
    fn is_replaced_global(&self, name: &str) -> bool {
        self.counts_owners()
            && self.scope.replaced_variables.contains(name)
            && self
                .global_for(name)
                .is_some_and(|(_, ty, _)| self.may_be_handle(ty.as_ref()))
    }

    /// Own the `value` that was read from the module variable `name`, if
    /// [`Self::ownership`] says that reading it does.
    pub(super) fn own_global_value(&mut self, name: &str, value: VirtualRegister) {
        if self.is_replaced_global(name) {
            self.emit_retain_if_owner(value);
        }
    }

    /// Store the value of `expr` in a module variable.
    pub(super) fn assign_global(&mut self, name: &str, expr: &HirExpr, value: VirtualRegister) {
        let Some((symbol, ty, is_tls)) = self.global_for(name) else {
            return;
        };
        let is_float = self.func.vreg_class(value) == RegisterClass::Float;
        let value_ty = self.infer_expr_type(expr);
        let may_own = self.may_be_handle(ty.as_ref()) && self.may_be_handle(value_ty.as_ref());
        if self.counts_owners() && !is_float && may_own {
            match self.ownership(expr) {
                Ownership::Borrowed => self.emit_retain(expr, value),
                // Not known to be ours to release.
                Ownership::Unknown if !self.is_owned_handle_type(ty.as_ref()) => {
                    self.emit_retain(expr, value);
                }
                _ => {}
            }
        }
        if self.is_replaced_global(name) && !is_float {
            let address = self.emit_global_addr(&symbol, is_tls);
            self.emit_call_with_args("aot_replace_global", &[address, value]);
        } else {
            self.emit_global_store(&symbol, value, is_tls);
        }
        if self.scope.unannotated_globals.contains(name)
            && let Some(assigned) = value_ty
        {
            let current = self.global_type_override.get(name).cloned().or(ty);
            let same_word =
                Self::raw_word_integer(current.as_ref()) && Self::raw_word_integer(Some(&assigned));
            let range_integer = self.integer_range_globals.contains(name)
                && Self::raw_word_integer(Some(&assigned));
            let same_float = !range_integer
                && is_float_type(current.as_ref())
                && (is_float_type(Some(&assigned))
                    || Self::raw_word_integer(Some(&assigned))
                    || assigned == HirType::U64);
            let next = if range_integer {
                HirType::Int
            } else if same_float {
                current.clone().unwrap_or(assigned)
            } else if same_word || current.as_ref() == Some(&assigned) {
                assigned
            } else {
                // The stored word is a handle once the type changes.
                HirType::Any
            };
            self.global_type_override.insert(name.to_string(), next);
        }
    }

    /// Lower the declaration of a module variable.
    pub(super) fn init_global(&mut self, name: &str, init: &HirExpr) {
        self.lower_statement(&HirStmt::Assign {
            target: HirExpr::LoadVar(name.to_string()),
            value: init.clone(),
            is_move: false,
        });
    }

    /// Lower the container that the variable `root` holds, for an access that
    /// also evaluates `others`. Only their code can replace a module variable
    /// before the access.
    fn lower_root(
        &mut self,
        root: &HirExpr,
        others: &[&HirExpr],
        guards: &mut Vec<Guard>,
    ) -> VirtualRegister {
        if let HirExpr::LoadVar(name) = root
            && self.is_replaced_global(name)
            && others.iter().all(|other| is_pure(other))
            && let Some((symbol, _, is_tls)) = self.global_for(name)
        {
            return self.emit_global_load(&symbol, false, is_tls);
        }
        let container = self.lower_container(root);
        if !self.is_borrow(root) {
            self.guard_temporary(root, container, guards);
        }
        container
    }

    /// Lower an operand of a runtime function that takes words with their kind.
    /// `element` is the element type of the array it is stored in, if known.
    pub(super) fn lower_operand(
        &mut self,
        expr: &HirExpr,
        element: Option<&HirType>,
    ) -> (VirtualRegister, u64) {
        if let HirExpr::Literal(HirLiteral::String(text)) = expr {
            return (self.literal_address(text), kind::LITERAL);
        }
        if let Some((word, number)) = self.declared_bigint(expr, element) {
            return (self.float_bits(word), number);
        }
        if let Some((number, number_kind)) = self.lower_integer_as_float(expr, element) {
            return (self.float_bits(number), number_kind);
        }
        if !self.is_bigint_expr(expr) {
            let narrow = element.and_then(narrow_kind);
            if let (Some(element), Some(narrow)) = (element, narrow)
                && self.is_int_word(expr)
            {
                let word = self.lower_expression(expr);
                self.emit_int_store_check(expr, word, element);
                return (word, narrow);
            }
            if let Some(number) = element.and_then(number_kind)
                && self.is_untyped_value(expr)
            {
                let value = self.lower_expression(expr);
                if let Some(word) = self.declared_word(expr, value, element, true) {
                    return (self.float_bits(word), number);
                }
                let handle = self.wrap_vreg_to_handle(expr, value);
                return (handle, kind::OWNED);
            }
            let ty = self.infer_expr_type(expr);
            if let Some(word_kind) = ty.as_ref().and_then(word_kind) {
                let value = self.lower_expression(expr);
                if self.func.vreg_class(value) != RegisterClass::Float {
                    return (value, word_kind);
                }
                let handle = self.wrap_vreg_to_handle(expr, value);
                return (handle, kind::OWNED);
            }
            if matches!(ty, Some(HirType::F64 | HirType::Float | HirType::F32)) {
                let value = self.lower_expression(expr);
                let word_kind = if matches!(ty, Some(HirType::F32)) {
                    kind::F32
                } else {
                    kind::F64
                };
                return (self.float_bits(value), word_kind);
            }
        }
        let handle = self.lower_to_handle(expr);
        let owned = if self.is_bigint_expr(expr) {
            // Anything but a variable makes a new one.
            self.counts_owners() && !matches!(expr, HirExpr::LoadVar(_))
        } else {
            self.is_temporary(expr, handle)
        };
        (handle, if owned { kind::OWNED } else { kind::BORROWED })
    }

    /// The word and kind of the operand `expr`, which was lowered to `value`.
    /// The call that takes them releases what `expr` made.
    pub(in crate::backends::native) fn word_of_operand(
        &mut self,
        expr: &HirExpr,
        value: VirtualRegister,
    ) -> (VirtualRegister, u64) {
        let is_float = self.func.vreg_class(value) == RegisterClass::Float;
        let ty = self.infer_expr_type(expr);
        if is_float {
            let number = if self.is_expr_f32(expr) {
                kind::F32
            } else {
                kind::F64
            };
            return (self.float_bits(value), number);
        }
        if !self.is_bigint_expr(expr) {
            if let Some(word_kind) = ty.as_ref().and_then(word_kind) {
                return (value, word_kind);
            }
            if !matches!(ty, None | Some(HirType::Any)) {
                let handle = self.wrap_vreg_to_handle(expr, value);
                let is_new = handle != value || self.is_temporary(expr, value);
                let word_kind = if is_new { kind::OWNED } else { kind::BORROWED };
                return (handle, word_kind);
            }
        }
        if self.is_temporary(expr, value) {
            (value, kind::OWNED)
        } else {
            (value, kind::BORROWED)
        }
    }

    /// `lhs op rhs` for operands of any type, by the runtime. Releases them.
    pub(super) fn call_words_arith(
        &mut self,
        op: BinOp,
        lhs: (&HirExpr, VirtualRegister),
        rhs: (&HirExpr, VirtualRegister),
    ) -> VirtualRegister {
        use adesh_runtime::words::arith;
        let op = match op {
            BinOp::Add => arith::ADD,
            BinOp::Sub => arith::SUB,
            BinOp::Mul => arith::MUL,
            BinOp::Div => arith::DIV,
            BinOp::Mod => arith::MOD,
            _ => crate::backends::native::checked_int::bitwise_code(op, rhs.0),
        };
        let (left, left_kind) = self.word_of_operand(lhs.0, lhs.1);
        let (right, right_kind) = self.word_of_operand(rhs.0, rhs.1);
        let how = self.emit_imm_vreg(arith::encode(op, left_kind, right_kind) as i64);
        let word = self.call_for_word("aot_words_arith", &[left, right, how]);
        self.emit_index_error_check();
        word
    }

    pub(super) fn float_bits(&mut self, value: VirtualRegister) -> VirtualRegister {
        if self.func.vreg_class(value) != RegisterClass::Float {
            return value;
        }
        let bits = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(bits)),
            src: MachineOperand::Register(MachineRegister::Virtual(value)),
        });
        bits
    }

    /// The address of a string in the program image.
    pub(super) fn literal_address(&mut self, text: &str) -> VirtualRegister {
        let index = self.module.add_string(text);
        let address = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(address)),
            src: MachineOperand::Symbol(format!("__str_{index}")),
        });
        address
    }

    /// Call a runtime function and return its integer result.
    pub(in crate::backends::native) fn call_for_word(
        &mut self,
        symbol: &str,
        args: &[VirtualRegister],
    ) -> VirtualRegister {
        self.emit_call_with_args(symbol, args);
        let out = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(out)),
            src: MachineOperand::Register(MachineRegister::Physical(self.return_reg())),
        });
        out
    }

    fn call_binary_words(&mut self, symbol: &str, lhs: &HirExpr, rhs: &HirExpr) -> VirtualRegister {
        let mut guards = Vec::new();
        let (left, mut left_kind) = self.lower_operand(lhs, None);
        if left_kind == kind::OWNED && may_throw(rhs) {
            self.guard_temporary(lhs, left, &mut guards);
            left_kind = kind::BORROWED;
        }
        let (right, right_kind) = self.lower_operand(rhs, None);
        let left_kind = self.emit_imm_vreg(left_kind as i64);
        let right_kind = self.emit_imm_vreg(right_kind as i64);
        let out = self.call_for_word(symbol, &[left, left_kind, right, right_kind]);
        self.end_guards(guards);
        out
    }

    /// `lhs + rhs` where the result is a string.
    pub(super) fn try_lower_concat(
        &mut self,
        lhs: &HirExpr,
        rhs: &HirExpr,
    ) -> Option<VirtualRegister> {
        let is_string = |ty| matches!(ty, Some(HirType::String));
        if !self.counts_owners()
            || !(is_string(self.infer_expr_type(lhs)) || is_string(self.infer_expr_type(rhs)))
        {
            return None;
        }
        let mut parts = Vec::new();
        self.collect_text_parts(lhs, &mut parts);
        self.collect_text_parts(rhs, &mut parts);
        if parts.len() > 2 {
            return self.try_lower_concat_all(&parts);
        }
        Some(self.call_binary_words("aot_words_concat", lhs, rhs))
    }

    /// Add the operands of the text `expr` to `parts`: `expr` itself, unless it
    /// is a sum of texts.
    fn collect_text_parts(&self, expr: &HirExpr, parts: &mut Vec<HirExpr>) {
        match expr {
            HirExpr::BinaryOp(lhs, BinOp::Add, rhs)
                if [lhs, rhs]
                    .iter()
                    .any(|e| matches!(self.infer_expr_type(e), Some(HirType::String))) =>
            {
                self.collect_text_parts(lhs, parts);
                self.collect_text_parts(rhs, parts);
            }
            _ => parts.push(expr.clone()),
        }
    }

    /// The text of all `parts`, one after the other.
    pub(super) fn try_lower_concat_all(&mut self, parts: &[HirExpr]) -> Option<VirtualRegister> {
        if !self.counts_owners() || parts.is_empty() {
            return None;
        }
        Some(self.join_texts(parts))
    }

    /// The operand for the texts of `parts` together. Several are joined first,
    /// so that an error in one of them leaves everything as it was.
    fn lower_text_parts(&mut self, parts: &[HirExpr]) -> (VirtualRegister, u64) {
        match parts {
            [part] => self.lower_operand(part, None),
            _ => (self.join_texts(parts), kind::OWNED),
        }
    }

    fn join_texts(&mut self, parts: &[HirExpr]) -> VirtualRegister {
        let mut guards = Vec::new();
        let words = self.lower_operands(parts, &mut guards);
        let text = if let &[(word, word_kind)] = &words[..] {
            let word_kind = self.emit_imm_vreg(word_kind as i64);
            self.call_for_word("aot_word_to_string", &[word, word_kind])
        } else {
            let operands = self.store_operands(&words);
            self.call_for_word("aot_words_join", &operands)
        };
        self.end_guards(guards);
        text
    }

    /// Lower operands of one runtime call. An owned one moves into the call
    /// unless a later operand can throw before that.
    fn lower_operands(
        &mut self,
        operands: &[HirExpr],
        guards: &mut Vec<Guard>,
    ) -> Vec<(VirtualRegister, u64)> {
        let mut words = Vec::with_capacity(operands.len());
        for (i, operand) in operands.iter().enumerate() {
            let (word, mut word_kind) = self.lower_operand(operand, None);
            if word_kind == kind::OWNED && operands[i + 1..].iter().any(may_throw) {
                self.guard_temporary(operand, word, guards);
                word_kind = kind::BORROWED;
            }
            words.push((word, word_kind));
        }
        words
    }

    /// `value == text` for a text that has a word of its own. Only a value in
    /// the table needs the runtime.
    fn lower_equals_short_text(&mut self, value: &HirExpr, text: &str) -> Option<VirtualRegister> {
        let wanted = adesh_runtime::immediate::encode_str(text)?;
        if !matches!(self.infer_expr_type(value), Some(HirType::String)) {
            return None;
        }
        let reg = |reg| MachineOperand::Register(MachineRegister::Virtual(reg));
        let (word, word_kind) = self.lower_operand(value, None);
        let literal = self.literal_address(text);
        if !matches!(word_kind, kind::BORROWED | kind::OWNED) {
            let word_kind = self.emit_imm_vreg(word_kind as i64);
            let literal_kind = self.emit_imm_vreg(kind::LITERAL as i64);
            let args = [word, word_kind, literal, literal_kind];
            return Some(self.call_for_word("aot_words_equal", &args));
        }
        let out = self.emit_imm_vreg(1);
        let next = self.fresh_label("text_differs");
        let call = self.fresh_label("text_in_table");
        let done = self.fresh_label("text_done");
        let wanted = self.emit_imm_vreg(wanted as i64);
        self.emit(MachineInstruction::Compare {
            lhs: reg(word),
            rhs: reg(wanted),
        });
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::Equal,
            target: done.clone(),
        });
        self.emit(MachineInstruction::Branch {
            target: next.clone(),
        });
        self.current_block_id = self.func.create_block(&next);
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: MachineOperand::Immediate(0),
        });
        let (mask, value) = adesh_runtime::immediate::TEST;
        // Both fit in what is left above the zeros of the mask.
        let shift = mask.trailing_zeros();
        let tag = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: reg(tag),
            src: reg(word),
        });
        self.emit(MachineInstruction::Shr {
            dst: reg(tag),
            src: MachineOperand::Immediate(shift.into()),
        });
        self.emit(MachineInstruction::Compare {
            lhs: reg(tag),
            rhs: MachineOperand::Immediate((value >> shift) as i64),
        });
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::Equal,
            target: done.clone(),
        });
        self.emit(MachineInstruction::Branch {
            target: call.clone(),
        });
        let first = self.func.blocks.len();
        self.current_block_id = self.func.create_block(&call);
        let word_kind = self.emit_imm_vreg(word_kind as i64);
        let literal_kind = self.emit_imm_vreg(kind::LITERAL as i64);
        let args = [word, word_kind, literal, literal_kind];
        let equal = self.call_for_word("aot_words_equal", &args);
        self.mark_cold_from(first);
        self.emit(MachineInstruction::Move {
            dst: reg(out),
            src: reg(equal),
        });
        self.emit(MachineInstruction::Branch {
            target: done.clone(),
        });
        self.current_block_id = self.func.create_block(&done);
        Some(out)
    }

    /// `lhs == rhs` or `lhs != rhs` where one side is a string or container.
    pub(super) fn try_lower_equality(
        &mut self,
        lhs: &HirExpr,
        op: &BinOp,
        rhs: &HirExpr,
    ) -> Option<VirtualRegister> {
        if !self.counts_owners()
            || !matches!(op, BinOp::Eq | BinOp::Ne)
            || self.is_bigint_expr(lhs)
            || self.is_bigint_expr(rhs)
        {
            return None;
        }
        let has_words = |ty| {
            matches!(
                ty,
                Some(HirType::String | HirType::Array(..) | HirType::Tuple(_))
            )
        };
        if !has_words(self.infer_expr_type(lhs)) && !has_words(self.infer_expr_type(rhs)) {
            return None;
        }
        let equal = match (lhs, rhs) {
            (HirExpr::Literal(_), HirExpr::Literal(_)) => None,
            (value, HirExpr::Literal(HirLiteral::String(text)))
            | (HirExpr::Literal(HirLiteral::String(text)), value) => {
                self.lower_equals_short_text(value, text)
            }
            _ => None,
        };
        let equal = equal.unwrap_or_else(|| self.call_binary_words("aot_words_equal", lhs, rhs));
        if matches!(op, BinOp::Ne) {
            self.emit(MachineInstruction::Xor {
                dst: MachineOperand::Register(MachineRegister::Virtual(equal)),
                src: MachineOperand::Immediate(1),
            });
        }
        Some(equal)
    }

    /// `lhs < rhs` and the like where a side is a string.
    pub(super) fn try_lower_order(
        &mut self,
        lhs: &HirExpr,
        op: BinOp,
        rhs: &HirExpr,
    ) -> Option<VirtualRegister> {
        let is_order = matches!(op, BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge);
        if !self.counts_owners()
            || !is_order
            || self.is_bigint_expr(lhs)
            || self.is_bigint_expr(rhs)
        {
            return None;
        }
        let needs_words = |expr| match self.infer_expr_type(expr) {
            Some(HirType::String) => true,
            _ => false,
        };
        if !needs_words(lhs) && !needs_words(rhs) {
            return None;
        }
        let order = self.call_binary_words("aot_words_compare", lhs, rhs);
        self.emit_index_error_check_of(order);
        let ordered = self.func.alloc_vreg();
        self.emit_order_test(op, order, ordered);
        Some(ordered)
    }

    fn is_borrow(&self, expr: &HirExpr) -> bool {
        matches!(
            self.infer_expr_type(expr),
            Some(HirType::Borrow(..) | HirType::BorrowImmut(_) | HirType::BorrowMut(_))
        )
    }

    /// The type of `expr`, or of what it borrows.
    fn referent_type(&self, expr: &HirExpr) -> Option<HirType> {
        match self.infer_expr_type(expr)? {
            HirType::Borrow(inner, _) | HirType::BorrowImmut(inner) | HirType::BorrowMut(inner) => {
                Some(*inner)
            }
            ty => Some(ty),
        }
    }

    /// [`Self::lower_receiver`] for a query like `length`, which also takes the
    /// address that a parameter may have for a literal.
    pub(super) fn lower_measured(&mut self, expr: &HirExpr, query: &str) -> VirtualRegister {
        if self.counts_owners()
            && matches!(query, "len" | "length")
            && matches!(expr, HirExpr::LoadVar(_))
            && matches!(self.infer_expr_type(expr), Some(HirType::String))
        {
            self.lower_expression(expr)
        } else {
            self.lower_receiver(expr)
        }
    }

    /// The handle of the value a method or field is used on.
    pub(super) fn lower_receiver(&mut self, expr: &HirExpr) -> VirtualRegister {
        let is_container = matches!(
            self.referent_type(expr),
            Some(HirType::Array(..) | HirType::Tuple(_))
        );
        if is_container && self.is_borrow(expr) {
            self.lower_container(expr)
        } else {
            self.lower_to_handle(expr)
        }
    }

    /// The handle of the container that `expr` is or borrows.
    fn lower_container(&mut self, expr: &HirExpr) -> VirtualRegister {
        let word = self.lower_expression(expr);
        if !self.is_borrow(expr) {
            return word;
        }
        // A borrow is the address of the variable that has the handle.
        let handle = self.func.alloc_vreg();
        self.emit(MachineInstruction::Load {
            dst: MachineOperand::Register(MachineRegister::Virtual(handle)),
            src: MachineOperand::Memory {
                base: MachineRegister::Virtual(word),
                offset: 0,
                index: None,
            },
            size: self.scalar_slot_size() as u8,
        });
        handle
    }

    /// The variable that holds `expr` and the steps from it, if `expr` names a
    /// place that can be found again without side effects.
    fn place<'e>(&self, expr: &'e HirExpr) -> Option<(&'e HirExpr, Vec<PlaceStep<'e>>)> {
        match expr {
            HirExpr::This => Some((expr, Vec::new())),
            HirExpr::LoadVar(name) => {
                let is_variable = self.local_vars.contains_key(name)
                    || self.captured_vars.contains_key(name)
                    || self.global_for(name).is_some();
                let holds_value = matches!(
                    self.referent_type(expr),
                    Some(HirType::Array(..) | HirType::Tuple(_))
                ) || self.is_instance(expr);
                (is_variable
                    && holds_value
                    && !self.boxed_vars.contains(name)
                    && !self.is_raw_pointer_expr(expr))
                .then(|| (expr, Vec::new()))
            }
            HirExpr::Index(parent, index) => {
                let is_array = matches!(self.referent_type(parent), Some(HirType::Array(..)));
                if !is_array || !self.is_int_word(index) || !is_pure(index) {
                    return None;
                }
                let (root, mut steps) = self.place(parent)?;
                steps.push(PlaceStep::Element(index));
                Some((root, steps))
            }
            HirExpr::MemberAccess(parent, field) if self.is_instance(parent) => {
                let (root, mut steps) = self.place(parent)?;
                steps.push(PlaceStep::Field(field));
                Some((root, steps))
            }
            _ => None,
        }
    }

    /// The variable and the steps to a container inside another value, in order
    /// to change it there. Unlike [`Self::place`], the way may lead through
    /// dictionaries, structs and values without a static type: the runtime
    /// checks what it finds. A container that was loaded, changed and stored
    /// again would be copied each time.
    fn inner_place<'e>(&self, expr: &'e HirExpr) -> Option<(&'e HirExpr, Vec<PlaceStep<'e>>)> {
        self.place(expr)
            .or_else(|| self.checked_place(expr))
            .filter(|(_, steps)| !steps.is_empty())
    }

    fn checked_place<'e>(&self, expr: &'e HirExpr) -> Option<(&'e HirExpr, Vec<PlaceStep<'e>>)> {
        if !self.counts_owners() || self.is_raw_pointer_expr(expr) {
            return None;
        }
        let (parent, step) = match expr {
            HirExpr::This => return Some((expr, Vec::new())),
            HirExpr::LoadVar(name) => {
                let is_known = self.is_variable(name)
                    && !self.param_names.contains(name)
                    && !self.boxed_vars.contains(name)
                    && !self.thread_handles.contains(name);
                return is_known.then(|| (expr, Vec::new()));
            }
            HirExpr::Index(parent, index) => {
                let step = match &**index {
                    HirExpr::Literal(HirLiteral::String(key)) => PlaceStep::Field(key),
                    index if self.is_int_word(index) && is_pure(index) => PlaceStep::Element(index),
                    variable @ HirExpr::LoadVar(name) => {
                        let ty = self.infer_expr_type(variable);
                        let is_value = matches!(ty, None | Some(HirType::Any | HirType::String));
                        if !is_value
                            || !self.is_variable(name)
                            || self.param_names.contains(name)
                            || self.is_bigint_expr(variable)
                        {
                            return None;
                        }
                        PlaceStep::Key(variable)
                    }
                    _ => return None,
                };
                (parent, step)
            }
            HirExpr::MemberAccess(parent, field) => (parent, PlaceStep::Field(field)),
            _ => return None,
        };
        let is_open = match self.referent_type(parent) {
            None | Some(HirType::Any | HirType::Object | HirType::Dict(..)) => true,
            Some(HirType::Array(..)) => matches!(step, PlaceStep::Element(_) | PlaceStep::Key(_)),
            Some(HirType::Class(name) | HirType::Instance(name)) => {
                matches!(step, PlaceStep::Field(_))
                    && !self.pod_layouts.contains_key(&name)
                    && (self.scope.class_fields.contains_key(&name)
                        || self.scope.struct_fields.contains_key(&name))
            }
            _ => false,
        };
        let (root, mut steps) = is_open.then(|| self.checked_place(parent)).flatten()?;
        steps.push(step);
        Some((root, steps))
    }

    /// Whether `method` of `expr`, which is at `steps`, is one of a container
    /// unless it fails.
    fn is_open_inside(&self, expr: &HirExpr, method: &str, steps: &[PlaceStep]) -> bool {
        !steps.is_empty() && self.is_open(expr) && !self.scope.method_owners.contains_key(method)
    }

    /// Whether the runtime finds out what `expr` is.
    fn is_open(&self, expr: &HirExpr) -> bool {
        matches!(self.infer_expr_type(expr), None | Some(HirType::Any))
    }

    /// `container[key] = value` for a key that is no integer word.
    fn try_lower_keyed_store(
        &mut self,
        container: &HirExpr,
        key: &HirExpr,
        value: &HirExpr,
    ) -> bool {
        let is_keyed = self.is_open(container)
            || matches!(
                self.infer_expr_type(container),
                Some(HirType::Dict(..) | HirType::Object)
            );
        if !is_keyed || self.is_bigint_expr(key) {
            return false;
        }
        let place = self.place(container);
        let Some((root, steps)) = place.or_else(|| self.checked_place(container)) else {
            return false;
        };
        let mut guards = Vec::new();
        let root = self.lower_root(root, &[key, value], &mut guards);
        let [path, len] = self.lower_steps(&steps);
        let (key_word, mut key_kind) = self.lower_operand(key, None);
        if key_kind == kind::OWNED && may_throw(value) {
            self.guard_temporary(key, key_word, &mut guards);
            key_kind = kind::BORROWED;
        }
        let (word, word_kind) = self.lower_operand(value, None);
        let kinds = self.emit_imm_vreg((key_kind | word_kind << 8) as i64);
        self.emit_call_with_args(
            "aot_place_store_key",
            &[root, path, len, key_word, word, kinds],
        );
        self.end_guards(guards);
        self.emit_index_error_check();
        true
    }

    /// Write `steps` to the stack as the runtime's `Step`s, and return their
    /// address and number.
    fn lower_steps(&mut self, steps: &[PlaceStep]) -> [VirtualRegister; 2] {
        let words: Vec<_> = steps
            .iter()
            .map(|step| match step {
                PlaceStep::Element(index) => (self.lower_expression(index), kind::INT),
                PlaceStep::Field(name) => (self.literal_address(name), kind::LITERAL),
                PlaceStep::Key(variable) => (self.lower_expression(variable), kind::BORROWED),
            })
            .collect();
        self.store_operands(&words)
    }

    /// The element that `indexes` lead to, read by the runtime.
    pub(super) fn load_at(
        &mut self,
        root: VirtualRegister,
        indexes: &[VirtualRegister],
        load_form: u64,
    ) -> VirtualRegister {
        let steps: Vec<_> = indexes.iter().map(|&index| (index, kind::INT)).collect();
        let [path, len] = self.store_operands(&steps);
        let load_form = self.emit_imm_vreg(load_form as i64);
        self.call_for_word("aot_place_load", &[root, path, len, load_form])
    }

    /// Write words and their kinds to the stack; returns address and number.
    fn store_operands(&mut self, words: &[(VirtualRegister, u64)]) -> [VirtualRegister; 2] {
        let size = (words.len() as i32 * 16).max(8);
        let base = -(self.alloc_stack_slot(size) + size);
        let fp = self.frame_pointer_reg();
        for (i, (word, word_kind)) in words.iter().enumerate() {
            let word_kind = self.emit_imm_vreg(*word_kind as i64);
            for (offset, value) in [(0, *word), (8, word_kind)] {
                self.emit(MachineInstruction::Store {
                    dst: MachineOperand::Memory {
                        base: MachineRegister::Physical(fp),
                        offset: base + i as i32 * 16 + offset,
                        index: None,
                    },
                    src: MachineOperand::Register(MachineRegister::Virtual(value)),
                    size: 8,
                });
            }
        }
        let address = self.frame_address(base);
        let count = self.emit_imm_vreg(words.len() as i64);
        [address, count]
    }

    /// An array literal without spreads.
    pub(super) fn try_lower_array_literal(
        &mut self,
        elements: &[HirExpr],
    ) -> Option<VirtualRegister> {
        if !self.counts_owners() || elements.iter().any(|e| matches!(e, HirExpr::Spread(_))) {
            return None;
        }
        let mut guards = Vec::new();
        let words = self.lower_operands(elements, &mut guards);
        let operands = self.store_operands(&words);
        let array = self.call_for_word("aot_make_array_of", &operands);
        self.end_guards(guards);
        Some(array)
    }

    /// An array literal whose elements have the declared type `element` as they
    /// are, so that nothing has to be converted.
    pub(super) fn try_lower_declared_array(
        &mut self,
        element: &HirType,
        elements: &[HirExpr],
    ) -> Option<VirtualRegister> {
        if !self.counts_owners() || elements.is_empty() {
            return None;
        }
        let wants_floats = matches!(element, HirType::F64 | HirType::Float);
        if !wants_floats && !matches!(element, HirType::I64 | HirType::Int) {
            return None;
        }
        let is_declared = |value: &HirExpr| match value {
            HirExpr::Literal(HirLiteral::Int(_)) => !wants_floats,
            HirExpr::Spread(_) => false,
            _ => match self.infer_expr_type(value) {
                Some(HirType::F64 | HirType::Float) => wants_floats,
                Some(HirType::I64 | HirType::Int) => {
                    !wants_floats && self.is_int_word(value) && !self.is_bigint_expr(value)
                }
                _ => false,
            },
        };
        if !elements.iter().all(is_declared) {
            return None;
        }
        let mut guards = Vec::new();
        let mut words = self.lower_operands(elements, &mut guards);
        for (_, word_kind) in &mut words {
            *word_kind = match *word_kind {
                kind::INT | kind::I64 if !wants_floats => kind::I64,
                kind::F64 if wants_floats => kind::DECLARED_F64,
                // An array is made of it all the same, but converted later.
                other => other,
            };
        }
        let is_declared = words
            .iter()
            .all(|(_, k)| matches!(*k, kind::I64 | kind::DECLARED_F64));
        let operands = self.store_operands(&words);
        let mut array = self.call_for_word("aot_make_array_of", &operands);
        self.end_guards(guards);
        if !is_declared {
            let name = self.literal_address(if wants_floats { "f64" } else { "i64" });
            let converted = self.call_for_word("aot_array_to_dynamic", &[array, name]);
            self.emit_index_error_check();
            self.emit_call_with_args("aot_release_replaced", &[array, converted]);
            array = converted;
        }
        Some(array)
    }

    /// `container[index] = value`, written where the element is.
    pub(super) fn try_lower_index_store(
        &mut self,
        container: &HirExpr,
        index: &HirExpr,
        value: &HirExpr,
    ) -> bool {
        if !self.counts_owners() {
            return false;
        }
        if !self.is_int_word(index) {
            return self.try_lower_keyed_store(container, index, value);
        }
        let known = self.place(container);
        let Some((root, steps)) = known.or_else(|| self.inner_place(container)) else {
            return false;
        };
        let element = self.array_elem_type(container);
        // The runtime checks what a field without a type holds.
        let is_untyped_field = matches!(container, HirExpr::MemberAccess(..))
            && matches!(self.infer_expr_type(container), None | Some(HirType::Any));
        if element.is_none() && !is_untyped_field && (steps.is_empty() || !self.is_open(container))
        {
            return false;
        }
        if let Some(place) = self.typed_place(container) {
            let (variable, rows) = (place.variable, place.rows);
            let root = self.lower_expression(place.root);
            let rows: Vec<_> = rows.iter().map(|row| self.lower_expression(row)).collect();
            let index = self.lower_expression(index);
            let (word, word_kind) = self.lower_operand(value, element.as_ref());
            let general = |ctx: &mut Self| {
                let given = ctx.emit_imm_vreg(word_kind as i64);
                if rows.is_empty() {
                    ctx.emit_call_with_args("aot_index_store", &[root, index, word, given]);
                } else {
                    let steps: Vec<_> = rows.iter().map(|&row| (row, kind::INT)).collect();
                    let [path, len] = ctx.store_operands(&steps);
                    let args = [root, path, len, index, word, given];
                    ctx.emit_call_with_args("aot_place_store", &args);
                }
                ctx.emit_index_error_check();
            };
            if variable.takes(value, word_kind) {
                self.store_typed_element(variable, (root, &rows), index, word, general);
            } else {
                general(self);
            }
            return true;
        }
        let mut guards = Vec::new();
        let root = self.lower_root(root, &[index, value], &mut guards);
        let path = (!steps.is_empty()).then(|| self.lower_steps(&steps));
        let index = self.lower_expression(index);
        let (word, word_kind) = self.lower_operand(value, element.as_ref());
        let word_kind = self.emit_imm_vreg(word_kind as i64);
        match path {
            Some([path, len]) => self.emit_call_with_args(
                "aot_place_store",
                &[root, path, len, index, word, word_kind],
            ),
            None => self.emit_call_with_args("aot_index_store", &[root, index, word, word_kind]),
        }
        self.end_guards(guards);
        self.emit_index_error_check();
        true
    }

    /// Whether `expr` is a raw pointer or borrows one.
    pub(super) fn is_raw_memory(&self, expr: &HirExpr) -> bool {
        self.is_raw_pointer_expr(expr)
            || matches!(
                self.referent_type(expr),
                Some(HirType::Class(name)) if name.starts_with('*')
            )
    }

    /// `target[key]` for a key that is not an integer word.
    pub(super) fn lower_keyed_load(&mut self, target: &HirExpr, key: &HirExpr) -> VirtualRegister {
        let mut held = Held::default();
        let container = self.lower_container(target);
        if !self.is_borrow(target) {
            self.guard_temporary(target, container, &mut held.guards);
        }
        let load_form = match self.index_elem_type(target, key) {
            // A missing key of a dictionary of floats is zero.
            Some(HirType::Float | HirType::F64 | HirType::F32) => None,
            Some(HirType::Bool | HirType::Char) => Some(form::WORD),
            _ => Some(form::UNTYPED),
        };
        if let Some(load_form) = load_form {
            let (key_word, key_kind) = self.lower_operand(key, None);
            let key_kind = self.emit_imm_vreg(key_kind as i64);
            let load_form = self.emit_imm_vreg(load_form as i64);
            let args = [container, key_word, key_kind, load_form];
            let word = self.call_for_word("aot_key_load", &args);
            self.end_held(held);
            self.emit_index_error_check_of(word);
            return word;
        }
        let key_handle = self.lower_copied(key, &mut held);
        let element = self.call_for_word("aot_get_index", &[container, key_handle]);
        self.end_held(held);
        self.emit_index_error_check_of(element);
        // `aot_unbox` leaves a float in its handle.
        let unbox = match self.index_elem_type(target, key) {
            Some(HirType::Float | HirType::F64) => "aot_unbox_f64_bits",
            Some(HirType::F32) => "aot_unbox_f32_bits",
            ty => unbox_symbol(ty.as_ref()),
        };
        let word = self.call_for_word(unbox, &[element]);
        self.emit_call_with_args("aot_release_replaced", &[element, word]);
        self.maybe_bitcast_index_float_result(target, key, word)
    }

    /// `container.push(value)` whose result is not used.
    pub(super) fn try_lower_push(&mut self, expr: &HirExpr) -> bool {
        let HirExpr::MethodCall(container, method, args) = expr else {
            return false;
        };
        let ([value], "push" | "append") = (args.as_slice(), method.as_str()) else {
            return false;
        };
        if !self.counts_owners() {
            return false;
        }
        let known = self.place(container);
        let Some((root, steps)) = known.or_else(|| self.inner_place(container)) else {
            return false;
        };
        let element = self.array_elem_type(container);
        if element.is_none()
            && !self.is_untyped_container(container, method)
            && !self.is_open_inside(container, method, &steps)
        {
            return false;
        }
        let typed = steps
            .is_empty()
            .then(|| self.typed_variable(root))
            .flatten();
        let row = (typed.is_none() && is_pure(value))
            .then(|| self.typed_place(container))
            .flatten();
        let mut guards = Vec::new();
        let root = self.lower_root(root, &[value], &mut guards);
        if let Some(place) = row {
            let rows: Vec<_> = place
                .rows
                .iter()
                .map(|row| self.lower_expression(row))
                .collect();
            let (word, word_kind) = self.lower_operand(value, element.as_ref());
            let general = |ctx: &mut Self| {
                let [path, len] = ctx.lower_steps(&steps);
                let word_kind = ctx.emit_imm_vreg(word_kind as i64);
                ctx.emit_call_with_args("aot_place_push", &[root, path, len, word, word_kind]);
                ctx.emit_index_error_check();
            };
            if place.variable.takes(value, word_kind) {
                self.push_to_row(place.variable, root, &rows, word, general);
            } else {
                general(self);
            }
            self.end_guards(guards);
            return true;
        }
        let path = (!steps.is_empty()).then(|| self.lower_steps(&steps));
        let (word, word_kind) = self.lower_operand(value, element.as_ref());
        if let Some(variable) = typed
            && variable.takes(value, word_kind)
        {
            self.push_typed_element(variable, root, word, |ctx| {
                let word_kind = ctx.emit_imm_vreg(word_kind as i64);
                ctx.emit_call_with_args("aot_array_push", &[root, word, word_kind]);
                ctx.emit_index_error_check();
            });
            return true;
        }
        let word_kind = self.emit_imm_vreg(word_kind as i64);
        match path {
            Some([path, len]) => {
                self.emit_call_with_args("aot_place_push", &[root, path, len, word, word_kind])
            }
            None => self.emit_call_with_args("aot_array_push", &[root, word, word_kind]),
        }
        self.end_guards(guards);
        self.emit_index_error_check();
        true
    }

    /// `place = place + value`, where the place may hold a text.
    pub(super) fn try_lower_append_to_place(&mut self, statement: &HirStmt) -> bool {
        let member;
        let (target, value) = match statement {
            HirStmt::Assign {
                target: target @ (HirExpr::MemberAccess(..) | HirExpr::Index(..)),
                value,
                ..
            } => (target, value),
            HirStmt::Expr(HirExpr::SetMember(object, field, value))
                if matches!(&**value, HirExpr::BinaryOp(_, BinOp::Add, _)) =>
            {
                member = HirExpr::MemberAccess(object.clone(), field.clone());
                (&member, &**value)
            }
            _ => return false,
        };
        let HirExpr::BinaryOp(old, BinOp::Add, added) = value else {
            return false;
        };
        let may_be_text = match self.infer_expr_type(target) {
            Some(HirType::String) => true,
            None | Some(HirType::Any) => matches!(
                self.infer_expr_type(added),
                None | Some(HirType::Any | HirType::String | HirType::Char)
            ),
            _ => false,
        };
        // If there is no text, the operand is evaluated again.
        if !self.counts_owners()
            || !may_be_text
            || !is_pure(added)
            || self.is_bigint_expr(added)
            || !same_place(target, old)
        {
            return false;
        }
        let Some((root, steps)) = self.inner_place(target) else {
            return false;
        };
        let mut guards = Vec::new();
        let root = self.lower_root(root, &[added], &mut guards);
        let [path, len] = self.lower_steps(&steps);
        let (word, word_kind) = self.lower_operand(added, None);
        let given = self.emit_imm_vreg(word_kind as i64);
        let is_done = self.call_for_word("aot_place_append", &[root, path, len, word, given]);
        if word_kind == kind::OWNED {
            self.emit_call_with_args("aot_release_handle", &[word]);
        }
        self.end_guards(guards);
        let general = self.fresh_label("append_no_text");
        let done = self.fresh_label("append_done");
        self.emit(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(is_done)),
            rhs: MachineOperand::Immediate(0),
        });
        self.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::NotEqual,
            target: done.clone(),
        });
        self.emit(MachineInstruction::Branch {
            target: general.clone(),
        });
        self.current_block_id = self.func.create_block(&general);
        self.is_no_text = true;
        self.lower_statement(statement);
        self.is_no_text = false;
        self.emit(MachineInstruction::Branch {
            target: done.clone(),
        });
        self.current_block_id = self.func.create_block(&done);
        true
    }

    /// Statements that change a variable in place: `x = x.push(v)` and
    /// `s = s + t`.
    pub(super) fn try_lower_update_in_place(&mut self, name: &str, value: &HirExpr) -> bool {
        if !self.counts_owners() || self.coro_frame_slot.is_some() {
            return false;
        }
        let is_target = |expr: &HirExpr| matches!(expr, HirExpr::LoadVar(n) if n == name);
        if let HirExpr::MethodCall(container, ..) = value
            && is_target(container)
        {
            return self.try_lower_push(value);
        }
        // `s = s + a + b` appends `a + b`.
        let mut parts = Vec::new();
        self.collect_text_parts(value, &mut parts);
        let Some((lhs, rest)) = parts.split_first() else {
            return false;
        };
        if rest.is_empty() || !is_target(lhs) {
            return false;
        }
        if let Some((symbol, ty, is_tls)) = self.global_for(name) {
            // Other code may replace the text, whose old value counts.
            if !rest.iter().all(is_pure)
                || ty != Some(HirType::String)
                || !self.is_replaced_global(name)
            {
                return false;
            }
            let (word, word_kind) = self.lower_text_parts(rest);
            let word_kind = self.emit_imm_vreg(word_kind as i64);
            let address = self.emit_global_addr(&symbol, is_tls);
            self.emit_call_with_args("aot_append_to_global", &[address, word, word_kind]);
            return true;
        }
        let Some((slot, Some(HirType::String))) = self.local_vars.get(name).cloned() else {
            return false;
        };
        if self.boxed_vars.contains(name) || self.param_names.contains(name) {
            return false;
        }
        if let [HirExpr::Literal(HirLiteral::String(text))] = rest
            && let [byte @ 1..=127] = text.as_bytes()
            && let Some(variable) = self.typed_variable(lhs)
        {
            let target = self.lower_expression(lhs);
            let character = self.emit_imm_vreg(i64::from(*byte));
            self.push_typed_element(variable, target, character, |ctx| {
                let literal = ctx.literal_address(text);
                let literal_kind = ctx.emit_imm_vreg(kind::LITERAL as i64);
                let longer =
                    ctx.call_for_word("aot_string_append", &[target, literal, literal_kind]);
                ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::StackSlot(slot),
                    src: MachineOperand::Register(MachineRegister::Virtual(longer)),
                });
            });
            return true;
        }
        let (word, word_kind) = self.lower_text_parts(rest);
        let word_kind = self.emit_imm_vreg(word_kind as i64);
        // Loaded after the operand, which may assign to the variable.
        let target = self.func.alloc_vreg();
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(target)),
            src: MachineOperand::StackSlot(slot),
        });
        let text = self.call_for_word("aot_string_append", &[target, word, word_kind]);
        self.emit(MachineInstruction::Move {
            dst: MachineOperand::StackSlot(slot),
            src: MachineOperand::Register(MachineRegister::Virtual(text)),
        });
        true
    }

    /// `target[index]` for an integer index. `None` leaves it to the general
    /// path.
    pub(super) fn try_lower_index_load(
        &mut self,
        target: &HirExpr,
        index: &HirExpr,
    ) -> Option<VirtualRegister> {
        if !self.counts_owners() || !self.is_int_word(index) {
            return None;
        }
        let element = self.index_elem_type(target, index);
        let load_form = match element {
            Some(HirType::Float | HirType::F64) => form::F64_BITS,
            Some(HirType::F32) => form::F32_BITS,
            Some(HirType::Bool | HirType::Char | HirType::String) => form::WORD,
            Some(ref ty) if is_word_int_type(ty) => form::INT,
            None | Some(HirType::Any) => form::UNTYPED,
            _ => form::HANDLE,
        };
        if let Some(place) = self.typed_place(target) {
            let array = self.lower_expression(place.root);
            let rows = place.rows.iter();
            let rows: Vec<_> = rows.map(|row| self.lower_expression(row)).collect();
            let position = self.lower_expression(index);
            let word = self.load_typed_element(place.variable, array, &rows, position, |ctx| {
                let word = if rows.is_empty() {
                    let load_form = ctx.emit_imm_vreg(load_form as i64);
                    ctx.call_for_word("aot_index_load", &[array, position, load_form])
                } else {
                    let mut indexes = rows.clone();
                    indexes.push(position);
                    ctx.load_at(array, &indexes, load_form)
                };
                ctx.emit_index_error_check_of(word);
                word
            });
            return Some(self.maybe_bitcast_index_float_result(target, index, word));
        }
        let place = matches!(target, HirExpr::Index(..) | HirExpr::MemberAccess(..))
            .then(|| self.place(target))
            .flatten();
        let mut temporary = None;
        let mut guards = Vec::new();
        let word = if let Some((root, mut steps)) = place
            && is_pure(index)
        {
            steps.push(PlaceStep::Element(index));
            let root = self.lower_root(root, &[], &mut guards);
            let [path, len] = self.lower_steps(&steps);
            let load_form = self.emit_imm_vreg(load_form as i64);
            self.call_for_word("aot_place_load", &[root, path, len, load_form])
        } else {
            let is_variable = matches!(target, HirExpr::LoadVar(_)) && is_pure(index);
            let container = if is_variable {
                self.lower_root(target, &[index], &mut guards)
            } else {
                self.lower_container(target)
            };
            if !is_variable && !self.is_borrow(target) && self.is_temporary(target, container) {
                temporary = Some(container);
            }
            let index = self.lower_expression(index);
            let load_form = self.emit_imm_vreg(load_form as i64);
            self.call_for_word("aot_index_load", &[container, index, load_form])
        };
        if let Some(container) = temporary {
            self.emit_call_with_args("aot_release_handle", &[container]);
        }
        self.end_guards(guards);
        self.emit_index_error_check_of(word);
        Some(self.maybe_bitcast_index_float_result(target, index, word))
    }
}

fn narrow_kind(ty: &HirType) -> Option<u64> {
    Some(match ty {
        HirType::U8 => kind::U8,
        HirType::U16 => kind::U16,
        HirType::U32 => kind::U32,
        HirType::I8 => kind::I8,
        HirType::I16 => kind::I16,
        HirType::I32 => kind::I32,
        _ => return None,
    })
}

/// How the word of an expression of this type is read. The kinds match what
/// the boxing functions make of the same types.
pub(in crate::backends::native) fn word_kind(ty: &HirType) -> Option<u64> {
    Some(match ty {
        // `aot_make_i64` makes an `Int`.
        HirType::Int | HirType::I64 => kind::INT,
        HirType::U64 => kind::U64,
        HirType::Bool => kind::BOOL,
        HirType::Char => kind::CHAR,
        _ => return narrow_kind(ty),
    })
}

/// How the word of a number of this type is read.
pub(super) fn number_kind(ty: &HirType) -> Option<u64> {
    match ty {
        HirType::F64 | HirType::Float => Some(kind::F64),
        HirType::F32 => Some(kind::F32),
        HirType::Bool | HirType::Char => None,
        _ => word_kind(ty),
    }
}

/// Whether evaluating `expr` twice, or later than written, cannot be observed.
pub(super) fn is_pure(expr: &HirExpr) -> bool {
    expr.is_repeatable()
}

/// Whether two expressions, which are repeatable, are written the same.
fn same_place(a: &HirExpr, b: &HirExpr) -> bool {
    match (a, b) {
        (HirExpr::This, HirExpr::This) => true,
        (HirExpr::LoadVar(a), HirExpr::LoadVar(b)) => a == b,
        (HirExpr::MemberAccess(a, x), HirExpr::MemberAccess(b, y)) => x == y && same_place(a, b),
        (HirExpr::Index(a, x), HirExpr::Index(b, y)) => {
            let same_key = match (&**x, &**y) {
                (
                    HirExpr::Literal(HirLiteral::String(x)),
                    HirExpr::Literal(HirLiteral::String(y)),
                ) => x == y,
                (HirExpr::Literal(HirLiteral::Int(x)), HirExpr::Literal(HirLiteral::Int(y))) => {
                    x == y
                }
                (HirExpr::LoadVar(x), HirExpr::LoadVar(y)) => x == y,
                _ => false,
            };
            same_key && same_place(a, b)
        }
        _ => false,
    }
}

/// Whether evaluating `expr` can raise an exception.
pub(super) fn may_throw(expr: &HirExpr) -> bool {
    !matches!(
        expr,
        HirExpr::Literal(_) | HirExpr::LoadVar(_) | HirExpr::This
    )
}
