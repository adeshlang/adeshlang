//! Compiled register-based fast path for pure integer loops in the interpreter.
//!
//! Eliminates AST traversal, `HashMap` variable lookups, and `Value` boxing on
//! every iteration for arbitrary `for (i in start..end)` (including nested
//! loops) and `while` loops whose bodies operate purely on `i64` integers.
//!
//! If any referenced variable is missing, not an exact integer, or a runtime
//! division/modulo by zero or an overflow occurs, execution bails out cleanly before writing
//! back to the environment so the standard interpreter handles it identically.

use crate::parsing::ast::{Expr, ExprKind, Stmt, StmtKind, TokenKind, Value};

#[derive(Clone, Copy)]
enum FastOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

#[derive(Clone, Copy)]
enum FastUnaryOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Clone)]
enum FastExpr {
    Const(i128),
    Var(usize),
    Unary(FastUnaryOp, Box<FastExpr>),
    Binary(FastOp, Box<FastExpr>, Box<FastExpr>),
}

#[derive(Clone)]
enum FastStmt {
    Assign(usize, FastExpr),
    AssignOp(usize, FastOp, FastExpr),
    Block(Vec<FastStmt>),
    If {
        cond: FastExpr,
        then_b: Box<FastStmt>,
        else_b: Option<Box<FastStmt>>,
    },
    While {
        cond: FastExpr,
        body: Box<FastStmt>,
    },
    ForRange {
        var_slot: usize,
        start: FastExpr,
        end: FastExpr,
        inclusive: bool,
        body: Box<FastStmt>,
    },
    Break,
    Continue,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FastFlow {
    Next,
    Break,
    Continue,
}

/// Flat register bytecode instruction for the `i64` fast loop VM.
/// Eliminates all recursive `Box<FastExpr>`/`Box<FastStmt>` tree dispatch.
#[derive(Clone, Copy)]
enum BcOp {
    LoadImm {
        dst: u16,
        imm: i64,
    },
    Copy {
        dst: u16,
        src: u16,
    },
    Unary {
        dst: u16,
        op: FastUnaryOp,
        src: u16,
    },
    Bin {
        dst: u16,
        op: FastOp,
        lhs: u16,
        rhs: u16,
    },
    BinImm {
        dst: u16,
        op: FastOp,
        lhs: u16,
        imm: i64,
    },
    Jump {
        target: u32,
    },
    JumpIfZero {
        cond: u16,
        target: u32,
    },
    JumpIfGe {
        lhs: u16,
        rhs: u16,
        target: u32,
    },
    JumpIfGt {
        lhs: u16,
        rhs: u16,
        target: u32,
    },
    IncJumpIfLt {
        var: u16,
        lim: u16,
        target: u32,
    },
    IncJumpIfLe {
        var: u16,
        lim: u16,
        target: u32,
    },
    Halt,
}

struct BcCompiler {
    code: Vec<BcOp>,
    next_temp: u16,
    max_regs: u16,
    loops: Vec<(Vec<usize>, Vec<usize>)>, // (continue_patches, break_patches)
}

impl BcCompiler {
    fn new(user_regs: usize) -> Option<Self> {
        let base = u16::try_from(user_regs).ok()?;
        Some(Self {
            code: Vec::with_capacity(32),
            next_temp: base,
            max_regs: base,
            loops: Vec::new(),
        })
    }

    fn alloc_temp(&mut self) -> Option<u16> {
        let t = self.next_temp;
        self.next_temp = self.next_temp.checked_add(1)?;
        if self.next_temp > self.max_regs {
            self.max_regs = self.next_temp;
        }
        Some(t)
    }

    fn emit_expr(&mut self, expr: &FastExpr, dst: Option<u16>) -> Option<u16> {
        match expr {
            FastExpr::Const(n) => {
                let imm = i64::try_from(*n).ok()?;
                let d = match dst {
                    Some(d) => d,
                    None => self.alloc_temp()?,
                };
                self.code.push(BcOp::LoadImm { dst: d, imm });
                Some(d)
            }
            FastExpr::Var(slot) => {
                let s = u16::try_from(*slot).ok()?;
                if let Some(d) = dst {
                    if d != s {
                        self.code.push(BcOp::Copy { dst: d, src: s });
                    }
                    Some(d)
                } else {
                    Some(s)
                }
            }
            FastExpr::Unary(op, inner) => {
                let saved = self.next_temp;
                let src = self.emit_expr(inner, None)?;
                self.next_temp = saved;
                let d = match dst {
                    Some(d) => d,
                    None => self.alloc_temp()?,
                };
                self.code.push(BcOp::Unary {
                    dst: d,
                    op: *op,
                    src,
                });
                Some(d)
            }
            FastExpr::Binary(op, lhs, rhs) => {
                if matches!(op, FastOp::And | FastOp::Or) {
                    let saved = self.next_temp;
                    let d = match dst {
                        Some(d) => d,
                        None => self.alloc_temp()?,
                    };
                    let l = self.emit_expr(lhs, Some(d))?;
                    if l != d {
                        self.code.push(BcOp::Copy { dst: d, src: l });
                    }
                    let short_patch = self.code.len();
                    self.code.push(BcOp::Jump { target: 0 }); // placeholder
                    let _ = self.emit_expr(rhs, Some(d))?;
                    // Normalize to 0/1
                    self.code.push(BcOp::BinImm {
                        dst: d,
                        op: FastOp::Ne,
                        lhs: d,
                        imm: 0,
                    });
                    let end_pc = u32::try_from(self.code.len()).ok()?;
                    self.code[short_patch] = if matches!(op, FastOp::And) {
                        BcOp::JumpIfZero {
                            cond: d,
                            target: end_pc,
                        }
                    } else {
                        // For Or, jump past rhs only when d != 0
                        let skip_rhs = short_patch + 1;
                        self.code
                            .insert(skip_rhs, BcOp::Jump { target: end_pc + 1 });
                        BcOp::JumpIfZero {
                            cond: d,
                            target: (skip_rhs + 1) as u32,
                        }
                    };
                    self.next_temp = saved.max(d + 1);
                    return Some(d);
                }

                let saved = self.next_temp;
                let lhs_reg = self.emit_expr(lhs, None)?;
                let rhs_imm = match rhs.as_ref() {
                    FastExpr::Const(n) => i64::try_from(*n).ok(),
                    _ => None,
                };
                if let Some(imm) = rhs_imm {
                    let d = match dst {
                        Some(d) => d,
                        None => {
                            self.next_temp = saved;
                            self.alloc_temp()?
                        }
                    };
                    self.code.push(BcOp::BinImm {
                        dst: d,
                        op: *op,
                        lhs: lhs_reg,
                        imm,
                    });
                    if dst.is_none() {
                        self.next_temp = saved.max(d + 1);
                    } else {
                        self.next_temp = saved;
                    }
                    Some(d)
                } else {
                    let rhs_reg = self.emit_expr(rhs, None)?;
                    let d = match dst {
                        Some(d) => d,
                        None => {
                            self.next_temp = saved;
                            self.alloc_temp()?
                        }
                    };
                    self.code.push(BcOp::Bin {
                        dst: d,
                        op: *op,
                        lhs: lhs_reg,
                        rhs: rhs_reg,
                    });
                    if dst.is_none() {
                        self.next_temp = saved.max(d + 1);
                    } else {
                        self.next_temp = saved;
                    }
                    Some(d)
                }
            }
        }
    }

    fn emit_stmt(&mut self, stmt: &FastStmt) -> Option<()> {
        let saved = self.next_temp;
        match stmt {
            FastStmt::Assign(slot, rhs) => {
                let d = u16::try_from(*slot).ok()?;
                let r = self.emit_expr(rhs, Some(d))?;
                if r != d {
                    self.code.push(BcOp::Copy { dst: d, src: r });
                }
            }
            FastStmt::AssignOp(slot, op, rhs) => {
                let d = u16::try_from(*slot).ok()?;
                if let FastExpr::Const(n) = rhs {
                    let imm = i64::try_from(*n).ok()?;
                    self.code.push(BcOp::BinImm {
                        dst: d,
                        op: *op,
                        lhs: d,
                        imm,
                    });
                } else {
                    let r = self.emit_expr(rhs, None)?;
                    self.code.push(BcOp::Bin {
                        dst: d,
                        op: *op,
                        lhs: d,
                        rhs: r,
                    });
                }
            }
            FastStmt::Block(stmts) => {
                for s in stmts {
                    self.emit_stmt(s)?;
                }
            }
            FastStmt::If {
                cond,
                then_b,
                else_b,
            } => {
                let c = self.emit_expr(cond, None)?;
                let jmp_false = self.code.len();
                self.code.push(BcOp::JumpIfZero { cond: c, target: 0 });
                self.next_temp = saved;
                self.emit_stmt(then_b)?;
                if let Some(eb) = else_b {
                    let jmp_end = self.code.len();
                    self.code.push(BcOp::Jump { target: 0 });
                    let else_pc = u32::try_from(self.code.len()).ok()?;
                    self.code[jmp_false] = BcOp::JumpIfZero {
                        cond: c,
                        target: else_pc,
                    };
                    self.emit_stmt(eb)?;
                    let end_pc = u32::try_from(self.code.len()).ok()?;
                    self.code[jmp_end] = BcOp::Jump { target: end_pc };
                } else {
                    let end_pc = u32::try_from(self.code.len()).ok()?;
                    self.code[jmp_false] = BcOp::JumpIfZero {
                        cond: c,
                        target: end_pc,
                    };
                }
            }
            FastStmt::While { cond, body } => {
                let head_pc = u32::try_from(self.code.len()).ok()?;
                let c = self.emit_expr(cond, None)?;
                let jmp_exit = self.code.len();
                self.code.push(BcOp::JumpIfZero { cond: c, target: 0 });
                self.next_temp = saved;
                self.loops.push((Vec::new(), Vec::new()));
                self.emit_stmt(body)?;
                let (cont_patches, break_patches) = self.loops.pop()?;
                self.code.push(BcOp::Jump { target: head_pc });
                let end_pc = u32::try_from(self.code.len()).ok()?;
                self.code[jmp_exit] = BcOp::JumpIfZero {
                    cond: c,
                    target: end_pc,
                };
                for p in cont_patches {
                    self.code[p] = BcOp::Jump { target: head_pc };
                }
                for p in break_patches {
                    self.code[p] = BcOp::Jump { target: end_pc };
                }
            }
            FastStmt::ForRange {
                var_slot,
                start,
                end,
                inclusive,
                body,
            } => {
                // The body sees a copy of the counter: it may assign the variable,
                // which also keeps its last value after the loop.
                let var = u16::try_from(*var_slot).ok()?;
                let v = self.alloc_temp()?;
                let s = self.emit_expr(start, Some(v))?;
                if s != v {
                    self.code.push(BcOp::Copy { dst: v, src: s });
                }
                let lim = self.alloc_temp()?;
                let l = self.emit_expr(end, Some(lim))?;
                if l != lim {
                    self.code.push(BcOp::Copy { dst: lim, src: l });
                }
                // Guard once before entry (bottom-tested loop inversion!)
                let jmp_exit = self.code.len();
                self.code.push(if *inclusive {
                    BcOp::JumpIfGt {
                        lhs: v,
                        rhs: lim,
                        target: 0,
                    }
                } else {
                    BcOp::JumpIfGe {
                        lhs: v,
                        rhs: lim,
                        target: 0,
                    }
                });
                let body_pc = u32::try_from(self.code.len()).ok()?;
                self.code.push(BcOp::Copy { dst: var, src: v });
                self.loops.push((Vec::new(), Vec::new()));
                self.emit_stmt(body)?;
                let (cont_patches, break_patches) = self.loops.pop()?;
                let step_pc = u32::try_from(self.code.len()).ok()?;
                self.code.push(if *inclusive {
                    BcOp::IncJumpIfLe {
                        var: v,
                        lim,
                        target: body_pc,
                    }
                } else {
                    BcOp::IncJumpIfLt {
                        var: v,
                        lim,
                        target: body_pc,
                    }
                });
                let end_pc = u32::try_from(self.code.len()).ok()?;
                self.code[jmp_exit] = if *inclusive {
                    BcOp::JumpIfGt {
                        lhs: v,
                        rhs: lim,
                        target: end_pc,
                    }
                } else {
                    BcOp::JumpIfGe {
                        lhs: v,
                        rhs: lim,
                        target: end_pc,
                    }
                };
                for p in cont_patches {
                    self.code[p] = BcOp::Jump { target: step_pc };
                }
                for p in break_patches {
                    self.code[p] = BcOp::Jump { target: end_pc };
                }
                self.next_temp = saved;
            }
            FastStmt::Break => {
                let patch = self.code.len();
                self.code.push(BcOp::Jump { target: 0 });
                self.loops.last_mut()?.1.push(patch);
            }
            FastStmt::Continue => {
                let patch = self.code.len();
                self.code.push(BcOp::Jump { target: 0 });
                self.loops.last_mut()?.0.push(patch);
            }
        }
        self.next_temp = saved;
        Some(())
    }

    fn finish(mut self) -> (Vec<BcOp>, usize) {
        self.code.push(BcOp::Halt);
        (self.code, self.max_regs as usize)
    }
}

/// `ranges` holds the range of each user variable. With `CHECK`, a write that
/// leaves the range of its variable gives up on the loop.
fn exec_bytecode<const CHECK: bool>(
    code: &[BcOp],
    regs: &mut [i64],
    ranges: &[(i64, i64)],
) -> Option<()> {
    let in_range = |dst: u16, n: i64| {
        !CHECK
            || ranges
                .get(dst as usize)
                .is_none_or(|&(lo, hi)| lo <= n && n <= hi)
    };
    let mut pc = 0usize;
    loop {
        match *unsafe { code.get_unchecked(pc) } {
            BcOp::LoadImm { dst, imm } => {
                if !in_range(dst, imm) {
                    return None;
                }
                unsafe { *regs.get_unchecked_mut(dst as usize) = imm };
                pc += 1;
            }
            BcOp::Copy { dst, src } => {
                let v = unsafe { *regs.get_unchecked(src as usize) };
                if !in_range(dst, v) {
                    return None;
                }
                unsafe { *regs.get_unchecked_mut(dst as usize) = v };
                pc += 1;
            }
            BcOp::Unary { dst, op, src } => {
                let v = unsafe { *regs.get_unchecked(src as usize) };
                let r = match op {
                    FastUnaryOp::Neg => v.checked_neg()?,
                    FastUnaryOp::Not => i64::from(v == 0),
                    FastUnaryOp::BitNot => !v,
                };
                if !in_range(dst, r) {
                    return None;
                }
                unsafe { *regs.get_unchecked_mut(dst as usize) = r };
                pc += 1;
            }
            BcOp::Bin { dst, op, lhs, rhs } => {
                let l = unsafe { *regs.get_unchecked(lhs as usize) };
                let r = unsafe { *regs.get_unchecked(rhs as usize) };
                let out = eval_op(op, l, r)?;
                if !in_range(dst, out) {
                    return None;
                }
                unsafe { *regs.get_unchecked_mut(dst as usize) = out };
                pc += 1;
            }
            BcOp::BinImm { dst, op, lhs, imm } => {
                let l = unsafe { *regs.get_unchecked(lhs as usize) };
                let out = eval_op(op, l, imm)?;
                if !in_range(dst, out) {
                    return None;
                }
                unsafe { *regs.get_unchecked_mut(dst as usize) = out };
                pc += 1;
            }
            BcOp::Jump { target } => {
                pc = target as usize;
            }
            BcOp::JumpIfZero { cond, target } => {
                if unsafe { *regs.get_unchecked(cond as usize) } == 0 {
                    pc = target as usize;
                } else {
                    pc += 1;
                }
            }
            BcOp::JumpIfGe { lhs, rhs, target } => {
                let l = unsafe { *regs.get_unchecked(lhs as usize) };
                let r = unsafe { *regs.get_unchecked(rhs as usize) };
                if l >= r {
                    pc = target as usize;
                } else {
                    pc += 1;
                }
            }
            BcOp::JumpIfGt { lhs, rhs, target } => {
                let l = unsafe { *regs.get_unchecked(lhs as usize) };
                let r = unsafe { *regs.get_unchecked(rhs as usize) };
                if l > r {
                    pc = target as usize;
                } else {
                    pc += 1;
                }
            }
            BcOp::IncJumpIfLt { var, lim, target } => {
                let v = unsafe { *regs.get_unchecked(var as usize) }.checked_add(1)?;
                if !in_range(var, v) {
                    return None;
                }
                unsafe { *regs.get_unchecked_mut(var as usize) = v };
                let l = unsafe { *regs.get_unchecked(lim as usize) };
                if v < l {
                    pc = target as usize;
                } else {
                    pc += 1;
                }
            }
            BcOp::IncJumpIfLe { var, lim, target } => {
                let v = unsafe { *regs.get_unchecked(var as usize) }.checked_add(1)?;
                if !in_range(var, v) {
                    return None;
                }
                unsafe { *regs.get_unchecked_mut(var as usize) = v };
                let l = unsafe { *regs.get_unchecked(lim as usize) };
                if v <= l {
                    pc = target as usize;
                } else {
                    pc += 1;
                }
            }
            BcOp::Halt => return Some(()),
        }
    }
}

/// A compiled pure-integer loop operating over a dense `Vec<i64>` register file.
pub struct CompiledIntLoop {
    pub var_names: Vec<String>,
    /// True if the variable is written inside the loop and must be synced back.
    pub written: Vec<bool>,
    /// True if the variable is a loop-local induction variable declared by a
    /// `for (i in ...)` header (need not already exist in the caller env).
    pub is_loop_local: Vec<bool>,
    entry: FastStmt,
    bc: Option<(Vec<BcOp>, usize)>,
}

struct Compiler {
    var_names: Vec<String>,
    written: Vec<bool>,
    is_loop_local: Vec<bool>,
}

impl Compiler {
    fn new() -> Self {
        Self {
            var_names: Vec::new(),
            written: Vec::new(),
            is_loop_local: Vec::new(),
        }
    }

    fn slot_for(&mut self, name: &str, loop_local: bool) -> usize {
        if let Some(pos) = self.var_names.iter().position(|n| n == name) {
            return pos;
        }
        let idx = self.var_names.len();
        self.var_names.push(name.to_string());
        self.written.push(false);
        self.is_loop_local.push(loop_local);
        idx
    }

    fn compile_expr(&mut self, expr: &Expr) -> Option<FastExpr> {
        match &expr.kind {
            ExprKind::Literal(val) => value_to_exact_i128(val).map(FastExpr::Const),
            ExprKind::Variable(name) => Some(FastExpr::Var(self.slot_for(name, false))),
            ExprKind::Grouping(inner) => self.compile_expr(inner),
            ExprKind::Unary(op, inner) => {
                let uop = match op {
                    TokenKind::Minus => FastUnaryOp::Neg,
                    TokenKind::Bang => FastUnaryOp::Not,
                    TokenKind::Tilde => FastUnaryOp::BitNot,
                    _ => return None,
                };
                Some(FastExpr::Unary(uop, Box::new(self.compile_expr(inner)?)))
            }
            ExprKind::Binary(lhs, op, rhs) => {
                let fop = match op {
                    TokenKind::Plus => FastOp::Add,
                    TokenKind::Minus => FastOp::Sub,
                    TokenKind::Star => FastOp::Mul,
                    TokenKind::Slash => FastOp::Div,
                    TokenKind::Percent => FastOp::Mod,
                    TokenKind::Ampersand => FastOp::BitAnd,
                    TokenKind::Pipe => FastOp::BitOr,
                    TokenKind::Caret => FastOp::BitXor,
                    TokenKind::ShiftLeft => FastOp::Shl,
                    TokenKind::ShiftRight => FastOp::Shr,
                    TokenKind::EqualEqual => FastOp::Eq,
                    TokenKind::BangEqual => FastOp::Ne,
                    TokenKind::Less => FastOp::Lt,
                    TokenKind::LessEqual => FastOp::Le,
                    TokenKind::Greater => FastOp::Gt,
                    TokenKind::GreaterEqual => FastOp::Ge,
                    TokenKind::And | TokenKind::AndAnd => FastOp::And,
                    TokenKind::Or | TokenKind::OrOr => FastOp::Or,
                    _ => return None,
                };
                let l = self.compile_expr(lhs)?;
                let r = self.compile_expr(rhs)?;
                Some(FastExpr::Binary(fop, Box::new(l), Box::new(r)))
            }
            _ => None,
        }
    }

    fn compile_stmt(&mut self, stmt: &Stmt) -> Option<FastStmt> {
        match &stmt.kind {
            StmtKind::Block(stmts) => {
                let mut out = Vec::with_capacity(stmts.len());
                for s in stmts {
                    out.push(self.compile_stmt(s)?);
                }
                Some(FastStmt::Block(out))
            }
            StmtKind::Let(name, Some(init), None, false, false, false) => {
                // Only introduce a fresh loop-local slot when `name` is not already
                // bound in an outer slot, so shadowing never leaks back to caller env.
                if self.var_names.iter().any(|n| n == name) {
                    return None;
                }
                let r = self.compile_expr(init)?;
                let slot = self.slot_for(name, true);
                Some(FastStmt::Assign(slot, r))
            }
            StmtKind::ExprStmt(expr) => match &expr.kind {
                ExprKind::Assign(name, rhs) => {
                    let slot = self.slot_for(name, false);
                    let r = self.compile_expr(rhs)?;
                    self.written[slot] = true;
                    Some(FastStmt::Assign(slot, r))
                }
                ExprKind::AssignOp(lhs, op, rhs) => {
                    let ExprKind::Variable(name) = &lhs.kind else {
                        return None;
                    };
                    let slot = self.slot_for(name, false);
                    let r = self.compile_expr(rhs)?;
                    self.written[slot] = true;
                    let fop = match op {
                        TokenKind::Equal => return Some(FastStmt::Assign(slot, r)),
                        TokenKind::PlusEqual => FastOp::Add,
                        TokenKind::MinusEqual => FastOp::Sub,
                        TokenKind::StarEqual => FastOp::Mul,
                        TokenKind::SlashEqual => FastOp::Div,
                        TokenKind::PercentEqual => FastOp::Mod,
                        TokenKind::AmpersandEqual => FastOp::BitAnd,
                        TokenKind::PipeEqual => FastOp::BitOr,
                        TokenKind::CaretEqual => FastOp::BitXor,
                        TokenKind::ShiftLeftEqual => FastOp::Shl,
                        TokenKind::ShiftRightEqual => FastOp::Shr,
                        _ => return None,
                    };
                    Some(FastStmt::AssignOp(slot, fop, r))
                }
                _ => None,
            },
            StmtKind::If {
                cond,
                then_branch,
                else_branch,
            } => {
                let c = self.compile_expr(cond)?;
                let t = self.compile_stmt(then_branch)?;
                let e = match else_branch {
                    Some(eb) => Some(Box::new(self.compile_stmt(eb)?)),
                    None => None,
                };
                Some(FastStmt::If {
                    cond: c,
                    then_b: Box::new(t),
                    else_b: e,
                })
            }
            StmtKind::While { cond, body } => {
                let c = self.compile_expr(cond)?;
                let b = self.compile_stmt(body)?;
                Some(FastStmt::While {
                    cond: c,
                    body: Box::new(b),
                })
            }
            StmtKind::ForIn { name, iter, body } => {
                let ExprKind::Range(start, end, inclusive) = &iter.kind else {
                    return None;
                };
                let s = self.compile_expr(start)?;
                let e = self.compile_expr(end)?;
                let var_slot = self.slot_for(name, true);
                self.written[var_slot] = true;
                let b = self.compile_stmt(body)?;
                Some(FastStmt::ForRange {
                    var_slot,
                    start: s,
                    end: e,
                    inclusive: *inclusive,
                    body: Box::new(b),
                })
            }
            StmtKind::Break => Some(FastStmt::Break),
            StmtKind::Continue => Some(FastStmt::Continue),
            _ => None,
        }
    }
}

/// Extract an exact `i64` from an Adesh `Value` if it represents a plain integer.
#[inline]
pub fn value_to_exact_i64(val: &Value) -> Option<i64> {
    match val {
        Value::Number(n) => {
            if n.is_finite()
                && n.fract() == 0.0
                && *n >= (i64::MIN as f64)
                && *n < (i64::MAX as f64)
                && n.abs() <= 9_007_199_254_740_992.0
            {
                Some(*n as i64)
            } else {
                None
            }
        }
        Value::Bool(b) => Some(if *b { 1 } else { 0 }),
        Value::I64(n) => Some(*n),
        Value::I32(n) => Some(*n as i64),
        Value::I16(n) => Some(*n as i64),
        Value::I8(n) => Some(*n as i64),
        Value::U32(n) => Some(*n as i64),
        Value::U16(n) => Some(*n as i64),
        Value::U8(n) => Some(*n as i64),
        Value::U64(n) => i64::try_from(*n).ok(),
        Value::I128(n) => i64::try_from(*n).ok(),
        Value::U128(n) => i64::try_from(*n).ok(),
        _ => None,
    }
}

/// Extract an exact `i128` from an Adesh `Value` (supports `i8..i128`, `u8..u128`, `bool`, and exact integer `Number`).
#[inline]
pub fn value_to_exact_i128(val: &Value) -> Option<i128> {
    match val {
        Value::Number(_) => value_to_exact_i64(val).map(|v| v as i128),
        Value::Bool(b) => Some(if *b { 1 } else { 0 }),
        Value::I128(n) => Some(*n),
        Value::I64(n) => Some(*n as i128),
        Value::I32(n) => Some(*n as i128),
        Value::I16(n) => Some(*n as i128),
        Value::I8(n) => Some(*n as i128),
        Value::U64(n) => Some(*n as i128),
        Value::U32(n) => Some(*n as i128),
        Value::U16(n) => Some(*n as i128),
        Value::U8(n) => Some(*n as i128),
        Value::U128(n) => i128::try_from(*n).ok(),
        _ => None,
    }
}

/// The values a variable with the type of `template` can hold.
pub fn integer_range(template: &Value) -> (i64, i64) {
    match template {
        Value::I8(_) => (i64::from(i8::MIN), i64::from(i8::MAX)),
        Value::I16(_) => (i64::from(i16::MIN), i64::from(i16::MAX)),
        Value::I32(_) => (i64::from(i32::MIN), i64::from(i32::MAX)),
        Value::U8(_) => (0, i64::from(u8::MAX)),
        Value::U16(_) => (0, i64::from(u16::MAX)),
        Value::U32(_) => (0, i64::from(u32::MAX)),
        Value::U64(_) => (0, i64::MAX),
        _ => (i64::MIN, i64::MAX),
    }
}

/// Re-wrap an `i64` using the same `Value` variant it originally had,
/// widening to `Value::I64` when a narrowed literal type (e.g. `U8` from `0`)
/// cannot represent the computed result without truncation.
#[inline]
pub fn wrap_like(template: &Value, n: i64) -> Option<Value> {
    Some(match template {
        Value::Number(_) => Value::Number(n as f64),
        Value::I128(_) => Value::I128(n as i128),
        Value::I64(_) => Value::I64(n),
        Value::I32(_) => i32::try_from(n).map(Value::I32).unwrap_or(Value::I64(n)),
        Value::I16(_) => i16::try_from(n).map(Value::I16).unwrap_or(Value::I64(n)),
        Value::I8(_) => i8::try_from(n).map(Value::I8).unwrap_or(Value::I64(n)),
        Value::U128(_) => Value::U128(n as u128),
        Value::U64(_) => u64::try_from(n).map(Value::U64).unwrap_or(Value::I64(n)),
        Value::U32(_) => u32::try_from(n).map(Value::U32).unwrap_or(Value::I64(n)),
        Value::U16(_) => u16::try_from(n).map(Value::U16).unwrap_or(Value::I64(n)),
        Value::U8(_) => u8::try_from(n).map(Value::U8).unwrap_or(Value::I64(n)),
        Value::Bool(_) => Value::Bool(n != 0),
        _ => return None,
    })
}

/// Re-wrap an `i128` using the same `Value` variant it originally had,
/// widening when a narrowed template type cannot hold `n` without truncation.
#[inline]
pub fn wrap_like_i128(template: &Value, n: i128) -> Option<Value> {
    Some(match template {
        Value::Number(_) => Value::Number(n as f64),
        Value::I128(_) => Value::I128(n),
        Value::I64(_) => i64::try_from(n).map(Value::I64).unwrap_or(Value::I128(n)),
        Value::I32(_) => i32::try_from(n)
            .map(Value::I32)
            .unwrap_or_else(|_| i64::try_from(n).map(Value::I64).unwrap_or(Value::I128(n))),
        Value::I16(_) => i16::try_from(n)
            .map(Value::I16)
            .unwrap_or_else(|_| i64::try_from(n).map(Value::I64).unwrap_or(Value::I128(n))),
        Value::I8(_) => i8::try_from(n)
            .map(Value::I8)
            .unwrap_or_else(|_| i64::try_from(n).map(Value::I64).unwrap_or(Value::I128(n))),
        Value::U128(_) => Value::U128(n as u128),
        Value::U64(_) => u64::try_from(n)
            .map(Value::U64)
            .unwrap_or_else(|_| i64::try_from(n).map(Value::I64).unwrap_or(Value::I128(n))),
        Value::U32(_) => u32::try_from(n)
            .map(Value::U32)
            .unwrap_or_else(|_| i64::try_from(n).map(Value::I64).unwrap_or(Value::I128(n))),
        Value::U16(_) => u16::try_from(n)
            .map(Value::U16)
            .unwrap_or_else(|_| i64::try_from(n).map(Value::I64).unwrap_or(Value::I128(n))),
        Value::U8(_) => u8::try_from(n)
            .map(Value::U8)
            .unwrap_or_else(|_| i64::try_from(n).map(Value::I64).unwrap_or(Value::I128(n))),
        Value::Bool(_) => Value::Bool(n != 0),
        _ => return None,
    })
}

#[inline]
fn eval_op(op: FastOp, l: i64, r: i64) -> Option<i64> {
    Some(match op {
        FastOp::Add => l.checked_add(r)?,
        FastOp::Sub => l.checked_sub(r)?,
        FastOp::Mul => l.checked_mul(r)?,
        FastOp::Div => {
            if r == 0 {
                return None;
            }
            l.checked_div(r)?
        }
        FastOp::Mod => {
            if r == 0 {
                return None;
            }
            l.checked_rem(r)?
        }
        FastOp::BitAnd => l & r,
        FastOp::BitOr => l | r,
        FastOp::BitXor => l ^ r,
        // Any other count is an error, which the slow path raises.
        FastOp::Shl if (0..64).contains(&r) => l << r,
        FastOp::Shr if (0..64).contains(&r) => l >> r,
        FastOp::Shl | FastOp::Shr => return None,
        FastOp::Eq => i64::from(l == r),
        FastOp::Ne => i64::from(l != r),
        FastOp::Lt => i64::from(l < r),
        FastOp::Le => i64::from(l <= r),
        FastOp::Gt => i64::from(l > r),
        FastOp::Ge => i64::from(l >= r),
        FastOp::And => i64::from(l != 0 && r != 0),
        FastOp::Or => i64::from(l != 0 || r != 0),
    })
}

#[inline]
fn eval_expr(expr: &FastExpr, regs: &[i64]) -> Option<i64> {
    match expr {
        FastExpr::Const(n) => i64::try_from(*n).ok(),
        FastExpr::Var(slot) => Some(unsafe { *regs.get_unchecked(*slot) }),
        FastExpr::Unary(op, inner) => {
            let v = eval_expr(inner, regs)?;
            Some(match op {
                FastUnaryOp::Neg => v.checked_neg()?,
                FastUnaryOp::Not => i64::from(v == 0),
                FastUnaryOp::BitNot => !v,
            })
        }
        FastExpr::Binary(op, lhs, rhs) => {
            let l = eval_expr(lhs, regs)?;
            match op {
                FastOp::And if l == 0 => return Some(0),
                FastOp::Or if l != 0 => return Some(1),
                _ => {}
            }
            let r = eval_expr(rhs, regs)?;
            eval_op(*op, l, r)
        }
    }
}

#[inline]
fn eval_op_i128(op: FastOp, l: i128, r: i128) -> Option<i128> {
    Some(match op {
        FastOp::Add => l.checked_add(r)?,
        FastOp::Sub => l.checked_sub(r)?,
        FastOp::Mul => l.checked_mul(r)?,
        FastOp::Div => {
            if r == 0 {
                return None;
            }
            l.checked_div(r)?
        }
        FastOp::Mod => {
            if r == 0 {
                return None;
            }
            l.checked_rem(r)?
        }
        FastOp::BitAnd => l & r,
        FastOp::BitOr => l | r,
        FastOp::BitXor => l ^ r,
        // The width of the operand is not known here. These give the same
        // result in every integer type; the slow path does the rest.
        FastOp::Shl if (0..8).contains(&r) && (0..=127).contains(&(l << r)) => l << r,
        FastOp::Shr if (0..8).contains(&r) => l >> r,
        FastOp::Shl | FastOp::Shr => return None,
        FastOp::Eq => i128::from(l == r),
        FastOp::Ne => i128::from(l != r),
        FastOp::Lt => i128::from(l < r),
        FastOp::Le => i128::from(l <= r),
        FastOp::Gt => i128::from(l > r),
        FastOp::Ge => i128::from(l >= r),
        FastOp::And => i128::from(l != 0 && r != 0),
        FastOp::Or => i128::from(l != 0 || r != 0),
    })
}

#[inline]
fn eval_expr_i128(expr: &FastExpr, regs: &[i128]) -> Option<i128> {
    match expr {
        FastExpr::Const(n) => Some(*n),
        FastExpr::Var(slot) => Some(unsafe { *regs.get_unchecked(*slot) }),
        FastExpr::Unary(op, inner) => {
            let v = eval_expr_i128(inner, regs)?;
            Some(match op {
                FastUnaryOp::Neg => v.checked_neg()?,
                FastUnaryOp::Not => i128::from(v == 0),
                // In an unsigned type the result depends on the width.
                FastUnaryOp::BitNot if v < 0 => !v,
                FastUnaryOp::BitNot => return None,
            })
        }
        FastExpr::Binary(op, lhs, rhs) => {
            let l = eval_expr_i128(lhs, regs)?;
            match op {
                FastOp::And if l == 0 => return Some(0),
                FastOp::Or if l != 0 => return Some(1),
                _ => {}
            }
            let r = eval_expr_i128(rhs, regs)?;
            eval_op_i128(*op, l, r)
        }
    }
}

fn exec_stmt_i128(
    stmt: &FastStmt,
    regs: &mut [i128],
    fits: &dyn Fn(usize, i128) -> bool,
) -> Option<FastFlow> {
    match stmt {
        FastStmt::Assign(slot, rhs) => {
            let v = eval_expr_i128(rhs, regs)?;
            if !fits(*slot, v) {
                return None;
            }
            unsafe { *regs.get_unchecked_mut(*slot) = v };
            Some(FastFlow::Next)
        }
        FastStmt::AssignOp(slot, op, rhs) => {
            let cur = unsafe { *regs.get_unchecked(*slot) };
            let r = eval_expr_i128(rhs, regs)?;
            let next = eval_op_i128(*op, cur, r)?;
            if !fits(*slot, next) {
                return None;
            }
            unsafe { *regs.get_unchecked_mut(*slot) = next };
            Some(FastFlow::Next)
        }
        FastStmt::Block(stmts) => {
            for s in stmts {
                match exec_stmt_i128(s, regs, fits)? {
                    FastFlow::Next => {}
                    flow => return Some(flow),
                }
            }
            Some(FastFlow::Next)
        }
        FastStmt::If {
            cond,
            then_b,
            else_b,
        } => {
            if eval_expr_i128(cond, regs)? != 0 {
                exec_stmt_i128(then_b, regs, fits)
            } else if let Some(eb) = else_b {
                exec_stmt_i128(eb, regs, fits)
            } else {
                Some(FastFlow::Next)
            }
        }
        FastStmt::While { cond, body } => {
            while eval_expr_i128(cond, regs)? != 0 {
                match exec_stmt_i128(body, regs, fits)? {
                    FastFlow::Next | FastFlow::Continue => {}
                    FastFlow::Break => break,
                }
            }
            Some(FastFlow::Next)
        }
        FastStmt::ForRange {
            var_slot,
            start,
            end,
            inclusive,
            body,
        } => {
            let mut cur = eval_expr_i128(start, regs)?;
            let end_val = eval_expr_i128(end, regs)?;
            let limit = if *inclusive {
                end_val.checked_add(1)?
            } else {
                end_val
            };
            while cur < limit {
                unsafe { *regs.get_unchecked_mut(*var_slot) = cur };
                match exec_stmt_i128(body, regs, fits)? {
                    FastFlow::Next | FastFlow::Continue => {}
                    FastFlow::Break => break,
                }
                cur = cur.checked_add(1)?;
            }
            Some(FastFlow::Next)
        }
        FastStmt::Break => Some(FastFlow::Break),
        FastStmt::Continue => Some(FastFlow::Continue),
    }
}

fn exec_stmt(stmt: &FastStmt, regs: &mut [i64]) -> Option<FastFlow> {
    match stmt {
        FastStmt::Assign(slot, rhs) => {
            let v = eval_expr(rhs, regs)?;
            unsafe { *regs.get_unchecked_mut(*slot) = v };
            Some(FastFlow::Next)
        }
        FastStmt::AssignOp(slot, op, rhs) => {
            let cur = unsafe { *regs.get_unchecked(*slot) };
            let r = eval_expr(rhs, regs)?;
            let next = eval_op(*op, cur, r)?;
            unsafe { *regs.get_unchecked_mut(*slot) = next };
            Some(FastFlow::Next)
        }
        FastStmt::Block(stmts) => {
            for s in stmts {
                match exec_stmt(s, regs)? {
                    FastFlow::Next => {}
                    flow => return Some(flow),
                }
            }
            Some(FastFlow::Next)
        }
        FastStmt::If {
            cond,
            then_b,
            else_b,
        } => {
            if eval_expr(cond, regs)? != 0 {
                exec_stmt(then_b, regs)
            } else if let Some(eb) = else_b {
                exec_stmt(eb, regs)
            } else {
                Some(FastFlow::Next)
            }
        }
        FastStmt::While { cond, body } => {
            while eval_expr(cond, regs)? != 0 {
                match exec_stmt(body, regs)? {
                    FastFlow::Next | FastFlow::Continue => {}
                    FastFlow::Break => break,
                }
            }
            Some(FastFlow::Next)
        }
        FastStmt::ForRange {
            var_slot,
            start,
            end,
            inclusive,
            body,
        } => {
            let mut cur = eval_expr(start, regs)?;
            let end_val = eval_expr(end, regs)?;
            let limit = if *inclusive {
                end_val.checked_add(1)?
            } else {
                end_val
            };
            while cur < limit {
                unsafe { *regs.get_unchecked_mut(*var_slot) = cur };
                match exec_stmt(body, regs)? {
                    FastFlow::Next | FastFlow::Continue => {}
                    FastFlow::Break => break,
                }
                cur = cur.checked_add(1)?;
            }
            Some(FastFlow::Next)
        }
        FastStmt::Break => Some(FastFlow::Break),
        FastStmt::Continue => Some(FastFlow::Continue),
    }
}

impl CompiledIntLoop {
    pub fn compile_for_range(
        var_name: &str,
        start_num: i64,
        limit: i64,
        body: &Stmt,
    ) -> Option<Self> {
        let mut c = Compiler::new();
        let var_slot = c.slot_for(var_name, true);
        c.written[var_slot] = true;
        let compiled_body = c.compile_stmt(body)?;
        let entry = FastStmt::ForRange {
            var_slot,
            start: FastExpr::Const(start_num as i128),
            end: FastExpr::Const(limit as i128),
            inclusive: false,
            body: Box::new(compiled_body),
        };
        let bc = BcCompiler::new(c.var_names.len()).and_then(|mut b| {
            b.emit_stmt(&entry)?;
            Some(b.finish())
        });
        Some(Self {
            var_names: c.var_names,
            written: c.written,
            is_loop_local: c.is_loop_local,
            entry,
            bc,
        })
    }

    pub fn compile_while(cond: &Expr, body: &Stmt) -> Option<Self> {
        let mut c = Compiler::new();
        let compiled_cond = c.compile_expr(cond)?;
        let compiled_body = c.compile_stmt(body)?;
        let entry = FastStmt::While {
            cond: compiled_cond,
            body: Box::new(compiled_body),
        };
        let bc = BcCompiler::new(c.var_names.len()).and_then(|mut b| {
            b.emit_stmt(&entry)?;
            Some(b.finish())
        });
        Some(Self {
            var_names: c.var_names,
            written: c.written,
            is_loop_local: c.is_loop_local,
            entry,
            bc,
        })
    }

    /// Execute the compiled loop against `regs` using the flat register bytecode
    /// VM when available (falling back to the tree evaluator). Returns `None` if
    /// a runtime guard fails (e.g., division by zero or integer overflow).
    ///
    /// `ranges` holds the range of each variable's type. The loop gives up when
    /// a variable would leave it, so that the interpreter raises the error.
    pub fn execute(&self, regs: &mut [i64], ranges: &[(i64, i64)]) -> Option<()> {
        let check = ranges.iter().any(|&range| range != (i64::MIN, i64::MAX));
        if let Some((code, total_regs)) = &self.bc {
            let mut full = vec![0i64; *total_regs];
            full[..regs.len()].copy_from_slice(regs);
            if check {
                exec_bytecode::<true>(code, &mut full, ranges)?;
            } else {
                exec_bytecode::<false>(code, &mut full, ranges)?;
            }
            regs.copy_from_slice(&full[..regs.len()]);
            return Some(());
        }
        if check {
            // The tree evaluator does not check ranges.
            return None;
        }
        exec_stmt(&self.entry, regs).map(|_| ())
    }

    /// Execute the compiled loop using full 128-bit signed integer registers
    /// (supports `i128` and `u128` values up to `i128::MAX`).
    ///
    /// `fits` tells whether a variable's type can hold a value.
    pub fn execute_i128(
        &self,
        regs: &mut [i128],
        fits: &dyn Fn(usize, i128) -> bool,
    ) -> Option<()> {
        exec_stmt_i128(&self.entry, regs, fits).map(|_| ())
    }
}
