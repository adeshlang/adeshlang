//! Register-promoted lowering for pure integer loops in the Adesh Native backend.
//!
//! Eliminates per-iteration `StackSlot` loads/stores for loop counters, bounds,
//! and accumulators in `for (i in start..end)` (including nested loops) and
//! `while` loops whose bodies operate exclusively on unboxed machine integers.
//!
//! Every promoted variable is loaded once into a `VirtualRegister` before the
//! loop, updated strictly in registers inside the loop, and written back once
//! to its `StackSlot` on loop exit.

use std::collections::{BTreeMap, HashMap, HashSet};

use adesh_codegen::machine_ir::{
    ConditionCode, MachineInstruction, MachineOperand, MachineRegister, VirtualRegister,
};

use crate::backends::native::lower::FunctionLoweringContext;
use crate::parsing::hir::{BinOp, HirExpr, HirLiteral, HirStmt, HirType, UnaryOp};

/// Cap promoted locals so every loop-carried variable stays in an x86_64 GPR
/// without triggering register-allocator spills.
const MAX_PROMOTED_VARS: usize = 8;

fn is_raw_float_size(ty: Option<&HirType>) -> Option<u8> {
    match ty {
        Some(HirType::Float | HirType::F64) => Some(8),
        Some(HirType::F32) => Some(4),
        _ => None,
    }
}

fn is_raw_int_type(ty: Option<&HirType>) -> bool {
    matches!(
        ty,
        Some(
            HirType::Int
                | HirType::I8
                | HirType::I16
                | HirType::I32
                | HirType::I64
                | HirType::U8
                | HirType::U16
                | HirType::U32
                | HirType::U64
        )
    )
}

fn extract_int_lit(lit: &HirLiteral) -> Option<i64> {
    match lit {
        HirLiteral::Int(n) => Some(*n),
        HirLiteral::I64(n) => Some(*n),
        HirLiteral::I32(n) => Some(*n as i64),
        HirLiteral::I16(n) => Some(*n as i64),
        HirLiteral::I8(n) => Some(*n as i64),
        HirLiteral::U64(n) => i64::try_from(*n).ok(),
        HirLiteral::U32(n) => Some(*n as i64),
        HirLiteral::U16(n) => Some(*n as i64),
        HirLiteral::U8(n) => Some(*n as i64),
        _ => None,
    }
}

struct Analyzer<'a, 'b> {
    ctx: &'a FunctionLoweringContext<'b>,
    /// Variables read or written inside the loop (excluding loop-local headers).
    /// Ordered: registers are numbered in this order.
    outer_vars: BTreeMap<String, i32>,
    /// Variables written inside the loop (must be flushed back on exit).
    written_vars: HashSet<String>,
    /// Induction variables introduced by `ForIn(Range)` inside the loop.
    loop_locals: HashSet<String>,
    /// The loop locals that a statement at this point can name.
    visible: HashSet<String>,
    /// Float variables promoted into FP registers, mapped to byte width (4 or 8).
    var_float_size: HashMap<String, u8>,
}

impl<'a, 'b> Analyzer<'a, 'b> {
    fn new(ctx: &'a FunctionLoweringContext<'b>) -> Self {
        Self {
            ctx,
            outer_vars: BTreeMap::new(),
            written_vars: HashSet::new(),
            loop_locals: HashSet::new(),
            visible: HashSet::new(),
            var_float_size: HashMap::new(),
        }
    }

    fn record_var(&mut self, name: &str, is_write: bool) -> bool {
        if self.loop_locals.contains(name) {
            if is_write {
                self.written_vars.insert(name.to_string());
            }
            return true;
        }
        if self.ctx.captured_vars.contains_key(name) || self.ctx.boxed_vars.contains(name) {
            return false;
        }
        let Some(&(slot, ref ty)) = self.ctx.local_vars.get(name) else {
            return false;
        };
        if let Some(fp_sz) = is_raw_float_size(ty.as_ref()) {
            self.var_float_size.insert(name.to_string(), fp_sz);
        } else if !is_raw_int_type(ty.as_ref()) {
            return false;
        }
        self.outer_vars.entry(name.to_string()).or_insert(slot);
        if self.outer_vars.len() + self.loop_locals.len() > MAX_PROMOTED_VARS {
            return false;
        }
        if is_write {
            self.written_vars.insert(name.to_string());
        }
        true
    }

    fn expr_float_size(&self, expr: &HirExpr) -> Option<u8> {
        match expr {
            HirExpr::Literal(HirLiteral::Float(_) | HirLiteral::F64(_)) => Some(8),
            HirExpr::Literal(HirLiteral::F32(_)) => Some(4),
            HirExpr::LoadVar(name) => self.var_float_size.get(name).copied(),
            HirExpr::UnaryOp(UnaryOp::Neg, inner) => self.expr_float_size(inner),
            HirExpr::BinaryOp(lhs, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div, rhs) => {
                self.expr_float_size(lhs).max(self.expr_float_size(rhs))
            }
            _ => None,
        }
    }

    /// Whether `expr` is a full-width unsigned integer, for which signed
    /// comparisons, shifts and conversions are wrong.
    fn is_u64(&self, expr: &HirExpr) -> bool {
        self.expr_float_size(expr).is_none()
            && matches!(self.ctx.int_result_type(expr, expr), HirType::U64)
    }

    /// Whether the emitter computes a value of `size` (`None` for integers) for
    /// `expr`, without having to convert between `f32` and `f64`.
    fn fits_format(&self, expr: &HirExpr, size: Option<u8>) -> bool {
        match (self.expr_float_size(expr), size) {
            (None, None) => true,
            (None, Some(_)) => !self.is_u64(expr),
            (from, to) => from == to,
        }
    }

    fn check_expr(&mut self, expr: &HirExpr) -> bool {
        match expr {
            HirExpr::Literal(lit) => {
                extract_int_lit(lit).is_some()
                    || matches!(
                        lit,
                        HirLiteral::Float(_) | HirLiteral::F64(_) | HirLiteral::F32(_)
                    )
            }
            HirExpr::LoadVar(name) => self.record_var(name, false),
            HirExpr::UnaryOp(UnaryOp::Neg, inner) => self.check_expr(inner),
            HirExpr::UnaryOp(UnaryOp::BitNot | UnaryOp::Not, inner) => {
                self.check_expr(inner) && self.expr_float_size(inner).is_none()
            }
            HirExpr::BinaryOp(lhs, op, rhs) => {
                if !self.check_expr(lhs) || !self.check_expr(rhs) {
                    return false;
                }
                let size = self.expr_float_size(lhs).max(self.expr_float_size(rhs));
                if !self.fits_format(lhs, size) || !self.fits_format(rhs, size) {
                    return false;
                }
                let unsigned = self.is_u64(lhs) || self.is_u64(rhs);
                match op {
                    BinOp::Add | BinOp::Sub | BinOp::Mul => true,
                    BinOp::Div => size.is_some(),
                    // Float equality also has to look at the parity flag.
                    BinOp::Eq | BinOp::StrictEq | BinOp::Ne | BinOp::StrictNe => size.is_none(),
                    BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => !unsigned,
                    BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::ShiftLeft => {
                        size.is_none()
                    }
                    BinOp::ShiftRight => size.is_none() && !unsigned,
                    _ => false,
                }
            }
            _ => false,
        }
    }

    fn check_assign(&mut self, name: &str, value: &HirExpr) -> bool {
        self.record_var(name, true)
            && self.check_expr(value)
            && self.fits_format(value, self.var_float_size.get(name).copied())
    }

    fn check_range(&mut self, start: &HirExpr, end: &HirExpr) -> bool {
        [start, end]
            .into_iter()
            .all(|e| self.check_expr(e) && self.fits_format(e, None) && !self.is_u64(e))
    }

    fn check_condition(&mut self, cond: &HirExpr) -> bool {
        self.check_expr(cond) && self.expr_float_size(cond).is_none()
    }

    /// Whether a declaration of `name` hides nothing. The emitter keeps one
    /// register for each name.
    fn is_new_name(&self, name: &str) -> bool {
        !self.visible.contains(name)
            && !self.ctx.local_vars.contains_key(name)
            && !self.ctx.captured_vars.contains_key(name)
            && !self.ctx.boxed_vars.contains(name)
    }

    /// Check the body of a `for` loop over `var`, which must not assign it.
    fn check_for_body(&mut self, var: &str, body: &HirStmt) -> bool {
        self.written_vars.remove(var);
        self.visible.insert(var.to_string());
        let ok = self.check_stmt(body) && !self.written_vars.contains(var);
        self.visible.remove(var);
        ok
    }

    fn check_stmt(&mut self, stmt: &HirStmt) -> bool {
        match stmt {
            HirStmt::Block(stmts) => {
                let visible = self.visible.clone();
                let ok = stmts.iter().all(|s| self.check_stmt(s));
                self.visible = visible;
                ok
            }
            HirStmt::Let {
                name,
                ty,
                init: Some(value),
                ..
            } => {
                if !self.check_expr(value) {
                    return false;
                }
                if !self.is_new_name(name) {
                    return false;
                }
                // The emitter picks the register from the value.
                let size = self.expr_float_size(value);
                let supported = match ty {
                    Some(ty) if size.is_some() => is_raw_float_size(Some(ty)) == size,
                    Some(HirType::U64) => false,
                    Some(ty) => is_raw_int_type(Some(ty)),
                    None => !self.is_u64(value),
                };
                let known = self.loop_locals.contains(name);
                if !supported || (known && self.var_float_size.get(name).copied() != size) {
                    return false;
                }
                if let Some(size) = size {
                    self.var_float_size.insert(name.clone(), size);
                }
                self.loop_locals.insert(name.clone());
                if self.outer_vars.len() + self.loop_locals.len() > MAX_PROMOTED_VARS {
                    return false;
                }
                self.visible.insert(name.clone());
                self.check_assign(name, value)
            }
            HirStmt::Assign {
                target: HirExpr::LoadVar(name),
                value,
                ..
            } => self.check_assign(name, value),
            HirStmt::Expr(HirExpr::StoreVar(name, value)) => self.check_assign(name, value),
            HirStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                self.check_condition(cond)
                    && self.check_stmt(then_branch)
                    && else_branch.as_ref().is_none_or(|e| self.check_stmt(e))
            }
            HirStmt::While { cond, body } => self.check_condition(cond) && self.check_stmt(body),
            HirStmt::ForIn { var, iter, body } => {
                let HirExpr::Range(start, end, _) = iter else {
                    return false;
                };
                if !self.check_range(start, end) {
                    return false;
                }
                if !self.is_new_name(var) || self.var_float_size.contains_key(var) {
                    return false;
                }
                self.loop_locals.insert(var.clone());
                if self.outer_vars.len() + self.loop_locals.len() > MAX_PROMOTED_VARS {
                    return false;
                }
                self.check_for_body(var, body)
            }
            HirStmt::Break | HirStmt::Continue => true,
            _ => false,
        }
    }
}

struct Emitter<'a, 'b> {
    ctx: &'a mut FunctionLoweringContext<'b>,
    regs: HashMap<String, VirtualRegister>,
    var_float_size: HashMap<String, u8>,
    loops: Vec<(String, String)>, // (step_label, end_label)
}

/// Whether `cond` evaluates to exactly 0 or 1.
fn is_flag(cond: &HirExpr) -> bool {
    match cond {
        HirExpr::BinaryOp(_, op, _) => cmp_cc(*op).is_some(),
        HirExpr::UnaryOp(UnaryOp::Not, _) => true,
        _ => false,
    }
}

fn is_branchless_if_stmt(
    cond: &HirExpr,
    then_branch: &HirStmt,
    else_branch: &Option<Box<HirStmt>>,
) -> bool {
    if else_branch.is_some() || !is_flag(cond) {
        return false;
    }
    let single = match then_branch {
        HirStmt::Block(stmts) if stmts.len() == 1 => &stmts[0],
        HirStmt::Block(_) => return false,
        other => other,
    };
    let (target_name, value) = match single {
        HirStmt::Assign {
            target: HirExpr::LoadVar(name),
            value,
            ..
        } => (name, value),
        HirStmt::Expr(HirExpr::StoreVar(name, value)) => (name, value.as_ref()),
        _ => return false,
    };
    let HirExpr::BinaryOp(lhs, op @ (BinOp::Add | BinOp::Sub), rhs) = value else {
        return false;
    };
    match (lhs.as_ref(), rhs.as_ref()) {
        (HirExpr::LoadVar(n), HirExpr::Literal(lit))
            if n == target_name && extract_int_lit(lit) == Some(1) =>
        {
            true
        }
        (HirExpr::Literal(lit), HirExpr::LoadVar(n))
            if n == target_name && *op == BinOp::Add && extract_int_lit(lit) == Some(1) =>
        {
            true
        }
        _ => false,
    }
}

fn is_unrollable_body(stmt: &HirStmt, remaining_budget: &mut usize) -> bool {
    if *remaining_budget == 0 {
        return false;
    }
    match stmt {
        HirStmt::Block(stmts) => stmts
            .iter()
            .all(|s| is_unrollable_body(s, remaining_budget)),
        HirStmt::Assign { .. } | HirStmt::Expr(_) => {
            *remaining_budget = remaining_budget.saturating_sub(1);
            true
        }
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
        } if is_branchless_if_stmt(cond, then_branch, else_branch) => {
            *remaining_budget = remaining_budget.saturating_sub(1);
            true
        }
        _ => false,
    }
}

fn expr_reads_var(expr: &HirExpr, name: &str) -> bool {
    match expr {
        HirExpr::LoadVar(n) => n == name,
        HirExpr::UnaryOp(_, inner) => expr_reads_var(inner, name),
        HirExpr::BinaryOp(l, _, r) => expr_reads_var(l, name) || expr_reads_var(r, name),
        HirExpr::StoreVar(n, v) => n == name || expr_reads_var(v, name),
        _ => false,
    }
}

/// Whether evaluating `expr` might assign a variable.
fn may_assign(expr: &HirExpr) -> bool {
    match expr {
        HirExpr::Literal(_) | HirExpr::LoadVar(_) => false,
        HirExpr::UnaryOp(_, inner) | HirExpr::MemberAccess(inner, _) => may_assign(inner),
        HirExpr::BinaryOp(a, _, b) | HirExpr::Index(a, b) => may_assign(a) || may_assign(b),
        HirExpr::Call(callee, args, _) => may_assign(callee) || args.iter().any(may_assign),
        HirExpr::MethodCall(target, _, args) => may_assign(target) || args.iter().any(may_assign),
        _ => true,
    }
}

/// Whether `stmt` might assign the variable `name`.
pub fn may_assign_var(stmt: &HirStmt, name: &str) -> bool {
    match stmt {
        HirStmt::Block(stmts) => stmts.iter().any(|s| may_assign_var(s, name)),
        HirStmt::Let { init, .. } => init.as_ref().is_some_and(may_assign),
        HirStmt::Assign { target, value, .. } => {
            matches!(target, HirExpr::LoadVar(n) if n == name)
                || may_assign(target)
                || may_assign(value)
        }
        HirStmt::Expr(HirExpr::StoreVar(n, value)) => n == name || may_assign(value),
        HirStmt::Expr(expr) => may_assign(expr),
        HirStmt::If {
            cond,
            then_branch,
            else_branch,
        } => {
            may_assign(cond)
                || may_assign_var(then_branch, name)
                || else_branch
                    .as_ref()
                    .is_some_and(|e| may_assign_var(e, name))
        }
        HirStmt::While { cond, body } => may_assign(cond) || may_assign_var(body, name),
        HirStmt::ForIn { iter, body, .. } => may_assign(iter) || may_assign_var(body, name),
        HirStmt::Return(value) => value.as_ref().is_some_and(may_assign),
        HirStmt::Break | HirStmt::Continue => false,
        _ => true,
    }
}

fn stmt_mutates_var_or_has_flow(stmt: &HirStmt, name: &str) -> bool {
    match stmt {
        HirStmt::Block(stmts) => stmts.iter().any(|s| stmt_mutates_var_or_has_flow(s, name)),
        HirStmt::Assign {
            target: HirExpr::LoadVar(n),
            ..
        }
        | HirStmt::Expr(HirExpr::StoreVar(n, _)) => n == name,
        HirStmt::If {
            then_branch,
            else_branch,
            ..
        } => {
            stmt_mutates_var_or_has_flow(then_branch, name)
                || else_branch
                    .as_ref()
                    .is_some_and(|e| stmt_mutates_var_or_has_flow(e, name))
        }
        HirStmt::Break | HirStmt::Continue | HirStmt::While { .. } | HirStmt::ForIn { .. } => true,
        // Its arms can be blocks.
        HirStmt::Expr(HirExpr::Match(..)) => true,
        _ => false,
    }
}

/// Associative/commutative reduction descriptor for breaking loop-carried
/// serial dependency chains via multiple independent accumulator registers.
struct ReductionSpec {
    acc_name: String,
    op: BinOp,
    identity: i64,
}

fn detect_reduction(body: &HirStmt, counter_var: &str) -> Option<ReductionSpec> {
    let single = match body {
        HirStmt::Block(stmts) if stmts.len() == 1 => &stmts[0],
        HirStmt::Block(_) => return None,
        other => other,
    };

    // Case 1: branchless `if (cond) { acc = acc +/- 1; }`
    if let HirStmt::If {
        cond,
        then_branch,
        else_branch,
    } = single
        && is_branchless_if_stmt(cond, then_branch, else_branch)
    {
        let inner = match &**then_branch {
            HirStmt::Block(stmts) if stmts.len() == 1 => &stmts[0],
            other => other,
        };
        let target_name = match inner {
            HirStmt::Assign {
                target: HirExpr::LoadVar(n),
                ..
            }
            | HirStmt::Expr(HirExpr::StoreVar(n, _)) => n,
            _ => return None,
        };
        if target_name == counter_var || expr_reads_var(cond, target_name) {
            return None;
        }
        // Both `acc += cond` and `acc -= cond` accumulate cleanly across lanes
        // initialized to 0 and combined with `Add`!
        return Some(ReductionSpec {
            acc_name: target_name.clone(),
            op: BinOp::Add,
            identity: 0,
        });
    }

    // Case 2: direct `acc = acc op rhs` or `acc = rhs op acc`
    let (target_name, value) = match single {
        HirStmt::Assign {
            target: HirExpr::LoadVar(n),
            value,
            ..
        } => (n, value),
        HirStmt::Expr(HirExpr::StoreVar(n, value)) => (n, value.as_ref()),
        _ => return None,
    };
    if target_name == counter_var {
        return None;
    }
    let HirExpr::BinaryOp(lhs, op, rhs) = value else {
        return None;
    };
    let identity = match op {
        BinOp::Add | BinOp::BitXor | BinOp::BitOr => 0i64,
        BinOp::BitAnd => -1i64,
        BinOp::Mul => 1i64,
        _ => return None,
    };
    let other = match (lhs.as_ref(), rhs.as_ref()) {
        (HirExpr::LoadVar(n), o) if n == target_name => o,
        (o, HirExpr::LoadVar(n)) if n == target_name => o,
        _ => return None,
    };
    if expr_reads_var(other, target_name) {
        return None;
    }
    Some(ReductionSpec {
        acc_name: target_name.clone(),
        op: *op,
        identity,
    })
}

/// Add the variables that `expr` reads. False if it may do more than compute
/// a value from variables and literals.
fn collect_vars<'a>(expr: &'a HirExpr, vars: &mut Vec<&'a str>) -> bool {
    match expr {
        HirExpr::Literal(_) => true,
        HirExpr::LoadVar(name) => {
            vars.push(name);
            true
        }
        HirExpr::UnaryOp(_, inner) => collect_vars(inner, vars),
        HirExpr::BinaryOp(lhs, _, rhs) => collect_vars(lhs, vars) && collect_vars(rhs, vars),
        _ => false,
    }
}

/// Match canonical counted while loop:
/// `while (j < end) { body...; j = j + 1; }` (or `<=`).
fn match_counted_while<'a>(
    cond: &'a HirExpr,
    body: &'a HirStmt,
) -> Option<(&'a str, &'a HirExpr, bool, HirStmt)> {
    let HirExpr::BinaryOp(lhs, op @ (BinOp::Lt | BinOp::Le), rhs) = cond else {
        return None;
    };
    let HirExpr::LoadVar(var_name) = lhs.as_ref() else {
        return None;
    };
    if expr_reads_var(rhs, var_name) {
        return None;
    }
    let HirStmt::Block(stmts) = body else {
        return None;
    };
    if stmts.len() < 2 {
        return None;
    }
    let last = stmts.last()?;
    let inc_ok = match last {
        HirStmt::Assign {
            target: HirExpr::LoadVar(n),
            value: HirExpr::BinaryOp(bl, BinOp::Add, br),
            ..
        } if n == var_name => match (bl.as_ref(), br.as_ref()) {
            (HirExpr::LoadVar(v), HirExpr::Literal(lit))
                if v == var_name && extract_int_lit(lit) == Some(1) =>
            {
                true
            }
            (HirExpr::Literal(lit), HirExpr::LoadVar(v))
                if v == var_name && extract_int_lit(lit) == Some(1) =>
            {
                true
            }
            _ => false,
        },
        HirStmt::Expr(HirExpr::StoreVar(n, val)) if n == var_name => {
            if let HirExpr::BinaryOp(bl, BinOp::Add, br) = val.as_ref() {
                match (bl.as_ref(), br.as_ref()) {
                    (HirExpr::LoadVar(v), HirExpr::Literal(lit))
                        if v == var_name && extract_int_lit(lit) == Some(1) =>
                    {
                        true
                    }
                    (HirExpr::Literal(lit), HirExpr::LoadVar(v))
                        if v == var_name && extract_int_lit(lit) == Some(1) =>
                    {
                        true
                    }
                    _ => false,
                }
            } else {
                false
            }
        }
        _ => false,
    };
    if !inc_ok {
        return None;
    }
    // The bound is evaluated once, so nothing it reads may change.
    let mut bound_vars = Vec::new();
    if !collect_vars(rhs, &mut bound_vars) {
        return None;
    }
    let prefix = &stmts[..stmts.len() - 1];
    for s in prefix {
        if stmt_mutates_var_or_has_flow(s, var_name) {
            return None;
        }
        if bound_vars
            .iter()
            .any(|bound_var| stmt_mutates_var_or_has_flow(s, bound_var))
        {
            return None;
        }
    }
    let inner_body = if prefix.len() == 1 {
        prefix[0].clone()
    } else {
        HirStmt::Block(prefix.to_vec())
    };
    Some((
        var_name.as_str(),
        rhs.as_ref(),
        *op == BinOp::Le,
        inner_body,
    ))
}

fn emit_reduce_op(
    ctx: &mut FunctionLoweringContext<'_>,
    op: BinOp,
    dst: VirtualRegister,
    src: VirtualRegister,
) {
    let d = MachineOperand::Register(MachineRegister::Virtual(dst));
    let s = MachineOperand::Register(MachineRegister::Virtual(src));
    let inst = match op {
        BinOp::Add => MachineInstruction::Add { dst: d, src: s },
        BinOp::BitXor => MachineInstruction::Xor { dst: d, src: s },
        BinOp::BitAnd => MachineInstruction::And { dst: d, src: s },
        BinOp::BitOr => MachineInstruction::Or { dst: d, src: s },
        BinOp::Mul => MachineInstruction::Mul { dst: d, src: s },
        _ => unreachable!("checked reduction op"),
    };
    ctx.emit(inst);
}

fn unroll_factor_for_opt_level() -> usize {
    if let Some(requested) = std::env::var_os("ADESH_LOOP_UNROLL_FACTOR")
        .and_then(|value| value.to_str().and_then(|value| value.parse::<usize>().ok()))
    {
        return normalize_unroll_factor(requested);
    }

    match adesh_codegen::opt::OptLevel::jit_default() {
        adesh_codegen::opt::OptLevel::O3 => 4,
        adesh_codegen::opt::OptLevel::O2 => 4,
        _ => 1,
    }
}

fn normalize_unroll_factor(requested: usize) -> usize {
    match requested {
        2 => 2,
        4 => 4,
        8 => 8,
        _ => 1,
    }
}

fn select_unroll_factor(
    body: &HirStmt,
    reduction: Option<&ReductionSpec>,
    vreg_count: usize,
) -> usize {
    let requested = unroll_factor_for_opt_level();
    if requested <= 1 {
        return 1;
    }

    let mut budget = 8usize;
    let body_is_small = is_unrollable_body(body, &mut budget) && budget >= 2;
    let mut factor = if body_is_small {
        requested
    } else {
        requested.min(2)
    };

    // A reduction has an explicit combine tree, so it can tolerate the
    // additional accumulator lanes. Non-reductions retain a tighter pressure
    // cap unless their body is very small.
    if reduction.is_none() && !body_is_small {
        factor = factor.min(2);
    }
    if vreg_count > 48 {
        factor = factor.min(2);
    } else if vreg_count > 32 {
        factor = factor.min(4);
    }
    factor
}

impl<'a, 'b> Emitter<'a, 'b> {
    fn expr_float_size(&self, expr: &HirExpr) -> Option<u8> {
        match expr {
            HirExpr::Literal(HirLiteral::Float(_) | HirLiteral::F64(_)) => Some(8),
            HirExpr::Literal(HirLiteral::F32(_)) => Some(4),
            HirExpr::LoadVar(name) => self.var_float_size.get(name).copied(),
            HirExpr::UnaryOp(UnaryOp::Neg, inner) => self.expr_float_size(inner),
            HirExpr::BinaryOp(lhs, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div, rhs) => {
                self.expr_float_size(lhs).max(self.expr_float_size(rhs))
            }
            _ => None,
        }
    }

    /// Emit `lhs op rhs` for two floats and return the condition under which it
    /// holds. The operands of `<` and `<=` change places, because only "above"
    /// is false when one of them is NaN.
    fn emit_float_compare(
        &mut self,
        op: BinOp,
        lhs: &HirExpr,
        rhs: &HirExpr,
        size: u8,
    ) -> ConditionCode {
        let l = self.emit_float_expr(lhs, size);
        let r = self.emit_float_expr(rhs, size);
        let (l, r, cc) = match op {
            BinOp::Lt => (r, l, ConditionCode::Above),
            BinOp::Le => (r, l, ConditionCode::AboveOrEqual),
            BinOp::Gt => (l, r, ConditionCode::Above),
            BinOp::Ge => (l, r, ConditionCode::AboveOrEqual),
            _ => unreachable!("checked float comparison"),
        };
        self.ctx.emit(MachineInstruction::FCmp {
            lhs: MachineOperand::Register(MachineRegister::Virtual(l)),
            rhs: MachineOperand::Register(MachineRegister::Virtual(r)),
            size,
        });
        cc
    }

    fn emit_float_expr(&mut self, expr: &HirExpr, size: u8) -> VirtualRegister {
        if self.expr_float_size(expr).is_none() && !matches!(expr, HirExpr::Literal(_)) {
            // Integer arithmetic is exact and checked before it is converted.
            let value = self.emit_readonly_reg(expr);
            let r = self.ctx.func.alloc_fp_vreg();
            if size == 4 {
                self.ctx.func.set_vreg_width(r, 4);
            }
            self.ctx.emit(MachineInstruction::FCvtIntToFloat {
                dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                src: MachineOperand::Register(MachineRegister::Virtual(value)),
                is_f64: size == 8,
                is_signed: true,
            });
            return r;
        }
        match expr {
            HirExpr::Literal(HirLiteral::Float(f) | HirLiteral::F64(f)) => {
                let r = self.ctx.func.alloc_fp_vreg();
                self.ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                    src: MachineOperand::FloatImmediate(*f),
                });
                r
            }
            HirExpr::Literal(HirLiteral::F32(f)) => {
                let r = self.ctx.func.alloc_fp_vreg();
                self.ctx.func.set_vreg_width(r, 4);
                self.ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                    src: MachineOperand::Immediate(f.to_bits() as u32 as i64),
                });
                r
            }
            HirExpr::Literal(lit) => {
                let val = extract_int_lit(lit).expect("checked int literal");
                let r = self.ctx.func.alloc_fp_vreg();
                if size == 4 {
                    self.ctx.func.set_vreg_width(r, 4);
                    self.ctx.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                        src: MachineOperand::Immediate((val as f32).to_bits() as u32 as i64),
                    });
                } else {
                    self.ctx.emit(MachineInstruction::Move {
                        dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                        src: MachineOperand::FloatImmediate(val as f64),
                    });
                }
                r
            }
            HirExpr::LoadVar(name) => {
                let src = *self.regs.get(name).expect("checked var");
                let r = self.ctx.func.alloc_fp_vreg();
                if size == 4 {
                    self.ctx.func.set_vreg_width(r, 4);
                }
                self.ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                    src: MachineOperand::Register(MachineRegister::Virtual(src)),
                });
                r
            }
            HirExpr::UnaryOp(UnaryOp::Neg, inner) => {
                let s = self.emit_float_expr(inner, size);
                let r = self.ctx.func.alloc_fp_vreg();
                if size == 4 {
                    self.ctx.func.set_vreg_width(r, 4);
                }
                self.ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                    src: MachineOperand::Register(MachineRegister::Virtual(s)),
                });
                self.ctx.emit(MachineInstruction::FNeg {
                    dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                    size,
                });
                r
            }
            HirExpr::BinaryOp(lhs, op, rhs) => {
                let l = self.emit_float_expr(lhs, size);
                let r = self.emit_float_expr(rhs, size);
                let dst = MachineOperand::Register(MachineRegister::Virtual(l));
                let src = MachineOperand::Register(MachineRegister::Virtual(r));
                let inst = match op {
                    BinOp::Add => MachineInstruction::FAdd { dst, src, size },
                    BinOp::Sub => MachineInstruction::FSub { dst, src, size },
                    BinOp::Mul => MachineInstruction::FMul { dst, src, size },
                    BinOp::Div => MachineInstruction::FDiv { dst, src, size },
                    _ => unreachable!("checked float op"),
                };
                self.ctx.emit(inst);
                l
            }
            _ => unreachable!("checked float expr"),
        }
    }

    fn emit_expr(&mut self, expr: &HirExpr) -> VirtualRegister {
        match expr {
            HirExpr::Literal(lit) => {
                let val = extract_int_lit(lit).expect("checked literal");
                let r = self.ctx.func.alloc_vreg();
                self.ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                    src: MachineOperand::Immediate(val),
                });
                r
            }
            HirExpr::LoadVar(name) => {
                let src = *self.regs.get(name).expect("checked var");
                let r = self.ctx.func.alloc_vreg();
                self.ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                    src: MachineOperand::Register(MachineRegister::Virtual(src)),
                });
                r
            }
            HirExpr::UnaryOp(op, inner) => {
                let r = self.emit_expr(inner);
                match op {
                    UnaryOp::Neg => {
                        // `emit_expr` returned a fresh register.
                        let ty = self.ctx.int_result_type(inner, inner);
                        self.ctx.emit_int_neg(r, &ty);
                        r
                    }
                    UnaryOp::BitNot => {
                        self.ctx.emit(MachineInstruction::Xor {
                            dst: MachineOperand::Register(MachineRegister::Virtual(r)),
                            src: MachineOperand::Immediate(-1),
                        });
                        let ty = self.ctx.int_result_type(inner, inner);
                        self.ctx.emit_wrap(r, &ty);
                        r
                    }
                    UnaryOp::Not => {
                        let src = self.emit_readonly_reg(inner);
                        let out = self.ctx.func.alloc_vreg();
                        self.ctx.emit(MachineInstruction::Compare {
                            lhs: MachineOperand::Register(MachineRegister::Virtual(src)),
                            rhs: MachineOperand::Immediate(0),
                        });
                        self.ctx.emit(MachineInstruction::SetCc {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                            cc: ConditionCode::Equal,
                        });
                        out
                    }
                    _ => unreachable!("checked unary op"),
                }
            }
            HirExpr::BinaryOp(lhs, op, rhs) => {
                if let Some(cc) = cmp_cc(*op) {
                    if let Some(fp_sz) = self.expr_float_size(lhs).max(self.expr_float_size(rhs)) {
                        let out = self.ctx.func.alloc_vreg();
                        let cc = self.emit_float_compare(*op, lhs, rhs, fp_sz);
                        self.ctx.emit(MachineInstruction::SetCc {
                            dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                            cc,
                        });
                        return out;
                    }
                    let l = self.emit_readonly_reg(lhs);
                    let r_op = self.emit_rhs_op(rhs);
                    let out = self.ctx.func.alloc_vreg();
                    self.ctx.emit(MachineInstruction::Compare {
                        lhs: MachineOperand::Register(MachineRegister::Virtual(l)),
                        rhs: r_op,
                    });
                    self.ctx.emit(MachineInstruction::SetCc {
                        dst: MachineOperand::Register(MachineRegister::Virtual(out)),
                        cc,
                    });
                    return out;
                }
                let l = self.emit_expr(lhs);
                let r_op = self.emit_rhs_op(rhs);
                if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul) {
                    let ty = self.ctx.int_result_type(lhs, rhs);
                    self.ctx.emit_int_arith(*op, l, r_op, &ty);
                    return l;
                }
                if matches!(op, BinOp::ShiftLeft | BinOp::ShiftRight) {
                    let ty = self.ctx.int_result_type(lhs, lhs);
                    self.ctx.emit_int_shift(op, l, (rhs, r_op), &ty);
                    return l;
                }
                let dst = MachineOperand::Register(MachineRegister::Virtual(l));
                let inst = match op {
                    BinOp::BitAnd => MachineInstruction::And { dst, src: r_op },
                    BinOp::BitOr => MachineInstruction::Or { dst, src: r_op },
                    BinOp::BitXor => MachineInstruction::Xor { dst, src: r_op },
                    _ => unreachable!("checked binary op"),
                };
                self.ctx.emit(inst);
                l
            }
            _ => unreachable!("checked expr"),
        }
    }

    /// Return a register holding `expr` WITHOUT copying if it is already a
    /// promoted local variable (safe only for non-mutating reads like `Compare`).
    fn emit_readonly_reg(&mut self, expr: &HirExpr) -> VirtualRegister {
        if let HirExpr::LoadVar(name) = expr
            && let Some(&r) = self.regs.get(name)
        {
            return r;
        }
        self.emit_expr(expr)
    }

    fn emit_rhs_op(&mut self, expr: &HirExpr) -> MachineOperand {
        if let HirExpr::Literal(lit) = expr
            && let Some(val) = extract_int_lit(lit)
            && i32::try_from(val).is_ok()
        {
            return MachineOperand::Immediate(val);
        }
        if let HirExpr::LoadVar(name) = expr
            && let Some(&r) = self.regs.get(name)
        {
            return MachineOperand::Register(MachineRegister::Virtual(r));
        }
        let r = self.emit_expr(expr);
        MachineOperand::Register(MachineRegister::Virtual(r))
    }

    /// Emit `if (cond) goto true_target` using fused `Compare` + `BranchCc`.
    fn emit_branch_if_true(&mut self, cond: &HirExpr, true_target: &str) {
        if let HirExpr::BinaryOp(lhs, op, rhs) = cond
            && let Some(cc) = cmp_cc(*op)
        {
            if let Some(fp_sz) = self.expr_float_size(lhs).max(self.expr_float_size(rhs)) {
                let cc = self.emit_float_compare(*op, lhs, rhs, fp_sz);
                self.ctx.emit(MachineInstruction::BranchCc {
                    cc,
                    target: true_target.to_string(),
                });
                return;
            }
            let l = self.emit_readonly_reg(lhs);
            let r_op = self.emit_rhs_op(rhs);
            self.ctx.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(l)),
                rhs: r_op,
            });
            self.ctx.emit(MachineInstruction::BranchCc {
                cc,
                target: true_target.to_string(),
            });
            return;
        }
        let c = self.emit_readonly_reg(cond);
        self.ctx.emit(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(c)),
            rhs: MachineOperand::Immediate(0),
        });
        self.ctx.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::NotEqual,
            target: true_target.to_string(),
        });
    }

    /// Lower single-statement `if (cond) { acc = acc +/- 1; }` without a branch:
    /// `cmp; setcc tmp; add/sub acc, tmp`.
    fn try_emit_branchless_if(&mut self, cond: &HirExpr, then_branch: &HirStmt) -> bool {
        let single = match then_branch {
            HirStmt::Block(stmts) if stmts.len() == 1 => &stmts[0],
            HirStmt::Block(_) => return false,
            other => other,
        };
        let (target_name, value) = match single {
            HirStmt::Assign {
                target: HirExpr::LoadVar(name),
                value,
                ..
            } => (name, value),
            HirStmt::Expr(HirExpr::StoreVar(name, value)) => (name, value.as_ref()),
            _ => return false,
        };
        if !is_flag(cond) || self.var_float_size.contains_key(target_name) {
            return false;
        }
        let Some(&dst) = self.regs.get(target_name) else {
            return false;
        };
        let HirExpr::BinaryOp(lhs, op @ (BinOp::Add | BinOp::Sub), rhs) = value else {
            return false;
        };
        let (is_inc, ok) = match (lhs.as_ref(), rhs.as_ref()) {
            (HirExpr::LoadVar(n), HirExpr::Literal(lit))
                if n == target_name && extract_int_lit(lit) == Some(1) =>
            {
                (*op == BinOp::Add, true)
            }
            (HirExpr::Literal(lit), HirExpr::LoadVar(n))
                if n == target_name && *op == BinOp::Add && extract_int_lit(lit) == Some(1) =>
            {
                (true, true)
            }
            _ => (false, false),
        };
        if !ok {
            return false;
        }
        if !self.ctx.promoted_slots.is_empty() {
            return false;
        }
        let flag_reg = self.emit_expr(cond);
        let s = MachineOperand::Register(MachineRegister::Virtual(flag_reg));
        let op = if is_inc { BinOp::Add } else { BinOp::Sub };
        let ty = self.ctx.int_result_type(lhs, rhs);
        self.ctx.emit_int_arith(op, dst, s, &ty);
        true
    }

    /// Emit `if (!cond) goto false_target` using fused `Compare` + `BranchCc`.
    fn emit_branch_if_false(&mut self, cond: &HirExpr, false_target: &str) {
        if let HirExpr::BinaryOp(lhs, op, rhs) = cond
            && let Some(cc) = cmp_cc(*op)
        {
            if let Some(fp_sz) = self.expr_float_size(lhs).max(self.expr_float_size(rhs)) {
                let cc = self.emit_float_compare(*op, lhs, rhs, fp_sz);
                self.ctx.emit(MachineInstruction::BranchCc {
                    cc: invert_cc(cc),
                    target: false_target.to_string(),
                });
                return;
            }
            let l = self.emit_readonly_reg(lhs);
            let r_op = self.emit_rhs_op(rhs);
            self.ctx.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(l)),
                rhs: r_op,
            });
            self.ctx.emit(MachineInstruction::BranchCc {
                cc: invert_cc(cc),
                target: false_target.to_string(),
            });
            return;
        }
        let c = self.emit_readonly_reg(cond);
        self.ctx.emit(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(c)),
            rhs: MachineOperand::Immediate(0),
        });
        self.ctx.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::Equal,
            target: false_target.to_string(),
        });
    }

    fn emit_assign_into(&mut self, dst: VirtualRegister, value: &HirExpr) {
        if self.ctx.func.vreg_class(dst) == adesh_codegen::machine_ir::RegisterClass::Float {
            let fp_sz = self.ctx.func.vreg_width(dst, 8);
            let r = self.emit_float_expr(value, fp_sz);
            if r != dst {
                self.ctx.emit(MachineInstruction::Move {
                    dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                    src: MachineOperand::Register(MachineRegister::Virtual(r)),
                });
            }
            return;
        }
        // Fast in-place update: `dst = dst op rhs` (or `dst = lhs op dst` for
        // commutative ops) directly in the promoted register!
        if let HirExpr::BinaryOp(lhs, op, rhs) = value
            && matches!(
                op,
                BinOp::Add
                    | BinOp::Sub
                    | BinOp::Mul
                    | BinOp::BitAnd
                    | BinOp::BitOr
                    | BinOp::BitXor
                    | BinOp::ShiftLeft
                    | BinOp::ShiftRight
            )
            // A handler must see the variable's old value after an overflow,
            // so then the new one is computed on the side.
            && self.ctx.promoted_slots.is_empty()
        {
            let is_commutative = matches!(
                op,
                BinOp::Add | BinOp::Mul | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor
            );
            let rhs_operand = if let HirExpr::LoadVar(lhs_name) = lhs.as_ref()
                && self.regs.get(lhs_name).copied() == Some(dst)
            {
                Some(self.emit_rhs_op(rhs))
            } else if is_commutative
                && let HirExpr::LoadVar(rhs_name) = rhs.as_ref()
                && self.regs.get(rhs_name).copied() == Some(dst)
            {
                Some(self.emit_rhs_op(lhs))
            } else {
                None
            };
            if let Some(r_op) = rhs_operand {
                if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul) {
                    let ty = self.ctx.int_result_type(lhs, rhs);
                    self.ctx.emit_int_arith(*op, dst, r_op, &ty);
                    return;
                }
                if matches!(op, BinOp::ShiftLeft | BinOp::ShiftRight) {
                    let ty = self.ctx.int_result_type(lhs, lhs);
                    self.ctx.emit_int_shift(op, dst, (rhs, r_op), &ty);
                    return;
                }
                let d = MachineOperand::Register(MachineRegister::Virtual(dst));
                let inst = match op {
                    BinOp::BitAnd => MachineInstruction::And { dst: d, src: r_op },
                    BinOp::BitOr => MachineInstruction::Or { dst: d, src: r_op },
                    BinOp::BitXor => MachineInstruction::Xor { dst: d, src: r_op },
                    _ => unreachable!(),
                };
                self.ctx.emit(inst);
                return;
            }
        }
        let r = self.emit_expr(value);
        self.ctx.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
            src: MachineOperand::Register(MachineRegister::Virtual(r)),
        });
    }

    /// Assign, after checking that the value fits the variable's type.
    fn emit_checked_assign(&mut self, name: &str, dst: VirtualRegister, value: &HirExpr) {
        let ty = self
            .ctx
            .promoted_types
            .get(name)
            .cloned()
            .or_else(|| self.ctx.local_vars.get(name).and_then(|(_, ty)| ty.clone()));
        if let Some(ty) = ty
            && is_raw_int_type(Some(&ty))
            && self.ctx.int_store_needs_check(value, &ty)
        {
            let r = self.emit_expr(value);
            self.ctx.emit_int_store_check(value, r, &ty);
            self.ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(dst)),
                src: MachineOperand::Register(MachineRegister::Virtual(r)),
            });
        } else {
            self.emit_assign_into(dst, value);
        }
    }

    fn emit_stmt(&mut self, stmt: &HirStmt) {
        match stmt {
            HirStmt::Block(stmts) => {
                for s in stmts {
                    if self.ctx.block_is_terminated() {
                        break;
                    }
                    self.emit_stmt(s);
                }
            }
            HirStmt::Assign {
                target: HirExpr::LoadVar(name),
                value,
                ..
            } => {
                let dst = *self.regs.get(name).expect("checked var");
                self.emit_checked_assign(name, dst, value);
            }
            HirStmt::Let {
                name,
                ty,
                init: Some(value),
                ..
            } => {
                // The initializer is evaluated before the name is bound.
                let declared = ty.clone().or_else(|| {
                    self.expr_float_size(value)
                        .is_none()
                        .then(|| self.ctx.int_result_type(value, value))
                });
                let dst = if let Some(&r) = self.regs.get(name) {
                    r
                } else if let Some(fp_sz) = self.expr_float_size(value) {
                    let r = self.ctx.func.alloc_fp_vreg();
                    if fp_sz == 4 {
                        self.ctx.func.set_vreg_width(r, 4);
                    }
                    self.var_float_size.insert(name.clone(), fp_sz);
                    self.regs.insert(name.clone(), r);
                    r
                } else {
                    let r = self.ctx.func.alloc_vreg();
                    self.regs.insert(name.clone(), r);
                    r
                };
                if let Some(ty) = declared
                    && is_raw_int_type(Some(&ty))
                {
                    self.ctx.promoted_types.insert(name.clone(), ty);
                }
                self.emit_checked_assign(name, dst, value);
            }
            HirStmt::Expr(HirExpr::StoreVar(name, value)) => {
                let dst = *self.regs.get(name).expect("checked var");
                self.emit_checked_assign(name, dst, value.as_ref());
            }
            HirStmt::If {
                cond,
                then_branch,
                else_branch,
            } => {
                // Branchless lowering for `if (cond) { x = x +/- 1; }` — zero
                // branches and zero branch-misprediction stalls even on random data.
                if else_branch.is_none() && self.try_emit_branchless_if(cond, then_branch) {
                    return;
                }
                let end_lbl = self.ctx.fresh_label("reg_if_end");
                if let Some(else_b) = else_branch {
                    let else_lbl = self.ctx.fresh_label("reg_if_else");
                    self.emit_branch_if_false(cond, &else_lbl);
                    self.emit_stmt(then_branch);
                    if !self.ctx.block_is_terminated() {
                        self.ctx.emit(MachineInstruction::Branch {
                            target: end_lbl.clone(),
                        });
                    }
                    let else_id = self.ctx.func.create_block(&else_lbl);
                    self.ctx.current_block_id = else_id;
                    self.emit_stmt(else_b);
                    if !self.ctx.block_is_terminated() {
                        self.ctx.emit(MachineInstruction::Branch {
                            target: end_lbl.clone(),
                        });
                    }
                } else {
                    self.emit_branch_if_false(cond, &end_lbl);
                    self.emit_stmt(then_branch);
                    if !self.ctx.block_is_terminated() {
                        self.ctx.emit(MachineInstruction::Branch {
                            target: end_lbl.clone(),
                        });
                    }
                }
                let end_id = self.ctx.func.create_block(&end_lbl);
                self.ctx.current_block_id = end_id;
            }
            HirStmt::While { cond, body } => {
                // Canonical counted while loop (`while (j < end) { body; j = j + 1; }`):
                // lower through `emit_for_range` so it inherits bottom-tested loop
                // inversion, 4x unrolling, and 4-way multi-accumulator reduction!
                if let Some((var_name, end_expr, inclusive, inner_body)) =
                    match_counted_while(cond, body)
                    && self.step_cannot_overflow(var_name, end_expr, inclusive)
                {
                    let start_expr = HirExpr::LoadVar(var_name.to_string());
                    self.emit_for_range(var_name, &start_expr, end_expr, inclusive, &inner_body);
                    return;
                }
                // Loop inversion (bottom-tested): 1 conditional branch per
                // iteration instead of conditional exit + unconditional jump.
                let body_lbl = self.ctx.fresh_label("reg_while_body");
                let step_lbl = self.ctx.fresh_label("reg_while_step");
                let end_lbl = self.ctx.fresh_label("reg_while_end");

                self.emit_branch_if_false(cond, &end_lbl);
                self.ctx.emit(MachineInstruction::Branch {
                    target: body_lbl.clone(),
                });

                let body_id = self.ctx.func.create_block(&body_lbl);
                self.ctx.current_block_id = body_id;
                self.loops.push((step_lbl.clone(), end_lbl.clone()));
                self.emit_stmt(body);
                self.loops.pop();
                if !self.ctx.block_is_terminated() {
                    self.ctx.emit(MachineInstruction::Branch {
                        target: step_lbl.clone(),
                    });
                }

                let step_id = self.ctx.func.create_block(&step_lbl);
                self.ctx.current_block_id = step_id;
                self.emit_branch_if_true(cond, &body_lbl);
                self.ctx.emit(MachineInstruction::Branch {
                    target: end_lbl.clone(),
                });

                let end_id = self.ctx.func.create_block(&end_lbl);
                self.ctx.current_block_id = end_id;
            }
            HirStmt::ForIn { var, iter, body } => {
                let HirExpr::Range(start, end, inclusive) = iter else {
                    unreachable!("checked range");
                };
                self.emit_for_range(var, start, end, *inclusive, body);
            }
            HirStmt::Break => {
                let (_, end_lbl) = self.loops.last().expect("loop stack").clone();
                self.ctx
                    .emit(MachineInstruction::Branch { target: end_lbl });
            }
            HirStmt::Continue => {
                let (step_lbl, _) = self.loops.last().expect("loop stack").clone();
                self.ctx
                    .emit(MachineInstruction::Branch { target: step_lbl });
            }
            _ => unreachable!("checked stmt"),
        }
    }

    /// Whether `var = var + 1` stays in range as long as `var` is below (or,
    /// if `inclusive`, not above) `end`.
    fn step_cannot_overflow(&self, var: &str, end: &HirExpr, inclusive: bool) -> bool {
        if !self.ctx.checks_overflow() {
            return true;
        }
        let var = HirExpr::LoadVar(var.to_string());
        let ty = self.ctx.int_result_type(&var, &var);
        !inclusive && self.ctx.int_result_type(&var, end) == ty
    }

    /// The end of a `for` iteration: count, and go on with `body` or `end`.
    fn emit_step(
        &mut self,
        counter: VirtualRegister,
        limit: VirtualRegister,
        inclusive: bool,
        body: &str,
        end: &str,
    ) {
        let (counter, limit) = (
            MachineOperand::Register(MachineRegister::Virtual(counter)),
            MachineOperand::Register(MachineRegister::Virtual(limit)),
        );
        let compare = MachineInstruction::Compare {
            lhs: counter.clone(),
            rhs: limit,
        };
        let count = MachineInstruction::Add {
            dst: counter,
            src: MachineOperand::Immediate(1),
        };
        if inclusive {
            // Compared first: nothing follows the largest integer.
            self.ctx.emit(compare);
            self.ctx.emit(MachineInstruction::BranchCc {
                cc: ConditionCode::GreaterOrEqual,
                target: end.to_string(),
            });
            let next = self.ctx.fresh_label("reg_for_next");
            self.ctx.emit(MachineInstruction::Branch {
                target: next.clone(),
            });
            self.ctx.current_block_id = self.ctx.func.create_block(&next);
            self.ctx.emit(count);
            self.ctx.emit(MachineInstruction::Branch {
                target: body.to_string(),
            });
            return;
        }
        self.ctx.emit(count);
        self.ctx.emit(compare);
        self.ctx.emit(MachineInstruction::BranchCc {
            cc: ConditionCode::LessThan,
            target: body.to_string(),
        });
        self.ctx.emit(MachineInstruction::Branch {
            target: end.to_string(),
        });
    }

    fn emit_for_range(
        &mut self,
        var: &str,
        start: &HirExpr,
        end: &HirExpr,
        inclusive: bool,
        body: &HirStmt,
    ) {
        let s_val = self.emit_expr(start);
        let e_val = self.emit_expr(end);
        let cur_reg = if let Some(&existing) = self.regs.get(var) {
            existing
        } else {
            let r = self.ctx.func.alloc_vreg();
            self.regs.insert(var.to_string(), r);
            r
        };
        self.ctx.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(cur_reg)),
            src: MachineOperand::Register(MachineRegister::Virtual(s_val)),
        });

        // Splitting a sum into lanes changes which partial results overflow.
        let reduction = if self.var_float_size.is_empty() {
            detect_reduction(body, var).filter(|r| {
                !(self.ctx.checks_overflow() && matches!(r.op, BinOp::Add | BinOp::Mul))
            })
        } else {
            None
        };
        let factor =
            select_unroll_factor(body, reduction.as_ref(), self.ctx.func.vreg_count as usize);
        let mut budget = 8usize;
        let can_unroll = factor > 1 && is_unrollable_body(body, &mut budget);

        if can_unroll {
            let unroll_body_lbl = self.ctx.fresh_label("reg_for_unroll_body");
            let epilogue_lbl = self.ctx.fresh_label("reg_for_epilogue");
            let end_lbl = self.ctx.fresh_label("reg_for_end");

            // Guard against small ranges / underflow: only enter unrolled loop
            // when remaining iterations >= factor.
            // The difference of a descending range could wrap around.
            self.ctx.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(cur_reg)),
                rhs: MachineOperand::Register(MachineRegister::Virtual(e_val)),
            });
            self.ctx.emit(MachineInstruction::BranchCc {
                cc: ConditionCode::GreaterOrEqual,
                target: epilogue_lbl.clone(),
            });
            let rem_lbl = self.ctx.fresh_label("reg_for_remaining");
            self.ctx.emit(MachineInstruction::Branch {
                target: rem_lbl.clone(),
            });
            self.ctx.current_block_id = self.ctx.func.create_block(&rem_lbl);
            let rem_reg = self.ctx.func.alloc_vreg();
            self.ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(rem_reg)),
                src: MachineOperand::Register(MachineRegister::Virtual(e_val)),
            });
            self.ctx.emit(MachineInstruction::Sub {
                dst: MachineOperand::Register(MachineRegister::Virtual(rem_reg)),
                src: MachineOperand::Register(MachineRegister::Virtual(cur_reg)),
            });
            if inclusive {
                self.ctx.emit(MachineInstruction::Add {
                    dst: MachineOperand::Register(MachineRegister::Virtual(rem_reg)),
                    src: MachineOperand::Immediate(1),
                });
            }
            self.ctx.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(rem_reg)),
                rhs: MachineOperand::Immediate(factor as i64),
            });
            self.ctx.emit(MachineInstruction::BranchCc {
                cc: ConditionCode::LessThan,
                target: epilogue_lbl.clone(),
            });

            // unroll_lim = e_val - (inclusive ? factor - 1 : factor)
            let unroll_lim = self.ctx.func.alloc_vreg();
            self.ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::Register(MachineRegister::Virtual(unroll_lim)),
                src: MachineOperand::Register(MachineRegister::Virtual(e_val)),
            });
            self.ctx.emit(MachineInstruction::Sub {
                dst: MachineOperand::Register(MachineRegister::Virtual(unroll_lim)),
                src: MachineOperand::Immediate(if inclusive {
                    (factor - 1) as i64
                } else {
                    factor as i64
                }),
            });
            self.ctx.emit(MachineInstruction::Branch {
                target: unroll_body_lbl.clone(),
            });

            let ub_id = self.ctx.func.create_block(&unroll_body_lbl);
            self.ctx.current_block_id = ub_id;

            // 4-way multi-accumulator reduction: break the serial loop-carried
            // dependency chain into `factor` independent register lanes and
            // tree-reduce them once after the loop (works on all CPU ISAs).
            if let Some(ref red) = reduction
                && let Some(&acc0) = self.regs.get(&red.acc_name)
            {
                let mut lanes = Vec::with_capacity(factor);
                lanes.push(acc0);
                for _ in 1..factor {
                    let lane_reg = self.ctx.func.alloc_vreg();
                    // Initialize extra accumulator lanes right before entering
                    // `unroll_body_lbl` (in the preheader!).
                    lanes.push(lane_reg);
                }
                // Insert identity initializers in the preheader block right
                // before the branch to `unroll_body_lbl`.
                let cur_id = self.ctx.current_block_id;
                if let Some(pre_idx) = self
                    .ctx
                    .func
                    .blocks
                    .iter()
                    .position(|b| b.label == unroll_body_lbl)
                {
                    // Actually emit in the block right before `unroll_body_lbl`
                    let pre_block_idx = pre_idx.saturating_sub(1);
                    let pre = &mut self.ctx.func.blocks[pre_block_idx];
                    let insert_at = pre.instructions.len().saturating_sub(1);
                    for &lane_reg in &lanes[1..] {
                        pre.instructions.insert(
                            insert_at,
                            MachineInstruction::Move {
                                dst: MachineOperand::Register(MachineRegister::Virtual(lane_reg)),
                                src: MachineOperand::Immediate(red.identity),
                            },
                        );
                    }
                }
                self.ctx.current_block_id = cur_id;

                for &lane_reg in &lanes {
                    self.regs.insert(red.acc_name.clone(), lane_reg);
                    self.emit_stmt(body);
                    self.ctx.emit(MachineInstruction::Add {
                        dst: MachineOperand::Register(MachineRegister::Virtual(cur_reg)),
                        src: MachineOperand::Immediate(1),
                    });
                }
                // Restore primary accumulator binding for epilogue and exit.
                self.regs.insert(red.acc_name.clone(), acc0);

                self.ctx.emit(MachineInstruction::Compare {
                    lhs: MachineOperand::Register(MachineRegister::Virtual(cur_reg)),
                    rhs: MachineOperand::Register(MachineRegister::Virtual(unroll_lim)),
                });
                self.ctx.emit(MachineInstruction::BranchCc {
                    cc: ConditionCode::LessOrEqual,
                    target: unroll_body_lbl,
                });
                // Tree-reduce extra lanes into `acc0` in a dedicated combine
                // block so the epilogue path skipped by `< factor` doesn't read
                // uninitialized lane registers!
                let combine_lbl = self.ctx.fresh_label("reg_for_reduce_combine");
                self.ctx.emit(MachineInstruction::Branch {
                    target: combine_lbl.clone(),
                });
                let comb_id = self.ctx.func.create_block(&combine_lbl);
                self.ctx.current_block_id = comb_id;
                if lanes.len() == 4 {
                    emit_reduce_op(self.ctx, red.op, lanes[0], lanes[1]);
                    emit_reduce_op(self.ctx, red.op, lanes[2], lanes[3]);
                    emit_reduce_op(self.ctx, red.op, lanes[0], lanes[2]);
                } else {
                    for &lane_reg in &lanes[1..] {
                        emit_reduce_op(self.ctx, red.op, lanes[0], lane_reg);
                    }
                }
                self.ctx.emit(MachineInstruction::Branch {
                    target: epilogue_lbl.clone(),
                });
            } else {
                for _ in 0..factor {
                    self.emit_stmt(body);
                    self.ctx.emit(MachineInstruction::Add {
                        dst: MachineOperand::Register(MachineRegister::Virtual(cur_reg)),
                        src: MachineOperand::Immediate(1),
                    });
                }
                self.ctx.emit(MachineInstruction::Compare {
                    lhs: MachineOperand::Register(MachineRegister::Virtual(cur_reg)),
                    rhs: MachineOperand::Register(MachineRegister::Virtual(unroll_lim)),
                });
                self.ctx.emit(MachineInstruction::BranchCc {
                    cc: ConditionCode::LessOrEqual,
                    target: unroll_body_lbl,
                });
                self.ctx.emit(MachineInstruction::Branch {
                    target: epilogue_lbl.clone(),
                });
            }

            let epi_id = self.ctx.func.create_block(&epilogue_lbl);
            self.ctx.current_block_id = epi_id;
            let body_lbl = self.ctx.fresh_label("reg_for_epi_body");
            let step_lbl = self.ctx.fresh_label("reg_for_epi_step");
            self.ctx.emit(MachineInstruction::Compare {
                lhs: MachineOperand::Register(MachineRegister::Virtual(cur_reg)),
                rhs: MachineOperand::Register(MachineRegister::Virtual(e_val)),
            });
            self.ctx.emit(MachineInstruction::BranchCc {
                cc: if inclusive {
                    ConditionCode::GreaterThan
                } else {
                    ConditionCode::GreaterOrEqual
                },
                target: end_lbl.clone(),
            });
            self.ctx.emit(MachineInstruction::Branch {
                target: body_lbl.clone(),
            });

            let body_id = self.ctx.func.create_block(&body_lbl);
            self.ctx.current_block_id = body_id;
            self.emit_stmt(body);
            self.ctx.emit(MachineInstruction::Branch {
                target: step_lbl.clone(),
            });

            let step_id = self.ctx.func.create_block(&step_lbl);
            self.ctx.current_block_id = step_id;
            self.emit_step(cur_reg, e_val, inclusive, &body_lbl, &end_lbl);

            let end_id = self.ctx.func.create_block(&end_lbl);
            self.ctx.current_block_id = end_id;
            return;
        }

        let body_lbl = self.ctx.fresh_label("reg_for_body");
        let step_lbl = self.ctx.fresh_label("reg_for_step");
        let end_lbl = self.ctx.fresh_label("reg_for_end");

        // Loop inversion (bottom-tested): guard once before entry, then use a
        // single conditional back-edge branch per iteration.
        self.ctx.emit(MachineInstruction::Compare {
            lhs: MachineOperand::Register(MachineRegister::Virtual(cur_reg)),
            rhs: MachineOperand::Register(MachineRegister::Virtual(e_val)),
        });
        self.ctx.emit(MachineInstruction::BranchCc {
            cc: if inclusive {
                ConditionCode::GreaterThan
            } else {
                ConditionCode::GreaterOrEqual
            },
            target: end_lbl.clone(),
        });
        self.ctx.emit(MachineInstruction::Branch {
            target: body_lbl.clone(),
        });

        let body_id = self.ctx.func.create_block(&body_lbl);
        self.ctx.current_block_id = body_id;
        self.loops.push((step_lbl.clone(), end_lbl.clone()));
        self.emit_stmt(body);
        self.loops.pop();
        if !self.ctx.block_is_terminated() {
            self.ctx.emit(MachineInstruction::Branch {
                target: step_lbl.clone(),
            });
        }

        let step_id = self.ctx.func.create_block(&step_lbl);
        self.ctx.current_block_id = step_id;
        self.emit_step(cur_reg, e_val, inclusive, &body_lbl, &end_lbl);

        let end_id = self.ctx.func.create_block(&end_lbl);
        self.ctx.current_block_id = end_id;
    }
}

fn cmp_cc(op: BinOp) -> Option<ConditionCode> {
    Some(match op {
        BinOp::Eq | BinOp::StrictEq => ConditionCode::Equal,
        BinOp::Ne | BinOp::StrictNe => ConditionCode::NotEqual,
        BinOp::Lt => ConditionCode::LessThan,
        BinOp::Le => ConditionCode::LessOrEqual,
        BinOp::Gt => ConditionCode::GreaterThan,
        BinOp::Ge => ConditionCode::GreaterOrEqual,
        _ => return None,
    })
}

fn invert_cc(cc: ConditionCode) -> ConditionCode {
    match cc {
        ConditionCode::Equal => ConditionCode::NotEqual,
        ConditionCode::NotEqual => ConditionCode::Equal,
        ConditionCode::LessThan => ConditionCode::GreaterOrEqual,
        ConditionCode::LessOrEqual => ConditionCode::GreaterThan,
        ConditionCode::GreaterThan => ConditionCode::LessOrEqual,
        ConditionCode::GreaterOrEqual => ConditionCode::LessThan,
        ConditionCode::Below => ConditionCode::AboveOrEqual,
        ConditionCode::AboveOrEqual => ConditionCode::Below,
        ConditionCode::Above => ConditionCode::BelowOrEqual,
        ConditionCode::BelowOrEqual => ConditionCode::Above,
        ConditionCode::Zero => ConditionCode::NotZero,
        ConditionCode::NotZero => ConditionCode::Zero,
        ConditionCode::Parity => ConditionCode::NotParity,
        ConditionCode::NotParity => ConditionCode::Parity,
        ConditionCode::Overflow => ConditionCode::NoOverflow,
        ConditionCode::NoOverflow => ConditionCode::Overflow,
    }
}

/// Try to emit a register-promoted `for (var in start..end)` loop.
pub fn try_emit_reg_promoted_for_range(
    ctx: &mut FunctionLoweringContext<'_>,
    var: &str,
    start: &HirExpr,
    end: &HirExpr,
    inclusive: bool,
    body: &HirStmt,
) -> bool {
    let mut analyzer = Analyzer::new(ctx);
    if !analyzer.check_range(start, end) {
        return false;
    }
    if !analyzer.is_new_name(var) {
        return false;
    }
    analyzer.loop_locals.insert(var.to_string());
    if !analyzer.check_for_body(var, body) {
        return false;
    }

    let outer_vars = analyzer.outer_vars;
    let written_vars = analyzer.written_vars;
    let var_float_size = analyzer.var_float_size;

    // Load promoted variables once before the loop.
    let mut regs = HashMap::new();
    for (name, &slot) in &outer_vars {
        let r = if let Some(&fp_sz) = var_float_size.get(name) {
            let fr = ctx.func.alloc_fp_vreg();
            if fp_sz == 4 {
                ctx.func.set_vreg_width(fr, 4);
            }
            fr
        } else {
            ctx.func.alloc_vreg()
        };
        ctx.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(r)),
            src: MachineOperand::StackSlot(slot),
        });
        regs.insert(name.clone(), r);
    }

    // Only a handler in this function can read a slot after an error.
    if !ctx.try_stack.is_empty() || !ctx.defer_stack.is_empty() {
        ctx.promoted_slots = outer_vars
            .iter()
            .filter(|(name, _)| written_vars.contains(*name))
            .map(|(name, &slot)| (slot, regs[name]))
            .collect();
    }
    let mut emitter = Emitter {
        ctx,
        regs,
        var_float_size,
        loops: Vec::new(),
    };
    emitter.emit_for_range(var, start, end, inclusive, body);

    emitter.ctx.promoted_slots.clear();
    emitter.ctx.promoted_types.clear();
    // Flush modified outer variables once after the loop exits.
    for (name, &slot) in &outer_vars {
        if written_vars.contains(name)
            && let Some(&r) = emitter.regs.get(name)
        {
            emitter.ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(slot),
                src: MachineOperand::Register(MachineRegister::Virtual(r)),
            });
        }
    }
    true
}

/// Try to emit a register-promoted `while (cond) { body }` loop.
pub fn try_emit_reg_promoted_while(
    ctx: &mut FunctionLoweringContext<'_>,
    cond: &HirExpr,
    body: &HirStmt,
) -> bool {
    let mut analyzer = Analyzer::new(ctx);
    if !analyzer.check_condition(cond) || !analyzer.check_stmt(body) {
        return false;
    }

    let outer_vars = analyzer.outer_vars;
    let written_vars = analyzer.written_vars;
    let var_float_size = analyzer.var_float_size;

    let mut regs = HashMap::new();
    for (name, &slot) in &outer_vars {
        let r = if let Some(&fp_sz) = var_float_size.get(name) {
            let fr = ctx.func.alloc_fp_vreg();
            if fp_sz == 4 {
                ctx.func.set_vreg_width(fr, 4);
            }
            fr
        } else {
            ctx.func.alloc_vreg()
        };
        ctx.emit(MachineInstruction::Move {
            dst: MachineOperand::Register(MachineRegister::Virtual(r)),
            src: MachineOperand::StackSlot(slot),
        });
        regs.insert(name.clone(), r);
    }

    // Only a handler in this function can read a slot after an error.
    if !ctx.try_stack.is_empty() || !ctx.defer_stack.is_empty() {
        ctx.promoted_slots = outer_vars
            .iter()
            .filter(|(name, _)| written_vars.contains(*name))
            .map(|(name, &slot)| (slot, regs[name]))
            .collect();
    }
    let mut emitter = Emitter {
        ctx,
        regs,
        var_float_size,
        loops: Vec::new(),
    };
    emitter.emit_stmt(&HirStmt::While {
        cond: cond.clone(),
        body: Box::new(body.clone()),
    });

    emitter.ctx.promoted_slots.clear();
    emitter.ctx.promoted_types.clear();
    for (name, &slot) in &outer_vars {
        if written_vars.contains(name)
            && let Some(&r) = emitter.regs.get(name)
        {
            emitter.ctx.emit(MachineInstruction::Move {
                dst: MachineOperand::StackSlot(slot),
                src: MachineOperand::Register(MachineRegister::Virtual(r)),
            });
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_supported_unroll_factors_are_enabled() {
        assert_eq!(normalize_unroll_factor(1), 1);
        assert_eq!(normalize_unroll_factor(2), 2);
        assert_eq!(normalize_unroll_factor(4), 4);
        assert_eq!(normalize_unroll_factor(8), 8);
        assert_eq!(normalize_unroll_factor(3), 1);
        assert_eq!(normalize_unroll_factor(16), 1);
    }
}
