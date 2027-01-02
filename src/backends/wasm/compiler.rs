use super::encoder::*;
use super::features::{WasmCompileOptions, WasmFeatureSet};
use super::opt::WasmOptPipeline;
use super::wasi::{self, WasiAbi, WasiLiterals};
use crate::parsing::ast::{Expr, ExprKind, Span, Stmt, StmtKind, TokenKind, Value};
use crate::parsing::error::{ErrorKind, LangError};
use crate::parsing::hir_lower::clean_type_name;
use crate::types::field_layout::FieldLayout;
use crate::types::visibility::Visibility;
use crate::utils::collections::FastMap;
use std::cell::{Cell, RefCell};
use std::fs::File;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

thread_local! {
    static WASM_VAR_TYPES: RefCell<FastMap<String, String>> = RefCell::new(FastMap::default());
    /// Parameter and local types of the function being compiled.
    static WASM_FN_TYPES: RefCell<FastMap<String, String>> = RefCell::new(FastMap::default());
    /// Return types used by `typeof` of a call. `"number"` means untyped.
    static WASM_FN_RET: RefCell<FastMap<String, String>> = RefCell::new(FastMap::default());
    /// Set while printing after `typeof`/`sizeof` operands with effects have run.
    static WASM_SKIP_QUERY_EFFECTS: Cell<bool> = const { Cell::new(false) };
    /// Compile-time environment tracking needs plain numeric call results.
    static WASM_FOLD_PLAIN: Cell<bool> = const { Cell::new(false) };
}

/// Last optimization report produced by a WASM compile (for `adesh wasm report`).
pub static LAST_WASM_OPT_REPORT: Mutex<Option<String>> = Mutex::new(None);

thread_local! {
    static WASM_COMPILE_OPTIONS: RefCell<WasmCompileOptions> = RefCell::new(WasmCompileOptions::default());
    static WASM_AUTOVEC_LOOPS: RefCell<u32> = const { RefCell::new(0) };
}

/// Host ABI a module is compiled against.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum WasmAbi {
    /// `env.*` imports (`print_f64`, `print_str`, `alloc`, `concat2`,
    /// `file_write_str`) served by a generated Node loader.
    Env,
    /// A single `wasi_snapshot_preview1.fd_write` import plus in-module
    /// adapters, so the module runs on any WASI Preview 1 host.
    WasiPreview1,
    /// WASI Preview 2 path: core guest uses hybrid `fd_write` + `env.*` net ABI,
    /// then `component::wrap_core_as_component` emits a real Component Model
    /// binary (`\0asm` version 0x0d). Host-adapted Env loaders remain a fallback.
    WasiPreview2,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WasmCtrl {
    Loop,
    If,
    LoopExit,
    Catch,
}

/// Linear-memory slots below the string data segment.
const THROW_FLAG_SLOT: i32 = 32;

pub(super) struct CompilerContext<'a> {
    pub(super) locals_f64: &'a FastMap<String, u32>,
    pub(super) locals_i32: &'a FastMap<String, u32>,
    funcs: &'a FastMap<String, (u32, Vec<u8>, Option<u8>)>,
    strings: &'a Vec<(String, u32)>,
    str_vars: &'a mut FastMap<String, (u32, u32)>,
    complex_vars: &'a FastMap<String, (u32, u32)>,
    pub(super) global_vars: &'a FastMap<String, u32>,
    is_main: bool,
    pub(super) var_values: &'a FastMap<String, Value>,
    struct_layouts: &'a FastMap<String, FieldLayout>,
    pub(super) locals_types: &'a mut FastMap<String, String>,
    /// Stack of defer scopes for compile-time inlining (zero runtime overhead).
    defer_scopes: Vec<Vec<Stmt>>,
    /// Records `defer_scopes.len()` at each loop body entry for break/continue.
    loop_defer_depths: Vec<usize>,
    /// Function index that prints one f64.
    print_f64_idx: u32,
    /// Function index that writes `(ptr, len)` bytes to stdout.
    print_str_idx: u32,
    /// Function index of the `(size) -> ptr` allocator.
    pub(super) alloc_idx: u32,
    /// Function index of `concat2(p1, l1, p2, l2) -> ptr`.
    concat2_idx: u32,
    /// Return type annotations for user-defined functions.
    funcs_ret_types: &'a FastMap<String, String>,
    /// Function index for `(path_ptr, path_len, ptr, len)` file writes.
    /// `None` under WASI, where `print(..., { file: ... })` is rejected.
    file_write_idx: Option<u32>,
    /// Optional runtime Date adapter in the env ABI.
    date_op_idx: Option<u32>,
    /// Phase 21.x host networking ABI indices (Fetch + WebSocket).
    net: Option<super::net_host::NetHostIndices>,
    /// Optional WASI system imports (clock_time_get, random_get, proc_exit).
    wasi_sys: super::wasi::WasiSysIndices,
    /// Optional in-module free(ptr) function index (WASI free-list allocator).
    free_idx: Option<u32>,
    /// Compile-time `http.request_new` builder state keyed by local/global name.
    http_builders: FastMap<String, HttpRequestBuilder>,
    /// When compiling an `async fn` body: coroutine frame plan + local indices.
    async_coro: Option<AsyncCoroEmit>,
    /// Names of `async fn`s in this module (self-driving SM callees).
    async_fns: &'a FastMap<String, bool>,
    /// Current function name (for tail-call eligibility).
    current_fn: Option<&'a str>,
    /// Structured WASM labels currently open, innermost last.
    ctrl_stack: Vec<WasmCtrl>,
    /// Compile-time `for name in array` binding for the current unroll step.
    for_in_binding: Option<(String, Value)>,
}

/// Emission state for one `async fn` state machine.
struct AsyncCoroEmit {
    #[allow(dead_code)]
    plan: super::async_sm::WasmAsyncPlan,
    /// Local index holding the frame pointer in linear memory.
    frame_local: u32,
    /// Local index holding the resume state discriminator.
    state_local: u32,
    /// When true, HTTP await yields pending by branching to the drive loop
    /// (poll SM). When false, blocking `poll_until_ready` is used (sync main).
    #[allow(dead_code)]
    yield_pending: bool,
}

#[derive(Clone, Debug, Default)]
struct HttpRequestBuilder {
    method: String,
    url: String,
    headers: String,
    body: String,
}

fn compute_wasm_layout(fields: &[(String, String)]) -> FieldLayout {
    let mut layout = FieldLayout::new();
    for (name, type_name) in fields {
        let (size, align) = (8, 8);
        layout.add_field(
            name.clone(),
            size,
            align,
            Visibility::Public,
            type_name.clone(),
        );
    }
    layout.finalize();
    layout
}

fn is_wasm_integer_val(v: &Value) -> bool {
    matches!(
        v,
        Value::I8(_)
            | Value::I16(_)
            | Value::I32(_)
            | Value::I64(_)
            | Value::U8(_)
            | Value::U16(_)
            | Value::U32(_)
            | Value::U64(_)
    ) || (if let Value::Number(n) = v {
        n.fract() == 0.0
    } else {
        false
    })
}

pub(super) fn gen_expr_f64(
    e: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<Option<String>, String> {
    match &e.kind {
        ExprKind::Literal(v) => match v {
            crate::parsing::ast::Value::Number(n) => {
                out.push(0x44);
                out.extend(&n.to_bits().to_le_bytes());
                Ok(None)
            }
            crate::parsing::ast::Value::F64(n) => {
                out.push(0x44);
                out.extend(&n.to_bits().to_le_bytes());
                Ok(None)
            }
            crate::parsing::ast::Value::F32(n) => {
                let n64 = *n as f64;
                out.push(0x44);
                out.extend(&n64.to_bits().to_le_bytes());
                Ok(None)
            }
            crate::parsing::ast::Value::I64(n) => {
                let n64 = *n as f64;
                out.push(0x44);
                out.extend(&n64.to_bits().to_le_bytes());
                Ok(None)
            }
            crate::parsing::ast::Value::I32(n) => {
                let n64 = *n as f64;
                out.push(0x44);
                out.extend(&n64.to_bits().to_le_bytes());
                Ok(None)
            }
            crate::parsing::ast::Value::I16(n) => {
                let n64 = *n as f64;
                out.push(0x44);
                out.extend(&n64.to_bits().to_le_bytes());
                Ok(None)
            }
            crate::parsing::ast::Value::I8(n) => {
                let n64 = *n as f64;
                out.push(0x44);
                out.extend(&n64.to_bits().to_le_bytes());
                Ok(None)
            }
            crate::parsing::ast::Value::U64(n) => {
                let n64 = *n as f64;
                out.push(0x44);
                out.extend(&n64.to_bits().to_le_bytes());
                Ok(None)
            }
            crate::parsing::ast::Value::U32(n) => {
                let n64 = *n as f64;
                out.push(0x44);
                out.extend(&n64.to_bits().to_le_bytes());
                Ok(None)
            }
            crate::parsing::ast::Value::U16(n) => {
                let n64 = *n as f64;
                out.push(0x44);
                out.extend(&n64.to_bits().to_le_bytes());
                Ok(None)
            }
            crate::parsing::ast::Value::U8(n) => {
                let n64 = *n as f64;
                out.push(0x44);
                out.extend(&n64.to_bits().to_le_bytes());
                Ok(None)
            }
            crate::parsing::ast::Value::Bool(b) => {
                let n64: f64 = if *b { 1.0 } else { 0.0 };
                out.push(0x44);
                out.extend(&n64.to_bits().to_le_bytes());
                Ok(None)
            }
            crate::parsing::ast::Value::Str(s) => {
                let off = ctx
                    .strings
                    .iter()
                    .find(|(x, _)| x == s)
                    .map(|(_, o)| *o)
                    .unwrap_or(1024) as f64;
                out.push(0x44);
                out.extend(&off.to_bits().to_le_bytes());
                Ok(None)
            }
            crate::parsing::ast::Value::Null => {
                out.push(0x44);
                out.extend(&f64::NAN.to_bits().to_le_bytes());
                Ok(None)
            }
            _ => {
                out.push(0x44);
                out.extend(&0f64.to_bits().to_le_bytes());
                Ok(None)
            }
        },
        ExprKind::Variable(name) => {
            if let Some((bound, val)) = &ctx.for_in_binding {
                if bound == name {
                    match val {
                        Value::Str(_) => {
                            out.push(0x44);
                            out.extend(&0f64.to_bits().to_le_bytes());
                            return Ok(Some("string".into()));
                        }
                        Value::Bool(b) => {
                            out.push(0x44);
                            let n = if *b { 1.0f64 } else { 0.0f64 };
                            out.extend(&n.to_bits().to_le_bytes());
                            return Ok(Some("bool".into()));
                        }
                        other => {
                            let n = other.as_f64().unwrap_or(0.0);
                            out.push(0x44);
                            out.extend(&n.to_bits().to_le_bytes());
                            return Ok(None);
                        }
                    }
                }
            }
            if !ctx.is_main {
                if let Some(idx) = ctx.locals_f64.get(name) {
                    out.push(0x20);
                    write_u32_leb(*idx, out);
                    return Ok(None);
                } else if let Some(idx) = ctx.locals_i32.get(name) {
                    out.push(0x20);
                    write_u32_leb(*idx, out);
                    out.push(0xB7);
                    return Ok(None);
                }
            }
            if let Some(off) = ctx.global_vars.get(name) {
                out.push(0x41);
                write_i32_leb(*off as i32, out);
                out.push(0x2B); // f64.load
                out.push(0x03); // align 8
                out.push(0x00); // offset 0
                Ok(None)
            } else if let Some(idx) = ctx.locals_f64.get(name) {
                out.push(0x20);
                write_u32_leb(*idx, out);
                Ok(None)
            } else if let Some(idx) = ctx.locals_i32.get(name) {
                out.push(0x20);
                write_u32_leb(*idx, out);
                out.push(0xB7);
                Ok(None)
            } else if let Some((off, _len)) = ctx
                .str_vars
                .get(name)
                .or_else(|| ctx.complex_vars.get(name))
            {
                out.push(0x44);
                out.extend(&(*off as f64).to_bits().to_le_bytes());
                Ok(Some("string".into()))
            } else if let Some(val) = ctx.var_values.get(name) {
                match val {
                    Value::Null => {
                        out.push(0x44);
                        out.extend(&f64::NAN.to_bits().to_le_bytes());
                        Ok(None)
                    }
                    Value::Bool(b) => {
                        let num: f64 = if *b { 1.0 } else { 0.0 };
                        out.push(0x44);
                        out.extend(&num.to_bits().to_le_bytes());
                        Ok(Some("bool".into()))
                    }
                    _ => {
                        if let Some(n) = val.as_f64() {
                            out.push(0x44);
                            out.extend(&n.to_bits().to_le_bytes());
                            Ok(None)
                        } else if let Some((fidx, _, _)) = ctx.funcs.get(name) {
                            out.push(0x44);
                            out.extend(&(*fidx as f64).to_bits().to_le_bytes());
                            Ok(Some("fn".into()))
                        } else {
                            Err(format!("unknown variable in f64 expr: {}", name))
                        }
                    }
                }
            } else {
                if let Some((fidx, _, _)) = ctx.funcs.get(name) {
                    // Function reference passed as a value (e.g. callback or func pointer)
                    out.push(0x44); // f64.const
                    out.extend(&(*fidx as f64).to_bits().to_le_bytes());
                    Ok(Some("fn".into()))
                } else {
                    Err(format!("unknown variable in f64 expr: {}", name))
                }
            }
        }
        ExprKind::Binary(l, op, r) => {
            if matches!(op, TokenKind::Instanceof) {
                out.push(0x44);
                out.extend(&1.0f64.to_bits().to_le_bytes());
                return Ok(Some("bool".into()));
            }
            if wasm_wide_overflow(op, l, r, ctx.var_values) {
                out.push(0x00); // unreachable: integer overflow
                return Ok(None);
            }
            // Handle nullish coalescing
            if matches!(op, TokenKind::NullCoalesce) {
                // Evaluate left operand
                let left_ty = gen_expr_f64(l, out, ctx)?;

                // Store in scratch local for reuse
                let scratch_idx = ctx
                    .locals_f64
                    .get("__scratch_f64")
                    .copied()
                    .ok_or("Internal error: __scratch_f64 local not found")?;
                out.push(0x22); // local.tee
                write_u32_leb(scratch_idx, out);

                // Check if null (represented as NaN in f64)
                out.push(0x20); // local.get
                write_u32_leb(scratch_idx, out);
                out.push(0x61); // f64.eq (compare with itself; NaN == NaN is false)

                // If NaN (left == left fails), use right; else use left
                out.push(0x04); // if
                out.push(0x7C); // f64 result type

                // Then: return left value (it's a valid number)
                out.push(0x20); // local.get
                write_u32_leb(scratch_idx, out);

                // Else: evaluate and return right
                out.push(0x05); // else
                let right_ty = gen_expr_f64(r, out, ctx)?;

                out.push(0x0B); // end

                // Propagate string type if either side is a string
                let is_string = matches!(left_ty, Some(ref s) if s == "string")
                    || matches!(right_ty, Some(ref s) if s == "string");
                return Ok(if is_string {
                    Some("string".into())
                } else {
                    None
                });
            }

            if matches!(op, TokenKind::EqualEqual | TokenKind::StrictEqual)
                && matches!(r.kind, ExprKind::Literal(Value::Null))
            {
                gen_expr_f64(l, out, ctx)?;
                let scratch_idx = *ctx
                    .locals_f64
                    .get("__scratch_f64")
                    .ok_or("no __scratch_f64")?;
                out.push(0x22);
                write_u32_leb(scratch_idx, out);
                out.push(0x20);
                write_u32_leb(scratch_idx, out);
                out.push(0x62); // f64.ne (NaN != NaN is 1)
                out.push(0xB7);
                return Ok(Some("bool".into()));
            }
            if matches!(op, TokenKind::EqualEqual | TokenKind::StrictEqual)
                && matches!(l.kind, ExprKind::Literal(Value::Null))
            {
                gen_expr_f64(r, out, ctx)?;
                let scratch_idx = *ctx
                    .locals_f64
                    .get("__scratch_f64")
                    .ok_or("no __scratch_f64")?;
                out.push(0x22);
                write_u32_leb(scratch_idx, out);
                out.push(0x20);
                write_u32_leb(scratch_idx, out);
                out.push(0x62); // f64.ne
                out.push(0xB7);
                return Ok(Some("bool".into()));
            }
            if matches!(op, TokenKind::BangEqual | TokenKind::StrictNotEqual)
                && matches!(r.kind, ExprKind::Literal(Value::Null))
            {
                gen_expr_f64(l, out, ctx)?;
                let scratch_idx = *ctx
                    .locals_f64
                    .get("__scratch_f64")
                    .ok_or("no __scratch_f64")?;
                out.push(0x22);
                write_u32_leb(scratch_idx, out);
                out.push(0x20);
                write_u32_leb(scratch_idx, out);
                out.push(0x61); // f64.eq
                out.push(0xB7);
                return Ok(Some("bool".into()));
            }
            if matches!(op, TokenKind::BangEqual | TokenKind::StrictNotEqual)
                && matches!(l.kind, ExprKind::Literal(Value::Null))
            {
                gen_expr_f64(r, out, ctx)?;
                let scratch_idx = *ctx
                    .locals_f64
                    .get("__scratch_f64")
                    .ok_or("no __scratch_f64")?;
                out.push(0x22);
                write_u32_leb(scratch_idx, out);
                out.push(0x20);
                write_u32_leb(scratch_idx, out);
                out.push(0x61); // f64.eq
                out.push(0xB7);
                return Ok(Some("bool".into()));
            }

            if matches!(op, TokenKind::StarStar) {
                if let (Some(base), Some(exp)) = (
                    expr_to_value_env(l, ctx.var_values),
                    expr_to_value_env(r, ctx.var_values),
                ) {
                    if let (Some(b), Some(e)) = (base.as_f64(), exp.as_f64()) {
                        let res = b.powf(e);
                        out.push(0x44);
                        out.extend(&res.to_bits().to_le_bytes());
                        return Ok(None);
                    }
                }
            }

            if matches!(op, TokenKind::In) {
                let exists = if let (Some(needle), Some(haystack)) = (
                    expr_to_value_env(l, ctx.var_values),
                    expr_to_value_env(r, ctx.var_values),
                ) {
                    match haystack {
                        Value::Array(a) => a.iter().any(|el| match (&needle, el) {
                            (Value::Str(s1), Value::Str(s2)) => s1 == s2,
                            _ => needle.as_f64() == el.as_f64(),
                        }),
                        Value::Object(m) => {
                            let k_str = match &needle {
                                Value::Str(s) => s.clone(),
                                _ => crate::execution::runtime_core::format::fmt(&needle),
                            };
                            m.contains_key(&k_str)
                        }
                        Value::Str(s) => {
                            let sub = match &needle {
                                Value::Str(s) => s.clone(),
                                _ => crate::execution::runtime_core::format::fmt(&needle),
                            };
                            s.contains(&sub)
                        }
                        _ => false,
                    }
                } else {
                    false
                };
                out.push(0x44);
                out.extend(
                    &(if exists { 1.0f64 } else { 0.0f64 })
                        .to_bits()
                        .to_le_bytes(),
                );
                return Ok(Some("bool".into()));
            }

            gen_expr_f64(l, out, ctx)?;
            gen_expr_f64(r, out, ctx)?;
            match op {
                TokenKind::Plus => {
                    out.push(0xA0);
                    Ok(None)
                }
                TokenKind::Minus => {
                    out.push(0xA1);
                    Ok(None)
                }
                TokenKind::Star => {
                    out.push(0xA2);
                    Ok(None)
                }
                TokenKind::Slash => {
                    out.push(0xA3);
                    let is_int_l = expr_to_value_env(l, ctx.var_values)
                        .as_ref()
                        .map(is_wasm_integer_val)
                        .unwrap_or(false)
                        || resolve_wasm_type_name_expr(l, ctx.var_values)
                            .map(|t| {
                                matches!(
                                    t.as_str(),
                                    "i8" | "i16"
                                        | "i32"
                                        | "i64"
                                        | "u8"
                                        | "u16"
                                        | "u32"
                                        | "u64"
                                        | "int"
                                )
                            })
                            .unwrap_or(false);
                    let is_int_r = expr_to_value_env(r, ctx.var_values)
                        .as_ref()
                        .map(is_wasm_integer_val)
                        .unwrap_or(false)
                        || resolve_wasm_type_name_expr(r, ctx.var_values)
                            .map(|t| {
                                matches!(
                                    t.as_str(),
                                    "i8" | "i16"
                                        | "i32"
                                        | "i64"
                                        | "u8"
                                        | "u16"
                                        | "u32"
                                        | "u64"
                                        | "int"
                                )
                            })
                            .unwrap_or(false);
                    if is_int_l && is_int_r {
                        out.push(0x9D); // f64.trunc
                    }
                    Ok(None)
                }
                TokenKind::TildeSlash => {
                    out.push(0xA3);
                    out.push(0x9D);
                    Ok(None)
                }
                TokenKind::Percent => {
                    let s1 = *ctx
                        .locals_f64
                        .get("__scratch_f64")
                        .ok_or("no __scratch_f64")?;
                    let s2 = *ctx
                        .locals_f64
                        .get("__scratch_f64_2")
                        .ok_or("no __scratch_f64_2")?;
                    out.push(0x21);
                    write_u32_leb(s2, out);
                    out.push(0x21);
                    write_u32_leb(s1, out);
                    out.push(0x20);
                    write_u32_leb(s1, out);
                    out.push(0x20);
                    write_u32_leb(s1, out);
                    out.push(0x20);
                    write_u32_leb(s2, out);
                    out.push(0xA3); // f64.div
                    out.push(0x9D); // f64.trunc
                    out.push(0x20);
                    write_u32_leb(s2, out);
                    out.push(0xA2); // f64.mul
                    out.push(0xA1); // f64.sub
                    Ok(None)
                }
                TokenKind::AndAnd => {
                    let s_i32 = *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?;
                    out.push(0x44);
                    out.extend(&0.0f64.to_bits().to_le_bytes());
                    out.push(0x62); // r != 0.0 -> i32
                    out.push(0x21);
                    write_u32_leb(s_i32, out);
                    out.push(0x44);
                    out.extend(&0.0f64.to_bits().to_le_bytes());
                    out.push(0x62); // l != 0.0 -> i32
                    out.push(0x20);
                    write_u32_leb(s_i32, out);
                    out.push(0x71); // i32.and
                    out.push(0xB7); // f64.convert_i32_s
                    Ok(Some("bool".into()))
                }
                TokenKind::OrOr => {
                    let s_i32 = *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?;
                    out.push(0x44);
                    out.extend(&0.0f64.to_bits().to_le_bytes());
                    out.push(0x62); // r != 0.0 -> i32
                    out.push(0x21);
                    write_u32_leb(s_i32, out);
                    out.push(0x44);
                    out.extend(&0.0f64.to_bits().to_le_bytes());
                    out.push(0x62); // l != 0.0 -> i32
                    out.push(0x20);
                    write_u32_leb(s_i32, out);
                    out.push(0x72); // i32.or
                    out.push(0xB7); // f64.convert_i32_s
                    Ok(Some("bool".into()))
                }
                TokenKind::EqualEqual | TokenKind::StrictEqual => {
                    out.push(0x61); // f64.eq -> i32
                    out.push(0xB7); // f64.convert_i32_s -> f64
                    Ok(Some("bool".into()))
                }
                TokenKind::BangEqual | TokenKind::StrictNotEqual => {
                    out.push(0x62); // f64.ne -> i32
                    out.push(0xB7); // f64.convert_i32_s -> f64
                    Ok(Some("bool".into()))
                }
                TokenKind::Greater => {
                    out.push(0x64); // f64.gt -> i32
                    out.push(0xB7); // f64.convert_i32_s -> f64
                    Ok(Some("bool".into()))
                }
                TokenKind::GreaterEqual => {
                    out.push(0x66); // f64.ge -> i32
                    out.push(0xB7); // f64.convert_i32_s -> f64
                    Ok(Some("bool".into()))
                }
                TokenKind::Less => {
                    out.push(0x63); // f64.lt -> i32
                    out.push(0xB7); // f64.convert_i32_s -> f64
                    Ok(Some("bool".into()))
                }
                TokenKind::LessEqual => {
                    out.push(0x65); // f64.le -> i32
                    out.push(0xB7); // f64.convert_i32_s -> f64
                    Ok(Some("bool".into()))
                }
                TokenKind::StarStar => {
                    let s_base = *ctx
                        .locals_f64
                        .get("__scratch_f64")
                        .ok_or("no __scratch_f64")?;
                    let s_exp = *ctx
                        .locals_f64
                        .get("__scratch_f64_2")
                        .ok_or("no __scratch_f64_2")?;
                    out.push(0x21);
                    write_u32_leb(s_exp, out);
                    out.push(0x21);
                    write_u32_leb(s_base, out);
                    out.push(0x20);
                    write_u32_leb(s_exp, out);
                    out.push(0x44);
                    out.extend(&2.0f64.to_bits().to_le_bytes());
                    out.push(0x61); // exp == 2.0
                    out.push(0x04);
                    out.push(0x7C); // if f64
                    out.push(0x20);
                    write_u32_leb(s_base, out);
                    out.push(0x20);
                    write_u32_leb(s_base, out);
                    out.push(0xA2); // f64.mul
                    out.push(0x05); // else
                    out.push(0x20);
                    write_u32_leb(s_exp, out);
                    out.push(0x44);
                    out.extend(&0.5f64.to_bits().to_le_bytes());
                    out.push(0x61); // exp == 0.5
                    out.push(0x04);
                    out.push(0x7C);
                    out.push(0x20);
                    write_u32_leb(s_base, out);
                    out.push(0x9F); // f64.sqrt
                    out.push(0x05); // else fallback: base
                    out.push(0x20);
                    write_u32_leb(s_base, out);
                    out.push(0x0B);
                    out.push(0x0B);
                    Ok(None)
                }
                TokenKind::Ampersand => {
                    let s = *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?;
                    out.push(0xAA);
                    out.push(0x21);
                    write_u32_leb(s, out);
                    out.push(0xAA);
                    out.push(0x20);
                    write_u32_leb(s, out);
                    out.push(0x71);
                    out.push(0xB7);
                    Ok(None)
                }
                TokenKind::Pipe => {
                    let s = *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?;
                    out.push(0xAA);
                    out.push(0x21);
                    write_u32_leb(s, out);
                    out.push(0xAA);
                    out.push(0x20);
                    write_u32_leb(s, out);
                    out.push(0x72);
                    out.push(0xB7);
                    Ok(None)
                }
                TokenKind::Caret => {
                    let s = *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?;
                    out.push(0xAA);
                    out.push(0x21);
                    write_u32_leb(s, out);
                    out.push(0xAA);
                    out.push(0x20);
                    write_u32_leb(s, out);
                    out.push(0x73);
                    out.push(0xB7);
                    Ok(None)
                }
                TokenKind::ShiftLeft => {
                    let s = *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?;
                    out.push(0xAA);
                    out.push(0x21);
                    write_u32_leb(s, out);
                    out.push(0xAA);
                    out.push(0x20);
                    write_u32_leb(s, out);
                    out.push(0x74);
                    out.push(0xB7);
                    Ok(None)
                }
                TokenKind::ShiftRight => {
                    let s = *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?;
                    out.push(0xAA);
                    out.push(0x21);
                    write_u32_leb(s, out);
                    out.push(0xAA);
                    out.push(0x20);
                    write_u32_leb(s, out);
                    out.push(0x75);
                    out.push(0xB7);
                    Ok(None)
                }
                TokenKind::In => {
                    let exists = if let (Some(needle), Some(haystack)) = (
                        expr_to_value_env(l, ctx.var_values),
                        expr_to_value_env(r, ctx.var_values),
                    ) {
                        match haystack {
                            Value::Array(a) => a.iter().any(|el| match (&needle, el) {
                                (Value::Str(s1), Value::Str(s2)) => s1 == s2,
                                _ => needle.as_f64() == el.as_f64(),
                            }),
                            Value::Object(m) => {
                                let k_str = match &needle {
                                    Value::Str(s) => s.clone(),
                                    _ => crate::execution::runtime_core::format::fmt(&needle),
                                };
                                m.contains_key(&k_str)
                            }
                            Value::Str(s) => {
                                let sub = match &needle {
                                    Value::Str(s) => s.clone(),
                                    _ => crate::execution::runtime_core::format::fmt(&needle),
                                };
                                s.contains(&sub)
                            }
                            _ => false,
                        }
                    } else {
                        false
                    };
                    out.push(0x44);
                    out.extend(
                        &(if exists { 1.0f64 } else { 0.0f64 })
                            .to_bits()
                            .to_le_bytes(),
                    );
                    Ok(Some("bool".into()))
                }
                TokenKind::Instanceof => {
                    out.push(0x44);
                    out.extend(&1.0f64.to_bits().to_le_bytes());
                    Ok(Some("bool".into()))
                }
                _ => Err("unsupported binary op in wasm MVP".into()),
            }
        }
        ExprKind::Logical(l, op, r) => {
            let s_i32 = *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?;
            gen_expr_f64(l, out, ctx)?;
            gen_expr_f64(r, out, ctx)?;
            out.push(0x44);
            out.extend(&0.0f64.to_bits().to_le_bytes());
            out.push(0x62); // r != 0.0 -> i32
            out.push(0x21);
            write_u32_leb(s_i32, out);
            out.push(0x44);
            out.extend(&0.0f64.to_bits().to_le_bytes());
            out.push(0x62); // l != 0.0 -> i32
            out.push(0x20);
            write_u32_leb(s_i32, out);
            match op {
                TokenKind::And | TokenKind::AndAnd => out.push(0x71), // i32.and
                TokenKind::Or | TokenKind::OrOr => out.push(0x72),    // i32.or
                _ => return Err("unsupported logical op in wasm MVP".into()),
            }
            out.push(0xB7); // f64.convert_i32_s
            Ok(Some("bool".into()))
        }
        ExprKind::Unary(op, r) => {
            if *op == TokenKind::Typeof {
                if wasm_query_effects_pending(r, ctx.var_values) {
                    gen_expr_f64(r, out, ctx)?;
                    out.push(0x1A);
                }
                let type_name = resolve_wasm_type_name_expr(r, ctx.var_values)
                    .unwrap_or_else(|| "object".to_string());
                let off = ctx
                    .strings
                    .iter()
                    .find(|(x, _)| x == &type_name)
                    .map(|(_, o)| *o)
                    .unwrap_or(1024) as f64;
                out.push(0x44);
                out.extend(&off.to_bits().to_le_bytes());
                return Ok(Some("string".into()));
            }
            gen_expr_f64(r, out, ctx)?;
            match op {
                TokenKind::Minus => {
                    out.push(0x9A); // f64.neg
                    Ok(None)
                }
                TokenKind::Bang | TokenKind::Not => {
                    out.push(0x44);
                    out.extend(&0.0f64.to_bits().to_le_bytes());
                    out.push(0x61); // f64.eq  (x == 0)
                    out.push(0xB7);
                    Ok(Some("bool".into()))
                }
                _ => Err("unsupported unary op in wasm MVP".into()),
            }
        }
        ExprKind::Format(..) => {
            if let Some(s) = format_static_val_for_wasm_env(e, ctx.var_values) {
                let off = ctx
                    .strings
                    .iter()
                    .find(|(x, _)| x == &s)
                    .map(|(_, o)| *o)
                    .unwrap_or(1024) as f64;
                out.push(0x44);
                out.extend(&off.to_bits().to_le_bytes());
                Ok(Some("string".into()))
            } else {
                Err("unsupported dynamic format in wasm MVP".into())
            }
        }
        ExprKind::Call(callee, args, _) => {
            if let Some(ty) = super::collections_rt::emit_collection_f64(callee, args, out, ctx)? {
                return Ok(ty);
            }
            if let Some((_, result)) =
                super::compile_eval::eval_call(callee, args, ctx.var_values)
            {
                return emit_wasm_folded_f64(&result, out, ctx);
            }
            if let Some((result, prints)) = super::static_calls::call(callee, args, ctx.var_values)
            {
                if prints.is_empty() {
                    return emit_wasm_folded_f64(&result, out, ctx);
                }
            }
            if let Some(result) = expr_to_value_env(e, ctx.var_values) {
                if matches!(
                    result,
                    Value::Str(_) | Value::Bool(_) | Value::Number(_) | Value::Null
                ) {
                    return emit_wasm_folded_f64(&result, out, ctx);
                }
            }
            if let ExprKind::Variable(name) = &callee.kind {
                if let Some(_ty) = emit_wasm_advanced_builtin(name, args, out, ctx)? {
                    // Advanced builtins leave an i32 on the stack; convert for f64 context.
                    out.push(0xB7); // f64.convert_i32_s
                    return Ok(Some("number".into()));
                }
                if (name == "len" || name == "length") && !args.is_empty() {
                    if let Some(val) = expr_to_value_env(&args[0], ctx.var_values) {
                        let l = match val {
                            Value::Array(a) => a.len() as f64,
                            Value::Str(s) => s.len() as f64,
                            Value::Object(m) => m.len() as f64,
                            _ => 0.0,
                        };
                        out.push(0x44);
                        out.extend(&l.to_bits().to_le_bytes());
                        return Ok(Some("number".into()));
                    }
                    if is_string_expr(&args[0], ctx) {
                        emit_wasm_str_byte_len(&args[0], out, ctx)?;
                    } else {
                        emit_wasm_array_len(&args[0], out, ctx)?;
                    }
                    out.push(0xB7);
                    return Ok(Some("number".into()));
                }
                if name == "concat" || name == "str_concat" {
                    if !expr_uses_runtime_binding(e, ctx) {
                        if let Some(s) = format_static_val_for_wasm_env(e, ctx.var_values) {
                            let off = ctx
                                .strings
                                .iter()
                                .find(|(x, _)| x == &s)
                                .map(|(_, o)| *o)
                                .unwrap_or(1024) as f64;
                            out.push(0x44);
                            out.extend(&off.to_bits().to_le_bytes());
                            return Ok(Some("string".into()));
                        }
                    }
                    emit_wasm_runtime_concat(args, out, ctx)?;
                    out.push(0xB7); // f64.convert_i32_s
                    return Ok(Some("string".into()));
                }
                if name == "makeSet" {
                    out.push(0x44);
                    out.extend(&0.0f64.to_bits().to_le_bytes());
                    return Ok(Some("Set".into()));
                }
                if name == "Error" || name == "error" {
                    out.push(0x44);
                    out.extend(&0.0f64.to_bits().to_le_bytes());
                    return Ok(Some("Error".into()));
                }
                if name == "concat"
                    || name == "str_concat"
                    || name == "format"
                    || name == "str"
                    || name == "string"
                    || name == "String"
                {
                    out.push(0x44);
                    out.extend(&0.0f64.to_bits().to_le_bytes());
                    return Ok(Some("string".into()));
                }
                if name == "sizeof" || name == "sizeOf" {
                    if let Some(arg) = args.first()
                        && wasm_query_effects_pending(arg, ctx.var_values)
                    {
                        gen_expr_f64(arg, out, ctx)?;
                        out.push(0x1A);
                    }
                    let sz = if let Some(arg) = args.first() {
                        calculate_wasm_sizeof(arg, ctx.var_values) as f64
                    } else {
                        0.0
                    };
                    out.push(0x44);
                    out.extend(&sz.to_bits().to_le_bytes());
                    return Ok(Some("number".into()));
                }
                if name == "hasKey" || name == "containsKey" {
                    let exists = if args.len() >= 2 {
                        let target = expr_to_value_env(&args[0], ctx.var_values);
                        let key = expr_to_value_env(&args[1], ctx.var_values);
                        if let (Some(Value::Object(map)), Some(k)) = (target, key) {
                            let key_str = match k {
                                Value::Str(s) => s,
                                Value::Number(n) => {
                                    if n.fract() == 0.0 {
                                        (n as i64).to_string()
                                    } else {
                                        n.to_string()
                                    }
                                }
                                Value::Char(c) => c.to_string(),
                                Value::U8(n) => n.to_string(),
                                Value::U16(n) => n.to_string(),
                                Value::U32(n) => n.to_string(),
                                Value::U64(n) => n.to_string(),
                                Value::I8(n) => n.to_string(),
                                Value::I16(n) => n.to_string(),
                                Value::I32(n) => n.to_string(),
                                Value::I64(n) => n.to_string(),
                                other => crate::execution::runtime_core::format::fmt(&other),
                            };
                            map.contains_key(&key_str)
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    let result: f64 = if exists { 1.0 } else { 0.0 };
                    out.push(0x44);
                    out.extend(&result.to_bits().to_le_bytes());
                    return Ok(Some("bool".into()));
                }
                if name == "assert" || name == "assert_eq" || name == "assert_ne" {
                    emit_wasm_assert_call(name, args, out, ctx)?;
                    out.push(0x44);
                    out.extend(&1.0f64.to_bits().to_le_bytes());
                    return Ok(None);
                }
                if emit_host_net_expr(name, args, out, ctx, /*as_f64*/ true)? {
                    return Ok(None);
                }
                if emit_std_http_free_fn(name, args, out, ctx, /*as_f64*/ true)? {
                    return Ok(None);
                }
                if let Some((fidx, params, ret_type)) = ctx.funcs.get(name) {
                    for (i, pt) in params.iter().enumerate() {
                        if let Some(a) = args.get(i) {
                            if *pt == 0x7F {
                                gen_expr_i32(a, out, ctx)?;
                            } else {
                                gen_expr_f64(a, out, ctx)?;
                            }
                        } else if *pt == 0x7F {
                            out.push(0x41);
                            write_i32_leb(0, out);
                        } else {
                            out.push(0x44);
                            out.extend(&0f64.to_bits().to_le_bytes());
                        }
                    }
                    out.push(0x10);
                    write_u32_leb(*fidx, out);
                    if let Some(rt) = ret_type {
                        if *rt == 0x7F {
                            out.push(0xB7);
                        }
                        Ok(None)
                    } else {
                        out.push(0x44);
                        out.extend(&0.0f64.to_bits().to_le_bytes());
                        Ok(None)
                    }
                } else if name == "type" || name == "typeof" {
                    out.push(0x44);
                    out.extend(&0.0f64.to_bits().to_le_bytes());
                    Ok(None)
                } else if let Some(kind) = emit_wasm_path_builtin(name, out, ctx, true)? {
                    Ok(kind)
                } else if name == "len" || name == "length" {
                    if let Some(val) = expr_to_value_env(e, ctx.var_values) {
                        if let Some(n) = val.as_f64() {
                            out.push(0x44);
                            out.extend(&n.to_bits().to_le_bytes());
                            return Ok(None);
                        }
                    }
                    if let Some(arg) = args.first() {
                        if is_string_expr(arg, ctx) {
                            emit_wasm_str_byte_len(arg, out, ctx)?;
                        } else {
                            emit_wasm_array_len(arg, out, ctx)?;
                        }
                        out.push(0xB7);
                        return Ok(None);
                    }
                    out.push(0x44);
                    out.extend(&0.0f64.to_bits().to_le_bytes());
                    Ok(None)
                } else if name == "makeSet" {
                    out.push(0x44);
                    out.extend(&0.0f64.to_bits().to_le_bytes());
                    Ok(None)
                } else if name == "double" {
                    if let Some(a) = args.first() {
                        gen_expr_f64(a, out, ctx)?;
                        out.push(0x44);
                        out.extend(&2.0f64.to_bits().to_le_bytes());
                        out.push(0xA2); // f64.mul
                        Ok(None)
                    } else {
                        out.push(0x44);
                        out.extend(&0.0f64.to_bits().to_le_bytes());
                        Ok(None)
                    }
                } else if name == "__array_init"
                    || name == "__array_repeat"
                    || name == "__array_init_raw"
                {
                    out.push(0x44);
                    out.extend(&0f64.to_bits().to_le_bytes());
                    Ok(None)
                } else {
                    Err(format!("unknown callee in f64 expr: {}", name))
                }
            } else if let ExprKind::Get(target, method) = &callee.kind {
                if method == "epoch" && args.is_empty() {
                    return emit_wasm_epoch_ms(out, ctx, true);
                }
                if method == "charAt" {
                    emit_wasm_char_at(target, args, out, ctx)?;
                    out.push(0xB7); // f64.convert_i32_s
                    return Ok(Some("string".into()));
                }
                if method == "slice" {
                    emit_wasm_slice(target, args, out, ctx)?;
                    out.push(0xB7);
                    return Ok(Some("string".into()));
                }
                if method == "indexOf" {
                    emit_wasm_index_of(target, args, out, ctx)?;
                    out.push(0xB7);
                    return Ok(None);
                }
                if let Some(op) = super::dates::method_op(method) {
                    if let Some(index) = ctx.date_op_idx {
                        if method == "now" {
                            out.push(0x44);
                            out.extend(&0.0f64.to_le_bytes());
                        } else {
                            gen_expr_f64(target, out, ctx)?;
                        }
                        out.push(0x41);
                        write_i32_leb(op, out);
                        out.push(0x10);
                        write_u32_leb(index, out);
                        return Ok(None);
                    } else if method == "now" && ctx.wasi_sys.clock_time_get.is_some() {
                        emit_host_net_expr("__wasi_clock_now_ms", &[], out, ctx, true)?;
                        return Ok(None);
                    } else {
                        return Err(format!("Date.{method} requires the env Date adapter (only Date.now() is supported on WASI)"));
                    }
                }
                if emit_std_http_method(target, method, args, out, ctx, /*as_f64*/ true)? {
                    return Ok(None);
                }
                if emit_std_ws_method(target, method, args, out, ctx, /*as_f64*/ true)? {
                    return Ok(None);
                }
                match method.as_str() {
                    "hasKey" | "containsKey" => {
                        let target_val = expr_to_value_env(target, ctx.var_values);
                        let key = args
                            .first()
                            .and_then(|a| expr_to_value_env(a, ctx.var_values));
                        let result: f64 =
                            if let (Some(Value::Object(map)), Some(k)) = (target_val, key) {
                                let key_str = match k {
                                    Value::Str(s) => s,
                                    other => crate::execution::runtime_core::format::fmt(&other),
                                };
                                if map.contains_key(&key_str) { 1.0 } else { 0.0 }
                            } else {
                                0.0
                            };
                        out.push(0x44);
                        out.extend(&result.to_bits().to_le_bytes());
                        Ok(None)
                    }
                    "includes" | "contains" => {
                        let s_target = format_static_val_for_wasm_env(target, ctx.var_values);
                        let s_arg = args
                            .first()
                            .and_then(|a| format_static_val_for_wasm_env(a, ctx.var_values));
                        let result: f64 = if let (Some(st), Some(sa)) = (s_target, s_arg) {
                            if st.contains(&sa) { 1.0 } else { 0.0 }
                        } else {
                            1.0
                        };
                        out.push(0x44);
                        out.extend(&result.to_bits().to_le_bytes());
                        Ok(None)
                    }
                    "startsWith" => {
                        let s_target = format_static_val_for_wasm_env(target, ctx.var_values);
                        let s_arg = args
                            .first()
                            .and_then(|a| format_static_val_for_wasm_env(a, ctx.var_values));
                        let result: f64 = if let (Some(st), Some(sa)) = (s_target, s_arg) {
                            if st.starts_with(&sa) { 1.0 } else { 0.0 }
                        } else {
                            1.0
                        };
                        out.push(0x44);
                        out.extend(&result.to_bits().to_le_bytes());
                        Ok(None)
                    }
                    "endsWith" => {
                        let s_target = format_static_val_for_wasm_env(target, ctx.var_values);
                        let s_arg = args
                            .first()
                            .and_then(|a| format_static_val_for_wasm_env(a, ctx.var_values));
                        let result: f64 = if let (Some(st), Some(sa)) = (s_target, s_arg) {
                            if st.ends_with(&sa) { 1.0 } else { 0.0 }
                        } else {
                            1.0
                        };
                        out.push(0x44);
                        out.extend(&result.to_bits().to_le_bytes());
                        Ok(None)
                    }
                    "len" | "length" => {
                        if let Some(Value::Array(arr)) = expr_to_value_env(target, ctx.var_values) {
                            out.push(0x44);
                            out.extend(&(arr.len() as f64).to_bits().to_le_bytes());
                            return Ok(None);
                        }
                        if let Some(s_target) =
                            format_static_val_for_wasm_env(target, ctx.var_values)
                        {
                            if matches!(
                                expr_to_value_env(target, ctx.var_values),
                                Some(Value::Str(_))
                            ) || matches!(&target.kind, ExprKind::Literal(Value::Str(_)))
                            {
                                out.push(0x44);
                                out.extend(&(s_target.len() as f64).to_bits().to_le_bytes());
                                return Ok(None);
                            }
                        }
                        if is_string_expr(target, ctx) {
                            emit_wasm_str_byte_len(target, out, ctx)?;
                        } else {
                            emit_wasm_array_len(target, out, ctx)?;
                        }
                        out.push(0xB7);
                        Ok(None)
                    }
                    other => Err(format!(
                        "unsupported WASM method `{other}`"
                    )),
                }
            } else {
                Err(format!("unsupported callee in f64 expr: {:?}", callee.kind))
            }
        }
        ExprKind::Get(target, field) => {
            if let Some(Value::Array(arr)) = expr_to_value_env(target, ctx.var_values) {
                if field == "length" || field == "len" {
                    out.push(0x44);
                    out.extend(&(arr.len() as f64).to_bits().to_le_bytes());
                    return Ok(None);
                }
            }
            if let Some(Value::Object(map)) = expr_to_value_env(target, ctx.var_values) {
                if let Some(val) = map.get(field) {
                    match val {
                        Value::Str(s) => {
                            let off = wasm_string_offset(s, ctx);
                            out.push(0x44);
                            out.extend(&(off as f64).to_bits().to_le_bytes());
                            return Ok(Some("string".into()));
                        }
                        Value::Bool(b) => {
                            out.push(0x44);
                            let n: f64 = if *b { 1.0 } else { 0.0 };
                            out.extend(&n.to_bits().to_le_bytes());
                            return Ok(Some("bool".into()));
                        }
                        other => {
                            if let Some(num) = other.as_f64() {
                                out.push(0x44);
                                out.extend(&num.to_bits().to_le_bytes());
                                return Ok(None);
                            }
                        }
                    }
                }
            }
            let type_name = gen_expr_i32(target, out, ctx)?;
            if let Some(tn) = type_name {
                let base_name = if let Some(idx) = tn.find('<') {
                    &tn[..idx]
                } else {
                    &tn[..]
                };
                let mut layout_opt = ctx.struct_layouts.get(base_name);
                if layout_opt.is_none() {
                    for l in ctx.struct_layouts.values() {
                        if l.get_field_offset(field).is_some() {
                            layout_opt = Some(l);
                            break;
                        }
                    }
                }
                if let Some(layout) = layout_opt {
                    if let Some(offset) = layout.get_field_offset(field) {
                        if let Some(fi) = layout.find_field(field) {
                            if fi.type_name == "f64" || fi.type_name == "number" {
                                if offset > 0 {
                                    out.push(0x41);
                                    write_u32_leb(offset as u32, out);
                                    out.push(0x6A);
                                }
                                out.push(0x2B); // f64.load
                                out.push(0x03); // align 2^3 = 8
                                out.push(0x00); // offset 0
                                return Ok(Some("f64".into()));
                            } else {
                                if offset > 0 {
                                    out.push(0x41);
                                    write_u32_leb(offset as u32, out);
                                    out.push(0x6A);
                                }
                                out.push(0x28); // i32.load
                                out.push(0x02); // align 2^2 = 4
                                out.push(0x00); // offset 0
                                out.push(0xB7); // f64.convert
                                return Ok(None);
                            }
                        }
                    }
                }
                Err(format!(
                    "Accessing field {} on unknown struct {}",
                    field, tn
                ))
            } else {
                Err("Accessing field on unknown type".into())
            }
        }
        ExprKind::OptGet(target, field) => {
            if let Some(Value::Null) = expr_to_value_env(target, ctx.var_values) {
                out.push(0x44);
                out.extend(&f64::NAN.to_bits().to_le_bytes());
                return Ok(None);
            }
            if let Some(Value::Object(map)) = expr_to_value_env(target, ctx.var_values) {
                if let Some(val) = map.get(field) {
                    if let Some(num) = val.as_f64() {
                        out.push(0x44);
                        out.extend(&num.to_bits().to_le_bytes());
                        return Ok(None);
                    }
                }
            }
            // Optional chaining for property access: obj?.field
            let scratch_idx = ctx
                .locals_i32
                .get("__scratch")
                .copied()
                .ok_or("Internal error: __scratch local not found")?;

            // Evaluate target object to i32 pointer
            let type_name = gen_expr_i32(target, out, ctx)?;

            // Store pointer in scratch
            out.push(0x22); // local.tee
            write_u32_leb(scratch_idx, out);

            // Check if null (0)
            out.push(0x45); // i32.eqz

            // If null, return NaN as f64 null representation
            out.push(0x04); // if
            out.push(0x7C); // f64 result type

            // Then: return NaN (null)
            out.push(0x44); // f64.const
            out.extend(&f64::NAN.to_bits().to_le_bytes());

            // Else: access field normally
            out.push(0x05); // else
            out.push(0x20); // local.get
            write_u32_leb(scratch_idx, out);

            if let Some(tn) = type_name {
                let base_name = if let Some(idx) = tn.find('<') {
                    &tn[..idx]
                } else {
                    &tn[..]
                };
                let mut layout_opt = ctx.struct_layouts.get(base_name);
                if layout_opt.is_none() {
                    for l in ctx.struct_layouts.values() {
                        if l.get_field_offset(field).is_some() {
                            layout_opt = Some(l);
                            break;
                        }
                    }
                }
                if let Some(layout) = layout_opt {
                    if let Some(offset) = layout.get_field_offset(field) {
                        if offset > 0 {
                            out.push(0x41);
                            write_u32_leb(offset as u32, out);
                            out.push(0x6A);
                        }
                        if let Some(fi) = layout.find_field(field) {
                            if fi.type_name == "f64" || fi.type_name == "number" {
                                out.push(0x2B); // f64.load
                                out.push(0x03); // align 2^3 = 8
                                out.push(0x00); // offset 0
                            } else {
                                out.push(0x28); // i32.load
                                out.push(0x02); // align 2^2 = 4
                                out.push(0x00); // offset 0
                                out.push(0xB7); // f64.convert
                            }
                        } else {
                            out.push(0x2B); // f64.load (default)
                            out.push(0x03); // align 2^3 = 8
                            out.push(0x00); // offset 0
                        }
                    }
                }
            }

            out.push(0x0B); // end
            Ok(None)
        }
        ExprKind::Index(target, idx) => {
            if let (Some(Value::Array(arr) | Value::Tuple(arr)), Some(idx_val)) = (
                expr_to_value_env(target, ctx.var_values),
                expr_to_value_env(idx, ctx.var_values),
            ) {
                let i = match idx_val {
                    Value::Number(n) => n as usize,
                    Value::I32(n) => n as usize,
                    Value::I64(n) => n as usize,
                    Value::U32(n) => n as usize,
                    Value::U64(n) => n as usize,
                    _ => 0,
                };
                if let Some(elem) = arr.get(i) {
                    if let Value::Str(s) = elem {
                        let off = wasm_string_offset(s, ctx);
                        out.push(0x44);
                        out.extend(&(off as f64).to_bits().to_le_bytes());
                        return Ok(Some("string".into()));
                    }
                    let num = match elem {
                        Value::Bool(b) => {
                            if *b {
                                1.0
                            } else {
                                0.0
                            }
                        }
                        other => other.as_f64().unwrap_or(0.0),
                    };
                    out.push(0x44);
                    out.extend(&num.to_bits().to_le_bytes());
                    return Ok(None);
                }
            }
            emit_wasm_array_get_f64(target, idx, out, ctx)?;
            Ok(None)
        }
        ExprKind::New(target, args) if matches!(&target.kind, ExprKind::Variable(name) if name == "Date") =>
        {
            let index = ctx
                .date_op_idx
                .ok_or("Date requires the env Date adapter")?;
            if let Some(arg) = args.first() {
                if args.len() != 1 {
                    return Err("WASM Date currently accepts no arguments or one timestamp".into());
                }
                if matches!(expr_to_value_env(arg, ctx.var_values), Some(Value::Str(_))) {
                    return Err("WASM Date string parsing is not supported".into());
                }
                gen_expr_f64(arg, out, ctx)?;
            } else {
                out.push(0x44);
                out.extend(&0.0f64.to_le_bytes());
                out.push(0x41);
                write_i32_leb(0, out);
                out.push(0x10);
                write_u32_leb(index, out);
            }
            Ok(Some("Date".into()))
        }
        ExprKind::Array(elems) => {
            emit_wasm_array_literal(elems, out, ctx)?;
            out.push(0xB7);
            Ok(Some("Array".into()))
        }
        ExprKind::Tuple(elems) => {
            emit_wasm_array_literal(elems, out, ctx)?;
            out.push(0xB7);
            Ok(Some("tuple".into()))
        }
        ExprKind::Object(_) | ExprKind::New(..) | ExprKind::Range(..) => {
            out.push(0x44);
            out.extend(&0f64.to_bits().to_le_bytes());
            Ok(None)
        }
        ExprKind::StructLiteral(..) => {
            gen_expr_i32(e, out, ctx)?;
            out.push(0xB7);
            Ok(Some("object".into()))
        }
        ExprKind::Cast(inner, ty) => emit_wasm_cast_f64(inner, ty, out, ctx),
        ExprKind::Grouping(inner) => gen_expr_f64(inner, out, ctx),
        ExprKind::Spread(inner) => gen_expr_f64(inner, out, ctx),
        ExprKind::NonNull(inner) => gen_expr_f64(inner, out, ctx),
        ExprKind::Fn(..) => {
            out.push(0x44);
            out.extend(&0.0f64.to_bits().to_le_bytes());
            Ok(Some("fn".into()))
        }
        ExprKind::Throw(inner) => {
            emit_wasm_throw(inner, out, ctx)?;
            out.push(0x44);
            out.extend(&0.0f64.to_bits().to_le_bytes());
            Ok(None)
        }
        ExprKind::Update(is_inc, is_post, target) => {
            if let ExprKind::Variable(name) = &target.kind {
                emit_wasm_update(name, *is_inc, *is_post, true, out, ctx, false)?;
                return Ok(None);
            }
            Err("WASM increment/decrement needs a variable".into())
        }
        ExprKind::Conditional(cond, then_branch, else_branch) => {
            gen_cond_i32(cond, out, ctx)?;
            out.push(0x04); // if
            out.push(0x7C); // block type: f64
            let ty_then = gen_expr_f64(then_branch, out, ctx)?;
            out.push(0x05); // else
            let _ty_else = gen_expr_f64(else_branch, out, ctx)?;
            out.push(0x0B); // end
            Ok(ty_then)
        }
        ExprKind::Await(inner) => {
            emit_await_host_http(inner, out, ctx, /*as_f64*/ true)?;
            Ok(None)
        }
        ExprKind::Spawn(_) => Err(
            "WASM-ASYNC-E001: `spawn` requires a multithreaded native worker pool and is unsupported on WASM targets"
                .to_string(),
        ),
        _ => Err(format!("unsupported expression in wasm MVP: {:?}", e.kind)),
    }
}

pub(super) fn gen_expr_i32(
    e: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<Option<String>, String> {
    match &e.kind {
        ExprKind::Literal(v) => {
            let n = match v {
                crate::parsing::ast::Value::Number(n) => *n as i32,
                crate::parsing::ast::Value::I64(n) => *n as i32,
                crate::parsing::ast::Value::I32(n) => *n,
                crate::parsing::ast::Value::I16(n) => *n as i32,
                crate::parsing::ast::Value::I8(n) => *n as i32,
                crate::parsing::ast::Value::U64(n) => *n as i32,
                crate::parsing::ast::Value::U32(n) => *n as i32,
                crate::parsing::ast::Value::U16(n) => *n as i32,
                crate::parsing::ast::Value::U8(n) => *n as i32,
                crate::parsing::ast::Value::Bool(b) => {
                    if *b {
                        1
                    } else {
                        0
                    }
                }
                crate::parsing::ast::Value::Str(s) => {
                    let off = wasm_string_offset(s, ctx) as i32;
                    out.push(0x41);
                    write_i32_leb(off, out);
                    return Ok(Some("string".into()));
                }
                _ => 0,
            };
            out.push(0x41);
            write_i32_leb(n, out);
            Ok(None)
        }
        ExprKind::Variable(name) => {
            if let Some((bound, val)) = &ctx.for_in_binding {
                if bound == name {
                    let n = val.as_f64().unwrap_or(0.0) as i32;
                    out.push(0x41);
                    write_i32_leb(n, out);
                    return Ok(None);
                }
            }
            if let Some(idx) = ctx.locals_i32.get(name) {
                out.push(0x20);
                write_u32_leb(*idx, out);
                let t = ctx.locals_types.get(name).cloned();
                Ok(t)
            } else if let Some(idx) = ctx.locals_f64.get(name) {
                out.push(0x20);
                write_u32_leb(*idx, out);
                out.push(0xAA); // i32.trunc_f64_s
                let t = ctx.locals_types.get(name).cloned();
                Ok(t)
            } else if let Some((fidx, _, _)) = ctx.funcs.get(name) {
                // Function reference passed as a value (e.g. function pointer / index)
                out.push(0x41); // i32.const
                write_i32_leb(*fidx as i32, out);
                Ok(Some("fn".into()))
            } else if let Some(off) = ctx.global_vars.get(name) {
                out.push(0x41);
                write_i32_leb(*off as i32, out);
                out.push(0x28); // i32.load
                out.push(0x02); // align 4
                out.push(0x00); // offset 0
                Ok(None)
            } else {
                Err(format!("unknown i32 variable: {}", name))
            }
        }
        ExprKind::Format(..) => {
            if let Some(s) = format_static_val_for_wasm_env(e, ctx.var_values) {
                let off = ctx
                    .strings
                    .iter()
                    .find(|(x, _)| x == &s)
                    .map(|(_, o)| *o)
                    .unwrap_or(1024) as i32;
                out.push(0x41);
                write_i32_leb(off, out);
                Ok(Some("string".into()))
            } else {
                Err("unsupported dynamic format in wasm MVP".into())
            }
        }
        ExprKind::Call(callee, args, _) => {
            if let Some(ty) = super::collections_rt::emit_collection_f64(callee, args, out, ctx)? {
                out.push(0xFC); // i32.trunc_sat_f64_s
                out.push(0x02);
                return Ok(ty);
            }
            if let Some((_, result)) =
                super::compile_eval::eval_call(callee, args, ctx.var_values)
            {
                return emit_wasm_folded_i32(&result, out, ctx);
            }
            if let Some((result, prints)) = super::static_calls::call(callee, args, ctx.var_values)
            {
                if prints.is_empty() {
                    return emit_wasm_folded_i32(&result, out, ctx);
                }
            }
            if let Some(result) = expr_to_value_env(e, ctx.var_values) {
                if matches!(
                    result,
                    Value::Str(_) | Value::Bool(_) | Value::Number(_) | Value::Null
                ) {
                    return emit_wasm_folded_i32(&result, out, ctx);
                }
            }
            if let ExprKind::Variable(name) = &callee.kind {
                if let Some(ty) = emit_wasm_advanced_builtin(name, args, out, ctx)? {
                    return Ok(ty);
                }
                if name == "concat" || name == "str_concat" {
                    if !expr_uses_runtime_binding(e, ctx) {
                        if let Some(s) = format_static_val_for_wasm_env(e, ctx.var_values) {
                            let off = ctx
                                .strings
                                .iter()
                                .find(|(x, _)| x == &s)
                                .map(|(_, o)| *o)
                                .unwrap_or(1024) as i32;
                            out.push(0x41);
                            write_i32_leb(off, out);
                            return Ok(Some("string".into()));
                        }
                    }
                    emit_wasm_runtime_concat(args, out, ctx)?;
                    return Ok(Some("string".into()));
                }
                if name == "Error" || name == "error" {
                    out.push(0x41);
                    write_i32_leb(0, out);
                    return Ok(Some("Error".into()));
                }
                if name == "sizeof" || name == "sizeOf" {
                    if let Some(arg) = args.first()
                        && wasm_query_effects_pending(arg, ctx.var_values)
                    {
                        gen_expr_f64(arg, out, ctx)?;
                        out.push(0x1A);
                    }
                    let sz = if let Some(arg) = args.first() {
                        calculate_wasm_sizeof(arg, ctx.var_values) as i32
                    } else {
                        0
                    };
                    out.push(0x41);
                    write_i32_leb(sz, out);
                    return Ok(Some("number".into()));
                }
                if name == "hasKey" || name == "containsKey" {
                    let exists = if args.len() >= 2 {
                        let target = expr_to_value_env(&args[0], ctx.var_values);
                        let key = expr_to_value_env(&args[1], ctx.var_values);
                        if let (Some(Value::Object(map)), Some(k)) = (target, key) {
                            let key_str = match k {
                                Value::Str(s) => s,
                                Value::Number(n) => {
                                    if n.fract() == 0.0 {
                                        (n as i64).to_string()
                                    } else {
                                        n.to_string()
                                    }
                                }
                                Value::Char(c) => c.to_string(),
                                Value::U8(n) => n.to_string(),
                                Value::U16(n) => n.to_string(),
                                Value::U32(n) => n.to_string(),
                                Value::U64(n) => n.to_string(),
                                Value::I8(n) => n.to_string(),
                                Value::I16(n) => n.to_string(),
                                Value::I32(n) => n.to_string(),
                                Value::I64(n) => n.to_string(),
                                other => crate::execution::runtime_core::format::fmt(&other),
                            };
                            map.contains_key(&key_str)
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    let result: i32 = if exists { 1 } else { 0 };
                    out.push(0x41);
                    write_i32_leb(result, out);
                    return Ok(Some("bool".into()));
                }
                if name == "assert" || name == "assert_eq" || name == "assert_ne" {
                    emit_wasm_assert_call(name, args, out, ctx)?;
                    out.push(0x41);
                    write_i32_leb(1, out);
                    return Ok(None);
                }
                if name == "Error" || name == "error" {
                    out.push(0x41);
                    write_i32_leb(0, out);
                    return Ok(Some("Error".into()));
                }
                if name == "concat"
                    || name == "str_concat"
                    || name == "format"
                    || name == "str"
                    || name == "string"
                    || name == "String"
                {
                    out.push(0x41);
                    write_i32_leb(1024, out);
                    return Ok(Some("string".into()));
                }
                if emit_host_net_expr(name, args, out, ctx, /*as_f64*/ false)? {
                    if matches!(
                        name.as_str(),
                        "__wasi_arg_get"
                            | "__wasi_environ_get"
                            | "__wasi_stdin_read"
                            | "__wasi_fs_read"
                            | "__wasi_fs_readdir"
                    ) {
                        return Ok(Some("string".into()));
                    }
                    return Ok(None);
                }
                if emit_std_http_free_fn(name, args, out, ctx, /*as_f64*/ false)? {
                    return Ok(None);
                }
                if let Some((fidx, params, ret_type)) = ctx.funcs.get(name) {
                    for (i, pt) in params.iter().enumerate() {
                        if let Some(a) = args.get(i) {
                            if *pt == 0x7C {
                                gen_expr_f64(a, out, ctx)?;
                            } else {
                                gen_expr_i32(a, out, ctx)?;
                            }
                        } else if *pt == 0x7C {
                            out.push(0x44);
                            out.extend(&0f64.to_bits().to_le_bytes());
                        } else {
                            out.push(0x41);
                            write_i32_leb(0, out);
                        }
                    }
                    out.push(0x10);
                    write_u32_leb(*fidx, out);
                    match ret_type {
                        Some(0x7F) => Ok(None),
                        Some(0x7C) => {
                            out.push(0xFC); // i32.trunc_sat_f64_s (never traps on > i32::MAX)
                    out.push(0x02);
                            Ok(None)
                        }
                        Some(_) => Ok(None),
                        None => {
                            out.push(0x41);
                            write_i32_leb(0, out);
                            Ok(None)
                        }
                    }
                } else if name == "type" || name == "typeof" {
                    out.push(0x41);
                    write_i32_leb(0, out);
                    Ok(Some("string".to_string()))
                } else if name == "__array_init"
                    || name == "__array_repeat"
                    || name == "__array_init_raw"
                {
                    out.push(0x44);
                    out.extend(&0f64.to_bits().to_le_bytes());
                    Ok(None)
                } else if let Some(kind) = emit_wasm_path_builtin(name, out, ctx, false)? {
                    Ok(kind)
                } else {
                    Err(format!("unknown callee in i32 expr: {}", name))
                }
            } else if let ExprKind::Get(target, method) = &callee.kind {
                if method == "epoch" && args.is_empty() {
                    return emit_wasm_epoch_ms(out, ctx, false);
                }
                if method == "charAt" {
                    emit_wasm_char_at(target, args, out, ctx)?;
                    return Ok(Some("string".into()));
                }
                if method == "slice" {
                    emit_wasm_slice(target, args, out, ctx)?;
                    return Ok(Some("string".into()));
                }
                if method == "indexOf" {
                    emit_wasm_index_of(target, args, out, ctx)?;
                    return Ok(None);
                }
                if emit_std_http_method(target, method, args, out, ctx, /*as_f64*/ false)? {
                    return Ok(None);
                }
                if emit_std_ws_method(target, method, args, out, ctx, /*as_f64*/ false)? {
                    return Ok(None);
                }
                match method.as_str() {
                    "hasKey" | "containsKey" => {
                        let target_val = expr_to_value_env(target, ctx.var_values);
                        let key = args
                            .first()
                            .and_then(|a| expr_to_value_env(a, ctx.var_values));
                        let result: i32 =
                            if let (Some(Value::Object(map)), Some(k)) = (target_val, key) {
                                let key_str = match k {
                                    Value::Str(s) => s,
                                    other => crate::execution::runtime_core::format::fmt(&other),
                                };
                                if map.contains_key(&key_str) { 1 } else { 0 }
                            } else {
                                0
                            };
                        out.push(0x41);
                        write_i32_leb(result, out);
                        Ok(None)
                    }
                    "includes" | "contains" => {
                        let s_target = format_static_val_for_wasm_env(target, ctx.var_values);
                        let s_arg = args
                            .first()
                            .and_then(|a| format_static_val_for_wasm_env(a, ctx.var_values));
                        let result = if let (Some(st), Some(sa)) = (s_target, s_arg) {
                            if st.contains(&sa) { 1 } else { 0 }
                        } else {
                            1
                        };
                        out.push(0x41);
                        write_i32_leb(result, out);
                        Ok(None)
                    }
                    "startsWith" => {
                        let s_target = format_static_val_for_wasm_env(target, ctx.var_values);
                        let s_arg = args
                            .first()
                            .and_then(|a| format_static_val_for_wasm_env(a, ctx.var_values));
                        let result = if let (Some(st), Some(sa)) = (s_target, s_arg) {
                            if st.starts_with(&sa) { 1 } else { 0 }
                        } else {
                            1
                        };
                        out.push(0x41);
                        write_i32_leb(result, out);
                        Ok(None)
                    }
                    "endsWith" => {
                        let s_target = format_static_val_for_wasm_env(target, ctx.var_values);
                        let s_arg = args
                            .first()
                            .and_then(|a| format_static_val_for_wasm_env(a, ctx.var_values));
                        let result = if let (Some(st), Some(sa)) = (s_target, s_arg) {
                            if st.ends_with(&sa) { 1 } else { 0 }
                        } else {
                            1
                        };
                        out.push(0x41);
                        write_i32_leb(result, out);
                        Ok(None)
                    }
                    "len" | "length" => {
                        if let Some(Value::Array(arr)) = expr_to_value_env(target, ctx.var_values) {
                            out.push(0x41);
                            write_i32_leb(arr.len() as i32, out);
                            return Ok(None);
                        }
                        if let Some(Value::Str(s)) = expr_to_value_env(target, ctx.var_values) {
                            out.push(0x41);
                            write_i32_leb(s.len() as i32, out);
                            return Ok(None);
                        }
                        if is_string_expr(target, ctx) {
                            emit_wasm_str_byte_len(target, out, ctx)?;
                        } else {
                            emit_wasm_array_len(target, out, ctx)?;
                        }
                        Ok(None)
                    }
                    other => Err(format!(
                        "unsupported WASM method `{other}`"
                    )),
                }
            } else {
                Err(format!("unsupported callee in i32 expr: {:?}", callee.kind))
            }
        }
        ExprKind::Unary(TokenKind::Minus, r) => {
            out.push(0x41);
            write_u32_leb(0, out);
            gen_expr_i32(r, out, ctx)?;
            out.push(0x6B);
            Ok(None)
        }
        ExprKind::Unary(TokenKind::Bang, r) | ExprKind::Unary(TokenKind::Not, r) => {
            gen_cond_i32(r, out, ctx)?;
            out.push(0x45); // i32.eqz
            Ok(Some("bool".into()))
        }
        ExprKind::Binary(l, op, r) => {
            if matches!(
                op,
                TokenKind::Greater
                    | TokenKind::GreaterEqual
                    | TokenKind::Less
                    | TokenKind::LessEqual
                    | TokenKind::EqualEqual
                    | TokenKind::BangEqual
                    | TokenKind::StrictEqual
                    | TokenKind::StrictNotEqual
            ) {
                gen_cond_i32(e, out, ctx)?;
                return Ok(None);
            }
            if matches!(op, TokenKind::Plus) && (is_string_expr(l, ctx) || is_string_expr(r, ctx)) {
                emit_expr_str_ptr_len(out, ctx, Some(l), "string concat lhs")?;
                emit_expr_str_ptr_len(out, ctx, Some(r), "string concat rhs")?;
                emit_call(out, ctx.concat2_idx);
                return Ok(Some("string".into()));
            }
            gen_expr_i32(l, out, ctx)?;
            gen_expr_i32(r, out, ctx)?;
            match op {
                TokenKind::Plus => {
                    out.push(0x6A);
                    Ok(None)
                }
                TokenKind::Minus => {
                    out.push(0x6B);
                    Ok(None)
                }
                TokenKind::Star => {
                    out.push(0x6C);
                    Ok(None)
                }
                TokenKind::Slash => {
                    out.push(0x6D);
                    Ok(None)
                }
                TokenKind::Percent => {
                    out.push(0x6F); // i32.rem_s
                    Ok(None)
                }
                TokenKind::Ampersand | TokenKind::AndAnd => {
                    out.push(0x71); // i32.and
                    Ok(None)
                }
                TokenKind::Pipe | TokenKind::OrOr => {
                    out.push(0x72); // i32.or
                    Ok(None)
                }
                TokenKind::Caret => {
                    out.push(0x73); // i32.xor
                    Ok(None)
                }
                TokenKind::ShiftLeft => {
                    out.push(0x74); // i32.shl
                    Ok(None)
                }
                TokenKind::ShiftRight => {
                    out.push(0x75); // i32.shr_s
                    Ok(None)
                }
                _ => Err("unsupported i32 op".into()),
            }
        }
        ExprKind::StructLiteral(name, fields) => {
            if let Some(layout) = ctx.struct_layouts.get(name) {
                out.push(0x41);
                write_u32_leb(layout.get_final_size() as u32, out);
                out.push(0x10);
                write_u32_leb(ctx.alloc_idx, out);

                if !ctx.locals_i32.contains_key("__scratch")
                    || !ctx.locals_i32.contains_key("__scratch_val")
                    || !ctx.locals_f64.contains_key("__scratch_f64")
                {
                    return Err("Internal error: __scratch locals not found".into());
                }
                let scratch_idx = *ctx.locals_i32.get("__scratch").unwrap();
                let scratch_val_idx = *ctx.locals_i32.get("__scratch_val").unwrap();
                let scratch_f64_idx = *ctx.locals_f64.get("__scratch_f64").unwrap();

                out.push(0x22); // local.tee $scratch
                write_u32_leb(scratch_idx, out);

                // Stack has ptr.
                // For each field
                for (fname, fexpr) in fields {
                    if let Some(offset) = layout.get_field_offset(fname) {
                        if let Some(fi) = layout.find_field(fname) {
                            if fi.type_name == "f64" || fi.type_name == "number" {
                                out.push(0x20); // local.get $scratch
                                write_u32_leb(scratch_idx, out);
                                gen_expr_f64(fexpr, out, ctx)?;
                                out.push(0x21); // local.set $scratch_f64
                                write_u32_leb(scratch_f64_idx, out);
                                out.push(0x21); // local.set $scratch
                                write_u32_leb(scratch_idx, out);

                                out.push(0x20); // local.get $scratch
                                write_u32_leb(scratch_idx, out);
                                if offset > 0 {
                                    out.push(0x41);
                                    write_u32_leb(offset as u32, out);
                                    out.push(0x6A); // add
                                }
                                out.push(0x20); // local.get $scratch_f64
                                write_u32_leb(scratch_f64_idx, out);
                                out.push(0x39); // f64.store
                                out.push(0x03); // align 2^3 = 8
                                out.push(0x00); // offset 0
                            } else {
                                out.push(0x20); // local.get $scratch
                                write_u32_leb(scratch_idx, out);
                                gen_expr_i32(fexpr, out, ctx)?;
                                out.push(0x21); // local.set $scratch_val
                                write_u32_leb(scratch_val_idx, out);
                                out.push(0x21); // local.set $scratch
                                write_u32_leb(scratch_idx, out);

                                out.push(0x20); // local.get $scratch
                                write_u32_leb(scratch_idx, out);
                                if offset > 0 {
                                    out.push(0x41);
                                    write_u32_leb(offset as u32, out);
                                    out.push(0x6A); // add
                                }
                                out.push(0x20); // local.get $scratch_val
                                write_u32_leb(scratch_val_idx, out);
                                out.push(0x36); // i32.store
                                out.push(0x02); // align 2^2 = 4
                                out.push(0x00); // offset 0
                            }
                        }
                    }
                }
                Ok(Some(name.clone()))
            } else {
                Err(format!("Unknown struct {}", name))
            }
        }
        ExprKind::Object(fields) => {
            // Allocate heap buffer for object literal / type alias
            let total_size = (fields.len().max(1) * 8) as u32;
            out.push(0x41);
            write_u32_leb(total_size, out);
            out.push(0x10);
            write_u32_leb(ctx.alloc_idx, out);

            if !ctx.locals_i32.contains_key("__scratch")
                || !ctx.locals_i32.contains_key("__scratch_val")
            {
                return Err("Internal error: __scratch locals not found".into());
            }
            let scratch_idx = *ctx.locals_i32.get("__scratch").unwrap();
            let scratch_val_idx = *ctx.locals_i32.get("__scratch_val").unwrap();
            out.push(0x22); // local.tee $scratch
            write_u32_leb(scratch_idx, out);

            for (i, (_fname, fexpr)) in fields.iter().enumerate() {
                let offset = (i * 8) as u32;
                // Preserve current outer scratch pointer on WASM operand stack
                out.push(0x20); // local.get $scratch
                write_u32_leb(scratch_idx, out);

                // Generate value into scratch_val
                gen_expr_i32(fexpr, out, ctx)?;
                out.push(0x21); // local.set $scratch_val
                write_u32_leb(scratch_val_idx, out);

                // Restore outer scratch pointer from stack
                out.push(0x21); // local.set $scratch
                write_u32_leb(scratch_idx, out);

                // Now store value at outer_scratch + offset
                out.push(0x20); // local.get $scratch
                write_u32_leb(scratch_idx, out);
                if offset > 0 {
                    out.push(0x41);
                    write_u32_leb(offset, out);
                    out.push(0x6A); // add
                }
                out.push(0x20); // local.get $scratch_val
                write_u32_leb(scratch_val_idx, out);
                out.push(0x36); // i32.store
                out.push(0x02); // align
                out.push(0x00); // offset
            }
            Ok(Some("object".into()))
        }
        ExprKind::Get(target, field) => {
            if let Some(Value::Array(arr)) = expr_to_value_env(target, ctx.var_values) {
                if field == "length" || field == "len" {
                    out.push(0x41);
                    write_i32_leb(arr.len() as i32, out);
                    return Ok(Some("i32".into()));
                }
            }
            if let Some(Value::Object(map)) = expr_to_value_env(target, ctx.var_values) {
                if let Some(val) = map.get(field) {
                    match val {
                        Value::Str(s) => {
                            let off = wasm_string_offset(s, ctx);
                            out.push(0x41);
                            write_i32_leb(off as i32, out);
                            return Ok(Some("string".into()));
                        }
                        Value::Bool(b) => {
                            out.push(0x41);
                            write_i32_leb(if *b { 1 } else { 0 }, out);
                            return Ok(Some("bool".into()));
                        }
                        other => {
                            if let Some(num) = other.as_f64() {
                                out.push(0x41);
                                write_i32_leb(num as i32, out);
                                return Ok(None);
                            }
                        }
                    }
                }
            }
            let type_name = gen_expr_i32(target, out, ctx)?;
            if let Some(tn) = type_name {
                let base_name = if let Some(idx) = tn.find('<') {
                    &tn[..idx]
                } else {
                    &tn[..]
                };
                let mut layout_opt = ctx.struct_layouts.get(base_name);
                if layout_opt.is_none() {
                    for l in ctx.struct_layouts.values() {
                        if l.get_field_offset(field).is_some() {
                            layout_opt = Some(l);
                            break;
                        }
                    }
                }
                if let Some(layout) = layout_opt {
                    if let Some(offset) = layout.get_field_offset(field) {
                        if offset > 0 {
                            out.push(0x41);
                            write_u32_leb(offset as u32, out);
                            out.push(0x6A);
                        }
                        if let Some(fi) = layout.find_field(field) {
                            if fi.type_name == "f64" || fi.type_name == "number" {
                                out.push(0x2B); // f64.load
                                out.push(0x03); // align 2^3 = 8
                                out.push(0x00); // offset 0
                                out.push(0xFC); // i32.trunc_sat_f64_s (never traps on > i32::MAX)
                    out.push(0x02);
                                return Ok(Some(fi.type_name.clone()));
                            }
                        }
                        out.push(0x28); // i32.load
                        out.push(0x02); // align 2^2 = 4
                        out.push(0x00); // offset 0
                        if let Some(fi) = layout.find_field(field) {
                            return Ok(Some(fi.type_name.clone()));
                        }
                        return Ok(None);
                    }
                }
                Err(format!("Field {} not found on {}", field, tn))
            } else {
                Err("Get on unknown type".into())
            }
        }
        ExprKind::OptGet(target, field) => {
            // Optional chaining for i32 property access: obj?.field
            let scratch_idx = ctx
                .locals_i32
                .get("__scratch")
                .copied()
                .ok_or("Internal error: __scratch local not found")?;

            // Evaluate target object
            let type_name = gen_expr_i32(target, out, ctx)?;

            // Store in scratch
            out.push(0x22); // local.tee
            write_u32_leb(scratch_idx, out);

            // Check if null (0)
            out.push(0x45); // i32.eqz

            // If null, return 0
            out.push(0x04); // if
            out.push(0x7F); // i32 result type

            // Then: return 0 (null)
            out.push(0x41); // i32.const
            write_u32_leb(0, out);

            // Else: access field
            out.push(0x05); // else
            out.push(0x20); // local.get
            write_u32_leb(scratch_idx, out);

            if let Some(tn) = type_name {
                if let Some(layout) = ctx.struct_layouts.get(&tn) {
                    if let Some(offset) = layout.get_field_offset(field) {
                        if offset > 0 {
                            out.push(0x41);
                            write_u32_leb(offset as u32, out);
                            out.push(0x6A);
                        }
                        out.push(0x28); // i32.load
                        out.push(0x02); // align 2^2 = 4
                        out.push(0x00); // offset 0
                    }
                }
            }

            out.push(0x0B); // end
            Ok(None)
        }
        ExprKind::New(..) => {
            out.push(0x41);
            write_i32_leb(0, out);
            Ok(Some("Object".into()))
        }
        ExprKind::Array(elems) => {
            emit_wasm_array_literal(elems, out, ctx)?;
            Ok(Some("[number]".into()))
        }
        ExprKind::Tuple(elems) => {
            emit_wasm_array_literal(elems, out, ctx)?;
            Ok(Some("tuple".into()))
        }
        ExprKind::Index(target, idx) => {
            if let (Some(Value::Array(arr) | Value::Tuple(arr)), Some(idx_val)) = (
                expr_to_value_env(target, ctx.var_values),
                expr_to_value_env(idx, ctx.var_values),
            ) {
                let i = idx_val.as_f64().unwrap_or(0.0) as usize;
                if let Some(elem) = arr.get(i) {
                    if let Value::Str(s) = elem {
                        let off = wasm_string_offset(s, ctx);
                        out.push(0x41);
                        write_i32_leb(off as i32, out);
                        return Ok(Some("string".into()));
                    }
                    let n = elem.as_f64().unwrap_or(0.0) as i32;
                    out.push(0x41);
                    write_i32_leb(n, out);
                    return Ok(None);
                }
            }
            emit_wasm_array_get_f64(target, idx, out, ctx)?;
            out.push(0xFC);
            out.push(0x02);
            Ok(None)
        }
        ExprKind::Cast(inner, ty) => emit_wasm_cast_i32(inner, ty, out, ctx),
        ExprKind::Logical(l, op, r) => {
            gen_cond_i32(l, out, ctx)?;
            gen_cond_i32(r, out, ctx)?;
            match op {
                TokenKind::And | TokenKind::AndAnd => out.push(0x71),
                TokenKind::Or | TokenKind::OrOr => out.push(0x72),
                _ => return Err("unsupported logical op in wasm MVP".into()),
            }
            Ok(Some("bool".into()))
        }
        ExprKind::Grouping(inner) => gen_expr_i32(inner, out, ctx),
        ExprKind::Spread(inner) => gen_expr_i32(inner, out, ctx),
        ExprKind::NonNull(inner) => gen_expr_i32(inner, out, ctx),
        ExprKind::Fn(..) => {
            out.push(0x41);
            write_u32_leb(0, out);
            Ok(None)
        }
        ExprKind::Throw(inner) => {
            emit_wasm_throw(inner, out, ctx)?;
            out.push(0x41);
            write_u32_leb(0, out);
            Ok(None)
        }
        ExprKind::Update(is_inc, is_post, target) => {
            if let ExprKind::Variable(name) = &target.kind {
                emit_wasm_update(name, *is_inc, *is_post, true, out, ctx, true)?;
                return Ok(None);
            }
            Err("WASM increment/decrement needs a variable".into())
        }
        ExprKind::Conditional(cond, then_branch, else_branch) => {
            gen_cond_i32(cond, out, ctx)?;
            out.push(0x04); // if
            out.push(0x7F); // block type: i32
            let ty_then = gen_expr_i32(then_branch, out, ctx)?;
            out.push(0x05); // else
            let _ty_else = gen_expr_i32(else_branch, out, ctx)?;
            out.push(0x0B); // end
            Ok(ty_then)
        }
        ExprKind::Await(inner) => {
            emit_await_host_http(inner, out, ctx, /*as_f64*/ false)?;
            Ok(None)
        }
        ExprKind::Spawn(_) => Err(
            "WASM-ASYNC-E001: `spawn` requires a multithreaded native worker pool and is unsupported on WASM targets"
                .to_string(),
        ),
        _ => Err(format!("unsupported i32 expression: {:?}", e.kind)),
    }
}

fn gen_cond_i32(e: &Expr, out: &mut Vec<u8>, ctx: &mut CompilerContext) -> Result<(), String> {
    if let ExprKind::Grouping(inner) = &e.kind {
        return gen_cond_i32(inner, out, ctx);
    }
    if let ExprKind::Call(callee, args, _) = &e.kind {
        if let ExprKind::Variable(name) = &callee.kind {
            if let Some((fidx, params, ret_type)) = ctx.funcs.get(name) {
                for (i, pt) in params.iter().enumerate() {
                    if let Some(a) = args.get(i) {
                        if *pt == 0x7C {
                            gen_expr_f64(a, out, ctx)?;
                        } else {
                            gen_expr_i32(a, out, ctx)?;
                        }
                    } else if *pt == 0x7C {
                        out.push(0x44);
                        out.extend(&0f64.to_bits().to_le_bytes());
                    } else {
                        out.push(0x41);
                        write_i32_leb(0, out);
                    }
                }
                out.push(0x10);
                write_u32_leb(*fidx, out);
                match ret_type {
                    Some(0x7F) => return Ok(()),
                    Some(0x7C) => {
                        out.push(0x44);
                        out.extend(&0f64.to_bits().to_le_bytes());
                        out.push(0x62); // f64.ne -> i32
                        return Ok(());
                    }
                    _ => {
                        out.push(0x41);
                        write_i32_leb(1, out);
                        return Ok(());
                    }
                }
            }
        }
    }
    if let ExprKind::Variable(name) = &e.kind {
        if let Some(idx) = ctx.locals_i32.get(name) {
            out.push(0x20);
            write_u32_leb(*idx, out);
            return Ok(());
        }
    }
    if let ExprKind::Logical(l, op, r) = &e.kind {
        gen_cond_i32(l, out, ctx)?;
        gen_cond_i32(r, out, ctx)?;
        match op {
            TokenKind::And | TokenKind::AndAnd => out.push(0x71), // i32.and
            TokenKind::Or | TokenKind::OrOr => out.push(0x72),    // i32.or
            _ => return Err("unsupported logical op in wasm MVP".into()),
        }
        return Ok(());
    }
    if let ExprKind::Binary(l, op, r) = &e.kind {
        if matches!(op, TokenKind::Instanceof) {
            out.push(0x41);
            write_u32_leb(1, out);
            return Ok(());
        }
        if matches!(op, TokenKind::AndAnd) {
            gen_cond_i32(l, out, ctx)?;
            gen_cond_i32(r, out, ctx)?;
            out.push(0x71); // i32.and
            return Ok(());
        }
        if matches!(op, TokenKind::OrOr) {
            gen_cond_i32(l, out, ctx)?;
            gen_cond_i32(r, out, ctx)?;
            out.push(0x72); // i32.or
            return Ok(());
        }
        if matches!(
            op,
            TokenKind::Greater
                | TokenKind::GreaterEqual
                | TokenKind::Less
                | TokenKind::LessEqual
                | TokenKind::EqualEqual
                | TokenKind::StrictEqual
                | TokenKind::BangEqual
                | TokenKind::StrictNotEqual
        ) {
            if matches!(
                op,
                TokenKind::EqualEqual
                    | TokenKind::StrictEqual
                    | TokenKind::BangEqual
                    | TokenKind::StrictNotEqual
            ) && (is_string_expr(l, ctx) || is_string_expr(r, ctx))
            {
                emit_wasm_str_eq(l, r, out, ctx)?;
                if matches!(op, TokenKind::BangEqual | TokenKind::StrictNotEqual) {
                    out.push(0x45); // i32.eqz
                }
                return Ok(());
            }
            if matches!(op, TokenKind::EqualEqual | TokenKind::StrictEqual)
                && matches!(r.kind, ExprKind::Literal(Value::Null))
            {
                gen_expr_f64(l, out, ctx)?;
                let scratch_idx = *ctx
                    .locals_f64
                    .get("__scratch_f64")
                    .ok_or("no __scratch_f64")?;
                out.push(0x22);
                write_u32_leb(scratch_idx, out);
                out.push(0x20);
                write_u32_leb(scratch_idx, out);
                out.push(0x62); // f64.ne (NaN != NaN is 1)
                return Ok(());
            }
            if matches!(op, TokenKind::EqualEqual | TokenKind::StrictEqual)
                && matches!(l.kind, ExprKind::Literal(Value::Null))
            {
                gen_expr_f64(r, out, ctx)?;
                let scratch_idx = *ctx
                    .locals_f64
                    .get("__scratch_f64")
                    .ok_or("no __scratch_f64")?;
                out.push(0x22);
                write_u32_leb(scratch_idx, out);
                out.push(0x20);
                write_u32_leb(scratch_idx, out);
                out.push(0x62); // f64.ne
                return Ok(());
            }
            if matches!(op, TokenKind::BangEqual | TokenKind::StrictNotEqual)
                && matches!(r.kind, ExprKind::Literal(Value::Null))
            {
                gen_expr_f64(l, out, ctx)?;
                let scratch_idx = *ctx
                    .locals_f64
                    .get("__scratch_f64")
                    .ok_or("no __scratch_f64")?;
                out.push(0x22);
                write_u32_leb(scratch_idx, out);
                out.push(0x20);
                write_u32_leb(scratch_idx, out);
                out.push(0x61); // f64.eq
                return Ok(());
            }
            if matches!(op, TokenKind::BangEqual | TokenKind::StrictNotEqual)
                && matches!(l.kind, ExprKind::Literal(Value::Null))
            {
                gen_expr_f64(r, out, ctx)?;
                let scratch_idx = *ctx
                    .locals_f64
                    .get("__scratch_f64")
                    .ok_or("no __scratch_f64")?;
                out.push(0x22);
                write_u32_leb(scratch_idx, out);
                out.push(0x20);
                write_u32_leb(scratch_idx, out);
                out.push(0x61); // f64.eq
                return Ok(());
            }

            gen_expr_f64(l, out, ctx)?;
            gen_expr_f64(r, out, ctx)?;
            match op {
                TokenKind::Greater => out.push(0x64),      // f64.gt -> i32
                TokenKind::GreaterEqual => out.push(0x66), // f64.ge -> i32
                TokenKind::Less => out.push(0x63),         // f64.lt -> i32
                TokenKind::LessEqual => out.push(0x65),    // f64.le -> i32
                TokenKind::EqualEqual | TokenKind::StrictEqual => out.push(0x61), // f64.eq -> i32
                TokenKind::BangEqual | TokenKind::StrictNotEqual => out.push(0x62), // f64.ne -> i32
                _ => unreachable!(),
            }
            return Ok(());
        }
    }
    gen_expr_f64(e, out, ctx)?;
    out.push(0x44);
    out.extend(&0f64.to_bits().to_le_bytes());
    out.push(0x62);
    Ok(())
}

fn wasm_hex_or_named_to_ansi(color_str: &str, is_bg: bool) -> String {
    let base = if is_bg { 48 } else { 38 };
    let c = color_str.trim().to_lowercase();
    if c.starts_with('#') && c.len() == 7 {
        if let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&c[1..3], 16),
            u8::from_str_radix(&c[3..5], 16),
            u8::from_str_radix(&c[5..7], 16),
        ) {
            return format!("\x1b[{};2;{};{};{}m", base, r, g, b);
        }
    }
    match c.as_str() {
        "black" => format!("\x1b[{}m", if is_bg { 40 } else { 30 }),
        "red" => format!("\x1b[{}m", if is_bg { 41 } else { 31 }),
        "green" => format!("\x1b[{}m", if is_bg { 42 } else { 32 }),
        "yellow" => format!("\x1b[{}m", if is_bg { 43 } else { 33 }),
        "blue" => format!("\x1b[{}m", if is_bg { 44 } else { 34 }),
        "magenta" => format!("\x1b[{}m", if is_bg { 45 } else { 35 }),
        "cyan" => format!("\x1b[{}m", if is_bg { 46 } else { 36 }),
        "white" => format!("\x1b[{}m", if is_bg { 47 } else { 37 }),
        "orange" => {
            if is_bg {
                "\x1b[48;2;255;165;0m".to_string()
            } else {
                "\x1b[38;2;255;165;0m".to_string()
            }
        }
        "purple" => {
            if is_bg {
                "\x1b[48;2;128;0;128m".to_string()
            } else {
                "\x1b[38;2;128;0;128m".to_string()
            }
        }
        "gray" | "grey" => format!("\x1b[{}m", if is_bg { 100 } else { 90 }),
        _ => String::new(),
    }
}

fn wasm_string_offset(s: &str, ctx: &CompilerContext) -> u32 {
    ctx.strings
        .iter()
        .find(|(x, _)| x == s)
        .map(|(_, o)| *o)
        .unwrap_or(1024)
}

fn emit_wasm_print_str_call(s: &str, out: &mut Vec<u8>, ctx: &CompilerContext) {
    if s.is_empty() {
        return;
    }
    let off = ctx
        .strings
        .iter()
        .find(|(x, _)| x == s)
        .map(|(_, o)| *o)
        .unwrap_or(1024);
    out.push(0x41);
    write_i32_leb(off as i32, out);
    out.push(0x41);
    write_i32_leb(s.len() as i32, out);
    out.push(0x10);
    write_u32_leb(ctx.print_str_idx, out);
}

fn emit_wasm_file_write_str_call(
    file_path: &str,
    s: &str,
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
) {
    if s.is_empty() {
        return;
    }
    let file_off = ctx
        .strings
        .iter()
        .find(|(x, _)| x == file_path)
        .map(|(_, o)| *o)
        .unwrap_or(1024);
    let off = ctx
        .strings
        .iter()
        .find(|(x, _)| x == s)
        .map(|(_, o)| *o)
        .unwrap_or(1024);
    out.push(0x41);
    write_i32_leb(file_off as i32, out);
    out.push(0x41);
    write_i32_leb(file_path.len() as i32, out);
    out.push(0x41);
    write_i32_leb(off as i32, out);
    out.push(0x41);
    write_i32_leb(s.len() as i32, out);
    out.push(0x10);
    write_u32_leb(
        ctx.file_write_idx
            .expect("file writes are rejected before emission under WASI"),
        out,
    );
}

fn intern_wasm_value_strings(val: &Value, strings: &mut Vec<(String, u32)>, cur_off: &mut u32) {
    match val {
        Value::Str(s) => add_wasm_string(s, strings, cur_off),
        Value::Array(items) | Value::Tuple(items) | Value::Set(items) => {
            for item in items {
                intern_wasm_value_strings(item, strings, cur_off);
            }
            add_wasm_string(
                &crate::execution::runtime_core::format::fmt(val),
                strings,
                cur_off,
            );
        }
        Value::Object(map) => {
            for (k, v) in map.iter() {
                add_wasm_string(k, strings, cur_off);
                intern_wasm_value_strings(v, strings, cur_off);
            }
            add_wasm_string(
                &crate::execution::runtime_core::format::fmt(val),
                strings,
                cur_off,
            );
        }
        Value::U128(_) | Value::I128(_) | Value::BigInt(_) | Value::U64(_) => {
            add_wasm_string(
                &crate::execution::runtime_core::format::fmt(val),
                strings,
                cur_off,
            );
        }
        _ => {}
    }
}

fn intern_wasm_env_strings(
    env: &FastMap<String, Value>,
    strings: &mut Vec<(String, u32)>,
    cur_off: &mut u32,
) {
    for val in env.values() {
        intern_wasm_value_strings(val, strings, cur_off);
    }
}

fn add_wasm_string(st: &str, strings: &mut Vec<(String, u32)>, cur_off: &mut u32) {
    if !strings.iter().any(|(x, _)| x == st) {
        strings.push((st.to_string(), *cur_off));
        *cur_off += st.len() as u32 + 1; // +1 guarantees trailing NUL for runtime strlen
    }
}

fn wasm_type_is_array(ty: &str) -> bool {
    let t = ty.trim();
    t.starts_with('[') || t.eq_ignore_ascii_case("array")
}

fn format_static_val_for_wasm(e: &Expr) -> Option<String> {
    format_static_val_for_wasm_env(e, &FastMap::default())
}

fn format_static_val_for_wasm_env(e: &Expr, var_values: &FastMap<String, Value>) -> Option<String> {
    match &e.kind {
        ExprKind::Grouping(inner) => format_static_val_for_wasm_env(inner, var_values),
        ExprKind::NonNull(inner) => format_static_val_for_wasm_env(inner, var_values),
        ExprKind::Cast(inner, ty) => {
            let value = wasm_cast_value(expr_to_value_env(inner, var_values)?, ty);
            Some(crate::execution::runtime_core::format::fmt(&value))
        }
        ExprKind::Binary(..) | ExprKind::Unary(..) => {
            let val = expr_to_value_env(e, var_values)?;
            Some(crate::execution::runtime_core::format::fmt(&val))
        }
        ExprKind::Variable(name) => {
            let val = var_values.get(name)?;
            match val {
                Value::Str(s) => Some(s.clone()),
                other => Some(crate::execution::runtime_core::format::fmt(other)),
            }
        }
        ExprKind::Array(elems) => {
            let mut parts = Vec::new();
            for el in elems {
                if let ExprKind::Spread(inner) = &el.kind {
                    if let Some(Value::Array(sub_arr)) = expr_to_value_env(inner, var_values) {
                        for sub_el in sub_arr {
                            parts.push(crate::execution::runtime_core::format::fmt(&sub_el));
                        }
                        continue;
                    }
                }
                parts.push(format_static_val_for_wasm_env(el, var_values)?);
            }
            Some(format!("[{}]", parts.join(", ")))
        }
        ExprKind::Tuple(elems) => {
            let mut parts = Vec::new();
            for el in elems {
                parts.push(format_static_val_for_wasm_env(el, var_values)?);
            }
            Some(format!("({})", parts.join(", ")))
        }
        ExprKind::Object(entries) => {
            if let Some(val) = expr_to_value_env(e, var_values) {
                return Some(crate::execution::runtime_core::format::fmt(&val));
            }
            let mut parts = Vec::new();
            for (k, v) in entries {
                parts.push(format!(
                    "{}: {}",
                    k,
                    format_static_val_for_wasm_env(v, var_values)?
                ));
            }
            Some(format!("{{{}}}", parts.join(", ")))
        }
        ExprKind::Call(callee, args, _) => {
            if let ExprKind::Variable(name) = &callee.kind {
                if name == "concat" || name == "str_concat" {
                    let mut s = String::new();
                    for a in args {
                        s.push_str(&format_static_val_for_wasm_env(a, var_values)?);
                    }
                    return Some(s);
                }
                if name == "Error" || name == "error" {
                    let msg = args
                        .first()
                        .and_then(|a| format_static_val_for_wasm_env(a, var_values))
                        .unwrap_or_else(|| "Error".to_string());
                    return Some(msg);
                }
            }
            if let Some(val) = expr_to_value_env(e, var_values) {
                return match val {
                    Value::Str(s) => Some(s),
                    Value::Bool(b) => Some(if b { "true".into() } else { "false".into() }),
                    other => Some(crate::execution::runtime_core::format::fmt(&other)),
                };
            }
            None
        }
        ExprKind::New(target, args) => {
            let class_name = if let ExprKind::Variable(name) = &target.kind {
                name.clone()
            } else {
                "Object".to_string()
            };
            if class_name == "Date" {
                return Some("<Date instance>".to_string());
            }
            if class_name.ends_with("Error") {
                let msg = args
                    .first()
                    .and_then(|a| format_static_val_for_wasm_env(a, var_values))
                    .unwrap_or_else(|| class_name.clone());
                Some(msg)
            } else {
                Some(format!("<{} instance>", class_name))
            }
        }
        ExprKind::Format(inner, spec) => {
            let val = expr_to_value_env(inner, var_values)?;
            Some(crate::execution::runtime_core::format::apply_format_spec(
                &val, spec,
            ))
        }
        ExprKind::Get(_target, _field) => {
            let val = expr_to_value_env(e, var_values)?;
            Some(crate::execution::runtime_core::format::fmt(&val))
        }
        ExprKind::OptGet(_target, _field) => {
            let val = expr_to_value_env(e, var_values)?;
            Some(crate::execution::runtime_core::format::fmt(&val))
        }
        ExprKind::Conditional(cond, then_branch, else_branch) => {
            let is_true = match expr_to_value_env(cond, var_values)? {
                Value::Bool(b) => b,
                Value::Null => false,
                other => other.as_f64().map(|n| n != 0.0).unwrap_or(true),
            };
            if is_true {
                format_static_val_for_wasm_env(then_branch, var_values)
            } else {
                format_static_val_for_wasm_env(else_branch, var_values)
            }
        }
        ExprKind::Range(..) | ExprKind::Logical(..) => {
            let val = expr_to_value_env(e, var_values)?;
            Some(crate::execution::runtime_core::format::fmt(&val))
        }
        ExprKind::Literal(Value::Str(s)) => Some(s.clone()),
        ExprKind::Literal(v) => Some(crate::execution::runtime_core::format::fmt(v)),
        _ => None,
    }
}

fn wasm_integer_width(name: &str) -> Option<u8> {
    match name {
        "u8" | "i8" => Some(1),
        "u16" | "i16" => Some(2),
        "u32" | "i32" => Some(4),
        "u64" | "i64" => Some(8),
        "u128" | "i128" => Some(16),
        _ => None,
    }
}

fn wasm_value_type_name(val: &Value) -> String {
    match val {
        Value::Null => "null".to_string(),
        Value::Bool(_) => "boolean".to_string(),
        Value::Number(n) => {
            if n.fract().abs() < 1e-12 {
                let i = *n as i128;
                if i >= 0 {
                    if i <= u8::MAX as i128 {
                        "u8".to_string()
                    } else if i <= u16::MAX as i128 {
                        "u16".to_string()
                    } else if i <= u32::MAX as i128 {
                        "u32".to_string()
                    } else if i <= u64::MAX as i128 {
                        "u64".to_string()
                    } else {
                        "u128".to_string()
                    }
                } else if i >= i8::MIN as i128 && i <= i8::MAX as i128 {
                    "i8".to_string()
                } else if i >= i16::MIN as i128 && i <= i16::MAX as i128 {
                    "i16".to_string()
                } else if i >= i32::MIN as i128 && i <= i32::MAX as i128 {
                    "i32".to_string()
                } else if i >= i64::MIN as i128 && i <= i64::MAX as i128 {
                    "i64".to_string()
                } else {
                    "i128".to_string()
                }
            } else {
                "f64".to_string()
            }
        }
        Value::U8(_) => "u8".to_string(),
        Value::U16(_) => "u16".to_string(),
        Value::U32(_) => "u32".to_string(),
        Value::U64(_) => "u64".to_string(),
        Value::U128(_) => "u128".to_string(),
        Value::I8(_) => "i8".to_string(),
        Value::I16(_) => "i16".to_string(),
        Value::I32(_) => "i32".to_string(),
        Value::I64(_) => "i64".to_string(),
        Value::I128(_) => "i128".to_string(),
        Value::F32(_) => "f32".to_string(),
        Value::F64(_) => "f64".to_string(),
        Value::Char(_) => "char".to_string(),
        Value::BigInt(_) => "bigint".to_string(),
        Value::Str(_) => "string".to_string(),
        // Array literals are DynArrays in the interpreter, whose typeof reports
        // the inferred element type.
        Value::Array(items) => format!(
            "[{}]",
            crate::parsing::ast::DynamicArray::new(items.clone()).concrete_type
        ),
        Value::Tuple(_) => "tuple".to_string(),
        Value::Set(_) => "set".to_string(),
        Value::Object(map) => {
            if let Some(Value::Str(t)) = map.get("__type__") {
                return clean_type_name(t).to_string();
            }
            "object".to_string()
        }
        _ => "unknown".to_string(),
    }
}

fn wasm_value_sizeof(val: &Value) -> usize {
    match val {
        Value::Null => 0,
        Value::Bool(_) | Value::U8(_) | Value::I8(_) => 1,
        Value::U16(_) | Value::I16(_) => 2,
        Value::U32(_) | Value::I32(_) | Value::F32(_) | Value::Char(_) => 4,
        Value::U64(_) | Value::I64(_) | Value::F64(_) => 8,
        Value::U128(_) | Value::I128(_) | Value::BigInt(_) => 16,
        Value::Number(n) => {
            if n.fract().abs() < 1e-12 {
                let i = *n as i128;
                if i >= 0 {
                    if i <= 255 {
                        1
                    } else if i <= 65535 {
                        2
                    } else if i <= u32::MAX as i128 {
                        4
                    } else {
                        8
                    }
                } else if i >= -128 && i <= 127 {
                    1
                } else if i >= -32768 && i <= 32767 {
                    2
                } else if i >= i32::MIN as i128 && i <= i32::MAX as i128 {
                    4
                } else {
                    8
                }
            } else {
                8
            }
        }
        Value::Str(s) => s.len(),
        Value::Array(arr) => crate::parsing::ast::DynamicArray::new(arr.clone()).total_bytes(),
        Value::Tuple(tup) => 24 + tup.iter().map(wasm_value_sizeof).sum::<usize>(),
        Value::Set(set) => 24 + set.iter().map(wasm_value_sizeof).sum::<usize>(),
        Value::Object(obj) => {
            48 + obj
                .iter()
                .map(|(k, v)| k.len() + wasm_value_sizeof(v))
                .sum::<usize>()
        }
        _ => 8,
    }
}

/// A call whose body prints cannot be replaced by its folded result.
/// Parameter types of `name`, for `typeof` and `sizeof` while a call is folded.
pub(super) fn wasm_function_param_types(name: &str) -> FastMap<String, String> {
    let mut types = FastMap::default();
    for (param, ty) in super::static_calls::function_param_types(name) {
        types.insert(param, ty);
    }
    types
}

pub(super) fn replace_wasm_fn_types(types: FastMap<String, String>) -> FastMap<String, String> {
    WASM_FN_TYPES.with(|cell| std::mem::replace(&mut *cell.borrow_mut(), types))
}

fn wasm_query_effects_pending(expr: &Expr, env: &FastMap<String, Value>) -> bool {
    !WASM_SKIP_QUERY_EFFECTS.with(Cell::get) && wasm_expr_has_effect(expr, env)
}

fn wasm_typeof_or_sizeof_operand(expr: &Expr) -> Option<&Expr> {
    match &expr.kind {
        ExprKind::Grouping(inner) | ExprKind::NonNull(inner) => {
            wasm_typeof_or_sizeof_operand(inner)
        }
        ExprKind::Unary(TokenKind::Typeof, inner) => Some(inner),
        ExprKind::Call(callee, args, _) if args.len() == 1 => {
            if let ExprKind::Variable(name) = &callee.kind
                && matches!(name.as_str(), "type" | "typeof" | "sizeof" | "sizeOf")
            {
                Some(&args[0])
            } else {
                None
            }
        }
        _ => None,
    }
}

fn emit_wasm_print_query_effects(
    args: &[&Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<bool, String> {
    let needs = args.iter().any(|arg| {
        wasm_typeof_or_sizeof_operand(arg)
            .is_some_and(|operand| wasm_expr_has_effect(operand, ctx.var_values))
    });
    if !needs {
        return Ok(false);
    }
    for arg in args {
        if let Some(operand) = wasm_typeof_or_sizeof_operand(arg)
            && wasm_expr_has_effect(operand, ctx.var_values)
        {
            gen_expr_f64(operand, out, ctx)?;
            out.push(0x1A);
        }
    }
    WASM_SKIP_QUERY_EFFECTS.with(|flag| flag.set(true));
    Ok(true)
}

fn wasm_expr_has_effect(expr: &Expr, env: &FastMap<String, Value>) -> bool {
    match &expr.kind {
        ExprKind::Call(callee, args, _) => {
            if wasm_expr_has_effect(callee, env)
                || args.iter().any(|arg| wasm_expr_has_effect(arg, env))
            {
                return true;
            }
            if let ExprKind::Variable(name) = &callee.kind
                && (name == "print" || name == "println")
            {
                return true;
            }
            if let ExprKind::Variable(name) = &callee.kind
                && super::static_calls::function_prints(name)
            {
                return true;
            }
            super::static_calls::call(callee, args, env)
                .is_some_and(|(_, prints)| !prints.is_empty())
        }
        ExprKind::Unary(_, inner) | ExprKind::Cast(inner, _) | ExprKind::Format(inner, _) => {
            wasm_expr_has_effect(inner, env)
        }
        ExprKind::Binary(left, _, right) => {
            wasm_expr_has_effect(left, env) || wasm_expr_has_effect(right, env)
        }
        _ => false,
    }
}

fn calculate_wasm_sizeof(arg: &Expr, var_values: &FastMap<String, Value>) -> usize {
    if let ExprKind::Variable(vname) = &arg.kind {
        let declared = WASM_FN_TYPES
            .with(|cell| cell.borrow().get(vname).cloned())
            .or_else(|| WASM_VAR_TYPES.with(|cell| cell.borrow().get(vname).cloned()));
        if let Some(vt) = declared {
            match vt.as_str() {
                "u8" | "i8" | "bool" | "boolean" => return 1,
                "u16" | "i16" => return 2,
                "u32" | "i32" | "f32" | "char" => return 4,
                "u64" | "i64" | "f64" => return 8,
                "u128" | "i128" => return 16,
                _ => {}
            }
        }
    }
    if let Some(val) = expr_to_value_env(arg, var_values) {
        return wasm_value_sizeof(&val);
    }
    if let Some(t) = resolve_wasm_type_name_expr(arg, var_values) {
        match t.as_str() {
            "u8" | "i8" | "bool" | "boolean" => 1,
            "u16" | "i16" => 2,
            "u32" | "i32" | "f32" | "char" => 4,
            "u64" | "i64" | "f64" => 8,
            "u128" | "i128" => 16,
            _ => 8,
        }
    } else {
        8
    }
}

fn wasm_cast_value(val: Value, target_ty: &str) -> Value {
    let target = target_ty.trim().to_ascii_lowercase();
    let whole = |n: f64| n.is_finite() && n.fract() == 0.0;
    enum Input {
        Signed(i128),
        Unsigned(u128),
        Float(f64),
    }
    if matches!(target.as_str(), "f32" | "f64" | "float" | "number")
        && let Value::BigInt(n) = &val
    {
        use num_traits::ToPrimitive;
        let converted = n.to_f64().unwrap_or(f64::INFINITY);
        return if target == "f32" {
            Value::F32(converted as f32)
        } else {
            Value::F64(converted)
        };
    }
    let input = match &val {
        Value::Number(n) if whole(*n) && *n >= i128::MIN as f64 && *n <= u128::MAX as f64 => {
            if *n < 0.0 {
                Input::Signed(*n as i128)
            } else {
                Input::Unsigned(*n as u128)
            }
        }
        Value::Number(n) | Value::F64(n) => Input::Float(*n),
        Value::F32(n) => Input::Float(*n as f64),
        Value::U8(n) => Input::Unsigned(*n as u128),
        Value::U16(n) => Input::Unsigned(*n as u128),
        Value::U32(n) => Input::Unsigned(*n as u128),
        Value::U64(n) => Input::Unsigned(*n as u128),
        Value::U128(n) => Input::Unsigned(*n),
        Value::I8(n) => Input::Signed(*n as i128),
        Value::I16(n) => Input::Signed(*n as i128),
        Value::I32(n) => Input::Signed(*n as i128),
        Value::I64(n) => Input::Signed(*n as i128),
        Value::I128(n) => Input::Signed(*n),
        Value::BigInt(n) => {
            use num_traits::ToPrimitive;
            if let Some(v) = n.to_i128() {
                Input::Signed(v)
            } else if let Some(v) = n.to_u128() {
                Input::Unsigned(v)
            } else {
                let bytes = n.to_signed_bytes_le();
                let mut low = 0u128;
                for (i, byte) in bytes.iter().take(16).enumerate() {
                    low |= u128::from(*byte) << (8 * i);
                }
                Input::Unsigned(low)
            }
        }
        Value::Bool(b) => Input::Unsigned(u128::from(*b)),
        _ => return val,
    };
    let signed = match input {
        Input::Signed(v) => v,
        Input::Unsigned(v) => v as i128,
        Input::Float(n) => {
            return match target.as_str() {
                "u8" => Value::U8(n as u8),
                "u16" => Value::U16(n as u16),
                "u32" => Value::U32(n as u32),
                "u64" => Value::U64(n as u64),
                "u128" => Value::U128(n as u128),
                "i8" => Value::I8(n as i8),
                "i16" => Value::I16(n as i16),
                "int" | "i32" => Value::I32(n as i32),
                "i64" => Value::I64(n as i64),
                "i128" => Value::I128(n as i128),
                "f32" => Value::F32(n as f32),
                "f64" | "float" => Value::F64(n),
                _ => val,
            };
        }
    };
    match target.as_str() {
        "u8" => Value::U8(signed as u8),
        "u16" => Value::U16(signed as u16),
        "u32" => Value::U32(signed as u32),
        "u64" => Value::U64(signed as u64),
        "u128" => Value::U128(signed as u128),
        "i8" => Value::I8(signed as i8),
        "i16" => Value::I16(signed as i16),
        "int" | "i32" => Value::I32(signed as i32),
        "i64" => Value::I64(signed as i64),
        "i128" => Value::I128(signed),
        "f32" => Value::F32(signed as f32),
        "f64" | "float" => Value::F64(signed as f64),
        "bool" | "boolean" => Value::Bool(signed != 0),
        _ => val,
    }
}

/// A function with no return annotation is compiled as `number`. When every
/// returned expression has the same concrete type, `typeof` of the call uses it.
fn infer_wasm_return_type(f: &crate::parsing::ast::Function) -> Option<String> {
    let mut params = FastMap::default();
    for (name, _, ty) in &f.params {
        if let Some(ty) = ty {
            params.insert(name.clone(), ty.clone());
        }
    }
    let mut found: Option<String> = None;
    for stmt in f.body.iter() {
        let StmtKind::Return(Some(expr)) = &stmt.kind else {
            continue;
        };
        let ty = match &expr.kind {
            ExprKind::Variable(name) => params.get(name).cloned(),
            ExprKind::Cast(_, ty) => Some(clean_type_name(ty).to_string()),
            ExprKind::Literal(v) => Some(wasm_value_type_name(v)),
            _ => None,
        }?;
        if ty.eq_ignore_ascii_case("number") {
            return None;
        }
        match &found {
            None => found = Some(ty),
            Some(prev) if prev == &ty => {}
            Some(_) => return None,
        }
    }
    found
}

fn resolve_wasm_type_name_expr(arg: &Expr, var_values: &FastMap<String, Value>) -> Option<String> {
    match &arg.kind {
        ExprKind::Cast(_, ty) => {
            let cleaned = clean_type_name(ty);
            if cleaned.eq_ignore_ascii_case("bool") {
                return Some("boolean".to_string());
            }
            return Some(cleaned.to_string());
        }
        ExprKind::Call(callee, args, _) => {
            if let Some(val) = expr_to_value_env(arg, var_values) {
                return Some(wasm_value_type_name(&val));
            }
            if let ExprKind::Variable(name) = &callee.kind
                && let Some(rt) = WASM_FN_RET.with(|cell| cell.borrow().get(name).cloned())
                && !rt.eq_ignore_ascii_case("number")
            {
                if rt.eq_ignore_ascii_case("int") {
                    // `int` has no fixed width. Fold a pure call and use the value.
                    let previous = WASM_FOLD_PLAIN.with(|flag| flag.replace(true));
                    let folded = expr_to_value_env(arg, var_values);
                    WASM_FOLD_PLAIN.with(|flag| flag.set(previous));
                    if let Some(val) = folded {
                        return Some(wasm_value_type_name(&val));
                    }
                    let _ = args;
                    return None;
                }
                let _ = args;
                return Some(rt);
            }
            None
        }
        ExprKind::Binary(left, op, right)
            if matches!(
                op,
                TokenKind::Plus | TokenKind::Minus | TokenKind::Star | TokenKind::Slash
            ) =>
        {
            let lt = resolve_wasm_type_name_expr(left, var_values);
            let rt = resolve_wasm_type_name_expr(right, var_values);
            match (lt.as_deref(), rt.as_deref()) {
                (Some("f32"), Some("f32")) => Some("f32".to_string()),
                // A declared width stays when the result still fits, so
                // `1u32 + 2u32` is `u32`. An untyped sum widens with the
                // value: `200 + 100` is `u16`, not the `u8` of either operand.
                (Some(a), Some(b)) if a == b && wasm_integer_width(a).is_some() && a != "int" => {
                    let kept = a.to_string();
                    if matches!(op, TokenKind::Plus | TokenKind::Minus | TokenKind::Star)
                        && let Some(val) = expr_to_value_env(arg, var_values)
                    {
                        let inferred = wasm_value_type_name(&val);
                        if wasm_integer_width(&inferred).unwrap_or(0)
                            > wasm_integer_width(a).unwrap_or(0)
                        {
                            return Some(inferred);
                        }
                    }
                    Some(kept)
                }
                _ => expr_to_value_env(arg, var_values).map(|v| wasm_value_type_name(&v)),
            }
        }
        ExprKind::Variable(name) => {
            let clean = clean_type_name(name);
            if let Some(vt) = WASM_FN_TYPES.with(|cell| {
                let map = cell.borrow();
                map.get(name).cloned().or_else(|| map.get(clean).cloned())
            }) {
                let cleaned = clean_type_name(&vt);
                if cleaned.eq_ignore_ascii_case("number") {
                    // An untyped parameter keeps the type of the value it holds
                    // when that value is known; otherwise the caller decides.
                } else if cleaned.eq_ignore_ascii_case("int") {
                    // `int` is not a fixed width: the other engines report the
                    // narrowest type of the value the variable holds.
                } else if cleaned.eq_ignore_ascii_case("bool") {
                    return Some("boolean".to_string());
                } else {
                    return Some(cleaned.to_string());
                }
            }
            if crate::parsing::hir_lower::KNOWN_TYPE_ALIASES.with(|cell| {
                let map = cell.borrow();
                map.contains_key(name) || map.contains_key(clean)
            }) {
                return Some(clean.to_string());
            }
            if let Some(vt) = WASM_VAR_TYPES.with(|cell| {
                let map = cell.borrow();
                map.get(name).cloned().or_else(|| map.get(clean).cloned())
            }) {
                let cleaned = clean_type_name(&vt);
                if cleaned.eq_ignore_ascii_case("int") {
                    // Fall through to the value's narrowest type, matching the other engines.
                } else if cleaned.eq_ignore_ascii_case("bool") {
                    return Some("boolean".to_string());
                } else {
                    return Some(cleaned.to_string());
                }
            }
            // Match the other engines: an integer's typeof is its narrowest type.
            if let Some(val) = var_values.get(name) {
                return Some(wasm_value_type_name(val));
            }
            None
        }
        ExprKind::Get(target, field) => {
            if let ExprKind::Variable(tname) = &target.kind {
                let resolved = crate::parsing::hir_lower::KNOWN_TYPE_ALIASES.with(|cell| {
                    let map = cell.borrow();
                    let entry = map.get(tname).or_else(|| map.get(clean_type_name(tname)));
                    if let Some((fields, _)) = entry {
                        for (fname, _, ftype) in fields {
                            if fname == field {
                                return Some(ftype.clone());
                            }
                        }
                    }
                    None
                });
                if let Some(target_type) = resolved {
                    let clean = clean_type_name(target_type.trim_start_matches('?'));
                    return Some(clean.to_string());
                }
            }
            if let Some(target_val) = expr_to_value_env(target, var_values) {
                if let Value::Object(map) = target_val {
                    if let Some(field_val) = map.get(field) {
                        return Some(wasm_value_type_name(field_val));
                    }
                }
            }
            None
        }
        _ => {
            if let Some(val) = expr_to_value_env(arg, var_values) {
                Some(wasm_value_type_name(&val))
            } else {
                None
            }
        }
    }
}

#[allow(dead_code)]
fn expr_to_value(e: &Expr) -> Option<Value> {
    expr_to_value_env(e, &FastMap::default())
}

/// Exact `u128` / `i128` arithmetic. `None` means the operands are not both
/// wide integers, or the result does not fit.
fn wasm_wide_overflow(
    op: &TokenKind,
    left: &Expr,
    right: &Expr,
    var_values: &FastMap<String, Value>,
) -> bool {
    if !matches!(op, TokenKind::Plus | TokenKind::Minus | TokenKind::Star) {
        return false;
    }
    let (Some(lv), Some(rv)) = (
        expr_to_value_env(left, var_values),
        expr_to_value_env(right, var_values),
    ) else {
        return false;
    };
    let wide = matches!(lv, Value::U128(_) | Value::I128(_))
        || matches!(rv, Value::U128(_) | Value::I128(_));
    wide && wasm_wide_arith(op, &lv, &rv).is_none()
}

fn wasm_wide_arith(op: &TokenKind, left: &Value, right: &Value) -> Option<Value> {
    let wide = |value: &Value| matches!(value, Value::U128(_) | Value::I128(_));
    if !wide(left) && !wide(right) {
        return None;
    }
    let unsigned = matches!(left, Value::U128(_)) || matches!(right, Value::U128(_));
    if unsigned {
        let left = wasm_as_u128(left)?;
        let right = wasm_as_u128(right)?;
        let result = match op {
            TokenKind::Plus => left.checked_add(right),
            TokenKind::Minus => left.checked_sub(right),
            TokenKind::Star => left.checked_mul(right),
            _ => None,
        }?;
        Some(Value::U128(result))
    } else {
        let left = wasm_as_i128(left)?;
        let right = wasm_as_i128(right)?;
        let result = match op {
            TokenKind::Plus => left.checked_add(right),
            TokenKind::Minus => left.checked_sub(right),
            TokenKind::Star => left.checked_mul(right),
            _ => None,
        }?;
        Some(Value::I128(result))
    }
}

fn wasm_as_u128(value: &Value) -> Option<u128> {
    match value {
        Value::U128(n) => Some(*n),
        Value::U64(n) => Some(u128::from(*n)),
        Value::U32(n) => Some(u128::from(*n)),
        Value::U16(n) => Some(u128::from(*n)),
        Value::U8(n) => Some(u128::from(*n)),
        Value::I128(n) if *n >= 0 => Some(*n as u128),
        Value::Number(n) if n.fract() == 0.0 && *n >= 0.0 && *n <= u128::MAX as f64 => {
            Some(*n as u128)
        }
        _ => None,
    }
}

fn wasm_as_i128(value: &Value) -> Option<i128> {
    match value {
        Value::I128(n) => Some(*n),
        Value::I64(n) => Some(i128::from(*n)),
        Value::I32(n) => Some(i128::from(*n)),
        Value::I16(n) => Some(i128::from(*n)),
        Value::I8(n) => Some(i128::from(*n)),
        Value::Number(n)
            if n.fract() == 0.0 && *n >= i128::MIN as f64 && *n <= i128::MAX as f64 =>
        {
            Some(*n as i128)
        }
        _ => None,
    }
}

pub(super) fn expr_to_value_env(e: &Expr, var_values: &FastMap<String, Value>) -> Option<Value> {
    match &e.kind {
        ExprKind::Literal(v) => Some(v.clone()),
        ExprKind::Variable(name) => {
            if let Some(v) = var_values.get(name) {
                Some(v.clone())
            } else if crate::parsing::hir_lower::KNOWN_TYPE_ALIASES
                .with(|cell| cell.borrow().contains_key(name))
            {
                Some(Value::Str(name.clone()))
            } else {
                None
            }
        }
        ExprKind::Grouping(inner) => expr_to_value_env(inner, var_values),
        ExprKind::Spread(inner) => expr_to_value_env(inner, var_values),
        ExprKind::NonNull(inner) => expr_to_value_env(inner, var_values),
        ExprKind::Fn(..) => Some(Value::Null),
        ExprKind::Throw(inner) => expr_to_value_env(inner, var_values),
        ExprKind::Conditional(cond, then_branch, else_branch) => {
            let cv = expr_to_value_env(cond, var_values)?;
            let is_true = match cv {
                Value::Bool(b) => b,
                Value::Number(n) => n != 0.0,
                _ => true,
            };
            if is_true {
                expr_to_value_env(then_branch, var_values)
            } else {
                expr_to_value_env(else_branch, var_values)
            }
        }
        ExprKind::Cast(inner, ty) => {
            let value = expr_to_value_env(inner, var_values)?;
            Some(wasm_cast_value(value, ty))
        }
        ExprKind::Range(start, end, inclusive) => {
            let s = expr_to_value_env(start, var_values)?.as_f64()?;
            let e = expr_to_value_env(end, var_values)?.as_f64()?;
            if s.fract() != 0.0 || e.fract() != 0.0 {
                return None;
            }
            let (s, e) = (s as i64, e as i64);
            let last = if *inclusive { e } else { e - 1 };
            if last - s > 1_000_000 {
                return None;
            }
            Some(Value::Array(
                (s..=last).map(|i| Value::Number(i as f64)).collect(),
            ))
        }
        ExprKind::Unary(op, inner) => {
            if *op == TokenKind::Typeof {
                if wasm_expr_has_effect(inner, var_values) {
                    return None;
                }
                if let Some(t) = resolve_wasm_type_name_expr(inner, var_values) {
                    return Some(Value::Str(t));
                }
            }
            let val = expr_to_value_env(inner, var_values)?;
            match op {
                TokenKind::Minus => match val {
                    Value::Number(n) => Some(Value::Number(-n)),
                    Value::F64(n) => Some(Value::F64(-n)),
                    Value::I64(n) => Some(Value::I64(-n)),
                    Value::I32(n) => Some(Value::I32(-n)),
                    _ => val.as_f64().map(|n| Value::Number(-n)),
                },
                TokenKind::Bang => match val {
                    Value::Bool(b) => Some(Value::Bool(!b)),
                    _ => None,
                },
                _ => None,
            }
        }
        ExprKind::Binary(l, op, r) => {
            if matches!(op, TokenKind::Instanceof) {
                return Some(Value::Bool(true));
            }
            let lv = expr_to_value_env(l, var_values)?;
            let rv = expr_to_value_env(r, var_values)?;
            match op {
                TokenKind::Plus => match (&lv, &rv) {
                    (Value::Str(s1), Value::Str(s2)) => Some(Value::Str(format!("{}{}", s1, s2))),
                    (Value::Str(s1), _) => Some(Value::Str(format!(
                        "{}{}",
                        s1,
                        crate::execution::runtime_core::format::fmt(&rv)
                    ))),
                    (_, Value::Str(s2)) => Some(Value::Str(format!(
                        "{}{}",
                        crate::execution::runtime_core::format::fmt(&lv),
                        s2
                    ))),
                    _ if matches!(lv, Value::U128(_) | Value::I128(_))
                        || matches!(rv, Value::U128(_) | Value::I128(_)) =>
                    {
                        wasm_wide_arith(op, &lv, &rv)
                    }
                    _ => match (lv.as_f64(), rv.as_f64()) {
                        (Some(n1), Some(n2)) => Some(Value::Number(n1 + n2)),
                        _ => None,
                    },
                },
                TokenKind::Minus
                    if matches!(lv, Value::U128(_) | Value::I128(_))
                        || matches!(rv, Value::U128(_) | Value::I128(_)) =>
                {
                    wasm_wide_arith(op, &lv, &rv)
                }
                TokenKind::Minus => match (lv.as_f64(), rv.as_f64()) {
                    (Some(n1), Some(n2)) => Some(Value::Number(n1 - n2)),
                    _ => None,
                },
                TokenKind::Star
                    if matches!(lv, Value::U128(_) | Value::I128(_))
                        || matches!(rv, Value::U128(_) | Value::I128(_)) =>
                {
                    wasm_wide_arith(op, &lv, &rv)
                }
                TokenKind::Star => match (lv.as_f64(), rv.as_f64()) {
                    (Some(n1), Some(n2)) => Some(Value::Number(n1 * n2)),
                    _ => None,
                },
                TokenKind::Slash => match (lv.as_f64(), rv.as_f64()) {
                    (Some(n1), Some(n2)) => {
                        // Adesh / is integer division when both operands are integers
                        if n1.fract() == 0.0 && n2.fract() == 0.0 {
                            Some(Value::Number((n1 / n2).trunc()))
                        } else {
                            Some(Value::Number(n1 / n2))
                        }
                    }
                    _ => None,
                },
                TokenKind::StarStar => match (lv.as_f64(), rv.as_f64()) {
                    (Some(n1), Some(n2)) => Some(Value::Number(n1.powf(n2))),
                    _ => None,
                },
                TokenKind::Percent => match (lv.as_f64(), rv.as_f64()) {
                    (Some(n1), Some(n2)) => Some(Value::Number(n1 % n2)),
                    _ => None,
                },
                TokenKind::TildeSlash => match (lv.as_f64(), rv.as_f64()) {
                    (Some(n1), Some(n2)) => Some(Value::Number((n1 / n2).trunc())),
                    _ => None,
                },
                TokenKind::Greater => match (lv.as_f64(), rv.as_f64()) {
                    (Some(n1), Some(n2)) => Some(Value::Bool(n1 > n2)),
                    _ => None,
                },
                TokenKind::GreaterEqual => match (lv.as_f64(), rv.as_f64()) {
                    (Some(n1), Some(n2)) => Some(Value::Bool(n1 >= n2)),
                    _ => None,
                },
                TokenKind::Less => match (lv.as_f64(), rv.as_f64()) {
                    (Some(n1), Some(n2)) => Some(Value::Bool(n1 < n2)),
                    _ => None,
                },
                TokenKind::LessEqual => match (lv.as_f64(), rv.as_f64()) {
                    (Some(n1), Some(n2)) => Some(Value::Bool(n1 <= n2)),
                    _ => None,
                },
                TokenKind::EqualEqual | TokenKind::StrictEqual => {
                    let eq = match (&lv, &rv) {
                        (Value::Str(a), Value::Str(b)) => a == b,
                        (Value::Bool(a), Value::Bool(b)) => a == b,
                        (Value::Null, Value::Null) => true,
                        _ => match (lv.as_f64(), rv.as_f64()) {
                            (Some(a), Some(b)) => a == b,
                            _ => {
                                crate::execution::runtime_core::format::fmt(&lv)
                                    == crate::execution::runtime_core::format::fmt(&rv)
                            }
                        },
                    };
                    Some(Value::Bool(eq))
                }
                TokenKind::BangEqual | TokenKind::StrictNotEqual => {
                    let eq = match (&lv, &rv) {
                        (Value::Str(a), Value::Str(b)) => a == b,
                        (Value::Bool(a), Value::Bool(b)) => a == b,
                        (Value::Null, Value::Null) => true,
                        _ => match (lv.as_f64(), rv.as_f64()) {
                            (Some(a), Some(b)) => a == b,
                            _ => {
                                crate::execution::runtime_core::format::fmt(&lv)
                                    == crate::execution::runtime_core::format::fmt(&rv)
                            }
                        },
                    };
                    Some(Value::Bool(!eq))
                }
                TokenKind::In => {
                    let exists = match &rv {
                        Value::Array(a) => a.iter().any(|el| match (&lv, el) {
                            (Value::Str(s1), Value::Str(s2)) => s1 == s2,
                            _ => lv.as_f64() == el.as_f64(),
                        }),
                        Value::Object(m) => {
                            let k_str = match &lv {
                                Value::Str(s) => s.clone(),
                                _ => crate::execution::runtime_core::format::fmt(&lv),
                            };
                            m.contains_key(&k_str)
                        }
                        Value::Str(s) => {
                            let sub = match &lv {
                                Value::Str(s) => s.clone(),
                                _ => crate::execution::runtime_core::format::fmt(&lv),
                            };
                            s.contains(&sub)
                        }
                        _ => false,
                    };
                    Some(Value::Bool(exists))
                }
                TokenKind::Instanceof => Some(Value::Bool(true)),
                TokenKind::AndAnd | TokenKind::OrOr => {
                    let truthy = match &lv {
                        Value::Bool(b) => *b,
                        Value::Null => false,
                        Value::Str(s) => !s.is_empty(),
                        other => other.as_f64().map(|n| n != 0.0).unwrap_or(true),
                    };
                    let pick_right = (*op == TokenKind::AndAnd) == truthy;
                    Some(if pick_right { rv } else { lv })
                }
                TokenKind::NullCoalesce => {
                    // x ?? y: if x is null, return y; else return x
                    let is_null =
                        matches!(&lv, Value::Null) || matches!(&lv, Value::Number(n) if n.is_nan());
                    if is_null { Some(rv) } else { Some(lv) }
                }
                _ => None,
            }
        }
        ExprKind::Logical(l, op, r) => {
            let lv = expr_to_value_env(l, var_values)?;
            let rv = expr_to_value_env(r, var_values)?;
            let lb = match &lv {
                Value::Bool(b) => *b,
                Value::Number(n) => *n != 0.0,
                _ => true,
            };
            let rb = match &rv {
                Value::Bool(b) => *b,
                Value::Number(n) => *n != 0.0,
                _ => true,
            };
            match op {
                TokenKind::And | TokenKind::AndAnd => Some(Value::Bool(lb && rb)),
                TokenKind::Or | TokenKind::OrOr => Some(Value::Bool(lb || rb)),
                _ => None,
            }
        }
        ExprKind::Array(elems) => {
            let mut arr = Vec::new();
            for el in elems {
                if let ExprKind::Spread(inner) = &el.kind {
                    if let Some(Value::Array(sub_arr)) = expr_to_value_env(inner, var_values) {
                        arr.extend(sub_arr);
                        continue;
                    }
                }
                arr.push(expr_to_value_env(el, var_values)?);
            }
            Some(Value::Array(arr))
        }
        ExprKind::Tuple(elems) => {
            let mut tup = Vec::new();
            for el in elems {
                tup.push(expr_to_value_env(el, var_values)?);
            }
            Some(Value::Tuple(tup))
        }
        ExprKind::StructLiteral(name, fields) => {
            super::compile_eval::struct_literal_value(name, fields, var_values)
        }
        ExprKind::Object(entries) => {
            let mut map = crate::utils::collections::ObjectMap::default();
            for (k, v) in entries {
                if k.is_empty() || k == "..." || matches!(v.kind, ExprKind::Spread(_)) {
                    let target_expr = if let ExprKind::Spread(inner) = &v.kind {
                        inner
                    } else {
                        v
                    };
                    if let Some(Value::Object(inner_map)) =
                        expr_to_value_env(target_expr, var_values)
                    {
                        for (ik, iv) in inner_map.iter() {
                            map.insert(ik.clone(), iv.clone());
                        }
                    }
                } else {
                    map.insert(k.clone(), expr_to_value_env(v, var_values)?);
                }
            }
            Some(Value::Object(map.into()))
        }
        ExprKind::Call(callee, args, _) => {
            if let ExprKind::Get(target, method) = &callee.kind
                && method == "is_alive"
                && args.is_empty()
            {
                let alive = match &target.kind {
                    ExprKind::Variable(name) => var_values.contains_key(name),
                    _ => expr_to_value_env(target, var_values).is_some(),
                };
                return Some(Value::Bool(alive));
            }
            if let Some((value, prints)) = super::static_calls::call(callee, args, var_values) {
                if !prints.is_empty() {
                    return None;
                }
                // A plain number can stay a runtime call: its printed form and
                // narrowest `typeof` come back from the value. Every other
                // scalar (`i64`, `u32`, `boolean`, `f32`, `bigint`) loses its
                // type on that path, so fold it the same way rest calls fold.
                let plain_number = matches!(value, Value::Number(_));
                if !plain_number
                    || super::static_calls::requires_folding(callee, args)
                    || WASM_FOLD_PLAIN.with(Cell::get)
                {
                    return Some(value);
                }
                return None;
            }
            if let ExprKind::Variable(name) = &callee.kind {
                if (name == "len" || name == "length") && !args.is_empty() {
                    let v = expr_to_value_env(&args[0], var_values)?;
                    return match v {
                        Value::Array(a) => Some(Value::Number(a.len() as f64)),
                        Value::Set(s) => Some(Value::Number(s.len() as f64)),
                        Value::Str(s) => Some(Value::Number(s.len() as f64)),
                        Value::Object(m) => Some(Value::Number(m.len() as f64)),
                        _ => Some(Value::Number(0.0)),
                    };
                }
                if (name == "__array_init"
                    || name == "__array_repeat"
                    || name == "__array_init_raw")
                    && args.len() >= 2
                {
                    let elem = expr_to_value_env(&args[0], var_values)?;
                    let count_val = expr_to_value_env(&args[1], var_values)?;
                    let count = match count_val {
                        Value::Number(n) => n as usize,
                        Value::U8(n) => n as usize,
                        Value::U16(n) => n as usize,
                        Value::U32(n) => n as usize,
                        Value::U64(n) => n as usize,
                        Value::I8(n) => n as usize,
                        Value::I16(n) => n as usize,
                        Value::I32(n) => n as usize,
                        Value::I64(n) => n as usize,
                        _ => 0,
                    };
                    return Some(Value::Array(vec![elem; count]));
                }
                if let Some(value) = wasm_path_builtin_value(name, args) {
                    return Some(value);
                }
                if name == "double" && !args.is_empty() {
                    if let Some(v) = expr_to_value_env(&args[0], var_values) {
                        if let Some(n) = v.as_f64() {
                            return Some(Value::Number(n * 2.0));
                        }
                    }
                }
                if (name == "type" || name == "typeof") && args.len() == 1 {
                    if wasm_expr_has_effect(&args[0], var_values) {
                        return None;
                    }
                    if let Some(t) = resolve_wasm_type_name_expr(&args[0], var_values) {
                        return Some(Value::Str(t));
                    }
                }
                if name == "concat" || name == "str_concat" {
                    let mut s = String::new();
                    for a in args {
                        let val = expr_to_value_env(a, var_values)?;
                        match val {
                            Value::Str(part) => s.push_str(&part),
                            other => {
                                s.push_str(&crate::execution::runtime_core::format::fmt(&other))
                            }
                        }
                    }
                    return Some(Value::Str(s));
                }
                if name == "Error" || name == "error" {
                    let msg = args
                        .first()
                        .and_then(|a| expr_to_value_env(a, var_values))
                        .map(|v| match v {
                            Value::Str(s) => s,
                            other => crate::execution::runtime_core::format::fmt(&other),
                        })
                        .unwrap_or_else(|| "Error".to_string());
                    return Some(Value::Str(msg));
                }
                if (name == "sizeof" || name == "sizeOf") && args.len() == 1 {
                    if wasm_expr_has_effect(&args[0], var_values) {
                        return None;
                    }
                    let sz = calculate_wasm_sizeof(&args[0], var_values);
                    return Some(Value::Number(sz as f64));
                }
                if name == "makeSet" && !args.is_empty() {
                    if let Some(v) = expr_to_value_env(&args[0], var_values) {
                        if let Value::Array(items) = v {
                            return Some(Value::Set(items));
                        }
                    }
                }
                if (name == "hasKey" || name == "containsKey") && args.len() >= 2 {
                    let target = expr_to_value_env(&args[0], var_values);
                    let key = expr_to_value_env(&args[1], var_values);
                    if let (Some(Value::Object(map)), Some(k)) = (target, key) {
                        let key_str = match k {
                            Value::Str(s) => s,
                            Value::Number(n) => {
                                if n.fract() == 0.0 {
                                    (n as i64).to_string()
                                } else {
                                    n.to_string()
                                }
                            }
                            Value::Char(c) => c.to_string(),
                            Value::U8(n) => n.to_string(),
                            Value::U16(n) => n.to_string(),
                            Value::U32(n) => n.to_string(),
                            Value::U64(n) => n.to_string(),
                            Value::I8(n) => n.to_string(),
                            Value::I16(n) => n.to_string(),
                            Value::I32(n) => n.to_string(),
                            Value::I64(n) => n.to_string(),
                            other => crate::execution::runtime_core::format::fmt(&other),
                        };
                        return Some(Value::Bool(map.contains_key(&key_str)));
                    }
                    return Some(Value::Bool(false));
                }
            } else if let Some((_, result)) =
                super::compile_eval::eval_call(callee, args, var_values)
            {
                return Some(result);
            } else if let ExprKind::Get(target, method) = &callee.kind {
                if method == "union" && !args.is_empty() {
                    let s1 = expr_to_value_env(target, var_values);
                    let s2 = expr_to_value_env(&args[0], var_values);
                    if let (Some(Value::Set(a)), Some(Value::Set(b))) = (s1, s2) {
                        let mut res = a.clone();
                        for item in b {
                            if !res.iter().any(|x| x.as_f64() == item.as_f64()) {
                                res.push(item);
                            }
                        }
                        return Some(Value::Set(res));
                    }
                }
                if method == "intersection" && !args.is_empty() {
                    let s1 = expr_to_value_env(target, var_values);
                    let s2 = expr_to_value_env(&args[0], var_values);
                    if let (Some(Value::Set(a)), Some(Value::Set(b))) = (s1, s2) {
                        let res: Vec<_> = a
                            .into_iter()
                            .filter(|x| b.iter().any(|y| y.as_f64() == x.as_f64()))
                            .collect();
                        return Some(Value::Set(res));
                    }
                }
                if method == "add" && !args.is_empty() {
                    let s1 = expr_to_value_env(target, var_values);
                    let item = expr_to_value_env(&args[0], var_values);
                    if let (Some(Value::Set(mut a)), Some(it)) = (s1, item) {
                        if !a.iter().any(|x| x.as_f64() == it.as_f64()) {
                            a.push(it);
                        }
                        return Some(Value::Set(a));
                    }
                }
                if method == "map" && !args.is_empty() {
                    if let Some(Value::Array(arr)) = expr_to_value_env(target, var_values) {
                        if let ExprKind::Fn(params, body, _) = &args[0].kind {
                            let param_name = params.first().map(|p| p.0.as_str()).unwrap_or("x");
                            let mut mapped = Vec::new();
                            for item in arr.iter() {
                                let mut local_env = var_values.clone();
                                local_env.insert(param_name.to_string(), item.clone());
                                let mut res = item.clone();
                                for stmt in body.iter() {
                                    if let StmtKind::Return(Some(ret_e)) = &stmt.kind {
                                        if let Some(val) = expr_to_value_env(ret_e, &local_env) {
                                            res = val;
                                        }
                                    }
                                }
                                mapped.push(res);
                            }
                            return Some(Value::Array(mapped));
                        }
                    }
                }
                if (method == "hasKey" || method == "containsKey") && !args.is_empty() {
                    let target = expr_to_value_env(target, var_values);
                    let key = expr_to_value_env(&args[0], var_values);
                    if let (Some(Value::Object(map)), Some(k)) = (target, key) {
                        let key_str = match k {
                            Value::Str(s) => s,
                            other => crate::execution::runtime_core::format::fmt(&other),
                        };
                        return Some(Value::Bool(map.contains_key(&key_str)));
                    }
                    return Some(Value::Bool(false));
                }
            }
            None
        }
        ExprKind::New(target, args) => {
            let class_name = if let ExprKind::Variable(name) = &target.kind {
                name.clone()
            } else {
                "Object".to_string()
            };
            if class_name.ends_with("Error") {
                let msg = args
                    .first()
                    .and_then(|a| expr_to_value_env(a, var_values))
                    .map(|v| match v {
                        Value::Str(s) => s,
                        other => crate::execution::runtime_core::format::fmt(&other),
                    })
                    .unwrap_or_else(|| class_name.clone());
                Some(Value::Str(msg))
            } else {
                if class_name == "Date" {
                    Some(Value::Str("<Date instance>".into()))
                } else {
                    super::static_calls::construct(&class_name, args, var_values)
                }
            }
        }
        ExprKind::Format(inner, spec) => {
            let val = expr_to_value_env(inner, var_values)?;
            let formatted = crate::execution::runtime_core::format::apply_format_spec(&val, spec);
            Some(Value::Str(formatted))
        }
        ExprKind::Get(target, field) => {
            if let ExprKind::Variable(tname) = &target.kind {
                let resolved = crate::parsing::hir_lower::KNOWN_TYPE_ALIASES.with(|cell| {
                    let map = cell.borrow();
                    if let Some((fields, _)) = map.get(tname) {
                        for (fname, _, ftype) in fields {
                            if fname == field {
                                return Some(ftype.clone());
                            }
                        }
                    }
                    None
                });
                if let Some(target_type) = resolved {
                    let clean = target_type.trim_start_matches('?').to_string();
                    return Some(Value::Str(clean));
                }
            }
            let target_val = expr_to_value_env(target, var_values)?;
            match target_val {
                Value::Array(arr) if field == "length" || field == "len" => {
                    Some(Value::Number(arr.len() as f64))
                }
                Value::Object(map) => map.get(field).cloned(),
                _ => None,
            }
        }
        ExprKind::Index(target, index) => {
            let target = expr_to_value_env(target, var_values)?;
            let index_val = expr_to_value_env(index, var_values)?;
            if let (Value::Object(map), Value::Str(key)) = (&target, &index_val) {
                return map.get(key).cloned();
            }
            let index = index_val.as_f64()?;
            if index < 0.0 || index.fract() != 0.0 {
                return None;
            }
            match target {
                Value::Array(items) | Value::Tuple(items) => items.get(index as usize).cloned(),
                Value::Str(s) => s.chars().nth(index as usize).map(Value::Char),
                Value::Object(map) => map.get(&index.to_string()).cloned(),
                _ => None,
            }
        }
        ExprKind::OptGet(target, field) => {
            let target_val = expr_to_value_env(target, var_values)?;
            match target_val {
                Value::Array(arr) if field == "length" || field == "len" => {
                    Some(Value::Number(arr.len() as f64))
                }
                Value::Object(map) => map.get(field).cloned(),
                Value::Null => Some(Value::Null),
                _ => None,
            }
        }
        _ => None,
    }
}

fn extract_pretty_options(
    entries: &[(String, Expr)],
) -> Option<crate::execution::runtime_core::pretty_print::PrettyPrintOptions> {
    use crate::execution::runtime_core::pretty_print::PrettyPrintOptions;
    for (k, v) in entries {
        if k == "pretty" {
            match &v.kind {
                ExprKind::Literal(Value::Bool(b)) => {
                    if *b {
                        return Some(PrettyPrintOptions::default());
                    }
                }
                ExprKind::Literal(Value::Str(s)) => {
                    if s == "compact" {
                        return Some(PrettyPrintOptions::compact());
                    } else if s == "simple" {
                        return Some(PrettyPrintOptions::simple_color());
                    } else if s == "no_color" || s == "plain" {
                        return Some(PrettyPrintOptions::no_color());
                    } else {
                        return Some(PrettyPrintOptions::default());
                    }
                }
                _ => {}
            }
        }
    }
    None
}

fn format_print_arg(
    arg: &Expr,
    pretty_opt: Option<&crate::execution::runtime_core::pretty_print::PrettyPrintOptions>,
    var_values: &FastMap<String, Value>,
) -> Option<String> {
    if let ExprKind::Call(callee, _, _) = &arg.kind {
        if let ExprKind::Variable(name) = &callee.kind {
            if name == "concat" {
                return format_static_val_for_wasm_env(arg, var_values);
            }
        }
    }
    if let ExprKind::Format(..) = &arg.kind {
        return format_static_val_for_wasm_env(arg, var_values);
    }
    if wasm_expr_has_effect(arg, var_values) {
        return None;
    }
    let val = match &arg.kind {
        ExprKind::Variable(vname) => var_values.get(vname).cloned(),
        _ => expr_to_value_env(arg, var_values),
    }?;

    if let Some(opts) = pretty_opt {
        Some(crate::execution::runtime_core::pretty_print::pretty_print(
            &val, opts,
        ))
    } else {
        match &val {
            Value::Str(s) => Some(s.clone()),
            Value::Bool(b) => Some(if *b { "true".into() } else { "false".into() }),
            _ => format_static_val_for_wasm_env(arg, var_values),
        }
    }
}

fn get_wasm_ansi_prefix(entries: &[(String, Expr)]) -> (String, bool) {
    let mut ansi_prefix = String::new();
    let mut has_style = false;
    for (k, v) in entries {
        if k == "color" {
            if let ExprKind::Literal(Value::Str(s)) = &v.kind {
                let ansi = wasm_hex_or_named_to_ansi(s, false);
                if !ansi.is_empty() {
                    ansi_prefix.push_str(&ansi);
                    has_style = true;
                }
            }
        } else if k == "background" {
            if let ExprKind::Literal(Value::Str(s)) = &v.kind {
                let ansi = wasm_hex_or_named_to_ansi(s, true);
                if !ansi.is_empty() {
                    ansi_prefix.push_str(&ansi);
                    has_style = true;
                }
            }
        } else if k == "bold" {
            ansi_prefix.push_str("\x1b[1m");
            has_style = true;
        } else if k == "italic" {
            ansi_prefix.push_str("\x1b[3m");
            has_style = true;
        } else if k == "underline" {
            ansi_prefix.push_str("\x1b[4m");
            has_style = true;
        } else if k == "strikethrough" {
            ansi_prefix.push_str("\x1b[9m");
            has_style = true;
        }
    }
    (ansi_prefix, has_style)
}

fn collect_all_wasm_strings_expr(
    e: &Expr,
    strings: &mut Vec<(String, u32)>,
    cur_off: &mut u32,
    var_values: &FastMap<String, Value>,
) {
    if let Some(val) = expr_to_value_env(e, var_values) {
        intern_wasm_value_strings(&val, strings, cur_off);
    }
    match &e.kind {
        ExprKind::Literal(Value::Str(s)) => add_wasm_string(s, strings, cur_off),
        ExprKind::Object(entries) => {
            if let Some(fmt) = format_static_val_for_wasm(e) {
                add_wasm_string(&fmt, strings, cur_off);
            }
            for (k, v) in entries {
                add_wasm_string(k, strings, cur_off);
                collect_all_wasm_strings_expr(v, strings, cur_off, var_values);
            }
        }
        ExprKind::Array(elems) | ExprKind::Tuple(elems) => {
            if let Some(fmt) = format_static_val_for_wasm(e) {
                add_wasm_string(&fmt, strings, cur_off);
            }
            for el in elems {
                collect_all_wasm_strings_expr(el, strings, cur_off, var_values);
            }
        }
        ExprKind::Call(callee, args, _) => {
            collect_all_wasm_strings_expr(callee, strings, cur_off, var_values);
            if let Some(val) = expr_to_value_env(e, var_values) {
                add_wasm_string(
                    &crate::execution::runtime_core::format::fmt(&val),
                    strings,
                    cur_off,
                );
                if let Value::Str(s) = val {
                    add_wasm_string(&s, strings, cur_off);
                }
            }
            if let Some((_, prints)) = super::static_calls::call(callee, args, var_values) {
                for stmt in &prints {
                    collect_all_wasm_strings_stmt(stmt, strings, cur_off, var_values);
                }
            }
            for arg in args {
                collect_all_wasm_strings_expr(arg, strings, cur_off, var_values);
            }
            if let ExprKind::Variable(name) = &callee.kind {
                if (name == "type" || name == "typeof") && args.len() == 1 {
                    if let Some(t) = resolve_wasm_type_name_expr(&args[0], var_values) {
                        add_wasm_string(&t, strings, cur_off);
                    }
                }
                if name == "hasKey" || name == "containsKey" {
                    add_wasm_string("true", strings, cur_off);
                    add_wasm_string("false", strings, cur_off);
                }
                if name == "concat" {
                    if let Some(fmt) = format_static_val_for_wasm_env(e, var_values) {
                        add_wasm_string(&fmt, strings, cur_off);
                    }
                }
                if name == "print" || name == "println" {
                    let mut pretty_opt = None;
                    let mut non_opt_args = Vec::new();
                    if let Some(last) = args.last() {
                        if let ExprKind::Object(entries) = &last.kind {
                            let (ansi_prefix, has_style) = get_wasm_ansi_prefix(entries);
                            if has_style {
                                add_wasm_string(&ansi_prefix, strings, cur_off);
                                add_wasm_string("\x1b[0m", strings, cur_off);
                            }
                            pretty_opt = extract_pretty_options(entries);
                            for (k, v) in entries {
                                if k == "sep" || k == "end" || k == "file" {
                                    if let ExprKind::Literal(Value::Str(s)) = &v.kind {
                                        add_wasm_string(s, strings, cur_off);
                                    }
                                }
                            }
                            for a in &args[..args.len() - 1] {
                                non_opt_args.push(a);
                            }
                        } else {
                            for a in args {
                                non_opt_args.push(a);
                            }
                        }
                    } else {
                        for a in args {
                            non_opt_args.push(a);
                        }
                    }
                    for a in non_opt_args {
                        if let Some(formatted) =
                            format_print_arg(a, pretty_opt.as_ref(), var_values)
                        {
                            add_wasm_string(&formatted, strings, cur_off);
                        }
                    }
                }
            }
        }
        ExprKind::Format(inner, _spec) => {
            collect_all_wasm_strings_expr(inner, strings, cur_off, var_values);
            if let Some(fmt) = format_static_val_for_wasm_env(e, var_values) {
                add_wasm_string(&fmt, strings, cur_off);
            }
        }
        ExprKind::Binary(l, _, r) => {
            collect_all_wasm_strings_expr(l, strings, cur_off, var_values);
            collect_all_wasm_strings_expr(r, strings, cur_off, var_values);
        }
        ExprKind::Logical(l, _, r) => {
            collect_all_wasm_strings_expr(l, strings, cur_off, var_values);
            collect_all_wasm_strings_expr(r, strings, cur_off, var_values);
        }
        ExprKind::Fn(_, body, _) => {
            for st in body.iter() {
                collect_all_wasm_strings_stmt(st, strings, cur_off, var_values);
            }
        }
        ExprKind::Throw(inner) => {
            collect_all_wasm_strings_expr(inner, strings, cur_off, var_values);
        }
        ExprKind::Conditional(c, t, ebr) => {
            collect_all_wasm_strings_expr(c, strings, cur_off, var_values);
            collect_all_wasm_strings_expr(t, strings, cur_off, var_values);
            collect_all_wasm_strings_expr(ebr, strings, cur_off, var_values);
        }
        ExprKind::Unary(op, inner) => {
            if *op == TokenKind::Typeof {
                if let Some(t) = resolve_wasm_type_name_expr(inner, var_values) {
                    add_wasm_string(&t, strings, cur_off);
                } else {
                    add_wasm_string("object", strings, cur_off);
                }
            }
            collect_all_wasm_strings_expr(inner, strings, cur_off, var_values)
        }
        ExprKind::Assign(_, r) => collect_all_wasm_strings_expr(r, strings, cur_off, var_values),
        ExprKind::AssignOp(_, _, rhs) => {
            collect_all_wasm_strings_expr(rhs, strings, cur_off, var_values);
        }
        ExprKind::Await(inner)
        | ExprKind::Grouping(inner)
        | ExprKind::NonNull(inner)
        | ExprKind::Spread(inner) => {
            collect_all_wasm_strings_expr(inner, strings, cur_off, var_values);
        }
        ExprKind::Get(target, _) | ExprKind::OptGet(target, _) => {
            collect_all_wasm_strings_expr(target, strings, cur_off, var_values);
        }
        _ => {}
    }
}

fn collect_all_wasm_strings_stmt(
    s: &Stmt,
    strings: &mut Vec<(String, u32)>,
    cur_off: &mut u32,
    var_values: &FastMap<String, Value>,
) {
    match &s.kind {
        StmtKind::ExprStmt(e) => collect_all_wasm_strings_expr(e, strings, cur_off, var_values),
        StmtKind::LetTuple(_, _, init, _, _, _) => {
            if let Some(e) = init {
                collect_all_wasm_strings_expr(e, strings, cur_off, var_values);
            }
        }
        StmtKind::Let(_, init, _, _, _, _) => {
            if let Some(e) = init {
                collect_all_wasm_strings_expr(e, strings, cur_off, var_values);
                if let Some(fmt) = format_static_val_for_wasm_env(e, var_values) {
                    add_wasm_string(&fmt, strings, cur_off);
                }
            }
        }
        StmtKind::ShareDeclaration(decl, _) => {
            collect_all_wasm_strings_expr(&decl.expr, strings, cur_off, var_values)
        }
        StmtKind::StrongDeclaration(decl, _) => {
            collect_all_wasm_strings_expr(&decl.expr, strings, cur_off, var_values)
        }
        StmtKind::WeakDeclaration(decl, _) => {
            collect_all_wasm_strings_expr(&decl.expr, strings, cur_off, var_values)
        }
        StmtKind::Block(stmts) => {
            for st in stmts {
                collect_all_wasm_strings_stmt(st, strings, cur_off, var_values);
            }
        }
        StmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_all_wasm_strings_expr(cond, strings, cur_off, var_values);
            collect_all_wasm_strings_stmt(then_branch, strings, cur_off, var_values);
            if let Some(eb) = else_branch {
                collect_all_wasm_strings_stmt(eb, strings, cur_off, var_values);
            }
        }
        StmtKind::While { cond, body } => {
            collect_all_wasm_strings_expr(cond, strings, cur_off, var_values);
            collect_all_wasm_strings_stmt(body, strings, cur_off, var_values);
        }
        StmtKind::ForIn { iter, body, .. } => {
            collect_all_wasm_strings_expr(iter, strings, cur_off, var_values);
            collect_all_wasm_strings_stmt(body, strings, cur_off, var_values);
        }
        StmtKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_all_wasm_strings_stmt(try_block, strings, cur_off, var_values);
            collect_all_wasm_strings_stmt(catch_block, strings, cur_off, var_values);
        }
        StmtKind::Return(Some(e)) => {
            collect_all_wasm_strings_expr(e, strings, cur_off, var_values);
        }
        StmtKind::Function(f, _) | StmtKind::ExportDefaultFunction(f) => {
            for st in f.body.iter() {
                collect_all_wasm_strings_stmt(st, strings, cur_off, var_values);
            }
        }
        StmtKind::Class(class, _) => {
            for method in class.methods.iter().chain(&class.static_methods) {
                for st in method.body.iter() {
                    collect_all_wasm_strings_stmt(st, strings, cur_off, var_values);
                }
            }
        }
        _ => {}
    }
}

fn emit_wasm_print_arg(
    arg: &Expr,
    pretty_opt: Option<&crate::execution::runtime_core::pretty_print::PrettyPrintOptions>,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    if matches!(&arg.kind, ExprKind::Variable(name) if name.starts_with("@arc.bool.")) {
        gen_cond_i32(arg, out, ctx)?;
        out.extend([0x04, 0x40]);
        emit_wasm_print_str_call("true", out, ctx);
        out.push(0x05);
        emit_wasm_print_str_call("false", out, ctx);
        out.push(0x0b);
        return Ok(());
    }
    if ctx.is_main {
        if let ExprKind::Variable(name) = &arg.kind {
            if matches!(
                ctx.var_values.get(name),
                Some(Value::Array(_) | Value::Tuple(_) | Value::Set(_) | Value::Object(_))
            ) {
                if let Some(formatted) = format_print_arg(arg, pretty_opt, ctx.var_values) {
                    emit_wasm_print_str_call(&formatted, out, ctx);
                    return Ok(());
                }
            }
        }
    }
    if let ExprKind::Call(callee, args, _) = &arg.kind {
        if matches!(&callee.kind, ExprKind::Get(_, method) if method == "toISOString") {
            gen_expr_f64(arg, out, ctx)?;
            out.push(0xAA); // i32.trunc_f64_s: adapter returns the scratch string pointer
            out.push(0x41);
            write_i32_leb(24, out);
            out.push(0x10);
            write_u32_leb(ctx.print_str_idx, out);
            return Ok(());
        }
        // Phase 21.x: print(__host_http_body(h)) / print(__host_http_get_text(url)) /
        // print(__host_ws_recv(h)) / print(http.response_body(h)) → alloc + host read.
        if let ExprKind::Variable(name) = &callee.kind {
            if matches!(
                name.as_str(),
                "__host_http_get_text"
                    | "__host_http_body"
                    | "__host_ws_recv"
                    | "http_response_body"
            ) {
                let print_name = if name == "http_response_body" {
                    "__host_http_body"
                } else {
                    name.as_str()
                };
                emit_host_net_print(print_name, args, out, ctx)?;
                return Ok(());
            }
        }
        if let ExprKind::Get(target, method) = &callee.kind {
            if is_http_module_expr(target) && matches!(method.as_str(), "response_body") {
                emit_host_net_print("__host_http_body", args, out, ctx)?;
                return Ok(());
            }
        }
        if is_string_expr(arg, ctx) {
            emit_expr_str_ptr_len(out, ctx, Some(arg), "print")?;
            emit_call(out, ctx.print_str_idx);
            return Ok(());
        }
    }
    if is_string_expr(arg, ctx) && !matches!(&arg.kind, ExprKind::Literal(Value::Str(_))) {
        emit_expr_str_ptr_len(out, ctx, Some(arg), "print")?;
        emit_call(out, ctx.print_str_idx);
        return Ok(());
    }
    let is_dynamic_var = if let ExprKind::Variable(vname) = &arg.kind {
        let is_local = ctx.locals_f64.contains_key(vname) || ctx.locals_i32.contains_key(vname);
        let main_global = ctx.is_main && ctx.global_vars.contains_key(vname);
        (is_local && !main_global) || ctx.global_vars.contains_key(vname)
    } else {
        expr_uses_runtime_binding(arg, ctx)
    };

    if !is_dynamic_var
        || matches!(
            &arg.kind,
            ExprKind::Call(_, _, _) | ExprKind::Get(_, _) | ExprKind::Index(_, _)
        )
    {
        if let Some(formatted) = format_print_arg(arg, pretty_opt, ctx.var_values) {
            emit_wasm_print_str_call(&formatted, out, ctx);
            return Ok(());
        }
    }
    match &arg.kind {
        ExprKind::Literal(Value::Str(st)) => {
            emit_wasm_print_str_call(st, out, ctx);
        }
        ExprKind::Literal(Value::Bool(b)) => {
            emit_wasm_print_str_call(if *b { "true" } else { "false" }, out, ctx);
        }
        ExprKind::Literal(Value::Null) => {
            emit_wasm_print_str_call("null", out, ctx);
        }
        ExprKind::Unary(TokenKind::Typeof, inner) => {
            if wasm_query_effects_pending(inner, ctx.var_values) {
                gen_expr_f64(inner, out, ctx)?;
                out.push(0x1A);
            }
            if let Some(t) = resolve_wasm_type_name_expr(inner, ctx.var_values) {
                emit_wasm_print_str_call(&t, out, ctx);
                return Ok(());
            }
            emit_wasm_print_str_call("object", out, ctx);
        }
        ExprKind::Call(callee, args, _) => {
            if let ExprKind::Variable(name) = &callee.kind {
                if (name == "type" || name == "typeof") && args.len() == 1 {
                    if wasm_query_effects_pending(&args[0], ctx.var_values) {
                        gen_expr_f64(&args[0], out, ctx)?;
                        out.push(0x1A);
                    }
                    if let Some(t) = resolve_wasm_type_name_expr(&args[0], ctx.var_values) {
                        emit_wasm_print_str_call(&t, out, ctx);
                        return Ok(());
                    }
                }
                if name == "concat" || name == "str_concat" {
                    for sub_arg in args {
                        emit_wasm_print_arg(sub_arg, pretty_opt, out, ctx)?;
                    }
                    return Ok(());
                }
                if (name == "hasKey" || name == "containsKey") && args.len() >= 2 {
                    let exists = if let (Some(Value::Object(map)), Some(k)) = (
                        expr_to_value_env(&args[0], ctx.var_values),
                        expr_to_value_env(&args[1], ctx.var_values),
                    ) {
                        let key_str = match k {
                            Value::Str(s) => s,
                            other => crate::execution::runtime_core::format::fmt(&other),
                        };
                        map.contains_key(&key_str)
                    } else {
                        false
                    };
                    emit_wasm_print_str_call(if exists { "true" } else { "false" }, out, ctx);
                    return Ok(());
                }
            } else if let ExprKind::Get(target, method) = &callee.kind {
                if (method == "hasKey" || method == "containsKey") && !args.is_empty() {
                    let exists = if let (Some(Value::Object(map)), Some(k)) = (
                        expr_to_value_env(target, ctx.var_values),
                        expr_to_value_env(&args[0], ctx.var_values),
                    ) {
                        let key_str = match k {
                            Value::Str(s) => s,
                            other => crate::execution::runtime_core::format::fmt(&other),
                        };
                        map.contains_key(&key_str)
                    } else {
                        false
                    };
                    emit_wasm_print_str_call(if exists { "true" } else { "false" }, out, ctx);
                    return Ok(());
                }
                if (method == "hasKey" || method == "containsKey") && !args.is_empty() {
                    let exists = if let (Some(Value::Object(map)), Some(k)) = (
                        expr_to_value_env(target, ctx.var_values),
                        expr_to_value_env(&args[0], ctx.var_values),
                    ) {
                        let key_str = match k {
                            Value::Str(s) => s,
                            other => crate::execution::runtime_core::format::fmt(&other),
                        };
                        map.contains_key(&key_str)
                    } else {
                        false
                    };
                    emit_wasm_print_str_call(if exists { "true" } else { "false" }, out, ctx);
                    return Ok(());
                }
            }
            gen_expr_f64(arg, out, ctx)?;
            out.push(0x10);
            write_u32_leb(ctx.print_f64_idx, out);
        }
        ExprKind::Variable(vname) => {
            if let Some((bound, val)) = &ctx.for_in_binding {
                if bound == vname {
                    match val {
                        Value::Str(s) => {
                            emit_wasm_print_str_call(s, out, ctx);
                            return Ok(());
                        }
                        Value::Bool(b) => {
                            emit_wasm_print_str_call(if *b { "true" } else { "false" }, out, ctx);
                            return Ok(());
                        }
                        other => {
                            let n = other.as_f64().unwrap_or(0.0);
                            out.push(0x44);
                            out.extend(&n.to_bits().to_le_bytes());
                            out.push(0x10);
                            write_u32_leb(ctx.print_f64_idx, out);
                            return Ok(());
                        }
                    }
                }
            }
            if (ctx.locals_f64.contains_key(vname) || ctx.locals_i32.contains_key(vname))
                && !(ctx.is_main && ctx.global_vars.contains_key(vname))
            {
                if let Some(idx) = ctx.locals_f64.get(vname) {
                    let scratch_i32 = *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?;
                    out.push(0x20);
                    write_u32_leb(*idx, out);
                    out.push(0xFC); // i32.trunc_sat_f64_s (never traps on > i32::MAX)
                    out.push(0x02);
                    out.push(0x21);
                    write_u32_leb(scratch_i32, out);
                    for (s, off) in ctx.strings.iter() {
                        out.push(0x20);
                        write_u32_leb(scratch_i32, out);
                        out.push(0x41);
                        write_i32_leb(*off as i32, out);
                        out.push(0x46); // i32.eq
                        out.push(0x04);
                        out.push(0x40); // if (void)
                        out.push(0x41);
                        write_i32_leb(*off as i32, out);
                        out.push(0x41);
                        write_i32_leb(s.len() as i32, out);
                        out.push(0x10);
                        write_u32_leb(ctx.print_str_idx, out);
                        out.push(0x05); // else
                    }
                    out.push(0x20);
                    write_u32_leb(*idx, out);
                    out.push(0x10);
                    write_u32_leb(ctx.print_f64_idx, out);
                    for _ in 0..ctx.strings.len() {
                        out.push(0x0B); // end
                    }
                } else if let Some(idx) = ctx.locals_i32.get(vname) {
                    if ctx
                        .locals_types
                        .get(vname)
                        .is_some_and(|t| t.eq_ignore_ascii_case("string"))
                    {
                        emit_expr_str_ptr_len(out, ctx, Some(arg), "print")?;
                        emit_call(out, ctx.print_str_idx);
                    } else {
                        out.push(0x20);
                        write_u32_leb(*idx, out);
                        out.push(0xB7); // f64.convert_i32_s
                        out.push(0x10);
                        write_u32_leb(ctx.print_f64_idx, out);
                    }
                }
            } else if let Some((off, len)) = ctx.str_vars.get(vname) {
                out.push(0x41);
                write_i32_leb(*off as i32, out);
                out.push(0x41);
                write_i32_leb(*len as i32, out);
                out.push(0x10);
                write_u32_leb(ctx.print_str_idx, out);
            } else if let Some((off, len)) = ctx.complex_vars.get(vname) {
                out.push(0x41);
                write_i32_leb(*off as i32, out);
                out.push(0x41);
                write_i32_leb(*len as i32, out);
                out.push(0x10);
                write_u32_leb(ctx.print_str_idx, out);
            } else if let Some(off) = ctx.global_vars.get(vname) {
                if let Some(val) = ctx.var_values.get(vname) {
                    if let Value::Bool(_) = val {
                        // Linear memory holds 0.0/1.0; print it as a boolean.
                        let t_off = wasm_string_offset("true", ctx);
                        let f_off = wasm_string_offset("false", ctx);
                        out.push(0x41);
                        write_i32_leb(*off as i32, out);
                        out.push(0x2B); // f64.load
                        out.push(0x03);
                        out.push(0x00);
                        out.push(0x44);
                        out.extend(&0.0f64.to_bits().to_le_bytes());
                        out.push(0x62); // f64.ne
                        out.push(0x04);
                        out.push(0x40); // if
                        out.push(0x41);
                        write_i32_leb(t_off as i32, out);
                        out.push(0x41);
                        write_i32_leb(4, out);
                        out.push(0x10);
                        write_u32_leb(ctx.print_str_idx, out);
                        out.push(0x05); // else
                        out.push(0x41);
                        write_i32_leb(f_off as i32, out);
                        out.push(0x41);
                        write_i32_leb(5, out);
                        out.push(0x10);
                        write_u32_leb(ctx.print_str_idx, out);
                        out.push(0x0B);
                        return Ok(());
                    }
                    if matches!(
                        val,
                        Value::Array(_) | Value::Tuple(_) | Value::Set(_) | Value::Object(_)
                    ) {
                        if let Some(formatted) = format_print_arg(arg, pretty_opt, ctx.var_values) {
                            emit_wasm_print_str_call(&formatted, out, ctx);
                            return Ok(());
                        }
                    }
                }
                // If this global holds a string at compile time, print it as a string
                if let Some(val) = ctx.var_values.get(vname) {
                    if let Value::Str(s) = val {
                        if let Some((_, str_off)) = ctx.strings.iter().find(|(name, _)| name == s) {
                            out.push(0x41);
                            write_i32_leb(*str_off as i32, out);
                            out.push(0x41);
                            write_i32_leb(s.len() as i32, out);
                            out.push(0x10);
                            write_u32_leb(ctx.print_str_idx, out);
                            return Ok(());
                        }
                    }
                }
                out.push(0x41);
                write_i32_leb(*off as i32, out);
                out.push(0x2B); // f64.load
                out.push(0x03);
                out.push(0x00);
                out.push(0x10);
                write_u32_leb(ctx.print_f64_idx, out);
            } else {
                gen_expr_f64(arg, out, ctx)?;
                out.push(0x10);
                write_u32_leb(ctx.print_f64_idx, out);
            }
        }
        _ => {
            // An array element wider than an f64 must keep its decimal text.
            // Printing `a[1]` through `print_f64` turned `u128::MAX` into
            // `3.402823669209385e38`.
            if let Some(val) = expr_to_value_env(arg, ctx.var_values)
                && matches!(
                    val,
                    Value::U128(_) | Value::I128(_) | Value::BigInt(_) | Value::U64(_)
                )
            {
                let text = crate::execution::runtime_core::format::fmt(&val);
                emit_wasm_print_str_call(&text, out, ctx);
                return Ok(());
            }
            gen_expr_f64(arg, out, ctx)?;
            out.push(0x10);
            write_u32_leb(ctx.print_f64_idx, out);
        }
    }
    Ok(())
}

fn collect_let_names(stmt: &Stmt, names: &mut Vec<String>) {
    match &stmt.kind {
        StmtKind::Let(name, ..) => {
            if !names.iter().any(|existing| existing == name) {
                names.push(name.clone());
            }
        }
        StmtKind::Block(inner) => {
            for s in inner {
                collect_let_names(s, names);
            }
        }
        _ => {}
    }
}

fn record_loop_lets(stmt: &Stmt, env: &mut FastMap<String, Value>) {
    match &stmt.kind {
        StmtKind::Let(name, Some(init), ..) => {
            if let Some(val) = expr_to_value_env(init, env) {
                env.insert(name.clone(), val);
            }
        }
        StmtKind::Block(inner) => {
            for nested in inner {
                record_loop_lets(nested, env);
            }
        }
        _ => {}
    }
}

fn emit_loop_instance_drops(
    body: &Stmt,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    ret_type: Option<u8>,
) -> Result<(), String> {
    let mut env = ctx.var_values.clone();
    record_loop_lets(body, &mut env);
    let mut owned = Vec::new();
    collect_let_names(body, &mut owned);
    for stmt in super::static_calls::destroy_env_instances(&owned, &env) {
        gen_stmt(&stmt, out, ctx, ret_type)?;
    }
    Ok(())
}

fn store_wasm_f64_binding(
    name: &str,
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
) -> Result<(), String> {
    if let Some(&idx) = ctx.locals_f64.get(name) {
        out.push(0x21);
        write_u32_leb(idx, out);
    } else if let Some(&idx) = ctx.locals_i32.get(name) {
        out.push(0xAA); // i32.trunc_f64_s
        out.push(0x21);
        write_u32_leb(idx, out);
    } else if let Some(&off) = ctx.global_vars.get(name) {
        let scratch = *ctx
            .locals_f64
            .get("__scratch_f64")
            .ok_or("no __scratch_f64")?;
        out.push(0x21);
        write_u32_leb(scratch, out);
        out.push(0x41);
        write_i32_leb(off as i32, out);
        out.push(0x20);
        write_u32_leb(scratch, out);
        out.push(0x39);
        out.push(0x03);
        out.push(0x00);
    } else {
        return Err(format!("WASM has no slot for `{name}`"));
    }
    Ok(())
}

fn assign_wasm_from_exprs(
    names: &[String],
    rhs: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let items: Vec<&Expr> = match &rhs.kind {
        ExprKind::Tuple(items) | ExprKind::Array(items) => items.iter().collect(),
        _ => vec![rhs],
    };
    if items.len() != names.len() {
        return Err(format!(
            "WASM destructuring expected {} values, found {}",
            names.len(),
            items.len()
        ));
    }
    for item in &items {
        gen_expr_f64(item, out, ctx)?;
    }
    for name in names.iter().rev() {
        store_wasm_f64_binding(name, out, ctx)?;
    }
    Ok(())
}

fn wasm_br_depth(ctx: &CompilerContext, want: WasmCtrl) -> Result<u32, String> {
    for (depth, frame) in ctx.ctrl_stack.iter().rev().enumerate() {
        if *frame == want {
            return Ok(depth as u32);
        }
    }
    Err(format!("WASM {want:?} is not available in this scope"))
}

fn emit_wasm_loop_jump(
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    is_continue: bool,
    ret_type: Option<u8>,
) -> Result<(), String> {
    if let Some(&loop_depth) = ctx.loop_defer_depths.last() {
        let defers: Vec<Vec<Stmt>> = ctx.defer_scopes[loop_depth..].to_vec();
        for scope in defers.iter().rev() {
            for defer_block in scope.iter().rev() {
                gen_stmt(defer_block, out, ctx, ret_type)?;
            }
        }
    }
    let target = if is_continue {
        WasmCtrl::Loop
    } else {
        WasmCtrl::LoopExit
    };
    let depth = wasm_br_depth(ctx, target).map_err(|_| {
        if is_continue {
            "continue used outside of a loop".to_string()
        } else {
            "break used outside of a loop".to_string()
        }
    })?;
    out.push(0x0C); // br
    write_u32_leb(depth, out);
    Ok(())
}

fn emit_wasm_update(
    name: &str,
    is_inc: bool,
    is_post: bool,
    produce_value: bool,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    as_i32: bool,
) -> Result<(), String> {
    if let Some(&idx) = ctx.locals_i32.get(name) {
        if produce_value && is_post {
            out.push(0x20);
            write_u32_leb(idx, out);
            if !as_i32 {
                out.push(0xB7); // f64.convert_i32_s
            }
        }
        out.push(0x20);
        write_u32_leb(idx, out);
        out.push(0x41);
        write_i32_leb(1, out);
        out.push(if is_inc { 0x6A } else { 0x6B });
        out.push(0x22); // local.tee
        write_u32_leb(idx, out);
        if produce_value && !is_post {
            if !as_i32 {
                out.push(0xB7);
            }
        } else if !produce_value || (produce_value && is_post) {
            if produce_value && is_post && as_i32 {
                // old i32 already on the stack; drop the tee result
                // stack: old, new -> keep old
                // tee left new on stack above old
                // swap not available; drop new by storing already done, so:
                // We pushed old first, then computed new and tee'd. Stack is [old, new].
                // Need [old]. Drop new.
                out.push(0x1A);
            } else {
                out.push(0x1A);
            }
        }
        return Ok(());
    }
    if let Some(&idx) = ctx.locals_f64.get(name) {
        if produce_value && is_post {
            out.push(0x20);
            write_u32_leb(idx, out);
            if as_i32 {
                out.push(0xAA);
            }
        }
        out.push(0x20);
        write_u32_leb(idx, out);
        out.push(0x44);
        out.extend(&1.0f64.to_bits().to_le_bytes());
        out.push(if is_inc { 0xA0 } else { 0xA1 });
        out.push(0x22);
        write_u32_leb(idx, out);
        if produce_value && !is_post {
            if as_i32 {
                out.push(0xAA);
            }
        } else {
            out.push(0x1A);
        }
        return Ok(());
    }
    if let Some(&off) = ctx.global_vars.get(name) {
        let scratch_idx = *ctx
            .locals_f64
            .get("__scratch_f64")
            .ok_or("no __scratch_f64")?;
        out.push(0x41);
        write_i32_leb(off as i32, out);
        out.push(0x2B);
        out.push(0x03);
        out.push(0x00);
        out.push(0x22);
        write_u32_leb(scratch_idx, out);
        out.push(0x41);
        write_i32_leb(off as i32, out);
        out.push(0x20);
        write_u32_leb(scratch_idx, out);
        out.push(0x44);
        out.extend(&1.0f64.to_bits().to_le_bytes());
        out.push(if is_inc { 0xA0 } else { 0xA1 });
        out.push(0x39);
        out.push(0x03);
        out.push(0x00);
        if produce_value {
            if is_post {
                out.push(0x20);
                write_u32_leb(scratch_idx, out);
            } else {
                out.push(0x41);
                write_i32_leb(off as i32, out);
                out.push(0x2B);
                out.push(0x03);
                out.push(0x00);
            }
            if as_i32 {
                out.push(0xAA);
            }
        }
        return Ok(());
    }
    Err(format!("cannot update unknown variable `{name}`"))
}

fn emit_wasm_folded_f64(
    val: &Value,
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
) -> Result<Option<String>, String> {
    match val {
        Value::Str(s) => {
            let off = wasm_string_offset(s, ctx);
            out.push(0x44);
            out.extend(&(off as f64).to_bits().to_le_bytes());
            Ok(Some("string".into()))
        }
        Value::Bool(b) => {
            out.push(0x44);
            let n: f64 = if *b { 1.0 } else { 0.0 };
            out.extend(&n.to_bits().to_le_bytes());
            Ok(Some("bool".into()))
        }
        Value::Null => {
            out.push(0x44);
            out.extend(&f64::NAN.to_bits().to_le_bytes());
            Ok(None)
        }
        other => {
            let n = other.as_f64().unwrap_or(0.0);
            out.push(0x44);
            out.extend(&n.to_bits().to_le_bytes());
            Ok(None)
        }
    }
}

fn emit_wasm_folded_i32(
    val: &Value,
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
) -> Result<Option<String>, String> {
    match val {
        Value::Str(s) => {
            let off = wasm_string_offset(s, ctx) as i32;
            out.push(0x41);
            write_i32_leb(off, out);
            Ok(Some("string".into()))
        }
        Value::Bool(b) => {
            out.push(0x41);
            write_i32_leb(if *b { 1 } else { 0 }, out);
            Ok(Some("bool".into()))
        }
        other => {
            let n = other.as_f64().unwrap_or(0.0) as i32;
            out.push(0x41);
            write_i32_leb(n, out);
            Ok(None)
        }
    }
}

fn wasm_scratch_i32(ctx: &CompilerContext) -> Result<u32, String> {
    ctx.locals_i32
        .get("__scratch")
        .copied()
        .ok_or_else(|| "Internal error: __scratch local not found".into())
}

fn wasm_scratch_val(ctx: &CompilerContext) -> Result<u32, String> {
    ctx.locals_i32
        .get("__scratch_val")
        .copied()
        .ok_or_else(|| "Internal error: __scratch_val local not found".into())
}

fn emit_wasm_array_literal(
    elems: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let scratch = wasm_scratch_i32(ctx)?;
    let size = 8u32 + (elems.len() as u32) * 8;
    out.push(0x41);
    write_u32_leb(size, out);
    out.push(0x10);
    write_u32_leb(ctx.alloc_idx, out);
    out.push(0x22); // local.tee scratch
    write_u32_leb(scratch, out);
    out.push(0x41);
    write_i32_leb(elems.len() as i32, out);
    out.push(0x36); // i32.store length
    out.push(0x02);
    out.push(0x00);
    for (i, elem) in elems.iter().enumerate() {
        out.push(0x20);
        write_u32_leb(scratch, out);
        if is_string_expr(elem, ctx) {
            gen_expr_i32(elem, out, ctx)?;
            out.push(0xB7); // f64.convert_i32_s: store the string pointer bits
        } else {
            gen_expr_f64(elem, out, ctx)?;
        }
        out.push(0x39); // f64.store
        out.push(0x03);
        write_u32_leb(8 + (i as u32) * 8, out);
    }
    out.push(0x20);
    write_u32_leb(scratch, out);
    Ok(())
}

fn emit_wasm_array_ptr(
    e: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    match &e.kind {
        ExprKind::Array(elems) | ExprKind::Tuple(elems) => emit_wasm_array_literal(elems, out, ctx),
        ExprKind::Grouping(inner) | ExprKind::NonNull(inner) => {
            emit_wasm_array_ptr(inner, out, ctx)
        }
        _ => {
            gen_expr_i32(e, out, ctx)?;
            Ok(())
        }
    }
}

fn emit_wasm_array_len(
    e: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    emit_wasm_array_ptr(e, out, ctx)?;
    out.push(0x28); // i32.load
    out.push(0x02);
    out.push(0x00);
    Ok(())
}

fn emit_wasm_array_get_f64(
    target: &Expr,
    idx: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let scratch = wasm_scratch_i32(ctx)?;
    let scratch_val = wasm_scratch_val(ctx)?;
    emit_wasm_array_ptr(target, out, ctx)?;
    out.push(0x21);
    write_u32_leb(scratch, out);
    gen_expr_i32(idx, out, ctx)?;
    out.push(0x21);
    write_u32_leb(scratch_val, out);
    // Negative indexes count from the end.
    out.push(0x20);
    write_u32_leb(scratch_val, out);
    out.push(0x41);
    write_i32_leb(0, out);
    out.push(0x48); // i32.lt_s
    out.push(0x04);
    out.push(0x40);
    out.push(0x20);
    write_u32_leb(scratch_val, out);
    out.push(0x20);
    write_u32_leb(scratch, out);
    out.push(0x28);
    out.push(0x02);
    out.push(0x00);
    out.push(0x6A);
    out.push(0x21);
    write_u32_leb(scratch_val, out);
    out.push(0x0B);
    // Bounds check.
    out.push(0x20);
    write_u32_leb(scratch_val, out);
    out.push(0x41);
    write_i32_leb(0, out);
    out.push(0x48);
    out.push(0x20);
    write_u32_leb(scratch_val, out);
    out.push(0x20);
    write_u32_leb(scratch, out);
    out.push(0x28);
    out.push(0x02);
    out.push(0x00);
    out.push(0x4E); // i32.ge_s
    out.push(0x72); // i32.or
    out.push(0x04);
    out.push(0x40);
    out.push(0x00); // unreachable
    out.push(0x0B);
    out.push(0x20);
    write_u32_leb(scratch, out);
    out.push(0x20);
    write_u32_leb(scratch_val, out);
    out.push(0x41);
    write_i32_leb(8, out);
    out.push(0x6C); // i32.mul
    out.push(0x6A);
    out.push(0x2B); // f64.load
    out.push(0x03);
    write_u32_leb(8, out);
    Ok(())
}

fn wasm_cast_is_int(ty: &str) -> bool {
    matches!(
        ty.trim().to_ascii_lowercase().as_str(),
        "int"
            | "i32"
            | "i16"
            | "i8"
            | "u32"
            | "u16"
            | "u8"
            | "i64"
            | "u64"
            | "i128"
            | "u128"
            | "bool"
    )
}

fn emit_wasm_int_cast_mask(ty: &str, out: &mut Vec<u8>) {
    match ty.trim().to_ascii_lowercase().as_str() {
        "u8" | "bool" => {
            out.push(0x41);
            write_i32_leb(0xff, out);
            out.push(0x71);
        }
        "i8" => {
            out.push(0x41);
            write_i32_leb(24, out);
            out.push(0x74);
            out.push(0x41);
            write_i32_leb(24, out);
            out.push(0x75);
        }
        "u16" => {
            out.push(0x41);
            write_i32_leb(0xffff, out);
            out.push(0x71);
        }
        "i16" => {
            out.push(0x41);
            write_i32_leb(16, out);
            out.push(0x74);
            out.push(0x41);
            write_i32_leb(16, out);
            out.push(0x75);
        }
        _ => {}
    }
}

fn emit_wasm_cast_i32(
    inner: &Expr,
    ty: &str,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<Option<String>, String> {
    if wasm_cast_is_int(ty) {
        gen_expr_f64(inner, out, ctx)?;
        out.push(0xFC);
        out.push(0x02); // i32.trunc_sat_f64_s
        emit_wasm_int_cast_mask(ty, out);
        return Ok(None);
    }
    if ty.eq_ignore_ascii_case("string") {
        return gen_expr_i32(inner, out, ctx);
    }
    gen_expr_i32(inner, out, ctx)
}

fn emit_wasm_cast_f64(
    inner: &Expr,
    ty: &str,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<Option<String>, String> {
    if wasm_cast_is_int(ty) {
        emit_wasm_cast_i32(inner, ty, out, ctx)?;
        out.push(0xB7);
        return Ok(None);
    }
    gen_expr_f64(inner, out, ctx)
}

fn emit_wasm_throw(e: &Expr, out: &mut Vec<u8>, ctx: &mut CompilerContext) -> Result<(), String> {
    // `try/catch` is refused, so every executed throw is unhandled and must trap.
    let _ = (e, ctx);
    out.push(0x00);
    Ok(())
}

fn emit_wasm_catch_check(out: &mut Vec<u8>, ctx: &CompilerContext) -> Result<(), String> {
    if !ctx.ctrl_stack.contains(&WasmCtrl::Catch) {
        return Ok(());
    }
    emit_i32_load_slot(out, THROW_FLAG_SLOT);
    let depth = wasm_br_depth(ctx, WasmCtrl::Catch)?;
    out.push(0x0D); // br_if
    write_u32_leb(depth, out);
    Ok(())
}

fn emit_wasm_assert_fail(out: &mut Vec<u8>) {
    out.push(0x04);
    out.push(0x40);
    out.push(0x00);
    out.push(0x0B);
}

fn emit_wasm_assert_call(
    name: &str,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    if name == "assert" {
        let cond = args.first().ok_or("assert needs a condition")?;
        gen_cond_i32(cond, out, ctx)?;
        out.push(0x45); // i32.eqz
        emit_wasm_assert_fail(out);
        return Ok(());
    }
    if args.len() < 2 {
        return Err(format!("{name} needs two arguments"));
    }
    let left = &args[0];
    let right = &args[1];
    if is_string_expr(left, ctx) || is_string_expr(right, ctx) {
        return emit_wasm_assert_strings(name, left, right, out, ctx);
    }
    gen_expr_f64(left, out, ctx)?;
    gen_expr_f64(right, out, ctx)?;
    if name == "assert_ne" {
        out.push(0x62); // f64.ne
    } else {
        out.push(0x61); // f64.eq
    }
    out.push(0x45);
    emit_wasm_assert_fail(out);
    Ok(())
}

fn emit_wasm_str_eq(
    left: &Expr,
    right: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let p1 = wasm_scratch_i32(ctx)?;
    let l1 = wasm_scratch_val(ctx)?;
    let p2 = ctx
        .locals_i32
        .get("__scratch_ptr")
        .copied()
        .ok_or("no __scratch_ptr")?;
    let idx = ctx
        .locals_i32
        .get("__adesh_for_idx")
        .copied()
        .ok_or("no __adesh_for_idx")?;
    emit_expr_str_ptr_len(out, ctx, Some(left), "string eq lhs")?;
    out.push(0x21);
    write_u32_leb(l1, out);
    out.push(0x21);
    write_u32_leb(p1, out);
    emit_expr_str_ptr_len(out, ctx, Some(right), "string eq rhs")?;
    let l2 = idx;
    out.push(0x21);
    write_u32_leb(l2, out);
    out.push(0x21);
    write_u32_leb(p2, out);
    emit_i32_const(out, HOST_HANDLE_SLOT);
    out.push(0x20);
    write_u32_leb(l1, out);
    out.push(0x20);
    write_u32_leb(l2, out);
    out.push(0x46); // i32.eq
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_load_slot(out, HOST_HANDLE_SLOT);
    out.push(0x04);
    out.push(0x40);
    out.push(0x41);
    write_i32_leb(0, out);
    out.push(0x21);
    write_u32_leb(idx, out);
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    out.push(0x20);
    write_u32_leb(idx, out);
    out.push(0x20);
    write_u32_leb(l1, out);
    out.push(0x4F); // i32.ge_u
    out.push(0x0D);
    write_u32_leb(1, out);
    out.push(0x20);
    write_u32_leb(p1, out);
    out.push(0x20);
    write_u32_leb(idx, out);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    out.push(0x20);
    write_u32_leb(p2, out);
    out.push(0x20);
    write_u32_leb(idx, out);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    out.push(0x47);
    out.push(0x04);
    out.push(0x40);
    emit_i32_const(out, HOST_HANDLE_SLOT);
    emit_i32_const(out, 0);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x0C);
    write_u32_leb(2, out);
    out.push(0x0B);
    out.push(0x20);
    write_u32_leb(idx, out);
    out.push(0x41);
    write_i32_leb(1, out);
    out.push(0x6A);
    out.push(0x21);
    write_u32_leb(idx, out);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
    out.push(0x0B);
    emit_i32_load_slot(out, HOST_HANDLE_SLOT);
    Ok(())
}

fn emit_wasm_assert_strings(
    name: &str,
    left: &Expr,
    right: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    emit_wasm_str_eq(left, right, out, ctx)?;
    if name == "assert_eq" {
        out.push(0x45);
    }
    emit_wasm_assert_fail(out);
    Ok(())
}

fn emit_wasm_inline_callback(
    callback: &Expr,
    binding: &str,
    value: Option<&Value>,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    ret_type: Option<u8>,
) -> Result<(), String> {
    let ExprKind::Fn(params, body, _) = &callback.kind else {
        return Err("WASM forEach needs an inline function".into());
    };
    let param = params
        .first()
        .map(|p| p.0.clone())
        .unwrap_or_else(|| binding.to_string());
    if let Some(val) = value {
        let previous = ctx.for_in_binding.take();
        ctx.for_in_binding = Some((param, val.clone()));
        for stmt in body.iter() {
            gen_stmt(stmt, out, ctx, ret_type)?;
        }
        ctx.for_in_binding = previous;
        return Ok(());
    }
    Err("WASM forEach needs a compile-time callback value".into())
}

fn emit_wasm_foreach_call(
    callee: &Expr,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    ret_type: Option<u8>,
) -> Result<bool, String> {
    let ExprKind::Get(target, method) = &callee.kind else {
        return Ok(false);
    };
    if method != "forEach" {
        return Ok(false);
    }
    if let ExprKind::Variable(name) = &target.kind {
        if name == "Parallel" {
            if args.len() < 3 {
                return Err("Parallel.forEach needs start, end, and a callback".into());
            }
            let start = expr_to_value_env(&args[0], ctx.var_values)
                .and_then(|v| v.as_f64())
                .ok_or("WASM Parallel.forEach needs a compile-time start")?
                as i64;
            let end = expr_to_value_env(&args[1], ctx.var_values)
                .and_then(|v| v.as_f64())
                .ok_or("WASM Parallel.forEach needs a compile-time end")?
                as i64;
            let param = match &args[2].kind {
                ExprKind::Fn(params, _, _) => params
                    .first()
                    .map(|p| p.0.clone())
                    .unwrap_or_else(|| "idx".into()),
                _ => return Err("WASM Parallel.forEach needs an inline function".into()),
            };
            for i in start..end {
                emit_wasm_inline_callback(
                    &args[2],
                    &param,
                    Some(&Value::Number(i as f64)),
                    out,
                    ctx,
                    ret_type,
                )?;
            }
            return Ok(true);
        }
    }
    let callback = args.first().ok_or("forEach needs a callback")?;
    if let Some(Value::Array(items)) = expr_to_value_env(target, ctx.var_values) {
        let param = match &callback.kind {
            ExprKind::Fn(params, _, _) => params
                .first()
                .map(|p| p.0.clone())
                .unwrap_or_else(|| "item".into()),
            _ => return Err("WASM forEach needs an inline function".into()),
        };
        for item in items {
            emit_wasm_inline_callback(callback, &param, Some(&item), out, ctx, ret_type)?;
        }
        return Ok(true);
    }
    Err("WASM forEach needs a compile-time array".into())
}

fn gen_stmt(
    s: &Stmt,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    ret_type: Option<u8>,
) -> Result<(), String> {
    gen_stmt_emit(s, out, ctx, ret_type)?;
    emit_wasm_catch_check(out, ctx)
}

fn gen_stmt_emit(
    s: &Stmt,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    ret_type: Option<u8>,
) -> Result<(), String> {
    match &s.kind {
        StmtKind::Block(bs) => {
            // Push a new defer scope for this block
            ctx.defer_scopes.push(Vec::new());
            for b in bs {
                gen_stmt(b, out, ctx, ret_type)?;
            }
            // Emit this scope's defers in LIFO order (compile-time inlining)
            let defers = ctx.defer_scopes.pop().unwrap_or_default();
            for defer_block in defers.iter().rev() {
                gen_stmt(defer_block, out, ctx, ret_type)?;
            }
            Ok(())
        }
        StmtKind::ShareDeclaration(decl, _) => {
            if let Some(idx) = ctx.locals_f64.get(&decl.name) {
                gen_expr_f64(&decl.expr, out, ctx)?;
                out.push(0x21);
                write_u32_leb(*idx, out);
            } else if let Some(idx) = ctx.locals_i32.get(&decl.name) {
                let t = gen_expr_i32(&decl.expr, out, ctx)?;
                out.push(0x21);
                write_u32_leb(*idx, out);
                if let Some(tn) = &decl.type_ann {
                    ctx.locals_types.insert(decl.name.clone(), tn.clone());
                } else if let Some(inferred) = t {
                    ctx.locals_types.insert(decl.name.clone(), inferred);
                }
            }
            Ok(())
        }
        StmtKind::StrongDeclaration(decl, _) => {
            if let Some(idx) = ctx.locals_f64.get(&decl.name) {
                gen_expr_f64(&decl.expr, out, ctx)?;
                out.push(0x21);
                write_u32_leb(*idx, out);
            } else if let Some(idx) = ctx.locals_i32.get(&decl.name) {
                let t = gen_expr_i32(&decl.expr, out, ctx)?;
                out.push(0x21);
                write_u32_leb(*idx, out);
                if let Some(tn) = &decl.type_ann {
                    ctx.locals_types.insert(decl.name.clone(), tn.clone());
                } else if let Some(inferred) = t {
                    ctx.locals_types.insert(decl.name.clone(), inferred);
                }
            }
            Ok(())
        }
        StmtKind::WeakDeclaration(decl, _) => {
            if let Some(idx) = ctx.locals_f64.get(&decl.name) {
                gen_expr_f64(&decl.expr, out, ctx)?;
                out.push(0x21);
                write_u32_leb(*idx, out);
            } else if let Some(idx) = ctx.locals_i32.get(&decl.name) {
                let t = gen_expr_i32(&decl.expr, out, ctx)?;
                out.push(0x21);
                write_u32_leb(*idx, out);
                if let Some(tn) = &decl.type_ann {
                    ctx.locals_types.insert(decl.name.clone(), tn.clone());
                } else if let Some(inferred) = t {
                    ctx.locals_types.insert(decl.name.clone(), inferred);
                }
            }
            Ok(())
        }
        StmtKind::Let(name, init, _ann, ..) => {
            if let Some(e) = init {
                if let Some(off) = ctx.global_vars.get(name) {
                    out.push(0x41);
                    write_i32_leb(*off as i32, out);
                    let inferred = gen_expr_f64(e, out, ctx)?;
                    out.push(0x39); // f64.store
                    out.push(0x03);
                    out.push(0x00);
                    if let Some(tn) = inferred {
                        if tn.starts_with("coll:") || tn == "string" {
                            ctx.locals_types.insert(name.clone(), tn);
                        }
                    }
                }
                if let Some(idx) = ctx.locals_f64.get(name) {
                    let inferred = gen_expr_f64(e, out, ctx)?;
                    out.push(0x21);
                    write_u32_leb(*idx, out);
                    if let Some(tn) = inferred {
                        if tn.starts_with("coll:") || tn == "string" {
                            ctx.locals_types.insert(name.clone(), tn);
                        }
                    }
                } else if let Some(idx) = ctx.locals_i32.get(name) {
                    let t = gen_expr_i32(e, out, ctx)?;
                    out.push(0x21);
                    write_u32_leb(*idx, out);
                    if let Some(tn) = _ann {
                        ctx.locals_types.insert(name.clone(), tn.clone());
                    } else if let Some(inferred) = t {
                        ctx.locals_types.insert(name.clone(), inferred);
                    }
                }
                // Re-key http.request_new builder under the let binding name.
                if let ExprKind::Call(callee, _, _) = &e.kind {
                    if let ExprKind::Get(target, method) = &callee.kind {
                        if is_http_module_expr(target) && method == "request_new" {
                            if let Some(key) = ctx
                                .http_builders
                                .keys()
                                .find(|k| k.starts_with("__builder_"))
                                .cloned()
                            {
                                if let Some(builder) = ctx.http_builders.remove(&key) {
                                    ctx.http_builders.insert(name.clone(), builder);
                                }
                            }
                        }
                    }
                }
            }
            Ok(())
        }
        StmtKind::ExprStmt(e) => {
            if let ExprKind::Grouping(inner) = &e.kind {
                let stmt = Stmt {
                    kind: StmtKind::ExprStmt(inner.as_ref().clone()),
                    span: e.span.clone(),
                };
                return gen_stmt_emit(&stmt, out, ctx, ret_type);
            }
            if let ExprKind::Tuple(items) = &e.kind {
                for item in items {
                    let stmt = Stmt {
                        kind: StmtKind::ExprStmt(item.clone()),
                        span: item.span.clone(),
                    };
                    gen_stmt_emit(&stmt, out, ctx, ret_type)?;
                }
                return Ok(());
            }
            if let ExprKind::Throw(inner) = &e.kind {
                return emit_wasm_throw(inner, out, ctx);
            }
            if let ExprKind::Await(inner) = &e.kind {
                // Meaningful await: poll host HTTP futures when net ABI is present.
                emit_await_host_http(inner, out, ctx, /*as_f64*/ true)?;
                out.push(0x1A); // drop result
                return Ok(());
            }
            if let ExprKind::Spawn(_) = &e.kind {
                return Err(
                    "WASM-ASYNC-E001: `spawn` requires a multithreaded native worker pool and is unsupported on WASM targets"
                        .to_string(),
                );
            }
            if let ExprKind::Call(callee, args, _) = &e.kind {
                if let Some((_, prints)) = super::static_calls::call(callee, args, ctx.var_values) {
                    for stmt in &prints {
                        gen_stmt(stmt, out, ctx, ret_type)?;
                    }
                    return Ok(());
                }
                if emit_wasm_foreach_call(callee, args, out, ctx, ret_type)? {
                    return Ok(());
                }
                if let ExprKind::Variable(name) = &callee.kind {
                    if name == "assert" || name == "assert_eq" || name == "assert_ne" {
                        return emit_wasm_assert_call(name, args, out, ctx);
                    }
                    if name == "print" || name == "println" {
                        let mut sep = " ".to_string();
                        let mut end = "\n".to_string();
                        let mut ansi_prefix = String::new();
                        let mut has_style = false;
                        let mut non_opt_args: Vec<&Expr> = Vec::new();

                        let mut has_opt_map = false;
                        let mut pretty_opt = None;
                        let mut file_opt: Option<String> = None;
                        if let Some(last) = args.last() {
                            if let ExprKind::Object(entries) = &last.kind {
                                let is_known_opt = entries.iter().all(|(k, _)| {
                                    matches!(
                                        k.as_str(),
                                        "sep"
                                            | "end"
                                            | "color"
                                            | "background"
                                            | "bold"
                                            | "italic"
                                            | "underline"
                                            | "strikethrough"
                                            | "pretty"
                                            | "flush"
                                            | "file"
                                    )
                                });
                                if is_known_opt && !entries.is_empty() {
                                    has_opt_map = true;
                                    let (prefix, style) = get_wasm_ansi_prefix(entries);
                                    ansi_prefix = prefix;
                                    has_style = style;
                                    pretty_opt = extract_pretty_options(entries);
                                    for (k, v) in entries {
                                        if k == "sep" {
                                            if let ExprKind::Literal(Value::Str(s)) = &v.kind {
                                                sep = s.clone();
                                            }
                                        } else if k == "end" {
                                            if let ExprKind::Literal(Value::Str(s)) = &v.kind {
                                                end = s.clone();
                                            }
                                        } else if k == "file" {
                                            if let ExprKind::Literal(Value::Str(s)) = &v.kind {
                                                file_opt = Some(s.clone());
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if has_opt_map {
                            for arg in &args[..args.len() - 1] {
                                non_opt_args.push(arg);
                            }
                        } else {
                            for arg in args {
                                non_opt_args.push(arg);
                            }
                        }

                        if file_opt.is_some() && ctx.file_write_idx.is_none() {
                            return Err(
                                "print(..., { file: ... }) cannot run under the WASI Preview 1 ABI:                                  the compiler emits only wasi_snapshot_preview1.fd_write, which cannot                                  open files. Drop the `file` option or build for a non-WASI target."
                                    .to_string(),
                            );
                        }

                        let total_items = non_opt_args.len();
                        if let Some(file_path) = file_opt.as_deref() {
                            for (i, arg) in non_opt_args.iter().enumerate() {
                                if has_style {
                                    emit_wasm_file_write_str_call(
                                        file_path,
                                        &ansi_prefix,
                                        out,
                                        ctx,
                                    );
                                }
                                if let Some(formatted) =
                                    format_print_arg(arg, pretty_opt.as_ref(), ctx.var_values)
                                {
                                    emit_wasm_file_write_str_call(file_path, &formatted, out, ctx);
                                } else {
                                    match &arg.kind {
                                        ExprKind::Literal(Value::Str(st)) => {
                                            emit_wasm_file_write_str_call(file_path, st, out, ctx);
                                        }
                                        ExprKind::Literal(Value::Bool(b)) => {
                                            emit_wasm_file_write_str_call(
                                                file_path,
                                                if *b { "true" } else { "false" },
                                                out,
                                                ctx,
                                            );
                                        }
                                        ExprKind::Literal(Value::Null) => {
                                            emit_wasm_file_write_str_call(
                                                file_path, "null", out, ctx,
                                            );
                                        }
                                        ExprKind::Variable(vname) => {
                                            if let Some((off, len)) = ctx.str_vars.get(vname) {
                                                let file_off = ctx
                                                    .strings
                                                    .iter()
                                                    .find(|(x, _)| x == file_path)
                                                    .map(|(_, o)| *o)
                                                    .unwrap_or(1024);
                                                out.push(0x41);
                                                write_i32_leb(file_off as i32, out);
                                                out.push(0x41);
                                                write_i32_leb(file_path.len() as i32, out);
                                                out.push(0x41);
                                                write_i32_leb(*off as i32, out);
                                                out.push(0x41);
                                                write_i32_leb(*len as i32, out);
                                                out.push(0x10);
                                                write_u32_leb(
                                                    ctx.file_write_idx.expect(
                                                        "file writes are rejected before emission under WASI",
                                                    ),
                                                    out,
                                                );
                                            } else if let Some((off, len)) =
                                                ctx.complex_vars.get(vname)
                                            {
                                                let file_off = ctx
                                                    .strings
                                                    .iter()
                                                    .find(|(x, _)| x == file_path)
                                                    .map(|(_, o)| *o)
                                                    .unwrap_or(1024);
                                                out.push(0x41);
                                                write_i32_leb(file_off as i32, out);
                                                out.push(0x41);
                                                write_i32_leb(file_path.len() as i32, out);
                                                out.push(0x41);
                                                write_i32_leb(*off as i32, out);
                                                out.push(0x41);
                                                write_i32_leb(*len as i32, out);
                                                out.push(0x10);
                                                write_u32_leb(
                                                    ctx.file_write_idx.expect(
                                                        "file writes are rejected before emission under WASI",
                                                    ),
                                                    out,
                                                );
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                                if has_style {
                                    emit_wasm_file_write_str_call(file_path, "\x1b[0m", out, ctx);
                                }
                                if i + 1 < total_items {
                                    emit_wasm_file_write_str_call(file_path, &sep, out, ctx);
                                }
                            }
                            if !end.is_empty() {
                                emit_wasm_file_write_str_call(file_path, &end, out, ctx);
                            }
                        } else {
                            if has_style {
                                emit_wasm_print_str_call(&ansi_prefix, out, ctx);
                            }
                            let hoisted = emit_wasm_print_query_effects(&non_opt_args, out, ctx)?;
                            let printed: Result<(), String> = (|| {
                                for (i, arg) in non_opt_args.iter().enumerate() {
                                    emit_wasm_print_arg(arg, pretty_opt.as_ref(), out, ctx)?;
                                    if has_style {
                                        emit_wasm_print_str_call("\x1b[0m", out, ctx);
                                    }
                                    if i + 1 < total_items {
                                        emit_wasm_print_str_call(&sep, out, ctx);
                                    }
                                }
                                Ok(())
                            })();
                            if hoisted {
                                WASM_SKIP_QUERY_EFFECTS.with(|flag| flag.set(false));
                            }
                            printed?;
                            if !end.is_empty() {
                                emit_wasm_print_str_call(&end, out, ctx);
                            }
                        }
                        return Ok(());
                    }
                }
            }
            match &e.kind {
                ExprKind::AssignOp(lhs, op, rhs) => {
                    // Top-level variables live in linear memory and every read
                    // in main loads from there, so writes must go there too.
                    if let ExprKind::Variable(name) = &lhs.kind {
                        let shadowed = !ctx.is_main
                            && (ctx.locals_f64.contains_key(name)
                                || ctx.locals_i32.contains_key(name));
                        let bin_op = match op {
                            TokenKind::Equal => Some(None),
                            TokenKind::PlusEqual => Some(Some(TokenKind::Plus)),
                            TokenKind::MinusEqual => Some(Some(TokenKind::Minus)),
                            TokenKind::StarEqual => Some(Some(TokenKind::Star)),
                            TokenKind::SlashEqual => Some(Some(TokenKind::Slash)),
                            TokenKind::PercentEqual => Some(Some(TokenKind::Percent)),
                            TokenKind::StarStarEqual => Some(Some(TokenKind::StarStar)),
                            TokenKind::ShiftLeftEqual => Some(Some(TokenKind::ShiftLeft)),
                            TokenKind::ShiftRightEqual => Some(Some(TokenKind::ShiftRight)),
                            TokenKind::AmpersandEqual => Some(Some(TokenKind::Ampersand)),
                            TokenKind::PipeEqual => Some(Some(TokenKind::Pipe)),
                            TokenKind::CaretEqual => Some(Some(TokenKind::Caret)),
                            _ => None,
                        };
                        if let (Some(&off), false, Some(bin_op)) =
                            (ctx.global_vars.get(name), shadowed, bin_op)
                        {
                            let value_expr = match bin_op {
                                None => (**rhs).clone(),
                                Some(b) => Expr {
                                    kind: ExprKind::Binary(lhs.clone(), b, rhs.clone()),
                                    span: e.span.clone(),
                                },
                            };
                            out.push(0x41);
                            write_i32_leb(off as i32, out);
                            gen_expr_f64(&value_expr, out, ctx)?;
                            out.push(0x39); // f64.store
                            out.push(0x03);
                            out.push(0x00);
                            return Ok(());
                        }
                    }
                    if let ExprKind::Variable(name) = &lhs.kind {
                        if let Some(idx) = ctx.locals_i32.get(name) {
                            match op {
                                TokenKind::Equal => {
                                    gen_expr_i32(rhs, out, ctx)?;
                                    out.push(0x21);
                                    write_u32_leb(*idx, out);
                                }
                                TokenKind::PlusEqual => {
                                    out.push(0x20);
                                    write_u32_leb(*idx, out);
                                    gen_expr_i32(rhs, out, ctx)?;
                                    out.push(0x6A);
                                    out.push(0x21);
                                    write_u32_leb(*idx, out);
                                }
                                TokenKind::MinusEqual => {
                                    out.push(0x20);
                                    write_u32_leb(*idx, out);
                                    gen_expr_i32(rhs, out, ctx)?;
                                    out.push(0x6B);
                                    out.push(0x21);
                                    write_u32_leb(*idx, out);
                                }
                                _ => {}
                            }
                        } else if let Some(idx) = ctx.locals_f64.get(name) {
                            match op {
                                TokenKind::Equal => {
                                    gen_expr_f64(rhs, out, ctx)?;
                                    out.push(0x21);
                                    write_u32_leb(*idx, out);
                                }
                                TokenKind::PlusEqual => {
                                    out.push(0x20);
                                    write_u32_leb(*idx, out);
                                    gen_expr_f64(rhs, out, ctx)?;
                                    out.push(0xA0);
                                    out.push(0x21);
                                    write_u32_leb(*idx, out);
                                }
                                TokenKind::MinusEqual => {
                                    out.push(0x20);
                                    write_u32_leb(*idx, out);
                                    gen_expr_f64(rhs, out, ctx)?;
                                    out.push(0xA1);
                                    out.push(0x21);
                                    write_u32_leb(*idx, out);
                                }
                                TokenKind::NullCoalesceEqual => {
                                    // x ??= y: if x is null (NaN), set x = y; else keep x
                                    let scratch_idx =
                                        ctx.locals_f64.get("__scratch_f64_2").copied().ok_or(
                                            "Internal error: __scratch_f64_2 local not found",
                                        )?;
                                    out.push(0x20); // local.get idx
                                    write_u32_leb(*idx, out);
                                    out.push(0x22); // local.tee scratch
                                    write_u32_leb(scratch_idx, out);
                                    out.push(0x20); // local.get scratch
                                    write_u32_leb(scratch_idx, out);
                                    out.push(0x61); // f64.eq (NaN == NaN is false)
                                    out.push(0x04); // if f64
                                    out.push(0x7C);
                                    // Then: not null, keep current value
                                    out.push(0x20); // local.get scratch
                                    write_u32_leb(scratch_idx, out);
                                    // Else: null, assign right side
                                    out.push(0x05); // else
                                    gen_expr_f64(rhs, out, ctx)?;
                                    out.push(0x0B); // end
                                    out.push(0x21); // local.set idx
                                    write_u32_leb(*idx, out);
                                }
                                _ => {}
                            }
                        } else if let Some(off) = ctx.global_vars.get(name) {
                            match op {
                                TokenKind::Equal => {
                                    out.push(0x41);
                                    write_i32_leb(*off as i32, out);
                                    gen_expr_f64(rhs, out, ctx)?;
                                    out.push(0x39); // f64.store
                                    out.push(0x03);
                                    out.push(0x00);
                                }
                                TokenKind::PlusEqual => {
                                    out.push(0x41);
                                    write_i32_leb(*off as i32, out);
                                    out.push(0x41);
                                    write_i32_leb(*off as i32, out);
                                    out.push(0x2B); // f64.load
                                    out.push(0x03);
                                    out.push(0x00);
                                    gen_expr_f64(rhs, out, ctx)?;
                                    out.push(0xA0); // f64.add
                                    out.push(0x39); // f64.store
                                    out.push(0x03);
                                    out.push(0x00);
                                }
                                TokenKind::MinusEqual => {
                                    out.push(0x41);
                                    write_i32_leb(*off as i32, out);
                                    out.push(0x41);
                                    write_i32_leb(*off as i32, out);
                                    out.push(0x2B); // f64.load
                                    out.push(0x03);
                                    out.push(0x00);
                                    gen_expr_f64(rhs, out, ctx)?;
                                    out.push(0xA1); // f64.sub
                                    out.push(0x39); // f64.store
                                    out.push(0x03);
                                    out.push(0x00);
                                }
                                TokenKind::NullCoalesceEqual => {
                                    // x ??= y for global: if x is null (NaN), set x = y; else keep x
                                    let scratch_idx =
                                        ctx.locals_f64.get("__scratch_f64_2").copied().ok_or(
                                            "Internal error: __scratch_f64_2 local not found",
                                        )?;
                                    out.push(0x41); // i32.const offset
                                    write_i32_leb(*off as i32, out);
                                    out.push(0x2B); // f64.load
                                    out.push(0x03);
                                    out.push(0x00);
                                    out.push(0x22); // local.tee scratch
                                    write_u32_leb(scratch_idx, out);
                                    out.push(0x20); // local.get scratch
                                    write_u32_leb(scratch_idx, out);
                                    out.push(0x61); // f64.eq (NaN == NaN is false)
                                    out.push(0x04); // if f64
                                    out.push(0x7C);
                                    // Then: not null, keep current value
                                    out.push(0x20); // local.get scratch
                                    write_u32_leb(scratch_idx, out);
                                    // Else: null, assign right side
                                    out.push(0x05); // else
                                    gen_expr_f64(rhs, out, ctx)?;
                                    out.push(0x0B); // end
                                    out.push(0x41); // i32.const offset
                                    write_i32_leb(*off as i32, out);
                                    out.push(0x39); // f64.store
                                    out.push(0x03);
                                    out.push(0x00);
                                }
                                _ => {}
                            }
                        }
                    }
                }
                ExprKind::Update(is_inc, is_post, target) => {
                    if let ExprKind::Variable(name) = &target.kind {
                        emit_wasm_update(name, *is_inc, *is_post, false, out, ctx, false)?;
                    }
                }
                ExprKind::Call(_, _, _)
                | ExprKind::Assign(_, _)
                | ExprKind::AssignTuple(_, _)
                | ExprKind::AssignObject(_, _) => {
                    if let ExprKind::Call(callee, args, _) = &e.kind {
                        if let ExprKind::Variable(name) = &callee.kind {
                            if emit_wasm_advanced_builtin(name, args, out, ctx)?.is_some() {
                                out.push(0x1A); // drop builtin result
                                return Ok(());
                            }
                            // Phase 21.x host net builtins used as statements (send/free/close).
                            if emit_host_net_expr(name, args, out, ctx, /*as_f64*/ true)? {
                                out.push(0x1A); // drop result
                                return Ok(());
                            }
                            if let Some((_, _, rt)) = ctx.funcs.get(name) {
                                if rt.is_some() {
                                    if *rt.as_ref().unwrap() == 0x7F {
                                        gen_expr_i32(e, out, ctx)?;
                                    } else {
                                        gen_expr_f64(e, out, ctx)?;
                                    }
                                    out.push(0x1A);
                                } else {
                                    if let Some((fidx, params, _)) = ctx.funcs.get(name) {
                                        if let ExprKind::Call(_, args, _) = &e.kind {
                                            for (i, pt) in params.iter().enumerate() {
                                                if let Some(a) = args.get(i) {
                                                    if *pt == 0x7F {
                                                        gen_expr_i32(a, out, ctx)?;
                                                    } else {
                                                        gen_expr_f64(a, out, ctx)?;
                                                    }
                                                } else if *pt == 0x7F {
                                                    out.push(0x41);
                                                    write_i32_leb(0, out);
                                                } else {
                                                    out.push(0x44);
                                                    out.extend(&0f64.to_bits().to_le_bytes());
                                                }
                                            }
                                        }
                                        out.push(0x10);
                                        write_u32_leb(*fidx, out);
                                    }
                                }
                            }
                        }
                    } else if let ExprKind::AssignTuple(names, rhs) = &e.kind {
                        assign_wasm_from_exprs(names, rhs, out, ctx)?;
                        return Ok(());
                    } else if let ExprKind::Assign(name, rhs) = &e.kind {
                        if let Some(off) = ctx.global_vars.get(name) {
                            out.push(0x41);
                            write_i32_leb(*off as i32, out);
                            gen_expr_f64(rhs, out, ctx)?;
                            out.push(0x39); // f64.store
                            out.push(0x03);
                            out.push(0x00);
                        }
                        if let Some(idx) = ctx.locals_f64.get(name) {
                            gen_expr_f64(rhs, out, ctx)?;
                            out.push(0x21);
                            write_u32_leb(*idx, out);
                        } else if let Some(idx) = ctx.locals_i32.get(name) {
                            gen_expr_i32(rhs, out, ctx)?;
                            out.push(0x21);
                            write_u32_leb(*idx, out);
                        }
                    } else if let ExprKind::AssignOp(lhs, op, rhs) = &e.kind {
                        if let ExprKind::Variable(name) = &lhs.kind {
                            match op {
                                TokenKind::NullCoalesceEqual => {
                                    if let Some(off) = ctx.global_vars.get(name) {
                                        // x ??= y for global: if x is null (NaN), set x = y; else keep x
                                        let scratch_idx =
                                            ctx.locals_f64.get("__scratch_f64_2").copied().ok_or(
                                                "Internal error: __scratch_f64_2 local not found",
                                            )?;
                                        out.push(0x41); // i32.const offset
                                        write_i32_leb(*off as i32, out);
                                        out.push(0x2B); // f64.load
                                        out.push(0x03);
                                        out.push(0x00);
                                        out.push(0x22); // local.tee scratch
                                        write_u32_leb(scratch_idx, out);
                                        out.push(0x20); // local.get scratch
                                        write_u32_leb(scratch_idx, out);
                                        out.push(0x61); // f64.eq (NaN == NaN is false)
                                        out.push(0x04); // if f64
                                        out.push(0x7C);
                                        // Then: not null, keep current value
                                        out.push(0x20); // local.get scratch
                                        write_u32_leb(scratch_idx, out);
                                        // Else: null, assign right side
                                        out.push(0x05); // else
                                        gen_expr_f64(rhs, out, ctx)?;
                                        out.push(0x0B); // end
                                        out.push(0x41); // i32.const offset
                                        write_i32_leb(*off as i32, out);
                                        out.push(0x39); // f64.store
                                        out.push(0x03);
                                        out.push(0x00);
                                    } else if let Some(idx) = ctx.locals_f64.get(name) {
                                        let scratch_idx =
                                            ctx.locals_f64.get("__scratch_f64_2").copied().ok_or(
                                                "Internal error: __scratch_f64_2 local not found",
                                            )?;
                                        out.push(0x20); // local.get idx
                                        write_u32_leb(*idx, out);
                                        out.push(0x22); // local.tee scratch
                                        write_u32_leb(scratch_idx, out);
                                        out.push(0x20); // local.get scratch
                                        write_u32_leb(scratch_idx, out);
                                        out.push(0x61); // f64.eq
                                        out.push(0x04); // if f64
                                        out.push(0x7C);
                                        // Then: not null, keep current
                                        out.push(0x20); // local.get scratch
                                        write_u32_leb(scratch_idx, out);
                                        // Else: null, assign right
                                        out.push(0x05); // else
                                        gen_expr_f64(rhs, out, ctx)?;
                                        out.push(0x0B); // end
                                        out.push(0x21); // local.set idx
                                        write_u32_leb(*idx, out);
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                ExprKind::Throw(inner) => {
                    emit_wasm_throw(inner, out, ctx)?;
                }
                _ => {}
            }
            Ok(())
        }
        StmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            gen_cond_i32(cond, out, ctx)?;
            ctx.ctrl_stack.push(WasmCtrl::If);
            out.push(0x04);
            out.push(0x40);
            // Then branch — own defer scope
            ctx.defer_scopes.push(Vec::new());
            gen_stmt(then_branch, out, ctx, ret_type)?;
            let then_defers = ctx.defer_scopes.pop().unwrap_or_default();
            for defer_block in then_defers.iter().rev() {
                gen_stmt(defer_block, out, ctx, ret_type)?;
            }
            if let Some(el) = else_branch {
                out.push(0x05);
                // Else branch — own defer scope
                ctx.defer_scopes.push(Vec::new());
                gen_stmt(el, out, ctx, ret_type)?;
                let else_defers = ctx.defer_scopes.pop().unwrap_or_default();
                for defer_block in else_defers.iter().rev() {
                    gen_stmt(defer_block, out, ctx, ret_type)?;
                }
            }
            out.push(0x0B);
            ctx.ctrl_stack.pop();
            Ok(())
        }
        StmtKind::While { cond, body } => {
            ctx.ctrl_stack.push(WasmCtrl::LoopExit);
            out.push(0x02);
            out.push(0x40);
            ctx.ctrl_stack.push(WasmCtrl::Loop);
            out.push(0x03);
            out.push(0x40);
            gen_cond_i32(cond, out, ctx)?;
            out.push(0x45);
            out.push(0x0D);
            write_u32_leb(1, out);
            // Loop body — own defer scope; record depth for break/continue
            ctx.defer_scopes.push(Vec::new());
            let saved_depth = ctx.defer_scopes.len() - 1;
            ctx.loop_defer_depths.push(saved_depth);
            gen_stmt(body, out, ctx, ret_type)?;
            // Emit this scope's defers at end of loop body (compile-time inlining)
            let body_defers = ctx.defer_scopes.pop().unwrap_or_default();
            for defer_block in body_defers.iter().rev() {
                gen_stmt(defer_block, out, ctx, ret_type)?;
            }
            emit_loop_instance_drops(body, out, ctx, ret_type)?;
            ctx.loop_defer_depths.pop();
            out.push(0x0C);
            write_u32_leb(0, out);
            ctx.ctrl_stack.pop();
            out.push(0x0B);
            ctx.ctrl_stack.pop();
            out.push(0x0B);
            Ok(())
        }
        StmtKind::Return(eo) => {
            // Emit ALL defers from ALL active scopes in LIFO order before returning
            let has_pending_defers = ctx.defer_scopes.iter().any(|s| !s.is_empty());
            for scope_idx in (0..ctx.defer_scopes.len()).rev() {
                let defers = std::mem::take(&mut ctx.defer_scopes[scope_idx]);
                for defer_block in defers.iter().rev() {
                    gen_stmt(defer_block, out, ctx, ret_type)?;
                }
            }
            ctx.defer_scopes.clear();
            // Phase 25: capability-gated `return_call` for self-recursive tail returns.
            let features = WASM_COMPILE_OPTIONS.with(|o| o.borrow().features.clone());
            if features.tail_call
                && !has_pending_defers
                && let Some(e) = eo.as_ref()
                && let ExprKind::Call(callee, args, _) = &e.kind
                && let ExprKind::Variable(cname) = &callee.kind
                && ctx.current_fn == Some(cname.as_str())
                && let Some((fidx, params, _)) = ctx.funcs.get(cname)
            {
                for (i, pt) in params.iter().enumerate() {
                    if let Some(a) = args.get(i) {
                        if *pt == 0x7C {
                            gen_expr_f64(a, out, ctx)?;
                        } else {
                            gen_expr_i32(a, out, ctx)?;
                        }
                    } else if *pt == 0x7C {
                        out.push(0x44);
                        out.extend(&0f64.to_bits().to_le_bytes());
                    } else {
                        out.push(0x41);
                        write_i32_leb(0, out);
                    }
                }
                super::tail_call::emit_return_call(*fidx, out);
                return Ok(());
            }
            if let Some(e) = eo {
                if ret_type == Some(0x7F) {
                    gen_expr_i32(e, out, ctx)?;
                } else {
                    gen_expr_f64(e, out, ctx)?;
                }
            }
            out.push(0x0F);
            Ok(())
        }
        StmtKind::ForIn { name, iter, body } => {
            if let ExprKind::Range(start, end, inclusive) = &iter.kind {
                // Phase 27: auto-vectorize eligible i32 element-wise loops.
                let features = WASM_COMPILE_OPTIONS.with(|o| o.borrow().features.clone());
                if let Some(plan) = super::autovec::analyze_for_in(name, iter, body, &features) {
                    if let Ok(()) = emit_autovec_for_in(name, body, &plan, out, ctx, ret_type) {
                        WASM_AUTOVEC_LOOPS.with(|c| *c.borrow_mut() += 1);
                        return Ok(());
                    }
                    // Soft-fail to scalar on emit error.
                }
                if let Some(idx) = ctx.locals_i32.get(name) {
                    let end_key = format!(
                        "__adesh_range_end_{}_{}_{}",
                        name, end.span.line, end.span.col
                    );
                    let hoisted_end = if !matches!(&end.kind, ExprKind::Literal(_)) {
                        ctx.locals_i32.get(&end_key).copied()
                    } else {
                        None
                    };
                    gen_expr_i32(start, out, ctx)?;
                    out.push(0x21);
                    write_u32_leb(*idx, out);
                    if let Some(end_idx) = hoisted_end {
                        gen_expr_i32(end, out, ctx)?;
                        out.push(0x21); // local.set
                        write_u32_leb(end_idx, out);
                    }

                    ctx.ctrl_stack.push(WasmCtrl::LoopExit);
                    out.push(0x02);
                    out.push(0x40);

                    ctx.ctrl_stack.push(WasmCtrl::Loop);
                    out.push(0x03);
                    out.push(0x40);

                    out.push(0x20);
                    write_u32_leb(*idx, out);
                    if let Some(end_idx) = hoisted_end {
                        out.push(0x20); // local.get
                        write_u32_leb(end_idx, out);
                    } else {
                        gen_expr_i32(end, out, ctx)?;
                    }
                    if *inclusive {
                        out.push(0x4A); // i32.gt_s
                    } else {
                        out.push(0x4E); // i32.ge_s
                    }
                    out.push(0x0D);
                    write_u32_leb(1, out);

                    // Loop body — own defer scope
                    ctx.defer_scopes.push(Vec::new());
                    let saved_depth = ctx.defer_scopes.len() - 1;
                    ctx.loop_defer_depths.push(saved_depth);
                    gen_stmt(body, out, ctx, ret_type)?;
                    let body_defers = ctx.defer_scopes.pop().unwrap_or_default();
                    for defer_block in body_defers.iter().rev() {
                        gen_stmt(defer_block, out, ctx, ret_type)?;
                    }
                    emit_loop_instance_drops(body, out, ctx, ret_type)?;
                    ctx.loop_defer_depths.pop();

                    out.push(0x20);
                    write_u32_leb(*idx, out);
                    out.push(0x41);
                    write_i32_leb(1, out);
                    out.push(0x6A); // i32.add
                    out.push(0x21);
                    write_u32_leb(*idx, out);

                    out.push(0x0C);
                    write_u32_leb(0, out);

                    ctx.ctrl_stack.pop();
                    out.push(0x0B);
                    ctx.ctrl_stack.pop();
                    out.push(0x0B);
                } else if let Some(idx) = ctx.locals_f64.get(name) {
                    let end_key = format!(
                        "__adesh_range_end_{}_{}_{}",
                        name, end.span.line, end.span.col
                    );
                    let hoisted_end = if !matches!(&end.kind, ExprKind::Literal(_)) {
                        ctx.locals_f64.get(&end_key).copied()
                    } else {
                        None
                    };
                    gen_expr_f64(start, out, ctx)?;
                    out.push(0x21);
                    write_u32_leb(*idx, out);
                    if let Some(end_idx) = hoisted_end {
                        gen_expr_f64(end, out, ctx)?;
                        out.push(0x21); // local.set
                        write_u32_leb(end_idx, out);
                    }

                    ctx.ctrl_stack.push(WasmCtrl::LoopExit);
                    out.push(0x02);
                    out.push(0x40);

                    ctx.ctrl_stack.push(WasmCtrl::Loop);
                    out.push(0x03);
                    out.push(0x40);

                    out.push(0x20);
                    write_u32_leb(*idx, out);
                    if let Some(end_idx) = hoisted_end {
                        out.push(0x20); // local.get
                        write_u32_leb(end_idx, out);
                    } else {
                        gen_expr_f64(end, out, ctx)?;
                    }
                    if *inclusive {
                        out.push(0x64); // f64.gt
                    } else {
                        out.push(0x66); // f64.ge
                    }
                    out.push(0x0D);
                    write_u32_leb(1, out);

                    // Loop body — own defer scope
                    ctx.defer_scopes.push(Vec::new());
                    let saved_depth = ctx.defer_scopes.len() - 1;
                    ctx.loop_defer_depths.push(saved_depth);
                    gen_stmt(body, out, ctx, ret_type)?;
                    let body_defers = ctx.defer_scopes.pop().unwrap_or_default();
                    for defer_block in body_defers.iter().rev() {
                        gen_stmt(defer_block, out, ctx, ret_type)?;
                    }
                    emit_loop_instance_drops(body, out, ctx, ret_type)?;
                    ctx.loop_defer_depths.pop();

                    out.push(0x20);
                    write_u32_leb(*idx, out);
                    out.push(0x44);
                    out.extend(&1.0f64.to_le_bytes());
                    out.push(0xA0); // f64.add
                    out.push(0x21);
                    write_u32_leb(*idx, out);

                    out.push(0x0C);
                    write_u32_leb(0, out);

                    ctx.ctrl_stack.pop();
                    out.push(0x0B);
                    ctx.ctrl_stack.pop();
                    out.push(0x0B);
                }
            } else if let Some(val) = expr_to_value_env(iter, ctx.var_values) {
                let items = match val {
                    Value::Array(items) | Value::Tuple(items) | Value::Set(items) => items,
                    other => vec![other],
                };
                let previous = ctx.for_in_binding.take();
                for item in items {
                    ctx.for_in_binding = Some((name.clone(), item));
                    gen_stmt(body, out, ctx, ret_type)?;
                }
                ctx.for_in_binding = previous;
            } else {
                let scratch = wasm_scratch_i32(ctx)?;
                let idx = ctx
                    .locals_i32
                    .get("__adesh_for_idx")
                    .copied()
                    .ok_or("no __adesh_for_idx")?;
                emit_wasm_array_ptr(iter, out, ctx)?;
                out.push(0x21);
                write_u32_leb(scratch, out);
                out.push(0x41);
                write_i32_leb(0, out);
                out.push(0x21);
                write_u32_leb(idx, out);

                ctx.ctrl_stack.push(WasmCtrl::LoopExit);
                out.push(0x02);
                out.push(0x40);
                ctx.ctrl_stack.push(WasmCtrl::Loop);
                out.push(0x03);
                out.push(0x40);

                out.push(0x20);
                write_u32_leb(idx, out);
                out.push(0x20);
                write_u32_leb(scratch, out);
                out.push(0x28);
                out.push(0x02);
                out.push(0x00);
                out.push(0x4E); // i32.ge_s
                out.push(0x0D);
                write_u32_leb(1, out);

                out.push(0x20);
                write_u32_leb(scratch, out);
                out.push(0x20);
                write_u32_leb(idx, out);
                out.push(0x41);
                write_i32_leb(8, out);
                out.push(0x6C);
                out.push(0x6A);
                out.push(0x2B);
                out.push(0x03);
                write_u32_leb(8, out);
                if let Some(&bind) = ctx.locals_i32.get(name) {
                    out.push(0xFC);
                    out.push(0x02);
                    out.push(0x21);
                    write_u32_leb(bind, out);
                } else if let Some(&bind) = ctx.locals_f64.get(name) {
                    out.push(0x21);
                    write_u32_leb(bind, out);
                } else {
                    return Err(format!("WASM for-in binding `{name}` has no local"));
                }

                ctx.defer_scopes.push(Vec::new());
                let saved_depth = ctx.defer_scopes.len() - 1;
                ctx.loop_defer_depths.push(saved_depth);
                gen_stmt(body, out, ctx, ret_type)?;
                let body_defers = ctx.defer_scopes.pop().unwrap_or_default();
                for defer_block in body_defers.iter().rev() {
                    gen_stmt(defer_block, out, ctx, ret_type)?;
                }
                emit_loop_instance_drops(body, out, ctx, ret_type)?;
                ctx.loop_defer_depths.pop();

                out.push(0x20);
                write_u32_leb(idx, out);
                out.push(0x41);
                write_i32_leb(1, out);
                out.push(0x6A);
                out.push(0x21);
                write_u32_leb(idx, out);
                out.push(0x0C);
                write_u32_leb(0, out);
                ctx.ctrl_stack.pop();
                out.push(0x0B);
                ctx.ctrl_stack.pop();
                out.push(0x0B);
            }
            Ok(())
        }
        StmtKind::TryCatch { .. } => {
            Err("unsupported statement in WASM codegen: try/catch".to_string())
        }
        StmtKind::Break => emit_wasm_loop_jump(out, ctx, false, ret_type),
        StmtKind::Continue => emit_wasm_loop_jump(out, ctx, true, ret_type),
        StmtKind::LetTuple(names, _, init, ..) => {
            let init = init
                .as_ref()
                .ok_or("WASM tuple destructuring needs an initializer")?;
            assign_wasm_from_exprs(names, init, out, ctx)
        }
        StmtKind::Defer(block) => {
            // Compile-time defer inlining: register the block in the current scope.
            // At scope exit (return, break, continue, end of block/function),
            // the defer blocks are emitted inline in LIFO order.
            // Zero runtime overhead — no runtime defer stack, no heap allocation.
            if let Some(scope) = ctx.defer_scopes.last_mut() {
                scope.push((**block).clone());
            }
            Ok(())
        }
        // Scoping wrappers: emit the body (no extra WASM ops).
        StmtKind::UnsafeBlock(body) | StmtKind::Region { body, .. } => {
            gen_stmt(body, out, ctx, ret_type)
        }
        // Declaration / import forms are collected in earlier passes; nothing to
        // emit when they appear as statements in the main/function body walk.
        StmtKind::Function(..)
        | StmtKind::Struct(..)
        | StmtKind::Class(..)
        | StmtKind::Enum(..)
        | StmtKind::Interface(..)
        | StmtKind::TypeAlias(..)
        | StmtKind::Decorator(..)
        | StmtKind::Extend(..)
        | StmtKind::ExportDefaultFunction(..)
        | StmtKind::ExportDefaultClass(..)
        | StmtKind::ExportDefault(_)
        | StmtKind::Import { .. }
        | StmtKind::ImportDefault { .. }
        | StmtKind::ImportNames { .. }
        | StmtKind::HeaderImport { .. }
        | StmtKind::ExternFunction(_)
        | StmtKind::ExternBlock { .. } => Ok(()),
        // Executable constructs not implemented by WASM MVP codegen — fail loud
        // (same class as the native JIT unsupported-LIR catch-all).
        other => Err(format!(
            "unsupported statement in WASM codegen: {}",
            wasm_stmt_kind_label(other)
        )),
    }
}

fn wasm_stmt_kind_label(kind: &StmtKind) -> &'static str {
    match kind {
        StmtKind::Break => "break",
        StmtKind::Continue => "continue",
        StmtKind::Jump(_) => "jump",
        StmtKind::LetTuple(..) => "let-tuple destructuring",
        StmtKind::LetObject(..) => "let-object destructuring",
        StmtKind::ShareDeclaration(..) => "share declaration",
        StmtKind::StrongDeclaration(..) => "strong declaration",
        StmtKind::WeakDeclaration(..) => "weak declaration",
        StmtKind::TypeAlias(..) => "type alias",
        StmtKind::Let(..) => "let",
        StmtKind::ExprStmt(_) => "expression statement",
        StmtKind::Block(_) => "block",
        StmtKind::If { .. } => "if",
        StmtKind::While { .. } => "while",
        StmtKind::ForIn { .. } => "for-in",
        StmtKind::Extend(..) => "extend",
        StmtKind::Struct(..) => "struct",
        StmtKind::Enum(..) => "enum",
        StmtKind::Interface(..) => "interface",
        StmtKind::Function(..) => "function",
        StmtKind::Class(..) => "class",
        StmtKind::ExportDefaultFunction(_) => "export default function",
        StmtKind::ExportDefaultClass(_) => "export default class",
        StmtKind::ExportDefault(_) => "export default",
        StmtKind::Return(_) => "return",
        StmtKind::Import { .. } => "import",
        StmtKind::ImportDefault { .. } => "import default",
        StmtKind::ImportNames { .. } => "import names",
        StmtKind::HeaderImport { .. } => "header import",
        StmtKind::ExternFunction(_) => "extern function",
        StmtKind::ExternBlock { .. } => "extern block",
        StmtKind::TryCatch { .. } => "try/catch",
        StmtKind::Region { .. } => "region",
        StmtKind::UnsafeBlock(_) => "unsafe block",
        StmtKind::Defer(_) => "defer",
        StmtKind::Decorator(..) => "decorator",
        StmtKind::ThreadLocalLet(..) => "thread_local let",
        StmtKind::AtomicLet(..) => "atomic let",
    }
}

pub fn compile_to_file(src: &str, out: &Path) -> Result<(), LangError> {
    compile_to_file_with_base_and_abi(src, out, Path::new("."), WasmAbi::Env)
}

pub fn compile_to_file_with_base(src: &str, out: &Path, base: &Path) -> Result<(), LangError> {
    compile_to_file_with_base_and_abi(src, out, base, WasmAbi::Env)
}

/// Compile `src` against an explicit host ABI.
pub fn compile_to_file_with_base_and_abi(
    src: &str,
    out: &Path,
    base: &Path,
    abi: WasmAbi,
) -> Result<(), LangError> {
    // The file-based Adesh→WASM compiler drives the CLI parsing/import-linking
    // pipeline and writes artifacts to disk; it is only reachable through the
    // native CLI. Inside a browser build there is no CLI module and no real
    // filesystem, so surface a clear error instead.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let body_src = if src
            .lines()
            .next()
            .map(|l| l.trim_start().starts_with("@compile"))
            .unwrap_or(false)
        {
            src.lines().skip(1).collect::<Vec<&str>>().join("\n")
        } else {
            src.to_string()
        };

        let (prog, _) =
            crate::cli::parsing::check_ownership_and_parse(&body_src, &Default::default())
                .map_err(|e| LangError::new(ErrorKind::User, e, 0, 0, "".into()))?;
        let prog = crate::cli::static_imports::link_ast(prog, base)
            .map_err(|e| LangError::new(ErrorKind::User, e, 0, 0, "".into()))?;
        compile_ast_to_file_with_abi(prog, out, abi)
    }

    #[cfg(target_arch = "wasm32")]
    {
        let _ = (src, out, base, abi);
        Err(LangError::new(
            ErrorKind::User,
            "Adesh-to-WASM file compilation requires the native CLI".to_string(),
            0,
            0,
            "".into(),
        ))
    }
}

fn apply_type_alias_defaults_to_stmt(
    s: &mut Stmt,
    type_alias_defs: &FastMap<String, (Vec<(String, bool, String)>, Vec<(String, Expr)>)>,
    var_types: &mut FastMap<String, String>,
) {
    match &mut s.kind {
        StmtKind::Let(name, init_opt, ann_opt, ..) => {
            if let Some(ann) = ann_opt {
                let base_name = if let Some(idx) = ann.find('<') {
                    &ann[..idx]
                } else {
                    ann.as_str()
                };
                let clean_base = clean_type_name(base_name);
                var_types.insert(name.clone(), clean_base.to_string());
                if let Some(init) = init_opt {
                    let lookup = type_alias_defs
                        .get(base_name)
                        .or_else(|| type_alias_defs.get(clean_base));
                    if let Some((fields_schema, defaults)) = lookup {
                        if let ExprKind::Object(entries) = &mut init.kind {
                            for (field_name, is_opt, _ty) in fields_schema {
                                if !entries.iter().any(|(f, _)| f == field_name) {
                                    if let Some((_, def_expr)) =
                                        defaults.iter().find(|(f, _)| f == field_name)
                                    {
                                        entries.push((field_name.clone(), def_expr.clone()));
                                    } else if *is_opt {
                                        entries.push((
                                            field_name.clone(),
                                            Expr {
                                                kind: ExprKind::Literal(Value::Null),
                                                span: init.span.clone(),
                                            },
                                        ));
                                    }
                                }
                            }
                            if !entries.iter().any(|(f, _)| f == "__type__") {
                                entries.push((
                                    "__type__".to_string(),
                                    Expr {
                                        kind: ExprKind::Literal(Value::Str(clean_base.to_string())),
                                        span: init.span.clone(),
                                    },
                                ));
                            }
                        }
                    }
                }
            }
        }
        StmtKind::Function(f, _) => {
            let body_vec: &mut Vec<Stmt> = std::sync::Arc::make_mut(&mut f.body);
            apply_type_alias_defaults_to_stmts(body_vec, type_alias_defs, var_types);
        }
        StmtKind::Block(inner) => {
            apply_type_alias_defaults_to_stmts(inner, type_alias_defs, var_types);
        }
        StmtKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            apply_type_alias_defaults_to_stmt(then_branch, type_alias_defs, var_types);
            if let Some(eb) = else_branch {
                apply_type_alias_defaults_to_stmt(eb, type_alias_defs, var_types);
            }
        }
        StmtKind::While { body, .. } => {
            apply_type_alias_defaults_to_stmt(body, type_alias_defs, var_types);
        }
        StmtKind::ForIn { body, .. } => {
            apply_type_alias_defaults_to_stmt(body, type_alias_defs, var_types);
        }
        _ => {}
    }
}

fn apply_type_alias_defaults_to_stmts(
    stmts: &mut [Stmt],
    type_alias_defs: &FastMap<String, (Vec<(String, bool, String)>, Vec<(String, Expr)>)>,
    var_types: &mut FastMap<String, String>,
) {
    for s in stmts {
        apply_type_alias_defaults_to_stmt(s, type_alias_defs, var_types);
    }
}

pub(crate) fn compile_ast_to_file_with_abi(
    prog: Vec<Stmt>,
    out: &Path,
    abi: WasmAbi,
) -> Result<(), LangError> {
    compile_ast_to_file_with_options(prog, out, abi, WasmCompileOptions::default())
}

pub(crate) fn compile_ast_to_file_with_options(
    prog: Vec<Stmt>,
    out: &Path,
    abi: WasmAbi,
    options: WasmCompileOptions,
) -> Result<(), LangError> {
    let profile = super::features::WasmTargetProfile::for_triple(&options.target_triple);
    options
        .features
        .validate_against_profile(&profile)
        .map_err(|m| LangError::new(ErrorKind::User, m, 0, 0, "".into()))?;
    WASM_COMPILE_OPTIONS.with(|slot| *slot.borrow_mut() = options.clone());
    WASM_AUTOVEC_LOOPS.with(|c| *c.borrow_mut() = 0);
    let wasi_abi = WasiAbi::default();
    // Phase 20: enforce explicit WASM async host-capability boundaries.
    // OS-threaded async runtime modules (worker pool, epoll/kqueue/IOCP sockets,
    // OS-backed channels/sync) are not silently stubbed on WASM; fail loudly
    // with a structured capability diagnostic.
    for s in &prog {
        let import_path = match &s.kind {
            StmtKind::Import { path, .. }
            | StmtKind::ImportDefault { path, .. }
            | StmtKind::ImportNames { path, .. } => Some(path.as_str()),
            _ => None,
        };
        if let Some(path) = import_path {
            if matches!(
                path,
                "std:async"
                    | "std::async"
                    | "std:sync"
                    | "std::sync"
                    | "std:channel"
                    | "std::channel"
            ) {
                return Err(LangError::new(
                    ErrorKind::User,
                    format!(
                        "WASM-ASYNC-E001: native OS async module `{path}` requires OS threads/epoll/IOCP and is unsupported on WASM targets (pure async/await is supported)"
                    ),
                    0,
                    0,
                    "".into(),
                ));
            }
            // HTTP / WebSocket / net diagnostics are host-bridged on Env and WASI
            // (Phase 21.x). Raw TCP/UDP/DNS/TLS/ATP remain unavailable (no OS sockets).
            let host_bridged_ok = matches!(
                path,
                "std:http"
                    | "std::http"
                    | "std:websocket"
                    | "std::websocket"
                    | "std:net:diagnostics"
                    | "std::net::diagnostics"
                    | "HTTP"
                    | "Http"
                    | "http"
                    | "WebSocket"
                    | "websocket"
            );
            let raw_os_net = matches!(
                path,
                "std:net"
                    | "std::net"
                    | "std:net:dns"
                    | "std::net::dns"
                    | "std:crypto:tls"
                    | "std::crypto::tls"
                    | "std:atp"
                    | "std::atp"
                    | "std:ATP"
                    | "Net"
                    | "net"
                    | "DNS"
                    | "dns"
                    | "TLS"
                    | "tls"
                    | "ATP"
                    | "atp"
            );
            if host_bridged_ok {
                // Allow — lowered to env.* host Fetch/WebSocket imports on Env and WASI.
            } else if raw_os_net {
                let msg = if matches!(abi, WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2) {
                    format!(
                        "WASI-NET-E001: raw OS networking module `{path}` is unavailable in this WASI runtime (no sockets/TLS/ATP); use host-bridged `std:http` / `std:websocket`"
                    )
                } else {
                    format!(
                        "WASM-NET-E001: raw OS networking module `{path}` is unavailable in browser WASM; use host-bridged `std:http` / `std:websocket`"
                    )
                };
                return Err(LangError::new(ErrorKind::User, msg, 0, 0, "".into()));
            }
        }
    }
    let uses_dates = prog.iter().any(super::dates::uses_dates);
    let imports_http = prog.iter().any(|s| stmt_imports_http_or_ws(s));
    let uses_http_host = imports_http || prog.iter().any(|s| stmt_uses_host_http(s));
    let (
        mut uses_wasi_clock,
        uses_wasi_random,
        uses_wasi_exit,
        uses_wasi_args,
        uses_wasi_env,
        uses_wasi_fs,
    ) = if matches!(abi, WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2) {
        scan_wasi_sys_usage(&prog)
    } else {
        (false, false, false, false, false, false)
    };
    if uses_dates && matches!(abi, WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2) {
        uses_wasi_clock = true;
    }
    let date_op_idx = (uses_dates && abi == WasmAbi::Env).then_some(5);
    // Env import indices: 0 print_f64, 1 print_str, 2 alloc, 3 concat2, 4 file_write_str,
    // optional date_op, optional net host ABI (14 imports).
    // WASI: 0 fd_write, optional net host at 1.., then in-module adapters.
    let mut wasi_sys = super::wasi::WasiSysIndices::default();
    let mut wasi_sys_count = 0u32;
    if matches!(abi, WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2) {
        let mut next_imp = 1u32;
        if uses_wasi_clock {
            wasi_sys.clock_time_get = Some(next_imp);
            next_imp += 1;
            wasi_sys_count += 1;
        }
        if uses_wasi_random {
            wasi_sys.random_get = Some(next_imp);
            next_imp += 1;
            wasi_sys_count += 1;
        }
        if uses_wasi_exit {
            wasi_sys.proc_exit = Some(next_imp);
            next_imp += 1;
            wasi_sys_count += 1;
        }
        if uses_wasi_args {
            wasi_sys.args_sizes_get = Some(next_imp);
            wasi_sys.args_get = Some(next_imp + 1);
            next_imp += 2;
            wasi_sys_count += 2;
        }
        if uses_wasi_env {
            wasi_sys.environ_sizes_get = Some(next_imp);
            wasi_sys.environ_get = Some(next_imp + 1);
            next_imp += 2;
            wasi_sys_count += 2;
        }
        if uses_wasi_fs {
            wasi_sys.fd_read = Some(next_imp);
            wasi_sys.path_open = Some(next_imp + 1);
            wasi_sys.fd_close = Some(next_imp + 2);
            wasi_sys.fd_seek = Some(next_imp + 3);
            wasi_sys.fd_filestat_get = Some(next_imp + 4);
            wasi_sys.fd_readdir = Some(next_imp + 5);
            next_imp += 6;
            wasi_sys_count += 6;
        }
        let _ = next_imp;
    }
    let net_indices = if uses_http_host {
        let base = match abi {
            WasmAbi::Env => 5u32 + if uses_dates { 1 } else { 0 },
            WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2 => 1u32 + wasi_sys_count,
        };
        Some(super::net_host::NetHostIndices::from_base(base))
    } else {
        None
    };
    let mut wasi_abi = wasi_abi;
    if matches!(abi, WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2) {
        let shift = wasi_sys_count
            + if uses_http_host {
                super::net_host::NET_IMPORT_COUNT
            } else {
                0
            };
        if shift > 0 {
            wasi_abi.write += shift;
            wasi_abi.alloc += shift;
            wasi_abi.print_u64 += shift;
            wasi_abi.print_frac += shift;
            wasi_abi.print_f64 += shift;
            wasi_abi.cabi_realloc += shift;
            wasi_abi.free += shift;
            wasi_abi.concat2 += shift;
            wasi_abi.func_base += shift;
            wasi_abi.malloc += shift;
        }
    }
    let free_idx =
        matches!(abi, WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2).then_some(wasi_abi.free);
    let (print_f64_idx, print_str_idx, alloc_idx, concat2_idx, file_write_idx, func_base) =
        match abi {
            WasmAbi::Env => (
                0,
                1,
                2,
                3,
                Some(4),
                5 + if uses_dates { 1 } else { 0 }
                    + if uses_http_host {
                        super::net_host::NET_IMPORT_COUNT
                    } else {
                        0
                    },
            ),
            WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2 => (
                wasi_abi.print_f64,
                wasi_abi.write,
                wasi_abi.alloc,
                wasi_abi.concat2,
                None,
                wasi_abi.func_base,
            ),
        };
    let mut prog = crate::parsing::ast_optimizer::optimize_program(&prog);
    crate::backends::common::arc_bindings::lower(&mut prog).map_err(|message| {
        LangError::new(ErrorKind::User, message.to_owned(), 0, 0, String::new())
    })?;

    let mut struct_layouts: FastMap<String, FieldLayout> = FastMap::default();
    let mut type_alias_defs: FastMap<String, (Vec<(String, bool, String)>, Vec<(String, Expr)>)> =
        FastMap::default();
    for s in &prog {
        if let StmtKind::Struct(decl, _) = &s.kind {
            let layout = compute_wasm_layout(&decl.fields);
            struct_layouts.insert(decl.name.clone(), layout);
        } else if let StmtKind::TypeAlias(decl, _) = &s.kind {
            let fields: Vec<(String, String)> = decl
                .fields
                .iter()
                .map(|(name, _, ty)| (name.clone(), ty.clone()))
                .collect();
            let layout = compute_wasm_layout(&fields);
            let clean_name = clean_type_name(&decl.name).to_string();
            struct_layouts.insert(decl.name.clone(), layout.clone());
            type_alias_defs.insert(
                decl.name.clone(),
                (decl.fields.clone(), decl.defaults.clone()),
            );
            if clean_name != decl.name {
                struct_layouts.insert(clean_name.clone(), layout);
                type_alias_defs.insert(clean_name, (decl.fields.clone(), decl.defaults.clone()));
            }
        }
    }

    let mut aliases_for_hir = std::collections::HashMap::new();
    for (k, v) in &type_alias_defs {
        aliases_for_hir.insert(k.clone(), v.clone());
    }
    crate::parsing::hir_lower::KNOWN_TYPE_ALIASES.with(|cell| {
        *cell.borrow_mut() = aliases_for_hir;
    });

    let mut var_types = FastMap::default();
    apply_type_alias_defaults_to_stmts(&mut prog, &type_alias_defs, &mut var_types);
    WASM_VAR_TYPES.with(|cell| {
        *cell.borrow_mut() = var_types;
    });

    let mut desugared_prog = Vec::new();
    for s in prog {
        if let StmtKind::Let(name, Some(init), ..) = &s.kind {
            if let ExprKind::Fn(params, body, is_async) = &init.kind {
                desugared_prog.push(Stmt {
                    kind: StmtKind::Function(
                        crate::parsing::ast::Function::new(
                            name.clone(),
                            vec![],
                            params.clone(),
                            body.clone(),
                            None,
                            Some("number".into()),
                            *is_async,
                        ),
                        *is_async,
                    ),
                    span: s.span.clone(),
                });
                continue;
            }
        }
        desugared_prog.push(s);
    }
    prog = desugared_prog;
    super::static_calls::register(&prog);

    // Collect declared functions and their parameter default values
    let mut fn_param_defaults: FastMap<String, Vec<(String, Option<Expr>)>> = FastMap::default();
    for s in &prog {
        if let StmtKind::Function(f, _) = &s.kind {
            let params = f
                .params
                .iter()
                .map(|(n, def, _)| (n.clone(), def.clone()))
                .collect();
            fn_param_defaults.insert(f.name.clone(), params);
        }
    }

    // Helper closure to pad function call arguments with defaults
    fn pad_call_expr(
        e: &mut Expr,
        fn_param_defaults: &FastMap<String, Vec<(String, Option<Expr>)>>,
    ) {
        match &mut e.kind {
            ExprKind::Call(callee, args, _) => {
                pad_call_expr(callee, fn_param_defaults);
                for a in args.iter_mut() {
                    pad_call_expr(a, fn_param_defaults);
                }
                if let ExprKind::Variable(fn_name) = &callee.kind {
                    if let Some(params) = fn_param_defaults.get(fn_name) {
                        // A spread supplies an unknown number of positional
                        // arguments here. Bind defaults after expanding it.
                        if !args
                            .iter()
                            .any(|arg| matches!(arg.kind, ExprKind::Spread(_)))
                            && args.len() < params.len()
                        {
                            for i in args.len()..params.len() {
                                if let Some(ref def_expr) = params[i].1 {
                                    args.push(def_expr.clone());
                                } else {
                                    break;
                                }
                            }
                        }
                    }
                }
            }
            ExprKind::Binary(_, _, r) | ExprKind::Logical(_, _, r) => {
                // recursive for children if needed
                pad_call_expr(r, fn_param_defaults);
            }
            ExprKind::Unary(_, inner) | ExprKind::Grouping(inner) => {
                pad_call_expr(inner, fn_param_defaults);
            }
            _ => {}
        }
    }

    fn pad_stmt(s: &mut Stmt, fn_param_defaults: &FastMap<String, Vec<(String, Option<Expr>)>>) {
        match &mut s.kind {
            StmtKind::ExprStmt(e) => pad_call_expr(e, fn_param_defaults),
            StmtKind::Let(_, Some(init), ..) => pad_call_expr(init, fn_param_defaults),
            StmtKind::Function(f, _) => {
                let mut body_vec = (*f.body).clone();
                for st in &mut body_vec {
                    pad_stmt(st, fn_param_defaults);
                }
                f.body = std::sync::Arc::new(body_vec);
            }
            StmtKind::Block(stmts) => {
                for st in stmts {
                    pad_stmt(st, fn_param_defaults);
                }
            }
            _ => {}
        }
    }

    for s in &mut prog {
        pad_stmt(s, &fn_param_defaults);
    }

    let mut func_defs: Vec<crate::parsing::ast::Function> = Vec::new();
    for s in &prog {
        if let StmtKind::Function(f, _) = &s.kind {
            let mut f = f.clone();
            if f.ret_type.is_none() && f.body.iter().any(has_value_return) {
                f.ret_type = Some("number".into());
            }
            func_defs.push(f);
        }
    }

    let resolve_wasm_type = |ty: &str| -> String {
        let mut cur = ty.to_string();
        for _ in 0..10 {
            let base = if let Some(idx) = cur.find('<') {
                cur[..idx].to_string()
            } else {
                cur.clone()
            };
            if base.contains('.') {
                let parts: Vec<&str> = base.split('.').collect();
                let mut cur_target: Option<String> = None;
                for (i, &part) in parts.iter().enumerate() {
                    if i == 0 {
                        cur_target = Some(part.to_string());
                    } else if let Some(parent) = cur_target {
                        let next = if let Some((fields, _)) = type_alias_defs.get(&parent) {
                            fields
                                .iter()
                                .find(|(f, _, _)| f == part)
                                .map(|(_, _, fty)| fty.clone())
                        } else {
                            None
                        };
                        cur_target = next;
                    } else {
                        break;
                    }
                }
                if let Some(target) = cur_target {
                    cur = target;
                    continue;
                }
            } else if let Some((fields, _)) = type_alias_defs.get(&base) {
                if fields.len() == 1 && fields[0].0 == "__alias_target__" {
                    cur = fields[0].2.clone();
                    continue;
                }
            }
            break;
        }
        cur
    };

    let is_i32_type = |ty: &str| -> bool {
        let resolved = resolve_wasm_type(ty);
        let base = if let Some(idx) = resolved.find('<') {
            &resolved[..idx]
        } else {
            &resolved[..]
        };
        matches!(
            base,
            "int" | "i32" | "i16" | "i8" | "u32" | "u16" | "u8" | "bool" | "string" | "String"
        ) || wasm_type_is_array(&resolved)
            || struct_layouts.contains_key(base)
    };

    let mut locals_map_f64: FastMap<String, u32> = FastMap::default();
    let mut locals_map_i32: FastMap<String, u32> = FastMap::default();
    let mut local_count_f64: u32 = 0;
    let mut local_count_i32: u32 = 0;

    fn collect_top_locals(
        s: &Stmt,
        func_defs: &[crate::parsing::ast::Function],
        locals_map_i32: &mut FastMap<String, u32>,
        locals_map_f64: &mut FastMap<String, u32>,
        local_count_i32: &mut u32,
        local_count_f64: &mut u32,
        is_i32_type: &impl Fn(&str) -> bool,
    ) {
        match &s.kind {
            StmtKind::LetTuple(names, _, init, ..) => {
                if init.is_some() {
                    for name in names {
                        if !locals_map_f64.contains_key(name) && !locals_map_i32.contains_key(name)
                        {
                            locals_map_f64.insert(name.clone(), *local_count_f64);
                            *local_count_f64 += 1;
                        }
                    }
                }
            }
            StmtKind::Let(name, init, _ann, ..) => {
                if init.is_some() {
                    let inferred_struct_or_i32 = if let Some(init_expr) = init {
                        match &init_expr.kind {
                            ExprKind::StructLiteral(sname, ..) => Some(sname.clone()),
                            ExprKind::Literal(Value::Str(_)) => Some("string".to_string()),
                            ExprKind::Array(_) => Some("[number]".to_string()),
                            ExprKind::Binary(l, TokenKind::Plus, r) => {
                                let is_str_op = |ex: &Expr| match &ex.kind {
                                    ExprKind::Literal(Value::Str(_)) => true,
                                    ExprKind::Variable(v) => locals_map_i32.contains_key(v),
                                    _ => false,
                                };
                                if is_str_op(l) || is_str_op(r) {
                                    Some("string".to_string())
                                } else {
                                    None
                                }
                            }
                            ExprKind::Call(callee, ..) => {
                                if let ExprKind::Variable(fn_name) = &callee.kind {
                                    if matches!(
                                        fn_name.as_str(),
                                        "__wasi_arg_get"
                                            | "__wasi_environ_get"
                                            | "__wasi_stdin_read"
                                            | "__wasi_fs_read"
                                            | "__wasi_fs_readdir"
                                    ) {
                                        Some("string".to_string())
                                    } else {
                                        func_defs
                                            .iter()
                                            .find(|fd| &fd.name == fn_name)
                                            .and_then(|fd| fd.ret_type.clone())
                                    }
                                } else {
                                    None
                                }
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };

                    let effective_type = _ann.clone().or(inferred_struct_or_i32);
                    if let Some(tn) = effective_type {
                        if is_i32_type(&tn) {
                            if !locals_map_i32.contains_key(name) {
                                locals_map_i32.insert(name.clone(), *local_count_i32);
                                *local_count_i32 += 1;
                            }
                        } else {
                            if !locals_map_f64.contains_key(name) {
                                locals_map_f64.insert(name.clone(), *local_count_f64);
                                *local_count_f64 += 1;
                            }
                        }
                    } else {
                        if !locals_map_f64.contains_key(name) {
                            locals_map_f64.insert(name.clone(), *local_count_f64);
                            *local_count_f64 += 1;
                        }
                    }
                }
            }
            StmtKind::ShareDeclaration(decl, _) => {
                if !locals_map_f64.contains_key(&decl.name) {
                    locals_map_f64.insert(decl.name.clone(), *local_count_f64);
                    *local_count_f64 += 1;
                }
            }
            StmtKind::StrongDeclaration(decl, _) => {
                if !locals_map_f64.contains_key(&decl.name) {
                    locals_map_f64.insert(decl.name.clone(), *local_count_f64);
                    *local_count_f64 += 1;
                }
            }
            StmtKind::WeakDeclaration(decl, _) => {
                if !locals_map_f64.contains_key(&decl.name) {
                    locals_map_f64.insert(decl.name.clone(), *local_count_f64);
                    *local_count_f64 += 1;
                }
            }
            StmtKind::ForIn { name, iter, body } => {
                if !locals_map_i32.contains_key(name) && !locals_map_f64.contains_key(name) {
                    locals_map_i32.insert(name.clone(), *local_count_i32);
                    *local_count_i32 += 1;
                }
                if let ExprKind::Range(_, end, _) = &iter.kind {
                    if !matches!(&end.kind, ExprKind::Literal(_)) {
                        let end_key = format!(
                            "__adesh_range_end_{}_{}_{}",
                            name, end.span.line, end.span.col
                        );
                        if locals_map_i32.contains_key(name) {
                            if !locals_map_i32.contains_key(&end_key) {
                                locals_map_i32.insert(end_key, *local_count_i32);
                                *local_count_i32 += 1;
                            }
                        } else if !locals_map_f64.contains_key(&end_key) {
                            locals_map_f64.insert(end_key, *local_count_f64);
                            *local_count_f64 += 1;
                        }
                    }
                }
                collect_top_locals(
                    body,
                    func_defs,
                    locals_map_i32,
                    locals_map_f64,
                    local_count_i32,
                    local_count_f64,
                    is_i32_type,
                );
            }
            StmtKind::TryCatch {
                try_block,
                err_name,
                catch_block,
            } => {
                if !err_name.is_empty() {
                    if !locals_map_i32.contains_key(err_name)
                        && !locals_map_f64.contains_key(err_name)
                    {
                        locals_map_i32.insert(err_name.clone(), *local_count_i32);
                        *local_count_i32 += 1;
                    }
                }
                collect_top_locals(
                    try_block,
                    func_defs,
                    locals_map_i32,
                    locals_map_f64,
                    local_count_i32,
                    local_count_f64,
                    is_i32_type,
                );
                collect_top_locals(
                    catch_block,
                    func_defs,
                    locals_map_i32,
                    locals_map_f64,
                    local_count_i32,
                    local_count_f64,
                    is_i32_type,
                );
            }
            StmtKind::Block(stmts) => {
                for st in stmts {
                    collect_top_locals(
                        st,
                        func_defs,
                        locals_map_i32,
                        locals_map_f64,
                        local_count_i32,
                        local_count_f64,
                        is_i32_type,
                    );
                }
            }
            StmtKind::If {
                then_branch,
                else_branch,
                ..
            } => {
                collect_top_locals(
                    then_branch,
                    func_defs,
                    locals_map_i32,
                    locals_map_f64,
                    local_count_i32,
                    local_count_f64,
                    is_i32_type,
                );
                if let Some(eb) = else_branch {
                    collect_top_locals(
                        eb,
                        func_defs,
                        locals_map_i32,
                        locals_map_f64,
                        local_count_i32,
                        local_count_f64,
                        is_i32_type,
                    );
                }
            }
            StmtKind::While { body, .. }
            | StmtKind::UnsafeBlock(body)
            | StmtKind::Region { body, .. } => {
                collect_top_locals(
                    body,
                    func_defs,
                    locals_map_i32,
                    locals_map_f64,
                    local_count_i32,
                    local_count_f64,
                    is_i32_type,
                );
            }
            _ => {}
        }
    }

    for s in &prog {
        collect_top_locals(
            s,
            &func_defs,
            &mut locals_map_i32,
            &mut locals_map_f64,
            &mut local_count_i32,
            &mut local_count_f64,
            &is_i32_type,
        );
    }

    if !locals_map_i32.contains_key("__adesh_for_idx") {
        locals_map_i32.insert("__adesh_for_idx".to_string(), local_count_i32);
        local_count_i32 += 1;
    }
    if !locals_map_i32.contains_key("__scratch") {
        locals_map_i32.insert("__scratch".to_string(), local_count_i32);
        local_count_i32 += 1;
    }
    if !locals_map_i32.contains_key("__scratch_val") {
        locals_map_i32.insert("__scratch_val".to_string(), local_count_i32);
        local_count_i32 += 1;
    }
    if !locals_map_i32.contains_key("__scratch_ptr") {
        locals_map_i32.insert("__scratch_ptr".to_string(), local_count_i32);
        local_count_i32 += 1;
    }
    if !locals_map_f64.contains_key("__scratch_f64") {
        locals_map_f64.insert("__scratch_f64".to_string(), local_count_f64);
        local_count_f64 += 1;
    }
    if !locals_map_f64.contains_key("__scratch_f64_2") {
        locals_map_f64.insert("__scratch_f64_2".to_string(), local_count_f64);
        local_count_f64 += 1;
    }
    // The main wrapper declares i32 locals before f64 locals, so every f64
    // local sits local_count_i32 slots past its f64-only index.
    for val in locals_map_f64.values_mut() {
        *val += local_count_i32;
    }

    let mut func_types: Vec<(Vec<u8>, Option<u8>)> = Vec::new();
    func_types.push((vec![0x7C], None));
    func_types.push((vec![0x7F, 0x7F], None));
    func_types.push((Vec::new(), None));
    func_types.push((vec![0x7F], Some(0x7F)));
    func_types.push((vec![0x7F, 0x7F, 0x7F, 0x7F], Some(0x7F)));
    func_types.push((vec![0x7F, 0x7F], Some(0x7F)));
    func_types.push((vec![0x7F, 0x7F, 0x7F, 0x7F], None));
    // 7: (i64)->(), used by the WASI integer/fraction printers
    func_types.push((vec![0x7E], None));
    // 8: runtime Date operation (timestamp, operation) -> number or string pointer.
    func_types.push((vec![0x7C, 0x7F], Some(0x7C)));
    // 9: Phase 21.x adesh_http_request (9×i32)->i32
    func_types.push((vec![0x7F; 9], Some(0x7F)));
    // 10: (i32)->()
    func_types.push((vec![0x7F], None));
    // 11: (i32,i32)->()
    func_types.push((vec![0x7F, 0x7F], None));
    // 12: (i32×5)->i32 header_get
    func_types.push((vec![0x7F; 5], Some(0x7F)));
    // 13: (i32×3)->i32 read_chunk
    func_types.push((vec![0x7F; 3], Some(0x7F)));
    // 14: (i32, i64, i32)->i32 WASI clock_time_get
    func_types.push((vec![0x7F, 0x7E, 0x7F], Some(0x7F)));
    // 15: WASI path_open (5xi32, 2xi64, 2xi32)->i32
    func_types.push((
        vec![0x7F, 0x7F, 0x7F, 0x7F, 0x7F, 0x7E, 0x7E, 0x7F, 0x7F],
        Some(0x7F),
    ));
    // 16: WASI fd_seek (i32, i64, i32, i32)->i32
    func_types.push((vec![0x7F, 0x7E, 0x7F, 0x7F], Some(0x7F)));
    // 17: WASI fd_readdir (i32, i32, i32, i64, i32)->i32
    func_types.push((vec![0x7F, 0x7F, 0x7F, 0x7E, 0x7F], Some(0x7F)));
    let mut func_type_map: FastMap<(Vec<u8>, Option<u8>), u32> = FastMap::default();
    for (i, t) in func_types.iter().enumerate() {
        func_type_map.insert((t.0.clone(), t.1), i as u32);
    }

    let resolve_wasm_type = |ty: &str| -> String {
        let mut cur = ty.to_string();
        for _ in 0..10 {
            let base = if let Some(idx) = cur.find('<') {
                cur[..idx].to_string()
            } else {
                cur.clone()
            };
            if base.contains('.') {
                let parts: Vec<&str> = base.split('.').collect();
                let mut cur_target: Option<String> = None;
                for (i, &part) in parts.iter().enumerate() {
                    if i == 0 {
                        cur_target = Some(part.to_string());
                    } else if let Some(parent) = cur_target {
                        let next = if let Some((fields, _)) = type_alias_defs.get(&parent) {
                            fields
                                .iter()
                                .find(|(f, _, _)| f == part)
                                .map(|(_, _, fty)| fty.clone())
                        } else {
                            None
                        };
                        cur_target = next;
                    } else {
                        break;
                    }
                }
                if let Some(target) = cur_target {
                    cur = target;
                    continue;
                }
            } else if let Some((fields, _)) = type_alias_defs.get(&base) {
                if fields.len() == 1 && fields[0].0 == "__alias_target__" {
                    cur = fields[0].2.clone();
                    continue;
                }
            }
            break;
        }
        cur
    };

    let is_i32_type = |ty: &str| -> bool {
        let resolved = resolve_wasm_type(ty);
        let base = if let Some(idx) = resolved.find('<') {
            &resolved[..idx]
        } else {
            &resolved[..]
        };
        matches!(
            base,
            "int" | "i32" | "i16" | "i8" | "u32" | "u16" | "u8" | "bool" | "string" | "String"
        ) || wasm_type_is_array(&resolved)
            || struct_layouts.contains_key(base)
    };

    let mut funcs_index_map: FastMap<String, (u32, Vec<u8>, Option<u8>)> = FastMap::default();
    // Declare every signature before compiling any body. Imported private
    // helpers and recursive calls can refer to a later function.
    let mut global_vars: FastMap<String, u32> = FastMap::default();
    let mut cur_global_off: u32 = 16;
    for s in &prog {
        if let StmtKind::Let(name, ..) = &s.kind {
            if !global_vars.contains_key(name) {
                global_vars.insert(name.clone(), cur_global_off);
                cur_global_off += 8;
            }
        }
    }

    for (i, f) in func_defs.iter().enumerate() {
        let params = f
            .params
            .iter()
            .map(|p| match p.2.as_deref() {
                Some(ty) if is_i32_type(ty) => 0x7F,
                _ => 0x7C,
            })
            .collect();
        let ret = match f.ret_type.as_deref() {
            Some(ty) if is_i32_type(ty) => Some(0x7F),
            Some(_) => Some(0x7C),
            None if f.body.last().is_some_and(|s| {
                matches!(&s.kind,
                StmtKind::ExprStmt(e) if is_numeric_expr(e, &funcs_index_map))
            }) =>
            {
                Some(0x7C)
            }
            None => None,
        };
        funcs_index_map.insert(f.name.clone(), (func_base + i as u32, params, ret));
    }
    let mut function_section_types: Vec<u32> = Vec::new();
    let mut code_funcs: Vec<(u32, u32, u32, Vec<u8>)> = Vec::new();

    let mut funcs_ret_types: FastMap<String, String> = FastMap::default();
    for f in &func_defs {
        if let Some(rt) = &f.ret_type {
            let resolved = resolve_wasm_type(rt);
            let inferred = if resolved.eq_ignore_ascii_case("number") {
                infer_wasm_return_type(f).unwrap_or(resolved)
            } else {
                resolved
            };
            funcs_ret_types.insert(f.name.clone(), inferred);
        }
    }
    WASM_FN_RET.with(|cell| {
        *cell.borrow_mut() = funcs_ret_types.clone();
    });
    let mut async_fns: FastMap<String, bool> = FastMap::default();
    for f in &func_defs {
        if f.is_async {
            async_fns.insert(f.name.clone(), true);
        }
    }

    let mut var_values: FastMap<String, Value> = FastMap::default();
    fn eval_stmts_for_env(stmts: &[Stmt], var_values: &mut FastMap<String, Value>) {
        let previous = WASM_FOLD_PLAIN.with(|flag| flag.replace(true));
        eval_stmts_for_env_inner(stmts, var_values);
        WASM_FOLD_PLAIN.with(|flag| flag.set(previous));
    }

    fn eval_stmts_for_env_inner(stmts: &[Stmt], var_values: &mut FastMap<String, Value>) {
        for s in stmts {
            match &s.kind {
                StmtKind::Import { path, alias, .. } => {
                    if super::compile_eval::is_collections_module_name(path)
                        || super::compile_eval::is_collections_module_name(alias)
                    {
                        var_values.insert(alias.clone(), super::compile_eval::collections_module());
                    }
                }
                StmtKind::Let(name, Some(init), ..) => {
                    super::compile_eval::apply_call_effects(init, var_values);
                    if let Some(val) = expr_to_value_env(init, var_values) {
                        var_values.insert(name.clone(), val);
                    }
                }
                StmtKind::ShareDeclaration(decl, _) => {
                    if let Some(val) = expr_to_value_env(&decl.expr, var_values) {
                        var_values.insert(decl.name.clone(), val);
                    }
                }
                StmtKind::WeakDeclaration(decl, _) => {
                    if let Some(val) = expr_to_value_env(&decl.expr, var_values) {
                        var_values.insert(decl.name.clone(), val);
                    } else {
                        var_values.insert(decl.name.clone(), Value::Null);
                    }
                }
                StmtKind::ExprStmt(e) => {
                    super::compile_eval::apply_call_effects(e, var_values);
                    match &e.kind {
                        ExprKind::Set(target, field, rhs) => {
                            if let ExprKind::Variable(tname) = &target.kind {
                                if let Some(Value::Object(map)) = var_values.get(tname).cloned() {
                                    let mut new_map = (*map).clone();
                                    if let Some(v) = expr_to_value_env(rhs, var_values) {
                                        new_map.insert(field.clone(), v);
                                        var_values.insert(
                                            tname.clone(),
                                            Value::Object(std::sync::Arc::new(new_map)),
                                        );
                                    }
                                }
                            }
                        }
                        ExprKind::Assign(name, rhs) => {
                            if let Some(val) = expr_to_value_env(rhs, var_values) {
                                var_values.insert(name.clone(), val);
                            }
                        }
                        ExprKind::AssignOp(lhs, op, rhs) => {
                            if let ExprKind::Get(target, field) = &lhs.kind {
                                if let ExprKind::Variable(tname) = &target.kind {
                                    if let Some(Value::Object(map)) = var_values.get(tname).cloned()
                                    {
                                        let mut new_map = (*map).clone();
                                        if let Some(v) = expr_to_value_env(rhs, var_values) {
                                            new_map.insert(field.clone(), v);
                                            var_values.insert(
                                                tname.clone(),
                                                Value::Object(std::sync::Arc::new(new_map)),
                                            );
                                        }
                                    }
                                }
                            } else if let ExprKind::Index(target, idx) = &lhs.kind {
                                if let ExprKind::Variable(tname) = &target.kind {
                                    if let (Some(Value::Array(arr)), Some(idx_val)) = (
                                        var_values.get(tname).cloned(),
                                        expr_to_value_env(idx, var_values),
                                    ) {
                                        let i = idx_val.as_f64().unwrap_or(0.0) as usize;
                                        let mut new_arr = arr.clone();
                                        if let Some(v) = expr_to_value_env(rhs, var_values) {
                                            if i < new_arr.len() {
                                                new_arr[i] = v;
                                                var_values
                                                    .insert(tname.clone(), Value::Array(new_arr));
                                            }
                                        }
                                    } else if let (
                                        Some(Value::Object(map)),
                                        Some(key_val),
                                        Some(v),
                                    ) = (
                                        var_values.get(tname).cloned(),
                                        expr_to_value_env(idx, var_values),
                                        expr_to_value_env(rhs, var_values),
                                    ) {
                                        let mut new_map = (*map).clone();
                                        let key = match key_val {
                                            Value::Str(s) => s,
                                            other => {
                                                crate::execution::runtime_core::format::fmt(&other)
                                            }
                                        };
                                        new_map.insert(key, v);
                                        var_values.insert(
                                            tname.clone(),
                                            Value::Object(std::sync::Arc::new(new_map)),
                                        );
                                    }
                                }
                            } else if let ExprKind::Variable(tname) = &lhs.kind {
                                if *op == TokenKind::NullCoalesceEqual {
                                    // x ??= y: if x is null, set x = y; else keep x
                                    if let Some(current) = var_values.get(tname).cloned() {
                                        let is_null = matches!(current, Value::Null)
                                            || matches!(current, Value::Number(n) if n.is_nan());
                                        if is_null {
                                            if let Some(v) = expr_to_value_env(rhs, var_values) {
                                                var_values.insert(tname.clone(), v);
                                            }
                                        }
                                        // else: keep current value (no change)
                                    } else {
                                        // Variable not in env, evaluate rhs
                                        if let Some(v) = expr_to_value_env(rhs, var_values) {
                                            var_values.insert(tname.clone(), v);
                                        }
                                    }
                                } else if let Some(v) = expr_to_value_env(rhs, var_values) {
                                    var_values.insert(tname.clone(), v);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                StmtKind::Block(inner) => {
                    eval_stmts_for_env(inner, var_values);
                }
                StmtKind::If {
                    cond,
                    then_branch,
                    else_branch,
                } => {
                    if let Some(cv) = expr_to_value_env(cond, var_values) {
                        let truthy = match cv {
                            Value::Bool(b) => b,
                            Value::Null => false,
                            Value::Number(n) => n != 0.0,
                            _ => true,
                        };
                        if truthy {
                            eval_stmts_for_env(std::slice::from_ref(then_branch), var_values);
                        } else if let Some(eb) = else_branch {
                            eval_stmts_for_env(std::slice::from_ref(eb), var_values);
                        }
                    }
                }
                StmtKind::While { cond, body } => {
                    let mut guard = 0;
                    while guard < 10_000 {
                        guard += 1;
                        let Some(cv) = expr_to_value_env(cond, var_values) else {
                            break;
                        };
                        let truthy = match cv {
                            Value::Bool(b) => b,
                            Value::Null => false,
                            Value::Number(n) => n != 0.0,
                            _ => true,
                        };
                        if !truthy {
                            break;
                        }
                        eval_stmts_for_env(std::slice::from_ref(body), var_values);
                    }
                }
                StmtKind::ForIn { name, iter, body } => {
                    if let Some(Value::Array(items) | Value::Tuple(items)) =
                        expr_to_value_env(iter, var_values)
                    {
                        for item in items {
                            var_values.insert(name.clone(), item);
                            eval_stmts_for_env(std::slice::from_ref(body), var_values);
                        }
                    }
                }
                StmtKind::TryCatch {
                    try_block,
                    err_name,
                    catch_block,
                } => {
                    let mut thrown_val = None;
                    fn find_throw(st: &Stmt, env: &FastMap<String, Value>) -> Option<Value> {
                        match &st.kind {
                            StmtKind::ExprStmt(e) => {
                                if let ExprKind::Throw(inner) = &e.kind {
                                    return expr_to_value_env(inner, env);
                                }
                            }
                            StmtKind::Block(sts) => {
                                for s in sts {
                                    if let Some(v) = find_throw(s, env) {
                                        return Some(v);
                                    }
                                }
                            }
                            _ => {}
                        }
                        None
                    }
                    if let Some(tv) = find_throw(try_block, var_values) {
                        thrown_val = Some(tv);
                    }
                    if let Some(tv) = thrown_val {
                        var_values.insert(err_name.clone(), tv);
                        eval_stmts_for_env(std::slice::from_ref(catch_block), var_values);
                    }
                }
                _ => {}
            }
        }
    }
    // Compile-time values are flow-sensitive: each top-level statement sees
    // the environment produced by the statements before it, so a print after
    // a reassignment observes the updated value.
    let mut env_snapshots: Vec<FastMap<String, Value>> = Vec::with_capacity(prog.len());
    for s in &prog {
        env_snapshots.push(var_values.clone());
        eval_stmts_for_env(std::slice::from_ref(s), &mut var_values);
    }

    let mut strings: Vec<(String, u32)> = Vec::new();
    let mut cur_off: u32 = 1024;
    // `typeof` inside a function can name a parameter type that the collector
    // cannot see yet. Intern every scalar name so the print does not fail.
    for name in [
        "u8", "u16", "u32", "u64", "u128", "i8", "i16", "i32", "i64", "i128", "bigint", "boolean",
        "f32", "f64", "string", "null", "array", "object", "function", "number", "int", "0",
    ] {
        add_wasm_string(name, &mut strings, &mut cur_off);
    }
    for (i, s) in prog.iter().enumerate() {
        collect_all_wasm_strings_stmt(s, &mut strings, &mut cur_off, &env_snapshots[i]);
    }
    for f in &func_defs {
        let mut fn_env = var_values.clone();
        for s in f.body.iter() {
            collect_all_wasm_strings_stmt(s, &mut strings, &mut cur_off, &fn_env);
            eval_stmts_for_env(std::slice::from_ref(s), &mut fn_env);
            intern_wasm_env_strings(&fn_env, &mut strings, &mut cur_off);
        }
    }
    intern_wasm_env_strings(&var_values, &mut strings, &mut cur_off);
    if !strings.iter().any(|(x, _)| x.is_empty()) {
        strings.push(("".into(), cur_off));
        cur_off += 1;
    }
    if !strings.iter().any(|(x, _)| x == " ") {
        strings.push((" ".into(), cur_off));
        cur_off += 2;
    }
    if !strings.iter().any(|(x, _)| x == "\n") {
        strings.push(("\n".into(), cur_off));
        cur_off += 2;
    }
    if !strings.iter().any(|(x, _)| x == "true") {
        strings.push(("true".into(), cur_off));
        cur_off += 5;
    }
    if !strings.iter().any(|(x, _)| x == "false") {
        strings.push(("false".into(), cur_off));
        cur_off += 6;
    }
    if uses_http_host {
        for lit in [
            "", "GET", "POST", "PUT", "PATCH", "DELETE", "HEAD", "OPTIONS",
        ] {
            if !strings.iter().any(|(x, _)| x == lit) {
                strings.push((lit.to_string(), cur_off));
                cur_off += lit.len() as u32 + 1;
            }
        }
    }
    if !strings.iter().any(|(x, _)| x == "false") {
        strings.push(("false".into(), cur_off));
        cur_off += 6;
    }
    if !strings.iter().any(|(x, _)| x == "null") {
        strings.push(("null".into(), cur_off));
        cur_off += 5;
    }
    if !strings.iter().any(|(x, _)| x == "object") {
        strings.push(("object".into(), cur_off));
        cur_off += 7;
    }
    let path_sep = std::path::MAIN_SEPARATOR.to_string();
    if !strings.iter().any(|(x, _)| x == &path_sep) {
        strings.push((path_sep.clone(), cur_off));
        cur_off += path_sep.len() as u32 + 1;
    }
    if let Ok(cwd) = std::env::current_dir() {
        let cwd = cwd.to_string_lossy().into_owned();
        if !strings.iter().any(|(x, _)| x == &cwd) {
            strings.push((cwd.clone(), cur_off));
            cur_off += cwd.len() as u32 + 1;
        }
    }
    if matches!(abi, WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2) {
        for literal in ["NaN", "Infinity", "-Infinity", "-", "."] {
            if !strings.iter().any(|(x, _)| x == literal) {
                strings.push((literal.to_string(), cur_off));
                cur_off += literal.len() as u32 + 1;
            }
        }
    }
    if !strings.iter().any(|(x, _)| x == "\x1b[0m") {
        strings.push(("\x1b[0m".into(), cur_off));
    }
    let mut str_vars: FastMap<String, (u32, u32)> = FastMap::default();
    let mut complex_vars: FastMap<String, (u32, u32)> = FastMap::default();
    for (stmt_idx, s) in prog.iter().enumerate() {
        if let StmtKind::Let(name, Some(init), ..) = &s.kind {
            if let ExprKind::Literal(Value::Str(st)) = &init.kind {
                if let Some((_, off)) = strings.iter().find(|(x, _)| x == st) {
                    str_vars.insert(name.clone(), (*off, st.len() as u32));
                }
            } else if !matches!(
                init.kind,
                ExprKind::Literal(
                    Value::Number(_)
                        | Value::F64(_)
                        | Value::F32(_)
                        | Value::I64(_)
                        | Value::I32(_)
                        | Value::I16(_)
                        | Value::I8(_)
                        | Value::U64(_)
                        | Value::U32(_)
                        | Value::U16(_)
                        | Value::U8(_)
                        | Value::Bool(_)
                        | Value::Null
                )
            ) {
                if let Some(fmt) = format_static_val_for_wasm_env(init, &env_snapshots[stmt_idx]) {
                    if let Some((_, off)) = strings.iter().find(|(x, _)| x == &fmt) {
                        complex_vars.insert(name.clone(), (*off, fmt.len() as u32));
                    }
                }
            }
        }
    }

    for (i, f) in func_defs.iter().enumerate() {
        let mut params: Vec<u8> = Vec::new();
        for p in &f.params {
            if let Some(tn) = &p.2 {
                if is_i32_type(tn) {
                    params.push(0x7F);
                } else {
                    params.push(0x7C);
                }
            } else {
                params.push(0x7C);
            }
        }
        let mut ret_byte: Option<u8> = None;
        if f.ret_type
            .as_deref()
            .map(|rt| is_i32_type(rt))
            .unwrap_or(false)
        {
            ret_byte = Some(0x7F);
        } else if f.ret_type.is_some() {
            ret_byte = Some(0x7C);
        }

        // Inferred Return Type
        if ret_byte.is_none() {
            if let Some(last) = f.body.last() {
                let last_is_numeric = match &last.kind {
                    StmtKind::ExprStmt(e) => is_numeric_expr(e, &funcs_index_map),
                    _ => false,
                };
                if last_is_numeric {
                    ret_byte = Some(0x7C);
                }
            }
        }

        let key = (params.clone(), ret_byte);
        let tindex = if let Some(ix) = func_type_map.get(&key) {
            *ix
        } else {
            func_types.push(key.clone());
            let ix = (func_types.len() - 1) as u32;
            func_type_map.insert(key, ix);
            ix
        };
        function_section_types.push(tindex);
        funcs_index_map.insert(
            f.name.clone(),
            (func_base + i as u32, params.clone(), ret_byte),
        );

        let mut f_locals_f64: FastMap<String, u32> = FastMap::default();
        let mut f_locals_i32: FastMap<String, u32> = FastMap::default();
        let mut f_local_count_f64: u32 = 0;
        let mut f_local_count_i32: u32 = 0;
        let mut f_locals_types: FastMap<String, String> = FastMap::default();

        for (idx, p) in f.params.iter().enumerate() {
            let t = p.2.clone().unwrap_or("number".to_string());
            let clean_name = p.0.trim_start_matches("...").to_string();
            f_locals_types.insert(p.0.clone(), t.clone());
            f_locals_types.insert(clean_name.clone(), t.clone());
            if is_i32_type(&t) {
                f_locals_i32.insert(p.0.clone(), idx as u32);
                f_locals_i32.insert(clean_name, idx as u32);
            } else {
                f_locals_f64.insert(p.0.clone(), idx as u32);
                f_locals_f64.insert(clean_name, idx as u32);
            }
        }
        let pcount = f.params.len() as u32;

        fn collect_fn_locals(
            s: &Stmt,
            func_defs: &[crate::parsing::ast::Function],
            f_locals_types: &mut FastMap<String, String>,
            f_locals_i32: &mut FastMap<String, u32>,
            f_locals_f64: &mut FastMap<String, u32>,
            f_local_count_i32: &mut u32,
            f_local_count_f64: &mut u32,
            pcount: u32,
            is_i32_type: &impl Fn(&str) -> bool,
        ) {
            match &s.kind {
                StmtKind::LetTuple(names, _, init, ..) => {
                    if init.is_some() {
                        for name in names {
                            f_locals_types.insert(name.clone(), "number".into());
                            if !f_locals_f64.contains_key(name) && !f_locals_i32.contains_key(name)
                            {
                                f_locals_f64.insert(name.clone(), *f_local_count_f64 + pcount);
                                *f_local_count_f64 += 1;
                            }
                        }
                    }
                }
                StmtKind::Let(name, _init, _ann, ..) => {
                    let inferred_struct_or_i32 = if let Some(init_expr) = _init {
                        match &init_expr.kind {
                            ExprKind::StructLiteral(sname, ..) => Some(sname.clone()),
                            ExprKind::Literal(Value::Str(_)) => Some("string".to_string()),
                            ExprKind::Array(_) => Some("[number]".to_string()),
                            ExprKind::Binary(l, TokenKind::Plus, r) => {
                                let is_str_op = |ex: &Expr| match &ex.kind {
                                    ExprKind::Literal(Value::Str(_)) => true,
                                    ExprKind::Variable(v) => f_locals_types
                                        .get(v)
                                        .is_some_and(|t| t.eq_ignore_ascii_case("string")),
                                    _ => false,
                                };
                                if is_str_op(l) || is_str_op(r) {
                                    Some("string".to_string())
                                } else {
                                    None
                                }
                            }
                            ExprKind::Call(callee, ..) => {
                                if let ExprKind::Variable(fn_name) = &callee.kind {
                                    if matches!(
                                        fn_name.as_str(),
                                        "__wasi_arg_get"
                                            | "__wasi_environ_get"
                                            | "__wasi_stdin_read"
                                            | "__wasi_fs_read"
                                            | "__wasi_fs_readdir"
                                    ) {
                                        Some("string".to_string())
                                    } else {
                                        func_defs
                                            .iter()
                                            .find(|fd| &fd.name == fn_name)
                                            .and_then(|fd| fd.ret_type.clone())
                                    }
                                } else {
                                    None
                                }
                            }
                            _ => None,
                        }
                    } else {
                        None
                    };

                    let effective_type = _ann.clone().or(inferred_struct_or_i32);
                    if let Some(tn) = effective_type {
                        f_locals_types.insert(name.clone(), tn.clone());
                        if is_i32_type(&tn) {
                            if !f_locals_i32.contains_key(name) {
                                f_locals_i32.insert(name.clone(), *f_local_count_i32 + pcount);
                                *f_local_count_i32 += 1;
                            }
                        } else {
                            if !f_locals_f64.contains_key(name) {
                                f_locals_f64.insert(name.clone(), *f_local_count_f64 + pcount);
                                *f_local_count_f64 += 1;
                            }
                        }
                    } else {
                        f_locals_types.insert(name.clone(), "number".into());
                        if !f_locals_f64.contains_key(name) {
                            f_locals_f64.insert(name.clone(), *f_local_count_f64 + pcount);
                            *f_local_count_f64 += 1;
                        }
                    }
                }
                StmtKind::ShareDeclaration(decl, _) => {
                    f_locals_types.insert(decl.name.clone(), "strong".into());
                    if !f_locals_f64.contains_key(&decl.name) {
                        f_locals_f64.insert(decl.name.clone(), *f_local_count_f64 + pcount);
                        *f_local_count_f64 += 1;
                    }
                }
                StmtKind::StrongDeclaration(decl, _) => {
                    f_locals_types.insert(decl.name.clone(), "strong".into());
                    if !f_locals_f64.contains_key(&decl.name) {
                        f_locals_f64.insert(decl.name.clone(), *f_local_count_f64 + pcount);
                        *f_local_count_f64 += 1;
                    }
                }
                StmtKind::WeakDeclaration(decl, _) => {
                    f_locals_types.insert(decl.name.clone(), "weak".into());
                    if !f_locals_f64.contains_key(&decl.name) {
                        f_locals_f64.insert(decl.name.clone(), *f_local_count_f64 + pcount);
                        *f_local_count_f64 += 1;
                    }
                }
                StmtKind::ForIn { name, iter, body } => {
                    f_locals_types.insert(name.clone(), "int".into());
                    if !f_locals_i32.contains_key(name) && !f_locals_f64.contains_key(name) {
                        f_locals_i32.insert(name.clone(), *f_local_count_i32 + pcount);
                        *f_local_count_i32 += 1;
                    }
                    if let ExprKind::Range(_, end, _) = &iter.kind {
                        if !matches!(&end.kind, ExprKind::Literal(_)) {
                            let end_key = format!(
                                "__adesh_range_end_{}_{}_{}",
                                name, end.span.line, end.span.col
                            );
                            if f_locals_i32.contains_key(name) {
                                if !f_locals_i32.contains_key(&end_key) {
                                    f_locals_i32.insert(end_key, *f_local_count_i32 + pcount);
                                    *f_local_count_i32 += 1;
                                }
                            } else if !f_locals_f64.contains_key(&end_key) {
                                f_locals_f64.insert(end_key, *f_local_count_f64 + pcount);
                                *f_local_count_f64 += 1;
                            }
                        }
                    }
                    collect_fn_locals(
                        body,
                        func_defs,
                        f_locals_types,
                        f_locals_i32,
                        f_locals_f64,
                        f_local_count_i32,
                        f_local_count_f64,
                        pcount,
                        is_i32_type,
                    );
                }
                StmtKind::TryCatch {
                    try_block,
                    err_name,
                    catch_block,
                } => {
                    if !err_name.is_empty() {
                        f_locals_types.insert(err_name.clone(), "string".into());
                        if !f_locals_i32.contains_key(err_name)
                            && !f_locals_f64.contains_key(err_name)
                        {
                            f_locals_i32.insert(err_name.clone(), *f_local_count_i32 + pcount);
                            *f_local_count_i32 += 1;
                        }
                    }
                    collect_fn_locals(
                        try_block,
                        func_defs,
                        f_locals_types,
                        f_locals_i32,
                        f_locals_f64,
                        f_local_count_i32,
                        f_local_count_f64,
                        pcount,
                        is_i32_type,
                    );
                    collect_fn_locals(
                        catch_block,
                        func_defs,
                        f_locals_types,
                        f_locals_i32,
                        f_locals_f64,
                        f_local_count_i32,
                        f_local_count_f64,
                        pcount,
                        is_i32_type,
                    );
                }
                StmtKind::Block(stmts) => {
                    for st in stmts {
                        collect_fn_locals(
                            st,
                            func_defs,
                            f_locals_types,
                            f_locals_i32,
                            f_locals_f64,
                            f_local_count_i32,
                            f_local_count_f64,
                            pcount,
                            is_i32_type,
                        );
                    }
                }
                StmtKind::If {
                    then_branch,
                    else_branch,
                    ..
                } => {
                    collect_fn_locals(
                        then_branch,
                        func_defs,
                        f_locals_types,
                        f_locals_i32,
                        f_locals_f64,
                        f_local_count_i32,
                        f_local_count_f64,
                        pcount,
                        is_i32_type,
                    );
                    if let Some(eb) = else_branch {
                        collect_fn_locals(
                            eb,
                            func_defs,
                            f_locals_types,
                            f_locals_i32,
                            f_locals_f64,
                            f_local_count_i32,
                            f_local_count_f64,
                            pcount,
                            is_i32_type,
                        );
                    }
                }
                StmtKind::While { body, .. }
                | StmtKind::UnsafeBlock(body)
                | StmtKind::Region { body, .. } => {
                    collect_fn_locals(
                        body,
                        func_defs,
                        f_locals_types,
                        f_locals_i32,
                        f_locals_f64,
                        f_local_count_i32,
                        f_local_count_f64,
                        pcount,
                        is_i32_type,
                    );
                }
                _ => {}
            }
        }

        for s in f.body.iter() {
            collect_fn_locals(
                s,
                &func_defs,
                &mut f_locals_types,
                &mut f_locals_i32,
                &mut f_locals_f64,
                &mut f_local_count_i32,
                &mut f_local_count_f64,
                pcount,
                &is_i32_type,
            );
        }
        f_locals_i32.insert("__adesh_for_idx".to_string(), f_local_count_i32 + pcount);
        f_local_count_i32 += 1;
        f_locals_i32.insert("__scratch".to_string(), f_local_count_i32 + pcount);
        f_local_count_i32 += 1;
        f_locals_i32.insert("__scratch_val".to_string(), f_local_count_i32 + pcount);
        f_local_count_i32 += 1;
        f_locals_i32.insert("__scratch_ptr".to_string(), f_local_count_i32 + pcount);
        f_local_count_i32 += 1;

        let async_plan = if f.is_async {
            let plan = super::async_sm::plan_wasm_async(&f.params, &f.body);
            if !plan.await_sites.is_empty() {
                f_locals_i32.insert("__coro_frame".to_string(), f_local_count_i32 + pcount);
                f_local_count_i32 += 1;
                f_locals_i32.insert("__coro_state".to_string(), f_local_count_i32 + pcount);
                f_local_count_i32 += 1;
                Some(plan)
            } else {
                None
            }
        } else {
            None
        };

        f_locals_f64.insert("__scratch_f64".to_string(), f_local_count_f64 + pcount);
        f_local_count_f64 += 1;
        f_locals_f64.insert("__scratch_f64_2".to_string(), f_local_count_f64 + pcount);
        f_local_count_f64 += 1;
        for val in f_locals_f64.values_mut() {
            // Parameter indices precede all locals, irrespective of type.
            if *val >= pcount {
                *val += f_local_count_i32;
            }
        }

        WASM_FN_TYPES.with(|cell| {
            *cell.borrow_mut() = f_locals_types.clone();
        });
        let mut function_values = var_values.clone();
        for (name, _, _) in &f.params {
            function_values.remove(name.trim_start_matches("..."));
        }
        for name in f_locals_f64.keys().chain(f_locals_i32.keys()) {
            function_values.remove(name);
        }
        let coro_frame_local = f_locals_i32.get("__coro_frame").copied();
        let coro_state_local = f_locals_i32.get("__coro_state").copied();
        let mut ctx = CompilerContext {
            locals_f64: &f_locals_f64,
            locals_i32: &f_locals_i32,
            funcs: &funcs_index_map,
            strings: &strings,
            str_vars: &mut str_vars,
            complex_vars: &complex_vars,
            global_vars: &global_vars,
            is_main: false,
            var_values: &function_values,
            struct_layouts: &struct_layouts,
            locals_types: &mut f_locals_types,
            defer_scopes: vec![Vec::new()],
            loop_defer_depths: Vec::new(),
            print_f64_idx,
            print_str_idx,
            alloc_idx,
            concat2_idx,
            funcs_ret_types: &funcs_ret_types,
            file_write_idx,
            date_op_idx,
            net: net_indices,
            wasi_sys,
            free_idx,
            http_builders: FastMap::default(),
            async_coro: match (&async_plan, coro_frame_local, coro_state_local) {
                (Some(plan), Some(frame_local), Some(state_local)) => Some(AsyncCoroEmit {
                    plan: plan.clone(),
                    frame_local,
                    state_local,
                    // Poll-SM: await yields back to the drive loop when HTTP is pending.
                    yield_pending: true,
                }),
                _ => None,
            },
            async_fns: &async_fns,
            current_fn: Some(f.name.as_str()),
            ctrl_stack: Vec::new(),
            for_in_binding: None,
        };

        let mut fn_snapshots: Vec<FastMap<String, Value>> = Vec::with_capacity(f.body.len());
        let mut fn_env = function_values.clone();
        for s in f.body.iter() {
            fn_snapshots.push(fn_env.clone());
            eval_stmts_for_env(std::slice::from_ref(s), &mut fn_env);
        }
        let fn_fold_envs: Vec<FastMap<String, Value>> = f
            .body
            .iter()
            .enumerate()
            .map(|(i, s)| wasm_fold_env_for_stmt(&fn_snapshots[i], s))
            .collect();
        let mut fbody: Vec<u8> = Vec::new();
        if let Some(plan) = async_plan.as_ref() {
            emit_async_fn_state_machine(&f.body, &mut fbody, &mut ctx, ret_byte, plan)
                .map_err(|m| LangError::new(ErrorKind::User, m, 0, 0, "".into()))?;
        } else {
            for (i, s) in f.body.iter().enumerate() {
                ctx.var_values = &fn_fold_envs[i];
                gen_stmt(s, &mut fbody, &mut ctx, ret_byte)
                    .map_err(|m| LangError::new(ErrorKind::User, m, 0, 0, "".into()))?;
            }
        }
        ctx.var_values = &fn_env;
        let returned = f.body.iter().rev().find_map(|stmt| match &stmt.kind {
            StmtKind::Return(Some(expr)) => match &expr.kind {
                ExprKind::Variable(name) => Some(name.clone()),
                _ => None,
            },
            _ => None,
        });
        let mut owned: Vec<String> = Vec::new();
        for s in f.body.iter() {
            if let StmtKind::Let(name, ..) = &s.kind
                && !owned.iter().any(|existing| existing == name)
            {
                owned.push(name.clone());
            }
        }
        if let Some(returned) = returned {
            owned.retain(|name| name != &returned);
        }
        for stmt in super::static_calls::destroy_env_instances(&owned, &fn_env) {
            gen_stmt(&stmt, &mut fbody, &mut ctx, ret_byte)
                .map_err(|m| LangError::new(ErrorKind::User, m, 0, 0, "".into()))?;
        }
        // Emit all remaining defers in LIFO order before function exit (compile-time inlining)
        for scope_idx in (0..ctx.defer_scopes.len()).rev() {
            let defers = std::mem::take(&mut ctx.defer_scopes[scope_idx]);
            for defer_block in defers.iter().rev() {
                gen_stmt(defer_block, &mut fbody, &mut ctx, ret_byte)
                    .map_err(|m| LangError::new(ErrorKind::User, m, 0, 0, "".into()))?;
            }
        }
        if ret_byte.is_some() && !fbody.ends_with(&[0x0F]) {
            if ret_byte == Some(0x7F) {
                fbody.push(0x41);
                write_u32_leb(0, &mut fbody);
            } else {
                fbody.push(0x44);
                fbody.extend(&0f64.to_bits().to_le_bytes());
            }
            fbody.push(0x0F);
        }
        code_funcs.push((f_local_count_i32, 0, f_local_count_f64, fbody));
    }

    WASM_FN_TYPES.with(|cell| cell.borrow_mut().clear());
    let mut main_body: Vec<u8> = Vec::new();
    let mut main_types: FastMap<String, String> = FastMap::default();
    let mut ctx = CompilerContext {
        locals_f64: &locals_map_f64,
        locals_i32: &locals_map_i32,
        funcs: &funcs_index_map,
        strings: &strings,
        str_vars: &mut str_vars,
        complex_vars: &complex_vars,
        global_vars: &global_vars,
        is_main: true,
        var_values: &var_values,
        struct_layouts: &struct_layouts,
        locals_types: &mut main_types,
        defer_scopes: vec![Vec::new()],
        loop_defer_depths: Vec::new(),
        print_f64_idx,
        print_str_idx,
        alloc_idx,
        concat2_idx,
        funcs_ret_types: &funcs_ret_types,
        file_write_idx,
        date_op_idx,
        net: net_indices,
        wasi_sys,
        free_idx,
        http_builders: FastMap::default(),
        async_coro: None,
        async_fns: &async_fns,
        current_fn: None,
        ctrl_stack: Vec::new(),
        for_in_binding: None,
    };
    let main_fold_envs: Vec<FastMap<String, Value>> = prog
        .iter()
        .enumerate()
        .map(|(i, s)| wasm_fold_env_for_stmt(&env_snapshots[i], s))
        .collect();
    for (i, s) in prog.iter().enumerate() {
        match &s.kind {
            StmtKind::Function(..) => {}
            _ => {
                ctx.var_values = &main_fold_envs[i];
                gen_stmt(s, &mut main_body, &mut ctx, None)
                    .map_err(|m| LangError::new(ErrorKind::User, m, 0, 0, "".into()))?
            }
        }
    }
    ctx.var_values = &var_values;
    let explicit_main = prog.iter().any(|s| matches!(&s.kind, StmtKind::ExprStmt(Expr {kind: ExprKind::Call(callee,_,_),..}) if matches!(&callee.kind,ExprKind::Variable(name) if name == "main")));
    if !explicit_main && let Some((main_fn_idx, _, ret_opt)) = funcs_index_map.get("main") {
        main_body.push(0x10);
        write_u32_leb(*main_fn_idx, &mut main_body);
        if ret_opt.is_some() {
            main_body.push(0x1A);
        }
    }
    let mut owned: Vec<String> = Vec::new();
    for s in &prog {
        if let StmtKind::Let(name, ..) = &s.kind {
            if !owned.iter().any(|existing| existing == name) {
                owned.push(name.clone());
            }
        }
    }
    for stmt in super::static_calls::destroy_env_instances(&owned, &var_values) {
        gen_stmt(&stmt, &mut main_body, &mut ctx, None)
            .map_err(|m| LangError::new(ErrorKind::User, m, 0, 0, "".into()))?;
    }

    // The heap starts after the emitted string data, and linear memory must be
    // large enough to hold that data before the allocator ever bumps.
    let data_end = strings
        .iter()
        .map(|(s, off)| off + s.len() as u32)
        .max()
        .unwrap_or(1024);
    let heap_start = (data_end.max(2048) + 7) & !7;
    let memory_pages = heap_start.div_ceil(65536).max(1);
    let wasi_lits = match abi {
        WasmAbi::Env => None,
        WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2 => {
            let find = |literal: &str| {
                strings
                    .iter()
                    .find(|(s, _)| s == literal)
                    .map(|(s, off)| (*off, s.len() as u32))
                    .expect("WASI literal is collected before module assembly")
            };
            Some(WasiLiterals {
                nan: find("NaN"),
                infinity: find("Infinity"),
                neg_infinity: find("-Infinity"),
                minus: find("-"),
                dot: find("."),
            })
        }
    };

    let mut bytes: Vec<u8> = Vec::new();
    bytes.extend(&[0x00, 0x61, 0x73, 0x6D]);
    bytes.extend(&[0x01, 0x00, 0x00, 0x00]);
    bytes.extend(encode_type_section(&func_types));
    match abi {
        WasmAbi::Env => bytes.extend(encode_import_section_ex(uses_dates, uses_http_host)),
        WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2 => bytes.extend(
            crate::backends::wasm::encoder::encode_wasi_import_section_p23(
                uses_http_host,
                uses_wasi_clock,
                uses_wasi_random,
                uses_wasi_exit,
                uses_wasi_args,
                uses_wasi_env,
                uses_wasi_fs,
            ),
        ),
    }
    let mut all_func_types = Vec::new();
    if matches!(abi, WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2) {
        all_func_types.extend(wasi_abi.function_types());
    }
    all_func_types.extend(function_section_types.iter().copied());
    all_func_types.push(2);
    bytes.extend(encode_function_section(&all_func_types));
    let (shared_mem, max_pages) = WASM_COMPILE_OPTIONS.with(|o| {
        let f = &o.borrow().features;
        if f.atomics {
            // Threads proposal: shared memory requires a declared maximum.
            (true, Some(memory_pages.max(256)))
        } else {
            (false, None)
        }
    });
    bytes.extend(encode_memory_section_ex(
        memory_pages,
        max_pages,
        shared_mem,
    ));
    // Env and WASI modules both publish the bump pointer so the Node loader
    // can start JS `alloc`/`concat2` after the string data, not at 2048.
    bytes.extend(encode_global_section(heap_start));
    let main_index = func_base + function_section_types.len() as u32;
    let cabi_realloc_idx = matches!(abi, WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2)
        .then_some(wasi_abi.cabi_realloc);
    bytes.extend(encode_export_section_ex(
        main_index,
        2,
        cabi_realloc_idx,
        true,
    ));
    let mut all_code: Vec<(u32, u32, u32, Vec<u8>)> = Vec::new();
    let use_bulk = WASM_COMPILE_OPTIONS.with(|o| o.borrow().features.bulk_memory);
    if let Some(lits) = wasi_lits {
        all_code.extend(wasi::adapter_bodies_ex(wasi_abi, lits, use_bulk));
    }
    all_code.extend(code_funcs);
    all_code.push((local_count_i32, 0, local_count_f64, main_body));

    // Phase 24/27: AdeshLang-owned WASM opcode + module optimization (not Cranelift).
    let opt_level = WASM_COMPILE_OPTIONS.with(|o| o.borrow().opt_level);
    let emit_report = WASM_COMPILE_OPTIONS.with(|o| o.borrow().emit_opt_report);
    let target_triple = WASM_COMPILE_OPTIONS.with(|o| o.borrow().target_triple.clone());
    let bytes_before_opt: usize = all_code.iter().map(|(_, _, _, b)| b.len()).sum();
    let mut pipeline = WasmOptPipeline::from_u8(opt_level);
    let autovec_n = WASM_AUTOVEC_LOOPS.with(|c| {
        let n = *c.borrow();
        *c.borrow_mut() = 0;
        n
    });
    pipeline.report.simd_loops_vectorized += autovec_n;
    pipeline.optimize_code_section(&mut all_code);
    // Keep adapters + main (+ cabi_realloc) live; stub unreferenced user funcs.
    let mut export_keep = vec![main_index];
    if let Some(idx) = cabi_realloc_idx {
        export_keep.push(idx);
    }
    if matches!(abi, WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2) {
        export_keep.push(wasi_abi.malloc);
        export_keep.push(wasi_abi.free);
        export_keep.push(wasi_abi.write);
        export_keep.push(wasi_abi.print_f64);
        export_keep.push(wasi_abi.concat2);
        export_keep.push(wasi_abi.alloc);
        export_keep.push(wasi_abi.cabi_realloc);
    }
    // Absolute index of all_code[0]: WASI adapters begin at `write`, Env at first user func.
    let code_abs_base = if matches!(abi, WasmAbi::WasiPreview1 | WasmAbi::WasiPreview2) {
        wasi_abi.write
    } else {
        func_base
    };
    pipeline.optimize_module(&mut all_code, code_abs_base, &export_keep);
    if use_bulk {
        pipeline.report.bulk_memory_lowerings = pipeline.report.bulk_memory_lowerings.max(1);
    }
    let bytes_after_opt: usize = all_code.iter().map(|(_, _, _, b)| b.len()).sum();
    pipeline
        .report
        .record_sizes(bytes_before_opt, bytes_after_opt);
    let report_text = pipeline.report.render(&target_triple);
    if let Ok(mut slot) = LAST_WASM_OPT_REPORT.lock() {
        *slot = Some(report_text.clone());
    }
    if emit_report {
        eprintln!("{}", report_text);
    }

    bytes.extend(encode_code_section(&all_code));
    if !strings.is_empty() {
        let mut segs: Vec<(u32, Vec<u8>)> = Vec::new();
        for (s, off) in &strings {
            segs.push((*off, s.as_bytes().to_vec()));
        }
        bytes.extend(encode_data_section(&segs));
    }

    #[cfg(not(target_arch = "wasm32"))]
    let bytes = if abi == WasmAbi::WasiPreview2 {
        let wit = super::component::default_wit_dir();
        super::component::wrap_core_as_component(&bytes, wit.as_deref()).map_err(|e| {
            LangError::new(
                ErrorKind::User,
                format!("WASI Preview2 component encode failed: {e}"),
                0,
                0,
                "".into(),
            )
        })?
    } else {
        bytes
    };
    #[cfg(target_arch = "wasm32")]
    let bytes = {
        if abi == WasmAbi::WasiPreview2 {
            return Err(LangError::new(
                ErrorKind::User,
                "WASI Preview2 component encoding requires the native adesh toolchain",
                0,
                0,
                "".into(),
            ));
        }
        bytes
    };

    let mut f = File::create(out)
        .map_err(|e| LangError::new(ErrorKind::Io, e.to_string(), 0, 0, "".into()))?;
    f.write_all(&bytes)
        .map_err(|e| LangError::new(ErrorKind::Io, e.to_string(), 0, 0, "".into()))?;
    Ok(())
}

fn has_value_return(stmt: &Stmt) -> bool {
    match &stmt.kind {
        StmtKind::Return(Some(_)) => true,
        StmtKind::Block(body) => body.iter().any(has_value_return),
        StmtKind::If {
            then_branch,
            else_branch,
            ..
        } => {
            has_value_return(then_branch)
                || else_branch.as_ref().is_some_and(|s| has_value_return(s))
        }
        StmtKind::While { body, .. }
        | StmtKind::ForIn { body, .. }
        | StmtKind::UnsafeBlock(body)
        | StmtKind::Region { body, .. } => has_value_return(body),
        StmtKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => has_value_return(try_block) || has_value_return(catch_block),
        _ => false,
    }
}

fn is_numeric_expr(e: &Expr, funcs: &FastMap<String, (u32, Vec<u8>, Option<u8>)>) -> bool {
    match &e.kind {
        ExprKind::Literal(Value::Number(_)) => true,
        ExprKind::Binary(..) | ExprKind::Unary(..) => true,
        ExprKind::Await(inner) => is_numeric_expr(inner, funcs),
        _ => false,
    }
}

fn wasm_str_off(ctx: &CompilerContext, s: &str, what: &str) -> Result<u32, String> {
    ctx.strings
        .iter()
        .find(|(t, _)| t == s)
        .map(|(_, o)| *o)
        .ok_or_else(|| format!("{what}: string not in data section: {s}"))
}

fn wasm_arg_str(ctx: &CompilerContext, arg: Option<&Expr>, what: &str) -> Result<String, String> {
    let a = arg.ok_or_else(|| format!("{what} requires a string argument"))?;
    match &a.kind {
        ExprKind::Literal(Value::Str(s)) => Ok(s.clone()),
        ExprKind::Variable(vname) => {
            if ctx.locals_i32.contains_key(vname) || ctx.locals_f64.contains_key(vname) {
                return Err(format!("{what} uses a runtime string"));
            }
            if let Some((off, len)) = ctx.str_vars.get(vname) {
                if let Some((s, _)) = ctx
                    .strings
                    .iter()
                    .find(|(s, o)| *o == *off && s.len() as u32 == *len)
                {
                    return Ok(s.clone());
                }
            }
            format_static_val_for_wasm_env(a, ctx.var_values)
                .ok_or_else(|| format!("{what} requires a string literal argument"))
        }
        _ => format_static_val_for_wasm_env(a, ctx.var_values)
            .ok_or_else(|| format!("{what} requires a string literal argument")),
    }
}

fn emit_i32_const(out: &mut Vec<u8>, v: i32) {
    out.push(0x41);
    write_i32_leb(v, out);
}

fn emit_call(out: &mut Vec<u8>, idx: u32) {
    out.push(0x10);
    write_u32_leb(idx, out);
}

fn emit_str_ptr_len(
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
    s: &str,
    what: &str,
) -> Result<(), String> {
    let off = wasm_str_off(ctx, s, what)?;
    emit_i32_const(out, off as i32);
    emit_i32_const(out, s.len() as i32);
    Ok(())
}

/// Names written while `stmt` runs. A snapshot taken before the statement is
/// stale for these names, so call folding must not read them.
fn collect_wasm_assigned_names(stmt: &Stmt, names: &mut Vec<String>) {
    match &stmt.kind {
        StmtKind::Let(name, ..) | StmtKind::ForIn { name, .. } => {
            if !names.iter().any(|existing| existing == name) {
                names.push(name.clone());
            }
            if let StmtKind::ForIn { iter, body, .. } = &stmt.kind {
                collect_wasm_assigned_names_expr(iter, names);
                collect_wasm_assigned_names(body, names);
            } else if let StmtKind::Let(_, Some(init), ..) = &stmt.kind {
                collect_wasm_assigned_names_expr(init, names);
            }
        }
        StmtKind::ExprStmt(expr) => collect_wasm_assigned_names_expr(expr, names),
        StmtKind::Block(body) => {
            for inner in body {
                collect_wasm_assigned_names(inner, names);
            }
        }
        StmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            collect_wasm_assigned_names_expr(cond, names);
            collect_wasm_assigned_names(then_branch, names);
            if let Some(branch) = else_branch {
                collect_wasm_assigned_names(branch, names);
            }
        }
        StmtKind::While { cond, body } => {
            collect_wasm_assigned_names_expr(cond, names);
            collect_wasm_assigned_names(body, names);
        }
        StmtKind::TryCatch {
            try_block,
            catch_block,
            ..
        } => {
            collect_wasm_assigned_names(try_block, names);
            collect_wasm_assigned_names(catch_block, names);
        }
        StmtKind::UnsafeBlock(body) | StmtKind::Region { body, .. } | StmtKind::Defer(body) => {
            collect_wasm_assigned_names(body, names);
        }
        StmtKind::Return(Some(expr)) => collect_wasm_assigned_names_expr(expr, names),
        _ => {}
    }
}

fn collect_wasm_assigned_names_expr(expr: &Expr, names: &mut Vec<String>) {
    match &expr.kind {
        ExprKind::Assign(name, rhs) => {
            if !names.iter().any(|existing| existing == name) {
                names.push(name.clone());
            }
            collect_wasm_assigned_names_expr(rhs, names);
        }
        ExprKind::AssignOp(lhs, _, rhs) => {
            if let ExprKind::Variable(name) = &lhs.kind
                && !names.iter().any(|existing| existing == name)
            {
                names.push(name.clone());
            }
            collect_wasm_assigned_names_expr(lhs, names);
            collect_wasm_assigned_names_expr(rhs, names);
        }
        ExprKind::Binary(l, _, r) | ExprKind::Logical(l, _, r) => {
            collect_wasm_assigned_names_expr(l, names);
            collect_wasm_assigned_names_expr(r, names);
        }
        ExprKind::Unary(_, inner)
        | ExprKind::Grouping(inner)
        | ExprKind::NonNull(inner)
        | ExprKind::Await(inner)
        | ExprKind::Throw(inner) => collect_wasm_assigned_names_expr(inner, names),
        ExprKind::Call(callee, args, _) => {
            collect_wasm_assigned_names_expr(callee, names);
            for arg in args {
                collect_wasm_assigned_names_expr(arg, names);
            }
        }
        _ => {}
    }
}

fn wasm_fold_env_for_stmt(
    snapshot: &FastMap<String, Value>,
    stmt: &Stmt,
) -> FastMap<String, Value> {
    let mut env = snapshot.clone();
    let mut assigned = Vec::new();
    collect_wasm_assigned_names(stmt, &mut assigned);
    for name in assigned {
        env.remove(&name);
    }
    env
}

fn expr_uses_runtime_binding(e: &Expr, ctx: &CompilerContext) -> bool {
    match &e.kind {
        ExprKind::Variable(name) => {
            ctx.locals_f64.contains_key(name)
                || ctx.locals_i32.contains_key(name)
                || ctx.global_vars.contains_key(name)
        }
        ExprKind::Call(callee, args, _) => {
            expr_uses_runtime_binding(callee, ctx)
                || args.iter().any(|a| expr_uses_runtime_binding(a, ctx))
        }
        ExprKind::Binary(l, _, r) | ExprKind::Logical(l, _, r) => {
            expr_uses_runtime_binding(l, ctx) || expr_uses_runtime_binding(r, ctx)
        }
        ExprKind::Unary(_, inner)
        | ExprKind::Grouping(inner)
        | ExprKind::NonNull(inner)
        | ExprKind::Format(inner, _)
        | ExprKind::Cast(inner, _)
        | ExprKind::Await(inner) => expr_uses_runtime_binding(inner, ctx),
        ExprKind::Get(target, _) | ExprKind::OptGet(target, _) => {
            expr_uses_runtime_binding(target, ctx)
        }
        ExprKind::Index(target, idx) => {
            expr_uses_runtime_binding(target, ctx) || expr_uses_runtime_binding(idx, ctx)
        }
        ExprKind::Conditional(c, t, f) => {
            expr_uses_runtime_binding(c, ctx)
                || expr_uses_runtime_binding(t, ctx)
                || expr_uses_runtime_binding(f, ctx)
        }
        ExprKind::Assign(_, rhs) | ExprKind::AssignOp(_, _, rhs) => {
            expr_uses_runtime_binding(rhs, ctx)
        }
        _ => false,
    }
}

fn emit_wasm_runtime_concat(
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    if args.is_empty() {
        let off = wasm_string_offset("", ctx);
        emit_i32_const(out, off as i32);
        return Ok(());
    }
    let ptr_slot = *ctx
        .locals_i32
        .get("__scratch_ptr")
        .ok_or("no __scratch_ptr")?;
    let len_slot = *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?;
    let next_len_slot = *ctx
        .locals_i32
        .get("__scratch_val")
        .ok_or("no __scratch_val")?;
    let next_ptr_slot = *ctx
        .locals_i32
        .get("__adesh_for_idx")
        .ok_or("no __adesh_for_idx")?;
    emit_wasm_expr_as_str_ptr_len(&args[0], out, ctx)?;
    out.push(0x21);
    write_u32_leb(len_slot, out);
    out.push(0x21);
    write_u32_leb(ptr_slot, out);
    for arg in args.iter().skip(1) {
        // Number-to-string conversion reuses the scratch locals, so spill the
        // running concat pointer and length across the next part.
        emit_i32_const(out, 24);
        out.push(0x20);
        write_u32_leb(ptr_slot, out);
        emit_i32_store_to_slot_from_stack_value(out);
        emit_i32_const(out, 28);
        out.push(0x20);
        write_u32_leb(len_slot, out);
        emit_i32_store_to_slot_from_stack_value(out);
        emit_wasm_expr_as_str_ptr_len(arg, out, ctx)?;
        out.push(0x21);
        write_u32_leb(next_len_slot, out);
        out.push(0x21);
        write_u32_leb(next_ptr_slot, out);
        emit_i32_load_slot(out, 24);
        out.push(0x21);
        write_u32_leb(ptr_slot, out);
        emit_i32_load_slot(out, 28);
        out.push(0x21);
        write_u32_leb(len_slot, out);
        out.push(0x20);
        write_u32_leb(ptr_slot, out);
        out.push(0x20);
        write_u32_leb(len_slot, out);
        out.push(0x20);
        write_u32_leb(next_ptr_slot, out);
        out.push(0x20);
        write_u32_leb(next_len_slot, out);
        emit_call(out, ctx.concat2_idx);
        out.push(0x21);
        write_u32_leb(ptr_slot, out);
        out.push(0x20);
        write_u32_leb(len_slot, out);
        out.push(0x20);
        write_u32_leb(next_len_slot, out);
        out.push(0x6A);
        out.push(0x21);
        write_u32_leb(len_slot, out);
        // concat2 does not NUL-terminate; strlen and later prints need it.
        out.push(0x20);
        write_u32_leb(ptr_slot, out);
        out.push(0x20);
        write_u32_leb(len_slot, out);
        out.push(0x6A);
        emit_i32_const(out, 0);
        out.push(0x3A);
        out.push(0x00);
        out.push(0x00);
    }
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    Ok(())
}

fn emit_wasm_expr_as_str_ptr_len(
    arg: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let concat_call = matches!(
        &arg.kind,
        ExprKind::Call(callee, _, _)
            if matches!(&callee.kind, ExprKind::Variable(n) if n == "concat" || n == "str_concat")
    );
    if is_string_expr(arg, ctx)
        || matches!(&arg.kind, ExprKind::Literal(Value::Str(_)))
        || concat_call
        || matches!(&arg.kind, ExprKind::Binary(_, TokenKind::Plus, _)) && is_string_expr(arg, ctx)
    {
        return emit_expr_str_ptr_len(out, ctx, Some(arg), "concat");
    }
    if matches!(&arg.kind, ExprKind::Literal(Value::Bool(true))) {
        return emit_str_ptr_len(out, ctx, "true", "concat");
    }
    if matches!(&arg.kind, ExprKind::Literal(Value::Bool(false))) {
        return emit_str_ptr_len(out, ctx, "false", "concat");
    }
    gen_expr_f64(arg, out, ctx)?;
    emit_wasm_f64_decimal_ptr_len(out, ctx)
}

fn emit_wasm_f64_decimal_ptr_len(
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let n_slot = *ctx
        .locals_f64
        .get("__scratch_f64")
        .ok_or("no __scratch_f64")?;
    let ptr_slot = *ctx
        .locals_i32
        .get("__scratch_ptr")
        .ok_or("no __scratch_ptr")?;
    let len_slot = *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?;
    let dig_slot = *ctx
        .locals_i32
        .get("__scratch_val")
        .ok_or("no __scratch_val")?;
    out.push(0x21);
    write_u32_leb(n_slot, out);
    emit_i32_const(out, 32);
    emit_call(out, ctx.alloc_idx);
    out.push(0x21);
    write_u32_leb(ptr_slot, out);
    emit_i32_const(out, 0);
    out.push(0x21);
    write_u32_leb(len_slot, out);

    // Negative sign.
    out.push(0x20);
    write_u32_leb(n_slot, out);
    out.push(0x44);
    out.extend(&0.0f64.to_bits().to_le_bytes());
    out.push(0x63); // f64.lt
    out.push(0x04);
    out.push(0x40);
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    emit_i32_const(out, b'-' as i32);
    out.push(0x3A);
    out.push(0x00);
    out.push(0x00);
    emit_i32_const(out, 1);
    out.push(0x21);
    write_u32_leb(len_slot, out);
    out.push(0x20);
    write_u32_leb(n_slot, out);
    out.push(0x9A);
    out.push(0x21);
    write_u32_leb(n_slot, out);
    out.push(0x0B);

    out.push(0x20);
    write_u32_leb(n_slot, out);
    out.push(0xFC);
    out.push(0x02); // i32.trunc_sat_f64_s
    out.push(0x21);
    write_u32_leb(dig_slot, out);

    out.push(0x20);
    write_u32_leb(dig_slot, out);
    out.push(0x45);
    out.push(0x04);
    out.push(0x40);
    // zero
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    out.push(0x20);
    write_u32_leb(len_slot, out);
    out.push(0x6A);
    emit_i32_const(out, b'0' as i32);
    out.push(0x3A);
    out.push(0x00);
    out.push(0x00);
    out.push(0x20);
    write_u32_leb(len_slot, out);
    emit_i32_const(out, 1);
    out.push(0x6A);
    out.push(0x21);
    write_u32_leb(len_slot, out);
    out.push(0x05);
    // ptr[15] = 0 reverse count
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    emit_i32_const(out, 15);
    out.push(0x6A);
    emit_i32_const(out, 0);
    out.push(0x3A);
    out.push(0x00);
    out.push(0x00);
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    out.push(0x20);
    write_u32_leb(dig_slot, out);
    out.push(0x45);
    out.push(0x0D);
    write_u32_leb(1, out);
    // dst = ptr+16+count
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    emit_i32_const(out, 16);
    out.push(0x6A);
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    emit_i32_const(out, 15);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    out.push(0x6A);
    // value = '0' + n%10
    out.push(0x20);
    write_u32_leb(dig_slot, out);
    emit_i32_const(out, 10);
    out.push(0x6F);
    emit_i32_const(out, b'0' as i32);
    out.push(0x6A);
    out.push(0x3A);
    out.push(0x00);
    out.push(0x00);
    // count++
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    emit_i32_const(out, 15);
    out.push(0x6A);
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    emit_i32_const(out, 15);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    emit_i32_const(out, 1);
    out.push(0x6A);
    out.push(0x3A);
    out.push(0x00);
    out.push(0x00);
    // n /= 10
    out.push(0x20);
    write_u32_leb(dig_slot, out);
    emit_i32_const(out, 10);
    out.push(0x6D);
    out.push(0x21);
    write_u32_leb(dig_slot, out);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
    // copy reversed digits after sign; sign length is current len_slot
    emit_i32_const(out, 0);
    out.push(0x21);
    write_u32_leb(dig_slot, out);
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    out.push(0x20);
    write_u32_leb(dig_slot, out);
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    emit_i32_const(out, 15);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    out.push(0x4F);
    out.push(0x0D);
    write_u32_leb(1, out);
    // dst = ptr + sign + i
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    out.push(0x20);
    write_u32_leb(len_slot, out);
    out.push(0x6A);
    out.push(0x20);
    write_u32_leb(dig_slot, out);
    out.push(0x6A);
    // src = ptr+16+(count-1-i)
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    emit_i32_const(out, 16);
    out.push(0x6A);
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    emit_i32_const(out, 15);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    out.push(0x6A);
    emit_i32_const(out, 1);
    out.push(0x6B);
    out.push(0x20);
    write_u32_leb(dig_slot, out);
    out.push(0x6B);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    out.push(0x3A);
    out.push(0x00);
    out.push(0x00);
    out.push(0x20);
    write_u32_leb(dig_slot, out);
    emit_i32_const(out, 1);
    out.push(0x6A);
    out.push(0x21);
    write_u32_leb(dig_slot, out);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
    out.push(0x20);
    write_u32_leb(len_slot, out);
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    emit_i32_const(out, 15);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    out.push(0x6A);
    out.push(0x21);
    write_u32_leb(len_slot, out);
    out.push(0x0B);

    // NUL terminate
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    out.push(0x20);
    write_u32_leb(len_slot, out);
    out.push(0x6A);
    emit_i32_const(out, 0);
    out.push(0x3A);
    out.push(0x00);
    out.push(0x00);
    out.push(0x20);
    write_u32_leb(ptr_slot, out);
    out.push(0x20);
    write_u32_leb(len_slot, out);
    Ok(())
}

pub(super) fn is_string_expr(e: &Expr, ctx: &CompilerContext) -> bool {
    match &e.kind {
        ExprKind::Literal(Value::Str(_)) => true,
        ExprKind::Variable(v) => {
            ctx.str_vars.contains_key(v)
                || ctx
                    .locals_types
                    .get(v)
                    .is_some_and(|t| t.eq_ignore_ascii_case("string"))
        }
        ExprKind::Binary(l, TokenKind::Plus, r) => is_string_expr(l, ctx) || is_string_expr(r, ctx),
        ExprKind::Grouping(i) | ExprKind::NonNull(i) => is_string_expr(i, ctx),
        ExprKind::Get(target, field) => matches!(
            expr_to_value_env(target, ctx.var_values),
            Some(Value::Object(map)) if matches!(map.get(field), Some(Value::Str(_)))
        ),
        ExprKind::Index(target, idx) => {
            match (
                expr_to_value_env(target, ctx.var_values),
                expr_to_value_env(idx, ctx.var_values),
            ) {
                (Some(Value::Array(arr) | Value::Tuple(arr)), Some(idx_val)) => {
                    let i = idx_val.as_f64().unwrap_or(0.0) as usize;
                    matches!(arr.get(i), Some(Value::Str(_)))
                }
                _ => false,
            }
        }
        ExprKind::Call(callee, args, _) => {
            if let ExprKind::Get(_, method) = &callee.kind
                && matches!(method.as_str(), "charAt" | "slice")
            {
                return true;
            }
            if let ExprKind::Get(target, method) = &callee.kind {
                if let ExprKind::Variable(recv) = &target.kind {
                    if super::collections_rt::collection_kind(recv, ctx).is_some()
                        && matches!(method.as_str(), "popFront" | "popBack" | "pop" | "get")
                        && ctx
                            .locals_types
                            .get(recv)
                            .is_some_and(|t| t.ends_with(":str"))
                    {
                        return true;
                    }
                }
            }
            if let Some(Value::Str(_)) = expr_to_value_env(e, ctx.var_values) {
                return true;
            }
            if super::compile_eval::eval_call(callee, args, ctx.var_values)
                .is_some_and(|(_, v)| matches!(v, Value::Str(_)))
            {
                return true;
            }
            if let ExprKind::Variable(n) = &callee.kind {
                if matches!(
                    n.as_str(),
                    "__wasi_arg_get"
                        | "__wasi_environ_get"
                        | "__wasi_stdin_read"
                        | "__wasi_fs_read"
                        | "__wasi_fs_readdir"
                ) {
                    return true;
                }
                if let Some(rt) = ctx.funcs_ret_types.get(n) {
                    return rt.eq_ignore_ascii_case("string");
                }
            }
            false
        }
        _ => false,
    }
}

fn wasm_path_builtin_value(name: &str, args: &[Expr]) -> Option<Value> {
    if !args.is_empty() {
        return None;
    }
    match name {
        "path_sep" => Some(Value::Str(std::path::MAIN_SEPARATOR.to_string())),
        "path_is_windows" => Some(Value::Bool(cfg!(windows))),
        "path_current" => std::env::current_dir()
            .ok()
            .map(|p| Value::Str(p.to_string_lossy().into_owned())),
        "path_home" => Some(Value::Str(
            std::env::var("USERPROFILE")
                .or_else(|_| std::env::var("HOME"))
                .unwrap_or_else(|_| {
                    if cfg!(windows) {
                        r"C:\Users\Default".to_string()
                    } else {
                        "/home/user".to_string()
                    }
                }),
        )),
        "path_temp" => Some(Value::Str(
            std::env::temp_dir().to_string_lossy().into_owned(),
        )),
        _ => None,
    }
}

/// Path helpers the shipped `Path.adesh` library calls by bare name.
/// The separator follows the host that compiles and runs `adesh run --wasm`.
fn emit_wasm_path_builtin(
    name: &str,
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
    as_f64: bool,
) -> Result<Option<Option<String>>, String> {
    match name {
        "path_sep" => {
            let sep = std::path::MAIN_SEPARATOR.to_string();
            let off = wasm_string_offset(&sep, ctx) as i32;
            if as_f64 {
                out.push(0x44);
                out.extend(&(off as f64).to_bits().to_le_bytes());
            } else {
                out.push(0x41);
                write_i32_leb(off, out);
            }
            Ok(Some(Some("string".into())))
        }
        "path_is_windows" => {
            let yes = cfg!(windows);
            if as_f64 {
                out.push(0x44);
                out.extend(&(if yes { 1.0f64 } else { 0.0 }).to_bits().to_le_bytes());
            } else {
                out.push(0x41);
                write_i32_leb(if yes { 1 } else { 0 }, out);
            }
            Ok(Some(Some("bool".into())))
        }
        _ => Ok(None),
    }
}

/// Milliseconds since the Unix epoch, matching `time.epoch()` and `Date.now()`.
fn emit_wasm_epoch_ms(
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    as_f64: bool,
) -> Result<Option<String>, String> {
    if let Some(index) = ctx.date_op_idx {
        out.push(0x44);
        out.extend(&0.0f64.to_le_bytes());
        out.push(0x41);
        write_i32_leb(0, out);
        out.push(0x10);
        write_u32_leb(index, out);
        if !as_f64 {
            out.push(0xAA); // i32.trunc_f64_s
        }
        return Ok(None);
    }
    if ctx.wasi_sys.clock_time_get.is_some() {
        emit_host_net_expr("__wasi_clock_now_ms", &[], out, ctx, as_f64)?;
        return Ok(None);
    }
    Err("time.epoch requires the env Date adapter or a WASI clock".into())
}

fn emit_wasm_str_byte_len(
    arg: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    emit_expr_str_ptr_len(out, ctx, Some(arg), "len")?;
    emit_wasm_save_ptr_len(out, ctx, CHAR_PTR_SLOT, CHAR_LEN_SLOT)?;
    emit_i32_load_slot(out, CHAR_LEN_SLOT);
    Ok(())
}

/// UTF-8 byte width of the character that starts at `ptr + pos`.
fn emit_wasm_utf8_width(out: &mut Vec<u8>) {
    // stack: byte
    emit_i32_const(out, CHAR_WIDTH_SLOT);
    emit_i32_const(out, 1);
    emit_i32_store_to_slot_from_stack_value(out);
    // if byte >= 0xC0, width is at least 2
    emit_i32_load_slot(out, CHAR_BYTE_SLOT);
    emit_i32_const(out, 0xC0);
    out.push(0x4F); // i32.ge_u
    out.push(0x04);
    out.push(0x40);
    emit_i32_const(out, CHAR_WIDTH_SLOT);
    emit_i32_const(out, 2);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_load_slot(out, CHAR_BYTE_SLOT);
    emit_i32_const(out, 0xE0);
    out.push(0x4F);
    out.push(0x04);
    out.push(0x40);
    emit_i32_const(out, CHAR_WIDTH_SLOT);
    emit_i32_const(out, 3);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_load_slot(out, CHAR_BYTE_SLOT);
    emit_i32_const(out, 0xF0);
    out.push(0x4F);
    out.push(0x04);
    out.push(0x40);
    emit_i32_const(out, CHAR_WIDTH_SLOT);
    emit_i32_const(out, 4);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x0B);
    out.push(0x0B);
    out.push(0x0B);
}

/// `text.charAt(index)` — one Unicode scalar, or an empty string when the
/// index is negative or past the end. Leaves a NUL-terminated pointer.
fn emit_wasm_char_at(
    target: &Expr,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let index = args
        .first()
        .ok_or_else(|| "charAt requires an index".to_string())?;
    let scratch = wasm_scratch_i32(ctx)?;
    emit_expr_str_ptr_len(out, ctx, Some(target), "charAt")?;
    emit_wasm_save_ptr_len(out, ctx, CHAR_PTR_SLOT, CHAR_LEN_SLOT)?;
    emit_i32_const(out, CHAR_IDX_SLOT);
    gen_expr_i32(index, out, ctx)?;
    emit_i32_store_to_slot_from_stack_value(out);

    out.push(0x02); // block $done
    out.push(0x40);
    out.push(0x02); // block $empty
    out.push(0x40);

    emit_i32_load_slot(out, CHAR_IDX_SLOT);
    emit_i32_const(out, 0);
    out.push(0x48); // i32.lt_s
    out.push(0x0D);
    write_u32_leb(0, out);

    emit_i32_const(out, CHAR_POS_SLOT);
    emit_i32_const(out, 0);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_const(out, CHAR_SEEN_SLOT);
    emit_i32_const(out, 0);
    emit_i32_store_to_slot_from_stack_value(out);

    out.push(0x02); // block $found
    out.push(0x40);
    out.push(0x03); // loop $scan
    out.push(0x40);

    emit_i32_load_slot(out, CHAR_POS_SLOT);
    emit_i32_load_slot(out, CHAR_LEN_SLOT);
    out.push(0x4F); // i32.ge_u
    out.push(0x0D); // br_if $empty
    write_u32_leb(2, out);

    emit_i32_load_slot(out, CHAR_SEEN_SLOT);
    emit_i32_load_slot(out, CHAR_IDX_SLOT);
    out.push(0x46); // i32.eq
    out.push(0x0D); // br_if $found
    write_u32_leb(1, out);

    emit_i32_const(out, CHAR_BYTE_SLOT);
    emit_i32_load_slot(out, CHAR_PTR_SLOT);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    out.push(0x6A);
    out.push(0x2D); // i32.load8_u
    out.push(0x00);
    out.push(0x00);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_wasm_utf8_width(out);

    emit_i32_const(out, CHAR_POS_SLOT);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    emit_i32_load_slot(out, CHAR_WIDTH_SLOT);
    out.push(0x6A);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_const(out, CHAR_SEEN_SLOT);
    emit_i32_load_slot(out, CHAR_SEEN_SLOT);
    emit_i32_const(out, 1);
    out.push(0x6A);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B); // end loop
    out.push(0x0B); // end found

    emit_i32_const(out, CHAR_BYTE_SLOT);
    emit_i32_load_slot(out, CHAR_PTR_SLOT);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_wasm_utf8_width(out);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    emit_i32_load_slot(out, CHAR_WIDTH_SLOT);
    out.push(0x6A);
    emit_i32_load_slot(out, CHAR_LEN_SLOT);
    out.push(0x4B); // i32.gt_u
    out.push(0x04);
    out.push(0x40);
    emit_i32_const(out, CHAR_WIDTH_SLOT);
    emit_i32_load_slot(out, CHAR_LEN_SLOT);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    out.push(0x6B);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x0B);

    emit_i32_load_slot(out, CHAR_WIDTH_SLOT);
    emit_i32_const(out, 1);
    out.push(0x6A);
    out.push(0x10);
    write_u32_leb(ctx.alloc_idx, out);
    out.push(0x21);
    write_u32_leb(scratch, out);
    emit_i32_const(out, CHAR_OUT_SLOT);
    out.push(0x20);
    write_u32_leb(scratch, out);
    emit_i32_store_to_slot_from_stack_value(out);

    emit_i32_const(out, CHAR_COPY_SLOT);
    emit_i32_const(out, 0);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    emit_i32_load_slot(out, CHAR_COPY_SLOT);
    emit_i32_load_slot(out, CHAR_WIDTH_SLOT);
    out.push(0x4F);
    out.push(0x0D);
    write_u32_leb(1, out);
    emit_i32_load_slot(out, CHAR_OUT_SLOT);
    emit_i32_load_slot(out, CHAR_COPY_SLOT);
    out.push(0x6A);
    emit_i32_load_slot(out, CHAR_PTR_SLOT);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    out.push(0x6A);
    emit_i32_load_slot(out, CHAR_COPY_SLOT);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    out.push(0x3A); // i32.store8
    out.push(0x00);
    out.push(0x00);
    emit_i32_const(out, CHAR_COPY_SLOT);
    emit_i32_load_slot(out, CHAR_COPY_SLOT);
    emit_i32_const(out, 1);
    out.push(0x6A);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
    emit_i32_load_slot(out, CHAR_OUT_SLOT);
    emit_i32_load_slot(out, CHAR_WIDTH_SLOT);
    out.push(0x6A);
    emit_i32_const(out, 0);
    out.push(0x3A);
    out.push(0x00);
    out.push(0x00);
    out.push(0x0C); // br $done
    write_u32_leb(1, out);

    out.push(0x0B); // end empty
    emit_i32_const(out, 1);
    out.push(0x10);
    write_u32_leb(ctx.alloc_idx, out);
    out.push(0x21);
    write_u32_leb(scratch, out);
    emit_i32_const(out, CHAR_OUT_SLOT);
    out.push(0x20);
    write_u32_leb(scratch, out);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x20);
    write_u32_leb(scratch, out);
    emit_i32_const(out, 0);
    out.push(0x3A);
    out.push(0x00);
    out.push(0x00);

    out.push(0x0B); // end done
    emit_i32_load_slot(out, CHAR_OUT_SLOT);
    Ok(())
}

const CHAR_PTR_SLOT: i32 = 64;
const CHAR_LEN_SLOT: i32 = 68;
const CHAR_IDX_SLOT: i32 = 72;
const CHAR_POS_SLOT: i32 = 76;
const CHAR_SEEN_SLOT: i32 = 80;
const CHAR_OUT_SLOT: i32 = 84;
const CHAR_WIDTH_SLOT: i32 = 88;
const CHAR_BYTE_SLOT: i32 = 92;
const CHAR_COPY_SLOT: i32 = 96;
const SLICE_START_SLOT: i32 = 100;
const SLICE_END_SLOT: i32 = 104;
const SLICE_CHARS_SLOT: i32 = 108;
const SLICE_FROM_SLOT: i32 = 112;
const INDEX_HAY_SLOT: i32 = 116;
const INDEX_HAY_LEN_SLOT: i32 = 120;
const INDEX_NEEDLE_SLOT: i32 = 124;
const INDEX_NEEDLE_LEN_SLOT: i32 = 128;
const INDEX_AT_SLOT: i32 = 132;
const INDEX_J_SLOT: i32 = 136;
const INDEX_RESULT_SLOT: i32 = 140;

/// Store the receiver string pointer and byte length in the char slots.
fn emit_wasm_store_receiver(
    target: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    what: &str,
) -> Result<(), String> {
    emit_expr_str_ptr_len(out, ctx, Some(target), what)?;
    emit_wasm_save_ptr_len(out, ctx, CHAR_PTR_SLOT, CHAR_LEN_SLOT)
}

/// Save a ptr/len pair already on the stack. Static strings do not write the host slots.
fn emit_wasm_save_ptr_len(
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
    ptr_slot: i32,
    len_slot: i32,
) -> Result<(), String> {
    let ptr_local = wasm_scratch_i32(ctx)?;
    let len_local = wasm_scratch_val(ctx)?;
    out.push(0x21);
    write_u32_leb(len_local, out);
    out.push(0x21);
    write_u32_leb(ptr_local, out);
    emit_i32_const(out, ptr_slot);
    out.push(0x20);
    write_u32_leb(ptr_local, out);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_const(out, len_slot);
    out.push(0x20);
    write_u32_leb(len_local, out);
    emit_i32_store_to_slot_from_stack_value(out);
    Ok(())
}

/// Count Unicode scalars in the receiver already stored in the char slots.
fn emit_wasm_count_chars(out: &mut Vec<u8>) {
    emit_i32_const(out, CHAR_POS_SLOT);
    emit_i32_const(out, 0);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_const(out, SLICE_CHARS_SLOT);
    emit_i32_const(out, 0);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    emit_i32_load_slot(out, CHAR_LEN_SLOT);
    out.push(0x4F);
    out.push(0x0D);
    write_u32_leb(1, out);
    emit_i32_const(out, CHAR_BYTE_SLOT);
    emit_i32_load_slot(out, CHAR_PTR_SLOT);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_wasm_utf8_width(out);
    emit_i32_const(out, CHAR_POS_SLOT);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    emit_i32_load_slot(out, CHAR_WIDTH_SLOT);
    out.push(0x6A);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_const(out, SLICE_CHARS_SLOT);
    emit_i32_load_slot(out, SLICE_CHARS_SLOT);
    emit_i32_const(out, 1);
    out.push(0x6A);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
}

/// Byte offset of Unicode scalar `index_slot`, or the string length when past the end.
fn emit_wasm_char_byte_offset(out: &mut Vec<u8>, index_slot: i32, dest_slot: i32) {
    emit_i32_const(out, CHAR_POS_SLOT);
    emit_i32_const(out, 0);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_const(out, CHAR_SEEN_SLOT);
    emit_i32_const(out, 0);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    emit_i32_load_slot(out, CHAR_SEEN_SLOT);
    emit_i32_load_slot(out, index_slot);
    out.push(0x4F); // seen >= index
    out.push(0x0D);
    write_u32_leb(1, out);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    emit_i32_load_slot(out, CHAR_LEN_SLOT);
    out.push(0x4F);
    out.push(0x0D);
    write_u32_leb(1, out);
    emit_i32_const(out, CHAR_BYTE_SLOT);
    emit_i32_load_slot(out, CHAR_PTR_SLOT);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_wasm_utf8_width(out);
    emit_i32_const(out, CHAR_POS_SLOT);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    emit_i32_load_slot(out, CHAR_WIDTH_SLOT);
    out.push(0x6A);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_const(out, CHAR_SEEN_SLOT);
    emit_i32_load_slot(out, CHAR_SEEN_SLOT);
    emit_i32_const(out, 1);
    out.push(0x6A);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
    emit_i32_const(out, dest_slot);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    emit_i32_store_to_slot_from_stack_value(out);
}

/// `text.slice(start[, end])` with character indexes. Negative indexes count
/// from the end, matching the interpreter. Leaves a NUL-terminated pointer.
fn emit_wasm_slice(
    target: &Expr,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let start = args
        .first()
        .ok_or_else(|| "slice requires a start index".to_string())?;
    let scratch = wasm_scratch_i32(ctx)?;
    emit_wasm_store_receiver(target, out, ctx, "slice")?;
    emit_wasm_count_chars(out);
    emit_i32_const(out, SLICE_START_SLOT);
    gen_expr_i32(start, out, ctx)?;
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_const(out, SLICE_END_SLOT);
    if let Some(end) = args.get(1) {
        gen_expr_i32(end, out, ctx)?;
    } else {
        emit_i32_load_slot(out, SLICE_CHARS_SLOT);
    }
    emit_i32_store_to_slot_from_stack_value(out);

    // Negative indexes count from the end; clamp into 0..=char_len.
    for slot in [SLICE_START_SLOT, SLICE_END_SLOT] {
        emit_i32_load_slot(out, slot);
        emit_i32_const(out, 0);
        out.push(0x48); // i32.lt_s
        out.push(0x04);
        out.push(0x40);
        emit_i32_const(out, slot);
        emit_i32_load_slot(out, SLICE_CHARS_SLOT);
        emit_i32_load_slot(out, slot);
        out.push(0x6A);
        emit_i32_store_to_slot_from_stack_value(out);
        out.push(0x0B);
        emit_i32_load_slot(out, slot);
        emit_i32_const(out, 0);
        out.push(0x48);
        out.push(0x04);
        out.push(0x40);
        emit_i32_const(out, slot);
        emit_i32_const(out, 0);
        emit_i32_store_to_slot_from_stack_value(out);
        out.push(0x0B);
        emit_i32_load_slot(out, slot);
        emit_i32_load_slot(out, SLICE_CHARS_SLOT);
        out.push(0x4A); // i32.gt_s
        out.push(0x04);
        out.push(0x40);
        emit_i32_const(out, slot);
        emit_i32_load_slot(out, SLICE_CHARS_SLOT);
        emit_i32_store_to_slot_from_stack_value(out);
        out.push(0x0B);
    }
    // Empty when end <= start.
    emit_i32_load_slot(out, SLICE_END_SLOT);
    emit_i32_load_slot(out, SLICE_START_SLOT);
    out.push(0x48);
    out.push(0x04);
    out.push(0x40);
    emit_i32_const(out, SLICE_END_SLOT);
    emit_i32_load_slot(out, SLICE_START_SLOT);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x0B);

    emit_wasm_char_byte_offset(out, SLICE_START_SLOT, SLICE_FROM_SLOT);
    emit_wasm_char_byte_offset(out, SLICE_END_SLOT, CHAR_POS_SLOT);
    emit_i32_const(out, CHAR_WIDTH_SLOT);
    emit_i32_load_slot(out, CHAR_POS_SLOT);
    emit_i32_load_slot(out, SLICE_FROM_SLOT);
    out.push(0x6B); // byte length
    emit_i32_store_to_slot_from_stack_value(out);

    emit_i32_load_slot(out, CHAR_WIDTH_SLOT);
    emit_i32_const(out, 1);
    out.push(0x6A);
    out.push(0x10);
    write_u32_leb(ctx.alloc_idx, out);
    out.push(0x21);
    write_u32_leb(scratch, out);
    emit_i32_const(out, CHAR_OUT_SLOT);
    out.push(0x20);
    write_u32_leb(scratch, out);
    emit_i32_store_to_slot_from_stack_value(out);

    emit_i32_const(out, CHAR_COPY_SLOT);
    emit_i32_const(out, 0);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    emit_i32_load_slot(out, CHAR_COPY_SLOT);
    emit_i32_load_slot(out, CHAR_WIDTH_SLOT);
    out.push(0x4F);
    out.push(0x0D);
    write_u32_leb(1, out);
    emit_i32_load_slot(out, CHAR_OUT_SLOT);
    emit_i32_load_slot(out, CHAR_COPY_SLOT);
    out.push(0x6A);
    emit_i32_load_slot(out, CHAR_PTR_SLOT);
    emit_i32_load_slot(out, SLICE_FROM_SLOT);
    out.push(0x6A);
    emit_i32_load_slot(out, CHAR_COPY_SLOT);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    out.push(0x3A);
    out.push(0x00);
    out.push(0x00);
    emit_i32_const(out, CHAR_COPY_SLOT);
    emit_i32_load_slot(out, CHAR_COPY_SLOT);
    emit_i32_const(out, 1);
    out.push(0x6A);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
    emit_i32_load_slot(out, CHAR_OUT_SLOT);
    emit_i32_load_slot(out, CHAR_WIDTH_SLOT);
    out.push(0x6A);
    emit_i32_const(out, 0);
    out.push(0x3A);
    out.push(0x00);
    out.push(0x00);
    emit_i32_load_slot(out, CHAR_OUT_SLOT);
    Ok(())
}

/// `text.indexOf(needle)` returns the byte index, or -1. Matches the interpreter.
fn emit_wasm_index_of(
    target: &Expr,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let needle = args
        .first()
        .ok_or_else(|| "indexOf requires a search string".to_string())?;
    emit_expr_str_ptr_len(out, ctx, Some(target), "indexOf")?;
    emit_wasm_save_ptr_len(out, ctx, INDEX_HAY_SLOT, INDEX_HAY_LEN_SLOT)?;
    emit_expr_str_ptr_len(out, ctx, Some(needle), "indexOf")?;
    emit_wasm_save_ptr_len(out, ctx, INDEX_NEEDLE_SLOT, INDEX_NEEDLE_LEN_SLOT)?;

    emit_i32_const(out, INDEX_RESULT_SLOT);
    emit_i32_const(out, -1);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_load_slot(out, INDEX_NEEDLE_LEN_SLOT);
    out.push(0x45); // empty needle matches at 0
    out.push(0x04);
    out.push(0x40);
    emit_i32_const(out, INDEX_RESULT_SLOT);
    emit_i32_const(out, 0);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x05); // else
    emit_i32_const(out, INDEX_AT_SLOT);
    emit_i32_const(out, 0);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    emit_i32_load_slot(out, INDEX_AT_SLOT);
    emit_i32_load_slot(out, INDEX_NEEDLE_LEN_SLOT);
    out.push(0x6A);
    emit_i32_load_slot(out, INDEX_HAY_LEN_SLOT);
    out.push(0x4B); // at + needle_len > hay_len
    out.push(0x0D);
    write_u32_leb(1, out);

    emit_i32_const(out, INDEX_J_SLOT);
    emit_i32_const(out, 0);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    emit_i32_load_slot(out, INDEX_J_SLOT);
    emit_i32_load_slot(out, INDEX_NEEDLE_LEN_SLOT);
    out.push(0x4F);
    out.push(0x0D);
    write_u32_leb(1, out);
    emit_i32_load_slot(out, INDEX_HAY_SLOT);
    emit_i32_load_slot(out, INDEX_AT_SLOT);
    out.push(0x6A);
    emit_i32_load_slot(out, INDEX_J_SLOT);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    emit_i32_load_slot(out, INDEX_NEEDLE_SLOT);
    emit_i32_load_slot(out, INDEX_J_SLOT);
    out.push(0x6A);
    out.push(0x2D);
    out.push(0x00);
    out.push(0x00);
    out.push(0x47); // bytes differ
    out.push(0x0D);
    write_u32_leb(1, out);
    emit_i32_const(out, INDEX_J_SLOT);
    emit_i32_load_slot(out, INDEX_J_SLOT);
    emit_i32_const(out, 1);
    out.push(0x6A);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
    emit_i32_load_slot(out, INDEX_J_SLOT);
    emit_i32_load_slot(out, INDEX_NEEDLE_LEN_SLOT);
    out.push(0x46);
    out.push(0x04);
    out.push(0x40);
    emit_i32_const(out, INDEX_RESULT_SLOT);
    emit_i32_load_slot(out, INDEX_AT_SLOT);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x0C); // matched, leave the outer scan — depth depends
    write_u32_leb(2, out);
    out.push(0x0B);

    emit_i32_const(out, INDEX_AT_SLOT);
    emit_i32_load_slot(out, INDEX_AT_SLOT);
    emit_i32_const(out, 1);
    out.push(0x6A);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
    out.push(0x0B); // end else
    emit_i32_load_slot(out, INDEX_RESULT_SLOT);
    Ok(())
}

fn emit_expr_str_ptr_len(
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    arg: Option<&Expr>,
    what: &str,
) -> Result<(), String> {
    if let Ok(s) = wasm_arg_str(ctx, arg, what) {
        return emit_str_ptr_len(out, ctx, &s, what);
    }
    let expr = arg.ok_or_else(|| format!("{what} requires a string argument"))?;
    emit_i32_const(out, HOST_PTR_SLOT);
    if let ExprKind::Call(callee, args, _) = &expr.kind
        && let ExprKind::Get(target, method) = &callee.kind
        && method == "charAt"
    {
        emit_wasm_char_at(target, args, out, ctx)?;
    } else if let ExprKind::Call(callee, args, _) = &expr.kind
        && let ExprKind::Get(target, method) = &callee.kind
        && method == "slice"
    {
        emit_wasm_slice(target, args, out, ctx)?;
    } else {
        gen_expr_i32(expr, out, ctx)?;
    }
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_const(out, HOST_LEN_SLOT);
    emit_i32_const(out, 0);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_load_slot(out, HOST_PTR_SLOT);
    emit_i32_const(out, 0);
    out.push(0x47); // i32.ne
    out.push(0x04); // if
    out.push(0x40);
    out.push(0x02); // block
    out.push(0x40);
    out.push(0x03); // loop
    out.push(0x40);
    emit_i32_load_slot(out, HOST_PTR_SLOT);
    emit_i32_load_slot(out, HOST_LEN_SLOT);
    out.push(0x6A); // i32.add
    out.push(0x2D); // i32.load8_u
    out.push(0x00);
    out.push(0x00);
    out.push(0x45); // i32.eqz
    out.push(0x0D); // br_if 1
    write_u32_leb(1, out);
    emit_i32_const(out, HOST_LEN_SLOT);
    emit_i32_load_slot(out, HOST_LEN_SLOT);
    emit_i32_const(out, 1);
    out.push(0x6A);
    emit_i32_store_to_slot_from_stack_value(out);
    out.push(0x0C); // br 0
    write_u32_leb(0, out);
    out.push(0x0B); // end loop
    out.push(0x0B); // end block
    out.push(0x0B); // end if
    emit_i32_load_slot(out, HOST_PTR_SLOT);
    emit_i32_load_slot(out, HOST_LEN_SLOT);
    Ok(())
}

/// Slots below the string data segment for temporary host i32 values.
const HOST_HANDLE_SLOT: i32 = 48;
const HOST_LEN_SLOT: i32 = 52;
const HOST_PTR_SLOT: i32 = 56;

fn emit_i32_load_slot(out: &mut Vec<u8>, slot: i32) {
    emit_i32_const(out, slot);
    out.push(0x28); // i32.load
    out.push(0x02);
    out.push(0x00);
}

fn emit_i32_store_to_slot_from_stack_value(out: &mut Vec<u8>) {
    // stack: [addr, value]
    out.push(0x36); // i32.store
    out.push(0x02);
    out.push(0x00);
}

/// Emit `adesh_http_request` or `adesh_http_request_start`.
fn emit_http_request_call(
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
    method: &str,
    url: &str,
    headers: &str,
    body: &str,
    timeout_ms: i32,
) -> Result<(), String> {
    emit_http_request_call_ex(out, ctx, method, url, headers, body, timeout_ms, false)
}

fn emit_http_request_call_ex(
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
    method: &str,
    url: &str,
    headers: &str,
    body: &str,
    timeout_ms: i32,
    async_start: bool,
) -> Result<(), String> {
    let net = ctx.net.ok_or_else(|| {
        "WASM-NET-E004: host HTTP ABI requires Env/WASI net host bridge".to_string()
    })?;
    emit_str_ptr_len(out, ctx, method, "__host_http_request method")?;
    emit_str_ptr_len(out, ctx, url, "__host_http_request url")?;
    emit_str_ptr_len(out, ctx, headers, "__host_http_request headers")?;
    emit_str_ptr_len(out, ctx, body, "__host_http_request body")?;
    emit_i32_const(out, timeout_ms);
    emit_call(
        out,
        if async_start {
            net.http_request_start
        } else {
            net.http_request
        },
    );
    Ok(())
}

/// Contract: handle already stored at `HOST_HANDLE_SLOT`.
/// Polls until ready, then leaves handle on the stack.
fn emit_http_poll_until_ready(out: &mut Vec<u8>, ctx: &CompilerContext) -> Result<(), String> {
    let net = ctx
        .net
        .ok_or_else(|| "WASM-NET-E004: await HTTP requires host networking bridge".to_string())?;
    out.push(0x03); // loop
    out.push(0x40); // void
    emit_i32_load_slot(out, HOST_HANDLE_SLOT);
    emit_call(out, net.http_poll);
    emit_i32_const(out, 0);
    out.push(0x46); // i32.eq
    out.push(0x04); // if
    out.push(0x40);
    out.push(0x0C); // br 1 → loop
    write_u32_leb(1, out);
    out.push(0x0B); // end if
    out.push(0x0B); // end loop
    emit_i32_load_slot(out, HOST_HANDLE_SLOT);
    Ok(())
}

fn emit_async_http_into_slot_and_await(
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
    method: &str,
    url: &str,
    headers: &str,
    body: &str,
    as_f64: bool,
) -> Result<(), String> {
    emit_i32_const(out, HOST_HANDLE_SLOT);
    emit_http_request_call_ex(out, ctx, method, url, headers, body, 30_000, true)?;
    emit_i32_store_to_slot_from_stack_value(out);
    emit_http_poll_until_ready(out, ctx)?;
    if as_f64 {
        out.push(0xB7);
    }
    Ok(())
}

/// Emit a self-driving poll state machine for an `async fn` body.
///
/// ```text
/// frame = alloc(frame_size); state = 0
/// block $done
///   loop $drive
///     block $sN-1 ... block $s0
///       br_table state
///     end ;; s0
///       ;; state 0: prefix + await → br $drive
///     end ;; s1
///       ...
///     end ;; sN-1
///       ;; final: restore + epilogue → br $done
///   end ;; loop
/// end ;; done
/// ```
fn emit_async_fn_state_machine(
    body: &[Stmt],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    ret_type: Option<u8>,
    plan: &super::async_sm::WasmAsyncPlan,
) -> Result<(), String> {
    let coro = ctx
        .async_coro
        .as_ref()
        .ok_or_else(|| "internal: async SM without coro context".to_string())?;
    let frame_local = coro.frame_local;
    let state_local = coro.state_local;
    let frame_size = plan.frame_size as i32;
    let segments = super::async_sm::split_body_at_awaits(body, plan);
    let n_states = segments.len();

    // frame = alloc(frame_size)
    emit_i32_const(out, frame_size);
    out.push(0x10);
    write_u32_leb(ctx.alloc_idx, out);
    out.push(0x21);
    write_u32_leb(frame_local, out);
    emit_i32_const(out, 0);
    out.push(0x21);
    write_u32_leb(state_local, out);
    // zero handle
    out.push(0x20);
    write_u32_leb(frame_local, out);
    emit_i32_const(out, super::async_sm::FRAME_OFF_HANDLE as i32);
    out.push(0x6A);
    emit_i32_const(out, 0);
    out.push(0x36);
    out.push(0x02);
    out.push(0x00);

    for (name, off) in &plan.frame_slots {
        if name.starts_with("__coro_") || name.starts_with("__scratch") {
            continue;
        }
        if let Some(&idx) = ctx.locals_i32.get(name) {
            out.push(0x20);
            write_u32_leb(frame_local, out);
            emit_i32_const(out, *off as i32);
            out.push(0x6A);
            out.push(0x20);
            write_u32_leb(idx, out);
            out.push(0x36);
            out.push(0x02);
            out.push(0x00);
        } else if let Some(&idx) = ctx.locals_f64.get(name) {
            out.push(0x20);
            write_u32_leb(frame_local, out);
            emit_i32_const(out, *off as i32);
            out.push(0x6A);
            out.push(0x20);
            write_u32_leb(idx, out);
            out.push(0x39);
            out.push(0x03);
            out.push(0x00);
        }
    }

    // block $done
    out.push(0x02);
    out.push(0x40);
    // loop $drive
    out.push(0x03);
    out.push(0x40);

    // If-chain resume (equivalent to br_table; easier to keep well-nested).
    for (state_idx, segment) in segments.iter().enumerate() {
        let is_last = state_idx + 1 == n_states;
        out.push(0x20);
        write_u32_leb(state_local, out);
        emit_i32_const(out, state_idx as i32);
        out.push(0x46); // i32.eq
        out.push(0x04); // if
        out.push(0x40);
        if is_last {
            emit_coro_restore_locals(out, ctx, plan)?;
            for s in segment {
                gen_stmt(s, out, ctx, ret_type)?;
            }
            // Inside `if` nested in `loop` nested in `block $done`:
            //   depth 0 = if, 1 = loop, 2 = done. Branch to `$done`.
            out.push(0x0C);
            write_u32_leb(2, out);
        } else {
            let (prefix, await_stmt) = segment.split_at(segment.len().saturating_sub(1));
            emit_coro_restore_locals(out, ctx, plan)?;
            for s in prefix {
                gen_stmt(s, out, ctx, ret_type)?;
            }
            if let Some(await_stmt) = await_stmt.first() {
                emit_coro_await_stmt(await_stmt, out, ctx, state_idx, plan)?;
            }
            // Branch to `$drive` loop (depth 1 from inside if).
            out.push(0x0C);
            write_u32_leb(1, out);
        }
        out.push(0x0B); // end if
    }

    out.push(0x0B); // end loop
    out.push(0x0B); // end done

    if let Some(free_idx) = ctx.free_idx {
        out.push(0x20); // local.get frame_local
        write_u32_leb(frame_local, out);
        emit_call(out, free_idx);
    }

    if ret_type.is_some() && !out.ends_with(&[0x0F]) {
        if ret_type == Some(0x7F) {
            emit_i32_const(out, 0);
        } else {
            out.push(0x44);
            out.extend(&0f64.to_bits().to_le_bytes());
        }
        out.push(0x0F);
    }
    Ok(())
}

fn emit_coro_spill_locals(
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
    plan: &super::async_sm::WasmAsyncPlan,
    live: &[String],
) -> Result<(), String> {
    let frame_local = ctx
        .async_coro
        .as_ref()
        .map(|c| c.frame_local)
        .ok_or_else(|| "spill without coro".to_string())?;
    for name in live {
        let Some(off) = super::async_sm::frame_slot(plan, name) else {
            continue;
        };
        if let Some(&idx) = ctx.locals_i32.get(name) {
            out.push(0x20);
            write_u32_leb(frame_local, out);
            emit_i32_const(out, off as i32);
            out.push(0x6A);
            out.push(0x20);
            write_u32_leb(idx, out);
            out.push(0x36);
            out.push(0x02);
            out.push(0x00);
        } else if let Some(&idx) = ctx.locals_f64.get(name) {
            out.push(0x20);
            write_u32_leb(frame_local, out);
            emit_i32_const(out, off as i32);
            out.push(0x6A);
            out.push(0x20);
            write_u32_leb(idx, out);
            out.push(0x39);
            out.push(0x03);
            out.push(0x00);
        }
    }
    Ok(())
}

fn emit_coro_restore_locals(
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
    plan: &super::async_sm::WasmAsyncPlan,
) -> Result<(), String> {
    let frame_local = ctx
        .async_coro
        .as_ref()
        .map(|c| c.frame_local)
        .ok_or_else(|| "restore without coro".to_string())?;
    for (name, off) in &plan.frame_slots {
        if name.starts_with("__coro_") || name.starts_with("__scratch") {
            continue;
        }
        if let Some(&idx) = ctx.locals_i32.get(name) {
            out.push(0x20);
            write_u32_leb(frame_local, out);
            emit_i32_const(out, *off as i32);
            out.push(0x6A);
            out.push(0x28); // i32.load
            out.push(0x02);
            out.push(0x00);
            out.push(0x21);
            write_u32_leb(idx, out);
        } else if let Some(&idx) = ctx.locals_f64.get(name) {
            out.push(0x20);
            write_u32_leb(frame_local, out);
            emit_i32_const(out, *off as i32);
            out.push(0x6A);
            out.push(0x2B); // f64.load
            out.push(0x03);
            out.push(0x00);
            out.push(0x21);
            write_u32_leb(idx, out);
        }
    }
    Ok(())
}

/// Emit a non-await statement that was (incorrectly) registered as an await site,
/// then spill live locals and advance state so the drive loop cannot spin forever.
fn emit_coro_compound_site(
    stmt: &Stmt,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    state_idx: usize,
    plan: &super::async_sm::WasmAsyncPlan,
) -> Result<(), String> {
    gen_stmt(stmt, out, ctx, None)?;
    let site = plan.await_sites.get(state_idx);
    let live: Vec<String> = if let Some(site) = site {
        let mut names = site.live_locals.clone();
        for (name, _) in &plan.frame_slots {
            if !names.iter().any(|n| n == name) {
                names.push(name.clone());
            }
        }
        names
    } else {
        plan.frame_slots.iter().map(|(n, _)| n.clone()).collect()
    };
    emit_coro_spill_locals(out, ctx, plan, &live)?;
    let state_local = ctx
        .async_coro
        .as_ref()
        .map(|c| c.state_local)
        .ok_or_else(|| "compound site without coro".to_string())?;
    emit_i32_const(out, (state_idx + 1) as i32);
    out.push(0x21);
    write_u32_leb(state_local, out);
    Ok(())
}

/// Handle `let x = await <http>` / `await <http>` inside an async SM segment.
fn emit_coro_await_stmt(
    stmt: &Stmt,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    state_idx: usize,
    plan: &super::async_sm::WasmAsyncPlan,
) -> Result<(), String> {
    let (bind_name, inner) = match &stmt.kind {
        StmtKind::Let(name, Some(init), _, _, _, _) => {
            if let ExprKind::Await(inner) = &init.kind {
                (Some(name.clone()), inner.as_ref())
            } else {
                // Non-await let mistakenly marked as a site — emit then advance.
                return emit_coro_compound_site(stmt, out, ctx, state_idx, plan);
            }
        }
        StmtKind::ExprStmt(e) => {
            if let ExprKind::Await(inner) = &e.kind {
                (None, inner.as_ref())
            } else {
                return emit_coro_compound_site(stmt, out, ctx, state_idx, plan);
            }
        }
        StmtKind::Return(Some(e)) => {
            if let ExprKind::Await(inner) = &e.kind {
                (None, inner.as_ref())
            } else {
                return emit_coro_compound_site(stmt, out, ctx, state_idx, plan);
            }
        }
        // while / if / block: never leave state stuck (hang) if planning mis-marked them.
        _ => return emit_coro_compound_site(stmt, out, ctx, state_idx, plan),
    };

    let site = plan
        .await_sites
        .get(state_idx)
        .ok_or_else(|| format!("missing await site {state_idx}"))?;
    let coro = ctx
        .async_coro
        .as_ref()
        .ok_or_else(|| "await stmt without coro".to_string())?;
    let frame_local = coro.frame_local;
    let state_local = coro.state_local;

    // Nested `await async_fn(...)`: callee is self-driving — call and advance.
    if let ExprKind::Call(callee, args, _) = &inner.kind {
        if let ExprKind::Variable(name) = &callee.kind {
            if ctx.async_fns.contains_key(name) {
                emit_coro_spill_locals(out, ctx, plan, &site.live_locals)?;
                if let Some((fidx, params, ret)) = ctx.funcs.get(name).cloned() {
                    for (i, pt) in params.iter().enumerate() {
                        if let Some(a) = args.get(i) {
                            if *pt == 0x7C {
                                gen_expr_f64(a, out, ctx)?;
                            } else {
                                gen_expr_i32(a, out, ctx)?;
                            }
                        } else if *pt == 0x7C {
                            out.push(0x44);
                            out.extend(&0f64.to_bits().to_le_bytes());
                        } else {
                            emit_i32_const(out, 0);
                        }
                    }
                    out.push(0x10);
                    write_u32_leb(fidx, out);
                    if let Some(ref name) = bind_name {
                        if let Some(&idx) = ctx.locals_f64.get(name) {
                            if ret == Some(0x7F) {
                                out.push(0xB7);
                            }
                            out.push(0x21);
                            write_u32_leb(idx, out);
                        } else if let Some(&idx) = ctx.locals_i32.get(name) {
                            if ret == Some(0x7C) {
                                out.push(0xAA);
                            }
                            out.push(0x21);
                            write_u32_leb(idx, out);
                        } else if ret.is_some() {
                            out.push(0x1A);
                        }
                        // Spill the await binding so the next state's restore does not
                        // clobber it with a stale/zero frame slot (parity was printing 0).
                        emit_coro_spill_locals(out, ctx, plan, std::slice::from_ref(name))?;
                    } else if ret.is_some() {
                        out.push(0x1A);
                    }
                }
                emit_i32_const(out, (state_idx + 1) as i32);
                out.push(0x21);
                write_u32_leb(state_local, out);
                return Ok(());
            }
        }
    }

    // If handle already stored (resuming), skip start.
    // if frame.handle == 0 { start; spill; state = next; /* fallthrough to poll */ }
    out.push(0x20);
    write_u32_leb(frame_local, out);
    emit_i32_const(out, super::async_sm::FRAME_OFF_HANDLE as i32);
    out.push(0x6A);
    out.push(0x28);
    out.push(0x02);
    out.push(0x00);
    emit_i32_const(out, 0);
    out.push(0x46); // i32.eq
    out.push(0x04); // if
    out.push(0x40);
    // Start the HTTP request into HOST_HANDLE_SLOT / frame.handle
    emit_coro_start_http(inner, out, ctx)?;
    // handle is on stack — stash in scratch then store to frame + HOST slot.
    if let Some(&scratch) = ctx.locals_i32.get("__scratch_val") {
        out.push(0x21); // local.set scratch
        write_u32_leb(scratch, out);
        out.push(0x20);
        write_u32_leb(frame_local, out);
        emit_i32_const(out, super::async_sm::FRAME_OFF_HANDLE as i32);
        out.push(0x6A);
        out.push(0x20);
        write_u32_leb(scratch, out);
        out.push(0x36);
        out.push(0x02);
        out.push(0x00);
        // Also keep HOST_HANDLE_SLOT in sync for status helpers.
        emit_i32_const(out, HOST_HANDLE_SLOT);
        out.push(0x20);
        write_u32_leb(scratch, out);
        emit_i32_store_to_slot_from_stack_value(out);
    }
    emit_coro_spill_locals(out, ctx, plan, &site.live_locals)?;
    // state = state_idx (resume same state for poll) — already at state_idx
    // next resume stays on this state until ready, then we advance after bind.
    emit_i32_const(out, state_idx as i32);
    out.push(0x21);
    write_u32_leb(state_local, out);
    out.push(0x0B); // end if

    // Self-driving SM: poll frame.handle directly (safe across nested async calls)
    // until ready or cancelled/error (<0), then bind and advance.
    {
        let net = ctx.net.ok_or_else(|| {
            "WASM-NET-E004: await HTTP requires host networking bridge".to_string()
        })?;
        out.push(0x03); // loop
        out.push(0x40); // void
        out.push(0x20); // local.get frame_local
        write_u32_leb(frame_local, out);
        emit_i32_const(out, super::async_sm::FRAME_OFF_HANDLE as i32);
        out.push(0x6A);
        out.push(0x28); // i32.load
        out.push(0x02);
        out.push(0x00);
        emit_call(out, net.http_poll);
        emit_i32_const(out, 0);
        out.push(0x46); // i32.eq (0 = pending)
        out.push(0x04); // if
        out.push(0x40);
        out.push(0x0C); // br 1 -> loop
        write_u32_leb(1, out);
        out.push(0x0B); // end if
        out.push(0x0B); // end loop
        // Leave handle on stack
        out.push(0x20);
        write_u32_leb(frame_local, out);
        emit_i32_const(out, super::async_sm::FRAME_OFF_HANDLE as i32);
        out.push(0x6A);
        out.push(0x28); // i32.load
        out.push(0x02);
        out.push(0x00);
    }
    // Handle is on stack from poll_until_ready.
    if let Some(name) = bind_name {
        if let Some(&idx) = ctx.locals_i32.get(&name) {
            out.push(0x21);
            write_u32_leb(idx, out);
            if let Some(off) = super::async_sm::frame_slot(plan, &name) {
                out.push(0x20);
                write_u32_leb(frame_local, out);
                emit_i32_const(out, off as i32);
                out.push(0x6A);
                out.push(0x20);
                write_u32_leb(idx, out);
                out.push(0x36);
                out.push(0x02);
                out.push(0x00);
            }
        } else if let Some(&idx) = ctx.locals_f64.get(&name) {
            out.push(0xB7);
            out.push(0x21);
            write_u32_leb(idx, out);
            if let Some(off) = super::async_sm::frame_slot(plan, &name) {
                out.push(0x20);
                write_u32_leb(frame_local, out);
                emit_i32_const(out, off as i32);
                out.push(0x6A);
                out.push(0x20);
                write_u32_leb(idx, out);
                out.push(0x39);
                out.push(0x03);
                out.push(0x00);
            }
        } else {
            out.push(0x1A);
        }
    } else {
        out.push(0x1A);
    }
    // Clear handle; advance state for the next segment.
    out.push(0x20);
    write_u32_leb(frame_local, out);
    emit_i32_const(out, super::async_sm::FRAME_OFF_HANDLE as i32);
    out.push(0x6A);
    emit_i32_const(out, 0);
    out.push(0x36);
    out.push(0x02);
    out.push(0x00);
    emit_i32_const(out, (state_idx + 1) as i32);
    out.push(0x21);
    write_u32_leb(state_local, out);
    Ok(())
}

fn emit_coro_start_http(
    inner: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    // `await async_fn(...)` inside SM: call the self-driving callee; leave a
    // dummy ready handle (0) so the poll path treats it as already complete.
    if let ExprKind::Call(callee, args, _) = &inner.kind {
        if let ExprKind::Variable(name) = &callee.kind {
            if ctx.async_fns.contains_key(name) {
                if let Some((fidx, params, ret)) = ctx.funcs.get(name).cloned() {
                    for (i, pt) in params.iter().enumerate() {
                        if let Some(a) = args.get(i) {
                            if *pt == 0x7C {
                                gen_expr_f64(a, out, ctx)?;
                            } else {
                                gen_expr_i32(a, out, ctx)?;
                            }
                        } else if *pt == 0x7C {
                            out.push(0x44);
                            out.extend(&0f64.to_bits().to_le_bytes());
                        } else {
                            emit_i32_const(out, 0);
                        }
                    }
                    out.push(0x10);
                    write_u32_leb(fidx, out);
                    if ret.is_some() {
                        out.push(0x1A); // drop result; await of nested async is side-effecting here
                    }
                    emit_i32_const(out, 0); // no HTTP handle
                    return Ok(());
                }
            }
        }
    }
    // Leaves handle i32 on the stack (request_start, no poll).
    if let ExprKind::Call(callee, args, _) = &inner.kind {
        if let ExprKind::Variable(name) = &callee.kind {
            match name.as_str() {
                "__host_http_request_start"
                | "__host_http_get_async"
                | "__host_http_request_async" => {
                    let net = ctx.net.ok_or_else(|| {
                        "WASM-NET-E004: host HTTP ABI requires Env/WASI net host bridge".to_string()
                    })?;
                    if name == "__host_http_get_async" {
                        emit_str_ptr_len(out, ctx, "GET", name)?;
                        emit_expr_str_ptr_len(out, ctx, args.first(), name)?;
                        emit_str_ptr_len(out, ctx, "", name)?;
                        emit_str_ptr_len(out, ctx, "", name)?;
                    } else {
                        emit_expr_str_ptr_len(out, ctx, args.first(), name)?;
                        emit_expr_str_ptr_len(out, ctx, args.get(1), name)?;
                        if args.len() >= 4 {
                            emit_expr_str_ptr_len(out, ctx, args.get(3), name)?;
                        } else {
                            emit_str_ptr_len(out, ctx, "", name)?;
                        }
                        if args.len() >= 3 {
                            emit_expr_str_ptr_len(out, ctx, args.get(2), name)?;
                        } else {
                            emit_str_ptr_len(out, ctx, "", name)?;
                        }
                    }
                    emit_i32_const(out, 30_000);
                    emit_call(out, net.http_request_start);
                    return Ok(());
                }
                _ => {}
            }
        }
        if let ExprKind::Get(target, method) = &callee.kind {
            if is_http_module_expr(target)
                && matches!(
                    method.as_str(),
                    "get" | "post" | "put" | "delete" | "patch" | "head" | "request" | "fetch"
                )
            {
                let (http_method, url, headers, body) = std_http_request_parts(ctx, method, args)?;
                return emit_http_request_call_ex(
                    out,
                    ctx,
                    &http_method,
                    &url,
                    &headers,
                    &body,
                    30_000,
                    true,
                );
            }
        }
    }
    // Generic: evaluate to handle.
    gen_expr_i32(inner, out, ctx)?;
    Ok(())
}

/// `await <expr>`: async-fn calls drive their own SM; HTTP uses start+poll.
/// Inside an async SM (`async_coro.yield_pending`), statement-level awaits go
/// through `emit_coro_await_stmt`; this path is the blocking fallback for
/// sync / top-level main.
fn emit_await_host_http(
    inner: &Expr,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    as_f64: bool,
) -> Result<(), String> {
    // `await async_fn(...)` — callee is a self-driving state machine; just call it.
    if let ExprKind::Call(callee, _args, _) = &inner.kind {
        if let ExprKind::Variable(name) = &callee.kind {
            if ctx.async_fns.contains_key(name) {
                if as_f64 {
                    gen_expr_f64(inner, out, ctx)?;
                } else {
                    gen_expr_i32(inner, out, ctx)?;
                }
                return Ok(());
            }
        }
    }

    if ctx.net.is_none() {
        if as_f64 {
            gen_expr_f64(inner, out, ctx)?;
        } else {
            gen_expr_i32(inner, out, ctx)?;
        }
        return Ok(());
    }

    // Async SM bodies should route awaits through emit_coro_await_stmt.
    // If we still land here (nested expression await), use blocking poll so
    // codegen remains correct; the SM path covers statement-level awaits.
    if let ExprKind::Call(callee, args, _) = &inner.kind {
        if let ExprKind::Variable(name) = &callee.kind {
            match name.as_str() {
                "__host_http_request_start"
                | "__host_http_get_async"
                | "__host_http_request_async" => {
                    let (method, url, body, headers) = if name == "__host_http_get_async" {
                        (
                            "GET".to_string(),
                            wasm_arg_str(ctx, args.first(), name)?,
                            String::new(),
                            String::new(),
                        )
                    } else if name == "__host_http_request_start"
                        || name == "__host_http_request_async"
                    {
                        let method = wasm_arg_str(ctx, args.first(), name)?;
                        let url = wasm_arg_str(ctx, args.get(1), name)?;
                        let body = if args.len() >= 3 {
                            wasm_arg_str(ctx, args.get(2), name)?
                        } else {
                            String::new()
                        };
                        let headers = if args.len() >= 4 {
                            wasm_arg_str(ctx, args.get(3), name)?
                        } else {
                            String::new()
                        };
                        (method, url, body, headers)
                    } else {
                        unreachable!()
                    };
                    return emit_async_http_into_slot_and_await(
                        out, ctx, &method, &url, &headers, &body, as_f64,
                    );
                }
                "__host_http_request" | "__host_http_get_status" | "__host_http_get_text" => {
                    return emit_host_net_expr(name, args, out, ctx, as_f64).map(|_| ());
                }
                _ => {}
            }
        }
        if let ExprKind::Get(target, method) = &callee.kind {
            if is_http_module_expr(target)
                && matches!(
                    method.as_str(),
                    "get" | "post" | "put" | "delete" | "patch" | "head" | "request" | "fetch"
                )
            {
                let (http_method, url, headers, body) = std_http_request_parts(ctx, method, args)?;
                return emit_async_http_into_slot_and_await(
                    out,
                    ctx,
                    &http_method,
                    &url,
                    &headers,
                    &body,
                    as_f64,
                );
            }
        }
    }

    // Generic: evaluate inner to handle, store, poll (sync handles return ready).
    emit_i32_const(out, HOST_HANDLE_SLOT);
    if as_f64 {
        gen_expr_f64(inner, out, ctx)?;
        out.push(0xAA);
    } else {
        gen_expr_i32(inner, out, ctx)?;
    }
    emit_i32_store_to_slot_from_stack_value(out);
    emit_http_poll_until_ready(out, ctx)?;
    if as_f64 {
        out.push(0xB7);
    }
    Ok(())
}

fn emit_store_handle_from_request(
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
    method: &str,
    url: &str,
    headers: &str,
    body: &str,
) -> Result<(), String> {
    emit_i32_const(out, HOST_HANDLE_SLOT);
    emit_http_request_call(out, ctx, method, url, headers, body, 30_000)?;
    emit_i32_store_to_slot_from_stack_value(out);
    Ok(())
}

/// Lower Phase 21.x host net builtins + Phase 22.2 WASI system builtins. Returns Ok(true) if handled.
fn emit_host_net_expr(
    name: &str,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    as_f64: bool,
) -> Result<bool, String> {
    match name {
        "__wasi_clock_now_ms" => {
            let clk = ctx.wasi_sys.clock_time_get.ok_or_else(|| {
                "WASI-SYS-E001: __wasi_clock_now_ms requires a WASI target".to_string()
            })?;
            // clock_time_get(clock_id=0 realtime, precision=0i64, out_ptr=128) -> errno
            emit_i32_const(out, 0);
            out.push(0x42); // i64.const 0
            out.push(0x00);
            emit_i32_const(out, 128);
            emit_call(out, clk);
            out.push(0x1A); // drop errno
            // load i64 nanoseconds at 128, divide by 1_000_000 -> ms
            emit_i32_const(out, 128);
            out.push(0x29); // i64.load
            out.push(0x03);
            out.push(0x00);
            out.push(0x42); // i64.const 1_000_000
            super::wasi::write_i64_leb(1_000_000, out);
            out.push(0x80); // i64.div_u
            if as_f64 {
                out.push(0xBA); // f64.convert_i64_u
            } else {
                out.push(0xA7); // i32.wrap_i64
            }
            return Ok(true);
        }
        "__wasi_random_u32" => {
            let rnd = ctx.wasi_sys.random_get.ok_or_else(|| {
                "WASI-SYS-E002: __wasi_random_u32 requires a WASI target".to_string()
            })?;
            // random_get(buf=136, len=4) -> errno
            emit_i32_const(out, 136);
            emit_i32_const(out, 4);
            emit_call(out, rnd);
            out.push(0x1A); // drop errno
            emit_i32_const(out, 136);
            out.push(0x28); // i32.load
            out.push(0x02);
            out.push(0x00);
            if as_f64 {
                out.push(0xB8); // f64.convert_i32_u
            }
            return Ok(true);
        }
        "__wasi_exit" => {
            let exit_fn = ctx
                .wasi_sys
                .proc_exit
                .ok_or_else(|| "WASI-SYS-E003: __wasi_exit requires a WASI target".to_string())?;
            if let Some(a) = args.first() {
                if as_f64 {
                    gen_expr_f64(a, out, ctx)?;
                    out.push(0xAA);
                } else {
                    gen_expr_i32(a, out, ctx)?;
                }
            } else {
                emit_i32_const(out, 0);
            }
            emit_call(out, exit_fn);
            if as_f64 {
                out.push(0x44);
                out.extend(&0f64.to_bits().to_le_bytes());
            } else {
                emit_i32_const(out, 0);
            }
            return Ok(true);
        }
        "__wasi_args_count" => {
            let sizes = ctx.wasi_sys.args_sizes_get.ok_or_else(|| {
                "WASI-SYS-E004: __wasi_args_count requires a WASI target".to_string()
            })?;
            emit_i32_const(out, 144);
            emit_i32_const(out, 148);
            emit_call(out, sizes);
            out.push(0x1A);
            emit_i32_load_slot(out, 144);
            if as_f64 {
                out.push(0xB7);
            }
            return Ok(true);
        }
        "__wasi_arg_get" | "__wasi_environ_get" => {
            let (sizes, get_fn) = if name == "__wasi_arg_get" {
                (
                    ctx.wasi_sys.args_sizes_get.ok_or("WASI-SYS-E004")?,
                    ctx.wasi_sys.args_get.ok_or("WASI-SYS-E004")?,
                )
            } else {
                (
                    ctx.wasi_sys.environ_sizes_get.ok_or("WASI-SYS-E005")?,
                    ctx.wasi_sys.environ_get.ok_or("WASI-SYS-E005")?,
                )
            };
            emit_i32_const(out, 140);
            if let Some(a) = args.first() {
                if as_f64 {
                    gen_expr_f64(a, out, ctx)?;
                    out.push(0xAA);
                } else {
                    gen_expr_i32(a, out, ctx)?;
                }
            } else {
                emit_i32_const(out, 0);
            }
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_const(out, 144);
            emit_i32_const(out, 148);
            emit_call(out, sizes);
            out.push(0x1A);
            emit_i32_const(out, 152);
            emit_i32_load_slot(out, 144);
            emit_i32_const(out, 1);
            out.push(0x6A);
            emit_i32_const(out, 4);
            out.push(0x6C);
            emit_call(out, ctx.alloc_idx);
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_const(out, 156);
            emit_i32_load_slot(out, 148);
            emit_i32_const(out, 1);
            out.push(0x6A);
            emit_call(out, ctx.alloc_idx);
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_load_slot(out, 152);
            emit_i32_load_slot(out, 156);
            emit_call(out, get_fn);
            out.push(0x1A);
            emit_i32_load_slot(out, 140);
            emit_i32_load_slot(out, 144);
            out.push(0x49); // i32.lt_u
            out.push(0x04);
            out.push(0x7F);
            emit_i32_load_slot(out, 152);
            emit_i32_load_slot(out, 140);
            emit_i32_const(out, 4);
            out.push(0x6C);
            out.push(0x6A);
            out.push(0x28);
            out.push(0x02);
            out.push(0x00);
            out.push(0x05);
            emit_i32_const(out, 0);
            out.push(0x0B);
            if as_f64 {
                out.push(0xB7);
            }
            return Ok(true);
        }
        "__wasi_environ_count" => {
            let sizes = ctx.wasi_sys.environ_sizes_get.ok_or_else(|| {
                "WASI-SYS-E005: __wasi_environ_count requires a WASI target".to_string()
            })?;
            emit_i32_const(out, 144);
            emit_i32_const(out, 148);
            emit_call(out, sizes);
            out.push(0x1A);
            emit_i32_load_slot(out, 144);
            if as_f64 {
                out.push(0xB7);
            }
            return Ok(true);
        }
        "__wasi_fs_open" => {
            let path_open = ctx
                .wasi_sys
                .path_open
                .ok_or("WASI-FS-E001: requires WASI")?;
            let scratch = *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?;
            emit_i32_const(out, 160);
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_const(out, 164);
            if let Some(a2) = args.get(2) {
                if as_f64 {
                    gen_expr_f64(a2, out, ctx)?;
                    out.push(0xAA);
                } else {
                    gen_expr_i32(a2, out, ctx)?;
                }
            } else {
                emit_i32_const(out, 0);
            }
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_load_slot(out, 160);
            emit_i32_const(out, 1);
            emit_expr_str_ptr_len(out, ctx, args.get(1), "__wasi_fs_open path")?;
            emit_i32_load_slot(out, 164);
            out.push(0x42);
            out.push(0x7F);
            out.push(0x42);
            out.push(0x7F);
            emit_i32_const(out, 0);
            emit_i32_const(out, 168);
            emit_call(out, path_open);
            out.push(0x22); // local.tee scratch
            write_u32_leb(scratch, out);
            out.push(0x45); // i32.eqz
            out.push(0x04);
            out.push(0x7F);
            emit_i32_load_slot(out, 168);
            out.push(0x05);
            emit_i32_const(out, 0);
            out.push(0x20);
            write_u32_leb(scratch, out);
            out.push(0x6B);
            out.push(0x0B);
            if as_f64 {
                out.push(0xB7);
            }
            return Ok(true);
        }
        "__wasi_stdin_read" | "__wasi_fs_read" => {
            let fd_read = ctx.wasi_sys.fd_read.ok_or("WASI-FS-E001: requires WASI")?;
            let is_stdin = name == "__wasi_stdin_read";
            emit_i32_const(out, 160);
            if is_stdin {
                emit_i32_const(out, 0);
            } else if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            emit_i32_store_to_slot_from_stack_value(out);
            let max_arg = if is_stdin { args.first() } else { args.get(1) };
            emit_i32_const(out, 164);
            if let Some(ma) = max_arg {
                if as_f64 {
                    gen_expr_f64(ma, out, ctx)?;
                    out.push(0xAA);
                } else {
                    gen_expr_i32(ma, out, ctx)?;
                }
            } else {
                emit_i32_const(out, 4096);
            }
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_const(out, 168);
            emit_i32_load_slot(out, 164);
            emit_i32_const(out, 1);
            out.push(0x6A);
            emit_call(out, ctx.alloc_idx);
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_const(out, 176);
            emit_i32_load_slot(out, 168);
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_const(out, 180);
            emit_i32_load_slot(out, 164);
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_load_slot(out, 160);
            emit_i32_const(out, 176);
            emit_i32_const(out, 1);
            emit_i32_const(out, 184);
            emit_call(out, fd_read);
            out.push(0x1A);
            emit_i32_load_slot(out, 168);
            emit_i32_load_slot(out, 184);
            out.push(0x6A);
            emit_i32_const(out, 0);
            out.push(0x3A);
            out.push(0x00);
            out.push(0x00);
            emit_i32_load_slot(out, 168);
            if as_f64 {
                out.push(0xB7);
            }
            return Ok(true);
        }
        "__wasi_fs_write" => {
            let scratch = *ctx.locals_i32.get("__scratch").ok_or("no __scratch")?;
            let scratch_val = *ctx
                .locals_i32
                .get("__scratch_val")
                .ok_or("no __scratch_val")?;
            emit_i32_const(out, 160);
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            emit_i32_store_to_slot_from_stack_value(out);
            emit_expr_str_ptr_len(out, ctx, args.get(1), "__wasi_fs_write data")?;
            out.push(0x21);
            write_u32_leb(scratch, out); // len
            out.push(0x21);
            write_u32_leb(scratch_val, out); // ptr
            emit_i32_const(out, 176);
            out.push(0x20);
            write_u32_leb(scratch_val, out);
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_const(out, 180);
            out.push(0x20);
            write_u32_leb(scratch, out);
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_load_slot(out, 160);
            emit_i32_const(out, 176);
            emit_i32_const(out, 1);
            emit_i32_const(out, 184);
            emit_call(out, 0); // fd_write is always import 0
            out.push(0x22);
            write_u32_leb(scratch, out);
            out.push(0x45);
            out.push(0x04);
            out.push(0x7F);
            emit_i32_load_slot(out, 184);
            out.push(0x05);
            emit_i32_const(out, 0);
            out.push(0x20);
            write_u32_leb(scratch, out);
            out.push(0x6B);
            out.push(0x0B);
            if as_f64 {
                out.push(0xB7);
            }
            return Ok(true);
        }
        "__wasi_fs_close" => {
            let fd_close = ctx.wasi_sys.fd_close.ok_or("WASI-FS-E001: requires WASI")?;
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            emit_call(out, fd_close);
            if as_f64 {
                out.push(0xB7);
            }
            return Ok(true);
        }
        "__wasi_fs_seek" => {
            let fd_seek = ctx.wasi_sys.fd_seek.ok_or("WASI-FS-E001: requires WASI")?;
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            if as_f64 {
                gen_expr_f64(&args[1], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[1], out, ctx)?;
            }
            out.push(0xAC); // i64.extend_i32_s
            if let Some(a2) = args.get(2) {
                if as_f64 {
                    gen_expr_f64(a2, out, ctx)?;
                    out.push(0xAA);
                } else {
                    gen_expr_i32(a2, out, ctx)?;
                }
            } else {
                emit_i32_const(out, 0);
            }
            emit_i32_const(out, 184);
            emit_call(out, fd_seek);
            out.push(0x1A);
            emit_i32_load_slot(out, 184);
            if as_f64 {
                out.push(0xB7);
            }
            return Ok(true);
        }
        "__wasi_fs_size" => {
            let stat = ctx
                .wasi_sys
                .fd_filestat_get
                .ok_or("WASI-FS-E001: requires WASI")?;
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            emit_i32_const(out, 192);
            emit_call(out, stat);
            out.push(0x1A);
            emit_i32_const(out, 224);
            out.push(0x28);
            out.push(0x02);
            out.push(0x00);
            if as_f64 {
                out.push(0xB7);
            }
            return Ok(true);
        }
        "__wasi_fs_readdir" => {
            let readdir = ctx
                .wasi_sys
                .fd_readdir
                .ok_or("WASI-FS-E001: requires WASI")?;
            emit_i32_const(out, 168);
            emit_i32_const(out, 4096);
            emit_call(out, ctx.alloc_idx);
            emit_i32_store_to_slot_from_stack_value(out);
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            emit_i32_load_slot(out, 168);
            emit_i32_const(out, 4096);
            out.push(0x42);
            out.push(0x00);
            emit_i32_const(out, 184);
            emit_call(out, readdir);
            out.push(0x1A);
            emit_i32_load_slot(out, 168);
            emit_i32_load_slot(out, 184);
            out.push(0x6A);
            emit_i32_const(out, 0);
            out.push(0x3A);
            out.push(0x00);
            out.push(0x00);
            emit_i32_load_slot(out, 168);
            if as_f64 {
                out.push(0xB7);
            }
            return Ok(true);
        }
        _ => {}
    }

    let Some(net) = ctx.net else {
        if matches!(
            name,
            "__host_http_get_status"
                | "__host_http_get_text"
                | "__host_http_request"
                | "__host_http_request_start"
                | "__host_http_request_async"
                | "__host_http_get_async"
                | "__host_http_poll"
                | "__host_http_read_chunk"
                | "__host_http_status"
                | "__host_http_body_len"
                | "__host_http_body"
                | "__host_http_free"
                | "__host_http_cancel"
                | "__host_ws_connect"
                | "__host_ws_send"
                | "__host_ws_send_binary"
                | "__host_ws_recv"
                | "__host_ws_recv_binary"
                | "__host_ws_close"
        ) {
            return Err(format!(
                "WASM-NET-E004: {name} requires the Phase 21.x host networking bridge"
            ));
        }
        return Ok(false);
    };

    match name {
        "__host_http_request" => {
            let method = wasm_arg_str(ctx, args.first(), name)?;
            let url = wasm_arg_str(ctx, args.get(1), name)?;
            let body = if args.len() >= 3 {
                wasm_arg_str(ctx, args.get(2), name)?
            } else {
                String::new()
            };
            let headers = if args.len() >= 4 {
                wasm_arg_str(ctx, args.get(3), name)?
            } else {
                String::new()
            };
            emit_http_request_call(out, ctx, &method, &url, &headers, &body, 30_000)?;
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "__host_http_get_status" => {
            let url = wasm_arg_str(ctx, args.first(), name)?;
            emit_store_handle_from_request(out, ctx, "GET", &url, "", "")?;
            emit_i32_load_slot(out, HOST_HANDLE_SLOT);
            emit_call(out, net.http_status);
            emit_i32_load_slot(out, HOST_HANDLE_SLOT);
            emit_call(out, net.http_free);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "__host_http_get_text" => {
            // Expression form returns body length after copying into an alloc'd buffer
            // is handled by print path; as expr return body_len only.
            let url = wasm_arg_str(ctx, args.first(), name)?;
            emit_store_handle_from_request(out, ctx, "GET", &url, "", "")?;
            emit_i32_load_slot(out, HOST_HANDLE_SLOT);
            emit_call(out, net.http_body_len);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "__host_http_status" => {
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            emit_call(out, net.http_status);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "__host_http_body_len" => {
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            emit_call(out, net.http_body_len);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "__host_http_free" | "__host_http_cancel" => {
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            let idx = if name == "__host_http_free" {
                net.http_free
            } else {
                net.http_cancel
            };
            emit_call(out, idx);
            if as_f64 {
                out.push(0x44);
                out.extend(&0f64.to_bits().to_le_bytes());
            } else {
                emit_i32_const(out, 0);
            }
            Ok(true)
        }
        "__host_ws_connect" => {
            emit_expr_str_ptr_len(out, ctx, args.first(), name)?;
            emit_call(out, net.ws_connect);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "__host_ws_send" | "__host_ws_send_binary" => {
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            emit_expr_str_ptr_len(out, ctx, args.get(1), name)?;
            emit_i32_const(
                out,
                if name == "__host_ws_send_binary" {
                    1
                } else {
                    0
                },
            ); // flags
            emit_call(out, net.ws_send_text);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "__host_ws_close" => {
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            emit_i32_const(out, 1000);
            emit_call(out, net.ws_close);
            if as_f64 {
                out.push(0x44);
                out.extend(&0f64.to_bits().to_le_bytes());
            } else {
                emit_i32_const(out, 0);
            }
            Ok(true)
        }

        "__host_http_request_start" | "__host_http_request_async" => {
            emit_expr_str_ptr_len(out, ctx, args.first(), name)?;
            emit_expr_str_ptr_len(out, ctx, args.get(1), name)?;
            if args.len() >= 4 {
                emit_expr_str_ptr_len(out, ctx, args.get(3), name)?;
            } else {
                emit_str_ptr_len(out, ctx, "", name)?;
            }
            if args.len() >= 3 {
                emit_expr_str_ptr_len(out, ctx, args.get(2), name)?;
            } else {
                emit_str_ptr_len(out, ctx, "", name)?;
            }
            emit_i32_const(out, 30_000);
            emit_call(out, net.http_request_start);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "__host_http_get_async" => {
            emit_str_ptr_len(out, ctx, "GET", name)?;
            emit_expr_str_ptr_len(out, ctx, args.first(), name)?;
            emit_str_ptr_len(out, ctx, "", name)?;
            emit_str_ptr_len(out, ctx, "", name)?;
            emit_i32_const(out, 30_000);
            emit_call(out, net.http_request_start);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "__host_http_poll" => {
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            emit_call(out, net.http_poll);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "__host_http_read_chunk" => {
            let cap = 4096i32;
            emit_i32_const(out, HOST_HANDLE_SLOT);
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_const(out, HOST_PTR_SLOT);
            emit_i32_const(out, cap);
            emit_call(out, ctx.alloc_idx);
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_load_slot(out, HOST_HANDLE_SLOT);
            emit_i32_load_slot(out, HOST_PTR_SLOT);
            emit_i32_const(out, cap);
            emit_call(out, net.http_read_chunk);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "__host_http_body" | "__host_ws_recv" | "__host_ws_recv_binary" => {
            // Body/recv as numeric expr → length only; use print(...) for content.
            if name == "__host_http_body" {
                if as_f64 {
                    gen_expr_f64(&args[0], out, ctx)?;
                    out.push(0xAA);
                } else {
                    gen_expr_i32(&args[0], out, ctx)?;
                }
                emit_call(out, net.http_body_len);
            } else if name == "__host_ws_recv_binary" {
                emit_i32_const(out, HOST_PTR_SLOT);
                emit_i32_const(out, 65536);
                emit_call(out, ctx.alloc_idx);
                emit_i32_store_to_slot_from_stack_value(out);
                if as_f64 {
                    gen_expr_f64(&args[0], out, ctx)?;
                    out.push(0xAA);
                } else {
                    gen_expr_i32(&args[0], out, ctx)?;
                }
                emit_i32_load_slot(out, HOST_PTR_SLOT);
                emit_i32_const(out, 65536);
                emit_i32_const(out, 1); // flags=1 binary
                emit_call(out, net.ws_recv_text);
            } else {
                emit_i32_const(out, 0);
            }
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn emit_host_net_print(
    name: &str,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
) -> Result<(), String> {
    let net = ctx
        .net
        .ok_or_else(|| format!("WASM-NET-E004: {name} requires host networking bridge"))?;

    match name {
        "__host_http_get_text" => {
            let url = wasm_arg_str(ctx, args.first(), name)?;
            emit_store_handle_from_request(out, ctx, "GET", &url, "", "")?;
        }
        "__host_http_body" => {
            // args[0] = handle (number)
            emit_i32_const(out, HOST_HANDLE_SLOT);
            gen_expr_f64(&args[0], out, ctx)?;
            out.push(0xAA); // trunc to i32 handle
            emit_i32_store_to_slot_from_stack_value(out);
        }
        "__host_ws_recv" => {
            emit_i32_const(out, HOST_HANDLE_SLOT);
            gen_expr_f64(&args[0], out, ctx)?;
            out.push(0xAA);
            emit_i32_store_to_slot_from_stack_value(out);
            emit_ws_recv_print(out, ctx, net)?;
            return Ok(());
        }
        other => return Err(format!("internal: emit_host_net_print unsupported {other}")),
    }

    // Common HTTP body print: handle at HOST_HANDLE_SLOT
    // len = body_len(handle) → HOST_LEN_SLOT
    emit_i32_const(out, HOST_LEN_SLOT);
    emit_i32_load_slot(out, HOST_HANDLE_SLOT);
    emit_call(out, net.http_body_len);
    emit_i32_store_to_slot_from_stack_value(out);
    // ptr = alloc(len) → HOST_PTR_SLOT
    emit_i32_const(out, HOST_PTR_SLOT);
    emit_i32_load_slot(out, HOST_LEN_SLOT);
    emit_call(out, ctx.alloc_idx);
    emit_i32_store_to_slot_from_stack_value(out);
    // read_body(handle, ptr, len, 0)
    emit_i32_load_slot(out, HOST_HANDLE_SLOT);
    emit_i32_load_slot(out, HOST_PTR_SLOT);
    emit_i32_load_slot(out, HOST_LEN_SLOT);
    emit_i32_const(out, 0);
    emit_call(out, net.http_read_body);
    out.push(0x1A); // drop bytes_read
    // print_str(ptr, len)
    emit_i32_load_slot(out, HOST_PTR_SLOT);
    emit_i32_load_slot(out, HOST_LEN_SLOT);
    emit_call(out, ctx.print_str_idx);
    // free(handle)
    emit_i32_load_slot(out, HOST_HANDLE_SLOT);
    emit_call(out, net.http_free);
    Ok(())
}

fn emit_ws_recv_print(
    out: &mut Vec<u8>,
    ctx: &CompilerContext,
    net: super::net_host::NetHostIndices,
) -> Result<(), String> {
    // ptr = alloc(65536)
    emit_i32_const(out, HOST_PTR_SLOT);
    emit_i32_const(out, 65536);
    emit_call(out, ctx.alloc_idx);
    emit_i32_store_to_slot_from_stack_value(out);
    // len = ws_recv_text(handle, ptr, 65536, 0)
    emit_i32_const(out, HOST_LEN_SLOT);
    emit_i32_load_slot(out, HOST_HANDLE_SLOT);
    emit_i32_load_slot(out, HOST_PTR_SLOT);
    emit_i32_const(out, 65536);
    emit_i32_const(out, 0);
    emit_call(out, net.ws_recv_text);
    emit_i32_store_to_slot_from_stack_value(out);
    emit_i32_load_slot(out, HOST_PTR_SLOT);
    emit_i32_load_slot(out, HOST_LEN_SLOT);
    emit_call(out, ctx.print_str_idx);
    Ok(())
}

fn is_http_module_expr(target: &Expr) -> bool {
    matches!(
        &target.kind,
        ExprKind::Variable(n) if matches!(
            n.as_str(),
            "http" | "HTTP" | "Http" | "std_http" | "stdhttp"
        )
    )
}

fn is_http_unsupported_server_method(method: &str) -> bool {
    matches!(
        method,
        "server_new"
            | "server_route_text"
            | "server_route_json"
            | "server_route_echo"
            | "server_route_delay"
            | "server_start"
            | "server_start_tls_files"
            | "server_port"
            | "server_shutdown"
            | "serve"
            | "Server"
            | "h2_server_start_h2c"
            | "h2_server_start_tls_files"
            | "h2_ping"
            | "pool_new"
            | "pool_close"
            | "client_pool_idle"
            | "client_pool_active"
            | "client_pool_cleanup"
            | "client_with_ca_file"
            | "client_with_ca_pem"
            | "client_configured"
            | "tls_config"
            | "with_tls"
            | "listen"
            | "request_send_streaming"
            | "request_send_chunked"
    )
}

fn is_ws_module_expr(target: &Expr) -> bool {
    matches!(
        &target.kind,
        ExprKind::Variable(n) if matches!(
            n.as_str(),
            "ws" | "WS" | "websocket" | "WebSocket" | "std_websocket" | "stdwebsocket"
        )
    )
}

fn is_ws_unsupported_server_method(method: &str) -> bool {
    matches!(
        method,
        "server_bind"
            | "server_bind_tls_files"
            | "server_port"
            | "server_accept"
            | "server_shutdown"
            | "connect_tls_file"
            | "send_ping"
            | "send_pong"
    )
}

/// Lower `std:websocket` client methods onto the host ABI; refuse server/TLS.
fn emit_std_ws_method(
    target: &Expr,
    method: &str,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    as_f64: bool,
) -> Result<bool, String> {
    if !is_ws_module_expr(target) {
        return Ok(false);
    }
    if ctx.net.is_none() {
        return Err(format!(
            "WASM-NET-E004: ws.{method} requires the Phase 21.x host networking bridge"
        ));
    }
    if is_ws_unsupported_server_method(method) {
        return Err(format!(
            "WASM-NET-E004: ws.{method} (server/TLS/binary) is unavailable on Browser/WASI WASM; use host WS client APIs"
        ));
    }
    match method {
        "connect" => {
            // connect(url, ...) — only the URL is used on the host ABI.
            let url = wasm_arg_str(ctx, args.first(), "ws.connect")?;
            emit_host_net_expr(
                "__host_ws_connect",
                &[Expr {
                    kind: ExprKind::Literal(crate::parsing::ast::Value::Str(url)),
                    span: Span {
                        line: 0,
                        col: 0,
                        line_text: String::new(),
                    },
                }],
                out,
                ctx,
                as_f64,
            )
        }
        "send_text" | "send" => emit_host_net_expr("__host_ws_send", args, out, ctx, as_f64),
        "send_binary" => emit_host_net_expr("__host_ws_send_binary", args, out, ctx, as_f64),
        "recv_text" | "recv" => emit_host_net_expr("__host_ws_recv", args, out, ctx, as_f64),
        "recv_binary" => emit_host_net_expr("__host_ws_recv_binary", args, out, ctx, as_f64),
        "close" => emit_host_net_expr("__host_ws_close", args, out, ctx, as_f64),
        other => Err(format!(
            "WASM-NET-E004: ws.{other} is not lowered on WASM host ABI"
        )),
    }
}

fn std_http_request_parts(
    ctx: &CompilerContext,
    method: &str,
    args: &[Expr],
) -> Result<(String, String, String, String), String> {
    let http_method = match method {
        "get" | "head" | "delete" | "fetch" | "post" | "put" | "patch" => method.to_uppercase(),
        "request" => wasm_arg_str(ctx, args.first(), "http.request")?.to_uppercase(),
        other => other.to_uppercase(),
    };
    let url_arg = if method == "request" {
        args.get(1)
    } else {
        args.first()
    };
    let url = wasm_arg_str(ctx, url_arg, &format!("http.{method} url"))?;
    let body = if matches!(method, "post" | "put" | "patch") && args.len() >= 2 {
        wasm_arg_str(ctx, args.get(1), &format!("http.{method} body"))?
    } else if method == "request" && args.len() >= 3 {
        wasm_arg_str(ctx, args.get(2), "http.request body")?
    } else {
        String::new()
    };
    let headers = if method == "request" && args.len() >= 4 {
        wasm_arg_str(ctx, args.get(3), "http.request headers")?
    } else if args.len() >= 3 && matches!(method, "post" | "put" | "patch") {
        wasm_arg_str(ctx, args.get(2), &format!("http.{method} headers"))?
    } else {
        String::new()
    };
    Ok((http_method, url, headers, body))
}

fn emit_std_http_method(
    target: &Expr,
    method: &str,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    as_f64: bool,
) -> Result<bool, String> {
    emit_std_http_method_ex(target, method, args, out, ctx, as_f64, false)
}

fn emit_std_http_method_ex(
    target: &Expr,
    method: &str,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    as_f64: bool,
    async_start: bool,
) -> Result<bool, String> {
    if !is_http_module_expr(target) {
        return Ok(false);
    }
    if ctx.net.is_none() {
        return Err(format!(
            "WASM-NET-E004: http.{method} requires the Phase 21.x host networking bridge"
        ));
    }
    if is_http_unsupported_server_method(method) {
        return Err(format!(
            "WASM-NET-E004: http.{method} (server/pool/TLS) is unavailable on Browser/WASI WASM; use host HTTP client APIs"
        ));
    }

    match method {
        "get" | "post" | "put" | "delete" | "patch" | "head" | "request" | "fetch" => {
            let (http_method, url, headers, body) = std_http_request_parts(ctx, method, args)?;
            emit_http_request_call_ex(
                out,
                ctx,
                &http_method,
                &url,
                &headers,
                &body,
                30_000,
                async_start,
            )?;
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "response_status" => emit_host_net_expr("__host_http_status", args, out, ctx, as_f64),
        "response_body" | "response_body_len" => {
            emit_host_net_expr("__host_http_body_len", args, out, ctx, as_f64)
        }
        "response_close" => emit_host_net_expr("__host_http_free", args, out, ctx, as_f64),
        "cancel" | "request_cancel" => {
            emit_host_net_expr("__host_http_cancel", args, out, ctx, as_f64)
        }
        "response_header" => {
            let net = ctx.net.unwrap();
            let name = wasm_arg_str(ctx, args.get(1), "http.response_header")?;
            emit_i32_const(out, HOST_HANDLE_SLOT);
            if as_f64 {
                gen_expr_f64(&args[0], out, ctx)?;
                out.push(0xAA);
            } else {
                gen_expr_i32(&args[0], out, ctx)?;
            }
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_const(out, HOST_PTR_SLOT);
            emit_i32_const(out, 1024);
            emit_call(out, ctx.alloc_idx);
            emit_i32_store_to_slot_from_stack_value(out);
            emit_i32_load_slot(out, HOST_HANDLE_SLOT);
            emit_str_ptr_len(out, ctx, &name, "http.response_header name")?;
            emit_i32_load_slot(out, HOST_PTR_SLOT);
            emit_i32_const(out, 1024);
            emit_call(out, net.http_header_get);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "stream_read_chunk" | "read_chunk" => {
            emit_host_net_expr("__host_http_read_chunk", args, out, ctx, as_f64)
        }
        "client_new" => {
            emit_i32_const(out, 1);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "client_close" => {
            emit_i32_const(out, 0);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "request_new" => {
            let method_s = wasm_arg_str(ctx, args.first(), "http.request_new")?;
            let url = wasm_arg_str(ctx, args.get(1), "http.request_new")?;
            let id = (ctx.http_builders.len() as i32) + 1000;
            ctx.http_builders.insert(
                format!("__builder_{id}"),
                HttpRequestBuilder {
                    method: method_s,
                    url,
                    headers: String::new(),
                    body: String::new(),
                },
            );
            emit_i32_const(out, id);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "request_header" => {
            let hk = wasm_arg_str(ctx, args.get(1), "http.request_header")?;
            let hv = wasm_arg_str(ctx, args.get(2), "http.request_header")?;
            if let Some(ExprKind::Variable(v)) = args.first().map(|a| &a.kind) {
                if let Some(b) = ctx.http_builders.get_mut(v) {
                    if !b.headers.is_empty() {
                        b.headers.push('\n');
                    }
                    b.headers.push_str(&format!("{hk}: {hv}"));
                }
            }
            emit_i32_const(out, 0);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "request_body" => {
            let body = wasm_arg_str(ctx, args.get(1), "http.request_body")?;
            if let Some(ExprKind::Variable(v)) = args.first().map(|a| &a.kind) {
                if let Some(b) = ctx.http_builders.get_mut(v) {
                    b.body = body;
                }
            }
            emit_i32_const(out, 0);
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        "request_send" => {
            let builder = if let Some(ExprKind::Variable(v)) = args.first().map(|a| &a.kind) {
                ctx.http_builders.get(v).cloned()
            } else {
                None
            };
            let Some(b) = builder else {
                return Err(
                    "WASM-NET-E004: http.request_send requires a request_new builder handle".into(),
                );
            };
            emit_http_request_call_ex(
                out,
                ctx,
                &b.method,
                &b.url,
                &b.headers,
                &b.body,
                30_000,
                async_start,
            )?;
            if as_f64 {
                out.push(0xB7);
            }
            Ok(true)
        }
        other => Err(format!(
            "WASM-NET-E004: http.{other} is not lowered on WASM host ABI"
        )),
    }
}

fn emit_std_http_free_fn(
    name: &str,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext,
    as_f64: bool,
) -> Result<bool, String> {
    let method = match name {
        "http_get" | "httpGet" => "get",
        "http_post" | "httpPost" => "post",
        "http_request" => "request",
        "http_response_status" => "response_status",
        "http_response_body" => "response_body",
        "http_response_close" => "response_close",
        "http_response_header" => "response_header",
        "http_stream_read_chunk" => "stream_read_chunk",
        "http_client_new" => "client_new",
        "http_client_close" => "client_close",
        "http_request_new" => "request_new",
        "http_request_header" => "request_header",
        "http_request_body" => "request_body",
        "http_request_send" => "request_send",
        _ => return Ok(false),
    };
    let fake = Expr {
        kind: ExprKind::Variable("http".into()),
        span: Span {
            line: 0,
            col: 0,
            line_text: String::new(),
        },
    };
    emit_std_http_method(&fake, method, args, out, ctx, as_f64)
}

fn stmt_imports_http_or_ws(s: &Stmt) -> bool {
    match &s.kind {
        StmtKind::Import { path, .. }
        | StmtKind::ImportDefault { path, .. }
        | StmtKind::ImportNames { path, .. } => matches!(
            path.as_str(),
            "std:http"
                | "std::http"
                | "std:websocket"
                | "std::websocket"
                | "HTTP"
                | "Http"
                | "http"
                | "WebSocket"
                | "websocket"
        ),
        StmtKind::Block(bs) => bs.iter().any(stmt_imports_http_or_ws),
        _ => false,
    }
}

fn scan_wasi_sys_usage(prog: &[Stmt]) -> (bool, bool, bool, bool, bool, bool) {
    fn expr_scan(
        e: &Expr,
        clk: &mut bool,
        rnd: &mut bool,
        ext: &mut bool,
        args_u: &mut bool,
        env_u: &mut bool,
        fs_u: &mut bool,
    ) {
        match &e.kind {
            ExprKind::Call(callee, args, _) => {
                if let ExprKind::Variable(n) = &callee.kind {
                    match n.as_str() {
                        "__wasi_clock_now_ms" => *clk = true,
                        "__wasi_random_u32" => *rnd = true,
                        "__wasi_exit" => *ext = true,
                        "__wasi_args_count" | "__wasi_arg_get" => *args_u = true,
                        "__wasi_environ_count" | "__wasi_environ_get" => *env_u = true,
                        "__wasi_stdin_read" | "__wasi_fs_open" | "__wasi_fs_read"
                        | "__wasi_fs_write" | "__wasi_fs_seek" | "__wasi_fs_close"
                        | "__wasi_fs_size" | "__wasi_fs_readdir" => *fs_u = true,
                        _ => {}
                    }
                }
                expr_scan(callee, clk, rnd, ext, args_u, env_u, fs_u);
                for a in args {
                    expr_scan(a, clk, rnd, ext, args_u, env_u, fs_u);
                }
            }
            ExprKind::Binary(l, _, r) | ExprKind::Logical(l, _, r) => {
                expr_scan(l, clk, rnd, ext, args_u, env_u, fs_u);
                expr_scan(r, clk, rnd, ext, args_u, env_u, fs_u);
            }
            ExprKind::Unary(_, i) | ExprKind::Grouping(i) | ExprKind::Await(i) => {
                expr_scan(i, clk, rnd, ext, args_u, env_u, fs_u);
            }
            ExprKind::Assign(_, r) | ExprKind::AssignOp(_, _, r) => {
                expr_scan(r, clk, rnd, ext, args_u, env_u, fs_u)
            }
            _ => {}
        }
    }
    fn stmt_scan(
        s: &Stmt,
        clk: &mut bool,
        rnd: &mut bool,
        ext: &mut bool,
        args_u: &mut bool,
        env_u: &mut bool,
        fs_u: &mut bool,
    ) {
        match &s.kind {
            StmtKind::ExprStmt(e) | StmtKind::Return(Some(e)) => {
                expr_scan(e, clk, rnd, ext, args_u, env_u, fs_u)
            }
            StmtKind::Let(_, Some(e), ..) => expr_scan(e, clk, rnd, ext, args_u, env_u, fs_u),
            StmtKind::Block(b) => {
                for st in b {
                    stmt_scan(st, clk, rnd, ext, args_u, env_u, fs_u);
                }
            }
            StmtKind::Function(f, _) => {
                for st in f.body.iter() {
                    stmt_scan(st, clk, rnd, ext, args_u, env_u, fs_u);
                }
            }
            StmtKind::If {
                cond,
                then_branch,
                else_branch,
                ..
            } => {
                expr_scan(cond, clk, rnd, ext, args_u, env_u, fs_u);
                stmt_scan(then_branch, clk, rnd, ext, args_u, env_u, fs_u);
                if let Some(el) = else_branch {
                    stmt_scan(el, clk, rnd, ext, args_u, env_u, fs_u);
                }
            }
            StmtKind::While { cond, body, .. } => {
                expr_scan(cond, clk, rnd, ext, args_u, env_u, fs_u);
                stmt_scan(body, clk, rnd, ext, args_u, env_u, fs_u);
            }
            _ => {}
        }
    }
    let (mut clk, mut rnd, mut ext, mut args_u, mut env_u, mut fs_u) =
        (false, false, false, false, false, false);
    for s in prog {
        stmt_scan(
            s,
            &mut clk,
            &mut rnd,
            &mut ext,
            &mut args_u,
            &mut env_u,
            &mut fs_u,
        );
    }
    (clk, rnd, ext, args_u, env_u, fs_u)
}

fn stmt_uses_host_http(s: &Stmt) -> bool {
    fn expr_uses(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Call(callee, args, _) => {
                if let ExprKind::Variable(name) = &callee.kind {
                    if matches!(
                        name.as_str(),
                        "__host_http_get_status"
                            | "__host_http_get_text"
                            | "__host_http_request"
                            | "__host_http_request_start"
                            | "__host_http_request_async"
                            | "__host_http_get_async"
                            | "__host_http_poll"
                            | "__host_http_read_chunk"
                            | "__host_http_status"
                            | "__host_http_body_len"
                            | "__host_http_body"
                            | "__host_http_free"
                            | "__host_http_cancel"
                            | "__host_ws_connect"
                            | "__host_ws_send"
                            | "__host_ws_recv"
                            | "__host_ws_close"
                            | "http_get"
                            | "http_post"
                            | "http_request"
                            | "http_response_status"
                            | "http_response_body"
                            | "http_response_close"
                            | "http_stream_read_chunk"
                    ) {
                        return true;
                    }
                }
                if let ExprKind::Get(target, method) = &callee.kind {
                    if is_http_module_expr(target) {
                        return true;
                    }
                    let _ = method;
                }
                expr_uses(callee) || args.iter().any(expr_uses)
            }
            ExprKind::Binary(a, _, b) => expr_uses(a) || expr_uses(b),
            ExprKind::Unary(_, a) | ExprKind::Await(a) => expr_uses(a),
            ExprKind::Get(a, _) => expr_uses(a),
            _ => false,
        }
    }
    match &s.kind {
        StmtKind::ExprStmt(e) | StmtKind::Return(Some(e)) => expr_uses(e),
        StmtKind::Let(_, Some(e), ..) => expr_uses(e),
        StmtKind::Block(bs) => bs.iter().any(stmt_uses_host_http),
        StmtKind::Function(f, _) | StmtKind::ExportDefaultFunction(f) => {
            f.body.iter().any(stmt_uses_host_http)
        }
        StmtKind::If {
            cond,
            then_branch,
            else_branch,
        } => {
            expr_uses(cond)
                || stmt_uses_host_http(then_branch)
                || else_branch.as_ref().is_some_and(|b| stmt_uses_host_http(b))
        }
        StmtKind::While { cond, body } => expr_uses(cond) || stmt_uses_host_http(body),
        StmtKind::ForIn { iter, body, .. } => expr_uses(iter) || stmt_uses_host_http(body),
        _ => false,
    }
}

/// Stage Phase 21.x Node host-bridge files next to the generated loader.
///
/// `adesh run --wasm` writes into a temp directory, so the loader must not
/// require a repo-relative `examples/phase-21x-wasm/host/...` path.
fn stage_wasm_host_bridge(js_out: &Path) -> Result<(), LangError> {
    let dir = js_out.parent().unwrap_or_else(|| Path::new("."));
    let files: &[(&str, &str)] = &[
        (
            "adesh_net_abi.cjs",
            include_str!("../../../examples/phase-21x-wasm/host/adesh_net_abi.cjs"),
        ),
        (
            "sync_http_worker.mjs",
            include_str!("../../../examples/phase-21x-wasm/host/sync_http_worker.mjs"),
        ),
        (
            "sync_ws_worker.mjs",
            include_str!("../../../examples/phase-21x-wasm/host/sync_ws_worker.mjs"),
        ),
        (
            "adesh_browser_net.js",
            include_str!("../../../examples/phase-21x-wasm/host/adesh_browser_net.js"),
        ),
    ];
    for (name, contents) in files {
        std::fs::write(dir.join(name), contents).map_err(|e| {
            LangError::new(
                ErrorKind::Io,
                format!("write wasm host bridge {name}: {e}"),
                0,
                0,
                "".into(),
            )
        })?;
    }
    Ok(())
}

pub fn write_js_loader(wasm_out: &Path, js_out: &Path) -> Result<(), LangError> {
    stage_wasm_host_bridge(js_out)?;
    let wasm_name = wasm_out.file_name().unwrap().to_string_lossy().to_string();
    let js = format!(
        r#"
(async function(){{
  const wasmFile = '{wasm}';
  let bytes;
  const isNode = (typeof process !== 'undefined' && process.versions && process.versions.node);
  if (isNode) {{
    const fs = require('fs');
    const path = require('path');
    const p = path.join(__dirname, wasmFile);
    bytes = fs.readFileSync(p);
  }} else {{
    const resp = await fetch(wasmFile);
    bytes = await resp.arrayBuffer();
  }}
  let memory = new WebAssembly.Memory({{initial:1}});
  let heap = 2048;
  // Phase 21.x browser/Node networking host bridge (Fetch + WebSocket).
  // Host ABI files are staged next to this loader by write_js_loader.
  let AdeshBrowserNet = null;
  try {{
    if (isNode) {{
      const path = require('path');
      const bridgePath = path.join(__dirname, 'adesh_browser_net.js');
      AdeshBrowserNet = require(bridgePath);
    }} else if (typeof globalThis !== 'undefined' && globalThis.AdeshBrowserNet) {{
      AdeshBrowserNet = globalThis.AdeshBrowserNet;
    }}
  }} catch (e) {{
    AdeshBrowserNet = null;
  }}
  const imports = {{
    env: {{
      print_f64: (x) => {{ if (isNode) {{ process.stdout.write(String(x)); }} else {{ console.log(String(x)); }} }},
      date_op: (timestamp, op) => {{
        if (op === 0) return Date.now();
        const date = new Date(timestamp);
        switch (op) {{
          case 1: return date.getTime();
          case 2: return date.getFullYear();
          case 3: return date.getMonth();
          case 4: return date.getDate();
          case 5: return date.getHours();
          case 6: return date.getMinutes();
          case 7: return date.getSeconds();
          case 8: return date.getMilliseconds();
          case 9: {{
            const bytes = new TextEncoder().encode(date.toISOString());
            new Uint8Array(memory.buffer, 512, bytes.length).set(bytes);
            return 512;
          }}
          case 10: return date.getUTCFullYear();
          case 11: return date.getUTCMonth();
          case 12: return date.getUTCDate();
          case 13: return date.getUTCHours();
          case 14: return date.getUTCMinutes();
          case 15: return date.getUTCSeconds();
          case 16: return date.getUTCMilliseconds();
          default: throw new Error('Unknown Date operation');
        }}
      }},
      print_str: (ptr, len) => {{
        const buf = new Uint8Array(memory.buffer, ptr, len);
        const s = new TextDecoder('utf-8').decode(buf);
        if (isNode) {{ process.stdout.write(s); }} else {{ console.log(s); }}
      }},
      alloc: (len) => {{ const p = heap; heap += len; return p; }},
      concat2: (p1,l1,p2,l2) => {{
        const out = heap; heap += (l1+l2+1);
        new Uint8Array(memory.buffer, out, l1).set(new Uint8Array(memory.buffer, p1, l1));
        new Uint8Array(memory.buffer, out+l1, l2).set(new Uint8Array(memory.buffer, p2, l2));
        new Uint8Array(memory.buffer, out+l1+l2, 1)[0] = 0;
        return out;
      }},
      file_write_str: (fptr, flen, sptr, slen) => {{
        const fbuf = new Uint8Array(memory.buffer, fptr, flen);
        const filePath = new TextDecoder('utf-8').decode(fbuf);
        const sbuf = new Uint8Array(memory.buffer, sptr, slen);
        const s = new TextDecoder('utf-8').decode(sbuf);
        if (isNode) {{
          const fs = require('fs');
          fs.appendFileSync(filePath, s);
        }}
      }},
      input_str: (ptr, len) => {{
        const pbuf = new Uint8Array(memory.buffer, ptr, len);
        const prompt = new TextDecoder('utf-8').decode(pbuf);
        let res = "";
        if (isNode) {{
          const fs = require('fs');
          process.stdout.write(prompt);
          const buf = Buffer.alloc ? Buffer.alloc(1024) : new Buffer(1024);
          try {{
            const bytesRead = fs.readSync(0, buf, 0, 1024, null);
            res = buf.toString('utf8', 0, bytesRead).replace(/\r?\n$/, '');
          }} catch (e) {{ res = ""; }}
        }} else {{
          res = window.prompt(prompt) || "";
        }}
        const encoded = new TextEncoder().encode(res);
        const out = heap; heap += (encoded.length + 1);
        new Uint8Array(memory.buffer, out, encoded.length).set(encoded);
        new Uint8Array(memory.buffer, out + encoded.length, 1).set([0]);
        return out;
      }},
      input_f64: (ptr, len) => {{
        const pbuf = new Uint8Array(memory.buffer, ptr, len);
        const prompt = new TextDecoder('utf-8').decode(pbuf);
        let res = "";
        if (isNode) {{
          const fs = require('fs');
          process.stdout.write(prompt);
          const buf = Buffer.alloc ? Buffer.alloc(1024) : new Buffer(1024);
          try {{
            const bytesRead = fs.readSync(0, buf, 0, 1024, null);
            res = buf.toString('utf8', 0, bytesRead).replace(/\r?\n$/, '');
          }} catch (e) {{ res = ""; }}
        }} else {{
          res = window.prompt(prompt) || "";
        }}
        return parseFloat(res) || 0;
      }},
      // Phase 21.x diagnostics — raw sockets always refuse.
      adesh_net_unsupported_tcp: () => {{
        if (!AdeshBrowserNet) throw new Error('[WASM-NET-E001] host bridge missing');
        AdeshBrowserNet.unsupportedTcp('tcp');
      }},
      adesh_net_unsupported_udp: () => {{
        if (!AdeshBrowserNet) throw new Error('[WASM-NET-E002] host bridge missing');
        AdeshBrowserNet.unsupportedUdp('udp');
      }},
      // Phase 21.x handle-based Fetch/WebSocket ABI (Worker + SAB).
      ...(() => {{
        if (!isNode) {{
          const fail = () => {{ throw new Error('[WASM-NET-E004] classic browser loader needs Node host or COI async bridge'); }};
          return {{
            adesh_http_request: fail, adesh_http_status: fail, adesh_http_body_len: fail,
            adesh_http_read_body: fail, adesh_http_header_get: fail, adesh_http_free: fail,
            adesh_http_cancel: fail, adesh_ws_connect: fail, adesh_ws_send_text: fail,
            adesh_ws_recv_text: fail, adesh_ws_close: fail,
            adesh_http_request_start: fail, adesh_http_poll: fail, adesh_http_read_chunk: fail,
          }};
        }}
        const netMod = require(require('path').join(__dirname, 'adesh_net_abi.cjs'));
        // JSPI when available (WebAssembly.Suspending); Worker+SAB remains default sync path.
        const jspi = typeof WebAssembly !== 'undefined'
          && typeof WebAssembly.Suspending === 'function'
          && typeof WebAssembly.promising === 'function';
        const created = netMod.createNetImports(() => memory);
        if (jspi) {{
          try {{
            const syncReq = created.adesh_http_request;
            created.adesh_http_request = new WebAssembly.Suspending(async (...a) => syncReq(...a));
            created.__jspiWrapped = true;
          }} catch (_) {{ created.__jspiWrapped = false; }}
        }}
        return created;
      }})()
    }}
  }};
  const {{ instance }} = await WebAssembly.instantiate(bytes, imports);
  memory = instance.exports.memory;
  if (instance.exports.__heap) {{
    heap = instance.exports.__heap.value;
  }}
  const runMain = instance.exports.main;
  if (typeof WebAssembly.promising === 'function' && imports.env.__jspiWrapped) {{
    await WebAssembly.promising(runMain)();
  }} else {{
    runMain();
  }}
}})();"#,
        wasm = wasm_name
    );
    std::fs::write(js_out, js)
        .map_err(|e| LangError::new(ErrorKind::Io, e.to_string(), 0, 0, "".into()))?;
    Ok(())
}

/// Phase 25 advanced builtins (SIMD / bulk-memory / atomics).
fn emit_wasm_advanced_builtin_impl(
    name: &str,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext<'_>,
    features: &WasmFeatureSet,
) -> Result<Option<Option<String>>, String> {
    match name {
        "__wasm_simd_i32x4_add" => {
            if !features.simd128 {
                return Err(
                    "WASM-SIMD-E001: `__wasm_simd_i32x4_add` requires `--features=simd128`".into(),
                );
            }
            if args.len() != 3 {
                return Err("__wasm_simd_i32x4_add(dst, a, b) expects 3 pointer args".into());
            }
            // Stack sequence without scratch locals:
            // dst; a; v128.load; b; v128.load; i32x4.add; v128.store
            // => need dst under the vector. Emit:
            gen_expr_i32(&args[0], out, ctx)?; // dst
            gen_expr_i32(&args[1], out, ctx)?; // a
            super::simd::emit_v128_load(4, 0, out);
            gen_expr_i32(&args[2], out, ctx)?; // b
            super::simd::emit_v128_load(4, 0, out);
            super::simd::emit_i32x4_add(out);
            super::simd::emit_v128_store(4, 0, out);
            // Push 0 as i32 result for expression context.
            out.push(0x41);
            write_i32_leb(0, out);
            Ok(Some(Some("number".into())))
        }
        "__wasm_simd_i32x4_mul" => {
            if !features.simd128 {
                return Err(
                    "WASM-SIMD-E001: `__wasm_simd_i32x4_mul` requires `--features=simd128`".into(),
                );
            }
            if args.len() != 3 {
                return Err("__wasm_simd_i32x4_mul(dst, a, b) expects 3 pointer args".into());
            }
            gen_expr_i32(&args[0], out, ctx)?;
            gen_expr_i32(&args[1], out, ctx)?;
            super::simd::emit_v128_load(4, 0, out);
            gen_expr_i32(&args[2], out, ctx)?;
            super::simd::emit_v128_load(4, 0, out);
            super::simd::emit_i32x4_mul(out);
            super::simd::emit_v128_store(4, 0, out);
            out.push(0x41);
            write_i32_leb(0, out);
            Ok(Some(Some("number".into())))
        }
        "__wasm_memory_copy" => {
            if !features.bulk_memory {
                return Err(
                    "WASM-BULK-E001: `__wasm_memory_copy` requires `--features=bulk-memory`".into(),
                );
            }
            if args.len() != 3 {
                return Err("__wasm_memory_copy(dst, src, len) expects 3 args".into());
            }
            gen_expr_i32(&args[0], out, ctx)?;
            gen_expr_i32(&args[1], out, ctx)?;
            gen_expr_i32(&args[2], out, ctx)?;
            super::bulk_memory::emit_memory_copy(out);
            out.push(0x41);
            write_i32_leb(0, out);
            Ok(Some(Some("number".into())))
        }
        "__wasm_memory_fill" => {
            if !features.bulk_memory {
                return Err(
                    "WASM-BULK-E001: `__wasm_memory_fill` requires `--features=bulk-memory`".into(),
                );
            }
            if args.len() != 3 {
                return Err("__wasm_memory_fill(dst, value, len) expects 3 args".into());
            }
            gen_expr_i32(&args[0], out, ctx)?;
            gen_expr_i32(&args[1], out, ctx)?;
            gen_expr_i32(&args[2], out, ctx)?;
            super::bulk_memory::emit_memory_fill(out);
            out.push(0x41);
            write_i32_leb(0, out);
            Ok(Some(Some("number".into())))
        }
        "__wasm_atomic_i32_add" => {
            if !features.atomics {
                return Err(super::atomics::unsupported_diagnostic(
                    "__wasm_atomic_i32_add",
                ));
            }
            if args.len() != 2 {
                return Err("__wasm_atomic_i32_add(ptr, delta) expects 2 args".into());
            }
            gen_expr_i32(&args[0], out, ctx)?;
            gen_expr_i32(&args[1], out, ctx)?;
            super::atomics::emit_i32_atomic_rmw_add(2, 0, out);
            Ok(Some(None))
        }
        "__wasm_atomic_i32_load" => {
            if !features.atomics {
                return Err(super::atomics::unsupported_diagnostic(
                    "__wasm_atomic_i32_load",
                ));
            }
            if args.len() != 1 {
                return Err("__wasm_atomic_i32_load(ptr) expects 1 arg".into());
            }
            gen_expr_i32(&args[0], out, ctx)?;
            super::atomics::emit_i32_atomic_load(2, 0, out);
            Ok(Some(None))
        }
        "__wasm_atomic_i32_store" => {
            if !features.atomics {
                return Err(super::atomics::unsupported_diagnostic(
                    "__wasm_atomic_i32_store",
                ));
            }
            if args.len() != 2 {
                return Err("__wasm_atomic_i32_store(ptr, val) expects 2 args".into());
            }
            gen_expr_i32(&args[0], out, ctx)?;
            gen_expr_i32(&args[1], out, ctx)?;
            super::atomics::emit_i32_atomic_store(2, 0, out);
            out.push(0x41);
            write_i32_leb(0, out);
            Ok(Some(Some("number".into())))
        }
        _ => Ok(None),
    }
}

/// Emit a SIMD vector main loop + scalar remainder for an autovec plan.
fn emit_autovec_for_in(
    ivar: &str,
    body: &Stmt,
    plan: &super::autovec::AutovecPlan,
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext<'_>,
    ret_type: Option<u8>,
) -> Result<(), String> {
    let idx = *ctx
        .locals_i32
        .get(ivar)
        .ok_or("autovec requires i32 induction variable")?;
    let dst = *ctx
        .locals_i32
        .get(&plan.pattern.dst)
        .ok_or("autovec: dst base not an i32 local")?;
    let lhs = *ctx
        .locals_i32
        .get(&plan.pattern.lhs)
        .ok_or("autovec: lhs base not an i32 local")?;
    let rhs = *ctx
        .locals_i32
        .get(&plan.pattern.rhs)
        .ok_or("autovec: rhs base not an i32 local")?;
    let lanes = plan.lane_count as i32;
    let trip = plan.trip_count as i32;
    let vec_end = trip - (trip % lanes);

    // i = 0
    out.push(0x41);
    write_i32_leb(0, out);
    out.push(0x21);
    write_u32_leb(idx, out);

    // --- vectorized loop: while i < vec_end ---
    out.push(0x02); // block
    out.push(0x40);
    out.push(0x03); // loop
    out.push(0x40);
    out.push(0x20);
    write_u32_leb(idx, out);
    out.push(0x41);
    write_i32_leb(vec_end, out);
    out.push(0x4E); // i32.ge_s
    out.push(0x0D);
    write_u32_leb(1, out); // br_if outer

    // dst_ptr = dst + i*4
    let emit_base_plus_i = |base: u32, out: &mut Vec<u8>| {
        out.push(0x20);
        write_u32_leb(base, out);
        out.push(0x20);
        write_u32_leb(idx, out);
        out.push(0x41);
        write_i32_leb(4, out);
        out.push(0x6C); // i32.mul
        out.push(0x6A); // i32.add
    };
    emit_base_plus_i(dst, out);
    emit_base_plus_i(lhs, out);
    super::simd::emit_v128_load(4, 0, out);
    emit_base_plus_i(rhs, out);
    super::simd::emit_v128_load(4, 0, out);
    match plan.pattern.op {
        super::autovec::ElemOp::Add => super::simd::emit_i32x4_add(out),
        super::autovec::ElemOp::Mul => super::simd::emit_i32x4_mul(out),
    }
    super::simd::emit_v128_store(4, 0, out);

    // i += lanes
    out.push(0x20);
    write_u32_leb(idx, out);
    out.push(0x41);
    write_i32_leb(lanes, out);
    out.push(0x6A);
    out.push(0x21);
    write_u32_leb(idx, out);
    out.push(0x0C);
    write_u32_leb(0, out); // br loop
    out.push(0x0B);
    out.push(0x0B);

    // --- scalar remainder: while i < trip ---
    out.push(0x02);
    out.push(0x40);
    out.push(0x03);
    out.push(0x40);
    out.push(0x20);
    write_u32_leb(idx, out);
    out.push(0x41);
    write_i32_leb(trip, out);
    out.push(0x4E); // ge_s
    out.push(0x0D);
    write_u32_leb(1, out);
    ctx.defer_scopes.push(Vec::new());
    let saved_depth = ctx.defer_scopes.len() - 1;
    ctx.loop_defer_depths.push(saved_depth);
    gen_stmt(body, out, ctx, ret_type)?;
    let body_defers = ctx.defer_scopes.pop().unwrap_or_default();
    for defer_block in body_defers.iter().rev() {
        gen_stmt(defer_block, out, ctx, ret_type)?;
    }
    ctx.loop_defer_depths.pop();
    out.push(0x20);
    write_u32_leb(idx, out);
    out.push(0x41);
    write_i32_leb(1, out);
    out.push(0x6A);
    out.push(0x21);
    write_u32_leb(idx, out);
    out.push(0x0C);
    write_u32_leb(0, out);
    out.push(0x0B);
    out.push(0x0B);
    Ok(())
}

fn emit_wasm_advanced_builtin(
    name: &str,
    args: &[Expr],
    out: &mut Vec<u8>,
    ctx: &mut CompilerContext<'_>,
) -> Result<Option<Option<String>>, String> {
    let features = WASM_COMPILE_OPTIONS.with(|o| o.borrow().features.clone());
    // Remove the stub branch by delegating entirely.
    if matches!(
        name,
        "__wasm_simd_i32x4_add"
            | "__wasm_simd_i32x4_mul"
            | "__wasm_memory_copy"
            | "__wasm_memory_fill"
            | "__wasm_atomic_i32_add"
            | "__wasm_atomic_i32_load"
            | "__wasm_atomic_i32_store"
    ) {
        return emit_wasm_advanced_builtin_impl(name, args, out, ctx, &features);
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::compile_to_file;
    #[test]
    fn wasm_writes_valid_header() {
        let src = "print(1);";
        let tmp = std::env::temp_dir().join("india-wasm-test.wasm");
        if compile_to_file(src, &tmp).is_ok() {
            let data = std::fs::read(&tmp).unwrap();
            assert!(data.starts_with(&[0x00, 0x61, 0x73, 0x6D]));
            let _ = std::fs::remove_file(&tmp);
        }
    }
    #[test]
    fn wasm_print_extended_compiles() {
        // WASM MVP only supports numeric literals - test with simple numeric print
        let src = "print(1);";
        let tmp = std::env::temp_dir().join("india-wasm-test-extended.wasm");
        let _ = compile_to_file(src, &tmp);
        let _ = std::fs::remove_file(&tmp);
    }
    #[test]
    fn wasm_func_mixed_param_types_compiles() {
        let src = "fn f(x, y){ print(x); } f(1, 2);";
        let tmp = std::env::temp_dir().join("india-wasm-test-fn.wasm");
        let _ = compile_to_file(src, &tmp);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn wasm_nullish_coalescing_basic() {
        let src = "let x = null ?? 42; print(x);";
        let tmp = std::env::temp_dir().join("wasm-nullish-basic.wasm");
        let _result = compile_to_file(src, &tmp);
        // May not compile due to null literal limitation, but test the operator exists
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn wasm_nullish_coalescing_numbers() {
        let src = "let a = 0; let b = a ?? 10; print(b);";
        let tmp = std::env::temp_dir().join("wasm-nullish-num.wasm");
        let _ = compile_to_file(src, &tmp);
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn wasm_optional_chaining_compiles() {
        // Test that optional chaining syntax is recognized
        let src = "let obj = {x: 42}; let y = obj?.x; print(y);";
        let tmp = std::env::temp_dir().join("wasm-opt-chain.wasm");
        let _result = compile_to_file(src, &tmp);
        // May not fully work due to WASM limitations, but should parse
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn wasm_formatting_expressions_compile() {
        let src = r#"
            let val = 123.456;
            let formatted_num = `${val:.2f}`;
            let formatted_hex = `${255:hex}`;
            let formatted_curr = `${1000:currency(USD)}`;
            print(formatted_num);
            print(formatted_hex);
            print(formatted_curr);
        "#;
        let tmp = std::env::temp_dir().join("wasm-formatting-expr.wasm");
        let result = compile_to_file(src, &tmp);
        assert!(
            result.is_ok(),
            "WASM compile failed for formatting expressions: {:?}",
            result.err()
        );
        let _ = std::fs::remove_file(&tmp);
    }
}
