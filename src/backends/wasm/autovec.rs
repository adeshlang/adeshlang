//! AST-level auto-vectorization analysis for WASM (Phase 27).
//!
//! Detects simple counted `for i in 0..N` loops whose bodies are independent
//! element-wise integer ops on dense buffers. The WASM compiler consults this
//! module and emits SIMD128 loops when `simd128` is enabled.
//!
//! Fail-closed: anything uncertain stays scalar.

use crate::parsing::ast::{Expr, ExprKind, Stmt, StmtKind, TokenKind, Value};

use super::features::WasmFeatureSet;
use super::vectorize::{LoopVectorizeQuery, VectorizeDecision, decide_vectorization};

#[derive(Clone, Debug)]
pub struct AutovecPlan {
    pub remark: String,
    pub lane_count: u32,
    pub element_bytes: u32,
    pub trip_count: u32,
    pub pattern: ElementwisePattern,
}

#[derive(Clone, Debug)]
pub struct ElementwisePattern {
    pub dst: String,
    pub lhs: String,
    pub rhs: String,
    pub op: ElemOp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ElemOp {
    Add,
    Mul,
}

/// Analyze a `ForIn` range loop for SIMD lowering.
pub fn analyze_for_in(
    name: &str,
    iter: &Expr,
    body: &Stmt,
    features: &WasmFeatureSet,
) -> Option<AutovecPlan> {
    if !features.simd128 {
        return None;
    }
    let (start, end, inclusive) = match &iter.kind {
        ExprKind::Range(s, e, incl) => (s.as_ref(), e.as_ref(), *incl),
        _ => return None,
    };
    let start_n = literal_i32(start)?;
    if start_n != 0 {
        return None;
    }
    let end_n = literal_i32(end)?;
    let trip = if inclusive {
        end_n.checked_sub(start_n)?.checked_add(1)?
    } else {
        end_n.checked_sub(start_n)?
    };
    if trip <= 0 {
        return None;
    }
    let trip_u = trip as u32;
    let pattern = match_elementwise_i32(body, name)?;
    let may_alias =
        pattern.dst == pattern.lhs || pattern.dst == pattern.rhs || pattern.lhs == pattern.rhs;
    let q = LoopVectorizeQuery {
        trip_count_known: true,
        trip_count: Some(trip_u),
        independent_iterations: true,
        stride_bytes: 4,
        element_bytes: 4,
        may_alias,
        reduction: false,
        floating_point: false,
        alignment_bytes: 16,
    };
    match decide_vectorization(&q, features) {
        VectorizeDecision::Scalar { .. } => None,
        VectorizeDecision::Vectorize {
            lane_count,
            element_bytes,
            remark,
        } => Some(AutovecPlan {
            remark,
            lane_count,
            element_bytes,
            trip_count: trip_u,
            pattern,
        }),
    }
}

fn match_elementwise_i32(body: &Stmt, ivar: &str) -> Option<ElementwisePattern> {
    let stmts: Vec<&Stmt> = match &body.kind {
        StmtKind::Block(ss) => ss.iter().collect(),
        _ => vec![body],
    };
    if stmts.len() != 1 {
        return None;
    }
    match &stmts[0].kind {
        StmtKind::ExprStmt(e) => match_store_or_assign(e, ivar),
        _ => None,
    }
}

fn match_store_or_assign(e: &Expr, ivar: &str) -> Option<ElementwisePattern> {
    match &e.kind {
        // `dst[i] = a[i] + b[i]` via AssignOp(Index, =, Binary)
        ExprKind::AssignOp(left, op, right) if matches!(op, TokenKind::Equal) => {
            let dst = index_base(left, ivar)?;
            let (lhs, rhs, elem) = match_bin_index(right, ivar)?;
            Some(ElementwisePattern {
                dst,
                lhs,
                rhs,
                op: elem,
            })
        }
        // Explicit helper: `__wasm_store_i32(dst[i], i, a[i]+b[i])`
        ExprKind::Call(callee, args, _) => {
            if let ExprKind::Variable(cname) = &callee.kind {
                if cname == "__wasm_store_i32" && args.len() == 3 {
                    let dst = index_base(&args[0], ivar)?;
                    if !is_var(&args[1], ivar) {
                        return None;
                    }
                    let (lhs, rhs, elem) = match_bin_index(&args[2], ivar)?;
                    return Some(ElementwisePattern {
                        dst,
                        lhs,
                        rhs,
                        op: elem,
                    });
                }
            }
            None
        }
        _ => None,
    }
}

fn match_bin_index(e: &Expr, ivar: &str) -> Option<(String, String, ElemOp)> {
    match &e.kind {
        ExprKind::Binary(l, op, r) => {
            let elem = match op {
                TokenKind::Plus => ElemOp::Add,
                TokenKind::Star => ElemOp::Mul,
                _ => return None,
            };
            Some((index_base(l, ivar)?, index_base(r, ivar)?, elem))
        }
        _ => None,
    }
}

fn index_base(e: &Expr, ivar: &str) -> Option<String> {
    match &e.kind {
        ExprKind::Index(obj, idx) => {
            if !is_var(idx, ivar) {
                return None;
            }
            match &obj.kind {
                ExprKind::Variable(n) => Some(n.clone()),
                _ => None,
            }
        }
        _ => None,
    }
}

fn is_var(e: &Expr, name: &str) -> bool {
    matches!(&e.kind, ExprKind::Variable(n) if n == name)
}

fn literal_i32(e: &Expr) -> Option<i32> {
    match &e.kind {
        ExprKind::Literal(Value::Number(n)) => {
            if n.fract() == 0.0 && *n >= i32::MIN as f64 && *n <= i32::MAX as f64 {
                Some(*n as i32)
            } else {
                None
            }
        }
        ExprKind::Literal(Value::I32(i)) => Some(*i),
        ExprKind::Literal(Value::I64(i)) => i32::try_from(*i).ok(),
        ExprKind::Unary(TokenKind::Minus, inner) => Some(-literal_i32(inner)?),
        _ => None,
    }
}

/// Count of successfully planned autovec sites in a statement tree (diagnostics).
pub fn count_autovec_sites(stmts: &[Stmt], features: &WasmFeatureSet) -> u32 {
    let mut n = 0u32;
    for s in stmts {
        n += count_in_stmt(s, features);
    }
    n
}

fn count_in_stmt(stmt: &Stmt, features: &WasmFeatureSet) -> u32 {
    match &stmt.kind {
        StmtKind::ForIn { name, iter, body } => {
            let mut n = if analyze_for_in(name, iter, body, features).is_some() {
                1
            } else {
                0
            };
            n += count_in_stmt(body, features);
            n
        }
        StmtKind::Block(ss) => count_autovec_sites(ss, features),
        StmtKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            count_in_stmt(then_branch, features)
                + else_branch
                    .as_ref()
                    .map(|e| count_in_stmt(e, features))
                    .unwrap_or(0)
        }
        StmtKind::While { body, .. } => count_in_stmt(body, features),
        StmtKind::Function(f, _) | StmtKind::ExportDefaultFunction(f) => {
            count_autovec_sites(&f.body, features)
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parsing::ast::Span;

    fn num(n: i32) -> Expr {
        Expr {
            kind: ExprKind::Literal(Value::I32(n)),
            span: Span::default(),
        }
    }
    fn var(n: &str) -> Expr {
        Expr {
            kind: ExprKind::Variable(n.into()),
            span: Span::default(),
        }
    }
    fn index(base: &str, i: &str) -> Expr {
        Expr {
            kind: ExprKind::Index(Box::new(var(base)), Box::new(var(i))),
            span: Span::default(),
        }
    }

    #[test]
    fn detects_assignop_add() {
        let feats = WasmFeatureSet {
            simd128: true,
            ..Default::default()
        };
        let body_expr = Expr {
            kind: ExprKind::AssignOp(
                Box::new(index("dst", "i")),
                TokenKind::Equal,
                Box::new(Expr {
                    kind: ExprKind::Binary(
                        Box::new(index("a", "i")),
                        TokenKind::Plus,
                        Box::new(index("b", "i")),
                    ),
                    span: Span::default(),
                }),
            ),
            span: Span::default(),
        };
        let body = Stmt {
            kind: StmtKind::ExprStmt(body_expr),
            span: Span::default(),
        };
        let iter = Expr {
            kind: ExprKind::Range(Box::new(num(0)), Box::new(num(64)), false),
            span: Span::default(),
        };
        let plan = analyze_for_in("i", &iter, &body, &feats).expect("plan");
        assert_eq!(plan.lane_count, 4);
        assert_eq!(plan.pattern.op, ElemOp::Add);
    }
}
